//! Encrypted on-disk persistence of per-terminal exported-env deltas; AEAD data
//! key in the OS secret store. See specs/006-persist-terminal-env/data-model.md
//! and contracts/. Owns capture-side delta computation, AEAD envelope I/O, the
//! OS-keystore wrapper, and the on-disk store layout.
//!
//! This module file also owns the central server-side runtime registry
//! ([`EnvStoreState`]) that holds each live session's post-rc
//! [`StartupBaseline`], its working [`TerminalEnvDelta`], and per-session
//! [`EnvStatusState`]. The persist scheduler (T015) and hook-ingress
//! translation (T016) operate against this registry to compute deltas and
//! drive debounced writes.

pub mod delta;
pub mod envelope;
pub mod gc;
pub mod keystore;
pub mod store;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::{Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard, broadcast, mpsc};

use scribe_common::ids::{SessionId, WindowId};

pub use self::delta::{EnvChangeEvent, StartupBaseline, TerminalEnvDelta, is_excluded};
use self::store::{LockedLaunch, StoreError};

/// Per-session persist debounce window. Coalesces rapid bulk-export blocks
/// (e.g. `source ./envrc`, `direnv` hooks) into a single disk write —
/// matches `specs/006-persist-terminal-env/research.md::R1.4` (100 ms is
/// below human perception while still tight enough that a typical
/// keystroke-paced edit lands within ~one debounce window).
pub const PERSIST_DEBOUNCE: Duration = Duration::from_millis(100);

/// Mirror of `scribe_common::protocol::EnvStatusState` but server-owned so
/// business logic in this crate doesn't import the wire type. T015 / T036
/// translate to the wire type when emitting `ServerMessage::EnvStatus` to
/// clients.
///
/// See `specs/006-persist-terminal-env/data-model.md::EnvStatus` for the
/// `Active` ↔ `Degraded { reason }` transitions and ownership rules.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum EnvStatusState {
    /// Env capture is healthy. Default for any session while the feature is
    /// enabled.
    #[default]
    Active,
    /// A keystore failure stopped persistence. The on-disk envelope (if any)
    /// is left untouched. `reason` is short and safe to surface in a tooltip.
    Degraded { reason: String },
}

/// In-memory env-store state. One instance lives on the server's shared
/// state holder (e.g. `AppState`) and is consulted by hook-ingress, the
/// persist scheduler, and the session lifecycle path.
///
/// Holds the post-rc [`StartupBaseline`] per session, the live working
/// [`TerminalEnvDelta`] per session, and the per-session runtime
/// [`EnvStatusState`]. Persistence to disk is driven by the per-session
/// debounced timer in T015.
///
/// A single [`Mutex`] wraps the inner three maps. The lock surface is
/// small (clone-out the value, drop the guard, do work), so per-field or
/// per-session locking would add complexity without a measurable win.
///
/// `status_tx` is a [`broadcast::Sender`] over per-session
/// [`EnvStatusState`] transitions, fired by [`Self::set_status`] only when
/// the new value actually differs from the previous one. The IPC layer
/// subscribes on startup and forwards each transition to the owning
/// client as `ServerMessage::EnvStatus` (T036). Lagged receivers are
/// tolerated: the current status is always recoverable from
/// [`Self::get_status`], so a missed broadcast is informational only.
///
/// `last_enabled` caches the most recently observed value of
/// `terminal.env_persistence.enabled`. It is seeded by the server at
/// startup (`main.rs`) and atomically swapped by the `ConfigReloaded`
/// handler (T035) to detect `false → true` / `true → false` transitions
/// without needing a separate in-memory snapshot of the previous on-disk
/// config. Defaults to `false` (matching FR-009's "disabled by default")
/// so missing initialization still fails safe.
#[derive(Debug)]
pub struct EnvStoreState {
    inner: Mutex<EnvStoreInner>,
    status_tx: broadcast::Sender<(SessionId, EnvStatusState)>,
    last_enabled: AtomicBool,
    /// The server started on the fail-closed fallback, where `last_enabled` is
    /// not what the user's file said last: a disable may have gone unseen.
    started_on_fallback: AtomicBool,
    /// Excludes persist tasks and replacement scheduler creation during a disable sweep.
    persistence: RwLock<()>,
    /// Disables the queued or running sweep still answers for. It goes round
    /// again for one that came after it had listed what to delete.
    unswept_disables: AtomicU64,
    /// Where the persist tasks keep sealed envelopes: the state directory
    /// and the OS keystore, or memory in a test.
    envelopes: Arc<dyn EnvelopeStore>,
}

type StoreFuture<'a, T = ()> = Pin<Box<dyn Future<Output = Result<T, StoreError>> + Send + 'a>>;

/// Where a persist task writes a session's sealed delta, and removes it again
/// when the write turns out to have outlived the session, and where a disable
/// sweep finds and removes them all. The server's is [`DiskEnvelopes`]; tests
/// supply one that needs neither a state directory nor a keyring.
trait EnvelopeStore: std::fmt::Debug + Send + Sync {
    /// Every window envelopes are saved for.
    fn windows(&self) -> StoreFuture<'_, Vec<WindowId>>;

    fn write<'a>(
        &'a self,
        window_id: WindowId,
        launch: &'a LockedLaunch<'_>,
        delta: &'a TerminalEnvDelta,
    ) -> StoreFuture<'a>;

    fn delete<'a>(&'a self, window_id: WindowId, launch: &'a LockedLaunch<'_>) -> StoreFuture<'a>;

    fn delete_window(&self, window_id: WindowId) -> StoreFuture<'_>;
}

/// [`store`]: sealed files under the state directory, keys in the OS keystore.
#[derive(Debug)]
struct DiskEnvelopes;

impl EnvelopeStore for DiskEnvelopes {
    fn windows(&self) -> StoreFuture<'_, Vec<WindowId>> {
        Box::pin(store::saved_windows())
    }

    fn write<'a>(
        &'a self,
        window_id: WindowId,
        launch: &'a LockedLaunch<'_>,
        delta: &'a TerminalEnvDelta,
    ) -> StoreFuture<'a> {
        Box::pin(store::write_locked_envelope(window_id, launch, delta))
    }

    fn delete<'a>(&'a self, window_id: WindowId, launch: &'a LockedLaunch<'_>) -> StoreFuture<'a> {
        Box::pin(store::delete_locked_envelope(window_id, launch))
    }

    fn delete_window(&self, window_id: WindowId) -> StoreFuture<'_> {
        Box::pin(store::delete_window_envelopes(window_id))
    }
}

/// Capacity for the status-transition broadcast channel. Sized well above
/// any realistic burst of per-session transitions in a single tick — the
/// persist scheduler debounces at 100 ms, so a 64-slot ring buffer
/// comfortably absorbs every plausible startup / failover storm.
const STATUS_BROADCAST_CAP: usize = 64;

impl Default for EnvStoreState {
    fn default() -> Self {
        Self::with_envelopes(Arc::new(DiskEnvelopes))
    }
}

/// What a persist task is told through its scheduler channel.
#[derive(Debug, Clone, Copy)]
enum Tick {
    /// The working delta changed: (re)arm the debounce.
    Changed,
    /// The session ended on its own. Write what is pending now, then forget
    /// the session; its envelope stays for a cold restart.
    Retire,
}

/// One session's persist scheduler: the sending half of its task's channel,
/// and what tells this task from an earlier or later one of the same session.
#[derive(Debug)]
struct Scheduler {
    /// Unique per spawned task. A write runs outside the registry lock, so a
    /// task that comes back from one asks by this number whether it is still
    /// the session's scheduler.
    id: u64,
    /// The window whose envelope directory this task writes into.
    window_id: WindowId,
    tx: mpsc::UnboundedSender<Tick>,
}

