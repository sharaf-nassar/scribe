//! Hot-reload handoff protocol for zero-downtime server upgrades.
//!
//! Two roles participate in a handoff:
//!
//! - **Sender** (old server): serialises session and workspace state, then
//!   transmits all PTY master file descriptors via `SCM_RIGHTS` ancillary data.
//! - **Receiver** (new server launched with `--upgrade`): connects to the
//!   handoff socket, receives the state + fds, and reconstructs sessions.
//!
//! Feature 013 (remote window control) carries NO remote-control state across a
//! handoff — neither the listener's enabled/bind flag nor any active
//! remote-connection metadata. The receiver re-derives the `[remote]` listener
//! purely from on-disk config: `run_normal_server` and `run_upgrade_receiver`
//! share `run_server_loop`, which spawns the same `remote_supervisor` in both
//! paths, so only the enabled-state survives an upgrade (via TOML, never the
//! wire). The old server's remote TCP connections drop when its process exits,
//! and the remote client auto-reconnects to the rebound listener (research D6).
//! `HandoffState` and `HANDOFF_VERSION` are therefore unchanged by that feature
//! (see `specs/013-remote-window-control/contracts/remote-protocol.md`,
//! Compatibility statement).
//!
//! Feature 014 (LAN remote window control) extends the same rule to its larger
//! surface: the per-transport LAN listener, the per-install device identity, and
//! the trusted-device / trusted-network stores all re-derive from config plus
//! on-disk state after a handoff — never from the wire. The receiver's
//! `remote_supervisor` reconciles the `[remote.lan]` transport from config and
//! re-materializes the device identity via `RemoteRuntime::identity`, whose
//! `load_or_generate` reads the keyring-sealed private key and on-disk cert, so
//! the reconstituted server presents the SAME pinned identity and a reconnecting
//! client's TLS pin still matches. `RemoteControl::new` reloads both trust stores
//! from disk (`TrustedDevicesStore::load` / `TrustedNetworksStore::load`), so an
//! already-approved device stays approved. The old server's live LAN TLS
//! connections drop when its process exits and the client auto-reconnects exactly
//! as on the tailnet path. The device keypair lives on disk/keyring, so nothing
//! LAN-related need cross the wire and `HANDOFF_VERSION` stays unchanged (see
//! `specs/014-lan-remote-control/contracts/lan-protocol.md`, Compatibility
//! statement).
//!
//! The handoff socket path is platform-specific (see `scribe_common::socket`).

use std::io::{IoSlice, IoSliceMut};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nix::sys::socket::{self, AddressFamily, Backlog, MsgFlags, SockFlag, SockType, UnixAddr};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;
use tracing::{debug, error, info, warn};
use unix_ancillary::{AncillaryData, SocketAncillary};

use scribe_common::ai_state::{AiProcessState, AiProvider};
use scribe_common::app::current_identity;
use scribe_common::error::ScribeError;
use scribe_common::ids::{SessionId, WindowId, WorkspaceId};
use scribe_common::protocol::{SessionContext, ShellTool};
use scribe_common::screen::ScreenSnapshot;
use scribe_common::screen_replay::SessionReplay;
use scribe_common::socket::{current_uid, handoff_socket_path, server_socket_path};

pub use crate::workspace_manager::HandoffWindowState;

use crate::ipc_server::{LiveSessionRegistry, SocketTakeover};
use crate::state_dump::ReplayCache;
use crate::workspace_manager::WorkspaceManager;
use crate::workspace_transfer::{TransferGate, TransferLedgerEntry};

// ── Wire types ──────────────────────────────────────────────────────

/// Current handoff protocol version. Bump when the serialised format changes.
///
/// v6 switched the wire from positional (`rmp_serde::to_vec`, `MessagePack`
/// array) to named (`rmp_serde::to_vec_named`, `MessagePack` map). With named
/// encoding, additive `#[serde(default)]` fields survive across versions
/// regardless of position — pre-v6 the wire was positional, so any field
/// insertion in the middle of `HandoffState`/`HandoffSession` silently
/// misaligned every later field even when the new field had `#[serde(default)]`
/// (see commit history for `session_replay` and `task_label`, both of which
/// were inserted mid-struct without breaking the version number).
///
/// Hot-reload from a pre-v6 sender is best-effort: `rmp_serde::from_slice`
/// can decode either an array or a map, but the pre-v6 struct shape may not
/// match the current one. When deserialization fails the error is propagated
/// verbatim (no more "version mismatch" masking) and the scribe-client
/// `wait_for_refreshed_server` path on macOS detects the stuck old server and
/// asks the user to approve a cold restart instead of terminating it.
///
/// Features 013 (tailnet) and 014 (LAN) remote window control added no fields
/// to the handoff shape — the remote/LAN listener state, the per-install device
/// identity, and the trusted-device/-network stores are all re-derived from
/// config and on-disk state by the receiver rather than carried on the wire (see
/// the module docs and [`HandoffState`]) — so this stays at v6.
///
/// Spec 017 US7-2 added [`HandoffSession::child_identity`], which also stays at
/// v6: named encoding fills a missing `#[serde(default)]` field from either
/// direction, and the receiver treats an absent identity as "unproven" rather
/// than as a decode failure. Bump ONLY when the serialised shape changes in a
/// way `#[serde(default)]` cannot absorb.
///
/// Spec 020 added [`HandoffSession::image_state`], which is additive in the
/// same `#[serde(default)]` sense — but only in one direction. A v6 server
/// silently ignores it, so image-bearing payloads declare v7 while image-free
/// payloads remain v6.
///
/// Pi provider state adds an enum value an older receiver cannot deserialize.
/// Any payload carrying [`AiProvider::Pi`] therefore declares v8. A v8 receiver
/// still accepts v6 and v7 senders for forward upgrades, while v6/v7 receivers
/// refuse v8 before acknowledging so the current server keeps running.
pub const HANDOFF_VERSION: u32 = 8;

/// Version a payload carrying terminal image state declares.
const HANDOFF_VERSION_WITH_IMAGES: u32 = 7;

/// Version an image-free, pre-Pi payload declares.
const HANDOFF_VERSION_WITHOUT_IMAGES: u32 = 6;

/// Version a payload must declare for the sessions it actually carries.
///
/// For pre-Pi state, turning the master image switch off makes the next
/// upgrade payload v6 again, so an older server accepts it.
// @lat: [[terminal-images#Terminal Images#Image State Across Handoff]]
#[must_use]
pub fn handoff_state_version(sessions: &[HandoffSession]) -> u32 {
    if sessions.iter().any(session_carries_pi_provider) {
        HANDOFF_VERSION
    } else if sessions.iter().any(|session| session.image_state.is_some()) {
        HANDOFF_VERSION_WITH_IMAGES
    } else {
        HANDOFF_VERSION_WITHOUT_IMAGES
    }
}

fn session_carries_pi_provider(session: &HandoffSession) -> bool {
    session.ai_state.as_ref().map(|state| state.provider) == Some(AiProvider::Pi)
        || session.ai_provider_hint == Some(AiProvider::Pi)
}

/// Whether a receiver supporting `supported` accepts a payload at `version`.
///
/// Pre-Pi receivers keep their N/N-1 contract. The v8 receiver additionally
/// accepts v6 because an old sender deliberately emits v6 for image-free state.
/// Newer payloads are always refused, preserving safe downgrade behavior.
// @lat: [[terminal-images#Terminal Images#Image State Across Handoff]]
#[must_use]
pub const fn handoff_version_accepted(version: u32, supported: u32) -> bool {
    version == supported
        || version == supported.saturating_sub(1)
        || (supported == HANDOFF_VERSION && version == HANDOFF_VERSION_WITHOUT_IMAGES)
}

/// Magic bytes the receiver sends to request an upgrade.
const UPGRADE_REQUEST: &[u8] = b"SCRIBE_UPGRADE";

/// Command-line flag required on handoff receivers.
const UPGRADE_ARG: &str = "--upgrade";

/// Magic bytes the receiver sends after successful fd reception.
const ACK: &[u8] = b"ACK";

/// Maximum serialised state size we accept (256 MiB). Prevents a rogue peer
/// from making us allocate unbounded memory.
const MAX_STATE_SIZE: u32 = 256 * 1024 * 1024;

/// Maximum number of PTY fds the receiver accepts in a single handoff. A
/// sanity bound on an untrusted count, looser than what a sender can actually
/// transmit; see [`MAX_HANDOFF_FDS`].
const MAX_FDS: usize = 1024;

/// The most PTY fds one handoff can carry.
///
/// The sender passes every fd in a single `SCM_RIGHTS` message, and Linux
/// refuses a message with more than `SCM_MAX_FD` (253) descriptors with
/// `EINVAL`. A server holding more sessions than this could never be upgraded
/// hot, so the session cap is held at or below it
/// ([`crate::fd_budget::session_cap_ceiling`]).
pub const MAX_HANDOFF_FDS: usize = 253;

