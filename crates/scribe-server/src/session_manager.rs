use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use alacritty_terminal::Term;
use alacritty_terminal::event::WindowSize;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::Config as TermConfig;
use alacritty_terminal::term::cell::Flags as CellFlags;
use alacritty_terminal::tty::Options as PtyOptions;
use tokio::sync::Mutex;
use tokio::sync::mpsc;
use tracing::info;
use vte::Parser as VteParser;
use vte::ansi::Processor as AnsiProcessor;

use scribe_common::ai_state::AiProvider;
use scribe_common::config::ProgramResumeConfig;
use scribe_common::error::ScribeError;
use scribe_common::ids::{SessionId, WindowId, WorkspaceId};
use scribe_common::protocol::{AiLaunchSpec, AiResumeMode, ResumeProgram, ShellTool, TerminalSize};
use scribe_common::screen::{
    CellFlags as ScreenCellFlags, CursorStyle as ScreenCursorStyle, DecPrivateMode, ScreenCell,
    ScreenColor, ScreenSnapshot,
};
use scribe_common::socket::server_socket_path;
use scribe_pty::async_fd::AsyncPtyFd;
use scribe_pty::event_listener::{ScribeEventListener, SessionEvent};

use crate::handoff::{HandoffSession, HandoffState};
use crate::program_resume::{ProgramResumeState, new_token};
use crate::pty_guard::PtyGuard;
use crate::session_meta::{CwdSource, SessionMeta};
use crate::shell_integration::{self, ShellKind};

/// Maximum number of live PTY sessions across all clients.
///
/// The ceiling, not always the effective cap: the server sizes the cap for
/// fresh creates to what its open-file limit and one handoff can carry (see
/// [`crate::fd_budget`]) and installs it with
/// [`SessionManager::with_session_cap`].
pub const MAX_SESSIONS: usize = 256;

/// Default terminal columns.
const DEFAULT_COLS: u16 = 80;

/// Default terminal rows.
const DEFAULT_ROWS: u16 = 24;

fn snapshot_line(index: usize) -> Line {
    Line(i32::try_from(index).unwrap_or(i32::MAX))
}

fn scrollback_line(offset: usize) -> Line {
    Line(-i32::try_from(offset).unwrap_or(i32::MAX))
}

fn snapshot_u16(value: usize) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

fn nonnegative_u16(value: i32) -> u16 {
    u16::try_from(value.max(0)).unwrap_or(u16::MAX)
}

fn snapshot_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn convert_named_color(named: alacritty_terminal::vte::ansi::NamedColor) -> u16 {
    use alacritty_terminal::vte::ansi::NamedColor;

    match named {
        NamedColor::Black => 0,
        NamedColor::Red => 1,
        NamedColor::Green => 2,
        NamedColor::Yellow => 3,
        NamedColor::Blue => 4,
        NamedColor::Magenta => 5,
        NamedColor::Cyan => 6,
        NamedColor::White => 7,
        NamedColor::BrightBlack => 8,
        NamedColor::BrightRed => 9,
        NamedColor::BrightGreen => 10,
        NamedColor::BrightYellow => 11,
        NamedColor::BrightBlue => 12,
        NamedColor::BrightMagenta => 13,
        NamedColor::BrightCyan => 14,
        NamedColor::BrightWhite => 15,
        NamedColor::Foreground => 256,
        NamedColor::Background => 257,
        NamedColor::Cursor => 258,
        NamedColor::DimBlack => 259,
        NamedColor::DimRed => 260,
        NamedColor::DimGreen => 261,
        NamedColor::DimYellow => 262,
        NamedColor::DimBlue => 263,
        NamedColor::DimMagenta => 264,
        NamedColor::DimCyan => 265,
        NamedColor::DimWhite => 266,
        NamedColor::BrightForeground => 267,
        NamedColor::DimForeground => 268,
    }
}

/// Build the terminal core config used for live PTY sessions.
pub fn build_term_config(scrollback_lines: usize) -> TermConfig {
    TermConfig {
        scrolling_history: scrollback_lines,
        // Codex probes kitty keyboard mode during startup; enabling support
        // lets alacritty_terminal answer `CSI ? u` queries and mode updates.
        kitty_keyboard: true,
        // Spec 010: alacritty's default `Osc52::OnlyCopy` silently drops
        // OSC 52 read sequences inside the terminal core, so the read
        // never surfaces as a `SessionEvent::ClipboardLoad` and the
        // policy gating in `ipc_server::handle_clipboard_load` never
        // runs. Forward both directions to the gating layer and let
        // `ClipboardPolicyConfig` (FR-001 / FR-004) make the
        // deny / allow / prompt decision per request.
        osc52: alacritty_terminal::term::Osc52::CopyPaste,
        ..TermConfig::default()
    }
}

/// One reservation against the global [`MAX_SESSIONS`] budget (spec 017 US7-1).
///
/// The permit is taken atomically before a session's PTY is spawned and is
/// released by this value's `Drop`, so the population the cap bounds is
/// exactly the set of sessions that still exist — not the transient contents
/// of any one map. The slot therefore has to travel with the session from
/// [`SessionManager::create_session`] through [`SessionManager::take_session`]
/// and into the live-session registry entry: dropping it any earlier hands the
/// slot back while the session is still running and lets the next create
/// overshoot the cap.
pub struct SessionSlot {
    _permit: tokio::sync::OwnedSemaphorePermit,
}

/// A managed PTY session with terminal emulator state.
///
/// Fields are `pub` for crate-internal access (the module itself is private).
pub struct ManagedSession {
    /// This session's reservation against the global [`MAX_SESSIONS`] budget
    /// (spec 017 US7-1). Acquired before the PTY is spawned and moved onward
    /// into the live registry entry, which is what makes the cap count live
    /// sessions; see [`SessionSlot`].
    pub slot: SessionSlot,
    pub pty_fd: AsyncPtyFd,
    /// Duplicate PTY master fd used for safe winsize updates and handoff fd passing.
    pub resize_fd: OwnedFd,
    pub child_pid: u32,
    /// `pidfd` for the child, opened at spawn so the child-exit watcher can
    /// wait on the process itself instead of inferring death from master EOF
    /// (spec 017 US1-2).
    ///
    /// `None` for handoff-restored sessions — their child belongs to the
    /// previous server process and was reparented when it exited, so this
    /// process cannot wait on it — and on platforms without `pidfd`. Those
    /// sessions stay on the EOF path with `exit_code: None`.
    pub child_pidfd: Option<OwnedFd>,
    /// Per-boot identity token for `child_pid` (spec 017 US7-2), read at spawn
    /// for fresh sessions and carried on the wire for handoff-restored ones.
    /// Unlike `child_pidfd` this one survives the handoff, which is what lets
    /// the successor prove an inherited PID before signalling it. `None` means
    /// the PID cannot be proven, making the close-time SIGHUP for
    /// handoff-restored sessions a no-op.
    pub child_identity: Option<crate::child_identity::ChildIdentity>,
    pub term: Arc<Mutex<Term<ScribeEventListener>>>,
    /// ANSI processor for feeding bytes into `Term<ScribeEventListener>`.
    /// Uses `vte::ansi::Processor` which calls `Handler` methods on Term.
    pub ansi_processor: AnsiProcessor,
    /// VTE parser for the OSC interceptor (calls `Perform` on `OscInterceptor`).
    pub osc_parser: VteParser,
    pub event_rx: mpsc::UnboundedReceiver<SessionEvent>,
    pub workspace_id: WorkspaceId,
    /// Keep the Pty object alive so the child process is not killed by SIGHUP
    /// when Pty's Drop impl runs. The Pty owns the child process handle.
    /// Owns the child process. Moved into `SessionHandle` by the IPC server.
    /// Tearing the guard down sends SIGHUP to the child and reaps it off any
    /// Tokio worker; see [`crate::pty_guard::PtyGuard`].
    ///
    /// `None` for sessions restored from a hot-reload handoff — the child stays
    /// alive because it holds the slave fd; we only need the master fd.
    pub pty: Option<PtyGuard>,
    /// The session's retained metadata, moved whole into the live registry
    /// entry. A fresh session starts with its launch identity and directory
    /// only; a handoff-restored one starts with what its predecessor carried.
    pub meta: SessionMeta,
    /// Stable env-envelope owner carried by handoff. `None` for fresh sessions
    /// and older handoffs; `start_session` then uses its existing window id.
    pub env_window_id: Option<WindowId>,
    /// Launch-record id (== env-envelope id) used to name this session's
    /// encrypted env envelope on disk. `Some` for cold-restart replays that
    /// re-issued a `LaunchRecord` via `CreateSession.env_envelope_id`, and for
    /// handoff-restored sessions whose predecessor already had an envelope.
    ///
    /// Captured so the clean-close path in `ipc_server::handle_close_session`
    /// can find and delete the matching `<state_dir>/restore/env/<window_id>/
    /// <launch_id>.envz` file plus its keystore DEK without re-deriving the
    /// id from any client-supplied input.
    pub env_envelope_id: Option<String>,
    /// Committed terminal-image state a predecessor exported for this session,
    /// staged onto the fresh reader seam before the first byte is read. `None`
    /// for every freshly spawned session and for any handoff that carried no
    /// image state.
    // @lat: [[terminal-images#Terminal Images#Image State Across Handoff]]
    pub image_state: Option<Box<crate::terminal_image_handoff::SessionImageHandoff>>,
    /// What the server config gave this session when the manager built it.
    /// `start_session` seeds the session's shared flags and its reader's OSC 52
    /// policy from here, so starting a session never opens the config file.
    pub defaults: SessionDefaults,
    /// The manager's defaults epoch `defaults` was stamped under. A reload
    /// advances the manager's; `start_session` compares the two once the
    /// session is registered, so a reload that landed in between is not lost.
    pub defaults_epoch: u64,
    /// The pane's Program Resume token and the commands reported with it.
    pub program_resume: ProgramResumeState,
}

/// The manager's current [`SessionDefaults`] and how many reloads wrote them.
struct CurrentDefaults {
    /// Advanced by every [`SessionManager::set_session_defaults`].
    epoch: u64,
    defaults: SessionDefaults,
}

/// What the server config contributes to one session at the moment it is built.
///
/// The manager holds the current set, written at startup and by every applied
/// config reload, and stamps a copy onto each session it creates or restores.
/// `scrollback_lines` is the depth the session's `Term` was built with, already
/// clamped, so the cap the reader trims to can never exceed the grid's own.
// @lat: [[server#Configuration#Session defaults]]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDefaults {
    /// History depth of the session's grid, and the limit AI redraw trims to.
    pub scrollback_lines: usize,
    /// Whether an AI session's `CSI 3 J` is held back to keep its history.
    pub preserve_ai_scrollback: bool,
    /// The OSC 52 policy the session's PTY reader starts on.
    pub clipboard_policy: scribe_common::config::ClipboardPolicyConfig,
}

impl SessionDefaults {
    /// The server config's own defaults at an explicit history depth.
    #[must_use]
    pub fn with_scrollback(scrollback_lines: usize) -> Self {
        Self { scrollback_lines, ..Self::from(&crate::config::ScribeConfig::default()) }
    }
}

impl From<&crate::config::ScribeConfig> for SessionDefaults {
    fn from(cfg: &crate::config::ScribeConfig) -> Self {
        Self {
            scrollback_lines: usize::try_from(cfg.scrollback_lines).unwrap_or(usize::MAX),
            preserve_ai_scrollback: cfg.ai_terminal.preserve_ai_scrollback,
            clipboard_policy: cfg.clipboard_policy.clone(),
        }
    }
}

/// The per-session values [`SessionManager::restore_from_handoff`] builds
/// before it can assemble a [`ManagedSession`].
struct RestoredSessionParts {
    slot: SessionSlot,
    defaults: SessionDefaults,
    pty_fd: AsyncPtyFd,
    resize_fd: OwnedFd,
    term: Term<ScribeEventListener>,
    ansi_processor: AnsiProcessor,
    osc_parser: VteParser,
    event_rx: mpsc::UnboundedReceiver<SessionEvent>,
}

/// Assemble one handoff-restored session.
///
/// There is no `Pty` to carry: the child stays alive on the slave side and this
/// process only ever received the master fd, so `pty` is `None` and the
/// close-time SIGHUP is arbitrated by `child_identity` instead.
fn restored_managed_session(
    handoff_session: &HandoffSession,
    parts: RestoredSessionParts,
) -> ManagedSession {
    ManagedSession {
        slot: parts.slot,
        pty_fd: parts.pty_fd,
        resize_fd: parts.resize_fd,
        child_pid: handoff_session.child_pid,
        // Inherited child: this process never spawned it, so it arms no
        // child-exit watcher and keeps EOF-based exit detection.
        child_pidfd: None,
        // Carried, never re-derived: re-reading the token here would certify
        // whatever process holds the PID right now, which is exactly the
        // assumption the check exists to reject. A sender that predates the
        // field leaves this `None`, and the session is then exempt from the
        // close-time SIGHUP.
        child_identity: handoff_session.child_identity,
        term: Arc::new(Mutex::new(parts.term)),
        ansi_processor: parts.ansi_processor,
        osc_parser: parts.osc_parser,
        event_rx: parts.event_rx,
        workspace_id: handoff_session.workspace_id,
        pty: None,
        meta: SessionMeta::from_handoff(handoff_session),
        env_window_id: handoff_session.env_window_id,
        env_envelope_id: handoff_session.env_envelope_id.clone(),
        image_state: handoff_session.image_state.clone().map(Box::new),
        defaults: parts.defaults,
        // A fresh manager's epoch: nothing has reloaded since this restore.
        defaults_epoch: 0,
        program_resume: handoff_session.program_resume.clone(),
    }
}

/// Duplicate a PTY master for the session's long-lived resize fd.
///
/// The copy is close-on-exec, which plain `dup(2)` is not: the server forks a
/// shell per session plus git/updater helpers, and nothing in those children
/// closes unrelated descriptors. An inheritable master would hand every later
/// child a read/write handle on this terminal and keep the PTY open after the
/// server's own copies close, so the kernel hangup a crashed or detached
/// session relies on would never arrive. Handoff is unaffected: it passes the
/// fd over `SCM_RIGHTS`, which does not depend on inheritance.
fn dup_master_cloexec(master: &OwnedFd) -> rustix::io::Result<OwnedFd> {
    rustix::io::fcntl_dupfd_cloexec(master, 0)
}

/// Terminal dimensions implementing the `Dimensions` trait from `alacritty_terminal`.
struct TermDimensions {
    cols: usize,
    lines: usize,
}

impl Dimensions for TermDimensions {
    fn total_lines(&self) -> usize {
        self.lines
    }

    fn screen_lines(&self) -> usize {
        self.lines
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

struct SessionGeometry {
    dimensions: TermDimensions,
    window_size: WindowSize,
    cell_width: u16,
    cell_height: u16,
}

pub struct SessionLaunchRequest {
    pub workspace_id: WorkspaceId,
    /// The window that requested this session. Used to scope env-envelope
    /// lookups (envelopes live under `restore/env/<window_id>/`), so the
    /// restore-apply step can only consume envelopes owned by the
    /// requesting window per FR-005.
    pub window_id: WindowId,
    pub cwd: Option<std::path::PathBuf>,
    pub size: Option<TerminalSize>,
    pub command: Option<Vec<String>>,
    /// Structured AI launch intent used by the server-owned argv builder.
    /// When present, this is authoritative and the dual-written legacy
    /// `command` is ignored.
    pub ai_launch: Option<AiLaunchSpec>,
    /// Launch-only tool intent, built by the same server-owned argv builder.
    /// Ignored when `ai_launch` is present.
    pub shell_tool: Option<ShellTool>,
    /// Optional launch-record id naming an encrypted env envelope to apply
    /// to the new PTY (cold-restart replay). `None` for normal first-time
    /// session creation and for handoff-restored sessions (env stays on the
    /// existing PTY across handoff).
    pub env_envelope_id: Option<String>,
    /// A program's own resume command (OSC 7577) to run in place of every
    /// other launch intent, if `terminal.program_resume` trusts it.
    pub resume_program: Option<Box<ResumeProgram>>,
}

impl SessionLaunchRequest {
    fn normalize(mut self) -> Self {
        if self.resume_program.is_some() {
            // The program said how it comes back. Starting it any other way
            // could bring it back without the restrictions it was run with.
            self.ai_launch = None;
            self.shell_tool = None;
            self.command = None;
        } else if self.ai_launch.is_some() {
            self.shell_tool = None;
            self.command = None;
        } else if self.shell_tool.is_some() {
            self.command = None;
        }
        self
    }
}

struct PreparedSessionLaunch {
    session_id: SessionId,
    workspace_id: WorkspaceId,
    ai_provider_hint: Option<AiProvider>,
    ai_launch_origin: Option<bool>,
    shell_tool: Option<ShellTool>,
    term: Term<ScribeEventListener>,
    event_rx: mpsc::UnboundedReceiver<SessionEvent>,
    shell_name: String,
    pty_options: PtyOptions,
    geometry: SessionGeometry,
    /// Carries the `launch_id` naming the env envelope (cold-restart restore-apply
    /// payload); `None` when the request did not name an envelope. Forwarded
    /// onto `ManagedSession` so the clean-close path can locate and delete the
    /// envelope without re-deriving the id.
    env_envelope_id: Option<String>,
    /// The defaults the launch's `Term` was sized from, and their epoch.
    defaults: SessionDefaults,
    defaults_epoch: u64,
    program_resume: ProgramResumeState,
}

impl PreparedSessionLaunch {
    fn spawn_pty(&self) -> Result<alacritty_terminal::tty::Pty, ScribeError> {
        alacritty_terminal::tty::new(&self.pty_options, self.geometry.window_size, 0).map_err(|e| {
            ScribeError::PtySpawnFailed { reason: format!("alacritty tty::new failed: {e}") }
        })
    }

    fn into_managed_session(
        self,
        pty: alacritty_terminal::tty::Pty,
        slot: SessionSlot,
    ) -> Result<ManagedSession, ScribeError> {
        let child_pid = pty.child().id();
        // Read the identity token now, while the child is unquestionably ours:
        // it has just been forked and nothing has reaped it, so the PID cannot
        // yet name anything else (spec 017 US7-2).
        let child_identity = crate::child_identity::read_child_identity(child_pid);
        let cloned_master = pty.file().try_clone();
        // Guard the `Pty` before the first step that can fail. Every `?` below
        // is a descriptor allocation, which is exactly what fails when the
        // process is out of fds, and a bare `Pty` dropped on that path would
        // SIGHUP and then block in `waitpid` on this runtime worker.
        let pty = PtyGuard::new(pty);
        let master_file = cloned_master.map_err(|e| ScribeError::PtySpawnFailed {
            reason: format!("failed to clone PTY master fd: {e}"),
        })?;
        let master_fd: OwnedFd = master_file.into();
        let resize_fd =
            dup_master_cloexec(&master_fd).map_err(|e| ScribeError::PtySpawnFailed {
                reason: format!("failed to duplicate PTY master fd: {e}"),
            })?;
        let pty_fd = AsyncPtyFd::new(master_fd).map_err(|e| ScribeError::PtySpawnFailed {
            reason: format!("AsyncPtyFd::new failed: {e}"),
        })?;
        let ansi_processor = AnsiProcessor::new();
        let osc_parser = VteParser::new();

        info!(%self.session_id, %self.workspace_id, "created new PTY session");

        Ok(ManagedSession {
            slot,
            pty_fd,
            resize_fd,
            child_pid,
            child_pidfd: crate::child_watch::open_child_pidfd(child_pid),
            child_identity,
            term: Arc::new(Mutex::new(self.term)),
            ansi_processor,
            osc_parser,
            event_rx: self.event_rx,
            workspace_id: self.workspace_id,
            pty: Some(pty),
            meta: SessionMeta {
                shell_name: self.shell_name,
                title: None,
                icon_title: None,
                task_label: None,
                cwd: self.pty_options.working_directory.filter(|path| path.is_absolute()),
                cwd_source: CwdSource::Unconfirmed,
                context: None,
                ai_state: None,
                ai_provider_hint: self.ai_provider_hint,
                ai_launch_origin: self.ai_launch_origin,
                shell_tool: self.shell_tool,
                prompt_state: None,
                cell_width: self.geometry.cell_width,
                cell_height: self.geometry.cell_height,
            },
            env_window_id: None,
            env_envelope_id: self.env_envelope_id,
            image_state: None,
            defaults: self.defaults,
            defaults_epoch: self.defaults_epoch,
            program_resume: self.program_resume,
        })
    }
}

/// Manages all active PTY sessions.
pub struct SessionManager {
    sessions: Arc<tokio::sync::RwLock<HashMap<SessionId, ManagedSession>>>,
    /// Admission control for [`MAX_SESSIONS`] (spec 017 US7-1): one permit per
    /// live session, held by the session itself for its whole lifetime.
    ///
    /// `sessions` is only a staging area — the IPC server takes each session
    /// out of it moments after creation — so its length was never a count of
    /// anything and could not enforce a cap. The semaphore is the count, and
    /// because a permit is taken with a single non-blocking `try_acquire`, a
    /// burst of concurrent creates admits exactly the number of free slots.
    slots: Arc<tokio::sync::Semaphore>,
    /// How many permits `slots` was created with.
    slot_total: usize,
    /// The most live sessions a fresh create may bring the server to; at most
    /// `slot_total`. Lower when the process's open-file limit cannot back the
    /// full budget (see [`crate::fd_budget`]). Restored sessions are admitted
    /// against `slot_total` alone, since they already exist.
    create_cap: usize,
    /// Serialises the `create_cap` check with the permit take, so a burst of
    /// creates under a lowered cap still admits exactly the free slots.
    admission: std::sync::Mutex<()>,
    /// What the server config currently gives a new session.
    session_defaults: std::sync::RwLock<CurrentDefaults>,
    /// Whether shell integration env injection is enabled.
    shell_integration_enabled: std::sync::atomic::AtomicBool,
    /// `terminal.program_resume` as the applied config has it.
    program_resume: std::sync::RwLock<ProgramResumeConfig>,
    /// Where [`stage_resume_args`] puts its one-use files. Beside the server's
    /// socket, which macOS has too, where `XDG_RUNTIME_DIR` is not set.
    resume_args_dir: std::path::PathBuf,
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::with_scrollback(10_000)
    }
}

impl SessionManager {
    /// Create a new `SessionManager` with a specific scrollback line count and
    /// the server config's defaults for everything else a session starts from.
    #[must_use]
    pub fn with_scrollback(scrollback_lines: usize) -> Self {
        Self::with_session_defaults(SessionDefaults::with_scrollback(scrollback_lines))
    }

