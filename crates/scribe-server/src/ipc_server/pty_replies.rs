//! What a session's reader owes its program, queued so the reader is never
//! parked on the PTY to deliver it.
//!
//! Answers to terminal queries (device attributes, colours, window size,
//! Kitty graphics results, OSC 52 reads, the focus state) are written back to
//! the PTY by the task that reads it. Awaited inline, one such write waits
//! for as long as the program does not read its input, and a reader that is
//! waiting is not draining output: the program then blocks on its own output
//! and never gets back to reading. Neither side can move.
//!
//! [`PtyReplies`] is one FIFO per session, owned by the reader. Queueing is
//! synchronous, at most one reply is being written at a time, and the write
//! in progress is a future held here, so the reader can drive it from its
//! read loop and go on reading while the PTY refuses it. Replies leave in the
//! order they were queued, which keeps an image reply ahead of the answer to
//! a device-attributes query that followed it.
//!
//! The queue is bounded. A program that keeps asking without reading the
//! answers loses the newest ones, with one log line per backlog.
//!
//! A reader parked for a handoff writes nothing (see `settle_then_park`), and
//! [`PtyReplies::hold`] is how it stands down: a write that has not put a
//! byte on the PTY goes back to the head of the queue, so the parked reader
//! holds neither the PTY writer nor a place in line for it and keystrokes
//! still reach the program during the pause.

use super::{
    Arc, AtomicBool, ClientSink, ClientWriter, ClipboardReplyFormatter, Cow, Mutex, Ordering,
    SessionId, SharedWriter, VecDeque, WriteHalf, clipboard_reply_allowed, lock_sinks,
};
use crate::session_control::SharedAuthority;
use std::future::Future;
use std::pin::Pin;
use std::sync::Weak;
use tokio::io::{AsyncWrite as _, AsyncWriteExt as _};
use tracing::{debug, warn};

type PtyWriter = Arc<Mutex<WriteHalf<scribe_pty::async_fd::AsyncPtyFd>>>;

/// A reply write in progress. `Sync` as well as `Send`, because the reader's
/// state is borrowed across awaits on its own task.
type Writing = Pin<Box<dyn Future<Output = ()> + Send + Sync>>;

/// Replies waiting behind the one being written. A terminal answers a query
/// in a few dozen bytes, so this is far more than a program that reads its
/// answers can have outstanding.
const MAX_QUEUED_REPLIES: usize = 256;

/// Bytes waiting behind the reply being written. An OSC 52 read carries the
/// clipboard, so one reply can be large; a single reply is always taken.
const MAX_QUEUED_REPLY_BYTES: usize = 1024 * 1024;

/// One reply for the program.
pub(super) enum PtyReply {
    /// Bytes fixed when the reply was queued.
    Bytes(Vec<u8>),
    /// An OSC 52 read, whose content is decided when it is written.
    Clipboard(ClipboardReply),
}

impl PtyReply {
    fn queued_len(&self) -> usize {
        match self {
            Self::Bytes(bytes) => bytes.len(),
            Self::Clipboard(reply) => reply.text.len(),
        }
    }
}

/// The host clipboard's text on its way to the program that asked for it.
///
/// The session's input authority is sampled when the reply is queued. If its
/// generation has moved by the time the reply is written, a phone took or
/// gave back control in between and the program is answered with an empty
/// clipboard instead. The same goes for a remote desktop's answer once that
/// desktop is off the session ([`Self::while_attached`]).
pub(super) struct ClipboardReply {
    authority: Option<SharedAuthority>,
    generation: Option<u64>,
    formatter: ClipboardReplyFormatter,
    text: String,
    /// The remote connection the text came from, and the session's sinks.
    remote: Option<(ClientWriter, Weak<ClientSink>)>,
}

impl ClipboardReply {
    pub(super) fn new(
        authority: Option<SharedAuthority>,
        formatter: ClipboardReplyFormatter,
        text: String,
    ) -> Self {
        let generation = authority.as_ref().map(generation_of);
        Self { authority, generation, formatter, text, remote: None }
    }

    /// The text came from `from`. If that is a remote desktop, it is written
    /// only while that connection is attached to the session.
    ///
    /// A share that ends (sharing switched off, the owner leaving, the device
    /// ejected) takes a remote desktop off the session without any change of
    /// the input authority, and its clipboard must not arrive afterwards. It
    /// is the rule its queued keys follow. A local window's answer is kept,
    /// as its queued keys are.
    pub(super) fn while_attached(mut self, sinks: &ClientWriter, from: &SharedWriter) -> Self {
        if from.remote_device().is_some() {
            self.remote = Some((Arc::clone(sinks), Arc::downgrade(from)));
        }
        self
    }