#[derive(Debug, Default)]
struct EnvStoreInner {
    baselines: HashMap<SessionId, StartupBaseline>,
    deltas: HashMap<SessionId, TerminalEnvDelta>,
    statuses: HashMap<SessionId, EnvStatusState>,
    /// One scheduler per live session, owned by the long-running per-session
    /// [`persist_task`] spawned on first [`EnvStoreState::schedule_persist`]
    /// call. Each tick on its channel resets that task's debounce timer.
    /// Removing the entry drops the sender, the receiver observes
    /// channel-closed, and the task exits cleanly — that is how
    /// [`EnvStoreState::forget_session`] and
    /// [`EnvStoreState::drop_scheduler`] terminate the task.
    schedulers: HashMap<SessionId, Scheduler>,
    next_scheduler: u64,
    /// The window a workspace transfer last moved a session to, kept only
    /// while the session has no scheduler. A write that comes back to find
    /// its scheduler gone asks this whether the session has returned to the
    /// window the write was for.
    rehomed: HashMap<SessionId, WindowId>,
}

impl EnvStoreInner {
    fn is_current(&self, target: &PersistTarget) -> bool {
        self.schedulers.get(&target.session).is_some_and(|entry| entry.id == target.scheduler)
    }

    /// Record `status` and say whether it differs from what was there, a
    /// missing entry counting as [`EnvStatusState::Active`].
    fn set_status(&mut self, session: SessionId, status: &EnvStatusState) -> bool {
        let previous = self.statuses.insert(session, status.clone());
        previous.as_ref().unwrap_or(&EnvStatusState::Active) != status
    }

    fn forget(&mut self, session: SessionId) {
        let had_baseline = self.baselines.remove(&session).is_some();
        let had_delta = self.deltas.remove(&session).is_some();
        let had_status = self.statuses.remove(&session).is_some();
        let had_scheduler = self.schedulers.remove(&session).is_some();
        self.rehomed.remove(&session);
        tracing::debug!(
            target: "scribe_server::env_store",
            session_id = ?session,
            had_baseline,
            had_delta,
            had_status,
            had_scheduler,
            "forgot session env-store state"
        );
    }
}

/// What a persist task finds when it comes back from a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AfterWrite {
    /// Still the session's scheduler: the envelope stands.
    Current,
    /// Dropped, and nothing took its place at these coordinates. Whoever
    /// dropped it deleted the envelope, or is about to, so a write that
    /// finished afterwards has put it back and must take it away again.
    Dropped,
    /// Dropped and replaced by a scheduler writing the same envelope (the
    /// feature switched off and on again). That one has been asked to write
    /// again, so the newest delta is what ends up on disk.
    Replaced,
    /// Dropped by a move to another window, and the session has since been
    /// moved back to the window this write was for without changing its
    /// environment, so nothing took the scheduler's place. The envelope is
    /// the session's again and must stand; it is written once more, because
    /// what just landed may be older than the copy the move back staged.
    Returned,
}

impl EnvStoreState {
    fn with_envelopes(envelopes: Arc<dyn EnvelopeStore>) -> Self {
        let (status_tx, _) = broadcast::channel(STATUS_BROADCAST_CAP);
        Self {
            inner: Mutex::default(),
            status_tx,
            last_enabled: AtomicBool::new(false),
            started_on_fallback: AtomicBool::new(false),
            persistence: RwLock::default(),
            unswept_disables: AtomicU64::new(0),
            envelopes,
        }
    }

    /// Record the post-rc baseline for `session`. Also clears any prior
    /// `TerminalEnvDelta` for the session, since a baseline-ready event
    /// resets per-session delta state per
    /// `data-model.md::StartupBaseline` state-transitions. Re-recording a
    /// baseline for the same session overwrites the previous one and
    /// likewise discards any in-progress delta.
    pub async fn record_baseline(&self, session: SessionId, baseline: StartupBaseline) {
        let var_count = baseline.vars.len();
        let captured_at = baseline.captured_at;
        let mut guard = self.inner.lock().await;
        guard.baselines.insert(session, baseline);
        guard.deltas.remove(&session);
        tracing::debug!(
            target: "scribe_server::env_store",
            session_id = ?session,
            var_count,
            ?captured_at,
            "recorded startup baseline; cleared prior delta"
        );
    }

    /// Returns `true` if a [`StartupBaseline`] has been recorded for the
    /// session.
    ///
    /// [`crate::hook_ingress`] reads it before minting a session's first
    /// env-envelope id: a session with no baseline cannot fold a delta, so
    /// there is nothing to name yet — and a handoff-restored session never
    /// re-emits one, which is what keeps handoff free of envelopes.
    pub async fn has_baseline(&self, session: SessionId) -> bool {
        let guard = self.inner.lock().await;
        guard.baselines.contains_key(&session)
    }

    /// Fold `event` into the session's working [`TerminalEnvDelta`] via
    /// [`TerminalEnvDelta::apply_event`]. Returns `true` if a delta now
    /// exists for the session, which T015's persist scheduler uses to
    /// decide whether to reset its debounce timer.
    ///
    /// Returns `false` early (and drops the event) when no baseline has
    /// been recorded yet: a delta without a baseline reference is
    /// meaningless and must wait for the post-rc `baseline_ready: true`
    /// emit. The dropped event is logged at debug.
    pub async fn fold_event(&self, session: SessionId, event: EnvChangeEvent) -> bool {
        let mut guard = self.inner.lock().await;
        if !guard.baselines.contains_key(&session) {
            tracing::debug!(
                target: "scribe_server::env_store",
                session_id = ?session,
                added_count = event.added.len(),
                removed_count = event.removed.len(),
                "dropping env change event: no baseline recorded yet"
            );
            return false;
        }
        let delta = guard.deltas.entry(session).or_default();
        delta.apply_event(event);
        true
    }

    /// Clone the session's current working [`TerminalEnvDelta`], if any.
    /// Used by the persist scheduler (T015) to take a stable snapshot to
    /// encrypt and write to disk without holding the inner lock across I/O.
    pub async fn current_delta(&self, session: SessionId) -> Option<TerminalEnvDelta> {
        let guard = self.inner.lock().await;
        guard.deltas.get(&session).cloned()
    }

    /// Drop all in-memory state (baseline, delta, status, persist
    /// scheduler) for `session`. Called by the explicit close paths
    /// (`CloseSession`, `CloseWindow`) before they delete the on-disk
    /// envelope. Removing the scheduler entry drops its
    /// [`mpsc::UnboundedSender`], which causes the per-session
    /// [`persist_task`] to observe channel-closed on its next `recv` and
    /// exit cleanly, so a debounce that was armed but had not fired never
    /// writes; removing the delta makes a debounce that had already fired
    /// skip its write. A write already in progress is not interrupted: it
    /// finishes, finds its scheduler gone, and deletes what it wrote
    /// ([`AfterWrite::Dropped`]).
    ///
    /// A session that ends on its own is not forgotten here but retired:
    /// see [`Self::retire_session`].
    pub async fn forget_session(&self, session: SessionId) {
        self.inner.lock().await.forget(session);
    }

    /// Forget every session whose persist task writes into `window_id`'s
    /// envelope directory. `CloseWindow` forgets the sessions it closes by
    /// id; this covers the ones that ended on their own shortly before and
    /// may still be writing, whose envelopes the window sweep deletes too.
    pub async fn forget_window(&self, window_id: WindowId) {
        let mut guard = self.inner.lock().await;
        let sessions: Vec<SessionId> = guard
            .schedulers
            .iter()
            .filter(|(_, scheduler)| scheduler.window_id == window_id)
            .map(|(session, _)| *session)
            .collect();
        for session in sessions {
            guard.forget(session);
        }
    }

