//! One connection's desktop input, queued per session.
//!
//! The read loop only admits a key, a paste or a focus report here and reads
//! on, so a PTY whose program stopped reading its input holds back that
//! session's lane and nothing else on the connection: input to other
//! sessions, `Resize`, `CloseSession` and every other frame keep flowing.
//!
//! Each session has a FIFO and only its head runs, which keeps a session's
//! input in the order it was sent. The loop gives the lanes a pass before it
//! dispatches the next frame, so input the PTY takes at once is still written
//! ahead of the frame behind it; only input that has to wait is overtaken.
//! Every job races its session's exit gate, so closing a session discards
//! what was queued for it.
//!
//! A local window's interrupt key clears its session's lane of the typing
//! that has not started (see [`Sender::Local`]). It still waits behind the
//! write that has: nothing here reorders bytes within a write, so a Ctrl+C
//! at a paste the program is not reading follows that paste.
//!
//! The connection owns all unstarted writes, so dropping the lanes cancels
//! them synchronously. A started write finishes on its own (see
//! [`pty_input::write`]). What happens when a lane fills, a write fails or
//! the connection ends depends on the [`Sender`].
//!
//! # The rule for the task that owns the lanes
//!
//! A lane job runs only when the connection's task polls [`Pending::drive`],
//! and it waits on locks other code needs: the session's input barrier, PTY
//! writer and `Term`, the window's attached set, the workspace manager and
//! the share registry. A tokio lock is handed to the first waiter in line
//! whether or not anyone polls it. So if the task waits on anything else
//! while a job is in line for a lock, the job is handed the lock and sits on
//! it, and whatever queued behind it never runs. When that is the task's own
//! frame handler, the connection never ends and the session's locks are held
//! for good.
//!
//! The task therefore never awaits anything that can take one of those locks
//! without polling the lanes in the same `select!`: the frame read, the
//! admission check ([`admit`], which is why it borrows no lane), a frame's
//! handler, and the handler it still has to finish after the connection has
//! ended. Sending the window a frame only queues it and takes none of them.
//! Jobs that wait behind a lane's head are never polled, so they hold
//! nothing.

use super::{
    ClientDispatchContext, ClientMessage, ConnState, HashMap, LegacyInputData, LegacyInputHandles,
    SessionId, VecDeque, WindowId, attached_contains, connection_may_type, guard, owned_session_id,
    prepare_focus_event, prepare_key_input, prepare_paste_input, pty_input,
    session_message_is_authorized, session_owned_by_window, share_connection_may_type,
};
use futures_util::{StreamExt as _, future::BoxFuture, stream::FuturesUnordered};
use std::io;
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tracing::{debug, warn};

// Match the desktop outbound queue; count active heads as well as waiting frames.
const MAX_FRAMES: usize = 1024;
const MAX_PASTE_BYTES: usize = 8 * 1024 * 1024;

/// How long a local connection that has ended keeps writing the input it had
/// already admitted before the rest is discarded.
///
/// A client that types and exits, as scripts and the test harness do, still
/// has every byte the PTY will take delivered: that finishes at once. Only
/// input parked behind a program that is not reading waits this long, and
/// the window's teardown waits with it, where it used to wait for as long as
/// the program lived.
pub(super) const LOCAL_DRAIN_GRACE: Duration = Duration::from_secs(2);

/// Whose input a connection's lanes carry.
///
/// A remote peer's input is exact or the connection ends: the peer cannot
/// see what this machine did with a command, so the stream is closed rather
/// than continued with a hole in it. A local window must never be
/// disconnected for typing into a busy program, so it loses the input that
/// does not fit and keeps everything else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Sender {
    /// A desktop window on this machine.
    ///
    /// * **Full lane.** The limits apply to each session separately. Input
    ///   beyond them is discarded whole and the window is told once; other
    ///   sessions are unaffected. The lane then takes no input until it has
    ///   emptied, so what reaches the program is everything up to one gap and
    ///   never a command with a piece missing from its middle.
    /// * **Failed write.** Logged; the lane moves on to its next input.
    /// * **Disconnect.** Admitted input gets [`LOCAL_DRAIN_GRACE`] to reach
    ///   its PTY, then what is still queued is discarded.
    /// * **Interrupt.** A key that is exactly one of the line discipline's
    ///   default interrupt, quit, suspend or kill bytes discards the keys and
    ///   pastes waiting in its lane and takes their place, behind the write
    ///   that is already running. A user who presses Ctrl+C at a pane that is
    ///   not responding wants what they typed since thrown away, not run
    ///   later. It is admitted even by a lane that is refusing input, and
    ///   ends the refusal.
    Local,
    /// A desktop on another machine.
    ///
    /// * **Full connection.** The limits apply to the connection as a whole
    ///   and exceeding them closes it.
    /// * **Failed write.** Closes the connection.
    /// * **Disconnect.** Cancels every write that has not started.
    Remote,
}

