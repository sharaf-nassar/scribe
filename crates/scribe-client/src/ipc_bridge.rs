//! Inbound coalescing drain + outbound [`IpcSink`] bridging the frozen Scribe
//! IPC protocol to the GPUI terminal core.
//!
//! Inbound: server output events arrive on a bounded queue
//! ([`INBOUND_QUEUE_EVENTS`] events, [`INBOUND_QUEUE_BYTES`] of payload) and are
//! drained with Zed-style 4 ms / 100-event coalescing, itself capped at
//! [`MAX_BATCH_BYTES`] of payload so one batch cannot stall the drain with
//! megabytes of work. Per-pane output is collapsed so each batch runs one
//! `write_output` and one repaint per dirty
//! pane. A queue that reaches either bound coalesces first and only then drops,
//! and the drain asks the server for a fresh screen per affected pane, so a
//! client that cannot keep up costs bounded memory instead of unbounded RSS.
//! The positional
//! events interleaved with that output — OSC 133 prompt marks and the
//! suppressed-ED-3 viewport snap — ride the same channel so they keep their
//! place in the pane's byte stream instead of racing it. Outbound:
//! [`IpcSink`] replaces Zed's `write_to_pty`, enqueuing `ClientMessage::KeyInput`,
//! `Resize`, the session-lifecycle messages the tab shortcuts drive
//! (`CreateSession` / `AttachSessions` / `Subscribe` / `RequestSnapshot` /
//! `CloseSession`), the session reclaim and
//! control decisions the share surfaces raise, the `SearchRequest` the find overlay issues on every query edit,
//! the update decisions the status-bar CTA drives (`TriggerUpdate` /
//! `DismissUpdate`), the window-lifecycle frames the close dialog, the
//! window-list poll and the focus observer raise (`CloseWindow` / `QuitAll` /
//! `ListWindows` / `FocusChanged`), the feature-014 LAN frames the approval
//! prompt and the startup LAN probe raise (`LanApprovalDecision` /
//! `ListLanPeers`), the workspace frames the window's split shell raises
//! (`CreateWorkspace` / `CloseWorkspace` / `TransferWorkspace` / `MoveSession` /
//! `ReportWorkspaceTree`), and the feature-013 tailnet frames the startup
//! remote probe and the automation fallback raise (`ListRemotePeers` /
//! `DispatchAction`), onto the ordered IPC-writer channel. That channel is
//! bounded too ([`OUTBOUND_QUEUE_FRAMES`] frames), but under an all-or-nothing
//! policy rather than the inbound drop-and-resync one: the frames are user
//! input, so the cap refuses the incoming frame and tears the connection
//! instead of evicting anything already queued. The
//! outbound path never traverses the inbound drain, so keystrokes are never
//! queued behind an output firehose and `Resize` is always flushed ahead of the
//! `KeyInput` that follows.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use scribe_client::share::ControlIntent;
use scribe_client::workspace_transfer::WorkspaceMoveRequest;
use scribe_common::{
    framing::write_message,
    ids::{SessionId, WindowId, WorkspaceId},
    protocol::{
        AiLaunchSpec, AutomationAction, BeadsIssueWrite, BeadsIssueWriteGuards, ClientMessage,
        ClipboardDecision, PromptId, PromptMarkKind, ResumeProgram, ShellTool, TerminalSize,
        WorkspaceTreeNode,
    },
    terminal_images::{TerminalImageLiveMessage, TerminalImageReplayMessage, TerminalImageUpdate},
};
use tokio::{
    io::AsyncWriteExt,
    sync::Notify,
    time::{Instant, timeout},
};

/// Maximum events folded into one drain batch before it is flushed regardless of
/// the time window. Mirrors Zed's terminal wakeup coalescing bound.
pub const MAX_BATCH_EVENTS: usize = 100;

/// Maximum wall-clock time a drain batch accumulates before it is flushed.
/// Mirrors Zed's 4 ms terminal wakeup coalescing window.
pub const BATCH_WINDOW: Duration = Duration::from_millis(4);

/// Maximum [`InboundEvent::PaneOutput`] payload folded into one drain batch.
///
/// The event and time bounds do not bound the work a batch costs: events carry
/// variable-size payloads, so 100 server frames is anywhere from a few kilobytes
/// of shell output to 6.4 MiB of `cat`, and a replay event is larger still. The
/// batch is parsed and applied in one uninterruptible pass, so its byte size is
/// what actually sets how long the drain stalls. An event whose own payload
/// exceeds this cap is never rejected — it is handed to the drain alone, since
/// splitting a pane's bytes would tear its VTE stream.
pub const MAX_BATCH_BYTES: usize = 1024 * 1024;

/// Maximum events the inbound queue buffers between the reader and the drain
/// before the overflow policy runs.
pub const INBOUND_QUEUE_EVENTS: usize = 256;

/// Maximum buffered [`InboundEvent::PaneOutput`] payload the inbound queue
/// holds.
///
/// The event bound alone does not bound memory: events carry variable-size
/// payloads, and coalescing deliberately trades event count for bytes, so
/// without this ceiling a firehose would collapse into a handful of ever-growing
/// buffers. One event larger than the whole ceiling is still admitted onto an
/// emptied queue — refusing the newest frame would stall the pane rather than
/// bound it — so the true high-water mark is this ceiling plus one frame.
pub const INBOUND_QUEUE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum frames the outbound queue buffers between the window and the IPC
/// writer before the overflow policy runs.
///
/// The inbound policy cannot be reused here: outbound frames are user *input*,
/// and evicting one queued `KeyInput` would hand the server a truncated command
/// line that then executes. So the policy is all-or-nothing — see
/// [`OutboundState::admit`] — and this cap is sized for the only case that can
/// reach it, a writer wedged on a socket the server has stopped reading, rather
/// than for a plausible typing burst.
pub const OUTBOUND_QUEUE_FRAMES: usize = 1024;

/// How long an overflow resync waits for the drain to catch up before the
/// `RequestSnapshot` goes out anyway.
///
/// A resync taken while the queue is still full would be stale on arrival, so
/// the drain normally waits for an empty queue. A sustained firehose never
/// reaches empty, and a pane must not stay silently wrong for longer than this
/// while one lasts.
const RESYNC_MAX_DELAY: Duration = Duration::from_secs(2);

/// One inbound event handed to the drain. Every server message that mutates a
/// pane's terminal state is normalised before it enters the channel, so replay
/// decompression and snapshot-to-ANSI conversion happen off the drain and
/// coalescing only ever concatenates bytes.
///
/// The three non-output variants are here rather than applied straight from the
/// reader because all of them are *positional*: an OSC 133 mark names the row
/// the cursor is on, a legacy `ScrollBottom` is ordered beside its old output,
/// and a `TrimScrollback` names a scrollback size measured after a particular
/// chunk. The reader forwards messages in arrival order, so routing them down
/// the same FIFO is what makes them land against a grid that already holds the
/// output they describe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboundEvent {
    /// Output bytes destined for the named pane's `write_output`.
    PaneOutput { session_id: SessionId, bytes: Vec<u8> },
    /// A whole-pane rebuild: the ANSI a `SessionReplay` decompressed to, or a
    /// `ScreenSnapshot`'s self-resetting replay. Kept apart from
    /// [`Self::PaneOutput`] because it replaces the pane rather than advancing
    /// it, so it must never be folded into a neighbouring output run.
    ///
    /// `cols`/`rows` are the geometry the server rendered those bytes at, and
    /// `scrollback_rows` is the authoritative history size. They ride along
    /// because the bytes are only correct at that geometry:
    /// every row is emitted as exactly `cols` printable characters and the
    /// stream ends on an absolute CUP in snapshot coordinates, so replaying
    /// them into a grid of a different width autowraps every row into
    /// scrollback and leaves the viewport blank.
    PaneRebuild {
        session_id: SessionId,
        bytes: Vec<u8>,
        cols: u16,
        rows: u16,
        scrollback_rows: u32,
    },
    /// An OSC 133 prompt mark for the named pane. The wire message's
    /// `click_events` flag is dropped at the reader: click-to-move has no
    /// surface in this client, so carrying it here would be dead state.
    PromptMark { session_id: SessionId, kind: PromptMarkKind, exit_code: Option<i32> },
    /// A legacy server requested a bottom snap for the named pane.
    ScrollBottom { session_id: SessionId },
    /// The server trimmed the named pane's scrollback back to `kept_rows`, so
    /// the display grid has to drop the same oldest rows.
    TrimScrollback { session_id: SessionId, kept_rows: usize },
    /// One live terminal-image boundary/update. It shares this FIFO with text
    /// so its commit cannot overtake the PTY bytes it follows.
    TerminalImageLive { session_id: SessionId, message: TerminalImageLiveMessage },
    /// One generation-tagged terminal-image replay record. It shares the same
    /// FIFO as the live records it supersedes, which is what makes "buffer the
    /// live records that arrive behind a staging snapshot" a defined order.
    TerminalImageReplay { session_id: SessionId, message: TerminalImageReplayMessage },
}

/// One operation a drained batch applies to a pane, in arrival order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneOp {
    /// Concatenated output bytes for one `write_output`.
    Output(Vec<u8>),
    /// A whole-pane rebuild, applied as its own burst boundary: the output runs
    /// on either side of it stay separate ops, so no committed frame can span
    /// it. `cols`/`rows` name the geometry the bytes were rendered at, which
    /// the drain reshapes the pane grid to before replaying them;
    /// `scrollback_rows` normalizes legacy pre-RIS replay history back to the
    /// server's authoritative count.
    Rebuild { bytes: Vec<u8>, cols: u16, rows: u16, scrollback_rows: u32 },
    /// An OSC 133 mark to anchor against the grid as it stands after every
    /// preceding [`PaneOp::Output`] in this batch.
    PromptMark { kind: PromptMarkKind, exit_code: Option<i32> },
    /// Process a legacy server bottom-snap request.
    ScrollBottom,
    /// Drop the pane's oldest scrollback rows until `kept_rows` remain, and
    /// shift every surviving absolute-row anchor by however many went.
    TrimScrollback { kept_rows: usize },
    /// A generation/sequence-tagged image operation kept as its own boundary.
    TerminalImageLive(TerminalImageLiveMessage),
    /// A generation-tagged image snapshot record kept as its own boundary.
    TerminalImageReplay(TerminalImageReplayMessage),
}

/// A drained, per-pane-collapsed batch. A pane's consecutive output runs are
/// concatenated so applying the batch is one `write_output` per run, and the
/// positional events that interrupt a run keep their place in it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CoalescedBatch {
    entries: Vec<(SessionId, PaneOp)>,
}

impl CoalescedBatch {
    /// Returns true when the batch touched no panes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Iterates the batch's operations in apply order.
    pub fn iter(&self) -> impl Iterator<Item = (SessionId, &PaneOp)> {
        self.entries.iter().map(|(id, op)| (*id, op))
    }
}

impl IntoIterator for CoalescedBatch {
    type Item = (SessionId, PaneOp);
    type IntoIter = std::vec::IntoIter<(SessionId, PaneOp)>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

/// Collapses a drained run of events into per-pane operations.
///
/// Output for a pane is appended to that pane's open entry, so an all-output
/// batch still collapses to exactly one entry per pane in first-seen order. A
/// positional event closes the pane's open entry: output that arrives after a
/// prompt mark starts a fresh run, which is what keeps the mark anchored
/// between the bytes that preceded it and the bytes that followed.
///
/// A rebuild closes the open entry and opens none of its own, so the output runs
/// before and after it are two separate ops. That is what makes a
/// `SessionReplay` a burst boundary: coalescing it into a neighbouring run would
/// hand the pane a single buffer in which a rebuild sits inside someone else's
/// synchronized update.
#[must_use]
pub fn coalesce(events: impl IntoIterator<Item = InboundEvent>) -> CoalescedBatch {
    let mut open: HashMap<SessionId, usize> = HashMap::new();
    let mut entries: Vec<(SessionId, PaneOp)> = Vec::new();
    for event in events {
        match event {
            InboundEvent::PaneOutput { session_id, bytes } => {
                append_pane_output(&mut open, &mut entries, session_id, bytes);
            }
            InboundEvent::PaneRebuild { session_id, bytes, cols, rows, scrollback_rows } => {
                open.remove(&session_id);
                entries.push((session_id, PaneOp::Rebuild { bytes, cols, rows, scrollback_rows }));
            }
            InboundEvent::PromptMark { session_id, kind, exit_code } => {
                open.remove(&session_id);
                entries.push((session_id, PaneOp::PromptMark { kind, exit_code }));
            }
            InboundEvent::ScrollBottom { session_id } => {
                open.remove(&session_id);
                entries.push((session_id, PaneOp::ScrollBottom));
            }
            InboundEvent::TrimScrollback { session_id, kept_rows } => {
                open.remove(&session_id);
                entries.push((session_id, PaneOp::TrimScrollback { kept_rows }));
            }
            InboundEvent::TerminalImageLive { session_id, message } => {
                open.remove(&session_id);
                entries.push((session_id, PaneOp::TerminalImageLive(message)));
            }
            InboundEvent::TerminalImageReplay { session_id, message } => {
                open.remove(&session_id);
                entries.push((session_id, PaneOp::TerminalImageReplay(message)));
            }
        }
    }
    CoalescedBatch { entries }
}

/// Appends `bytes` to `session_id`'s open output entry, or starts a new one.
fn append_pane_output(
    open: &mut HashMap<SessionId, usize>,
    entries: &mut Vec<(SessionId, PaneOp)>,
    session_id: SessionId,
    bytes: Vec<u8>,
) {
    if let Some(&slot) = open.get(&session_id)
        && let Some((_, PaneOp::Output(buffered))) = entries.get_mut(slot)
    {
        buffered.extend_from_slice(&bytes);
        return;
    }
    open.insert(session_id, entries.len());
    entries.push((session_id, PaneOp::Output(bytes)));
}

/// Rebuilds the [`InboundEvent`] a coalesced entry came from. [`PaneOp`] and
/// `InboundEvent` carry the same information, so the queue can re-coalesce its
/// backlog through [`coalesce`] instead of growing a second ordering rule.
fn rehydrate((session_id, op): (SessionId, PaneOp)) -> InboundEvent {
    match op {
        PaneOp::Output(bytes) => InboundEvent::PaneOutput { session_id, bytes },
        PaneOp::Rebuild { bytes, cols, rows, scrollback_rows } => {
            InboundEvent::PaneRebuild { session_id, bytes, cols, rows, scrollback_rows }
        }
        PaneOp::PromptMark { kind, exit_code } => {
            InboundEvent::PromptMark { session_id, kind, exit_code }
        }
        PaneOp::ScrollBottom => InboundEvent::ScrollBottom { session_id },
        PaneOp::TrimScrollback { kept_rows } => {
            InboundEvent::TrimScrollback { session_id, kept_rows }
        }
        PaneOp::TerminalImageLive(message) => {
            InboundEvent::TerminalImageLive { session_id, message }
        }
        PaneOp::TerminalImageReplay(message) => {
            InboundEvent::TerminalImageReplay { session_id, message }
        }
    }
}

/// Payload an event contributes to the queue's byte budget.
fn payload_bytes(event: &InboundEvent) -> usize {
    match event {
        InboundEvent::PaneOutput { bytes, .. } | InboundEvent::PaneRebuild { bytes, .. } => {
            bytes.len()
        }
        InboundEvent::TerminalImageLive {
            message:
                TerminalImageLiveMessage::Update {
                    update: TerminalImageUpdate::DefinitionChunk { chunk },
                    ..
                },
            ..
        }
        | InboundEvent::TerminalImageReplay {
            message: TerminalImageReplayMessage::DefinitionChunk { chunk, .. },
            ..
        } => chunk.data.len(),
        InboundEvent::PromptMark { .. }
        | InboundEvent::ScrollBottom { .. }
        | InboundEvent::TrimScrollback { .. }
        | InboundEvent::TerminalImageLive { .. }
        | InboundEvent::TerminalImageReplay { .. } => 0,
    }
}

/// The pane an event belongs to, which is also the pane a dropped event owes a
/// resync to.
fn event_session(event: &InboundEvent) -> SessionId {
    match event {
        InboundEvent::PaneOutput { session_id, .. }
        | InboundEvent::PaneRebuild { session_id, .. }
        | InboundEvent::PromptMark { session_id, .. }
        | InboundEvent::ScrollBottom { session_id }
        | InboundEvent::TrimScrollback { session_id, .. }
        | InboundEvent::TerminalImageLive { session_id, .. }
        | InboundEvent::TerminalImageReplay { session_id, .. } => *session_id,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum DrainState {
    Idle,
    Applying,
    Closed,
}

/// The bounded inbound queue's contents, plus the bookkeeping the overflow
/// policy runs on.
#[derive(Debug)]
struct InboundState {
    events: VecDeque<InboundEvent>,
    drain: DrainState,
    /// Buffered [`InboundEvent::PaneOutput`] payload, kept in step with
    /// `events` so the byte bound never needs a scan.
    bytes: usize,
    /// Panes whose queued events were dropped since the drain last looked.
    dropped: Vec<SessionId>,
    senders: usize,
    /// Set when a coalescing pass could not shrink the backlog, so the next push
    /// does not pay for a second full pass that cannot help either. Cleared once
    /// the drain has pulled the queue back down to half its bound.
    coalesce_stalled: bool,
}

impl InboundState {
    /// Queues `event`, applying the overflow policy: coalesce first, drop only
    /// what still does not fit, and record every dropped pane so the drain can
    /// resync it.
    fn admit(&mut self, event: InboundEvent) {
        let incoming = payload_bytes(&event);
        if self.events.len() >= INBOUND_QUEUE_EVENTS && !self.coalesce_stalled {
            let before = self.events.len();
            self.recoalesce();
            self.coalesce_stalled = self.events.len() >= before;
        }
        while self.events.len() >= INBOUND_QUEUE_EVENTS
            || self.bytes.saturating_add(incoming) > INBOUND_QUEUE_BYTES
        {
            let Some(evicted) = self.events.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(payload_bytes(&evicted));
            let session_id = event_session(&evicted);
            if !self.dropped.contains(&session_id) {
                self.dropped.push(session_id);
            }
        }
        self.bytes = self.bytes.saturating_add(incoming);
        self.events.push_back(event);
    }

    /// Collapses the backlog with exactly the rule the drain applies to a batch,
    /// so queue-level coalescing can never produce an order the drain would not
    /// have produced anyway. A pane's own events keep their order and every byte
    /// survives; only the event count falls.
    fn recoalesce(&mut self) {
        let pending = std::mem::take(&mut self.events);
        self.events = coalesce(pending).into_iter().map(rehydrate).collect();
    }

    /// Pops the oldest event for the drain.
    fn take(&mut self) -> Option<InboundEvent> {
        let event = self.events.pop_front()?;
        self.drain = DrainState::Applying;
        self.bytes = self.bytes.saturating_sub(payload_bytes(&event));
        if self.events.len() * 2 <= INBOUND_QUEUE_EVENTS {
            self.coalesce_stalled = false;
        }
        Some(event)
    }
}

/// Queue plus the wakeup its single drain task parks on.
#[derive(Debug)]
struct InboundShared {
    state: Mutex<InboundState>,
    notify: Notify,
    applied: Notify,
}

/// Recovers a poisoned inbound lock rather than tearing the pane stream down:
/// every critical section here is a handful of field updates that cannot leave
/// the queue half-written, so the surviving state is still coherent.
fn lock_inbound(shared: &InboundShared) -> MutexGuard<'_, InboundState> {
    shared.state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The drain dropped its receiver, so no further inbound event can be queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InboundClosed;

impl std::fmt::Display for InboundClosed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("inbound drain closed")
    }
}

/// Producer half of the bounded inbound queue, held by the IPC reader.
#[derive(Debug)]
pub struct InboundSender {
    shared: Arc<InboundShared>,
}

/// Consumer half of the bounded inbound queue, owned by the coalescing drain.
#[derive(Debug)]
pub struct InboundReceiver {
    shared: Arc<InboundShared>,
}

/// Creates the bounded inbound queue the reader feeds and [`run_drain`] owns.
#[must_use]
pub fn inbound_channel() -> (InboundSender, InboundReceiver) {
    let shared = Arc::new(InboundShared {
        state: Mutex::new(InboundState {
            events: VecDeque::new(),
            drain: DrainState::Idle,
            bytes: 0,
            dropped: Vec::new(),
            senders: 1,
            coalesce_stalled: false,
        }),
        notify: Notify::new(),
        applied: Notify::new(),
    });
    (InboundSender { shared: Arc::clone(&shared) }, InboundReceiver { shared })
}

impl InboundSender {
    fn open(&self) -> Result<MutexGuard<'_, InboundState>, InboundClosed> {
        let state = lock_inbound(&self.shared);
        if state.drain == DrainState::Closed {
            return Err(InboundClosed);
        }
        Ok(state)
    }

