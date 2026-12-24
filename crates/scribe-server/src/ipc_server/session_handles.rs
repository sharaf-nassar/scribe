//! The handles a session's registry entry and its PTY reader task share.

use super::{
    Arc, AtomicBool, AtomicUsize, ClientWriter, InitialAttachment, Mutex, Ordering, OwnedFd,
    SessionAttachment, SessionCommit, SessionExitGate, SessionImageState, SessionSearchCache,
    SharedImageSharing, TerminalGridObserverHandle, WriteHalf, initial_client_writer,
    new_session_image_sharing,
};
use crate::session_manager::SessionDefaults;

/// One session's shared state, created once when the session starts. The
/// [`LiveSession`](super::LiveSession) registry entry and the PTY reader task
/// each embed a clone, so a new shared handle is one field here and one line in
/// [`SessionHandles::new`].
///
/// Only state both halves may hold belongs here. One end of a channel between
/// them, such as `LiveSession::clipboard_command_tx`, stays with the half that
/// owns it: a sender cloned into the reader would keep the reader's own
/// receiver open after the registry entry is gone.
#[derive(Clone)]
pub struct SessionHandles {
    pub(super) pty_write: Arc<Mutex<WriteHalf<scribe_pty::async_fd::AsyncPtyFd>>>,
    pub(super) input_authority: crate::session_control::SharedAuthority,
    pub(super) input_handoff: Arc<Mutex<()>>,
    pub(super) resize_fd: Arc<OwnedFd>,
    pub(crate) term:
        Arc<Mutex<alacritty_terminal::Term<scribe_pty::event_listener::ScribeEventListener>>>,
    /// Monotonic cursor over what `term` has consumed. The reader advances it
    /// in the same `Term` critical section as every feed, and an attach reads
    /// it under the `Term` lock alongside a replay snapshot, so the attach
    /// knows which buffered frames that snapshot already reflects.
    pub(crate) term_commit: SessionCommit,
    /// Exactly one authoritative terminal-image seam for this session. The
    /// reader is its only mutator; the registry entry reaches it so a hot
    /// reload can export this session's committed scene, paused framing, and
    /// in-flight transfer into the successor's payload.
    pub(super) terminal_images: SessionImageState,
    /// Payload-free observation of the grid, taken out of `terminal_images`
    /// once so neither half locks the seam to reach it. It also carries the
    /// session's cell size in pixels as of the last applied resize or attach,
    /// which is what the reader answers a text-area size query from.
    pub(super) grid_observer: TerminalGridObserverHandle,
    /// Server-owned image capability and master-switch state, latched
    /// independently of viewer count so detach, reattach, and controller
    /// changes cannot change what the running application was already told.
    pub(crate) image_sharing: SharedImageSharing,
    /// Scrollback snapshot the open find overlay's query edits are reading
    /// (spec 017 US8-2), so a multi-keystroke query snapshots once. Dropped by
    /// every feed the reader performs.
    pub(super) search_cache: SessionSearchCache,
    /// The session's attached sinks, set and cleared as clients attach and
    /// detach. `pub(crate)` so `hook_ingress` can clone the writer when
    /// routing inbound `HookEvent`s through `send_metadata_event`.
    pub(crate) client_writer: ClientWriter,
    pub(super) attachment: SessionAttachment,
    /// Shared exit funnel (spec 017 US1-3): the reader's cancellation signal,
    /// its retained `JoinHandle`, and the CAS that elects the one path allowed
    /// to publish `SessionExited` and unwire this session. The reader
    /// arbitrates its own EOF/read-error exit against explicit closes and the
    /// child-exit watcher through it.
    pub(super) exit_gate: Arc<SessionExitGate>,
    /// Whether a client's last focus report named this session as focused.
    /// Written by `handle_focus_changed`, read by the reader when the
    /// application enables focus reporting (DECSET 1004) so it learns the
    /// state it missed.
    pub(super) has_focus: Arc<AtomicBool>,
    /// Runtime flag updated by config reloads. When `true`, the reader
    /// suppresses `CSI 3 J` in AI sessions to preserve scrollback.
    pub(super) preserve_ai_scrollback: Arc<AtomicBool>,
    /// Runtime scrollback limit updated by config reloads, also used for
    /// trimming duplicate AI redraw history.
    pub(super) scrollback_lines: Arc<AtomicUsize>,
}

impl SessionHandles {
    /// Wrap the parts a session already owns and create the rest.
    ///
    /// The two config-backed flags start cleared; [`Self::seeded_from`] gives
    /// them the values the session was built with before any clone is taken.
    pub(super) fn new(
        pty_write: WriteHalf<scribe_pty::async_fd::AsyncPtyFd>,
        resize_fd: OwnedFd,
        term: Arc<Mutex<alacritty_terminal::Term<scribe_pty::event_listener::ScribeEventListener>>>,
        (terminal_images, grid_observer): (SessionImageState, TerminalGridObserverHandle),
        initial_attachment: InitialAttachment<'_>,
    ) -> Self {
        // Seed the session's attached-sink set with the initial client (if any) so
        // the reader task keeps running detached when empty. A single sink here is
        // byte-identical to the pre-015 `Some(writer)` slot.
        let client_writer = initial_client_writer(initial_attachment.writer);
        Self {
            pty_write: Arc::new(Mutex::new(pty_write)),
            input_authority: Arc::default(),
            input_handoff: Arc::default(),
            resize_fd: Arc::new(resize_fd),
            term,
            term_commit: Arc::default(),
            terminal_images,
            grid_observer,
            image_sharing: new_session_image_sharing(),
            search_cache: Arc::default(),
            client_writer,
            attachment: Arc::new(Mutex::new(initial_attachment.attached_ids.map(Arc::clone))),
            exit_gate: Arc::new(SessionExitGate::new()),
            has_focus: Arc::new(AtomicBool::new(false)),
            preserve_ai_scrollback: Arc::default(),
            scrollback_lines: Arc::default(),
        }
    }

    /// Start the config-backed flags from what the session manager stamped on
    /// this session. Config reloads swap both in place afterwards.
    #[must_use]
    pub(super) fn seeded_from(self, defaults: &SessionDefaults) -> Self {
        self.preserve_ai_scrollback.store(defaults.preserve_ai_scrollback, Ordering::Relaxed);
        self.scrollback_lines.store(defaults.scrollback_lines, Ordering::Relaxed);
        self
    }
}