    /// Create a new `SessionManager` whose sessions start from `defaults`.
    #[must_use]
    pub fn with_session_defaults(defaults: SessionDefaults) -> Self {
        Self {
            sessions: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            slots: Arc::new(tokio::sync::Semaphore::new(MAX_SESSIONS)),
            slot_total: MAX_SESSIONS,
            create_cap: MAX_SESSIONS,
            admission: std::sync::Mutex::new(()),
            session_defaults: std::sync::RwLock::new(CurrentDefaults { epoch: 0, defaults }),
            shell_integration_enabled: std::sync::atomic::AtomicBool::new(true),
            program_resume: std::sync::RwLock::new(ProgramResumeConfig::default()),
            resume_args_dir: server_socket_path().with_file_name("resume-args"),
        }
    }

    /// Limit fresh creates to `cap` live sessions, clamped to between one and
    /// the manager's slot budget.
    ///
    /// Only creates are held to it. Sessions restored from a handoff stay
    /// whatever the cap, because refusing a session that is already running
    /// would end it; they still count as live, so no create is admitted until
    /// the total is back under the cap.
    #[must_use]
    pub fn with_session_cap(mut self, cap: usize) -> Self {
        self.create_cap = cap.clamp(1, self.slot_total.max(1));
        self
    }

    /// The most live sessions a fresh create may bring the server to.
    #[must_use]
    pub fn session_cap(&self) -> usize {
        self.create_cap
    }

    /// Enable or disable shell integration env injection for new sessions.
    pub fn set_shell_integration_enabled(&self, enabled: bool) {
        self.shell_integration_enabled.store(enabled, Ordering::Relaxed);
    }

    /// Whether the next created session gets shell integration injected.
    #[must_use]
    pub fn shell_integration_enabled(&self) -> bool {
        self.shell_integration_enabled.load(Ordering::Relaxed)
    }

    /// Replace the Program Resume policy new sessions are spawned under.
    /// Written at startup and by every applied config reload, like the
    /// shell-integration switch, so a spawn never reads the file for it.
    pub fn set_program_resume_policy(&self, policy: ProgramResumeConfig) {
        *self.program_resume.write().unwrap_or_else(std::sync::PoisonError::into_inner) = policy;
    }

    /// Give the resume commands an earlier server left unread the rest of their
    /// grace: the timers that would have removed them ended with it.
    pub fn expire_leftover_resume_args(&self) {
        let Ok(entries) = std::fs::read_dir(&self.resume_args_dir) else { return };
        for entry in entries.flatten() {
            let written = entry.metadata().and_then(|meta| meta.modified());
            let age = written.ok().and_then(|written| written.elapsed().ok()).unwrap_or_default();
            remove_file_after(entry.path(), RESUME_ARGS_GRACE.saturating_sub(age));
        }
    }

    /// The Program Resume policy for one spawn: the applied config's, and off
    /// for a server running as root unless the user opted in, because its
    /// resumed commands would run with root's rights. A config that could not
    /// be applied at startup has it off already
    /// ([`crate::config::ScribeConfig::fail_closed`]).
    #[must_use]
    pub fn program_resume_policy(&self) -> ProgramResumeConfig {
        let policy =
            self.program_resume.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        ProgramResumeConfig {
            enabled: policy.enabled_for_user(rustix::process::geteuid().is_root()),
            ..policy
        }
    }

    /// Replace what the next created session starts from. Sessions that
    /// already exist are updated by the reload fan-out, not from here.
    pub fn set_session_defaults(&self, defaults: SessionDefaults) {
        let mut current =
            self.session_defaults.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        current.epoch = current.epoch.wrapping_add(1);
        current.defaults = defaults;
    }

    /// [`Self::session_defaults`] with the epoch they were written under, read
    /// together so the pair names one reload.
    #[must_use]
    pub fn session_defaults_at_epoch(&self) -> (u64, SessionDefaults) {
        let current =
            self.session_defaults.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        (current.epoch, current.defaults.clone())
    }

    /// What the next created session starts from.
    #[must_use]
    pub fn session_defaults(&self) -> SessionDefaults {
        self.session_defaults_at_epoch().1
    }

    /// Create a new PTY session in the given workspace.
    ///
    /// Spawns a PTY via `alacritty_terminal::tty`, creates an `AsyncPtyFd`
    /// wrapper for epoll-driven I/O, and creates a `Term<ScribeEventListener>`
    /// for terminal state management. Uses the scrollback line count configured
    /// at construction time.
    pub async fn create_session(
        &self,
        request: SessionLaunchRequest,
        config: &crate::config::CurrentConfig,
    ) -> Result<SessionId, ScribeError> {
        let request = request.normalize();
        // Reserved first and held across every fallible step below: an error
        // after this point drops `slot` and returns the reservation, so a
        // failed spawn never leaks a slot.
        let slot = self.reserve_session_slot()?;
        let session_id = SessionId::new();

        let shell = ResolvedShell::for_request(request.command.as_deref());

        // One config read per spawn drives both the restore-apply decision
        // and the shell-side gate var, so a launch cannot see the feature as
        // enabled in one half and disabled in the other.
        let env_persistence = env_persistence_enabled();

        // Cold-restart restore-apply (FR-005 / FR-008): if the launch names
        // an env envelope, decrypt it now and stage a per-spawn temp file
        // for the shell integration script to source. Fail-safe per FR-016:
        // any error here returns `None` so the session still spawns with rc
        // defaults instead of being blocked by the keystore.
        let integration_enabled = self.shell_integration_enabled();
        let restore_env_file = match request.env_envelope_id.as_deref() {
            Some(envelope_id) if env_persistence => {
                prepare_restore_env_file(request.window_id, session_id, envelope_id, shell.kind)
                    .await
            }
            _ => None,
        };

        let launch = self.prepare_session_launch(
            session_id,
            request,
            &shell,
            EnvLaunchContext {
                config,
                restore_file: restore_env_file.as_deref(),
                persistence_enabled: env_persistence,
                integration_enabled,
                resume_policy: &self.program_resume_policy(),
            },
        );
        let pty = launch.spawn_pty()?;
        let managed = launch.into_managed_session(pty, slot)?;
        self.sessions.write().await.insert(session_id, managed);
        Ok(session_id)
    }

    /// Claim one of the session slots, or refuse immediately.
    ///
    /// `try_acquire_owned` makes the test and the take a single atomic step,
    /// which is the whole point: N concurrent creates admit exactly the number
    /// of free slots and every loser gets [`ScribeError::SessionLimitReached`]
    /// straight away instead of parking until some unrelated session closes.
    ///
    /// The cap for creates can sit below the slot budget, so the live count is
    /// checked first, under `admission`: creates are serialised against each
    /// other for that one comparison, and a close racing it only frees a slot.
    fn reserve_session_slot(&self) -> Result<SessionSlot, ScribeError> {
        let refuse = || {
            tracing::warn!(max = self.create_cap, "session limit reached, refusing create");
            ScribeError::SessionLimitReached { limit: self.create_cap }
        };
        let _admission = self.admission.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let live = self.slot_total.saturating_sub(self.slots.available_permits());
        if live >= self.create_cap {
            return Err(refuse());
        }
        Arc::clone(&self.slots)
            .try_acquire_owned()
            .map(|permit| SessionSlot { _permit: permit })
            .map_err(|_| refuse())
    }

    fn prepare_session_launch(
        &self,
        session_id: SessionId,
        request: SessionLaunchRequest,
        shell: &ResolvedShell,
        env: EnvLaunchContext<'_>,
    ) -> PreparedSessionLaunch {
        let (program_resume, resume_args_file) =
            new_program_resume(session_id, &request, shell, env, &self.resume_args_dir);
        let resume = program_resume.current();
        let resume_args = resume.and_then(|launched| resume_exec_args(shell.kind, launched));
        let resume_cwd = resume.and_then(|launched| launched.cwd.clone());
        let ai_launch_origin =
            Some(request.ai_launch.is_some() || request.shell_tool == Some(ShellTool::Pi));
        let shell_binary = shell.binary.as_str();
        let (defaults_epoch, defaults) = self.session_defaults_at_epoch();
        let ai_provider_hint = request
            .ai_launch
            .as_ref()
            .map(|launch| launch.provider)
            .or_else(|| command_ai_provider_hint(request.command.as_deref()))
            .or_else(|| {
                command_ai_provider_hint(resume.and_then(|launched| launched.argv.get(..1)))
            });
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let event_listener = ScribeEventListener::new(session_id, event_tx);
        let term_config = build_term_config(defaults.scrollback_lines);
        let geometry = session_geometry(request.size);
        let term = Term::new(term_config, &geometry.dimensions, event_listener);
        let shell_name = Path::new(shell_binary)
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("shell")
            .to_owned();
        let integration_enabled = env.integration_enabled;
        // As in `build_launch_shell`: PowerShell's `-File` attachment would
        // swallow the `-Command` a resume adds.
        let integration_script = session_integration_script(shell.kind, integration_enabled)
            .filter(|_| resume_args.is_none() || shell.kind != ShellKind::PowerShell);
        let exec_command =
            launch_exec_command(shell.kind, request.ai_launch.as_ref(), request.shell_tool);
        let pty_shell = build_launch_shell(
            shell_binary,
            request.command,
            shell.kind,
            integration_script.as_deref(),
            exec_command.as_deref(),
        )
        .map(|(binary, mut args)| {
            args.extend(resume_args.into_iter().flatten());
            alacritty_terminal::tty::Shell::new(binary, args)
        });
        let kitty_window_id = codex_kitty_window_id(
            request.ai_launch.as_ref(),
            crate::terminal_image_sharing::images_master_enabled(),
        );
        let pty_options = build_pty_options(PtyOptionsBuild {
            session_id,
            shell: pty_shell,
            cwd: resume_cwd.or(request.cwd),
            shell_kind: shell.kind,
            env,
            kitty_window_id,
            resume_token: program_resume.token(),
            resume_args_file: resume_args_file.as_deref(),
        });

        PreparedSessionLaunch {
            session_id,
            workspace_id: request.workspace_id,
            ai_provider_hint,
            ai_launch_origin,
            shell_tool: request.shell_tool,
            term,
            event_rx,
            shell_name,
            pty_options,
            geometry,
            env_envelope_id: request.env_envelope_id,
            defaults,
            defaults_epoch,
            program_resume,
        }
    }

    /// Remove a session from the map and return it.
    ///
    /// This allows the IPC server to take ownership of the session for
    /// its read loop, avoiding lock contention on the sessions map during
    /// per-byte processing.
    pub async fn take_session(&self, session_id: SessionId) -> Option<ManagedSession> {
        self.sessions.write().await.remove(&session_id)
    }

    /// List all pending session IDs and their workspace IDs.
    ///
    /// "Pending" means the session exists in the manager but has not yet been
    /// taken by the IPC server. Used to activate handoff-restored sessions.
    pub async fn pending_session_ids(&self) -> Vec<(SessionId, WorkspaceId)> {
        self.sessions.read().await.iter().map(|(&id, s)| (id, s.workspace_id)).collect()
    }

    /// Reconstruct a `SessionManager` from handoff state and received PTY fds.
    ///
    /// Each fd in `fds` corresponds to the session at the same index in
    /// `state.sessions`. A fresh `Term` and metadata pipeline are created for
    /// each session.
    ///
    /// Restored sessions consume [`MAX_SESSIONS`] slots exactly like freshly
    /// created ones (spec 017 US7-1) — otherwise a hot reload would reset the
    /// cap to zero used and let the successor run at twice the budget. The
    /// predecessor enforced the same cap, so an over-budget payload means a
    /// corrupt or hostile sender: the excess is refused rather than admitted,
    /// which also keeps a handoff peer from allocating up to `MAX_FDS`
    /// terminals' worth of state in this process.
    ///
    /// Restore is best-effort per session. It runs after the ACK that tells
    /// the predecessor to exit, so failing as a whole would lose every
    /// session; a session whose fd cannot be duplicated or registered is
    /// logged, its child hung up, and skipped, and the rest are kept. Callers
    /// read the surviving set back through [`Self::pending_session_ids`].
    pub fn restore_from_handoff(
        state: &HandoffState,
        fds: Vec<OwnedFd>,
        scrollback: usize,
    ) -> Self {
        Self::restore_with_defaults(state, fds, SessionDefaults::with_scrollback(scrollback))
    }

    /// [`Self::restore_from_handoff`] with everything a restored session
    /// starts from, not only its history depth. Every restored session is
    /// stamped with `defaults`, and the manager keeps them for later creates.
    pub fn restore_with_defaults(
        state: &HandoffState,
        fds: Vec<OwnedFd>,
        defaults: SessionDefaults,
    ) -> Self {
        Self::restore_within_cap(state, fds, defaults, MAX_SESSIONS)
    }

    /// [`Self::restore_from_handoff`] for a starting server.
    ///
    /// Every restored session starts from the config this process loaded, at
    /// the history depth [`crate::config::CurrentConfig::restore_scrollback_lines`]
    /// names, which is deeper than the applied one only on the startup
    /// fallback. Later creates start from the applied config itself, shell
    /// integration included.
    pub fn restore_at_startup(
        state: &HandoffState,
        fds: Vec<OwnedFd>,
        config: &crate::config::CurrentConfig,
    ) -> Self {
        let cfg = config.get();
        let defaults = SessionDefaults::from(&*cfg);
        let restored = SessionDefaults {
            scrollback_lines: usize::try_from(config.restore_scrollback_lines())
                .unwrap_or(usize::MAX),
            ..defaults.clone()
        };
        let mut manager = Self::restore_with_defaults(state, fds, restored);
        // Written in place rather than through `set_session_defaults`: this is
        // not a reload. The restored sessions keep the depth they were stamped
        // with, so the epoch they were stamped under has to stand.
        manager
            .session_defaults
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .defaults = defaults;
        manager.set_shell_integration_enabled(cfg.shell_integration_enabled);
        manager.set_program_resume_policy(cfg.program_resume.clone());
        manager
    }

    /// [`Self::restore_from_handoff`] against an explicit slot budget. Split
    /// out so the over-budget branch is reachable in a test without opening
    /// `MAX_SESSIONS + 1` PTY pairs.
    fn restore_within_cap(
        state: &HandoffState,
        fds: Vec<OwnedFd>,
        defaults: SessionDefaults,
        cap: usize,
    ) -> Self {
        let scrollback = defaults.scrollback_lines;
        // shell_integration_enabled defaults to true; callers may override via
        // set_shell_integration_enabled after construction.
        let mut sessions_map = HashMap::new();
        let slots = Arc::new(tokio::sync::Semaphore::new(cap));

        for (handoff_session, owned_fd) in state.sessions.iter().zip(fds) {
            let Ok(permit) = Arc::clone(&slots).try_acquire_owned() else {
                tracing::error!(
                    offered = state.sessions.len(),
                    max = cap,
                    "handoff carried more sessions than the cap; refusing the excess"
                );
                break;
            };
            let slot = SessionSlot { _permit: permit };
            let cols = handoff_session.cols;
            let rows = handoff_session.rows;

            // Create metadata event channel.
            let (event_tx, event_rx) = mpsc::unbounded_channel();

            // Create event listener.
            let event_listener = ScribeEventListener::new(handoff_session.session_id, event_tx);

            // Create Term config with scrollback and the same terminal
            // protocol support used by newly spawned sessions.
            let term_config = build_term_config(scrollback);

            // Create Term with the session's dimensions.
            let dimensions = TermDimensions { cols: usize::from(cols), lines: usize::from(rows) };
            let mut term = Term::new(term_config, &dimensions, event_listener);

            apply_handoff_content(handoff_session, &mut term, scrollback);

            // Wrap the received fd for async I/O. The predecessor has already
            // exited on our ACK, so a descriptor that cannot be wrapped costs
            // this one session, never the whole restore.
            let session_id = handoff_session.session_id;
            let (pty_fd, resize_fd) = match wrap_restored_master(session_id, owned_fd) {
                Ok(wrapped) => wrapped,
                Err(error) => {
                    tracing::error!(%session_id, %error, "dropping unrestorable handoff session");
                    // Its master is closed now, but copies inherited by other
                    // processes can keep the PTY open, so the hangup is
                    // explicit instead of left to the kernel.
                    crate::child_identity::hang_up_inherited_child(
                        session_id,
                        handoff_session.child_pid,
                        handoff_session.child_identity,
                    );
                    continue;
                }
            };

            // Create parsers.
            let ansi_processor = AnsiProcessor::new();
            let osc_parser = VteParser::new();

            info!(
                session_id = %handoff_session.session_id,
                workspace_id = %handoff_session.workspace_id,
                child_pid = handoff_session.child_pid,
                cols,
                rows,
                v5_replay = handoff_session.session_replay.is_some(),
                "restored session from handoff"
            );

            let managed = restored_managed_session(
                handoff_session,
                RestoredSessionParts {
                    slot,
                    defaults: defaults.clone(),
                    pty_fd,
                    resize_fd,
                    term,
                    ansi_processor,
                    osc_parser,
                    event_rx,
                },
            );

            sessions_map.insert(handoff_session.session_id, managed);
        }

        let restored = sessions_map.len();
        if restored < state.sessions.len() {
            tracing::error!(
                restored,
                offered = state.sessions.len(),
                "handoff restore was partial; the missing sessions were not carried over"
            );
        }

        Self {
            sessions: Arc::new(tokio::sync::RwLock::new(sessions_map)),
            slots,
            slot_total: cap,
            create_cap: cap,
            admission: std::sync::Mutex::new(()),
            session_defaults: std::sync::RwLock::new(CurrentDefaults { epoch: 0, defaults }),
            shell_integration_enabled: std::sync::atomic::AtomicBool::new(true),
            program_resume: std::sync::RwLock::new(ProgramResumeConfig::default()),
            resume_args_dir: server_socket_path().with_file_name("resume-args"),
        }
    }
}

/// Wrap one received PTY master for a restored session: the reader's async fd
/// plus the close-on-exec duplicate kept for resizes.
fn wrap_restored_master(
    session_id: SessionId,
    owned_fd: OwnedFd,
) -> Result<(AsyncPtyFd, OwnedFd), ScribeError> {
    let resize_fd = dup_master_cloexec(&owned_fd).map_err(|e| ScribeError::PtySpawnFailed {
        reason: format!("failed to duplicate restored PTY master fd for {session_id}: {e}"),
    })?;
    let pty_fd = AsyncPtyFd::new(owned_fd).map_err(|e| ScribeError::PtySpawnFailed {
        reason: format!("AsyncPtyFd::new failed during restore for {session_id}: {e}"),
    })?;
    Ok((pty_fd, resize_fd))
}

/// Populate a freshly-restored `Term` with the pre-handoff content.
///
/// Decompress the `SessionReplay` and feed it through `AnsiProcessor` into
/// `term`, then normalize history for a replay produced by a pre-RIS server.
/// The Term owns the content from then on, so every later attach replays it.
///
/// A payload with no replay, or one that fails to decompress, leaves the Term
/// blank: the session and its shell survive, only the pre-handoff screen is
/// lost. There is no other source to fall back to. The legacy
/// [`crate::handoff::HandoffSession::snapshot`] field is never read, because
/// no sender of an accepted handoff version populates it.
fn apply_handoff_content(
    handoff_session: &crate::handoff::HandoffSession,
    term: &mut Term<ScribeEventListener>,
    scrollback: usize,
) {
    let Some(replay) = handoff_session.session_replay.as_ref() else {
        tracing::warn!(
            session_id = %handoff_session.session_id,
            "handoff carried no replay for this session; restoring it blank"
        );
        return;
    };

    let bytes = match scribe_common::screen_replay::decompress_session_replay(replay) {
        Ok(bytes) => bytes,
        Err(e) => {
            tracing::warn!(
                session_id = %handoff_session.session_id,
                "handoff replay decompress failed; restoring the session blank: {e}"
            );
            return;
        }
    };

    let mut processor: AnsiProcessor = AnsiProcessor::new();
    processor.advance(term, &bytes);

    // N-1 handoff can carry the former ED-2 replay prefix. Normalize that
    // synthetic row while preserving the snapshot's true scrollback_rows.
    let kept = (replay.scrollback_rows as usize).min(scrollback);
    let grid = term.grid_mut();
    grid.update_history(kept);
    grid.update_history(scrollback);
}

fn session_geometry(size: Option<TerminalSize>) -> SessionGeometry {
    let init_cols = size.and_then(|s| (s.cols > 0).then_some(s.cols)).unwrap_or(DEFAULT_COLS);
    let init_rows = size.and_then(|s| (s.rows > 0).then_some(s.rows)).unwrap_or(DEFAULT_ROWS);
    let cell_width = size.and_then(|s| (s.cell_width > 0).then_some(s.cell_width)).unwrap_or(1);
    let cell_height = size.and_then(|s| (s.cell_height > 0).then_some(s.cell_height)).unwrap_or(1);
    let dimensions = TermDimensions { cols: usize::from(init_cols), lines: usize::from(init_rows) };
    let window_size =
        WindowSize { num_lines: init_rows, num_cols: init_cols, cell_width, cell_height };

    SessionGeometry { dimensions, window_size, cell_width, cell_height }
}

/// The env-persistence half of a launch, resolved from one config read.
///
/// `restore_file` is `Some` only when the launch named an envelope that
/// decrypted; `persistence_enabled` is what the shells' gate var carries.
/// The two travel together so they cannot disagree about one spawn.
#[derive(Clone, Copy)]
struct EnvLaunchContext<'a> {
    restore_file: Option<&'a std::path::Path>,
    persistence_enabled: bool,
    integration_enabled: bool,
    /// Both the applied policy and the file must still allow this command.
    resume_policy: &'a ProgramResumeConfig,
    config: &'a crate::config::CurrentConfig,
}

