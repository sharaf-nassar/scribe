//! Output delivery: each connection's bounded output queue and its drain task,
//! and the per-session set of attached sinks that fans frames into those
//! queues.
//!
//! Whether a frame is queued, held behind an attach or repair replay, shed, or
//! answered with a resync is decided here and nowhere else: the queue's byte
//! and frame accounting and the sink state machine are private to this module,
//! and the rest of the server reaches them only through the methods below.

use std::borrow::Cow;
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use scribe_common::error::ScribeError;
use scribe_common::framing::write_server_message;
use scribe_common::ids::SessionId;
use scribe_common::protocol::ServerMessage;
use scribe_common::terminal_images::TerminalImageCapabilities;
use tokio::sync::Mutex;
use tracing::{debug, warn};

use super::capabilities::{Cap, ConnectionCaps, SharedCaps};
#[cfg(test)]
use super::new_live_session_registry;
use super::{LiveSessionRegistry, REMOTE_SEVER_NOTICE_TIMEOUT, repair_session};
use crate::lan::trust::DeviceId;

/// Per-connection cap on queued droppable `PtyOutput` payload bytes
/// (feature 013 T029, research D5, PR-004). When the backlog would exceed this
/// the whole `PtyOutput` queue is shed and its sessions are marked replay-dirty
/// for a fresh full replay, so a stalled consumer's memory stays bounded without
/// ever back-pressuring the PTY. Control/replay frames are never counted here.
pub(super) const OUTPUT_QUEUE_PTY_BYTES: usize = 4 * 1024 * 1024;

/// Per-connection cap on TOTAL queued bytes across every frame kind —
/// including the non-droppable `Keep` lane (`SessionReplay`, `SessionCreated`,
/// `TitleChanged`, `ClipboardBridgeWrite`, …). Prevents an unbounded `Keep`
/// backlog on a stalled link: on breach the droppable `PtyOutput` backlog is shed
/// first, and if the queue is STILL over ceiling (a pure control-frame flood the
/// link cannot drain) the connection is closed so its memory use stays bounded
/// (FR-013). Sits above [`OUTPUT_QUEUE_PTY_BYTES`] to leave headroom for a
/// legitimate multi-session initial attach replay.
const OUTPUT_QUEUE_TOTAL_BYTES: usize = 16 * 1024 * 1024;

/// Per-connection cap on the number of queued frames, bounding a flood of
/// small `Keep` control frames the byte ceiling would under-count. Same
/// shed-then-close policy as [`OUTPUT_QUEUE_TOTAL_BYTES`].
const OUTPUT_QUEUE_MAX_FRAMES: usize = 8192;

/// Nominal byte cost charged to a queued control frame whose exact serialized
/// size is not worth computing. High-volume streams and legacy per-cell
/// `ScreenSnapshot` frames are sized precisely; every other frame is small, so a
/// flat nominal keeps accounting cheap while the frame ceiling backstops floods.
const OUTPUT_FRAME_NOMINAL_BYTES: usize = 256;

/// The write side of one client connection: the enqueue handle into that
/// connection's bounded output queue, drained by the connection's dedicated
/// writer task ([`output_queue_drain`]).
///
/// EVERY connection — local Unix socket as well as remote TCP — goes through the
/// queue. Writing a local socket inline used to let a stopped or merely slow
/// client back-pressure whichever `pty_reader_task` was fanning out to it, which
/// wedges the PTY and, because the authoritative `Term` is shared, freezes every
/// other viewer of that session with it. Enqueueing is a few `VecDeque`
/// operations under a std mutex and never awaits, so no output path can block on
/// a consumer.
///
/// Every method takes `&self` and none awaits, so a [`SharedWriter`] is a plain
/// `Arc` of this: a frame can be queued from inside any lock. The `Arc`'s
/// pointer is the connection's identity, compared with `Arc::ptr_eq`.
pub struct ClientSink {
    queue: OutputSink,
    /// See [`ClientSink::key`].
    key: usize,
    /// See [`ClientSink::remote_device`].
    remote_device: std::sync::OnceLock<DeviceId>,
}

/// The next [`ClientSink::key`]. A server would have to accept a connection
/// every nanosecond for centuries to wrap it.
static NEXT_CLIENT_KEY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);

impl ClientSink {
    /// Wrap a connection's enqueue handle as its client sink.
    pub(crate) fn new(sink: OutputSink) -> Self {
        let key = NEXT_CLIENT_KEY.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self { queue: sink, key, remote_device: std::sync::OnceLock::new() }
    }

    /// Record the approved device this connection authenticated as. The
    /// shared dispatch does it for every remote connection before it serves
    /// one frame; it is set once and a second call changes nothing.
    pub(super) fn set_remote_device(&self, device: DeviceId) {
        if self.remote_device.set(device).is_err() {
            debug!("a connection's remote device was set twice; keeping the first");
        }
    }

    /// The approved remote device behind this connection: the pinned
    /// `SHA-256(SPKI)` of the certificate it presented, which a device keeps
    /// for as long as it keeps its identity, across reconnects and on either
    /// transport. `None` for a connection on the local socket. This is what
    /// names a remote user where the connection itself is too short-lived a
    /// name, since the device name it advertises is a label and no key.
    pub(super) fn remote_device(&self) -> Option<DeviceId> {
        self.remote_device.get().copied()
    }

    /// Clone the lock-free enqueue handle, for a holder that needs the queue
    /// itself rather than this connection's identity.
    pub(crate) fn queue(&self) -> OutputSink {
        self.queue.clone()
    }

    /// A number that names this connection in a table that outlives it, such
    /// as the agent API's pending actions. It is never given to a second
    /// connection, which the `Arc`'s address is once this one is dropped.
    pub(crate) fn key(&self) -> usize {
        self.key
    }

    /// What this connection advertised in its `Hello`.
    pub(super) fn caps(&self) -> ConnectionCaps {
        self.queue.caps()
    }

    /// Hand one `ServerMessage` to this connection's bounded output queue.
    /// Never blocks on the socket: overflow is absorbed inside the queue, so
    /// this returns `false` only when the connection is already closed.
    pub(crate) fn send(&self, msg: &ServerMessage) -> bool {
        self.queue.enqueue(msg)
    }

    /// Ask the drain task to send this session a fresh full `SessionReplay`.
    ///
    /// Used after recovered scrollback is fed straight into a fresh session's
    /// Term at create time: a fresh session normally streams from byte zero and
    /// never receives a replay, so without this the seeded history would exist
    /// only server-side.
    pub(crate) fn mark_session_replay_dirty(&self, session_id: SessionId) {
        self.queue.mark_dirty(session_id);
    }
}

/// Shared writer half of a client connection.
pub type SharedWriter = Arc<ClientSink>;

/// Delivery state of one attached sink for one session — the buffering sink
/// state machine that closes the attach snapshot/install gap.
///
/// A sink is installed **before** its replay snapshot is taken. Until the replay
/// has been written it is `Buffering`: every sink-bound frame accumulates in
/// emission order instead of racing the replay onto the wire. Once the replay is
/// out, frames the snapshot already reflects are dropped, the rest are flushed in
/// emission order, and the sink flips to `Live`.
enum SinkState {
    /// Frames emitted since the sink was installed, awaiting the replay.
    Buffering(BufferedFrames),
    /// Steady state: frames go straight into the connection's output queue.
    Live,
}

/// Sink-bound frames held while a sink waits for its attach replay.
#[derive(Default)]
struct BufferedFrames {
    frames: VecDeque<BufferedFrame>,
    bytes: usize,
    /// Set when the backlog outgrew [`OUTPUT_QUEUE_PTY_BYTES`] and was dropped.
    /// The flush then asks the connection's writer task for a fresh full replay
    /// instead of handing the client a truncated backlog.
    overflowed: bool,
}

/// One buffered frame plus the Term-commit cursor value that decides whether the
/// attach snapshot already contains its effect.
struct BufferedFrame {
    /// `Some(commit)` for frames whose effect the Term — and therefore the replay
    /// snapshot — also carries (`PtyOutput`, `TrimScrollback`, `ScrollBottom`);
    /// such a frame is dropped when the snapshot was taken at or after `commit`.
    /// `None` for frames no snapshot can carry (metadata, exit, workspace
    /// naming): those always flush.
    commit: Option<u64>,
    msg: ServerMessage,
}

/// One attached sink and its per-session delivery state.
struct AttachedSink {
    /// The connection: the `Arc::ptr_eq` identity attach and detach match on,
    /// and the way into its output queue.
    writer: SharedWriter,
    state: SinkState,
    /// Whether this sink's connection is *attached* to the session: the attach
    /// or create that installed the sink has completed, and nothing has
    /// revoked it since. Output reaches a sink from the moment it is
    /// installed; the connection may address the session only while this is
    /// set. See [`AttachedSinks::is_attached`].
    admitted: bool,
    /// When this sink's connection last typed into the session, on the set's
    /// own clock ([`AttachedSinks::note_typed`]); `0` if it has not. It lives
    /// and dies with the sink, so a connection that lost the session is not
    /// remembered as the one driving it.
    typed: u64,
    /// A committed trim can reach fan-out after the replay that included it.
    replayed_through: u64,
    /// Set while this sink's image scene is not known to match the session's:
    /// it just attached, or its queued output was shed. Live image records are
    /// suppressed until a combined replay lands, exactly as `PtyOutput` is
    /// suppressed while its session owes a text resync — an incremental delta
    /// applied to an unknown scene is what produces a divergent viewer.
    owes_image_replay: bool,
}