type Write<'a> = BoxFuture<'a, (SessionId, usize, io::Result<()>)>;

/// One job waiting behind its lane's head. Never polled, so it holds nothing.
struct Queued<'a> {
    write: Write<'a>,
    paste_bytes: usize,
    /// A key or a paste, which an interrupt discards. A focus report is not
    /// something the user typed and stays.
    typed: bool,
}

/// One session's queue behind its running head.
#[derive(Default)]
struct Lane<'a> {
    waiting: VecDeque<Queued<'a>>,
    /// Admitted jobs not yet finished, the running head included.
    frames: usize,
    paste_bytes: usize,
    /// Set when a local lane overflowed, until it empties.
    refusing: bool,
}

pub(super) struct Pending<'a> {
    sender: Sender,
    active: FuturesUnordered<Write<'a>>,
    lanes: HashMap<SessionId, Lane<'a>>,
    frames: usize,
    paste_bytes: usize,
}

/// Why [`Pending::push`] did not queue a job.
enum Full {
    /// A remote connection is over its limits and has to close.
    Connection,
    /// A local session's lane is over its limits. `first` is set for the
    /// refusal that starts the gap.
    Lane { first: bool },
}

/// Whether a connection queues `msg` here instead of dispatching it.
pub(super) fn is_input(msg: &ClientMessage) -> bool {
    guard(msg).is_ordered_input()
}

/// Whether `msg` is a key press of one of the bytes a terminal's line
/// discipline acts on at once by default: interrupt (Ctrl+C), quit (Ctrl+\),
/// suspend (Ctrl+Z) or kill (Ctrl+U).
///
/// Only a frame that is exactly that byte counts. The same byte inside a
/// longer frame is part of something else: a paste sent as keys, or a mouse
/// report.
fn is_interrupt(msg: &ClientMessage) -> bool {
    matches!(
        msg,
        ClientMessage::KeyInput { data, .. } if matches!(data.as_slice(), [0x03 | 0x1c | 0x1a | 0x15])
    )
}

/// One checked input, ready to queue.
pub(super) struct Input<'a> {
    job: Job<'a>,
    paste_bytes: usize,
}

/// What one frame writes: nothing, one input, or a focus report for the
/// session that lost focus and one for the session that gained it.
pub(super) type Admitted<'a> = [Option<Input<'a>>; 2];

/// Check `msg` as dispatch would and return what it writes.
///
/// This waits on the window's locks and borrows no lane, so that the caller
/// can poll the lanes while it does: see the module documentation.
pub(super) async fn admit<'a>(
    msg: ClientMessage,
    conn: ConnState<'a>,
    context: &ClientDispatchContext<'_>,
) -> Admitted<'a> {
    let window = context.window_id;
    if !connection_may_type(&conn.server.window_shares, window, conn.writer, &msg).await
        || !session_message_is_authorized(&msg, context).await
    {
        return [None, None];
    }
    let sessions = &conn.server.live_sessions;
    let (id, handles, paste_bytes) = match &msg {
        ClientMessage::KeyInput { session_id, data, generation, dismisses_attention } => {
            let handles = prepare_key_input(
                *session_id,
                (data, *generation),
                *dismisses_attention,
                sessions,
                conn.attached_ids,
            )
            .await;
            (*session_id, handles, 0)
        }
        ClientMessage::PasteInput { session_id, text, generation } => {
            let handles = prepare_paste_input(*session_id, text, *generation, context).await;
            (*session_id, handles, text.len())
        }
        ClientMessage::FocusChanged { gained, lost } => {
            let lost = admit_focus(*lost, false, conn, context).await;
            return [lost, admit_focus(*gained, true, conn, context).await];
        }
        _ => return [None, None],
    };
    let input =
        handles.map(|handles| Input { job: Job { id, window, conn, handles, msg }, paste_bytes });
    [input, None]
}

