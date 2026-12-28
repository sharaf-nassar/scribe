//! Per-session exit funnel and PTY-reader cancellation (spec 017 US1-3).
//!
//! A session's PTY master fd is duplicated three ways — the reader's
//! `AsyncPtyFd`, the resize fd, and the `alacritty_terminal::tty::Pty` parked
//! on the `LiveSession` — so dropping any single one of them never delivers
//! EOF to the reader. A child that ignores SIGHUP (`trap '' HUP; sleep inf`)
//! therefore leaves the reader parked on a `read()` that can never complete,
//! and with its `JoinHandle` discarded teardown could neither stop nor bound
//! it.
//!
//! [`SessionExitGate`] closes both halves. It carries the reader's
//! cancellation signal plus its retained `JoinHandle`, and it owns the
//! compare-and-swap that elects exactly one exit path to publish
//! `SessionExited` and unwire the session. Every path that can end a session —
//! the reader's EOF/read error, an explicit `CloseSession`/`CloseWindow`, and
//! the child-exit watcher — arbitrates through that CAS, so no interleaving
//! can double-emit and none can leave the session unfinalized.
//!
//! # Close protocol and lock order (spec 017 US1-1)
//!
//! Every explicit close runs the same three steps, in this order:
//!
//! 1. **Commit.** Acquire `live_sessions`, `window_shares` and `workspace_manager`
//!    in order. Validate the closer and remove the registry and workspace
//!    entries together, retaining the `PtyGuard` and exit gate for teardown.
//! 2. **Release.** Drop all guards before notifying disconnected peers,
//!    waiting for storage, signalling the child or reaping it.
//! 3. **Cancel, tear down, join.** Raise [`SessionExitGate::cancel`], hand the
//!    `Pty` to the blocking pool via `PtyGuard::teardown`, then wait for the
//!    reader with [`SessionExitGate::join_reader_by`], bounded by
//!    [`READER_JOIN_TIMEOUT`]. On expiry the handle is dropped and the task is
//!    left running, so a wedged reader delays nothing beyond the bound.
//!
//! The join **must** hold no lock: a reader on its way out takes the
//! `live_sessions` and then the `workspace_manager` write guards inside the
//! exit finalizer, so joining under either one would stall for the whole
//! bound. It is also the last step of a close, so that stall can only ever
//! delay the exit notification — the session is already unwired from the
//! registry and the workspace by the time it runs, and a session that has
//! left the registry is one no connection is attached to.
//!
//! Paths that need a workspace read first release it before they touch
//! the live registry, so the guards never overlap in the opposite direction.
//!
//! Process exit is deliberately outside this protocol. A handoff must not
//! cancel readers on its way out: cancellation drives the funnel, and the
//! funnel would publish `SessionExited` for sessions that are being handed to
//! the incoming server alive.
//!
//! # Reader pause for handoff
//!
//! A handoff instead *pauses* readers, which is reversible and never touches
//! the funnel. The master fds it passes share one open file description with
//! the ones this process keeps, so any byte this process reads after a
//! session's snapshot is a byte the successor never sees. [`ReaderPause`]
//! raises a pause on every gate; each reader takes the output that is
//! already arriving, parks between chunks without issuing another `read()`,
//! acknowledges, and stays parked until it is resumed (the handoff failed and
//! this server keeps serving) or the process exits (the handoff succeeded).
//! Unread output waits in the kernel's PTY buffer for whichever server reads
//! next, so for as long as the pause lasts no pane shows new output.
//!
//! A parked reader does not write to its PTY either. The terminal-query
//! answers it still owes the program are held until a resume, because after
//! the successor acknowledges, the PTY is the successor's to write to.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use scribe_common::ids::WindowId;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::ipc_server::ParticipantId;

/// How long a close path waits for a cancelled reader before it detaches the
/// task and moves on (spec 017, Q7).
///
/// The reader normally observes cancellation on its next loop turn, so this
/// only bites when it is wedged somewhere the cancel cannot reach — a sink
/// whose participant stopped draining, or a `Term` lock held by a long
/// snapshot. Detaching there is strictly better than inheriting the stall:
/// the session is already unwired, and the task holds nothing the close needs.
pub const READER_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Outcome of a bounded reader join, for the caller to log.
#[derive(Debug)]
pub enum ReaderJoin {
    /// The reader task ended inside the bound.
    Joined,
    /// No handle to join: the reader already ended and an earlier close took
    /// it, or this close beat [`SessionExitGate::set_reader`] to the gate.
    Absent,
    /// The reader task panicked or was aborted.
    Failed(tokio::task::JoinError),
    /// The bound expired. The handle was dropped and the task left running.
    Detached,
    /// The join was requested from the reader task itself, which can never
    /// complete. Refused instead of parked; the handle stays on the gate.
    SelfJoin,
}