/// The set of client sinks attached to one session (feature 015 T007). Folds the
/// pre-015 single `Option<SharedWriter>` slot into a fan-out set so N participants
/// receive the same live output; with one attached sink — every legacy /
/// `SingleController` flow — it is the old single slot plus its buffering state.
/// Targeted per-sink sends still address one `SharedWriter` directly via
/// [`send_message`].
///
/// This set is also the one record of which connections are attached to the
/// session ([`AttachedSinks::is_attached`]). Removing a sink, which is what a
/// takeover's re-point, a disconnect and a workspace move do, ends that
/// connection's attachment in the same step, so there is no second copy that
/// can go on naming a session its connection lost.
#[derive(Default)]
pub struct AttachedSinks {
    sinks: Vec<AttachedSink>,
    /// The highest [`AttachedSink::typed`] given out so far.
    typed_clock: u64,
    // Only full replacements serialize. The PTY reader never takes this lock.
    pub(crate) replay_order: Arc<Mutex<()>>,
}

impl AttachedSinks {
    /// Whether any sink is attached (replaces the pre-015 `Option::is_some`).
    pub(crate) fn is_empty(&self) -> bool {
        self.sinks.is_empty()
    }

    /// Seed the set with a single `Live` sink — the creating client of a fresh
    /// session, which has no replay to race and so needs no buffering. Reattach
    /// goes through [`AttachedSinks::begin_attach`] instead.
    ///
    /// The sink is not yet attached: the create path calls
    /// [`AttachedSinks::admit`] once the session is announced and registered.
    pub(super) fn set_sole(&mut self, writer: SharedWriter) {
        self.sinks.clear();
        // A freshly created session has no scene, so this sink's empty scene
        // already matches and it owes no replay.
        self.sinks.push(AttachedSink {
            writer,
            state: SinkState::Live,
            admitted: false,
            typed: 0,
            replayed_through: 0,
            owes_image_replay: false,
        });
    }

    /// Install a sink that still owes an attach replay. Frames emitted from here
    /// on are buffered against it until [`AttachedSinks::finish_attach`] runs, so
    /// nothing emitted between the snapshot and the sink install is lost (#3).
    ///
    /// `additive` picks the feature-015 shared-mode join (keep the other
    /// participants' sinks) over the `SingleController` / legacy takeover
    /// re-point (replace the set).
    ///
    /// A connection that was already attached stays attached while its sink is
    /// replaced, so the input it queued before re-attaching is still its own,
    /// and so is its place among those who typed.
    /// A connection attaching for the first time is not attached until the
    /// caller [`admit`](AttachedSinks::admit)s it after the replay.
    ///
    /// Returns whether this took another connection's sink out, which only an
    /// exclusive attach does. It is answered here, by the step that does it,
    /// because nothing can tell afterwards.
    pub(super) fn begin_attach(&mut self, writer: &SharedWriter, additive: bool) -> bool {
        let admitted = self.is_attached(writer);
        let typed =
            self.sinks.iter().find(|s| Arc::ptr_eq(&s.writer, writer)).map_or(0, |s| s.typed);
        let displaced = !additive && self.sinks.iter().any(|s| !Arc::ptr_eq(&s.writer, writer));
        if !additive {
            self.sinks.clear();
        }
        self.sinks.retain(|s| !Arc::ptr_eq(&s.writer, writer));
        self.sinks.push(AttachedSink {
            writer: Arc::clone(writer),
            state: SinkState::Buffering(BufferedFrames::default()),
            admitted,
            typed,
            replayed_through: 0,
            // An attaching sink knows nothing about this session's image scene
            // until the combined replay hands it one.
            owes_image_replay: true,
        });
        displaced
    }

    /// Release a buffering sink once its replay is on the wire: drop the frames
    /// the snapshot at `snapshot_commit` already reflects, flush the rest in
    /// emission order, and flip the sink to `Live`.
    ///
    /// A backlog that overflowed while buffering resyncs instead — the sink's
    /// connection is marked replay-dirty for `session_id`, so its writer task
    /// sends a fresh full replay that supersedes whatever was shed.
    pub(super) fn finish_attach(
        &mut self,
        writer: &SharedWriter,
        snapshot_commit: u64,
        session_id: SessionId,
    ) {
        let Some(sink) = self.sinks.iter_mut().find(|s| Arc::ptr_eq(&s.writer, writer)) else {
            return;
        };
        let SinkState::Buffering(buffered) = std::mem::replace(&mut sink.state, SinkState::Live)
        else {
            return;
        };
        sink.replayed_through = sink.replayed_through.max(snapshot_commit);
        if buffered.overflowed {
            sink.owes_image_replay = true;
            sink.writer.queue.mark_dirty(session_id);
        }
        for frame in buffered.frames {
            if frame.commit.is_some_and(|commit| commit <= snapshot_commit) {
                continue;
            }
            sink.writer.queue.enqueue(&frame.msg);
        }
    }

    /// Fan one sink-bound frame out to every attached sink: straight into the
    /// connection's output queue for a `Live` sink, into the pending buffer for
    /// one still awaiting its replay.
    ///
    /// `commit` is the Term-commit cursor value that includes this frame's effect,
    /// or `None` for frames a replay snapshot cannot carry. Every step is
    /// non-blocking, which is what lets the caller hold the per-session set's lock
    /// across the whole fan-out without ever awaiting under it.
    pub(super) fn fan_out(&mut self, commit: Option<u64>, msg: &ServerMessage) {
        for sink in &mut self.sinks {
            deliver_frame(sink, commit, msg);
        }
    }

    /// Fan typed image records out to the sinks that can actually render them.
    ///
    /// An incapable sink is skipped rather than sent records it would reject:
    /// the same set can legitimately hold one capable viewer and one incapable
    /// diagnostic connection, and the capable ones must still converge. Returns
    /// how many sinks received the burst, which is the viewer count the
    /// zero/one/multiple-viewer contract is written against.
    ///
    /// A live record is session-scoped and droppable: a saturated link sheds it
    /// with that session's `PtyOutput`, marks the sink replay-dirty, and the
    /// combined replay supersedes everything shed.
    // @lat: [[terminal-images#Terminal Images#Capable-Sink Image Fanout]]
    pub(super) fn fan_out_images(
        &mut self,
        session_id: SessionId,
        required: TerminalImageCapabilities,
        messages: &[ServerMessage],
    ) -> usize {
        let mut delivered = 0;
        for sink in &mut self.sinks {
            if !sink.writer.queue.image_capabilities().supports(required) {
                continue;
            }
            if sink.owes_image_replay {
                // Suppressed: a delta against an unknown scene diverges.
                continue;
            }
            delivered += 1;
            // A shed frame supersedes the rest of the burst too, so the sink
            // stops here and waits for a combined replay.
            sink.owes_image_replay =
                !messages.iter().all(|msg| deliver_session_frame(sink, session_id, msg));
        }
        delivered
    }

    /// Which attached sinks currently owe a combined image replay.
    ///
    /// The caller plans ONE burst for all of them, which is what keeps the
    /// server from ever holding a per-sink copy of the scene.
    pub(super) fn image_replay_debt(&self, required: TerminalImageCapabilities) -> usize {
        self.sinks
            .iter()
            .filter(|sink| {
                sink.owes_image_replay && sink.writer.queue.image_capabilities().supports(required)
            })
            .count()
    }

    /// Deliver one planned replay burst to every capable sink that owes one and
    /// clear its debt, returning how many received it.
    ///
    /// Replay records stay on the `Keep` lane, but only while the whole burst
    /// fits that sink's remaining Keep budget. An oversized scene is replaced
    /// atomically by the bounded empty-scene replay plus its typed rejection.
    // @lat: [[terminal-images#Terminal Images#Combined Image Replay]]
    pub(super) fn fan_out_image_replay(
        &mut self,
        required: TerminalImageCapabilities,
        records: &[ServerMessage],
        degraded: &[ServerMessage],
    ) -> usize {
        let mut delivered = 0;
        for sink in &mut self.sinks {
            if !sink.owes_image_replay || !sink.writer.queue.image_capabilities().supports(required)
            {
                continue;
            }
            let queued = match &mut sink.state {
                SinkState::Live => sink.writer.queue.enqueue_image_replay(records, degraded),
                SinkState::Buffering(buffered) => buffer_image_replay(buffered, records),
            };
            if queued {
                delivered += 1;
                sink.owes_image_replay = false;
            }
        }
        delivered
    }

    /// Detach the sink identified by `writer` (`Arc::ptr_eq`); returns whether it
    /// was present. The Arc identity token is the same guard `detach_sessions`
    /// applied to the old single slot, so a stale disconnect cannot drop a newer
    /// sink.
    pub(crate) fn detach(&mut self, writer: &SharedWriter) -> bool {
        let before = self.sinks.len();
        self.sinks.retain(|s| !Arc::ptr_eq(&s.writer, writer));
        self.sinks.len() != before
    }