    /// Whether the program may be told the text, as things stand now.
    fn allowed(&self) -> bool {
        let gone = self.remote.as_ref().is_some_and(|(sinks, from)| {
            !from.upgrade().is_some_and(|from| lock_sinks(sinks).is_attached(&from))
        });
        !gone && clipboard_reply_allowed(self.authority.as_ref(), self.generation)
    }

    /// The answer the program is sent: the text, or an empty clipboard.
    fn format(&self, allowed: bool) -> Vec<u8> {
        (self.formatter)(if allowed { &self.text } else { "" }).into_bytes()
    }
}

fn generation_of(authority: &SharedAuthority) -> u64 {
    authority.lock().unwrap_or_else(std::sync::PoisonError::into_inner).generation()
}

/// The reply being written.
struct InFlight {
    /// Shared with the write, so that it can go back in the queue.
    reply: Arc<PtyReply>,
    /// Raised by the write once a byte may be on the PTY. From then on only
    /// finishing it keeps the answer whole.
    begun: Arc<AtomicBool>,
    writing: Writing,
}

/// One session's replies: the one being written and those behind it.
pub(super) struct PtyReplies {
    session_id: SessionId,
    pty: PtyWriter,
    queued: VecDeque<Arc<PtyReply>>,
    queued_bytes: usize,
    writing: Option<InFlight>,
    /// A reply was dropped from this backlog, so the drop is already logged.
    dropping: bool,
    /// The reader stopped waiting on this backlog and is reading again.
    left_behind: bool,
}

impl PtyReplies {
    pub(super) fn new(session_id: SessionId, pty: PtyWriter) -> Self {
        Self {
            session_id,
            pty,
            queued: VecDeque::new(),
            queued_bytes: 0,
            writing: None,
            dropping: false,
            left_behind: false,
        }
    }

    /// Queue `reply` behind the ones already waiting. Never waits: a full
    /// queue drops `reply`.
    pub(super) fn push(&mut self, reply: PtyReply) {
        let len = reply.queued_len();
        let over_bytes =
            !self.queued.is_empty() && self.queued_bytes + len > MAX_QUEUED_REPLY_BYTES;
        if self.queued.len() >= MAX_QUEUED_REPLIES || over_bytes {
            if !std::mem::replace(&mut self.dropping, true) {
                warn!(
                    session_id = %self.session_id,
                    queued = self.queued.len(),
                    "the program is not reading its terminal replies; dropping new ones"
                );
            }
            return;
        }
        self.queued_bytes += len;
        self.queued.push_back(Arc::new(reply));
    }

    /// Whether nothing is being written and nothing waits.
    pub(super) fn is_idle(&self) -> bool {
        self.writing.is_none() && self.queued.is_empty()
    }

    /// Whether the reader should wait for the queue to empty before it reads
    /// on: there is something to write, and it has not already waited on this
    /// backlog and given up.
    pub(super) fn awaited(&self) -> bool {
        !self.left_behind && !self.is_idle()
    }

    /// The reader waited long enough. It reads on and drives the backlog from
    /// its loop, and does not wait on it again until it has cleared.
    pub(super) fn leave_behind(&mut self) {
        if !std::mem::replace(&mut self.left_behind, true) {
            warn!(
                session_id = %self.session_id,
                "the program is not reading its terminal replies; reading its output without waiting for them"
            );
        }
    }

    /// Write the oldest reply. Pends while there is none.
    ///
    /// Cancel-safe: a write that has started is kept here and resumes on the
    /// next call, so a reply is never cut by the reader turning to something
    /// else, and never written twice.
    pub(super) async fn written(&mut self) {
        if self.writing.is_none() {
            let Some(reply) = self.queued.pop_front() else {
                return std::future::pending().await;
            };
            self.queued_bytes -= reply.queued_len();
            let begun = Arc::new(AtomicBool::new(false));
            let writing = Box::pin(write_reply(
                Arc::clone(&self.pty),
                self.session_id,
                Arc::clone(&reply),
                Arc::clone(&begun),
            ));
            self.writing = Some(InFlight { reply, begun, writing });
        }
        if let Some(in_flight) = self.writing.as_mut() {
            in_flight.writing.as_mut().await;
        }
        self.writing = None;
        if self.queued.is_empty() {
            self.dropping = false;
            self.left_behind = false;
        }
    }

