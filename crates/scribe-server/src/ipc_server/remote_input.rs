//! Only the head of each remote session's FIFO runs. The connection owns all
//! uncommitted writes, so dropping the read loop cancels them synchronously.

use super::{
    Arc, ClientDispatchContext, ClientMessage, ConnState, FOCUS_GAINED, FOCUS_LOST, HashMap,
    LegacyInputData, LegacyInputHandles, MAX_KEY_INPUT_BYTES, SessionId, VecDeque, WindowId,
    attached_contains, connection_may_type, focus_reporting, legacy_input_bytes, owned_session_id,
    prepare_focus_event, prepare_key_input, prepare_paste_input, session_message_is_authorized,
    session_owned_by_window, share_connection_may_type,
};
use futures_util::{StreamExt as _, future::BoxFuture, stream::FuturesUnordered};
use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::io;
use std::task::{Poll, ready};
use tokio::io::AsyncWriteExt as _;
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

pub(super) fn is_input(msg: &ClientMessage) -> bool {
    matches!(
        msg,
        ClientMessage::KeyInput { .. }
            | ClientMessage::PasteInput { .. }
            | ClientMessage::FocusChanged { .. }
    )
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
        let write: Write<'a> = Box::pin(async move {
            let mut exit = job.handles.exit.subscribe();
            let result = tokio::select! {
                biased;
                () = exit.cancelled() => Ok(()),
                result = job.write() => result,
            };
            (id, paste_bytes, result)
        });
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
    async fn bytes(&self) -> Cow<'_, [u8]> {
        let data = match &self.msg {
            ClientMessage::KeyInput { data, .. } => LegacyInputData::Key(data),
            ClientMessage::PasteInput { text, .. } => LegacyInputData::Paste(text),
            ClientMessage::FocusChanged { gained, .. } if focus_reporting(&self.handles).await => {
                return Cow::Borrowed(if gained.is_some() { FOCUS_GAINED } else { FOCUS_LOST });
            }
            _ => return Cow::Borrowed(&[]),
        };
        legacy_input_bytes(&self.handles, data).await
    }

    async fn write(&self) -> io::Result<()> {
        let handles = &self.handles;
        let handoff = Arc::clone(&handles.handoff).lock_owned().await;
        let mut writer = Arc::clone(&handles.writer).lock_owned().await;
        let bytes = self.bytes().await;
        let Some(first) = bytes.chunks(MAX_KEY_INPUT_BYTES).next() else { return Ok(()) };
        if !attached_contains(self.conn.attached_ids, self.id).await
            || !session_owned_by_window(&self.conn.server.workspace_manager, self.id, self.window)
                .await
        {
            return Ok(());
        }
        let Some(written) = self.first_write(&mut *writer, first).await? else { return Ok(()) };
        if written == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        if written == bytes.len() {
            return Ok(());
        }

        // Only a committed suffix may outlive the connection. Keep the handoff
        // barrier to the closing marker, yielding the writer between chunks for
        // terminal replies. Session teardown cancels even a wedged suffix.
        let bytes = bytes.into_owned();
        let pty = Arc::clone(&handles.writer);
        let mut exit = handles.exit.subscribe();
        tokio::spawn(async move {
            let _handoff = handoff;
            tokio::select! {
                biased;
                () = exit.cancelled() => Ok(()),
                result = async {
                    let mut chunks = bytes.chunks(MAX_KEY_INPUT_BYTES);
                    if let Some(chunk) = chunks.next() {
                        writer.write_all(chunk.get(written..).unwrap_or_default()).await?;
                    }
                    drop(writer);
                    for chunk in chunks {
                        pty.lock().await.write_all(chunk).await?;
                    }
                    Ok(())
                } => result,
            }
        })
        .await?
    }

    // Recheck even after EAGAIN. Hold the share guard only for the nonblocking
    // poll, never while waiting for the PTY to become writable.
    async fn first_write(
        &self,
        writer: &mut (impl tokio::io::AsyncWrite + Unpin),
        first: &[u8],
    ) -> io::Result<Option<usize>> {
        let shares = &self.conn.server.window_shares;
        let mut access = std::pin::pin!(shares.read());
        std::future::poll_fn(|cx| {
            let guard = ready!(access.as_mut().poll(cx));
            access.set(shares.read());
            if !guard
                .get(&self.window)
                .is_some_and(|share| share_connection_may_type(share, self.conn.writer, &self.msg))
                || !crate::session_control::permits_legacy_at(
                    &self.handles.authority,
                    self.handles.generation,
                )
            {
                return Poll::Ready(Ok(None));
            }
            std::pin::Pin::new(&mut *writer).poll_write(cx, first).map_ok(Some)
        })
        .await
    }
}