/// How long the sender waits for a connected peer's upgrade request.
///
/// A real receiver sends its fourteen bytes the moment it connects, and
/// nothing has been snapshotted or paused yet, so this can be short.
const HANDOFF_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the whole state-and-fds send may take.
///
/// The receiver has not touched the IPC socket path while it is still reading
/// state, so giving up here is clean: it sees the connection close and exits.
const HANDOFF_SEND_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the sender waits for the receiver's ACK after the fds are sent.
///
/// Deliberately as patient as the Debian hot-reload watchdog
/// (`HOT_RELOAD_READY_TIMEOUT_SECS`), which gives up on the same receiver
/// after the same thirty seconds and cold-restarts. Normally the ACK arrives
/// in well under a second.
///
/// Giving up is made safe on both ends, because the receiver renames its
/// listener over the live IPC socket path just before it sends the ACK. The
/// sender closes the socket the moment it stops waiting, before it resumes
/// its readers, and takes an ACK that had already arrived as success
/// ([`close_peer_unless_acknowledged`]). After refusing a late ACK it
/// cancels any pending rename and restores the original listener, even
/// if the receiver is stopped between publication and ACK.
const HANDOFF_ACK_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the listener waits before retrying an `accept` that failed for a
/// reason that may clear (fd exhaustion, an aborted connection).
const HANDOFF_ACCEPT_RETRY_PAUSE: Duration = Duration::from_secs(1);

/// Bytes sent alongside the `SCM_RIGHTS` message that carries the PTY fds.
const FDS_MARKER: &[u8] = b"fds";

/// The sender's bounds, bundled so tests can shrink them.
#[derive(Clone, Copy)]
pub(crate) struct HandoffTimeouts {
    /// Bound on the reader park; see
    /// [`crate::ipc_server::READER_PAUSE_TIMEOUT`].
    pub(crate) reader_pause: Duration,
    pub(crate) request: Duration,
    pub(crate) send: Duration,
    pub(crate) ack: Duration,
}

impl HandoffTimeouts {
    pub(crate) const PRODUCTION: Self = Self {
        reader_pause: crate::ipc_server::READER_PAUSE_TIMEOUT,
        request: HANDOFF_REQUEST_TIMEOUT,
        send: HANDOFF_SEND_TIMEOUT,
        ack: HANDOFF_ACK_TIMEOUT,
    };
}

/// Complete serialised server state for a handoff.
///
/// Features 013 (tailnet) and 014 (LAN) remote window control intentionally add
/// nothing here: no remote/LAN listener enabled/bind flag, no active
/// remote-connection metadata, no device identity, and no trust-store contents.
/// The receiver re-derives the `[remote]` and `[remote.lan]` listeners purely
/// from config via the shared `remote_supervisor` startup, reloads the device
/// identity from the keyring/disk and the trusted-device/-network stores from
/// disk, and dropped remote/LAN connections recover through the client's
/// auto-reconnect loop (contracts Compatibility statements; research D6).
/// Carrying any of that state would force a `HANDOFF_VERSION` bump for no
/// benefit.
#[derive(Serialize, Deserialize)]
pub struct HandoffState {
    pub version: u32,
    pub sessions: Vec<HandoffSession>,
    pub workspaces: Vec<HandoffWorkspace>,
    /// Legacy single workspace tree — used as fallback when no per-window
    /// trees exist.
    pub workspace_tree: Option<scribe_common::protocol::WorkspaceTreeNode>,
    /// Per-window state: which sessions belong to which window, and each
    /// window's workspace tree.
    #[serde(default)]
    pub windows: Vec<HandoffWindowState>,
    /// Active GitHub CI windows contain no credential and re-poll on takeover.
    #[serde(default)]
    pub ci_windows: Vec<crate::github_ci::HandoffCiWindow>,
    /// Bounded workspace transaction result ledger, so a transfer or move ACK
    /// lost across an upgrade still deduplicates the client's retry. Additive
    /// `#[serde(default)]` — an older peer simply starts with an empty ledger.
    #[serde(default)]
    pub transfer_ledger: Vec<TransferLedgerEntry>,
}

/// Per-session state transferred during handoff.
#[derive(Serialize, Deserialize)]
pub struct HandoffSession {
    pub session_id: SessionId,
    pub workspace_id: WorkspaceId,
    pub child_pid: u32,
    /// Per-boot identity token for `child_pid`, captured when the child was
    /// spawned (spec 017 US7-2). The receiver re-reads it before hanging the
    /// child up at close time, so a recycled PID is never signalled.
    ///
    /// `#[serde(default)]` — absent on payloads from senders that predate the
    /// field, and `None` on platforms that cannot report a start time. Either
    /// way the successor cannot prove the PID is still this child, so it skips
    /// the close-time SIGHUP and logs instead of signalling blind.
    #[serde(default)]
    pub child_identity: Option<crate::child_identity::ChildIdentity>,
    pub cols: u16,
    pub rows: u16,
    #[serde(default)]
    pub cell_width: u16,
    #[serde(default)]
    pub cell_height: u16,
    /// Retired v4 per-cell screen payload, kept only so the wire shape stays
    /// stable for N-1 peers. Every sender since v5 writes `None`, and v4 is
    /// below the accepted handoff versions, so receivers never read it.
    pub snapshot: Option<ScreenSnapshot>,
    /// Replay payload (zstd-compressed ANSI produced by `snapshot_to_ansi`),
    /// the only carrier of pre-handoff screen content. A session whose replay
    /// is absent or undecodable is restored with a blank screen.
    #[serde(default)]
    pub session_replay: Option<Arc<SessionReplay>>,
    /// Last-known terminal title. `#[serde(default)]` for backward compat with
    /// old servers that did not include this field.
    #[serde(default)]
    pub title: Option<String>,
    /// Last-known OSC 0/1 icon/tab title.
    #[serde(default)]
    pub icon_title: Option<String>,
    /// Last-known session shell name. `#[serde(default)]` for backward compat.
    #[serde(default = "default_shell_name")]
    pub shell_name: String,
    /// Last-known provider task label. `#[serde(default)]` for backward compat.
    #[serde(default)]
    pub task_label: Option<String>,
    /// Legacy Codex task label. `#[serde(default)]` for backward compat.
    #[serde(default)]
    pub codex_task_label: Option<String>,
    /// Last-known working directory. `#[serde(default)]` for backward compat.
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    /// Last-known remote/tmux context. `#[serde(default)]` for backward compat.
    #[serde(default)]
    pub context: Option<SessionContext>,
    /// Last-known AI process state. `#[serde(default)]` for backward compat.
    #[serde(default)]
    pub ai_state: Option<AiProcessState>,
    /// Launch-time AI provider hint. `#[serde(default)]` for backward compat.
    #[serde(default)]
    pub ai_provider_hint: Option<AiProvider>,
    /// Launch-only tool identity. `#[serde(default)]` keeps older handoffs
    /// compatible; AI metadata remains authoritative if both are present.
    #[serde(default)]
    pub shell_tool: Option<ShellTool>,
    /// Prompt history for the running conversation, carried so a server
    /// upgrade leaves every AI pane's prompt bar intact. `#[serde(default)]`
    /// for backward compat: a sender that predates the field just means the
    /// first prompt after the upgrade rebuilds the history.
    #[serde(default)]
    pub prompt_state: Option<scribe_common::protocol::SessionPromptState>,
    /// Stable owner and envelope coordinates used by env persistence cleanup.
    /// Older senders omit both, so restore falls back to workspace membership
    /// for the window and keeps the previous no-envelope behavior.
    #[serde(default)]
    pub env_window_id: Option<WindowId>,
    #[serde(default)]
    pub env_envelope_id: Option<String>,
    /// Committed image scene, paused framing, and any in-flight chunked
    /// transfer (spec 020). `#[serde(default)]` so a pre-image sender restores
    /// as a session with an empty scene rather than failing to decode.
    ///
    /// Present only while the master image switch is on; its presence is what
    /// lifts the payload to v7 and blocks a rollback that would drop it.
    ///
    /// `skip_serializing_if` matters as much as `default`: an image-free
    /// payload must omit this key, or an old receiver would silently discard
    /// image state while accepting the payload as compatible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_state: Option<crate::terminal_image_handoff::SessionImageHandoff>,
    /// Original launch intent, appended to preserve older positional fields.
    #[serde(default)]
    pub ai_launch_origin: Option<bool>,
    /// Absent on older senders: preserve their known CWD rather than probing the outer shell.
    #[serde(default)]
    pub cwd_reported: Option<bool>,
    /// The pane's Program Resume token and records, appended like the fields
    /// above so older positional layouts keep their places. `#[serde(default)]`: a
    /// sender that predates the field hands over a pane that was given no
    /// token, and an older receiver simply stops believing its reports.
    #[serde(default)]
    pub program_resume: crate::program_resume::ProgramResumeState,
}

fn default_shell_name() -> String {
    String::from("shell")
}