    /// Every session this registry holds anything for. The sweep that
    /// retires ended sessions starts from this list and only then asks the
    /// live registry: a session is recorded here only once it is live, so one
    /// that is listed and no longer live has ended.
    pub async fn tracked_sessions(&self) -> Vec<SessionId> {
        let guard = self.inner.lock().await;
        let sessions: HashSet<SessionId> = guard
            .baselines
            .keys()
            .chain(guard.deltas.keys())
            .chain(guard.statuses.keys())
            .chain(guard.schedulers.keys())
            .copied()
            .collect();
        sessions.into_iter().collect()
    }

    /// Note a disable. Whether it has to queue a sweep: `false` while an
    /// earlier one has not finished, which then covers this one too.
    pub(crate) fn claim_disable_sweep(&self) -> bool {
        self.unswept_disables.fetch_add(1, Ordering::AcqRel) == 0
    }

    /// Stop every persist timer and delete every envelope saved, for the
    /// disables noted so far.
    ///
    /// What to delete is what is stored, not what still runs: a save can land
    /// just before the permit is granted for a session that has ended since,
    /// and a window whose last shell ended keeps its envelopes for a cold
    /// restart. Everything happens under the exclusive permit, so a save made
    /// after persistence is back on waits, and is kept.
    pub(crate) async fn sweep_disabled(&self) {
        let _transition = tokio::task::unconstrained(self.persistence_transition()).await;
        let mut disables = self.unswept_disables.load(Ordering::Acquire);
        loop {
            self.delete_everything_saved().await;
            let noted = &self.unswept_disables;
            match noted.compare_exchange(disables, 0, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return,
                Err(more) => disables = more,
            }
        }
    }

    async fn delete_everything_saved(&self) {
        let sessions = self.tracked_sessions().await;
        for session_id in &sessions {
            self.drop_scheduler(*session_id).await;
        }
        let windows = self.envelopes.windows().await.unwrap_or_else(|error| {
            tracing::warn!(?error, "could not list the saved envelopes to delete");
            Vec::new()
        });
        for window_id in &windows {
            if let Err(error) = self.envelopes.delete_window(*window_id).await {
                tracing::warn!(?error, %window_id, "could not delete a window's envelopes");
            }
        }
        tracing::info!(
            sessions = sessions.len(),
            windows = windows.len(),
            "env persistence disabled; schedulers dropped and envelopes deleted"
        );
    }

    /// Flush, then forget, a session that ended on its own (its shell exited
    /// or its PTY reached EOF). Its envelope is kept for a cold restart, so
    /// a persist that is armed must still be written: the session's persist
    /// task is told to write what is pending now and to forget the session
    /// itself once that is done. A session with no persist task has nothing
    /// pending and is forgotten at once.
    pub async fn retire_session(&self, session: SessionId) {
        let mut guard = self.inner.lock().await;
        let handed_over = guard
            .schedulers
            .get(&session)
            .is_some_and(|scheduler| scheduler.tx.send(Tick::Retire).is_ok());
        if !handed_over {
            guard.forget(session);
        }
    }

    /// Set the per-session [`EnvStatusState`]. T015 / T036 are the only
    /// callers; this method is intentionally narrow so the registry
    /// remains the single source of truth.
    ///
    /// Emits a `(session, status)` tuple on the internal broadcast channel
    /// ONLY when the value actually changes (Old != New) so subscribers
    /// (T036's IPC forwarder) never see spurious transitions. A missing
    /// previous entry is treated as [`EnvStatusState::Active`] (the
    /// implicit default returned by [`Self::get_status`]) to keep the
    /// transition semantics consistent with what observers see.
    pub async fn set_status(&self, session: SessionId, status: EnvStatusState) {
        let changed = self.inner.lock().await.set_status(session, &status);
        if changed {
            // `broadcast::send` returns `Err` only when there are zero
            // subscribers — that is a no-op condition (the IPC layer just
            // hasn't subscribed yet, or has gone away). The current status
            // is recoverable from `get_status`, so a missed broadcast is
            // informational only.
            _ = self.status_tx.send((session, status));
        }
    }

    /// Get the per-session [`EnvStatusState`], defaulting to
    /// [`EnvStatusState::Active`] when no status has been explicitly set.
    /// The live wire path uses the broadcast subscription instead of this
    /// pull-style getter; the getter exists for tests.
    #[cfg(test)]
    pub async fn get_status(&self, session: SessionId) -> EnvStatusState {
        let guard = self.inner.lock().await;
        guard.statuses.get(&session).cloned().unwrap_or_default()
    }

    /// Subscribe to per-session [`EnvStatusState`] transitions. Each item is
    /// a `(session, new_state)` tuple emitted by [`Self::set_status`] only
    /// when the value changes. The IPC server spawns a single long-running
    /// task per server startup that drains this receiver and forwards
    /// every transition to the owning client as
    /// `ServerMessage::EnvStatus`. See T036 in
    /// `specs/006-persist-terminal-env/tasks.md`.
    ///
    /// Lagged receivers (`RecvError::Lagged`) should be logged and skipped
    /// — the canonical state is always retrievable via [`Self::get_status`].
    pub fn subscribe_status(&self) -> broadcast::Receiver<(SessionId, EnvStatusState)> {
        self.status_tx.subscribe()
    }

    /// Notify the per-session persist scheduler that the working delta has
    /// changed and should be sealed to disk after the [`PERSIST_DEBOUNCE`]
    /// window expires. The scheduler task is spawned lazily on first call
    /// per session; subsequent calls just send a tick which folds into
    /// "(re)arm the debounce timer", so any number of `EnvChanged` events
    /// within a single window coalesce into one disk write.
    ///
    /// `window_id` and `launch_id` are captured into the spawned task and
    /// used as the on-disk envelope coordinates
    /// (`<state_dir>/restore/env/<window_id>/<launch_id>.envz`). They must
    /// be stable for the lifetime of the session — that matches the
    /// session lifecycle: a session is bound to one `(window_id, launch_id)`
    /// pair on attach and the binding does not change until a window
    /// transfer rebinds it (via [`Self::drop_scheduler`]), the session is
    /// explicitly closed, at which point [`Self::forget_session`] tears down
    /// the task, or it ends on its own and [`Self::retire_session`] has the
    /// task finish and stop.
    ///
    /// # Concurrency
    ///
    /// The spawned task holds an [`Arc`] back into `self` so it can call
    /// [`Self::current_delta`] and [`Self::set_status`] when the timer
    /// fires. Callers MUST therefore invoke this on an `Arc<EnvStoreState>`
    /// — the server-global state holder (e.g. `AppState`) already wraps
    /// the registry in `Arc`, so existing call sites get this for free.
    pub async fn schedule_persist(
        self: &Arc<Self>,
        session: SessionId,
        window_id: WindowId,
        launch_id: String,
    ) {
        let _permit = self.saving_permit().await;
        // The hook may have passed its file gate before a disable sweep.
        if !self.last_enabled.load(Ordering::Relaxed) {
            return;
        }
        let tx = self.scheduler_for(session, window_id, launch_id).await;
        // Unbounded channel send only fails if the receiver was dropped;
        // that would mean the task already exited (e.g. forget_session
        // removed our entry concurrently). In that case the next call
        // will re-spawn lazily — drop the tick.
        _ = tx.send(Tick::Changed);
    }