    /// The remote reader is the only producer while restoring. Wait for the
    /// parser, not just an empty FIFO, before accepting keys in the new modes.
    ///
    /// # Errors
    /// Returns [`InboundClosed`] if the drain stopped before publication.
    pub async fn wait_applied(&self) -> Result<(), InboundClosed> {
        loop {
            let idle = {
                let state = self.open()?;
                state.events.is_empty() && state.drain == DrainState::Idle
            };
            if idle {
                return Ok(());
            }
            self.shared.applied.notified().await;
        }
    }

    /// A multi-pane restore can exceed the entire inbound budget. Give the
    /// drain room instead of evicting earlier panes and requesting them again.
    ///
    /// # Errors
    /// Returns [`InboundClosed`] if the drain stopped.
    pub async fn send_remote(&self, mut event: InboundEvent) -> Result<(), InboundClosed> {
        while let Some(deferred) = self.try_send_remote(event)? {
            event = deferred;
            self.shared.applied.notified().await;
        }
        Ok(())
    }

    fn try_send_remote(&self, event: InboundEvent) -> Result<Option<InboundEvent>, InboundClosed> {
        let mut state = self.open()?;
        if !state.events.is_empty()
            && (state.events.len() >= INBOUND_QUEUE_EVENTS
                || state.bytes.saturating_add(payload_bytes(&event)) > INBOUND_QUEUE_BYTES)
        {
            return Ok(Some(event));
        }
        state.admit(event);
        drop(state);
        self.shared.notify.notify_one();
        Ok(None)
    }

    /// Queues one inbound event, never blocking the reader: a queue at either
    /// bound coalesces and then drops rather than back-pressuring the socket,
    /// because a stalled read would push the backlog onto the server's sink.
    ///
    /// # Errors
    /// Returns [`InboundClosed`] when the drain has dropped its receiver.
    pub fn send(&self, event: InboundEvent) -> Result<(), InboundClosed> {
        self.open()?.admit(event);
        self.shared.notify.notify_one();
        Ok(())
    }
}

impl Clone for InboundSender {
    fn clone(&self) -> Self {
        lock_inbound(&self.shared).senders += 1;
        Self { shared: Arc::clone(&self.shared) }
    }
}

impl Drop for InboundSender {
    fn drop(&mut self) {
        let last = {
            let mut state = lock_inbound(&self.shared);
            state.senders = state.senders.saturating_sub(1);
            state.senders == 0
        };
        // `notify_one` stores a permit when no task is parked yet, so a receiver
        // between its emptiness check and its await still observes the close.
        if last {
            self.shared.notify.notify_one();
        }
    }
}

/// What a caller waiting on the inbound queue got, once the queue was no longer
/// empty.
enum InboundPoll {
    /// The next queued event, which the caller's byte budget admitted.
    Event(InboundEvent),
    /// The next queued event is larger than the caller's remaining byte budget.
    /// It stays queued, so it opens the following batch instead of overflowing
    /// this one.
    Deferred,
    /// Every sender is gone and nothing is queued.
    Closed,
}

impl InboundReceiver {
    /// Waits for the next queued event, returning `None` once the queue is
    /// drained and every sender is gone.
    pub async fn recv(&mut self) -> Option<InboundEvent> {
        // No payload can exceed `usize::MAX`, so an unbudgeted caller only ever
        // sees `Event` or `Closed`.
        match self.recv_within(usize::MAX).await {
            InboundPoll::Event(event) => Some(event),
            InboundPoll::Deferred | InboundPoll::Closed => None,
        }
    }

    /// Waits for the next queued event so long as its payload fits `budget`.
    ///
    /// The fit is decided under the same lock that pops, so an event that raced
    /// in behind a momentarily empty queue cannot slip past a batch's byte cap:
    /// either it fits and is taken, or it stays queued for a batch of its own.
    async fn recv_within(&mut self, budget: usize) -> InboundPoll {
        loop {
            match self.poll_once(budget) {
                Some(poll) => return poll,
                None => self.shared.notify.notified().await,
            }
        }
    }

    /// Takes the next event without waiting, or reports why it cannot; `None`
    /// means the queue is momentarily empty, the one outcome a caller has to
    /// wait on. Split out of [`Self::recv_within`] so the queue lock is released
    /// before the await rather than merely scoped away from it.
    fn poll_once(&self, budget: usize) -> Option<InboundPoll> {
        let mut state = lock_inbound(&self.shared);
        if let Some(head) = state.events.front() {
            if payload_bytes(head) > budget {
                return Some(InboundPoll::Deferred);
            }
            return state.take().map(InboundPoll::Event);
        }
        if state.senders == 0 {
            return Some(InboundPoll::Closed);
        }
        None
    }

    /// Events still queued behind the drain.
    fn len(&self) -> usize {
        lock_inbound(&self.shared).events.len()
    }

    /// True once the drain has caught up with the reader.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Takes the panes whose events the overflow policy dropped since the last
    /// call.
    fn take_dropped(&mut self) -> Vec<SessionId> {
        std::mem::take(&mut lock_inbound(&self.shared).dropped)
    }
}

impl Drop for InboundReceiver {
    fn drop(&mut self) {
        let mut state = lock_inbound(&self.shared);
        state.drain = DrainState::Closed;
        state.events.clear();
        state.bytes = 0;
        self.shared.applied.notify_one();
    }
}

/// Overflow resyncs the drain still owes, one entry per pane.
#[derive(Debug, Default)]
struct PendingResync {
    sessions: Vec<SessionId>,
    since: Option<Instant>,
}

impl PendingResync {
    /// Folds in the panes the queue dropped during this batch, then asks the
    /// server for a fresh screen once the drain has caught up — or once the
    /// oldest debt is [`RESYNC_MAX_DELAY`] old, because a firehose that never
    /// lets the queue reach empty must still repair the pane.
    ///
    /// The request is per pane rather than per connection, which is what makes
    /// the policy correct for a shared session: each participant detects its own
    /// overflow and repaints only the panes it actually lost bytes for.
    fn settle(&mut self, rx: &mut InboundReceiver, sink: &IpcSink) {
        for session_id in rx.take_dropped() {
            if !self.sessions.contains(&session_id) {
                self.sessions.push(session_id);
            }
        }
        if self.sessions.is_empty() {
            return;
        }
        let since = *self.since.get_or_insert_with(Instant::now);
        if !rx.is_empty() && since.elapsed() < RESYNC_MAX_DELAY {
            return;
        }
        for session_id in self.sessions.drain(..) {
            match sink.request_snapshot(session_id) {
                Ok(()) => tracing::warn!(
                    %session_id,
                    "inbound queue overflowed; requested a screen snapshot resync"
                ),
                Err(error) => {
                    tracing::warn!(%session_id, %error, "inbound overflow resync request dropped");
                }
            }
        }
        self.since = None;
    }
}

/// How many panics a pane may answer with an immediate repaint request before
/// further requests are held back.
///
/// A repaint is itself parsed, so a pane whose server-side state is what
/// panics the parser answers every repair with another panic and another
/// request, at the speed of the round trip.
pub const MAX_PANE_REPAIRS: u32 = 3;

/// How long a pane that has used up its repairs waits between further ones.
const PANE_REPAIR_RETRY: Duration = Duration::from_mins(1);

/// What one pass over the panes did to them, as far as repairing a pane that
/// panicked is concerned. The unit value is a pass that has nothing to say.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BatchReport {
    /// Panes whose own work panicked. The rest of their operations in the
    /// pass were dropped; every other pane's were applied.
    pub panicked: Vec<SessionId>,
    /// Panes a whole-pane rebuild was applied to. That is a repair arriving
    /// and holding, which is the one thing that proves a pane is whole again.
    pub rebuilt: Vec<SessionId>,
}

impl From<()> for BatchReport {
    fn from((): ()) -> Self {
        Self::default()
    }
}

/// One pane's repair history since a rebuild last applied to it.
#[derive(Debug, Default)]
struct PaneRepair {
    /// Panics since then.
    strikes: u32,
    /// A repaint is owed but was held back.
    owed: bool,
    /// The one held-back repaint a pane gets as soon as it applies cleanly
    /// again has been spent.
    retried: bool,
    last_request: Option<Instant>,
}

/// Which panes panicked and what each is still owed.
///
/// A pane is struck only for its own panic and cleared only by a rebuild that
/// applies to it. Counting "in a row" let ordinary output between two
/// repaints reset the count, so a pane whose repaint always panics looped at
/// round-trip speed for as long as it produced output; and counting per batch
/// struck every pane that shared a batch with the one that panicked.
///
/// The first [`MAX_PANE_REPAIRS`] panics each get a repaint at once. After
/// that the repaint is owed, and paid when the pane next applies cleanly:
/// once immediately, since a pane that has stopped panicking should not stay
/// a fresh grid holding only deltas, and from then on at most once per
/// [`PANE_REPAIR_RETRY`].
#[derive(Debug, Default)]
struct PaneRepairs {
    panes: HashMap<SessionId, PaneRepair>,
}

impl PaneRepairs {
    /// Fold one pass in and return the panes to ask a repaint for now.
    /// `touched` is every pane the pass had work for.
    fn settle(
        &mut self,
        touched: &[SessionId],
        report: &BatchReport,
        now: Instant,
    ) -> Vec<SessionId> {
        let mut due: Vec<SessionId> = Vec::new();
        for session_id in &report.panicked {
            if self.panicked(*session_id, now) {
                due.push(*session_id);
            }
        }
        if self.panes.is_empty() {
            return due;
        }
        for session_id in touched.iter().filter(|session_id| !report.panicked.contains(session_id))
        {
            if self.applied(*session_id, report.rebuilt.contains(session_id), now) {
                due.push(*session_id);
            }
        }
        due
    }

    /// The pane panicked. Whether to ask for a repaint now.
    fn panicked(&mut self, session_id: SessionId, now: Instant) -> bool {
        let pane = self.panes.entry(session_id).or_default();
        pane.strikes += 1;
        if pane.strikes <= MAX_PANE_REPAIRS {
            pane.last_request = Some(now);
            return true;
        }
        tracing::error!(
            %session_id,
            strikes = pane.strikes,
            "pane keeps panicking the batch worker; holding its repaint back"
        );
        pane.owed = true;
        false
    }

    /// The pane applied a pass without panicking. Whether to pay a repaint it
    /// is owed now.
    fn applied(&mut self, session_id: SessionId, rebuilt: bool, now: Instant) -> bool {
        if rebuilt {
            self.panes.remove(&session_id);
            return false;
        }
        let Some(pane) = self.panes.get_mut(&session_id) else { return false };
        let waited = pane
            .last_request
            .is_none_or(|last| now.saturating_duration_since(last) >= PANE_REPAIR_RETRY);
        if !pane.owed || (pane.retried && !waited) {
            return false;
        }
        pane.owed = false;
        pane.retried = true;
        pane.last_request = Some(now);
        true
    }
}

/// Every pane a batch touches, once each.
fn batch_sessions(batch: &[InboundEvent]) -> Vec<SessionId> {
    let mut sessions = Vec::new();
    for session_id in batch.iter().map(event_session) {
        if !sessions.contains(&session_id) {
            sessions.push(session_id);
        }
    }
    sessions
}

/// Drains `rx` with 4 ms / 100-event / [`MAX_BATCH_BYTES`] coalescing, invoking
/// `apply` once per batch with the per-pane-collapsed output. Returns when the
/// queue closes, flushing any final partial batch first.
///
/// Coalescing and `apply` run on the blocking pool, away from the single IPC
/// thread driving the writer. Await one batch before collecting the next, so
/// there is no second queue and no later operation can overtake a rebuild.
/// After each batch the drain settles whatever the bounded queue dropped, sending one
/// `RequestSnapshot` per affected pane through `sink`; because the request only
/// goes out once the queue is empty, the repaint it triggers lands on a calm
/// queue instead of being dropped in turn.
///
/// A panic costs the pane it happened in, not the drain. The drain is spawned
/// once per window and outlives every reconnect, so returning here used to
/// freeze every pane for the life of the process while the connection stayed
/// up. `apply` is expected to contain a panic to the pane whose work raised it
/// and to say so in its [`BatchReport`]; each such pane is repainted from the
/// server, the way a replay that fails to decode is, within the bounds
/// [`PaneRepairs`] keeps. A panic that escapes `apply` anyway costs the whole
/// batch: `recover` is told which panes it touched, so the caller can replace
/// what the panic left unusable, and every one of them is treated as having
/// panicked.
pub async fn run_drain<F, B, R>(mut rx: InboundReceiver, sink: IpcSink, apply: F, mut recover: R)
where
    F: FnMut(CoalescedBatch) -> B + Send + 'static,
    B: Into<BatchReport> + Send + 'static,
    R: FnMut(&[SessionId]),
{
    // Shared with the blocking pool rather than moved through it, so a batch
    // that panics does not take the closure down with it.
    let shared_apply = Arc::new(Mutex::new(apply));
    let mut resync = PendingResync::default();
    loop {
        let Some(first) = rx.recv().await else {
            return;
        };
        let BatchWindow { batch, channel_closed } = collect_batch(first, &mut rx).await;
        let sessions = batch_sessions(&batch);
        let worker = Arc::clone(&shared_apply);
        let applied = tokio::task::spawn_blocking(move || {
            let mut apply_batch = worker.lock().unwrap_or_else(PoisonError::into_inner);
            apply_batch(coalesce(batch)).into()
        })
        .await;
        match applied {
            Ok(report) => sink.settle_pane_repairs(&sessions, &report),
            Err(error) if error.is_panic() => {
                tracing::error!(
                    %error,
                    panes = sessions.len(),
                    "terminal batch worker panicked; dropping the batch and repainting its panes"
                );
                recover(&sessions);
                let report = BatchReport { panicked: sessions.clone(), rebuilt: Vec::new() };
                sink.settle_pane_repairs(&sessions, &report);
            }
            Err(error) => {
                // Cancelled: the runtime is going away, and the drain with it.
                tracing::error!(%error, "terminal batch worker stopped; closing the inbound drain");
                return;
            }
        }
        resync.settle(&mut rx, &sink);
        lock_inbound(&rx.shared).drain = DrainState::Idle;
        rx.shared.applied.notify_one();
        if channel_closed {
            return;
        }
    }
}

/// A drained batch together with whether the channel closed while collecting it.
pub struct BatchWindow {
    /// Events folded into this batch, ready for [`coalesce`].
    pub batch: Vec<InboundEvent>,
    /// `true` when `rx` closed mid-collection, so the caller must stop after
    /// applying this final batch.
    pub channel_closed: bool,
}

/// Accumulates events into one 4 ms / 100-event / [`MAX_BATCH_BYTES`] batch
/// window starting with `first`, so the coalescing bound is shared between
/// [`run_drain`] and the synchronized-frame drain in `main.rs` rather than
/// duplicated.
///
/// The byte bound is the one that holds under a firehose: an event stream the
/// count bound would happily fold into one batch can carry megabytes, and the
/// batch is applied in a single pass. `first` is always taken, so an event
/// bigger than the whole cap becomes a batch of one rather than a rejection.
pub async fn collect_batch(first: InboundEvent, rx: &mut InboundReceiver) -> BatchWindow {
    let mut bytes = payload_bytes(&first);
    let mut batch = Vec::with_capacity(MAX_BATCH_EVENTS);
    batch.push(first);
    let deadline = Instant::now() + BATCH_WINDOW;
    while batch.len() < MAX_BATCH_EVENTS && bytes < MAX_BATCH_BYTES {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match timeout(remaining, rx.recv_within(MAX_BATCH_BYTES - bytes)).await {
            Ok(InboundPoll::Event(event)) => {
                bytes += payload_bytes(&event);
                batch.push(event);
            }
            Ok(InboundPoll::Closed) => return BatchWindow { batch, channel_closed: true },
            // The next event will not fit, or the window expired: either way
            // this batch is complete.
            Ok(InboundPoll::Deferred) | Err(_) => break,
        }
    }
    BatchWindow { batch, channel_closed: false }
}