#[cfg(test)]
impl HandoffSession {
    /// Test support: the record of a plain 80x24 shell of this process with
    /// 1x1-pixel cells and every optional field unset. A fixture names only
    /// the fields its test is about and takes the rest from here with
    /// struct-update syntax, so a newly carried field needs no fixture edit.
    /// The golden-bytes fixtures stay exhaustive on purpose.
    pub(crate) fn minimal(session_id: SessionId, workspace_id: WorkspaceId) -> Self {
        Self {
            session_id,
            workspace_id,
            child_pid: std::process::id(),
            child_identity: None,
            cols: 80,
            rows: 24,
            cell_width: 1,
            cell_height: 1,
            snapshot: None,
            session_replay: None,
            title: None,
            icon_title: None,
            shell_name: default_shell_name(),
            task_label: None,
            codex_task_label: None,
            cwd: None,
            cwd_reported: None,
            context: None,
            ai_state: None,
            ai_provider_hint: None,
            ai_launch_origin: None,
            shell_tool: None,
            prompt_state: None,
            env_window_id: None,
            env_envelope_id: None,
            image_state: None,
            program_resume: crate::program_resume::ProgramResumeState::default(),
        }
    }
}

/// Per-workspace state transferred during handoff.
#[derive(Serialize, Deserialize)]
pub struct HandoffWorkspace {
    pub id: WorkspaceId,
    pub name: Option<String>,
    pub accent_color: String,
    pub session_ids: Vec<SessionId>,
    /// Direction of the split that created this workspace.
    pub split_direction: Option<scribe_common::protocol::LayoutDirection>,
    /// Absolute path to the project directory (root + first CWD component).
    #[serde(default)]
    pub project_root: Option<PathBuf>,
}

struct HandoffPayload {
    state_bytes: Vec<u8>,
    fds: Vec<Arc<OwnedFd>>,
}

/// What the sender snapshots, plus the bounds on each step of the exchange.
/// `pub(crate)` so the handoff tests can drive [`hand_off_to_peer`] over a
/// socket pair.
#[derive(Clone, Copy)]
pub(crate) struct HandoffSources<'a> {
    pub(crate) live_sessions: &'a LiveSessionRegistry,
    pub(crate) workspace_manager: &'a Arc<RwLock<WorkspaceManager>>,
    pub(crate) github_ci_tracker: &'a crate::github_ci::GithubCiTrackerHandle,
    pub(crate) workspace_transfers: &'a TransferGate,
    pub(crate) timeouts: HandoffTimeouts,
}

#[derive(Debug, Clone, Copy)]
struct PeerIdentity {
    uid: u32,
    pid: Option<i32>,
}

// ── Sender (old server) ─────────────────────────────────────────────

/// Serve upgrade requests until one of them completes a handoff.
///
/// Resolves only once a successor has acknowledged the handoff, at which point
/// the caller must exit so the new server takes over. It never resolves for
/// any other reason: a refused or failed attempt puts the listener back in
/// service, and a listener that cannot be set up or stops working is logged
/// and parked. Reporting either as completion would make the caller defuse
/// every PTY and exit as if a successor had taken the sessions, losing them.
pub async fn run_handoff_listener(
    workspace_manager: Arc<RwLock<WorkspaceManager>>,
    live_sessions: LiveSessionRegistry,
    github_ci_tracker: crate::github_ci::GithubCiTrackerHandle,
    workspace_transfers: TransferGate,
) {
    until_handoff_completes(
        &handoff_socket_path(),
        HandoffSources {
            live_sessions: &live_sessions,
            workspace_manager: &workspace_manager,
            github_ci_tracker: &github_ci_tracker,
            workspace_transfers: &workspace_transfers,
            timeouts: HandoffTimeouts::PRODUCTION,
        },
    )
    .await;
}

/// [`run_handoff_listener`] with the socket path and sources supplied.
pub(crate) async fn until_handoff_completes(path: &PathBuf, sources: HandoffSources<'_>) {
    let failure = match prepare_handoff_listener(path) {
        Ok(listen_async) => match wait_for_successful_handoff(&listen_async, path, sources).await {
            Ok(()) => return,
            Err(e) => e,
        },
        Err(e) => e,
    };
    // Without a listener this server cannot be upgraded in place, but its
    // sessions are untouched and it must keep serving them. An upgrade
    // attempt now fails to connect and takes the installer's cold-restart
    // path, which stops this server through the ordinary dump-then-exit.
    error!(
        ?path,
        "handoff listener unavailable — serving without hot upgrade until restart: {failure}"
    );
    std::future::pending::<()>().await;
}

pub(crate) async fn wait_for_successful_handoff(
    listen_async: &tokio::io::unix::AsyncFd<std::os::fd::OwnedFd>,
    path: &PathBuf,
    sources: HandoffSources<'_>,
) -> Result<(), ScribeError> {
    // Loop so the old server survives a failed handoff (e.g. version
    // mismatch) and keeps serving until a compatible upgrade arrives or
    // postinst cold-restarts via systemctl.
    loop {
        let peer_fd = accept_handoff_peer(listen_async).await?;
        // The peer socket is handed over for good: a failed attempt must have
        // closed it before it resumes the readers and long before the await
        // below, because an open socket still accepts a late ACK, and a
        // receiver whose ACK was accepted believes it has taken over.
        let done = process_handoff_peer(peer_fd, path, sources).await;
        if done {
            return Ok(());
        }
        // Failed handoff: this server keeps serving, so transfers may run
        // again — the state snapshotted above is stale and discarded. The
        // PTY readers were already resumed when the attempt dropped its
        // `ReaderPause`.
        sources.workspace_transfers.lock().await.abort_handoff();
    }
}

pub(crate) fn prepare_handoff_listener(
    path: &PathBuf,
) -> Result<tokio::io::unix::AsyncFd<std::os::fd::OwnedFd>, ScribeError> {
    // Prepare the socket directory and clean stale socket.
    prepare_handoff_socket(path)?;

    let listen_fd = socket::socket(AddressFamily::Unix, SockType::Stream, cloexec_flag(), None)
        .map_err(|e| ScribeError::IpcError { reason: format!("handoff socket() failed: {e}") })?;
    set_cloexec_if_needed(&listen_fd)?;
    // Non-blocking, because `accept_handoff_peer` is driven by reactor
    // readiness and runs inline on the server's main task. On a blocking
    // listener its `accept` never reports `WouldBlock`, so the cached
    // readiness is never cleared and the retry after a failed attempt parks
    // the main thread in accept(2), starving the IPC accept loop and the
    // shutdown signals until the next peer connects.
    socket2::SockRef::from(&listen_fd).set_nonblocking(true).map_err(|e| {
        ScribeError::IpcError { reason: format!("handoff listener O_NONBLOCK failed: {e}") }
    })?;

    let addr = UnixAddr::new(path).map_err(|e| ScribeError::IpcError {
        reason: format!("handoff UnixAddr::new failed: {e}"),
    })?;

    socket::bind(listen_fd.as_raw_fd(), &addr)
        .map_err(|e| ScribeError::IpcError { reason: format!("handoff bind failed: {e}") })?;

    // Restrict the socket file to owner-only access (0600). The parent
    // directory is already 0700, but defense-in-depth against umask variance.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| ScribeError::Io { source: e })?;

    let backlog = Backlog::new(1).map_err(|e| ScribeError::IpcError {
        reason: format!("handoff Backlog::new failed: {e}"),
    })?;

    socket::listen(&listen_fd, backlog)
        .map_err(|e| ScribeError::IpcError { reason: format!("handoff listen failed: {e}") })?;

    info!(?path, "handoff listener ready");

    scribe_pty::async_fd::register_owned(
        listen_fd,
        tokio::io::Interest::READABLE | tokio::io::Interest::WRITABLE,
    )
    .map_err(|e| ScribeError::Io { source: e })
}

async fn accept_handoff_peer(
    listen_async: &tokio::io::unix::AsyncFd<std::os::fd::OwnedFd>,
) -> Result<std::os::fd::OwnedFd, ScribeError> {
    loop {
        let mut guard = listen_async.readable().await.map_err(|e| ScribeError::Io { source: e })?;

        match accept_cloexec(listen_async.get_ref()) {
            Ok(peer_fd) => break Ok(peer_fd),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                guard.clear_ready();
            }
            Err(e) if accept_error_may_clear(e) => {
                // Readiness stays set, so the retry is immediate once the
                // pause ends; the pause keeps a persistent cause (a full fd
                // table leaves the connection in the backlog) from spinning.
                warn!("handoff accept failed, retrying: {e}");
                tokio::time::sleep(HANDOFF_ACCEPT_RETRY_PAUSE).await;
            }
            Err(e) => {
                break Err(ScribeError::IpcError { reason: format!("handoff accept failed: {e}") });
            }
        }
    }
}

/// Accept one handoff peer with close-on-exec set, so the socket that is
/// about to carry every session's state stays out of each shell and helper
/// forked while the handoff is in flight.
///
/// accept(2) does not copy the listener's flag. Linux sets it in the same
/// call (`accept4`), which leaves no instant at which a fork on another
/// thread could inherit the descriptor.
#[cfg(target_os = "linux")]
pub(crate) fn accept_cloexec(listener: &OwnedFd) -> rustix::io::Result<OwnedFd> {
    rustix::net::accept_with(listener, rustix::net::SocketFlags::CLOEXEC)
}