    /// Tear down the persist scheduler for `session` (drops its sender so
    /// the per-session [`persist_task`] observes channel-closed on its
    /// next `recv` and exits). Idempotent: calling on a session with no
    /// scheduler is a no-op.
    ///
    /// Most callers should prefer [`Self::forget_session`], which also
    /// drops the scheduler alongside the rest of the per-session state.
    /// This method exists for paths that want to halt persistence without
    /// discarding the baseline + delta (e.g. the
    /// `terminal.env_persistence.enabled` `true → false` transition in
    /// T035, which stops timers but may keep state for an immediate
    /// re-enable).
    pub async fn drop_scheduler(&self, session: SessionId) {
        let mut guard = self.inner.lock().await;
        // Dropping the Sender closes the channel.
        guard.schedulers.remove(&session);
        guard.rehomed.remove(&session);
    }

    /// A workspace transfer moved `session` to `window`. Its persist task
    /// captured the old window at spawn, so the scheduler is dropped and the
    /// next delta is written at the new coordinates (baseline and working
    /// delta are kept). Where the session went is remembered until it has a
    /// scheduler again: a write still in flight for the window it left is
    /// taken back when it lands, unless the session is back at that window
    /// by then.
    pub async fn rehome_session(&self, session: SessionId, window: WindowId) {
        let mut guard = self.inner.lock().await;
        guard.schedulers.remove(&session);
        if guard.baselines.contains_key(&session) {
            guard.rehomed.insert(session, window);
        }
    }

    /// Hold while an envelope is written or copied, so that a disable sweep
    /// either finds it or comes first.
    pub(crate) async fn saving_permit(&self) -> RwLockReadGuard<'_, ()> {
        self.persistence.read().await
    }

    /// Hold through scheduler teardown and the whole disable sweep, so a
    /// replacement cannot persist before its window's old keys are removed.
    pub(crate) async fn persistence_transition(&self) -> RwLockWriteGuard<'_, ()> {
        self.persistence.write().await
    }

    /// Seed the cached `terminal.env_persistence.enabled` value at server
    /// startup. Called once by `main.rs` before the IPC dispatcher is
    /// running, so an immediate first `ConfigReloaded` sees a stable
    /// baseline for the transition compare.
    pub fn seed_last_enabled(&self, enabled: bool) {
        self.last_enabled.store(enabled, Ordering::Relaxed);
    }

    /// The seed comes from the startup fallback and not from the user's file.
    pub fn note_fallback_start(&self) {
        self.started_on_fallback.store(true, Ordering::Relaxed);
    }

    /// Whether the config being applied is the first one the user's file has
    /// stated since a start on the fallback. Asked once per such config.
    pub(crate) fn take_fallback_start(&self) -> bool {
        self.started_on_fallback.swap(false, Ordering::Relaxed)
    }

    /// Atomically swap the cached `enabled` value and return the previous
    /// one. Used by the `ConfigReloaded` handler (T035) to detect
    /// `false → true` and `true → false` transitions of
    /// `terminal.env_persistence.enabled` in a single read-modify-write.
    pub fn swap_last_enabled(&self, new_enabled: bool) -> bool {
        self.last_enabled.swap(new_enabled, Ordering::Relaxed)
    }

    /// Get-or-create the per-session persist-scheduler sender. Spawning the
    /// debounce task on first call is intentionally lazy so sessions that
    /// never see an env change pay no cost. Splitting this out of
    /// [`Self::schedule_persist`] keeps that caller free of the
    /// guard-lifetime gymnastics required to combine the lookup and the
    /// conditional insert in one expression.
    async fn scheduler_for(
        self: &Arc<Self>,
        session: SessionId,
        window_id: WindowId,
        launch_id: String,
    ) -> mpsc::UnboundedSender<Tick> {
        let mut guard = self.inner.lock().await;
        if let Some(existing) = guard.schedulers.get(&session) {
            return existing.tx.clone();
        }
        let (tx, rx) = mpsc::unbounded_channel::<Tick>();
        let scheduler = guard.next_scheduler;
        guard.next_scheduler = scheduler.wrapping_add(1);
        guard.rehomed.remove(&session);
        guard.schedulers.insert(session, Scheduler { id: scheduler, window_id, tx: tx.clone() });
        // Drop the guard before spawning so the spawned task cannot
        // deadlock against us if it races to acquire the lock during early
        // ticks.
        drop(guard);

        let state = Arc::clone(self);
        let target = PersistTarget { session, scheduler, window_id, launch_id };
        tokio::spawn(persist_task(state, target, rx));
        tx
    }

    /// Seal the session's current delta into its envelope. A keystore or
    /// encryption failure degrades the session's [`EnvStatusState`] and
    /// leaves any earlier envelope untouched — per FR-007 / FR-016 there is
    /// no plaintext fallback, and the file may still be the last good state.
    /// Success sets the status back to [`EnvStatusState::Active`].
    ///
    /// The write runs outside the registry lock, so the session can be
    /// closed, moved or retired while it is in flight. Returns whether
    /// `target`'s task is still the session's scheduler afterwards; when it
    /// is not, the status is left alone and the task must stop.
    async fn persist(&self, target: &PersistTarget) -> bool {
        let _enabled = self.saving_permit().await;
        let launch = LockedLaunch::lock(&target.launch_id).await;
        if !self.inner.lock().await.is_current(target) {
            return false;
        }
        let Some((mut verdict, mut landed)) = self.write_current(target, &launch).await else {
            return true;
        };
        if verdict == AfterWrite::Returned {
            let Some((second, rewritten)) = self.write_current(target, &launch).await else {
                return false;
            };
            verdict = second;
            landed |= rewritten;
        }
        match verdict {
            AfterWrite::Current => true,
            AfterWrite::Replaced | AfterWrite::Returned => false,
            AfterWrite::Dropped => {
                if landed {
                    self.withdraw(target, &launch).await;
                }
                false
            }
        }
    }

    /// Write the session's current delta at `target` and say where that left
    /// the task and whether the write landed. `None` when there is no delta:
    /// it vanished between tick and fire (baseline re-recorded, session
    /// forgotten), so there is nothing to write.
    async fn write_current(
        &self,
        target: &PersistTarget,
        launch: &LockedLaunch<'_>,
    ) -> Option<(AfterWrite, bool)> {
        let Some(delta) = self.current_delta(target.session).await else {
            tracing::debug!(
                target: "scribe_server::env_store",
                session_id = ?target.session,
                launch_id = %target.launch_id,
                "persist tick fired but no delta present; skipping write"
            );
            return None;
        };
        let written = self.envelopes.write(target.window_id, launch, &delta).await;
        let status = match &written {
            Ok(()) => EnvStatusState::Active,
            Err(error) => EnvStatusState::Degraded { reason: error.to_string() },
        };
        let verdict = self.after_write(target, status).await;
        if verdict == AfterWrite::Current {
            log_persist_outcome(target, &delta, written.as_ref().err());
        }
        Some((verdict, written.is_ok()))
    }

    /// Under one lock-hold: if `target`'s task is still the session's
    /// scheduler, record `status` (and say so to subscribers when it changed).
    /// If it is not, record nothing — a finished write must not give a status
    /// back to a session that was forgotten while it ran.
    async fn after_write(&self, target: &PersistTarget, status: EnvStatusState) -> AfterWrite {
        let mut guard = self.inner.lock().await;
        match guard.schedulers.get(&target.session) {
            Some(scheduler) if scheduler.id == target.scheduler => {}
            Some(scheduler) if scheduler.window_id == target.window_id => {
                // The write just finished may have landed on top of this
                // scheduler's; have it write the current delta again.
                _ = scheduler.tx.send(Tick::Changed);
                return AfterWrite::Replaced;
            }
            None if guard.rehomed.get(&target.session) == Some(&target.window_id) => {
                return AfterWrite::Returned;
            }
            Some(_) | None => return AfterWrite::Dropped,
        }
        let changed = guard.set_status(target.session, &status);
        drop(guard);
        if changed {
            _ = self.status_tx.send((target.session, status));
        }
        AfterWrite::Current
    }

    /// Take back an envelope whose write finished after its scheduler was
    /// dropped.
    async fn withdraw(&self, target: &PersistTarget, launch: &LockedLaunch<'_>) {
        match self.envelopes.delete(target.window_id, launch).await {
            Ok(()) => tracing::debug!(
                target: "scribe_server::env_store",
                session_id = ?target.session,
                window_id = ?target.window_id,
                launch_id = %target.launch_id,
                "removed an envelope written after its session was closed or moved"
            ),
            Err(error) => tracing::warn!(
                target: "scribe_server::env_store",
                ?error,
                session_id = ?target.session,
                window_id = ?target.window_id,
                launch_id = %target.launch_id,
                "could not remove an envelope written after its session was closed or moved"
            ),
        }
    }
}