    /// Whether `writer`'s connection has a sink installed here (`Arc::ptr_eq`),
    /// attached or still attaching. This is who output reaches, not who may
    /// address the session: that is [`AttachedSinks::is_attached`].
    pub(crate) fn contains(&self, writer: &SharedWriter) -> bool {
        self.sinks.iter().any(|s| Arc::ptr_eq(&s.writer, writer))
    }

    /// Whether `writer`'s connection is attached to this session: it has a
    /// sink here and the attach or create that installed it has completed.
    ///
    /// This is the first check of every frame that addresses a session. It
    /// fails for a connection whose sink was removed, so one displaced by
    /// another controller's attach, detached by a mode change or left behind
    /// by a workspace move is refused here, whatever it still remembers.
    pub(super) fn is_attached(&self, writer: &SharedWriter) -> bool {
        self.sinks.iter().any(|s| s.admitted && Arc::ptr_eq(&s.writer, writer))
    }

    /// Mark `writer`'s connection attached, the last step of a completed
    /// attach or create. Returns whether it has a sink here to mark: a sink
    /// another connection's attach replaced in the meantime stays gone.
    pub(super) fn admit(&mut self, writer: &SharedWriter) -> bool {
        let Some(sink) = self.sinks.iter_mut().find(|s| Arc::ptr_eq(&s.writer, writer)) else {
            return false;
        };
        sink.admitted = true;
        true
    }

    /// Record that `writer`'s connection is typing into the session now. A
    /// no-op when it has no sink here.
    pub(super) fn note_typed(&mut self, writer: &SharedWriter) {
        let Some(sink) = self.sinks.iter_mut().find(|s| Arc::ptr_eq(&s.writer, writer)) else {
            return;
        };
        self.typed_clock += 1;
        sink.typed = self.typed_clock;
    }

    /// The attached connections that have typed into the session, the most
    /// recent first.
    pub(super) fn typists(&self) -> Vec<&SharedWriter> {
        let mut typed: Vec<_> = self.sinks.iter().filter(|s| s.admitted && s.typed > 0).collect();
        typed.sort_by_key(|sink| std::cmp::Reverse(sink.typed));
        typed.into_iter().map(|sink| &sink.writer).collect()
    }

    /// End `writer`'s attachment and leave its sink in place, for a session
    /// this connection is closing: it still has to be sent `SessionExited`.
    pub(super) fn revoke(&mut self, writer: &SharedWriter) {
        if let Some(sink) = self.sinks.iter_mut().find(|s| Arc::ptr_eq(&s.writer, writer)) {
            sink.admitted = false;
        }
    }

    /// End every connection's attachment and leave the sinks in place. A
    /// session that has exited, or that has moved to another window, is
    /// nobody's to address until it is attached again; what its sinks are
    /// still owed, `SessionExited` above all, is delivered regardless.
    pub(super) fn revoke_all(&mut self) {
        for sink in &mut self.sinks {
            sink.admitted = false;
        }
    }

    /// Deliver one frame to `writer`'s sink alone, by its attach state exactly
    /// as [`AttachedSinks::fan_out`] would. A no-op when that connection has
    /// no sink here.
    pub(super) fn deliver_to(
        &mut self,
        writer: &SharedWriter,
        commit: Option<u64>,
        msg: &ServerMessage,
    ) {
        if let Some(sink) = self.sinks.iter_mut().find(|sink| Arc::ptr_eq(&sink.writer, writer)) {
            deliver_frame(sink, commit, msg);
        }
    }

    /// Put every `Live` sink `recipient` selects back into `Buffering`, so its
    /// output queues behind the repair replay about to be captured, and return
    /// those sinks' writers. The caller releases each with
    /// [`AttachedSinks::finish_attach`], whether or not the replay was built.
    pub(super) fn begin_repair(&mut self, recipient: &RepairTarget<'_>) -> Vec<SharedWriter> {
        let mut writers = Vec::new();
        for sink in &mut self.sinks {
            if matches!(sink.state, SinkState::Live)
                && match recipient {
                    RepairTarget::All => true,
                    RepairTarget::Request(writer) => Arc::ptr_eq(writer, &sink.writer),
                    RepairTarget::Overflow { queue, .. } => {
                        Arc::ptr_eq(queue, &sink.writer.queue.0)
                    }
                }
            {
                sink.state = SinkState::Buffering(BufferedFrames::default());
                writers.push(Arc::clone(&sink.writer));
            }
        }
        writers
    }

    /// Queue the repair replay to each of `writers`' sinks, ahead of whatever
    /// they buffered since [`AttachedSinks::begin_repair`]. An overflow repair
    /// that also shed image deltas leaves the sink owing a combined replay.
    pub(super) fn queue_repair(
        &mut self,
        writers: &[SharedWriter],
        replay: &ServerMessage,
        recipient: &RepairTarget<'_>,
    ) {
        for sink in &mut self.sinks {
            if writers.iter().any(|writer| Arc::ptr_eq(writer, &sink.writer)) {
                sink.writer.queue.enqueue(replay);
                sink.owes_image_replay |=
                    matches!(recipient, RepairTarget::Overflow { with_images: true, .. });
            }
        }
    }
}

/// Hold a replay burst for a sink still awaiting its attach replay, reporting
/// whether the whole burst survived that buffer's own bound. An overflowed
/// buffer is discarded wholesale, so the sink must keep owing the replay: the
/// resync `finish_attach` asks for carries text, not the image scene.
fn buffer_image_replay(buffered: &mut BufferedFrames, records: &[ServerMessage]) -> bool {
    for msg in records {
        buffered.push(None, msg);
    }
    !buffered.overflowed
}

/// Deliver one frame to a sink according to its attach state: straight into the
/// connection's queue when live, into the pending buffer while it still awaits
/// its replay.
fn deliver_frame(sink: &mut AttachedSink, commit: Option<u64>, msg: &ServerMessage) {
    if commit.is_some_and(|cursor| cursor <= sink.replayed_through) {
        return;
    }
    match &mut sink.state {
        SinkState::Live => {
            sink.writer.queue.enqueue(msg);
        }
        SinkState::Buffering(buffered) => {
            if !buffered.push(commit, msg) {
                sink.writer.queue.0.failed.notify_one();
                sink.writer.queue.shutdown();
            }
        }
    }
}

/// Deliver one session-scoped droppable frame, reporting whether it is actually
/// on its way to the client.
///
/// `false` means the frame was superseded: the connection's backlog for this
/// session was shed, or a fresh replay is already pending for it. Either way the
/// sink now needs a full scene rather than this delta.
fn deliver_session_frame(
    sink: &mut AttachedSink,
    session_id: SessionId,
    msg: &ServerMessage,
) -> bool {
    match &mut sink.state {
        SinkState::Live => sink.writer.queue.enqueue_session_frame(session_id, msg),
        SinkState::Buffering(buffered) => {
            buffered.push(None, msg);
            // An overflowed attach buffer is resynced by `finish_attach`, and
            // the sink already owes a replay while it buffers.
            !buffered.overflowed
        }
    }
}

impl BufferedFrames {
    /// A replay can replace text and images, but never an exit or a title.
    /// Return false only when the non-replaceable controls alone exceed budget.
    fn push(&mut self, commit: Option<u64>, msg: &ServerMessage) -> bool {
        let replaceable = |cursor: Option<u64>, frame: &ServerMessage| {
            cursor.is_some()
                || matches!(
                    frame,
                    ServerMessage::TerminalImageLive { .. }
                        | ServerMessage::TerminalImageReplay { .. }
                )
        };
        let bytes = out_frame_bytes(msg);
        if !self.overflowed
            && (self.bytes.saturating_add(bytes) > OUTPUT_QUEUE_PTY_BYTES
                || self.frames.len() >= OUTPUT_QUEUE_MAX_FRAMES)
        {
            self.frames.retain(|frame| !replaceable(frame.commit, &frame.msg));
            self.bytes = self.frames.iter().map(|frame| out_frame_bytes(&frame.msg)).sum();
            self.overflowed = true;
        }
        if self.overflowed && replaceable(commit, msg) {
            return true;
        }
        if !batch_can_ever_fit(self.bytes.saturating_add(bytes), self.frames.len() + 1) {
            return false;
        }
        self.bytes += bytes;
        self.frames.push_back(BufferedFrame { commit, msg: msg.clone() });
        true
    }
}

/// The per-session set of attached client sinks. A **std** mutex: every critical
/// section is non-blocking bookkeeping plus a queue enqueue, so the compiler
/// enforces that no sink send is ever awaited while the set is locked (#58).
/// Empty when the session is detached (the reader silently skips sends).
pub type ClientWriter = Arc<std::sync::Mutex<AttachedSinks>>;

/// Lock the per-session attached-sink set.
///
/// The only holders do panic-free `Vec`/`VecDeque` work, so poisoning cannot
/// occur in practice; recover rather than propagate if it somehow does.
pub fn lock_sinks(client_writer: &ClientWriter) -> std::sync::MutexGuard<'_, AttachedSinks> {
    client_writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Build a `SharedWriter` over `write_half`, backed by its own output queue and