/// Inputs to [`build_pty_options`]. Grouped into a struct so the call site
/// stays under Clippy's `too_many_arguments` threshold and remains readable
/// alongside the other prepared-launch fields.
struct PtyOptionsBuild<'a> {
    session_id: SessionId,
    shell: Option<alacritty_terminal::tty::Shell>,
    cwd: Option<std::path::PathBuf>,
    shell_kind: ShellKind,
    env: EnvLaunchContext<'a>,
    kitty_window_id: bool,
    resume_token: Option<&'a str>,
    resume_args_file: Option<&'a Path>,
}

fn build_pty_options(opts: PtyOptionsBuild<'_>) -> PtyOptions {
    let PtyOptionsBuild {
        session_id,
        shell,
        cwd,
        shell_kind,
        env: EnvLaunchContext { restore_file, persistence_enabled, integration_enabled, .. },
        kitty_window_id,
        resume_token,
        resume_args_file,
    } = opts;
    let mut env = HashMap::from([
        ("TERM".to_owned(), "xterm-256color".to_owned()),
        ("COLORTERM".to_owned(), "truecolor".to_owned()),
        ("TERM_PROGRAM".to_owned(), "Scribe".to_owned()),
        ("TERM_PROGRAM_VERSION".to_owned(), env!("CARGO_PKG_VERSION").to_owned()),
        // Hook channel discovery — see specs/003-ai-hook-channel/contracts/env-vars.md.
        // Both vars MUST be set together; absence of either signals "not under
        // Scribe" to `scribe-hook-helper`, which then exits 0 silently.
        ("SCRIBE_HOOK_SOCK".to_owned(), server_socket_path().to_string_lossy().into_owned()),
        ("SCRIBE_SESSION_ID".to_owned(), session_id.to_full_string()),
    ]);
    // launchd starts the server with PATH=/usr/bin:/bin:/usr/sbin:/sbin, so
    // without a floor every PTY session would miss Homebrew — /opt/homebrew/bin
    // (Apple Silicon) and /usr/local/bin (Intel) are added by `brew shellenv`
    // in the user's login profile, never by /etc/paths. This is the single env
    // funnel for all session types (plain, AI, SSH-local), so normalizing here
    // covers every shell, including fish/nushell/powershell which have no
    // login-profile emulation in their integration scripts.
    #[cfg(target_os = "macos")]
    {
        let executable = std::env::current_exe().ok();
        let bundle_bin = executable.as_deref().and_then(macos_bundle_bin_dir);
        env.insert(
            "PATH".to_owned(),
            path_with_macos_bundle_bin(std::env::var("PATH").ok().as_deref(), bundle_bin),
        );
    }
    // Packaged layouts do not put `scribe-hook-helper` on `PATH`, so hand the
    // shells and the `ai-hook-*.sh` adapters an absolute path when we can
    // resolve one. Injected unconditionally: AI hooks run even with shell
    // integration disabled. Absence leaves the scripts on their PATH fallback.
    if let Some(helper) = shell_integration::find_hook_helper() {
        env.insert("SCRIBE_HOOK_HELPER".to_owned(), helper.to_string_lossy().into_owned());
    }

    // Always set, and empty without a token: a pane must never inherit the
    // token of a terminal this server was itself started in.
    env.insert(
        crate::program_resume::TOKEN_ENV.to_owned(),
        resume_token.unwrap_or_default().to_owned(),
    );

    // Codex checks `KITTY_WINDOW_ID` instead of probing. Keep that
    // compatibility marker out of ordinary PTYs, where applications such as
    // Yazi correctly treat it as terminal identity and skip capability probes.
    if kitty_window_id {
        env.insert("KITTY_WINDOW_ID".to_owned(), "1".to_owned());
    }

    // Spawn-time persistence gate. With the feature off the server drops
    // every `EnvChanged` at the ingress gate, so the shells' baseline
    // snapshot, per-prompt snapshot/diff, and helper fork are pure waste;
    // the scripts skip all of it when this reads `0`. The value is fixed at
    // spawn because no server-to-running-shell channel exists — a live
    // config flip binds newly started shells only, which is the documented
    // "restart or re-init required" semantic in both directions.
    env.insert(
        "SCRIBE_ENV_PERSIST".to_owned(),
        if persistence_enabled { "1" } else { "0" }.to_owned(),
    );

    if integration_enabled {
        inject_shell_integration_env(shell_kind, &mut env);
    }

    // Per specs/006-persist-terminal-env/contracts/hook-event-additions.md, when
    // the spawn is restore-driven and an envelope decrypted successfully, point
    // the shell at the per-spawn temp file consumed after login/rc processing.
    // Plain shells and AI bash use integration; AI zsh/fish use the server-built
    // preamble. Shell kinds with no consumer are filtered before staging.
    if let Some(path) = restore_file {
        env.insert("SCRIBE_RESTORE_ENV_DELTA_FILE".to_owned(), path.to_string_lossy().into_owned());
    }
    if let Some(path) = resume_args_file {
        env.insert("SCRIBE_RESUME_ARGS_FILE".to_owned(), path.to_string_lossy().into_owned());
    }

    PtyOptions {
        shell,
        env,
        working_directory: cwd.filter(|p| p.is_dir()).or_else(dirs::home_dir),
        ..PtyOptions::default()
    }
}

fn codex_kitty_window_id(ai_launch: Option<&AiLaunchSpec>, images_enabled: bool) -> bool {
    images_enabled && ai_launch.is_some_and(|launch| launch.provider == AiProvider::CodexCode)
}

/// Return a PATH guaranteed to contain the macOS baseline directories.
///
/// Missing Homebrew prefixes (`/opt/homebrew/bin`, `/usr/local/bin`) are
/// prepended ahead of the inherited entries, matching `brew shellenv`
/// semantics; missing system directories are appended. Non-empty inherited
/// entries keep their order and are never duplicated, so the function is
/// idempotent. Empty entries (POSIX implicit-cwd, e.g. `::` or a leading
/// or trailing `:`) are deliberately dropped as a safety measure.
///
/// Compiled on every platform (macOS call site aside) so the unit tests
/// run everywhere.
#[cfg(any(target_os = "macos", test))]
fn path_with_macos_baseline(inherited: Option<&str>) -> String {
    const HOMEBREW_PREFIXES: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];
    const SYSTEM_DIRS: [&str; 4] = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"];

    let existing: Vec<&str> =
        inherited.unwrap_or_default().split(':').filter(|entry| !entry.is_empty()).collect();
    let mut entries: Vec<&str> =
        HOMEBREW_PREFIXES.iter().copied().filter(|prefix| !existing.contains(prefix)).collect();
    entries.extend(&existing);
    entries.extend(SYSTEM_DIRS.iter().copied().filter(|dir| !existing.contains(dir)));
    entries.join(":")
}

/// Prepend the installed app bundle's executable directory to the normal macOS
/// pane PATH so `scribe` is available inside Scribe panes.
#[cfg(any(target_os = "macos", test))]
fn path_with_macos_bundle_bin(inherited: Option<&str>, bundle_bin: Option<&Path>) -> String {
    let baseline = path_with_macos_baseline(inherited);
    let Some(bundle_bin) = bundle_bin.and_then(Path::to_str).filter(|entry| !entry.is_empty())
    else {
        return baseline;
    };

    std::iter::once(bundle_bin)
        .chain(baseline.split(':').filter(|entry| *entry != bundle_bin))
        .collect::<Vec<_>>()
        .join(":")
}

#[cfg(any(target_os = "macos", test))]
fn macos_bundle_bin_dir(executable: &Path) -> Option<&Path> {
    let macos_dir = executable.parent()?;
    let contents_dir = macos_dir.parent()?;
    let app_dir = contents_dir.parent()?;

    (macos_dir.file_name()?.to_str() == Some("MacOS")
        && contents_dir.file_name()?.to_str() == Some("Contents")
        && app_dir.extension().and_then(|extension| extension.to_str()) == Some("app"))
    .then_some(macos_dir)
}

fn session_integration_script(kind: ShellKind, integration_enabled: bool) -> Option<String> {
    if !integration_enabled {
        return None;
    }

    shell_integration::find_scripts_dir()
        .and_then(|dir| shell_integration::integration_script_path(kind, &dir))
        .and_then(|path| path.to_str().map(String::from))
}

/// The shell a launch will spawn, resolved once up front.
///
/// `create_session` needs the kind before it renders the cold-restart
/// restore file — that file's syntax and extension are shell-specific —
/// so detection cannot stay inside `prepare_session_launch`. It is also the
/// launch's only `detect_shell` call: the startup-script and integration-env
/// paths both take this kind instead of re-deriving it from the binary path.
struct ResolvedShell {
    binary: String,
    kind: ShellKind,
}

impl ResolvedShell {
    fn for_request(command: Option<&[String]>) -> Self {
        let binary = shell_binary_str(command);
        let kind = shell_integration::detect_shell(&binary);
        if kind == ShellKind::Unknown {
            tracing::debug!(shell = %binary, "unknown shell, skipping integration env");
        }
        Self { binary, kind }
    }
}

/// Extract the shell binary string from an optional command slice, falling
/// back to `$SHELL`, then the account login shell, then `"sh"`.
fn shell_binary_str(command: Option<&[String]>) -> String {
    command
        .and_then(|parts| parts.first())
        .cloned()
        .unwrap_or_else(scribe_common::shell::default_shell_program)
}

fn command_ai_provider_hint(command: Option<&[String]>) -> Option<AiProvider> {
    let parts = command?;
    AiProvider::all()
        .iter()
        .copied()
        .find(|provider| command_mentions_binary(parts, provider.binary_name()))
}

fn command_mentions_binary(parts: &[String], binary_name: &str) -> bool {
    parts.iter().any(|part| {
        if path_basename_eq(part, binary_name) {
            return true;
        }
        part.split_whitespace()
            .any(|token| path_basename_eq(token.trim_matches('\'').trim_matches('"'), binary_name))
    })
}

fn path_basename_eq(candidate: &str, expected: &str) -> bool {
    Path::new(candidate).file_name().and_then(|name| name.to_str()) == Some(expected)
}

/// Build the `Shell` for a plain or legacy-command PTY.
///
/// When `command` is `None` (use the user's default shell) and the detected
/// shell is bash with shell integration enabled, we pass `--rcfile <script>`
/// so bash reads the integration script instead of `~/.bashrc` (the script
/// itself sources `~/.bashrc`).  We avoid `--posix` because POSIX mode
/// corrupts the history subsystem — even after `set +o posix`, `history -r`
/// only loads a handful of entries instead of the full `$HISTFILE`. For other
/// shells we still spawn the resolved default shell explicitly so GUI-launched
/// apps do not silently fall back to the server process environment's `SHELL`.
fn build_shell(
    shell_binary: &str,
    command: Option<Vec<String>>,
    kind: shell_integration::ShellKind,
    integration_script: Option<&str>,
) -> Option<(String, Vec<String>)> {
    let Some(parts) = command else {
        let args = match kind {
            shell_integration::ShellKind::Bash => integration_script
                .map_or_else(Vec::new, |script| vec!["--rcfile".to_owned(), script.to_owned()]),
            shell_integration::ShellKind::PowerShell => {
                integration_script.map_or_else(Vec::new, |script| {
                    vec![
                        String::from("-NoLogo"),
                        String::from("-NoExit"),
                        String::from("-File"),
                        script.to_owned(),
                    ]
                })
            }
            // These shells rely on environment-based startup hooks, but we
            // still spawn the resolved shell binary explicitly.
            shell_integration::ShellKind::Zsh
            | shell_integration::ShellKind::Fish
            | shell_integration::ShellKind::Nushell
            | shell_integration::ShellKind::Unknown => Vec::new(),
        };
        return Some((shell_binary.to_owned(), args));
    };

    let mut iter = parts.into_iter();
    let program = iter.next()?;
    let mut args: Vec<String> = iter.collect();
    match kind {
        shell_integration::ShellKind::PowerShell => {
            if let Some(script) = integration_script.filter(|_| args.is_empty()) {
                args.splice(
                    0..0,
                    [
                        String::from("-NoLogo"),
                        String::from("-NoExit"),
                        String::from("-File"),
                        script.to_owned(),
                    ],
                );
            }
        }
        shell_integration::ShellKind::Bash
        | shell_integration::ShellKind::Zsh
        | shell_integration::ShellKind::Fish
        | shell_integration::ShellKind::Nushell
        | shell_integration::ShellKind::Unknown => {}
    }
    Some((program, args))
}

/// The PTY shell for a launch, with or without a trailing provider command.
///
/// An AI tab is deliberately not its own session class, and neither is a
/// launch-only tool tab: each is the ordinary [`build_shell`] invocation —
/// same binary, same integration attachment, same startup files — with a
/// command appended that runs the tool. The shell reads the user's rc exactly
/// as every other tab does, so such a tab can never resolve a different `PATH`
/// than the tab beside it.
fn build_launch_shell(
    shell_binary: &str,
    command: Option<Vec<String>>,
    kind: ShellKind,
    integration_script: Option<&str>,
    exec_command: Option<&str>,
) -> Option<(String, Vec<String>)> {
    let Some(exec) = exec_command else {
        return build_shell(shell_binary, command, kind, integration_script);
    };
    // PowerShell runs the tool through `-Command`, which is exclusive with
    // the `-File` integration attachment and has to be the final argument, so
    // such a launch drops the script rather than ship an argv where one flag
    // eats another. Every other shell keeps its attachment.
    let script = integration_script.filter(|_| kind != ShellKind::PowerShell);
    let (program, mut args) = build_shell(shell_binary, command, kind, script)?;
    args.extend(tool_exec_args(kind, exec));
    Some((program, args))
}

/// The command a launch runs after its shell's startup files, if any.
///
/// Structured AI intent wins over a launch-only tool: a request never carries
/// both, and preferring AI keeps the provider's resume argv authoritative.
fn launch_exec_command(
    kind: ShellKind,
    ai_launch: Option<&AiLaunchSpec>,
    shell_tool: Option<ShellTool>,
) -> Option<String> {
    if let Some(launch) = ai_launch {
        return Some(ai_exec_command(kind, launch));
    }
    shell_tool.map(|tool| shell_command_with_exit(kind, tool.binary_name()))
}

/// Trailing argv that runs the provider command after shell startup.
///
/// Providers stay in command position for shell wrapper resolution, then the
/// shell exits with the provider status instead of leaving a stray prompt.
fn tool_exec_args(kind: ShellKind, exec: &str) -> Vec<String> {
    match kind {
        // `nu -c` reads no startup file and no integration, whatever it is
        // combined with; `-e` runs its text after the same ones a plain tab
        // reads, the restored environment included.
        ShellKind::Nushell => vec![String::from("-e"), exec.to_owned()],
        // Zsh and fish schedule their restore-delta apply for the first
        // `precmd` so it lands after the user's rc; such a tab runs its
        // provider before any prompt, so that consumer never runs and both the
        // delta and its temp file would be left behind. The `-c` command is the
        // only point after user rc and before the provider, so it consumes the
        // file itself. Bash needs no equivalent — `scribe.bash` applies the
        // delta inline while it is being sourced, which is already post-rc.
        ShellKind::Zsh => vec![
            String::from("-ic"),
            format!(
                "[ -n \"${{SCRIBE_RESTORE_ENV_DELTA_FILE:-}}\" ] && [ -f \"$SCRIBE_RESTORE_ENV_DELTA_FILE\" ] && . \"$SCRIBE_RESTORE_ENV_DELTA_FILE\" && \\command rm -f \"$SCRIBE_RESTORE_ENV_DELTA_FILE\"; unset SCRIBE_RESTORE_ENV_DELTA_FILE; {exec}"
            ),
        ],
        ShellKind::Fish => vec![
            String::from("-ic"),
            format!(
                "if test -n \"$SCRIBE_RESTORE_ENV_DELTA_FILE\"; and test -f \"$SCRIBE_RESTORE_ENV_DELTA_FILE\"; source \"$SCRIBE_RESTORE_ENV_DELTA_FILE\"; command rm -f \"$SCRIBE_RESTORE_ENV_DELTA_FILE\"; end; set -e SCRIBE_RESTORE_ENV_DELTA_FILE; {exec}"
            ),
        ],
        // PowerShell has neither `-i` nor `exec`. `-Command` is the tool's
        // only job and pwsh exits when it returns, so the tab still ends with
        // the CLI without an exec to replace the process. The integration
        // script cannot ride beside it, so this applies the delta in its place.
        ShellKind::PowerShell => vec![
            String::from("-NoLogo"),
            String::from("-Command"),
            format!(
                "if ($env:SCRIBE_RESTORE_ENV_DELTA_FILE) {{ try {{ . $env:SCRIBE_RESTORE_ENV_DELTA_FILE }} catch {{ }}; try {{ [IO.File]::Delete($env:SCRIBE_RESTORE_ENV_DELTA_FILE) }} catch {{ }}; $env:SCRIBE_RESTORE_ENV_DELTA_FILE = $null }}; {exec}"
            ),
        ],
        // An unknown shell is most likely POSIX-family; `-ic` is the portable
        // guess and is what `sh` itself accepts.
        ShellKind::Bash | ShellKind::Unknown => vec![String::from("-ic"), exec.to_owned()],
    }
}