/// What one persist task writes, and which task it is.
#[derive(Debug)]
struct PersistTarget {
    session: SessionId,
    /// This task's [`Scheduler::id`].
    scheduler: u64,
    window_id: WindowId,
    launch_id: String,
}

fn log_persist_outcome(
    target: &PersistTarget,
    delta: &TerminalEnvDelta,
    error: Option<&StoreError>,
) {
    let Some(error) = error else {
        tracing::debug!(
            target: "scribe_server::env_store",
            session_id = ?target.session,
            window_id = ?target.window_id,
            launch_id = %target.launch_id,
            added_count = delta.added.len(),
            removed_count = delta.removed.len(),
            "persisted env envelope"
        );
        return;
    };
    tracing::warn!(
        target: "scribe_server::env_store",
        ?error,
        session_id = ?target.session,
        window_id = ?target.window_id,
        launch_id = %target.launch_id,
        "env persist failed; degrading session (no plaintext fallback)"
    );
}

/// Per-session debounced persist task. Spawned by
/// [`EnvStoreState::schedule_persist`] on first use for a session; exits
/// when its [`mpsc::UnboundedReceiver`] returns `None`, which happens
/// after the matching entry is removed from `EnvStoreInner::schedulers`
/// (typically via [`EnvStoreState::forget_session`] or
/// [`EnvStoreState::drop_scheduler`]), when a write comes back to find that
/// entry gone, or after a [`Tick::Retire`].
///
/// On each [`Tick::Changed`] the task resets its debounce deadline. When the
/// deadline fires it calls [`EnvStoreState::persist`]. On [`Tick::Retire`] it
/// writes at once whatever is still armed, then forgets the session: that is
/// the flush-then-forget of a session that ended on its own.
async fn persist_task(
    state: Arc<EnvStoreState>,
    target: PersistTarget,
    mut rx: mpsc::UnboundedReceiver<Tick>,
) {
    use tokio::time::{Instant, sleep_until};

    let mut deadline: Option<Instant> = None;
    loop {
        let tick = tokio::select! {
            biased;
            tick = rx.recv() => tick,
            () = async {
                match deadline {
                    Some(d) => sleep_until(d).await,
                    None => std::future::pending::<()>().await,
                }
            }, if deadline.is_some() => {
                // Debounce fired. Clear the deadline so it does not fire
                // again until the next tick arms a new one.
                deadline = None;
                if state.persist(&target).await {
                    continue;
                }
                return;
            }
        };
        match tick {
            // (Re)arm the debounce window. Ticks before the deadline push it
            // out again, coalescing a burst into one write.
            Some(Tick::Changed) => deadline = Some(Instant::now() + PERSIST_DEBOUNCE),
            Some(Tick::Retire) => {
                if deadline.is_some() && !state.persist(&target).await {
                    return;
                }
                let mut inner = state.inner.lock().await;
                if inner.is_current(&target) {
                    inner.forget(target.session);
                }
                return;
            }
            None => {
                tracing::debug!(
                    target: "scribe_server::env_store",
                    session_id = ?target.session,
                    window_id = ?target.window_id,
                    launch_id = %target.launch_id,
                    "persist task exiting; scheduler channel closed"
                );
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::time::Instant;

    fn baseline_with(vars: &[(&str, &str)]) -> StartupBaseline {
        let mut map = BTreeMap::new();
        for (k, v) in vars {
            map.insert((*k).to_string(), (*v).to_string());
        }
        StartupBaseline { vars: map, captured_at: Instant::now() }
    }

    #[tokio::test]
    async fn record_baseline_then_fold_event_then_current_delta_roundtrip() {
        let state = EnvStoreState::default();
        let session = SessionId::new();

        // Without a baseline, events are dropped.
        let dropped = state
            .fold_event(
                session,
                EnvChangeEvent { added: vec![("FOO".into(), "bar".into())], removed: vec![] },
            )
            .await;
        assert!(!dropped, "events before baseline must be dropped");
        assert!(state.current_delta(session).await.is_none());

        // Record a baseline; fold an event; observe it in the current delta.
        state.record_baseline(session, baseline_with(&[("PATH", "/usr/bin")])).await;
        assert!(state.has_baseline(session).await);

        let applied = state
            .fold_event(
                session,
                EnvChangeEvent {
                    added: vec![("PROJECT_ROOT".into(), "/home/me".into())],
                    removed: vec!["LANG".into()],
                },
            )
            .await;
        assert!(applied, "fold_event must report a delta exists post-fold");

        let delta = state.current_delta(session).await.expect("delta should exist after fold");
        assert_eq!(delta.added.get("PROJECT_ROOT").map(String::as_str), Some("/home/me"));
        assert!(delta.removed.contains("LANG"));

        // Status defaults to Active; can be set + read back.
        assert_eq!(state.get_status(session).await, EnvStatusState::Active);
        state
            .set_status(session, EnvStatusState::Degraded { reason: "keystore unavailable".into() })
            .await;
        assert_eq!(
            state.get_status(session).await,
            EnvStatusState::Degraded { reason: "keystore unavailable".into() }
        );

        // Re-recording the baseline clears the prior delta.
        state.record_baseline(session, baseline_with(&[("PATH", "/usr/local/bin")])).await;
        assert!(state.current_delta(session).await.is_none());

        // forget_session removes everything.
        state.forget_session(session).await;
        assert!(!state.has_baseline(session).await);
        assert_eq!(state.get_status(session).await, EnvStatusState::Active);
    }
}

#[cfg(test)]
mod tests_persist {
    use super::*;
    use scribe_common::ids::WindowId;
    use std::sync::Arc;

    /// Verifies the per-session debounce-coalescing invariant: many rapid
    /// `schedule_persist` calls for the same session must produce exactly
    /// one scheduler entry (and therefore one spawned [`persist_task`]),
    /// not one per tick. We do NOT wait for the 100 ms debounce to fire
    /// here — that would require a working keystore + filesystem, which
    /// is the integration-test domain. T029's "exactly one disk write per
    /// debounce window" assertion is satisfied by this single-entry
    /// invariant because the spawned task is the only path through which
    /// `write_locked_envelope` is called.
    #[tokio::test(flavor = "current_thread")]
    async fn schedule_is_idempotent_per_session() {
        let state = Arc::new(EnvStoreState::default());
        state.seed_last_enabled(true);
        let session = SessionId::new();
        let window = WindowId::new();

        for _ in 0..10 {
            state.schedule_persist(session, window, "launch-1".to_string()).await;
        }

        let guard = state.inner.lock().await;
        assert_eq!(
            guard.schedulers.len(),
            1,
            "expected exactly one scheduler entry across 10 ticks"
        );
        assert!(
            guard.schedulers.contains_key(&session),
            "scheduler entry should be keyed by the session id we sent ticks for"
        );
    }

    /// `drop_scheduler` should remove the per-session entry so the
    /// underlying task observes channel-closed and exits.
    #[tokio::test(flavor = "current_thread")]
    async fn drop_scheduler_removes_entry() {
        let state = Arc::new(EnvStoreState::default());
        state.seed_last_enabled(true);
        let session = SessionId::new();
        let window = WindowId::new();

        state.schedule_persist(session, window, "launch-1".to_string()).await;
        {
            let guard = state.inner.lock().await;
            assert_eq!(guard.schedulers.len(), 1);
        }

        state.drop_scheduler(session).await;
        let guard = state.inner.lock().await;
        assert!(guard.schedulers.is_empty(), "drop_scheduler should remove the per-session sender");
    }

    /// `forget_session` should also tear down the scheduler entry, not
    /// just baseline/delta/status.
    #[tokio::test(flavor = "current_thread")]
    async fn forget_session_also_drops_scheduler() {
        let state = Arc::new(EnvStoreState::default());
        state.seed_last_enabled(true);
        let session = SessionId::new();
        let window = WindowId::new();

        state.schedule_persist(session, window, "launch-1".to_string()).await;
        state.forget_session(session).await;

        let guard = state.inner.lock().await;
        assert!(
            guard.schedulers.is_empty(),
            "forget_session should drop the per-session scheduler"
        );
    }

    /// A session forgotten while its debounce is armed must never be
    /// persisted: the close path deletes the on-disk envelope right after,
    /// and a write that fired later would put it back. The persist task has
    /// to exit instead of firing, and nothing may be left in memory for a
    /// later tick to persist.
    ///
    /// The clock is paused so the armed debounce cannot fire on its own
    /// (which would reach the real keystore); the task releasing its `Arc`
    /// on the store is the observable proof that it exited.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn forgetting_a_session_stops_its_armed_persist_task() {
        let state = Arc::new(EnvStoreState::default());
        state.seed_last_enabled(true);
        let session = SessionId::new();
        let baseline = StartupBaseline {
            vars: std::collections::BTreeMap::new(),
            captured_at: std::time::Instant::now(),
        };
        state.record_baseline(session, baseline).await;
        let change = EnvChangeEvent { added: vec![("FOO".into(), "bar".into())], removed: vec![] };
        assert!(state.fold_event(session, change).await);
        state.schedule_persist(session, WindowId::new(), "launch-1".to_string()).await;

        // Let the task take the tick and arm its debounce.
        tokio::task::yield_now().await;
        assert_eq!(Arc::strong_count(&state), 2, "the persist task holds the store while armed");

        state.forget_session(session).await;
        // Give the task turns to observe the closed channel.
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        assert_eq!(Arc::strong_count(&state), 1, "a forgotten session's persist task must exit");

        let guard = state.inner.lock().await;
        assert!(guard.baselines.is_empty(), "baseline must be dropped");
        assert!(guard.deltas.is_empty(), "delta must be dropped");
        assert!(guard.statuses.is_empty(), "status must be dropped");
        assert!(guard.schedulers.is_empty(), "scheduler must be dropped");
    }
}

/// The two residual ways a session's env state could outlive it, or its
/// envelope come back after a close, driven against an in-memory store so
/// the debounce can fire without a state directory or a keyring.
#[cfg(test)]
pub(crate) mod tests_lifecycle {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex as SyncMutex;
    use tokio::sync::Semaphore;

    /// Envelopes kept in memory. A write waits for a permit, so a test can
    /// hold one "in flight" for as long as it likes.
    #[derive(Debug)]
    struct MemoryEnvelopes {
        kept: SyncMutex<HashMap<(WindowId, String), TerminalEnvDelta>>,
        writes_allowed: Semaphore,
        keys: SyncMutex<HashSet<(WindowId, String)>>,
        key_delete_allowed: Semaphore,
        writes_started: SyncMutex<u32>,
        deletes: SyncMutex<u32>,
    }

    impl MemoryEnvelopes {
        fn new(writes_allowed: usize) -> Arc<Self> {
            Arc::new(Self {
                kept: SyncMutex::default(),
                writes_allowed: Semaphore::new(writes_allowed),
                keys: SyncMutex::default(),
                key_delete_allowed: Semaphore::new(1),
                writes_started: SyncMutex::default(),
                deletes: SyncMutex::default(),
            })
        }

        fn envelope(&self, window_id: WindowId, launch_id: &str) -> Option<TerminalEnvDelta> {
            let key = (window_id, launch_id.to_owned());
            if !self.keys.lock().unwrap().contains(&key) {
                return None;
            }
            self.kept.lock().unwrap().get(&key).cloned()
        }

        fn writes_started(&self) -> u32 {
            *self.writes_started.lock().unwrap()
        }
    }

    impl EnvelopeStore for MemoryEnvelopes {
        fn windows(&self) -> StoreFuture<'_, Vec<WindowId>> {
            let windows = self.kept.lock().unwrap().keys().map(|(window, _)| *window).collect();
            Box::pin(std::future::ready(Ok(windows)))
        }

        fn write<'a>(
            &'a self,
            window_id: WindowId,
            launch: &'a LockedLaunch<'_>,
            delta: &'a TerminalEnvDelta,
        ) -> StoreFuture<'a> {
            Box::pin(async move {
                *self.writes_started.lock().unwrap() += 1;
                self.writes_allowed.acquire().await.expect("semaphore open").forget();
                let key = (window_id, launch.id.to_owned());
                self.keys.lock().unwrap().insert(key.clone());
                self.kept.lock().unwrap().insert(key, delta.clone());
                Ok(())
            })
        }

        fn delete<'a>(
            &'a self,
            window_id: WindowId,
            launch: &'a LockedLaunch<'_>,
        ) -> StoreFuture<'a> {
            Box::pin(async move {
                *self.deletes.lock().unwrap() += 1;
                let key = (window_id, launch.id.to_owned());
                self.kept.lock().unwrap().remove(&key);
                let _permit = self.key_delete_allowed.acquire().await.unwrap();
                self.keys.lock().unwrap().remove(&key);
                Ok(())
            })
        }

        fn delete_window(&self, window_id: WindowId) -> StoreFuture<'_> {
            Box::pin(async move {
                let _permit = self.key_delete_allowed.acquire().await.unwrap();
                self.kept.lock().unwrap().retain(|(window, _), _| *window != window_id);
                self.keys.lock().unwrap().retain(|(window, _)| *window != window_id);
                Ok(())
            })
        }
    }

    pub struct Rig {
        pub state: Arc<EnvStoreState>,
        envelopes: Arc<MemoryEnvelopes>,
        pub session: SessionId,
        window: WindowId,
        launch: String,
    }

    impl Rig {
        /// A session with a baseline, over a store that lets `writes_allowed`
        /// writes through before the next one waits.
        async fn new(writes_allowed: usize) -> Self {
            let envelopes = MemoryEnvelopes::new(writes_allowed);
            let store: Arc<dyn EnvelopeStore> = Arc::clone(&envelopes) as Arc<dyn EnvelopeStore>;
            let state = Arc::new(EnvStoreState::with_envelopes(store));
            state.seed_last_enabled(true);
            let session = SessionId::new();
            let baseline =
                StartupBaseline { vars: BTreeMap::new(), captured_at: std::time::Instant::now() };
            state.record_baseline(session, baseline).await;
            Self {
                state,
                envelopes,
                session,
                window: WindowId::new(),
                launch: scribe_common::ids::new_launch_id(),
            }
        }

        /// One exported variable changes and its persist is scheduled.
        pub async fn export(&self, name: &str, value: &str) {
            let change =
                EnvChangeEvent { added: vec![(name.into(), value.into())], removed: vec![] };
            assert!(self.state.fold_event(self.session, change).await);
            self.state.schedule_persist(self.session, self.window, self.launch.clone()).await;
        }

        pub fn saved(&self, name: &str) -> Option<String> {
            self.envelopes.envelope(self.window, &self.launch)?.added.get(name).cloned()
        }

        /// Whether the session's persist task has ended: it holds the only
        /// other reference to the registry.
        fn task_ended(&self) -> bool {
            Arc::strong_count(&self.state) == 1
        }

        async fn nothing_left_in_memory(&self) -> bool {
            self.state.tracked_sessions().await.is_empty()
        }
    }

    /// Let spawned tasks run until they are all waiting, without moving the
    /// paused clock.
    async fn settle() {
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
    }

    /// A session that ended on its own keeps its envelope, so the change that
    /// was still inside its debounce must be written before the session is
    /// forgotten, not dropped with it.
    // @lat: [[test#Test Harness#Env Store Session Lifecycle]]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_session_that_ended_is_written_out_and_then_forgotten() {
        let rig = Rig::new(8).await;
        rig.export("PROJECT_ROOT", "/home/me").await;
        settle().await;
        assert_eq!(rig.saved("PROJECT_ROOT"), None, "the debounce has not fired yet");

        rig.state.retire_session(rig.session).await;
        settle().await;

        assert_eq!(rig.saved("PROJECT_ROOT").as_deref(), Some("/home/me"));
        assert!(rig.task_ended() && rig.nothing_left_in_memory().await);
        assert_eq!(*rig.envelopes.deletes.lock().unwrap(), 0, "the envelope is kept");
    }

    /// Retiring is also what stops the leak for the common case: a session
    /// that has nothing pending, or never changed its environment at all.
    // @lat: [[test#Test Harness#Env Store Session Lifecycle]]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_session_with_nothing_pending_is_forgotten_without_a_write() {
        let quiet = Rig::new(8).await;
        quiet.state.retire_session(quiet.session).await;
        assert!(quiet.nothing_left_in_memory().await);
        assert_eq!(quiet.envelopes.writes_started(), 0);

        let saved = Rig::new(8).await;
        saved.export("EDITOR", "vi").await;
        tokio::time::sleep(PERSIST_DEBOUNCE * 2).await;
        assert_eq!(saved.envelopes.writes_started(), 1);
        saved.state.retire_session(saved.session).await;
        settle().await;
        assert_eq!(
            saved.envelopes.writes_started(),
            1,
            "nothing was armed, so nothing is rewritten"
        );
        assert_eq!(saved.saved("EDITOR").as_deref(), Some("vi"));
        assert!(saved.task_ended() && saved.nothing_left_in_memory().await);
    }

    /// The close path forgets the session and then deletes its envelope. A
    /// write that was already in flight finishes after that delete and puts
    /// the envelope back; the task has to notice and take it away again, and
    /// must not hand the forgotten session a status.
    // @lat: [[test#Test Harness#Env Store Session Lifecycle]]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_write_that_outlives_a_close_does_not_bring_the_envelope_back() {
        let rig = Rig::new(0).await;
        rig.export("TOKEN", "secret").await;
        tokio::time::sleep(PERSIST_DEBOUNCE * 2).await;
        assert_eq!(rig.envelopes.writes_started(), 1, "the write is in flight");

        // CloseSession: forget, then delete.
        rig.state.forget_session(rig.session).await;
        assert!(rig.nothing_left_in_memory().await);
        rig.envelopes.writes_allowed.add_permits(1);
        let launch = LockedLaunch::lock(&rig.launch).await;
        rig.envelopes.delete(rig.window, &launch).await.expect("close deletes the envelope");
        settle().await;

        assert_eq!(rig.saved("TOKEN"), None, "a closed session's envelope came back");
        assert_eq!(*rig.envelopes.deletes.lock().unwrap(), 2);
        assert!(rig.task_ended());
        assert!(rig.nothing_left_in_memory().await, "the late write gave the session a status");
    }

    /// The same late write when the session was not closed: the envelope
    /// stands and the session's status is recorded.
    // @lat: [[test#Test Harness#Env Store Session Lifecycle]]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_write_for_a_session_that_is_still_there_stands() {
        let rig = Rig::new(0).await;
        let mut statuses = rig.state.subscribe_status();
        rig.state
            .set_status(rig.session, EnvStatusState::Degraded { reason: "locked".into() })
            .await;
        rig.export("TOKEN", "secret").await;
        tokio::time::sleep(PERSIST_DEBOUNCE * 2).await;
        rig.envelopes.writes_allowed.add_permits(1);
        settle().await;

        assert_eq!(rig.saved("TOKEN").as_deref(), Some("secret"));
        assert_eq!(rig.state.get_status(rig.session).await, EnvStatusState::Active);
        assert!(matches!(statuses.recv().await, Ok((_, EnvStatusState::Degraded { .. }))));
        assert!(matches!(statuses.recv().await, Ok((_, EnvStatusState::Active))));
        assert!(!rig.task_ended(), "the task waits for the next change");
    }

    /// A workspace transfer drops the scheduler and deletes the envelope at
    /// the window the session left; a late write there is taken away too. The
    /// session's state is kept, and its next change is written at the new
    /// window.
    // @lat: [[test#Test Harness#Env Store Session Lifecycle]]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_write_that_outlives_a_move_is_removed_from_the_window_it_left() {
        let rig = Rig::new(0).await;
        rig.export("TOKEN", "secret").await;
        tokio::time::sleep(PERSIST_DEBOUNCE * 2).await;

        let moved_to = WindowId::new();
        rig.state.rehome_session(rig.session, moved_to).await;
        rig.envelopes.writes_allowed.add_permits(8);
        settle().await;
        assert_eq!(rig.saved("TOKEN"), None, "the window the session left kept an envelope");

        rig.state.schedule_persist(rig.session, moved_to, rig.launch.clone()).await;
        tokio::time::sleep(PERSIST_DEBOUNCE * 2).await;
        let at_new_window = rig.envelopes.envelope(moved_to, &rig.launch).expect("written again");
        assert_eq!(at_new_window.added.get("TOKEN").map(String::as_str), Some("secret"));
    }

    /// The workspace moves to another window and back while a write for the
    /// first window is stuck in the keystore, and the environment does not
    /// change in between, so no scheduler exists when the write lands. The
    /// envelope is at coordinates the session owns again: deleting it would
    /// leave the session with nothing to restore from until its next export.
    // @lat: [[test#Test Harness#Env Store Session Lifecycle]]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_write_that_outlives_a_move_away_and_back_keeps_the_envelope() {
        let rig = Rig::new(0).await;
        rig.export("TOKEN", "secret").await;
        tokio::time::sleep(PERSIST_DEBOUNCE * 2).await;
        assert_eq!(rig.envelopes.writes_started(), 1, "the write is in flight");

        rig.state.rehome_session(rig.session, WindowId::new()).await;
        rig.state.rehome_session(rig.session, rig.window).await;
        rig.envelopes.writes_allowed.add_permits(8);
        settle().await;

        assert_eq!(rig.saved("TOKEN").as_deref(), Some("secret"));
        assert_eq!(*rig.envelopes.deletes.lock().unwrap(), 0, "the session's envelope was deleted");
        assert_eq!(rig.envelopes.writes_started(), 2, "the current delta is written over it");
        assert!(rig.task_ended());
        assert!(rig.state.has_baseline(rig.session).await);
    }

    /// Persistence switched off and on again while a write was in flight:
    /// the scheduler that replaced the old one writes the same envelope. The
    /// old write must not delete it, and the newest delta must end up saved.
    // @lat: [[test#Test Harness#Env Store Session Lifecycle]]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_late_write_does_not_delete_the_envelope_of_the_scheduler_that_replaced_it() {
        let rig = Rig::new(0).await;
        rig.export("STAGE", "old").await;
        tokio::time::sleep(PERSIST_DEBOUNCE * 2).await;
        assert_eq!(rig.envelopes.writes_started(), 1);

        rig.state.drop_scheduler(rig.session).await;
        rig.export("STAGE", "new").await;
        rig.envelopes.writes_allowed.add_permits(8);
        tokio::time::sleep(PERSIST_DEBOUNCE * 4).await;

        assert_eq!(rig.saved("STAGE").as_deref(), Some("new"));
        assert_eq!(*rig.envelopes.deletes.lock().unwrap(), 0);
    }

    /// The stale task has already unlinked its file but still owes a DEK delete.
    /// The replacement's final (retirement) save must keep both file and key.
    // @lat: [[test#Test Harness#Env Store Session Lifecycle]]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_replacement_save_waits_for_the_old_key_delete() {
        let rig = Rig::new(0).await;
        let held = rig.envelopes.key_delete_allowed.acquire().await.unwrap();
        rig.export("STAGE", "old").await;
        tokio::time::sleep(PERSIST_DEBOUNCE * 2).await;
        assert_eq!(rig.envelopes.writes_started(), 1);

        rig.state.drop_scheduler(rig.session).await;
        rig.envelopes.writes_allowed.add_permits(2);
        settle().await;
        assert_eq!(*rig.envelopes.deletes.lock().unwrap(), 1);
        rig.export("STAGE", "new").await;
        rig.state.retire_session(rig.session).await;
        settle().await;
        assert_eq!(rig.envelopes.writes_started(), 1, "old key removal still in flight");

        drop(held);
        settle().await;
        assert_eq!(rig.saved("STAGE").as_deref(), Some("new"));
        assert!(rig.task_ended() && rig.nothing_left_in_memory().await);
    }

    // @lat: [[test#Test Harness#Env Store Session Lifecycle]]
    #[tokio::test(start_paused = true)]
    async fn a_hook_queued_behind_disable_cannot_recreate_the_envelope() {
        let rig = Rig::new(1).await;
        let sweep = rig.state.persistence_transition().await;
        let hook = rig.export("STAGE", "late");
        tokio::pin!(hook);
        assert!(futures_util::poll!(&mut hook).is_pending());
        assert!(rig.state.swap_last_enabled(false));
        rig.state.drop_scheduler(rig.session).await;
        drop(sweep);
        hook.await;
        tokio::time::sleep(PERSIST_DEBOUNCE * 2).await;
        assert_eq!(rig.envelopes.writes_started(), 0, "a stale hook saved after disable");
        assert!(rig.task_ended());
    }

    /// A session whose first save waits in the keystore until the returned
    /// call lets it and every later save through.
    pub async fn stalled_first_save() -> (Rig, impl FnOnce()) {
        let rig = Rig::new(0).await;
        rig.export("STAGE", "first").await;
        tokio::time::sleep(PERSIST_DEBOUNCE * 2).await;
        assert_eq!(rig.envelopes.writes_started(), 1);
        let envelopes = Arc::clone(&rig.envelopes);
        (rig, move || envelopes.writes_allowed.add_permits(8))
    }

    /// Switching persistence off holds the transition while it deletes every
    /// envelope. Neither a persist that was armed nor a scheduler created for
    /// a re-enable may save before the sweep is over.
    // @lat: [[test#Test Harness#Env Store Session Lifecycle]]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn nothing_is_saved_until_a_disable_sweep_is_over() {
        let rig = Rig::new(8).await;
        rig.export("STAGE", "old").await;
        let sweep = rig.state.persistence_transition().await;
        tokio::time::sleep(PERSIST_DEBOUNCE * 2).await;
        rig.state.drop_scheduler(rig.session).await;
        let replacement = tokio::time::timeout(PERSIST_DEBOUNCE, rig.export("STAGE", "new")).await;
        assert!(replacement.is_err(), "a scheduler was created during the sweep");
        assert_eq!(rig.envelopes.writes_started(), 0);

        drop(sweep);
        rig.export("STAGE", "new").await;
        tokio::time::sleep(PERSIST_DEBOUNCE * 2).await;
        assert_eq!(rig.saved("STAGE").as_deref(), Some("new"));
        assert_eq!(rig.envelopes.writes_started(), 1, "the disarmed persist wrote after the sweep");
    }

    /// A disable deletes what is stored, also for a window nothing runs in any
    /// more. One that comes while a sweep is at work, after an envelope was
    /// moved to a window the sweep had not listed, sends the sweep round again.
    // @lat: [[test#Test Harness#Env Store Session Lifecycle]]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_disable_deletes_every_envelope_there_is() {
        let rig = Rig::new(8).await;
        rig.export("STAGE", "kept for a cold restart").await;
        tokio::time::sleep(PERSIST_DEBOUNCE * 2).await;
        rig.state.retire_session(rig.session).await;
        settle().await;
        assert!(rig.saved("STAGE").is_some() && rig.nothing_left_in_memory().await);

        let busy = rig.envelopes.key_delete_allowed.acquire().await.unwrap();
        assert!(rig.state.claim_disable_sweep());
        let state = Arc::clone(&rig.state);
        let sweep = tokio::spawn(async move { state.sweep_disabled().await });
        settle().await;
        let moved = (WindowId::new(), rig.launch.clone());
        rig.envelopes.keys.lock().unwrap().insert(moved.clone());
        rig.envelopes.kept.lock().unwrap().insert(moved, TerminalEnvDelta::default());
        assert!(!rig.state.claim_disable_sweep(), "the running sweep answers for this one");
        drop(busy);
        sweep.await.unwrap();

        assert!(rig.envelopes.kept.lock().unwrap().is_empty(), "an envelope outlived the disable");
        assert!(rig.state.claim_disable_sweep(), "the next disable has to queue its own");
    }

    /// `CloseWindow` sweeps the window's whole envelope directory, including
    /// the envelopes of sessions that ended on their own a moment earlier.
    // @lat: [[test#Test Harness#Env Store Session Lifecycle]]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn closing_a_window_forgets_the_sessions_still_writing_into_it() {
        let rig = Rig::new(0).await;
        let elsewhere = SessionId::new();
        let other_window = WindowId::new();
        rig.export("TOKEN", "secret").await;
        rig.state.schedule_persist(elsewhere, other_window, "launch-2".to_owned()).await;
        tokio::time::sleep(PERSIST_DEBOUNCE * 2).await;

        rig.state.forget_window(rig.window).await;
        assert_eq!(rig.state.tracked_sessions().await, [elsewhere]);

        rig.envelopes.writes_allowed.add_permits(8);
        settle().await;
        assert_eq!(rig.saved("TOKEN"), None);
    }
}