/// drain task, for tests that read the resulting frames off a socket pair.
#[cfg(test)]
pub fn test_shared_writer<W>(write_half: W) -> SharedWriter
where
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (sink, _drain) = spawn_output_queue(write_half, new_live_session_registry());
    Arc::new(ClientSink::new(sink))
}

pub(super) enum RepairTarget<'a> {
    All,
    Request(&'a SharedWriter),
    Overflow { queue: &'a Arc<OutputQueueShared>, with_images: bool },
}

// ── Bounded per-connection output queue (feature 013 T029, generalized) ──────
//
// A stalled consumer must never block the fan-out hot path (research D5,
// FR-013). If `send_pty_output` / `send_to_client` wrote straight to a stalled
// socket, the owning session's `pty_reader_task` would wedge on the write,
// back-pressuring the PTY and freezing the running program — and, because the
// authoritative `Term` is shared, stalling every other client with it. So EVERY
// connection — local Unix socket as well as remote TCP — interposes this bounded
// queue: its `SharedWriter` only enqueues (never awaits the socket), and a single
// drain task owns the write half. A SIGSTOP'd or merely slow local client is
// exactly as harmless as a slow tailnet link.
//
// When queued `PtyOutput` would exceed the cap the whole backlog is dropped and
// its sessions are marked replay-dirty; the drain task then sends each a fresh
// full `SessionReplay` once the consumer drains (catch-up-to-current, the tmux
// `%pause`→`capture-pane` model).

/// Enqueue handle into a connection's bounded output queue. Cloneable and
/// cheap: every `SharedWriter` clone for the connection (the window-registry slot
/// and each attached session's `client_writer`) holds one, all funneling into the
/// single queue drained by [`output_queue_drain`].
#[derive(Clone)]
pub struct OutputSink(Arc<OutputQueueShared>);

/// Shared state between a connection's [`OutputSink`] producers and its
/// one drain task. The queue is guarded by a *std* mutex: every critical section
/// is a few non-blocking `VecDeque` / `HashSet` operations and never spans an
/// `.await`, so producers never park on the link (and the `!Send` guard makes the
/// compiler enforce that discipline in the spawned drain task).
pub(super) struct OutputQueueShared {
    inner: std::sync::Mutex<OutputQueueInner>,
    /// Wakes the drain task when frames are enqueued, a session goes replay-dirty,
    /// or the connection is shutting down.
    notify: tokio::sync::Notify,
    /// A failed writer must also wake the reader to release its participant.
    failed: tokio::sync::Notify,
    /// What this connection advertised in its `Hello`, apart from images.
    caps: SharedCaps,
    /// This connection's `Hello` image-renderer capability, packed by
    /// [`pack_image_capabilities`]. It lives here rather than behind the
    /// connection's async mutex because the image fan-out runs inside the
    /// per-session sink lock, where nothing may await.
    image_capabilities: std::sync::atomic::AtomicU32,
}

/// Pack a capability set into one atomic word: the low bits are feature bits,
/// the sign bit is runtime enablement.
const IMAGE_RUNTIME_ENABLED_BIT: u32 = 1 << 31;

fn pack_image_capabilities(capabilities: TerminalImageCapabilities) -> u32 {
    let mut packed = u32::from(capabilities.features.bits());
    if capabilities.runtime_enabled {
        packed |= IMAGE_RUNTIME_ENABLED_BIT;
    }
    packed
}

fn unpack_image_capabilities(packed: u32) -> TerminalImageCapabilities {
    TerminalImageCapabilities {
        runtime_enabled: packed & IMAGE_RUNTIME_ENABLED_BIT != 0,
        features: scribe_common::terminal_images::TerminalImageFeatures::from_bits(
            u16::try_from(packed & u32::from(u16::MAX)).unwrap_or(0),
        ),
    }
}

struct OutputQueueInner {
    /// Frames awaiting the link, in send order.
    frames: VecDeque<OutFrame>,
    /// Running total of queued droppable `PtyOutput` payload bytes — the quantity
    /// the overflow cap ([`OUTPUT_QUEUE_PTY_BYTES`]) governs.
    queued_pty_bytes: usize,
    /// Running total of queued bytes across EVERY frame kind (droppable and
    /// `Keep`), governed by [`OUTPUT_QUEUE_TOTAL_BYTES`] so an unbounded
    /// `Keep` backlog on a stalled link is bounded too, not just `PtyOutput`.
    queued_total_bytes: usize,
    /// Sessions whose `PtyOutput` backlog was dropped and that therefore owe a
    /// fresh full replay. While a session sits here its live `PtyOutput` is
    /// suppressed (the pending replay supersedes it), which is what lets the queue
    /// actually drain on a saturated link so the replay can be sent.
    dirty: HashSet<SessionId>,
    /// A queued image delta can be shed later by a different pane's output.
    dirty_images: HashSet<SessionId>,
    /// Set at teardown so the drain task flushes what remains and exits.
    closed: bool,
}

/// One queued frame. Only [`OutFrame::Session`] is droppable by the overflow
/// policy: it carries a session's high-volume incremental streams — raw
/// `PtyOutput` and the typed live image records committed alongside it — whose
/// loss a fresh combined replay repairs. Every other message (takeover notice,
/// session-exit, workspace update, an attach or resync replay, …) is kept so it
/// is never silently lost. Each variant carries its accounted byte size so both
/// the droppable cap and the total-queue cap can be maintained in O(1) on pop.
#[derive(Clone)]
enum OutFrame {
    Session { session_id: SessionId, bytes: usize, msg: ServerMessage },
    Keep { bytes: usize, msg: ServerMessage },
}

fn keep_frames(messages: &[ServerMessage]) -> Vec<OutFrame> {
    messages
        .iter()
        .map(|msg| OutFrame::Keep { bytes: out_frame_bytes(msg), msg: msg.clone() })
        .collect()
}

pub(super) fn keep_batch_cost(messages: &[ServerMessage]) -> usize {
    messages.iter().fold(0usize, |total, msg| total.saturating_add(out_frame_bytes(msg)))
}

fn batch_can_ever_fit(bytes: usize, frames: usize) -> bool {
    bytes <= OUTPUT_QUEUE_TOTAL_BYTES && frames <= OUTPUT_QUEUE_MAX_FRAMES
}

/// Make room for an already-bounded Keep batch by shedding only droppable
/// backlog. Returns false without mutating the queue when existing Keep frames
/// leave too little room even after that shed.
fn make_keep_batch_fit(g: &mut OutputQueueInner, bytes: usize, frames: usize) -> bool {
    let keep_frames =
        g.frames.iter().filter(|frame| matches!(frame, OutFrame::Keep { .. })).count();
    let keep_bytes = g.queued_total_bytes.saturating_sub(g.queued_pty_bytes);
    if keep_bytes.saturating_add(bytes) > OUTPUT_QUEUE_TOTAL_BYTES
        || keep_frames.saturating_add(frames) > OUTPUT_QUEUE_MAX_FRAMES
    {
        return false;
    }
    if g.queued_total_bytes.saturating_add(bytes) > OUTPUT_QUEUE_TOTAL_BYTES
        || g.frames.len().saturating_add(frames) > OUTPUT_QUEUE_MAX_FRAMES
    {
        drop_pty_backlog(g);
    }
    true
}

impl OutputQueueInner {
    /// Pop the next queued frame's message in send order, decrementing both the
    /// `PtyOutput` byte total and the whole-queue byte total so the overflow caps
    /// track what is still buffered.
    fn pop_message(&mut self) -> Option<ServerMessage> {
        match self.frames.pop_front()? {
            OutFrame::Session { bytes, msg, .. } => {
                self.queued_pty_bytes = self.queued_pty_bytes.saturating_sub(bytes);
                self.queued_total_bytes = self.queued_total_bytes.saturating_sub(bytes);
                Some(msg)
            }
            OutFrame::Keep { bytes, msg } => {
                self.queued_total_bytes = self.queued_total_bytes.saturating_sub(bytes);
                Some(msg)
            }
        }
    }
}

impl OutputQueueShared {
    fn lock(&self) -> std::sync::MutexGuard<'_, OutputQueueInner> {
        // The only lock holders are the enqueue path and the drain task, both
        // doing panic-free `VecDeque` / `HashSet` work, so poisoning cannot occur
        // in practice; recover rather than propagate if it somehow does.
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl OutputSink {
    /// Record this connection's advertised image-renderer capability.
    pub(crate) fn set_image_capabilities(&self, capabilities: TerminalImageCapabilities) {
        self.0.image_capabilities.store(pack_image_capabilities(capabilities), Ordering::Relaxed);
    }

    /// The image subset this connection may use right now: what its renderer
    /// advertised, within Scribe's v1 subset, and nothing while the master
    /// switch is off.
    pub(crate) fn image_capabilities(&self) -> TerminalImageCapabilities {
        self.image_capabilities_under(crate::terminal_image_sharing::images_master_enabled())
    }

    /// [`Self::image_capabilities`] under an explicit master switch.
    ///
    /// The switch is applied on every read rather than once at `Hello`, so a
    /// connection made while images were off is capable again the moment they
    /// are turned on.
    pub(crate) fn image_capabilities_under(
        &self,
        master_enabled: bool,
    ) -> TerminalImageCapabilities {
        crate::terminal_image_sharing::effective_connection_subset(
            unpack_image_capabilities(self.0.image_capabilities.load(Ordering::Relaxed)),
            master_enabled,
        )
    }

    /// What this connection advertised in its `Hello`.
    pub(super) fn caps(&self) -> ConnectionCaps {
        self.0.caps.load()
    }

    /// Record what this connection's `Hello` advertised.
    pub(super) fn set_caps(&self, caps: ConnectionCaps) {
        self.0.caps.store(caps);
    }

    /// Turn one capability on or off, for a test that negotiates no `Hello`.
    #[cfg(test)]
    pub(super) fn set_capability(&self, cap: Cap, on: bool) {
        self.set_caps(self.caps().with(cap, on));
    }

    /// Downgrade `msg` to what this connection can decode, or `None` to
    /// withhold it. Every rule that depends on a `Hello` capability is here, so
    /// no sender has to check one before it enqueues.
    ///
    /// Which frames carry AI values, and what each downgrade does to them, is
    /// decided beside [`ServerMessage`] itself. Only a frame that carries some,
    /// bound for a peer missing an AI capability, is copied.
    fn compatible_message<'a>(&self, msg: &'a ServerMessage) -> Option<Cow<'a, ServerMessage>> {
        let caps = self.caps();
        if matches!(msg, ServerMessage::LanApprovalDismiss { .. })
            && !caps.has(Cap::LanApprovalDismiss)
        {
            return None;
        }
        if matches!(msg, ServerMessage::ResumeProgramChanged { .. })
            && !caps.has(Cap::ProgramResume)
        {
            return None;
        }
        let (pi_provider, background_wait) =
            (caps.has(Cap::PiProvider), caps.has(Cap::AiBackgroundWait));
        if (pi_provider && background_wait) || !msg.carries_ai_metadata() {
            return Some(Cow::Borrowed(msg));
        }
        let mut compatible = msg.clone();
        if !compatible.make_pi_provider_compatible(pi_provider) {
            return None;
        }
        if !background_wait {
            compatible.make_background_wait_compatible();
        }
        Some(Cow::Owned(compatible))
    }

    /// Enqueue one `ServerMessage` for the drain task. Never blocks on the link.
    ///
    /// `PtyOutput` is the sole droppable, high-volume stream: while its session is
    /// replay-dirty it is suppressed, and when the queued `PtyOutput` backlog would
    /// exceed [`OUTPUT_QUEUE_PTY_BYTES`] the entire backlog is dropped and every
    /// affected session (this one included) is marked replay-dirty. Every other
    /// message is kept in order, but the whole queue is bounded too
    /// ([`OUTPUT_QUEUE_TOTAL_BYTES`] / [`OUTPUT_QUEUE_MAX_FRAMES`]):
    /// on breach the droppable backlog is shed, and a queue still over ceiling is
    /// a hopelessly stalled link, so the connection is closed (bounded resource
    /// use, FR-013).
    ///
    /// The (potentially multi-MB) message clone is built BEFORE the queue lock is
    /// taken, so the std mutex is only ever held for O(1) `VecDeque`/`HashSet`
    /// bookkeeping — never for a large `memcpy`.
    ///
    /// Returns `false` only when the connection is already closed — the enqueue
    /// equivalent of the pre-queue "dead socket" write error.
    pub(super) fn enqueue(&self, msg: &ServerMessage) -> bool {
        let Some(msg) = self.compatible_message(msg) else {
            return true;
        };
        let msg = msg.as_ref();
        let bytes = out_frame_bytes(msg);
        if let ServerMessage::PtyOutput { session_id, .. } = msg {
            return self.enqueue_droppable(*session_id, bytes, msg).is_some();
        }
        // Clone off the lock (see doc-comment): the frame is prepared here and
        // simply discarded if the queue is already closed.
        let frame = OutFrame::Keep { bytes, msg: msg.clone() };
        let mut g = self.0.lock();
        if g.closed {
            return false;
        }
        g.queued_total_bytes += bytes;
        g.frames.push_back(frame);
        enforce_queue_ceiling(&mut g);
        if g.closed {
            self.0.failed.notify_one();
            return false;
        }
        drop(g);
        self.0.notify.notify_one();
        true
    }

    /// Atomically enqueue one combined image replay without ever exposing a
    /// partial scene or letting an oversized `Keep` burst close the connection.
    ///
    /// A full replay that cannot fit alongside the sink's existing `Keep`
    /// frames is replaced by `degraded`, the two-record empty scene carrying a
    /// typed quota rejection. Droppable backlog does not consume Keep budget —
    /// it is shed to make room before the batch is installed.
    fn enqueue_image_replay(&self, records: &[ServerMessage], degraded: &[ServerMessage]) -> bool {
        if records.is_empty() || degraded.is_empty() {
            return false;
        }
        let full_cost = keep_batch_cost(records);
        let degraded_cost = keep_batch_cost(degraded);
        let full_admissible = batch_can_ever_fit(full_cost, records.len());
        // Clone off the lock, as [`Self::enqueue`] does: both candidate batches
        // are built here so the std mutex only ever does O(1) bookkeeping.
        let mut full_frames = if full_admissible { keep_frames(records) } else { Vec::new() };
        let mut degraded_frames = keep_frames(degraded);

        let mut g = self.0.lock();
        if g.closed {
            return false;
        }
        let (frames, cost, was_degraded) =
            if full_admissible && make_keep_batch_fit(&mut g, full_cost, records.len()) {
                (std::mem::take(&mut full_frames), full_cost, false)
            } else if make_keep_batch_fit(&mut g, degraded_cost, degraded.len()) {
                (std::mem::take(&mut degraded_frames), degraded_cost, true)
            } else {
                return false;
            };

        g.queued_total_bytes = g.queued_total_bytes.saturating_add(cost);
        g.frames.extend(frames);
        if let Some(ServerMessage::TerminalImageReplay { session_id, .. }) = records.first() {
            g.dirty_images.remove(session_id);
        }
        enforce_queue_ceiling(&mut g);
        debug_assert!(!g.closed, "a pre-budgeted replay batch must survive the queue ceiling");
        drop(g);
        self.0.notify.notify_one();

        if was_degraded {
            warn!(
                replay_bytes = full_cost,
                replay_frames = records.len(),
                "terminal image replay exceeded the sink Keep budget; sent an empty scene"
            );
        }
        true
    }

    /// Enqueue one session-scoped droppable frame — raw `PtyOutput` or a live
    /// image record — reporting whether it is actually on its way.
    ///
    /// `false` means the frame was superseded rather than queued: the session
    /// already owes a fresh replay, or this frame's arrival shed the backlog.
    /// The image fan-out uses that answer to stop sending deltas and plan a
    /// combined replay instead; the raw output path ignores it, because the
    /// text resync the drain task already owes covers it.
    fn enqueue_session_frame(&self, session_id: SessionId, msg: &ServerMessage) -> bool {
        let bytes = out_frame_bytes(msg);
        self.enqueue_droppable(session_id, bytes, msg) == Some(true)
    }

    /// Shared droppable-frame policy. `None` means the connection is closed;
    /// `Some(false)` means the frame was superseded by a pending replay.
    fn enqueue_droppable(
        &self,
        session_id: SessionId,
        bytes: usize,
        msg: &ServerMessage,
    ) -> Option<bool> {
        // Clone off the lock (see doc-comment): the frame is prepared here and
        // simply discarded if the overflow policy below decides to drop it.
        let frame = OutFrame::Session { session_id, bytes, msg: msg.clone() };
        let mut g = self.0.lock();
        if g.closed {
            return None;
        }
        if g.dirty.contains(&session_id) {
            // A fresh replay is already pending for this session; its live
            // output is superseded — drop it and skip the wakeup.
            return Some(false);
        }
        let queued = if g.queued_pty_bytes.saturating_add(bytes) > OUTPUT_QUEUE_PTY_BYTES {
            // Overflow: shed the whole droppable backlog and let a fresh replay
            // catch every affected session (this one too) back up.
            drop_pty_backlog(&mut g);
            g.dirty.insert(session_id);
            false
        } else {
            g.queued_pty_bytes += bytes;
            g.queued_total_bytes += bytes;
            g.frames.push_back(frame);
            true
        };
        enforce_queue_ceiling(&mut g);
        drop(g);
        self.0.notify.notify_one();
        Some(queued)
    }

    /// Mark `session_id` replay-dirty so the drain task sends it a fresh full
    /// `SessionReplay`. The attach path uses this when a sink's pre-replay buffer
    /// overflowed: catching the client up to current supersedes the shed backlog.
    fn mark_dirty(&self, session_id: SessionId) {
        let mut g = self.0.lock();
        if g.closed {
            return;
        }
        g.dirty.insert(session_id);
        drop(g);
        self.0.notify.notify_one();
    }

    /// Mark the queue closed and wake the drain task so it flushes what remains
    /// (e.g. a final `RemoteDisconnect`) and exits, dropping the write half and
    /// closing the socket. Idempotent.
    fn shutdown(&self) {
        self.0.lock().closed = true;
        self.0.notify.notify_one();
    }

    /// Resolves once this connection's output has failed: a write error, a
    /// resync that could not be built, or a backlog over every bound. The
    /// connection's read loop waits on it, so a failed writer also releases
    /// the reader and its participant.
    pub(super) fn failed(&self) -> impl Future<Output = ()> + '_ {
        self.0.failed.notified()
    }
}