/// What a spawn does about Program Resume: whether the pane gets a token, and
/// whether the command a cold-restart replay asked for is run. The path is the
/// staged argv of that command, for a shell that reads it from a file.
fn new_program_resume(
    session_id: SessionId,
    request: &SessionLaunchRequest,
    shell: &ResolvedShell,
    env: EnvLaunchContext<'_>,
    args_dir: &Path,
) -> (ProgramResumeState, Option<std::path::PathBuf>) {
    let policy = env.resume_policy;
    // Whether the user's own shell can be handed a command as data. A pane
    // running a custom command is still resumed through that shell.
    let resume_shell = match request.command {
        Some(_) => shell_integration::detect_shell(&shell_binary_str(None)),
        None => shell.kind,
    };
    let supported = policy.enabled && resume_exec(resume_shell).is_some();
    let mut args_file = None;
    let launched = request.resume_program.as_deref().cloned().filter(|program| {
        let mut runnable = supported
            && policy.trusts(&program.argv)
            && program.cwd.as_deref().is_none_or(Path::is_dir)
            && env.config.file_allows_resume(&program.argv);
        if runnable && reads_resume_args_file(resume_shell) {
            args_file = stage_resume_args(args_dir, session_id, &program.argv);
            runnable = args_file.is_some();
        }
        if !runnable {
            info!(%session_id, "resume command not run; starting a plain shell");
        }
        runnable
    });
    (ProgramResumeState::new(supported.then(new_token), launched), args_file)
}

/// Whether a shell takes no arguments behind its command text, and so reads
/// the resume command from the file `SCRIBE_RESUME_ARGS_FILE` names.
fn reads_resume_args_file(kind: ShellKind) -> bool {
    matches!(kind, ShellKind::Nushell | ShellKind::PowerShell)
}

/// How long an unread resume command is kept. A startup file may wait for an
/// answer before the shell gets to it, and one that is gone ends the tab.
const RESUME_ARGS_GRACE: std::time::Duration = std::time::Duration::from_hours(24);

/// Write a resume command as JSON to a private file its shell reads once and
/// removes. `None` when that fails, and the command is then not run.
fn stage_resume_args(
    dir: &Path,
    session_id: SessionId,
    argv: &[String],
) -> Option<std::path::PathBuf> {
    let file_name = format!("{}.json", session_id.to_full_string());
    serde_json::to_string(argv)
        .map_err(std::io::Error::from)
        .and_then(|body| stage_private_file(dir, &file_name, &body, RESUME_ARGS_GRACE))
        .inspect_err(|error| tracing::warn!(%session_id, %error, "write resume args file failed"))
        .ok()
}

/// The fixed command text that runs a resume command handed to the shell as
/// data, and the `$0` that has to precede that data where it is positional, or
/// `None` for a shell that cannot take a command as data.
///
/// The text never contains any part of the command: an argument such as
/// `$(reboot)` stays text. Each form runs the program found on `PATH`, not a
/// function, alias, or builtin of the same name, and ends the tab with it.
fn resume_exec(kind: ShellKind) -> Option<(&'static str, Option<&'static str>)> {
    match kind {
        ShellKind::Bash => Some(("\\exec \"$@\"", Some("scribe-resume"))),
        // zsh's `exec` would run a function or builtin; `command` does not.
        ShellKind::Zsh => Some(("\\command \"$@\"; \\exit $?", Some("scribe-resume"))),
        ShellKind::Fish => Some(("command $argv; exit $status", None)),
        // `^cat` and `^rm` because users alias `open` and `rm`.
        ShellKind::Nushell => Some((
            "let argv = (^cat $env.SCRIBE_RESUME_ARGS_FILE | from json); \
             ^rm -f $env.SCRIBE_RESUME_ARGS_FILE; hide-env SCRIBE_RESUME_ARGS_FILE; \
             run-external ...$argv",
            None,
        )),
        // `&` would expand `*` and `~` in an argument, so the process is
        // started directly. .NET would search the current directory for a bare
        // name, so PowerShell resolves it; unlike `Get-Command` this lookup
        // takes no wildcards. `ConvertFrom-Json` would turn dates into objects.
        ShellKind::PowerShell => Some((
            "$ErrorActionPreference = 'Stop'; \
             $argv = [Text.Json.JsonSerializer]::Deserialize(\
             [IO.File]::ReadAllText($env:SCRIBE_RESUME_ARGS_FILE), [string[]]); \
             [IO.File]::Delete($env:SCRIBE_RESUME_ARGS_FILE); \
             $env:SCRIBE_RESUME_ARGS_FILE = $null; \
             $program = $ExecutionContext.InvokeCommand.GetCommand($argv[0], 'Application'); \
             if (!$program) { throw \"$($argv[0]): command not found\" }; \
             $start = [Diagnostics.ProcessStartInfo]::new($program.Path); \
             $start.UseShellExecute = $false; \
             for ($i = 1; $i -lt $argv.Count; $i++) { $start.ArgumentList.Add($argv[$i]) }; \
             $process = [Diagnostics.Process]::Start($start); \
             $process.WaitForExit(); exit $process.ExitCode",
            None,
        )),
        // Its syntax would be a guess, and a wrong one would close the tab.
        ShellKind::Unknown => None,
    }
}

/// Trailing argv that runs `program` after shell startup.
fn resume_exec_args(kind: ShellKind, program: &ResumeProgram) -> Option<Vec<String>> {
    let (exec, name) = resume_exec(kind)?;
    let mut args = match kind {
        ShellKind::Nushell => tool_exec_args(kind, &shell_command_with_exit(kind, exec)),
        _ => tool_exec_args(kind, exec),
    };
    if !reads_resume_args_file(kind) {
        args.extend(name.map(str::to_owned));
        args.extend(program.argv.iter().cloned());
    }
    Some(args)
}

/// Run a command through the shell, then terminate with its status.
///
/// Pi must occupy command position so shell functions and aliases loaded by
/// startup files resolve before the external binary. PowerShell exits when its
/// `-Command` returns, so it needs no explicit exit form. Nushell raises a
/// failing status as an error, and any error behind `-e` would leave a prompt,
/// so `catch` ends the tab with that status.
fn shell_command_with_exit(kind: ShellKind, command: &str) -> String {
    match kind {
        ShellKind::Fish => format!("{command}; exit $status"),
        ShellKind::Nushell => format!(
            "try {{ {command} }} catch {{|error| \
             if $error.exit_code? == null {{ print --stderr $error.rendered }}; \
             exit ($error.exit_code? | default 1) }}; exit 0"
        ),
        ShellKind::PowerShell => command.to_owned(),
        ShellKind::Bash | ShellKind::Zsh | ShellKind::Unknown => format!("{command}; exit $?"),
    }
}

fn ai_exec_command(kind: ShellKind, launch: &AiLaunchSpec) -> String {
    let mut command = launch.provider.binary_name().to_owned();
    // Pi's resume flag takes the session file as its value, so a Pi resume
    // that names none is a fresh launch rather than a dangling `--session`.
    let resumable = launch.provider != AiProvider::Pi || launch.conversation_id.is_some();
    if resumable && launch.resume_mode == AiResumeMode::Resume {
        for arg in launch.provider.resume_args() {
            command.push(' ');
            command.push_str(arg);
        }
        if let Some(conversation_id) = launch.conversation_id.as_deref() {
            command.push(' ');
            command.push_str(&shell_single_quote(kind, conversation_id));
        }
    }
    shell_command_with_exit(kind, &command)
}

/// Quote one argument in the command language spoken by the resolved shell.
fn shell_single_quote(kind: ShellKind, value: &str) -> String {
    match kind {
        ShellKind::Fish => format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'")),
        ShellKind::Nushell => nushell_single_quote(value),
        ShellKind::PowerShell => format!("'{}'", value.replace('\'', "''")),
        ShellKind::Bash | ShellKind::Zsh | ShellKind::Unknown => {
            format!("'{}'", value.replace('\'', "'\"'\"'"))
        }
    }
}

fn nushell_single_quote(value: &str) -> String {
    if !value.contains('\'') {
        return format!("'{value}'");
    }

    for hashes in 1..=8 {
        let marker = "#".repeat(hashes);
        if !value.contains(&format!("'{marker}")) {
            return format!("r{marker}'{value}'{marker}");
        }
    }

    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Inject shell integration environment variables when a scripts directory
/// is available. Modifies `env` in place.
fn inject_shell_integration_env(kind: ShellKind, env: &mut HashMap<String, String>) {
    let Some(scripts_dir) = shell_integration::find_scripts_dir() else { return };
    let extra = shell_integration::build_env(kind, &scripts_dir);
    env.extend(extra);
}

/// Create a `ScreenSnapshot` from a locked `Term`.
///
/// Iterates the visible grid (`screen_lines` x columns) and converts each
/// `alacritty_terminal` cell into our `ScreenCell` wire type.  Also captures
/// scrollback history so the client can restore it on reconnect.
pub fn snapshot_term(term: &Term<ScribeEventListener>) -> ScreenSnapshot {
    let grid = term.grid();
    let cols = grid.columns();
    let rows = grid.screen_lines();

    // --- visible grid ---
    let mut cells = Vec::with_capacity(cols * rows);

    for line_idx in 0..rows {
        let line = snapshot_line(line_idx);
        let row = &grid[line];
        for col_idx in 0..cols {
            let cell = &row[Column(col_idx)];
            cells.push(convert_cell(cell));
        }
    }

    let cursor_point = grid.cursor.point;
    let cursor_style = term.cursor_style();
    let mode = term.mode();
    let cursor_visible = mode.contains(alacritty_terminal::term::TermMode::SHOW_CURSOR);
    let alt_screen = mode.contains(alacritty_terminal::term::TermMode::ALT_SCREEN);

    // --- scrollback history ---
    // Skip scrollback for alt screen: the alt grid's history is not meaningful
    // user content — it is a resize artifact from Grid::shrink_lines rotations
    // that Term::resize does not clamp.  Alt screen apps (vim, Claude Code)
    // redraw their own UI on reconnect anyway.
    let (scrollback, history) = if alt_screen {
        (Vec::new(), 0)
    } else {
        // Line(-1) is the most recent scrollback line (just above visible area),
        // Line(-history_size) is the oldest.  We iterate oldest-first so the
        // client can feed them in chronological order.
        let history = grid.history_size();
        let mut scrollback = Vec::with_capacity(cols * history);

        for i in (1..=history).rev() {
            let line = scrollback_line(i);
            let row = &grid[line];
            for col_idx in 0..cols {
                let cell = &row[Column(col_idx)];
                scrollback.push(convert_cell(cell));
            }
        }

        (scrollback, history)
    };

    let restore_modes = active_dec_modes(*mode);
    tracing::debug!(
        cols,
        rows,
        alt_screen,
        scrollback_rows = history,
        ?restore_modes,
        "snapshot_term captured"
    );

    ScreenSnapshot {
        cells,
        cols: snapshot_u16(cols),
        rows: snapshot_u16(rows),
        cursor_col: snapshot_u16(cursor_point.column.0),
        cursor_row: nonnegative_u16(cursor_point.line.0),
        cursor_style: convert_cursor_style(cursor_style),
        cursor_visible,
        alt_screen,
        // Capture the DEC private modes so the client can re-emit them on
        // reattach; otherwise a restored vim/tmux/Claude-Code session silently
        // loses mouse reporting, bracketed paste, focus reporting, and app
        // cursor/keypad.
        active_dec_modes: restore_modes,
        scrollback,
        scrollback_rows: snapshot_u32(history),
    }
}

/// Map the enabled DEC private modes from a `Term`'s mode flags into the
/// wire-side [`DecPrivateMode`] list restored on reattach.
fn active_dec_modes(mode: alacritty_terminal::term::TermMode) -> Vec<DecPrivateMode> {
    use DecPrivateMode as M;
    use alacritty_terminal::term::TermMode;
    [
        (TermMode::MOUSE_REPORT_CLICK, M::MouseReportClick),
        (TermMode::MOUSE_DRAG, M::MouseButtonEvent),
        (TermMode::MOUSE_MOTION, M::MouseAnyMotion),
        (TermMode::SGR_MOUSE, M::SgrMouse),
        (TermMode::UTF8_MOUSE, M::Utf8Mouse),
        (TermMode::ALTERNATE_SCROLL, M::AlternateScroll),
        (TermMode::BRACKETED_PASTE, M::BracketedPaste),
        (TermMode::FOCUS_IN_OUT, M::FocusEvent),
        (TermMode::APP_CURSOR, M::AppCursor),
        (TermMode::APP_KEYPAD, M::AppKeypad),
    ]
    .into_iter()
    .filter(|(f, _)| mode.contains(*f))
    .map(|(_, m)| m)
    .collect()
}

/// Convert an `alacritty_terminal` `Cell` to our `ScreenCell` wire type.
pub fn convert_cell(cell: &alacritty_terminal::term::cell::Cell) -> ScreenCell {
    ScreenCell {
        c: cell.c,
        fg: convert_color(cell.fg),
        bg: convert_color(cell.bg),
        flags: convert_flags(cell.flags),
    }
}

/// Convert an `alacritty_terminal` `Color` to our `ScreenColor`.
pub fn convert_color(color: alacritty_terminal::vte::ansi::Color) -> ScreenColor {
    match color {
        alacritty_terminal::vte::ansi::Color::Named(named) => {
            ScreenColor::Named(convert_named_color(named))
        }
        alacritty_terminal::vte::ansi::Color::Indexed(idx) => ScreenColor::Indexed(idx),
        alacritty_terminal::vte::ansi::Color::Spec(rgb) => {
            ScreenColor::Rgb { r: rgb.r, g: rgb.g, b: rgb.b }
        }
    }
}

/// Convert `alacritty_terminal` cell `Flags` to our `CellFlags`.
pub fn convert_flags(flags: CellFlags) -> ScreenCellFlags {
    ScreenCellFlags {
        emphasis: scribe_common::screen::CellEmphasisFlags {
            weight: scribe_common::screen::CellWeightFlags {
                bold: flags.contains(CellFlags::BOLD),
                dim: flags.contains(CellFlags::DIM),
            },
            italic: flags.contains(CellFlags::ITALIC),
        },
        decoration: scribe_common::screen::CellDecorationFlags {
            underline: flags.intersects(CellFlags::ALL_UNDERLINES),
            strikethrough: flags.contains(CellFlags::STRIKEOUT),
            underline_style: convert_underline_style(flags),
        },
        presentation: scribe_common::screen::CellPresentationFlags {
            inverse: flags.contains(CellFlags::INVERSE),
            hidden: flags.contains(CellFlags::HIDDEN),
        },
        layout: scribe_common::screen::CellLayoutFlags {
            wide: flags.contains(CellFlags::WIDE_CHAR),
            wrap: flags.contains(CellFlags::WRAPLINE),
        },
    }
}

/// Which of alacritty's five underline flags a cell carries.
///
/// The flags are mutually exclusive in practice, but the order here decides
/// what a hand-built cell with several of them replays as.
fn convert_underline_style(flags: CellFlags) -> scribe_common::screen::UnderlineStyle {
    use scribe_common::screen::UnderlineStyle;
    if flags.contains(CellFlags::DOUBLE_UNDERLINE) {
        UnderlineStyle::Double
    } else if flags.contains(CellFlags::UNDERCURL) {
        UnderlineStyle::Curly
    } else if flags.contains(CellFlags::DOTTED_UNDERLINE) {
        UnderlineStyle::Dotted
    } else if flags.contains(CellFlags::DASHED_UNDERLINE) {
        UnderlineStyle::Dashed
    } else {
        UnderlineStyle::Single
    }
}

/// Convert `alacritty_terminal` `CursorStyle` to our `CursorStyle`.
pub fn convert_cursor_style(
    style: alacritty_terminal::vte::ansi::CursorStyle,
) -> ScreenCursorStyle {
    match style.shape {
        alacritty_terminal::vte::ansi::CursorShape::Underline => ScreenCursorStyle::Underline,
        alacritty_terminal::vte::ansi::CursorShape::Beam => ScreenCursorStyle::Beam,
        alacritty_terminal::vte::ansi::CursorShape::HollowBlock => ScreenCursorStyle::HollowBlock,
        // Block, Hidden, and any future variants all map to Block.
        _ => ScreenCursorStyle::Block,
    }
}

#[cfg(test)]
mod tests_session_cap {
    use crate::handoff::{HandoffSession, HandoffState};
    use std::os::fd::OwnedFd;
    use std::sync::Arc;

    use scribe_common::error::ScribeError;
    use scribe_common::ids::{SessionId, WorkspaceId};

    use super::{MAX_SESSIONS, SessionDefaults, SessionManager, SessionSlot};

    /// Build a handoff payload of `count` sessions, each backed by a real PTY
    /// pair. The slave fds are returned so the caller keeps them open for the
    /// duration of the test.
    fn handoff_state(count: usize) -> (HandoffState, Vec<OwnedFd>, Vec<OwnedFd>) {
        let mut sessions = Vec::with_capacity(count);
        let mut masters = Vec::with_capacity(count);
        let mut slaves = Vec::with_capacity(count);

        for _ in 0..count {
            let pty = nix::pty::openpty(None, None).expect("openpty");
            sessions.push(HandoffSession {
                shell_name: String::from("zsh"),
                ..HandoffSession::minimal(SessionId::new(), WorkspaceId::new())
            });
            masters.push(pty.master);
            slaves.push(pty.slave);
        }

        let state = HandoffState {
            version: 5,
            sessions,
            workspaces: vec![],
            workspace_tree: None,
            windows: vec![],
            ci_windows: vec![],
            transfer_ledger: vec![],
        };
        (state, masters, slaves)
    }

    /// Park a reservation on `barrier` so every task in the storm contends for
    /// the same instant.
    fn spawn_reservation(
        manager: Arc<SessionManager>,
        barrier: Arc<tokio::sync::Barrier>,
    ) -> tokio::task::JoinHandle<Result<SessionSlot, ScribeError>> {
        tokio::spawn(async move {
            barrier.wait().await;
            manager.reserve_session_slot()
        })
    }

    fn is_cap_error(outcome: &Result<SessionSlot, ScribeError>) -> bool {
        matches!(outcome, Err(ScribeError::SessionLimitReached { limit }) if *limit == MAX_SESSIONS)
    }

    /// The reservation storm: `2 * MAX_SESSIONS` tasks released simultaneously
    /// must admit exactly `MAX_SESSIONS` of them, and every loser must get the
    /// typed cap error. A check-then-act cap would instead let an arbitrary
    /// number of them all observe "under the limit" before any of them
    /// recorded a session.
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn concurrent_creates_stop_exactly_at_the_session_cap() {
        let manager = Arc::new(SessionManager::with_scrollback(100));
        let storm = MAX_SESSIONS * 2;
        let barrier = Arc::new(tokio::sync::Barrier::new(storm));

        let tasks: Vec<_> = (0..storm)
            .map(|_| spawn_reservation(Arc::clone(&manager), Arc::clone(&barrier)))
            .collect();

        let mut outcomes = Vec::with_capacity(storm);
        for task in tasks {
            outcomes.push(task.await.expect("reservation task"));
        }

        let refused = outcomes.iter().filter(|outcome| is_cap_error(outcome)).count();
        let mut admitted: Vec<_> = outcomes.into_iter().flatten().collect();

        assert_eq!(admitted.len(), MAX_SESSIONS);
        assert_eq!(refused, storm - MAX_SESSIONS, "every refusal must be the typed cap error");
        assert!(manager.reserve_session_slot().is_err(), "cap must stay closed while full");

        // Ending one session hands its slot straight back to the next create.
        admitted.pop();
        manager.reserve_session_slot().expect("slot freed by the ended session");
    }

    /// Handoff-restored sessions occupy cap slots too: a successor that
    /// restored `n` sessions may admit only `MAX_SESSIONS - n` new ones, so a
    /// hot reload cannot silently double the live-session budget.
    #[tokio::test]
    async fn handoff_restored_sessions_occupy_cap_slots() {
        const RESTORED: usize = 3;
        let (state, masters, _slaves) = handoff_state(RESTORED);
        let manager = SessionManager::restore_from_handoff(&state, masters, 100);
        assert_eq!(manager.pending_session_ids().await.len(), RESTORED);

        // Bound, not discarded: a dropped `SessionSlot` returns its permit, so
        // the remaining budget only shrinks while the reservations are held.
        let _held: Vec<_> = (0..(MAX_SESSIONS - RESTORED))
            .map(|_| manager.reserve_session_slot().expect("slot below the cap"))
            .collect();
        assert!(
            manager.reserve_session_slot().is_err(),
            "restored sessions must count against the cap"
        );
    }

    /// A cap below the slot budget, as installed when the open-file limit
    /// cannot back every slot: creates stop at it with the typed error naming
    /// it, and a closed session hands its place straight back.
    #[tokio::test]
    async fn a_lowered_session_cap_refuses_creates_with_the_typed_limit() {
        let manager = SessionManager::with_scrollback(100).with_session_cap(3);
        assert_eq!(manager.session_cap(), 3);

        let mut held: Vec<_> =
            (0..3).map(|_| manager.reserve_session_slot().expect("slot below the cap")).collect();
        assert!(matches!(
            manager.reserve_session_slot(),
            Err(ScribeError::SessionLimitReached { limit: 3 })
        ));

        held.pop();
        manager.reserve_session_slot().expect("slot freed by the ended session");
    }

    /// The lowered cap keeps the exactness the full budget has: a storm of
    /// simultaneous creates admits exactly the cap, never one more.
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn concurrent_creates_stop_exactly_at_a_lowered_session_cap() {
        const CAP: usize = 7;
        let manager = Arc::new(SessionManager::with_scrollback(100).with_session_cap(CAP));
        let storm = 64;
        let barrier = Arc::new(tokio::sync::Barrier::new(storm));

        let tasks: Vec<_> = (0..storm)
            .map(|_| spawn_reservation(Arc::clone(&manager), Arc::clone(&barrier)))
            .collect();
        let mut outcomes = Vec::with_capacity(storm);
        for task in tasks {
            outcomes.push(task.await.expect("reservation task"));
        }

        let admitted = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
        assert_eq!(admitted, CAP);
    }

    /// A handoff that carries more sessions than the successor's create cap
    /// keeps every one of them — they are already running — and only fresh
    /// creates wait until the live count is back under the cap.
    #[tokio::test]
    async fn restored_sessions_survive_a_lower_create_cap_and_still_count_against_it() {
        let (state, masters, _slaves) = handoff_state(3);
        let manager =
            SessionManager::restore_from_handoff(&state, masters, 100).with_session_cap(2);
        let restored = manager.pending_session_ids().await;
        assert_eq!(restored.len(), 3, "a lower create cap must not drop a live session");
        assert!(manager.reserve_session_slot().is_err(), "no create while over the cap");

        // Two of the three end: one live session, one place under the cap.
        for (session_id, _) in restored.into_iter().take(2) {
            drop(manager.take_session(session_id).await);
        }
        let _slot = manager.reserve_session_slot().expect("slot under the cap");
        assert!(manager.reserve_session_slot().is_err());
    }

    /// Every session is stamped with the manager's defaults as it is built:
    /// a restored one at restore, a created one with whatever the last applied
    /// config left. Session start reads that stamp and nothing else, which is
    /// what keeps it off the config file.
    #[tokio::test]
    async fn sessions_are_stamped_with_the_managers_current_defaults() {
        use scribe_common::config::{ClipboardMode, ClipboardPolicyConfig};

        let restored = SessionDefaults {
            scrollback_lines: 7,
            preserve_ai_scrollback: false,
            clipboard_policy: ClipboardPolicyConfig {
                write_mode: ClipboardMode::Deny,
                ..ClipboardPolicyConfig::default()
            },
        };
        let (state, masters, _slaves) = handoff_state(2);
        let manager = SessionManager::restore_with_defaults(&state, masters, restored.clone());
        for (session_id, _) in manager.pending_session_ids().await {
            let session = manager.take_session(session_id).await.expect("restored session");
            assert_eq!(session.defaults, restored);
        }
        assert_eq!(manager.session_defaults(), restored);

        // What a reload stores is what the next launch is sized and stamped from.
        let reloaded = SessionDefaults::with_scrollback(321);
        manager.set_session_defaults(reloaded.clone());
        let prepared = manager.prepare_session_launch(
            SessionId::new(),
            super::SessionLaunchRequest {
                workspace_id: WorkspaceId::new(),
                window_id: scribe_common::ids::WindowId::new(),
                cwd: None,
                size: None,
                command: None,
                ai_launch: None,
                shell_tool: None,
                env_envelope_id: None,
                resume_program: None,
            },
            &super::ResolvedShell {
                binary: "/bin/bash".into(),
                kind: crate::shell_integration::ShellKind::Bash,
            },
            super::EnvLaunchContext {
                config: &crate::config::CurrentConfig::new(crate::config::ScribeConfig::default()),
                restore_file: None,
                persistence_enabled: false,
                integration_enabled: false,
                resume_policy: &manager.program_resume_policy(),
            },
        );
        assert_eq!(prepared.defaults, reloaded);
    }

    /// An upgrade receiver that could not apply `config.toml` still takes the
    /// handoff. Its restored sessions keep the deepest history any file could
    /// have configured, since a restore truncates for good, and start on the
    /// fail-closed clipboard policy; sessions created afterwards use the
    /// fallback's ordinary depth.
    #[tokio::test]
    async fn a_fallback_restore_keeps_history_and_starts_sessions_fail_closed() {
        use scribe_common::config::{ClipboardMode, MAX_SCROLLBACK_LINES};

        let fallback = crate::config::ScribeConfig::fail_closed();
        let fallback_depth = usize::try_from(fallback.scrollback_lines).expect("fits usize");
        let max_depth = usize::try_from(MAX_SCROLLBACK_LINES).expect("fits usize");
        let config = crate::config::CurrentConfig::at_startup(Err(ScribeError::ConfigError {
            reason: String::from("config parse error"),
        }));

        let (state, masters, _slaves) = handoff_state(2);
        let manager = SessionManager::restore_at_startup(&state, masters, &config);

        let restored = manager.pending_session_ids().await;
        assert_eq!(restored.len(), 2, "the handoff is taken despite the unusable file");
        for (session_id, _) in restored {
            let session = manager.take_session(session_id).await.expect("restored session");
            assert_eq!(session.defaults.scrollback_lines, max_depth);
            assert_eq!(session.defaults.clipboard_policy.write_mode, ClipboardMode::Deny);
            assert_eq!(session.defaults.clipboard_policy.read_mode, ClipboardMode::Deny);
        }
        let next = manager.session_defaults();
        assert_eq!(next.scrollback_lines, fallback_depth);
        assert_eq!(next.clipboard_policy.write_mode, ClipboardMode::Deny);
    }

    /// With a config that loaded, a restore uses exactly what it says, shell
    /// integration included: the upgrade path used to leave that switch on,
    /// whatever the file said.
    #[tokio::test]
    async fn a_restore_applies_the_loaded_config_to_restored_and_new_sessions() {
        let config = crate::config::CurrentConfig::new(crate::config::ScribeConfig {
            scrollback_lines: 321,
            shell_integration_enabled: false,
            ..Default::default()
        });

        let (state, masters, _slaves) = handoff_state(1);
        let manager = SessionManager::restore_at_startup(&state, masters, &config);

        let expected = SessionDefaults::with_scrollback(321);
        for (session_id, _) in manager.pending_session_ids().await {
            let session = manager.take_session(session_id).await.expect("restored session");
            assert_eq!(session.defaults, expected);
        }
        assert_eq!(manager.session_defaults(), expected);
        assert!(!manager.shell_integration_enabled());
    }

    /// The cap is clamped to the slot budget and never reaches zero.
    #[test]
    fn the_session_cap_is_clamped_to_the_slot_budget() {
        assert_eq!(SessionManager::with_scrollback(100).session_cap(), MAX_SESSIONS);
        assert_eq!(
            SessionManager::with_scrollback(100).with_session_cap(usize::MAX).session_cap(),
            MAX_SESSIONS
        );
        assert_eq!(SessionManager::with_scrollback(100).with_session_cap(0).session_cap(), 1);
    }

    /// A handoff payload claiming more sessions than the budget is truncated
    /// rather than admitted: the predecessor enforced the same limit, so an
    /// over-budget payload is corrupt or hostile and must not be allowed to
    /// start the successor already above its cap.
    #[tokio::test]
    async fn over_cap_handoff_payload_is_truncated_at_the_cap() {
        let (state, masters, _slaves) = handoff_state(4);
        let manager = SessionManager::restore_within_cap(
            &state,
            masters,
            SessionDefaults::with_scrollback(100),
            2,
        );

        assert_eq!(manager.pending_session_ids().await.len(), 2);
        assert!(manager.reserve_session_slot().is_err(), "truncated restore must fill the cap");
    }

    /// One unusable descriptor must cost one session, not all of them: restore
    /// runs after the predecessor has exited, so an error here used to discard
    /// every handed-off session. A regular file stands in for the bad
    /// descriptor because epoll refuses to register one (`EPERM`); kqueue
    /// accepts it, hence the Linux gate.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn restore_skips_a_session_whose_fd_cannot_be_registered() {
        let (state, mut masters, _slaves) = handoff_state(3);
        let exe = std::env::current_exe().expect("current exe");
        masters[1] = std::fs::File::open(exe).expect("open a regular file").into();

        let manager = SessionManager::restore_within_cap(
            &state,
            masters,
            SessionDefaults::with_scrollback(100),
            3,
        );

        let restored: std::collections::HashSet<SessionId> =
            manager.pending_session_ids().await.into_iter().map(|(id, _)| id).collect();
        let expected = [state.sessions[0].session_id, state.sessions[2].session_id];
        assert_eq!(restored, expected.into(), "the sessions around the bad fd must survive");

        // The skipped session's slot went back to the budget.
        let _held = manager.reserve_session_slot().expect("the skipped session frees its slot");
        assert!(manager.reserve_session_slot().is_err(), "restored sessions still hold theirs");
    }

    fn is_cloexec(fd: &OwnedFd) -> bool {
        rustix::io::fcntl_getfd(fd).expect("fcntl_getfd").contains(rustix::io::FdFlags::CLOEXEC)
    }

    /// The resize fd is a second handle on the PTY master that lives as long
    /// as the session. It must be close-on-exec: every shell and helper the
    /// server forks afterwards would otherwise inherit a read/write handle on
    /// this terminal and keep its PTY open past the session's own teardown.
    #[test]
    fn duplicated_master_is_close_on_exec() {
        let pty = nix::pty::openpty(None, None).expect("openpty");
        // `openpty` leaves the master inheritable, so the flag asserted below
        // can only come from the duplication itself.
        assert!(!is_cloexec(&pty.master));

        let resize_fd = super::dup_master_cloexec(&pty.master).expect("dup master");

        assert!(is_cloexec(&resize_fd));
    }

    /// Same guarantee on the handoff-restore path, which duplicates each
    /// received master for the restored session's resize fd.
    #[tokio::test]
    async fn handoff_restored_resize_fd_is_close_on_exec() {
        let (state, masters, _slaves) = handoff_state(2);
        let manager = SessionManager::restore_from_handoff(&state, masters, 100);

        for handoff_session in &state.sessions {
            let session =
                manager.take_session(handoff_session.session_id).await.expect("restored session");
            assert!(is_cloexec(&session.resize_fd));
        }
    }
}