/// Accept one handoff peer and set close-on-exec on it.
///
/// There is no `accept4` here, so the flag follows in a second call and a
/// fork between the two can still inherit the descriptor. A failure to set it
/// only leaves the fd inheritable; it must not end the listener.
#[cfg(not(target_os = "linux"))]
pub(crate) fn accept_cloexec(listener: &OwnedFd) -> rustix::io::Result<OwnedFd> {
    let peer_fd = rustix::net::accept(listener)?;
    if let Err(e) = set_cloexec_if_needed(&peer_fd) {
        warn!("handoff peer socket left inheritable: {e}");
    }
    Ok(peer_fd)
}

/// Whether a failed `accept` is worth retrying on the same listener: the
/// connection went away, the call was interrupted, or the process or system
/// is out of a resource that can come back. Anything else means the listener
/// itself is broken.
fn accept_error_may_clear(error: rustix::io::Errno) -> bool {
    use rustix::io::Errno;
    [Errno::INTR, Errno::CONNABORTED, Errno::MFILE, Errno::NFILE, Errno::NOBUFS, Errno::NOMEM]
        .contains(&error)
}

async fn process_handoff_peer(
    peer_fd: std::os::fd::OwnedFd,
    path: &PathBuf,
    sources: HandoffSources<'_>,
) -> bool {
    let pid = match receive_upgrade_request(&peer_fd, sources.timeouts.request) {
        Ok(pid) => pid,
        Err(e) => {
            warn!("handoff upgrade request failed: {e}");
            return false;
        }
    };

    if !hand_off_with_socket(peer_fd, sources, &server_socket_path(), pid).await {
        return false;
    }

    cleanup_handoff_socket(path);
    true
}

/// Preserve the original listener before the receiver can publish anything.
/// Only the sender can undo a rename by a receiver that stalls or dies.
pub(crate) async fn hand_off_with_socket(
    peer_fd: OwnedFd,
    sources: HandoffSources<'_>,
    socket_path: &Path,
    receiver_pid: u32,
) -> bool {
    let takeover = match SocketTakeover::preserve(socket_path, receiver_pid) {
        Ok(takeover) => takeover,
        Err(error) => {
            warn!(%error, "cannot preserve the IPC socket for handoff");
            return false;
        }
    };
    if !hand_off_to_peer(peer_fd, sources).await {
        // Earlier receivers staged under this fixed name.
        drop(std::fs::remove_file(socket_path.with_added_extension("upgrade")));
        takeover.rollback();
        return false;
    }
    true
}

/// Snapshot this server and hand it to a peer that has already proved itself.
/// Returns whether the peer acknowledged, which is what commits the handoff.
///
/// Order matters. The transfer refusal is latched and the PTY readers are
/// parked BEFORE the snapshot, so nothing the payload carries can go stale
/// while it is built and sent: no workspace transaction commits, and no
/// reader consumes output the successor would then never see. Every `false`
/// return drops the [`ReaderPause`](crate::session_exit::ReaderPause), which
/// resumes the readers; only the ACK commits it and leaves them parked until
/// this process exits. The caller clears the transfer latch on failure.
///
/// # The peer socket is closed before the readers resume
///
/// `peer_fd` is taken by value so that a failed attempt can close it, and
/// closes it first. The order on failure is: one last look for an ACK that
/// already arrived, close, and only then the `false` return that drops the
/// `ReaderPause`. While the socket is open the kernel accepts an ACK, and the
/// receiver acts on its own `send` succeeding; if the readers were already
/// running again by then, two servers would be reading the same PTYs.
///
/// # No suspension point after the payload is sent
///
/// `run_server_loop` races this future against the shutdown signals. If a
/// signal arm could win after the receiver had the state and fds, this server
/// would take the ordinary shutdown path — final dump, readers cancelled,
/// every `Pty` dropped with a SIGHUP to its child — while the receiver went
/// on to acknowledge and own those same children. So the last `.await` here
/// is the snapshot, and everything from the first payload byte to the
/// outcome runs in [`exchange_with_peer`], which is not `async` and therefore
/// cannot yield to the select. Keep it that way: nothing between that call
/// and the `return Ok(())` in `wait_for_successful_handoff` may await.
pub(crate) async fn hand_off_to_peer(peer_fd: OwnedFd, sources: HandoffSources<'_>) -> bool {
    // Latch the transfer refusal BEFORE the snapshot: a transfer committed
    // after serialization would mutate state the payload no longer carries,
    // so from here until this handoff succeeds (process exit) or fails (the
    // caller clears the latch) every transfer gets `HandoffInProgress`. The
    // same latch refuses a create that would register after the list is taken.
    sources.workspace_transfers.lock().await.begin_handoff();

    // Park the readers next, and only on this path: `serialize_state` is
    // shared with the crash-recovery dump, whose readers must keep running.
    // The wait is bounded, so a reader that cannot park costs its own session
    // some output instead of stalling the upgrade.
    let mut readers = crate::ipc_server::pause_pty_readers_for_handoff(
        sources.live_sessions,
        sources.timeouts.reader_pause,
    )
    .await;

    let payload = match prepare_handoff_payload(sources, &mut readers).await {
        Ok(payload) => payload,
        Err(e) => {
            warn!("handoff serialization failed: {e}");
            // Nothing was sent, so there is nothing to acknowledge; closed
            // ahead of the readers all the same, to keep one order.
            drop(peer_fd);
            return false;
        }
    };

    if let Err(e) = exchange_with_peer(&peer_fd, &payload, sources.timeouts) {
        // Still no suspension point. The socket is closed in here, before
        // the `return false` that lets the readers go again.
        if !close_peer_unless_acknowledged(peer_fd) {
            warn!("handoff not completed (transfer failed, or no ACK: version mismatch?): {e}");
            return false;
        }
        warn!("handoff ACK arrived as the wait gave up ({e}); completing the handoff");
    }

    // Acknowledged: the successor reads these PTYs from here on, so the
    // readers stay parked for what is left of this process.
    readers.commit();
    true
}

/// Give up on a peer whose exchange failed: report whether its ACK had
/// already arrived, and if not, close the socket so none can arrive later.
///
/// The ACK is the commit point, and the receiver acts on its own `send`
/// succeeding: it then waits for this server's lock and takes the sessions
/// over. So an ACK the kernel accepted must count even if the wait for it had
/// just timed out, and once this returns `false` the receiver must be unable
/// to get one accepted.
///
/// **Closing is the refusal, on every platform.** After the close the
/// receiver's `send` fails and its hang-up check before the socket takeover
/// ([`sender_hung_up`]) sees the end of the stream. A shutdown is not a
/// refusal everywhere: on macOS the peer's `send` after this side's
/// `shutdown` still returns success and the bytes are dropped, so the
/// receiver would believe an ACK the sender never saw. That is why the
/// socket is consumed here rather than borrowed.
///
/// What differs by platform is how small the gap is between the last look
/// and the refusal:
///
/// * **Linux:** none. [`refuse_then_look_again`] shuts the socket down, after
///   which a `send` fails with `EPIPE`, and bytes queued before the shutdown
///   stay readable, so the second look sees any ACK that slipped in after
///   the first.
/// * **Elsewhere (macOS, BSD):** the two adjacent system calls between the
///   look and the close. A shutdown there would discard queued bytes without
///   refusing new ones, so there is no second look. An ACK landing in that
///   gap is accepted and lost. The receiver checks for the resulting
///   rollback while waiting for ownership and again under the singleton lock.
pub(crate) fn close_peer_unless_acknowledged(peer_fd: OwnedFd) -> bool {
    if take_queued_ack(&peer_fd) || refuse_then_look_again(&peer_fd) {
        return true;
    }
    drop(peer_fd);
    false
}

/// Linux: stop the peer from sending, then read what it had already sent.
///
/// `shutdown(SHUT_RDWR)` makes the peer's next `send` fail with `EPIPE`, and
/// an `AF_UNIX` stream keeps bytes that were queued before it readable.
#[cfg(target_os = "linux")]
pub(crate) fn refuse_then_look_again(peer_fd: &OwnedFd) -> bool {
    if let Err(e) = socket::shutdown(peer_fd.as_raw_fd(), socket::Shutdown::Both) {
        debug!("handoff peer shutdown failed (already gone?): {e}");
    }
    take_queued_ack(peer_fd)
}

/// Not Linux: there is no second look. `shutdown` here discards queued bytes
/// and does not make the peer's `send` fail, so it would lose an ACK without
/// refusing one. The caller's close is the refusal.
#[cfg(not(target_os = "linux"))]
pub(crate) fn refuse_then_look_again(_peer_fd: &OwnedFd) -> bool {
    false
}