/// Drop every queued `PtyOutput` frame, marking each dropped session replay-dirty
/// so the drain task sends it a fresh full replay once the link drains. Kept
/// (control / replay) frames retain their relative order.
fn drop_pty_backlog(g: &mut OutputQueueInner) {
    let mut kept = VecDeque::with_capacity(g.frames.len());
    for frame in std::mem::take(&mut g.frames) {
        match frame {
            OutFrame::Session { session_id, msg, .. } => {
                g.dirty.insert(session_id);
                if matches!(msg, ServerMessage::TerminalImageLive { .. }) {
                    g.dirty_images.insert(session_id);
                }
            }
            keep @ OutFrame::Keep { .. } => kept.push_back(keep),
        }
    }
    g.frames = kept;
    // Only the droppable `PtyOutput` bytes leave the queue; the `Keep` bytes that
    // remain still count against the total.
    g.queued_total_bytes = g.queued_total_bytes.saturating_sub(g.queued_pty_bytes);
    g.queued_pty_bytes = 0;
}

/// Byte cost charged to a queued frame. High-volume payloads and the legacy
/// per-cell snapshot are sized precisely so the total-queue cap sees their real
/// footprint; small controls use [`OUTPUT_FRAME_NOMINAL_BYTES`].
fn out_frame_bytes(msg: &ServerMessage) -> usize {
    match msg {
        ServerMessage::PtyOutput { data, .. } => data.len(),
        ServerMessage::SessionReplay { replay, .. } => replay.replay_zstd.len(),
        ServerMessage::ScreenSnapshot { .. } => {
            rmp_serde::to_vec_named(msg).map_or(usize::MAX, |encoded| encoded.len())
        }
        // Image records carry canonical RGBA in bounded chunks. Charging them a
        // flat nominal would let a large scene's replay outgrow the queue's
        // byte ceiling without the ceiling ever noticing.
        ServerMessage::TerminalImageLive { message, .. } => live_record_bytes(message),
        ServerMessage::TerminalImageReplay { message, .. } => replay_record_bytes(message),
        _ => OUTPUT_FRAME_NOMINAL_BYTES,
    }
}