/// Shared exit state for one session, held by the `LiveSession` and by its PTY
/// reader task so close paths, the reader, and the child-exit watcher all
/// arbitrate through the same gate.
#[derive(Debug)]
pub struct SessionExitGate {
    /// Cancellation signal for the reader task. A `watch` channel rather than
    /// a one-shot: the reader re-awaits it on every loop turn, and a receiver
    /// created before the flag flips still observes the flip.
    cancel_tx: watch::Sender<bool>,
    /// Winner-takes-all gate for the exit funnel.
    finalized: AtomicBool,
    /// The window an explicit close took the session out of, and who was in
    /// it then. Whoever wins the funnel, often the reader that close
    /// cancelled, tells those of them still in the window.
    owed_exit: OnceLock<(WindowId, Vec<ParticipantId>)>,
    /// Set once a child-exit watcher owns this session's exit status. While
    /// set, the reader yields the funnel to it whenever the master stream
    /// ends: that only proves every slave fd closed, which a live child can do
    /// on its own, so the watcher — not the reader — holds the authoritative
    /// status. Handoff-inherited sessions never arm one and keep that path
    /// with `exit_code: None`.
    watcher_armed: AtomicBool,
    /// Raised when the reader loop ends, for whatever reason. The child-exit
    /// watcher waits on it so the PTY finishes draining before `SessionExited`
    /// goes out, keeping a dying session's last bytes ahead of its exit frame.
    reader_done: watch::Sender<bool>,
    /// The reader task's handle, retained so teardown can join it instead of
    /// detaching an unbounded task.
    reader: Mutex<Option<JoinHandle<()>>>,
    /// Reversible pause request for the reader task, raised by a handoff and
    /// lowered if that handoff fails. Independent of `cancel_tx`: a paused
    /// reader is not ending and must never reach the exit funnel.
    pause_tx: watch::Sender<bool>,
    /// The reader's acknowledgement that it is parked: it issues no reads and
    /// writes no terminal-query answers. Only the reader task writes it.
    parked: watch::Sender<bool>,
    /// Set when a handoff gave up waiting for this reader to park and went on
    /// to snapshot without it. From then on anything the reader takes off the
    /// PTY is lost to the successor, so it must park the moment it can instead
    /// of settling first. Cleared when the pause is lifted or raised afresh.
    /// A `watch` so that a reader already inside its settle is woken by it.
    wait_abandoned: watch::Sender<bool>,
}

impl Default for SessionExitGate {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionExitGate {
    pub fn new() -> Self {
        let (cancel_tx, _cancel_rx) = watch::channel(false);
        let (reader_done, _reader_done_rx) = watch::channel(false);
        let (pause_tx, _pause_rx) = watch::channel(false);
        let (parked, _parked_rx) = watch::channel(false);
        let (wait_abandoned, _wait_abandoned_rx) = watch::channel(false);
        Self {
            cancel_tx,
            finalized: AtomicBool::new(false),
            owed_exit: OnceLock::new(),
            watcher_armed: AtomicBool::new(false),
            reader_done,
            reader: Mutex::new(None),
            pause_tx,
            parked,
            wait_abandoned,
        }
    }

    /// Subscribe a reader task to this gate's cancellation signal.
    pub fn subscribe(&self) -> CancelWaiter {
        CancelWaiter { rx: self.cancel_tx.subscribe() }
    }

    /// Record the window an explicit close is taking the session out of and
    /// the participants of it the exit notice is owed to.
    pub fn note_owed_exit(&self, window: WindowId, participants: Vec<ParticipantId>) {
        self.owed_exit.get_or_init(|| (window, participants));
    }

    pub fn owed_exit(&self) -> Option<&(WindowId, Vec<ParticipantId>)> {
        self.owed_exit.get()
    }

    /// Ask the reader task to stop. Idempotent, never blocks, and safe to call
    /// after the reader has already exited.
    pub fn cancel(&self) {
        self.cancel_tx.send_replace(true);
    }