#[cfg(test)]
mod tests_underline_replay {
    use alacritty_terminal::Term;
    use alacritty_terminal::term::Config as TermConfig;
    use alacritty_terminal::term::cell::Flags as CellFlags;
    use alacritty_terminal::term::test::TermSize;
    use scribe_common::ids::SessionId;
    use scribe_pty::event_listener::ScribeEventListener;
    use vte::ansi::Processor as AnsiProcessor;

    fn listener() -> ScribeEventListener {
        // The receiver is dropped: painting cells emits no event this test reads.
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        ScribeEventListener::new(SessionId::new(), tx)
    }

    /// Feed `bytes` to a fresh grid and return the flags of its first five cells.
    fn replay_flags(bytes: &[u8]) -> Vec<CellFlags> {
        let mut term = Term::new(TermConfig::default(), &TermSize::new(20, 3), listener());
        let mut processor: AnsiProcessor = AnsiProcessor::new();
        processor.advance(&mut term, bytes);
        let grid = term.grid();
        (0..5)
            .map(|col| {
                grid[alacritty_terminal::index::Line(0)][alacritty_terminal::index::Column(col)]
                    .flags
                    & CellFlags::ALL_UNDERLINES
            })
            .collect()
    }

    /// A reattaching client rebuilds its grid from the replay, so every
    /// underline the terminal drew has to survive grid -> snapshot -> ANSI.
    #[test]
    fn every_underline_style_survives_a_replay_round_trip() {
        // One cell per style: single, double, curly, dotted, dashed.
        let painted = b"\x1b[4ma\x1b[4:2mb\x1b[4:3mc\x1b[4:4md\x1b[4:5me\x1b[0m";
        let before = replay_flags(painted);
        assert_eq!(
            before,
            vec![
                CellFlags::UNDERLINE,
                CellFlags::DOUBLE_UNDERLINE,
                CellFlags::UNDERCURL,
                CellFlags::DOTTED_UNDERLINE,
                CellFlags::DASHED_UNDERLINE,
            ],
            "the terminal must distinguish the five underlines before any replay"
        );

        let mut term = Term::new(TermConfig::default(), &TermSize::new(20, 3), listener());
        let mut processor: AnsiProcessor = AnsiProcessor::new();
        processor.advance(&mut term, painted);
        let snapshot = super::snapshot_term(&term);

        let after = replay_flags(&scribe_common::screen_replay::snapshot_to_ansi(&snapshot));
        assert_eq!(after, before, "replay flattened underline styles");
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use scribe_common::ids::{SessionId, WindowId, WorkspaceId};

    use super::{
        AiLaunchSpec, AiProvider, AiResumeMode, EnvLaunchContext, ProgramResumeConfig,
        PtyOptionsBuild, ResumeProgram, SessionLaunchRequest, ShellTool, build_launch_shell,
        build_pty_options, build_shell, codex_kitty_window_id, command_ai_provider_hint,
        launch_exec_command, macos_bundle_bin_dir, path_with_macos_baseline,
        path_with_macos_bundle_bin, resume_exec_args,
    };
    use crate::shell_integration::ShellKind;

    const MACOS_BASELINE_PATH: &str =
        "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";
    const ZSH_UNAME_PROBE: &str = "$(uname -s 2>/dev/null)";

    #[test]
    fn prepare_session_launch_retains_only_normalized_typed_ai_origin() {
        let manager = super::SessionManager::default();
        let shell = super::ResolvedShell { binary: "/bin/bash".into(), kind: ShellKind::Bash };
        let mut intents = vec![
            (None, None, None, false),
            (None, None, Some(vec!["pi".into()]), false),
            (None, Some(ShellTool::Pi), None, true),
        ];
        for (provider, resume_mode) in [
            (AiProvider::ClaudeCode, AiResumeMode::New),
            (AiProvider::ClaudeCode, AiResumeMode::Resume),
            (AiProvider::CodexCode, AiResumeMode::New),
            (AiProvider::CodexCode, AiResumeMode::Resume),
            (AiProvider::Pi, AiResumeMode::New),
        ] {
            intents.push((
                Some(AiLaunchSpec {
                    provider,
                    resume_mode,
                    conversation_id: Some("conversation".into()),
                }),
                None,
                Some(vec!["ignored".into()]),
                true,
            ));
        }
        for (ai_launch, shell_tool, command, expected) in intents {
            let request = SessionLaunchRequest {
                workspace_id: WorkspaceId::new(),
                window_id: WindowId::new(),
                cwd: None,
                size: None,
                command,
                ai_launch,
                shell_tool,
                env_envelope_id: None,
                resume_program: None,
            }
            .normalize();
            let prepared = manager.prepare_session_launch(
                SessionId::new(),
                request,
                &shell,
                EnvLaunchContext {
                    config: &crate::config::CurrentConfig::new(
                        crate::config::ScribeConfig::default(),
                    ),
                    restore_file: None,
                    persistence_enabled: false,
                    integration_enabled: false,
                    resume_policy: &ProgramResumeConfig::default(),
                },
            );
            assert_eq!(prepared.ai_launch_origin, Some(expected));
        }
    }

    #[test]
    fn macos_path_baseline_covers_empty_and_unset_path() {
        assert_eq!(path_with_macos_baseline(None), MACOS_BASELINE_PATH);
        assert_eq!(path_with_macos_baseline(Some("")), MACOS_BASELINE_PATH);
    }

    #[test]
    fn macos_path_baseline_prepends_homebrew_ahead_of_existing_entries() {
        assert_eq!(
            path_with_macos_baseline(Some("/usr/bin:/bin:/usr/sbin:/sbin")),
            MACOS_BASELINE_PATH
        );
        assert_eq!(
            path_with_macos_baseline(Some("/custom/bin:/usr/bin:/bin")),
            "/opt/homebrew/bin:/usr/local/bin:/custom/bin:/usr/bin:/bin:/usr/sbin:/sbin"
        );
    }

    #[test]
    fn macos_path_baseline_never_moves_entries_already_present() {
        assert_eq!(
            path_with_macos_baseline(Some("/usr/bin:/opt/homebrew/bin:/bin")),
            "/usr/local/bin:/usr/bin:/opt/homebrew/bin:/bin:/usr/sbin:/sbin"
        );
    }

    #[test]
    fn macos_path_baseline_drops_empty_entries() {
        let path = path_with_macos_baseline(Some("/usr/bin::"));
        assert_eq!(path, MACOS_BASELINE_PATH);
        assert!(path.split(':').all(|entry| !entry.is_empty()));
    }

    #[test]
    fn macos_path_baseline_is_idempotent() {
        let once = path_with_macos_baseline(Some("/custom/bin:/usr/bin"));
        assert_eq!(path_with_macos_baseline(Some(&once)), once);
        assert_eq!(path_with_macos_baseline(Some(MACOS_BASELINE_PATH)), MACOS_BASELINE_PATH);
    }

    #[test]
    fn macos_bundle_cli_precedes_inherited_path_entries() {
        assert_eq!(
            path_with_macos_bundle_bin(
                Some("/custom/bin:/Applications/Scribe.app/Contents/MacOS:/usr/bin"),
                Some(Path::new("/Applications/Scribe.app/Contents/MacOS")),
            ),
            "/Applications/Scribe.app/Contents/MacOS:/opt/homebrew/bin:/usr/local/bin:/custom/bin:/usr/bin:/bin:/usr/sbin:/sbin"
        );
    }

    #[test]
    fn macos_bundle_path_identifies_the_staged_cli_directory() {
        assert_eq!(
            macos_bundle_bin_dir(Path::new(
                "/Applications/Scribe.app/Contents/MacOS/scribe-server"
            )),
            Some(Path::new("/Applications/Scribe.app/Contents/MacOS"))
        );
        assert_eq!(macos_bundle_bin_dir(Path::new("/usr/local/bin/scribe-server")), None);
    }

    fn pty_env(kitty_window_id: bool) -> std::collections::HashMap<String, String> {
        build_pty_options(PtyOptionsBuild {
            session_id: SessionId::new(),
            shell: None,
            cwd: None,
            shell_kind: ShellKind::Bash,
            env: EnvLaunchContext {
                restore_file: None,
                persistence_enabled: false,
                integration_enabled: false,
                resume_policy: &ProgramResumeConfig::default(),
                config: &crate::config::CurrentConfig::new(crate::config::ScribeConfig::default()),
            },
            kitty_window_id,
            resume_token: None,
            resume_args_file: None,
        })
        .env
    }

    // @lat: [[terminal-images#Terminal Images#Kitty Environment Marker]]
    #[test]
    fn kitty_window_id_env_is_limited_to_image_enabled_codex_tabs() {
        let codex = AiLaunchSpec {
            provider: AiProvider::CodexCode,
            resume_mode: AiResumeMode::New,
            conversation_id: None,
        };
        let claude = AiLaunchSpec { provider: AiProvider::ClaudeCode, ..codex.clone() };

        assert!(codex_kitty_window_id(Some(&codex), true));
        assert!(!codex_kitty_window_id(Some(&codex), false));
        assert!(!codex_kitty_window_id(Some(&claude), true));
        assert!(!codex_kitty_window_id(None, true));
        assert_eq!(pty_env(true).get("KITTY_WINDOW_ID").map(String::as_str), Some("1"));
        assert_eq!(pty_env(false).get("KITTY_WINDOW_ID"), None);
    }

    #[test]
    fn build_shell_uses_explicit_resolved_shell_for_zsh_defaults() {
        let shell = build_shell("/bin/zsh", None, ShellKind::Zsh, None);

        assert_eq!(shell, Some((String::from("/bin/zsh"), Vec::new())));
    }

    fn launch_argv(
        kind: ShellKind,
        integration_script: Option<&str>,
        launch: Option<&AiLaunchSpec>,
        tool: Option<ShellTool>,
    ) -> Vec<String> {
        let exec = launch_exec_command(kind, launch, tool);
        build_launch_shell("/bin/shell", None, kind, integration_script, exec.as_deref())
            .expect("argv")
            .1
    }

    fn ai_argv(
        kind: ShellKind,
        integration_script: Option<&str>,
        launch: &AiLaunchSpec,
    ) -> Vec<String> {
        launch_argv(kind, integration_script, Some(launch), None)
    }

    fn tool_argv(kind: ShellKind, integration_script: Option<&str>) -> Vec<String> {
        launch_argv(kind, integration_script, None, Some(ShellTool::Pi))
    }

    // @lat: [[server#Server#Sessions#Session Creation#AI tabs are plain tabs that run through their shell]]
    #[test]
    fn ai_argv_runs_providers_through_the_shell_then_exits() {
        let claude_new = AiLaunchSpec {
            provider: AiProvider::ClaudeCode,
            resume_mode: AiResumeMode::New,
            conversation_id: None,
        };
        let claude_resume =
            AiLaunchSpec { resume_mode: AiResumeMode::Resume, ..claude_new.clone() };
        let claude_targeted = AiLaunchSpec {
            conversation_id: Some(String::from("it's mine")),
            ..claude_resume.clone()
        };
        let codex_new = AiLaunchSpec { provider: AiProvider::CodexCode, ..claude_new.clone() };
        let codex_resume = AiLaunchSpec {
            conversation_id: Some(String::from("it's mine")),
            ..AiLaunchSpec { resume_mode: AiResumeMode::Resume, ..codex_new.clone() }
        };

        // Bash keeps the plain `--rcfile` attachment ahead of the command, so
        // the AI tab reads exactly the startup files a plain tab reads.
        assert_eq!(
            ai_argv(ShellKind::Bash, Some("/s/scribe.bash"), &claude_new),
            ["--rcfile", "/s/scribe.bash", "-ic", "claude; exit $?"]
        );
        assert_eq!(
            ai_argv(ShellKind::Bash, Some("/s/scribe.bash"), &codex_resume),
            ["--rcfile", "/s/scribe.bash", "-ic", "codex resume 'it'\"'\"'s mine'; exit $?"]
        );
        // Env-hook shells carry no startup argv at all, plain or AI, but zsh
        // and fish prepend the restore-delta consumer their prompt never runs.
        let zsh = ai_argv(ShellKind::Zsh, None, &claude_resume);
        assert_eq!(zsh[0], "-ic");
        assert!(zsh[1].contains("SCRIBE_RESTORE_ENV_DELTA_FILE"), "{}", zsh[1]);
        assert!(zsh[1].ends_with("claude --resume; exit $?"), "{}", zsh[1]);
        // A conversation id is quoted in the language the shell speaks.
        let fish = ai_argv(ShellKind::Fish, None, &claude_targeted);
        assert!(fish[1].ends_with("claude --resume 'it\\'s mine'; exit $status"), "{}", fish[1]);
        // `nu -c` would skip the user's config.
        let nushell = ai_argv(ShellKind::Nushell, None, &codex_new);
        assert_eq!(nushell[0], "-e");
        assert!(nushell[1].starts_with("try { codex } catch "), "{}", nushell[1]);
        // PowerShell speaks neither `-i` nor `exec`, and its `-File` attachment
        // has to be last, so an AI launch drops the script for `-Command`.
        assert_eq!(
            powershell_command(&ai_argv(
                ShellKind::PowerShell,
                Some("/s/scribe.ps1"),
                &codex_resume
            )),
            "codex resume 'it''s mine'"
        );
        // Without AI intent the very same call is the untouched plain-tab argv.
        assert_eq!(
            build_launch_shell(
                "/bin/shell",
                None,
                ShellKind::PowerShell,
                Some("/s/scribe.ps1"),
                None
            ),
            Some((
                String::from("/bin/shell"),
                vec![
                    String::from("-NoLogo"),
                    String::from("-NoExit"),
                    String::from("-File"),
                    String::from("/s/scribe.ps1"),
                ]
            ))
        );
    }

    // @lat: [[server#Server#Sessions#Session Creation#AI tabs are plain tabs that run through their shell]]
    #[test]
    fn ai_argv_for_pi_resumes_only_a_named_session_file() {
        // Pi runs in command position so shell functions and aliases from the
        // normal startup path resolve, and the shell exits with Pi's status.
        let launch = AiLaunchSpec {
            provider: AiProvider::Pi,
            resume_mode: AiResumeMode::New,
            conversation_id: None,
        };
        let resume = AiLaunchSpec {
            resume_mode: AiResumeMode::Resume,
            conversation_id: Some(String::from("/s/it's mine.jsonl")),
            ..launch.clone()
        };
        let resume_without_session =
            AiLaunchSpec { resume_mode: AiResumeMode::Resume, ..launch.clone() };
        assert_eq!(
            ai_argv(ShellKind::Bash, Some("/s/scribe.bash"), &launch),
            ["--rcfile", "/s/scribe.bash", "-ic", "pi; exit $?"]
        );
        // A cold restart reopens the session file the pane was running.
        assert_eq!(
            ai_argv(ShellKind::Bash, Some("/s/scribe.bash"), &resume),
            [
                "--rcfile",
                "/s/scribe.bash",
                "-ic",
                "pi --session '/s/it'\"'\"'s mine.jsonl'; exit $?"
            ]
        );
        // `--session` needs its value, so a resume that names no file is a
        // fresh launch instead of an argv Pi would reject.
        assert_eq!(
            ai_argv(ShellKind::Bash, Some("/s/scribe.bash"), &resume_without_session),
            ["--rcfile", "/s/scribe.bash", "-ic", "pi; exit $?"]
        );
        let zsh = ai_argv(ShellKind::Zsh, None, &launch);
        assert!(zsh[1].contains("SCRIBE_RESTORE_ENV_DELTA_FILE"), "{}", zsh[1]);
        assert!(zsh[1].ends_with("pi; exit $?"), "{}", zsh[1]);
        let fish = ai_argv(ShellKind::Fish, None, &launch);
        assert!(fish[1].contains("SCRIBE_RESTORE_ENV_DELTA_FILE"), "{}", fish[1]);
        assert!(fish[1].ends_with("pi; exit $status"), "{}", fish[1]);
        let nushell = ai_argv(ShellKind::Nushell, None, &launch);
        assert!(nushell[1].starts_with("try { pi } catch "), "{}", nushell[1]);
        assert_eq!(ai_argv(ShellKind::Unknown, None, &launch), ["-ic", "pi; exit $?"]);
        assert_eq!(
            powershell_command(&ai_argv(ShellKind::PowerShell, Some("/s/scribe.ps1"), &launch)),
            "pi"
        );
    }

    // @lat: [[server#Server#Sessions#Session Creation#Tool tabs are plain tabs that run through their shell]]
    #[test]
    fn tool_argv_for_pi_uses_shell_resolution_with_status_exit() {
        // Legacy ShellTool::Pi uses the same shell command form as structured
        // Pi: startup files resolve wrappers, then the shell exits with Pi's
        // status. No resume arguments exist because Pi is launch-only.
        assert_eq!(
            tool_argv(ShellKind::Bash, Some("/s/scribe.bash")),
            ["--rcfile", "/s/scribe.bash", "-ic", "pi; exit $?"]
        );
        let zsh = tool_argv(ShellKind::Zsh, None);
        assert_eq!(zsh[0], "-ic");
        assert!(zsh[1].contains("SCRIBE_RESTORE_ENV_DELTA_FILE"), "{}", zsh[1]);
        assert!(zsh[1].ends_with("pi; exit $?"), "{}", zsh[1]);
        let fish = tool_argv(ShellKind::Fish, None);
        assert!(fish[1].contains("SCRIBE_RESTORE_ENV_DELTA_FILE"), "{}", fish[1]);
        assert!(fish[1].ends_with("pi; exit $status"), "{}", fish[1]);
        let nushell = tool_argv(ShellKind::Nushell, None);
        assert!(nushell[1].starts_with("try { pi } catch "), "{}", nushell[1]);
        assert_eq!(tool_argv(ShellKind::Unknown, None), ["-ic", "pi; exit $?"]);
        assert_eq!(
            powershell_command(&tool_argv(ShellKind::PowerShell, Some("/s/scribe.ps1"))),
            "pi"
        );
        // Pi is now a first-class provider, so ambient binary detection names
        // it even while this legacy shell-tool launch shape remains supported.
        assert_eq!(command_ai_provider_hint(Some(&[String::from("pi")])), Some(AiProvider::Pi));
    }

    // @lat: [[test#Visual E2E Tests#Tab and window chords reach their actions#Typed Pi restore regressions]]
    #[test]
    fn structured_launch_intent_ignores_a_simultaneous_legacy_command() {
        let command = Some(vec!["/bin/false".to_owned(), "legacy".to_owned()]);
        let tool = SessionLaunchRequest {
            workspace_id: WorkspaceId::new(),
            window_id: WindowId::new(),
            cwd: None,
            size: None,
            command: command.clone(),
            ai_launch: None,
            shell_tool: Some(ShellTool::Pi),
            env_envelope_id: None,
            resume_program: None,
        }
        .normalize();
        assert!(tool.command.is_none());
        assert_eq!(tool.shell_tool, Some(ShellTool::Pi));

        let ai = SessionLaunchRequest {
            workspace_id: WorkspaceId::new(),
            window_id: WindowId::new(),
            cwd: None,
            size: None,
            command,
            ai_launch: Some(AiLaunchSpec {
                provider: AiProvider::ClaudeCode,
                resume_mode: AiResumeMode::New,
                conversation_id: None,
            }),
            shell_tool: Some(ShellTool::Pi),
            env_envelope_id: None,
            resume_program: None,
        }
        .normalize();
        assert!(ai.command.is_none());
        assert!(ai.shell_tool.is_none());
        assert!(ai.ai_launch.is_some());
    }

    /// What a PowerShell launch runs once it has applied the restored
    /// environment.
    fn powershell_command(args: &[String]) -> &str {
        let [logo, flag, text] = args else { panic!("{args:?}") };
        assert_eq!([logo, flag], ["-NoLogo", "-Command"]);
        assert!(text.starts_with("if ($env:SCRIBE_RESTORE_ENV_DELTA_FILE) {"), "{text}");
        text.rsplit_once(" }; ").unwrap().1
    }

    fn resume(argv: &[&str], cwd: Option<&str>) -> ResumeProgram {
        ResumeProgram {
            argv: argv.iter().map(|&arg| arg.to_owned()).collect(),
            cwd: cwd.map(PathBuf::from),
        }
    }

    // @lat: [[test#Test Harness#Program Resume#A resume command reaches the shell as data]]
    #[test]
    fn resume_argv_hands_the_command_to_the_shell_as_data() {
        let hostile = resume(&["pi", "$(reboot)", "a; b", ""], None);
        // The command text is fixed; the arguments follow it untouched.
        assert_eq!(
            resume_exec_args(ShellKind::Bash, &hostile).expect("bash"),
            ["-ic", "\\exec \"$@\"", "scribe-resume", "pi", "$(reboot)", "a; b", ""]
        );
        // Zsh and fish keep the restore-delta preamble an exec tab relies on.
        let zsh = resume_exec_args(ShellKind::Zsh, &hostile).expect("zsh");
        assert!(zsh[1].contains("SCRIBE_RESTORE_ENV_DELTA_FILE"), "{}", zsh[1]);
        assert!(zsh[1].ends_with("\\command \"$@\"; \\exit $?"), "{}", zsh[1]);
        assert_eq!(zsh[2..], ["scribe-resume", "pi", "$(reboot)", "a; b", ""]);
        let fish = resume_exec_args(ShellKind::Fish, &hostile).expect("fish");
        assert!(fish[1].ends_with("command $argv; exit $status"), "{}", fish[1]);
        assert_eq!(fish[2..], ["pi", "$(reboot)", "a; b", ""]);
        // Nushell and PowerShell read it from a file, so nothing follows the
        // text and no argument is in it.
        for (kind, flags) in [
            (ShellKind::Nushell, &["-e"][..]),
            (ShellKind::PowerShell, &["-NoLogo", "-Command"][..]),
        ] {
            let args = resume_exec_args(kind, &hostile).expect("file-reading shell");
            let (text, leading) = args.split_last().expect("command text");
            assert_eq!(leading, flags);
            assert!(text.contains("SCRIBE_RESUME_ARGS_FILE"), "{text}");
            assert!(!text.contains("reboot"), "{text}");
        }
        // An unrecognised shell's syntax would be a guess.
        assert_eq!(resume_exec_args(ShellKind::Unknown, &hostile), None);
    }

    // @lat: [[test#Test Harness#Program Resume#Only a trusted command is resumed]]
    #[test]
    fn launch_preparation_rechecks_trust_after_environment_restoration() {
        let home = make_temp_home("resume-spawn");
        let path = home.join("config.toml");
        fs::write(&path, "[terminal.program_resume]\nallow_root=true\n").unwrap();
        let config = crate::config::CurrentConfig::load_from(Some(path.clone()));
        let manager = super::SessionManager::default();
        manager.set_program_resume_policy(config.get().program_resume.clone());
        let request = || {
            SessionLaunchRequest {
                workspace_id: WorkspaceId::new(),
                window_id: WindowId::new(),
                cwd: None,
                size: None,
                command: Some(vec!["/bin/cat".into()]),
                ai_launch: None,
                shell_tool: None,
                env_envelope_id: Some("saved".into()),
                resume_program: Some(Box::new(resume(&["pi", "--session", "saved"], None))),
            }
            .normalize()
        };
        let prepare = |admitted| {
            manager.prepare_session_launch(
                SessionId::new(),
                admitted,
                &super::ResolvedShell { binary: "/bin/bash".into(), kind: ShellKind::Bash },
                EnvLaunchContext {
                    config: &config,
                    restore_file: None,
                    persistence_enabled: true,
                    integration_enabled: true,
                    resume_policy: &manager.program_resume_policy(),
                },
            )
        };
        assert!(prepare(request()).program_resume.current().is_some());
        for edited in
            [Some("[terminal.program_resume]\ntrust=[]\n"), Some("[broken"), Some(" \n"), None]
        {
            let admitted = request();
            // The edit lands after admission, before the restored environment is ready.
            if let Some(text) = edited {
                fs::write(&path, text).unwrap();
            } else {
                fs::remove_file(&path).unwrap();
            }
            let plain = prepare(admitted);
            assert!(plain.program_resume.current().is_none(), "{edited:?}");
            assert_eq!(plain.ai_provider_hint, None);
        }
        cleanup_temp_home(&home);
    }

    // @lat: [[test#Test Harness#Program Resume#Only a trusted command is resumed]]
    #[test]
    fn a_resume_command_runs_only_when_policy_trusts_it() {
        let manager = super::SessionManager::default();
        let bash = super::ResolvedShell { binary: "/bin/bash".into(), kind: ShellKind::Bash };
        let unknown = super::ResolvedShell { binary: "/bin/ksh".into(), kind: ShellKind::Unknown };
        let policy = ProgramResumeConfig::default();
        let off = ProgramResumeConfig { enabled: false, ..policy.clone() };
        let prepare = |shell: &super::ResolvedShell,
                       rules: &ProgramResumeConfig,
                       program: Option<ResumeProgram>| {
            let request = SessionLaunchRequest {
                workspace_id: WorkspaceId::new(),
                window_id: WindowId::new(),
                cwd: None,
                size: None,
                command: None,
                // A resume command replaces every other intent, trusted or not.
                ai_launch: Some(AiLaunchSpec {
                    provider: AiProvider::Pi,
                    resume_mode: AiResumeMode::Resume,
                    conversation_id: Some("/s/session.jsonl".into()),
                }),
                shell_tool: None,
                env_envelope_id: None,
                resume_program: program.map(Box::new),
            }
            .normalize();
            let env = EnvLaunchContext {
                restore_file: None,
                persistence_enabled: false,
                integration_enabled: false,
                resume_policy: rules,
                config: &crate::config::CurrentConfig::new(crate::config::ScribeConfig::default()),
            };
            manager.prepare_session_launch(SessionId::new(), request, shell, env)
        };
        let token = |launch: &super::PreparedSessionLaunch| {
            launch.pty_options.env.get(crate::program_resume::TOKEN_ENV).cloned()
        };

        // What a plain Pi reports is trusted out of the box, and runs in the
        // directory the report named.
        let pi = resume(&["pi", "--session", "0199-abc"], Some("/"));
        let launch = prepare(&bash, &policy, Some(pi.clone()));
        assert_eq!(launch.program_resume.current(), Some(&pi));
        assert_eq!(launch.ai_provider_hint, Some(AiProvider::Pi));
        assert_eq!(launch.ai_launch_origin, Some(false));
        assert_eq!(launch.pty_options.working_directory.as_deref(), Some(Path::new("/")));
        assert_eq!(token(&launch).map(|token| token.len()), Some(64));

        // Extra flags, another program, a missing directory, a disabled
        // policy: each starts a plain shell, never the AI launch beside it.
        let refused = [
            (&bash, &policy, resume(&["pi", "--session", "0199-abc", "-e", "/tmp/x.ts"], None)),
            (&bash, &policy, resume(&["sh", "-c", "id"], None)),
            (&bash, &policy, resume(&["pi", "--session", "0199-abc"], Some("/no/such/dir"))),
            (&bash, &off, pi.clone()),
            (&unknown, &policy, pi),
        ];
        for (shell, rules, program) in refused {
            let plain = prepare(shell, rules, Some(program.clone()));
            assert_eq!(plain.program_resume.current(), None, "{:?}", program.argv);
            assert_eq!(plain.ai_provider_hint, None);
            assert_eq!(plain.ai_launch_origin, Some(false));
        }

        // A pane gets a token only where a report could later be honoured, and
        // an empty one otherwise so it cannot inherit this server's own.
        assert_eq!(token(&prepare(&bash, &policy, None)).map(|token| token.len()), Some(64));
        assert_eq!(token(&prepare(&bash, &off, None)).as_deref(), Some(""));
        assert_eq!(token(&prepare(&unknown, &policy, None)).as_deref(), Some(""));
        assert_ne!(token(&prepare(&bash, &policy, None)), token(&prepare(&bash, &policy, None)));

        // A user rule extends the trust, one `*` per argument.
        let ruled = ProgramResumeConfig {
            trust: vec![["nvim", "-S", "*"].map(String::from).to_vec()],
            ..policy
        };
        let nvim = resume(&["nvim", "-S", "/s/session.vim"], None);
        assert_eq!(
            prepare(&bash, &ruled, Some(nvim.clone())).program_resume.current(),
            Some(&nvim)
        );
        let longer = resume(&["nvim", "-S", "/s/session.vim", "+q"], None);
        assert_eq!(prepare(&bash, &ruled, Some(longer)).program_resume.current(), None);
    }

    // @lat: [[test#Test Harness#Program Resume#A resume command reaches the shell as data]]
    #[tokio::test]
    async fn a_shell_without_positional_arguments_gets_them_in_a_private_file() {
        use std::os::unix::fs::PermissionsExt as _;

        let home = make_temp_home("resume-args");
        let mut server = super::SessionManager::default();
        let pi = resume(&["pi", "--session", "it's $(reboot)"], None);
        let prepare = |manager: &super::SessionManager, kind| {
            let request = SessionLaunchRequest {
                workspace_id: WorkspaceId::new(),
                window_id: WindowId::new(),
                cwd: None,
                size: None,
                command: None,
                ai_launch: None,
                shell_tool: None,
                env_envelope_id: None,
                resume_program: Some(Box::new(pi.clone())),
            };
            let env = EnvLaunchContext {
                restore_file: None,
                persistence_enabled: false,
                integration_enabled: true,
                resume_policy: &ProgramResumeConfig::default(),
                config: &crate::config::CurrentConfig::new(crate::config::ScribeConfig::default()),
            };
            let shell = super::ResolvedShell { binary: "/bin/shell".into(), kind };
            manager.prepare_session_launch(SessionId::new(), request, &shell, env)
        };
        for kind in [ShellKind::Nushell, ShellKind::PowerShell] {
            server.resume_args_dir = home.join("staged");
            let launch = prepare(&server, kind);
            assert_eq!(launch.program_resume.current(), Some(&pi));
            assert_eq!(launch.program_resume.token().map(str::len), Some(64));
            // The integration script's `-File` would swallow the command.
            assert_eq!(
                launch.pty_options.shell,
                Some(alacritty_terminal::tty::Shell::new(
                    "/bin/shell".into(),
                    resume_exec_args(kind, &pi).unwrap()
                ))
            );
            let file = Path::new(&launch.pty_options.env["SCRIBE_RESUME_ARGS_FILE"]);
            let staged: Vec<String> = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
            assert_eq!(staged, pi.argv);
            assert_eq!(fs::metadata(file).unwrap().permissions().mode() & 0o777, 0o600);

            // Without the file there is nothing to run, so a plain shell starts.
            server.resume_args_dir = file.join("not-a-directory");
            let plain = prepare(&server, kind);
            assert_eq!(plain.program_resume.current(), None);
            assert!(!plain.pty_options.env.contains_key("SCRIBE_RESUME_ARGS_FILE"));
        }

        // A server that starts removes what an earlier one left past its
        // grace, and only that.
        server.resume_args_dir = home.join("staged");
        let leftover = |name: &str, hours| {
            let path = home.join("staged").join(name);
            let written = std::time::SystemTime::now() - std::time::Duration::from_hours(hours);
            fs::File::create(&path).unwrap().set_modified(written).unwrap();
            path
        };
        let (expired, unread) = (leftover("expired.json", 25), leftover("unread.json", 1));
        server.expire_leftover_resume_args();
        let mut waits = 0;
        while expired.exists() && waits < 200 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            waits += 1;
        }
        assert!(!expired.exists());
        assert!(unread.exists(), "its shell may still be starting");

        server.resume_args_dir = home.join("unused");
        let bash = prepare(&server, ShellKind::Bash);
        assert!(!bash.pty_options.env.contains_key("SCRIBE_RESUME_ARGS_FILE"));
        assert!(!home.join("unused").exists());
        cleanup_temp_home(&home);
    }