/// Payload bytes one live image record puts on the wire.
fn live_record_bytes(message: &scribe_common::terminal_images::TerminalImageLiveMessage) -> usize {
    use scribe_common::terminal_images::{TerminalImageLiveMessage, TerminalImageUpdate};
    match message {
        TerminalImageLiveMessage::Update {
            update: TerminalImageUpdate::DefinitionChunk { chunk },
            ..
        } => OUTPUT_FRAME_NOMINAL_BYTES.saturating_add(chunk.data.len()),
        _ => OUTPUT_FRAME_NOMINAL_BYTES,
    }
}

/// Payload bytes one replay record puts on the wire.
fn replay_record_bytes(
    message: &scribe_common::terminal_images::TerminalImageReplayMessage,
) -> usize {
    use scribe_common::terminal_images::TerminalImageReplayMessage;
    match message {
        TerminalImageReplayMessage::DefinitionChunk { chunk, .. } => {
            OUTPUT_FRAME_NOMINAL_BYTES.saturating_add(chunk.data.len())
        }
        _ => OUTPUT_FRAME_NOMINAL_BYTES,
    }
}

/// Bound total queue memory after an enqueue (feature 013 flow-control hardening,
/// FR-013). When the queue exceeds its total-byte or frame-count ceiling — a
/// stalled link accumulating `Keep` frames the `PtyOutput` cap does not govern —
/// shed the droppable backlog first; if it is STILL over ceiling the link cannot
/// keep up even with output dropped, so mark the connection closed for teardown
/// (the client auto-reconnects to a fresh replay). A no-op on a healthy queue.
fn enforce_queue_ceiling(g: &mut OutputQueueInner) {
    if g.queued_total_bytes <= OUTPUT_QUEUE_TOTAL_BYTES && g.frames.len() <= OUTPUT_QUEUE_MAX_FRAMES
    {
        return;
    }
    drop_pty_backlog(g);
    if g.queued_total_bytes > OUTPUT_QUEUE_TOTAL_BYTES || g.frames.len() > OUTPUT_QUEUE_MAX_FRAMES {
        warn!(
            queued_bytes = g.queued_total_bytes,
            frames = g.frames.len(),
            "output queue over ceiling after shedding backlog; closing stalled connection"
        );
        g.closed = true;
    }
}

/// Build a connection's output queue and spawn its drain task (which owns the
/// write half). Returns the enqueue handle to install into the connection's
/// `SharedWriter` plus the drain task's join handle, awaited (bounded) at
/// teardown by [`shutdown_output_queue`].
///
/// `live_sessions` is the registry the drain task rebuilds a catch-up
/// `SessionReplay` from when a session goes replay-dirty.
pub fn spawn_output_queue<W>(
    write_half: W,
    live_sessions: LiveSessionRegistry,
) -> (OutputSink, tokio::task::JoinHandle<()>)
where
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let shared = Arc::new(OutputQueueShared {
        inner: std::sync::Mutex::new(OutputQueueInner {
            frames: VecDeque::new(),
            queued_pty_bytes: 0,
            queued_total_bytes: 0,
            dirty: HashSet::new(),
            dirty_images: HashSet::new(),
            closed: false,
        }),
        notify: tokio::sync::Notify::new(),
        failed: tokio::sync::Notify::new(),
        // Incapable until this connection's `Hello` says otherwise.
        caps: SharedCaps::default(),
        image_capabilities: std::sync::atomic::AtomicU32::new(0),
    });
    let drain = tokio::spawn(output_queue_drain(Arc::clone(&shared), write_half, live_sessions));
    (OutputSink(shared), drain)
}

/// Write one queued frame, reporting whether the connection is still usable.
///
/// A frame that cannot be encoded — most plausibly a `ScreenSnapshot` of a very
/// deep scrollback exceeding [`scribe_common::framing::MAX_MESSAGE_SIZE`] — is
/// dropped with a log line rather than taken as a connection fault: encoding
/// fails before any byte reaches the socket, so the stream is still intact and
/// the next frame is fine. Only a genuine I/O error, which can leave a partial
/// frame on the wire, tears the connection down.
async fn write_queued_frame<W>(write_half: &mut W, msg: &ServerMessage, binary_output: bool) -> bool
where
    W: tokio::io::AsyncWrite + Unpin,
{
    match write_server_message(write_half, msg, binary_output).await {
        Ok(()) => true,
        Err(ScribeError::Io { source }) => {
            debug!("output queue write failed: {source}");
            false
        }
        Err(e) => {
            warn!("dropping unsendable frame: {e}");
            true
        }
    }
}

/// Drain a finite prefix before each repair. A busy sibling can keep the FIFO
/// nonempty indefinitely, but must never starve a pane that lost output.
async fn output_queue_drain<W>(
    shared: Arc<OutputQueueShared>,
    mut write_half: W,
    live_sessions: LiveSessionRegistry,
) where
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut repairs = Vec::new();
    loop {
        let pending = {
            let g = shared.lock();
            if g.closed && g.frames.is_empty() {
                return;
            }
            if g.closed {
                repairs.clear();
            } else if repairs.is_empty() {
                repairs.extend(g.dirty.iter().copied());
            }
            g.frames.len()
        };
        for _ in 0..pending {
            let Some(msg) = shared.lock().pop_message() else { break };
            let binary = shared.caps.load().has(Cap::BinaryOutput);
            if !write_queued_frame(&mut write_half, &msg, binary).await {
                shared.lock().closed = true;
                shared.failed.notify_one();
                return;
            }
        }
        if let Some(id) = repairs.pop() {
            // Queue the replacement like any other frame. Its cursor filters
            // concurrent output, and a second overflow remains a new debt.
            let with_images = {
                let mut g = shared.lock();
                g.dirty.remove(&id);
                g.dirty_images.remove(&id)
            };
            let target = RepairTarget::Overflow { queue: &shared, with_images };
            if let Err(error) = repair_session(id, &live_sessions, target).await
                && error.kind() != std::io::ErrorKind::NotFound
            {
                warn!(%id, %error, "resync replay build failed");
                shared.lock().closed = true;
                shared.failed.notify_one();
                return;
            }
        } else if pending == 0 {
            shared.notify.notified().await;
        }
    }
}