async fn admit_focus<'a>(
    target: Option<SessionId>,
    focused: bool,
    conn: ConnState<'a>,
    context: &ClientDispatchContext<'_>,
) -> Option<Input<'a>> {
    let id = owned_session_id(context, target).await?;
    let handles =
        prepare_focus_event(id, focused, &conn.server.live_sessions, conn.attached_ids).await?;
    let msg = ClientMessage::FocusChanged {
        gained: focused.then_some(id),
        lost: (!focused).then_some(id),
    };
    Some(Input { job: Job { id, window: context.window_id, conn, handles, msg }, paste_bytes: 0 })
}

impl<'a> Pending<'a> {
    pub(super) fn new(sender: Sender) -> Self {
        Self {
            sender,
            active: FuturesUnordered::new(),
            lanes: HashMap::new(),
            frames: 0,
            paste_bytes: 0,
        }
    }

    /// Queue what [`admit`] let through.
    ///
    /// Returns whether a local session's lane has just started refusing
    /// input, which the caller tells the window once. Takes no lock and never
    /// waits.
    ///
    /// # Errors
    ///
    /// Fails only for a remote connection whose backlog is full: the caller
    /// closes it.
    pub(super) fn queue(&mut self, admitted: Admitted<'a>) -> Result<bool, ()> {
        let mut refusal_began = false;
        for Input { job, paste_bytes } in admitted.into_iter().flatten() {
            let id = job.id;
            match self.push(job, paste_bytes) {
                Ok(()) | Err(Full::Lane { first: false }) => {}
                Err(Full::Connection) => return Err(()),
                Err(Full::Lane { first: true }) => {
                    warn!(%id, "session is not reading its input; discarding what does not fit");
                    refusal_began = true;
                }
            }
        }
        Ok(refusal_began)
    }

    fn push(&mut self, job: Job<'a>, paste_bytes: usize) -> Result<(), Full> {
        let id = job.id;
        let typed = !matches!(job.msg, ClientMessage::FocusChanged { .. });
        if self.sender == Sender::Local && is_interrupt(&job.msg) {
            self.discard_unstarted_typing(id);
        }
        match self.sender {
            Sender::Remote => {
                if self.frames >= MAX_FRAMES || self.paste_bytes + paste_bytes > MAX_PASTE_BYTES {
                    return Err(Full::Connection);
                }
            }
            Sender::Local => {
                if let Some(lane) = self.lanes.get_mut(&id)
                    && (lane.refusing
                        || lane.frames >= MAX_FRAMES
                        || lane.paste_bytes + paste_bytes > MAX_PASTE_BYTES)
                {
                    let first = !std::mem::replace(&mut lane.refusing, true);
                    return Err(Full::Lane { first });
                }
            }
        }
        self.frames += 1;
        self.paste_bytes += paste_bytes;
        let write: Write<'a> = Box::pin(async move { (id, paste_bytes, job.write().await) });
        let running = self.lanes.contains_key(&id);
        let lane = self.lanes.entry(id).or_default();
        lane.frames += 1;
        lane.paste_bytes += paste_bytes;
        if running {
            lane.waiting.push_back(Queued { write, paste_bytes, typed });
        } else {
            self.active.push(write);
        }
        Ok(())
    }

    /// Throw away the keys and pastes waiting in `id`'s lane, for an
    /// interrupt that is about to join it. The running head is not touched,
    /// focus reports keep their order, and a lane that was refusing input
    /// takes it again.
    fn discard_unstarted_typing(&mut self, id: SessionId) {
        let Some(lane) = self.lanes.get_mut(&id) else { return };
        let (mut frames, mut paste_bytes) = (0usize, 0usize);
        lane.waiting.retain(|queued| {
            if queued.typed {
                frames += 1;
                paste_bytes += queued.paste_bytes;
            }
            !queued.typed
        });
        lane.frames -= frames;
        lane.paste_bytes -= paste_bytes;
        lane.refusing = false;
        self.frames -= frames;
        self.paste_bytes -= paste_bytes;
        if frames > 0 {
            debug!(%id, frames, "interrupt key discarded the input queued behind a blocked write");
        }
    }