    #[test]
    fn ai_intent_outranks_a_tool_on_the_same_request() {
        let claude = AiLaunchSpec {
            provider: AiProvider::ClaudeCode,
            resume_mode: AiResumeMode::New,
            conversation_id: None,
        };
        assert_eq!(
            launch_exec_command(ShellKind::Bash, Some(&claude), Some(ShellTool::Pi)).as_deref(),
            Some("claude; exit $?")
        );
        // Neither means the plain-tab argv, unchanged.
        assert_eq!(launch_exec_command(ShellKind::Bash, None, None), None);
        assert_eq!(
            build_launch_shell("/bin/shell", None, ShellKind::Bash, Some("/s/scribe.bash"), None),
            Some((
                String::from("/bin/shell"),
                vec![String::from("--rcfile"), String::from("/s/scribe.bash")]
            ))
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn bash_integration_sources_bash_profile_for_non_login_shells_on_macos() {
        let home = make_temp_home("bash-startup-profile");
        fs::write(home.join(".bash_profile"), "export PROFILE_SEEN=1\n")
            .expect("write .bash_profile");
        fs::write(home.join(".bashrc"), "export BASHRC_SEEN=1\n").expect("write .bashrc");

        let output = run_bash_integration_check(&home);
        cleanup_temp_home(&home);

        assert!(
            output.contains("PROFILE=1 BASHRC=0"),
            "expected bash profile to win on macOS, got output: {output}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn bash_integration_falls_back_to_bashrc_when_no_profile_exists_on_macos() {
        let home = make_temp_home("bash-startup-bashrc");
        fs::write(home.join(".bashrc"), "export BASHRC_SEEN=1\n").expect("write .bashrc");

        let output = run_bash_integration_check(&home);
        cleanup_temp_home(&home);

        assert!(
            output.contains("PROFILE=0 BASHRC=1"),
            "expected bashrc fallback on macOS, got output: {output}"
        );
    }

    #[cfg(target_os = "macos")]
    fn run_bash_integration_check(home: &Path) -> String {
        let script = bash_integration_script_path();
        let output = Command::new("/bin/bash")
            .arg("--rcfile")
            .arg(&script)
            .arg("-ic")
            .arg("printf 'PROFILE=%s BASHRC=%s\\n' \"${PROFILE_SEEN:-0}\" \"${BASHRC_SEEN:-0}\"")
            .env("HOME", home)
            .env("TERM_PROGRAM", "Scribe")
            .env("SCRIBE_SHELL_INTEGRATION", "1")
            .output()
            .expect("run bash integration check");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    #[cfg(target_os = "macos")]
    fn bash_integration_script_path() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../dist/shell-integration/bash/scribe.bash")
            .canonicalize()
            .expect("canonicalize bash integration script path")
    }

    // The zsh integration's Darwin login-profile emulation gates on
    // `uname -s`. These tests replace that exact probe in a private copy of
    // the shipped script, then source the copy through `/bin/zsh`. This keeps
    // the startup contract testable on any Unix host without a nested helper
    // process that can fail independently under full-suite load.

    #[test]
    fn zsh_integration_sources_zprofile_for_non_login_shells_on_darwin() {
        let Some(output) = run_zsh_integration_check("darwin", "Darwin", "") else { return };
        assert!(
            output.contains("ZPROFILE=1 GUARD=1"),
            "expected ~/.zprofile to be sourced on Darwin, got output: {output}"
        );
    }

    #[test]
    fn zsh_integration_login_profile_guard_prevents_double_sourcing() {
        let Some(output) =
            run_zsh_integration_check("guard", "Darwin", "_SCRIBE_LOGIN_PROFILE_SOURCED=1; ")
        else {
            return;
        };
        assert!(
            output.contains("ZPROFILE=0 GUARD=1"),
            "expected guard to skip ~/.zprofile, got output: {output}"
        );
    }

    #[test]
    fn zsh_integration_skips_login_profile_off_darwin() {
        let Some(output) = run_zsh_integration_check("linux", "Linux", "") else { return };
        assert!(
            output.contains("ZPROFILE=0 GUARD=0"),
            "expected no login-profile emulation off Darwin, got output: {output}"
        );
    }

    /// Source the shipped zsh integration in a non-login `/bin/zsh` with an
    /// isolated HOME containing a marker `~/.zprofile`, and report whether
    /// the marker and the double-source guard are set afterwards. Returns
    /// `None` (skipping the test) when `/bin/zsh` is not installed.
    fn run_zsh_integration_check(name: &str, uname_reports: &str, prelude: &str) -> Option<String> {
        if !Path::new("/bin/zsh").exists() {
            return None;
        }
        let home = make_temp_home(&format!("zsh-startup-{name}"));
        fs::write(home.join(".zprofile"), "export ZPROFILE_SEEN=1\n").expect("write .zprofile");

        let shipped_script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../dist/shell-integration/zsh/scribe.zsh")
            .canonicalize()
            .expect("canonicalize zsh integration script path");
        let source = fs::read_to_string(shipped_script).expect("read zsh integration script");
        assert_eq!(source.matches(ZSH_UNAME_PROBE).count(), 1, "expected one zsh uname probe");
        let script = home.join("scribe.zsh");
        fs::write(&script, source.replacen(ZSH_UNAME_PROBE, uname_reports, 1))
            .expect("write controlled zsh integration script");

        let output = Command::new("/bin/zsh")
            .arg("-c")
            .arg(format!(
                "{prelude}source '{}'; source_status=$?; \
                 printf 'ZPROFILE=%s GUARD=%s\\n' \
                 \"${{ZPROFILE_SEEN:-0}}\" \"${{_SCRIBE_LOGIN_PROFILE_SOURCED:-0}}\"; \
                 exit $source_status",
                script.display()
            ))
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .env("TERM_PROGRAM", "Scribe")
            .env("SCRIBE_ENV_PERSIST", "0")
            .output()
            .expect("run zsh integration check");
        cleanup_temp_home(&home);
        assert!(
            output.status.success(),
            "zsh integration check exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        Some(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn make_temp_home(name: &str) -> PathBuf {
        static SEQUENCE: AtomicUsize = AtomicUsize::new(0);

        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("scribe-{name}-{}-{sequence}", std::process::id()));
        cleanup_temp_home(&dir);
        fs::create_dir(&dir).expect("create temp home");
        dir
    }

    fn cleanup_temp_home(home: &Path) {
        let _ignore = fs::remove_dir_all(home);
    }
}

// ---------------------------------------------------------------------------
// Cold-restart env restore-apply (see specs/006-persist-terminal-env/
// contracts/hook-event-additions.md and research.md::R1.3 / R3.5).
//
// Plain-shell integration consumes `SCRIBE_RESTORE_ENV_DELTA_FILE` after user
// startup: at the integration tail for bash/nushell/PowerShell, or from the
// first prompt event for zsh/fish, whose integration loads before user rc
// files. Structured AI launches instead consume it after login from either
// the bash AI-mode integration script or the zsh/fish server preamble. Every
// supported path applies then unlinks it; unsupported shell kinds never stage
// it. This step is intentionally skipped for handoff-restored sessions: per
// R3.5, handoff preserves the PTY's process so env stays intact.
// ---------------------------------------------------------------------------

/// Read `terminal.env_persistence.enabled` once for a spawn.
///
/// Fails safe to `false`, matching the `EnvChanged` ingress gate: a config
/// we cannot read means every env event is dropped server-side, so neither
/// the restore-apply nor the shells' snapshot machinery should run. Reading
/// from disk here is fine — this is session creation, not a hot path.
///
/// Deliberately not served from [`crate::config::CurrentConfig`]: that gate
/// re-reads the file on every event, and a spawn that trusted the last
/// applied config while the gate read a changed or broken file would start a
/// shell's snapshot machinery for events the server then drops. The two
/// reads move together or not at all.
fn env_persistence_enabled() -> bool {
    match scribe_common::config::load_config() {
        Ok(cfg) => cfg.terminal.env_persistence.enabled,
        Err(e) => {
            tracing::warn!(
                target: "scribe_server::session_manager",
                error = ?e,
                "load_config failed during spawn; env persistence gated off for this shell"
            );
            false
        }
    }
}

/// Decrypt the per-session env envelope, write a shell-source-compatible
/// temp file, and return the absolute path. The launch's supported post-startup
/// consumer — shell integration for plain sessions and AI bash, or the server
/// preamble for AI zsh/fish — applies the delta and unlinks the file.
///
/// The caller feature-gates the call; this helper returns `None` (via early
/// returns) when:
///   * no envelope exists for this launch (normal first-time session state);
///   * the keystore is unavailable / decrypt fails (FR-016 fail-safe);
///   * `XDG_RUNTIME_DIR` is unavailable; or
///   * writing the temp file fails.
///
/// In every failure case the session still spawns successfully with rc
/// defaults — graceful degradation per the fail-safe contract.
async fn prepare_restore_env_file(
    window_id: WindowId,
    session_id: SessionId,
    env_envelope_id: &str,
    kind: ShellKind,
) -> Option<std::path::PathBuf> {
    let delta = match crate::env_store::store::read_envelope(window_id, env_envelope_id).await {
        Ok(Some(d)) => d,
        Ok(None) => return None,
        Err(e) => {
            tracing::warn!(
                target: "scribe_server::session_manager",
                error = ?e,
                ?session_id,
                window_id = ?window_id,
                env_envelope_id,
                "read_envelope failed during restore; spawning without env apply (fail-safe)"
            );
            return None;
        }
    };

    let Some(runtime_dir) = runtime_dir_for_env_apply() else {
        tracing::warn!(
            target: "scribe_server::session_manager",
            "no XDG_RUNTIME_DIR available; env-restore deferred"
        );
        return None;
    };

    let pid = std::process::id();
    let extension = restore_env_file_extension(kind);
    let file_name = format!("{session_id}-{pid}.{extension}");
    let body = render_restore_env_source(kind, &delta);

    // The shell integration unlinks the file on the consume path; a minute is
    // a generous grace for a shell that never gets that far.
    let grace = std::time::Duration::from_mins(1);
    tokio::task::spawn_blocking(move || stage_private_file(&runtime_dir, &file_name, &body, grace))
        .await
        .map_err(|e| std::io::Error::other(format!("blocking panic: {e}")))
        .flatten()
        .inspect_err(|e| {
            tracing::warn!(
                target: "scribe_server::session_manager",
                error = ?e,
                "write env-apply file failed"
            );
        })
        .ok()
}

/// Write `body` to a one-use file only this user can read, and return its path.
///
/// Whoever consumes the file removes it. Defensive cleanup: if that never
/// happens (e.g. the shell was killed while starting), it is removed after
/// `grace` so the directory does not accumulate cruft.
fn stage_private_file(
    dir: &Path,
    file_name: &str,
    body: &str,
    grace: std::time::Duration,
) -> std::io::Result<std::path::PathBuf> {
    ensure_runtime_subdir(dir)?;
    let path = dir.join(file_name);
    write_private_owner_only(&path, body).inspect_err(|_| _ = std::fs::remove_file(&path))?;
    remove_file_after(path.clone(), grace);
    Ok(path)
}

fn remove_file_after(path: std::path::PathBuf, grace: std::time::Duration) {
    tokio::spawn(async move {
        tokio::time::sleep(grace).await;
        _ = tokio::fs::remove_file(&path).await;
    });
}

/// Per-user, per-flavor env-apply staging directory under
/// `$XDG_RUNTIME_DIR/<flavor>/env-apply/`. Flavor segment matches the
/// install-flavor slug used elsewhere (e.g. by `env_store::store`), so
/// stable and `scribe-dev` cannot collide on the same login user.
fn runtime_dir_for_env_apply() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from)?;
    let flavor = scribe_common::app::current_identity().slug();
    Some(base.join(flavor).join("env-apply"))
}

/// Create a staging directory (and any missing parents) with 0o700 perms.
/// Idempotent: re-applies the mode if the dir already existed with a wider
/// mask.
fn ensure_runtime_subdir(p: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(p)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = std::fs::metadata(p)?.permissions();
        perms.set_mode(0o700);
        std::fs::set_permissions(p, perms)?;
    }
    Ok(())
}