/// Read an ACK that is already queued on `peer_fd`, without waiting.
fn take_queued_ack(peer_fd: &OwnedFd) -> bool {
    let mut buf = [0u8; 8];
    socket::recv(peer_fd.as_raw_fd(), &mut buf, MsgFlags::MSG_DONTWAIT)
        .is_ok_and(|received| buf.get(..received) == Some(ACK))
}

/// Send the payload and wait for the receiver's ACK, blocking the calling
/// thread for at most `timeouts.send + timeouts.ack`.
///
/// Synchronous on purpose — see "No suspension point" on [`hand_off_to_peer`].
/// The same property covers a signal that lands mid-call: the socket timeouts
/// make these calls fail with `EINTR` instead of restarting, and
/// [`bounded_io`] retries them, so SIGTERM or Ctrl+C during the ACK wait
/// cannot abandon a receiver that is about to take over. The outcome of the
/// exchange is decided first; the signal is handled on the next turn of the
/// server's select if the handoff did not complete.
fn exchange_with_peer(
    peer_fd: &OwnedFd,
    payload: &HandoffPayload,
    timeouts: HandoffTimeouts,
) -> Result<(), ScribeError> {
    force_blocking_peer(peer_fd)?;
    send_handoff_payload(BoundedStep::starting_now(peer_fd.as_fd(), timeouts.send), payload)?;
    receive_handoff_ack(BoundedStep::starting_now(peer_fd.as_fd(), timeouts.ack))
}

/// Put an accepted peer in blocking mode.
///
/// The exchange is blocking I/O bounded by socket timeouts ([`bounded_io`]).
/// Linux hands `accept` a blocking socket whatever the listener's mode; BSD
/// and macOS copy the listener's `O_NONBLOCK`, which would turn each wait
/// into a busy retry.
fn force_blocking_peer(peer_fd: &OwnedFd) -> Result<(), ScribeError> {
    socket2::SockRef::from(peer_fd).set_nonblocking(false).map_err(|e| ScribeError::IpcError {
        reason: format!("handoff peer socket setup failed: {e}"),
    })
}

/// One step of the exchange on the peer socket and the instant it must be
/// over by.
#[derive(Clone, Copy)]
pub(crate) struct BoundedStep<'a> {
    peer: BorrowedFd<'a>,
    deadline: Instant,
}

impl<'a> BoundedStep<'a> {
    pub(crate) fn new(peer: BorrowedFd<'a>, deadline: Instant) -> Self {
        Self { peer, deadline }
    }

    fn starting_now(peer: BorrowedFd<'a>, timeout: Duration) -> Self {
        Self::new(peer, Instant::now() + timeout)
    }
}

/// Which socket timeout a call waits on.
#[derive(Clone, Copy)]
enum IoDirection {
    Receive,
    Send,
}

/// The shortest socket timeout ever armed. Zero would mean "wait forever".
const MIN_SOCKET_TIMEOUT: Duration = Duration::from_millis(1);

/// Run one blocking socket call of the handoff exchange until it completes,
/// fails for good, or the step's deadline passes.
///
/// Before every attempt the socket timeout is set to what is left of the
/// step, so the step ends at its deadline. Arming it once with the whole
/// bound would give each retry a fresh full wait: a signal or a short write
/// late in the step could then stretch it to nearly twice its bound.
///
/// `EINTR` and the socket-timeout `EAGAIN` are retried while time remains.
/// A socket with `SO_RCVTIMEO`/`SO_SNDTIMEO` set is never restarted after a
/// signal handler runs, whatever `SA_RESTART` says, so without the retry any
/// signal delivered to this thread would abort the exchange.
fn bounded_io<T>(
    step: BoundedStep<'_>,
    direction: IoDirection,
    what: &str,
    mut call: impl FnMut() -> std::io::Result<T>,
) -> Result<T, ScribeError> {
    let timed_out = || ScribeError::IpcError { reason: format!("handoff {what} timed out") };
    let peer = socket2::SockRef::from(&step.peer);
    loop {
        let left = step.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(timed_out());
        }
        let wait = Some(left.max(MIN_SOCKET_TIMEOUT));
        match direction {
            IoDirection::Receive => peer.set_read_timeout(wait),
            IoDirection::Send => peer.set_write_timeout(wait),
        }
        .map_err(|e| ScribeError::IpcError {
            reason: format!("handoff {what}: setting the socket timeout failed: {e}"),
        })?;

        let error = match call() {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        let retryable = matches!(
            error.kind(),
            std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
        );
        if !retryable {
            return Err(ScribeError::IpcError {
                reason: format!("handoff {what} failed: {error}"),
            });
        }
    }
}

fn receive_upgrade_request(peer_fd: &OwnedFd, timeout: Duration) -> Result<u32, ScribeError> {
    let peer = verify_peer_identity(peer_fd)?;
    force_blocking_peer(peer_fd)?;
    read_upgrade_request(BoundedStep::starting_now(peer_fd.as_fd(), timeout))?;
    info!("received upgrade request from new server");
    Ok(peer.pid.map_or(0, i32::unsigned_abs))
}

async fn prepare_handoff_payload(
    sources: HandoffSources<'_>,
    readers: &mut crate::session_exit::ReaderPause,
) -> Result<HandoffPayload, ScribeError> {
    let (state, fds) = serialize_state_for_handoff(sources, readers).await;
    // Named-map encoding (since v6) so additive `#[serde(default)]` fields on
    // the receiver are tolerated regardless of insertion position. Positional
    // `to_vec` would force append-only discipline that the codebase has not
    // historically respected.
    let state_bytes = rmp_serde::to_vec_named(&state).map_err(ScribeError::from)?;
    Ok(HandoffPayload { state_bytes, fds })
}

fn send_handoff_payload(
    step: BoundedStep<'_>,
    payload: &HandoffPayload,
) -> Result<(), ScribeError> {
    send_state_bytes(step, &payload.state_bytes)?;
    info!(
        state_len = payload.state_bytes.len(),
        fd_count = payload.fds.len(),
        "sent handoff state"
    );

    if payload.fds.is_empty() {
        return Ok(());
    }

    send_fds(step, &payload.fds)?;
    info!(count = payload.fds.len(), "sent PTY fds via SCM_RIGHTS");
    Ok(())
}

fn receive_handoff_ack(step: BoundedStep<'_>) -> Result<(), ScribeError> {
    read_ack(step)?;
    info!("received ACK from new server — handoff complete");
    Ok(())
}

fn cleanup_handoff_socket(path: &PathBuf) {
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        warn!(?path, "failed to remove handoff socket: {e}");
    }
}

/// Prepare the handoff socket path: create parent dirs, remove stale socket.
fn prepare_handoff_socket(path: &PathBuf) -> Result<(), ScribeError> {
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(ScribeError::Io { source: e });
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| ScribeError::Io { source: e })?;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| ScribeError::Io { source: e })?;
    }

    Ok(())
}

/// Verify the peer is the same UID and, where the platform exposes the peer
/// PID safely, that it is the installed Scribe server running in upgrade mode.
///
/// Linux: `SO_PEERCRED` via `getsockopt`.
/// macOS: `getpeereid()` plus `LOCAL_PEERPID` via nix.
fn verify_peer_identity(fd: &OwnedFd) -> Result<PeerIdentity, ScribeError> {
    let peer = get_peer_identity(fd)?;
    let expected = current_uid();
    if peer.uid != expected {
        return Err(ScribeError::IpcError {
            reason: format!("handoff peer UID mismatch: got {}, expected {expected}", peer.uid),
        });
    }

    verify_peer_process(&peer)?;

    debug!(uid = expected, pid = peer.pid, "handoff peer identity verified");
    Ok(peer)
}

/// Linux: use `SO_PEERCRED` via nix `getsockopt`.
#[cfg(target_os = "linux")]
fn get_peer_identity(fd: &OwnedFd) -> Result<PeerIdentity, ScribeError> {
    let cred = socket::getsockopt(fd, socket::sockopt::PeerCredentials).map_err(|e| {
        ScribeError::IpcError { reason: format!("handoff getsockopt(SO_PEERCRED) failed: {e}") }
    })?;
    Ok(PeerIdentity { uid: cred.uid(), pid: Some(cred.pid()) })
}