/// Why a frame never made it onto the outbound queue.
///
/// Both variants mean the same thing to a caller — the frame was *not* sent —
/// which is the property the outbound policy is built around: a refused frame
/// is refused loudly, never quietly swallowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SinkError {
    /// The negotiated server has not supplied this session's generation yet.
    InputNotReady,
    /// A mobile participant controls this session; no bytes were queued.
    SessionControlled,
    /// Rejected before enqueueing any part of a large paste.
    InputTooLarge,
    /// The IPC writer dropped its receiver, so nothing can be queued again.
    Closed,
    /// The queue is at [`OUTBOUND_QUEUE_FRAMES`] and refused this frame rather
    /// than evicting one already queued.
    Refused,
}

impl std::fmt::Display for SinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InputNotReady => {
                f.write_str("waiting for session input state; no input was sent")
            }
            Self::SessionControlled => {
                f.write_str("session input is controlled remotely; press a key to reclaim")
            }
            Self::InputTooLarge => f.write_str("paste exceeds the 4 MiB limit; no input was sent"),
            Self::Closed => f.write_str("IPC writer channel closed"),
            Self::Refused => f.write_str("outbound queue full; the server is not draining"),
        }
    }
}

/// Whether a refusal is still owed a connection teardown.
///
/// Consumed once by the connection writer, so one refusal tears exactly the
/// stream it happened on. Scoped per connection rather than latched: a refusal
/// taken while no stream was alive has no connection to tear, and carrying it
/// into the next one would livelock a client that is only trying to reconnect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TearRequest {
    Idle,
    Pending,
}

#[derive(Debug, PartialEq, Eq)]
enum OutboundAdmission {
    Open,
    RestoringRemote,
    Closed,
}

/// The bounded outbound queue's contents plus the bookkeeping the tear-on-cap
/// policy runs on.
#[derive(Debug)]
struct OutboundState {
    admission: OutboundAdmission,
    frames: VecDeque<ClientMessage>,
    paste_bytes: usize,
    /// True from the first refusal until the writer has pulled the backlog back
    /// under half the cap. The hysteresis is what keeps status feedback from
    /// alternating between refusing and clear once per frame at the boundary.
    refusing: bool,
    tear: TearRequest,
    senders: usize,
    /// Advanced each time a connection ends; see [`IpcSink::prompt_epoch`].
    prompt_epoch: u64,
}

impl OutboundState {
    /// Queues `message`, or refuses it once the queue is at
    /// [`OUTBOUND_QUEUE_FRAMES`].
    ///
    /// Nothing already queued is ever discarded. Every outbound frame is
    /// something the user did — a keystroke, a resize, a session they asked
    /// for — so a per-frame drop would not merely lose a byte, it would execute
    /// the mangled remainder. Refusing the newest frame instead keeps the
    /// failure all-or-nothing, and the refusal is reported to the caller so it
    /// can be shown rather than logged.
    fn admit(&mut self, message: ClientMessage) -> Result<(), SinkError> {
        if self.admission == OutboundAdmission::Closed {
            return Err(SinkError::Closed);
        }
        if self.admission == OutboundAdmission::RestoringRemote
            && !matches!(
                message,
                ClientMessage::SessionControlsReady
                    | ClientMessage::AttachSessions { .. }
                    | ClientMessage::Subscribe { .. }
                    | ClientMessage::Resize { .. }
                    | ClientMessage::RequestSnapshot { .. }
                    | ClientMessage::ListWindows
            )
        {
            return Err(SinkError::InputNotReady);
        }
        let paste_bytes = queued_paste_bytes(&message);
        if paste_bytes > scribe_common::protocol::MAX_ATOMIC_PASTE_BYTES {
            return Err(SinkError::InputTooLarge);
        }
        if self.frames.len() >= OUTBOUND_QUEUE_FRAMES
            || self.paste_bytes.saturating_add(paste_bytes) > MAX_QUEUED_PASTE_BYTES
        {
            self.refusing = true;
            self.tear = TearRequest::Pending;
            return Err(SinkError::Refused);
        }
        self.paste_bytes += paste_bytes;
        self.frames.push_back(message);
        Ok(())
    }

    /// Hands the writer the oldest frame, clearing the refusal once the backlog
    /// is back under half the cap.
    fn take(&mut self) -> Option<ClientMessage> {
        let message = self.frames.pop_front()?;
        self.paste_bytes = self.paste_bytes.saturating_sub(queued_paste_bytes(&message));
        if self.frames.len() * 2 <= OUTBOUND_QUEUE_FRAMES
            && self.paste_bytes * 2 <= MAX_QUEUED_PASTE_BYTES
        {
            self.refusing = false;
        }
        Some(message)
    }
}

// At most two full pastes can queue, plus the writer's one in-flight frame.
const MAX_QUEUED_PASTE_BYTES: usize = 8 * 1024 * 1024;

fn is_user_input(message: &ClientMessage) -> bool {
    matches!(message, ClientMessage::KeyInput { .. } | ClientMessage::PasteInput { .. })
}

/// An answer to a question the server asked on one connection. A restarted
/// server reuses its request ids, so on any other connection it would decide
/// another question, or hand clipboard text to whoever asks next.
fn answers_its_connection(message: &ClientMessage) -> bool {
    matches!(
        message,
        ClientMessage::ClipboardPromptResponse { .. }
            | ClientMessage::ClipboardBridgeReadReply { .. }
            | ClientMessage::AgentPromptResponse { .. }
            | ClientMessage::LanApprovalDecision { .. }
            | ClientMessage::SessionControlDecision { .. }
    )
}

fn queued_paste_bytes(message: &ClientMessage) -> usize {
    match message {
        ClientMessage::PasteInput { text, .. } => text.len(),
        _ => 0,
    }
}

/// Queue plus the two wakeups its single writer parks on: one for a queued
/// frame, one for a refusal that has to interrupt an in-progress write.
#[derive(Debug)]
struct OutboundShared {
    state: Mutex<OutboundState>,
    ready: Notify,
    tear: Notify,
}

/// Recovers a poisoned outbound lock for the same reason the inbound one is
/// recovered: every critical section is a handful of field updates that cannot
/// leave the queue half-written.
fn lock_outbound(shared: &OutboundShared) -> MutexGuard<'_, OutboundState> {
    shared.state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Takes the pending tear request, leaving the queue idle again.
fn take_tear(shared: &OutboundShared) -> bool {
    std::mem::replace(&mut lock_outbound(shared).tear, TearRequest::Idle) == TearRequest::Pending
}

/// Producer half of the bounded outbound queue, held by every [`IpcSink`] clone
/// and by the reader's attach path.
#[derive(Debug)]
pub struct OutboundSender {
    shared: Arc<OutboundShared>,
}

/// Consumer half of the bounded outbound queue, owned by the IPC thread rather
/// than by a connection: a writer that stops during an upgrade must be able to
/// resume draining the same ordered queue after the redial.
#[derive(Debug)]
pub struct OutboundReceiver {
    shared: Arc<OutboundShared>,
}

/// Standalone view of the refusal signal, so a writer can race it against an
/// in-progress socket write without borrowing the receiver it needs to requeue
/// the interrupted frame into.
#[derive(Debug)]
pub struct OutboundTear {
    shared: Arc<OutboundShared>,
}

/// Creates the bounded outbound queue the sink feeds and the IPC writer drains.
#[must_use]
pub fn outbound_channel() -> (OutboundSender, OutboundReceiver) {
    let shared = Arc::new(OutboundShared {
        state: Mutex::new(OutboundState {
            admission: OutboundAdmission::Open,
            frames: VecDeque::new(),
            paste_bytes: 0,
            refusing: false,
            tear: TearRequest::Idle,
            senders: 1,
            prompt_epoch: 0,
        }),
        ready: Notify::new(),
        tear: Notify::new(),
    });
    (OutboundSender { shared: Arc::clone(&shared) }, OutboundReceiver { shared })
}

impl OutboundSender {
    /// Queues one outbound frame without blocking the caller, which is a GPUI
    /// foreground thread and cannot wait on a socket.
    ///
    /// # Errors
    /// End the live stream on purpose so the supervisor dials again: the same
    /// tear a wedged queue asks for, with nothing refused and nothing lost.
    pub fn redial(&self) {
        lock_outbound(&self.shared).tear = TearRequest::Pending;
        self.shared.tear.notify_one();
    }

    /// Returns [`SinkError::Closed`] once the IPC writer has dropped its
    /// receiver, and [`SinkError::Refused`] when the queue is at its cap.
    pub fn send(&self, message: ClientMessage) -> Result<(), SinkError> {
        self.send_for(message, None)
    }

    /// [`Self::send`], except that an answer to a question asked at
    /// `asked_on` is dropped once that connection has ended. The check and the
    /// enqueue are one step under the queue lock, so an answer is either
    /// refused or queued in time for the end's discard to drop it.
    fn send_for(&self, message: ClientMessage, asked_on: Option<u64>) -> Result<(), SinkError> {
        let admitted = {
            let mut state = lock_outbound(&self.shared);
            if asked_on.is_some_and(|epoch| epoch != state.prompt_epoch) {
                tracing::info!("answer not sent: the connection that asked has ended");
                return Ok(());
            }
            state.admit(message)
        };
        match admitted {
            Ok(()) => {
                self.shared.ready.notify_one();
                Ok(())
            }
            Err(SinkError::Refused) => {
                // Wakes the writer out of the write that wedged the queue, so
                // the redial happens now rather than whenever the socket
                // eventually gives up.
                self.shared.tear.notify_one();
                Err(SinkError::Refused)
            }
            Err(error) => Err(error),
        }
    }
}

impl Clone for OutboundSender {
    fn clone(&self) -> Self {
        lock_outbound(&self.shared).senders += 1;
        Self { shared: Arc::clone(&self.shared) }
    }
}

impl Drop for OutboundSender {
    fn drop(&mut self) {
        let last = {
            let mut state = lock_outbound(&self.shared);
            state.senders = state.senders.saturating_sub(1);
            state.senders == 0
        };
        // `notify_one` stores a permit when no task is parked yet, so a writer
        // between its emptiness check and its await still observes the close.
        if last {
            self.shared.ready.notify_one();
        }
    }
}

/// One non-blocking look at the outbound queue.
enum OutboundPoll {
    Frame(ClientMessage),
    Empty,
    Closed,
}

impl OutboundReceiver {
    /// Waits for the next queued frame, returning `None` once the queue is
    /// drained and every sender is gone.
    pub async fn recv(&mut self) -> Option<ClientMessage> {
        loop {
            match self.poll_once() {
                OutboundPoll::Frame(message) => return Some(message),
                OutboundPoll::Closed => return None,
                OutboundPoll::Empty => self.shared.ready.notified().await,
            }
        }
    }

    /// Takes the next frame without waiting.
    #[cfg(test)]
    pub fn try_recv(&mut self) -> Option<ClientMessage> {
        lock_outbound(&self.shared).take()
    }

    /// Takes the next frame without waiting, split out of [`Self::recv`] so the
    /// queue lock is released before the await rather than merely scoped away
    /// from it.
    fn poll_once(&self) -> OutboundPoll {
        let mut state = lock_outbound(&self.shared);
        if let Some(message) = state.take() {
            return OutboundPoll::Frame(message);
        }
        if state.senders == 0 {
            return OutboundPoll::Closed;
        }
        OutboundPoll::Empty
    }

    /// Returns a frame the writer had already taken to the head of the queue.
    ///
    /// User input may have reached the peer before an error, so it is never
    /// requeued, and nor is an answer, which belongs to the failed connection.
    /// Other messages retain the existing reconnect policy and may exceed the
    /// cap by the one frame already removed for writing.
    pub fn requeue(&mut self, message: ClientMessage) {
        if is_user_input(&message) || answers_its_connection(&message) {
            tracing::warn!("delivery is uncertain; the frame will not be resent");
            return;
        }
        let mut state = lock_outbound(&self.shared);
        state.paste_bytes = state.paste_bytes.saturating_add(queued_paste_bytes(&message));
        state.frames.push_front(message);
    }

    /// Takes the pending tear request, if a send was refused since the last
    /// call. Called once when a connection opens (to drop a refusal that
    /// belonged to no stream) and once per writer iteration.
    pub fn take_tear_request(&mut self) -> bool {
        take_tear(&self.shared)
    }

    /// A handle the writer can await without holding a borrow on the receiver.
    #[must_use]
    pub fn tear_watch(&self) -> OutboundTear {
        OutboundTear { shared: Arc::clone(&self.shared) }
    }

    /// True while the queue is at its cap and refusing input.
    #[must_use]
    pub fn is_refusing(&self) -> bool {
        lock_outbound(&self.shared).refusing
    }

    /// Frames still queued behind the writer.
    #[cfg(test)]
    #[must_use]
    pub fn len(&self) -> usize {
        lock_outbound(&self.shared).frames.len()
    }
}

impl Drop for OutboundReceiver {
    fn drop(&mut self) {
        let mut state = lock_outbound(&self.shared);
        state.admission = OutboundAdmission::Closed;
        state.frames.clear();
        state.paste_bytes = 0;
    }
}

/// What became of the one frame the IPC writer had in hand.
#[derive(Debug)]
pub enum WriteOutcome {
    /// The frame reached the socket.
    Wrote,
    /// The socket failed; delivery is unknown.
    Failed(String),
    /// The outbound queue hit its cap while this write was in progress, so the
    /// stream is being torn instead of waited on.
    Torn,
}

/// Writes one frame, racing the socket against a refusal on the outbound queue.
///
/// A wedged write is exactly the state the cap detects — the queue can only
/// fill behind a writer that is not draining — so the refusal has to be able to
/// interrupt the write rather than wait it out. Cancelling mid-frame is safe
/// because the caller drops the stream: the partial frame dies with the socket
/// the server is no longer reading, and the redial starts a clean one. The
/// caller retains the frame, but requeue discards uncertain user input rather
/// than risking duplicate execution on a new connection.
pub async fn write_or_tear<W>(
    writer: &mut W,
    message: &ClientMessage,
    tear: &OutboundTear,
) -> WriteOutcome
where
    W: AsyncWriteExt + Unpin,
{
    tokio::select! {
        result = write_message(writer, message) => match result {
            Ok(()) => WriteOutcome::Wrote,
            Err(error) => WriteOutcome::Failed(error.to_string()),
        },
        () = tear.wait() => WriteOutcome::Torn,
    }
}

impl OutboundTear {
    /// Resolves once a send has been refused at the cap, consuming the request.
    ///
    /// The flag is what the wait is really on; the notification only wakes it.
    /// `notify_one` stores a permit when no task is parked, so a refusal that
    /// lands between the check and the await is still observed on the next
    /// pass instead of stranding a full queue behind a live socket.
    pub async fn wait(&self) {
        loop {
            if take_tear(&self.shared) {
                return;
            }
            self.shared.tear.notified().await;
        }
    }
}

/// One session the client is asking the server to spawn.
///
/// Grouped into a value rather than passed as five parallel arguments because
/// every field describes the same launch and they are only ever meaningful
/// together. A cold-restart replay fills it from a persisted `LaunchRecord`; a
/// new tab or pane fills it from the binding it just minted. The two are the
/// same request — the launch id names an envelope that already exists in the
/// first case and one that does not yet in the second, and the server reads
/// both the same way.
#[derive(Debug, Clone)]
pub struct SessionLaunch {
    /// The workspace region the pane belongs to.
    pub workspace_id: WorkspaceId,
    /// The grid the pane will occupy, so the PTY is spawned at the size it is
    /// about to be rendered at instead of the 80×24 default.
    pub size: TerminalSize,
    /// The directory the pane starts in.
    pub cwd: Option<PathBuf>,
    /// The program to spawn instead of a login shell. AI launches leave this
    /// empty; genuinely custom commands remain explicit here.
    pub command: Option<Vec<String>>,
    /// Structured AI intent. When present, `command` is empty and the server
    /// owns shell resolution and argv construction.
    pub ai_launch: Option<AiLaunchSpec>,
    /// Launch-only tool intent, built by the server into the same plain-tab
    /// shell argv an AI launch gets, without any AI provider tracking.
    pub shell_tool: Option<ShellTool>,
    /// A program's own resume command (OSC 7577), replayed on a cold restart.
    pub resume_program: Option<ResumeProgram>,
    /// The launch's `LaunchRecord.launch_id`, sent as the env-envelope id the
    /// server keys this session's persisted environment by. Every create path
    /// mints one: without it the session can never write an envelope.
    pub launch_id: String,
}

/// Ordered-writer handle for one correlated action completion report.
#[derive(Debug, Clone)]
pub struct ActionCompletion {
    correlation_id: u64,
    tx: OutboundSender,
}

impl ActionCompletion {
    #[must_use]
    pub fn correlation_id(&self) -> u64 {
        self.correlation_id
    }

    pub fn report(
        &self,
        outcome: scribe_common::agent::AgentActionOutcome,
        created_session_id: Option<SessionId>,
    ) -> Result<(), SinkError> {
        self.tx.send(ClientMessage::ActionCompleted {
            correlation_id: self.correlation_id,
            outcome,
            created_session_id,
        })
    }
}

/// What one unanswered `CreateSession` becomes when its answer arrives.
#[derive(Debug, Clone)]
pub enum PendingCreate {
    /// A new strip tab, optionally completing an agent action.
    Tab(Option<ActionCompletion>),
    /// A pane inside the active tab, never a strip tab.
    Pane(Option<ActionCompletion>),
}

/// Outbound half of the bridge: the GPUI-side replacement for Zed's
/// `write_to_pty`. Enqueues `ClientMessage::KeyInput` / `Resize` onto the shared
/// IPC-writer channel, which is a single ordered FIFO drained by the writer
/// task. Because the sink is independent of the inbound drain, keystrokes are
/// never queued behind an output firehose; because the channel is ordered, a
/// `Resize` enqueued before a `KeyInput` reaches the server first. The channel
/// is bounded at [`OUTBOUND_QUEUE_FRAMES`], so every enqueue can fail and every
/// caller has to say so.
#[derive(Debug, Clone)]
pub struct IpcSink {
    tx: OutboundSender,
    controlled_sessions: Arc<Mutex<SessionInputState>>,
    /// `CreateSession` frames this window has enqueued and not yet seen
    /// answered, in writer order, each under the launch id it carried. Shared
    /// by every clone because the GPUI thread mints the request and the IPC
    /// reader consumes the answer.
    pending_creates: Arc<Mutex<PendingCreates>>,
    /// Which panes panicked a worker and what repaint each is owed. Shared by
    /// every clone because the drain, the pacer and the expiry task all hold
    /// one, and a pane struck by any of them is cleared only by the drain
    /// applying a rebuild to it.
    pane_repairs: Arc<Mutex<PaneRepairs>>,
}