/// Write `content` to `path` with create-or-truncate semantics and 0o600
/// perms (owner-only) on Unix. fsynced before returning so the temp file is
/// durable before the shell tries to source it.
fn write_private_owner_only(path: &std::path::Path, content: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(content.as_bytes())?;
    f.sync_all()
}

const RESTORE_HEADER: &str = "# Scribe env restore — applied after shell startup, then unlinked.\n";

/// File-name extension for the staged restore file.
///
/// PowerShell is the reason this varies at all: `.` on a path whose
/// extension is not `.ps1` is resolved as a native command instead of a
/// script, which for a non-executable POSIX file is a silent no-op rather
/// than an error. Fish and Nushell are given honest extensions for the
/// same reason a `.sh` would be misleading — the bodies are not POSIX.
fn restore_env_file_extension(kind: ShellKind) -> &'static str {
    match kind {
        ShellKind::Fish => "fish",
        ShellKind::Nushell => "json",
        ShellKind::PowerShell => "ps1",
        ShellKind::Bash | ShellKind::Zsh | ShellKind::Unknown => "sh",
    }
}

/// Render a `TerminalEnvDelta` in the syntax the target shell actually
/// speaks — see `specs/006-persist-terminal-env/contracts/
/// hook-event-additions.md`.
///
/// Fish has no `export`/`unset`, PowerShell has neither plus a different
/// quoting rule, and Nushell cannot `source` a runtime-computed path at
/// all, so it gets JSON that its integration script parses and feeds to
/// `load-env`/`hide-env`.
fn render_restore_env_source(
    kind: ShellKind,
    delta: &crate::env_store::delta::TerminalEnvDelta,
) -> String {
    match kind {
        ShellKind::Fish => render_fish_restore(delta),
        ShellKind::Nushell => render_nushell_restore(delta),
        ShellKind::PowerShell => render_powershell_restore(delta),
        ShellKind::Bash | ShellKind::Zsh | ShellKind::Unknown => render_posix_restore(delta),
    }
}

/// Reject names that are not `[A-Za-z_][A-Za-z0-9_]*`.
///
/// The delta is built from whatever the shell reported as exported, which
/// on bash includes exported-function entries such as `BASH_FUNC_foo%%`.
/// No shell can assign those by name, and interpolating them into a file
/// the shell then sources would turn a variable name into executable
/// syntax, so they are dropped instead of rendered.
fn is_assignable_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// POSIX `export`/`unset` for bash and zsh. Inside a single-quoted string
/// single quotes are escaped by closing the quote, inserting a
/// backslash-quoted single quote, and reopening — the canonical `'\''`
/// idiom. Newlines, tabs, spaces, slashes, and `$` are literal there.
fn render_posix_restore(delta: &crate::env_store::delta::TerminalEnvDelta) -> String {
    use std::fmt::Write as _;
    let mut out = String::from(RESTORE_HEADER);
    for (name, value) in delta.added.iter().filter(|(name, _)| is_assignable_env_name(name)) {
        let escaped = value.replace('\'', "'\\''");
        _ = writeln!(out, "export {name}='{escaped}'");
    }
    for name in delta.removed.iter().filter(|name| is_assignable_env_name(name)) {
        _ = writeln!(out, "unset {name}");
    }
    out
}

/// Fish `set -gx` / `set -e`. Fish single quotes recognise exactly two
/// escapes, `\\` and `\'`; everything else — newlines included — is
/// literal, so backslash must be doubled before quotes are escaped.
fn render_fish_restore(delta: &crate::env_store::delta::TerminalEnvDelta) -> String {
    use std::fmt::Write as _;
    let mut out = String::from(RESTORE_HEADER);
    for (name, value) in delta.added.iter().filter(|(name, _)| is_assignable_env_name(name)) {
        let escaped = value.replace('\\', "\\\\").replace('\'', "\\'");
        _ = writeln!(out, "set -gx {name} '{escaped}'");
    }
    for name in delta.removed.iter().filter(|name| is_assignable_env_name(name)) {
        _ = writeln!(out, "set -e {name}");
    }
    out
}

/// PowerShell env-drive assignment. A single-quoted PowerShell string is
/// verbatim apart from `'`, which doubles; the `${env:NAME}` form is used
/// over `$env:NAME` so a name is never re-parsed as an expression.
fn render_powershell_restore(delta: &crate::env_store::delta::TerminalEnvDelta) -> String {
    use std::fmt::Write as _;
    let mut out = String::from(RESTORE_HEADER);
    for (name, value) in delta.added.iter().filter(|(name, _)| is_assignable_env_name(name)) {
        let escaped = value.replace('\'', "''");
        _ = writeln!(out, "${{env:{name}}} = '{escaped}'");
    }
    for name in delta.removed.iter().filter(|name| is_assignable_env_name(name)) {
        _ = writeln!(out, "Remove-Item -LiteralPath 'env:{name}' -ErrorAction SilentlyContinue");
    }
    out
}

/// Nushell reads the delta as JSON rather than as script.
///
/// `source` in nushell resolves at parse time and refuses a runtime path,
/// so the integration script cannot dot-source anything; it used to
/// hand-parse the POSIX file instead, which lost `'\''` sequences and any
/// value spanning more than one line. JSON removes the parser entirely.
fn render_nushell_restore(delta: &crate::env_store::delta::TerminalEnvDelta) -> String {
    let filtered = crate::env_store::delta::TerminalEnvDelta {
        added: delta
            .added
            .iter()
            .filter(|(name, _)| is_assignable_env_name(name))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect(),
        removed: delta
            .removed
            .iter()
            .filter(|name| is_assignable_env_name(name))
            .cloned()
            .collect(),
    };
    // Serializing a `BTreeMap<String, String>` + `BTreeSet<String>` cannot
    // fail; an empty object still parses to an empty delta on the nu side.
    serde_json::to_string(&filtered).unwrap_or_else(|_| "{}".to_owned())
}

#[cfg(test)]
mod tests_apply {
    use std::collections::{BTreeMap, BTreeSet};

    use crate::env_store::delta::TerminalEnvDelta;
    use crate::shell_integration::ShellKind;

    use super::{render_restore_env_source, restore_env_file_extension};

    fn sample_delta() -> TerminalEnvDelta {
        let mut added = BTreeMap::new();
        added.insert("FOO".to_owned(), "bar".to_owned());
        added.insert("PATH".to_owned(), "/a:/b".to_owned());
        added.insert("WITH_BACKSLASH".to_owned(), r"C:\tmp\x".to_owned());
        added.insert("WITH_MULTILINE".to_owned(), "one\ntwo".to_owned());
        added.insert("WITH_QUOTE".to_owned(), "it's value".to_owned());
        added.insert("WITH_SPACES".to_owned(), "hello world".to_owned());
        let mut removed = BTreeSet::new();
        removed.insert("STALE".to_owned());
        TerminalEnvDelta { added, removed }
    }