/// Stop a connection's drain task at teardown, bounded so a wedged consumer
/// cannot exceed the disable budget (FR-016). Any already-queued final frame
/// (e.g. the sever `RemoteDisconnect`) flushes first; then the write half drops
/// and the socket closes.
pub(super) async fn shutdown_output_queue(
    sink: &OutputSink,
    mut drain_task: tokio::task::JoinHandle<()>,
) {
    sink.shutdown();
    if tokio::time::timeout(REMOTE_SEVER_NOTICE_TIMEOUT, &mut drain_task).await.is_err() {
        drain_task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{live_session_with_sink, pty_frame};
    use super::super::{send_image_replay, send_to_client};
    use super::*;
    use scribe_common::framing::{MAX_MESSAGE_SIZE, read_message};
    use scribe_common::screen::{ScreenCell, ScreenSnapshot};
    use scribe_common::terminal_images::{
        BoundedImageBytes, TerminalImageDataChunk, TerminalImageGeneration,
        TerminalImageRejectionReason, TerminalImageReplayMessage, TerminalOutputSequence,
        TerminalScreenKind,
    };

    fn empty_output_queue() -> OutputQueueInner {
        OutputQueueInner {
            frames: VecDeque::new(),
            queued_pty_bytes: 0,
            queued_total_bytes: 0,
            dirty: HashSet::new(),
            dirty_images: HashSet::new(),
            closed: false,
        }
    }

    fn bare_output_sink() -> OutputSink {
        OutputSink(Arc::new(OutputQueueShared {
            inner: std::sync::Mutex::new(empty_output_queue()),
            notify: tokio::sync::Notify::new(),
            failed: tokio::sync::Notify::new(),
            caps: SharedCaps::default(),
            image_capabilities: std::sync::atomic::AtomicU32::new(0),
        }))
    }

    /// One planned replay burst carrying `chunks` maximum-sized definition
    /// chunks, i.e. `chunks` MiB of canonical RGBA on the `Keep` lane.
    fn image_replay_records(session_id: SessionId, chunks: usize) -> Vec<ServerMessage> {
        let generation = TerminalImageGeneration(7);
        let sequence = TerminalOutputSequence(11);
        let chunk = BoundedImageBytes::new(vec![0; BoundedImageBytes::MAX_LEN])
            .expect("maximum replay chunk");
        let mut records = vec![ServerMessage::TerminalImageReplay {
            session_id,
            message: TerminalImageReplayMessage::Begin {
                generation,
                after_sequence: sequence,
                definition_count: 1,
                placement_count: 0,
                total_rgba_bytes: (chunks * BoundedImageBytes::MAX_LEN) as u64,
                active_screen: Some(TerminalScreenKind::Primary),
                rejection: None,
            },
        }];
        for index in 0..chunks {
            records.push(ServerMessage::TerminalImageReplay {
                session_id,
                message: TerminalImageReplayMessage::DefinitionChunk {
                    generation,
                    chunk: TerminalImageDataChunk {
                        id: scribe_common::terminal_images::TerminalImageId(1),
                        generation,
                        offset: (index * BoundedImageBytes::MAX_LEN) as u64,
                        data: chunk.clone(),
                        final_chunk: index + 1 == chunks,
                    },
                },
            });
        }
        records.push(ServerMessage::TerminalImageReplay {
            session_id,
            message: TerminalImageReplayMessage::Commit { generation, through_sequence: sequence },
        });
        records
    }

    /// A live sink owing a combined replay, plus the queue it writes into.
    fn sink_owing_a_replay(required: TerminalImageCapabilities) -> (OutputSink, ClientWriter) {
        let queue = bare_output_sink();
        queue.set_image_capabilities(required);
        let client_writer = Arc::new(std::sync::Mutex::new(AttachedSinks {
            sinks: vec![AttachedSink {
                admitted: true,
                typed: 0,
                writer: Arc::new(ClientSink::new(queue.clone())),
                state: SinkState::Live,
                replayed_through: 0,
                owes_image_replay: true,
            }],
            ..Default::default()
        }));
        (queue, client_writer)
    }

    #[test]
    fn drop_pty_backlog_cannot_shrink_an_over_ceiling_keep_scene() {
        let session_id = SessionId::new();
        let mut queue = empty_output_queue();
        queue.frames.push_back(OutFrame::Session {
            session_id,
            bytes: 8,
            msg: ServerMessage::PtyOutput { session_id, data: vec![0; 8] },
        });
        queue.frames.push_back(OutFrame::Keep {
            bytes: OUTPUT_QUEUE_TOTAL_BYTES + 1,
            msg: ServerMessage::Error {
                message: String::from("oversized image replay"),
                create_launch_id: None,
            },
        });
        queue.queued_pty_bytes = 8;
        queue.queued_total_bytes = OUTPUT_QUEUE_TOTAL_BYTES + 9;

        drop_pty_backlog(&mut queue);

        assert_eq!(queue.frames.len(), 1);
        assert!(matches!(queue.frames.front(), Some(OutFrame::Keep { .. })));
        assert_eq!(queue.queued_pty_bytes, 0);
        assert_eq!(queue.queued_total_bytes, OUTPUT_QUEUE_TOTAL_BYTES + 1);
        assert!(queue.dirty.contains(&session_id));
    }

    #[test]
    fn enforce_queue_ceiling_closes_an_over_ceiling_keep_scene() {
        let mut queue = empty_output_queue();
        queue.frames.push_back(OutFrame::Keep {
            bytes: OUTPUT_QUEUE_TOTAL_BYTES + 1,
            msg: ServerMessage::Error {
                message: String::from("oversized image replay"),
                create_launch_id: None,
            },
        });
        queue.queued_total_bytes = OUTPUT_QUEUE_TOTAL_BYTES + 1;

        enforce_queue_ceiling(&mut queue);

        assert!(queue.closed, "the generic Keep policy cannot recover this shape");
    }

    #[test]
    fn screen_snapshot_is_charged_its_encoded_size() {
        let session_id = SessionId::new();
        let snapshot = ScreenSnapshot {
            cells: vec![ScreenCell {
                c: 'x',
                fg: scribe_common::screen::ScreenColor::Named(256),
                bg: scribe_common::screen::ScreenColor::Named(257),
                flags: scribe_common::screen::CellFlags::default(),
            }],
            cols: 1,
            rows: 1,
            cursor_col: 0,
            cursor_row: 0,
            cursor_style: scribe_common::screen::CursorStyle::Block,
            cursor_visible: true,
            alt_screen: false,
            active_dec_modes: Vec::new(),
            scrollback: Vec::new(),
            scrollback_rows: 0,
        };
        let message = ServerMessage::ScreenSnapshot { session_id, snapshot };
        let encoded = rmp_serde::to_vec_named(&message).expect("snapshot encodes");

        assert_eq!(out_frame_bytes(&message), encoded.len());
        assert_ne!(out_frame_bytes(&message), OUTPUT_FRAME_NOMINAL_BYTES);
    }

    #[tokio::test]
    async fn full_scrollback_snapshot_repair_encodes_and_reaches_the_client() {
        const COLS: u16 = 273;
        const ROWS: u16 = 24;
        const SCROLLBACK_ROWS: u32 = 10_000;
        let cell = ScreenCell {
            c: 'x',
            fg: scribe_common::screen::ScreenColor::Named(256),
            bg: scribe_common::screen::ScreenColor::Named(257),
            flags: scribe_common::screen::CellFlags::default(),
        };
        let snapshot = ScreenSnapshot {
            cells: vec![cell.clone(); usize::from(COLS) * usize::from(ROWS)],
            cols: COLS,
            rows: ROWS,
            cursor_col: 0,
            cursor_row: 0,
            cursor_style: scribe_common::screen::CursorStyle::Block,
            cursor_visible: true,
            alt_screen: false,
            active_dec_modes: Vec::new(),
            scrollback: vec![cell; usize::from(COLS) * SCROLLBACK_ROWS as usize],
            scrollback_rows: SCROLLBACK_ROWS,
        };
        let session_id = SessionId::new();
        let snapshot_message = ServerMessage::ScreenSnapshot { session_id, snapshot };
        let snapshot_bytes = rmp_serde::to_vec_named(&snapshot_message)
            .expect("full snapshot still serializes")
            .len();
        assert!(snapshot_bytes > MAX_MESSAGE_SIZE as usize, "fixture must reproduce the defect");
        let ServerMessage::ScreenSnapshot { snapshot: oversized, .. } = snapshot_message else {
            panic!("constructed snapshot message")
        };

        let replay = scribe_common::screen_replay::build_session_replay(&oversized)
            .expect("repair replay builds");
        let repair = ServerMessage::SessionReplay { session_id, replay };
        let repair_bytes = rmp_serde::to_vec_named(&repair).expect("repair encodes").len();
        assert!(repair_bytes <= MAX_MESSAGE_SIZE as usize);

        let (mut server, mut client) = tokio::io::duplex(1024 * 1024);
        assert!(write_queued_frame(&mut server, &repair, false).await);
        let received: ServerMessage =
            read_message(&mut client).await.expect("repair reached client");
        assert!(
            matches!(received, ServerMessage::SessionReplay { session_id: id, .. } if id == session_id)
        );
    }

    /// A scene that still fits the Keep budget once the droppable backlog the
    /// queue may safely shed is ignored stays non-droppable and is queued whole.
    #[tokio::test]
    async fn a_fitting_replay_sheds_droppable_backlog_and_is_queued_whole() {
        let session_id = SessionId::new();
        let required = TerminalImageCapabilities::V1;
        let (queue, client_writer) = sink_owing_a_replay(required);
        queue.enqueue_session_frame(
            session_id,
            &ServerMessage::PtyOutput { session_id, data: vec![0; OUTPUT_QUEUE_PTY_BYTES] },
        );
        let records = image_replay_records(session_id, 13);
        let cost = keep_batch_cost(&records);
        assert!(cost <= OUTPUT_QUEUE_TOTAL_BYTES, "the scene must fit the Keep budget alone");
        assert!(
            cost + OUTPUT_QUEUE_PTY_BYTES > OUTPUT_QUEUE_TOTAL_BYTES,
            "but not alongside the droppable backlog"
        );

        assert_eq!(send_image_replay(&client_writer, required, &records), 1);

        let inner = queue.0.lock();
        assert!(!inner.closed);
        assert_eq!(inner.frames.len(), records.len(), "the whole scene is queued");
        assert_eq!(inner.queued_pty_bytes, 0, "the droppable backlog made the room");
        assert!(inner.dirty.contains(&session_id), "the shed session owes a text resync");
    }

    #[tokio::test]
    async fn oversized_image_replay_degrades_without_closing_across_attach_cycles() {
        let session_id = SessionId::new();
        let required = TerminalImageCapabilities::V1;
        let (queue, client_writer) = sink_owing_a_replay(required);
        let records = image_replay_records(session_id, 17);
        assert!(keep_batch_cost(&records) > OUTPUT_QUEUE_TOTAL_BYTES);

        for _ in 0..3 {
            assert_eq!(send_image_replay(&client_writer, required, &records), 1);
            let mut inner = queue.0.lock();
            assert!(!inner.closed);
            assert!(inner.queued_total_bytes < OUTPUT_QUEUE_TOTAL_BYTES);
            assert_eq!(inner.frames.len(), 2);
            assert!(matches!(
                inner.frames.front(),
                Some(OutFrame::Keep {
                    msg: ServerMessage::TerminalImageReplay {
                        message: TerminalImageReplayMessage::Begin {
                            definition_count: 0,
                            placement_count: 0,
                            rejection: Some(rejection),
                            ..
                        },
                        ..
                    },
                    ..
                }) if rejection.reason == TerminalImageRejectionReason::QuotaExceeded
            ));
            let drained = std::iter::from_fn(|| inner.pop_message()).count();
            assert_eq!(drained, 2, "the whole degraded burst reaches the drain task");
            drop(inner);
            lock_sinks(&client_writer).sinks[0].owes_image_replay = true;
        }
    }

    #[tokio::test]
    async fn overflow_resync_preserves_the_final_echo_only_for_the_stalled_sink() {
        let queue = bare_output_sink();
        let writer = Arc::new(ClientSink::new(queue.clone()));
        let (id, sessions, _slaves) = live_session_with_sink(80, 24, &writer).await;
        let (term, sinks) = {
            let registry = sessions.read().await;
            (
                Arc::clone(&registry[&id].handles.term),
                Arc::clone(&registry[&id].handles.client_writer),
            )
        };
        let other = bare_output_sink();
        let peer = Arc::new(ClientSink::new(other.clone()));
        lock_sinks(&sinks).begin_attach(&peer, true);
        lock_sinks(&sinks).finish_attach(&peer, 0, id);
        queue.mark_dirty(id);
        let (server, mut client) = tokio::io::duplex(4096);
        let guard = term.lock().await;
        let drain = output_queue_drain(Arc::clone(&queue.0), server, sessions);
        tokio::pin!(drain);
        assert!(futures_util::poll!(&mut drain).is_pending());
        send_to_client(&sinks, Some(1), &pty_frame(id, "last"));
        drop(guard);
        let verify = async {
            let replay: ServerMessage = read_message(&mut client).await.unwrap();
            assert!(matches!(replay, ServerMessage::SessionReplay { .. }));
            let echo: ServerMessage = read_message(&mut client).await.unwrap();
            assert!(matches!(echo, ServerMessage::PtyOutput { data, .. } if data == b"last"));
            queue.shutdown();
        };
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::join!(drain, verify);
        })
        .await
        .unwrap();
        let mut unaffected = other.0.lock();
        assert!(
            matches!(unaffected.pop_message(), Some(ServerMessage::PtyOutput { data, .. }) if data == b"last")
        );
        assert!(unaffected.frames.is_empty());
    }

    fn bare_connection() -> (SharedWriter, OutputSink) {
        let queue = bare_output_sink();
        (Arc::new(ClientSink::new(queue.clone())), queue)
    }

    fn queued(queue: &OutputSink) -> usize {
        queue.0.lock().frames.len()
    }

    /// A table that outlives a connection names it by its key, so a key must
    /// not come round again the way the address of a freed `Arc` does.
    #[test]
    fn a_dropped_connections_key_is_not_given_to_the_next() {
        let (first, _first_queue) = bare_connection();
        let key = first.key();
        drop(first);
        let (second, _second_queue) = bare_connection();
        assert_ne!(second.key(), key);
    }

    /// A sink takes output from the moment it is installed, but its connection
    /// is attached, and so may address the session, only once the attach that
    /// installed it has completed and been admitted.
    #[test]
    fn a_connection_is_attached_only_once_its_attach_is_admitted() {
        let id = SessionId::new();
        let (writer, _queue) = bare_connection();
        let mut sinks = AttachedSinks::default();

        sinks.begin_attach(&writer, false);
        assert!(sinks.contains(&writer) && !sinks.is_attached(&writer), "still buffering");
        sinks.finish_attach(&writer, 0, id);
        assert!(!sinks.is_attached(&writer), "a flushed replay is not yet an attachment");
        assert!(sinks.admit(&writer));
        assert!(sinks.is_attached(&writer));

        let (creator, _creator_queue) = bare_connection();
        let mut created = AttachedSinks::default();
        created.set_sole(Arc::clone(&creator));
        assert!(!created.is_attached(&creator), "a created session's sink is admitted by create");
        assert!(created.admit(&creator) && created.is_attached(&creator));
    }

    /// Re-attaching replaces the sink and reopens its buffering window. The
    /// connection was attached before and stays attached throughout, so input
    /// it queued before re-attaching is not refused in the middle.
    #[test]
    fn a_reattach_keeps_its_connection_attached_while_the_sink_is_replaced() {
        let (writer, _queue) = bare_connection();
        let mut sinks = AttachedSinks::default();
        sinks.begin_attach(&writer, true);
        sinks.admit(&writer);

        for additive in [true, false] {
            sinks.begin_attach(&writer, additive);
            assert!(sinks.is_attached(&writer), "additive={additive}");
        }
    }

    /// An exclusive attach by another connection replaces the set, and that
    /// is what ends the displaced connection's attachment: nothing it still
    /// remembers can name the session, and a late `admit` finds no sink.
    #[test]
    fn an_exclusive_attach_ends_the_displaced_connections_attachment() {
        let (displaced, _displaced_queue) = bare_connection();
        let (controller, _controller_queue) = bare_connection();
        let mut sinks = AttachedSinks::default();
        sinks.begin_attach(&displaced, false);
        sinks.admit(&displaced);

        sinks.begin_attach(&controller, false);

        assert!(!sinks.is_attached(&displaced));
        assert!(!sinks.admit(&displaced), "a replaced sink cannot be admitted afterwards");
        assert!(!sinks.is_attached(&displaced));
        assert!(!sinks.is_attached(&controller), "the new controller's attach has not completed");
    }

    /// A shared join leaves the other participants attached, and a detach
    /// ends only the leaving connection's attachment.
    #[test]
    fn a_shared_join_and_a_detach_touch_only_their_own_connection() {
        let (host, _host_queue) = bare_connection();
        let (guest, _guest_queue) = bare_connection();
        let mut sinks = AttachedSinks::default();
        sinks.begin_attach(&host, true);
        sinks.admit(&host);

        sinks.begin_attach(&guest, true);
        assert!(sinks.is_attached(&host) && !sinks.is_attached(&guest));
        sinks.admit(&guest);
        assert!(sinks.is_attached(&guest));

        assert!(sinks.detach(&guest));
        assert!(sinks.is_attached(&host) && !sinks.is_attached(&guest));
    }

    /// Revoking ends the attachment and keeps the sink, so a session that is
    /// closing or has exited still delivers what it owes, `SessionExited`
    /// above all, to connections that may no longer address it.
    #[test]
    fn revoking_ends_the_attachment_and_keeps_the_sink_delivering() {
        let id = SessionId::new();
        let (closer, closer_queue) = bare_connection();
        let (viewer, viewer_queue) = bare_connection();
        let mut sinks = AttachedSinks::default();
        for writer in [&closer, &viewer] {
            sinks.begin_attach(writer, true);
            sinks.finish_attach(writer, 0, id);
            sinks.admit(writer);
        }

        sinks.revoke(&closer);
        assert!(!sinks.is_attached(&closer) && sinks.contains(&closer));
        assert!(sinks.is_attached(&viewer), "revoking one connection leaves the others");

        sinks.revoke_all();
        assert!(!sinks.is_attached(&viewer) && sinks.contains(&viewer));

        let exited = ServerMessage::SessionExited { session_id: id, exit_code: None, signal: None };
        sinks.fan_out(None, &exited);
        assert_eq!((queued(&closer_queue), queued(&viewer_queue)), (1, 1));
    }
}