#[derive(Debug, Default)]
enum SessionInputState {
    #[default]
    Legacy,
    Pending,
    Ready {
        sessions: HashSet<SessionId>,
        generations: HashMap<SessionId, u64>,
    },
}

#[derive(Debug, Default)]
struct PendingCreates {
    requests: VecDeque<PendingRequest>,
    /// Latched once arrival order can no longer be trusted; only answers that
    /// name no request are affected.
    origin_uncertain: bool,
    /// Launch ids no session will ever fill a pane for: the server refused the
    /// create by name, or the session has ended. Held until the GPUI thread
    /// retires what it queued for them.
    refused: Vec<String>,
}

impl PendingCreates {
    /// Whether a session this window asked for, and still wants, may be on its
    /// way. An error that names no request may have refused any that was
    /// unanswered then, so none of those is waited for.
    fn is_awaited(&self) -> bool {
        self.requests
            .iter()
            .any(|request| !request.is_cancelled && request.standing != Standing::Doubtful)
    }

    fn is_cancelled(&self, launch_id: &str) -> bool {
        self.requests.iter().any(|request| request.is_cancelled && request.launch_id == launch_id)
    }
}

/// One unanswered `CreateSession`.
#[derive(Debug)]
struct PendingRequest {
    /// The id the request carried as `env_envelope_id`, which a server that
    /// names its answers echoes back.
    launch_id: String,
    create: PendingCreate,
    /// Typed launch intent, recorded before the request leaves this client.
    ai_origin: bool,
    /// The user closed the pane or tab it was made for; see
    /// [`IpcSink::cancel_create`].
    is_cancelled: bool,
    standing: Standing,
}

/// What this client can say of the answer to one unanswered create, cancelled
/// or not: the unnamed answer that claims a cancelled one may be the next one's.
#[derive(Debug, PartialEq, Eq)]
enum Standing {
    Open,
    /// An error that names no request has arrived since it was sent, and may
    /// have refused it.
    Doubtful,
    /// Written on a connection that has ended; see
    /// [`IpcSink::mark_earlier_creates`].
    Earlier,
}

/// The launch ids of the creates still in the outbound queue. No server has
/// seen these, so nothing received so far can be about one of them.
fn unsent_creates(state: &OutboundState) -> HashSet<&str> {
    state
        .frames
        .iter()
        .filter_map(|message| match message {
            ClientMessage::CreateSession { env_envelope_id, .. } => env_envelope_id.as_deref(),
            _ => None,
        })
        .collect()
}

/// Remove the oldest request that carried `launch_id`.
fn take_named_request(
    requests: &mut VecDeque<PendingRequest>,
    launch_id: &str,
) -> Option<PendingRequest> {
    let index = requests.iter().position(|request| request.launch_id == launch_id)?;
    requests.remove(index)
}

impl IpcSink {
    /// Wraps the IPC-writer channel sender.
    #[must_use]
    pub fn new(tx: OutboundSender) -> Self {
        Self {
            tx,
            controlled_sessions: Arc::default(),
            pending_creates: Arc::new(Mutex::new(PendingCreates::default())),
            pane_repairs: Arc::default(),
        }
    }

    /// Account for what one pass did to the panes it touched and ask the
    /// server to repaint the ones whose repair is due; see [`PaneRepairs`].
    /// `touched` is every pane the pass had work for.
    pub fn settle_pane_repairs(&self, touched: &[SessionId], report: &BatchReport) {
        let due = self.pane_repairs.lock().unwrap_or_else(PoisonError::into_inner).settle(
            touched,
            report,
            Instant::now(),
        );
        for session_id in due {
            self.request_pane_repair(session_id);
        }
    }

    /// Ask the server to send a pane whose grid a panic cost it everything
    /// again, by attaching to its session once more.
    ///
    /// The grid went with its committed image scene, so text alone does not
    /// repair it. A `RequestSnapshot` is answered with a text replay only: the
    /// server keeps believing this connection holds the scene, and every later
    /// image update is a delta against one that is no longer here. An attach
    /// is what makes the server owe the scene again, and it is the frame this
    /// client already repeats for an attached session on every tab switch. The
    /// size is left at zero so the server replays at the session's current
    /// geometry instead of resizing the PTY; the rebuild reshapes the fresh
    /// grid to match. Like every attach it is followed by its `Subscribe`.
    fn request_pane_repair(&self, session_id: SessionId) {
        let attached = self
            .attach_sessions(vec![session_id], vec![TerminalSize::default()])
            .and_then(|()| self.subscribe(vec![session_id]));
        match attached {
            Ok(()) => tracing::warn!(%session_id, "re-attached a pane after a worker panic"),
            Err(error) => tracing::warn!(%session_id, %error, "panic repair request dropped"),
        }
    }