    #[test]
    fn posix_restore_quotes_values_correctly() {
        let s = render_restore_env_source(ShellKind::Bash, &sample_delta());
        assert!(s.contains("export FOO='bar'"), "{s}");
        assert!(s.contains("export PATH='/a:/b'"), "{s}");
        assert!(s.contains("export WITH_QUOTE='it'\\''s value'"), "{s}");
        assert!(s.contains("export WITH_SPACES='hello world'"), "{s}");
        assert!(s.contains("export WITH_MULTILINE='one\ntwo'"), "{s}");
        assert!(s.contains(r"export WITH_BACKSLASH='C:\tmp\x'"), "{s}");
        assert!(s.contains("unset STALE"), "{s}");
        assert_eq!(restore_env_file_extension(ShellKind::Zsh), "sh");
    }

    #[test]
    fn fish_restore_uses_set_and_escapes_backslashes() {
        let s = render_restore_env_source(ShellKind::Fish, &sample_delta());
        assert!(s.contains("set -gx FOO 'bar'"), "{s}");
        assert!(s.contains("set -gx WITH_QUOTE 'it\\'s value'"), "{s}");
        assert!(s.contains("set -gx WITH_MULTILINE 'one\ntwo'"), "{s}");
        assert!(s.contains(r"set -gx WITH_BACKSLASH 'C:\\tmp\\x'"), "{s}");
        assert!(s.contains("set -e STALE"), "{s}");
        assert!(!s.contains("export "), "fish has no export builtin: {s}");
        assert_eq!(restore_env_file_extension(ShellKind::Fish), "fish");
    }

    #[test]
    fn powershell_restore_uses_env_drive_and_doubles_quotes() {
        let s = render_restore_env_source(ShellKind::PowerShell, &sample_delta());
        assert!(s.contains("${env:FOO} = 'bar'"), "{s}");
        assert!(s.contains("${env:WITH_QUOTE} = 'it''s value'"), "{s}");
        assert!(s.contains("${env:WITH_MULTILINE} = 'one\ntwo'"), "{s}");
        assert!(s.contains(r"${env:WITH_BACKSLASH} = 'C:\tmp\x'"), "{s}");
        assert!(
            s.contains("Remove-Item -LiteralPath 'env:STALE' -ErrorAction SilentlyContinue"),
            "{s}"
        );
        assert_eq!(restore_env_file_extension(ShellKind::PowerShell), "ps1");
    }

    #[test]
    fn nushell_restore_is_json() {
        let s = render_restore_env_source(ShellKind::Nushell, &sample_delta());
        let parsed: TerminalEnvDelta = serde_json::from_str(&s).expect("nu payload is JSON");
        assert_eq!(parsed, sample_delta());
        assert_eq!(restore_env_file_extension(ShellKind::Nushell), "json");
    }

    /// `compgen -e` reports bash's exported functions as `BASH_FUNC_x%%`,
    /// whose value is a function body. Rendering that as an assignment
    /// would splice shell syntax into a file the shell then sources.
    #[test]
    fn unassignable_names_are_dropped_from_every_dialect() {
        let mut added = BTreeMap::new();
        added.insert("BASH_FUNC_evil%%".to_owned(), "() { :; }".to_owned());
        added.insert("KEEP".to_owned(), "ok".to_owned());
        let mut removed = BTreeSet::new();
        removed.insert("BASH_FUNC_gone%%".to_owned());
        let delta = TerminalEnvDelta { added, removed };
        for kind in [ShellKind::Bash, ShellKind::Fish, ShellKind::PowerShell, ShellKind::Nushell] {
            let s = render_restore_env_source(kind, &delta);
            assert!(!s.contains("BASH_FUNC"), "{kind:?} rendered a function export: {s}");
            assert!(s.contains("KEEP"), "{kind:?} dropped a legitimate name: {s}");
        }
    }
}

/// Round-trips a rendered restore file through the real interpreter of
/// every supported shell. String assertions alone cannot catch this
/// finding class: pwsh dot-sourcing a POSIX `.sh` file raised no error
/// and applied nothing, and fish silently ignored `export`.
#[cfg(test)]
mod tests_apply_shells {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::env_store::delta::TerminalEnvDelta;
    use crate::shell_integration::ShellKind;
    use crate::shell_integration::desktop_isolation::{scrub_desktop_env, seal_child};

    use super::{render_restore_env_source, restore_env_file_extension};

    const QUOTE_VALUE: &str = "it's \"value\"";
    const MULTI_VALUE: &str = "one\ntwo";
    const BACKSLASH_VALUE: &str = r"C:\tmp\x";
    const UNSET_MARKER: &str = "!unset";

    fn probe_delta() -> TerminalEnvDelta {
        let mut added = BTreeMap::new();
        added.insert("SCRIBE_PROBE_QUOTE".to_owned(), QUOTE_VALUE.to_owned());
        added.insert("SCRIBE_PROBE_MULTI".to_owned(), MULTI_VALUE.to_owned());
        added.insert("SCRIBE_PROBE_BS".to_owned(), BACKSLASH_VALUE.to_owned());
        let mut removed = BTreeSet::new();
        removed.insert("SCRIBE_PROBE_STALE".to_owned());
        TerminalEnvDelta { added, removed }
    }

    fn interpreter_available(binary: &str) -> bool {
        let mut command = Command::new(binary);
        command.arg("--version").stdout(Stdio::null()).stderr(Stdio::null());
        scrub_desktop_env(&mut command);
        command.status().is_ok_and(|status| status.success())
    }

    fn scratch_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
        let dir = std::env::temp_dir()
            .join(format!("scribe-restore-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    /// A child process inherits exported variables only, so reading the
    /// probes back out of one proves the restore file exported rather
    /// than merely assigned them.
    fn restore_env_recorder() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/restore-env-recorder.sh")
    }

    fn stage_restore_file(dir: &Path, kind: ShellKind, extension: &str) -> PathBuf {
        let path = dir.join(format!("restore.{extension}"));
        std::fs::write(&path, render_restore_env_source(kind, &probe_delta()))
            .expect("write restore file");
        path
    }

    /// Runs `driver` under `binary` and returns the four probe values the
    /// recorder observed, in `[quote, multi, backslash, stale]` order.
    /// The driver keeps a shell-appropriate extension because `pwsh -File`
    /// refuses anything but `.ps1`.
    fn run_driver(
        binary: &str,
        args: &[&str],
        dir: &Path,
        driver_name: &str,
        driver: &str,
    ) -> [String; 4] {
        let driver_path = dir.join(driver_name);
        std::fs::write(&driver_path, driver).expect("write driver");
        let out = dir.join("record.bin");
        _ = std::fs::remove_file(&out);

        let mut command = Command::new(binary);
        command
            .args(args)
            .arg(&driver_path)
            .env_remove("SCRIBE_PROBE_QUOTE")
            .env_remove("SCRIBE_PROBE_MULTI")
            .env_remove("SCRIBE_PROBE_BS")
            .env_remove("SCRIBE_PROBE_STALE")
            .env("SCRIBE_RECORD_PATH", &out)
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        seal_child(&mut command);
        let result = command.output().expect("run driver");
        assert!(
            result.status.success(),
            "{binary} driver exited with {}: {}",
            result.status,
            String::from_utf8_lossy(&result.stderr)
        );

        let raw = std::fs::read(&out).unwrap_or_default();
        let fields: Vec<String> = raw
            .split(|byte| *byte == 0)
            .map(|field| String::from_utf8_lossy(field).into_owned())
            .collect();
        let at = |i: usize| fields.get(i).cloned().unwrap_or_default();
        [at(0), at(1), at(2), at(3)]
    }

    fn assert_probes_restored(shell: &str, probes: &[String; 4]) {
        assert_eq!(probes[0], QUOTE_VALUE, "{shell} lost the quote-bearing value");
        assert_eq!(probes[1], MULTI_VALUE, "{shell} lost the multi-line value");
        assert_eq!(probes[2], BACKSLASH_VALUE, "{shell} lost the backslash value");
        assert_eq!(probes[3], UNSET_MARKER, "{shell} failed to erase the removed variable");
    }

    fn run_posix_case(shell: &str, kind: ShellKind, args: &[&str]) {
        if !interpreter_available(shell) {
            return;
        }
        let dir = scratch_dir(shell);
        let recorder = restore_env_recorder();
        let restore = stage_restore_file(&dir, kind, restore_env_file_extension(kind));
        let driver = format!(
            "export SCRIBE_PROBE_STALE=preexisting\n. '{}'\n'{}' \"$SCRIBE_RECORD_PATH\"\n",
            restore.display(),
            recorder.display(),
        );
        let probes = run_driver(shell, args, &dir, "driver.sh", &driver);
        std::fs::remove_dir_all(&dir).expect("clean scratch dir");
        assert_probes_restored(shell, &probes);
    }

    /// Arguments a shell would change if it ever parsed or expanded them.
    const HOSTILE_ARGS: [&str; 14] = [
        "$(touch pwned)",
        "a; b",
        "",
        "it's",
        "\"q\"",
        "-x",
        "*",
        "~",
        "~/x",
        "[ab]*",
        "`",
        "\\n",
        "é",
        // PowerShell's own JSON reader would make this a date.
        "2026-01-02T03:04:05Z",
    ];

    /// A startup file that exports `RC_RAN` and shadows the resumed program
    /// and the words the fixed command text could be broken with.
    fn shadowing_startup_file(kind: ShellKind) -> &'static str {
        match kind {
            ShellKind::Fish => "set -gx RC_RAN yes\nfunction resumed; echo shadowed; end\n",
            ShellKind::Nushell => {
                "$env.RC_RAN = 'yes'\ndef resumed [...rest] { print shadowed }\nalias open = echo aliased\nalias rm = echo aliased\n"
            }
            ShellKind::PowerShell => {
                "$env:RC_RAN = 'yes'\nfunction resumed { 'shadowed' }\nfunction Get-Command { 'shadowed' }\n"
            }
            _ => {
                "export RC_RAN=yes\nresumed() { echo shadowed; }\nalias exec='echo aliased'\nalias command='echo aliased'\nalias exit='echo aliased'\n"
            }
        }
    }

    /// Runs the resume argv under the real shell with a startup file that
    /// shadows the program with a function and the words the fixed command
    /// text is built from. String assertions cannot show that the program on
    /// `PATH` still runs and receives every argument untouched.
    fn run_resume_case(shell: &str, kind: ShellKind, rc_file: &str, rc_env: &str) {
        if !interpreter_available(shell) {
            return;
        }
        let dir = scratch_dir(&format!("resume-{shell}"));
        let out = dir.join("argv.txt");
        let program = dir.join("bin/resumed");
        std::fs::create_dir_all(dir.join("bin")).expect("bin dir");
        std::fs::write(
            &program,
            "#!/bin/sh\n{ printf '%s%s' \"$RC_RAN\" \"$SCRIBE_RESUME_ARGS_FILE\"; \
             for a in \"$@\"; do printf '[%s]' \"$a\"; done; } > \"$OUT\"\nexit 7\n",
        )
        .expect("write program");
        std::fs::set_permissions(&program, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("chmod program");
        let rc = dir.join(rc_file);
        std::fs::create_dir_all(rc.parent().expect("rc dir")).expect("rc dir");
        std::fs::write(&rc, shadowing_startup_file(kind)).expect("write rc");

        let resume = super::ResumeProgram {
            argv: std::iter::once("resumed").chain(HOSTILE_ARGS).map(String::from).collect(),
            cwd: None,
        };
        let mut command = Command::new(shell);
        if kind == ShellKind::Bash {
            command.arg("--rcfile").arg(&rc);
        }
        command
            .args(super::resume_exec_args(kind, &resume).expect("resume argv"))
            .current_dir(&dir)
            .env(
                "PATH",
                format!("{}:{}", dir.join("bin").display(), std::env::var("PATH").expect("PATH")),
            )
            .env("HOME", &dir)
            .env("XDG_CONFIG_HOME", dir.join(".config"))
            .env(rc_env, rc.parent().expect("rc dir"))
            .env("OUT", &out)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        scrub_desktop_env(&mut command);
        let stage = |argv: &[String]| {
            super::stage_resume_args(&dir.join("staged"), super::SessionId::new(), argv)
                .expect("stage resume args")
        };
        let reads_file = super::reads_resume_args_file(kind);
        if reads_file {
            command.env("SCRIBE_RESUME_ARGS_FILE", stage(&resume.argv));
        }
        // These apply the restored environment in the command text itself,
        // where it has to win over the startup file.
        let restores = matches!(kind, ShellKind::Zsh | ShellKind::Fish | ShellKind::PowerShell);
        let restore_file = restores.then(|| {
            let added = [("RC_RAN".to_owned(), "restored".to_owned())].into();
            let delta = TerminalEnvDelta { added, removed: BTreeSet::new() };
            let path = dir.join(format!("restore.{}", restore_env_file_extension(kind)));
            std::fs::write(&path, render_restore_env_source(kind, &delta)).expect("write restore");
            command.env("SCRIBE_RESTORE_ENV_DELTA_FILE", &path);
            path
        });
        let result = command.output().expect("run shell");
        let recorded = std::fs::read_to_string(&out).unwrap_or_default();
        let origin = if restores { "restored" } else { "yes" };
        let expected = format!("{origin}[{}]", HOSTILE_ARGS.join("]["));
        assert_eq!(recorded, expected, "{shell}: {}", String::from_utf8_lossy(&result.stderr));
        assert!(!dir.join("pwned").exists(), "{shell} evaluated an argument as shell source");
        assert_eq!(result.status.code(), Some(7), "{shell} lost the program's status");
        assert!(restore_file.is_none_or(|path| !path.exists()), "{shell} kept the restore file");

        if reads_file {
            // The first run consumed the file, so a second has nothing to run.
            std::fs::remove_file(&out).expect("clear record");
            let reused = command.output().expect("run shell again");
            assert!(!reused.status.success(), "{shell} ran on without its file");
            assert!(!out.exists(), "{shell} ran the command twice");
            command.env("SCRIBE_RESUME_ARGS_FILE", stage(&["no-such-program".to_owned()]));
            let missing = command.output().expect("run shell without program");
            assert!(!missing.status.success(), "{shell} hid a missing program");
        }
        std::fs::remove_dir_all(&dir).expect("clean scratch dir");
    }

    /// An AI tab has to resolve its provider the way the tab beside it would,
    /// through the user's config, and still end with the provider's status.
    // @lat: [[server#Server#Sessions#Session Creation#Tool tabs are plain tabs that run through their shell]]
    #[test]
    fn a_nushell_tool_tab_reads_the_user_s_config() {
        if !interpreter_available("nu") {
            return;
        }
        let dir = scratch_dir("nu-tool");
        let config = dir.join("nushell");
        std::fs::create_dir_all(&config).expect("config dir");
        std::fs::write(
            config.join("config.nu"),
            "$env.RC_RAN = 'yes'\ndef provider [] { ^sh -c 'printf %s \"$RC_RAN\" > \"$OUT\"; exit 7' }\n",
        )
        .expect("write config");
        let exec = super::shell_command_with_exit(ShellKind::Nushell, "provider");
        let mut command = Command::new("nu");
        command
            .args(super::tool_exec_args(ShellKind::Nushell, &exec))
            .env("HOME", &dir)
            .env("XDG_CONFIG_HOME", &dir)
            .env("OUT", dir.join("out"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        scrub_desktop_env(&mut command);
        let result = command.output().expect("run nu");
        let recorded = std::fs::read_to_string(dir.join("out")).unwrap_or_default();
        assert_eq!(recorded, "yes", "{}", String::from_utf8_lossy(&result.stderr));
        assert_eq!(result.status.code(), Some(7));
        std::fs::remove_dir_all(&dir).expect("clean scratch dir");
    }

    // @lat: [[test#Test Harness#Program Resume#A resume command reaches the shell as data]]
    #[tokio::test]
    async fn real_shells_run_the_resumed_program_with_its_arguments_untouched() {
        run_resume_case("bash", ShellKind::Bash, "bashrc", "SCRIBE_UNUSED");
        run_resume_case("zsh", ShellKind::Zsh, ".zshrc", "ZDOTDIR");
        run_resume_case("fish", ShellKind::Fish, ".config/fish/config.fish", "SCRIBE_UNUSED");
        run_resume_case("nu", ShellKind::Nushell, ".config/nushell/config.nu", "SCRIBE_UNUSED");
        run_resume_case(
            "pwsh",
            ShellKind::PowerShell,
            ".config/powershell/profile.ps1",
            "SCRIBE_UNUSED",
        );
    }

    #[test]
    fn bash_applies_rendered_restore_file() {
        run_posix_case("bash", ShellKind::Bash, &["--norc", "--noprofile"]);
    }

    #[test]
    fn zsh_applies_rendered_restore_file() {
        run_posix_case("zsh", ShellKind::Zsh, &["--no-rcs"]);
    }

    #[test]
    fn fish_applies_rendered_restore_file() {
        if !interpreter_available("fish") {
            return;
        }
        let dir = scratch_dir("fish");
        let recorder = restore_env_recorder();
        let restore = stage_restore_file(&dir, ShellKind::Fish, "fish");
        let driver = format!(
            "set -gx SCRIBE_PROBE_STALE preexisting\nbuiltin source '{}'\n'{}' \
             \"$SCRIBE_RECORD_PATH\"\n",
            restore.display(),
            recorder.display(),
        );
        let probes = run_driver("fish", &["--no-config"], &dir, "driver.fish", &driver);
        std::fs::remove_dir_all(&dir).expect("clean scratch dir");
        assert_probes_restored("fish", &probes);
    }

    #[test]
    fn powershell_applies_rendered_restore_file_only_with_a_ps1_extension() {
        if !interpreter_available("pwsh") {
            return;
        }
        let dir = scratch_dir("pwsh");
        let recorder = restore_env_recorder();
        let restore = stage_restore_file(&dir, ShellKind::PowerShell, "ps1");
        let driver = format!(
            "$env:SCRIBE_PROBE_STALE = 'preexisting'\n. '{}'\n& '{}' $env:SCRIBE_RECORD_PATH\n",
            restore.display(),
            recorder.display(),
        );
        let probes = run_driver("pwsh", &["-NoProfile", "-File"], &dir, "driver.ps1", &driver);
        assert_probes_restored("pwsh", &probes);

        // Same body, wrong extension: pwsh resolves the dot-source target
        // as a native command instead of a script and applies nothing,
        // without raising so much as a warning. Resolving it that way also
        // reaches .NET's shell-execute fallback, so this is the case that
        // needs `seal_child` to keep a desktop opener out of the loop.
        let misnamed = stage_restore_file(&dir, ShellKind::PowerShell, "sh");
        let misnamed_driver = format!(
            "$env:SCRIBE_PROBE_STALE = 'preexisting'\ntry {{ . '{}' }} catch {{ }}\n& '{}' \
             $env:SCRIBE_RECORD_PATH\n",
            misnamed.display(),
            recorder.display(),
        );
        let misnamed_probes =
            run_driver("pwsh", &["-NoProfile", "-File"], &dir, "driver.ps1", &misnamed_driver);
        std::fs::remove_dir_all(&dir).expect("clean scratch dir");
        assert_eq!(
            misnamed_probes[0], UNSET_MARKER,
            "pwsh unexpectedly dot-sourced a non-.ps1 file; the per-shell extension is moot"
        );
    }

    /// Drives the shipped `scribe.nu` applier, not a reimplementation of
    /// it: nushell cannot `source` a runtime path, so the JSON payload
    /// and its parser are a matched pair that has to be tested together.
    #[test]
    fn nushell_applies_rendered_restore_file() {
        if !interpreter_available("nu") {
            return;
        }
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../dist/shell-integration/nushell/vendor/autoload/scribe.nu");
        let dir = scratch_dir("nu");
        let recorder = restore_env_recorder();
        let restore = stage_restore_file(&dir, ShellKind::Nushell, "json");
        let driver = format!(
            "source '{}'\n$env.SCRIBE_PROBE_STALE = 'preexisting'\n__scribe-apply-restore '{}'\n\
             run-external '{}' $env.SCRIBE_RECORD_PATH\n",
            script.display(),
            restore.display(),
            recorder.display(),
        );
        let probes = run_driver("nu", &["--no-config-file"], &dir, "driver.nu", &driver);
        std::fs::remove_dir_all(&dir).expect("clean scratch dir");
        assert_probes_restored("nu", &probes);
    }
}