/// macOS: use nix's safe `getpeereid()` wrapper.
#[cfg(target_os = "macos")]
fn get_peer_identity(fd: &OwnedFd) -> Result<PeerIdentity, ScribeError> {
    let (uid, _gid) = nix::unistd::getpeereid(fd)
        .map_err(|e| ScribeError::IpcError { reason: format!("handoff getpeereid failed: {e}") })?;
    let pid = socket::getsockopt(fd, socket::sockopt::LocalPeerPid).map_err(|e| {
        ScribeError::IpcError { reason: format!("handoff getsockopt(LOCAL_PEERPID) failed: {e}") }
    })?;
    Ok(PeerIdentity { uid: uid.as_raw(), pid: Some(pid) })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn get_peer_identity(fd: &OwnedFd) -> Result<PeerIdentity, ScribeError> {
    nix::unistd::getpeereid(fd)
        .map(|(uid, _gid)| PeerIdentity { uid: uid.as_raw(), pid: None })
        .map_err(|e| ScribeError::IpcError { reason: format!("handoff getpeereid failed: {e}") })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn verify_peer_process(peer: &PeerIdentity) -> Result<(), ScribeError> {
    let Some(pid) = peer.pid else {
        return Err(ScribeError::IpcError { reason: "handoff peer PID unavailable".to_owned() });
    };
    if pid <= 0 {
        return Err(ScribeError::IpcError { reason: format!("handoff peer PID invalid: {pid}") });
    }

    verify_peer_cmdline(pid)?;
    verify_peer_executable(pid)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn verify_peer_process(_peer: &PeerIdentity) -> Result<(), ScribeError> {
    Ok(())
}

#[cfg(target_os = "linux")]
fn verify_peer_cmdline(pid: i32) -> Result<(), ScribeError> {
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).map_err(|e| {
        ScribeError::IpcError { reason: format!("handoff could not read peer cmdline: {e}") }
    })?;
    let has_upgrade_arg = cmdline.split(|byte| *byte == 0).any(|arg| arg == UPGRADE_ARG.as_bytes());
    if !has_upgrade_arg {
        return Err(ScribeError::IpcError {
            reason: "handoff peer is not running in --upgrade mode".to_owned(),
        });
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn verify_peer_cmdline(pid: i32) -> Result<(), ScribeError> {
    let args = crate::macos_proc::macos_proc_args(pid).ok_or_else(|| ScribeError::IpcError {
        reason: "handoff could not read peer cmdline".to_owned(),
    })?;
    let has_upgrade_arg = args.iter().any(|arg| arg == UPGRADE_ARG.as_bytes());
    if !has_upgrade_arg {
        return Err(ScribeError::IpcError {
            reason: "handoff peer is not running in --upgrade mode".to_owned(),
        });
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn verify_peer_executable(pid: i32) -> Result<(), ScribeError> {
    let peer_exe = std::fs::read_link(format!("/proc/{pid}/exe")).map_err(|e| {
        ScribeError::IpcError { reason: format!("handoff could not read peer executable: {e}") }
    })?;
    let allowed = allowed_server_executable_paths();
    if allowed.iter().any(|path| same_executable_path(&peer_exe, path)) {
        return Ok(());
    }

    Err(ScribeError::IpcError {
        reason: format!(
            "handoff peer executable {} is not an allowed server binary",
            peer_exe.display()
        ),
    })
}

#[cfg(target_os = "macos")]
fn verify_peer_executable(pid: i32) -> Result<(), ScribeError> {
    let peer_exe = crate::macos_proc::macos_proc_exe_path(pid).ok_or_else(|| {
        ScribeError::IpcError { reason: "handoff could not read peer executable".to_owned() }
    })?;
    let allowed = allowed_server_executable_paths();
    if allowed.iter().any(|path| same_executable_path(&peer_exe, path)) {
        return Ok(());
    }

    Err(ScribeError::IpcError {
        reason: format!(
            "handoff peer executable {} is not an allowed server binary",
            peer_exe.display()
        ),
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn allowed_server_executable_paths() -> Vec<PathBuf> {
    let identity = current_identity();
    let mut paths = vec![PathBuf::from("/usr/bin").join(identity.server_binary_name())];
    if let Ok(current) = std::env::current_exe() {
        paths.push(current.clone());
        if let Some(parent) = current.parent() {
            paths.push(parent.join(identity.server_binary_name()));
        }
    }
    paths
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn same_executable_path(left: &Path, right: &Path) -> bool {
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

/// Read the upgrade request magic bytes from the peer.
fn read_upgrade_request(step: BoundedStep<'_>) -> Result<(), ScribeError> {
    let mut buf = [0u8; 32];
    let bytes_read = recv_once(step, &mut buf, "recvmsg (upgrade request)")?;

    let received = buf.get(..bytes_read).ok_or_else(|| ScribeError::IpcError {
        reason: "upgrade request bytes out of range".to_owned(),
    })?;

    if received != UPGRADE_REQUEST {
        return Err(ScribeError::IpcError { reason: "invalid upgrade request magic".to_owned() });
    }

    Ok(())
}

/// One bounded `recvmsg` into `buf`, returning the byte count (0 at EOF).
fn recv_once(step: BoundedStep<'_>, buf: &mut [u8], what: &str) -> Result<usize, ScribeError> {
    let fd = step.peer.as_raw_fd();
    bounded_io(step, IoDirection::Receive, what, || {
        let mut iov = [IoSliceMut::new(buf)];
        socket::recvmsg::<()>(fd, &mut iov, None, MsgFlags::empty())
            .map(|msg| msg.bytes)
            .map_err(std::io::Error::from)
    })
}

/// Collect serialisable state from the live session registry and workspace manager.
///
/// `pub(crate)` because the crash-recovery dump ([`crate::state_dump`]) reuses
/// this exact collection — dropping the fds, which only a live `SCM_RIGHTS`
/// transfer can carry — so the on-disk dump and the handoff wire can never
/// drift apart in what they capture.
pub async fn serialize_state(
    live_sessions: &LiveSessionRegistry,
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    github_ci_tracker: &crate::github_ci::GithubCiTrackerHandle,
    workspace_transfers: &TransferGate,
) -> (HandoffState, Vec<Arc<OwnedFd>>) {
    collect_state(
        live_sessions,
        workspace_manager,
        github_ci_tracker,
        workspace_transfers,
        SessionCapture::Fresh,
    )
    .await
}

/// [`serialize_state`] for the periodic crash-recovery dump: a session whose
/// Term did not change reuses its replay in `replays`. Everything else is read
/// fresh.
pub(crate) async fn serialize_state_for_dump(
    live_sessions: &LiveSessionRegistry,
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    github_ci_tracker: &crate::github_ci::GithubCiTrackerHandle,
    workspace_transfers: &TransferGate,
    replays: &mut ReplayCache,
) -> (HandoffState, Vec<Arc<OwnedFd>>) {
    collect_state(
        live_sessions,
        workspace_manager,
        github_ci_tracker,
        workspace_transfers,
        SessionCapture::Reusing(replays),
    )
    .await
}

/// [`serialize_state`] for the handoff itself: `readers` is extended to cover
/// exactly the sessions that are serialized, so none of them is snapshotted
/// with its PTY reader still running, and every snapshot is fresh. The
/// crash-recovery dump pauses nothing.
pub(crate) async fn serialize_state_for_handoff(
    sources: HandoffSources<'_>,
    readers: &mut crate::session_exit::ReaderPause,
) -> (HandoffState, Vec<Arc<OwnedFd>>) {
    collect_state(
        sources.live_sessions,
        sources.workspace_manager,
        sources.github_ci_tracker,
        sources.workspace_transfers,
        SessionCapture::Paused(readers, sources.timeouts.reader_pause),
    )
    .await
}

/// How [`collect_state`] captures the live sessions.
enum SessionCapture<'a> {
    /// Snapshot every Term with the readers live.
    Fresh,
    /// Snapshot every Term after parking its reader, waiting at most this long.
    Paused(&'a mut crate::session_exit::ReaderPause, Duration),
    /// Snapshot only the Terms that changed since these replays.
    Reusing(&'a mut ReplayCache),
}

async fn collect_state(
    live_sessions: &LiveSessionRegistry,
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    github_ci_tracker: &crate::github_ci::GithubCiTrackerHandle,
    workspace_transfers: &TransferGate,
    capture: SessionCapture<'_>,
) -> (HandoffState, Vec<Arc<OwnedFd>>) {
    // Hold the transfer gate across the whole capture (spec 029 C4): a
    // workspace transaction mutates live-session, share, and workspace
    // registries under separate guards, so a snapshot between them would carry
    // a half-moved workspace. Under the gate this snapshot is strictly pre- or
    // post-transaction state, and the ledger it serializes matches.
    let transfers = workspace_transfers.lock().await;
    let (sessions, fds) = match capture {
        SessionCapture::Paused(readers, timeout) => {
            crate::ipc_server::serialize_paused_live_for_handoff(live_sessions, readers, timeout)
                .await
        }
        SessionCapture::Reusing(replays) => {
            crate::ipc_server::serialize_live_for_dump(live_sessions, replays).await
        }
        SessionCapture::Fresh => crate::ipc_server::serialize_live_for_handoff(live_sessions).await,
    };
    let (workspaces, workspace_tree, windows) =
        workspace_manager.read().await.serialize_for_handoff();

    let version = handoff_state_version(&sessions);
    let state = HandoffState {
        version,
        sessions,
        workspaces,
        workspace_tree,
        windows,
        ci_windows: github_ci_tracker.handoff_windows().await,
        transfer_ledger: transfers.entries(),
    };

    (state, fds)
}

/// Send length-prefixed serialised state bytes over the socket.
pub(crate) fn send_state_bytes(
    step: BoundedStep<'_>,
    state_bytes: &[u8],
) -> Result<(), ScribeError> {
    // Send length as u32 big-endian.
    let len: u32 = state_bytes.len().try_into().map_err(|_| ScribeError::IpcError {
        reason: "handoff state too large to encode as u32 length prefix".to_owned(),
    })?;

    send_all(step, &len.to_be_bytes())?;
    send_all(step, state_bytes)
}

/// Write every byte of `bytes`, looping over short writes.
///
/// `sendmsg` on a stream socket may accept only part of the buffer: when a
/// signal interrupts it mid-transfer, or when the send timeout expires with
/// some bytes already queued. Treating that as done would leave the receiver
/// waiting for state that never comes while this side moved on to the fds,
/// with the fd marker swallowed as state — both ends stuck.
fn send_all(step: BoundedStep<'_>, bytes: &[u8]) -> Result<(), ScribeError> {
    let fd = step.peer.as_raw_fd();
    let mut remaining = bytes;
    while !remaining.is_empty() {
        let sent = bounded_io(step, IoDirection::Send, "sendmsg (state)", || {
            let iov = [IoSlice::new(remaining)];
            socket::sendmsg::<()>(fd, &iov, &[], MsgFlags::empty(), None)
                .map_err(std::io::Error::from)
        })?;
        if sent == 0 {
            return Err(ScribeError::IpcError {
                reason: "handoff sendmsg (state) made no progress".to_owned(),
            });
        }
        remaining = remaining.get(sent..).ok_or_else(|| ScribeError::IpcError {
            reason: "handoff sendmsg (state) reported more bytes than were offered".to_owned(),
        })?;
    }
    Ok(())
}

/// Send file descriptors via `SCM_RIGHTS`.
fn send_fds(step: BoundedStep<'_>, fds: &[Arc<OwnedFd>]) -> Result<(), ScribeError> {
    if fds.len() > MAX_HANDOFF_FDS {
        return Err(ScribeError::IpcError {
            reason: format!(
                "handoff carries {} PTY fds, more than one SCM_RIGHTS message holds \
                 ({MAX_HANDOFF_FDS})",
                fds.len()
            ),
        });
    }
    let borrowed: Vec<_> = fds.iter().map(|owned_fd| owned_fd.as_fd()).collect();
    let mut ancillary_buf = vec![0u8; SocketAncillary::buffer_size_for_rights(borrowed.len())];
    let mut ancillary = SocketAncillary::new(&mut ancillary_buf);
    ancillary.add_fds(&borrowed).map_err(|e| ScribeError::IpcError {
        reason: format!("handoff ancillary buffer setup failed: {e}"),
    })?;

    let iov = [IoSlice::new(FDS_MARKER)];
    let sent = bounded_io(step, IoDirection::Send, "sendmsg (SCM_RIGHTS)", || {
        unix_ancillary::cmsg_sendmsg(step.peer, &iov, &ancillary)
    })?;
    // The rights ride on the first byte, so anything short of the whole
    // marker would leave the receiver's stream out of step for the ACK.
    if sent != FDS_MARKER.len() {
        return Err(ScribeError::IpcError {
            reason: format!(
                "handoff sendmsg (SCM_RIGHTS) sent {sent} of {} bytes",
                FDS_MARKER.len()
            ),
        });
    }

    Ok(())
}

/// Read the ACK magic bytes from the peer.
fn read_ack(step: BoundedStep<'_>) -> Result<(), ScribeError> {
    let mut buf = [0u8; 8];
    let bytes_read = recv_once(step, &mut buf, "recvmsg (ACK)")?;

    let received = buf
        .get(..bytes_read)
        .ok_or_else(|| ScribeError::IpcError { reason: "ACK bytes out of range".to_owned() })?;

    if received != ACK {
        return Err(ScribeError::IpcError { reason: "invalid ACK from new server".to_owned() });
    }

    Ok(())
}

// ── Receiver (new server with --upgrade) ────────────────────────────

/// State and resources transferred from the old server during a handoff.
pub type ReceivedHandoff =
    (HandoffState, Vec<OwnedFd>, crate::ipc_server::ServerLock, tokio::net::UnixListener);

/// Connect to the old server's handoff socket and receive state + fds.
///
/// Returns the deserialised state, the received PTY master fds (in the same
/// order as `state.sessions`), and the IPC listener this receiver took over
/// from the old server — see the ACK ordering note below for why the socket is
/// claimed here rather than after the caller has rebuilt its sessions.
pub fn receive_handoff() -> Result<ReceivedHandoff, ScribeError> {
    let path = handoff_socket_path();

    let sock_fd = socket::socket(AddressFamily::Unix, SockType::Stream, cloexec_flag(), None)
        .map_err(|e| ScribeError::IpcError {
            reason: format!("handoff receiver socket() failed: {e}"),
        })?;
    set_cloexec_if_needed(&sock_fd)?;

    let addr = UnixAddr::new(&path).map_err(|e| ScribeError::IpcError {
        reason: format!("handoff receiver UnixAddr::new failed: {e}"),
    })?;

    socket::connect(sock_fd.as_raw_fd(), &addr).map_err(|e| ScribeError::IpcError {
        reason: format!("handoff connect to {} failed: {e}", path.display()),
    })?;

    info!(?path, "connected to old server for handoff");

    let fd = sock_fd.as_raw_fd();

    // Send upgrade request.
    send_upgrade_request(fd)?;

    // Read state (length-prefixed).  Deserialization errors usually mean the
    // old server's HandoffState layout differs from ours (e.g. fields inserted
    // mid-struct, an enum variant removed). Propagate the underlying rmp_serde
    // error verbatim so the client log identifies the failing field/type and
    // future incidents are not misdiagnosed as a generic "version mismatch".
    let state = read_state(fd)?;

    // Accept v6-v8 so both image-free and image-bearing pre-Pi senders can
    // upgrade forward. Cross-encoding pre-v6 payloads generally fail decoding
    // first; newer payloads fail this gate before the receiver acknowledges.
    if !handoff_version_accepted(state.version, HANDOFF_VERSION) {
        return Err(ScribeError::IpcError {
            reason: format!(
                "handoff version unsupported: got {}, supported \
                 {HANDOFF_VERSION_WITHOUT_IMAGES}..={HANDOFF_VERSION} \
                 (cold-restart required)",
                state.version,
            ),
        });
    }

    info!(
        version = state.version,
        sessions = state.sessions.len(),
        workspaces = state.workspaces.len(),
        "received handoff state"
    );

    // Receive session PTY fds via SCM_RIGHTS.
    let total_fds = state.sessions.len();
    let fds = if total_fds == 0 { Vec::new() } else { receive_fds(&sock_fd, total_fds)? };

    info!(count = fds.len(), "received PTY fds via SCM_RIGHTS");

    // Publish before the ACK: once the old server exits, clients must be
    // able to queue in our backlog throughout session restoration.
    let lock_file = crate::ipc_server::open_server_lock()?;
    let socket_path = server_socket_path();
    let (listener, takeover) =
        acknowledge_handoff(fd, crate::updater::post_upgrade::installer_status(), &socket_path)?;

    // The old process releases its advisory lock only after observing the ACK
    // and defusing the handed-off PTYs. Keep the replacement out of its accept
    // loop until it owns that lock itself, so every post-upgrade server remains
    // protected by the same singleton contract as a cold start.
    let lock = Some(wait_for_handoff_lock(lock_file, &takeover)?);

    Ok((state, fds, lock, listener))
}

/// A successful send can race the sender's last read and close on macOS.
/// A rollback proves refusal; a slow predecessor alone never does. Check
/// again *under* the lock so even a later exit cannot revive a stale handoff.
pub(crate) fn wait_for_handoff_lock(
    mut file: std::fs::File,
    takeover: &SocketTakeover<'_>,
) -> Result<nix::fcntl::Flock<std::fs::File>, ScribeError> {
    use nix::errno::Errno;
    use nix::fcntl::{Flock, FlockArg};

    let check_listener = || {
        if takeover.still_published()? {
            Ok(())
        } else {
            Err(ScribeError::IpcError {
                reason: "handoff listener was replaced after the ACK".to_owned(),
            })
        }
    };
    loop {
        match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
            Ok(lock) => {
                check_listener()?;
                return Ok(lock);
            }
            Err((retry, Errno::EAGAIN | Errno::EINTR)) => file = retry,
            Err((_, error)) => return Err(std::io::Error::from(error).into()),
        }
        check_listener()?;
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Whether the old server has closed or shut down its end of the handoff
/// socket, checked without blocking or consuming anything.
///
/// The old server sends nothing after the fds, so the only things a peek can
/// find are "nothing yet" (`EAGAIN`: still waiting for the ACK) and the end of
/// the stream. Any other error also counts as gone: when in doubt the
/// takeover is abandoned, which leaves the old server serving.
pub(crate) fn sender_hung_up(fd: RawFd) -> bool {
    let mut probe = [0u8; 1];
    match socket::recv(fd, &mut probe, MsgFlags::MSG_PEEK | MsgFlags::MSG_DONTWAIT) {
        Ok(0) => true,
        Ok(_) | Err(nix::errno::Errno::EAGAIN | nix::errno::Errno::EINTR) => false,
        Err(_) => true,
    }
}

/// Send the upgrade request magic bytes.
fn send_upgrade_request(fd: RawFd) -> Result<(), ScribeError> {
    let iov = [IoSlice::new(UPGRADE_REQUEST)];
    socket::sendmsg::<()>(fd, &iov, &[], MsgFlags::empty(), None).map_err(|e| {
        ScribeError::IpcError { reason: format!("handoff sendmsg (upgrade request) failed: {e}") }
    })?;
    Ok(())
}

/// Stage the replacement listener, publish the installer's protection
/// marker, then publish the socket and acknowledge. After a complete ACK
/// this process owns the sessions; no later status error may stop it.
pub(crate) fn acknowledge_handoff<'a>(
    fd: RawFd,
    status: &crate::updater::post_upgrade::InstallerStatus,
    socket_path: &'a Path,
) -> Result<(tokio::net::UnixListener, SocketTakeover<'a>), ScribeError> {
    // A receiver stalled while reading state must not overwrite the marker
    // of an upgrade that has since succeeded.
    ensure_sender_waiting(fd)?;
    // Keep this guard through committed or rollback. An older sender may
    // already have admitted the next receiver while we were stopped.
    let _publication = lock_socket_publication(socket_path)?;
    let mut takeover = SocketTakeover::preserve(socket_path, std::process::id())?;
    let (_lock, listener) = crate::ipc_server::acquire_server_socket(socket_path, true)?;
    ensure_sender_waiting(fd)?;
    status.committing().map_err(|e| ScribeError::IpcError {
        reason: format!("cannot publish the pre-ACK upgrade status: {e}"),
    })?;
    ensure_sender_waiting(fd)?;
    takeover.publish()?;
    if let Err(error) = send_ack(fd) {
        // A predecessor from before sender-side rollback needs our help.
        takeover.rollback();
        return Err(error);
    }
    status.committed();
    Ok((listener, takeover))
}

/// Receiver-only: the sender must still be able to roll back a stopped
/// receiver. Never unlink the lock file; all contenders must lock one inode.
pub(crate) fn lock_socket_publication(socket_path: &Path) -> Result<std::fs::File, ScribeError> {
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(socket_path.with_added_extension("upgrade.lock"))?;
    file.try_lock().map_err(|error| ScribeError::IpcError {
        reason: format!("cannot lock handoff publication: {error}"),
    })?;
    Ok(file)
}

fn ensure_sender_waiting(fd: RawFd) -> Result<(), ScribeError> {
    if sender_hung_up(fd) {
        return Err(ScribeError::IpcError {
            reason: "the old server gave up before the socket takeover".to_owned(),
        });
    }
    Ok(())
}

fn send_ack(fd: RawFd) -> Result<(), ScribeError> {
    let iov = [IoSlice::new(ACK)];
    let sent = socket::sendmsg::<()>(fd, &iov, &[], MsgFlags::empty(), None).map_err(|e| {
        ScribeError::IpcError { reason: format!("handoff sendmsg (ACK) failed: {e}") }
    })?;
    if sent != ACK.len() {
        return Err(ScribeError::IpcError {
            reason: format!("handoff sendmsg (ACK) sent {sent} of {} bytes", ACK.len()),
        });
    }
    Ok(())
}

/// Read length-prefixed serialised state from the socket.
fn read_state(fd: RawFd) -> Result<HandoffState, ScribeError> {
    let state_len = read_state_length(fd)?;

    if state_len > MAX_STATE_SIZE {
        return Err(ScribeError::IpcError {
            reason: format!("handoff state too large: {state_len} bytes (max {MAX_STATE_SIZE})"),
        });
    }

    let state_buf = read_exact_bytes(fd, state_len as usize)?;
    rmp_serde::from_slice(&state_buf).map_err(ScribeError::from)
}

/// Read the 4-byte big-endian state length prefix.
fn read_state_length(fd: RawFd) -> Result<u32, ScribeError> {
    let mut len_buf = [0u8; 4];
    let mut iov = [IoSliceMut::new(&mut len_buf)];

    let msg = socket::recvmsg::<()>(fd, &mut iov, None, MsgFlags::MSG_WAITALL).map_err(|e| {
        ScribeError::IpcError { reason: format!("handoff recvmsg (state length) failed: {e}") }
    })?;

    if msg.bytes != 4 {
        return Err(ScribeError::IpcError {
            reason: format!("handoff state length: expected 4 bytes, got {}", msg.bytes),
        });
    }

    Ok(u32::from_be_bytes(len_buf))
}

/// Read exactly `len` bytes from the socket, looping on partial reads.
fn read_exact_bytes(fd: RawFd, len: usize) -> Result<Vec<u8>, ScribeError> {
    let mut buf = vec![0u8; len];
    let mut total_read = 0usize;

    while total_read < buf.len() {
        let remaining = buf.get_mut(total_read..).ok_or_else(|| ScribeError::IpcError {
            reason: "state buffer slice out of range".to_owned(),
        })?;
        let mut iov = [IoSliceMut::new(remaining)];

        let msg = socket::recvmsg::<()>(fd, &mut iov, None, MsgFlags::empty()).map_err(|e| {
            ScribeError::IpcError { reason: format!("handoff recvmsg (state data) failed: {e}") }
        })?;

        if msg.bytes == 0 {
            return Err(ScribeError::IpcError {
                reason: "handoff peer closed connection while reading state".to_owned(),
            });
        }

        total_read = total_read.checked_add(msg.bytes).ok_or_else(|| ScribeError::IpcError {
            reason: "handoff state read byte count overflowed".to_owned(),
        })?;
    }

    Ok(buf)
}

/// Receive file descriptors from `SCM_RIGHTS` ancillary data.
fn receive_fds(fd: &OwnedFd, expected_count: usize) -> Result<Vec<OwnedFd>, ScribeError> {
    if expected_count > MAX_FDS {
        return Err(ScribeError::IpcError {
            reason: format!("too many fds to receive: {expected_count} (max {MAX_FDS})"),
        });
    }

    let mut data_buf = [0u8; 8];
    let mut ancillary_buf = vec![0u8; SocketAncillary::buffer_size_for_rights(expected_count)];
    let mut ancillary = SocketAncillary::new(&mut ancillary_buf);
    let mut iov = [IoSliceMut::new(&mut data_buf)];

    let bytes_read =
        unix_ancillary::cmsg_recvmsg(fd.as_fd(), &mut iov, &mut ancillary).map_err(|e| {
            ScribeError::IpcError { reason: format!("handoff recvmsg (SCM_RIGHTS) failed: {e}") }
        })?;

    if bytes_read == 0 {
        return Err(ScribeError::IpcError {
            reason: "handoff peer closed connection while reading PTY fds".to_owned(),
        });
    }

    if ancillary.is_truncated() {
        return Err(ScribeError::IpcError {
            reason: "handoff ancillary data was truncated while receiving PTY fds".to_owned(),
        });
    }

    let mut received_fds = Vec::with_capacity(expected_count);
    for message in ancillary.messages() {
        match message {
            AncillaryData::ScmRights(rights) => received_fds.extend(rights),
        }
    }

    if received_fds.len() != expected_count {
        return Err(ScribeError::IpcError {
            reason: format!(
                "fd count mismatch: expected {expected_count}, got {}",
                received_fds.len()
            ),
        });
    }

    Ok(received_fds)
}

/// On Linux, `SOCK_CLOEXEC` is available as a socket flag.
#[cfg(target_os = "linux")]
fn cloexec_flag() -> SockFlag {
    SockFlag::SOCK_CLOEXEC
}

/// On macOS (and other non-Linux), `SOCK_CLOEXEC` does not exist.
/// Return empty flags; the caller must use `set_cloexec_if_needed`.
#[cfg(not(target_os = "linux"))]
fn cloexec_flag() -> SockFlag {
    SockFlag::empty()
}

/// Ensure the socket fd has `FD_CLOEXEC` set after creation.
fn set_cloexec_if_needed(fd: &OwnedFd) -> Result<(), ScribeError> {
    use nix::fcntl::{FcntlArg, FdFlag, fcntl};

    let current = fcntl(fd, FcntlArg::F_GETFD)
        .map_err(|e| ScribeError::IpcError { reason: format!("fcntl(F_GETFD) failed: {e}") })?;

    let mut flags = FdFlag::from_bits_truncate(current);
    flags.insert(FdFlag::FD_CLOEXEC);

    fcntl(fd, FcntlArg::F_SETFD(flags)).map_err(|e| ScribeError::IpcError {
        reason: format!("fcntl(F_SETFD, FD_CLOEXEC) failed: {e}"),
    })?;

    Ok(())
}

// ── Permissions helper ──────────────────────────────────────────────

use std::os::unix::fs::PermissionsExt as _;