    /// Enqueues encoded key bytes for `session_id`.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn key_input(
        &self,
        session_id: SessionId,
        data: Vec<u8>,
        dismisses_attention: bool,
    ) -> Result<(), SinkError> {
        let state = self.controlled_sessions.lock().map_err(|_| SinkError::Closed)?;
        let generation = match &*state {
            SessionInputState::Legacy => None,
            SessionInputState::Pending => return Err(SinkError::InputNotReady),
            SessionInputState::Ready { sessions, generations } => {
                if sessions.contains(&session_id) {
                    return Err(SinkError::SessionControlled);
                }
                Some(*generations.get(&session_id).ok_or(SinkError::InputNotReady)?)
            }
        };
        self.enqueue(ClientMessage::KeyInput { session_id, data, dismisses_attention, generation })
    }

    /// Replace the per-window controller inventory, shared by every sink clone.
    pub fn set_session_controls(
        &self,
        sessions: impl IntoIterator<Item = SessionId>,
        generations: HashMap<SessionId, u64>,
    ) {
        if let Ok(mut controlled) = self.controlled_sessions.lock() {
            *controlled =
                SessionInputState::Ready { sessions: sessions.into_iter().collect(), generations };
        }
    }

    /// Opt in only after the server advertises support in Welcome.
    pub fn negotiate_session_controls(&self, supported: bool) -> Result<(), SinkError> {
        if supported {
            self.enqueue(ClientMessage::SessionControlsReady)
        } else {
            *self.controlled_sessions.lock().map_err(|_| SinkError::Closed)? =
                SessionInputState::Legacy;
            Ok(())
        }
    }

    /// A new connection is about to say Hello: nothing may type until its
    /// Welcome answers what it supports, and queued input from the old
    /// connection may not ride into it.
    pub fn reset_session_controls(&self) {
        if let Ok(mut controlled) = self.controlled_sessions.lock() {
            *controlled = SessionInputState::Pending;
        }
        self.discard_connection_input();
    }

    /// The connection ended: an answer to a question it asked is refused from
    /// now on. Call before [`Self::discard_connection_input`], which drops the
    /// ones already queued, so that none slips in between.
    pub fn end_prompt_epoch(&self) {
        lock_outbound(&self.tx.shared).prompt_epoch += 1;
    }

    /// The connection ended. Input written to it is of unknown outcome and is
    /// never replayed, and answers to its questions go with it; the capability
    /// state stays as it was so a window that never reconnects keeps its last
    /// answer rather than a pending one.
    pub fn discard_connection_input(&self) {
        let mut state = lock_outbound(&self.tx.shared);
        state.frames.retain(|message| {
            !is_user_input(message)
                && !answers_its_connection(message)
                && !matches!(message, ClientMessage::SessionControlsReady)
        });
        state.paste_bytes = 0;
        state.refusing = state.frames.len() >= OUTBOUND_QUEUE_FRAMES;
    }

    /// Discard all work queued for a remote stream and wait for fresh input controls.
    /// The creates among it stay on the unanswered list, which the next
    /// connection's first `SessionList` settles ([`Self::earlier_creates`]).
    /// Call after the old reader and writer stop, and again before the redial's
    /// `Hello` to discard work queued during the outage. The caller must keep
    /// producers from enqueueing stale work after the reset.
    pub fn reset_remote_outbox(&self) {
        if let Ok(mut controlled) = self.controlled_sessions.lock() {
            *controlled = SessionInputState::Pending;
        }
        let mut state = lock_outbound(&self.tx.shared);
        if state.admission != OutboundAdmission::Closed {
            state.admission = OutboundAdmission::RestoringRemote;
        }
        state.frames.clear();
        state.paste_bytes = 0;
        state.refusing = false;
        state.tear = TearRequest::Idle;
    }

    /// The replacement stream has acknowledged the restored attachments.
    pub fn finish_remote_restore(&self) {
        let mut state = lock_outbound(&self.tx.shared);
        if state.admission == OutboundAdmission::RestoringRemote {
            state.admission = OutboundAdmission::Open;
        }
    }

    /// A legacy sink without control negotiation keeps existing paste chunking.
    /// A reconnecting desktop waits for its new generation inventory.
    pub fn atomic_paste(&self, session_id: SessionId, text: &str) -> Result<bool, SinkError> {
        let state = self.controlled_sessions.lock().map_err(|_| SinkError::Closed)?;
        let (sessions, generations) = match &*state {
            SessionInputState::Legacy => return Ok(false),
            SessionInputState::Pending => return Err(SinkError::InputNotReady),
            SessionInputState::Ready { sessions, generations } => (sessions, generations),
        };
        if sessions.contains(&session_id) {
            return Err(SinkError::SessionControlled);
        }
        let generation = Some(*generations.get(&session_id).ok_or(SinkError::InputNotReady)?);
        if text.len() > scribe_common::protocol::MAX_ATOMIC_PASTE_BYTES {
            return Err(SinkError::InputTooLarge);
        }
        self.enqueue(ClientMessage::PasteInput { session_id, text: text.to_owned(), generation })?;
        Ok(true)
    }

    /// Enqueues a resize for `session_id`, ahead of any later `KeyInput`.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn resize(&self, session_id: SessionId, size: TerminalSize) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::Resize { session_id, size })
    }

    /// Asks the program behind `session_id` to render frames for a tab mirror
    /// of `size`, on open and on every resize.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn mirror_viewport(
        &self,
        session_id: SessionId,
        size: TerminalSize,
    ) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::MirrorViewport { session_id, size })
    }

    /// Tells the program behind `session_id` its tab mirror closed.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn mirror_close(&self, session_id: SessionId) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::MirrorClose { session_id })
    }

    /// Scrolls the mirror the program renders for `session_id` by `delta`
    /// rows, positive back into its history.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn mirror_scroll(&self, session_id: SessionId, delta: i32) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::MirrorScroll { session_id, delta })
    }

    /// Announces that the client reapplied an on-disk config edit, so the
    /// server re-reads the same file and swaps its own live surfaces (clipboard
    /// policy, env store, remote/share listeners) in the same round trip.
    ///
    /// Emitted on every accepted reload of a local window, matching the legacy
    /// client's unconditional `finish_config_reload` send: the server decides
    /// for itself which of its surfaces actually changed. A remote window does
    /// not call this: the file is not the host's.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn config_reloaded(&self) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::ConfigReloaded)
    }

    /// Requests a session — a new tab, a new pane, or one pane of a
    /// cold-restart replay.
    ///
    /// `command` spawns an explicit program instead of the login shell, which
    /// is how the AI-tab shortcuts open Claude Code / Codex, and how a replay
    /// relaunches a custom or provider-resume pane. `split_direction` stays
    /// `None` because the caller has already placed the pane; the server only
    /// needs to know which workspace it belongs to.
    ///
    /// `launch.launch_id` rides along as the env-envelope id, so a replayed
    /// pane comes back with the variables it had before the restart and a
    /// brand-new one has an envelope to start persisting into. Sending no id
    /// is what left fresh sessions unable to ever write one.
    ///
    /// The request is counted before it is enqueued so the reader can recognise
    /// its answer; see [`Self::claim_pending_create`]. Counting afterwards would
    /// race the writer task, which can put the frame on the wire and have the
    /// answer back before this thread resumes.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn create_session(&self, launch: SessionLaunch) -> Result<(), SinkError> {
        self.enqueue_create_session(launch, PendingCreate::Tab(None))
    }

    /// Enqueue a strip-tab creation whose reply completes a correlated action.
    pub fn create_session_for_action(
        &self,
        launch: SessionLaunch,
        completion: ActionCompletion,
    ) -> Result<(), SinkError> {
        self.enqueue_create_session(launch, PendingCreate::Tab(Some(completion)))
    }

    /// Enqueue a pane creation inside the active tab.
    pub fn create_pane_session(&self, launch: SessionLaunch) -> Result<(), SinkError> {
        self.enqueue_create_session(launch, PendingCreate::Pane(None))
    }

    /// Enqueue a pane creation whose reply completes a correlated action.
    pub fn create_pane_session_for_action(
        &self,
        launch: SessionLaunch,
        completion: ActionCompletion,
    ) -> Result<(), SinkError> {
        self.enqueue_create_session(launch, PendingCreate::Pane(Some(completion)))
    }

    fn enqueue_create_session(
        &self,
        launch: SessionLaunch,
        pending_create: PendingCreate,
    ) -> Result<(), SinkError> {
        let mut pending = self.pending_creates.lock().unwrap_or_else(PoisonError::into_inner);
        pending.requests.push_back(PendingRequest {
            launch_id: launch.launch_id.clone(),
            create: pending_create,
            ai_origin: launch.ai_launch.is_some() || launch.shell_tool == Some(ShellTool::Pi),
            is_cancelled: false,
            standing: Standing::Open,
        });
        let result = self.enqueue(ClientMessage::CreateSession {
            workspace_id: launch.workspace_id,
            split_direction: None,
            cwd: launch.cwd,
            size: Some(launch.size),
            command: launch.command,
            ai_launch: launch.ai_launch,
            shell_tool: launch.shell_tool,
            env_envelope_id: Some(launch.launch_id),
            resume_program: launch.resume_program.map(Box::new),
        });
        if result.is_err() {
            pending.requests.pop_back();
        }
        result
    }

    /// Claim the oldest unanswered [`Self::create_session`], for an answer
    /// that does not say which request it answers.
    ///
    /// An older server's `SessionCreated` carries no echo of the request, and
    /// neither does any answer on a remote connection, so the two are matched
    /// by the FIFO order the single ordered writer channel guarantees. That
    /// order cannot survive a refusal or a lost answer, which is why an answer
    /// that names its request goes through [`Self::claim_named_create`]
    /// instead. A claimed answer means the session is *already* attached to this
    /// connection: the server installed this window's sink while starting it and
    /// spawned the PTY at the geometry the request named, so re-attaching would
    /// only re-point a sink that is already correct, pay for a whole replay of a
    /// terminal with nothing in it, and drive the PTY through a second grid.
    ///
    /// A `SessionCreated` with no claim outstanding is the server acknowledging
    /// an `AttachSessions`, which has to keep attaching.
    pub fn claim_pending_create(&self) -> Option<(PendingCreate, Option<bool>)> {
        let mut pending = self.pending_creates.lock().unwrap_or_else(PoisonError::into_inner);
        let request = pending.requests.pop_front()?;
        // If it was refused after all, this answer was the next one's.
        if request.standing == Standing::Doubtful
            && let Some(next) = pending.requests.front_mut()
            && next.standing == Standing::Open
            && !unsent_creates(&lock_outbound(&self.tx.shared)).contains(next.launch_id.as_str())
        {
            next.standing = Standing::Doubtful;
        }
        Some((request.create, (!pending.origin_uncertain).then_some(request.ai_origin)))
    }

    /// The launch id [`Self::claim_pending_create`] would claim.
    pub fn oldest_create(&self) -> Option<String> {
        let pending = self.pending_creates.lock().unwrap_or_else(PoisonError::into_inner);
        pending.requests.front().map(|request| request.launch_id.clone())
    }

    /// Run `close` unless a session this window asked for may be on its way.
    ///
    /// No create is admitted and no answer claimed until `close` returns, so a
    /// `CloseWindow` it queues never ends up behind a create it did not see.
    pub fn unless_awaiting_create<R>(&self, close: impl FnOnce() -> R) -> Option<R> {
        let pending = self.pending_creates.lock().unwrap_or_else(PoisonError::into_inner);
        (!pending.is_awaited()).then(close)
    }

    /// Claim the unanswered create that carried `launch_id`, wherever it sits.
    ///
    /// The server echoes the id on the genuine create answer, so an answer
    /// takes its own request and an older one that was refused or never
    /// answered stays behind as an inert leftover instead of shifting every
    /// later pairing. The origin is the request's own, so it is trusted even
    /// after arrival order stopped being. Ids are minted per launch; should
    /// two requests share one, they are claimed oldest first. A cancelled
    /// create is not claimed ([`Self::is_cancelled`]).
    pub fn claim_named_create(&self, launch_id: &str) -> Option<(PendingCreate, Option<bool>)> {
        let mut pending = self.pending_creates.lock().unwrap_or_else(PoisonError::into_inner);
        if pending.is_cancelled(launch_id) {
            return None;
        }
        let request = take_named_request(&mut pending.requests, launch_id)?;
        Some((request.create, Some(request.ai_origin)))
    }

    /// The user closed the pane that waits on `launch_id`: the session that
    /// answers it by name is to be closed instead of shown.
    ///
    /// Returns what was waiting on the create so the caller can report the
    /// failure, once. `None` when it is no longer unanswered. An answer that
    /// names nothing still claims the request in its turn, as if it had not
    /// been cancelled.
    pub fn cancel_create(&self, launch_id: &str) -> Option<PendingCreate> {
        let mut pending = self.pending_creates.lock().unwrap_or_else(PoisonError::into_inner);
        let request = pending.requests.iter_mut().find(|request| request.launch_id == launch_id)?;
        request.is_cancelled = true;
        let left = match request.create {
            PendingCreate::Tab(_) => PendingCreate::Tab(None),
            PendingCreate::Pane(_) => PendingCreate::Pane(None),
        };
        Some(std::mem::replace(&mut request.create, left))
    }

    /// Whether the create that carried `launch_id` is unanswered and cancelled.
    /// The record goes with the request: [`Self::refuse_named_create`].
    pub fn is_cancelled(&self, launch_id: &str) -> bool {
        self.pending_creates.lock().unwrap_or_else(PoisonError::into_inner).is_cancelled(launch_id)
    }

    /// Retire the unanswered create the server refused by name.
    ///
    /// Returns what was waiting on it so the caller can report the failure,
    /// and remembers the id for [`Self::take_refused_creates`]. `None` when
    /// nothing is outstanding under that id, which leaves every queue as it
    /// was.
    pub fn refuse_named_create(&self, launch_id: &str) -> Option<PendingCreate> {
        let mut pending = self.pending_creates.lock().unwrap_or_else(PoisonError::into_inner);
        let request = take_named_request(&mut pending.requests, launch_id)?;
        pending.refused.push(request.launch_id);
        Some(request.create)
    }

    /// The session `launch_id` started has ended, so a pane that still waits
    /// for it waits for nothing.
    pub fn retire_launch(&self, launch_id: String) {
        let mut pending = self.pending_creates.lock().unwrap_or_else(PoisonError::into_inner);
        pending.refused.push(launch_id);
    }

    /// Hand the GPUI thread the launch ids refused since it last asked, so it
    /// can retire the launch binding and the pane it queued for each.
    pub fn take_refused_creates(&self) -> Vec<String> {
        let mut pending = self.pending_creates.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut pending.refused)
    }

    /// Retire origin authority, not queued delivery or pane/tab completions.
    ///
    /// An error that names no request leaves arrival order unprovable until the
    /// next connection. Only answers claimed by arrival order are affected: one
    /// that names its request carries its own proof. Session-keyed retained
    /// origin and server metadata remain independent.
    pub fn invalidate_pending_create_origin(&self) {
        let mut pending = self.pending_creates.lock().unwrap_or_else(PoisonError::into_inner);
        pending.origin_uncertain = true;
        // Locked in the order create admission takes them.
        let state = lock_outbound(&self.tx.shared);
        let unsent = unsent_creates(&state);
        for request in &mut pending.requests {
            if request.standing == Standing::Open && !unsent.contains(request.launch_id.as_str()) {
                request.standing = Standing::Doubtful;
            }
        }
    }

    /// A new connection is about to say Hello: mark every unanswered create
    /// whose frame is no longer queued. It went out on a stream that has ended,
    /// so nothing on the new one answers it. A create still queued is delivered
    /// on the new stream like any other.
    ///
    /// The marked ones are gone before the first create answer can arrive
    /// ([`Self::earlier_creates`]), so arrival order is proof again.
    pub fn mark_earlier_creates(&self) {
        // Locked in the order create admission takes them.
        let mut pending = self.pending_creates.lock().unwrap_or_else(PoisonError::into_inner);
        let state = lock_outbound(&self.tx.shared);
        let unsent = unsent_creates(&state);
        for request in &mut pending.requests {
            // The first list settles the earlier ones, and no server has seen
            // the others.
            request.standing = if unsent.contains(request.launch_id.as_str()) {
                Standing::Open
            } else {
                Standing::Earlier
            };
        }
        pending.origin_uncertain = false;
    }

    /// The launch ids [`Self::mark_earlier_creates`] marked, for the reader to
    /// claim or refuse each by name once the server has listed its sessions.
    pub fn earlier_creates(&self) -> Vec<String> {
        let pending = self.pending_creates.lock().unwrap_or_else(PoisonError::into_inner);
        let earlier =
            pending.requests.iter().filter(|request| request.standing == Standing::Earlier);
        earlier.map(|request| request.launch_id.clone()).collect()
    }

    /// Attaches `session_ids` at `dimensions`, switching which sessions stream
    /// `PtyOutput`. Used when a tab shortcut changes the focused tab.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn attach_sessions(
        &self,
        session_ids: Vec<SessionId>,
        dimensions: Vec<TerminalSize>,
    ) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::AttachSessions { session_ids, dimensions })
    }

    /// Subscribes to `session_ids` immediately after the `AttachSessions` that
    /// made them visible.
    ///
    /// The server only honours a subscription for a session this connection is
    /// already attached to, so this must stay on the same ordered channel and
    /// behind the attach — the writer FIFO guarantees both. Subscribing makes
    /// the server run its CWD-fallback check for the newly visible panes, which
    /// is how a reattached tab gets its working directory (and the workspace
    /// name derived from it) without waiting for the next shell prompt.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn subscribe(&self, session_ids: Vec<SessionId>) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::Subscribe { session_ids })
    }

    /// Asks the server for `session_id`'s authoritative per-cell screen.
    ///
    /// This client is display-only: it owns no PTY and cannot re-derive a
    /// pane's grid locally, so whenever the pane may have drifted from the
    /// server's `Term` — after a cell-metric change raises `SIGWINCH` on the
    /// PTY, or
    /// after a reattach replay failed to decode — the only way back to a
    /// correct pane is to ask for the server's current state. The reply is a
    /// `ScreenSnapshot` carrying the visible grid *and* the scrollback, which
    /// the reader applies through the common self-resetting replay encoder.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn request_snapshot(&self, session_id: SessionId) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::RequestSnapshot { session_id })
    }

    /// Ask for the server-owned Beads snapshot for one workspace.
    pub fn request_beads_board(&self, workspace_id: WorkspaceId) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::RequestBeadsBoard {
            workspace_id,
            protocol_version: scribe_common::protocol::BEADS_BOARD_PROTOCOL_VERSION,
        })
    }

    /// Ask for one uncached Beads issue detail record.
    pub fn request_beads_issue_detail(
        &self,
        workspace_id: WorkspaceId,
        issue_id: String,
    ) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::RequestBeadsIssueDetail { workspace_id, issue_id })
    }

    /// Ask for one epic-scoped Beads dependency graph.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver.
    pub fn request_beads_epic_graph(
        &self,
        workspace_id: WorkspaceId,
        epic_id: String,
    ) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::RequestBeadsEpicGraph { workspace_id, epic_id })
    }

    /// Send one typed, guarded Beads issue mutation.
    pub fn write_beads_issue(
        &self,
        (workspace_id, project_root): (WorkspaceId, std::path::PathBuf),
        issue_id: String,
        verb: BeadsIssueWrite,
        guards: BeadsIssueWriteGuards,
    ) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::BeadsIssueWrite {
            workspace_id,
            issue_id,
            verb,
            guards,
            expected_project_root: Some(project_root),
        })
    }

    /// Asks the server to terminate `session_id`, backing the `close_tab`
    /// shortcut. The tab leaves the strip once `SessionExited` arrives.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn close_session(&self, session_id: SessionId) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::CloseSession { session_id })
    }

    /// Asks the server to find `query` in `session_id`'s screen and scrollback,
    /// answered with a single `SearchResults` carrying up to `limit` spans.
    ///
    /// The search runs server-side for the same reason the snapshot does: this
    /// client is display-only and holds only the visible viewport, so it cannot
    /// match against the scrollback the user is actually searching. Sent once
    /// the find overlay's query settles, which is why the reply carries the
    /// query back — a stale answer is dropped rather than shown.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn search_request(
        &self,
        session_id: SessionId,
        query: String,
        limit: u32,
    ) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::SearchRequest { session_id, query, limit })
    }

    /// Tells the server the find overlay closed, releasing the scrollback
    /// snapshot it reused across this session's query edits (spec 017 US8-2).
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn search_closed(&self, session_id: SessionId) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::SearchClosed { session_id })
    }

    /// Asks the server to mint a workspace for the window region the
    /// `workspace_split_*` chords just opened.
    ///
    /// A workspace region is a *server* concept — it owns the accent colour,
    /// the auto-derived name — so a region the client
    /// invents locally is a layout box with nothing behind it. The reply is a
    /// single `WorkspaceInfo` carrying the real [`WorkspaceId`], which the shell
    /// adopts onto the region that asked (see `PaneShell::adopt_pending_workspace`).
    /// No id is sent because only the server may allocate one.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn create_workspace(&self) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::CreateWorkspace)
    }

    /// Tells the server that `workspace_id`'s region collapsed, so it can drop
    /// the workspace the client no longer shows.
    ///
    /// Sent only for a region the server actually minted: a region still
    /// waiting for its `WorkspaceInfo` names an id the server has never seen,
    /// and closing it would be a lie about state that never existed.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn close_workspace(&self, workspace_id: WorkspaceId) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::CloseWorkspace { workspace_id })
    }

    /// Ask the server to atomically transfer one workspace to a fresh window.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn transfer_workspace(
        &self,
        transfer_id: u64,
        workspace_id: WorkspaceId,
        target_window_id: WindowId,
    ) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::TransferWorkspace {
            transfer_id,
            workspace_id,
            target_window_id,
        })
    }

    /// Ask the server to atomically tear one tab (and its panes) out into a
    /// fresh window.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn transfer_tab(
        &self,
        transfer_id: u64,
        workspace_id: WorkspaceId,
        tab_session_id: SessionId,
        target_window_id: WindowId,
    ) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::TransferTab {
            transfer_id,
            workspace_id,
            tab_session_id,
            target_window_id,
        })
    }

    /// Ask the server to atomically move one workspace into an existing window.
    ///
    /// Ids and one structural operation only: the server derives both
    /// post-move trees from its own authoritative state.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn move_workspace(&self, request: WorkspaceMoveRequest) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::MoveWorkspace {
            move_id: request.correlation,
            workspace_id: request.workspace,
            target_window_id: request.target_window,
            target_workspace_id: request.target_workspace,
            operation: request.operation,
        })
    }

    /// Reports that `session_id` now lives in `target_workspace`.
    ///
    /// A session and a region are independent axes: a split seeds its session
    /// through the workspace the tab strip was pointing at, and the pane that
    /// adopts it may belong to a different region entirely. This is the frame
    /// that reconciles the two, so the server's session→workspace map matches
    /// what the window shows.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn move_session(
        &self,
        session_id: SessionId,
        target_workspace: WorkspaceId,
    ) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::MoveSession { session_id, target_workspace })
    }

    /// Publishes the window's current workspace/pane split tree so the server
    /// can persist it for reconnect and handoff.
    ///
    /// Sent after every tree mutation — a pane split or close, a workspace
    /// split or collapse, and the session adoption that fills a fresh pane —
    /// because the server stores the last tree it was told about and replays it
    /// in `SessionList`. A client that never reports leaves that store empty and
    /// every reconnect rebuilds a single flat pane.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn report_workspace_tree(&self, tree: WorkspaceTreeNode) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::ReportWorkspaceTree { tree })
    }

    /// Sends this machine's decision about a phone's control of a session:
    /// taking it back, or answering the phone's request for it.
    ///
    /// The intent is lowered here rather than in the view so the shell never
    /// hand-builds the frame; the mapping lives once in
    /// [`ControlIntent::into_message`].
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn control_intent(&self, intent: ControlIntent) -> Result<(), SinkError> {
        self.enqueue(intent.into_message())
    }

    /// Confirms the pending update, so the server downloads, verifies, and
    /// installs it and reports each step back as `UpdateProgress`. Sent when the
    /// user picks "Update Now" in the centred status-bar CTA's confirmation.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn trigger_update(&self) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::TriggerUpdate)
    }

    /// Dismisses the pending update, so the server stops re-notifying about
    /// this version. Sent when the user picks "Later" (or presses Esc) in the
    /// centred status-bar CTA's confirmation.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn dismiss_update(&self) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::DismissUpdate)
    }

    /// Hide one repository's currently rendered CI head across its attached views.
    pub fn dismiss_ci_run(&self, repo_root: PathBuf, head_sha: String) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::DismissCiRun { repo_root, head_sha })
    }

    /// Start or stop server-owned job-detail fetching for one open trace panel.
    pub fn set_ci_run_details_interest(
        &self,
        repo_root: PathBuf,
        head_sha: String,
        interested: bool,
    ) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::SetCiRunDetailsInterest { repo_root, head_sha, interested })
    }

    /// Asks the server to destroy `window_id` and every session it owns, which
    /// is the close dialog's "Kill Window". The server answers `WindowClosed`
    /// and the shell exits on that acknowledgement, never on this send.
    ///
    /// The id is the one `Welcome` handed this connection: the server refuses a
    /// `CloseWindow` naming any other window.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn close_window(&self, window_id: WindowId) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::CloseWindow { window_id })
    }

    /// Asks the server to bring every window down gracefully, which is the
    /// close dialog's "Quit Scribe". The server answers every connected client
    /// — this one included — with `QuitRequested`; sessions are preserved.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn quit_all(&self) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::QuitAll)
    }

    /// Polls the server for the windows it knows about, answered with a single
    /// `WindowList`. Drives the status bar's owning-machine remote-control
    /// summary, so it is only sent while `remote.enabled` makes that summary
    /// meaningful.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn list_windows(&self) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::ListWindows)
    }

    /// Answers a pending feature-014 LAN device approval with the owning user's
    /// decision, echoing the `request_id` the server's `LanApprovalRequest`
    /// correlated the held connection by.
    ///
    /// `approve` writes a `TrustedDevice` and lets the peer attach; `false`
    /// refuses and reveals nothing. This is deliberately the ONLY way a decision
    /// leaves the client: the server ignores a decision arriving over any remote
    /// transport, so it must ride this local session connection.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn lan_approval_decision(
        &self,
        request_id: u64,
        approve: bool,
        asked_on: u64,
    ) -> Result<(), SinkError> {
        self.tx.send_for(ClientMessage::LanApprovalDecision { request_id, approve }, Some(asked_on))
    }

    /// Which connection a question belongs to. Read it while still holding the
    /// lock of the slot the question is taken from, and pass it back with the
    /// answer: one asked on a connection that has since ended is not sent.
    pub fn prompt_epoch(&self) -> u64 {
        lock_outbound(&self.tx.shared).prompt_epoch
    }

    /// Asks the local server which LAN peers it has discovered over mDNS on the
    /// current network, answered with a single `LanPeerList`.
    ///
    /// Served from THIS machine's own discovery view and refused over any remote
    /// transport, so it is only sent while the client is on its local socket and
    /// `remote.lan.enabled` makes the answer meaningful.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn list_lan_peers(&self) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::ListLanPeers)
    }

    /// Answers a spec-010 OSC 52 message the server sent this client.
    ///
    /// The two answers — `ClipboardPromptResponse` for a confirmation overlay
    /// and `ClipboardBridgeReadReply` for a host clipboard read — are built by
    /// [`scribe_client::clipboard`] from the parked request, because only
    /// that module knows how a `BridgeError` collapses onto the reply. This
    /// method is the seam that puts the finished frame on the ordered writer
    /// channel; anything else is refused rather than sent, so the clipboard
    /// path cannot become a generic escape hatch onto the wire.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn clipboard_answer(&self, message: ClientMessage, asked_on: u64) -> Result<(), SinkError> {
        debug_assert!(
            matches!(
                message,
                ClientMessage::ClipboardPromptResponse { .. }
                    | ClientMessage::ClipboardBridgeReadReply { .. }
            ),
            "clipboard_answer takes only the two spec-010 client answers",
        );
        self.tx.send_for(message, Some(asked_on))
    }

    /// Answers a pending spec-027 agent capability prompt with the user's
    /// decision, echoing the `prompt_id` the server's `AgentPromptRequest`
    /// parked the agent's call behind.
    ///
    /// The reply is not optional: the server holds the agent request until this
    /// `prompt_id` resolves or its timeout elapses, so a Deny — including the
    /// Esc / backdrop default — is sent just as deliberately as an Allow. The
    /// decision reuses the four-way clipboard enum because
    /// `ClientMessage::AgentPromptResponse` carries exactly that type.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn agent_prompt_response(
        &self,
        prompt_id: PromptId,
        decision: ClipboardDecision,
        asked_on: u64,
    ) -> Result<(), SinkError> {
        self.tx.send_for(ClientMessage::AgentPromptResponse { prompt_id, decision }, Some(asked_on))
    }

    /// Asks the local server which machines are on its tailnet,
    /// answered with a single `RemotePeerList` (feature 013).
    ///
    /// Served from THIS machine's own `LocalAPI` view and refused over any
    /// remote transport, so it is only sent while the client is on its local
    /// socket and `remote.enabled` makes the answer meaningful.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn list_remote_peers(&self) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::ListRemotePeers)
    }

    /// Asks the server to route one automation action to the window's registered
    /// controller, answered with a single `ActionDispatched` naming the window it
    /// reached (feature 013 automation).
    ///
    /// `window_id: None` means "the window this connection registered"; the
    /// server refuses any other id from a registered connection, so that is the
    /// only value the client ever sends. In a shared window the controller is
    /// the machine that owns it, which is why a guest offers it the actions the
    /// server would refuse from the guest itself.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn dispatch_action(
        &self,
        window_id: Option<WindowId>,
        action: AutomationAction,
    ) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::DispatchAction { window_id, action })
    }

    /// Build a completion handle that may follow work onto another window's
    /// backend while still reporting on this action's original connection.
    #[must_use]
    pub fn action_completion(&self, correlation_id: u64) -> ActionCompletion {
        ActionCompletion { correlation_id, tx: self.tx.clone() }
    }

    /// Report the execution result for one correlated automation action.
    pub fn action_completed(
        &self,
        correlation_id: u64,
        outcome: scribe_common::agent::AgentActionOutcome,
        created_session_id: Option<SessionId>,
    ) -> Result<(), SinkError> {
        self.action_completion(correlation_id).report(outcome, created_session_id)
    }

    /// Reports a pane focus transition so the server can relay CSI focus events
    /// (`\x1b[I` / `\x1b[O`) to PTY applications that enabled DECSET 1004.
    ///
    /// Sent for a window activation change and for a tab switch alike: both
    /// collapse to the same gained/lost pair before they reach the sink.
    ///
    /// # Errors
    /// Returns [`SinkError`] when the writer task has dropped its receiver, or
    /// when the bounded outbound queue is at its cap and refusing frames.
    pub fn focus_changed(
        &self,
        gained: Option<SessionId>,
        lost: Option<SessionId>,
    ) -> Result<(), SinkError> {
        self.enqueue(ClientMessage::FocusChanged { gained, lost })
    }

    fn enqueue(&self, message: ClientMessage) -> Result<(), SinkError> {
        self.tx.send(message)
    }

    /// Drop this connection and dial again, for a handshake that has to say
    /// something a live connection cannot: taking a displaced window back.
    pub fn redial(&self) {
        self.tx.redial();
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::Path,
        sync::{Arc, Mutex},
        time::Instant,
    };

    use super::*;

    /// Recorded per-batch `write_output` calls captured by the drain test.
    type RecordedBatches = Arc<Mutex<Vec<Vec<(SessionId, Vec<u8>)>>>>;

    fn push_batch(recorded: &RecordedBatches, batch: CoalescedBatch) {
        if let Ok(mut guard) = recorded.lock() {
            guard.push(
                batch
                    .into_iter()
                    .filter_map(|(id, op)| match op {
                        PaneOp::Output(bytes) | PaneOp::Rebuild { bytes, .. } => Some((id, bytes)),
                        PaneOp::PromptMark { .. }
                        | PaneOp::ScrollBottom
                        | PaneOp::TrimScrollback { .. }
                        | PaneOp::TerminalImageLive(_)
                        | PaneOp::TerminalImageReplay(_) => None,
                    })
                    .collect(),
            );
        }
    }

    #[tokio::test]
    async fn atomic_paste_is_capability_gated_and_byte_bounded() {
        let (sender, mut receiver) = outbound_channel();
        let sink = IpcSink::new(sender);
        let session = SessionId::new();
        assert!(!sink.atomic_paste(session, "legacy").unwrap());
        assert!(receiver.try_recv().is_none());
        sink.set_session_controls([], HashMap::from([(session, 0)]));
        let text = "x".repeat(scribe_common::protocol::MAX_ATOMIC_PASTE_BYTES);
        assert!(sink.atomic_paste(session, &text).unwrap());
        assert!(sink.atomic_paste(session, &text).unwrap());
        assert_eq!(sink.atomic_paste(session, "one more byte"), Err(SinkError::Refused));
        assert_eq!(receiver.len(), 2);
        assert!(
            matches!(receiver.recv().await, Some(ClientMessage::PasteInput { text: payload, .. }) if payload.len() == text.len())
        );
        assert!(!receiver.is_refusing());
        assert!(sink.atomic_paste(session, "next").unwrap());
        sink.set_session_controls([session], HashMap::from([(session, 1)]));
        assert_eq!(sink.atomic_paste(session, "blocked"), Err(SinkError::SessionControlled));
        sink.reset_session_controls();
        assert_eq!(sink.atomic_paste(session, "not ready"), Err(SinkError::InputNotReady));
        sink.negotiate_session_controls(false).unwrap();
        assert!(!sink.atomic_paste(session, "old server").unwrap());
        assert!(receiver.try_recv().is_none(), "old servers must not receive an unknown opt-in");
        sink.reset_session_controls();
        sink.negotiate_session_controls(true).unwrap();
        assert!(matches!(receiver.recv().await, Some(ClientMessage::SessionControlsReady)));
        assert_eq!(sink.key_input(session, b"early".to_vec(), true), Err(SinkError::InputNotReady));
        sink.negotiate_session_controls(true).unwrap();
        sink.reset_session_controls();
        sink.negotiate_session_controls(false).unwrap();
        assert!(receiver.try_recv().is_none(), "readiness is scoped to its connection");
    }

    #[tokio::test]
    async fn session_control_blocks_every_sink_clone_without_blocking_other_panes() {
        let (sender, mut receiver) = outbound_channel();
        let sink = IpcSink::new(sender);
        let cloned = sink.clone();
        let controlled = SessionId::new();
        let other = SessionId::new();
        sink.set_session_controls([controlled], HashMap::from([(controlled, 1), (other, 0)]));
        assert_eq!(
            cloned.key_input(controlled, b"paste or key".to_vec(), true),
            Err(SinkError::SessionControlled)
        );
        sink.key_input(other, b"ok".to_vec(), true).unwrap();
        assert!(
            matches!(receiver.recv().await, Some(ClientMessage::KeyInput { session_id, generation: Some(0), .. }) if session_id == other)
        );
        sink.set_session_controls([], HashMap::from([(controlled, 2), (other, 0)]));
        cloned.key_input(controlled, b"reclaimed".to_vec(), true).unwrap();
        assert!(
            matches!(receiver.recv().await, Some(ClientMessage::KeyInput { session_id, generation: Some(2), .. }) if session_id == controlled)
        );
    }

    fn flood(in_tx: &InboundSender, pane: SessionId, count: u32) {
        for _ in 0..count {
            in_tx.send(output(pane, b"A")).unwrap();
        }
    }

    /// Fills the outbound queue to its cap, then asserts the next send past it
    /// is refused rather than absorbed.
    fn fill_to_cap_then_refuse(sink: &IpcSink, pane: SessionId) {
        for _ in 0..OUTBOUND_QUEUE_FRAMES {
            sink.key_input(pane, b"b".to_vec(), true).unwrap();
        }
        assert_eq!(sink.key_input(pane, b"c".to_vec(), true), Err(SinkError::Refused));
    }

    /// A socket that accepts nothing, ever — the state a server that has stopped
    /// reading leaves the client's writer in, and the only state in which the
    /// outbound queue can actually reach its cap.
    struct WedgedWriter;

    impl tokio::io::AsyncWrite for WedgedWriter {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            std::task::Poll::Pending
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Pending
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Pending
        }
    }

    /// A sink whose receiver is kept alive, for drains whose resync path is not
    /// under test.
    fn idle_sink() -> (IpcSink, OutboundReceiver) {
        let (out_tx, out_rx) = outbound_channel();
        (IpcSink::new(out_tx), out_rx)
    }

    fn output(session_id: SessionId, bytes: &[u8]) -> InboundEvent {
        InboundEvent::PaneOutput { session_id, bytes: bytes.to_vec() }
    }

    fn sample_size() -> TerminalSize {
        TerminalSize { cols: 80, rows: 24, cell_width: 8, cell_height: 16 }
    }

    fn sample_launch() -> SessionLaunch {
        SessionLaunch {
            workspace_id: WorkspaceId::new(),
            size: sample_size(),
            cwd: None,
            command: None,
            ai_launch: None,
            shell_tool: None,
            launch_id: "launch".to_owned(),
            resume_program: None,
        }
    }

    /// Builds a strictly-alternating two-pane firehose plus the expected
    /// per-pane byte streams.
    fn firehose(
        count: u32,
        first: SessionId,
        second: SessionId,
    ) -> (Vec<InboundEvent>, Vec<u8>, Vec<u8>) {
        let mut events = Vec::new();
        let mut expected_first = Vec::new();
        let mut expected_second = Vec::new();
        for index in 0..count {
            let byte: u8 = (index % 251).try_into().unwrap();
            let even = index % 2 == 0;
            let pane = if even { first } else { second };
            events.push(output(pane, &[byte]));
            if even {
                expected_first.push(byte);
            } else {
                expected_second.push(byte);
            }
        }
        (events, expected_first, expected_second)
    }

    /// Concatenates one pane's bytes across all recorded batches in order.
    fn reconstruct(batches: &[Vec<(SessionId, Vec<u8>)>], pane: SessionId) -> Vec<u8> {
        batches
            .iter()
            .flatten()
            .filter(|(id, _)| *id == pane)
            .flat_map(|(_, bytes)| bytes.iter().copied())
            .collect()
    }

    fn assert_key_input(message: &ClientMessage, expected: &[u8]) {
        match message {
            ClientMessage::KeyInput { data, .. } => assert_eq!(data.as_slice(), expected),
            other => panic!("expected KeyInput, got {other:?}"),
        }
    }

    // @lat: [[test#GPUI IPC Bridge#Coalesce collapses per pane]]
    #[test]
    fn coalesce_collapses_per_pane_preserving_first_seen_order() {
        let first = SessionId::new();
        let second = SessionId::new();
        let batch = coalesce([
            output(first, b"1"),
            output(second, b"x"),
            output(first, b"2"),
            output(second, b"y"),
            output(first, b"3"),
        ]);

        assert!(!batch.is_empty());
        assert!(coalesce(std::iter::empty()).is_empty());
        assert_eq!(
            batch.into_iter().collect::<Vec<_>>(),
            vec![
                (first, PaneOp::Output(b"123".to_vec())),
                (second, PaneOp::Output(b"xy".to_vec())),
            ]
        );
    }

    // @lat: [[test#GPUI IPC Bridge#Rebuilds bound the output runs around them]]
    #[test]
    fn coalesce_keeps_a_rebuild_out_of_the_runs_around_it() {
        let pane = SessionId::new();
        let rebuild = InboundEvent::PaneRebuild {
            session_id: pane,
            bytes: b"\x1bcreplay".to_vec(),
            cols: 80,
            rows: 24,
            scrollback_rows: 7,
        };
        let batch = coalesce([
            output(pane, b"before"),
            rebuild.clone(),
            output(pane, b"after"),
            output(pane, b"more"),
        ]);

        // The runs on either side stay separate ops, so no committed frame can
        // span the rebuild; output behind it still coalesces normally.
        let entries = batch.into_iter().collect::<Vec<_>>();
        assert_eq!(
            entries,
            vec![
                (pane, PaneOp::Output(b"before".to_vec())),
                (
                    pane,
                    PaneOp::Rebuild {
                        bytes: b"\x1bcreplay".to_vec(),
                        cols: 80,
                        rows: 24,
                        scrollback_rows: 7,
                    },
                ),
                (pane, PaneOp::Output(b"aftermore".to_vec())),
            ]
        );
        // Queue-level re-coalescing runs the batch back through the same rule,
        // so the boundary has to survive the round trip that overflow takes.
        assert_eq!(rehydrate(entries[1].clone()), rebuild);
    }

    // @lat: [[test#GPUI IPC Bridge#Prompt marks split a pane's output run]]
    #[test]
    fn coalesce_keeps_positional_events_between_output_runs() {
        let pane = SessionId::new();
        let other = SessionId::new();
        let batch = coalesce([
            output(pane, b"before"),
            output(other, b"bg"),
            InboundEvent::PromptMark {
                session_id: pane,
                kind: PromptMarkKind::PromptStart,
                exit_code: None,
            },
            output(pane, b"after"),
            InboundEvent::ScrollBottom { session_id: pane },
            output(pane, b"tail"),
        ]);

        assert_eq!(
            batch.into_iter().collect::<Vec<_>>(),
            vec![
                (pane, PaneOp::Output(b"before".to_vec())),
                (other, PaneOp::Output(b"bg".to_vec())),
                (pane, PaneOp::PromptMark { kind: PromptMarkKind::PromptStart, exit_code: None }),
                (pane, PaneOp::Output(b"after".to_vec())),
                (pane, PaneOp::ScrollBottom),
                (pane, PaneOp::Output(b"tail".to_vec())),
            ]
        );
    }

    // @lat: [[test#GPUI IPC Bridge#Drain coalesces firehose]]
    #[tokio::test]
    async fn drain_coalesces_firehose_into_few_per_pane_batches() {
        let first = SessionId::new();
        let second = SessionId::new();
        let (events, expected_first, expected_second) = firehose(300, first, second);

        let (tx, rx) = inbound_channel();
        for event in events {
            tx.send(event).unwrap();
        }
        drop(tx);

        let recorded: RecordedBatches = Arc::new(Mutex::new(Vec::new()));
        let collector = Arc::clone(&recorded);
        let (sink, _out_rx) = idle_sink();
        run_drain(rx, sink, move |batch| push_batch(&collector, batch), |_| {}).await;

        let batches = recorded.lock().unwrap();
        // 300 events / 100-event cap = 3 batches; two panes each = at most 6 writes.
        let total_writes: usize = batches.iter().map(Vec::len).sum();
        assert!(total_writes <= 6, "expected coalescing, got {total_writes} write_output calls");
        assert_eq!(reconstruct(&batches, first), expected_first);
        assert_eq!(reconstruct(&batches, second), expected_second);
    }

    /// One server frame's worth of output, sized so the byte ceiling is the
    /// bound a firehose reaches first.
    fn frame() -> Vec<u8> {
        vec![b'A'; 64 * 1024]
    }

    /// Total [`PaneOp::Output`] payload each recorded batch carried.
    fn batch_bytes(batches: &[Vec<(SessionId, Vec<u8>)>]) -> Vec<usize> {
        batches.iter().map(|batch| batch.iter().map(|(_, bytes)| bytes.len()).sum()).collect()
    }

    // @lat: [[test#GPUI IPC Bridge#Batch byte cap splits a drain]]
    #[tokio::test]
    async fn drain_splits_a_multi_megabyte_backlog_at_the_byte_cap() {
        let pane = SessionId::new();
        let (in_tx, in_rx) = inbound_channel();

        // Forty 64 KiB frames: under both queue bounds, so nothing is dropped,
        // and under the 100-event bound, so bytes are the only bound left.
        let frames = 40;
        for _ in 0..frames {
            in_tx.send(output(pane, &frame())).unwrap();
        }
        drop(in_tx);

        let recorded: RecordedBatches = Arc::new(Mutex::new(Vec::new()));
        let collector = Arc::clone(&recorded);
        let (sink, _out_rx) = idle_sink();
        run_drain(in_rx, sink, move |batch| push_batch(&collector, batch), |_| {}).await;

        let sizes = batch_bytes(&recorded.lock().unwrap());
        assert_eq!(sizes.iter().sum::<usize>(), frames * frame().len(), "the cap must not drop");
        assert!(
            sizes.iter().all(|&bytes| bytes <= MAX_BATCH_BYTES),
            "batches must stay under {MAX_BATCH_BYTES} bytes, got {sizes:?}"
        );
        assert!(
            sizes.len() >= 3,
            "2.5 MiB has to split into at least three batches, got {sizes:?}"
        );
    }

    // @lat: [[test#GPUI IPC Bridge#Oversize event drains alone]]
    #[tokio::test]
    async fn event_larger_than_the_byte_cap_is_drained_alone() {
        let pane = SessionId::new();
        let (in_tx, in_rx) = inbound_channel();

        let oversize = vec![b'B'; 2 * MAX_BATCH_BYTES];
        in_tx.send(output(pane, b"before")).unwrap();
        in_tx.send(output(pane, &oversize)).unwrap();
        in_tx.send(output(pane, b"after")).unwrap();
        drop(in_tx);

        let recorded: RecordedBatches = Arc::new(Mutex::new(Vec::new()));
        let collector = Arc::clone(&recorded);
        let (sink, _out_rx) = idle_sink();
        run_drain(in_rx, sink, move |batch| push_batch(&collector, batch), |_| {}).await;

        let batches = recorded.lock().unwrap();
        assert_eq!(
            batch_bytes(&batches),
            vec![b"before".len(), oversize.len(), b"after".len()],
            "an oversize event neither merges with its neighbours nor is rejected"
        );
    }

    #[tokio::test]
    async fn remote_restore_waits_for_publication_without_evicting_an_oversized_pane() {
        let (tx, rx) = inbound_channel();
        let (sink, mut out) = idle_sink();
        let first = SessionId::new();
        let next = SessionId::new();
        tx.send_remote(InboundEvent::PaneOutput {
            session_id: first,
            bytes: vec![b'a'; INBOUND_QUEUE_BYTES + 1],
        })
        .await
        .unwrap();
        let recorded: RecordedBatches = Arc::default();
        let collector = Arc::clone(&recorded);
        let producer = async {
            tx.send_remote(output(next, b"last")).await.unwrap();
            tx.wait_applied().await.unwrap();
            let batches = recorded.lock().unwrap();
            assert_eq!(batch_bytes(&batches), vec![INBOUND_QUEUE_BYTES + 1, 4]);
            assert!(out.try_recv().is_none());
            drop(tx);
        };
        tokio::join!(biased; producer, run_drain(rx, sink, move |batch| push_batch(&collector, batch), |_| {}));
    }

    // @lat: [[test#GPUI IPC Bridge#Inbound queue bounds a firehose]]
    #[test]
    fn inbound_queue_holds_a_firehose_inside_its_event_and_byte_ceilings() {
        let pane = SessionId::new();
        let (in_tx, in_rx) = inbound_channel();

        // Thirty-two times the byte ceiling with no drain running at all.
        for _ in 0..2_000u32 {
            in_tx.send(output(pane, &frame())).unwrap();
        }

        let state = lock_inbound(&in_rx.shared);
        assert!(
            state.events.len() <= INBOUND_QUEUE_EVENTS,
            "queued {} events, bound is {INBOUND_QUEUE_EVENTS}",
            state.events.len()
        );
        assert!(
            state.bytes <= INBOUND_QUEUE_BYTES,
            "queued {} bytes, bound is {INBOUND_QUEUE_BYTES}",
            state.bytes
        );
        assert_eq!(state.dropped, vec![pane], "overflow must record the pane it dropped");
    }

    // @lat: [[test#GPUI IPC Bridge#Overflow resyncs the dropped pane]]
    #[tokio::test]
    async fn inbound_overflow_requests_a_snapshot_for_the_dropped_pane() {
        let pane = SessionId::new();
        let (in_tx, in_rx) = inbound_channel();
        let (out_tx, mut out_rx) = outbound_channel();
        let sink = IpcSink::new(out_tx);

        let frames = INBOUND_QUEUE_BYTES / frame().len() + 8;
        for _ in 0..frames {
            in_tx.send(output(pane, &frame())).unwrap();
        }
        drop(in_tx);

        run_drain(in_rx, sink, |_| {}, |_| {}).await;

        match out_rx.recv().await.unwrap() {
            ClientMessage::RequestSnapshot { session_id } => assert_eq!(session_id, pane),
            other => panic!("expected RequestSnapshot, got {other:?}"),
        }
        assert!(out_rx.try_recv().is_none(), "one resync per overflowed pane, not one per drop");
    }

    // @lat: [[test#GPUI IPC Bridge#Keystroke before output]]
    #[tokio::test]
    async fn keystroke_reaches_server_despite_inbound_firehose() {
        let pane = SessionId::new();
        let (in_tx, in_rx) = inbound_channel();
        let (out_tx, mut out_rx) = outbound_channel();
        for _ in 0..10_000u32 {
            in_tx.send(output(pane, b"A")).unwrap();
        }
        let sink = IpcSink::new(out_tx);
        let drain = tokio::spawn(run_drain(in_rx, sink.clone(), |_| {}, |_| {}));
        sink.key_input(pane, b"x".to_vec(), true).unwrap();

        let message =
            tokio::time::timeout(Duration::from_millis(200), out_rx.recv()).await.unwrap().unwrap();
        assert_key_input(&message, b"x");

        drop(in_tx);
        drain.await.unwrap();
    }

    // @lat: [[test#GPUI IPC Bridge#Typing under firehose]]
    #[tokio::test]
    async fn typing_under_firehose_preserves_order_without_latency_spike() {
        let pane = SessionId::new();
        let (in_tx, in_rx) = inbound_channel();
        let (out_tx, mut out_rx) = outbound_channel();
        let sink = IpcSink::new(out_tx);
        let drain = tokio::spawn(run_drain(in_rx, sink.clone(), |_| {}, |_| {}));

        for &key in b"echo hello\r" {
            flood(&in_tx, pane, 500);
            let start = Instant::now();
            sink.key_input(pane, vec![key], true).unwrap();
            let message = tokio::time::timeout(Duration::from_millis(100), out_rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(start.elapsed() < Duration::from_millis(100), "keystroke latency spike");
            assert_key_input(&message, &[key]);
        }

        drop(in_tx);
        drain.await.unwrap();
    }

    /// Every pane a repair was asked for so far: one re-attach each.
    fn drain_snapshot_requests(out_rx: &mut OutboundReceiver) -> Vec<SessionId> {
        std::iter::from_fn(|| out_rx.try_recv())
            .filter_map(|message| match message {
                ClientMessage::AttachSessions { session_ids, .. } => session_ids.first().copied(),
                _ => None,
            })
            .collect()
    }

    // @lat: [[test#GPUI IPC Bridge#A batch that panics does not close the drain]]
    #[tokio::test]
    async fn a_pane_is_repaired_by_attaching_again_so_its_images_come_back() {
        let pane = SessionId::new();
        let mut drain = ContainedDrain::start();
        drain.panics_on_output.lock().unwrap().push(pane);
        drain.in_tx.send(output(pane, b"x")).unwrap();
        drain.in_tx.wait_applied().await.unwrap();

        // An attach at no particular size, then its subscribe. A bare
        // `RequestSnapshot` would bring back text and leave the image scene
        // the dropped grid held missing for good.
        let sent: Vec<ClientMessage> = std::iter::from_fn(|| drain.out_rx.try_recv()).collect();
        let [attach, subscribe] = sent.as_slice() else { panic!("two frames, got {sent:?}") };
        assert!(
            matches!(
                attach,
                ClientMessage::AttachSessions { session_ids, dimensions }
                    if *session_ids == [pane] && matches!(dimensions.as_slice(), [size] if !size.has_grid())
            ),
            "a sized attach would resize the PTY: {attach:?}"
        );
        assert!(matches!(
            subscribe,
            ClientMessage::Subscribe { session_ids } if *session_ids == [pane]
        ));
        drain.finish().await;
    }

    // @lat: [[test#GPUI IPC Bridge#A batch that panics does not close the drain]]
    #[tokio::test]
    async fn a_batch_that_panics_costs_that_batch_not_the_drain() {
        let pane = SessionId::new();
        let (in_tx, in_rx) = inbound_channel();
        let (out_tx, mut out_rx) = outbound_channel();
        let applied: RecordedBatches = Arc::default();
        let recovered: Arc<Mutex<Vec<SessionId>>> = Arc::default();
        let (collector, told) = (Arc::clone(&applied), Arc::clone(&recovered));
        let mut first = true;
        let apply = move |batch: CoalescedBatch| {
            assert!(!std::mem::take(&mut first), "a parser bug in the first batch");
            push_batch(&collector, batch);
        };
        let recover = move |sessions: &[SessionId]| {
            told.lock().unwrap().extend_from_slice(sessions);
        };
        let drain = tokio::spawn(run_drain(in_rx, IpcSink::new(out_tx), apply, recover));

        in_tx.send(output(pane, b"lost")).unwrap();
        in_tx.wait_applied().await.expect("the drain closed after one panic");
        assert_eq!(*recovered.lock().unwrap(), vec![pane], "the caller repairs the batch's panes");
        assert_eq!(drain_snapshot_requests(&mut out_rx), vec![pane], "and the pane is re-attached");

        // The queue is still open, and the closure is still there to apply to.
        in_tx.send(output(pane, b"kept")).unwrap();
        drop(in_tx);
        drain.await.unwrap();
        assert_eq!(*applied.lock().unwrap(), vec![vec![(pane, b"kept".to_vec())]]);
        assert!(drain_snapshot_requests(&mut out_rx).is_empty());
    }

    fn rebuild(session_id: SessionId) -> InboundEvent {
        InboundEvent::PaneRebuild {
            session_id,
            bytes: b"\x1bcrepaint".to_vec(),
            cols: 80,
            rows: 24,
            scrollback_rows: 0,
        }
    }

    /// What a worker that contains each panic to its pane reports for `batch`.
    fn contained_report(
        batch: &CoalescedBatch,
        on_rebuild: &Mutex<Vec<SessionId>>,
        on_output: &Mutex<Vec<SessionId>>,
    ) -> BatchReport {
        let mut report = BatchReport::default();
        for (session_id, op) in batch.iter() {
            let is_rebuild = matches!(op, PaneOp::Rebuild { .. });
            let bad = if is_rebuild { on_rebuild } else { on_output };
            if bad.lock().unwrap().contains(&session_id) {
                report.panicked.push(session_id);
            } else if is_rebuild {
                report.rebuilt.push(session_id);
            }
        }
        report
    }

    /// A drain whose worker contains each panic to its pane, the way the real
    /// one does: a pane in `panics_on_rebuild` panics whenever a rebuild
    /// reaches it and applies everything else, and `panics_on_output` likewise
    /// for plain output.
    struct ContainedDrain {
        in_tx: InboundSender,
        out_rx: OutboundReceiver,
        panics_on_rebuild: Arc<Mutex<Vec<SessionId>>>,
        panics_on_output: Arc<Mutex<Vec<SessionId>>>,
        drain: tokio::task::JoinHandle<()>,
    }

    impl ContainedDrain {
        fn start() -> Self {
            let (in_tx, in_rx) = inbound_channel();
            let (out_tx, out_rx) = outbound_channel();
            let panics_on_rebuild: Arc<Mutex<Vec<SessionId>>> = Arc::default();
            let panics_on_output: Arc<Mutex<Vec<SessionId>>> = Arc::default();
            let (on_rebuild, on_output) =
                (Arc::clone(&panics_on_rebuild), Arc::clone(&panics_on_output));
            let apply =
                move |batch: CoalescedBatch| contained_report(&batch, &on_rebuild, &on_output);
            let drain = tokio::spawn(run_drain(in_rx, IpcSink::new(out_tx), apply, |_| {}));
            Self { in_tx, out_rx, panics_on_rebuild, panics_on_output, drain }
        }

        /// Apply `events` as one batch and return the repaints it asked for.
        async fn batch(&mut self, events: Vec<InboundEvent>) -> Vec<SessionId> {
            for event in events {
                self.in_tx.send(event).unwrap();
            }
            self.in_tx.wait_applied().await.unwrap();
            drain_snapshot_requests(&mut self.out_rx)
        }

        async fn finish(self) {
            drop(self.in_tx);
            self.drain.await.unwrap();
        }
    }

    // @lat: [[test#GPUI IPC Bridge#A batch that panics does not close the drain]]
    #[tokio::test]
    async fn a_pane_whose_repaint_always_panics_is_not_repainted_at_round_trip_speed() {
        let bad = SessionId::new();
        let mut drain = ContainedDrain::start();
        drain.panics_on_rebuild.lock().unwrap().push(bad);

        // The storm: every repaint panics, and ordinary output applies cleanly
        // between two of them. Counting panics "in a row" never got past one.
        let mut requests = 0;
        for _ in 0..12 {
            requests += drain.batch(vec![rebuild(bad)]).await.len();
            requests += drain.batch(vec![output(bad, b"more")]).await.len();
        }
        assert_eq!(
            requests,
            MAX_PANE_REPAIRS as usize + 1,
            "three at once, one more when it next applied cleanly, then none"
        );
        drain.finish().await;
    }

    // @lat: [[test#GPUI IPC Bridge#A batch that panics does not close the drain]]
    #[tokio::test]
    async fn a_healthy_pane_sharing_batches_with_a_bad_one_is_never_struck() {
        let (bad, good) = (SessionId::new(), SessionId::new());
        let mut drain = ContainedDrain::start();
        drain.panics_on_output.lock().unwrap().push(bad);

        for _ in 0..MAX_PANE_REPAIRS + 3 {
            let asked = drain.batch(vec![output(good, b"g"), output(bad, b"b")]).await;
            assert!(!asked.contains(&good), "the healthy pane was struck for its neighbour");
        }
        // Had it been struck each time, its own first panic would be held back.
        drain.panics_on_output.lock().unwrap().push(good);
        assert_eq!(drain.batch(vec![output(good, b"g")]).await, vec![good]);
        drain.finish().await;
    }

    // @lat: [[test#GPUI IPC Bridge#A batch that panics does not close the drain]]
    #[tokio::test]
    async fn a_pane_held_back_is_repaired_once_it_applies_cleanly_again() {
        let bad = SessionId::new();
        let mut drain = ContainedDrain::start();
        drain.panics_on_output.lock().unwrap().push(bad);
        let mut asked = 0;
        for _ in 0..=MAX_PANE_REPAIRS {
            asked += drain.batch(vec![output(bad, b"x")]).await.len();
        }
        assert_eq!(asked, MAX_PANE_REPAIRS as usize, "the fourth repaint is held back");

        // The pane stops panicking. It is a fresh grid holding only deltas, so
        // the repaint it is owed goes out with its first clean batch, once.
        drain.panics_on_output.lock().unwrap().clear();
        assert_eq!(drain.batch(vec![output(bad, b"fine")]).await, vec![bad]);
        assert!(drain.batch(vec![output(bad, b"fine")]).await.is_empty());

        // That repaint applying is what clears its history: the next panic is
        // a first one again.
        assert!(drain.batch(vec![rebuild(bad)]).await.is_empty());
        drain.panics_on_output.lock().unwrap().push(bad);
        assert_eq!(drain.batch(vec![output(bad, b"x")]).await, vec![bad]);
        drain.finish().await;
    }

    // @lat: [[test#GPUI IPC Bridge#A batch that panics does not close the drain]]
    #[test]
    fn a_pane_that_used_its_repairs_is_retried_only_at_long_intervals() {
        let pane = SessionId::new();
        let panicked = BatchReport { panicked: vec![pane], rebuilt: Vec::new() };
        let clean = BatchReport::default();
        let start = tokio::time::Instant::now();
        let mut repairs = PaneRepairs::default();
        for _ in 0..MAX_PANE_REPAIRS {
            assert_eq!(repairs.settle(&[pane], &panicked, start), vec![pane]);
        }
        assert!(repairs.settle(&[pane], &panicked, start).is_empty());
        // Owed, and paid at the first clean pass.
        assert_eq!(repairs.settle(&[pane], &clean, start), vec![pane]);
        // That repaint panics too. From here on only time buys another.
        assert!(repairs.settle(&[pane], &panicked, start).is_empty());
        let soon = start + PANE_REPAIR_RETRY / 2;
        assert!(repairs.settle(&[pane], &clean, soon).is_empty());
        let later = start + PANE_REPAIR_RETRY;
        assert_eq!(repairs.settle(&[pane], &clean, later), vec![pane]);
        assert!(repairs.settle(&[pane], &clean, later).is_empty(), "one per interval");
        // A pane nobody struck costs nothing and is asked nothing.
        assert!(repairs.settle(&[SessionId::new()], &clean, later).is_empty());
    }

    // @lat: [[test#GPUI IPC Bridge#Create answers are claimed once each]]
    #[test]
    fn create_session_answers_are_claimed_once_each() {
        let (out_tx, _out_rx) = outbound_channel();
        let sink = IpcSink::new(out_tx);
        assert!(sink.claim_pending_create().is_none(), "no create is outstanding yet");

        sink.create_session(sample_launch()).unwrap();
        sink.create_pane_session(sample_launch()).unwrap();
        sink.create_session_for_action(sample_launch(), sink.action_completion(41)).unwrap();
        // A clone shares the FIFO: the reader holds one, the GPUI view another.
        let reader = sink.clone();
        assert!(matches!(
            reader.claim_pending_create(),
            Some((PendingCreate::Tab(None), Some(false)))
        ));
        assert!(matches!(
            reader.claim_pending_create(),
            Some((PendingCreate::Pane(None), Some(false)))
        ));
        assert!(matches!(
            reader.claim_pending_create(),
            Some((PendingCreate::Tab(Some(completion)), Some(false))) if completion.correlation_id() == 41
        ));
        assert!(reader.claim_pending_create().is_none(), "an attach echo must not claim a create");
    }

    #[test]
    fn pending_create_origin_tracks_replay_values_and_rolls_back() {
        use crate::restore_replay::{ReplayCommand, replay_launch_values};
        use scribe_common::ai_state::AiProvider;
        let mut commands = vec![
            (ReplayCommand::Shell, false),
            (ReplayCommand::Custom(vec!["claude".into()]), false),
            (ReplayCommand::Tool(ShellTool::Pi), true),
            (ReplayCommand::AiFresh { provider: AiProvider::Pi }, true),
        ];
        for provider in [AiProvider::ClaudeCode, AiProvider::CodexCode] {
            commands.extend([
                (ReplayCommand::AiFresh { provider }, true),
                (ReplayCommand::AiGeneric { provider }, true),
                (
                    ReplayCommand::AiTargeted { provider, conversation_id: "conversation".into() },
                    true,
                ),
            ]);
        }
        let (tx, mut rx) = outbound_channel();
        let sink = IpcSink::new(tx);
        for (command, expected) in commands {
            let values = replay_launch_values(&command);
            let launch = SessionLaunch {
                command: values.command,
                ai_launch: values.ai_launch,
                shell_tool: values.shell_tool,
                ..sample_launch()
            };
            sink.create_pane_session(launch).unwrap();
            assert!(
                matches!(sink.claim_pending_create(), Some((PendingCreate::Pane(_), origin)) if origin == Some(expected))
            );
            assert!(matches!(rx.try_recv(), Some(ClientMessage::CreateSession { .. })));
        }
        sink.create_session(SessionLaunch { shell_tool: Some(ShellTool::Pi), ..sample_launch() })
            .unwrap();
        for _ in 1..OUTBOUND_QUEUE_FRAMES {
            sink.key_input(SessionId::new(), vec![0], false).unwrap();
        }
        assert!(sink.create_session(sample_launch()).is_err());
        assert!(matches!(sink.claim_pending_create(), Some((PendingCreate::Tab(_), Some(true)))));
        assert!(
            sink.claim_pending_create().is_none(),
            "failed enqueue must roll back only its intent"
        );
    }

    fn named_launch(launch_id: &str, ai: bool) -> SessionLaunch {
        SessionLaunch {
            launch_id: launch_id.to_owned(),
            shell_tool: ai.then_some(ShellTool::Pi),
            ..sample_launch()
        }
    }

    // @lat: [[test#GPUI IPC Bridge#Named create answers take their own request]]
    #[test]
    fn a_named_answer_claims_its_own_request_past_a_stale_one() {
        let (out_tx, _out_rx) = outbound_channel();
        let sink = IpcSink::new(out_tx);
        // The tab create is never answered: lost with its connection, or
        // dropped by the server without a word.
        sink.create_session_for_action(named_launch("tab", true), sink.action_completion(7))
            .unwrap();
        sink.create_pane_session(named_launch("pane", false)).unwrap();
        // Once arrival order is unprovable a named claim still carries its own.
        sink.invalidate_pending_create_origin();

        assert!(matches!(
            sink.claim_named_create("pane"),
            Some((PendingCreate::Pane(None), Some(false)))
        ));
        assert!(sink.claim_named_create("pane").is_none(), "one answer claims one request");
        assert!(sink.claim_named_create("never-sent").is_none());
        // The stale request is still there for its own answer, should it come.
        assert!(matches!(
            sink.claim_named_create("tab"),
            Some((PendingCreate::Tab(Some(completion)), Some(true))) if completion.correlation_id() == 7
        ));
        assert!(sink.claim_pending_create().is_none());
    }

    // @lat: [[test#GPUI IPC Bridge#Named create answers take their own request]]
    #[test]
    fn a_named_refusal_retires_only_its_own_request() {
        let (out_tx, _out_rx) = outbound_channel();
        let sink = IpcSink::new(out_tx);
        sink.create_session(named_launch("first", false)).unwrap();
        sink.create_pane_session_for_action(
            named_launch("refused", false),
            sink.action_completion(9),
        )
        .unwrap();
        sink.create_session(named_launch("last", true)).unwrap();

        assert!(sink.refuse_named_create("unknown").is_none());
        assert!(sink.take_refused_creates().is_empty(), "an unknown id retires nothing");
        assert!(matches!(
            sink.refuse_named_create("refused"),
            Some(PendingCreate::Pane(Some(completion))) if completion.correlation_id() == 9
        ));
        assert!(sink.refuse_named_create("refused").is_none(), "a refusal is applied once");
        // A clone shares the list: the reader records it, the GPUI view drains it.
        assert_eq!(sink.clone().take_refused_creates(), vec!["refused".to_owned()]);
        assert!(sink.take_refused_creates().is_empty());

        // Arrival order is intact for a server that names nothing: the refusal
        // removed exactly the request it named, so no latch is needed.
        assert!(matches!(
            sink.claim_pending_create(),
            Some((PendingCreate::Tab(None), Some(false)))
        ));
        assert!(matches!(
            sink.claim_pending_create(),
            Some((PendingCreate::Tab(None), Some(true)))
        ));
        assert!(sink.claim_pending_create().is_none());
    }

    // @lat: [[test#GPUI IPC Bridge#Named create answers take their own request]]
    #[test]
    fn a_new_connection_marks_what_the_old_one_took_and_trusts_arrival_order_again() {
        let (out_tx, mut out_rx) = outbound_channel();
        let sink = IpcSink::new(out_tx);
        // One create was written and its stream ended before the answer came;
        // the next was still queued. An unnamed error had cost the old
        // connection its arrival order.
        sink.create_session(named_launch("lost", true)).unwrap();
        assert!(out_rx.try_recv().is_some());
        sink.create_session(named_launch("queued", false)).unwrap();
        sink.invalidate_pending_create_origin();
        assert!(sink.earlier_creates().is_empty(), "the stream is still up");

        sink.mark_earlier_creates();
        assert_eq!(sink.earlier_creates(), ["lost"]);
        assert!(matches!(sink.refuse_named_create("lost"), Some(PendingCreate::Tab(None))));

        // What is left was written on the new stream, in order.
        sink.create_session(named_launch("fresh", true)).unwrap();
        for ai in [false, true] {
            assert!(matches!(
                sink.claim_pending_create(),
                Some((PendingCreate::Tab(None), Some(origin))) if origin == ai
            ));
        }
        assert!(sink.earlier_creates().is_empty());
    }

    // @lat: [[test#GPUI IPC Bridge#Named create answers take their own request]]
    #[test]
    fn requests_sharing_a_launch_id_are_claimed_oldest_first() {
        let (out_tx, _out_rx) = outbound_channel();
        let sink = IpcSink::new(out_tx);
        sink.create_session(named_launch("shared", false)).unwrap();
        sink.create_pane_session(named_launch("shared", false)).unwrap();
        assert!(matches!(sink.claim_named_create("shared"), Some((PendingCreate::Tab(None), _))));
        assert!(matches!(sink.claim_named_create("shared"), Some((PendingCreate::Pane(None), _))));
    }

    // @lat: [[test#GPUI IPC Bridge#Refused create leaves nothing to claim]]
    #[test]
    fn refused_create_leaves_nothing_to_claim() {
        let (out_tx, out_rx) = outbound_channel();
        let sink = IpcSink::new(out_tx);
        drop(out_rx);

        assert!(
            sink.create_session_for_action(sample_launch(), sink.action_completion(42)).is_err()
        );
        assert!(
            sink.claim_pending_create().is_none(),
            "a create that never went out is not outstanding"
        );
    }

    #[tokio::test]
    async fn action_completion_carries_correlation_outcome_and_created_session() {
        let (out_tx, mut out_rx) = outbound_channel();
        let sink = IpcSink::new(out_tx);
        let session_id = SessionId::new();

        sink.action_completed(
            43,
            scribe_common::agent::AgentActionOutcome::Completed,
            Some(session_id),
        )
        .unwrap();

        assert!(matches!(
            out_rx.recv().await,
            Some(ClientMessage::ActionCompleted {
                correlation_id: 43,
                outcome: scribe_common::agent::AgentActionOutcome::Completed,
                created_session_id: Some(created),
            }) if created == session_id
        ));
    }

    #[tokio::test]
    async fn agent_prompt_response_echoes_the_prompt_id_and_decision() {
        let (out_tx, mut out_rx) = outbound_channel();
        let sink = IpcSink::new(out_tx);

        sink.agent_prompt_response(PromptId(9), ClipboardDecision::AlwaysDeny, sink.prompt_epoch())
            .unwrap();

        assert!(matches!(
            out_rx.recv().await,
            Some(ClientMessage::AgentPromptResponse {
                prompt_id: PromptId(9),
                decision: ClipboardDecision::AlwaysDeny,
            })
        ));
    }

    // @lat: [[test#GPUI IPC Bridge#Resize before key input]]
    #[tokio::test]
    async fn resize_is_flushed_before_following_key_input() {
        let pane = SessionId::new();
        let (out_tx, mut out_rx) = outbound_channel();
        let sink = IpcSink::new(out_tx);

        sink.resize(pane, sample_size()).unwrap();
        sink.key_input(pane, b"a".to_vec(), true).unwrap();

        assert!(matches!(out_rx.recv().await.unwrap(), ClientMessage::Resize { .. }));
        assert!(matches!(out_rx.recv().await.unwrap(), ClientMessage::KeyInput { .. }));
    }

    // @lat: [[test#GPUI Client Headless Suites#Config live reload#Reload announces ConfigReloaded]]
    #[tokio::test]
    async fn config_reloaded_is_enqueued_on_the_ordered_writer_channel() {
        let pane = SessionId::new();
        let (out_tx, mut out_rx) = outbound_channel();
        let sink = IpcSink::new(out_tx);

        sink.config_reloaded().unwrap();
        // Ordering matters: the server must have re-read the config before it
        // interprets whatever the user types next.
        sink.key_input(pane, b"a".to_vec(), true).unwrap();

        assert!(matches!(out_rx.recv().await.unwrap(), ClientMessage::ConfigReloaded));
        assert!(matches!(out_rx.recv().await.unwrap(), ClientMessage::KeyInput { .. }));
    }

    #[tokio::test]
    async fn workspace_transfer_preserves_all_correlated_ids() {
        let workspace_id = WorkspaceId::new();
        let target_window_id = WindowId::new();
        let (out_tx, mut out_rx) = outbound_channel();
        let sink = IpcSink::new(out_tx);

        sink.transfer_workspace(77, workspace_id, target_window_id).unwrap();

        assert!(matches!(
            out_rx.recv().await.unwrap(),
            ClientMessage::TransferWorkspace {
                transfer_id: 77,
                workspace_id: sent_workspace,
                target_window_id: sent_window,
            } if sent_workspace == workspace_id && sent_window == target_window_id
        ));
    }

    // @lat: [[test#GPUI IPC Bridge#Beads issue write reaches the wire]]
    #[tokio::test]
    async fn beads_issue_write_preserves_the_typed_verb_and_guards() {
        let workspace_id = WorkspaceId::new();
        let (out_tx, mut out_rx) = outbound_channel();
        let sink = IpcSink::new(out_tx);

        sink.write_beads_issue(
            (workspace_id, "/work/scribe".into()),
            "scribe-5wh1.16".into(),
            scribe_common::protocol::BeadsIssueWrite::Claim,
            scribe_common::protocol::BeadsIssueWriteGuards {
                if_status: Some("open".into()),
                if_assignee: Some(String::new()),
            },
        )
        .unwrap();

        assert!(matches!(
            out_rx.recv().await.unwrap(),
            ClientMessage::BeadsIssueWrite {
                workspace_id: sent_workspace,
                expected_project_root: Some(root),
                issue_id,
                verb: scribe_common::protocol::BeadsIssueWrite::Claim,
                guards: scribe_common::protocol::BeadsIssueWriteGuards {
                    if_status: Some(status),
                    if_assignee: Some(assignee),
                },
            } if sent_workspace == workspace_id
                && issue_id == "scribe-5wh1.16"
                && root == std::path::Path::new("/work/scribe")
                && status == "open"
                && assignee.is_empty()
        ));
    }

    // @lat: [[test#GPUI CI Run Bar#Dismissal carries repository and head]]
    #[tokio::test]
    async fn ci_dismissal_carries_repository_and_head() {
        let (out_tx, mut out_rx) = outbound_channel();
        let sink = IpcSink::new(out_tx);

        sink.dismiss_ci_run(PathBuf::from("/work/scribe"), "head-a".to_owned()).unwrap();

        assert!(matches!(
            out_rx.recv().await.unwrap(),
            ClientMessage::DismissCiRun { repo_root, head_sha }
                if repo_root == Path::new("/work/scribe") && head_sha == "head-a"
        ));
    }

    // @lat: [[test#GPUI CI Run Bar#Detail interest carries open state]]
    #[tokio::test]
    async fn ci_detail_interest_carries_repository_head_and_open_state() {
        let (out_tx, mut out_rx) = outbound_channel();
        let sink = IpcSink::new(out_tx);

        sink.set_ci_run_details_interest(PathBuf::from("/work/scribe"), "head-a".to_owned(), true)
            .unwrap();

        assert!(matches!(
            out_rx.recv().await.unwrap(),
            ClientMessage::SetCiRunDetailsInterest {
                repo_root,
                head_sha,
                interested: true,
            } if repo_root == Path::new("/work/scribe") && head_sha == "head-a"
        ));
    }

    // @lat: [[test#GPUI Client Headless Suites#Find overlay#The overlay's query reaches the wire]]
    #[tokio::test]
    async fn search_request_carries_the_query_and_the_result_limit() {
        let pane = SessionId::new();
        let (out_tx, mut out_rx) = outbound_channel();
        let sink = IpcSink::new(out_tx);

        sink.search_request(pane, "error".to_owned(), 256).unwrap();

        match out_rx.recv().await.unwrap() {
            ClientMessage::SearchRequest { session_id, query, limit } => {
                assert_eq!(session_id, pane);
                assert_eq!(query, "error");
                assert_eq!(limit, 256);
            }
            other => panic!("expected SearchRequest, got {other:?}"),
        }
    }

    // @lat: [[test#GPUI IPC Bridge#Sink reports closed writer]]
    #[test]
    fn key_input_errors_when_writer_dropped() {
        let (out_tx, out_rx) = outbound_channel();
        drop(out_rx);
        let sink = IpcSink::new(out_tx);
        assert_eq!(sink.key_input(SessionId::new(), b"a".to_vec(), false), Err(SinkError::Closed));
    }

    // @lat: [[test#GPUI IPC Bridge#Outbound queue refuses at its cap]]
    #[test]
    fn outbound_queue_refuses_the_new_frame_and_keeps_every_queued_one() {
        let pane = SessionId::new();
        let (out_tx, mut out_rx) = outbound_channel();
        let sink = IpcSink::new(out_tx);

        for index in 0..OUTBOUND_QUEUE_FRAMES {
            let byte = u8::try_from(index % 251).unwrap();
            sink.key_input(pane, vec![byte], true).unwrap();
        }
        assert!(!out_rx.is_refusing(), "the cap itself is not an overflow");

        // Every send past the cap is refused, and refused the same way: no
        // window in which the queue quietly starts evicting instead.
        for _ in 0..8u32 {
            assert_eq!(sink.key_input(pane, b"z".to_vec(), true), Err(SinkError::Refused));
        }
        assert!(out_rx.is_refusing(), "a refusal must be visible to the window");
        assert_eq!(out_rx.len(), OUTBOUND_QUEUE_FRAMES, "the cap must not grow past itself");
        assert!(out_rx.take_tear_request(), "a refusal tears the connection it happened on");

        // The queue still holds the original run, in order and complete: this
        // is the property that makes the policy safe for user input.
        for index in 0..OUTBOUND_QUEUE_FRAMES {
            let expected = u8::try_from(index % 251).unwrap();
            let message = out_rx.try_recv().expect("no queued frame may be dropped");
            assert_key_input(&message, &[expected]);
        }
        assert!(out_rx.try_recv().is_none(), "refused frames must never be queued");
        assert!(!out_rx.is_refusing(), "draining clears the refusal");
    }

    // @lat: [[test#GPUI IPC Bridge#Torn connection discards uncertain input]]
    #[tokio::test]
    async fn tear_discards_uncertain_input_and_reconnect_clears_pending_keys() {
        let pane = SessionId::new();
        let (out_tx, mut out_rx) = outbound_channel();
        let sink = IpcSink::new(out_tx);
        let tear = out_rx.tear_watch();

        sink.key_input(pane, b"a".to_vec(), true).unwrap();
        let in_flight = out_rx.recv().await.expect("the writer takes the frame first");

        // Nothing has overflowed yet, so the writer's tear branch stays parked.
        assert!(
            tokio::time::timeout(Duration::from_millis(20), tear.wait()).await.is_err(),
            "a healthy queue must never tear the connection"
        );

        fill_to_cap_then_refuse(&sink, pane);
        tokio::time::timeout(Duration::from_millis(200), tear.wait())
            .await
            .expect("the refusal must interrupt the wedged write");

        out_rx.requeue(in_flight);
        assert_eq!(out_rx.len(), OUTBOUND_QUEUE_FRAMES);
        // Connection end discards queued input but keeps the capability answer,
        // so a window that never reconnects is not left pending forever.
        sink.discard_connection_input();
        assert!(out_rx.try_recv().is_none());
        sink.key_input(pane, b"after".to_vec(), true).unwrap();
        assert_key_input(&out_rx.recv().await.unwrap(), b"after");
        // Preserve the existing retry policy for non-input messages.
        sink.list_windows().unwrap();
        let message = out_rx.recv().await.unwrap();
        out_rx.requeue(message);
        assert!(matches!(out_rx.recv().await, Some(ClientMessage::ListWindows)));
    }

    /// A restarted server counts its request ids from the start again, so an
    /// answer that outlives its connection could decide another question.
    // @lat: [[test#GPUI IPC Bridge#An answer stays with the connection that asked]]
    #[test]
    fn an_answer_stays_with_the_connection_that_asked() {
        let (sink, mut out_rx) = idle_sink();
        let read_reply = || ClientMessage::ClipboardBridgeReadReply {
            request_id: PromptId(1),
            payload: Ok("secret".to_owned()),
        };
        let asked_on = sink.prompt_epoch();
        sink.lan_approval_decision(1, true, asked_on).unwrap();
        sink.agent_prompt_response(PromptId(1), ClipboardDecision::AllowOnce, asked_on).unwrap();
        sink.clipboard_answer(read_reply(), asked_on).unwrap();
        sink.control_intent(ControlIntent::DecideSession {
            session_id: SessionId::new(),
            request_id: 1,
            accept: true,
        })
        .unwrap();
        sink.list_windows().unwrap();
        sink.end_prompt_epoch();
        sink.discard_connection_input();
        assert!(matches!(out_rx.try_recv(), Some(ClientMessage::ListWindows)));
        assert!(out_rx.try_recv().is_none(), "a queued answer reached the next connection");

        // Nor one given after the end, such as a clipboard read that was
        // still being performed.
        sink.clipboard_answer(read_reply(), asked_on).unwrap();
        assert!(out_rx.try_recv().is_none(), "a late answer reached the next connection");

        // Nor is one whose write failed put back for the next connection.
        sink.clipboard_answer(read_reply(), sink.prompt_epoch()).unwrap();
        let in_flight = out_rx.try_recv().unwrap();
        out_rx.requeue(in_flight);
        assert!(out_rx.try_recv().is_none(), "a failed answer was requeued");
    }

    #[test]
    fn reset_remote_outbox_discards_old_frames_and_leaves_no_create_deliverable() {
        let (sink, mut out_rx) = idle_sink();
        let pane = SessionId::new();
        let launch = sample_launch();
        let workspace_id = launch.workspace_id;
        sink.create_session(sample_launch()).unwrap();
        // This create reached the writer but never got an acknowledgement.
        assert!(matches!(out_rx.try_recv(), Some(ClientMessage::CreateSession { .. })));
        sink.invalidate_pending_create_origin();
        sink.create_pane_session_for_action(launch, sink.action_completion(42)).unwrap();
        sink.report_workspace_tree(WorkspaceTreeNode::Leaf {
            workspace_id,
            session_ids: vec![pane],
            pane_trees: vec![],
            active_tab_index: 0,
        })
        .unwrap();
        sink.dispatch_action(None, AutomationAction::CloseTab).unwrap();
        sink.set_session_controls([], HashMap::from([(pane, 1)]));
        sink.negotiate_session_controls(true).unwrap();
        sink.key_input(pane, b"old".to_vec(), true).unwrap();
        let paste = "x".repeat(scribe_common::protocol::MAX_ATOMIC_PASTE_BYTES);
        assert!(sink.atomic_paste(pane, &paste).unwrap());
        assert!(sink.atomic_paste(pane, &paste).unwrap());
        assert_eq!(sink.atomic_paste(pane, "over budget"), Err(SinkError::Refused));

        sink.clone().reset_remote_outbox();

        assert!(out_rx.try_recv().is_none());
        // Written or not, neither create can be answered any more.
        sink.mark_earlier_creates();
        for launch_id in sink.earlier_creates() {
            assert!(sink.refuse_named_create(&launch_id).is_some());
        }
        assert_eq!(sink.take_refused_creates().len(), 2);
        assert!(sink.claim_pending_create().is_none());
        assert!(!out_rx.is_refusing());
        assert!(!out_rx.take_tear_request());
        assert_eq!(sink.key_input(pane, b"early".to_vec(), true), Err(SinkError::InputNotReady));
        assert_eq!(sink.atomic_paste(pane, "early"), Err(SinkError::InputNotReady));
        assert_eq!(sink.close_session(pane), Err(SinkError::InputNotReady));
        assert_eq!(sink.create_session(sample_launch()), Err(SinkError::InputNotReady));
        sink.list_windows().unwrap();
        assert!(matches!(out_rx.try_recv(), Some(ClientMessage::ListWindows)));
        sink.finish_remote_restore();
        sink.create_session(sample_launch()).unwrap();
        assert!(matches!(out_rx.try_recv(), Some(ClientMessage::CreateSession { .. })));
        assert!(matches!(
            sink.claim_pending_create(),
            Some((PendingCreate::Tab(None), Some(false)))
        ));
        sink.set_session_controls([], HashMap::from([(pane, 2)]));
        assert!(sink.atomic_paste(pane, "new").unwrap());
        assert!(matches!(
            out_rx.try_recv(),
            Some(ClientMessage::PasteInput { generation: Some(2), .. })
        ));
    }

    // @lat: [[test#GPUI IPC Bridge#Wedged socket tears at the cap]]
    #[tokio::test]
    async fn a_write_that_never_completes_is_cancelled_by_the_cap() {
        let pane = SessionId::new();
        let (out_tx, mut out_rx) = outbound_channel();
        let sink = IpcSink::new(out_tx);
        let tear = out_rx.tear_watch();
        let mut wedged = WedgedWriter;

        sink.key_input(pane, b"a".to_vec(), true).unwrap();
        let in_flight = out_rx.recv().await.expect("the writer takes the frame first");

        // The write can never finish, which is exactly the state a server that
        // stopped reading leaves the client in. Only the cap gets it out.
        let filling = tokio::spawn(async move { fill_to_cap_then_refuse(&sink, pane) });

        let outcome = tokio::time::timeout(
            Duration::from_secs(5),
            write_or_tear(&mut wedged, &in_flight, &tear),
        )
        .await
        .expect("the wedged write must be cancelled, not waited out");
        assert!(matches!(outcome, WriteOutcome::Torn), "expected a tear, got {outcome:?}");
        filling.await.unwrap();

        out_rx.requeue(in_flight);
        assert_key_input(&out_rx.recv().await.unwrap(), b"b");
        assert_eq!(out_rx.len(), OUTBOUND_QUEUE_FRAMES - 1, "uncertain input must not reappear");
    }
}
