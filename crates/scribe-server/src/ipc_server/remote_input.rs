//! Only the head of each remote session's FIFO runs. The connection owns all
//! uncommitted writes, so dropping the read loop cancels them synchronously.

use super::{
    ClientDispatchContext, ClientMessage, ConnState, HashMap, LegacyInputData, LegacyInputHandles,
    SessionId, VecDeque, WindowId, attached_contains, connection_may_type, guard, owned_session_id,
    prepare_focus_event, prepare_key_input, prepare_paste_input, pty_input,
    session_message_is_authorized, session_owned_by_window, share_connection_may_type,
};
use futures_util::{StreamExt as _, future::BoxFuture, stream::FuturesUnordered};
use std::collections::hash_map::Entry;
use std::io;
use std::task::{Context, Poll, ready};
use tracing::warn;

// Match the desktop outbound queue; count active heads as well as waiting frames.
const MAX_FRAMES: usize = 1024;
const MAX_PASTE_BYTES: usize = 8 * 1024 * 1024;

type Write<'a> = BoxFuture<'a, (SessionId, usize, io::Result<()>)>;

#[derive(Default)]
pub(super) struct Pending<'a> {
    active: FuturesUnordered<Write<'a>>,
    waiting: HashMap<SessionId, VecDeque<Write<'a>>>,
    frames: usize,
    paste_bytes: usize,
}

/// Whether a remote connection queues `msg` here instead of dispatching it.
pub(super) fn is_input(msg: &ClientMessage) -> bool {
    guard(msg).is_ordered_input()
}

impl<'a> Pending<'a> {
    pub(super) async fn admit(
        &mut self,
        msg: ClientMessage,
        conn: ConnState<'a>,
        context: &ClientDispatchContext<'_>,
    ) -> Result<(), ()> {
        let window = context.window_id;
        if !connection_may_type(&conn.server.window_shares, window, conn.writer, &msg).await
            || !session_message_is_authorized(&msg, context).await
        {
            return Ok(());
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
                self.focus(*lost, false, conn, context).await?;
                self.focus(*gained, true, conn, context).await?;
                return Ok(());
            }
            _ => return Ok(()),
        };
        if let Some(handles) = handles {
            self.push(Job { id, window, conn, handles, msg }, paste_bytes)?;
        }
        Ok(())
    }

    async fn focus(
        &mut self,
        target: Option<SessionId>,
        focused: bool,
        conn: ConnState<'a>,
        context: &ClientDispatchContext<'_>,
    ) -> Result<(), ()> {
        let Some(id) = owned_session_id(context, target).await else { return Ok(()) };
        let Some(handles) =
            prepare_focus_event(id, focused, &conn.server.live_sessions, conn.attached_ids).await
        else {
            return Ok(());
        };
        let msg = ClientMessage::FocusChanged {
            gained: focused.then_some(id),
            lost: (!focused).then_some(id),
        };
        self.push(Job { id, window: context.window_id, conn, handles, msg }, 0)
    }

    fn push(&mut self, job: Job<'a>, paste_bytes: usize) -> Result<(), ()> {
        if self.frames >= MAX_FRAMES || self.paste_bytes + paste_bytes > MAX_PASTE_BYTES {
            return Err(());
        }
        self.frames += 1;
        self.paste_bytes += paste_bytes;
        let id = job.id;
        let write: Write<'a> = Box::pin(async move { (id, paste_bytes, job.write().await) });
        match self.waiting.entry(id) {
            Entry::Occupied(mut lane) => lane.get_mut().push_back(write),
            Entry::Vacant(lane) => {
                lane.insert(VecDeque::new());
                self.active.push(write);
            }
        }
        Ok(())
    }

    // Never complete on ordinary progress: cancelling a partially read IPC frame
    // to service a PTY completion would lose the next message boundary.
    pub(super) async fn drive(&mut self) {
        while let Some((id, paste_bytes, result)) = self.active.next().await {
            if let Err(error) = result {
                warn!(%id, %error, "remote PTY input uncertain; disconnecting");
                return;
            }
            self.frames -= 1;
            self.paste_bytes -= paste_bytes;
            if let Some(next) = self.waiting.get_mut(&id).and_then(VecDeque::pop_front) {
                self.active.push(next);
            } else {
                self.waiting.remove(&id);
            }
        }
        std::future::pending::<()>().await;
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