    /// Account for a finished head and start the next job in its lane.
    fn finished(&mut self, id: SessionId, paste_bytes: usize) {
        self.frames -= 1;
        self.paste_bytes -= paste_bytes;
        let Some(lane) = self.lanes.get_mut(&id) else { return };
        lane.frames -= 1;
        lane.paste_bytes -= paste_bytes;
        if let Some(next) = lane.waiting.pop_front() {
            self.active.push(next.write);
        } else {
            self.lanes.remove(&id);
        }
    }

    /// Run lane heads until nothing is queued.
    ///
    /// # Errors
    ///
    /// Fails when a remote sender's write did: the connection has to close.
    async fn drain(&mut self) -> Result<(), ()> {
        while let Some((id, paste_bytes, result)) = self.active.next().await {
            self.finished(id, paste_bytes);
            let Err(error) = result else { continue };
            match self.sender {
                Sender::Local => warn!(%id, %error, "failed to write user input to PTY"),
                Sender::Remote => {
                    warn!(%id, %error, "remote PTY input uncertain; disconnecting");
                    return Err(());
                }
            }
        }
        Ok(())
    }

    /// Run the lanes for as long as the connection reads. Completes only when
    /// a remote sender's write failed.
    // Never complete on ordinary progress: cancelling a partially read IPC frame
    // to service a PTY completion would lose the next message boundary.
    pub(super) async fn drive(&mut self) {
        if self.drain().await.is_ok() {
            std::future::pending::<()>().await;
        }
    }

    /// Cancel every write that has not started. A started one finishes on
    /// its own.
    pub(super) fn cancel(&mut self) {
        *self = Self::new(self.sender);
    }

    /// End the connection's input as its [`Sender`] rules: a remote peer's
    /// unstarted writes are cancelled at once, a local window's get
    /// [`LOCAL_DRAIN_GRACE`] first.
    pub(super) async fn close(&mut self) {
        if self.sender == Sender::Local
            && tokio::time::timeout(LOCAL_DRAIN_GRACE, self.drain()).await.is_err()
        {
            warn!(
                frames = self.frames,
                "a session did not take its input before the window closed; discarding the rest"
            );
        }
        self.cancel();
    }
}

struct Job<'a> {
    id: SessionId,
    window: WindowId,
    conn: ConnState<'a>,
    handles: LegacyInputHandles,
    msg: ClientMessage,
}

impl Job<'_> {
    fn data(&self) -> LegacyInputData<'_> {
        match &self.msg {
            ClientMessage::PasteInput { text, .. } => LegacyInputData::Paste(text),
            ClientMessage::FocusChanged { gained, .. } => LegacyInputData::Focus(gained.is_some()),
            ClientMessage::KeyInput { data, .. } => LegacyInputData::Key(data),
            _ => LegacyInputData::Key(&[]),
        }
    }

    /// Run this job's input transaction. The connection may have lost the
    /// session or the window while the job waited, so both are asked again:
    /// attachment and ownership once the transaction holds the writer, and
    /// control of the window on every attempt to start the write.
    async fn write(&self) -> io::Result<()> {
        let entitled = async {
            attached_contains(self.conn.attached_ids, self.id).await
                && session_owned_by_window(
                    &self.conn.server.workspace_manager,
                    self.id,
                    self.window,
                )
                .await
        };
        // The share guard is the permit: the transaction holds it across the
        // nonblocking write, so a takeover cannot land between the check and
        // the bytes, and never while waiting for the PTY to become writable.
        let shares = &self.conn.server.window_shares;
        let mut access = std::pin::pin!(shares.read());
        let permit = |cx: &mut Context<'_>| {
            let guard = ready!(access.as_mut().poll(cx));
            access.set(shares.read());
            let may_type = guard
                .get(&self.window)
                .is_some_and(|share| share_connection_may_type(share, self.conn.writer, &self.msg));
            Poll::Ready(may_type.then_some(guard))
        };
        pty_input::write(&self.handles, self.data(), entitled, permit).await
    }
}