    /// Whether cancellation has been raised on this session.
    pub fn is_cancelled(&self) -> bool {
        *self.cancel_tx.borrow()
    }

    /// Subscribe a reader task to this gate's pause signal.
    pub fn subscribe_pause(&self) -> PauseWaiter {
        PauseWaiter { rx: self.pause_tx.subscribe() }
    }

    /// Ask the reader task to stop reading until [`Self::resume`]. Idempotent,
    /// never blocks, and harmless once the reader has exited. Callers go
    /// through [`ReaderPause`], which guarantees the matching resume.
    fn request_pause(&self) {
        // Only when the request actually goes up: a later pass over a gate
        // that is already paused (`ReaderPause::cover` never does this, but
        // nothing here should depend on that) must not forgive a straggler.
        if !self.is_pause_requested() {
            self.wait_abandoned.send_replace(false);
        }
        self.pause_tx.send_replace(true);
    }

    /// Let a paused reader read again. Idempotent and never blocks.
    fn resume(&self) {
        self.wait_abandoned.send_replace(false);
        self.pause_tx.send_replace(false);
    }

    /// Tell even a reader still inside a pending read to skip its settle.
    pub(crate) fn abandon_pause_wait(&self) {
        self.wait_abandoned.send_replace(true);
    }

    /// Whether the handoff that raised the current pause has stopped waiting
    /// for this reader and snapshotted without it.
    ///
    /// The reader checks this before every settle read. A straggler that
    /// kept settling would read up to the settle cap past its own snapshot,
    /// all of it lost, and one that came unstuck after the successor's ACK
    /// would be reading a PTY the successor is already reading.
    pub fn is_pause_wait_abandoned(&self) -> bool {
        *self.wait_abandoned.borrow()
    }