    /// Stand down until [`Self::written`] is called again, for a reader that
    /// is about to park and must leave the PTY alone.
    ///
    /// A write that has not begun is taken back: its reply returns to the
    /// head of the queue, and with it goes the PTY writer or this queue's
    /// place in line for it. A write that has begun is kept as it is, holding
    /// the writer, because the rest of that answer must follow its start with
    /// nothing in between.
    pub(super) fn hold(&mut self) {
        let Some(in_flight) = self.writing.take() else { return };
        if in_flight.begun.load(Ordering::Acquire) {
            self.writing = Some(in_flight);
            return;
        }
        let InFlight { reply, writing, .. } = in_flight;
        drop(writing);
        self.queued_bytes += reply.queued_len();
        self.queued.push_front(reply);
    }
}

/// Write one reply, raising `begun` once a byte may have reached the PTY.
///
/// Until then the write holds at most the PTY writer and has changed nothing,
/// so [`PtyReplies::hold`] can drop it and queue the reply again. An OSC 52
/// answer's content is decided here, with the writer held, on every attempt to
/// start the write: a PTY that takes nothing can keep an answer waiting through
/// the end of the control or the share it was given under. It is formatted
/// again only when that decision changes. The reader polls this once per chunk
/// of output, and an answer can be as large as the clipboard.
async fn write_reply(
    pty: PtyWriter,
    session_id: SessionId,
    reply: Arc<PtyReply>,
    begun: Arc<AtomicBool>,
) {
    let mut writer = pty.lock().await;
    let mut bytes = match reply.as_ref() {
        PtyReply::Bytes(bytes) => Cow::Borrowed(bytes.as_slice()),
        PtyReply::Clipboard(_) => Cow::Borrowed(&[][..]),
    };
    let mut formatted_as = None;
    // One `write` first: dropped before it completes it has written nothing.
    let started = std::future::poll_fn(|cx| {
        if let PtyReply::Clipboard(reply) = reply.as_ref() {
            let allowed = reply.allowed();
            if formatted_as != Some(allowed) {
                bytes = Cow::Owned(reply.format(allowed));
                formatted_as = Some(allowed);
            }
        }
        Pin::new(&mut *writer).poll_write(cx, &bytes)
    });
    let written = match started.await {
        Ok(0) if !bytes.is_empty() => Err(std::io::ErrorKind::WriteZero.into()),
        Ok(written) => {
            begun.store(true, Ordering::Release);
            writer.write_all(bytes.get(written..).unwrap_or_default()).await
        }
        Err(error) => Err(error),
    };
    if let Err(error) = written {
        debug!(%session_id, %error, "failed to write terminal response to PTY");
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, ClipboardReply, MAX_QUEUED_REPLIES, Mutex, PtyReplies, PtyReply, PtyWriter};
    use scribe_common::ids::SessionId;
    use std::io::Read as _;

    /// A reply queue over a socket pair, and the program's end of it.
    fn queue() -> (PtyReplies, PtyWriter, std::os::unix::net::UnixStream) {
        let (host, program) = std::os::unix::net::UnixStream::pair().unwrap();
        host.set_nonblocking(true).unwrap();
        program.set_nonblocking(true).unwrap();
        let fd = scribe_pty::async_fd::AsyncPtyFd::new(host.into()).unwrap();
        let (_, writer) = tokio::io::split(fd);
        let writer = Arc::new(Mutex::new(writer));
        (PtyReplies::new(SessionId::new(), Arc::clone(&writer)), writer, program)
    }

    fn bytes(text: &str) -> PtyReply {
        PtyReply::Bytes(text.as_bytes().to_vec())
    }

    async fn drain(replies: &mut PtyReplies) {
        while !replies.is_idle() {
            replies.written().await;
        }
    }

    fn received(program: &mut std::os::unix::net::UnixStream) -> String {
        let mut text = Vec::new();
        let mut chunk = [0u8; 4096];
        while let Ok(read) = program.read(&mut chunk) {
            text.extend_from_slice(chunk.get(..read).unwrap());
        }
        String::from_utf8(text).unwrap()
    }

    #[tokio::test]
    async fn replies_wait_for_the_writer_and_leave_in_the_order_they_were_queued() {
        let (mut replies, writer, mut program) = queue();
        let held = writer.lock().await;
        for text in ["image;", "attributes;", "colour;"] {
            replies.push(bytes(text));
        }
        // The reader turns away from a write the PTY will not take. The write
        // stays in the queue and is neither lost nor repeated.
        for _ in 0..3 {
            assert!(futures_util::poll!(std::pin::pin!(replies.written())).is_pending());
        }
        assert_eq!(received(&mut program), "");
        drop(held);
        drain(&mut replies).await;
        assert_eq!(received(&mut program), "image;attributes;colour;");
    }

    #[tokio::test]
    async fn a_held_reply_that_has_not_begun_gives_up_its_place_in_line_for_the_writer() {
        let (mut replies, writer, mut program) = queue();
        let held = writer.lock().await;
        replies.push(bytes("first;"));
        replies.push(bytes("second;"));
        assert!(futures_util::poll!(std::pin::pin!(replies.written())).is_pending());

        // Parked: the queue must not be next in line when the writer frees
        // up, or nothing else could write until the reader resumed.
        replies.hold();
        drop(held);
        assert!(writer.try_lock().is_ok(), "a held reply kept the PTY writer");
        assert_eq!(received(&mut program), "");

        // Resumed: nothing was lost, repeated or reordered.
        drain(&mut replies).await;
        assert_eq!(received(&mut program), "first;second;");
    }

    /// An OSC 52 answer is no different: until a byte is out it holds nothing
    /// a parked reader may keep, and what it says is decided when it is
    /// finally written, not when it first tried.
    #[tokio::test]
    async fn a_held_clipboard_reply_gives_up_the_writer_and_is_decided_again_on_the_retry() {
        let (mut replies, writer, mut program) = queue();
        let authority = crate::session_control::SharedAuthority::default();
        let formatter: super::ClipboardReplyFormatter = Arc::new(|body| format!("<{body}>"));
        let held = writer.lock().await;
        replies.push(PtyReply::Clipboard(ClipboardReply::new(
            Some(Arc::clone(&authority)),
            formatter,
            "private clipboard".to_owned(),
        )));
        assert!(futures_util::poll!(std::pin::pin!(replies.written())).is_pending());

        replies.hold();
        drop(held);
        assert!(writer.try_lock().is_ok(), "a held clipboard reply kept the PTY writer");
        assert_eq!(received(&mut program), "");

        // A phone takes the session and gives it back before the retry.
        let phone = crate::session_control::ConnectionId(7);
        authority.lock().unwrap().claim(phone, "phone".into(), std::time::Instant::now()).unwrap();
        authority.lock().unwrap().revoke();
        drain(&mut replies).await;
        assert_eq!(received(&mut program), "<>");
    }

    /// The answer reached the PTY, which takes nothing, and a control change
    /// lands while it waits there. It is decided again when the PTY has room.
    #[tokio::test]
    async fn a_clipboard_reply_waiting_for_room_on_the_pty_is_decided_again() {
        use futures_util::FutureExt as _;
        use tokio::io::AsyncWriteExt as _;
        let (mut replies, writer, mut program) = queue();
        let mut filler = writer.lock().await;
        while filler.write(&[b'x'; 4096]).now_or_never().is_some() {}
        drop(filler);
        let authority = crate::session_control::SharedAuthority::default();
        let formatter: super::ClipboardReplyFormatter = Arc::new(|body| format!("<{body}>"));
        replies.push(PtyReply::Clipboard(ClipboardReply::new(
            Some(Arc::clone(&authority)),
            formatter,
            "private clipboard".to_owned(),
        )));
        assert!(futures_util::poll!(std::pin::pin!(replies.written())).is_pending());

        authority.lock().unwrap().revoke();
        let before = received(&mut program);
        assert!(before.bytes().all(|byte| byte == b'x'));
        drain(&mut replies).await;
        assert_eq!(received(&mut program), "<>");
    }

    /// What a reader does with a reply a full PTY will not take.
    async fn poll_while_full(replies: &mut PtyReplies) {
        for _ in 0..5 {
            assert!(futures_util::poll!(std::pin::pin!(replies.written())).is_pending());
        }
    }

    /// While a full PTY keeps an answer waiting, the reader polls it once per
    /// chunk of output. The answer follows whether it is allowed, both ways,
    /// and is formatted only when that changes.
    #[tokio::test]
    async fn a_waiting_clipboard_reply_is_formatted_once_per_decision() {
        use futures_util::FutureExt as _;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::AsyncWriteExt as _;
        let (mut replies, writer, mut program) = queue();
        let mut filler = writer.lock().await;
        while filler.write(&[b'x'; 4096]).now_or_never().is_some() {}
        drop(filler);
        let remote = crate::ipc_server::test_shared_writer(tokio::io::sink());
        remote.set_remote_device([7; 32]);
        let sinks = super::ClientWriter::default();
        let attach = || {
            let mut sinks = super::lock_sinks(&sinks);
            sinks.begin_attach(&remote, true);
            sinks.admit(&remote);
        };
        attach();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let formatter: super::ClipboardReplyFormatter = Arc::new(move |body| {
            counter.fetch_add(1, Ordering::Relaxed);
            format!("<{body}>")
        });
        let authority = crate::session_control::SharedAuthority::default();
        let reply = ClipboardReply::new(Some(authority), formatter, "shared".to_owned());
        replies.push(PtyReply::Clipboard(reply.while_attached(&sinks, &remote)));

        let detach = || assert!(super::lock_sinks(&sinks).detach(&remote));
        let changes: [&dyn Fn(); 3] = [&|| (), &detach, &attach];
        for (before, change) in changes.iter().enumerate() {
            change();
            poll_while_full(&mut replies).await;
            assert_eq!(calls.load(Ordering::Relaxed), before + 1);
        }

        assert!(received(&mut program).bytes().all(|byte| byte == b'x'));
        drain(&mut replies).await;
        assert_eq!(received(&mut program), "<shared>");
        assert_eq!(calls.load(Ordering::Relaxed), 3);
    }

    /// A phone takes the session after the read was asked for. The answer
    /// waits behind a busy PTY writer, and while it waits the phone's lease
    /// runs out. Nothing has expired it yet, so the generation it was queued
    /// under still stands, and it must be answered empty all the same.
    #[tokio::test]
    async fn a_clipboard_reply_is_not_released_by_a_lease_running_out() {
        let (mut replies, writer, mut program) = queue();
        let authority = crate::session_control::SharedAuthority::default();
        let formatter: super::ClipboardReplyFormatter = Arc::new(|body| format!("<{body}>"));
        let phone = crate::session_control::ConnectionId(7);
        // A lease with 150 ms left to run.
        let left = std::time::Duration::from_millis(150);
        let claimed = std::time::Instant::now()
            .checked_sub(crate::session_control::LEASE_DURATION.checked_sub(left).unwrap())
            .unwrap();
        authority.lock().unwrap().claim(phone, "phone".into(), claimed).unwrap();

        let held = writer.lock().await;
        replies.push(PtyReply::Clipboard(ClipboardReply::new(
            Some(Arc::clone(&authority)),
            formatter,
            "private clipboard".to_owned(),
        )));
        assert!(futures_util::poll!(std::pin::pin!(replies.written())).is_pending());
        tokio::time::sleep(left * 2).await;
        assert!(crate::session_control::permits_legacy(&authority), "the lease has run out");

        drop(held);
        drain(&mut replies).await;
        assert_eq!(received(&mut program), "<>");
    }

    #[tokio::test]
    async fn a_full_queue_drops_the_newest_replies_and_keeps_the_rest_in_order() {
        let (mut replies, writer, mut program) = queue();
        let held = writer.lock().await;
        replies.push(bytes("first;"));
        assert!(futures_util::poll!(std::pin::pin!(replies.written())).is_pending());
        for _ in 0..MAX_QUEUED_REPLIES {
            replies.push(bytes("k"));
        }
        replies.push(bytes("dropped"));
        replies.push(bytes("dropped"));
        drop(held);
        drain(&mut replies).await;
        assert_eq!(received(&mut program), format!("first;{}", "k".repeat(MAX_QUEUED_REPLIES)));
        // An emptied queue takes replies again.
        replies.push(bytes("next"));
        drain(&mut replies).await;
        assert_eq!(received(&mut program), "next");
    }

    #[tokio::test]
    async fn a_clipboard_reply_that_queued_through_a_control_change_is_answered_empty() {
        let (mut replies, writer, mut program) = queue();
        let authority = crate::session_control::SharedAuthority::default();
        let clipboard = |text: &str| {
            let formatter: super::ClipboardReplyFormatter = Arc::new(|body| format!("<{body}>"));
            PtyReply::Clipboard(ClipboardReply::new(
                Some(Arc::clone(&authority)),
                formatter,
                text.to_owned(),
            ))
        };
        let held = writer.lock().await;
        replies.push(bytes("ahead;"));
        replies.push(clipboard("private clipboard"));
        assert!(futures_util::poll!(std::pin::pin!(replies.written())).is_pending());
        // A phone takes the session and gives it back while the reply waits
        // behind another one, before it ever reaches the writer.
        let phone = crate::session_control::ConnectionId(7);
        authority.lock().unwrap().claim(phone, "phone".into(), std::time::Instant::now()).unwrap();
        authority.lock().unwrap().revoke();
        drop(held);
        drain(&mut replies).await;
        assert_eq!(received(&mut program), "ahead;<>");

        replies.push(clipboard("ordinary"));
        drain(&mut replies).await;
        assert_eq!(received(&mut program), "<ordinary>");
    }
}