    /// Resolve once the handoff has stopped waiting for this reader,
    /// immediately if it already has.
    ///
    /// The reader races this against everything it does during a settle, so
    /// that being given up on ends the settle at once instead of at its next
    /// look at [`Self::is_pause_wait_abandoned`].
    pub async fn pause_wait_abandoned(&self) {
        let mut rx = self.wait_abandoned.subscribe();
        // `Err` needs the sender gone, which the reader's own hold on the
        // gate rules out. Pend rather than resolve if it somehow happens: a
        // resolved arm with nothing abandoned would cut every settle short.
        if rx.wait_for(|flag| *flag).await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// Whether a pause is currently requested on this session.
    pub fn is_pause_requested(&self) -> bool {
        *self.pause_tx.borrow()
    }

    /// Resolve once no pause is requested on this session, immediately if
    /// none is. Never resolves for a pause that was committed.
    pub async fn pause_lifted(&self) {
        let mut rx = self.pause_tx.subscribe();
        // `Err` needs the sender gone, which the caller's own hold on the gate
        // rules out; resolve either way rather than waiting on nothing.
        let _lifted = rx.wait_for(|flag| !*flag).await.is_ok();
    }

    /// Resolve once a pause is requested on this session, immediately if one
    /// already is.
    pub async fn pause_raised(&self) {
        let mut rx = self.pause_tx.subscribe();
        // The same impossible `Err` pends here: nothing can raise a pause on
        // a gate without a sender.
        if rx.wait_for(|flag| *flag).await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// Record whether the reader task is parked. Called only by the reader:
    /// `true` once it has stopped reading and writing the PTY for a requested
    /// pause, `false` as it leaves the park.
    pub fn set_reader_parked(&self, parked: bool) {
        self.parked.send_replace(parked);
    }

    /// Whether the reader has acknowledged a pause and is parked.
    pub fn is_reader_parked(&self) -> bool {
        *self.parked.borrow()
    }

    /// Resolve once this session's reader can issue no further read: it has
    /// acknowledged a pause, or its loop has ended.
    ///
    /// An acknowledgement left over from an earlier pause is still sound. A
    /// reader leaving the park re-checks the request before its next read,
    /// and one that has parked does not settle again until it has itself seen
    /// the pause lifted, so with the request raised it parks again without
    /// having read anything. That second half is the reader's to keep; see
    /// `PauseSettle::Spent` in `ipc_server`.
    async fn reader_quiesced(&self) {
        let mut parked = self.parked.subscribe();
        let mut done = self.reader_done.subscribe();
        // `Err` needs every sender gone, which cannot happen while the caller
        // holds the gate; resolve either way rather than waiting on nothing.
        tokio::select! {
            _ = parked.wait_for(|flag| *flag) => {}
            _ = done.wait_for(|flag| *flag) => {}
        }
    }

    /// Retain the reader task's handle so teardown can join it.
    ///
    /// A close that lands in the window between the registry insert and this
    /// call takes `None` and detaches instead; it has already cancelled the
    /// gate, so the reader still terminates on its own.
    pub fn set_reader(&self, handle: JoinHandle<()>) {
        *self.lock_reader() = Some(handle);
    }

    /// Take the reader's handle for a bounded join. Returns `None` when the
    /// handle was already taken or was never stored.
    pub fn take_reader(&self) -> Option<JoinHandle<()>> {
        self.lock_reader().take()
    }

    /// Wait for the reader task to end, giving up at `deadline`.
    ///
    /// Step 3 of the close protocol documented at the top of this module. The
    /// caller must already have raised [`SessionExitGate::cancel`] — this only
    /// waits — and must hold no lock, because the reader takes the
    /// `live_sessions` and `workspace_manager` write guards on its way out.
    ///
    /// `CloseWindow` passes one deadline to every session it is closing, so a
    /// window full of wedged readers still costs a single
    /// [`READER_JOIN_TIMEOUT`] rather than one per pane.
    pub async fn join_reader_by(&self, deadline: Instant) -> ReaderJoin {
        let handle = {
            let mut slot = self.lock_reader();
            // A task cannot join itself: the finalizer runs on the reader too,
            // and taking this route from there would park it until the bound
            // expired. Leave the handle in place for the close that is
            // actually driving the teardown.
            if slot.as_ref().is_some_and(|handle| tokio::task::try_id() == Some(handle.id())) {
                return ReaderJoin::SelfJoin;
            }
            slot.take()
        };
        let Some(handle) = handle else { return ReaderJoin::Absent };
        match tokio::time::timeout_at(deadline, handle).await {
            Ok(Ok(())) => ReaderJoin::Joined,
            Ok(Err(err)) => ReaderJoin::Failed(err),
            // Dropping the handle detaches; aborting instead would cut the
            // reader mid-chunk and could strand the `Term` mutex.
            Err(_elapsed) => ReaderJoin::Detached,
        }
    }

    /// Declare that a child-exit watcher owns this session's exit status, so
    /// the reader's EOF path stops emitting on its behalf.
    pub fn arm_watcher(&self) {
        self.watcher_armed.store(true, Ordering::Release);
    }

    /// Whether a child-exit watcher is this session's authoritative emitter.
    pub fn has_watcher(&self) -> bool {
        self.watcher_armed.load(Ordering::Acquire)
    }

    /// Announce that the reader loop has ended. Idempotent.
    pub fn mark_reader_done(&self) {
        self.reader_done.send_replace(true);
    }

    /// Resolve once the reader loop has ended, immediately if it already had.
    ///
    /// The child-exit watcher awaits this (bounded by its own timeout) before
    /// it emits: the child's death and the reader's last read are two
    /// independent wakeups, and emitting `SessionExited` first would retire
    /// the pane on the client while its final output was still in flight.
    pub async fn reader_finished(&self) {
        let mut rx = self.reader_done.subscribe();
        // `Err` only occurs once every sender is gone, which cannot happen
        // while the caller holds the gate; treat it as "finished" either way
        // rather than parking the watcher forever.
        let _finished = rx.wait_for(|flag| *flag).await.is_ok();
    }

    /// Elect this caller to run the session's one-shot exit finalizer.
    /// Returns `true` exactly once per session — for whichever exit path
    /// arrives first — and `false` for every later caller.
    pub fn claim_exit(&self) -> bool {
        !self.finalized.swap(true, Ordering::AcqRel)
    }

    /// Whether some path has already claimed this session's exit.
    ///
    /// Read-only counterpart to [`SessionExitGate::claim_exit`], for callers
    /// that must not become the finalizer but would act wrongly on a session
    /// already on its way out. `true` is durable — the gate never reopens — so
    /// a reader that observes it needs no further synchronisation.
    pub fn is_finalized(&self) -> bool {
        self.finalized.load(Ordering::Acquire)
    }

    fn lock_reader(&self) -> MutexGuard<'_, Option<JoinHandle<()>>> {
        // The critical sections are a store and a take, neither of which can
        // panic, so poisoning cannot occur in practice; recover rather than
        // propagate if it somehow does.
        self.reader.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A reader task's view of its gate's cancellation signal. [`Self::cancelled`]
/// is cancel-safe, so it can sit in the reader's `select!` without losing the
/// wakeup when another branch wins the race.
#[derive(Debug)]
pub struct CancelWaiter {
    rx: watch::Receiver<bool>,
}

impl CancelWaiter {
    /// Resolve once the gate is cancelled, immediately if cancellation was
    /// already raised before this call.
    pub async fn cancelled(&mut self) {
        // `Err` only occurs once every sender is gone, which cannot happen
        // while the reader holds its own gate; resolve either way rather than
        // parking a doomed reader forever.
        let _cancelled = self.rx.wait_for(|flag| *flag).await.is_ok();
    }
}

/// A reader task's view of its gate's pause signal. Both waits are cancel-safe,
/// so they can sit in the reader's `select!` beside the PTY read.
#[derive(Debug)]
pub struct PauseWaiter {
    rx: watch::Receiver<bool>,
}

impl PauseWaiter {
    /// Whether a pause is requested right now.
    pub fn is_requested(&self) -> bool {
        *self.rx.borrow()
    }

    /// Resolve once a pause is requested, immediately if one already is.
    pub async fn requested(&mut self) {
        // `Err` needs every sender gone, which cannot happen while the reader
        // holds its own gate. Pend rather than resolve if it somehow does: a
        // resolved arm with no request raised would spin the read loop.
        if self.rx.wait_for(|flag| *flag).await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// Resolve once no pause is requested, immediately if none is.
    pub async fn resumed(&mut self) {
        // The same impossible `Err` resolves here instead, so a reader is
        // never left parked on a gate nobody can lower.
        let _resumed = self.rx.wait_for(|flag| !*flag).await.is_ok();
    }
}

/// A handoff's hold on every PTY reader it asked to park.
///
/// Dropping it resumes them, so every failure exit of the handoff — an early
/// return, a refused or unacknowledged transfer, a cancelled future — leaves
/// this server reading again without a call the path could forget. A missed
/// resume would freeze every pane on a server that keeps serving. Only
/// [`ReaderPause::commit`] keeps the readers parked, and only a handoff the
/// successor acknowledged may call it.
#[derive(Debug)]
pub struct ReaderPause {
    gates: Vec<Arc<SessionExitGate>>,
    resume_on_drop: bool,
}

impl ReaderPause {
    /// Raise the pause on every gate. Returns at once; use
    /// [`Self::wait_parked`] to wait for the acknowledgements.
    pub fn request(gates: Vec<Arc<SessionExitGate>>) -> Self {
        for gate in &gates {
            gate.request_pause();
        }
        Self { gates, resume_on_drop: true }
    }

    /// Wait until every reader is parked or ended, giving up at `timeout`.
    /// Returns how many had not acknowledged by then.
    ///
    /// A reader inside a chunk finishes it first, and one wedged in an inline
    /// await (a lock another task is holding for long) cannot acknowledge at
    /// all, so the wait is bounded: the caller proceeds with
    /// whatever parked rather than stalling the upgrade. A straggler's pause
    /// stays requested, so it still parks the moment it gets back to its loop.
    pub async fn wait_parked(&self, timeout: Duration) -> usize {
        wait_gates_parked(&self.gates, timeout).await
    }

    /// Extend this pause to every gate in `gates` it does not hold yet, and
    /// wait up to `timeout` for those to park. Returns how many were added
    /// and how many of them had not acknowledged by then.
    ///
    /// The snapshot calls this with the gates of exactly the sessions it is
    /// about to serialize, read under the same registry guard, so a session
    /// created after the first pause went out can never be snapshotted with
    /// its reader still running.
    pub async fn cover(
        &mut self,
        gates: Vec<Arc<SessionExitGate>>,
        timeout: Duration,
    ) -> (usize, usize) {
        let first_new = self.gates.len();
        for gate in gates {
            if !self.gates.iter().any(|held| Arc::ptr_eq(held, &gate)) {
                gate.request_pause();
                self.gates.push(gate);
            }
        }
        let added = self.gates.get(first_new..).unwrap_or_default();
        if added.is_empty() {
            return (0, 0);
        }
        (added.len(), wait_gates_parked(added, timeout).await)
    }

    /// How many readers this pause covers.
    pub fn len(&self) -> usize {
        self.gates.len()
    }

    /// Whether this pause covers no reader at all.
    pub fn is_empty(&self) -> bool {
        self.gates.is_empty()
    }

    /// Keep the readers parked for good: the successor acknowledged the
    /// handoff and reads these PTYs from now on.
    pub fn commit(mut self) {
        self.resume_on_drop = false;
    }
}

/// Wait until every reader behind `gates` is parked or ended, giving up at
/// `timeout`; returns how many had not acknowledged by then.
async fn wait_gates_parked(gates: &[Arc<SessionExitGate>], timeout: Duration) -> usize {
    let deadline = Instant::now() + timeout;
    let mut unparked = 0usize;
    for gate in gates {
        // One deadline for the whole set: the readers park in parallel, so the
        // bound is paid once rather than once per session. Past it, each
        // remaining gate is still polled once, so a reader that did park is
        // never miscounted.
        if tokio::time::timeout_at(deadline, gate.reader_quiesced()).await.is_err() {
            // The caller snapshots without this reader from here on, so tell
            // it to stop at the first chance rather than settle.
            gate.abandon_pause_wait();
            unparked = unparked.saturating_add(1);
        }
    }
    unparked
}

impl Drop for ReaderPause {
    fn drop(&mut self) {
        if !self.resume_on_drop {
            return;
        }
        for gate in &self.gates {
            gate.resume();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, Duration, ReaderPause, SessionExitGate};

    #[tokio::test]
    async fn dropping_a_reader_pause_resumes_and_committing_it_does_not() {
        let gate = Arc::new(SessionExitGate::new());

        let pause = ReaderPause::request(vec![Arc::clone(&gate)]);
        assert!(gate.is_pause_requested());
        drop(pause);
        assert!(!gate.is_pause_requested(), "every failure exit resumes by dropping");

        ReaderPause::request(vec![Arc::clone(&gate)]).commit();
        assert!(gate.is_pause_requested(), "an acknowledged handoff keeps its readers parked");
    }

    #[tokio::test]
    async fn a_reader_the_wait_gave_up_on_is_marked_until_the_pause_ends() {
        let straggler = Arc::new(SessionExitGate::new());
        let parked = Arc::new(SessionExitGate::new());
        parked.set_reader_parked(true);

        let pause = ReaderPause::request(vec![Arc::clone(&straggler), Arc::clone(&parked)]);
        assert!(!straggler.is_pause_wait_abandoned(), "nobody has given up on it yet");
        assert_eq!(pause.wait_parked(Duration::from_millis(20)).await, 1);

        assert!(straggler.is_pause_wait_abandoned(), "the snapshot goes ahead without it");
        assert!(!parked.is_pause_wait_abandoned(), "a reader that parked is not a straggler");

        // A failed handoff forgives it, and the next attempt starts clean.
        drop(pause);
        assert!(!straggler.is_pause_wait_abandoned());
        let again = ReaderPause::request(vec![Arc::clone(&straggler)]);
        assert!(!straggler.is_pause_wait_abandoned());
        drop(again);
    }

    #[tokio::test]
    async fn the_park_wait_is_bounded_and_counts_only_readers_that_can_still_read() {
        let silent = Arc::new(SessionExitGate::new());
        let parked = Arc::new(SessionExitGate::new());
        parked.set_reader_parked(true);
        let ended = Arc::new(SessionExitGate::new());
        ended.mark_reader_done();

        let pause = ReaderPause::request(vec![silent, parked, ended]);
        let unparked = pause.wait_parked(Duration::from_millis(20)).await;

        assert_eq!(unparked, 1, "only the reader that never acknowledged is a straggler");
    }

    #[tokio::test]
    async fn a_pause_waiter_sees_the_request_and_the_resume() {
        let gate = Arc::new(SessionExitGate::new());
        let mut waiter = gate.subscribe_pause();
        assert!(!waiter.is_requested());
        waiter.resumed().await;

        let pause = ReaderPause::request(vec![Arc::clone(&gate)]);
        waiter.requested().await;
        assert!(waiter.is_requested());

        drop(pause);
        waiter.resumed().await;
        assert!(!waiter.is_requested());
    }
}
