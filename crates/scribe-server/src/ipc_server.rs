mod beads_lane;
mod capabilities;
mod ci_replay;
mod input_lanes;
mod message_policy;
mod mobile_control;
mod output;
mod pty_input;
mod pty_replies;
mod remote_policy;
mod remote_reconcile;
mod session_access;
mod session_handles;
mod session_layout;
mod session_project;

use scribe_remote_core::bootstrap::{Hello as RemoteHello, PREAMBLE_LIMIT, Preamble};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use scribe_pty::claude_picker_filter::ClaudePickerTruncationFilter;
use scribe_pty::ed3_filter::Ed3Filter;
use scribe_pty::lf_crlf_filter::LfCrlfFilter;
use tokio::io::{ReadHalf, WriteHalf};
use tokio::net::unix::UCred;
use tokio::net::{TcpListener, TcpStream, UnixListener};
use tokio::sync::{Mutex, RwLock};
use tracing::{debug, error, info, warn};
use vte::Parser as VteParser;
use vte::ansi::Processor as AnsiProcessor;

use alacritty_terminal::grid::Dimensions as _;
#[cfg(test)]
use scribe_common::ai_state::AiProcessState;
use scribe_common::ai_state::{AiProvider, AiState};
use scribe_common::config as scribe_config;
use scribe_common::error::ScribeError;
use scribe_common::framing::{Frame, read_frame, write_message};
use scribe_common::ids::{SessionId, WindowId, WorkspaceId};
use scribe_common::protocol::{
    AiLaunchSpec, AutomationAction, BEADS_BOARD_PROTOCOL_VERSION, BeadsBoardState,
    BeadsEpicGraphOutcome, BeadsIssueWrite, BeadsIssueWriteGuards, BeadsIssueWriteResult,
    CiRunDelta, ClientMessage, ControllerInfo, LanPeerInfo, LanRefusal, MAX_CI_TRACKED_HEADS,
    ParticipantInfo, PromptMarkKind, REMOTE_PROTOCOL_VERSION, RemotePeerInfo, SearchMatch,
    ServerMessage, ShellTool, TerminalSize, TrustedDeviceInfo, TrustedNetworkInfo, WindowInfo,
    WorkspaceListEntry, WorkspaceMoveOperation, WorkspaceMoveRefusal, WorkspaceMoveResult,
    WorkspaceTransferRefusal, WorkspaceTransferResult, WorkspaceTreeNode,
};
use scribe_common::screen::{ScreenCell, ScreenSnapshot};
use scribe_common::socket::current_uid;
use scribe_common::terminal_images::{
    TerminalImageCapabilities, TerminalImagePlacementKind, TerminalImageReplayMessage,
    TerminalScreenKind,
};
use scribe_pty::event_listener::SessionEvent;
use scribe_pty::metadata::MetadataEvent;
use scribe_pty::osc_interceptor::OscInterceptor;

use crate::beads_board::{BeadsBoardCache, DetailLoadResult, load_issue_detail};
use crate::child_identity::hang_up_inherited_child;
use crate::child_watch::{ChildExit, ChildExitWatcher};
use crate::git_ref_watcher::GitRefWatcherControl;
use crate::github_ci::{DetailInterest, GithubCiTrackerHandle};
use crate::handoff::HandoffSession;
use crate::hook_ingress;
use crate::lan::discovery::{AdvertiseConfig, LanDiscovery, LanPeerHandle, local_hostname};
use crate::lan::identity::DeviceIdentity;
use crate::lan::network::{self, SharedTrustedNetworks, TrustedNetworksStore};
use crate::lan::tls::{DevicePins, LanTls, PeerIdentity, PinDecision};
use crate::lan::trust::{
    APPROVAL_TIMEOUT, ApprovalOutcome, ApprovalRequest, DeviceId, PendingApprovals,
    SharedTrustedDevices, TrustedDevicesStore, decode_device_id_hex,
};
use crate::pty_guard::PtyGuard;
use crate::releases::{ReleaseCatalog, ReleaseFetcher};
use crate::search_cache::{SearchSnapshotCache, SessionSearchCache, SnapshotKey};
use crate::session_exit::{
    CancelWaiter, PauseWaiter, READER_JOIN_TIMEOUT, ReaderJoin, ReaderPause, SessionExitGate,
};
use crate::session_manager::{
    ManagedSession, SessionDefaults, SessionLaunchRequest, SessionManager, SessionSlot,
    build_term_config, snapshot_term,
};
use crate::session_meta::{CwdSource, HandoffIdentity, SessionListing, SessionMeta};
use crate::terminal_image_replay;
use crate::terminal_image_sharing::{
    ImageCommitVerdict, PtyImageReply, SessionImageSharing, augment_device_attributes,
    images_master_enabled, plan_pty_replies, set_images_master_enabled,
};
use crate::terminal_image_state::{
    CommittedImageRead, ObservedTerminalGridSpan, ProductionTerminalFeed, PtyReaderIngress,
    PtyTerminalImageState, SessionTerminalCommit, SessionTerminalError, SessionTerminalOutput,
    TerminalGridObserverHandle, TerminalImageBoundary, TerminalImageProcessPolicy,
    feed_terminal_image_result_production, flush_terminal_observed_production,
    observe_terminal_resize, process_pty_reader_ingress,
};
use crate::updater::UpdaterHandle;
use crate::workspace_manager::{
    TabTransferRequest, WorkspaceManager, WorkspaceMoveCandidates, WorkspaceMoveRequest,
};
use crate::workspace_transfer::RecordedWorkspaceMove;
use capabilities::{Cap, ConnectionCaps};
use message_policy::{FirstFrame, Guard, Route, first_frame, guard, route};
#[cfg(test)]
use output::OUTPUT_QUEUE_PTY_BYTES;
#[cfg(test)]
pub use output::test_shared_writer;
pub use output::{
    AttachedSinks, ClientSink, ClientWriter, OutputSink, SharedWriter, lock_sinks,
    spawn_output_queue,
};
use output::{RepairTarget, keep_batch_cost, shutdown_output_queue};
use pty_input::{LegacyInputData, LegacyInputHandles};
use pty_replies::{ClipboardReply, PtyReplies, PtyReply};
use remote_policy::{RemoteAccess, remote_access};
use remote_reconcile::{Reconcile, RetryCause, Schedule, Wake};
use session_handles::SessionHandles;

/// Buffer size for PTY reads. 64 KiB balances throughput and latency.
const PTY_READ_BUF_SIZE: usize = 64 * 1024;

/// Maximum payload size for a single `KeyInput` message. Legitimate keyboard
/// input is never more than a few dozen bytes; pastes are chunked by the client
/// to fit this limit. Capping at 4 KiB prevents a rogue client from writing
/// 16 MiB (the frame limit) to the PTY in one shot.
const MAX_KEY_INPUT_BYTES: usize = 4 * 1024;

/// Maximum simultaneous LONG-LIVED local IPC connections — the ones that claim a
/// window (`Hello`, or a legacy no-`Hello` first frame). Prevents a same-UID
/// attacker from exhausting memory/tasks by opening thousands of connections;
/// these are also the only local connections that can grow a large output queue,
/// so this cap still bounds the server's per-connection memory. Transient
/// no-window connections are charged to [`MAX_TRANSIENT_CONNECTIONS`] instead
/// (spec 017 US5-5).
const MAX_CONNECTIONS: usize = 32;

/// Maximum simultaneous TRANSIENT local connections — the one-shot no-`Hello`
/// actions that answer at most one frame and never register a window, dominated
/// by `scribe-hook-helper`'s `HookEvent` sends (one connection per hook firing,
/// several per AI turn across every live shell). A SEPARATE semaphore from
/// [`MAX_CONNECTIONS`] is the whole point (spec 017 US5-5, Q7): sharing one pool
/// let a hook burst hold every client slot and lock new windows out of the
/// server. Sixteen concurrent one-shot dispatches is far above the steady-state
/// depth, and an over-cap transient is dropped rather than queued so a burst can
/// never grow unbounded work.
const MAX_TRANSIENT_CONNECTIONS: usize = 16;

/// Admission cap on accepted local connections that have not yet sent a first
/// frame, reserved the instant the stream is accepted — before the handler is
/// spawned — so a flood of silent dialers cannot spawn unbounded tasks (mirrors
/// [`REMOTE_PENDING_HANDSHAKE_CAP`]). Which established pool a connection belongs
/// to is unknowable until its first frame arrives, so this is the only cap the
/// accept loop can charge; it sits generously above both established pools so
/// in-flight handshakes never starve them, and every permit is released within
/// [`LOCAL_PRE_HELLO_TIMEOUT`] at the latest.
const LOCAL_PENDING_CAP: usize = 64;

/// How long an accepted local connection may stay silent before its first frame
/// (spec 017 US5-5, Q7). Every local caller writes its first frame immediately
/// after connecting, so a connection still silent after five seconds is a
/// half-open or abandoned dialer holding a pending admission slot. Reads AFTER
/// the first frame stay untimed — an idle window is legitimate — and remote
/// connections keep their own [`REMOTE_IDLE_READ_TIMEOUT`].
const LOCAL_PRE_HELLO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// Bound a one-shot agent call if the foreground client never reports action completion.
const AGENT_ACTION_COMPLETION_TIMEOUT: std::time::Duration = std::time::Duration::from_mins(1);

/// Maximum number of session IDs in a single `Subscribe` message. Prevents
/// a client from holding the workspace write-lock in a tight loop.
const MAX_SUBSCRIBE_IDS: usize = 256;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct PreservedAiScrollback {
    baseline_history: Option<usize>,
}

impl PreservedAiScrollback {
    fn reset(&mut self) {
        self.baseline_history = None;
    }

    fn needs_baseline(&self) -> bool {
        self.baseline_history.is_none()
    }

    fn set_baseline(&mut self, history: usize) {
        self.baseline_history = Some(history);
    }

    fn trim_target(&self, current_history: usize) -> Option<usize> {
        self.baseline_history.and_then(|baseline| (current_history > baseline).then_some(baseline))
    }
}

/// Server-owned image capability for one session, shared by the PTY reader
/// (replies, fan-out) and the dispatch path (attach admission, kill switch).
/// A **std** mutex for the same reason as [`ClientWriter`]: every critical
/// section is non-blocking bookkeeping and never spans an `.await`.
pub type SharedImageSharing = Arc<std::sync::Mutex<SessionImageSharing>>;

/// One session's authoritative terminal-image seam, shared between its PTY
/// reader and its [`LiveSession`] registry entry.
///
/// The reader is the only mutator; the registry handle exists so a hot reload
/// can export the committed scene without asking the reader to cooperate — it
/// is parked on a `read()` at that moment and would never answer. A **tokio**
/// mutex because the reader holds the seam across the awaited ingress feed.
// @lat: [[terminal-images#Terminal Images#Image State Across Handoff]]
pub type SessionImageState = Arc<Mutex<PtyTerminalImageState>>;

/// Lock one session's image capability.
pub fn lock_image_sharing(
    sharing: &SharedImageSharing,
) -> std::sync::MutexGuard<'_, SessionImageSharing> {
    sharing.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Monotonic per-session cursor over output the shared `Term` has consumed.
///
/// A PTY chunk advances it by its byte count; a non-byte Term mutation the client
/// mirrors through a frame of its own (a scrollback trim) advances it by one. The
/// counter is read and written ONLY while the session's `Term` mutex is held, so
/// "cursor ≥ C" and "the Term reflects everything tagged ≤ C" are the same
/// statement — which is what lets an attach snapshot decide, without a second
/// critical section, which buffered frames it already contains.
#[derive(Default)]
pub struct TermCommit(AtomicU64);

impl TermCommit {
    /// Read the cursor. Everyone except the owning PTY reader must hold the
    /// `Term` lock; the reader is the sole writer, so its own reads are exact
    /// off-lock.
    pub(crate) fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    /// Advance the cursor past an applied Term mutation, returning the new value.
    /// Call only under the `Term` lock.
    fn advance(&self, delta: u64) -> u64 {
        self.0.fetch_add(delta, Ordering::Relaxed).saturating_add(delta)
    }
}

/// A byte chunk's contribution to the [`TermCommit`] cursor.
fn chunk_len(bytes: &[u8]) -> u64 {
    u64::try_from(bytes.len()).unwrap_or(u64::MAX)
}

/// Shared handle on a session's [`TermCommit`] cursor, held by the PTY reader
/// (the sole writer) and read by the attach path under the `Term` lock.
pub type SessionCommit = Arc<TermCommit>;

/// Server-wide registry of all running sessions. Shared across client
/// handlers and the handoff listener — sessions survive client disconnects.
///
/// **Lock order (spec 017 US1-1):** acquire this before the
/// `workspace_manager` guard, never the other way round, and hold neither
/// across an `.await`. A path that needs a workspace read first — `CloseWindow`
/// resolving a window's session ids — must release it before it touches the
/// registry, so the two never overlap in the opposite direction. The close
/// protocol this exists for is documented in [`crate::session_exit`].
pub type LiveSessionRegistry = Arc<RwLock<HashMap<SessionId, LiveSession>>>;

/// Feature 015 (T006, D1): the single per-window share registry that replaces the
/// three pre-015 per-window maps (`connected_clients`, `window_controllers`,
/// `window_clipboard_gating`) and their `WindowOwnership` tri-lock. Every
/// roster / control / gating / grid mutation for a window is one write-lock
/// acquisition on this map, so the fixed lock order and its drift hazard cease to
/// exist. In the default `SingleController` mode a window's share holds exactly
/// one participant (the legacy writer), so all derived state is byte-identical to
/// feature 013.
pub type WindowShares = Arc<RwLock<HashMap<WindowId, WindowShare>>>;

/// What every viewer of a repository's CI is shown, by repository root. The
/// server owns it: windows are sent each change to it, and a phone, which is
/// never sent anything, asks for it.
#[derive(Default)]
pub struct CiViews {
    /// Dismissed heads, newest first. A root can display several concurrent
    /// heads, so dismissing one must not un-dismiss another; entries leave on
    /// the head's `Cleared` delta and are bounded by the tracked-head cap.
    pub(crate) dismissed: HashMap<PathBuf, Vec<String>>,
    /// The heads on show, newest first, kept by the rule every window
    /// applies to what it is sent.
    pub(crate) shown: HashMap<PathBuf, Vec<scribe_common::protocol::CiRunState>>,
}

impl CiViews {
    /// Take a head off show, and say whether it was on.
    fn hide(&mut self, repo_root: &Path, head_sha: &str) -> bool {
        let Some(heads) = self.shown.get_mut(repo_root) else { return false };
        let before = heads.len();
        heads.retain(|state| state.head_sha != head_sha);
        let hidden = heads.len() != before;
        if heads.is_empty() {
            self.shown.remove(repo_root);
        }
        hidden
    }

    /// Take out every head whose time on show is up, and name each.
    fn retire(&mut self, now_epoch_secs: u64) -> Vec<(PathBuf, String)> {
        let retired: Vec<_> = self
            .shown
            .iter()
            .flat_map(|(root, heads)| heads.iter().map(move |state| (root, state)))
            .filter(|(_, state)| ci_time_is_up(state, now_epoch_secs))
            .map(|(root, state)| (root.clone(), state.head_sha.clone()))
            .collect();
        for (root, head_sha) in &retired {
            self.hide(root, head_sha);
        }
        retired
    }
}

/// Whether a head has been on show for as long as its outcome earns it.
fn ci_time_is_up(state: &scribe_common::protocol::CiRunState, now_epoch_secs: u64) -> bool {
    state.shown_until_epoch_secs().is_some_and(|until| until <= now_epoch_secs)
}

fn epoch_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

pub type SharedCiViews = Arc<RwLock<CiViews>>;

/// Feature 013: identity of the client currently controlling a window under the
/// single-writer ownership model. `Local` is a Unix-socket client on this
/// machine; `Remote` is an approved device on either remote transport. Tracked per window in
/// [`WindowControllers`], re-bound under the same claim path as
/// [`ConnectedClients`] so the two never drift, and consumed by the window-list
/// controller field (FR-009b) and the `WindowTakenOver` naming (FR-007).
#[derive(Clone)]
pub enum ControllerIdentity {
    /// A local Unix-socket controller (this machine).
    Local,
    /// A remote controller, named by the device name it advertises.
    Remote { device_name: String },
}

impl ControllerIdentity {
    /// The window-list / picker view of this controller: `Some` only for a
    /// remote controller (a local controller needs no device label).
    fn to_controller_info(&self) -> Option<ControllerInfo> {
        match self {
            ControllerIdentity::Local => None,
            ControllerIdentity::Remote { device_name } => {
                Some(ControllerInfo { device_name: device_name.clone() })
            }
        }
    }

    /// The `WindowTakenOver` frame naming this controller as the new owner, sent
    /// to a displaced client (FR-007). A local controller is named "this
    /// machine".
    fn window_taken_over(&self) -> ServerMessage {
        ServerMessage::WindowTakenOver {
            device_name: self.participant_naming(),
            login_name: scribe_common::protocol::LegacyLogin,
        }
    }

    /// The device name for a roster [`ParticipantInfo`] (feature 015 T022). A
    /// local participant is "this machine"; the `is_local` flag carries the
    /// real distinction.
    fn participant_naming(&self) -> String {
        match self {
            ControllerIdentity::Local => "this machine".to_string(),
            ControllerIdentity::Remote { device_name } => device_name.clone(),
        }
    }

    /// Compact identity label for the feature-013 control-transition traces
    /// (T027): `local` for a Unix-socket controller, the device name for a
    /// remote peer. Distinct from the canonical `REMOTE_AUDIT_TARGET` lines —
    /// this only annotates who holds a window across an ownership transition.
    fn transition_label(&self) -> Cow<'static, str> {
        match self {
            ControllerIdentity::Local => Cow::Borrowed("local"),
            ControllerIdentity::Remote { device_name } => Cow::Owned(device_name.clone()),
        }
    }
}

/// Feature 015 (T006): a server-monotonic participant identifier, stable for a
/// connection's lifetime and used as the `WindowShare.participants` key plus the
/// roster / control-grant target.
pub type ParticipantId = u64;

/// Allocate the next process-wide monotonic [`ParticipantId`]. One counter for
/// the whole server suffices — ids only need to be unique across live
/// participants, and the space never wraps in practice.
fn allocate_participant_id() -> ParticipantId {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// Feature 015: how a participant reached the share, for roster / audit and
/// eject-on-revoke (data-model Participant.transport). The finer tailnet-vs-LAN
/// split lands with the audit / eject consumers (US3 / T033); until then a remote
/// participant is a single `Remote` bucket, matching what the claim path knows at
/// construction (`ControllerIdentity` local vs remote).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ParticipantTransport {
    /// The owning machine's local Unix-socket client.
    Local,
    /// An authenticated remote peer (tailnet or LAN).
    Remote,
}

/// Whether a desktop participant can explain and reclaim per-session control.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum SessionControlSupport {
    #[default]
    Unsupported,
    Supported,
}

/// One machine's membership in a window share, including its output queue.
/// What it advertised in `Hello` is read from its writer ([`Participant::caps`]).
pub struct Participant {
    session_controls: SessionControlSupport,
    /// Stable id for this connection's lifetime; roster + control-grant target.
    pub id: ParticipantId,
    /// The connection's write sink and identity token: `Arc::ptr_eq` on this Arc
    /// is the ownership guard preserved from feature 013, and it is the fan-out
    /// sink: its `ClientSink` enqueues into the connection's output queue.
    pub writer: SharedWriter,
    /// `Local` (owner) or `Remote { device, login }`, for the window-list
    /// controller field and the `WindowTakenOver` naming.
    pub identity: ControllerIdentity,
    /// How the participant reached the share; drives the participant-limit count
    /// (remote joins only) and, later, audit / eject-on-revoke.
    pub transport: ParticipantTransport,
    /// A participant can display several differently sized panes in one window.
    viewports: HashMap<SessionId, TerminalSize>,
    /// Dormant tabs can publish directory metadata once Welcome has been queued.
    cwd_queue: Option<OutputSink>,
    /// Installed after Welcome only for a client advertising `ci_run_bar`.
    ci: Option<ci_replay::CiSubscription>,
}

impl Participant {
    /// Construct a participant with a fresh id and an empty viewport.
    fn new(
        writer: &SharedWriter,
        identity: ControllerIdentity,
        transport: ParticipantTransport,
    ) -> Self {
        Self {
            id: allocate_participant_id(),
            writer: Arc::clone(writer),
            identity,
            transport,
            viewports: HashMap::new(),
            cwd_queue: None,
            ci: None,
            session_controls: SessionControlSupport::Unsupported,
        }
    }

    /// The local owning-machine participant (Unix-socket client).
    fn local(writer: &SharedWriter) -> Self {
        Self::new(writer, ControllerIdentity::Local, ParticipantTransport::Local)
    }

    /// Build the participant a `Hello` claim registers: its controller identity
    /// and transport.
    fn from_claim(claim: &HelloClaim<'_>, writer: &SharedWriter) -> Self {
        let transport = match claim.controller {
            ControllerIdentity::Local => ParticipantTransport::Local,
            ControllerIdentity::Remote { .. } => ParticipantTransport::Remote,
        };
        Self::new(writer, claim.controller.clone(), transport)
    }

    /// What this participant's connection advertised in its `Hello`. The bits
    /// belong to the connection, so a takeover's new participant brings its
    /// own and none of the displaced one's survive.
    fn caps(&self) -> ConnectionCaps {
        self.writer.caps()
    }
}

/// Feature 015 (T006, D2): who may type in a window, per mode. Replaces the
/// implicit single-writer holder that feature 013 derived from `connected_clients`.
pub enum ControlState {
    /// `SingleController` mode — legacy 013 exclusive ownership. The writer Arc IS
    /// the holder (`Arc::ptr_eq`), identical to feature 013.
    LegacyExclusive { writer: SharedWriter },
    /// Collaborative free-for-all. Every attached participant may type; no
    /// distinguished holder.
    FreeForAll,
}

/// Coalesce reports from one layout pass without waiting for a drag to stop.
#[derive(Default)]
pub struct AuthoritativeGrid {
    pending: HashSet<SessionId>,
    scheduled: Option<tokio::time::Instant>,
    next_allowed: Option<tokio::time::Instant>,
}

impl AuthoritativeGrid {
    fn arm_trailing_apply(&mut self) -> Option<tokio::time::Instant> {
        if self.scheduled.is_some() || self.pending.is_empty() {
            return None;
        }
        let first = tokio::time::Instant::now() + std::time::Duration::from_millis(50);
        self.scheduled = Some(self.next_allowed.map_or(first, |next| next.max(first)));
        self.scheduled
    }

    // Keep the timer armed through every pane's replay so an older batch
    // cannot overtake a new one while its first pane is still compressing.
    fn finish_batch(&mut self, deadline: tokio::time::Instant) -> Option<tokio::time::Instant> {
        if self.scheduled != Some(deadline) {
            return None;
        }
        self.scheduled = None;
        self.arm_trailing_apply()
    }
}

/// Feature 015 (T006, D1): the full state of one window shared across machines —
/// the single source of truth that replaces the three retired per-window maps and
/// their fixed lock order.
pub struct WindowShare {
    /// Attached machines, keyed by id; always ≥1 (the current controller).
    pub participants: HashMap<ParticipantId, Participant>,
    /// Who may type, per mode.
    pub control: ControlState,
    /// The smallest-wins authoritative grid (FR-012). Driven by T014.
    pub grid: AuthoritativeGrid,
    /// Snapshot of `RemoteConfig.sharing_mode` at last mutation.
    pub mode: scribe_config::SharingMode,
    /// Snapshot of `control_acquisition`: whether a phone takes control of a
    /// session at once or after this machine approves.
    pub control_acquisition: scribe_config::ControlAcquisition,
    /// Snapshot of `participant_limit`; `None` = unlimited (FR-018). Enforced at
    /// the join by T011.
    pub participant_limit: Option<u32>,
}

impl WindowShare {
    /// Build a share holding one participant, with the initial `ControlState` for
    /// `mode` (D2): `LegacyExclusive` for `SingleController` and `FreeForAll`
    /// for free-for-all.
    fn new(
        participant: Participant,
        mode: scribe_config::SharingMode,
        control_acquisition: scribe_config::ControlAcquisition,
        participant_limit: Option<u32>,
    ) -> Self {
        let writer = Arc::clone(&participant.writer);
        let control = match mode {
            scribe_config::SharingMode::SingleController => {
                ControlState::LegacyExclusive { writer }
            }
            scribe_config::SharingMode::FreeForAll => ControlState::FreeForAll,
        };
        let mut participants = HashMap::with_capacity(1);
        participants.insert(participant.id, participant);
        Self {
            participants,
            control,
            grid: AuthoritativeGrid::default(),
            mode,
            control_acquisition,
            participant_limit,
        }
    }

    /// Build a `SingleController` share holding exactly one participant — the
    /// legacy writer — with `LegacyExclusive` control (the legacy-parity and
    /// takeover shape).
    fn new_single_controller(participant: Participant) -> Self {
        Self::new(
            participant,
            scribe_config::SharingMode::SingleController,
            scribe_config::ControlAcquisition::FreeClaim,
            None,
        )
    }

    /// Register an additional participant in this share (feature 015 T010, the
    /// additive join, FR-002). No control change, no disturbance to existing
    /// participants.
    fn add_participant(&mut self, participant: Participant) {
        self.participants.insert(participant.id, participant);
    }

    /// Remove the participant whose sink is `writer` (`Arc::ptr_eq`) — a
    /// shared-mode participant leaving (feature 015 T010/T019). Returns the
    /// removed participant's id.
    fn remove_participant_by_writer(&mut self, writer: &SharedWriter) -> Option<ParticipantId> {
        let id = self
            .participants
            .iter()
            .find(|(_, p)| Arc::ptr_eq(&p.writer, writer))
            .map(|(id, _)| *id)?;
        let departed = self.participants.remove(&id)?;
        self.grid.pending.extend(departed.viewports.into_keys());
        Some(id)
    }

    /// Count of currently-attached REMOTE participants — the quantity
    /// `participant_limit` bounds (the local owner is exempt, FR-007/FR-018).
    fn remote_participant_count(&self) -> usize {
        self.participants
            .values()
            .filter(|p| matches!(p.transport, ParticipantTransport::Remote))
            .count()
    }

    /// Every participant's writer (takeover displaces them all, T010/FR-003).
    fn all_writers(&self) -> Vec<SharedWriter> {
        self.participants.values().map(|p| Arc::clone(&p.writer)).collect()
    }

    /// Writers that advertised support for agent activity and prompt frames.
    fn agent_api_writers(&self) -> Vec<SharedWriter> {
        self.participants
            .values()
            .filter(|participant| participant.caps().has(Cap::AgentApi))
            .map(|participant| Arc::clone(&participant.writer))
            .collect()
    }

    /// Owning-machine client eligible to answer an agent capability prompt.
    fn local_agent_api_writer(&self) -> Option<SharedWriter> {
        self.participants
            .values()
            .find(|participant| {
                participant.transport == ParticipantTransport::Local
                    && participant.caps().has(Cap::AgentApi)
            })
            .map(|participant| Arc::clone(&participant.writer))
    }

    /// The smallest-wins grid across attached participants that have reported a
    /// viewport (D3, FR-012): `min(rows) × min(cols)`. `None` until at least one
    /// participant has reported.
    fn smallest_viewport(&self, session_id: SessionId) -> Option<(u16, u16)> {
        self.participants
            .values()
            .filter_map(|p| p.viewports.get(&session_id))
            .map(|v| (v.rows, v.cols))
            .reduce(|(ar, ac), (br, bc)| (ar.min(br), ac.min(bc)))
    }

    /// The participant treated as the window's controller for listing / routing:
    /// the `LegacyExclusive` writer's participant, or in a free-for-all the
    /// local owner, else the earliest remaining remote participant.
    fn controller_participant(&self) -> Option<&Participant> {
        match &self.control {
            ControlState::LegacyExclusive { writer } => {
                self.participants.values().find(|p| Arc::ptr_eq(&p.writer, writer))
            }
            ControlState::FreeForAll => {
                self.local_participant().or_else(|| self.participants.values().min_by_key(|p| p.id))
            }
        }
    }

    /// The current controller's write sink (window-list / broadcast / dispatch
    /// routing target).
    fn controller_writer(&self) -> Option<&SharedWriter> {
        self.controller_participant().map(|p| &p.writer)
    }

    /// The current controller's identity (window-list controller field, takeover
    /// naming).
    fn controller_identity(&self) -> Option<&ControllerIdentity> {
        self.controller_participant().map(|p| &p.identity)
    }

    /// The window's OSC 52 clipboard-gating bit: the current controller's
    /// per-participant capability (byte-identical to the retired per-window map in
    /// `SingleController` mode).
    fn clipboard_gating(&self) -> bool {
        self.controller_participant().is_some_and(|p| p.caps().has(Cap::ClipboardGating))
    }

    /// Whether `writer` is still the window's registered controller — the feature
    /// 013 `Arc::ptr_eq` identity-token guard, now resolved through the share.
    fn is_controlled_by(&self, writer: &SharedWriter) -> bool {
        self.controller_writer().is_some_and(|current| Arc::ptr_eq(current, writer))
    }

    /// The attached participant whose sink is `writer` (`Arc::ptr_eq`), if any.
    fn participant_for_writer(&self, writer: &SharedWriter) -> Option<&Participant> {
        self.participants.values().find(|p| Arc::ptr_eq(&p.writer, writer))
    }

    /// The attached participant whose sink is `writer`, mutably.
    fn participant_for_writer_mut(&mut self, writer: &SharedWriter) -> Option<&mut Participant> {
        self.participants.values_mut().find(|p| Arc::ptr_eq(&p.writer, writer))
    }

    /// The participant id whose sink is `writer` (`Arc::ptr_eq`), if attached.
    fn participant_id_for_writer(&self, writer: &SharedWriter) -> Option<ParticipantId> {
        self.participant_for_writer(writer).map(|p| p.id)
    }

    /// The local owning-machine participant, if present.
    fn local_participant(&self) -> Option<&Participant> {
        // Explicit joins can also be local. The original owner's ID comes first.
        self.participants
            .values()
            .filter(|p| matches!(p.identity, ControllerIdentity::Local))
            .min_by_key(|p| p.id)
    }

    /// Whether `writer`'s departure ends the whole share: the `LegacyExclusive`
    /// writer in `SingleController`, or the local owner in a shared window. A
    /// remote participant leaving only removes itself (feature 015 T019).
    fn is_owner_connection(&self, writer: &SharedWriter) -> bool {
        match &self.control {
            ControlState::LegacyExclusive { writer: w } => Arc::ptr_eq(w, writer),
            ControlState::FreeForAll => {
                self.local_participant().is_some_and(|p| Arc::ptr_eq(&p.writer, writer))
            }
        }
    }

    /// The full-state roster payload for a `ShareRoster` broadcast (feature 015
    /// T022): every participant with its identity naming and `is_local` flag,
    /// ordered by (monotonic) participant id ≈ join order.
    fn roster(&self) -> Vec<ParticipantInfo> {
        let mut roster: Vec<ParticipantInfo> = self
            .participants
            .values()
            .map(|p| ParticipantInfo {
                participant_id: p.id,
                device_name: p.identity.participant_naming(),
                is_local: matches!(p.identity, ControllerIdentity::Local),
            })
            .collect();
        roster.sort_by_key(|p| p.participant_id);
        roster
    }

    /// The remote participants' controller info for the window-list occupancy
    /// enrichment (feature 015 T022/T026), ordered by device.
    fn remote_controller_infos(&self) -> Vec<ControllerInfo> {
        let mut infos: Vec<ControllerInfo> =
            self.participants.values().filter_map(|p| p.identity.to_controller_info()).collect();
        infos.sort_by(|a, b| a.device_name.cmp(&b.device_name));
        infos
    }
}

/// Agent world-capture view (spec 027). Implemented against the library's
/// trait via `crate::agent_api` in both compiles of this file — the binary
/// re-exports the library's `agent_api`, so its recompiled `WindowShare`
/// still satisfies the one nominal bound `agent_api::world::capture` uses.
impl crate::agent_api::world::ShareView for WindowShare {
    fn sharing_mode(&self) -> scribe_config::SharingMode {
        self.mode
    }

    fn participant_count(&self) -> usize {
        self.participants.len()
    }
}

#[derive(Clone)]
pub struct IpcServerState {
    /// The config the server is running on. Startup loads it and
    /// `ConfigReloaded` replaces it; a reader that needs a setting asks here
    /// rather than opening `config.toml` itself.
    pub config: Arc<crate::config::CurrentConfig>,
    pub session_manager: Arc<SessionManager>,
    pub workspace_manager: Arc<RwLock<WorkspaceManager>>,
    /// Last-good Beads snapshots, shared by every window on this server.
    pub beads_boards: BeadsBoardCache,
    pub live_sessions: LiveSessionRegistry,
    /// Feature 015 (T006, D1): the single per-window share registry that replaces
    /// the three retired per-window maps (`connected_clients`,
    /// `window_clipboard_gating`, `window_controllers`) and their tri-lock. Holds
    /// the participant set, control state, clipboard-gating bits, and grid for
    /// every connected window; in `SingleController` mode each share carries one
    /// participant, so all derived state is byte-identical to feature 013.
    pub window_shares: WindowShares,
    /// What every viewer of a repo's CI is shown: the heads on show and the
    /// ones dismissed, shared across every attached window and phone.
    pub ci_views: SharedCiViews,
    /// Existing tracker loop; detail interest reuses its auth and scheduler.
    pub github_ci_tracker: GithubCiTrackerHandle,
    pub updater_handle: Arc<UpdaterHandle>,
    /// In-memory cache of GitHub releases populated lazily on the first
    /// `ListReleases` request and refreshed in the background past its TTL.
    /// See [`crate::releases`] for the cache state machine.
    pub release_catalog: Arc<Mutex<ReleaseCatalog>>,
    /// Fetcher used to refresh `release_catalog`. Production wires the real
    /// `GithubReleaseFetcher`; tests may inject deterministic stubs.
    pub release_fetcher: Arc<dyn ReleaseFetcher>,
    /// Server-wide registry of per-session env-store state (baselines,
    /// working deltas, status, and per-session persist schedulers). Owned
    /// here so hook ingress (`crate::hook_ingress`) and the session
    /// lifecycle paths share one source of truth. See
    /// `specs/006-persist-terminal-env/data-model.md` for the ownership
    /// rules.
    pub env_store: Arc<crate::env_store::EnvStoreState>,
    /// Feature 013/014: shared control handle for the remote-control listeners.
    /// Startup and every `ConfigReloaded` reconcile each transport's listener
    /// live via the supervisor (tailnet + LAN) to start, stop, or rebind it; the
    /// accept path consults the matching per-transport state for the disable-race
    /// refusal and the connection cap.
    pub remote_control: Arc<RemoteControl>,
    /// Server-wide local-push detector, absent internally while its setting is off.
    pub git_ref_watcher: Arc<GitRefWatcherControl>,
    /// Bounded one-shot request router for the local agent control surface.
    pub agent_api: crate::agent_api::AgentApiState,
    /// Per-launch session content recovered from the previous process's state
    /// dump ([`crate::state_dump`]), keyed by env-envelope id. A cold-restart
    /// `CreateSession` naming a recovered launch consumes its entry and seeds
    /// the fresh Term with the pre-crash scrollback before the shell's first
    /// byte; everything else leaves the map untouched.
    pub recovered_sessions: crate::state_dump::RecoveredSessions,
    /// Spec 029: the workspace-transfer gate + bounded idempotency ledger.
    /// The transfer transaction, the handoff/state-dump snapshotter, and the
    /// agent world capture all acquire it before their registry guards, so no
    /// reader ever observes a half-committed move.
    pub workspace_transfers: crate::workspace_transfer::TransferGate,
    /// Tab-mirror streams paired with the windows viewing them; see
    /// [`crate::mirror_stream`].
    pub mirror_streams: crate::mirror_stream::MirrorStreams,
}

struct ClientDispatchContext<'a> {
    server: &'a IpcServerState,
    writer: &'a SharedWriter,
    window_id: WindowId,
    /// Whether this connection arrived over a remote transport (tailnet or LAN)
    /// rather than the local Unix socket. Gates local-only messages — e.g. the
    /// feature-014 `LanApprovalDecision`, which only the owning machine's own GUI
    /// may answer (contracts/lan-protocol.md).
    is_remote: bool,
}

/// The borrowed per-connection state threaded through the establish + message
/// read paths. Bundled into one `Copy` handle so both stay under Clippy's
/// argument threshold (mirrors [`StartSessionIds`]).
#[derive(Clone, Copy)]
struct ConnState<'a> {
    server: &'a IpcServerState,
    writer: &'a SharedWriter,
}

struct CreateSessionRequest {
    workspace_id: WorkspaceId,
    split_direction: Option<scribe_common::protocol::LayoutDirection>,
    cwd: Option<std::path::PathBuf>,
    size: Option<TerminalSize>,
    command: Option<Vec<String>>,
    ai_launch: Option<AiLaunchSpec>,
    shell_tool: Option<ShellTool>,
    env_envelope_id: Option<String>,
}

#[derive(Clone, Copy)]
struct SessionRuntimeContext<'a> {
    workspace_manager: &'a Arc<RwLock<WorkspaceManager>>,
    live_sessions: &'a LiveSessionRegistry,
    git_ref_watcher: &'a Arc<GitRefWatcherControl>,
    /// Feature 015 (T006): the per-window share registry, consulted by the PTY
    /// reader for the controller's spec-010 clipboard-gating bit.
    window_shares: &'a WindowShares,
    /// Asked, once a session is registered, whether a reload has replaced the
    /// defaults it was stamped with.
    session_manager: &'a SessionManager,
}

#[derive(Clone, Copy)]
pub struct MetadataRuntime<'a> {
    pub workspace_manager: &'a Arc<RwLock<WorkspaceManager>>,
    pub live_sessions: &'a LiveSessionRegistry,
    pub window_shares: &'a WindowShares,
    pub git_ref_watcher: &'a Arc<GitRefWatcherControl>,
}

/// Bundle of session/window identifiers passed to [`start_session`]. Grouped
/// into one struct so the argument count stays under Clippy's
/// `too_many_arguments` threshold.
#[derive(Clone, Copy)]
struct StartSessionIds {
    session: SessionId,
    workspace: WorkspaceId,
    window: WindowId,
}

/// State needed by the PTY reader task, extracted from `ManagedSession`.
struct PtyReaderState {
    session_id: SessionId,
    /// Window this session belongs to. Used by the OSC 52 gating arms to
    /// look up the attached client's `clipboard_gating` capability bit
    /// (spec 010 C7) without re-reading the workspace manager on every
    /// event.
    window_id: WindowId,
    child_pid: u32,
    pty_read: ReadHalf<scribe_pty::async_fd::AsyncPtyFd>,
    /// The session's shared handles, the same set its [`LiveSession`] holds.
    handles: SessionHandles,
    /// Cancellation arm raced against the PTY read. The master fd is
    /// duplicated into the resize fd and the `LiveSession`'s `Pty`, so a
    /// SIGHUP-trapping child would otherwise park this task on a `read()`
    /// that can never EOF.
    cancel: CancelWaiter,
    /// Handoff pause arm, checked before every read and raced against it, so
    /// a session being handed to a successor stops consuming its PTY (see
    /// [`crate::session_exit::ReaderPause`]).
    pause: PauseWaiter,
    /// What this reader owes the program: terminal query answers queued for
    /// the PTY and written from the read loop, so the reader is never parked
    /// on a program that is not reading its input.
    replies: PtyReplies,
    /// Where this reader is in the settle that precedes a park. See
    /// [`settle_then_park`].
    pause_settle: PauseSettle,
    /// Whether the bytes read so far end between two sequences, followed
    /// over the same bytes the parsers and filters are given. A reader may
    /// only stop for good where a fresh parser would read on as its own
    /// would.
    boundary: scribe_pty::sequence_boundary::SequenceBoundary,
    ansi_processor: AnsiProcessor,
    osc_parser: VteParser,
    event_rx: tokio::sync::mpsc::UnboundedReceiver<SessionEvent>,
    workspace_manager: Arc<RwLock<WorkspaceManager>>,
    live_sessions: LiveSessionRegistry,
    git_ref_watcher: Arc<GitRefWatcherControl>,
    /// Feature 015 (T006): the per-window share registry, read for the window
    /// controller's spec-010 clipboard-gating capability bit.
    window_shares: WindowShares,
    /// Per-session OSC 52 gating state (spec 010 E3). Wave 2 only uses
    /// `outstanding_prompt` + `policy`; the burst-reuse fields land later.
    //
    // @lat: [[server#Sessions#Clipboard Gating]]
    clipboard_burst: ClipboardBurstState,
    /// Pending OSC 52 read requests awaiting the client's
    /// `ClipboardBridgeReadReply`, keyed by the `PromptId` echoed in the
    /// bridge request. Each entry holds the formatter alacritty handed us
    /// so we can rebuild the OSC 52 reply once the host clipboard text
    /// arrives.
    pending_clipboard_reads: HashMap<scribe_common::protocol::PromptId, PendingClipboardRead>,
    /// Most-recently emitted prompt that has yet to be acknowledged.
    /// Stores both the deferred op so the response handler can replay the
    /// PTY-side reply (writes: forward bridge; reads: forward bridge or
    /// reply empty) using the same data the prompt arm captured.
    pending_clipboard_prompt: Option<PendingClipboardPrompt>,
    /// Inbound channel for client→PTY-reader OSC 52 control messages
    /// (`ClipboardPromptResponse`, `ClipboardBridgeReadReply`). The matching
    /// sender hangs off [`LiveSession::clipboard_command_tx`] and is the
    /// only path back into the reader task from the client message
    /// dispatcher.
    clipboard_command_rx: tokio::sync::mpsc::UnboundedReceiver<ClipboardCommand>,
    /// Reusable buffer for OSC events — cleared between iterations to avoid
    /// allocating a new `Vec` on every PTY read.
    osc_events: Vec<MetadataEvent>,
    /// Last known CWD from `/proc/pid/cwd`, used to detect changes triggered
    /// by title-change events (for shells that emit OSC 0 but not OSC 7).
    last_proc_cwd: Option<std::path::PathBuf>,
    /// Strips ED 3 (`\x1b[3J`) from supported AI sessions to preserve scrollback.
    ed3_filter: Ed3Filter,
    /// Neutralises Claude Code's picker-truncation 3rd-redraw to keep typed
    /// input visible (workaround for an `alacritty_terminal` row-tracking
    /// off-by-one vs xterm at the wrap-pending boundary).
    claude_picker_filter: ClaudePickerTruncationFilter,
    /// Upgrades bare LF to CRLF in PTY output so `alacritty_terminal`'s
    /// `linefeed` clears `input_needs_wrap` (via the inserted CR) — works
    /// around an upstream bug where wrap+LF advances the cursor by 2 rows
    /// instead of 1, breaking cursor-up redraws like release.sh's bash
    /// progress panel. Always-on, no AI-provider gating.
    lf_crlf_filter: LfCrlfFilter,
    /// Last AI provider seen for this session, if any.
    ai_provider: Option<AiProvider>,
    /// `FOCUS_IN_OUT` as of the previous chunk, so the reader can deliver the
    /// current focus state exactly once per DECSET 1004 enable.
    focus_mode_was_active: bool,
    /// Duplicate-redraw trim baseline for the current AI scrollback epoch.
    preserved_ai_scrollback: PreservedAiScrollback,
    /// Waiting for the first filtered redraw in the epoch to commit.
    pending_ai_scrollback_baseline: bool,
    /// Last emitted application-image evidence, so the summary line is written
    /// once per real change instead of once per PTY read.
    image_evidence: ImageApplicationEvidence,
}

/// What a real terminal application's graphics have done to this session.
///
/// The cumulative counters come from the observed boundaries of every
/// committed read, so they survive the erase or scroll that retires a
/// placement; the placement counts are the live canonical snapshot, which is
/// what names Kitty classic, Kitty Unicode-placeholder, and Sixel apart.
// @lat: [[terminal-images#Terminal Images#Pinned Application Corpus]]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ImageApplicationEvidence {
    /// Replies written back to the PTY (Kitty results and augmented DA).
    replies: u64,
    /// Kitty commands observed, including queries and continuations.
    kitty_commands: u64,
    /// Kitty commands that completed a transfer with decoded canonical facts.
    kitty_transfers: u64,
    /// Sixel images decoded from DCS payloads.
    sixel_images: u64,
    /// Typed graphics failures raised by framing, decode, or storage.
    failures: u64,
    /// Live canonical placements by kind.
    classic_placements: usize,
    placeholder_placements: usize,
    sixel_placements: usize,
}

/// Minimum spacing between two grid applies driven by one session's `Resize`
/// stream (spec 017 US7-3) — 250 ms, so a continuous drag settles to at most
/// four applies per second. Matches the shared-window debounce window.
const RESIZE_APPLY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

/// What a `Resize` report has to do once [`ResizePacer`] has admitted it.
enum ResizeAdmission {
    /// Nothing has been applied inside the current window: apply now.
    ApplyNow,
    /// Too soon after the last apply and no timer is counting down. The caller
    /// arms one for this delay; it applies whatever is pending when it fires.
    Arm(std::time::Duration),
    /// A timer is already counting down and will pick this report up.
    Coalesced,
}

/// Rate limiter over one session's controller-driven grid applies (spec 017
/// US7-3). A drag republishes a pane's grid every frame, and each report used to
/// drive a full `Term` reflow plus a `TIOCSWINSZ` — so the reflows ran at event
/// rate and the child paid a `SIGWINCH` per step. Applies now run leading-edge
/// and then no more often than [`RESIZE_APPLY_INTERVAL`], with the newest report
/// held as the trailing one so the drag always lands on the size it stopped at.
#[derive(Default)]
struct ResizePacer {
    /// When the last apply ran; `None` until the first report, which is why an
    /// isolated resize is never delayed.
    last_apply: Option<std::time::Instant>,
    /// Newest size reported since that apply, waiting on the armed timer.
    pending: Option<TerminalSize>,
    /// Whether a trailing-apply task is already counting down for this session.
    armed: bool,
}

impl ResizePacer {
    /// Admit one report and decide who applies it.
    fn admit(&mut self, size: TerminalSize, now: std::time::Instant) -> ResizeAdmission {
        if self.armed {
            self.pending = Some(size);
            return ResizeAdmission::Coalesced;
        }
        let waited = self.last_apply.map(|last| now.duration_since(last));
        match waited {
            Some(waited) if waited < RESIZE_APPLY_INTERVAL => {
                self.pending = Some(size);
                self.armed = true;
                ResizeAdmission::Arm(RESIZE_APPLY_INTERVAL.saturating_sub(waited))
            }
            _ => {
                self.last_apply = Some(now);
                self.pending = None;
                ResizeAdmission::ApplyNow
            }
        }
    }

    /// Disarm the trailing timer and take the size it owes an apply. `None` only
    /// when the pending report was already consumed, which leaves the pacer idle
    /// rather than holding a timer no report will ever mature.
    fn take_pending(&mut self, now: std::time::Instant) -> Option<TerminalSize> {
        self.armed = false;
        let size = self.pending.take()?;
        self.last_apply = Some(now);
        Some(size)
    }

    /// Drop the size an armed timer is still holding, without recording an
    /// apply. The last client detaching calls this: a report from a gesture
    /// that ended with the connection has no one to serve, and — the real
    /// hazard — it would otherwise mature *after* the next client's
    /// attach-time resize and reinstate the pre-detach grid.
    ///
    /// `armed` deliberately stays set: the in-flight task still owns the
    /// disarm, and leaving it set keeps a report admitted before it fires from
    /// arming a second, overlapping timer. That task simply finds nothing to
    /// apply.
    fn discard_pending(&mut self) {
        self.pending = None;
    }

    /// Record a grid apply that bypassed the pacer — the attach-time resize and
    /// the shared-window authoritative grid both drive `resize_term` directly.
    ///
    /// Dropping `pending` is what makes the newest applied size the one that
    /// wins: a timer armed before this apply can no longer reinstate the size
    /// it was holding. Stamping `last_apply` folds the direct apply into the
    /// pacing window too, so the first report after it is spaced like any other
    /// rather than costing an immediate extra reflow.
    fn note_external_apply(&mut self, now: std::time::Instant) {
        self.pending = None;
        self.last_apply = Some(now);
    }
}

/// Lock a session's [`ResizePacer`], recovering a poisoned mutex the way
/// [`lock_sinks`] does. The pacer is three plain fields with no invariant a
/// panicking holder can leave half-applied, and the critical sections never
/// await, so the lock is never held across a suspension point.
fn lock_resize_pacer(
    pacer: &std::sync::Mutex<ResizePacer>,
) -> std::sync::MutexGuard<'_, ResizePacer> {
    pacer.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A running session in the server-wide registry. Lives independently of
/// any client connection — the `client_writer` is set/cleared as clients
/// attach and detach.
pub struct LiveSession {
    /// The handles this entry shares with the session's PTY reader task.
    pub(crate) handles: SessionHandles,
    child_pid: u32,
    /// Per-boot identity token for `child_pid` (spec 017 US7-2). Checked
    /// before [`signal_if_handoff_session`] hangs the child up, and forwarded
    /// to the next server on handoff.
    child_identity: Option<crate::child_identity::ChildIdentity>,
    workspace_id: WorkspaceId,
    /// Title, labels, directory, AI and prompt state, launch identity and
    /// cell size: what the session keeps for reconnect, `SessionList` and the
    /// next handoff. Received whole from its [`ManagedSession`].
    meta: SessionMeta,
    /// Memoized `.git/HEAD` walk for the directory the session is in, shared
    /// by the metadata pipeline and `ListSessions`.
    git_branch_cache: GitBranchCache,
    /// A pending mobile write must not acknowledge a newer prompt, even an
    /// identical one.
    ai_state_revision: u64,
    /// The Beads issue the live agent is currently working on. This is
    /// ephemeral session state: hook ingress owns writes, and teardown clears
    /// it rather than persisting it through reconnect or handoff.
    focused_issue: Option<String>,
    /// Paces controller-driven grid applies for this session (spec 017 US7-3),
    /// so a drag's report stream costs at most four reflows per second.
    ///
    /// Behind its own mutex rather than reached through the registry's write
    /// lock: detach and the unpaced direct applies both have to reach it while
    /// holding only a shared reference to the session.
    resize_pacer: std::sync::Mutex<ResizePacer>,
    /// Keep the Pty alive so the child process isn't killed by SIGHUP on Drop.
    /// `None` for sessions restored from a hot-reload handoff. Taken by the
    /// close paths, which route the SIGHUP + `waitpid` off-worker through
    /// [`PtyGuard::teardown`], and by `defuse_for_handoff`, which leaks it via
    /// [`PtyGuard::defuse`] so a hot-reload never hangs up on a child.
    pty: Option<PtyGuard>,
    /// The window that requested this session at create time, or the same
    /// stable owner carried through handoff. Stashed on the session itself
    /// (rather than re-derived from the workspace manager) so the clean-close
    /// path can route the env-envelope delete after the session→window mapping
    /// has been torn down. Stable for the session's lifetime.
    ///
    /// `pub(crate)` so [`crate::hook_ingress`] can read it when routing an
    /// `EnvChanged` event into [`crate::env_store::EnvStoreState::schedule_persist`].
    pub(crate) env_window_id: WindowId,
    /// Launch-record id (== env-envelope id) naming this session's
    /// `<state_dir>/restore/env/<window_id>/<launch_id>.envz` file plus
    /// its keystore DEK. Carried by `CreateSession.env_envelope_id`: every
    /// create path mints one, so this is `Some` from creation for anything a
    /// client asked for, and handoff carries it into the successor. `None`
    /// remains possible for legacy handoffs and pre-minting clients; hook
    /// ingress fills the latter on the session's first persistable delta.
    ///
    /// `pub(crate)` so [`crate::hook_ingress`] can read and bootstrap it when
    /// routing an `EnvChanged` event into
    /// [`crate::env_store::EnvStoreState::schedule_persist`].
    pub(crate) env_envelope_id: Option<String>,
    /// Sender into the PTY reader task's OSC 52 control channel (spec 010
    /// C4). The client message dispatcher forwards
    /// `ClipboardPromptResponse` and `ClipboardBridgeReadReply` here so
    /// they reach `handle_clipboard_prompt_response` /
    /// `handle_clipboard_bridge_read_reply` on the owning reader task.
    pub(crate) clipboard_command_tx: tokio::sync::mpsc::UnboundedSender<ClipboardCommand>,
    /// This session's reservation against the global session cap (spec 017
    /// US7-1), carried over from its [`ManagedSession`]. Never read — the
    /// registry entry owning it *is* the accounting, and its `Drop` returns
    /// the slot the moment the entry leaves the map on any close path.
    _slot: SessionSlot,
}

/// The per-session handles the exit funnel needs, cloned off a [`LiveSession`]
/// before a close path drops it. Keeping them out of the registry means the
/// finalizer can run after the session value is gone.
struct SessionExitHandles {
    exit_gate: Arc<SessionExitGate>,
    client_writer: ClientWriter,
}

/// Per-session data carried through the attach pipeline in
/// [`crate::attach_flow`], cloned off a [`LiveSession`] under the registry
/// guard.
///
/// The pipeline does not fan out stored metadata (title, cwd, AI state, git
/// branch, workspace info): those travel on the `SessionList`/`SessionInfo`
/// response the client consumed before sending `AttachSessions`, so the attach
/// reply collapses to `SessionCreated` + `SessionReplay` per session.
pub struct AttachSessionData {
    pub session_id: SessionId,
    pub input_authority: crate::session_control::SharedAuthority,
    pub workspace_id: WorkspaceId,
    pub shell_name: String,
    pub ai_launch_origin: Option<bool>,
    pub client_writer: ClientWriter,
    pub term: Arc<Mutex<alacritty_terminal::Term<scribe_pty::event_listener::ScribeEventListener>>>,
    pub term_commit: SessionCommit,
    /// The session's canonical image seam and its capability latch, so a fresh
    /// sink can be paid its replay debt at attach instead of on the next
    /// committed PTY read.
    pub terminal_images: SessionImageState,
    pub image_sharing: SharedImageSharing,
    pub resize_fd: Arc<OwnedFd>,
    pub target_dims: Option<TerminalSize>,
    /// The session's exit funnel, so an attach that queued behind the replay
    /// concurrency cap can tell whether the session it targets died while it
    /// waited.
    pub exit_gate: Arc<SessionExitGate>,
}

/// Handles needed to mutate text geometry and canonical images together.
pub struct TerminalGridTarget {
    pub session_id: SessionId,
    pub term: Arc<Mutex<alacritty_terminal::Term<scribe_pty::event_listener::ScribeEventListener>>>,
    pub images: SessionImageState,
    pub client_writer: ClientWriter,
    pub sharing: SharedImageSharing,
}

impl LiveSession {
    /// Whether `writer`'s connection is attached to this session.
    fn is_attached(&self, writer: &SharedWriter) -> bool {
        lock_sinks(&self.handles.client_writer).is_attached(writer)
    }

    fn grid_target(&self, session_id: SessionId) -> TerminalGridTarget {
        TerminalGridTarget {
            session_id,
            term: Arc::clone(&self.handles.term),
            images: Arc::clone(&self.handles.terminal_images),
            client_writer: Arc::clone(&self.handles.client_writer),
            sharing: Arc::clone(&self.handles.image_sharing),
        }
    }

    pub fn prepare_attach_data(
        &mut self,
        session_id: SessionId,
        target_dims: Option<TerminalSize>,
    ) -> AttachSessionData {
        // Recorded as the latest report only. The grid observer's cell size,
        // which the reader answers a text-area size query from, is set by
        // `resize_term` in the step that also sets the PTY's winsize, and an
        // attach whose size has no grid applies neither.
        if let Some(size) = target_dims.filter(|size| size.has_pixels()) {
            self.meta.cell_width = size.cell_width;
            self.meta.cell_height = size.cell_height;
        }

        AttachSessionData {
            session_id,
            input_authority: Arc::clone(&self.handles.input_authority),
            workspace_id: self.workspace_id,
            shell_name: self.meta.shell_name.clone(),
            ai_launch_origin: self.meta.ai_launch_origin,
            client_writer: Arc::clone(&self.handles.client_writer),
            term: Arc::clone(&self.handles.term),
            term_commit: Arc::clone(&self.handles.term_commit),
            terminal_images: Arc::clone(&self.handles.terminal_images),
            image_sharing: Arc::clone(&self.handles.image_sharing),
            resize_fd: Arc::clone(&self.handles.resize_fd),
            target_dims,
            exit_gate: Arc::clone(&self.handles.exit_gate),
        }
    }

    /// Take the session's PTY guard so a close path can tear it down after it
    /// has released every lock. `None` for handoff-restored sessions, which
    /// [`signal_if_handoff_session`] hangs up on explicitly instead.
    fn take_pty(&mut self) -> Option<PtyGuard> {
        self.pty.take()
    }

    /// Clone the handles a close path needs to drive the exit funnel after the
    /// session value itself has been dropped.
    fn exit_handles(&self) -> SessionExitHandles {
        SessionExitHandles {
            exit_gate: Arc::clone(&self.handles.exit_gate),
            client_writer: Arc::clone(&self.handles.client_writer),
        }
    }
}

/// Closure shape produced by `alacritty_terminal` for OSC 52 read replies.
/// Defined in [`crate::clipboard_state`] so [`crate::clipboard_state::DeferredRequest`]
/// can hold a parked formatter while a burst-deferred read waits on a prompt.
use crate::clipboard_state::{ClipboardBurstState, ClipboardReplyFormatter};

/// Client→PTY-reader control message for OSC 52 prompt resolution and host
/// clipboard bridge replies. The client dispatch task pushes one of these
/// onto each session's clipboard channel; the reader task drains them on
/// every metadata pass.
///
/// An answer carries the connection it came from. A prompt and a bridge read
/// are each sent to one connection, the window's controller, and only that
/// connection may answer: a `PromptId` is a process-wide counter, so the id
/// alone proves nothing about who is replying.
pub enum ClipboardCommand {
    PromptResponse {
        request_id: scribe_common::protocol::PromptId,
        decision: scribe_common::protocol::ClipboardDecision,
        from: SharedWriter,
    },
    BridgeReadReply {
        request_id: scribe_common::protocol::PromptId,
        payload: Result<String, scribe_common::protocol::BridgeError>,
        from: SharedWriter,
    },
    /// Spec 010 T036: hot-reload the per-session policy snapshot when the
    /// `ConfigReloaded` handler swaps `terminal.clipboard.*` keys on disk.
    /// The PTY reader task replaces `ClipboardBurstState.policy` in place so
    /// the next OSC 52 op sees the new mode without waiting for a server
    /// restart (FR-010).
    RefreshPolicy { policy: scribe_common::config::ClipboardPolicyConfig },
}

/// State captured when the server emits a `ClipboardPromptRequest` and is
/// waiting on the user's resolution. On `Allow` the server replays this
/// against either the bridge (writes; reads stash a fresh read formatter
/// keyed by `request_id`) or, for headless edges, the deferred PTY-side
/// empty reply.
struct PendingClipboardPrompt {
    request_id: scribe_common::protocol::PromptId,
    op: scribe_common::protocol::ClipboardOp,
    selection: scribe_common::protocol::ClipboardSelection,
    /// `Some` for `op == Write`: the payload accepted at the size-cap check,
    /// ready to forward to the bridge on Allow.
    write_payload: Option<String>,
    /// `Some` for `op == Read`: the alacritty formatter parked for the
    /// deferred OSC 52 reply (empty on Deny, host clipboard on Allow).
    read_formatter: Option<ClipboardReplyFormatter>,
    /// The connection the prompt was sent to, and the only one whose answer
    /// is taken. `None` when the window had no controller to send it to.
    addressee: Option<SharedWriter>,
}

/// An OSC 52 read forwarded to a client's clipboard bridge and waiting for
/// its `ClipboardBridgeReadReply`.
struct PendingClipboardRead {
    /// Builds the OSC 52 reply once the host clipboard text arrives.
    formatter: ClipboardReplyFormatter,
    /// The connection the request was sent to, and the only one whose reply
    /// is taken: the text it carries is written to the program as the host's
    /// clipboard.
    addressee: Option<SharedWriter>,
}

/// Whether `from` is the connection an OSC 52 prompt or bridge read was sent
/// to, by the identity of its writer, as the attach check compares it.
fn is_clipboard_addressee(addressee: Option<&SharedWriter>, from: &SharedWriter) -> bool {
    addressee.is_some_and(|sent_to| Arc::ptr_eq(sent_to, from))
}

/// Process-wide monotonic `PromptId` allocator (spec 010 contract C3).
/// One counter for the whole server is sufficient because `PromptId` only
/// needs to be unique while a prompt is in flight; collisions across
/// long-running sessions are not observable.
fn allocate_prompt_id() -> scribe_common::protocol::PromptId {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    scribe_common::protocol::PromptId(COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// Map an alacritty `ClipboardType` to its protocol-level
/// `ClipboardSelection` enum (spec 010 E2).
fn clipboard_selection_from(
    kind: alacritty_terminal::term::ClipboardType,
) -> scribe_common::protocol::ClipboardSelection {
    match kind {
        alacritty_terminal::term::ClipboardType::Clipboard => {
            scribe_common::protocol::ClipboardSelection::Clipboard
        }
        alacritty_terminal::term::ClipboardType::Selection => {
            scribe_common::protocol::ClipboardSelection::Primary
        }
    }
}

/// Build the head-and-tail truncated preview required by FR-006 for OSC 52
/// write confirmation prompts. Mirrors the disallowed-scheme dialog's body
/// truncation rule so the user sees the start and end of the payload.
fn clipboard_write_preview(text: &str) -> String {
    const MAX: usize = 96;
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= MAX {
        return text.to_owned();
    }
    let budget = MAX.saturating_sub(3);
    let head = budget.div_ceil(2);
    let tail = budget - head;
    let mut out: String = chars.iter().take(head).collect();
    out.push_str("...");
    out.extend(chars.iter().skip(chars.len() - tail));
    out
}

/// Whether `writer`'s connection is attached to `session_id`: the session is
/// live and its sink set holds an admitted sink for that connection
/// ([`AttachedSinks::is_attached`]). The first check of every frame that
/// addresses a session.
async fn session_attached(
    live_sessions: &LiveSessionRegistry,
    session_id: SessionId,
    writer: &SharedWriter,
) -> bool {
    let sessions = live_sessions.read().await;
    sessions.get(&session_id).is_some_and(|session| session.is_attached(writer))
}

/// What an attach or a create was authorized against: the window its
/// connection claimed.
///
/// The authorization is asked again as each sink goes in
/// ([`AttachAuthority::begin_sink_attach`]) and as the batch is admitted
/// ([`admit_attached_sessions`]), because an attach waits in between: for the
/// session's replay order, for one of the replay build slots, and for the
/// build itself. The connection can lose the window while it does (a switch
/// back to single control, the owner of a share leaving, a takeover) and the
/// window can lose the session (a workspace or tab move). A sink installed on
/// the strength of the first answer alone would put the connection back on a
/// session it had just been removed from.
#[derive(Clone)]
pub struct AttachAuthority {
    window_shares: WindowShares,
    workspace_manager: Arc<RwLock<WorkspaceManager>>,
    window_id: WindowId,
}

impl AttachAuthority {
    fn of(context: &ClientDispatchContext<'_>) -> Self {
        Self {
            window_shares: Arc::clone(&context.server.window_shares),
            workspace_manager: Arc::clone(&context.server.workspace_manager),
            window_id: context.window_id,
        }
    }

    /// Whether `writer` may attach `session_id` as things stand under the
    /// caller's two guards: it still belongs to its window's share
    /// ([`share_connection_is_attached`]), and no other window owns the
    /// session. A session the manager never mapped stays attachable, as in
    /// [`filter_attachable_sessions`].
    fn permits(
        &self,
        shares: &HashMap<WindowId, WindowShare>,
        workspaces: &WorkspaceManager,
        session_id: SessionId,
        writer: &SharedWriter,
    ) -> bool {
        shares.get(&self.window_id).is_some_and(|share| share_connection_is_attached(share, writer))
            && workspaces.window_for_session(session_id).is_none_or(|owner| owner == self.window_id)
    }

    /// An authority that answers yes for `writer` and any session: a window
    /// of its own that `writer` alone controls, and a workspace manager that
    /// has mapped nothing. For tests that attach without a window fixture.
    #[cfg(test)]
    pub fn sole_controller(writer: &SharedWriter) -> Self {
        let window_id = WindowId::new();
        let share = WindowShare::new_single_controller(Participant::local(writer));
        Self {
            window_shares: Arc::new(RwLock::new(HashMap::from([(window_id, share)]))),
            workspace_manager: Arc::new(RwLock::new(WorkspaceManager::new(Vec::new()))),
            window_id,
        }
    }

    /// Install an attaching connection's sink on a session in the buffering
    /// state (see [`AttachedSinks::begin_attach`]), unless the connection has
    /// lost the right to attach it while the attach was queued. Returns
    /// whether the sink went in.
    ///
    /// The share registry and the workspace manager are read-locked, in that
    /// order, across the check and the install. Whatever ends the
    /// connection's right to the session does so under the write side of one
    /// of the two and removes the connection's sinks afterwards, so the
    /// install either comes first and is removed with the rest, or sees the
    /// change and does not happen.
    pub async fn begin_sink_attach(
        &self,
        session_id: SessionId,
        client_writer: &ClientWriter,
        writer: &SharedWriter,
        additive: bool,
    ) -> bool {
        let shares = self.window_shares.read().await;
        let workspaces = self.workspace_manager.read().await;
        if !self.permits(&shares, &workspaces, session_id, writer) {
            return false;
        }
        lock_sinks(client_writer).begin_attach(writer, writer.queue(), additive);
        true
    }
}

/// Mark `writer`'s connection attached to each of `session_ids`, the last step
/// of a completed attach or create ([`AttachedSinks::admit`]), if it still may
/// be ([`AttachAuthority::permits`]). Where it may not, its sink is removed
/// instead: it was installed while the connection still had the window, and
/// nothing else is left to take it out.
///
/// The three registries are read-locked in the server's order (live sessions,
/// window shares, workspace manager) across the whole pass. A session that
/// has left the registry, or whose sink another connection's attach replaced
/// while this one finished, is skipped.
async fn admit_attached_sessions(
    authority: &AttachAuthority,
    live_sessions: &LiveSessionRegistry,
    session_ids: impl IntoIterator<Item = SessionId>,
    writer: &SharedWriter,
) {
    let sessions = live_sessions.read().await;
    let shares = authority.window_shares.read().await;
    let workspaces = authority.workspace_manager.read().await;
    for session_id in session_ids {
        let Some(session) = sessions.get(&session_id) else { continue };
        if authority.permits(&shares, &workspaces, session_id, writer) {
            lock_sinks(&session.handles.client_writer).admit(writer);
        } else {
            warn!(
                %session_id,
                window_id = %authority.window_id,
                "attach finished after its connection lost the session; removing its sink"
            );
            detach_one_session(session, session_id, writer);
        }
    }
}

/// The local (Unix-socket) admission pools. Three independent semaphores so no
/// class of connection can starve another (spec 017 US5-5): `pending` bounds
/// accepted-but-unclassified connections, and a connection's first frame moves it
/// into exactly one of `client` (long-lived, holds a window) or `transient`
/// (one-shot, holds nothing) for the rest of its life.
struct LocalAdmission {
    pending: Arc<tokio::sync::Semaphore>,
    client: Arc<tokio::sync::Semaphore>,
    transient: Arc<tokio::sync::Semaphore>,
}

impl LocalAdmission {
    fn new() -> Self {
        Self {
            pending: Arc::new(tokio::sync::Semaphore::new(LOCAL_PENDING_CAP)),
            client: Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS)),
            transient: Arc::new(tokio::sync::Semaphore::new(MAX_TRANSIENT_CONNECTIONS)),
        }
    }
}

/// Which established pool a classified local connection belongs to.
#[derive(Clone, Copy)]
enum LocalSlotKind {
    /// Claims a window and lives until the client disconnects.
    Client,
    /// Answers at most one frame and closes, registering nothing.
    Transient,
}

/// One local connection's admission slot: the pre-first-frame `pending` permit
/// taken in the accept loop, exchanged exactly once for the established permit
/// its first frame calls for. Dropped when the connection handler returns, which
/// is what returns the slot to its pool.
struct LocalSlot {
    pools: Arc<LocalAdmission>,
    permit: tokio::sync::OwnedSemaphorePermit,
}

impl LocalSlot {
    /// Exchange the held pending permit for an established-pool permit. The new
    /// permit is taken BEFORE the old one is released (the assignment drops it),
    /// so the exchange can never transiently over-admit either pool. Returns
    /// `false` when the target pool is full and the caller must close.
    fn claim(&mut self, kind: LocalSlotKind) -> bool {
        let pool = match kind {
            LocalSlotKind::Client => &self.pools.client,
            LocalSlotKind::Transient => &self.pools.transient,
        };
        let Ok(permit) = Arc::clone(pool).try_acquire_owned() else {
            return false;
        };
        self.permit = permit;
        true
    }
}

/// Start the IPC accept loop on an already-bound listener.
pub async fn start_ipc_server(
    listener: UnixListener,
    server: IpcServerState,
) -> Result<(), ScribeError> {
    let admission = Arc::new(LocalAdmission::new());

    loop {
        match listener.accept().await {
            Ok((stream, _addr)) => {
                if !verify_peer_uid(&stream) {
                    continue;
                }

                // Admission is two-stage (spec 017 US5-5). The accept loop can
                // only charge the pending pool, because a connection's class is
                // not knowable until its first frame arrives;
                // `establish_client_window` exchanges this permit for a client or
                // transient one, and a dialer that never sends is dropped after
                // `LOCAL_PRE_HELLO_TIMEOUT`.
                let Ok(permit) = Arc::clone(&admission.pending).try_acquire_owned() else {
                    warn!("pending-connection limit ({LOCAL_PENDING_CAP}) reached, rejecting");
                    continue;
                };
                let slot = LocalSlot { pools: Arc::clone(&admission), permit };

                info!("client connected");
                let server = server.clone();
                tokio::spawn(async move {
                    // `Box::pin` the connection future so it lives on the heap
                    // rather than bloating this spawned task's stack frame.
                    Box::pin(handle_client(stream, server, slot)).await;
                });
            }
            Err(e) => {
                error!("accept error: {e}");
                pause_after_accept_error().await;
            }
        }
    }
}

/// How long an accept loop waits after a failed `accept` before retrying.
const ACCEPT_ERROR_BACKOFF: std::time::Duration = std::time::Duration::from_millis(20);

/// Pause an accept loop after a failed `accept`.
///
/// A listener can surface persistent accept errors (e.g. `EMFILE` when the fd
/// table is full): the pending connection stays in the backlog, so the next
/// `accept` fails again at once. Without a pause the loop spins a runtime
/// worker and writes one error line per iteration for as long as that lasts.
async fn pause_after_accept_error() {
    tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await;
}

// ── Remote-control transports (features 013 and 014) ────────────────────────

/// Maximum simultaneous connections on the TAILNET transport, separate from
/// the 32 local (`MAX_CONNECTIONS`). Excess connections are refused with a
/// typed `Busy` after the preamble is read (contracts/remote-protocol.md
/// Transport).
const REMOTE_CONNECTION_CAP: usize = 8;

/// Admission cap on pending (pre-authorization) tailnet connections, acquired
/// the instant a TCP stream is accepted — before the handler is spawned — so a flood
/// of half-open dialers cannot spawn unbounded handshake tasks or allocate
/// pre-auth (mirrors [`start_ipc_server`]'s pre-spawn `try_acquire_owned`). Kept
/// generously above [`REMOTE_CONNECTION_CAP`] so in-flight handshakes never
/// starve the authorized-connection slots; excess dialers are dropped
/// immediately.
const REMOTE_PENDING_HANDSHAKE_CAP: usize = 64;

/// Feature 014: maximum simultaneous LAN (mutual-TLS) connections — the LAN
/// transport's OWN cap, wholly independent of the tailnet
/// [`REMOTE_CONNECTION_CAP`] so LAN load can never consume tailnet admission
/// slots (analysis C4/S1). Mirrors the tailnet budget; excess LAN connections
/// are refused with `Busy` (feature 014 T011).
const LAN_CONNECTION_CAP: usize = 8;

/// Feature 014: admission cap on pending (pre-authorization) LAN connections —
/// the LAN counterpart to [`REMOTE_PENDING_HANDSHAKE_CAP`], acquired the instant
/// a LAN TCP stream is accepted so a flood of half-open TLS dialers cannot spawn
/// unbounded handshake work. Independent of the tailnet cap so neither transport
/// can starve the other.
const LAN_PENDING_HANDSHAKE_CAP: usize = 64;

/// Separate deadlines for TLS and the following `LanHello` preamble keep a
/// silent peer from holding a pending connection slot indefinitely.
const REMOTE_HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Idle-read timeout for an ESTABLISHED remote connection: if no frame arrives
/// within this window the connection is treated as dead and its scarce
/// authorized-connection slot ([`REMOTE_CONNECTION_CAP`]) is reclaimed, so a peer
/// that vanished without a FIN/RST (laptop sleep, Wi-Fi roam) cannot leak a slot
/// indefinitely. Deliberately generous — remote input is bursty and a peer that
/// is only watching output sends nothing — so an idle-but-live viewer is rarely
/// tripped; when it is, sessions keep running and the client auto-reconnects and
/// reconverges (FR-011). Applies to remote (TCP) connections ONLY; local
/// Unix-socket connections keep today's untimed reads. This is the application
/// backstop for a peer that is TCP-alive but app-silent; a peer whose TCP path
/// has vanished (no FIN/RST) is reclaimed faster by tuned keepalive (see
/// [`enable_tcp_keepalive`]).
const REMOTE_IDLE_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_mins(30);

/// Idle time before the OS starts sending TCP keepalive probes on an accepted
/// remote connection, and the interval between probes. With the OS-default probe
/// count this drops a vanished (FIN/RST-less) peer — and frees its authorized
/// slot — in a few minutes instead of waiting out [`REMOTE_IDLE_READ_TIMEOUT`],
/// with no false positives on a live-but-idle viewer (a live TCP stack ACKs the
/// probes even when the app sends nothing).
const REMOTE_KEEPALIVE_IDLE: std::time::Duration = std::time::Duration::from_mins(1);
const REMOTE_KEEPALIVE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);

/// Upper bound on the best-effort `ServerMessage::RemoteDisconnect` write when a
/// remote connection is severed on disable (T023). Each severed connection sends
/// concurrently on its own task, so this also bounds how long the whole sever
/// takes — comfortably inside the 2-second disable budget (FR-016).
const REMOTE_SEVER_NOTICE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

/// tracing target for the feature-013 remote audit log lines
/// (contracts/settings-and-config.md Audit log surface).
const REMOTE_AUDIT_TARGET: &str = "scribe_server::remote_audit";

/// Why the LAN transport is being taken dormant, for the `lan: dormant …` audit
/// line (contracts/settings-and-config.md Audit log surface). Only the two
/// user-meaningful transitions are audited; the fail-closed operational cases
/// (enabled + trusted but no bindable physical-LAN address, or an unavailable
/// keyring/identity) are logged at warn level by
/// [`apply_lan`](RemoteControl::apply_lan) and pass `None`, emitting no line.
#[derive(Clone, Copy)]
enum LanDormantReason {
    /// `remote.lan.enabled` is off.
    Disabled,
    /// LAN access is on but the current network is not trusted (FR-018).
    NetworkUntrusted,
}

/// How an accepted remote connection is named in the audit log: the transport
/// it arrived on, which is the line's prefix, and the short id of the approved
/// device behind it. Both transports log the same fields, because both admit a
/// device the same way.
struct RemoteAudit {
    transport: Transport,
    device_id_short: String,
}

/// The identity of an accepted remote connection, carried into the shared
/// dispatch so the accepted/disconnect audit lines can name the peer.
/// `node_name` is the label the device advertises, shown to the user and never
/// a trust key.
struct RemoteContext {
    node_name: String,
    audit: RemoteAudit,
    /// Feature 013 (T023): fires when remote access is disabled. The shared read
    /// paths `select!` on it so a disable drops this connection out of its loop
    /// and through the normal detach cleanup (owning sessions untouched) before
    /// the socket closes.
    sever: tokio::sync::oneshot::Receiver<()>,
}

/// The display identity of an accepted remote connection, retained after the
/// sever signal is split off [`RemoteContext`] so the accepted/disconnect audit
/// lines can still name the peer.
struct RemoteIdentity {
    node_name: String,
    audit: RemoteAudit,
}

/// Which remote transport a listener/connection belongs to (feature 014,
/// analysis C4/S1). The two are routes to one protocol: every remote device,
/// however it arrives, runs mutual TLS and the device-approval gate. What they
/// keep apart is where they listen and what is theirs to switch off. Each owns
/// an independent [`TransportControl`] — its own `enabled` flag, admission
/// caps, and sever registry — so disabling or going dormant on one severs only
/// that transport's connections and load on one can never starve the other.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Transport {
    /// The machine's Tailscale addresses, while `remote.enabled`.
    Tailnet,
    /// The physical local network, while `remote.lan.enabled` and the network
    /// is trusted.
    Lan,
}

impl Transport {
    /// The prefix of this transport's audit lines.
    fn audit(self) -> &'static str {
        match self {
            Self::Tailnet => "remote",
            Self::Lan => "lan",
        }
    }
}

/// One live accepted connection's sever handle, plus the approved device that
/// owns it, so a per-device revoke can target just its connections without
/// touching any other (feature 014, FR-010).
struct SeverHandle {
    /// Fires this connection out of its message loop and through the normal
    /// detach cleanup (owning sessions untouched, FR-016/FR-010).
    sever: tokio::sync::oneshot::Sender<()>,
    /// The pinned `device_id = SHA-256(SPKI)` this connection authenticated as.
    /// Drives the `device_id -> connection-id` index.
    device_id: DeviceId,
}

/// A single transport's registry of live accepted connections (feature 013 T023,
/// generalized per-transport in feature 014). Every connection registers its
/// sever channel under a process-unique id; firing a sever drops that connection
/// out of its loop through the normal detach path. A secondary
/// `device_id -> {connection ids}` index is maintained so a per-device revoke
/// can later sever only that device's connections (FR-010). Both maps are
/// mutated together under the enclosing `Mutex`, so
/// they cannot drift. A per-device revoke queries this index by `device_id` via
/// [`drain_device`](SeverRegistry::drain_device) (feature 014 T027).
#[derive(Default)]
struct SeverRegistry {
    /// connection id → its sever handle.
    by_conn: HashMap<u64, SeverHandle>,
    /// device id → the connection ids it currently owns.
    by_device: HashMap<DeviceId, HashSet<u64>>,
}

impl SeverRegistry {
    /// Register a connection's sever channel under `id`, indexed by the device
    /// it authenticated as.
    fn insert(&mut self, id: u64, sever: tokio::sync::oneshot::Sender<()>, device_id: DeviceId) {
        self.by_device.entry(device_id).or_default().insert(id);
        self.by_conn.insert(id, SeverHandle { sever, device_id });
    }

    /// Drop a connection's registration once its task ends, keeping the device
    /// index consistent. A no-op if a sever already drained it.
    fn remove(&mut self, id: u64) {
        let Some(handle) = self.by_conn.remove(&id) else {
            return;
        };
        let Some(ids) = self.by_device.get_mut(&handle.device_id) else {
            return;
        };
        ids.remove(&id);
        if ids.is_empty() {
            self.by_device.remove(&handle.device_id);
        }
    }

    /// Take every connection's sever channel, clearing both maps.
    fn drain_all(&mut self) -> Vec<tokio::sync::oneshot::Sender<()>> {
        self.by_device.clear();
        std::mem::take(&mut self.by_conn).into_values().map(|handle| handle.sever).collect()
    }

    /// Take the sever channels for every live connection owned by `device_id`,
    /// removing them from BOTH maps so the registry stays consistent. This is the
    /// per-device revoke consumer of the `device_id -> {connection ids}` index
    /// (feature 014 T027): a revoked device's own connections are severed while
    /// every other connection — and the owning sessions — are untouched (FR-010).
    /// Empty when the device owns no live connection (already gone, or it never
    /// held one).
    fn drain_device(&mut self, device_id: &DeviceId) -> Vec<tokio::sync::oneshot::Sender<()>> {
        let Some(ids) = self.by_device.remove(device_id) else {
            return Vec::new();
        };
        ids.into_iter()
            .filter_map(|id| self.by_conn.remove(&id))
            .map(|handle| handle.sever)
            .collect()
    }
}

/// The per-transport admission + sever state hosted inside [`RemoteControl`]
/// (feature 014, analysis C4/S1). Each transport (tailnet, LAN) owns an
/// independent instance so its listener can be enabled/disabled and its
/// connections severed without disturbing the other, and neither transport's
/// caps can starve the other's admission. The listener lifecycle (bind + accept
/// tasks) is owned by the [`remote_supervisor`] task; this struct only carries
/// the cross-task state the accept and dispatch paths read.
struct TransportControl {
    /// Live "this transport is accepting" flag. Read by the accept path to answer
    /// `Disabled` when a connection races a live disable; written by the
    /// supervisor. `true` only while at least one listener is bound.
    enabled: AtomicBool,
    /// This transport's connection cap, held for the life of each accepted
    /// connection (tailnet: [`REMOTE_CONNECTION_CAP`]; LAN: [`LAN_CONNECTION_CAP`]).
    conn_limit: Arc<tokio::sync::Semaphore>,
    /// This transport's pending (pre-authorization) handshake cap, acquired the
    /// instant a stream is accepted — before the handler is spawned — so a flood
    /// of half-open dialers cannot spawn unbounded handshake tasks (tailnet:
    /// [`REMOTE_PENDING_HANDSHAKE_CAP`]; LAN: [`LAN_PENDING_HANDSHAKE_CAP`]).
    handshake_limit: Arc<tokio::sync::Semaphore>,
    /// This transport's live-connection sever registry (with the LAN device
    /// index). Populated only past the handshake; the rebind path leaves it alone.
    connections: tokio::sync::Mutex<SeverRegistry>,
}

impl TransportControl {
    /// Create a stopped transport with its own connection and pending-handshake
    /// caps and an empty sever registry.
    fn new(conn_cap: usize, handshake_cap: usize) -> Self {
        Self {
            enabled: AtomicBool::new(false),
            conn_limit: Arc::new(tokio::sync::Semaphore::new(conn_cap)),
            handshake_limit: Arc::new(tokio::sync::Semaphore::new(handshake_cap)),
            connections: tokio::sync::Mutex::new(SeverRegistry::default()),
        }
    }
}

/// Shared control handle for the remote-control listeners. Lives in
/// [`IpcServerState`]. The listener lifecycle itself is owned by a single
/// [`remote_supervisor`] task (started once at server startup); this handle only
/// carries the cross-task state the accept and dispatch paths need:
/// [`request_reload`](Self::request_reload) pokes the supervisor, and each
/// transport's [`TransportControl`] answers the disable-race refusal and holds
/// its admission caps + sever registry. Keeping the apply loop off the dispatch
/// call graph is deliberate — it keeps a wedged tailscaled from stalling client
/// message loops and avoids an async auto-trait inference cycle (dispatch →
/// apply → accept → dispatch).
///
/// Feature 014 (analysis C4/S1) split the former single-transport state into
/// per-transport [`tailnet`](Self::tailnet) and [`lan`](Self::lan) instances so
/// disabling or going dormant on one transport severs only its own connections,
/// plus a `device_id -> connection-id` index (inside each transport's
/// [`SeverRegistry`]) so a per-device revoke and a per-transport disable target
/// only the right connections (FR-010/FR-012).
pub struct RemoteControl {
    /// Poked (synchronously, no await) whenever the config changes so the
    /// supervisor re-reads and re-applies the `[remote]` / `[remote.lan]` tables.
    reload: tokio::sync::Notify,
    /// Feature 015 (D6): the owning machine's live sharing settings, refreshed
    /// from `RemoteConfig` by the supervisor on every reload and read by the claim
    /// path so a new `WindowShare` is created in the current mode. Behind a std
    /// mutex; every critical section is a trivial copy off the `.await` path. Only
    /// the US1 fields are tracked here; request-and-grant acquisition arrives with
    /// US2.
    sharing: std::sync::Mutex<SharingSnapshot>,
    /// Every connected session-profile device (a phone or tablet) by connection
    /// id: its name and the session it has open. Desktop windows are told this
    /// list so the owning machine always shows who is connected.
    devices: std::sync::Mutex<HashMap<u64, ConnectedDevice>>,
    /// Monotonic allocator for sever-registry connection ids, shared across
    /// transports so every live connection has a process-unique id.
    next_conn_id: AtomicU64,
    /// The tailnet transport (caps [`REMOTE_CONNECTION_CAP`] /
    /// [`REMOTE_PENDING_HANDSHAKE_CAP`]).
    tailnet: TransportControl,
    /// The LAN transport (its OWN caps [`LAN_CONNECTION_CAP`] /
    /// [`LAN_PENDING_HANDSHAKE_CAP`], sever registry, and device index),
    /// independent of tailnet.
    lan: TransportControl,
    /// Feature 014 LAN concurrent-pending-approval registry (a separate cap +
    /// per-hold timeout, analysis S1): correlates a pushed `LanApprovalRequest`
    /// with the owning client's `LanApprovalDecision` and bounds how many/long
    /// unapproved dialers may hold. Shared between the LAN accept path (which
    /// begins + awaits holds) and the local-socket decision handler (which
    /// resolves them, [`dispatch_message`]).
    pending_approvals: Arc<PendingApprovals>,
    /// Feature 014 trusted-device pin store: the strict `device_id` pin check the
    /// TLS pinning verifier consults and the accept path writes on approval, plus
    /// the revoke/list surface (T027/T013). Shared behind a `std::sync::Mutex`;
    /// every critical section is short and off the `.await` path.
    trusted_devices: SharedTrustedDevices,
    /// Feature 014 T021 trusted-networks activation store: the add/remove/list
    /// surface behind the local-only `AddCurrentNetworkTrusted` /
    /// `RemoveTrustedNetwork` / `ListTrustedNetworks` handlers, AND the very same
    /// store the supervisor's [`apply_lan`](Self::apply_lan) activation gate
    /// reads — held here so a live add/remove and the
    /// gate observe ONE store, and removing the current network can poke a reload
    /// that takes the LAN transport dormant (FR-018). Shared behind a
    /// `std::sync::Mutex`; the `netdev` read + store I/O runs on the blocking pool.
    trusted_networks: SharedTrustedNetworks,
    /// Feature 014 T013: the live LAN peer view published by the supervisor's
    /// `mDNS` browse while the LAN transport is active, read by the local-only
    /// `ListLanPeers` dispatch handler. `None` while the LAN transport is dormant
    /// or off, so the handler returns an empty list (fail-closed, mirroring the
    /// tailnet `ListRemotePeers`). Published by [`apply_lan`](Self::apply_lan) on
    /// activation and cleared by [`deactivate_lan`](Self::deactivate_lan); read
    /// behind a short `std::sync::Mutex` critical section off the `.await` path.
    lan_peer_handle: std::sync::Mutex<Option<LanPeerHandle>>,
}

/// One session-profile connection: the device's name and the session it has
/// open, if any.
#[derive(Clone)]
struct ConnectedDevice {
    name: String,
    session: Option<SessionId>,
}

/// The currently-bound remote listener, owned by the [`remote_supervisor`] task.
struct RemoteListenerState {
    transport: Transport,
    running: Option<RunningRemoteListener>,
    /// Why the last pass left this transport wanted and down. The supervisor
    /// looks again on a timer, so the reason is logged as a warning once and
    /// at debug level for as long as it stays the same.
    waiting_on: Option<RetryCause>,
}

impl RemoteListenerState {
    const fn new(transport: Transport) -> Self {
        Self { transport, running: None, waiting_on: None }
    }

    /// Whether the listener already serves `port` on exactly `addrs`. Judged
    /// by the addresses it was asked to bind, not by the ones that bound: a
    /// listener missing one address must not be torn down and rebound on
    /// every look at the network.
    fn serves(&self, port: u16, addrs: &[IpAddr]) -> bool {
        self.running
            .as_ref()
            .is_some_and(|running| running.port == port && addr_set_matches(&running.wanted, addrs))
    }

    /// Stop counting addresses that failed to bind as asked for, so the next
    /// pass binds the whole set again. Done on a reload, which has always
    /// retried a listener that came up short.
    fn forget_failed_binds(&mut self) {
        if let Some(running) = &mut self.running {
            running.wanted.clone_from(&running.addrs);
        }
    }

    /// This pass left the transport wanted and down because of `cause`.
    fn retry(&mut self, cause: RetryCause, detail: &dyn std::fmt::Display) -> Reconcile {
        let transport = self.transport;
        if self.waiting_on.replace(cause) == Some(cause) {
            debug!(?transport, ?cause, "remote access still down: {detail}");
        } else if cause.waits_for_reload() {
            warn!(
                ?transport,
                ?cause,
                "remote access enabled but not started: {detail}; trying again at the next \
                 config change"
            );
        } else {
            warn!(?transport, ?cause, "remote access enabled but not started: {detail}; retrying");
        }
        Reconcile::Retry(cause)
    }

    /// This pass left the transport where the config wants it.
    fn settled(&mut self, outcome: Reconcile) -> Reconcile {
        if self.waiting_on.take().is_some() && outcome == Reconcile::Converged {
            info!(transport = ?self.transport, "remote access started after retrying");
        }
        outcome
    }
}

/// Feature 015 (D6): the owning machine's sharing settings the claim path reads to
/// build a new `WindowShare` in the current mode. Snapshotted from `RemoteConfig`
/// by the supervisor; defaults keep legacy `SingleController` behavior.
#[derive(Clone, Copy)]
struct SharingSnapshot {
    mode: scribe_config::SharingMode,
    control_acquisition: scribe_config::ControlAcquisition,
    participant_limit: Option<u32>,
}

impl Default for SharingSnapshot {
    fn default() -> Self {
        Self {
            mode: scribe_config::SharingMode::SingleController,
            control_acquisition: scribe_config::ControlAcquisition::FreeClaim,
            participant_limit: None,
        }
    }
}

/// One bound listener generation: the port, the addresses it was asked to
/// bind, the ones actually bound, and one accept task per bound address
/// (aborting them closes the sockets).
struct RunningRemoteListener {
    port: u16,
    wanted: Vec<IpAddr>,
    addrs: Vec<IpAddr>,
    accept_tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl RemoteControl {
    /// Create a fresh, stopped control handle. Pair it with a [`remote_supervisor`]
    /// task to actually drive the listeners. Both transports start disabled with
    /// their own admission caps and empty sever registries.
    pub fn new() -> Arc<Self> {
        Self::with_stores(TrustedDevicesStore::load(), TrustedNetworksStore::load())
    }

    /// A control handle over the given trust stores. [`new`](Self::new) loads
    /// them from the state directory; tests pass stores with no file behind
    /// them.
    fn with_stores(devices: TrustedDevicesStore, networks: TrustedNetworksStore) -> Arc<Self> {
        Arc::new(Self {
            reload: tokio::sync::Notify::new(),
            sharing: std::sync::Mutex::new(SharingSnapshot::default()),
            devices: std::sync::Mutex::new(HashMap::new()),
            next_conn_id: AtomicU64::new(0),
            tailnet: TransportControl::new(REMOTE_CONNECTION_CAP, REMOTE_PENDING_HANDSHAKE_CAP),
            lan: TransportControl::new(LAN_CONNECTION_CAP, LAN_PENDING_HANDSHAKE_CAP),
            pending_approvals: PendingApprovals::new(),
            trusted_devices: Arc::new(std::sync::Mutex::new(devices)),
            trusted_networks: Arc::new(std::sync::Mutex::new(networks)),
            lan_peer_handle: std::sync::Mutex::new(None),
        })
    }

    /// A control handle whose trust stores live in memory. Every test uses
    /// this: [`new`](Self::new) would read the trust files of whoever runs the
    /// tests, and an approval in a test would write to them.
    #[cfg(test)]
    fn in_memory() -> Arc<Self> {
        Self::with_stores(TrustedDevicesStore::open(None), TrustedNetworksStore::open(None))
    }

    /// The per-transport control state for `transport`.
    fn transport_control(&self, transport: Transport) -> &TransportControl {
        match transport {
            Transport::Tailnet => &self.tailnet,
            Transport::Lan => &self.lan,
        }
    }

    /// Ask the supervisor to re-read the config and re-apply the listener state.
    /// Synchronous (no await) so callers on the per-connection dispatch path stay
    /// entirely off the apply call graph. Coalesced: bursts collapse to a single
    /// re-apply against the latest on-disk config.
    fn request_reload(&self) {
        self.reload.notify_one();
    }

    /// Refresh the sharing snapshot from a reloaded `RemoteConfig` (feature 015 D6).
    /// Called by the supervisor on startup and every reload so the claim path sees
    /// the current mode without a restart (FR-017).
    /// Refresh the sharing snapshot from a reloaded `RemoteConfig`, returning the
    /// PREVIOUS snapshot so the supervisor can detect a mode change and reconcile
    /// active shares (feature 015 T032).
    fn update_sharing(&self, cfg: &scribe_config::RemoteConfig) -> SharingSnapshot {
        let snapshot = SharingSnapshot {
            mode: cfg.sharing_mode,
            control_acquisition: cfg.control_acquisition,
            participant_limit: cfg.participant_limit,
        };
        std::mem::replace(
            &mut self.sharing.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
            snapshot,
        )
    }

    /// The current sharing snapshot the claim path builds a new share from.
    fn sharing_snapshot(&self) -> SharingSnapshot {
        *self.sharing.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether remote devices type alongside this machine instead of taking
    /// control from it.
    fn shares_input(&self) -> bool {
        matches!(self.sharing_snapshot().mode, scribe_config::SharingMode::FreeForAll)
    }

    /// Record a session-profile device, or the session it now has open.
    /// Returns whether that changed what is known about it.
    fn track_device(&self, connection: u64, name: &str, session: Option<SessionId>) -> bool {
        let device = ConnectedDevice { name: name.to_owned(), session };
        let mut devices = self.devices.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        devices.insert(connection, device).is_none_or(|known| known.session != session)
    }

    fn forget_device(&self, connection: u64) {
        self.devices.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&connection);
    }

    /// Connected session-profile devices, oldest connection first.
    fn devices(&self) -> Vec<(u64, ConnectedDevice)> {
        let devices = self.devices.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut list: Vec<_> = devices.iter().map(|(id, device)| (*id, device.clone())).collect();
        list.sort_by_key(|(id, _)| *id);
        list
    }

    /// Register an accepted connection's sever channel on `transport`, returning
    /// its id — or `None` if that transport was disabled in the race between
    /// authorization and here, telling the caller to close instead of serve. The
    /// disable path fires every registered sever (see
    /// [`sever_all_connections`](Self::sever_all_connections)) so each live
    /// connection drops out of its message loop and runs the normal detach
    /// cleanup. Registered before serving begins so even a pre-Hello connection is
    /// signalable. The connection's pinned `device_id` is indexed so a per-device
    /// revoke can later sever just it (FR-010).
    async fn register_connection(
        &self,
        transport: Transport,
        sever: tokio::sync::oneshot::Sender<()>,
        device_id: DeviceId,
    ) -> Option<u64> {
        // Check the transport's `enabled` flag under the same lock its
        // `sever_all_connections` drains under. `disable` clears `enabled` (via
        // `stop`) before it drains, so a connection that raced a live disable
        // between authorization and here is either drained by that disable
        // (registered first) or refused registration (registered after) — it can
        // never linger past a disable.
        let control = self.transport_control(transport);
        let mut conns = control.connections.lock().await;
        if !control.enabled.load(Ordering::SeqCst) {
            return None;
        }
        let id = self.next_conn_id.fetch_add(1, Ordering::Relaxed);
        conns.insert(id, sever, device_id);
        Some(id)
    }

    /// Drop a connection's sever channel on `transport` once its task has ended. A
    /// no-op when the disable path already drained it.
    async fn deregister_connection(&self, transport: Transport, id: u64) {
        self.transport_control(transport).connections.lock().await.remove(id);
    }

    /// Bring the TAILNET listener into line with `cfg`: start it when enabled
    /// (bound strictly to this machine's tailnet addresses, never `0.0.0.0`),
    /// stop it when disabled, or rebind it when the port or address set changed.
    /// Idempotent when already matching. Fails closed — the listener stays down —
    /// on any tailnet `LocalAPI` error and when the device identity cannot be
    /// read, since nothing is served without mutual TLS. Never restarts the
    /// server (research D8). `state` is the supervisor task's own tailnet
    /// listener state (no shared lock). Operates solely on the tailnet transport;
    /// the LAN transport is reconciled independently by
    /// [`apply_lan`](Self::apply_lan). The returned [`Reconcile`] tells the
    /// supervisor whether to look again.
    async fn apply_tailnet(
        self: &Arc<Self>,
        state: &mut RemoteListenerState,
        cfg: &scribe_config::RemoteConfig,
        runtime: &mut RemoteRuntime,
        sup: RemoteSupervise<'_>,
    ) -> Reconcile {
        if !cfg.enabled {
            self.disable(Transport::Tailnet, state).await;
            return state.settled(Reconcile::Off);
        }
        // Enabled: enumerate this machine's tailnet bind addresses.
        let lookup = crate::tailnet::bind_addresses().await.map_err(|error| error.to_string());
        self.bind_tailnet(state, TailnetTarget { port: cfg.port, lookup }, runtime, sup).await
    }

    /// The enabled half of [`apply_tailnet`](Self::apply_tailnet), given what
    /// the Tailscale daemon answered. Any lookup failure fails closed — there
    /// is no wildcard fallback (FR-002).
    async fn bind_tailnet(
        self: &Arc<Self>,
        state: &mut RemoteListenerState,
        target: TailnetTarget,
        runtime: &mut RemoteRuntime,
        sup: RemoteSupervise<'_>,
    ) -> Reconcile {
        let TailnetTarget { port, lookup } = target;
        let addrs = match lookup {
            Ok(addrs) if addrs.is_empty() => {
                self.stop(Transport::Tailnet, state).await;
                return state
                    .retry(RetryCause::NoTailnetAddress, &"no tailnet addresses are available");
            }
            Ok(addrs) => addrs,
            Err(error) => {
                self.stop(Transport::Tailnet, state).await;
                let detail = format!("tailnet address lookup failed ({error})");
                return state.retry(RetryCause::TailnetLookup, &detail);
            }
        };

        let Some(identity) = runtime.identity().await else {
            self.stop(Transport::Tailnet, state).await;
            return state.retry(RetryCause::Identity, &IDENTITY_UNAVAILABLE);
        };

        // No-op when already bound to the same port + address set.
        if state.serves(port, &addrs) {
            return state.settled(Reconcile::Converged);
        }

        // First start, or a port/address change: tear the old listener down and
        // rebind fresh.
        self.stop(Transport::Tailnet, state).await;
        let accept = self.accept_context(Transport::Tailnet, &identity, sup);
        match self.start(state, RemoteBind { port, addrs }, accept).await {
            Ok(_bound) => state.settled(Reconcile::Converged),
            Err(detail) => state.retry(RetryCause::Bind, &detail),
        }
    }

    /// Reconcile the LAN transport with the `[remote.lan]` config (feature 014
    /// T010). The LAN transport is present ONLY while `remote.lan.enabled` AND the
    /// machine is on a trusted network ([`network::lan_activation_snapshot`],
    /// FR-018); when active it binds one listener per physical-LAN address on
    /// `remote.lan.port` and advertises over mDNS, and when dormant (disabled,
    /// untrusted network, or an unidentifiable/keyring-less state) it tears the
    /// listener down and sends the mDNS goodbye. Started/stopped/rebound live off
    /// this path — driven by BOTH the `ConfigReloaded` reload and the supervisor's
    /// own look at the network every [`network::DEFAULT_NETWORK_POLL_INTERVAL`]
    /// while LAN access is on — never a server restart. Operates solely on the
    /// LAN transport; the tailnet transport is reconciled independently by
    /// [`apply_tailnet`](Self::apply_tailnet).
    async fn apply_lan(
        self: &Arc<Self>,
        state: &mut RemoteListenerState,
        cfg: &scribe_config::LanRemoteConfig,
        runtime: &mut RemoteRuntime,
        sup: RemoteSupervise<'_>,
    ) -> Reconcile {
        // Off (the default): tear any LAN listener + advertising down.
        if !cfg.enabled {
            self.deactivate_lan(state, runtime, Some(LanDormantReason::Disabled)).await;
            return state.settled(Reconcile::Off);
        }

        // Enabled: activate only on a trusted network, bound to that network's
        // physical-LAN address. Trust and the bind addresses come from ONE netdev
        // read so a roam can never leave them disagreeing; the blocking read runs
        // off the async runtime. Fails closed (dormant) when the network is
        // unidentifiable.
        let networks_for_snapshot = Arc::clone(sup.networks);
        let (trusted, addrs) = tokio::task::spawn_blocking(move || {
            networks_for_snapshot
                .lock()
                .ok()
                .map(|store| network::lan_activation_snapshot(&store))
                .unwrap_or_default()
        })
        .await
        .unwrap_or_default();
        self.bind_lan(state, LanTarget { port: cfg.port, trusted, addrs }, runtime, sup).await
    }

    /// The enabled half of [`apply_lan`](Self::apply_lan), given what the one
    /// look at the network found.
    async fn bind_lan(
        self: &Arc<Self>,
        state: &mut RemoteListenerState,
        target: LanTarget,
        runtime: &mut RemoteRuntime,
        sup: RemoteSupervise<'_>,
    ) -> Reconcile {
        let LanTarget { port, trusted, addrs } = target;
        if !trusted {
            if state.running.is_some() {
                debug!("LAN access enabled but the current network is not trusted; going dormant");
            }
            self.deactivate_lan(state, runtime, Some(LanDormantReason::NetworkUntrusted)).await;
            return state.settled(Reconcile::Dormant);
        }
        if addrs.is_empty() {
            self.deactivate_lan(state, runtime, None).await;
            let detail = "the trusted network has no physical-LAN address";
            return state.retry(RetryCause::NoLanAddress, &detail);
        }

        // Materialize the device identity lazily on first activation; fail closed
        // (dormant) if the keyring is unavailable — the private key is never written
        // in the clear and a keyring-less host cannot be an owning-side host in v1
        // (analysis I2).
        let Some(identity) = runtime.identity().await else {
            self.deactivate_lan(state, runtime, None).await;
            return state.retry(RetryCause::Identity, &IDENTITY_UNAVAILABLE);
        };

        // No-op when already bound to the same port + physical-LAN address set —
        // advertising is already up (mirrors `apply_tailnet`).
        if state.serves(port, &addrs) {
            return state.settled(Reconcile::Converged);
        }

        // First activation, or a port/address change (a roam or DHCP renew):
        // rebind fresh and re-advertise. Live LAN connections are kept across a
        // rebind — only a full disable severs them — matching the tailnet path.
        let accept = self.accept_context(Transport::Lan, &identity, sup);
        self.stop(Transport::Lan, state).await;
        let bound = match self.start(state, RemoteBind { port, addrs }, accept).await {
            Ok(bound) => bound,
            Err(detail) => {
                // Nothing is listening, so nothing may be advertised: the advert
                // and the peer view of the listener just stopped go with it.
                runtime.stop_advertising();
                self.publish_lan_peers(None);
                return state.retry(RetryCause::Bind, &detail);
            }
        };
        // Advertise the bound physical-LAN address(es) so peers discover this host
        // only while the transport is genuinely active (FR-018), then publish the
        // now-browsing peer view so the local-only `ListLanPeers` handler reads
        // live discovery; a missing handle (mDNS unavailable) leaves it cleared,
        // and the handler then reports no peers.
        runtime.advertise(&bound, port);
        self.publish_lan_peers(runtime.peer_handle());
        state.settled(Reconcile::Converged)
    }

    /// Assemble `transport`'s per-connection accept context from this machine's
    /// materialized device identity plus the shared trust/network state: the
    /// mutual-TLS layer (presenting this device's cert, pinning peers against the
    /// LIVE trusted-device store), the server state threaded into each accepted
    /// connection's dispatch, and the trusted-networks store (for the approval
    /// prompt's network label). Cheap to clone per accepted connection.
    fn accept_context(
        self: &Arc<Self>,
        transport: Transport,
        identity: &DeviceIdentity,
        sup: RemoteSupervise<'_>,
    ) -> RemoteAccept {
        let pins: Arc<dyn DevicePins> =
            Arc::new(TrustedDevicePins(Arc::clone(&self.trusted_devices)));
        RemoteAccept {
            transport,
            server: sup.server.clone(),
            control: Arc::clone(self),
            lan_tls: Arc::new(LanTls::new(identity.cert_chain(), identity.signing_key(), pins)),
            networks: Arc::clone(sup.networks),
        }
    }

    /// Take the LAN transport dormant: tear its listener down and sever its live
    /// connections (via the generalized per-transport [`disable`](Self::disable) —
    /// only LAN connections, never the tailnet transport's), then stop advertising
    /// and send the mDNS goodbye. Idempotent — safe on every reload while the
    /// transport stays off. Emits the bulk `lan: dormant …` audit line
    /// (contracts/settings-and-config.md) once, only on a genuine active→dormant
    /// transition (a live listener was actually torn down) and only for the two
    /// user-meaningful `reason`s; an idempotent no-op reload, or a fail-closed
    /// operational case that passes `None`, stays silent.
    async fn deactivate_lan(
        &self,
        state: &mut RemoteListenerState,
        runtime: &mut RemoteRuntime,
        reason: Option<LanDormantReason>,
    ) {
        let was_active = state.running.is_some();
        self.disable(Transport::Lan, state).await;
        runtime.stop_advertising();
        // Clear the published peer view so a dormant/disabled LAN reports no peers.
        self.publish_lan_peers(None);
        // Bulk transition line (the LAN counterpart to the tailnet `remote: severed
        // …` line `disable` emits): fire only when a live listener was actually torn
        // down, so a repeated dormant reload never spams it.
        if let Some(reason) = reason
            && was_active
        {
            info!(
                target: REMOTE_AUDIT_TARGET,
                "lan: dormant reason={}",
                audit_dormant_reason(reason)
            );
        }
    }

    /// Publish (or, with `None`, clear) the LAN peer view the local-only
    /// `ListLanPeers` handler reads. [`apply_lan`](Self::apply_lan) publishes the
    /// active discovery's [`LanPeerHandle`] once browsing is up, and
    /// [`deactivate_lan`](Self::deactivate_lan) clears it on dormancy so a dormant
    /// LAN reports no peers. Runs only in the single supervisor task; the sync lock
    /// is taken and released without an `.await` held.
    fn publish_lan_peers(&self, handle: Option<LanPeerHandle>) {
        if let Ok(mut slot) = self.lan_peer_handle.lock() {
            *slot = handle;
        }
    }

    /// A snapshot of the LAN peers currently discovered on the trusted network,
    /// for the local-only `ListLanPeers` handler. Empty while the LAN transport is
    /// dormant or off (nothing is being browsed), or on a poisoned lock — the same
    /// fail-closed empty-on-unavailable behavior as the tailnet `ListRemotePeers`.
    /// The critical section is a short clone off the `.await` path.
    fn lan_peers(&self) -> Vec<LanPeerInfo> {
        match self.lan_peer_handle.lock() {
            Ok(slot) => slot.as_ref().map_or_else(Vec::new, LanPeerHandle::peers),
            Err(_poisoned) => Vec::new(),
        }
    }

    /// Feature 014 T027: this machine's approved LAN devices for the local-only
    /// `ListTrustedDevices` handler, read from the shared trusted-device pin store
    /// (the same store the accept path's approval gate writes and
    /// [`revoke_trusted_device`](Self::revoke_trusted_device) removes from). A
    /// short in-memory clone off the `.await` path — the store's `list` touches no
    /// disk. A poisoned lock recovers the guard (the record set is still
    /// consistent — every mutation rebuilds the whole document), matching how the
    /// accept path locks this same store.
    fn list_trusted_devices(&self) -> Vec<TrustedDeviceInfo> {
        self.trusted_devices.lock().unwrap_or_else(std::sync::PoisonError::into_inner).list()
    }

    /// Feature 014 T021: this machine's trusted networks plus whether its CURRENT
    /// network is one of them, for the local-only `ListTrustedNetworks` handler
    /// (`current_trusted` drives the Settings active/dormant status line, UX-004).
    /// The pure list read and the current-network trust check (a blocking `netdev`
    /// read) run together on the blocking pool under one short store lock — the
    /// same lock-across-`netdev`-in-`spawn_blocking` shape
    /// [`apply_lan`](Self::apply_lan) uses for its activation snapshot. Fails closed
    /// (empty list, untrusted) on a poisoned lock or a join failure.
    async fn trusted_networks_snapshot(&self) -> (Vec<TrustedNetworkInfo>, bool) {
        let networks = Arc::clone(&self.trusted_networks);
        tokio::task::spawn_blocking(move || match networks.lock() {
            Ok(store) => (store.list(), store.is_current_network_trusted()),
            Err(_poisoned) => (Vec::new(), false),
        })
        .await
        .unwrap_or_default()
    }

    /// Feature 014 T021: trust the network this machine is currently on, then poke
    /// the supervisor so [`apply_lan`](Self::apply_lan) re-evaluates trust and the
    /// (enabled) LAN transport can go ACTIVE now that a matching trusted network
    /// exists — no config change or server restart. Fingerprinting the current
    /// network is a blocking `netdev` read and the store rewrite fsyncs to disk, so
    /// the work runs on the blocking pool. Fire-and-forget on the wire (no reply
    /// frame): an unidentifiable network, a poisoned lock, or a persist failure is
    /// logged and no reload is poked — the Settings UI's disabled "Add current
    /// network" control already pre-empts the unidentifiable case.
    async fn add_current_trusted_network(&self) {
        let networks = Arc::clone(&self.trusted_networks);
        let added = tokio::task::spawn_blocking(move || {
            let mut store = match networks.lock() {
                Ok(store) => store,
                Err(_poisoned) => {
                    warn!("trusted-networks store lock poisoned; not adding the network");
                    return false;
                }
            };
            match store.add_current(None) {
                Ok(_info) => true,
                Err(error) => {
                    warn!(%error, "failed to trust the current network");
                    false
                }
            }
        })
        .await
        .unwrap_or(false);
        if added {
            self.request_reload();
        }
    }

    /// Feature 014 T021: remove a trusted network by its record id, then poke the
    /// supervisor. Removing the CURRENT network must take the LAN surface dormant
    /// promptly (FR-018): the reload makes [`apply_lan`](Self::apply_lan) re-evaluate
    /// trust and, when the machine no longer matches any trusted network, tear the
    /// LAN listener down, send the `mDNS` goodbye, and sever ONLY the LAN transport's
    /// connections (never the tailnet's). Removing a non-current network changes
    /// nothing live and the reload is idempotent. The store rewrite fsyncs to disk,
    /// so it runs on the blocking pool. Fire-and-forget on the wire; a poisoned lock
    /// or persist failure is logged and no reload is poked.
    async fn remove_trusted_network(&self, id: String) {
        let networks = Arc::clone(&self.trusted_networks);
        let removed = tokio::task::spawn_blocking(move || {
            let mut store = match networks.lock() {
                Ok(store) => store,
                Err(_poisoned) => {
                    warn!("trusted-networks store lock poisoned; not removing the network");
                    return false;
                }
            };
            match store.remove(&id) {
                Ok(removed) => removed,
                Err(error) => {
                    warn!(%error, "failed to remove the trusted network");
                    false
                }
            }
        })
        .await
        .unwrap_or(false);
        if removed {
            self.request_reload();
        }
    }

    /// Feature 014 T027: revoke a trusted LAN device by its hex `device_id`, then
    /// sever ONLY that device's live LAN connection(s) so it loses control at once
    /// and must re-approve on its next attempt (FR-010, SC-006). Two ordered
    /// steps, both fail-closed:
    ///
    /// 1. Remove the pin from the trusted-device store (a disk fsync, so it runs on
    ///    the blocking pool). Done FIRST so any reconnect that races the sever is
    ///    already treated as an unknown device (re-approval required), never
    ///    silently re-admitted. A connection whose TLS handshake finished while
    ///    the pin still stood is caught at admission instead:
    ///    [`register_admitted`] registers it and then asks the pin set again.
    /// 2. Fire each matched connection's sever oneshot via the T009
    ///    `device_id -> connection-id` index, dropping it out of its message loop
    ///    through the normal detach path — the owning sessions and every OTHER
    ///    device's connections untouched.
    ///
    /// A malformed hex id, an unknown/already-revoked device, or a poisoned store
    /// is a logged no-op for the pin removal; the sever still runs (idempotent, and
    /// correct even in the rare approved-but-unpersisted race). Fire-and-forget on
    /// the wire — no reply frame (the Settings UI re-queries the list afterward).
    async fn revoke_trusted_device(&self, device_id_hex: String) {
        let Some(device_id) = decode_device_id_hex(&device_id_hex) else {
            warn!("ignoring RevokeTrustedDevice with a malformed device id");
            return;
        };

        // Step 1: remove the pin (blocking fsync off the async runtime), capturing
        // the device label first for the audit line. `Some(label)` iff a record was
        // actually removed; `None` on an unknown device or a store failure.
        let devices = Arc::clone(&self.trusted_devices);
        let revoked_label = tokio::task::spawn_blocking(move || {
            let mut store = devices.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let label = store.label_for(&device_id).unwrap_or_default();
            match store.revoke(&device_id) {
                Ok(true) => Some(label),
                Ok(false) => None,
                Err(error) => {
                    warn!(%error, "failed to revoke the trusted device");
                    None
                }
            }
        })
        .await
        .unwrap_or(None);

        // Step 2: sever the device's live LAN connection(s) via the T009 device
        // index so a revoked device drops immediately (SC-006).
        let severed = self.sever_device_connections(&device_id).await;

        if let Some(label) = revoked_label {
            info!(
                target: REMOTE_AUDIT_TARGET,
                "lan: revoked device={label} id={}",
                short_device_id(&device_id)
            );
        }
        if severed > 0 {
            debug!(count = severed, "severed live LAN connections for a revoked device");
        }
    }

    /// Bind one listener per address of `bind` on the transport `accept` is for,
    /// spawn its accept loop, and mark that transport enabled. Each accepted
    /// connection's `tokio-rustls` mutual handshake, device-approval gate, and
    /// hand-off to [`serve_connection`] run in [`remote_accept_loop`] →
    /// [`handle_remote_client`]. Returns the addresses that bound. When none
    /// did the transport stays down with its `enabled` left clear, and the
    /// error says why each bind failed; the caller logs it, once.
    async fn start(
        &self,
        state: &mut RemoteListenerState,
        bind: RemoteBind,
        accept: RemoteAccept,
    ) -> Result<Vec<IpAddr>, String> {
        let RemoteBind { port, addrs } = bind;
        let transport = accept.transport;
        let mut accept_tasks = Vec::new();
        let mut bound_addrs = Vec::new();
        let mut failures = Vec::new();
        for ip in &addrs {
            let sockaddr = SocketAddr::new(*ip, port);
            match TcpListener::bind(sockaddr).await {
                Ok(listener) => {
                    accept_tasks.push(tokio::spawn(remote_accept_loop(listener, accept.clone())));
                    bound_addrs.push(*ip);
                    info!(%sockaddr, ?transport, "remote-control listener bound");
                }
                Err(error) => failures.push(format!("{sockaddr}: {error}")),
            }
        }
        if accept_tasks.is_empty() {
            return Err(format!("every bind failed ({})", failures.join("; ")));
        }
        for failure in failures {
            warn!(?transport, "failed to bind remote-control listener on {failure}");
        }
        // Publish the accepting state only once a listener is actually up, so the
        // disable-race check never reports `enabled` for a down listener.
        self.transport_control(transport).enabled.store(true, Ordering::SeqCst);
        state.running = Some(RunningRemoteListener {
            port,
            wanted: addrs,
            addrs: bound_addrs.clone(),
            accept_tasks,
        });
        Ok(bound_addrs)
    }

    /// Stop accepting on `transport`'s listener: clear that transport's `enabled`
    /// first (so an in-flight handler racing a disable answers `Disabled`), then
    /// abort every accept task in `state`, which drops the listeners and closes
    /// their sockets. Live connections are severed separately by
    /// [`disable`](Self::disable) via
    /// [`sever_all_connections`](Self::sever_all_connections); this tears down
    /// only the accept side (shared with the rebind path, which keeps live
    /// connections). Only the named transport's `enabled` flag and listener state
    /// are touched. Returns once the sockets are closed: a rebind that keeps an
    /// address would otherwise race its own previous listener for the port and
    /// find it in use.
    async fn stop(&self, transport: Transport, state: &mut RemoteListenerState) {
        self.transport_control(transport).enabled.store(false, Ordering::SeqCst);
        if let Some(running) = state.running.take() {
            for task in &running.accept_tasks {
                task.abort();
            }
            for task in running.accept_tasks {
                // Cancelled is the expected end; anything else is not ours to
                // report here. Either way the task and its socket are gone.
                drop(task.await);
            }
            info!(
                port = running.port,
                addrs = running.addrs.len(),
                "remote-control listener stopped"
            );
        }
    }

    /// Disable `transport` (research D8, FR-016): tear its listener down, then
    /// sever every live connection ON THAT TRANSPORT and emit the bulk `severed`
    /// audit line. Idempotent — a redundant disable with nothing live is a silent
    /// no-op, so it is safe on every `ConfigReloaded` while the transport stays
    /// off. Owning-side sessions are never touched: each connection is severed
    /// through its normal detach path (FR-010). Only the named transport's
    /// listener + connections are affected; the other transport is untouched.
    async fn disable(&self, transport: Transport, state: &mut RemoteListenerState) {
        // Stop accepting and close the listener sockets first (no new connections),
        // then sever the connections that are already established — only this
        // transport's, via its own sever registry.
        self.stop(transport, state).await;
        let severed = self.sever_all_connections(transport).await;
        // The tailnet transport audits the sever here; the LAN transport's
        // counterpart is the `lan: dormant …` line `deactivate_lan` emits.
        if severed > 0 && transport == Transport::Tailnet {
            info!(
                target: REMOTE_AUDIT_TARGET,
                "remote: severed reason={}",
                audit_refusal(LanRefusal::Disabled)
            );
            debug!(count = severed, "severed live remote connections on disable");
        }
    }

    /// Fire the sever signal for every registered connection on `transport`. Each
    /// signaled connection drops out of its message loop, sends its best-effort
    /// `ServerMessage::RemoteDisconnect`, runs the normal detach cleanup (owning
    /// sessions untouched, FR-016/FR-010), and closes — all on its own task, so a
    /// wedged link cannot stall the others or this disable. Only the named
    /// transport's connections are touched. Returns how many connections were
    /// signaled (used to gate the bulk `severed` audit line).
    async fn sever_all_connections(&self, transport: Transport) -> usize {
        // Drain the registry under the lock, then signal with the lock released so
        // nothing is held across the per-connection sends.
        let severs = {
            let mut conns = self.transport_control(transport).connections.lock().await;
            conns.drain_all()
        };
        let count = severs.len();
        for sever in severs {
            // The receiver lives in the connection's serve task until it tears
            // down, so this normally delivers; a receiver already gone (task ending
            // on its own) makes `send` return `Err` — a harmless no-op.
            if sever.send(()).is_err() {
                debug!("remote sever target already gone");
            }
        }
        count
    }

    /// Fire the sever signal for every live connection owned by `device_id`, on
    /// either transport, returning how many were signaled. The per-device
    /// counterpart to [`sever_all_connections`](Self::sever_all_connections): it
    /// drains only the matched connections from each transport's
    /// `device_id -> connection-id` index (T009) so a revoked device drops out of
    /// its message loop through the normal detach path while every other
    /// connection and the owning sessions stay live (FR-010, SC-006). A device is
    /// approved once for both transports, so a revoke that left its Tailscale
    /// connection up would revoke nothing while the device is away from home.
    /// Each registry is drained under its lock and each sever is sent with the
    /// lock released, mirroring
    /// [`sever_all_connections`](Self::sever_all_connections).
    async fn sever_device_connections(&self, device_id: &DeviceId) -> usize {
        let mut severs = Vec::new();
        for transport in [Transport::Tailnet, Transport::Lan] {
            let mut conns = self.transport_control(transport).connections.lock().await;
            severs.append(&mut conns.drain_device(device_id));
        }
        let count = severs.len();
        for sever in severs {
            // Same harmless race as the bulk sever: a receiver whose serve task is
            // already tearing down makes `send` return `Err`.
            if sever.send(()).is_err() {
                debug!("revoke sever target already gone");
            }
        }
        count
    }
}

/// The remote transports' supervisor-owned runtime, built lazily on first
/// activation and carried across apply cycles (feature 014 T010). It holds the
/// persistent per-install [`DeviceIdentity`] both transports present —
/// materialized only when one actually goes active, since generating/sealing it
/// needs an interactive keyring (analysis I2) — and the LAN transport's active
/// mDNS [`LanDiscovery`] handle, which is torn down (sending an mDNS goodbye)
/// whenever that transport goes dormant. Lives in the [`remote_supervisor`]
/// task, off the shared [`RemoteControl`], so nothing here is touched by the
/// dispatch or accept paths.
#[derive(Default)]
struct RemoteRuntime {
    /// The device identity, generated and keyring-sealed on first activation and
    /// then kept for the process. `None` until a transport first goes active.
    /// Held in an `Arc` so each listener's [`LanTls`] can share it cheaply across
    /// every accepted connection's handshake.
    identity: Option<Arc<DeviceIdentity>>,
    /// The identity could not be read or made, and nothing has asked for it
    /// again since. While set, [`identity`](Self::identity) answers `None`
    /// without going near the keyring: a locked keyring can prompt on every
    /// read, and a first run seals a new key on every attempt.
    identity_refused: bool,
    /// The mDNS advertise + browse handle, present only while the LAN transport
    /// is active. Dropping it sends the mDNS goodbye and shuts the daemon down.
    discovery: Option<LanDiscovery>,
}

impl RemoteRuntime {
    /// The device identity, generated and sealed on first use. `None` — with the
    /// reason logged — when the state dir or keyring is unavailable, so the
    /// caller keeps its transport down: nothing is served without mutual TLS.
    /// One failure answers `None` to everyone until
    /// [`ask_for_identity_again`](Self::ask_for_identity_again).
    async fn identity(&mut self) -> Option<Arc<DeviceIdentity>> {
        if self.identity.is_none() && !self.identity_refused {
            match crate::lan::identity::load_or_generate().await {
                Ok(identity) => self.identity = Some(Arc::new(identity)),
                Err(error) => {
                    warn!(%error, "device identity unavailable; keeping remote access down");
                    self.identity_refused = true;
                }
            }
        }
        self.identity.clone()
    }

    /// Let the next [`identity`](Self::identity) call read the keyring again.
    /// Called for a reload only, never for a timed recheck.
    const fn ask_for_identity_again(&mut self) {
        self.identity_refused = false;
    }

    /// Advertise this machine on the LAN over mDNS with the bound physical-LAN
    /// address(es), creating the discovery daemon on first use. Idempotent:
    /// re-advertises with the supplied address set/port, so a live rebind refreshes
    /// the advert. A no-op when the identity is not yet materialized or the mDNS
    /// daemon cannot be created (logged; the listener still runs, discovery is a
    /// convenience layer).
    fn advertise(&mut self, addrs: &[IpAddr], port: u16) {
        let Some(device_id_hex) = self.identity.as_ref().map(|identity| identity.device_id_hex())
        else {
            return;
        };
        if self.discovery.is_none() {
            match LanDiscovery::new(device_id_hex.clone()) {
                Ok(discovery) => self.discovery = Some(discovery),
                Err(error) => {
                    warn!(%error, "LAN mDNS discovery unavailable; not advertising");
                    return;
                }
            }
        }
        let Some(discovery) = self.discovery.as_ref() else {
            return;
        };
        let config = AdvertiseConfig {
            device_id_hex,
            host: local_hostname(),
            addrs: addrs.to_vec(),
            port,
            protocol_version: scribe_common::protocol::REMOTE_PROTOCOL_VERSION,
        };
        if let Err(error) = discovery.start_advertising(&config) {
            warn!(%error, "failed to advertise Scribe on the LAN");
        }
        if let Err(error) = discovery.start_browsing() {
            warn!(%error, "failed to start LAN peer browsing");
        }
    }

    /// Stop advertising and tear the mDNS daemon down when going dormant. Dropping
    /// [`LanDiscovery`] sends the mDNS goodbye, aborts browsing, and shuts the
    /// daemon down (see its `Drop`); the persistent device identity is retained for
    /// the next activation.
    fn stop_advertising(&mut self) {
        self.discovery = None;
    }

    /// A read handle over the live `mDNS` peer table when discovery is active, for
    /// the supervisor to publish into the shared [`RemoteControl`] (feature 014
    /// T013). `None` when discovery has not been created (`mDNS` unavailable, or the
    /// transport is not advertising), so the `ListLanPeers` handler reports no peers.
    fn peer_handle(&self) -> Option<LanPeerHandle> {
        self.discovery.as_ref().map(LanDiscovery::peer_handle)
    }
}

/// Owns the remote-control listener lifecycle off the per-connection dispatch
/// graph. Spawned once at server startup with its own [`RemoteListenerState`]:
/// it applies the current `[remote]` config immediately (a no-op when disabled —
/// the default), then re-applies on every [`RemoteControl::request_reload`]
/// notification (fired by the `ConfigReloaded` path). Applying the server's
/// current config here serializes every start/stop/rebind through one task in
/// notify order, so the server is never restarted and concurrent reloads can
/// never race.
///
/// Between reloads it is level-triggered: [`Schedule`] has it look again at a
/// transport that is wanted and down, with a backoff, and at the LAN transport
/// every [`network::DEFAULT_NETWORK_POLL_INTERVAL`] while LAN access is on, so
/// a roam or a new address is followed without a config edit. A timed look
/// reconciles only the transport that is due and never reads the keyring
/// again after a failure; with both transports off, or the Tailscale one
/// settled, it does nothing until the next reload.
///
/// Both startup paths — a fresh `run_normal_server` and a post-upgrade
/// `run_upgrade_receiver` — funnel through the same `run_server_loop`, so this
/// supervisor also runs after a hot-reload handoff and re-derives BOTH the
/// tailnet and LAN listeners purely from config (feature 013 T032; feature 014
/// T029). A handoff carries no remote/LAN listener or connection state, no
/// device identity, and no trust stores (see [`crate::handoff::HandoffState`]):
/// each transport re-materializes the device identity from the keyring/disk
/// via [`RemoteRuntime::identity`] and reads the trust stores that
/// [`RemoteControl::new`] reloads from disk, so the keypair on disk/keyring need
/// not cross the wire and the reconstituted server keeps the SAME pinned
/// identity. The old server's remote/LAN connections drop when it exits and the
/// client auto-reconnects to the rebound listener (research D6).
pub async fn remote_supervisor(control: Arc<RemoteControl>, server: IpcServerState) {
    let mut supervision = RemoteSupervision::new();
    // The startup pass is a reload: both transports, from scratch.
    let mut wake = Wake::Reload;
    loop {
        supervision.pass(&control, &server, wake).await;
        // Wait for the next config change or the next recheck. `Notify`
        // remembers a poke that arrives mid-apply, so no reload is missed.
        wake = supervision.schedule.next_wake(&control.reload).await;
    }
}

/// Everything the [`remote_supervisor`] task owns between passes.
struct RemoteSupervision {
    /// One listener state per transport (feature 014): the tailnet and LAN
    /// listeners are reconciled independently each pass so a change to one
    /// never disturbs the other.
    tailnet_state: RemoteListenerState,
    lan_state: RemoteListenerState,
    /// The lazily-built runtime both transports share (device identity + mDNS
    /// handle), owned by this task so the identity is only materialized once a
    /// transport actually goes active.
    runtime: RemoteRuntime,
    schedule: Schedule,
}

impl RemoteSupervision {
    fn new() -> Self {
        Self {
            tailnet_state: RemoteListenerState::new(Transport::Tailnet),
            lan_state: RemoteListenerState::new(Transport::Lan),
            runtime: RemoteRuntime::default(),
            schedule: Schedule::new(),
        }
    }

    /// One pass of the supervisor, for the reason `wake` gives. The whole
    /// body of the supervisor's loop, so that what a timed pass must never
    /// do (ask the keyring again, rebind a listener that came up short) is
    /// decided in the code the tests run.
    ///
    /// The trusted-networks store backs the LAN activation gate (`apply_lan`)
    /// AND the local-only add/remove/list handlers, so it lives on the shared
    /// `RemoteControl` (loaded from disk in `RemoteControl::new`, re-derived on
    /// a post-handoff start): a live add/remove and the gate observe ONE
    /// store, so removing the current network pokes a reload that goes dormant.
    async fn pass(&mut self, control: &Arc<RemoteControl>, server: &IpcServerState, wake: Wake) {
        // The config the server last applied, never a fresh read of the file:
        // `handle_config_reloaded` replaces it before it pokes this task, and a
        // timed look has nothing new to read. Reading the file here used to
        // skip the whole reconcile whenever it did not parse, so a roam onto an
        // untrusted network left the LAN listener up for as long as
        // `config.toml` had a typo in it.
        let cfg = server.config.get();
        // Feature 015 (D6): refresh the sharing snapshot so a Hello handled
        // after this reload builds its `WindowShare` in the current mode.
        let previous = control.update_sharing(&cfg.remote);
        // Feature 015 (T032, FR-017): a live mode change reconciles every
        // ACTIVE share immediately (no restart), over this `ConfigReloaded`
        // path — demote / detach / re-broadcast per the data-model table.
        if previous.mode != cfg.remote.sharing_mode {
            reconcile_shares_for_mode_change(server, control.sharing_snapshot()).await;
            mobile_control::sharing_changed(server).await;
        }
        if wake == Wake::Reload {
            // Someone acted on this machine: the one moment the keyring may be
            // asked again, and a listener that came up short is bound afresh.
            self.runtime.ask_for_identity_again();
            self.tailnet_state.forget_failed_binds();
            self.lan_state.forget_failed_binds();
        }
        let sup = RemoteSupervise { networks: &control.trusted_networks, server };
        // LAN first: it reads only this machine's interfaces, so a wedged
        // tailscaled (a 5 s timeout per lookup) never delays taking LAN dormant.
        if self.schedule.is_due(Transport::Lan, wake) {
            let outcome =
                control.apply_lan(&mut self.lan_state, &cfg.remote.lan, &mut self.runtime, sup);
            self.schedule.record(Transport::Lan, wake, outcome.await);
        }
        if self.schedule.is_due(Transport::Tailnet, wake) {
            let outcome =
                control.apply_tailnet(&mut self.tailnet_state, &cfg.remote, &mut self.runtime, sup);
            self.schedule.record(Transport::Tailnet, wake, outcome.await);
        }
    }
}

/// What the retry log says while the device identity is missing; the keyring
/// error itself was logged by [`RemoteRuntime::identity`] when it was asked.
const IDENTITY_UNAVAILABLE: &str = "the device identity is unavailable";

/// What [`RemoteControl::bind_tailnet`] is to bring up: the configured port
/// and what the Tailscale daemon said this machine's addresses are.
struct TailnetTarget {
    port: u16,
    lookup: Result<Vec<IpAddr>, String>,
}

/// What [`RemoteControl::bind_lan`] is to bring up: the configured port and
/// the one look at the network, its trust and its physical-LAN addresses.
struct LanTarget {
    port: u16,
    trusted: bool,
    addrs: Vec<IpAddr>,
}

/// Whether two tailnet address lists cover the same set (order-independent).
fn addr_set_matches(a: &[IpAddr], b: &[IpAddr]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let set: HashSet<IpAddr> = a.iter().copied().collect();
    b.iter().all(|ip| set.contains(ip))
}

/// The supervisor-owned cross-cutting dependencies threaded into both
/// reconcile paths beyond the listener state + config: the shared
/// trusted-networks store and the IPC server state. Borrowed as one `Copy`
/// handle so [`RemoteControl::apply_lan`] stays under Clippy's argument
/// threshold (mirrors [`ConnState`]).
#[derive(Clone, Copy)]
struct RemoteSupervise<'a> {
    networks: &'a SharedTrustedNetworks,
    server: &'a IpcServerState,
}

/// One listener generation's bind target — the port plus the addresses to
/// bind. Bundled so [`RemoteControl::start`] stays under Clippy's argument
/// threshold.
struct RemoteBind {
    port: u16,
    addrs: Vec<IpAddr>,
}

/// The per-connection accept context (feature 014 T011): everything the accept
/// loop + handler need to run a mutual-TLS handshake, gate approval, and hand
/// off to [`serve_connection`]. Built once per listener generation by
/// [`RemoteControl::accept_context`] and cloned per accepted connection (all
/// fields are `Arc`/`Clone`, so cloning is cheap). Bundled so the accept loop,
/// handler, and gate stay under Clippy's argument threshold.
#[derive(Clone)]
struct RemoteAccept {
    /// The transport the listener is bound for: whose caps and sever registry
    /// the connection is charged to, and what its audit lines and approval
    /// prompt call the network.
    transport: Transport,
    /// IPC server state threaded into the shared 013 dispatch and used to raise
    /// the approval prompt on the owning machine's own local clients.
    server: IpcServerState,
    /// The remote-control supervisor handle: the admission caps, sever registry
    /// + `device_id` index, and the pending-approval + trusted-device stores.
    control: Arc<RemoteControl>,
    /// The mutual-TLS layer presenting this device's cert and pinning peers by
    /// `device_id` against the live trusted-device store.
    lan_tls: Arc<LanTls>,
    /// The trusted-networks store, read for the approval prompt's network label
    /// on the LAN transport.
    networks: SharedTrustedNetworks,
}

/// Adapts the shared trusted-device store to the TLS layer's [`DevicePins`]
/// pin-check trait so the SPKI-pinning verifier classifies each handshaking peer
/// as known vs. pending against the LIVE store — every approval/revoke visible on
/// the next handshake with no rebind. The check is a single non-blocking store
/// lookup that never spans an `.await`, honoring the trait's synchronous-handshake
/// contract.
struct TrustedDevicePins(SharedTrustedDevices);

impl DevicePins for TrustedDevicePins {
    fn is_pinned(&self, device_id: &DeviceId) -> bool {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_trusted(device_id)
    }
}

/// Accept loop for one bound mutual-TLS listener (feature 014 T011), on either
/// transport. Spawned per address by [`RemoteControl::start`] and aborted on
/// disable/dormancy or a rebind (dropping the listener + closing its socket).
/// Every accepted stream reserves its transport's OWN pending-handshake permit
/// the instant it is accepted — before any TLS work — so a flood of half-open
/// TLS dialers cannot spawn unbounded pre-auth tasks (mirrors
/// `start_ipc_server`); the permit is held for the connection's life.
async fn remote_accept_loop(listener: TcpListener, accept: RemoteAccept) {
    let transport = accept.transport;
    loop {
        match listener.accept().await {
            Ok((stream, peer_addr)) => {
                // Reserve a pending-handshake permit up front (analysis C4/S1);
                // excess dialers are dropped as the stream closes.
                let Ok(handshake_permit) =
                    Arc::clone(&accept.control.transport_control(transport).handshake_limit)
                        .try_acquire_owned()
                else {
                    debug!(
                        %peer_addr,
                        ?transport,
                        "pending-handshake admission cap reached; dropping connection"
                    );
                    continue;
                };
                // Match the local socket's latency profile for keystroke traffic
                // and enable OS keepalive so a vanished peer is eventually torn
                // down at the TCP layer (the app idle-read timeout is the primary
                // reclamation — see `REMOTE_IDLE_READ_TIMEOUT`).
                if let Err(e) = stream.set_nodelay(true) {
                    debug!(%peer_addr, "failed to set TCP_NODELAY on remote connection: {e}");
                }
                enable_tcp_keepalive(&stream, peer_addr);
                let accept = accept.clone();
                tokio::spawn(async move {
                    // `Box::pin` the large handshake future so it lives on the heap
                    // rather than bloating this spawned task's stack frame.
                    Box::pin(handle_remote_client(stream, peer_addr, accept)).await;
                    drop(handshake_permit);
                });
            }
            Err(e) => {
                error!(?transport, "remote accept error: {e}");
                pause_after_accept_error().await;
            }
        }
    }
}

/// Whether the device-approval gate cleared a connection to proceed to the
/// version gate + attach, or refused it (the `LanApprovalResult` refusal has
/// already been written, so the caller just closes).
enum ApprovalGate {
    Proceed,
    Refused,
}

/// Handle one accepted remote connection per contracts/lan-protocol.md, on
/// either transport. Sequence: `tokio-rustls` mutual handshake (SPKI-pinning
/// verifier) → read the `LanHello` preamble → device-approval gate (a pinned
/// device proceeds; an unknown device is held pending the owning user's explicit
/// decision, revealing NO window/session data) → exact protocol-version gate →
/// hand the encrypted stream to the shared [`serve_connection`] dispatch with a
/// bounded output queue and a `Remote(device label)` controller. The connection
/// is registered in its transport's sever registry + `device_id` index so a
/// per-device revoke / per-transport disable can sever just it (FR-010/FR-012).
/// A failed TLS handshake or a malformed preamble closes bare (no channel to
/// answer). The `accepted`/`disconnect` audit lines are emitted by
/// `serve_connection`; refusals are logged here.
///
/// Tailscale once had a handler of its own: plain TCP, and a rule that the
/// peer be on this machine's Tailscale account. A tagged machine has no
/// account, so it admitted nobody. One handler now serves both transports,
/// and who gets in is the same question on each.
async fn handle_remote_client(stream: TcpStream, peer_addr: SocketAddr, accept: RemoteAccept) {
    let transport = accept.transport;
    let prefix = transport.audit();
    // 1. Mutual-TLS handshake. A failure (reset, unparseable cert, bad handshake
    //    signature) has no secure channel to answer on — close bare, no audit.
    let handshake = tokio::time::timeout(REMOTE_HANDSHAKE_TIMEOUT, accept.lan_tls.accept(stream));
    let (tls_stream, peer) = match handshake.await {
        Ok(Ok(accepted)) => accepted,
        Ok(Err(error)) => {
            debug!(%peer_addr, ?transport, %error, "remote TLS handshake failed; closing");
            return;
        }
        Err(_) => {
            debug!(%peer_addr, ?transport, "remote TLS handshake timed out; closing");
            return;
        }
    };
    let (mut reader, mut write_half) = tokio::io::split(tls_stream);

    // 2. `LanHello` preamble (bounded + timed). A malformed / non-`LanHello` /
    //    timed-out first frame closes bare.
    let Some(hello) = read_preamble(&mut reader).await else {
        return;
    };
    let refusal = Refusal { transport, hello: &hello };

    // 3. Device-approval gate (contract step 4). A pinned device proceeds; an
    //    unknown device is held pending the owning user's decision, revealing NO
    //    data (SEC-001). A refusal is already written by the gate.
    if let ApprovalGate::Refused = approval_gate(&accept, &peer, refusal, &mut write_half).await {
        return;
    }

    // 4. Exact protocol-version gate (contract step 5, research D3).
    if !hello.compatible(REMOTE_PROTOCOL_VERSION) {
        refusal.send(&mut write_half, LanRefusal::IncompatibleVersion).await;
        return;
    }

    // 5. Connection cap — this transport's OWN slot, wholly independent of the
    //    other's (analysis C4/S1). Held for the connection's life.
    let Ok(permit) =
        Arc::clone(&accept.control.transport_control(transport).conn_limit).try_acquire_owned()
    else {
        refusal.send(&mut write_half, LanRefusal::Busy).await;
        return;
    };

    // 6. Register the sever channel under the `device_id` index BEFORE
    //    admitting, re-checking the disable flag and the device's pin so a
    //    connection that raced a live disable or a revoke is refused instead of
    //    admitted (FR-016, FR-010).
    let (sever_tx, sever_rx) = tokio::sync::oneshot::channel();
    let conn_id = match register_admitted(&accept, &peer, sever_tx).await {
        Ok(conn_id) => conn_id,
        Err(reason) => {
            refusal.send(&mut write_half, reason).await;
            drop(permit);
            return;
        }
    };

    // 7. Admit: tell the dialer to proceed to `Hello`, then drive the shared
    //    dispatch over the encrypted stream. The bounded output queue (T029) keeps
    //    a slow link off the fan-out hot path.
    if !send_lan_result(&mut write_half, None, None).await {
        // The dialer vanished before it could be admitted; unwind the slot.
        accept.control.deregister_connection(transport, conn_id).await;
        drop(permit);
        return;
    }
    let device_name = hello.device_name;
    if hello.session_profile.is_some() {
        info!(target: REMOTE_AUDIT_TARGET, device = %device_name, "{prefix}: accepted session observer");
        session_access::serve(
            reader,
            write_half,
            &accept.server,
            sever_rx,
            session_access::ObserverIdentity {
                connection: crate::session_control::ConnectionId(conn_id),
                label: &device_name,
            },
        )
        .await;
        accept.control.deregister_connection(transport, conn_id).await;
        info!(target: REMOTE_AUDIT_TARGET, device = %device_name, "{prefix}: session observer disconnected");
        return;
    }
    let (sink, drain_task) =
        spawn_output_queue(write_half, Arc::clone(&accept.server.live_sessions));
    let writer: SharedWriter = Arc::new(ClientSink::new(sink.clone()));
    let ctx = RemoteContext {
        node_name: device_name,
        audit: RemoteAudit { transport, device_id_short: short_device_id(&peer.device_id) },
        sever: sever_rx,
    };
    // `serve_connection`/`finish_served_connection` emit the `accepted …` and
    // `disconnect …` audit lines.
    serve_connection(reader, writer, accept.server.clone(), Some(ctx), None).await;
    // Flush any final frame (e.g. the sever `RemoteDisconnect`), stop the drain
    // task, then release the sever registration + connection slot.
    shutdown_output_queue(&sink, drain_task).await;
    accept.control.deregister_connection(transport, conn_id).await;
    drop(permit);
}

/// Register a connection that passed the approval, version and cap gates in
/// its transport's sever registry, or say what to refuse it with.
///
/// `Disabled`: the transport was turned off in the race between authorization
/// and here (see [`RemoteControl::register_connection`]).
///
/// `Declined`: the device was revoked after its TLS handshake. The handshake's
/// `Known` is a snapshot that may be seconds old (the preamble wait alone runs
/// up to [`REMOTE_HANDSHAKE_TIMEOUT`]), and until this point the connection was
/// in no registry a revoke could sever. So the pin set is asked again now that
/// a revoke can see the connection: a revoke removes the pin and THEN severs
/// what is registered, this registers and THEN checks the pin, so one side
/// always sees the other. A device approved a moment ago (`Pending`) is not
/// re-checked: its pin may have failed to persist, and the owner's decision
/// still stands for this connection.
async fn register_admitted(
    accept: &RemoteAccept,
    peer: &PeerIdentity,
    sever: tokio::sync::oneshot::Sender<()>,
) -> Result<u64, LanRefusal> {
    let transport = accept.transport;
    let Some(conn_id) = accept.control.register_connection(transport, sever, peer.device_id).await
    else {
        return Err(LanRefusal::Disabled);
    };
    if peer.decision == PinDecision::Known && !accept.lan_tls.is_pinned(&peer.device_id) {
        accept.control.deregister_connection(transport, conn_id).await;
        return Err(LanRefusal::Declined);
    }
    Ok(conn_id)
}

/// What a refusal is answered and audited with: the transport the dialer came
/// in on and the preamble it sent. Bundled so the gate and the handler refuse
/// through one place and stay under Clippy's argument threshold.
#[derive(Clone, Copy)]
struct Refusal<'a> {
    transport: Transport,
    hello: &'a RemoteHello,
}

impl Refusal<'_> {
    /// Refuse the dialer: write the typed `LanApprovalResult` refusal and emit
    /// the `refused …` audit line (contracts/settings-and-config.md). A desktop
    /// refused for its version is told both versions and which side to update.
    /// The caller closes the connection afterward.
    async fn send<W>(self, write_half: &mut W, refusal: LanRefusal)
    where
        W: tokio::io::AsyncWrite + Unpin,
    {
        let mismatch = (refusal == LanRefusal::IncompatibleVersion
            && self.hello.session_profile.is_none())
        .then(|| {
            scribe_common::terminal_images::RemoteProtocolMismatch::between(
                self.hello.desktop_version,
                REMOTE_PROTOCOL_VERSION,
            )
        })
        .flatten();
        send_lan_result(write_half, Some(refusal), mismatch).await;
        info!(
            target: REMOTE_AUDIT_TARGET,
            "{}: refused device={} reason={}",
            self.transport.audit(),
            self.hello.device_name,
            audit_refusal(refusal)
        );
    }
}

/// The device-approval gate (contract step 4). A pinned device is already
/// trusted and proceeds immediately, whichever transport it was approved on. An
/// unknown device reserves a bounded, timed pending-approval hold, tells the
/// dialer it is waiting (`LanApprovalPending`), raises the prompt on the owning
/// machine's own local client(s) (`LanApprovalRequest`), and holds with NO
/// window/session data until the owning user decides or the hold times out. On
/// approve it persists a `TrustedDevice` and proceeds; on decline/timeout (or a
/// full pending cap) it writes the `LanApprovalResult` refusal and returns
/// [`ApprovalGate::Refused`].
async fn approval_gate<W>(
    accept: &RemoteAccept,
    peer: &PeerIdentity,
    refusal: Refusal<'_>,
    write_half: &mut W,
) -> ApprovalGate
where
    W: tokio::io::AsyncWrite + Unpin,
{
    // A pinned device is already approved — straight to the version gate.
    if peer.decision == PinDecision::Known {
        return ApprovalGate::Proceed;
    }
    let device_name = refusal.hello.device_name.as_str();
    let prefix = accept.transport.audit();

    // Unknown device: reserve a pending-approval hold. A full cap refuses `Busy`
    // so unapproved dialers can neither accumulate holds nor occupy a slot across
    // an unbounded human-decision window (analysis S1).
    let ticket = match accept.control.pending_approvals.begin() {
        Ok(ticket) => ticket,
        Err(_cap_reached) => {
            refusal.send(write_half, LanRefusal::Busy).await;
            return ApprovalGate::Refused;
        }
    };
    let request_id = ticket.request_id();

    // Assemble the approval request from the completed handshake + advertised
    // name. `name_collision` is an informational hint only.
    let (network_label, network_id) = arrival_network(accept).await;
    let name_collision = accept
        .control
        .trusted_devices
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .name_collision(device_name);
    let request = ApprovalRequest {
        device_id: peer.device_id,
        cert_der: peer.cert_der.as_ref().to_vec(),
        device_name: device_name.to_owned(),
        network_label,
        network_id,
        name_collision,
    };

    // Tell the dialer it is waiting (FR-014, US2.5), then raise the prompt on the
    // owning machine's own local client(s) — never over a remote transport.
    if !send_lan_pending(write_half).await {
        // The dialer vanished; the ticket drops here, releasing the hold.
        return ApprovalGate::Refused;
    }
    push_lan_approval_request(&accept.server, request_id, &request).await;

    // Hold with NO data until the owning user decides or the hold times out.
    // Either way the request is over, so every window still showing its prompt
    // is told to drop it: one answer must not leave the others asking.
    let outcome = ticket.wait(APPROVAL_TIMEOUT).await;
    push_lan_approval_dismiss(&accept.server, request_id).await;
    match outcome {
        ApprovalOutcome::Approved => {
            persist_trusted_device(&accept.control, &request).await;
            // Decision-axis audit line, paired with the `accepted …` line the
            // shared dispatch emits once a window is attached
            // (contracts/settings-and-config.md Audit log surface).
            info!(
                target: REMOTE_AUDIT_TARGET,
                "{prefix}: approved device={device_name} id={} network={}",
                short_device_id(&peer.device_id),
                request.network_label
            );
            ApprovalGate::Proceed
        }
        ApprovalOutcome::Declined | ApprovalOutcome::TimedOut => {
            // Decision-axis audit line: an approval timeout collapses into the same
            // `Declined` outcome the data-model state and the wire refusal use, so it
            // is audited identically. The paired connection-axis line is the
            // `refused … reason=declined` that the refusal emits next.
            info!(
                target: REMOTE_AUDIT_TARGET,
                "{prefix}: declined device={device_name} id={}",
                short_device_id(&peer.device_id)
            );
            refusal.send(write_half, LanRefusal::Declined).await;
            ApprovalGate::Refused
        }
    }
}

/// What the approval prompt calls the network a request arrived on, and the
/// trusted-network record it is remembered against. A device arriving over
/// Tailscale is on no local network: the prompt says so, and the approval is
/// tied to no network record.
async fn arrival_network(accept: &RemoteAccept) -> (String, Option<String>) {
    match accept.transport {
        Transport::Tailnet => (String::from("Tailscale"), None),
        Transport::Lan => current_network_label(&accept.networks).await,
    }
}

/// Read the mandatory `LanHello` preamble as the first frame after the mutual-TLS
/// handshake, bounded in size ([`PREAMBLE_LIMIT`]) and time
/// ([`REMOTE_HANDSHAKE_TIMEOUT`]). Returns the peer's advertised display name +
/// `remote_protocol_version`, or `None` for any empty / oversized / malformed /
/// timed-out / EOF first frame (all close bare).
///
/// The frame is read by the reader the dialing side writes it with, under the
/// cap that side declares: deliberately NOT the shared 64 MiB
/// [`read_frame`] budget, so an unauthenticated dialer's forged length prefix
/// cannot make the server allocate a large buffer before identity,
/// authorization, and version are checked. The preamble carries a version
/// number and a short string, so a few KiB is ample.
async fn read_preamble<R>(reader: &mut R) -> Option<RemoteHello>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let read = scribe_remote_core::framing::read::<Preamble, _>(reader, PREAMBLE_LIMIT);
    match tokio::time::timeout(REMOTE_HANDSHAKE_TIMEOUT, read).await {
        Ok(Ok(Preamble::LanHello { device_name, remote_protocol_version, session_profile })) => {
            Some(RemoteHello {
                device_name,
                desktop_version: remote_protocol_version,
                session_profile,
            })
        }
        Ok(Err(e)) => {
            debug!("remote preamble read failed: {e}");
            None
        }
        Err(_) => {
            debug!("remote preamble timed out; closing");
            None
        }
    }
}

/// Write `ServerMessage::LanApprovalPending` to the dialer (owning → connecting)
/// so it can show a "waiting for approval on <peer>" state before any window data
/// (FR-014). Returns whether the write landed; a dead link releases the hold.
async fn send_lan_pending<W>(write_half: &mut W) -> bool
where
    W: tokio::io::AsyncWrite + Unpin,
{
    match write_message(write_half, &ServerMessage::LanApprovalPending).await {
        Ok(()) => true,
        Err(e) => {
            debug!("failed to write LanApprovalPending: {e}");
            false
        }
    }
}

/// Write the terminal `ServerMessage::LanApprovalResult` to the dialer: no
/// `refusal` clears it to send `Hello`, otherwise the refusal names the typed
/// reason and the caller closes. Returns whether the write landed.
async fn send_lan_result<W>(
    write_half: &mut W,
    refusal: Option<LanRefusal>,
    version_mismatch: Option<scribe_common::terminal_images::RemoteProtocolMismatch>,
) -> bool
where
    W: tokio::io::AsyncWrite + Unpin,
{
    let msg =
        ServerMessage::LanApprovalResult { approved: refusal.is_none(), refusal, version_mismatch };
    match write_message(write_half, &msg).await {
        Ok(()) => true,
        Err(e) => {
            debug!("failed to write LanApprovalResult: {e}");
            false
        }
    }
}

/// Canonical audit reason token for a refusal, mirroring the wire [`LanRefusal`]
/// taxonomy exactly (contracts/settings-and-config.md Audit log surface) so the
/// log and the wire never drift.
fn audit_refusal(refusal: LanRefusal) -> &'static str {
    match refusal {
        LanRefusal::Declined => "declined",
        LanRefusal::NotTrustedNetwork => "not-trusted-network",
        LanRefusal::Disabled => "disabled",
        LanRefusal::IncompatibleVersion => "version",
        LanRefusal::Busy => "busy",
    }
}

/// Canonical audit reason token for a LAN dormancy transition, mirroring the
/// `lan: dormant reason=<network-untrusted|disabled>` taxonomy exactly
/// (contracts/settings-and-config.md Audit log surface). Deliberately distinct
/// from [`audit_refusal`]'s `not-trusted-network` token — a refusal and a
/// dormancy are different events with different reason vocabularies, so they do
/// not share a token function and cannot silently drift.
fn audit_dormant_reason(reason: LanDormantReason) -> &'static str {
    match reason {
        LanDormantReason::Disabled => "disabled",
        LanDormantReason::NetworkUntrusted => "network-untrusted",
    }
}

/// A short, log-friendly rendering of a pinned LAN `device_id` (the first 8 bytes
/// as lowercase hex) for the `id=<short>` audit field — enough to disambiguate a
/// handful of devices without printing the full 256-bit id.
fn short_device_id(device_id: &DeviceId) -> String {
    fn hex_digit(nibble: u8) -> char {
        char::from(if nibble < 10 { b'0' + nibble } else { b'a' + nibble - 10 })
    }
    device_id
        .iter()
        .take(8)
        .flat_map(|&byte| [hex_digit(byte >> 4), hex_digit(byte & 0x0f)])
        .collect()
}

/// Resolve the trusted network a LAN request arrived on for the approval prompt
/// (label + record id). The netdev fingerprint read is blocking, so it runs off
/// the async runtime; a poisoned store or an unidentifiable network yields an
/// empty label (the prompt still shows the device + fingerprint words).
async fn current_network_label(networks: &SharedTrustedNetworks) -> (String, Option<String>) {
    let networks = Arc::clone(networks);
    let info = tokio::task::spawn_blocking(move || {
        networks.lock().ok().and_then(|store| store.current_trusted_network())
    })
    .await
    .ok()
    .flatten();
    match info {
        Some(info) => (info.label, Some(info.id)),
        None => (String::new(), None),
    }
}

/// Persist an approved LAN device as a `TrustedDevice` pin (off the async runtime
/// — the store write is blocking). A persistence failure is logged, not fatal:
/// this connection is already approved for its lifetime; the device simply needs
/// fresh approval next time.
async fn persist_trusted_device(control: &Arc<RemoteControl>, request: &ApprovalRequest) {
    let store = Arc::clone(&control.trusted_devices);
    let request = request.clone();
    match tokio::task::spawn_blocking(move || {
        store.lock().unwrap_or_else(std::sync::PoisonError::into_inner).approve(&request)
    })
    .await
    {
        Ok(Ok(_info)) => {}
        Ok(Err(error)) => {
            warn!(%error, "failed to persist approved LAN device; it will need re-approval");
        }
        Err(join_error) => warn!(%join_error, "LAN trusted-device persist task panicked"),
    }
}

/// Push a `ServerMessage::LanApprovalRequest` to the owning machine's OWN local
/// client(s) — the GUI answers the prompt, never the remote TLS stream. Only
/// locally-controlled windows receive it (a remote peer must never see another
/// device's pending approval), so it is refused over any remote transport by
/// construction. The eventual `ClientMessage::LanApprovalDecision` correlates back
/// by `request_id`.
async fn push_lan_approval_request(
    server: &IpcServerState,
    request_id: u64,
    request: &ApprovalRequest,
) {
    let msg = ServerMessage::LanApprovalRequest {
        request_id,
        device_name: request.device_name.clone(),
        fingerprint_words: request.fingerprint_words(),
        network_label: request.network_label.clone(),
        name_collision: request.name_collision,
    };
    let local_writers = local_window_writers(server).await;
    if local_writers.is_empty() {
        debug!(request_id, "no local client to show the LAN approval prompt; awaiting timeout");
        return;
    }
    for writer in &local_writers {
        send_message(writer, &msg).await;
    }
}

/// Withdraw a LAN approval prompt from every local window that can decode the
/// withdrawal, once its request was answered or timed out. A window from an
/// older build is skipped rather than sent a frame it cannot read: its queue
/// withholds the frame ([`OutputSink::compatible_message`]).
async fn push_lan_approval_dismiss(server: &IpcServerState, request_id: u64) {
    let msg = ServerMessage::LanApprovalDismiss { request_id };
    for writer in &local_window_writers(server).await {
        send_message(writer, &msg).await;
    }
}

/// The locally-controlled windows' writers, snapshotted from the share
/// registry under one read lock so sends happen with no lock held.
async fn local_window_writers(server: &IpcServerState) -> Vec<SharedWriter> {
    let shares = server.window_shares.read().await;
    shares
        .values()
        .filter_map(WindowShare::controller_participant)
        .filter(|p| matches!(p.identity, ControllerIdentity::Local))
        .map(|p| Arc::clone(&p.writer))
        .collect()
}

/// Enable TCP keepalive on an accepted remote stream so a peer that vanishes
/// without a FIN/RST (laptop sleep, Wi-Fi roam) is eventually torn down at the OS
/// layer, freeing its authorized-connection slot. Sets `SO_KEEPALIVE` plus tuned
/// idle/interval timers ([`REMOTE_KEEPALIVE_IDLE`]/[`REMOTE_KEEPALIVE_INTERVAL`])
/// via `socket2`, which maps them to the right per-platform sockopts
/// (`TCP_KEEPIDLE` on Linux, `TCP_KEEPALIVE` on macOS) so a dead TCP path is
/// detected in a few minutes rather than waiting out the application idle-read
/// timeout ([`REMOTE_IDLE_READ_TIMEOUT`]), which remains the backstop for a
/// TCP-alive but app-silent peer. Best-effort: a failure only forgoes the probe.
fn enable_tcp_keepalive(stream: &TcpStream, peer_addr: SocketAddr) {
    let params = socket2::TcpKeepalive::new()
        .with_time(REMOTE_KEEPALIVE_IDLE)
        .with_interval(REMOTE_KEEPALIVE_INTERVAL);
    let sock = socket2::SockRef::from(stream);
    if let Err(e) = sock.set_keepalive(true) {
        debug!(%peer_addr, "failed to enable SO_KEEPALIVE on remote connection: {e}");
        return;
    }
    if let Err(e) = sock.set_tcp_keepalive(&params) {
        debug!(%peer_addr, "failed to tune TCP keepalive on remote connection: {e}");
    }
}

/// Best-effort final `ServerMessage::RemoteDisconnect` queued for a remote
/// client the server is severing on disable (T023). Queueing never waits on the
/// link; the socket closes afterward whether or not this frame lands, because
/// [`shutdown_output_queue`] caps a wedged link's drain at
/// [`REMOTE_SEVER_NOTICE_TIMEOUT`] so the 2-second disable budget holds. A lost
/// notice is contract-safe: the client falls back to the reconnect path and the
/// vanished listener yields the combined connection-failure copy.
fn send_remote_disconnect(writer: &SharedWriter, reason: LanRefusal) {
    let msg = ServerMessage::RemoteDisconnect { reason };
    let _ = try_send_message(writer, &msg);
}

/// The advisory singleton lock, held for the server's whole life.
///
/// An upgrade receiver acquires a new lock after the predecessor acknowledges
/// and exits, closing the former gap where successors ran permanently unlocked.
pub type ServerLock = Option<nix::fcntl::Flock<std::fs::File>>;

fn acquire_server_lock_with(
    argument: nix::fcntl::FlockArg,
) -> Result<nix::fcntl::Flock<std::fs::File>, ScribeError> {
    let lock_path = scribe_common::socket::server_lock_path();
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| ScribeError::Io { source: e })?;

    let lock_file =
        nix::fcntl::Flock::lock(lock_file, argument).map_err(|(_, _)| ScribeError::IpcError {
            reason: "another scribe-server is already running (lock held)".into(),
        })?;
    Ok(lock_file)
}

/// Acquire the process-wide server lock after an acknowledged handoff.
pub fn acquire_server_lock() -> Result<nix::fcntl::Flock<std::fs::File>, ScribeError> {
    acquire_server_lock_with(nix::fcntl::FlockArg::LockExclusive)
}

/// Try to acquire the process-wide server lock without blocking.
pub fn try_acquire_server_lock() -> Result<nix::fcntl::Flock<std::fs::File>, ScribeError> {
    acquire_server_lock_with(nix::fcntl::FlockArg::LockExclusiveNonblock)
}

/// Acquire the server socket with singleton enforcement.
///
/// In normal mode, uses an advisory flock on `server.lock` to serialise
/// the bind-or-connect sequence.  If another server already holds the
/// socket, returns `IpcError` ("already running").  In upgrade mode the
/// lock and liveness check are skipped — the handoff protocol coordinates
/// the two servers, and the old server still holds the lock and serves on
/// the path this call takes over.
///
/// Returns the lock file guard (must be kept alive) and the bound listener.
/// Both callers bind before serving: the normal path from `run_normal_server`,
/// the upgrade path from inside `receive_handoff`, ahead of its ACK.
///
/// # Errors
/// Returns an error when the singleton lock is held, another server answers on
/// the socket, or the bind itself fails. In upgrade mode an error here aborts
/// the handoff before the ACK, leaving the old server serving.
pub fn acquire_server_socket(
    socket_path: &Path,
    upgrade_mode: bool,
) -> Result<(ServerLock, UnixListener), ScribeError> {
    // Ensure the parent directory exists with 0700 permissions.
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| ScribeError::Io { source: e })?;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| ScribeError::Io { source: e })?;
    }

    if upgrade_mode {
        // Upgrade mode: replace the socket atomically. The handoff protocol has
        // already coordinated with the old server, which is still listening on
        // the inode this rename displaces — see `bind_over`.
        //
        // No singleton lock is taken here: the old server holds it until it
        // exits. That is safe precisely because the path is never unowned, so a
        // concurrently launched normal-mode server always finds a live server
        // on the far end and refuses to start rather than racing for the path.
        let listener = bind_over(socket_path)?;
        return Ok((None, listener));
    }

    // Normal mode: acquire flock then bind-or-connect.
    let lock_file = try_acquire_server_lock()?;

    // Try to bind the socket.  If it fails with EADDRINUSE the path
    // already exists; any other error is a real failure.
    let listener = match UnixListener::bind(socket_path) {
        Ok(listener) => {
            set_socket_permissions(socket_path);
            listener
        }
        Err(bind_err) if bind_err.kind() == std::io::ErrorKind::AddrInUse => {
            // Socket file exists — check if another server is alive.
            if std::os::unix::net::UnixStream::connect(socket_path).is_ok() {
                return Err(ScribeError::IpcError {
                    reason: "another scribe-server is already running".into(),
                });
            }
            // Stale socket from a crashed server — remove and retry.
            info!("removing stale server socket");
            drop(std::fs::remove_file(socket_path));
            try_bind(socket_path)?
        }
        Err(bind_err) => return Err(ScribeError::Io { source: bind_err }),
    };

    Ok((Some(lock_file), listener))
}

/// Bind `socket_path` by binding a sibling staging path and renaming over it.
///
/// `remove_file` followed by `bind` leaves a window in which the path does not
/// exist, and an upgrade receiver takes this path while the old server is still
/// serving on it. The client treats a single failed `connect` as "no server is
/// running" and cold-starts a stateless server through systemd
/// ([[crates/scribe-client/src/server_lifecycle.rs#connect_or_start_server]]),
/// so any window at all is long enough to lose every session the successor is
/// carrying. `rename` is atomic: a concurrent `connect` reaches either the old
/// server or this one, never nothing.
fn bind_over(socket_path: &Path) -> Result<UnixListener, ScribeError> {
    let staging = staging_socket_path(socket_path);
    // A staging file survives only a successor that died between bind and
    // rename; its inode is unreachable either way, so clear it unconditionally.
    drop(std::fs::remove_file(&staging));

    let listener = try_bind(&staging)?;
    if let Err(e) = std::fs::rename(&staging, socket_path) {
        drop(std::fs::remove_file(&staging));
        return Err(ScribeError::Io { source: e });
    }
    Ok(listener)
}

/// Fixed sibling path used to bind before renaming over the live socket. The
/// old server processes one handoff peer through ACK at a time, so only that
/// receiver can reach this path; a fixed name also lets it clear a staging
/// socket left by a receiver that died before rename.
fn staging_socket_path(socket_path: &Path) -> std::path::PathBuf {
    let mut name = socket_path.file_name().unwrap_or_default().to_os_string();
    name.push(".upgrade");
    socket_path.with_file_name(name)
}

/// Bind the Unix socket and set file permissions to 0o600 (defense-in-depth).
fn try_bind(socket_path: &Path) -> Result<UnixListener, ScribeError> {
    let listener = UnixListener::bind(socket_path).map_err(|e| ScribeError::Io { source: e })?;
    set_socket_permissions(socket_path);
    Ok(listener)
}

/// Set socket file permissions to owner-only (defense-in-depth alongside
/// `SO_PEERCRED` UID verification and the 0o700 parent directory).
fn set_socket_permissions(socket_path: &Path) {
    if let Err(e) = std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600)) {
        warn!(?socket_path, "failed to set socket permissions: {e}");
    }
}

/// Verify the connecting peer has the same UID as this server process.
fn verify_peer_uid(stream: &tokio::net::UnixStream) -> bool {
    let cred: UCred = match stream.peer_cred() {
        Ok(c) => c,
        Err(e) => {
            warn!("failed to get peer credentials, rejecting: {e}");
            return false;
        }
    };

    let expected = current_uid();
    if cred.uid() != expected {
        warn!(peer_uid = cred.uid(), expected, "rejected connection from different UID");
        return false;
    }
    true
}

/// Per-client connection handler for the local Unix socket. Splits the stream
/// and drives the shared [`serve_connection`] core (`Hello`/`Welcome` handshake
/// then message dispatch). Local connections carry no remote context.
///
/// The write half goes to a bounded output queue with its own drain task, the
/// same interposition remote connections use: a SIGSTOP'd or slow local client
/// fills its queue instead of back-pressuring whichever `pty_reader_task` is
/// fanning out to it, so the shared `Term` — and every other session — keeps
/// running.
async fn handle_client(
    stream: tokio::net::UnixStream,
    server: IpcServerState,
    mut slot: LocalSlot,
) {
    let (reader, write_half) = tokio::io::split(stream);
    let (sink, drain_task) = spawn_output_queue(write_half, Arc::clone(&server.live_sessions));
    let writer: SharedWriter = Arc::new(ClientSink::new(sink.clone()));
    serve_connection(reader, writer, server, None, Some(&mut slot)).await;
    // Flush whatever is still queued, stop the drain task, close the socket.
    shutdown_output_queue(&sink, drain_task).await;
}

/// Drive the post-handshake per-connection protocol over any framed stream —
/// shared verbatim by the local Unix-socket path and both remote transports.
/// `remote` is `Some` only for accepted remote connections: it gates the
/// transient no-Hello actions off (they are local-socket only) and carries the
/// device's name for the accepted/disconnect audit lines. Local connections
/// (`None`) behave exactly as before.
///
/// `local` is the mirror image: `Some` only for local Unix-socket connections,
/// carrying the admission slot whose pending permit the first frame exchanges for
/// a client or transient one (spec 017 US5-5). Remote connections pass `None` —
/// their caps are charged by their own transport's accept path.
async fn serve_connection<R>(
    mut reader: R,
    writer: SharedWriter,
    server: IpcServerState,
    remote: Option<RemoteContext>,
    local: Option<&mut LocalSlot>,
) where
    R: tokio::io::AsyncRead + Unpin,
{
    // Feature 013: split the remote context into the display identity (kept for
    // the accepted/disconnect audit lines) and the sever signal (moved into the
    // read paths so a disable can drop this connection out of its loop). Local
    // Unix-socket connections carry neither.
    let (remote_identity, mut sever_rx) = match remote {
        Some(ctx) => {
            (Some(RemoteIdentity { node_name: ctx.node_name, audit: ctx.audit }), Some(ctx.sever))
        }
        None => (None, None),
    };

    // The connection's controller identity — `Local` for the Unix socket,
    // `Remote { device }` for an approved remote device. Threaded
    // into the claim path so a takeover can name the new controller and the window
    // list can surface who holds each window (FR-007, FR-009b).
    let controller = remote_identity.as_ref().map_or(ControllerIdentity::Local, |id| {
        ControllerIdentity::Remote { device_name: id.node_name.clone() }
    });

    let conn = ConnState { server: &server, writer: &writer };

    // Heap-allocated rather than inlined: the establish path carries the whole
    // pre-`Hello` first-frame dispatch, and this call sits inside the long
    // `serve_connection` future, which has to stay under the workspace's
    // future-size budget.
    let Some(window_id) =
        Box::pin(establish_client_window(&mut reader, conn, &controller, sever_rx.as_mut(), local))
            .await
    else {
        // A bare pre-Hello close, a refused admission slot, or remote access was
        // disabled before Hello arrived (T023). No window was claimed, so close.
        if remote_identity.is_some() {
            debug!("remote connection closed before establishing a window");
        }
        return;
    };

    if let Some(id) = &remote_identity {
        // contracts/settings-and-config.md, the same fields on both transports.
        info!(
            target: REMOTE_AUDIT_TARGET,
            "{}: accepted device={} id={} window={window_id}",
            id.audit.transport.audit(),
            id.node_name,
            id.audit.device_id_short
        );
    }

    let exit = Box::pin(run_client_message_loop(&mut reader, window_id, conn, sever_rx)).await;
    finish_served_connection(exit, window_id, conn, remote_identity.as_ref()).await;
}

/// Record a connection's renderer capability on its lock-free output-queue
/// handle and return the subset it is told it has.
///
/// The handle rather than the connection mutex, because the image fan-out runs
/// inside the per-session sink lock where nothing may await.
///
/// What is recorded is what the renderer advertised, not what the master
/// switch allows at this moment: the switch is applied each time the
/// capability is read. A connection made while images were off, as every one
/// is on the config fallback, therefore latches and receives images as soon
/// as the switch is turned on, without reconnecting.
// @lat: [[terminal-images#Terminal Images#Image Master Switch]]
fn record_image_capabilities(
    writer: &SharedWriter,
    advertised: TerminalImageCapabilities,
) -> TerminalImageCapabilities {
    record_image_capabilities_under(writer, advertised, images_master_enabled())
}

/// [`record_image_capabilities`] under an explicit master switch: record what
/// was advertised, answer with what that switch allows.
fn record_image_capabilities_under(
    writer: &SharedWriter,
    advertised: TerminalImageCapabilities,
    master_enabled: bool,
) -> TerminalImageCapabilities {
    writer.queue().set_image_capabilities(advertised);
    writer.queue().image_capabilities_under(master_enabled)
}

/// Tear a served connection down after its message loop returns: on a sever, send
/// the best-effort final `RemoteDisconnect` (T023); always run the detach cleanup
/// (window ownership released, owning sessions untouched); then, for a remote
/// connection, log the per-connection `disconnect` audit line — but only for a
/// genuine peer disconnect, since a sever is covered by the single bulk `severed`
/// line emitted on disable.
async fn finish_served_connection(
    exit: LoopExit,
    window_id: WindowId,
    conn: ConnState<'_>,
    remote_identity: Option<&RemoteIdentity>,
) {
    let severed = matches!(exit, LoopExit::Severed);
    if severed {
        send_remote_disconnect(conn.writer, LanRefusal::Disabled);
    }

    detach_client_window(window_id, conn.server, conn.writer, severed).await;

    if let (Some(id), LoopExit::Disconnected) = (remote_identity, exit) {
        info!(
            target: REMOTE_AUDIT_TARGET,
            "{}: disconnect device={} window={window_id}",
            id.audit.transport.audit(),
            id.node_name
        );
    }
}

/// Complete a `Hello` first frame: charge the connection's client slot, record
/// the renderer capability it advertised, and register its window claim.
///
/// `hello` is always [`ClientMessage::Hello`]; any other frame is refused
/// without touching the admission pool.
async fn claim_hello_window(
    hello: ClientMessage,
    conn: ConnState<'_>,
    controller: &ControllerIdentity,
    local: Option<&mut LocalSlot>,
) -> Option<WindowId> {
    let caps = ConnectionCaps::from_hello(&hello);
    let ClientMessage::Hello {
        window_id,
        takeover,
        join_window,
        terminal_images,
        protocol_generation,
        ..
    } = hello
    else {
        return None;
    };
    info!(client_generation = ?protocol_generation, "Hello: client protocol generation");
    // Long-lived: exchange the pending permit for one of the 32 client slots.
    // A full pool closes the connection, exactly as the pre-017 accept-time
    // rejection did — minus the accept.
    if !claim_local_slot(local, LocalSlotKind::Client) {
        return None;
    }
    // Before the capability is read and the `Welcome` is built, so both
    // describe the config this connection will actually be served under.
    let is_remote = matches!(controller, ControllerIdentity::Remote { .. });
    retry_config_on_fallback(conn.server, is_remote).await;
    conn.writer.queue().set_caps(caps);
    let claim = HelloClaim {
        requested_window_id: window_id,
        intent: if takeover {
            ClaimIntent::Takeover
        } else if join_window {
            ClaimIntent::Join
        } else {
            ClaimIntent::Plain
        },
        controller,
        terminal_images: record_image_capabilities(conn.writer, terminal_images),
    };
    // A concurrent workspace move also emits SessionList. Keep it behind
    // the initial CI replay, the same as this connection's own ListSessions.
    let gate = if caps.has(Cap::CiRunBar) {
        Some(conn.server.workspace_transfers.lock().await)
    } else {
        None
    };
    let assigned = handle_client_hello(claim, conn.server, conn.writer).await;
    drop(gate);
    // A shared join must not invalidate the other desktops' input epochs.
    let exclusive = connection_may_attach(&conn.server.window_shares, assigned, conn.writer).await
        == Some(scribe_config::SharingMode::SingleController);
    if exclusive {
        mobile_control::desktop_attached(conn.server, assigned).await;
    }
    Some(assigned)
}

async fn establish_client_window<R>(
    reader: &mut R,
    conn: ConnState<'_>,
    controller: &ControllerIdentity,
    mut sever_rx: Option<&mut tokio::sync::oneshot::Receiver<()>>,
    mut local: Option<&mut LocalSlot>,
) -> Option<WindowId>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let is_remote = matches!(controller, ControllerIdentity::Remote { .. });
    // Remote connections keep their long idle backstop; a local connection gets
    // the tight pre-Hello bound (spec 017 US5-5) because it is still holding a
    // pending admission permit and every local caller writes immediately.
    let first_frame_timeout =
        if is_remote { REMOTE_IDLE_READ_TIMEOUT } else { LOCAL_PRE_HELLO_TIMEOUT };
    loop {
        // Race each pre-Hello read against the sever signal so a disable (T023)
        // closes a remote connection even before it claims a window; the read also
        // carries the pre-Hello read bound so an abandoned dialer frees its slot.
        // Local connections pass no sever channel, so that arm never fires there.
        let first = tokio::select! {
            biased;
            () = await_sever(sever_rx.as_deref_mut()) => {
                debug!("remote access disabled before Hello; closing");
                return None;
            }
            read = read_client_frame(reader, Some(first_frame_timeout)) => read,
        };
        let Some(first) = first else {
            debug!(is_remote, "connection idle before Hello; closing");
            return None;
        };
        match first {
            Ok(Frame::Message(hello @ ClientMessage::Hello { .. })) => {
                return claim_hello_window(hello, conn, controller, local.as_deref_mut()).await;
            }
            // A Pi session's mirror stream: long-lived like a client, so it is
            // charged to the client pool, but it registers no window. Local
            // only, like every other non-`Hello` first frame.
            Ok(Frame::Message(ClientMessage::MirrorStreamAttach { session_id })) if !is_remote => {
                if !claim_local_slot(local.as_deref_mut(), LocalSlotKind::Client) {
                    return None;
                }
                Box::pin(crate::mirror_stream::serve(reader, conn.server, conn.writer, session_id))
                    .await;
                return None;
            }
            // Feature 013 (fix 5): the picker's window-probe. An ALREADY-authorized
            // remote connection may enumerate this machine's windows read-only
            // BEFORE `Hello`; reply with `WindowList` and keep reading (the probe
            // then closes, or — tolerated — a `Hello` follows on the same link). No
            // window is registered by a bare `ListWindows`. Every OTHER non-Hello
            // first frame still closes (transient no-Hello actions stay local-only).
            Ok(Frame::Message(ClientMessage::ListWindows)) if is_remote => {
                handle_list_windows(
                    &conn.server.window_shares,
                    &conn.server.workspace_manager,
                    conn.writer,
                )
                .await;
                // Fall through to the next loop iteration to read the next frame.
            }
            // Remote (TCP) connections: any other first frame after the accepted
            // handshake MUST be `Hello`. Transient no-Hello actions (update checks,
            // hook events, `ListRemotePeers`) and legacy no-Hello claims are
            // local-socket only per contracts/remote-protocol.md, so refuse by
            // closing.
            Ok(Frame::Message(other)) if is_remote => {
                debug!(
                    ?other,
                    "remote connection sent an unexpected non-Hello first frame; closing"
                );
                return None;
            }
            Ok(Frame::Message(msg)) if needs_established_window(&msg) => {
                debug!("session control requires an established window connection");
                return None;
            }
            Ok(Frame::Message(msg)) => {
                // Charge the connection to the pool its first frame classifies it
                // into BEFORE any work is dispatched, so a hook burst is bounded
                // by its own semaphore instead of the client slots (US5-5).
                let kind = if is_transient_first_frame(&msg) {
                    LocalSlotKind::Transient
                } else {
                    LocalSlotKind::Client
                };
                if !claim_local_slot(local.as_deref_mut(), kind) {
                    return None;
                }
                return Box::pin(establish_local_first_frame(msg, conn.server, conn.writer)).await;
            }
            Err(ScribeError::Io { .. }) => {
                debug!("client disconnected before Hello");
                return None;
            }
            Ok(Frame::Undecodable(frame)) => {
                // `read_frame` consumed the complete length-prefixed payload
                // before decoding it, so the stream is still aligned. Keep
                // waiting for a valid first message on the next frame.
                warn!("skipping undecodable client frame before Hello: {}", frame.source);
            }
            Err(e) => {
                // A framing/size failure can leave bytes from the declared frame
                // unread. Continuing could interpret payload bytes as a prefix.
                warn!("failed to read Hello frame; closing connection: {e}");
                return None;
            }
        }
    }
}

/// Move a classified local connection into its established admission pool,
/// logging a refusal. Remote connections pass `None` and are always admitted
/// here: their caps were charged by their own transport's accept path.
fn claim_local_slot(slot: Option<&mut LocalSlot>, kind: LocalSlotKind) -> bool {
    let Some(slot) = slot else {
        return true;
    };
    if slot.claim(kind) {
        return true;
    }
    match kind {
        LocalSlotKind::Client => {
            warn!("connection limit ({MAX_CONNECTIONS}) reached, rejecting client");
        }
        LocalSlotKind::Transient => {
            warn!("transient limit ({MAX_TRANSIENT_CONNECTIONS}) reached, dropping action");
        }
    }
    false
}

/// Session-control and protected-paste frames act on a registered window, so
/// they can never be a connection's first frame.
fn needs_established_window(msg: &ClientMessage) -> bool {
    first_frame(msg) == FirstFrame::NeedsWindow
}

/// Whether a local non-`Hello` first frame is a one-shot transient action — one
/// that answers at most one frame, registers no window, and closes — and so
/// belongs to the [`MAX_TRANSIENT_CONNECTIONS`] pool rather than the client pool.
/// [`first_frame`] classes every frame; these are the ones
/// [`establish_local_first_frame`] and [`establish_local_lan_first_frame`]
/// answer with `None`. A legacy no-`Hello` claim registers a window and must
/// hold a client slot.
fn is_transient_first_frame(msg: &ClientMessage) -> bool {
    first_frame(msg) == FirstFrame::Transient
}

/// Read the next client frame under an optional read bound. Remote (TCP)
/// connections carry [`REMOTE_IDLE_READ_TIMEOUT`] on every read so an abandoned
/// peer's scarce slot is reclaimed; a local connection carries
/// [`LOCAL_PRE_HELLO_TIMEOUT`] on its first frame only and reads untimed
/// (`None`) afterward, since an idle window is legitimate. Returns `None` when
/// the bound expires — the caller treats that as a disconnect.
async fn read_client_frame<R>(
    reader: &mut R,
    idle_timeout: Option<std::time::Duration>,
) -> Option<Result<Frame<ClientMessage>, ScribeError>>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let read = read_frame::<ClientMessage, _>(reader);
    let Some(limit) = idle_timeout else {
        return Some(read.await);
    };
    tokio::time::timeout(limit, read).await.ok()
}

/// Handle a non-`Hello` first frame on the LOCAL Unix socket: the transient
/// no-Hello actions (update checks, hook events) that never register a window,
/// or a legacy client whose first message is not a `Hello`. All are local-socket
/// only — the remote path refuses them in [`establish_client_window`]. Split out
/// so the establish path stays under the cognitive-complexity budget.
async fn establish_local_first_frame(
    msg: ClientMessage,
    server: &IpcServerState,
    writer: &SharedWriter,
) -> Option<WindowId> {
    match msg {
        ClientMessage::ListWindows => {
            handle_list_windows(&server.window_shares, &server.workspace_manager, writer).await;
            None
        }
        ClientMessage::DispatchAction { window_id, action } => {
            handle_transient_dispatch_action(
                window_id,
                action,
                &server.window_shares,
                &server.workspace_manager,
                writer,
            )
            .await;
            None
        }
        ClientMessage::AgentRequest(request) => {
            handle_transient_agent_request(server, writer, &request).await;
            None
        }
        ClientMessage::CheckForUpdates => {
            // Transient action: the caller (e.g. the standalone settings
            // window) does not want a registered window. Run the check, send
            // back a single result, and let the connection close without ever
            // entering `connected_clients`.
            handle_transient_check_for_updates(server, writer).await;
            None
        }
        ClientMessage::ListReleases => {
            // Same transient-action shape as `CheckForUpdates`: settings
            // window opens a fresh socket, sends `ListReleases`, reads one
            // `ReleaseList` reply, closes. No window registration required.
            handle_transient_list_releases(server, writer).await;
            None
        }
        ClientMessage::TriggerUpdate => {
            // Transient install kick-off from the standalone settings
            // window. The updater's single-slot trigger channel collapses
            // duplicate requests, so it is safe even if an in-client
            // overlay is already mid-install. No reply frame.
            handle_transient_trigger_update(server);
            None
        }
        ClientMessage::HookEvent(event) => {
            // Transient one-shot: scribe-hook-helper sends one HookEvent,
            // server dispatches, connection closes. No Welcome, no reply.
            // See specs/003-ai-hook-channel/contracts/wire-protocol.md.
            hook_ingress::handle(server, event).await;
            None
        }
        ClientMessage::ListRemotePeers => {
            // Feature 013 transient local-only action (contracts/remote-protocol
            // Local helper messages): enumerate the machines on this one's
            // tailnet for the connect picker, reply once, close. Local-
            // socket only by construction — remote (TCP) connections never reach
            // here because a non-Hello first frame is refused in
            // `establish_client_window`, satisfying "refused over TCP" (a remote
            // peer has no business enumerating a third machine's tailnet view).
            handle_transient_list_remote_peers(writer).await;
            None
        }
        ClientMessage::GetRemoteEnv => {
            // Feature 013 transient local-only action: report whether
            // Tailscale is detected for the Settings → Remote section, reply
            // once, close. Local-socket only by
            // the same construction as `ListRemotePeers` — a non-Hello first
            // frame is refused over TCP in `establish_client_window`, so a remote
            // peer cannot read a third machine's tailnet identity.
            handle_transient_get_remote_env(writer).await;
            None
        }
        ClientMessage::EnvPreflight => {
            // Transient keystore probe from the standalone settings window:
            // one `EnvPreflightResult`, then close. Without this arm the
            // frame fell through to the legacy no-`Hello` claim and
            // registered a window that did not exist for the probe's length.
            handle_env_preflight(writer).await;
            None
        }
        // Feature 014 LAN local-only transient first frames (and the legacy
        // no-`Hello` claim) are dispatched in a sibling to keep each function under
        // the cognitive-complexity budget; they remain local-socket only by the
        // same `establish_client_window` construction.
        other => establish_local_lan_first_frame(other, server, writer).await,
    }
}

/// Feature 014 LAN-surface local-only transient first frames — the LAN analog of
/// the update/tailnet arms in [`establish_local_first_frame`], split into a sibling
/// so each stays under the cognitive-complexity budget. Every arm here is
/// local-socket only by the SAME construction as [`establish_local_first_frame`]:
/// the remote path refuses a non-`Hello` first frame in [`establish_client_window`]
/// and never reaches this dispatch, so no remote peer can enumerate a third
/// machine's LAN view or read/exfiltrate its device identity. A frame that is none
/// of these registers a window through [`handle_legacy_client`] only when
/// [`first_frame`] classes it as a legacy no-`Hello` claim.
async fn establish_local_lan_first_frame(
    msg: ClientMessage,
    server: &IpcServerState,
    writer: &SharedWriter,
) -> Option<WindowId> {
    match msg {
        ClientMessage::ListLanPeers => {
            // Feature 014 T013 transient local-only action (contracts/lan-protocol
            // Local-only helper messages): enumerate this machine's own mDNS-
            // discovered LAN peers for the connect picker, reply once, close.
            // Local-socket only by the same construction as `ListRemotePeers` — a
            // non-Hello first frame is refused over any remote transport in
            // `establish_client_window`, so a remote peer cannot read a third
            // machine's LAN discovery view.
            handle_transient_list_lan_peers(server, writer).await;
            None
        }
        ClientMessage::GetLanEnv => {
            // Feature 014 transient local-only action (the LAN analog of
            // `GetRemoteEnv`): report this machine's OWN device fingerprint and
            // whether its current network can be trusted for the Settings → Remote
            // "Local network" section, reply once, close. Read-only — it never
            // generates the device identity (that happens on first LAN enable). Local-
            // socket only by the same construction as `ListLanPeers` — a non-Hello
            // first frame is refused over any remote transport in
            // `establish_client_window`, so a remote peer cannot read a third
            // machine's own identity fingerprint.
            handle_transient_get_lan_env(writer).await;
            None
        }
        ClientMessage::GetLanDialIdentity => {
            // Feature 014 (LAN dial-identity fix) transient local-only action: hand
            // this machine's OWN device identity (cert + sealed key) to a co-located
            // connecting `scribe-client` so the dialer never reads the OS keyring
            // from a different binary — on macOS the legacy SecKeychain per-item ACL
            // trusts only the creating binary (scribe-server), so a cross-binary key
            // read is denied. The server stays the SOLE keychain accessor; reply
            // once, close. Local-socket only by the same construction as `GetLanEnv`
            // — a non-Hello first frame is refused over any remote transport in
            // `establish_client_window`, so a remote peer can never exfiltrate this
            // machine's private device key.
            handle_transient_get_lan_dial_identity(writer).await;
            None
        }
        ClientMessage::ListTrustedNetworks => {
            // Feature 014 T021 transient local-only action (contracts/lan-protocol
            // Local-only helper messages): report this machine's trusted networks
            // and whether its current network is trusted, reply once, close. Local-
            // socket only by the same construction as `ListLanPeers` — a non-Hello
            // first frame is refused over any remote transport in
            // `establish_client_window`.
            handle_transient_list_trusted_networks(server, writer).await;
            None
        }
        ClientMessage::AddCurrentNetworkTrusted => {
            // Feature 014 T021 transient local-only mutation: trust the network this
            // machine is currently on, then poke the supervisor so the enabled LAN
            // transport can activate on the now-trusted network. Fire-and-forget —
            // no reply frame (the settings UI re-queries the list/env afterward).
            // Local-socket only by the same construction as `ListLanPeers`.
            handle_transient_add_current_network(server).await;
            None
        }
        ClientMessage::RemoveTrustedNetwork { id } => {
            // Feature 014 T021 transient local-only mutation: remove a trusted
            // network by id, then poke the supervisor so removing the CURRENT
            // network takes the LAN surface dormant promptly (FR-018). Fire-and-
            // forget — no reply frame. Local-socket only by the same construction
            // as `ListLanPeers`.
            handle_transient_remove_trusted_network(server, id).await;
            None
        }
        ClientMessage::ListTrustedDevices => {
            // Feature 014 T027 transient local-only action (contracts/lan-protocol
            // Local-only helper messages): list this machine's approved LAN devices
            // for the Settings → Remote "Local network" section, reply once, close.
            // Local-socket only by the same construction as `ListLanPeers` — a
            // non-Hello first frame is refused over any remote transport in
            // `establish_client_window`, so a remote peer cannot read a third
            // machine's trusted-device store.
            handle_transient_list_trusted_devices(server, writer).await;
            None
        }
        ClientMessage::RevokeTrustedDevice { device_id } => {
            // Feature 014 T027 transient local-only mutation: revoke a trusted LAN
            // device by its hex `device_id`, removing the pin and severing only that
            // device's live LAN connection so it must re-approve next time (FR-010).
            // Fire-and-forget — no reply frame (the settings UI refreshes the list
            // afterward). Local-socket only by the same construction as
            // `ListLanPeers`.
            handle_transient_revoke_trusted_device(server, device_id).await;
            None
        }
        ClientMessage::ConfigReloaded => {
            // A one-shot request to re-read `config.toml`: no reply frame and
            // no window. As a legacy claim it registered a window for this
            // connection, and closing it with no terminal window open looked
            // like the last client leaving, which quits the settings window.
            // Local-socket only by the same construction as `ListLanPeers`: a
            // peer cannot make this machine re-read its file.
            Box::pin(handle_config_reloaded(server)).await;
            None
        }
        other => match first_frame(&other) {
            FirstFrame::LegacyClaim => Some(handle_legacy_client(other, server, writer).await),
            // `establish_client_window` serves or refuses the first three, and
            // every transient frame has an arm here or in the caller. None of
            // them registers a window by falling through.
            FirstFrame::Hello
            | FirstFrame::MirrorStream
            | FirstFrame::Transient
            | FirstFrame::NeedsWindow => {
                debug!(?other, "ignored a first frame that is not a legacy claim");
                None
            }
        },
    }
}

async fn handle_transient_check_for_updates(server: &IpcServerState, writer: &SharedWriter) {
    info!("transient client requested manual update check");
    let state = server.updater_handle.request_check().await;
    send_message(writer, &ServerMessage::UpdateCheckResult { state }).await;
}

fn handle_transient_trigger_update(server: &IpcServerState) {
    info!("transient client triggered update");
    server.updater_handle.trigger();
}

async fn handle_transient_list_releases(server: &IpcServerState, writer: &SharedWriter) {
    info!("transient client requested release list");
    let state =
        crate::releases::handle_list_releases(&server.release_catalog, &server.release_fetcher)
            .await;
    send_message(writer, &ServerMessage::ReleaseList { state }).await;
}

/// Feature 013: serve a transient `ListRemotePeers` — the machines on this
/// one's tailnet for the connect picker, resolved from `LocalAPI` status. Any `LocalAPI` failure yields an empty list (the picker falls back to
/// manual host entry); the server never blocks local serving on tailscaled.
/// Offline peers are kept with `online = false` so the picker can grey them.
async fn handle_transient_list_remote_peers(writer: &SharedWriter) {
    info!("transient client requested remote peer list");
    let peers = match crate::tailnet::fetch_status().await {
        Ok(status) => status
            .peers
            .into_iter()
            .map(|peer| RemotePeerInfo {
                name: peer.name,
                addr: peer.addr.to_string(),
                online: peer.online,
            })
            .collect(),
        Err(e) => {
            debug!("remote peer list unavailable: {e}");
            Vec::new()
        }
    };
    send_message(writer, &ServerMessage::RemotePeerList { peers }).await;
}

/// Feature 014 T013: serve a transient `ListLanPeers` — this machine's own
/// `mDNS`-discovered LAN peers for the connect picker, read from the supervisor's
/// live discovery view published on the shared [`RemoteControl`]. Empty while the
/// LAN transport is dormant or off (nothing is being browsed), so the picker
/// falls back to manual `host:port` entry — mirroring the tailnet
/// [`handle_transient_list_remote_peers`] empty-on-unavailable behavior. Never
/// blocks local serving on discovery.
async fn handle_transient_list_lan_peers(server: &IpcServerState, writer: &SharedWriter) {
    info!("transient client requested LAN peer list");
    let peers = server.remote_control.lan_peers();
    send_message(writer, &ServerMessage::LanPeerList { peers }).await;
}

/// Feature 014 T021: serve a transient `ListTrustedNetworks` — this machine's
/// trusted networks plus whether its CURRENT network is trusted, read from the
/// shared trusted-networks store on the [`RemoteControl`] (the same store the
/// supervisor's `apply_lan` gate reads). Local-socket
/// only by construction — a non-`Hello` first frame is refused over any remote
/// transport in `establish_client_window`, so a remote peer cannot read a third
/// machine's trust state. Replies once and closes.
async fn handle_transient_list_trusted_networks(server: &IpcServerState, writer: &SharedWriter) {
    info!("transient client requested trusted network list");
    let (networks, current_trusted) = server.remote_control.trusted_networks_snapshot().await;
    send_message(writer, &ServerMessage::TrustedNetworkList { networks, current_trusted }).await;
}

/// Feature 014 T021: serve a transient `AddCurrentNetworkTrusted` — trust the
/// network this machine is currently on and poke the supervisor so the enabled
/// LAN transport can activate on the now-trusted network. Fire-and-forget: no
/// reply frame (the settings UI re-issues the list/env queries afterward); a
/// failure (an unidentifiable network) is logged server-side and pre-empted by
/// the disabled "Add current network" control. Local-socket only by construction.
async fn handle_transient_add_current_network(server: &IpcServerState) {
    info!("transient client requested to trust the current network");
    reload_config_for_settings_request(server).await;
    server.remote_control.add_current_trusted_network().await;
}

/// Re-read `config.toml` on behalf of a settings-window request that pokes
/// the remote-control supervisor.
///
/// The supervisor reconciles against the config the server last applied, and
/// only a terminal window's reload path sends `ConfigReloaded`: the settings
/// process saves the file and sends nothing. So a `[remote]` edit made with no
/// terminal window open reaches the server only through the trusted-network
/// requests that same window sends, and the poke they end in has to find the
/// file as saved. Local-socket only, like the requests themselves.
// @lat: [[server#Configuration#Current config]]
async fn reload_config_for_settings_request(server: &IpcServerState) {
    Box::pin(handle_config_reloaded(server)).await;
}

/// Feature 014 T021: serve a transient `RemoveTrustedNetwork` — remove a trusted
/// network by id and poke the supervisor so removing the CURRENT network takes
/// the LAN surface dormant promptly (tear the listener down, `mDNS` goodbye, sever
/// only LAN connections; FR-018). Fire-and-forget: no reply frame (the settings
/// UI refreshes the list afterward). Local-socket only by construction.
async fn handle_transient_remove_trusted_network(server: &IpcServerState, id: String) {
    info!("transient client requested to remove a trusted network");
    reload_config_for_settings_request(server).await;
    server.remote_control.remove_trusted_network(id).await;
}

/// Feature 014 T027: serve a transient `ListTrustedDevices` — this machine's
/// approved LAN devices for the Settings "Local network" trusted-devices list,
/// read from the shared trusted-device pin store on the [`RemoteControl`] (the
/// same store the accept path's approval gate writes and the revoke handler
/// removes from). Local-socket only by construction — a non-`Hello` first frame
/// is refused over any remote transport in `establish_client_window`, so a remote
/// peer cannot read a third machine's trust state. Replies once and closes.
async fn handle_transient_list_trusted_devices(server: &IpcServerState, writer: &SharedWriter) {
    info!("transient client requested trusted device list");
    let devices = server.remote_control.list_trusted_devices();
    send_message(writer, &ServerMessage::TrustedDeviceList { devices }).await;
}

/// Feature 014 T027: serve a transient `RevokeTrustedDevice` — remove the pin for
/// a trusted LAN device and sever ONLY that device's live LAN connection via the
/// T009 `device_id -> connection-id` index, so it loses control at once and must
/// re-approve on its next attempt (FR-010, SC-006). Fire-and-forget: no reply
/// frame (the settings UI refreshes the list afterward). Local-socket only by
/// construction.
async fn handle_transient_revoke_trusted_device(server: &IpcServerState, device_id: String) {
    info!("transient client requested to revoke a trusted device");
    server.remote_control.revoke_trusted_device(device_id).await;
}

/// Feature 013: serve a transient `GetRemoteEnv` — whether Tailscale is
/// detected at all, for the Settings → Remote section. Resolved from `LocalAPI`
/// status. Any `LocalAPI` failure fails closed to `tailscale_detected: false`
/// (FR-015), which drives the passive "Tailscale not detected" notice; the
/// server never blocks local serving on tailscaled.
async fn handle_transient_get_remote_env(writer: &SharedWriter) {
    info!("transient client requested remote env");
    let tailscale_detected = match crate::tailnet::fetch_status().await {
        Ok(_) => true,
        Err(e) => {
            debug!("remote env unavailable: {e}");
            false
        }
    };
    send_message(writer, &ServerMessage::RemoteEnv { tailscale_detected }).await;
}

/// Feature 014: serve a transient `GetLanEnv` — this machine's OWN LAN identity
/// fingerprint (Device ID hex + words, both `None` until the identity is
/// generated on first LAN enable) plus whether the current network can be
/// fingerprinted as a trusted network, for the Settings → Remote "Local network"
/// section (FR-006, contracts/settings-and-config.md). READ-ONLY: it never mints
/// the device identity — merely opening Settings must not create a key. Any local
/// error (keyring unavailable, unidentifiable network) fails closed to identity
/// `None` / not-addable so the settings window always renders one shape and never
/// blocks. Local-socket only by the same construction as `GetRemoteEnv` — a
/// non-`Hello` first frame is refused over any remote transport in
/// `establish_client_window`, so a remote peer cannot read a third machine's own
/// identity fingerprint. Replies once and closes.
async fn handle_transient_get_lan_env(writer: &SharedWriter) {
    info!("transient client requested LAN env");
    let (device_id_hex, fingerprint_words) = match crate::lan::identity::own_fingerprint().await {
        Ok(Some(fingerprint)) => {
            (Some(fingerprint.device_id_hex), Some(fingerprint.fingerprint_words))
        }
        Ok(None) => (None, None),
        Err(error) => {
            debug!(%error, "own LAN fingerprint unavailable; reporting none");
            (None, None)
        }
    };
    // The `netdev` interface read is blocking, so resolve current-network
    // addability off the async runtime. An unidentifiable network yields a short
    // user-facing reason for the disabled "Add current network" control.
    let (current_network_addable, current_network_reason) =
        match tokio::task::spawn_blocking(network::current_network_fingerprint).await {
            Ok(Ok(_fingerprint)) => (true, None),
            Ok(Err(error)) => (false, Some(lan_network_addable_reason(error))),
            Err(join_error) => {
                debug!(%join_error, "LAN network-fingerprint task panicked; reporting not addable");
                (false, None)
            }
        };
    send_message(
        writer,
        &ServerMessage::LanEnv {
            device_id_hex,
            fingerprint_words,
            current_network_addable,
            current_network_reason,
        },
    )
    .await;
}

/// Feature 014 (LAN dial-identity fix): serve a transient `GetLanDialIdentity` —
/// hand this machine's OWN device identity (public certificate DER + sealed
/// `PKCS#8` private-key DER) to a co-located connecting `scribe-client` so the
/// dialer can build its mutual-TLS identity WITHOUT reading the OS keyring from a
/// different binary. The server is the SOLE keychain accessor: on macOS the sealed
/// device key's legacy `SecKeychain` per-item ACL trusts only the creating binary,
/// so a cross-binary read is denied (errSecInteractionNotAllowed) with no usable
/// prompt. Unlike the read-only `GetLanEnv`, this MINTS the identity on first use
/// (`load_or_generate`), matching the owning side, so a first-ever dial from a
/// fresh install still presents a stable key. Fails closed on any keyring /
/// state-dir error to `available = false` with empty DER so the client aborts the
/// dial. The reply carries PRIVATE key material and is local-socket only by the
/// same construction as `GetLanEnv` — a non-`Hello` first frame is refused over any
/// remote transport in `establish_client_window`, so it never crosses a remote
/// link. Replies once and closes.
async fn handle_transient_get_lan_dial_identity(writer: &SharedWriter) {
    info!("transient client requested LAN dial identity");
    let reply = match crate::lan::identity::load_or_generate().await {
        Ok(identity) => ServerMessage::LanDialIdentity {
            available: true,
            cert_der: identity.cert_der().as_ref().to_vec(),
            private_key_pkcs8_der: identity.private_key_pkcs8_der(),
        },
        Err(error) => {
            debug!(%error, "LAN dial identity unavailable; failing closed");
            ServerMessage::LanDialIdentity {
                available: false,
                cert_der: Vec::new(),
                private_key_pkcs8_der: Vec::new(),
            }
        }
    };
    send_message(writer, &reply).await;
}

/// Short, user-facing note for the disabled "Add current network" control when
/// the current network cannot be fingerprinted as a trusted network — one concise
/// sentence per fail-closed [`network::NetworkFingerprintError`]
/// (contracts/settings-and-config.md). The settings webview falls back to a
/// generic note if this is ever absent, so the copy stays a best-effort hint.
fn lan_network_addable_reason(error: network::NetworkFingerprintError) -> String {
    match error {
        network::NetworkFingerprintError::NoDefaultRoute => {
            "This machine isn't connected to a local network, so it can't be trusted."
        }
        network::NetworkFingerprintError::ZeroGatewayMac => {
            "This network's router can't be identified yet — reconnect, then try again."
        }
        network::NetworkFingerprintError::VpnOnly => {
            "Only a VPN or tunnel is active, not a physical local network, so it can't be trusted."
        }
        network::NetworkFingerprintError::NoUsableSubnet => {
            "This network has no usable local subnet, so it can't be trusted."
        }
    }
    .to_owned()
}

/// The connection-level inputs a `Hello` carries into the feature-013 claim
/// path. Bundled into one value so the handler stays under Clippy's argument
/// threshold and the claim intent travels as a unit. The capability bits of the
/// same `Hello` are already on the connection's writer ([`ClientSink::caps`]).
struct HelloClaim<'a> {
    requested_window_id: Option<WindowId>,
    /// Explicit claim action, if any.
    intent: ClaimIntent,
    /// Spec 020: the image subset this connection may actually render, already
    /// intersected with Scribe's v1 support and the master switch.
    terminal_images: TerminalImageCapabilities,
    /// This connection's controller identity (local vs remote peer).
    controller: &'a ControllerIdentity,
}

fn welcome_message(
    (window_id, other_windows, participant_id): (WindowId, Vec<WindowId>, Option<u64>),
    terminal_images: TerminalImageCapabilities,
    (beads_detail, beads_write, beads_flow): (bool, bool, bool),
    (agent_api, config_fallback): (bool, Option<String>),
) -> ServerMessage {
    ServerMessage::Welcome {
        session_controls: true,
        window_id,
        other_windows,
        clipboard_gating: true,
        participant_id,
        terminal_images,
        beads_detail,
        beads_write,
        beads_flow,
        pi_provider: true,
        agent_api,
        // The server-side transfer transaction is implemented, so every
        // welcome advertises it; the client still gates its own commit on
        // the Hello capability it sent.
        workspace_transfer: true,
        workspace_move: true,
        // The cross-window tab-transfer transaction is implemented, so every
        // welcome advertises it; the client still gates its own commit on the
        // Hello capability it sent.
        tab_transfer: true,
        config_fallback,
        protocol_generation: Some(scribe_common::protocol::LOCAL_PROTOCOL_GENERATION),
    }
}

/// Tell each connection a takeover displaced who holds its window now, and
/// take its sinks out as its own disconnect would.
///
/// A displaced client freezes on the notice and expects no more output, and a
/// session the new controller never attaches (a background tab) would
/// otherwise go on streaming to it, and stay attached to it, until it hung
/// up. It gets the window back by dialling again, which attaches from
/// nothing.
async fn release_displaced(
    server: &IpcServerState,
    displaced: &[SharedWriter],
    controller: &ControllerIdentity,
) {
    for displaced_writer in displaced {
        send_message(displaced_writer, &controller.window_taken_over()).await;
        detach_sessions(&server.live_sessions, displaced_writer).await;
    }
}

async fn handle_client_hello(
    claim: HelloClaim<'_>,
    server: &IpcServerState,
    writer: &SharedWriter,
) -> WindowId {
    // Snapshot which windows have sessions, then resolve + register the
    // assignment atomically under a single `connected_clients` write lock
    // (see `resolve_and_register_claim`). The previous read-then-write split
    // was a TOCTOU race: a post-update reconnect burst could let two `Hello`s
    // for the same window both observe it free and both register.
    let all_windows = {
        let wm = server.workspace_manager.read().await;
        wm.window_ids_with_sessions()
    };
    let outcome = resolve_and_register_claim(
        &server.window_shares,
        &claim,
        &all_windows,
        writer,
        server.remote_control.sharing_snapshot(),
    )
    .await;

    match outcome {
        ClaimOutcome::Owned { window_id, other_windows, displaced } => {
            // Feature 013/015: a takeover swapped out the live controller(s) — notify
            // each so it freezes its last frame and offers reclaim (FR-007/FR-003).
            // In a shared mode EVERY attached participant is displaced (T010). This
            // is the only takeover side effect outside the claim lock; capability bits
            // and controller identity rebound atomically in `resolve_and_register_claim`.
            // so no stale clipboard-gating or policy state can survive the swap.
            release_displaced(server, &displaced, claim.controller).await;

            if !other_windows.is_empty() {
                info!(%window_id, other_count = other_windows.len(), "Welcome includes other_windows — client will spawn additional processes");
            }
            // Feature 015 self-id: tell the client its own registered participant id
            // so it can match itself in a `ShareRoster` exactly.
            let (participant_id, beads_detail, registered_agent_api) = {
                let shares = server.window_shares.read().await;
                let share = shares.get(&window_id);
                (
                    share.and_then(|share| share.participant_id_for_writer(writer)),
                    beads_detail_connection_available(
                        share,
                        writer,
                        matches!(claim.controller, ControllerIdentity::Remote { .. }),
                    ),
                    share
                        .and_then(|share| share.participant_for_writer(writer))
                        .is_some_and(|participant| participant.caps().has(Cap::AgentApi)),
                )
            };
            let beads_write = beads_detail && BeadsBoardCache::write_available();
            let welcome = welcome_message(
                (window_id, other_windows, participant_id),
                claim.terminal_images,
                (beads_detail, beads_write, beads_detail),
                (writer.caps().has(Cap::AgentApi), welcome_notice(server, claim.controller)),
            );
            let queue = writer.queue();
            queue.enqueue(&welcome);
            if let Some(participant) = server
                .window_shares
                .write()
                .await
                .get_mut(&window_id)
                .and_then(|share| share.participant_for_writer_mut(writer))
            {
                participant.cwd_queue = Some(queue);
            }
            if writer.caps().has(Cap::CiRunBar) {
                ci_replay::attach(server, window_id, writer).await;
            }
            info!(
                %window_id,
                client_clipboard_gating = writer.caps().has(Cap::ClipboardGating),
                client_agent_api = registered_agent_api,
                "client identified via Hello"
            );

            announce_share_join(server, window_id, claim.controller, !displaced.is_empty()).await;
            window_id
        }
        ClaimOutcome::LostControl { window_id, controller: current } => {
            // Feature 013 auto-reconnect lost-control path (contracts/remote-
            // protocol.md): a remote client re-claimed (takeover = false) a
            // window another controller now holds. Complete the Welcome for the
            // requested id, then immediately displace it — no sessions attach and
            // the current controller keeps the window (never a silent seizure,
            // never a silent different-window). The client renders the standard
            // lost-control state and offers explicit reclaim (FR-011). The
            // connection is intentionally NOT registered, so its later teardown
            // leaves the current controller's writer + state untouched.
            let welcome = welcome_message(
                (window_id, Vec::new(), None),
                claim.terminal_images,
                (false, false, false),
                (writer.caps().has(Cap::AgentApi), None),
            );
            send_message(writer, &welcome).await;
            send_message(writer, &current.window_taken_over()).await;
            info!(%window_id, "remote reconnect landed on a controlled window; sent lost-control");
            window_id
        }
    }
}

/// Feature 015 (T022/T023): after a `Hello` registers, announce the roster to every
/// participant (a no-op in `SingleController`) and audit a remote participant's
/// share join — an additive join or a remote adopting an owner-less window, but NOT
/// a takeover, whose membership change is already covered by the 013 accept +
/// control-transition audit.
async fn announce_share_join(
    server: &IpcServerState,
    window_id: WindowId,
    controller: &ControllerIdentity,
    was_takeover: bool,
) {
    broadcast_share_roster(server, window_id, false).await;
    if !was_takeover && matches!(controller, ControllerIdentity::Remote { .. }) {
        audit_membership_event(window_id, "join", controller);
    }
}

async fn handle_legacy_client(
    msg: ClientMessage,
    server: &IpcServerState,
    writer: &SharedWriter,
) -> WindowId {
    let window_id = WindowId::new();
    // A fresh `WindowId::new()` cannot collide, so a direct insert is safe here.
    // Any path whose window ID *can* collide must go through
    // `resolve_and_register_claim` so the check and the insert stay atomic. Legacy
    // clients are always local and advertise no clipboard gating, so the share
    // holds a single local participant with gating off — byte-identical to the
    // pre-015 `connected_clients` + `window_controllers` inserts.
    let mut participant = Participant::local(writer);
    participant.cwd_queue = Some(writer.queue());
    server
        .window_shares
        .write()
        .await
        .insert(window_id, WindowShare::new_single_controller(participant));
    info!(%window_id, "legacy client (no Hello), assigned window");

    let mut context = ClientDispatchContext { server, writer, window_id, is_remote: false };
    dispatch_message(msg, &mut context).await;
    window_id
}

/// Outcome of resolving + registering a `Hello` window claim (feature 013).
/// `Owned` covers a fresh window, an adopted restart window, a local
/// no-takeover assignment, and a takeover swap (the latter carrying the
/// `displaced` writer to notify). `LostControl` is the remote auto-reconnect
/// landing on a window another controller still holds.
enum ClaimOutcome {
    Owned {
        window_id: WindowId,
        other_windows: Vec<WindowId>,
        /// Writers displaced by a takeover, each notified `WindowTakenOver`: the
        /// sole previous owner in `SingleController`, or EVERY attached participant
        /// when the takeover ends an active shared share (feature 015 T010,
        /// FR-003). Empty for a fresh / adopted / first claim and for an additive
        /// join.
        displaced: Vec<SharedWriter>,
    },
    LostControl {
        window_id: WindowId,
        /// Identity of the controller that keeps the window, to name in the
        /// immediate lost-control `WindowTakenOver` (FR-011). Also names the
        /// current controller when an additive join is refused over the
        /// participant limit (feature 015 T011).
        controller: ControllerIdentity,
    },
}

/// Pure decision (no locks, no side effects) for how a claim against the current
/// `connected` map resolves. Split out from [`resolve_and_register_claim`] so the
/// takeover / lost-control branching can be reasoned about in isolation.
enum ClaimResolution {
    /// Register `assigned` normally (fresh, adopted restart window, or a LOCAL
    /// no-takeover claim of a connected window that yields a different/new
    /// window — today's behavior, byte-for-byte).
    Assign { assigned: WindowId, other_windows: Vec<WindowId> },
    /// Take over a currently-connected window: swap its writer, displacing the
    /// current owner.
    Takeover { window_id: WindowId, other_windows: Vec<WindowId> },
    /// Remote non-takeover claim of a still-connected window: lost-control.
    LostControl { window_id: WindowId },
    /// Feature 015 (T010): a non-takeover claim of a still-connected window while
    /// sharing is enabled — register additively rather than lost-control.
    AdditiveJoin { window_id: WindowId },
}

/// How a claim should treat a target window that is already connected
/// (feature 013). Derived from `takeover` + the window share's sharing mode +
/// explicit local join intent + the connection's transport so
/// [`resolve_window_claim`] takes one mode instead of several bools.
#[derive(Clone, Copy)]
enum ClaimMode {
    /// Explicit takeover (picker attach or banner reclaim) — swap the writer.
    Takeover,
    /// Feature 015 (T010): a non-takeover claim naming a connected window while
    /// sharing is enabled — join that window's share additively instead of
    /// lost-control (remote) or a fresh window (local). The local half is what
    /// lets a second process on the OWNING machine — a second client, or the
    /// visual E2E rig's `scribe-test` daemon and GPUI client — view and type into
    /// one window's panes at once, which is the whole point of a shared mode; the
    /// remote half is feature 015's original tailnet join.
    ShareJoin,
    /// Remote auto-reconnect (sharing off) — lost-control rather than a silent
    /// seize.
    RemoteReconnect,
    /// Local plain claim, sharing off — assign a different/new window (today's
    /// behavior).
    LocalPlain,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClaimIntent {
    Plain,
    Takeover,
    Join,
}

/// Pick the [`ClaimMode`] a `Hello` claim resolves under (feature 015 T010,
/// extended by 016 for the local path).
///
/// An explicit takeover wins, except a remote one while this machine shares:
/// nobody is displaced from a shared window by another machine, so that claim
/// joins like any other (and a share already at its participant limit refuses
/// it again instead of being taken from everyone in it). With sharing OFF the
/// two legacy arms stand:
/// a remote reconnect is lost-control, a local plain claim gets a different/new
/// window. With sharing ON, remote claims keep their additive behavior. Local
/// claims join only when `Hello.join_window` explicitly identifies the launch
/// as a share join; a named restore claim stays `LocalPlain`.
///
/// Stock local clients may name a restored window, so `window_id.is_some()` is
/// not proof of join intent.
fn claim_mode_for(
    intent: ClaimIntent,
    controller: &ControllerIdentity,
    sharing_mode: scribe_config::SharingMode,
) -> ClaimMode {
    let sharing_enabled = !matches!(sharing_mode, scribe_config::SharingMode::SingleController);
    let remote = matches!(controller, ControllerIdentity::Remote { .. });
    if intent == ClaimIntent::Takeover && !(sharing_enabled && remote) {
        return ClaimMode::Takeover;
    }
    if remote {
        return if sharing_enabled { ClaimMode::ShareJoin } else { ClaimMode::RemoteReconnect };
    }
    if sharing_enabled && intent == ClaimIntent::Join {
        ClaimMode::ShareJoin
    } else {
        ClaimMode::LocalPlain
    }
}

/// Decide how a `Hello` claim resolves against the current `connected` map.
///
/// [`ClaimMode::Takeover`] of a connected window swaps the writer;
/// [`ClaimMode::RemoteReconnect`] onto a connected window is lost-control
/// (auto-reconnect convergence, never a silent seizure). Every other case —
/// including [`ClaimMode::LocalPlain`] onto a connected window — falls through to
/// [`resolve_window_assignment`], preserving today's behavior exactly.
fn resolve_window_claim<V>(
    hello_window_id: Option<WindowId>,
    mode: ClaimMode,
    windows_with_sessions: &HashSet<WindowId>,
    connected: &HashMap<WindowId, V>,
) -> ClaimResolution {
    if let Some(window_id) = hello_window_id
        && connected.contains_key(&window_id)
    {
        match mode {
            ClaimMode::Takeover => {
                // Explicit takeover: swap the connected window's writer.
                // `other_windows` mirrors an adopt of this window — the other
                // still-unconnected session windows.
                let other_windows = windows_in_stable_order(windows_with_sessions)
                    .into_iter()
                    .filter(|wid| *wid != window_id && !connected.contains_key(wid))
                    .collect();
                return ClaimResolution::Takeover { window_id, other_windows };
            }
            ClaimMode::ShareJoin => {
                return ClaimResolution::AdditiveJoin { window_id };
            }
            ClaimMode::RemoteReconnect => return ClaimResolution::LostControl { window_id },
            // Local, no takeover, sharing off: fall through to the unchanged
            // assignment path, which assigns a different/new window (never
            // displaces).
            ClaimMode::LocalPlain => {}
        }
    }
    let (assigned, other_windows) =
        resolve_window_assignment(hello_window_id, windows_with_sessions, connected);
    ClaimResolution::Assign { assigned, other_windows }
}

/// Atomically resolve a window claim and register the connecting client's
/// participant — writer, controller identity, AND clipboard-gating bit — under one
/// `window_shares` write-lock hold (feature 015 T006, D1).
///
/// Holding the write lock across the check and the insert makes the claim
/// indivisible: concurrent `Hello`s for the same window can never both register
/// (the pre-013 TOCTOU race that a post-update reconnect burst triggers), and a
/// near-simultaneous takeover burst resolves deterministically to exactly one
/// controller. Folding the three retired per-window maps into one `WindowShare`
/// entry means the controller identity and the spec-010 capability bit now travel
/// on the registered `Participant` — no separate map can drift from the writer,
/// and the tri-lock ordering hazard (a losing takeover overwriting the winner's
/// gating bit) is gone by construction (FR-014).
///
/// - `Assign`: insert a fresh single-controller share for the resolved window.
/// - `Takeover`: replace the connected window's share with the new participant and
///   return the displaced controller's writer so the caller can send it
///   `WindowTakenOver`.
/// - `LostControl`: leave the current owner's share untouched (this connection is
///   NOT registered) and report the current controller's identity to name.
///
/// Every claim that establishes or transfers ownership is traced after the lock
/// drops via [`log_control_transition`]; a `LostControl` landing changes no
/// ownership and is logged by the caller as the reconnect outcome instead.
///
/// `other_windows` is filtered against the same write-locked map so it never
/// lists a concurrently-registered window; `all_windows` is a brief snapshot
/// (see `resolve_window_assignment`) that can transiently under-fan-out but
/// never produce a duplicate window.
async fn resolve_and_register_claim(
    window_shares: &WindowShares,
    claim: &HelloClaim<'_>,
    all_windows: &HashSet<WindowId>,
    writer: &SharedWriter,
    sharing: SharingSnapshot,
) -> ClaimOutcome {
    let mode = claim_mode_for(claim.intent, claim.controller, sharing.mode);
    // Resolve and register the participant as one indivisible transition under the
    // single share lock, capturing the displaced controller (if any) for the
    // post-lock trace. The trace is emitted after the guard drops so a slow
    // blocking log writer never stalls a concurrent claim/detach/list.
    let (outcome, displaced_controller) = {
        let mut shares = window_shares.write().await;
        match resolve_window_claim(claim.requested_window_id, mode, all_windows, &shares) {
            ClaimResolution::Assign { assigned, other_windows } => {
                // A fresh share adopts the current mode so the owner's window (and a
                // remote adopting an owner-less window) reflects the live setting.
                let participant = Participant::from_claim(claim, writer);
                let share = WindowShare::new(
                    participant,
                    sharing.mode,
                    sharing.control_acquisition,
                    sharing.participant_limit,
                );
                shares.insert(assigned, share);
                (
                    ClaimOutcome::Owned {
                        window_id: assigned,
                        other_windows,
                        displaced: Vec::new(),
                    },
                    None,
                )
            }
            ClaimResolution::Takeover { window_id, other_windows } => {
                // Feature 015 (T010, FR-003): an exclusive takeover ends any active
                // share for EVERY attached participant — each is displaced and
                // notified `WindowTakenOver` — and the claimer becomes the sole
                // `SingleController` owner.
                let participant = Participant::from_claim(claim, writer);
                let previous =
                    shares.insert(window_id, WindowShare::new_single_controller(participant));
                let displaced = previous.as_ref().map(WindowShare::all_writers).unwrap_or_default();
                let displaced_controller = previous.and_then(|s| s.controller_identity().cloned());
                (ClaimOutcome::Owned { window_id, other_windows, displaced }, displaced_controller)
            }
            ClaimResolution::AdditiveJoin { window_id } => {
                register_additive_join(&mut shares, window_id, claim, writer)
            }
            ClaimResolution::LostControl { window_id } => {
                let current = shares
                    .get(&window_id)
                    .and_then(|s| s.controller_identity().cloned())
                    .unwrap_or(ControllerIdentity::Local);
                (ClaimOutcome::LostControl { window_id, controller: current }, None)
            }
        }
    };

    log_control_transition(&outcome, claim.controller, displaced_controller.as_ref());
    outcome
}

/// Register an additive participant in a connected window's share (feature 015
/// T010/T011), or refuse over the participant limit. Runs under the caller's
/// `window_shares` write lock. Enforces `participant_limit` on REMOTE participants
/// only (the local owner is exempt, FR-007/FR-018): a full share is left
/// undisturbed and the joiner gets the current controller's lost-control notice.
///
/// A share that is single-controller takes no second participant, whatever the
/// config says now. One exists under a sharing config after the owning machine
/// took its window back: a takeover always leaves a single-controller share.
/// Its one member is its controller ([`share_connection_is_attached`]), so a
/// joiner added to it would be welcomed with a participant id and then
/// disowned by every check that asks the share, with no notice to tell its
/// client why nothing answers. It lands as lost-control instead.
fn register_additive_join(
    shares: &mut HashMap<WindowId, WindowShare>,
    window_id: WindowId,
    claim: &HelloClaim<'_>,
    writer: &SharedWriter,
) -> (ClaimOutcome, Option<ControllerIdentity>) {
    let Some(share) = shares.get_mut(&window_id) else {
        // Window vanished between resolve and register; treat as a fresh claim.
        let participant = Participant::from_claim(claim, writer);
        shares.insert(window_id, WindowShare::new_single_controller(participant));
        return (
            ClaimOutcome::Owned { window_id, other_windows: Vec::new(), displaced: Vec::new() },
            None,
        );
    };
    if matches!(share.mode, scribe_config::SharingMode::SingleController) {
        let current = share.controller_identity().cloned().unwrap_or(ControllerIdentity::Local);
        info!(%window_id, "additive join refused: the window is held by a single controller");
        return (ClaimOutcome::LostControl { window_id, controller: current }, None);
    }
    if let Some(limit) = share.participant_limit
        && share.remote_participant_count() >= limit as usize
    {
        let current = share.controller_identity().cloned().unwrap_or(ControllerIdentity::Local);
        info!(%window_id, limit, "additive join refused: participant limit reached");
        return (ClaimOutcome::LostControl { window_id, controller: current }, None);
    }
    share.add_participant(Participant::from_claim(claim, writer));
    let locality = match claim.controller {
        ControllerIdentity::Local => "local",
        ControllerIdentity::Remote { .. } => "remote",
    };
    info!(%window_id, locality, "participant joined share additively");
    (ClaimOutcome::Owned { window_id, other_windows: Vec::new(), displaced: Vec::new() }, None)
}

/// Trace a resolved control transition (feature-013 T027). Fires for every claim
/// that establishes or transfers window ownership — a plain claim at `debug` and
/// a takeover at `info`, both naming the window and the controller identities so
/// a near-simultaneous claim burst leaves a legible ownership trail. A
/// `LostControl` landing transfers nothing and is intentionally silent here.
/// Kept off `REMOTE_AUDIT_TARGET`, whose taxonomy is the four canonical
/// accepted/refused/disconnect/severed lifecycle lines.
fn log_control_transition(
    outcome: &ClaimOutcome,
    new_controller: &ControllerIdentity,
    displaced_id: Option<&ControllerIdentity>,
) {
    match outcome {
        // A takeover is the only `Owned` outcome that displaces a live writer.
        ClaimOutcome::Owned { window_id, displaced, .. } if !displaced.is_empty() => {
            info!(
                %window_id,
                new_controller = %new_controller.transition_label(),
                displaced_controller =
                    %displaced_id.map_or(Cow::Borrowed("unknown"), ControllerIdentity::transition_label),
                displaced_count = displaced.len(),
                "control transition: window taken over"
            );
        }
        ClaimOutcome::Owned { window_id, .. } => {
            debug!(
                %window_id,
                controller = %new_controller.transition_label(),
                "control transition: window claimed"
            );
        }
        ClaimOutcome::LostControl { .. } => {}
    }
}

/// Test-only shim preserving the pre-takeover `claim_window` shape so the
/// existing claim/registration invariant tests need no takeover/controller
/// plumbing. Production goes through [`resolve_and_register_claim`].
#[cfg(test)]
async fn claim_window(
    window_shares: &WindowShares,
    requested_window_id: Option<WindowId>,
    all_windows: &HashSet<WindowId>,
    writer: &SharedWriter,
) -> (WindowId, Vec<WindowId>) {
    let local = ControllerIdentity::Local;
    let claim = HelloClaim {
        requested_window_id,
        intent: ClaimIntent::Plain,
        controller: &local,
        terminal_images: TerminalImageCapabilities::default(),
    };
    match resolve_and_register_claim(
        window_shares,
        &claim,
        all_windows,
        writer,
        SharingSnapshot::default(),
    )
    .await
    {
        ClaimOutcome::Owned { window_id, other_windows, .. } => (window_id, other_windows),
        ClaimOutcome::LostControl { window_id, .. } => (window_id, Vec::new()),
    }
}

/// Release a window's share only if `writer` is still its OWNER connection. The
/// `SharedWriter` Arc is the connection's identity token: a stale disconnect from a
/// client already superseded by a newer owner must not evict it — doing so makes
/// the window look unconnected and triggers a duplicate respawn. In `SingleController`
/// the owner is the `LegacyExclusive` writer (byte-identical to feature 013); in a
/// shared window it is the local owner (a remote participant leaving is handled by
/// `remove_participant_by_writer`, not here). Returns whether the registry is now
/// empty, for settings-shutdown scheduling.
fn release_window_if_owned(
    shares: &mut HashMap<WindowId, WindowShare>,
    window_id: WindowId,
    writer: &SharedWriter,
) -> bool {
    if shares.get(&window_id).is_some_and(|share| share.is_owner_connection(writer)) {
        shares.remove(&window_id);
    }
    shares.is_empty()
}

/// Feature 013 takeover-authorization guard: whether `writer` is STILL the
/// registered controller of `window_id`. The connection's `SharedWriter` is its
/// identity token (same `Arc::ptr_eq` test as [`release_window_if_owned`] and
/// [`detach_sessions`]), so a connection that a takeover displaced — its window
/// re-bound to another controller under the claim lock — fails this and is barred
/// from mutating the window or re-attaching its sessions. Its sinks are taken
/// out right after the re-bind ([`release_displaced`]), not under the same
/// lock, so for that moment it is still attached to the window's sessions and
/// this check is what refuses it. A local Unix-socket
/// client is always its own window's registered controller (a local no-takeover
/// claim assigns a *different* window rather than displacing one), so this is a
/// no-op for the local path; a `LostControl` reconnect (never registered) also
/// fails it, as intended.
/// Feature 015 (T012): whether `writer` may attach to (view) a window's sessions.
/// In `SingleController` mode only the registered controller may — byte-identical
/// to feature 013's `AttachSessions` authorization. In a shared mode ANY attached
/// participant may attach and view (additive), so a viewer receives the live
/// stream without owning the window. Returns the share mode so the caller knows
/// whether to attach the sink additively (shared) or replace it (legacy).
async fn connection_may_attach(
    window_shares: &WindowShares,
    window_id: WindowId,
    writer: &SharedWriter,
) -> Option<scribe_config::SharingMode> {
    let shares = window_shares.read().await;
    let share = shares.get(&window_id)?;
    share_connection_is_attached(share, writer).then_some(share.mode)
}

/// Whether `writer` still belongs to `share`: its registered controller in
/// `SingleController`, any attached participant in a shared window. A
/// connection displaced by a takeover, or one that reconnected to a window
/// another controller holds, does not.
fn share_connection_is_attached(share: &WindowShare, writer: &SharedWriter) -> bool {
    match share.mode {
        scribe_config::SharingMode::SingleController => share.is_controlled_by(writer),
        scribe_config::SharingMode::FreeForAll => share.participant_for_writer(writer).is_some(),
    }
}

/// Whether a client message mutates a window's live session state (or reads its
/// scrollback) and therefore requires the sender to still be that window's
/// registered controller (feature 013 takeover authorization). `AttachSessions`
/// is intentionally excluded — its stricter per-session ownership PLUS controller
/// check lives in [`filter_attachable_sessions`] so it can deny per session and
/// reply with an error.
fn requires_window_control(msg: &ClientMessage) -> bool {
    guard(msg).requires_window_control()
}

/// Feature 015 (T008, D2): the mode-aware replacement for the feature-013
/// `Arc::ptr_eq` single-writer guard. Whether `writer`'s connection is authorized
/// to apply the gated `msg` against `window_id`, given the window share's mode. A
/// `false` result drops the message safely (FR-006), exactly as a post-takeover
/// barred connection is dropped today.
///
/// - `SingleController` → the legacy `Arc::ptr_eq` check against the sole holder,
///   including `Resize` (the legacy controller-gated grid-set); byte-identical to
///   feature 013.
/// - `FreeForAll` admits typing, viewport reports and fresh sessions from
///   members. The host or, in its absence, the first desktop manages them.
async fn connection_may_type(
    window_shares: &WindowShares,
    window_id: WindowId,
    writer: &SharedWriter,
    msg: &ClientMessage,
) -> bool {
    let shares = window_shares.read().await;
    shares.get(&window_id).is_some_and(|share| share_connection_may_type(share, writer, msg))
}

/// Synchronous authorization over a held share guard. The transfer commit
/// reuses this while holding the prescribed live → shares → workspace lock
/// order, avoiding a drop/re-acquire race at the commit point.
fn share_connection_may_type(
    share: &WindowShare,
    writer: &SharedWriter,
    msg: &ClientMessage,
) -> bool {
    match share.mode {
        scribe_config::SharingMode::SingleController => share.is_controlled_by(writer),
        scribe_config::SharingMode::FreeForAll => {
            let Some(participant) = share.participant_for_writer(writer) else {
                return false;
            };
            match msg {
                ClientMessage::KeyInput { .. }
                | ClientMessage::PasteInput { .. }
                | ClientMessage::Resize { .. } => true,
                ClientMessage::CreateSession { env_envelope_id, .. } => {
                    env_envelope_id.is_none()
                        || matches!(participant.identity, ControllerIdentity::Local)
                }
                ClientMessage::CloseSession { .. }
                | ClientMessage::FocusChanged { .. }
                | ClientMessage::SearchRequest { .. }
                | ClientMessage::SearchClosed { .. } => {
                    matches!(participant.identity, ControllerIdentity::Local)
                        || share.is_controlled_by(writer)
                }
                _ => matches!(participant.identity, ControllerIdentity::Local),
            }
        }
    }
}

/// Whether `writer` may change the window itself rather than one of its
/// sessions: move a workspace or a tab out of it, or rearrange it against
/// another window. It is the rule [`share_connection_may_type`] applies to a
/// frame it names no class for, asked without a frame: the sole controller in
/// `SingleController`, and only a local participant in a shared window.
fn share_connection_may_manage(share: &WindowShare, writer: &SharedWriter) -> bool {
    match share.mode {
        scribe_config::SharingMode::SingleController => share.is_controlled_by(writer),
        scribe_config::SharingMode::FreeForAll => share
            .participant_for_writer(writer)
            .is_some_and(|participant| matches!(participant.identity, ControllerIdentity::Local)),
    }
}

/// Await a connection's sever signal, or never resolve when there is none (local
/// connections). Lets the shared read paths `select!` on severing uniformly.
async fn await_sever(sever_rx: Option<&mut tokio::sync::oneshot::Receiver<()>>) {
    match sever_rx {
        Some(rx) => drop(rx.await),
        None => std::future::pending::<()>().await,
    }
}

/// Why [`run_client_message_loop`] returned: a normal peer disconnect / read
/// error, or a feature-013 sever because remote access was disabled (T023). The
/// caller runs the same detach cleanup for both; only the audit line differs.
#[derive(Clone, Copy)]
enum LoopExit {
    /// The peer closed the connection or the read errored.
    Disconnected,
    /// Remote access was disabled; the connection is being severed (FR-016).
    Severed,
}

async fn run_client_message_loop<R>(
    reader: &mut R,
    window_id: WindowId,
    conn: ConnState<'_>,
    mut sever_rx: Option<tokio::sync::oneshot::Receiver<()>>,
) -> LoopExit
where
    R: tokio::io::AsyncRead + Unpin,
{
    let sender = match sever_rx {
        Some(_) => input_lanes::Sender::Remote,
        None => input_lanes::Sender::Local,
    };
    let mut inputs = input_lanes::Pending::new(sender);
    // Boxed: the frame loop carries a whole dispatch on its frame, and callers
    // keep this future inside theirs.
    let serving = serve_client_frames(reader, window_id, conn, &mut sever_rx, &mut inputs);
    let exit = Box::pin(serving).await;
    // A peer's unstarted input is cancelled here. A local window's gets a
    // moment to reach its PTYs first, so a client that types and exits is
    // still heard.
    inputs.close().await;
    exit
}

/// Read and serve one connection's frames until it ends. Keys, pastes and
/// focus reports are queued on `inputs`; every other frame is dispatched here.
async fn serve_client_frames<'a, R>(
    reader: &mut R,
    window_id: WindowId,
    conn: ConnState<'a>,
    sever_rx: &mut Option<tokio::sync::oneshot::Receiver<()>>,
    inputs: &mut input_lanes::Pending<'a>,
) -> LoopExit
where
    R: tokio::io::AsyncRead + Unpin,
{
    let is_remote = sever_rx.is_some();
    // Post-handshake reads carry the remote idle-read timeout so a vanished
    // peer's slot is reclaimed; local reads stay untimed (the pre-Hello bound
    // applies only to the first frame).
    let idle_timeout = is_remote.then_some(REMOTE_IDLE_READ_TIMEOUT);
    let output = conn.writer.queue();
    let mut beads = beads_lane::Lane::default();
    loop {
        // Race each client-message read against the sever signal so a disable
        // (T023) drops a remote connection out of its loop; on sever, fall through
        // to the caller's normal detach cleanup. Local connections pass no sever
        // channel, so the sever arm never fires.
        let read = tokio::select! {
            biased;
            () = await_sever(sever_rx.as_mut()) => return LoopExit::Severed,
            () = output.failed() => return LoopExit::Disconnected,
            // Observe an already closed socket before starting any queued work.
            read = read_client_frame(reader, idle_timeout) => read,
            () = inputs.drive() => return LoopExit::Disconnected,
        };
        let msg = match served_frame(read, window_id) {
            ServedFrame::Message(msg) => msg,
            ServedFrame::Skipped => continue,
            ServedFrame::End => return LoopExit::Disconnected,
        };

        let mut context = ClientDispatchContext {
            server: conn.server,
            writer: conn.writer,
            window_id,
            is_remote,
        };
        if input_lanes::is_input(&msg) {
            // The check waits on the window's locks, and a lane job can be
            // ahead in line for one of them, so the lanes are polled with it.
            // They are polled first: a continuously readable socket must not
            // starve earlier input.
            let admission = input_lanes::admit(msg, conn, &context, inputs.sender());
            tokio::pin!(admission);
            let admitted = tokio::select! {
                biased;
                () = inputs.drive() => return LoopExit::Disconnected,
                admitted = &mut admission => admitted,
            };
            match inputs.queue(admitted) {
                Ok(false) => {}
                Ok(true) => {
                    send_error(conn.writer, "Session input backlog full; input was discarded")
                        .await;
                }
                Err(()) => {
                    send_error(conn.writer, "Remote input backlog full; disconnecting").await;
                    return LoopExit::Disconnected;
                }
            }
        } else {
            // Requests that wait on `bd` are queued for the connection's Beads
            // lane, so the next frame (a keystroke) is read without them.
            let dispatch = beads.dispatch(msg, &mut context);
            tokio::pin!(dispatch);
            // The lanes are polled ahead of the handler, so input the PTY
            // takes at once is written before the frame that followed it.
            let exit = tokio::select! {
                biased;
                () = await_sever(sever_rx.as_mut()) => LoopExit::Severed,
                () = output.failed() => LoopExit::Disconnected,
                () = inputs.drive() => LoopExit::Disconnected,
                () = &mut dispatch => continue,
            };
            // Cancel a peer's uncommitted input immediately, but never abandon
            // a workspace transaction mid-commit. A local window's input is
            // kept for `Pending::close`, and kept polled meanwhile: the
            // handler may be in line for a lock behind one of its jobs.
            if is_remote {
                inputs.cancel();
            }
            tokio::select! {
                () = &mut dispatch => {}
                () = inputs.drive() => {}
            }
            return exit;
        }
    }
}

/// What the read loop does with one frame read.
enum ServedFrame {
    Message(ClientMessage),
    /// A frame this build cannot decode, consumed whole.
    Skipped,
    /// The connection is over or can no longer be parsed.
    End,
}

fn served_frame(
    read: Option<Result<Frame<ClientMessage>, ScribeError>>,
    window_id: WindowId,
) -> ServedFrame {
    match read {
        Some(Ok(Frame::Message(msg))) => ServedFrame::Message(msg),
        None => {
            debug!(%window_id, "remote connection idle past timeout; disconnecting");
            ServedFrame::End
        }
        Some(Err(ScribeError::Io { .. })) => {
            debug!(%window_id, "client disconnected");
            ServedFrame::End
        }
        Some(Ok(Frame::Undecodable(frame))) => {
            // The frame body is already consumed, leaving the next length
            // prefix aligned. Discard only this malformed message.
            warn!(%window_id, "skipping undecodable client frame: {}", frame.source);
            ServedFrame::Skipped
        }
        Some(Err(e)) => {
            // I/O and size failures do not guarantee that the declared frame
            // was consumed, so the stream is unsafe to continue parsing.
            warn!(%window_id, "failed to read client frame; disconnecting: {e}");
            ServedFrame::End
        }
    }
}

/// The outcome of resolving one connection's departure from a window's share under
/// the `window_shares` write lock (feature 015). All sends happen after the lock
/// drops (D5).
struct WindowDetach {
    /// The released controller identity when this connection was the window's owner
    /// (share torn down); `None` for a non-owner departure. Also drives the
    /// Controlled → Unconnected trace.
    released_controller: Option<ControllerIdentity>,
    /// The departing participant's identity, for the membership audit.
    left_identity: Option<ControllerIdentity>,
    /// A non-owner participant was removed from a surviving share.
    viewer_left: bool,
    /// Remote participants to notify `ShareEnded { OwnerClosed }` (owner tore down
    /// an active shared share, T032 deviation #2).
    owner_close_remotes: Vec<SharedWriter>,
    /// The share registry is now empty (settings-shutdown scheduling).
    registry_empty: bool,
}

/// Resolve a connection's departure from `window_id`'s share under the caller's
/// write lock (feature 015). The share is torn down only when its OWNER leaves (the
/// `LegacyExclusive` writer in `SingleController`, or the local owner in a shared
/// window); a stale takeover-displaced client is not the owner, so the share is left
/// intact (FR-014); a remote participant leaving only removes itself.
fn resolve_window_detach(
    shares: &mut HashMap<WindowId, WindowShare>,
    window_id: WindowId,
    writer: &SharedWriter,
) -> WindowDetach {
    let left_identity = shares
        .get(&window_id)
        .and_then(|share| share.participant_for_writer(writer))
        .map(|p| p.identity.clone());
    let is_owner = shares.get(&window_id).is_some_and(|share| share.is_owner_connection(writer));
    if is_owner {
        let released_controller =
            shares.get(&window_id).and_then(|s| s.controller_identity().cloned());
        let owner_close_remotes = shares
            .get(&window_id)
            .filter(|s| !matches!(s.mode, scribe_config::SharingMode::SingleController))
            .map(|s| {
                s.participants
                    .values()
                    .filter(|p| matches!(p.transport, ParticipantTransport::Remote))
                    .map(|p| Arc::clone(&p.writer))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let empty = release_window_if_owned(shares, window_id, writer);
        WindowDetach {
            released_controller,
            left_identity,
            viewer_left: false,
            owner_close_remotes,
            registry_empty: empty,
        }
    } else {
        let viewer_left = shares
            .get_mut(&window_id)
            .and_then(|share| share.remove_participant_by_writer(writer))
            .is_some();
        // A window created from the picker can lose its last remote without
        // ever having had a local owner. Leave its sessions available to claim.
        if shares.get(&window_id).is_some_and(|share| share.participants.is_empty()) {
            shares.remove(&window_id);
        }
        WindowDetach {
            released_controller: None,
            left_identity,
            viewer_left,
            owner_close_remotes: Vec::new(),
            registry_empty: shares.is_empty(),
        }
    }
}

async fn detach_client_window(
    window_id: WindowId,
    server: &IpcServerState,
    writer: &SharedWriter,
    severed: bool,
) {
    server.agent_api.fail_actions_for_client(action_client_key(writer));
    server.github_ci_tracker.drop_detail_writer(Arc::clone(writer));
    crate::mirror_stream::viewer_disconnected(server, writer).await;
    clear_focused_issues_for_disconnect(
        &server.live_sessions,
        &server.window_shares,
        window_id,
        writer,
    )
    .await;
    // Determine ownership and release under one share-registry write lock (see
    // `resolve_window_detach`), then apply the sends/audit with no lock held (D5).
    let detach = {
        let mut shares = server.window_shares.write().await;
        resolve_window_detach(&mut shares, window_id, writer)
    };
    // Detach only the sessions still routed to THIS connection. A feature-013
    // takeover may already have re-pointed them at the new controller, whose
    // output + clipboard-bridge routing (T016) must survive this old client's
    // disconnect; the ptr-eq guard inside `detach_sessions` enforces that.
    //
    // After the share has let the connection go, not before: an attach of
    // its own that is still queued asks the share before it installs a sink
    // ([`AttachAuthority::begin_sink_attach`]), so one that got in ahead of
    // the release is removed here and one behind it installs nothing.
    detach_sessions(&server.live_sessions, writer).await;

    // Feature 013 (T027): trace the Controlled → Unconnected transition, naming the
    // controller whose window just became reattachable.
    if let Some(released) = &detach.released_controller {
        debug!(
            %window_id,
            controller = %released.transition_label(),
            "control transition: window released"
        );
    }
    // Feature 015 (T023/T033): audit the share membership departure (FR-015/SC-007)
    // whenever this connection was a participant — `eject` for a forced sever (device
    // revoke / disable), `leave` for a clean disconnect.
    if let Some(identity) = &detach.left_identity {
        audit_membership_event(window_id, if severed { "eject" } else { "leave" }, identity);
    }
    // Feature 015 (T032, deviation #2): notify each remote participant that the
    // owner ended the share.
    //
    // The share is gone with its owner, so these connections no longer belong
    // to the window, and from here on what they ask about it is refused
    // ([`Guard::PeerMember`]). `ShareEnded` alone is a notice: a desktop goes
    // on asking and waits for answers. `WindowTakenOver` is the frame it acts
    // on, as after a takeover or a switch back to single control: it stops
    // asking, shows who holds the window and offers to claim it. `ShareEnded`
    // goes first because a displaced desktop reads nothing after the other.
    // Their sinks go too, since a displaced desktop expects no more output.
    let holder = detach.released_controller.as_ref().unwrap_or(&ControllerIdentity::Local);
    for remote in &detach.owner_close_remotes {
        send_message(
            remote,
            &ServerMessage::ShareEnded {
                window_id,
                reason: scribe_common::protocol::ShareEndReason::OwnerClosed,
            },
        )
        .await;
        send_message(remote, &holder.window_taken_over()).await;
        detach_sessions(&server.live_sessions, remote).await;
    }
    // Feature 015 (T019/T022/T014): a participant leaving a still-running share
    // regrows the min-of-viewports grid and re-broadcasts the roster to the
    // remaining participants.
    if detach.viewer_left {
        let deadline = server
            .window_shares
            .write()
            .await
            .get_mut(&window_id)
            .and_then(|share| share.grid.arm_trailing_apply());
        if let Some(deadline) = deadline {
            schedule_viewport_batch(server.clone(), window_id, deadline);
        }
        broadcast_share_roster(server, window_id, false).await;
    }
    let still_owned = detach.released_controller.is_some();
    let last_client_disconnected = detach.registry_empty;
    info!(%window_id, still_owned, "client connection closed; window released if still owned");
    if last_client_disconnected {
        schedule_settings_shutdown_if_no_clients(Arc::clone(&server.window_shares));
    }
}

/// Clear any liveness binding before its owning local controller disconnects.
///
/// Being attached is not being the owner: a guest of a shared window is
/// attached too, and a connection a takeover displaced is for the moment
/// before its sinks are taken out. So prove this writer is still the local
/// single-controller owner before clearing. A remote or shared connection
/// fails that proof and sees no liveness frame.
async fn clear_focused_issues_for_disconnect(
    live_sessions: &LiveSessionRegistry,
    window_shares: &WindowShares,
    window_id: WindowId,
    writer: &SharedWriter,
) {
    let owns_flow = {
        let shares = window_shares.read().await;
        let Some(share) = shares.get(&window_id) else {
            return;
        };
        share.local_participant().is_some_and(|local| Arc::ptr_eq(&local.writer, writer))
            && beads_detail_connection_available(Some(share), writer, false)
    };
    if !owns_flow {
        return;
    }

    let session_ids = {
        let sessions = live_sessions.read().await;
        sessions
            .iter()
            .filter(|(_, session)| {
                session.env_window_id == window_id && session.is_attached(writer)
            })
            .map(|(session_id, _)| *session_id)
            .collect::<Vec<_>>()
    };
    for session_id in session_ids {
        set_focused_issue(session_id, None, live_sessions, window_shares).await;
    }
}

/// Clear the client writer for each session so output stops being forwarded —
/// but ONLY for sessions still routed to `writer`. Sessions remain alive in the
/// registry for future client attachment. The `Arc::ptr_eq` guard is the
/// session-level analog of `release_window_if_owned`: after a feature-013
/// takeover a session already points at the new controller, and this old
/// client's disconnect must not detach it (which would break the new
/// controller's output + clipboard-bridge routing, FR-014).
///
/// Every live session is asked, not a list the connection kept and not the
/// sessions of one window: the sink set is the record of what the connection
/// is attached to, a connection has one window, and a session of it that
/// moved to another a moment ago must not keep the sink. So this is also what
/// takes a remote participant's sinks out when a switch to single control or
/// the owner of its share leaving ends its part in the window.
async fn detach_sessions(live_sessions: &LiveSessionRegistry, writer: &SharedWriter) {
    // The sink and pacer work is sync, so the whole walk runs under the
    // registry guard and awaits nothing (see [`LiveSessionRegistry`]).
    let sessions = live_sessions.read().await;
    for (id, session) in sessions.iter() {
        detach_one_session(session, *id, writer);
    }
}

/// Detach a single session's sink for `writer` (feature 015 T007). Removes only
/// this connection's sink (`Arc::ptr_eq`): a session already re-pointed by a
/// takeover keeps the new controller's sink. Removing the sink is what ends
/// the connection's attachment to the session.
///
/// Emptying the set also drops whatever size the resize pacer is holding.
/// Nothing else cancels a timer armed mid-drag, and a session that comes back
/// through a fresh attach comes back at the new client's geometry — letting the
/// pre-detach report mature would overwrite that grid up to an interval later.
/// A detach that leaves other sinks attached keeps the pending size, since the
/// drag it belongs to is still someone's.
fn detach_one_session(session: &LiveSession, id: SessionId, writer: &SharedWriter) {
    let now_empty = {
        let mut client_writer = lock_sinks(&session.handles.client_writer);
        if !client_writer.detach(writer) {
            return;
        }
        client_writer.is_empty()
    };
    info!(%id, "session detached (client disconnected)");
    if now_empty {
        lock_resize_pacer(&session.resize_pacer).discard_pending();
    }
}

/// Close the singleton settings window once the client registry stays empty
/// long enough to rule out a hot-reload or reconnect race.
fn schedule_settings_shutdown_if_no_clients(window_shares: WindowShares) {
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        if window_shares.read().await.is_empty() {
            quit_settings_process();
        } else {
            debug!("settings shutdown skipped because a client reconnected");
        }
    });
}

/// Ask the standalone settings process to quit, if it is running.
fn quit_settings_process() {
    let socket_path = scribe_common::socket::settings_socket_path();
    match std::os::unix::net::UnixStream::connect(&socket_path) {
        Ok(mut stream) => {
            use std::io::Write as _;

            if let Err(e) = stream.write_all(b"{\"cmd\":\"quit\"}\n") {
                warn!("failed to send quit command to settings: {e}");
            } else {
                debug!("sent quit to settings process after last client disconnect");
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            debug!("settings quit skipped because socket connect failed: {e}");
        }
    }
}

/// Extract per-workspace session order from a reported tree and apply it.
fn apply_tab_order_from_tree(wm: &mut WorkspaceManager, tree: &WorkspaceTreeNode) {
    match tree {
        WorkspaceTreeNode::Leaf { workspace_id, session_ids, .. } => {
            if !session_ids.is_empty() {
                wm.reorder_sessions(*workspace_id, session_ids);
            }
        }
        WorkspaceTreeNode::Split { first, second, .. } => {
            apply_tab_order_from_tree(wm, first);
            apply_tab_order_from_tree(wm, second);
        }
    }
}

/// The desktop side of per-session mobile control: opt-in, reclaim, decision.
///
/// [`route`] sends each dispatcher only its own frames, so the last arm of
/// each is reached only by a frame routed there without a handler arm.
async fn dispatch_session_control_message(
    msg: ClientMessage,
    context: &mut ClientDispatchContext<'_>,
) {
    match msg {
        ClientMessage::SessionControlsReady => session_access::register_desktop(context).await,
        ClientMessage::ReclaimSession { session_id } => {
            session_access::reclaim_desktop(context, session_id).await;
        }
        ClientMessage::SessionControlDecision { session_id, request_id, accept } => {
            mobile_control::decide_desktop(context, session_id, request_id, accept).await;
        }
        other => debug!(?other, "ignored non-control message in session control dispatcher"),
    }
}

/// Dispatch a single `ClientMessage` to the appropriate handler, as
/// [`remote_access`], [`guard`] and [`route`] class it.
async fn dispatch_message(mut msg: ClientMessage, context: &mut ClientDispatchContext<'_>) {
    // A remote desktop reaches only the frames `remote_access` classes as a
    // peer's; the rest act on, or reveal, this machine rather than a window.
    if context.is_remote && remote_access(&msg) == RemoteAccess::LocalOnly {
        debug!(?msg, "ignoring a local-only message from a remote connection");
        return;
    }
    // Desktop clients always supply a launch ID. A peer may start a fresh
    // shell but must never select a local environment or recovered history.
    if context.is_remote
        && let ClientMessage::CreateSession { env_envelope_id, .. } = &mut msg
    {
        *env_envelope_id = None;
    }
    // Feature 013 takeover authorization: a takeover re-binds the window under
    // the share lock and takes the displaced connection's sinks out after it.
    // In between, the per-session attach check alone would still let the
    // displaced connection mutate the window it lost
    // (KeyInput/Resize/CloseSession/FocusChanged) or read its scrollback
    // (SearchRequest), and `CloseWindow` and `CreateSession` name no session
    // for an attach check to refuse at any time. Bar those unless this connection is STILL the
    // window's registered controller; local clients always are. `AttachSessions` is guarded in
    // `filter_attachable_sessions`.
    let shares = &context.server.window_shares;
    if requires_window_control(&msg)
        && !connection_may_type(shares, context.window_id, context.writer, &msg).await
    {
        debug!(
            window_id = %context.window_id,
            "ignoring window-control message from a displaced/non-controller connection"
        );
        return;
    }
    // A peer keeps its window id, and the sessions it attached, after it loses
    // the window: displaced by a takeover, or reconnected to a window another
    // controller holds and welcomed without being registered. Without this
    // those would still let it rearrange the window or answer for it.
    if context.is_remote
        && guard(&msg).requires_peer_membership()
        && connection_may_attach(shares, context.window_id, context.writer).await.is_none()
    {
        debug!(window_id = %context.window_id, "ignoring a message from a peer without the window");
        return;
    }
    match route(&msg) {
        Route::Session => dispatch_session_message(msg, context).await,
        Route::Workspace => dispatch_workspace_message(msg, context).await,
        Route::Window => dispatch_window_message(msg, context).await,
        Route::ClipboardAnswer => dispatch_clipboard_answer(msg, context).await,
        Route::LanApproval => dispatch_lan_approval(msg, context),
        // The connect picker enumerates peers from within its already-`Hello`ed
        // session connection (feature 013/014), so the local-only peer-list
        // queries are answered here too — not only on the pre-`Hello` transient
        // path. LOCAL connections only: a remote (tailnet/LAN) peer must never
        // enumerate this machine's tailnet/LAN view, so `remote_access` drops a
        // remote sender's above (the same guarantee the pre-`Hello` path gets
        // from `establish_client_window` refusing non-`Hello` frames).
        Route::LocalQuery => dispatch_local_query_message(msg, context).await,
        Route::Mirror => dispatch_mirror_message(msg, context).await,
        Route::SessionControl => dispatch_session_control_message(msg, context).await,
        Route::FirstFrameOnly => {
            debug!(?msg, "ignored a first-frame-only message on an established connection");
        }
    }
}

/// A window's tab-mirror viewport, close, or wheel step, honoured only for a
/// session the window owns, so one window cannot read another's screen through
/// its mirror stream.
async fn dispatch_mirror_message(msg: ClientMessage, context: &ClientDispatchContext<'_>) {
    let session_id = match &msg {
        ClientMessage::MirrorViewport { session_id, .. }
        | ClientMessage::MirrorClose { session_id }
        | ClientMessage::MirrorScroll { session_id, .. } => *session_id,
        other => {
            debug!(?other, "ignored non-mirror message in the mirror dispatcher");
            return;
        }
    };
    if session_owned_by_window(&context.server.workspace_manager, session_id, context.window_id)
        .await
    {
        crate::mirror_stream::handle_viewer(msg, context.server, context.writer).await;
    }
}

async fn dispatch_clipboard_answer(msg: ClientMessage, context: &mut ClientDispatchContext<'_>) {
    match msg {
        ClientMessage::ClipboardPromptResponse { request_id, decision } => {
            forward_clipboard_command_to_window(
                context,
                ClipboardCommand::PromptResponse {
                    request_id,
                    decision,
                    from: Arc::clone(context.writer),
                },
            )
            .await;
        }
        ClientMessage::ClipboardBridgeReadReply { request_id, payload } => {
            forward_clipboard_command_to_window(
                context,
                ClipboardCommand::BridgeReadReply {
                    request_id,
                    payload,
                    from: Arc::clone(context.writer),
                },
            )
            .await;
        }
        other => debug!(?other, "ignored non-clipboard answer"),
    }
}

/// Answer the local-only connect-picker peer-list queries — `ListRemotePeers`
/// (013 tailnet) and `ListLanPeers` (014 LAN) — that arrive on the connecting
/// client's live post-`Hello` session connection. Split out of
/// [`dispatch_message`] to keep its match under Clippy's cognitive-complexity
/// budget; [`remote_access`] has already dropped a remote sender's, so both
/// replies stay local-socket only.
async fn dispatch_local_query_message(msg: ClientMessage, context: &mut ClientDispatchContext<'_>) {
    match msg {
        ClientMessage::ListRemotePeers => handle_transient_list_remote_peers(context.writer).await,
        ClientMessage::ListLanPeers => {
            handle_transient_list_lan_peers(context.server, context.writer).await;
        }
        other => debug!(?other, "ignored non-query message in local-query dispatcher"),
    }
}

/// Deliver the owning user's decision on a pending LAN device approval
/// (feature 014, contracts/lan-protocol.md). Local-socket only: the GUI answers
/// the prompt, so a decision arriving over any remote transport (a peer past
/// `Hello`) never gets here — [`remote_access`] drops it, because a remote
/// device must never approve another device's pending connection. Correlates
/// by `request_id` via [`PendingApprovals::resolve`]; a stale/duplicate id is a
/// harmless no-op.
fn dispatch_lan_approval(msg: ClientMessage, context: &ClientDispatchContext<'_>) {
    match msg {
        ClientMessage::LanApprovalDecision { request_id, approve } => {
            context.server.remote_control.pending_approvals.resolve(request_id, approve);
        }
        other => debug!(?other, "ignored non-approval message in the LAN approval dispatcher"),
    }
}

/// Route a `ClipboardCommand` to the originating session's PTY reader task.
/// Spec 010 contract C4: the dispatcher sends it to the live session(s) this
/// connection is attached to — the response is matched by `request_id` inside
/// the reader task so a stale or rogue reply is harmless.
async fn forward_clipboard_command_to_window(
    context: &mut ClientDispatchContext<'_>,
    cmd: ClipboardCommand,
) {
    let sessions = context.server.live_sessions.read().await;
    // Fan out the command to every session the connection is attached to.
    // Each reader task ignores commands whose `request_id` it never issued
    // so this fan-out is safe even when the window owns multiple panes.
    let mut attached = false;
    for (session_id, session) in sessions.iter() {
        if !session.is_attached(context.writer) {
            continue;
        }
        attached = true;
        if session.clipboard_command_tx.send(reclone_clipboard_command(&cmd)).is_err() {
            debug!(%session_id, "clipboard command channel closed");
        }
    }
    if !attached {
        debug!(window_id = %context.window_id, "clipboard reply dropped: no attached sessions");
    }
}

fn reclone_clipboard_command(cmd: &ClipboardCommand) -> ClipboardCommand {
    match cmd {
        ClipboardCommand::PromptResponse { request_id, decision, from } => {
            ClipboardCommand::PromptResponse {
                request_id: *request_id,
                decision: *decision,
                from: Arc::clone(from),
            }
        }
        ClipboardCommand::BridgeReadReply { request_id, payload, from } => {
            ClipboardCommand::BridgeReadReply {
                request_id: *request_id,
                payload: payload.clone(),
                from: Arc::clone(from),
            }
        }
        ClipboardCommand::RefreshPolicy { policy } => {
            ClipboardCommand::RefreshPolicy { policy: policy.clone() }
        }
    }
}

/// Spec 029 authoritative-ownership gate: whether `session_id` may be
/// mutated from `window_id`'s connection. The session-addressed mutations
/// (key input, resize, close) re-validate the workspace manager's
/// session→window mapping instead of trusting the attachment alone.
///
/// This is not redundant with the attach check. A re-home ends every
/// attachment to the session it moves ([`rehome_session`]), and an attach is
/// authorized again as its sink goes in ([`AttachAuthority`]), so a
/// connection should not be attached to a session its window lost. But the
/// attachment is a record on the session, kept in step by each path that
/// moves one, while this asks the workspace manager, the authority on
/// ownership, every time. It is also the only check for the frames that name
/// a session without attaching to it (a tab mirror, `MoveSession`). An
/// unmapped session stays permitted — legacy no-window flows never enter the
/// mapping.
async fn session_owned_by_window(
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    session_id: SessionId,
    window_id: WindowId,
) -> bool {
    let owner = workspace_manager.read().await.window_for_session(session_id);
    owner.is_none_or(|owning_window| owning_window == window_id)
}

async fn owned_session_ids(
    context: &ClientDispatchContext<'_>,
    session_ids: &[SessionId],
) -> Vec<SessionId> {
    let workspaces = context.server.workspace_manager.read().await;
    session_ids
        .iter()
        .copied()
        .filter(|session_id| {
            workspaces
                .window_for_session(*session_id)
                .is_none_or(|owner| owner == context.window_id)
        })
        .collect()
}

async fn owned_session_id(
    context: &ClientDispatchContext<'_>,
    session_id: Option<SessionId>,
) -> Option<SessionId> {
    let session_id = session_id?;
    session_owned_by_window(&context.server.workspace_manager, session_id, context.window_id)
        .await
        .then_some(session_id)
}

async fn session_message_is_authorized(
    msg: &ClientMessage,
    context: &ClientDispatchContext<'_>,
) -> bool {
    let (session_id, generation) = match guard(msg) {
        Guard::Handler | Guard::PeerMember | Guard::WindowControl | Guard::Focus => return true,
        Guard::Session(session_id) => (session_id, None),
        Guard::Input { session_id, generation } => (session_id, Some(generation)),
    };
    let allowed =
        session_owned_by_window(&context.server.workspace_manager, session_id, context.window_id)
            .await;
    if !allowed {
        debug!(
            %session_id,
            window_id = %context.window_id,
            "dropping session mutation from a window that no longer owns the session"
        );
        return false;
    }
    match generation {
        Some(generation) => input_generation_present(generation, context).await,
        None => true,
    }
}

async fn dispatch_session_message(msg: ClientMessage, context: &mut ClientDispatchContext<'_>) {
    if !session_message_is_authorized(&msg, context).await {
        return;
    }
    match msg {
        ClientMessage::CreateSession {
            workspace_id,
            split_direction,
            cwd,
            size,
            command,
            ai_launch,
            shell_tool,
            env_envelope_id,
        } => {
            handle_create_session(
                CreateSessionRequest {
                    workspace_id,
                    split_direction,
                    cwd,
                    size,
                    command,
                    ai_launch,
                    shell_tool,
                    env_envelope_id,
                },
                context,
            )
            .await;
            session_access::notify_desktop_window(context.server, context.window_id).await;
            ci_replay::refresh_window(context.server, context.window_id).await;
        }
        ClientMessage::PasteInput { session_id, text, generation } => {
            handle_paste_input(session_id, &text, generation, context).await;
        }
        ClientMessage::KeyInput { session_id, data, dismisses_attention, generation } => {
            handle_key_input(
                session_id,
                (&data, generation),
                dismisses_attention,
                &context.server.live_sessions,
                context.writer,
            )
            .await;
        }
        ClientMessage::CloseSession { session_id } => {
            handle_close_session(session_id, context.server, context.writer).await;
            context.server.workspace_manager.write().await.remove_session_from_window(session_id);
        }
        ClientMessage::Resize { session_id, size } => {
            handle_resize_message(session_id, size, context).await;
        }
        ClientMessage::AttachSessions { session_ids, dimensions } => {
            handle_attach_sessions(&session_ids, &dimensions, context).await;
        }
        ClientMessage::ConfigReloaded => {
            handle_config_reloaded(context.server).await;
        }
        ClientMessage::FocusChanged { gained, lost } => {
            let gained = owned_session_id(context, gained).await;
            let lost = owned_session_id(context, lost).await;
            handle_focus_changed(gained, lost, &context.server.live_sessions, context.writer).await;
        }
        ClientMessage::SearchRequest { session_id, query, limit } => {
            handle_search_request(session_id, query, limit, context).await;
        }
        ClientMessage::SearchClosed { session_id } => {
            handle_search_closed(session_id, context).await;
        }
        other => debug!(?other, "ignored non-session client message in session dispatcher"),
    }
}

async fn dispatch_workspace_message(msg: ClientMessage, context: &mut ClientDispatchContext<'_>) {
    match msg {
        ClientMessage::Subscribe { session_ids } => {
            handle_subscribe_message(&session_ids, context).await;
        }
        ClientMessage::RequestSnapshot { session_id } => {
            handle_request_snapshot_message(session_id, context).await;
        }
        ClientMessage::CreateWorkspace => {
            handle_create_workspace(&context.server.workspace_manager, context.writer).await;
        }
        ClientMessage::MoveSession { session_id, target_workspace } => {
            handle_move_session(session_id, target_workspace, context).await;
        }
        ClientMessage::CloseWorkspace { workspace_id } => {
            handle_close_workspace(workspace_id, context).await;
        }
        ClientMessage::ListSessions => {
            handle_list_sessions(
                &context.server.live_sessions,
                &context.server.workspace_manager,
                context.writer,
                context.window_id,
                context.is_remote,
            )
            .await;
            replay_agent_activity(context.server, context.window_id).await;
        }
        ClientMessage::RequestBeadsBoard { workspace_id, protocol_version } => {
            handle_request_beads_board(workspace_id, protocol_version, context).await;
        }
        ClientMessage::RequestBeadsIssueDetail { workspace_id, issue_id } => {
            handle_request_beads_issue_detail(workspace_id, issue_id, context).await;
        }
        ClientMessage::RequestBeadsEpicGraph { workspace_id, epic_id } => {
            handle_request_beads_epic_graph(workspace_id, epic_id, context).await;
        }
        ClientMessage::BeadsIssueWrite {
            workspace_id,
            issue_id,
            verb,
            guards,
            expected_project_root,
        } => {
            handle_beads_issue_write(
                (workspace_id, expected_project_root),
                issue_id,
                verb,
                guards,
                context,
            )
            .await;
        }
        ClientMessage::ReportWorkspaceTree { tree } => {
            handle_report_workspace_tree(tree, context).await;
        }
        other => debug!(?other, "ignored non-workspace client message in workspace dispatcher"),
    }
}

/// Close an empty workspace. Dispatch has already dropped the frame from a
/// peer that no longer belongs to its window ([`Guard::PeerMember`]); a peer
/// that does closes only a workspace that is not another window's, the rule
/// [`handle_create_session`] applies to the workspace a peer launches into.
async fn handle_close_workspace(workspace_id: WorkspaceId, context: &ClientDispatchContext<'_>) {
    let mut workspaces = context.server.workspace_manager.write().await;
    if context.is_remote && !workspaces.accepts_remote_session(context.window_id, workspace_id) {
        debug!(
            %workspace_id,
            window_id = %context.window_id,
            "ignoring a peer's close of a workspace that belongs to another window"
        );
        return;
    }
    workspaces.close_workspace(workspace_id);
}

async fn handle_move_session(
    session_id: SessionId,
    target_workspace: WorkspaceId,
    context: &ClientDispatchContext<'_>,
) {
    let server = context.server;
    if !session_owned_by_window(&server.workspace_manager, session_id, context.window_id).await {
        return;
    }
    // SessionList and handoff must see the same membership as the region tree.
    let messages = {
        let mut sessions = server.live_sessions.write().await;
        let mut wm = server.workspace_manager.write().await;
        let Some(messages) = wm.move_session(session_id, target_workspace) else { return };
        if let Some(live) = sessions.get_mut(&session_id) {
            live.workspace_id = target_workspace;
        }
        messages
    };
    publish_workspace_names(
        &server.window_shares,
        &server.workspace_manager,
        context.window_id,
        messages,
    )
    .await;
    ci_replay::refresh_window(server, context.window_id).await;
}

async fn handle_subscribe_message(session_ids: &[SessionId], context: &ClientDispatchContext<'_>) {
    let cap = session_ids.len().min(MAX_SUBSCRIBE_IDS);
    let ids = session_ids.get(..cap).unwrap_or(session_ids);
    let owned = owned_session_ids(context, ids).await;
    if handle_subscribe(
        &owned,
        &context.server.workspace_manager,
        context.writer,
        &context.server.live_sessions,
    )
    .await
    {
        ci_replay::refresh_window(context.server, context.window_id).await;
    }
}

async fn handle_request_snapshot_message(
    session_id: SessionId,
    context: &ClientDispatchContext<'_>,
) {
    if session_owned_by_window(&context.server.workspace_manager, session_id, context.window_id)
        .await
    {
        handle_request_snapshot(session_id, context.writer, &context.server.live_sessions).await;
    }
}

async fn handle_report_workspace_tree(
    tree: WorkspaceTreeNode,
    context: &ClientDispatchContext<'_>,
) {
    debug!(window_id = %context.window_id, "received workspace tree from client");
    let mut workspaces = context.server.workspace_manager.write().await;
    if !workspaces.reported_tree_belongs_to_window(context.window_id, &tree) {
        debug!(
            window_id = %context.window_id,
            "ignoring workspace tree that names sessions now owned by another window"
        );
        return;
    }
    apply_tab_order_from_tree(&mut workspaces, &tree);
    workspaces.set_workspace_tree(tree.clone());
    let messages = workspaces.set_window_tree(context.window_id, tree);
    drop(workspaces);
    if !messages.is_empty() {
        publish_workspace_names(
            &context.server.window_shares,
            &context.server.workspace_manager,
            context.window_id,
            messages,
        )
        .await;
        ci_replay::refresh_window(context.server, context.window_id).await;
    }
}

/// Topology changes can rename a region without any new PTY output. The name
/// may change again before a connection is served, so check it at enqueue time.
async fn publish_workspace_names(
    shares: &WindowShares,
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    window: WindowId,
    messages: Vec<ServerMessage>,
) {
    let writers =
        shares.read().await.get(&window).map(WindowShare::all_writers).unwrap_or_default();
    for writer in writers {
        let queue = writer.queue();
        let workspaces = workspace_manager.read().await;
        for message in &messages {
            if let ServerMessage::WorkspaceNamed { workspace_id, project_root, .. } = message
                && workspaces.window_contains_workspace(window, *workspace_id)
                && workspaces.window_workspace_root(window, *workspace_id)
                    == project_root.as_deref()
            {
                queue.enqueue(message);
            }
        }
    }
}

// @lat: [[client#Client#Beads Board CLI Data Source]]
async fn handle_request_beads_board(
    workspace_id: WorkspaceId,
    protocol_version: u32,
    context: &ClientDispatchContext<'_>,
) {
    if protocol_version != BEADS_BOARD_PROTOCOL_VERSION {
        send_message(
            context.writer,
            &ServerMessage::BeadsBoard {
                workspace_id,
                protocol_version: BEADS_BOARD_PROTOCOL_VERSION,
                state: BeadsBoardState::Unavailable {
                    message: "Scribe Beads-board protocol version mismatch".into(),
                },
            },
        )
        .await;
        return;
    }

    let project_root = context
        .server
        .workspace_manager
        .read()
        .await
        .window_workspace_root(context.window_id, workspace_id)
        .map(Path::to_path_buf);
    let Some(project_root) = project_root else {
        send_message(
            context.writer,
            &ServerMessage::BeadsBoard {
                workspace_id,
                protocol_version,
                state: BeadsBoardState::NotDetected,
            },
        )
        .await;
        return;
    };

    let lookup = context.server.beads_boards.lookup(&project_root).await;
    send_project_read(
        &context.server.workspace_manager,
        (context.window_id, workspace_id),
        &project_root,
        context.writer,
        &ServerMessage::BeadsBoard { workspace_id, protocol_version, state: lookup.state },
    )
    .await;

    if lookup.refresh {
        let asker = (context.window_id, workspace_id, Arc::clone(context.writer));
        spawn_beads_board_refresh(context.server, project_root, lookup.key, Some(asker));
    }
}

/// Finish the read that [`BeadsBoardCache::lookup`] reserved and send what
/// it found to every local window on the root, whoever started it, and to
/// `asker` when a connection did. The cache lets one read run at a time, so
/// a window that asked while another's was under way was answered with the
/// old board and no read of its own; this is where it gets the new one.
fn spawn_beads_board_refresh(
    server: &IpcServerState,
    project_root: PathBuf,
    key: PathBuf,
    asker: Option<(WindowId, WorkspaceId, SharedWriter)>,
) {
    let cache = server.beads_boards.clone();
    let workspace_manager = Arc::clone(&server.workspace_manager);
    let window_shares = Arc::clone(&server.window_shares);
    tokio::spawn(async move {
        let state = Box::pin(cache.refresh(key)).await;
        push_beads_board_for_root(&workspace_manager, &window_shares, &project_root, state, asker)
            .await;
    });
}

async fn handle_request_beads_issue_detail(
    workspace_id: WorkspaceId,
    issue_id: String,
    context: &ClientDispatchContext<'_>,
) {
    let Some(project_root) = beads_detail_request_root(
        &context.server.workspace_manager,
        &context.server.window_shares,
        BeadsDetailRequest {
            window_id: context.window_id,
            writer: context.writer,
            is_remote: context.is_remote,
            workspace_id,
        },
    )
    .await
    else {
        debug!(
            window_id = %context.window_id,
            %workspace_id,
            "ignoring unauthorized Beads issue-detail request"
        );
        return;
    };

    let reply = match load_issue_detail(&project_root, &issue_id).await {
        Ok(DetailLoadResult::Found(detail)) => {
            ServerMessage::BeadsIssueDetail { workspace_id, issue_id, detail: Some(detail) }
        }
        Ok(DetailLoadResult::NotFound) => {
            ServerMessage::BeadsIssueDetail { workspace_id, issue_id, detail: None }
        }
        Err(error) => {
            tracing::warn!(root = %project_root.display(), %issue_id, %error, "Beads issue-detail query failed");
            ServerMessage::Error { message: error, create_launch_id: None }
        }
    };
    send_project_read(
        &context.server.workspace_manager,
        (context.window_id, workspace_id),
        &project_root,
        context.writer,
        &reply,
    )
    .await;
}

async fn handle_request_beads_epic_graph(
    workspace_id: WorkspaceId,
    epic_id: String,
    context: &ClientDispatchContext<'_>,
) {
    let Some(project_root) = beads_detail_request_root(
        &context.server.workspace_manager,
        &context.server.window_shares,
        BeadsDetailRequest {
            window_id: context.window_id,
            writer: context.writer,
            is_remote: context.is_remote,
            workspace_id,
        },
    )
    .await
    else {
        debug!(
            window_id = %context.window_id,
            %workspace_id,
            "ignoring unauthorized Beads epic-graph request"
        );
        return;
    };

    let outcome = context.server.beads_boards.epic_graph(&project_root, &epic_id).await;
    match &outcome {
        BeadsEpicGraphOutcome::NoGraph { reason } => {
            info!(
                root = %project_root.display(),
                %epic_id,
                ?reason,
                "Beads Flow graph refused"
            );
        }
        BeadsEpicGraphOutcome::Unavailable { message } => {
            warn!(
                root = %project_root.display(),
                %epic_id,
                %message,
                "Beads Flow graph unavailable"
            );
        }
        BeadsEpicGraphOutcome::Graph(_) => {}
    }
    send_project_read(
        &context.server.workspace_manager,
        (context.window_id, workspace_id),
        &project_root,
        context.writer,
        &ServerMessage::BeadsEpicGraph { workspace_id, epic_id, outcome },
    )
    .await;
}

async fn handle_beads_issue_write(
    (workspace_id, expected_project_root): (WorkspaceId, Option<PathBuf>),
    issue_id: String,
    verb: BeadsIssueWrite,
    guards: BeadsIssueWriteGuards,
    context: &ClientDispatchContext<'_>,
) {
    let project_root = {
        let shares = context.server.window_shares.read().await;
        let workspaces = context.server.workspace_manager.read().await;
        if !beads_detail_connection_available(
            shares.get(&context.window_id),
            context.writer,
            context.is_remote,
        ) || !workspaces.window_contains_workspace(context.window_id, workspace_id)
        {
            return;
        }
        workspaces
            .window_workspace_root(context.window_id, workspace_id)
            .filter(|root| Some(*root) == expected_project_root.as_deref())
            .map(Path::to_path_buf)
    };
    let Some(project_root) = project_root else {
        send_beads_write_result(
            context,
            workspace_id,
            issue_id,
            expected_project_root,
            BeadsIssueWriteResult::PreconditionFailed,
        )
        .await;
        return;
    };
    let outcome = if BeadsBoardCache::write_available() {
        context.server.beads_boards.write_issue(&project_root, &issue_id, &verb, &guards).await
    } else {
        crate::beads_board::BeadsIssueWriteOutcome {
            result: BeadsIssueWriteResult::Failed {
                reason: "bd is not installed or executable".into(),
                timed_out: false,
            },
            lock: None,
        }
    };
    send_beads_write_result(
        context,
        workspace_id,
        issue_id,
        expected_project_root,
        outcome.result.clone(),
    )
    .await;

    let BeadsIssueWriteResult::Applied { generation } = outcome.result else {
        return;
    };
    let Some(lock) = outcome.lock else {
        return;
    };
    let key = project_root.canonicalize().unwrap_or_else(|_| project_root.clone());
    let cache = context.server.beads_boards.clone();
    let workspace_manager = Arc::clone(&context.server.workspace_manager);
    let window_shares = Arc::clone(&context.server.window_shares);
    tokio::spawn(async move {
        let state = cache.refresh_after_write(key, generation, lock).await;
        push_beads_board_for_root(&workspace_manager, &window_shares, &project_root, state, None)
            .await;
    });
}

/// A write acknowledges the original request even after a project switch. Never
/// redirect the outcome to a replacement connection or send it after displacement.
async fn send_beads_write_result(
    context: &ClientDispatchContext<'_>,
    workspace_id: WorkspaceId,
    issue_id: String,
    project_root: Option<PathBuf>,
    result: BeadsIssueWriteResult,
) {
    let queue = context.writer.queue();
    let shares = context.server.window_shares.read().await;
    if beads_detail_connection_available(
        shares.get(&context.window_id),
        context.writer,
        context.is_remote,
    ) {
        queue.enqueue(&ServerMessage::BeadsIssueWriteResult {
            workspace_id,
            issue_id,
            result,
            project_root,
        });
    }
}

/// Beads read frames name only the physical region. Recheck its project after the
/// asynchronous read, holding the guard through the non-blocking enqueue.
async fn send_project_read(
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    (window, workspace): (WindowId, WorkspaceId),
    root: &Path,
    writer: &SharedWriter,
    message: &ServerMessage,
) {
    let queue = writer.queue();
    let wm = workspace_manager.read().await;
    if wm.window_workspace_root(window, workspace) == Some(root) {
        queue.enqueue(message);
    }
}

/// Send a board to every local window on `project_root`, and to `also`, a
/// connection that asked for it, unless it is already one of those.
async fn push_beads_board_for_root(
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    window_shares: &WindowShares,
    project_root: &Path,
    state: BeadsBoardState,
    also: Option<(WindowId, WorkspaceId, SharedWriter)>,
) {
    let placements =
        workspace_manager.read().await.window_workspaces_for_project_root(project_root);
    let mut recipients = {
        let shares = window_shares.read().await;
        placements
            .into_iter()
            .filter_map(|(window_id, workspace_id)| {
                let share = shares.get(&window_id)?;
                let local = share.local_participant()?;
                beads_detail_connection_available(Some(share), &local.writer, false)
                    .then(|| (window_id, workspace_id, Arc::clone(&local.writer)))
            })
            .collect::<Vec<_>>()
    };
    if let Some(asker) = also
        && !recipients
            .iter()
            .any(|(_, workspace, writer)| *workspace == asker.1 && Arc::ptr_eq(writer, &asker.2))
    {
        recipients.push(asker);
    }
    for (window_id, workspace_id, writer) in recipients {
        send_project_read(
            workspace_manager,
            (window_id, workspace_id),
            project_root,
            &writer,
            &ServerMessage::BeadsBoard {
                workspace_id,
                protocol_version: BEADS_BOARD_PROTOCOL_VERSION,
                state: state.clone(),
            },
        )
        .await;
    }
}

fn beads_detail_connection_available(
    share: Option<&WindowShare>,
    writer: &SharedWriter,
    is_remote: bool,
) -> bool {
    !is_remote
        && share.is_some_and(|share| {
            matches!(share.mode, scribe_config::SharingMode::SingleController)
                && share.is_owner_connection(writer)
        })
}

/// Store one live agent's exact Beads issue binding and publish it only to the
/// local single-controller owner of that session's window.
///
/// Hook ingress calls this seam for its future `issue_focused` event. A missing
/// session is deliberately a no-op: helper processes can outlive their PTY.
/// The local-owner gate matches Flow graph admission, so a remote or shared
/// participant never learns which issue an agent is working on.
pub async fn set_focused_issue(
    session_id: SessionId,
    issue_id: Option<String>,
    live_sessions: &LiveSessionRegistry,
    window_shares: &WindowShares,
) {
    let window_id = {
        let mut sessions = live_sessions.write().await;
        let Some(session) = sessions.get_mut(&session_id) else {
            return;
        };
        if session.focused_issue == issue_id {
            return;
        }
        session.focused_issue.clone_from(&issue_id);
        session.env_window_id
    };

    let recipient = focused_issue_recipient(window_id, window_shares).await;
    if let Some(writer) = recipient {
        send_message(&writer, &ServerMessage::IssueFocused { session_id, issue_id }).await;
    }
}

/// Return the one connection allowed to receive agent liveness for `window_id`.
///
/// Deliberately selects the registered local owner rather than a session sink:
/// a session can temporarily have multiple sinks during sharing, but Flow's
/// liveness contract is local-only and unshared.
async fn focused_issue_recipient(
    window_id: WindowId,
    window_shares: &WindowShares,
) -> Option<SharedWriter> {
    let shares = window_shares.read().await;
    let share = shares.get(&window_id)?;
    let local = share.local_participant()?;
    beads_detail_connection_available(Some(share), &local.writer, false)
        .then(|| Arc::clone(&local.writer))
}

struct BeadsDetailRequest<'a> {
    window_id: WindowId,
    writer: &'a SharedWriter,
    is_remote: bool,
    workspace_id: WorkspaceId,
}

async fn beads_detail_request_root(
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    window_shares: &WindowShares,
    request: BeadsDetailRequest<'_>,
) -> Option<PathBuf> {
    let allowed = {
        let shares = window_shares.read().await;
        beads_detail_connection_available(
            shares.get(&request.window_id),
            request.writer,
            request.is_remote,
        )
    };
    if !allowed {
        return None;
    }

    let workspaces = workspace_manager.read().await;
    workspaces.window_workspace_root(request.window_id, request.workspace_id).map(Path::to_path_buf)
}

/// Window-scoped requests, plus those that act on this machine's app rather
/// than on a window: quitting every client, installing or dismissing an update,
/// checking for one, listing releases and probing the keystore. A peer controls
/// windows, so [`remote_access`] drops those from a remote connection before
/// they get here.
async fn dispatch_window_message(msg: ClientMessage, context: &mut ClientDispatchContext<'_>) {
    match msg {
        ClientMessage::CloseWindow { window_id: target_window } => {
            handle_close_window(target_window, context).await;
        }
        ClientMessage::QuitAll => {
            handle_quit_all(context.window_id, &context.server.window_shares).await;
        }
        ClientMessage::TriggerUpdate => {
            info!(window_id = %context.window_id, "client triggered update");
            context.server.updater_handle.trigger();
        }
        ClientMessage::DismissUpdate => {
            info!(window_id = %context.window_id, "client dismissed update notification");
            context.server.updater_handle.dismiss();
        }
        ClientMessage::DismissCiRun { repo_root, head_sha } => {
            dismiss_ci_run(context, repo_root, head_sha).await;
        }
        ClientMessage::SetCiRunDetailsInterest { repo_root, head_sha, interested } => {
            set_ci_detail_interest(context, repo_root, head_sha, interested).await;
        }
        ClientMessage::CheckForUpdates => {
            handle_check_for_updates(context).await;
        }
        ClientMessage::ListReleases => {
            handle_list_releases_msg(context).await;
        }
        ClientMessage::ListWindows => {
            handle_list_windows(
                &context.server.window_shares,
                &context.server.workspace_manager,
                context.writer,
            )
            .await;
        }
        ClientMessage::DispatchAction { window_id: target_window_id, action } => {
            handle_dispatch_action(
                target_window_id,
                action,
                &context.server.window_shares,
                context.window_id,
                context.writer,
            )
            .await;
        }
        ClientMessage::ActionCompleted { correlation_id, outcome, created_session_id } => {
            if !context.server.agent_api.complete_action(
                action_client_key(context.writer),
                correlation_id,
                outcome,
                created_session_id,
            ) {
                debug!(correlation_id, "ignored unknown or stale action completion");
            }
        }
        ClientMessage::AgentPromptResponse { prompt_id, decision } => {
            handle_agent_prompt_response(context, prompt_id, decision).await;
        }
        ClientMessage::EnvPreflight => {
            handle_env_preflight(context.writer).await;
        }
        ClientMessage::TransferWorkspace { transfer_id, workspace_id, target_window_id } => {
            handle_transfer_workspace(transfer_id, workspace_id, target_window_id, context).await;
        }
        message @ ClientMessage::MoveWorkspace { .. } => {
            handle_workspace_move_message(message, context).await;
        }
        message @ ClientMessage::TransferTab { .. } => {
            handle_transfer_tab(message, context).await;
        }
        other => debug!(?other, "ignored non-window client message in window dispatcher"),
    }
}

// ── Workspace transfer (spec 029) ────────────────────────────────────

/// Env coordinates one moved session's envelope must be re-bound from.
struct EnvRebind {
    session_id: SessionId,
    source_window: WindowId,
    target_window: WindowId,
    launch_id: String,
}

#[cfg(test)]
thread_local! {
    /// Test-only fault injection: the 0-based env-staging call index that
    /// fails, exercising the pre-commit `EnvironmentRebindFailed` path
    /// deterministically (the on-disk staging is separately covered by the
    /// pure copy tests in `env_store::store`).
    static TRANSFER_ENV_FAIL_AT: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    static TRANSFER_ENV_STAGE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

async fn stage_env_rebind(rebind: &EnvRebind) -> Result<bool, crate::env_store::store::StoreError> {
    #[cfg(test)]
    {
        let call = TRANSFER_ENV_STAGE_CALLS.with(|calls| {
            let call = calls.get();
            calls.set(call + 1);
            call
        });
        if TRANSFER_ENV_FAIL_AT.with(std::cell::Cell::get) == Some(call) {
            return Err(crate::env_store::store::StoreError::Io(std::io::Error::other(
                "injected env staging failure",
            )));
        }
    }
    crate::env_store::store::stage_envelope_transfer(
        rebind.source_window,
        rebind.target_window,
        &rebind.launch_id,
    )
    .await
}

/// Discard staged target-coordinate envelope copies after a pre-commit
/// failure or a lost commit race. Best-effort: `delete_envelope` is
/// idempotent and takes the DEK with the file, so leftovers are at worst
/// collectable garbage — never a broken restore.
async fn discard_staged_env_rebinds(rebinds: &[EnvRebind]) {
    for rebind in rebinds {
        if let Err(error) =
            crate::env_store::store::delete_envelope(rebind.target_window, &rebind.launch_id).await
        {
            warn!(
                session_id = %rebind.session_id,
                target_window = %rebind.target_window,
                launch_id = %rebind.launch_id,
                "failed to discard a staged env copy: {error}"
            );
        }
    }
}

/// One `TransferWorkspace` request: run the gated transaction and answer
/// with the correlated typed result.
async fn handle_transfer_workspace(
    transfer_id: u64,
    workspace_id: WorkspaceId,
    target_window_id: WindowId,
    context: &mut ClientDispatchContext<'_>,
) {
    let result = run_workspace_transfer(transfer_id, workspace_id, target_window_id, context).await;
    send_message(context.writer, &ServerMessage::WorkspaceTransferResult { transfer_id, result })
        .await;
}

/// The gated, idempotent transfer transaction (spec 029 US2/C4).
///
/// Holds the transfer gate for the whole transaction so the handoff
/// snapshotter and agent world capture see strictly pre- or post-transfer
/// state. Every result — commit or refusal — is recorded in the bounded
/// ledger, so a retry with the same client-minted `transfer_id` replays the
/// recorded outcome instead of re-executing (or spuriously refusing) it.
async fn run_workspace_transfer(
    transfer_id: u64,
    workspace_id: WorkspaceId,
    target_window_id: WindowId,
    context: &mut ClientDispatchContext<'_>,
) -> WorkspaceTransferResult {
    let gate = Arc::clone(&context.server.workspace_transfers);
    let mut transfers = gate.lock().await;
    if let Some(recorded) = transfers.recorded(transfer_id) {
        debug!(transfer_id, "replaying recorded workspace-transfer result");
        return recorded;
    }
    let handoff_in_progress = transfers.handoff_in_progress();
    let result =
        execute_workspace_transfer(workspace_id, target_window_id, context, handoff_in_progress)
            .await;
    transfers.record(transfer_id, result);
    result
}

/// A participant of a window a session is leaving or arriving in: its
/// connection, and whether it is a remote one.
type TransferViewer = (SharedWriter, bool);

struct TransferCommit {
    moved: Vec<SessionId>,
    viewers: Vec<TransferViewer>,
    /// The moved sessions that were live at the commit and so were re-homed.
    rehomed: Vec<SessionId>,
}

/// Refusal validation, staged env re-bind, and the in-gate commit. Any
/// refusal, before or at the commit point, leaves the source window
/// byte-identical; the fallible env I/O is staged before the commit so the
/// in-gate registry mutation itself is infallible in-memory state.
async fn execute_workspace_transfer(
    workspace_id: WorkspaceId,
    target_window_id: WindowId,
    context: &mut ClientDispatchContext<'_>,
    handoff_in_progress: bool,
) -> WorkspaceTransferResult {
    let candidates = match validate_workspace_transfer_request(
        workspace_id,
        target_window_id,
        context,
        handoff_in_progress,
    )
    .await
    {
        Ok(candidates) => candidates,
        Err(reason) => return WorkspaceTransferResult::Refused { reason },
    };
    let env_rebinds = match stage_workspace_transfer_env(
        context.server,
        workspace_id,
        &candidates,
        target_window_id,
    )
    .await
    {
        Ok(rebinds) => rebinds,
        Err(reason) => return WorkspaceTransferResult::Refused { reason },
    };
    let commit =
        match commit_workspace_transfer(workspace_id, target_window_id, context, &candidates).await
        {
            Ok(commit) => commit,
            Err(reason) => {
                return refuse_after_staging(reason, &env_rebinds).await;
            }
        };
    finalize_workspace_transfer(context, commit, &env_rebinds, target_window_id).await;
    WorkspaceTransferResult::Transferred
}

async fn validate_workspace_transfer_request(
    workspace_id: WorkspaceId,
    target_window_id: WindowId,
    context: &ClientDispatchContext<'_>,
    handoff_in_progress: bool,
) -> Result<Vec<SessionId>, WorkspaceTransferRefusal> {
    if handoff_in_progress {
        return Err(WorkspaceTransferRefusal::HandoffInProgress);
    }
    let server = context.server;
    let source_window = context.window_id;
    {
        let shares = server.window_shares.read().await;
        validate_transfer_control(
            &shares,
            (source_window, target_window_id),
            context.writer,
            Cap::WorkspaceTransfer,
        )?;
    }
    server.workspace_manager.read().await.validate_workspace_transfer(
        source_window,
        workspace_id,
        target_window_id,
    )
}

async fn stage_workspace_transfer_env(
    server: &IpcServerState,
    workspace_id: WorkspaceId,
    candidates: &[SessionId],
    target_window_id: WindowId,
) -> Result<Vec<EnvRebind>, WorkspaceTransferRefusal> {
    let env_rebinds: Vec<EnvRebind> = {
        let sessions = server.live_sessions.read().await;
        candidates
            .iter()
            .filter_map(|&session_id| {
                let session = sessions.get(&session_id)?;
                let launch_id = session.env_envelope_id.clone()?;
                Some(EnvRebind {
                    session_id,
                    source_window: session.env_window_id,
                    target_window: target_window_id,
                    launch_id,
                })
            })
            .collect()
    };
    for (staged, rebind) in env_rebinds.iter().enumerate() {
        if let Err(error) = stage_env_rebind(rebind).await {
            warn!(
                %workspace_id,
                session_id = %rebind.session_id,
                launch_id = %rebind.launch_id,
                "workspace transfer refused: env re-bind staging failed: {error}"
            );
            discard_staged_env_rebinds(env_rebinds.get(..=staged).unwrap_or(&[])).await;
            return Err(WorkspaceTransferRefusal::EnvironmentRebindFailed);
        }
    }
    Ok(env_rebinds)
}

async fn commit_workspace_transfer(
    workspace_id: WorkspaceId,
    target_window_id: WindowId,
    context: &ClientDispatchContext<'_>,
    candidates: &[SessionId],
) -> Result<TransferCommit, WorkspaceTransferRefusal> {
    let server = context.server;
    let source_window = context.window_id;
    let mut sessions = server.live_sessions.write().await;
    let shares = server.window_shares.read().await;
    let mut wm = server.workspace_manager.write().await;

    let share = validate_transfer_control(
        &shares,
        (source_window, target_window_id),
        context.writer,
        Cap::WorkspaceTransfer,
    )?;
    if !candidates.iter().all(|session_id| sessions.contains_key(session_id)) {
        return Err(WorkspaceTransferRefusal::NotWorkspaceOwner);
    }

    let moved = wm.transfer_workspace(source_window, workspace_id, target_window_id)?;
    // A whole-workspace transfer keeps the workspace id.
    Ok(commit_transferred_sessions(&mut sessions, share, moved, (target_window_id, None)))
}

/// Whether `writer` may transfer out of `source_window` into a window that
/// does not exist yet. The request check and the commit-time recheck of both
/// `TransferWorkspace` and `TransferTab` (which differ only in `capability`)
/// answer through this, in one order: capability, window control, then the
/// target-id collision. Returns the source share the commit severs.
fn validate_transfer_control<'a>(
    shares: &'a HashMap<WindowId, WindowShare>,
    (source_window, target_window): (WindowId, WindowId),
    writer: &SharedWriter,
    capability: Cap,
) -> Result<&'a WindowShare, WorkspaceTransferRefusal> {
    let Some(share) = shares.get(&source_window) else {
        return Err(WorkspaceTransferRefusal::NoWindowControl);
    };
    let capable = share
        .participant_for_writer(writer)
        .is_some_and(|participant| participant.caps().has(capability));
    if !capable {
        return Err(WorkspaceTransferRefusal::CapabilityAbsent);
    }
    if !share_connection_may_manage(share, writer) {
        return Err(WorkspaceTransferRefusal::NoWindowControl);
    }
    if shares.contains_key(&target_window) {
        return Err(WorkspaceTransferRefusal::TargetWindowIdCollision);
    }
    Ok(share)
}

/// Registry bookkeeping for a committed transfer into a fresh window, shared
/// by `TransferWorkspace` and `TransferTab`. Called strictly after the
/// workspace-manager commit point, under the caller's gate-held guards (live
/// sessions write -> window shares): it takes no lock and cannot refuse.
fn commit_transferred_sessions(
    sessions: &mut HashMap<SessionId, LiveSession>,
    source_share: &WindowShare,
    moved: Vec<SessionId>,
    (target_window, target_workspace): (WindowId, Option<WorkspaceId>),
) -> TransferCommit {
    let viewers = transfer_viewers(source_share);
    let mut rehomed = Vec::with_capacity(moved.len());
    for &session_id in &moved {
        if let Some(session) = sessions.get_mut(&session_id) {
            rehome_session(session, (target_window, target_workspace), &viewers);
            rehomed.push(session_id);
        }
    }
    TransferCommit { moved, viewers, rehomed }
}

/// Discard target-coordinate env staging and build the typed refusal. Called
/// only before the commit point.
async fn refuse_after_staging(
    reason: WorkspaceTransferRefusal,
    env_rebinds: &[EnvRebind],
) -> WorkspaceTransferResult {
    discard_staged_env_rebinds(env_rebinds).await;
    WorkspaceTransferResult::Refused { reason }
}

/// Post-commit bookkeeping, still under the transfer gate: env-store
/// re-binding, old-coordinate env cleanup, viewer session-list refresh, and
/// activity-lease re-broadcast. All steps are infallible or best-effort — the
/// atomic registry move is already committed.
async fn finalize_workspace_transfer(
    context: &mut ClientDispatchContext<'_>,
    commit: TransferCommit,
    env_rebinds: &[EnvRebind],
    target_window_id: WindowId,
) {
    let server = context.server;
    let source_window = context.window_id;
    let TransferCommit { moved, viewers, rehomed } = commit;

    cleanup_rehomed_routes(server, &rehomed, env_rebinds).await;

    ci_replay::refresh_window(server, source_window).await;
    // Refresh every remaining source connection over existing frames so
    // mixed-version viewers degrade gracefully: the moved sessions leave
    // their session list and the collapsed source tree replaces the old one.
    for (writer, is_remote) in &viewers {
        handle_list_sessions(
            &server.live_sessions,
            &server.workspace_manager,
            writer,
            source_window,
            *is_remote,
        )
        .await;
    }

    // Re-announce in-flight agent activity leases; the forwarder resolves
    // each session's window at send time, which is now the destination.
    server.agent_api.activity().rebroadcast_active(&moved);
    for session_id in &moved {
        mobile_control::after_control_change(server, *session_id).await;
    }
    session_access::notify_desktop_window(server, source_window).await;
    session_access::notify_desktop_window(server, target_window_id).await;

    info!(
        source_window = %source_window,
        target_window = %target_window_id,
        sessions = moved.len(),
        "workspace transfer committed"
    );
}

// ── Tab transfer (spec: tear one tab into a fresh window) ────────────

/// One `TransferTab` request: run the gated, idempotent transaction and answer
/// with the correlated typed result (shared with `TransferWorkspace`).
async fn handle_transfer_tab(message: ClientMessage, context: &mut ClientDispatchContext<'_>) {
    let ClientMessage::TransferTab { transfer_id, workspace_id, tab_session_id, target_window_id } =
        message
    else {
        return;
    };
    let result =
        run_tab_transfer(transfer_id, workspace_id, tab_session_id, target_window_id, context)
            .await;
    send_message(context.writer, &ServerMessage::WorkspaceTransferResult { transfer_id, result })
        .await;
}

/// The gated, idempotent tab-transfer transaction. Reuses the
/// `TransferWorkspace` gate and ledger (both keyed by the client-minted
/// `transfer_id`), so a retry replays the recorded outcome.
async fn run_tab_transfer(
    transfer_id: u64,
    workspace_id: WorkspaceId,
    tab_session_id: SessionId,
    target_window_id: WindowId,
    context: &mut ClientDispatchContext<'_>,
) -> WorkspaceTransferResult {
    let gate = Arc::clone(&context.server.workspace_transfers);
    let mut transfers = gate.lock().await;
    if let Some(recorded) = transfers.recorded(transfer_id) {
        debug!(transfer_id, "replaying recorded tab-transfer result");
        return recorded;
    }
    let handoff_in_progress = transfers.handoff_in_progress();
    let result = execute_tab_transfer(
        workspace_id,
        tab_session_id,
        target_window_id,
        context,
        handoff_in_progress,
    )
    .await;
    transfers.record(transfer_id, result);
    result
}

async fn execute_tab_transfer(
    workspace_id: WorkspaceId,
    tab_session_id: SessionId,
    target_window_id: WindowId,
    context: &mut ClientDispatchContext<'_>,
    handoff_in_progress: bool,
) -> WorkspaceTransferResult {
    let candidates = match validate_tab_transfer_request(
        workspace_id,
        tab_session_id,
        target_window_id,
        context,
        handoff_in_progress,
    )
    .await
    {
        Ok(candidates) => candidates,
        Err(reason) => return WorkspaceTransferResult::Refused { reason },
    };
    let env_rebinds = match stage_workspace_transfer_env(
        context.server,
        workspace_id,
        &candidates,
        target_window_id,
    )
    .await
    {
        Ok(rebinds) => rebinds,
        Err(reason) => return WorkspaceTransferResult::Refused { reason },
    };
    let commit = match commit_tab_transfer(
        workspace_id,
        tab_session_id,
        target_window_id,
        context,
        &candidates,
    )
    .await
    {
        Ok(commit) => commit,
        Err(reason) => return refuse_after_staging(reason, &env_rebinds).await,
    };
    finalize_workspace_transfer(context, commit, &env_rebinds, target_window_id).await;
    WorkspaceTransferResult::Transferred
}

async fn validate_tab_transfer_request(
    workspace_id: WorkspaceId,
    tab_session_id: SessionId,
    target_window_id: WindowId,
    context: &ClientDispatchContext<'_>,
    handoff_in_progress: bool,
) -> Result<Vec<SessionId>, WorkspaceTransferRefusal> {
    if handoff_in_progress {
        return Err(WorkspaceTransferRefusal::HandoffInProgress);
    }
    let server = context.server;
    let source_window = context.window_id;
    {
        let shares = server.window_shares.read().await;
        validate_transfer_control(
            &shares,
            (source_window, target_window_id),
            context.writer,
            Cap::TabTransfer,
        )?;
    }
    server.workspace_manager.read().await.validate_tab_transfer(TabTransferRequest {
        source_window,
        workspace_id,
        tab_session_id,
        target_window: target_window_id,
    })
}

async fn commit_tab_transfer(
    workspace_id: WorkspaceId,
    tab_session_id: SessionId,
    target_window_id: WindowId,
    context: &ClientDispatchContext<'_>,
    candidates: &[SessionId],
) -> Result<TransferCommit, WorkspaceTransferRefusal> {
    let server = context.server;
    let source_window = context.window_id;
    let mut sessions = server.live_sessions.write().await;
    let shares = server.window_shares.read().await;
    let mut wm = server.workspace_manager.write().await;

    let share = validate_transfer_control(
        &shares,
        (source_window, target_window_id),
        context.writer,
        Cap::TabTransfer,
    )?;
    if !candidates.iter().all(|session_id| sessions.contains_key(session_id)) {
        return Err(WorkspaceTransferRefusal::NotWorkspaceOwner);
    }

    let root_cwd = sessions.get(&tab_session_id).and_then(|session| session.meta.cwd.clone());
    let (target_workspace, moved) = wm.transfer_tab(
        TabTransferRequest {
            source_window,
            workspace_id,
            tab_session_id,
            target_window: target_window_id,
        },
        root_cwd.as_deref(),
    )?;
    // A minted workspace re-files its sessions; a whole-workspace transfer
    // keeps the original id, so the re-file is a no-op there.
    let destination = (target_window_id, Some(target_workspace));
    Ok(commit_transferred_sessions(&mut sessions, share, moved, destination))
}

// ── Workspace move (existing destination window) ─────────────────────

#[derive(Clone, Copy)]
struct WorkspaceMoveCommand {
    move_id: u64,
    workspace_id: WorkspaceId,
    target_window_id: WindowId,
    target_workspace_id: WorkspaceId,
    operation: WorkspaceMoveOperation,
}

impl WorkspaceMoveCommand {
    fn manager_request(self, source_window: WindowId) -> WorkspaceMoveRequest {
        WorkspaceMoveRequest {
            source_window,
            workspace_id: self.workspace_id,
            target_window: self.target_window_id,
            target_workspace_id: self.target_workspace_id,
            operation: self.operation,
        }
    }

    /// The request as the transfer ledger records it.
    fn ledger_request(
        self,
        source_window: WindowId,
    ) -> crate::workspace_transfer::WorkspaceMoveRequest {
        crate::workspace_transfer::WorkspaceMoveRequest {
            source_window,
            workspace_id: self.workspace_id,
            target_window: self.target_window_id,
            target_workspace_id: self.target_workspace_id,
            operation: self.operation,
        }
    }

    /// Whether this is a cross-window tab move, which the tab-transfer
    /// capability additionally gates.
    fn requires_tab_transfer(self, source_window: WindowId) -> bool {
        matches!(self.operation, WorkspaceMoveOperation::MoveTab { .. })
            && self.target_window_id != source_window
    }
}

async fn handle_workspace_move_message(
    message: ClientMessage,
    context: &mut ClientDispatchContext<'_>,
) {
    let ClientMessage::MoveWorkspace {
        move_id,
        workspace_id,
        target_window_id,
        target_workspace_id,
        operation,
    } = message
    else {
        return;
    };
    handle_workspace_move(
        WorkspaceMoveCommand {
            move_id,
            workspace_id,
            target_window_id,
            target_workspace_id,
            operation,
        },
        context,
    )
    .await;
}

/// Run one existing-window move and emit its correlated acknowledgement(s).
async fn handle_workspace_move(
    command: WorkspaceMoveCommand,
    context: &mut ClientDispatchContext<'_>,
) {
    let recorded = run_workspace_move(command, context).await;
    let move_id = command.move_id;
    send_message(
        context.writer,
        &ServerMessage::WorkspaceMoveResult { move_id, result: recorded.result },
    )
    .await;
    if recorded.source_closed {
        send_message(context.writer, &ServerMessage::WindowClosed { window_id: context.window_id })
            .await;
    }
}

/// The gated, idempotent workspace-move transaction.
async fn run_workspace_move(
    command: WorkspaceMoveCommand,
    context: &mut ClientDispatchContext<'_>,
) -> RecordedWorkspaceMove {
    let gate = Arc::clone(&context.server.workspace_transfers);
    let mut transfers = gate.lock().await;
    let request = command.ledger_request(context.window_id);
    if let Some(recorded) = transfers.recorded_move(command.move_id, request) {
        debug!(move_id = command.move_id, "replaying recorded workspace-move result");
        return recorded;
    }
    if transfers.move_id_reused(command.move_id, request) {
        warn!(
            move_id = command.move_id,
            "client reused a move id for a different request; running it as a new move"
        );
    }
    let recorded = execute_workspace_move(command, context, transfers.handoff_in_progress()).await;
    transfers.record_move(command.move_id, request, recorded);
    recorded
}

fn refused_workspace_move(reason: WorkspaceMoveRefusal) -> RecordedWorkspaceMove {
    RecordedWorkspaceMove { result: WorkspaceMoveResult::Refused { reason }, source_closed: false }
}

async fn execute_workspace_move(
    command: WorkspaceMoveCommand,
    context: &mut ClientDispatchContext<'_>,
    handoff_in_progress: bool,
) -> RecordedWorkspaceMove {
    let candidates =
        match validate_workspace_move_request(command, context, handoff_in_progress).await {
            Ok(candidates) => candidates,
            Err(reason) => return refused_workspace_move(reason),
        };
    // A same-window tab move keeps every env coordinate; a cross-window one
    // (like edge insertion and swap) re-binds the moved sessions' envelopes to
    // the destination window.
    let env_rebinds = if command.target_window_id == context.window_id {
        Vec::new()
    } else {
        match stage_workspace_move_env(
            context.server,
            command.workspace_id,
            &candidates,
            context.window_id,
            command.target_window_id,
        )
        .await
        {
            Ok(rebinds) => rebinds,
            Err(reason) => return refused_workspace_move(reason),
        }
    };
    let commit = match commit_workspace_move(command, context, &candidates).await {
        Ok(commit) => commit,
        Err(reason) => {
            discard_staged_env_rebinds(&env_rebinds).await;
            return refused_workspace_move(reason);
        }
    };
    let source_closed = commit.source_closed;
    finalize_workspace_move(context, commit, &env_rebinds, command.target_window_id).await;
    RecordedWorkspaceMove { result: WorkspaceMoveResult::Moved, source_closed }
}

async fn validate_workspace_move_request(
    command: WorkspaceMoveCommand,
    context: &ClientDispatchContext<'_>,
    handoff_in_progress: bool,
) -> Result<WorkspaceMoveCandidates, WorkspaceMoveRefusal> {
    if handoff_in_progress {
        return Err(WorkspaceMoveRefusal::HandoffInProgress);
    }
    {
        let shares = context.server.window_shares.read().await;
        validate_workspace_move_control(&shares, command, context.window_id, context.writer)?;
    }
    context
        .server
        .workspace_manager
        .read()
        .await
        .validate_workspace_move(command.manager_request(context.window_id))
}

fn validate_workspace_move_control(
    shares: &HashMap<WindowId, WindowShare>,
    command: WorkspaceMoveCommand,
    source_window: WindowId,
    writer: &SharedWriter,
) -> Result<(), WorkspaceMoveRefusal> {
    let target_window = command.target_window_id;
    let requires_tab_transfer = command.requires_tab_transfer(source_window);
    let Some(source) = shares.get(&source_window) else {
        return Err(WorkspaceMoveRefusal::NoSourceWindowControl);
    };
    let Some(participant) = source.participant_for_writer(writer) else {
        return Err(WorkspaceMoveRefusal::NoSourceWindowControl);
    };
    if !matches!(participant.identity, ControllerIdentity::Local)
        || !share_connection_may_manage(source, writer)
    {
        return Err(WorkspaceMoveRefusal::NoSourceWindowControl);
    }
    if !participant.caps().has(Cap::WorkspaceMove) {
        return Err(WorkspaceMoveRefusal::CapabilityAbsent);
    }
    // A cross-window tab move is additionally gated by the tab-transfer
    // capability, independent of the same-window move bit.
    if requires_tab_transfer && !participant.caps().has(Cap::TabTransfer) {
        return Err(WorkspaceMoveRefusal::CapabilityAbsent);
    }
    let Some(target) = shares.get(&target_window) else {
        return Err(WorkspaceMoveRefusal::TargetWindowUnavailable);
    };
    if !matches!(target.controller_identity(), Some(ControllerIdentity::Local)) {
        return Err(WorkspaceMoveRefusal::NoTargetWindowControl);
    }
    Ok(())
}

async fn stage_workspace_move_env(
    server: &IpcServerState,
    workspace_id: WorkspaceId,
    candidates: &WorkspaceMoveCandidates,
    source_window: WindowId,
    target_window: WindowId,
) -> Result<Vec<EnvRebind>, WorkspaceMoveRefusal> {
    let env_rebinds: Vec<EnvRebind> = {
        let sessions = server.live_sessions.read().await;
        candidates
            .source_sessions
            .iter()
            .map(|&session_id| (session_id, target_window))
            .chain(candidates.target_sessions.iter().map(|&session_id| (session_id, source_window)))
            .filter_map(|(session_id, destination)| {
                let session = sessions.get(&session_id)?;
                let launch_id = session.env_envelope_id.clone()?;
                Some(EnvRebind {
                    session_id,
                    source_window: session.env_window_id,
                    target_window: destination,
                    launch_id,
                })
            })
            .collect()
    };
    for (staged, rebind) in env_rebinds.iter().enumerate() {
        if let Err(error) = stage_env_rebind(rebind).await {
            warn!(
                %workspace_id,
                session_id = %rebind.session_id,
                launch_id = %rebind.launch_id,
                "workspace move refused: env re-bind staging failed: {error}"
            );
            discard_staged_env_rebinds(env_rebinds.get(..=staged).unwrap_or(&[])).await;
            return Err(WorkspaceMoveRefusal::EnvironmentRebindFailed);
        }
    }
    Ok(env_rebinds)
}

struct WorkspaceMoveCommit {
    moved: Vec<SessionId>,
    source_viewers: Vec<TransferViewer>,
    target_viewers: Vec<TransferViewer>,
    /// The moved sessions that were live at the commit and so were re-homed.
    rehomed: Vec<SessionId>,
    same_window: bool,
    source_closed: bool,
}

fn transfer_viewers(share: &WindowShare) -> Vec<TransferViewer> {
    share
        .participants
        .values()
        .map(|participant| {
            (
                Arc::clone(&participant.writer),
                matches!(participant.transport, ParticipantTransport::Remote),
            )
        })
        .collect()
}

async fn commit_workspace_move(
    command: WorkspaceMoveCommand,
    context: &ClientDispatchContext<'_>,
    candidates: &WorkspaceMoveCandidates,
) -> Result<WorkspaceMoveCommit, WorkspaceMoveRefusal> {
    let server = context.server;
    let source_window = context.window_id;
    let target_window_id = command.target_window_id;
    let mut sessions = server.live_sessions.write().await;
    let mut shares = server.window_shares.write().await;
    let mut wm = server.workspace_manager.write().await;

    validate_workspace_move_control(&shares, command, source_window, context.writer)?;
    if !candidates
        .source_sessions
        .iter()
        .chain(&candidates.target_sessions)
        .all(|session_id| sessions.contains_key(session_id))
    {
        return Err(WorkspaceMoveRefusal::NotWorkspaceOwner);
    }
    let request = command.manager_request(source_window);
    let current = wm.validate_workspace_move(request)?;
    if current != *candidates {
        return Err(WorkspaceMoveRefusal::NotWorkspaceOwner);
    }

    // A tab move into this same window keeps every live route; any other
    // destination (edge insertion, swap, or a cross-window tab move) is a
    // two-window commit.
    let same_window = target_window_id == source_window;
    let source_viewers = transfer_viewers(
        shares.get(&source_window).ok_or(WorkspaceMoveRefusal::NoSourceWindowControl)?,
    );
    let target_viewers = if same_window {
        Vec::new()
    } else {
        transfer_viewers(
            shares.get(&target_window_id).ok_or(WorkspaceMoveRefusal::TargetWindowUnavailable)?,
        )
    };
    let committed = wm.move_workspace(request)?;

    if same_window {
        return Ok(commit_tab_subtree_move(command, &committed, &mut sessions, source_viewers));
    }
    let commit = commit_cross_window_move(
        &committed,
        &mut sessions,
        &mut shares,
        (source_window, target_window_id),
        (source_viewers, target_viewers),
    );
    // A cross-window tab move re-files its sessions into the destination
    // workspace; a whole-workspace move keeps their workspace id.
    if matches!(command.operation, WorkspaceMoveOperation::MoveTab { .. }) {
        for &session_id in &committed.source_sessions {
            if let Some(session) = sessions.get_mut(&session_id) {
                session.workspace_id = command.target_workspace_id;
            }
        }
    }
    Ok(commit)
}

fn commit_tab_subtree_move(
    command: WorkspaceMoveCommand,
    committed: &WorkspaceMoveCandidates,
    sessions: &mut HashMap<SessionId, LiveSession>,
    source_viewers: Vec<TransferViewer>,
) -> WorkspaceMoveCommit {
    for &session_id in &committed.source_sessions {
        if let Some(session) = sessions.get_mut(&session_id) {
            session.workspace_id = command.target_workspace_id;
        }
    }
    WorkspaceMoveCommit {
        moved: Vec::new(),
        source_viewers,
        target_viewers: Vec::new(),
        rehomed: Vec::new(),
        same_window: true,
        source_closed: false,
    }
}

/// Registry bookkeeping for a committed cross-window move or swap.
///
/// Called strictly after the workspace-manager commit point, under the
/// caller's gate-held write guards (live sessions -> window shares), so the
/// gate-held lock order and the commit point stay auditable in
/// [`commit_workspace_move`]: this helper never acquires or releases a lock
/// and can no longer refuse.
fn commit_cross_window_move(
    committed: &WorkspaceMoveCandidates,
    sessions: &mut HashMap<SessionId, LiveSession>,
    shares: &mut HashMap<WindowId, WindowShare>,
    (source_window, target_window_id): (WindowId, WindowId),
    (source_viewers, target_viewers): (Vec<TransferViewer>, Vec<TransferViewer>),
) -> WorkspaceMoveCommit {
    let mut rehomed =
        Vec::with_capacity(committed.source_sessions.len() + committed.target_sessions.len());
    for (&session_id, destination) in committed
        .source_sessions
        .iter()
        .map(|session_id| (session_id, target_window_id))
        .chain(committed.target_sessions.iter().map(|session_id| (session_id, source_window)))
    {
        if let Some(session) = sessions.get_mut(&session_id) {
            // A cross-window tab move re-files its sessions afterwards, in
            // `commit_workspace_move`; every other move keeps the workspace.
            let viewers = source_viewers.iter().chain(&target_viewers);
            rehome_session(session, (destination, None), viewers);
            rehomed.push(session_id);
        }
    }
    if committed.source_closed {
        shares.remove(&source_window);
    }
    let moved =
        committed.source_sessions.iter().chain(&committed.target_sessions).copied().collect();
    WorkspaceMoveCommit {
        moved,
        source_viewers,
        target_viewers,
        rehomed,
        same_window: false,
        source_closed: committed.source_closed,
    }
}

/// Sever every route a moved session had into the window it just left.
///
/// Both windows' participants are passed for every moved session so a swap is
/// symmetric without tracking direction: the leaving side's sinks go, and a
/// participant the session was never attached to is a no-op. The resize
/// pacer's pending size is dropped unconditionally — unlike a detach, which
/// keeps it while other sinks remain — because it belongs to a report from the
/// window the session just left, and maturing it would resize the session out
/// from under its new window's authoritative grid.
fn sever_moved_session_routes<'a>(
    session: &LiveSession,
    viewers: impl IntoIterator<Item = &'a TransferViewer>,
) {
    {
        let mut sinks = lock_sinks(&session.handles.client_writer);
        for (writer, _) in viewers {
            sinks.detach(writer);
        }
        // A sink that is left belongs to no participant of either window.
        // None should be: whatever removes a connection from its share takes
        // its sinks out too. If one is, it loses the attachment here with
        // everyone else's.
        sinks.revoke_all();
    }
    lock_resize_pacer(&session.resize_pacer).discard_pending();
}

/// The one per-session commit of a re-home: everything a session that just
/// changed window owes, for `TransferWorkspace`, `TransferTab` and a
/// cross-window `MoveWorkspace` alike. A new duty of a moved session belongs
/// here so no path can miss it.
///
/// Re-binds the env owner to the destination window, re-files the session
/// under `workspace` when the move minted or changed one, revokes any mobile
/// input lease (and petition) raised against the old ownership, and severs
/// the routes into the window it left ([`sever_moved_session_routes`]).
/// `viewers` are the participants of every window the session may have been
/// attached through.
///
/// Runs under the caller's `live_sessions` write guard, strictly after the
/// workspace-manager commit point; it takes only the session's own
/// synchronous locks and cannot refuse. A same-window tab move is not a
/// re-home and must not call this: its routes and lease stay.
fn rehome_session<'a>(
    session: &mut LiveSession,
    (window, workspace): (WindowId, Option<WorkspaceId>),
    viewers: impl IntoIterator<Item = &'a TransferViewer>,
) {
    session.env_window_id = window;
    if let Some(workspace) = workspace {
        session.workspace_id = workspace;
    }
    session
        .handles
        .input_authority
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .revoke();
    sever_moved_session_routes(session, viewers);
}

async fn finalize_workspace_move(
    context: &mut ClientDispatchContext<'_>,
    commit: WorkspaceMoveCommit,
    env_rebinds: &[EnvRebind],
    target_window_id: WindowId,
) {
    let server = context.server;
    let source_window = context.window_id;
    let WorkspaceMoveCommit {
        moved,
        source_viewers,
        target_viewers,
        rehomed,
        same_window,
        source_closed,
    } = commit;

    cleanup_rehomed_routes(server, &rehomed, env_rebinds).await;

    if source_closed {
        for (writer, _) in &source_viewers {
            if !Arc::ptr_eq(writer, context.writer) {
                send_message(writer, &ServerMessage::WindowClosed { window_id: source_window })
                    .await;
            }
        }
    } else {
        ci_replay::refresh_window(server, source_window).await;
        for (writer, is_remote) in &source_viewers {
            handle_list_sessions(
                &server.live_sessions,
                &server.workspace_manager,
                writer,
                source_window,
                *is_remote,
            )
            .await;
        }
    }
    if !same_window {
        ci_replay::refresh_window(server, target_window_id).await;
        for (writer, is_remote) in &target_viewers {
            handle_list_sessions(
                &server.live_sessions,
                &server.workspace_manager,
                writer,
                target_window_id,
                *is_remote,
            )
            .await;
        }
    }

    if !source_closed {
        broadcast_share_roster(server, source_window, false).await;
    }
    if !same_window {
        broadcast_share_roster(server, target_window_id, false).await;
    }
    server.agent_api.activity().rebroadcast_active(&moved);
    // The commit revoked mobile control on every moved session; hand back
    // any geometry a controller had overridden before the new window lays out.
    for session_id in &moved {
        mobile_control::after_control_change(server, *session_id).await;
    }
    info!(
        %source_window,
        target_window = %target_window_id,
        sessions = moved.len(),
        source_closed,
        "workspace move committed"
    );
}

/// Route cleanup for a committed transfer or workspace move, in commit order:
/// tell the env store where each re-homed session went, then delete the
/// superseded env envelopes. The commit itself ended the moved sessions'
/// attachments ([`sever_moved_session_routes`]), so there is no roster left to
/// sweep here. Runs under the transfer gate with no registry guard held,
/// before [`finalize_workspace_transfer`] or [`finalize_workspace_move`] emits
/// its refreshes, so the post-commit refresh ordering stays explicit there,
/// beside this cleanup.
async fn cleanup_rehomed_routes(
    server: &IpcServerState,
    rehomed: &[SessionId],
    env_rebinds: &[EnvRebind],
) {
    for &session_id in rehomed {
        // The per-session persist scheduler captured the old window
        // coordinates at spawn; dropping it re-binds the next delta to the
        // committed coordinates (baseline + working delta are kept). The env
        // store is told where the session went, so a write still in flight
        // for the old window knows whether the session is back there when it
        // lands.
        let home =
            server.live_sessions.read().await.get(&session_id).map(|live| live.env_window_id);
        match home {
            Some(window) => server.env_store.rehome_session(session_id, window).await,
            None => server.env_store.drop_scheduler(session_id).await,
        }
    }

    // The staged copies are now the authoritative envelopes; the old
    // coordinates are garbage. Best-effort delete, after the commit.
    for rebind in env_rebinds {
        if let Err(error) =
            crate::env_store::store::delete_envelope(rebind.source_window, &rebind.launch_id).await
        {
            warn!(
                session_id = %rebind.session_id,
                source_window = %rebind.source_window,
                launch_id = %rebind.launch_id,
                "failed to delete the superseded env envelope: {error}"
            );
        }
    }
}

/// Helper extracted from [`dispatch_window_message`] to keep the dispatcher's
/// cognitive complexity under Clippy's threshold.
async fn handle_check_for_updates(context: &mut ClientDispatchContext<'_>) {
    info!(window_id = %context.window_id, "client requested manual update check");
    let state = context.server.updater_handle.request_check().await;
    send_message(context.writer, &ServerMessage::UpdateCheckResult { state }).await;
}

/// Helper extracted from [`dispatch_window_message`] to keep the dispatcher's
/// cognitive complexity under Clippy's threshold.
async fn handle_list_releases_msg(context: &mut ClientDispatchContext<'_>) {
    info!(window_id = %context.window_id, "client requested release list");
    let state = crate::releases::handle_list_releases(
        &context.server.release_catalog,
        &context.server.release_fetcher,
    )
    .await;
    send_message(context.writer, &ServerMessage::ReleaseList { state }).await;
}

async fn announce_created_session(
    context: &ClientDispatchContext<'_>,
    session_id: SessionId,
    workspace_id: WorkspaceId,
    session: &crate::session_manager::ManagedSession,
) {
    let created = ServerMessage::SessionCreated {
        session_id,
        workspace_id,
        shell_name: session.meta.shell_name.clone(),
        ai_launch_origin: session.meta.ai_launch_origin,
        // The session keeps the id its request named, so this is that
        // request's echo: only this genuine create answer carries one.
        create_launch_id: session.env_envelope_id.clone(),
    };
    send_message(context.writer, &created).await;
    let info = {
        let mut wm = context.server.workspace_manager.write().await;
        if let Some(cwd) = &session.meta.cwd {
            wm.on_cwd_changed(session_id, cwd);
        }
        wm.workspace_info(workspace_id)
    };
    if let Some((name, accent_color, split_direction, project_root)) = info {
        let message = ServerMessage::WorkspaceInfo {
            workspace_id,
            name,
            accent_color,
            split_direction,
            project_root,
        };
        send_message(context.writer, &message).await;
    }
    if let Some(cwd) = &session.meta.cwd {
        send_message(context.writer, &ServerMessage::CwdChanged { session_id, cwd: cwd.clone() })
            .await;
        ci_replay::refresh_window(context.server, context.window_id).await;
    }
}

/// Create a new PTY session, register it, start the reader task.
async fn handle_create_session(
    request: CreateSessionRequest,
    context: &mut ClientDispatchContext<'_>,
) {
    let valid_target = |wm: &WorkspaceManager| {
        !context.is_remote || wm.accepts_remote_session(context.window_id, request.workspace_id)
    };
    retry_config_on_fallback(context.server, context.is_remote).await;
    // Every refusal below names the request it refuses.
    let create_launch_id = request.env_envelope_id.clone();
    if context.is_remote && !valid_target(&*context.server.workspace_manager.read().await) {
        let reason = "cannot create a session in another window";
        refuse_create(context.writer, create_launch_id, reason).await;
        return;
    }
    let session_id = match context
        .server
        .session_manager
        .create_session(SessionLaunchRequest {
            workspace_id: request.workspace_id,
            window_id: context.window_id,
            cwd: request.cwd,
            size: request.size,
            command: request.command,
            ai_launch: request.ai_launch,
            shell_tool: request.shell_tool,
            env_envelope_id: request.env_envelope_id,
        })
        .await
    {
        Ok(id) => id,
        Err(e) => {
            let reason = format!("failed to create session: {e}");
            refuse_create(context.writer, create_launch_id, &reason).await;
            return;
        }
    };

    // Register session with workspace manager.  When `split_direction` is
    // `Some` the workspace is auto-created (client just split the window).
    {
        let mut wm = context.server.workspace_manager.write().await;
        // A workspace transfer may have committed while the PTY was starting.
        if !valid_target(&wm) {
            drop(wm);
            drop(context.server.session_manager.take_session(session_id).await);
            let reason = "workspace moved during session creation";
            refuse_create(context.writer, create_launch_id, reason).await;
            return;
        }
        wm.add_session(request.workspace_id, session_id, request.split_direction);
        wm.assign_session_to_window(context.window_id, session_id);
    }

    let Some(mut session) = context.server.session_manager.take_session(session_id).await else {
        refuse_create(context.writer, create_launch_id, "session vanished after creation").await;
        return;
    };

    let seeded_recovery = seed_recovered_scrollback(&mut session, context).await;
    let seeded_notice = seed_config_fallback_notice(&mut session, &context.server.config).await;

    announce_created_session(context, session_id, request.workspace_id, &session).await;

    // Heap-allocated rather than inlined: `start_session` assembles the whole
    // `LiveSession` on its frame, and this call sits inside the long
    // `serve_connection` future, which has to stay under the workspace's
    // future-size budget.
    Box::pin(start_session(
        StartSessionIds {
            session: session_id,
            workspace: request.workspace_id,
            window: context.window_id,
        },
        session,
        Some(context.writer),
        SessionRuntimeContext {
            workspace_manager: &context.server.workspace_manager,
            live_sessions: &context.server.live_sessions,
            git_ref_watcher: &context.server.git_ref_watcher,
            window_shares: &context.server.window_shares,
            session_manager: &context.server.session_manager,
        },
    ))
    .await;
    // A created session is attached by its initial sink, never by
    // `AttachSessions`, so this is the only place its creator can claim the
    // image capability. Without it a client's own bootstrapped shell stays
    // text-only forever and no application running in it is ever answered.
    let _ = admit_image_capable_sessions(vec![session_id], Vec::new(), context).await;
    admit_created_session(context, session_id).await;
    if seeded_recovery || seeded_notice {
        // A fresh session streams from byte zero, so the seeded content needs
        // one full replay to reach the client; the drain task sends it after
        // the queued `SessionCreated`, and live output follows it in order.
        context.writer.mark_session_replay_dirty(session_id);
        info!(%session_id, seeded_recovery, seeded_notice, "seeded a new session's terminal");
    }
}

/// Mark the creating connection attached to the session it just started, if
/// it still has the window ([`admit_attached_sessions`]). Starting a PTY takes
/// long enough for the creator to be displaced or removed from its share in
/// the meantime; its initial sink is then removed rather than admitted, and
/// the session stays with the window for whoever holds it now.
async fn admit_created_session(context: &ClientDispatchContext<'_>, session_id: SessionId) {
    let authority = AttachAuthority::of(context);
    let live_sessions = &context.server.live_sessions;
    admit_attached_sessions(&authority, live_sessions, [session_id], context.writer).await;
}

/// While the server is on the config fallback, look at the file again before
/// a local `Hello` is answered or a local session is created.
///
/// A client asks for a reload when it sees `config.toml` change, so a file
/// repaired while no client was watching would otherwise leave the server on
/// the fallback until the file changed again. After a handoff the traffic
/// that actually arrives is `Hello`, `ListSessions` and `AttachSessions`, so
/// the `Hello` is where a reconnecting client finds out; a create retries too
/// so the session about to be made starts from the real config as soon as
/// there is one. Either way the reason the client is then told is the file's
/// current problem. A remote peer never makes this machine re-read its file.
// @lat: [[server#Configuration#Startup fallback]]
async fn retry_config_on_fallback(server: &IpcServerState, is_remote: bool) {
    if !is_remote && server.config.fallback_error().is_some() {
        Box::pin(handle_config_reloaded(server)).await;
    }
}

/// How much of a config load error a terminal or a client is shown.
const CONFIG_NOTICE_REASON_CHARS: usize = 200;

/// The one line of a config load error that leaves the server: its first
/// line, without control characters, at a bounded length. A TOML error goes
/// on to quote the offending line of the file, and nothing from the file may
/// reach a terminal as escape sequences or a client as unbounded text.
fn config_fallback_reason(load_error: &str) -> String {
    load_error
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(CONFIG_NOTICE_REASON_CHARS)
        .collect()
}

/// What a `Welcome` says about the config fallback: the sanitized reason for
/// a local connection while the fallback is in force, nothing otherwise. A
/// peer is never told about this machine's config file.
fn welcome_notice(server: &IpcServerState, controller: &ControllerIdentity) -> Option<String> {
    if matches!(controller, ControllerIdentity::Remote { .. }) {
        return None;
    }
    server.config.fallback_error().as_deref().map(config_fallback_reason)
}

/// The lines a new session opens with while the server runs on the fail-closed
/// config fallback, so the person at the terminal learns that `config.toml`
/// was not applied and what that turned off.
///
/// Only [`config_fallback_reason`]'s one sanitized line of the error is shown.
// @lat: [[server#Configuration#Startup fallback]]
fn config_fallback_notice(load_error: &str) -> String {
    let reason = config_fallback_reason(load_error);
    format!(
        "\x1b[0m\x1b[2m\u{2500}\u{2500} scribe: config.toml was not applied ({reason}) \u{2500}\u{2500}\r\n\
         \u{2500}\u{2500} restricted settings are in effect until it loads: no OSC 52 clipboard, \
         terminal images, remote access, agent API or update checks \u{2500}\u{2500}\x1b[22m\r\n"
    )
}

/// Paint [`config_fallback_notice`] into a not-yet-started session's Term
/// while the server is on the fallback; returns whether anything was painted.
///
/// A terminal the server just created is the one surface every client already
/// renders, so this needs no protocol change. It runs before the reader
/// exists, after any recovered scrollback, so the shell's first output lands
/// below it. Sessions that were already running are left alone: writing into
/// their screens would corrupt whatever is drawing there.
async fn seed_config_fallback_notice(
    session: &mut crate::session_manager::ManagedSession,
    config: &crate::config::CurrentConfig,
) -> bool {
    let Some(load_error) = config.fallback_error() else { return false };
    let notice = config_fallback_notice(&load_error);
    let mut term_guard = session.term.lock().await;
    session.ansi_processor.advance(&mut *term_guard, notice.as_bytes());
    true
}

/// Take the recovered replay this launch names, if any, and seed it into the
/// not-yet-started session's Term.
///
/// A cold-restart replay naming a launch the previous process dumped gets its
/// pre-crash scrollback seeded before the reader consumes the shell's first
/// byte. Consuming the map entry keeps a second replay of the same snapshot
/// (claim-TTL reclaim after a crash loop) from stacking the history twice in
/// one server generation.
async fn seed_recovered_scrollback(
    session: &mut crate::session_manager::ManagedSession,
    context: &ClientDispatchContext<'_>,
) -> bool {
    let recovered = session
        .env_envelope_id
        .as_deref()
        .and_then(|launch_id| context.server.recovered_sessions.lock().ok()?.remove(launch_id));
    match recovered {
        Some(replay) => {
            inject_recovered_replay(&session.term, &mut session.ansi_processor, &replay).await
        }
        None => false,
    }
}

/// Everything appended after recovered scrollback so the dead session's
/// terminal state cannot leak into the fresh shell: disable mouse reporting
/// (1000/1002/1003), its encodings (1005/1006), and focus events (1004), show
/// the cursor, reset SGR, then paint a dim marker line separating the restored
/// history from the fresh shell's first output.
///
/// No margin reset (`CSI r`): the replay's own RIS already reset margins and
/// never re-establishes any, while `CSI r`'s side effect homes the cursor and
/// would paint the marker over the restored content. Alt-screen exit is
/// prepended conditionally by [`inject_recovered_replay`] for the same reason:
/// `CSI ? 1049 l` on a session already on the primary screen still runs its
/// cursor-restore half, homing an unsaved cursor.
const RECOVERED_SCROLLBACK_EPILOGUE: &str = "\
\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?1004l\
\x1b[?25h\x1b[0m\r\n\
\x1b[2m\u{2500}\u{2500} scribe: scrollback restored from previous session \u{2500}\u{2500}\x1b[22m\r\n";

/// Feed a recovered session replay into a not-yet-started session's Term,
/// returning whether anything was seeded.
///
/// Runs before the PTY reader task exists, so the shell's own output cannot
/// interleave: the kernel buffers it until the reader's first read, which
/// lands after this content by construction. The replay stream is the same
/// self-resetting RIS-prefixed ANSI a handoff or reattach feeds, produced at
/// the dead session's grid — a replayed pane is recreated at its snapshot
/// geometry, so the dims normally match; when they do not, the content wraps
/// at the old width rather than being dropped.
pub async fn inject_recovered_replay(
    term: &Arc<Mutex<alacritty_terminal::Term<scribe_pty::event_listener::ScribeEventListener>>>,
    ansi_processor: &mut AnsiProcessor,
    replay: &scribe_common::screen_replay::SessionReplay,
) -> bool {
    let bytes = match scribe_common::screen_replay::decompress_session_replay(replay) {
        Ok(bytes) => bytes,
        Err(error) => {
            warn!(%error, "recovered replay decode failed; starting the session blank");
            return false;
        }
    };
    let mut term_guard = term.lock().await;
    ansi_processor.advance(&mut *term_guard, &bytes);
    if replay.alt_screen {
        // The dead session died inside a full-screen app. Its replay carries
        // the alt grid as history; leave the alt screen so the marker and the
        // fresh shell land on the primary screen.
        ansi_processor.advance(&mut *term_guard, b"\x1b[?1049l");
    }
    ansi_processor.advance(&mut *term_guard, RECOVERED_SCROLLBACK_EPILOGUE.as_bytes());
    true
}

/// Split a `ManagedSession`, register in the live registry, and start
/// the PTY reader task. When `writer` is `None` the session starts in
/// detached mode (PTY reader runs but output is silently discarded until
/// a client attaches).
///
/// The registry insert is performed synchronously (before the PTY reader
/// task is spawned) to eliminate the race where `CloseSession` could arrive
/// before the session is visible in the registry.
/// Build a session's initial attached-sink set from the optional attaching client
/// (feature 015 T007). One sink is byte-identical to the pre-015 `Some(writer)`
/// slot; empty means the session starts detached.
///
/// The initial sink starts `Live`: a freshly created session has no history to
/// replay, so there is no snapshot for its output to race.
fn initial_client_writer(writer: Option<&SharedWriter>) -> ClientWriter {
    let mut sinks = AttachedSinks::default();
    if let Some(writer) = writer {
        let queue = writer.queue();
        sinks.set_sole(Arc::clone(writer), queue);
    }
    Arc::new(std::sync::Mutex::new(sinks))
}

/// A fresh session's image capability: `text-only-unlatched` under the current
/// master switch, until the first capable viewer latches it.
fn new_session_image_sharing() -> SharedImageSharing {
    Arc::new(std::sync::Mutex::new(SessionImageSharing::new(images_master_enabled())))
}

async fn start_session(
    ids: StartSessionIds,
    session: ManagedSession,
    initial_writer: Option<&SharedWriter>,
    runtime: SessionRuntimeContext<'_>,
) {
    let StartSessionIds { session: session_id, workspace: workspace_id, window: window_id } = ids;
    crate::state_dump::mark_dirty();
    // Exhaustive on purpose: a field added to `ManagedSession` must be placed
    // here rather than silently dropped. The caller's ids name the workspace.
    #[rustfmt::skip]
    let ManagedSession {
        slot, pty_fd, resize_fd, child_pid, child_pidfd, child_identity, term, ansi_processor,
        osc_parser, event_rx, workspace_id: _, pty, meta, env_window_id, env_envelope_id,
        image_state, defaults, defaults_epoch,
    } = session;
    let (pty_read, pty_write) = tokio::io::split(pty_fd);
    let image_seam = new_session_image_seam(
        session_id,
        meta.cell_width,
        meta.cell_height,
        image_state.as_deref(),
    );
    let handles = SessionHandles::new(pty_write, resize_fd, term, image_seam, initial_writer)
        .seeded_from(&defaults);
    let (clipboard_command_tx, clipboard_command_rx) = new_clipboard_command_channel();
    let live = LiveSession {
        handles: handles.clone(),
        child_pid,
        child_identity,
        workspace_id,
        meta,
        git_branch_cache: GitBranchCache::default(),
        ai_state_revision: 0,
        focused_issue: None,
        resize_pacer: std::sync::Mutex::default(),
        pty,
        env_window_id: env_window_id.unwrap_or(window_id),
        env_envelope_id,
        clipboard_command_tx,
        _slot: slot,
    };
    let ai_provider = register_session(&runtime, session_id, child_pidfd, child_pid, live).await;
    let defaults =
        converge_on_current_defaults(runtime.session_manager, &handles, (defaults_epoch, defaults))
            .await;
    spawn_pty_reader(
        PtyReaderInputs {
            ids,
            child_pid,
            ai_provider,
            pty_read,
            handles,
            ansi_processor,
            osc_parser,
            event_rx,
            clipboard_command_rx,
            clipboard_policy: defaults.clipboard_policy,
        },
        runtime,
    );
}

/// Insert the registry entry and arm the child-exit watcher.
///
/// Returns the effective AI provider for the reader. The exit handles are
/// cloned before the insert because the watcher
/// outlives the registry entry and has to finalize the session after it is
/// gone.
async fn register_session(
    runtime: &SessionRuntimeContext<'_>,
    session_id: SessionId,
    child_pidfd: Option<OwnedFd>,
    child_pid: u32,
    live: LiveSession,
) -> Option<AiProvider> {
    let ai_provider = live.meta.effective_ai_provider();
    let exit_handles = live.exit_handles();
    if let Some(cwd) = live.meta.cwd.as_deref() {
        observe_git_repository(runtime.git_ref_watcher, cwd);
    }
    runtime.live_sessions.write().await.insert(session_id, live);
    spawn_child_exit_watcher(child_pidfd, child_pid, session_id, exit_handles, runtime);
    ai_provider
}

/// Bring a session that has just entered the registry onto the config in
/// force now, returning the defaults it ends on.
///
/// The manager stamped the session when it built it, and a reload's walk only
/// reaches sessions already in the registry. A reload landing in between used
/// to leave this one session on the old values until the next reload. Reading
/// the manager's defaults after the insert closes that: a reload either staged
/// its walk after the insert, and reaches the session itself, or wrote the
/// manager's defaults before it, and is seen here. The loop reads again until
/// the epoch stands still, so a walk racing this write cannot leave an older
/// value on top of a newer one.
///
/// Only a newer epoch changes anything, and only a reload advances it. A
/// session whose stamp differs from the manager's defaults on purpose, one
/// restored at a deeper history than new sessions get, is left as it is.
async fn converge_on_current_defaults(
    session_manager: &SessionManager,
    handles: &SessionHandles,
    stamped: (u64, SessionDefaults),
) -> SessionDefaults {
    let (mut epoch, mut defaults) = stamped;
    loop {
        let (current_epoch, current) = session_manager.session_defaults_at_epoch();
        if current_epoch == epoch {
            return defaults;
        }
        handles.term.lock().await.set_options(build_term_config(current.scrollback_lines));
        handles.scrollback_lines.store(current.scrollback_lines, Ordering::Relaxed);
        handles.preserve_ai_scrollback.store(current.preserve_ai_scrollback, Ordering::Relaxed);
        (epoch, defaults) = (current_epoch, current);
    }
}

/// What only the PTY reader task takes from a starting session, beside its
/// clone of the shared [`SessionHandles`]. Bundled so [`spawn_pty_reader`] owns
/// the derived per-task state (filters, OSC 52 bookkeeping, scrollback epoch)
/// instead of inflating [`start_session`].
struct PtyReaderInputs {
    ids: StartSessionIds,
    child_pid: u32,
    ai_provider: Option<AiProvider>,
    pty_read: ReadHalf<scribe_pty::async_fd::AsyncPtyFd>,
    handles: SessionHandles,
    ansi_processor: AnsiProcessor,
    osc_parser: VteParser,
    event_rx: tokio::sync::mpsc::UnboundedReceiver<SessionEvent>,
    clipboard_command_rx: tokio::sync::mpsc::UnboundedReceiver<ClipboardCommand>,
    /// The OSC 52 policy the session was built with (spec 010). The reader's
    /// `ClipboardBurstState` starts on it and is dropped with the reader task;
    /// later reloads land via `ConfigReloaded` → `ClipboardCommand::RefreshPolicy`.
    clipboard_policy: scribe_common::config::ClipboardPolicyConfig,
}

/// Build one session's image seam, sized to its cells and carrying whatever a
/// predecessor exported for it.
fn new_session_image_seam(
    session_id: SessionId,
    cell_width: u16,
    cell_height: u16,
    image_state: Option<&crate::terminal_image_handoff::SessionImageHandoff>,
) -> (SessionImageState, TerminalGridObserverHandle) {
    let mut terminal_images = PtyTerminalImageState::new(TerminalImageProcessPolicy::v1());
    let observer = terminal_images.grid_observer();
    observer.set_cell_size(cell_width, cell_height);
    stage_restored_image_state(session_id, &mut terminal_images, image_state);
    (Arc::new(Mutex::new(terminal_images)), observer)
}

/// Install a predecessor's committed image state before this session's reader
/// consumes a single byte.
///
/// A rejected payload is logged and dropped: the seam it was rejected on is
/// still empty, so the session starts imageless rather than half-restored,
/// which is the same bounded degradation an over-ceiling export produces.
// @lat: [[terminal-images#Terminal Images#Image State Across Handoff]]
fn stage_restored_image_state(
    session_id: SessionId,
    terminal_images: &mut PtyTerminalImageState,
    image_state: Option<&crate::terminal_image_handoff::SessionImageHandoff>,
) {
    let Some(state) = image_state else { return };
    // The successor retains no canonical pixels of its own yet, so the
    // reassembled bytes are dropped here exactly as the live publication path
    // drops them; the definitions and placements they back are what the
    // restore installs.
    match terminal_images.restore_handoff(state, &mut |_, _| {}) {
        Ok(()) => {
            let restored = terminal_images.state();
            info!(
                %session_id,
                generation = restored.generation.0,
                sequence = restored.sequence.0,
                definitions = restored.definition_count,
                placements = restored.placement_count,
                "restored terminal image state from handoff"
            );
        }
        Err(error) => warn!(
            %session_id,
            %error,
            "handoff image state refused; the session starts with no images"
        ),
    }
}

/// Assemble the reader task's state and start it, retaining its `JoinHandle`
/// on the session's exit gate (spec 017 US1-3) rather than discarding it, so
/// teardown can stop and join a reader whose master fd will never EOF.
///
/// There is no `.await` between the caller's registry insert and the handle
/// store, so a close can only reach the gate handle-less by racing on another
/// worker — and that close has already cancelled the gate, so the reader ends
/// regardless.
fn spawn_pty_reader(inputs: PtyReaderInputs, runtime: SessionRuntimeContext<'_>) {
    let exit_gate = Arc::clone(&inputs.handles.exit_gate);
    let state = PtyReaderState {
        session_id: inputs.ids.session,
        window_id: inputs.ids.window,
        child_pid: inputs.child_pid,
        pty_read: inputs.pty_read,
        cancel: exit_gate.subscribe(),
        pause: exit_gate.subscribe_pause(),
        replies: PtyReplies::new(inputs.ids.session, Arc::clone(&inputs.handles.pty_write)),
        pause_settle: PauseSettle::Idle,
        boundary: scribe_pty::sequence_boundary::SequenceBoundary::new(),
        handles: inputs.handles,
        ansi_processor: inputs.ansi_processor,
        osc_parser: inputs.osc_parser,
        event_rx: inputs.event_rx,
        workspace_manager: Arc::clone(runtime.workspace_manager),
        live_sessions: Arc::clone(runtime.live_sessions),
        git_ref_watcher: Arc::clone(runtime.git_ref_watcher),
        window_shares: Arc::clone(runtime.window_shares),
        clipboard_burst: ClipboardBurstState::new(inputs.clipboard_policy),
        pending_clipboard_reads: HashMap::new(),
        pending_clipboard_prompt: None,
        clipboard_command_rx: inputs.clipboard_command_rx,
        osc_events: Vec::new(),
        last_proc_cwd: None,
        ed3_filter: Ed3Filter::new(),
        claude_picker_filter: ClaudePickerTruncationFilter::new(),
        lf_crlf_filter: LfCrlfFilter::new(),
        ai_provider: inputs.ai_provider,
        focus_mode_was_active: false,
        preserved_ai_scrollback: PreservedAiScrollback::default(),
        pending_ai_scrollback_baseline: false,
        image_evidence: ImageApplicationEvidence::default(),
    };

    exit_gate.set_reader(tokio::spawn(pty_reader_task(state)));
}

/// How long the child-exit watcher lets the PTY drain before it publishes
/// `SessionExited` anyway.
///
/// The reader's read normally fails within microseconds of the child's death,
/// so this only bites when a descendant inherited the slave fd and is holding
/// it open — the case where the master stream may never end at all. Reporting
/// the exit late there beats the old behavior of never reporting it.
const CHILD_EXIT_DRAIN_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// Give a dead child's reader [`CHILD_EXIT_DRAIN_GRACE`] to finish draining
/// the PTY. Returns whether it finished.
///
/// The grace only runs while the reader is free to read. A handoff parks the
/// readers, and a parked reader drains nothing: counting that time would let
/// the grace expire against it, and if the handoff then failed the session
/// would be finalized with its last output still unread. So a pause in
/// progress is waited out first, and one that starts mid-grace restarts the
/// grace once it lifts.
///
/// A handoff that commits never lifts its pause, so this never returns and the
/// watcher never finalizes. That is the intended outcome, not a leak: the
/// successor owns the session now, reads the tail this server left in the
/// PTY, and reports the exit itself when its reader reaches the end of the
/// stream. This server publishing `SessionExited` on its way out would retire
/// a pane the successor is still about to paint.
async fn wait_for_reader_drain(gate: &SessionExitGate) -> bool {
    loop {
        gate.pause_lifted().await;
        tokio::select! {
            () = gate.reader_finished() => return true,
            () = gate.pause_raised() => {}
            () = tokio::time::sleep(CHILD_EXIT_DRAIN_GRACE) => {
                // Both can be ready on the same poll; the pause wins.
                if !gate.is_pause_requested() {
                    return false;
                }
            }
        }
    }
}

/// Watch a fresh session's child and publish its real exit status
/// (spec 017 US1-2).
///
/// The watcher is the session's authoritative emitter: the end of the master
/// stream only proves every slave fd closed, so [`finalize_pty_reader`] yields
/// the funnel to this task whenever one is armed. It still arbitrates through the same
/// [`SessionExitGate::claim_exit`] CAS, so an explicit close that got there
/// first simply makes this a no-op.
///
/// The child is peeked, never reaped — [`PtyGuard::teardown`] fired from the
/// finalizer below is what runs the `waitpid` that clears the zombie.
fn spawn_child_exit_watcher(
    child_pidfd: Option<OwnedFd>,
    child_pid: u32,
    session_id: SessionId,
    handles: SessionExitHandles,
    runtime: &SessionRuntimeContext<'_>,
) {
    let Some(watcher) = child_pidfd.and_then(|fd| ChildExitWatcher::arm(fd, child_pid)) else {
        return;
    };
    // Armed before the reader starts (this runs on the same synchronous stretch
    // as its spawn): a child that dies immediately must not reach the reader's
    // stream-ended path while the gate still reads as watcher-less, or the
    // session would report an unknown status.
    handles.exit_gate.arm_watcher();
    let live_sessions = Arc::clone(runtime.live_sessions);
    let window_shares = Arc::clone(runtime.window_shares);
    let workspace_manager = Arc::clone(runtime.workspace_manager);
    tokio::spawn(async move {
        let exit = watcher.exited().await;
        // Let the reader finish draining first: the child's death and its last
        // write are independent wakeups, and emitting the exit ahead of the
        // tail output would retire the pane before the client painted it.
        if !wait_for_reader_drain(&handles.exit_gate).await {
            debug!(
                %session_id,
                "PTY still open after the child exited — publishing the exit without a full drain"
            );
        }
        finalize_session_exit(
            &handles.exit_gate,
            SessionExitContext {
                session_id,
                client_writer: &handles.client_writer,
                live_sessions: &live_sessions,
                window_shares: &window_shares,
                workspace_manager: &workspace_manager,
            },
            exit,
        )
        .await;
    });
}

/// Spec 010 C4: build the OSC 52 client→PTY-reader control channel.
/// Unbounded because each session emits at most one prompt-in-flight
/// at a time and the queue depth is naturally bounded by the burst
/// guard.
fn new_clipboard_command_channel() -> (
    tokio::sync::mpsc::UnboundedSender<ClipboardCommand>,
    tokio::sync::mpsc::UnboundedReceiver<ClipboardCommand>,
) {
    tokio::sync::mpsc::unbounded_channel()
}

#[cfg(test)]
fn ai_state_uses_ed3_filter(ai_state: Option<&AiProcessState>) -> bool {
    ai_state.is_some_and(|state| ai_provider_uses_ed3_filter(Some(state.provider)))
}

fn ai_provider_uses_ed3_filter(ai_provider: Option<AiProvider>) -> bool {
    ai_provider.is_some_and(|provider| AiProvider::all().contains(&provider))
}

/// True when the Claude picker truncation workaround should run for this
/// session. Only Claude Code's Ink-based `AskUserQuestion` picker emits the
/// 18-byte truncation signature this filter targets.
fn ai_provider_uses_claude_picker_filter(ai_provider: Option<AiProvider>) -> bool {
    matches!(ai_provider, Some(AiProvider::ClaudeCode))
}

async fn input_generation_present(
    generation: Option<u64>,
    context: &ClientDispatchContext<'_>,
) -> bool {
    if generation.is_some() {
        return true;
    }
    let required = context
        .server
        .window_shares
        .read()
        .await
        .get(&context.window_id)
        .and_then(|share| share.participant_for_writer(context.writer))
        .is_some_and(|participant| {
            participant.session_controls == SessionControlSupport::Supported
        });
    if required {
        send_error(context.writer, "Input state is not ready; no input was written").await;
        session_access::notify_desktop_window(context.server, context.window_id).await;
    }
    !required
}

/// Write key input data to the PTY.
async fn handle_key_input(
    session_id: SessionId,
    (data, generation): (&[u8], Option<u64>),
    dismisses_attention: bool,
    live_sessions: &LiveSessionRegistry,
    writer: &SharedWriter,
) {
    if let Some(handles) = prepare_key_input(
        session_id,
        (data, generation),
        dismisses_attention,
        live_sessions,
        writer,
    )
    .await
    {
        write_legacy_input(session_id, handles, LegacyInputData::Key(data)).await;
    }
}

async fn prepare_key_input(
    session_id: SessionId,
    (data, generation): (&[u8], Option<u64>),
    dismisses_attention: bool,
    live_sessions: &LiveSessionRegistry,
    writer: &SharedWriter,
) -> Option<LegacyInputHandles> {
    if !session_attached(live_sessions, session_id, writer).await {
        tracing::warn!(%session_id, "client sent KeyInput for unattached session");
        return None;
    }

    if data.len() > MAX_KEY_INPUT_BYTES {
        warn!(
            %session_id,
            len = data.len(),
            max = MAX_KEY_INPUT_BYTES,
            "KeyInput payload too large, dropping"
        );
        return None;
    }

    prepare_legacy_input(session_id, dismisses_attention, generation, live_sessions).await
}

async fn prepare_legacy_input(
    session_id: SessionId,
    dismisses_attention: bool,
    generation: Option<u64>,
    live_sessions: &LiveSessionRegistry,
) -> Option<LegacyInputHandles> {
    let mut sessions = live_sessions.write().await;
    let session = sessions.get_mut(&session_id)?;
    let current = {
        let authority = session
            .handles
            .input_authority
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !authority.permits(None, std::time::Instant::now())
            || generation.is_some_and(|value| value != authority.generation())
        {
            return None;
        }
        authority.generation()
    };
    if dismisses_attention {
        dismiss_persisted_attention_state(session);
    }
    Some(legacy_input_handles(session, current))
}

fn legacy_input_handles(session: &LiveSession, generation: u64) -> LegacyInputHandles {
    LegacyInputHandles {
        exit: Arc::clone(&session.handles.exit_gate),
        generation,
        writer: Arc::clone(&session.handles.pty_write),
        authority: Arc::clone(&session.handles.input_authority),
        handoff: Arc::clone(&session.handles.input_handoff),
        term: Arc::clone(&session.handles.term),
        tty: Arc::clone(&session.handles.resize_fd),
        sinks: Arc::clone(&session.handles.client_writer),
    }
}

async fn handle_paste_input(
    session_id: SessionId,
    text: &str,
    generation: Option<u64>,
    context: &ClientDispatchContext<'_>,
) {
    if let Some(handles) = prepare_paste_input(session_id, text, generation, context).await {
        write_legacy_input(session_id, handles, LegacyInputData::Paste(text)).await;
    }
}

async fn prepare_paste_input(
    session_id: SessionId,
    text: &str,
    generation: Option<u64>,
    context: &ClientDispatchContext<'_>,
) -> Option<LegacyInputHandles> {
    if text.len() > scribe_common::protocol::MAX_ATOMIC_PASTE_BYTES {
        send_error(context.writer, "Paste exceeds the 4 MiB limit; no input was written").await;
        return None;
    }
    if !session_attached(&context.server.live_sessions, session_id, context.writer).await {
        return None;
    }
    prepare_legacy_input(session_id, true, generation, &context.server.live_sessions).await
}

/// Write one dispatched key or paste through the session's input
/// transaction, logging a PTY that refused it.
async fn write_legacy_input(
    session_id: SessionId,
    handles: LegacyInputHandles,
    data: LegacyInputData<'_>,
) {
    if let Err(error) = pty_input::write_dispatched(&handles, data).await {
        warn!(%session_id, %error, "failed to write user input to PTY");
    }
}

fn dismiss_persisted_attention_state(session: &mut LiveSession) {
    let Some(ai_state) = session.meta.ai_state.as_ref() else { return };
    let provider = ai_state.provider;
    if matches!(
        ai_state.state,
        AiState::IdlePrompt | AiState::WaitingForInput | AiState::PermissionPrompt
    ) {
        session.meta.ai_provider_hint = Some(provider);
        session.meta.ai_state = None;
    }
}

/// Record focus even with reporting off: the reader needs it on DECSET 1004.
/// Only cloned handles leave the registry, never a guard across terminal I/O.
async fn prepare_focus_event(
    session_id: SessionId,
    focused: bool,
    live_sessions: &LiveSessionRegistry,
    writer: &SharedWriter,
) -> Option<LegacyInputHandles> {
    let sessions = live_sessions.read().await;
    let session = sessions.get(&session_id).filter(|session| session.is_attached(writer))?;
    session.handles.has_focus.store(focused, Ordering::Relaxed);
    let authority =
        session.handles.input_authority.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    authority
        .permits(None, std::time::Instant::now())
        .then(|| legacy_input_handles(session, authority.generation()))
}

/// Send CSI focus events to PTY sessions that have DECSET 1004 enabled.
async fn handle_focus_changed(
    gained: Option<SessionId>,
    lost: Option<SessionId>,
    live_sessions: &LiveSessionRegistry,
    writer: &SharedWriter,
) {
    for (id, focused) in [(lost, false), (gained, true)] {
        let Some(id) = id else { continue };
        let Some(handles) = prepare_focus_event(id, focused, live_sessions, writer).await else {
            continue;
        };
        // Asked here as well as inside the transaction, so a session that
        // wants no report never waits behind another participant's paste.
        if pty_input::focus_reporting(&handles).await
            && let Err(error) =
                pty_input::write_dispatched(&handles, LegacyInputData::Focus(focused)).await
        {
            debug!(%error, "focus event write failed");
        }
    }
}

/// The wall-clock point a close path stops waiting for its readers.
///
/// `CloseWindow` computes this once and passes it to every session it is
/// closing, so the bound covers the whole window rather than each pane.
fn join_deadline() -> tokio::time::Instant {
    tokio::time::Instant::now() + READER_JOIN_TIMEOUT
}

/// Step 3 of the close protocol: wait out a cancelled reader, bounded, and log
/// whichever way it went (spec 017 US1-1, US1-3).
///
/// The caller must already have cancelled `gate` and must hold no lock — see
/// [`crate::session_exit`] for why. Nothing here fails a close: a reader that
/// outlives the bound is detached and reported, because the session is already
/// unwired and the task holds nothing the close still needs.
async fn join_reader_bounded(
    session_id: SessionId,
    gate: &SessionExitGate,
    deadline: tokio::time::Instant,
) {
    match gate.join_reader_by(deadline).await {
        ReaderJoin::Joined | ReaderJoin::Absent => {}
        ReaderJoin::Failed(err) => {
            warn!(%session_id, %err, "PTY reader task ended abnormally");
        }
        ReaderJoin::Detached => {
            warn!(
                %session_id,
                bound_ms = READER_JOIN_TIMEOUT.as_millis(),
                "PTY reader did not stop within the close bound — detaching it"
            );
        }
        ReaderJoin::SelfJoin => {
            warn!(%session_id, "reader join requested from the reader task itself — skipped");
        }
    }
}

/// Send `SIGHUP` to the child process of a handoff-restored session, but only
/// once the PID is proven to still name that child (spec 017 US7-2).
///
/// After a hot-reload handoff the `pty` field is `None` because we only
/// received the master fd via `SCM_RIGHTS`, not the original `Pty` object.
/// Without the `Pty` there is no guard to tear down, so nothing sends `SIGHUP`
/// to the child. This helper fills that gap so `CloseSession` and
/// `CloseWindow` can clean up handoff-restored sessions correctly.
///
/// Those children were reparented to init when the old server exited, so init
/// reaps them the instant they die and the PID becomes free without this
/// process ever noticing. A bare `kill` on stored state can therefore land on
/// whatever inherited the number. [`crate::child_identity`] rejects that by
/// comparing the child's recorded start time against the process currently
/// holding the PID; anything short of a match logs and signals nothing, which
/// includes payloads from senders that predate the field. Those sessions still
/// clean up through the reader's EOF path, per the plan's inherited-session
/// exemption.
///
/// The identity read is a couple of procfs syscalls with no I/O wait, which is
/// why it is acceptable on the `CloseWindow` path where the caller still holds
/// the `live_sessions` write guard.
fn signal_if_handoff_session(session_id: SessionId, session: &LiveSession) {
    if session.pty.is_some() {
        return; // `PtyGuard::teardown` will send SIGHUP off-worker.
    }
    hang_up_inherited_child(session_id, session.child_pid, session.child_identity);
}

/// Close a session and clean up, following the take-then-release-then-join
/// protocol documented in [`crate::session_exit`] (spec 017 US1-1).
///
/// For fresh sessions [`PtyGuard::teardown`] hands the `Pty` to the blocking
/// pool, where its `Drop` signals and reaps the child off any worker; for
/// handoff-restored sessions (`pty: None`) we send SIGHUP explicitly so the
/// child is not leaked. Neither guarantees an EOF — the child may ignore
/// SIGHUP, and the master fd stays open in the reader and the resize fd
/// regardless — so the close cancels the reader's exit gate, waits out the
/// reader under the [`READER_JOIN_TIMEOUT`] bound, and then drives the same
/// [`finalize_session_exit`] funnel the reader would have, as a backstop for a
/// reader that cannot reach it.
///
/// The join comes after every unwiring step and before the funnel. It has to
/// run with no guard held, because a reader finalizing itself takes both write
/// locks on its way out; putting it last also means a wedged reader delays
/// nothing but the exit notification, and in the ordinary case it lets the
/// reader flush its final bytes ahead of `SessionExited`, since whichever path
/// wins the funnel CAS is the one that emits.
///
/// Per T019, on this clean-close path we also delete the session's encrypted
/// env envelope (`<state_dir>/restore/env/<window_id>/<launch_id>.envz`) plus
/// its keystore DEK. The PTY-EOF / child-exit path in [`finalize_pty_reader`]
/// deliberately does NOT delete the envelope: a session that died because the
/// user typed `exit` (or because the shell crashed) is still eligible for
/// cold-restart restore, so the envelope must remain on disk until the user
/// explicitly issues a `CloseSession`.
async fn handle_close_session(
    session_id: SessionId,
    server: &IpcServerState,
    writer: &SharedWriter,
) {
    let IpcServerState { workspace_manager, live_sessions, window_shares, .. } = server;
    if !session_attached(live_sessions, session_id, writer).await {
        tracing::warn!(%session_id, "client sent CloseSession for unattached session");
        return;
    }

    // Clear the ephemeral agent binding while the session remains in the
    // registry, so its local owner receives the clear before SessionExited.
    set_focused_issue(session_id, None, live_sessions, window_shares).await;

    // Step 1 — take: the registry write guard covers the removal and nothing
    // else, and holds across no `.await`.
    let mut removed = live_sessions.write().await.remove(&session_id);
    // Step 2 — released. Nothing below reacquires it, and the workspace guard
    // is only taken once this one is gone.
    //
    // Forget the env-store state now that hook ingress can no longer find the
    // session. Dropping the persist scheduler here, well ahead of the envelope
    // delete below, is what keeps an armed debounce from writing the envelope
    // back after that delete.
    server.env_store.forget_session(session_id).await;
    // Capture envelope coordinates before the session value is dropped so
    // we can fire the delete after SIGHUP cleanup. Cloned (rather than
    // moved) to keep the existing `drop(removed)` ordering.
    let envelope_coords = removed
        .as_ref()
        .and_then(|s| s.env_envelope_id.as_ref().map(|id| (s.env_window_id, id.clone())));
    // Cloned for the same reason: the funnel runs after the session value is
    // gone, and it is the only place allowed to emit `SessionExited`.
    let exit_handles = removed.as_ref().map(LiveSession::exit_handles);
    if let Some(session) = &removed {
        signal_if_handoff_session(session_id, session);
    }
    let pty = removed.as_mut().and_then(LiveSession::take_pty);
    drop(removed);

    // Step 3 — cancel, tear down, join. Cancellation is what actually stops a
    // reader whose child ignored SIGHUP; the SIGHUP + `waitpid` behind
    // `teardown` go to the blocking pool so the worker running this close is
    // never parked behind the child.
    if let Some(handles) = &exit_handles {
        handles.exit_gate.cancel();
    }
    if let Some(pty) = pty {
        pty.teardown();
    }
    let (window, renamed) = {
        // Second guard of the documented pair, taken only after the first is
        // gone and released before the join below.
        let mut wm = workspace_manager.write().await;
        let window = wm.window_for_session(session_id);
        let renamed = wm.remove_session(session_id);
        wm.remove_session_from_window(session_id);
        (window, renamed)
    };
    if let Some(window) = window {
        if let Some(message) = renamed {
            publish_workspace_names(window_shares, workspace_manager, window, vec![message]).await;
        }
        ci_replay::refresh(workspace_manager, window_shares, window).await;
    }
    if let Some(handles) = &exit_handles {
        join_reader_bounded(session_id, &handles.exit_gate, join_deadline()).await;
    }

    // Best-effort envelope + DEK delete. `delete_envelope` is idempotent
    // and swallows `NotFound`, so it's safe to call when the feature was
    // off at create time (no envelope ever existed) or when the persist
    // scheduler had not yet flushed a first write — the scheduler was
    // dropped above, so it cannot flush one afterwards. Failures are logged
    // but do not block the close.
    if let Some((window_id, launch_id)) = envelope_coords
        && let Err(err) = crate::env_store::store::delete_envelope(window_id, &launch_id).await
    {
        warn!(
            target: "scribe_server::ipc_server",
            %session_id,
            %window_id,
            %launch_id,
            error = ?err,
            "env-envelope delete failed during CloseSession"
        );
    }

    info!(%session_id, "session closed by client");

    // Funnel last. The cancelled reader normally wins the CAS and emits
    // `SessionExited` itself; this call is the backstop for a reader that
    // cannot get there. It is deliberately after every teardown step, because
    // `SessionExited` goes out on the session's sinks and can park behind a
    // stalled participant — the close itself must not wait on that.
    if let Some(handles) = exit_handles {
        finalize_session_exit(
            &handles.exit_gate,
            SessionExitContext {
                session_id,
                client_writer: &handles.client_writer,
                live_sessions,
                window_shares,
                workspace_manager,
            },
            ChildExit::UNKNOWN,
        )
        .await;
    }
}

/// Close a window: destroy every session it owns and remove the window from
/// the workspace manager so it won't be resurrected on the next client launch.
///
/// Per T019, also sweeps every env envelope under the closing window's
/// `restore/env/<window_id>/` directory (and the matching keystore DEKs).
/// This is the "clean close" path; the PTY-EOF / child-exit path in
/// [`finalize_pty_reader`] deliberately preserves envelopes so they remain
/// available for cold-restart restore.
///
/// Each destroyed session's reader is cancelled, joined under the shared
/// [`READER_JOIN_TIMEOUT`] bound, and funnelled through
/// [`finalize_session_exit`] after the `WindowClosed` reply, so a child that
/// ignores SIGHUP cannot leave a reader parked on a master fd that never EOFs.
/// The take-then-release-then-join protocol is documented in
/// [`crate::session_exit`] (spec 017 US1-1).
async fn handle_close_window(window_id: WindowId, context: &ClientDispatchContext<'_>) {
    if window_id != context.window_id {
        send_error(context.writer, &format!("cannot close another window: {window_id}")).await;
        return;
    }

    // The workspace read guard is a statement temporary: it is gone before the
    // registry guard below, so this never inverts the documented lock order.
    let session_ids = context.server.workspace_manager.read().await.sessions_for_window(window_id);
    info!(%window_id, count = session_ids.len(), "closing window — destroying sessions");

    // Session removal below drops the registry field, but emitting the clear
    // first prevents an attached owner from holding a stale live-agent halo.
    for &session_id in &session_ids {
        set_focused_issue(
            session_id,
            None,
            &context.server.live_sessions,
            &context.server.window_shares,
        )
        .await;
    }

    // Step 1 — take: one registry write guard, holding nothing but the
    // removals. The session values leave with it so the per-session work below
    // (which includes the procfs identity read) runs with the global registry
    // free, and so no `.await` can land inside the critical section.
    let mut removed = Vec::with_capacity(session_ids.len());
    {
        let mut sessions = context.server.live_sessions.write().await;
        removed.extend(
            session_ids
                .iter()
                .filter_map(|&sid| sessions.remove(&sid).map(|session| (sid, session))),
        );
    }
    // Forget each session's env-store state before the envelope sweep below,
    // so no armed persist debounce can write an envelope back after it.
    for &sid in &session_ids {
        context.server.env_store.forget_session(sid).await;
    }
    // And the sessions of this window that ended on their own a moment ago:
    // one may still be writing an envelope the sweep below deletes.
    context.server.env_store.forget_window(window_id).await;
    // Step 2 — released. For handoff-restored sessions (`pty: None`) we signal
    // explicitly; fresh sessions keep their `PtyGuard`, torn down below. Exit
    // handles are cloned out for the post-reply teardown, since neither signal
    // guarantees the reader ever sees EOF.
    let mut exit_handles = Vec::with_capacity(removed.len());
    let mut ptys = Vec::with_capacity(removed.len());
    for (sid, mut session) in removed {
        exit_handles.push((sid, session.exit_handles()));
        signal_if_handoff_session(sid, &session);
        ptys.extend(session.take_pty());
    }
    // End this connection's attachment to each before any is cancelled, so
    // input it still has queued for one is dropped rather than written to a
    // session on its way out. The sinks stay: each is owed its `SessionExited`.
    for (_, handles) in &exit_handles {
        lock_sinks(&handles.client_writer).revoke(context.writer);
    }
    // Only now do we hand the children to the blocking pool, so a
    // SIGHUP-ignoring child can neither hold the global `live_sessions` write
    // lock nor park a Tokio worker.
    for pty in ptys {
        pty.teardown();
    }

    // Remove window and all session→window mappings.
    let mut wm = context.server.workspace_manager.write().await;
    for &sid in &session_ids {
        wm.remove_session(sid);
    }
    wm.remove_window(window_id);
    drop(wm);

    // Best-effort envelope sweep for the whole window. Idempotent — a
    // missing per-window dir is treated as success. Failures are logged
    // but do not block the WindowClosed reply.
    if let Err(err) = crate::env_store::store::delete_window_envelopes(window_id).await {
        warn!(
            target: "scribe_server::ipc_server",
            %window_id,
            error = ?err,
            "env-envelope window sweep failed during CloseWindow"
        );
    }

    send_message(context.writer, &ServerMessage::WindowClosed { window_id }).await;

    // Step 3 — cancel, then join, then finalize, all after the reply so the
    // pre-existing `WindowClosed`-then-`SessionExited` order the client's exit
    // path expects is preserved. Cancellation is what makes a SIGHUP-ignoring
    // child's reader stop at all; the funnel is the backstop for a reader that
    // cannot get there itself.
    //
    // Every reader is cancelled before any is joined, and all of them share
    // one deadline, so a window of wedged panes costs a single
    // `READER_JOIN_TIMEOUT` rather than one per pane. No guard is held here:
    // a reader finalizing itself takes both write locks on its way out.
    for (_, handles) in &exit_handles {
        handles.exit_gate.cancel();
    }
    let deadline = join_deadline();
    for (sid, handles) in &exit_handles {
        join_reader_bounded(*sid, &handles.exit_gate, deadline).await;
    }
    for (sid, handles) in exit_handles {
        finalize_session_exit(
            &handles.exit_gate,
            SessionExitContext {
                session_id: sid,
                client_writer: &handles.client_writer,
                live_sessions: &context.server.live_sessions,
                window_shares: &context.server.window_shares,
                workspace_manager: &context.server.workspace_manager,
            },
            ChildExit::UNKNOWN,
        )
        .await;
    }
}

/// Route a client `Resize` by the window's sharing mode (feature 015 T008, D3). In
/// `SingleController` mode it retains the legacy meaning — the controller-gated
/// direct grid-set via [`handle_resize`]. In a shared mode it is an informational
/// viewport report for this participant and session, applied after debounce.
async fn handle_resize_message(
    session_id: SessionId,
    size: TerminalSize,
    context: &ClientDispatchContext<'_>,
) {
    let mode = {
        let shares = context.server.window_shares.read().await;
        shares.get(&context.window_id).map(|share| share.mode)
    };
    match mode {
        Some(scribe_config::SharingMode::FreeForAll) => {
            if session_attached(&context.server.live_sessions, session_id, context.writer).await {
                store_participant_viewport(
                    context.server,
                    context.window_id,
                    context.writer,
                    session_id,
                    size,
                )
                .await;
            }
        }
        _ => {
            handle_resize(session_id, size, &context.server.live_sessions, context.writer).await;
        }
    }
}

/// Store one participant's reported terminal viewport on its `Participant` (feature
/// 015 T008/T014, D3) and schedule a debounced recompute of the smallest-wins
/// authoritative grid. Ignores a zero-dimension report and a writer that is not an
/// attached participant.
async fn store_participant_viewport(
    server: &IpcServerState,
    window_id: WindowId,
    writer: &SharedWriter,
    session_id: SessionId,
    size: TerminalSize,
) {
    if !size.has_grid() {
        return;
    }
    let Some(deadline) =
        record_viewport_report(&server.window_shares, window_id, writer, session_id, size).await
    else {
        return;
    };
    schedule_viewport_batch(server.clone(), window_id, deadline);
}

fn schedule_viewport_batch(
    server: IpcServerState,
    window_id: WindowId,
    mut deadline: tokio::time::Instant,
) {
    tokio::spawn(async move {
        while await_viewport_batch(&server.window_shares, window_id, deadline).await {
            apply_authoritative_grid(&server, window_id).await;
            let mut shares = server.window_shares.write().await;
            let Some(share) = shares.get_mut(&window_id) else { break };
            let Some(next) = share.grid.finish_batch(deadline) else { break };
            deadline = next;
        }
    });
}

/// Store one report on its participant and take the arming decision under a single
/// share lock. `None` when the report is dropped (window or participant gone) or
/// when a trailing-apply timer is already armed for this window.
async fn record_viewport_report(
    window_shares: &WindowShares,
    window_id: WindowId,
    writer: &SharedWriter,
    session_id: SessionId,
    size: TerminalSize,
) -> Option<tokio::time::Instant> {
    let mut shares = window_shares.write().await;
    let share = shares.get_mut(&window_id)?;
    if share.mode != scribe_config::SharingMode::FreeForAll {
        return None;
    }
    let participant = share.participant_for_writer_mut(writer)?;
    if participant.viewports.insert(session_id, size) == Some(size) {
        return None;
    }
    share.grid.pending.insert(session_id);
    share.grid.arm_trailing_apply()
}

/// Later reports replace the pending dimensions without moving the deadline.
async fn await_viewport_batch(
    window_shares: &WindowShares,
    window_id: WindowId,
    deadline: tokio::time::Instant,
) -> bool {
    tokio::time::sleep_until(deadline).await;
    let mut shares = window_shares.write().await;
    let Some(share) = shares.get_mut(&window_id) else { return false };
    if share.grid.scheduled != Some(deadline) {
        return false;
    }
    share.grid.next_allowed = Some(tokio::time::Instant::now() + RESIZE_APPLY_INTERVAL);
    true
}

/// Only participants displaying the same session compete for its PTY size.
async fn apply_authoritative_grid(server: &IpcServerState, window_id: WindowId) {
    let targets = {
        let mut shares = server.window_shares.write().await;
        let Some(share) = shares.get_mut(&window_id) else {
            return;
        };
        if matches!(share.mode, scribe_config::SharingMode::SingleController) {
            return;
        }
        let workspaces = server.workspace_manager.read().await;
        for participant in share.participants.values_mut() {
            participant
                .viewports
                .retain(|id, _| workspaces.window_for_session(*id) == Some(window_id));
        }
        std::mem::take(&mut share.grid.pending)
            .into_iter()
            .filter_map(|id| share.smallest_viewport(id).map(|size| (id, size)))
            .collect::<Vec<_>>()
    };
    for (session_id, (rows, cols)) in targets {
        let size = {
            let sessions = server.live_sessions.read().await;
            let Some(session) = sessions.get(&session_id) else { continue };
            TerminalSize {
                rows,
                cols,
                cell_width: session.meta.cell_width,
                cell_height: session.meta.cell_height,
            }
        };
        let reflowed = apply_session_resize(session_id, size, &server.live_sessions).await;
        note_unpaced_resize_apply(session_id, &server.live_sessions).await;
        if reflowed {
            broadcast_post_resize_snapshot(session_id, &server.live_sessions).await;
        }
    }
}

/// Resize the terminal and PTY, paced to at most four applies per second.
///
/// The cell size is recorded from every report — it only feeds winsize replies
/// and costs nothing — but the reflow itself goes through the session's
/// [`ResizePacer`] (spec 017 US7-3), so a drag's report stream collapses into a
/// leading apply plus one per [`RESIZE_APPLY_INTERVAL`], ending at the size the
/// drag stopped on.
async fn handle_resize(
    session_id: SessionId,
    size: TerminalSize,
    live_sessions: &LiveSessionRegistry,
    writer: &SharedWriter,
) {
    if !session_attached(live_sessions, session_id, writer).await {
        tracing::warn!(%session_id, "client sent Resize for unattached session");
        return;
    }

    if !size.has_grid() {
        warn!(%session_id, ?size, "ignoring resize with zero dimension");
        return;
    }

    let admission = {
        let mut sessions = live_sessions.write().await;
        let Some(session) = sessions.get_mut(&session_id) else {
            warn!(%session_id, "Resize for unknown session");
            return;
        };
        session.meta.cell_width = size.cell_width.max(1);
        session.meta.cell_height = size.cell_height.max(1);
        // A request during a mobile geometry override never enters the pacer:
        // the restore that ends the override clears paced state, so a held
        // request would be lost instead of becoming the restore target.
        let deferred = session
            .handles
            .input_authority
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .defer_desktop_resize(size, std::time::Instant::now());
        if deferred {
            return;
        }
        lock_resize_pacer(&session.resize_pacer).admit(size, std::time::Instant::now())
    };

    match admission {
        ResizeAdmission::ApplyNow => {
            // No push: the client pairs every `Resize` with a `RequestSnapshot`,
            // and this apply completes before that request is dispatched.
            apply_session_resize(session_id, size, live_sessions).await;
        }
        ResizeAdmission::Coalesced => {}
        ResizeAdmission::Arm(delay) => {
            let live_sessions = Arc::clone(live_sessions);
            tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                apply_trailing_resize(session_id, &live_sessions).await;
            });
        }
    }
}

/// Tell a session's [`ResizePacer`] that a grid apply just ran outside it — the
/// attach-time resize and the shared-window authoritative grid both drive
/// `resize_term` directly rather than through an admission.
///
/// Without this the pacer keeps state describing a grid that is no longer on
/// screen: a size held from before the direct apply can still mature over it,
/// and a `last_apply` stamp older than the direct apply lets the next report
/// buy an immediate extra reflow.
pub async fn note_unpaced_resize_apply(session_id: SessionId, live_sessions: &LiveSessionRegistry) {
    let sessions = live_sessions.read().await;
    if let Some(session) = sessions.get(&session_id) {
        lock_resize_pacer(&session.resize_pacer).note_external_apply(std::time::Instant::now());
    }
}

/// Apply whatever size a session's armed trailing timer is holding, once its
/// window has elapsed. A session that left the registry mid-drag has nothing to
/// apply, which is how a close cancels the timer the drag armed.
///
/// Registry presence is not on its own enough to make the held size current: a
/// detach or a direct apply that landed after the timer was armed clears the
/// pending size ([`ResizePacer::discard_pending`],
/// [`ResizePacer::note_external_apply`]), so this finds nothing and the newer
/// grid stands.
async fn apply_trailing_resize(session_id: SessionId, live_sessions: &LiveSessionRegistry) {
    let pending = {
        let sessions = live_sessions.read().await;
        let Some(session) = sessions.get(&session_id) else {
            return;
        };
        lock_resize_pacer(&session.resize_pacer).take_pending(std::time::Instant::now())
    };
    let Some(size) = pending else { return };
    // A trailing apply is by definition deferred: the client's `RequestSnapshot`
    // for this report was answered back when the pacer was still holding it, at
    // the pre-reflow grid. Hand the repaint back now that the grid is real.
    if apply_session_resize(session_id, size, live_sessions).await {
        broadcast_post_resize_snapshot(session_id, live_sessions).await;
    }
}

/// Drive one session's `Term` reflow and `TIOCSWINSZ` at `size` — the work both
/// the leading and the trailing apply do. Returns whether the reflow actually
/// moved the grid, which is what tells a deferred caller it owes a repaint.
async fn apply_session_resize(
    session_id: SessionId,
    size: TerminalSize,
    live_sessions: &LiveSessionRegistry,
) -> bool {
    let (target, resize_fd) = {
        let sessions = live_sessions.read().await;
        let Some(session) = sessions.get(&session_id) else {
            warn!(%session_id, "Resize for unknown session");
            return false;
        };
        (session.grid_target(session_id), Arc::clone(&session.handles.resize_fd))
    };
    if desktop_resize_deferred(session_id, size, live_sessions).await {
        return false;
    }

    let reflowed = resize_term(&target, size).await;

    // Signal the PTY with TIOCSWINSZ.
    if let Err(e) = set_pty_winsize(resize_fd.as_ref(), size) {
        warn!(%session_id, "TIOCSWINSZ failed: {e}");
    }
    reflowed
}

/// A mobile controller that resized this session owns its geometry until its
/// control ends; desktop requests only update the size restored afterwards.
async fn desktop_resize_deferred(
    session_id: SessionId,
    size: TerminalSize,
    live_sessions: &LiveSessionRegistry,
) -> bool {
    let sessions = live_sessions.read().await;
    sessions.get(&session_id).is_some_and(|session| {
        session
            .handles
            .input_authority
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .defer_desktop_resize(size, std::time::Instant::now())
    })
}

/// Push the grid a deferred resize just applied to every sink attached to
/// `session_id`.
///
/// A client asks for the authoritative screen at the moment it reports a new
/// pane size, but a deferred apply — the [`ResizePacer`]'s trailing edge, or the
/// shared-window authoritative-grid debounce — reflows the `Term` long after
/// that request was answered. The reply the client already has therefore
/// describes a grid the server has abandoned, and since the client only asks
/// again on its *own* next size change, a drag that ends leaves the pane
/// permanently rendering stale geometry. Pushing the post-apply screen is what
/// closes that window.
///
/// Leading applies deliberately push nothing: they land ahead of the
/// `RequestSnapshot` that the same report carries, so that reply is already at
/// matching geometry and a push would only duplicate it.
async fn broadcast_post_resize_snapshot(
    session_id: SessionId,
    live_sessions: &LiveSessionRegistry,
) {
    if let Err(error) = repair_session(session_id, live_sessions, RepairTarget::All).await {
        warn!(%session_id, %error, "post-resize replay build failed");
    }
}

/// Buffer output before capture, as for initial attach. A failed or cancelled
/// build must also release the queued bytes, without discarding any of them.
struct RepairBuffer<'a> {
    sinks: &'a ClientWriter,
    session_id: SessionId,
    writers: Vec<SharedWriter>,
    commit: u64,
}

impl Drop for RepairBuffer<'_> {
    fn drop(&mut self) {
        let mut sinks = lock_sinks(self.sinks);
        for writer in &self.writers {
            sinks.finish_attach(writer, self.commit, self.session_id);
        }
    }
}

async fn repair_session(
    session_id: SessionId,
    live_sessions: &LiveSessionRegistry,
    recipient: RepairTarget<'_>,
) -> std::io::Result<()> {
    let (term, cursor, sinks, images, sharing) = {
        let sessions = live_sessions.read().await;
        let session = sessions
            .get(&session_id)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "unknown session"))?;
        (
            Arc::clone(&session.handles.term),
            Arc::clone(&session.handles.term_commit),
            Arc::clone(&session.handles.client_writer),
            Arc::clone(&session.handles.terminal_images),
            Arc::clone(&session.handles.image_sharing),
        )
    };
    let order = Arc::clone(&lock_sinks(&sinks).replay_order);
    let _order = order.lock().await;
    let mut buffer = RepairBuffer { sinks: &sinks, session_id, writers: Vec::new(), commit: 0 };
    buffer.writers = lock_sinks(&sinks).begin_repair(&recipient);
    if buffer.writers.is_empty() {
        return Ok(());
    }
    // PTY ingress holds this lock from fan-out through Term commit. Wait out
    // the last pre-buffer delivery before taking the snapshot, not during encoding.
    drop(images.lock().await);
    let (replay, commit) = crate::attach_flow::take_session_replay(&term, &cursor).await?;
    let message = ServerMessage::SessionReplay { session_id, replay };
    lock_sinks(&sinks).queue_repair(&buffer.writers, &message, &recipient);
    buffer.commit = commit;
    drop(buffer);
    if matches!(recipient, RepairTarget::Overflow { .. }) {
        drain_image_replay_debt(&sinks, session_id, &images, &sharing).await;
    }
    Ok(())
}

async fn handle_search_request(
    session_id: SessionId,
    query: String,
    limit: u32,
    context: &ClientDispatchContext<'_>,
) {
    let sessions = context.server.live_sessions.read().await;
    let Some(session) = sessions.get(&session_id).filter(|s| s.is_attached(context.writer)) else {
        tracing::warn!(%session_id, "client sent SearchRequest for unattached session");
        return;
    };
    let term = Arc::clone(&session.handles.term);
    let term_commit = Arc::clone(&session.handles.term_commit);
    let cache = Arc::clone(&session.handles.search_cache);
    drop(sessions);

    // Only the snapshot needs the `Term` (spec 017 US8-1). The scan is a
    // read of owned data, and the PTY reader task needs this same mutex for
    // every chunk it feeds, so holding it across the scan would stall the
    // session's own output path once per keystroke.
    //
    // The snapshot itself is taken once per query burst (spec 017 US8-2): while
    // the grid stands still, later edits validate the cached picture under the
    // lock and reuse it, so a 10-character query holds the `Term` for one
    // snapshot plus nine key comparisons instead of ten snapshots.
    let snapshot = {
        let term_guard = term.lock().await;
        let key = SnapshotKey {
            commit: term_commit.get(),
            cols: grid_dimension(term_guard.grid().columns()),
            rows: grid_dimension(term_guard.grid().screen_lines()),
            scrollback_rows: u32::try_from(term_guard.grid().history_size()).unwrap_or(u32::MAX),
        };
        cache.get(key).unwrap_or_else(|| {
            let snapshot = Arc::new(snapshot_term(&term_guard));
            cache.store(key, Arc::clone(&snapshot));
            snapshot
        })
    };
    let matches = search_snapshot(&snapshot, &query, limit);

    let msg = ServerMessage::SearchResults { session_id, query, matches };
    send_message(context.writer, &msg).await;
}

/// Narrow a grid extent to the `u16` the wire snapshot carries, saturating so an
/// absurd geometry compares equal to itself rather than wrapping.
fn grid_dimension(extent: usize) -> u16 {
    u16::try_from(extent).unwrap_or(u16::MAX)
}

/// Release the scrollback snapshot cached for a session whose find overlay just
/// closed (spec 017 US8-2).
///
/// Advisory: the reader drops the same entry on the session's next output, so a
/// client that dies with its overlay open costs at most one snapshot until then.
async fn handle_search_closed(session_id: SessionId, context: &ClientDispatchContext<'_>) {
    let sessions = context.server.live_sessions.read().await;
    let Some(session) = sessions.get(&session_id).filter(|s| s.is_attached(context.writer)) else {
        tracing::warn!(%session_id, "client sent SearchClosed for unattached session");
        return;
    };
    session.handles.search_cache.invalidate();
}

fn search_snapshot(snapshot: &ScreenSnapshot, query: &str, limit: u32) -> Vec<SearchMatch> {
    if query.is_empty() || limit == 0 {
        return Vec::new();
    }

    let needle: Vec<char> = query.chars().collect();
    if needle.is_empty() {
        return Vec::new();
    }

    let max_matches = limit as usize;
    let cols = usize::from(snapshot.cols);
    let history_rows = snapshot.scrollback_rows as usize;
    let history_rows_i32 = i32::try_from(history_rows).unwrap_or(i32::MAX);
    let mut matches = Vec::new();

    for row in 0..history_rows {
        if matches.len() >= max_matches {
            break;
        }

        let start = row.saturating_mul(cols);
        let end = start.saturating_add(cols);
        let row_i32 = i32::try_from(row).unwrap_or(i32::MAX);
        let absolute_row = -history_rows_i32 + row_i32;
        push_row_matches(
            snapshot.scrollback.get(start..end).unwrap_or(&[]),
            absolute_row,
            &needle,
            &mut matches,
            max_matches,
        );
    }

    for row in 0..usize::from(snapshot.rows) {
        if matches.len() >= max_matches {
            break;
        }

        let start = row.saturating_mul(cols);
        let end = start.saturating_add(cols);
        let row_i32 = i32::try_from(row).unwrap_or(i32::MAX);
        push_row_matches(
            snapshot.cells.get(start..end).unwrap_or(&[]),
            row_i32,
            &needle,
            &mut matches,
            max_matches,
        );
    }

    matches
}

fn push_row_matches(
    row_cells: &[ScreenCell],
    row: i32,
    needle: &[char],
    matches: &mut Vec<SearchMatch>,
    max_matches: usize,
) {
    if row_cells.is_empty() || needle.is_empty() || row_cells.len() < needle.len() {
        return;
    }

    let haystack: Vec<char> =
        row_cells.iter().map(|cell| if cell.c == '\0' { ' ' } else { cell.c }).collect();
    let last_start = haystack.len().saturating_sub(needle.len());

    for start in 0..=last_start {
        if haystack.get(start..start + needle.len()).is_some_and(|window| window == needle) {
            let Some(col_start) = u16::try_from(start).ok() else { break };
            let Some(col_end) = u16::try_from(start + needle.len() - 1).ok() else { break };
            matches.push(SearchMatch { row, col_start, col_end });
            if matches.len() >= max_matches {
                return;
            }
        }
    }
}

/// Terminal dimensions for `Term::resize()`.
struct ResizeDimensions {
    cols: usize,
    lines: usize,
}

impl alacritty_terminal::grid::Dimensions for ResizeDimensions {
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

/// Lock the `Term` and apply the new dimensions, reporting whether the grid
/// actually moved.
///
/// The deferred apply paths use that answer to decide whether they owe attached
/// clients a repaint: a reflow that changed nothing leaves every client's own
/// `RequestSnapshot` answer still correct, so re-pushing the screen would be a
/// redundant full repaint (scribe-k9o).
pub async fn resize_term(target: &TerminalGridTarget, size: TerminalSize) -> bool {
    resize_term_while(target, size, || true).await.unwrap_or(false)
}

/// [`resize_term`] for a caller whose right to resize can end while it waits
/// for the two locks. `still` is asked with both held, just before anything
/// changes, and `None` means it said no and nothing was resized.
pub async fn resize_term_while(
    target: &TerminalGridTarget,
    size: TerminalSize,
    still: impl FnOnce() -> bool,
) -> Option<bool> {
    // Match ingress/capture lock order. Publish the resize span before either
    // lock can expose the new dimensions alongside old image placements.
    let mut images = target.images.lock().await;
    let mut terminal = target.term.lock().await;
    if !still() {
        return None;
    }
    let observer = images.grid_observer();
    observer.set_cell_size(size.cell_width, size.cell_height);
    let before = (terminal.columns(), terminal.screen_lines());
    terminal
        .resize(ResizeDimensions { cols: usize::from(size.cols), lines: usize::from(size.rows) });
    let changed = before != (terminal.columns(), terminal.screen_lines());
    let span = observe_terminal_resize(&observer, &*terminal, changed);
    publish_grid_span(
        target.session_id,
        &mut images,
        &span,
        &target.client_writer,
        &target.sharing,
    );
    Some(changed)
}

/// Set PTY window size via `TIOCSWINSZ` ioctl.
///
/// Writes a terminal `Winsize` to the PTY fd, which causes the kernel to send
/// `SIGWINCH` to the foreground process group.
pub fn set_pty_winsize(fd: impl AsFd, size: TerminalSize) -> Result<(), ScribeError> {
    let ws = rustix::termios::Winsize {
        ws_row: size.rows,
        ws_col: size.cols,
        ws_xpixel: size.cols.saturating_mul(size.cell_width.max(1)),
        ws_ypixel: size.rows.saturating_mul(size.cell_height.max(1)),
    };

    rustix::termios::tcsetwinsize(fd, ws).map_err(std::io::Error::from).map_err(ScribeError::from)
}

/// Replay the current CWD to a subscriber that may have missed it before attach.
/// Hold the live guard through enqueue so a concurrent shell report always wins.
async fn handle_subscribe(
    session_ids: &[SessionId],
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    writer: &SharedWriter,
    live_sessions: &LiveSessionRegistry,
) -> bool {
    let mut changed = false;
    let mut seen = HashSet::new();
    for &session_id in session_ids {
        if !seen.insert(session_id) {
            continue;
        }
        if !session_attached(live_sessions, session_id, writer).await {
            warn!(%session_id, "Subscribe denied for unattached session");
            continue;
        }
        let mut sessions = live_sessions.write().await;
        let Some(session) = sessions.get_mut(&session_id) else { continue };
        if session.meta.cwd_source == CwdSource::Unconfirmed
            && let Some(cwd) = process_cwd(session.child_pid)
            && session.meta.cwd.as_ref() != Some(&cwd)
        {
            session.meta.cwd = Some(cwd.clone());
            let mut wm = workspace_manager.write().await;
            let named = wm.on_cwd_changed(session_id, &cwd);
            send_to_client(
                &session.handles.client_writer,
                None,
                &ServerMessage::CwdChanged { session_id, cwd },
            );
            if let Some(msg) = named {
                send_to_client(&session.handles.client_writer, None, &msg);
                changed = true;
            }
        } else if let Some(cwd) = session.meta.cwd.as_ref() {
            // A cached reply is for this sink alone, including during attach buffering.
            let message = ServerMessage::CwdChanged { session_id, cwd: cwd.clone() };
            lock_sinks(&session.handles.client_writer).deliver_to(writer, None, &message);
        }
    }
    changed
}

/// Handle `RequestSnapshot` with the bounded whole-pane replay clients already
/// use for attach and overflow repair.
async fn handle_request_snapshot(
    session_id: SessionId,
    writer: &SharedWriter,
    live_sessions: &LiveSessionRegistry,
) {
    if !session_attached(live_sessions, session_id, writer).await {
        send_error(writer, &format!("RequestSnapshot denied for unattached session {session_id}"))
            .await;
        return;
    }

    if let Err(error) =
        repair_session(session_id, live_sessions, RepairTarget::Request(writer)).await
    {
        send_error(writer, &format!("RequestSnapshot repair failed for {session_id}: {error}"))
            .await;
    }
}

/// Handle `CreateWorkspace` — create a new workspace and send info to the client.
async fn handle_create_workspace(
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    writer: &SharedWriter,
) {
    let mut wm = workspace_manager.write().await;
    let workspace_id = wm.create_workspace();
    let (name, accent_color, split_direction, project_root) = wm
        .workspace_info(workspace_id)
        .unwrap_or_else(|| (None, String::from("#a78bfa"), None, None));
    drop(wm);

    let msg = ServerMessage::WorkspaceInfo {
        workspace_id,
        name,
        accent_color,
        split_direction,
        project_root,
    };
    send_message(writer, &msg).await;
}

/// Handle `ListSessions` — reply with all live sessions and their workspace info.
fn list_session_launch_id(
    is_remote: bool,
    requested_window: WindowId,
    envelope_window: WindowId,
    launch_id: Option<&str>,
) -> Option<String> {
    launch_id.filter(|_| !is_remote && requested_window == envelope_window).map(str::to_owned)
}

fn listed_session_ids(
    sessions: &HashMap<SessionId, LiveSession>,
    wm: &WorkspaceManager,
    window_id: WindowId,
) -> Vec<SessionId> {
    let mut ids = wm.sessions_for_window(window_id);
    if ids.is_empty() {
        // Legacy or first-time connection: include only unowned sessions.
        ids.extend(sessions.keys().copied().filter(|&id| wm.window_for_session(id).is_none()));
    }
    ids
}

async fn handle_list_sessions(
    live_sessions: &LiveSessionRegistry,
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    writer: &SharedWriter,
    window_id: WindowId,
    is_remote: bool,
) {
    let queue = writer.queue();
    let mut sessions = live_sessions.read().await;
    let mut wm = workspace_manager.read().await;
    let mut ids = listed_session_ids(&sessions, &wm, window_id);
    let pending: Vec<_> = ids
        .iter()
        .filter_map(|&id| {
            let session = sessions.get(&id)?;
            let cwd = session.meta.cwd.as_ref()?;
            matches!(session.git_branch_cache.fresh(cwd), BranchLookup::Miss)
                .then(|| (id, cwd.clone()))
        })
        .collect();
    if !pending.is_empty() {
        drop(wm);
        drop(sessions);
        resolve_pending_git_branches(&pending, live_sessions).await;
        // Membership, selection and CWD may all have changed during the walk.
        // Take one fresh snapshot and use only branches keyed to its CWDs.
        sessions = live_sessions.read().await;
        wm = workspace_manager.read().await;
        ids = listed_session_ids(&sessions, &wm, window_id);
    }
    let build_info = |sid: SessionId, s: &LiveSession| {
        s.meta.session_info(SessionListing {
            session_id: sid,
            workspace_id: s.workspace_id,
            launch_id: list_session_launch_id(
                is_remote,
                window_id,
                s.env_window_id,
                s.env_envelope_id.as_deref(),
            ),
            git_branch: s.meta.cwd.as_deref().and_then(|cwd| match s.git_branch_cache.fresh(cwd) {
                BranchLookup::Hit(branch) => branch,
                BranchLookup::Miss => None,
            }),
        })
    };

    let infos: Vec<_> = ids
        .into_iter()
        .filter_map(|id| sessions.get(&id).map(|session| build_info(id, session)))
        .collect();

    // Batch per-workspace metadata into the SessionList so clients do not need
    // a separate per-session WorkspaceInfo fan-out during reattach.
    let mut seen = HashSet::new();
    let mut workspaces: Vec<WorkspaceListEntry> = Vec::new();
    for info in &infos {
        if !seen.insert(info.workspace_id) {
            continue;
        }
        if let Some((name, accent_color, split_direction, project_root)) =
            wm.workspace_info(info.workspace_id)
        {
            workspaces.push(WorkspaceListEntry {
                workspace_id: info.workspace_id,
                name,
                accent_color,
                split_direction,
                project_root,
            });
        }
    }
    let workspace_tree = wm.window_tree(window_id).cloned();
    // Keep both read guards through enqueue so a newer update cannot overtake the list.
    queue.enqueue(&ServerMessage::SessionList { sessions: infos, workspace_tree, workspaces });
}

/// Snapshot the controller writer of every connected window's share — the fan-out
/// target for server-wide broadcasts (`QuitRequested` and updater notices). In
/// `SingleController` mode each share has one participant, so
/// this is byte-identical to iterating the pre-015 `connected_clients` values.
pub async fn connected_window_writers(window_shares: &WindowShares) -> Vec<SharedWriter> {
    window_shares
        .read()
        .await
        .values()
        .filter_map(|share| share.controller_writer().cloned())
        .collect()
}

/// Snapshot each window's owning-machine participant: the audience for
/// updater notices, which describe this machine's install. A peer controlling
/// a window would read them as its own and act on the wrong machine.
pub async fn connected_local_window_writers(window_shares: &WindowShares) -> Vec<SharedWriter> {
    window_shares
        .read()
        .await
        .values()
        .filter_map(|share| {
            share.local_participant().map(|participant| Arc::clone(&participant.writer))
        })
        .collect()
}

/// Publish one tracker delta to capable participants whose window contains the repo.
/// A dismissed head stays hidden until the tracker clears that same head.
/// News of a head whose time on show is already up shows nothing, and takes
/// off show whatever older news of that head was there.
pub async fn publish_ci_run_delta(
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    window_shares: &WindowShares,
    views: &SharedCiViews,
    repo_root: &Path,
    delta: CiRunDelta,
) {
    let mut views = views.write().await;
    let told = match delta {
        CiRunDelta::Set(state)
            if views
                .dismissed
                .get(repo_root)
                .is_some_and(|heads| heads.contains(&state.head_sha)) =>
        {
            return;
        }
        // A run the server lost track of a day ago, say: the copy shown
        // from before that would otherwise read "running" for good.
        CiRunDelta::Set(state) if ci_time_is_up(&state, epoch_secs()) => {
            if !views.hide(repo_root, &state.head_sha) {
                return;
            }
            CiRunDelta::Cleared { head_sha: state.head_sha }
        }
        CiRunDelta::Set(state) => {
            let heads = views.shown.entry(repo_root.to_path_buf()).or_default();
            scribe_common::protocol::show_ci_head(heads, state.clone());
            CiRunDelta::Set(state)
        }
        // The head is gone, so its dismissal has nothing left to suppress.
        CiRunDelta::Cleared { head_sha } => {
            views.hide(repo_root, &head_sha);
            let empty = views.dismissed.get_mut(repo_root).is_some_and(|heads| {
                heads.retain(|head| *head != head_sha);
                heads.is_empty()
            });
            if empty {
                views.dismissed.remove(repo_root);
            }
            CiRunDelta::Cleared { head_sha }
        }
    };
    ci_replay::publish(workspace_manager, window_shares, &views, repo_root, told).await;
}

/// Disable drops both displayed heads and the memory suppressing dismissed ones.
pub(crate) async fn clear_ci_views(
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    window_shares: &WindowShares,
    views: &SharedCiViews,
) {
    let mut views = views.write().await;
    views.dismissed.clear();
    for (root, heads) in std::mem::take(&mut views.shown) {
        for state in heads {
            let delta = CiRunDelta::Cleared { head_sha: state.head_sha };
            ci_replay::publish(workspace_manager, window_shares, &views, &root, delta).await;
        }
    }
}

/// Retire the finished heads whose time on show is up, telling every window
/// that shows them. Nothing else ends a finished head short of a newer push
/// or a dismissal, and a phone can do neither.
pub(crate) async fn retire_ci_heads(
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    window_shares: &WindowShares,
    views: &SharedCiViews,
    now_epoch_secs: u64,
) {
    let mut views = views.write().await;
    let retired = views.retire(now_epoch_secs);
    for (repo_root, head_sha) in retired {
        let delta = CiRunDelta::Cleared { head_sha };
        ci_replay::publish(workspace_manager, window_shares, &views, &repo_root, delta).await;
    }
}

/// Look every half minute for finished heads to retire.
pub fn spawn_ci_view_sweeper(
    workspace_manager: Arc<RwLock<WorkspaceManager>>,
    window_shares: WindowShares,
    views: SharedCiViews,
    live_sessions: LiveSessionRegistry,
    watcher: Arc<GitRefWatcherControl>,
) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
        loop {
            tick.tick().await;
            retire_ci_heads(&workspace_manager, &window_shares, &views, epoch_secs()).await;
            if crate::github_ci::github_ci_enabled() {
                let cwds: Vec<_> = live_sessions
                    .read()
                    .await
                    .values()
                    .filter_map(|session| session.meta.cwd.clone())
                    .collect();
                let watcher = Arc::clone(&watcher);
                tokio::task::spawn_blocking(move || watcher.retain_cwds(&cwds));
            }
        }
    });
}

/// Retire the env-store state of every session that is no longer live.
///
/// An explicit close forgets its session there and then. A session that ends
/// on its own (its shell exits, its PTY reaches EOF) does not pass through a
/// close, and its envelope is kept, so it is retired here instead: what is
/// still inside its persist debounce is written, then the baseline (a copy of
/// the shell's whole exported environment), delta, status and persist task
/// go. Until this ran they stayed for the life of the server.
///
/// The env store is asked first and the live registry second. Hook ingress
/// records a session in the env store only once it has found it live, and a
/// session never returns to the registry, so one that is recorded and then
/// not live has ended; asked the other way round, a session created between
/// the two reads would be retired while it runs.
async fn retire_ended_env_sessions(
    env_store: &crate::env_store::EnvStoreState,
    live_sessions: &LiveSessionRegistry,
) {
    let tracked = env_store.tracked_sessions().await;
    if tracked.is_empty() {
        return;
    }
    let ended: Vec<SessionId> = {
        let live = live_sessions.read().await;
        tracked.into_iter().filter(|session| !live.contains_key(session)).collect()
    };
    for session in ended {
        env_store.retire_session(session).await;
    }
}

/// Look every half minute for ended sessions whose env-store state is still
/// held ([`retire_ended_env_sessions`]). A sweep rather than a call from the
/// exit funnel, so that no way a session can end, present or future, has to
/// remember it, and so that state recorded by a hook event that raced the
/// exit is found as well.
pub fn spawn_env_store_sweeper(
    env_store: Arc<crate::env_store::EnvStoreState>,
    live_sessions: LiveSessionRegistry,
) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
        loop {
            tick.tick().await;
            retire_ended_env_sessions(&env_store, &live_sessions).await;
        }
    });
}

pub(crate) use ci_replay::deliver_ci_details;

struct CiDismissRequest<'a> {
    window_id: WindowId,
    writer: &'a SharedWriter,
    is_remote: bool,
    repo_root: PathBuf,
    head_sha: String,
}

async fn dismiss_ci_run(context: &ClientDispatchContext<'_>, repo_root: PathBuf, head_sha: String) {
    apply_ci_dismissal(
        &context.server.workspace_manager,
        &context.server.window_shares,
        &context.server.ci_views,
        CiDismissRequest {
            window_id: context.window_id,
            writer: context.writer,
            is_remote: context.is_remote,
            repo_root,
            head_sha,
        },
    )
    .await;
}

async fn set_ci_detail_interest(
    context: &ClientDispatchContext<'_>,
    repo_root: PathBuf,
    head_sha: String,
    interested: bool,
) {
    if !ci_detail_interest_allowed(
        &context.server.workspace_manager,
        &context.server.window_shares,
        CiDetailInterestRequest {
            window_id: context.window_id,
            writer: context.writer,
            repo_root: &repo_root,
            interested,
        },
    )
    .await
    {
        debug!(window_id = %context.window_id, ?repo_root, "ignoring unauthorized CI detail interest");
        return;
    }
    context.server.github_ci_tracker.set_detail_interest(DetailInterest {
        repo_root,
        head_sha,
        writer: Arc::clone(context.writer),
        interested,
    });
}

struct CiDetailInterestRequest<'a> {
    window_id: WindowId,
    writer: &'a SharedWriter,
    repo_root: &'a Path,
    interested: bool,
}

async fn ci_detail_interest_allowed(
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    window_shares: &WindowShares,
    request: CiDetailInterestRequest<'_>,
) -> bool {
    let shares = window_shares.read().await;
    let capable = shares
        .get(&request.window_id)
        .and_then(|share| share.participant_for_writer(request.writer))
        .is_some_and(|participant| participant.ci.is_some());
    capable
        && (!request.interested
            || workspace_manager
                .read()
                .await
                .window_contains_project_root(request.window_id, request.repo_root))
}

/// Accept an owning capable client's dismissal and synchronize it across views.
async fn apply_ci_dismissal(
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    window_shares: &WindowShares,
    views: &SharedCiViews,
    request: CiDismissRequest<'_>,
) {
    if request.is_remote {
        debug!(window_id = %request.window_id, "ignoring CI dismissal from a remote viewer");
        return;
    }
    let mut views = views.write().await;
    let authorized = {
        let shares = window_shares.read().await;
        let owner = shares.get(&request.window_id).is_some_and(|share| {
            share.is_owner_connection(request.writer)
                && share.participant_for_writer(request.writer).is_some_and(|p| p.ci.is_some())
        });
        owner
            && workspace_manager
                .read()
                .await
                .window_contains_project_root(request.window_id, &request.repo_root)
    };
    if !authorized {
        debug!(window_id = %request.window_id, repo_root = ?request.repo_root, "ignoring unauthorized CI dismissal");
        return;
    }
    if !views.shown.get(&request.repo_root).is_some_and(|heads| {
        heads
            .iter()
            .any(|state| state.head_sha == request.head_sha && !ci_time_is_up(state, epoch_secs()))
    }) {
        return;
    }
    views.hide(&request.repo_root, &request.head_sha);
    let delta = CiRunDelta::Cleared { head_sha: request.head_sha.clone() };
    let heads = views.dismissed.entry(request.repo_root.clone()).or_default();
    heads.retain(|head| head != &request.head_sha);
    heads.insert(0, request.head_sha);
    heads.truncate(MAX_CI_TRACKED_HEADS);
    ci_replay::publish(workspace_manager, window_shares, &views, &request.repo_root, delta).await;
}

/// A switch back to exclusive control needs one final roster so the remaining
/// desktop resumes requesting its own resize repairs.
async fn broadcast_share_roster(server: &IpcServerState, window_id: WindowId, mode_changed: bool) {
    session_access::notify_desktop_window(server, window_id).await;
    let snapshot = {
        let shares = server.window_shares.read().await;
        let Some(share) = shares.get(&window_id) else {
            return;
        };
        if !mode_changed && share.mode == scribe_config::SharingMode::SingleController {
            return;
        }
        let msg = ServerMessage::ShareRoster {
            window_id,
            participants: share.roster(),
            mode: share.mode,
        };
        (msg, share.all_writers())
    };
    let (msg, writers) = snapshot;
    for writer in &writers {
        send_message(writer, &msg).await;
    }
}

/// Feature 015 (T023, FR-015): record a share-membership change on the existing 013
/// remote-audit surface (`REMOTE_AUDIT_TARGET`) so SC-007's 100% coverage holds.
/// `event` is `join` / `leave` / `mode-change`; the participant is named by its control-transition label
/// (`local`, or `device (login)`), matching the feature-013 taxonomy.
fn audit_membership_event(window_id: WindowId, event: &str, identity: &ControllerIdentity) {
    info!(
        target: REMOTE_AUDIT_TARGET,
        "share: {event} window={window_id} participant={}",
        identity.transition_label()
    );
}

/// The post-lock side effects of a live sharing-mode change on one share
/// (feature 015 T032). Resolved under the `window_shares` write lock (state mutated
/// there), then applied — sends + audit — with no lock held (D5).
struct ModeChangeAction {
    window_id: WindowId,
    /// Remote participants detached by a `→ SingleController` flip: each is sent
    /// `ShareEnded { ModeChangedToSingleController }` and then `WindowTakenOver`,
    /// and its sink is removed from the window's sessions.
    detached: Vec<SharedWriter>,
}

/// Feature 015 (T032, FR-017): reconcile every ACTIVE share to `snapshot.mode`
/// immediately on a live mode change. Mutates each share under one write lock, then
/// applies the sends/audit with no lock held (D5).
async fn reconcile_shares_for_mode_change(server: &IpcServerState, snapshot: SharingSnapshot) {
    let actions = {
        let mut shares = server.window_shares.write().await;
        let actions = shares
            .iter_mut()
            .filter_map(|(window_id, share)| {
                apply_mode_change_to_share(*window_id, share, snapshot)
            })
            .collect::<Vec<_>>();
        shares.retain(|_, share| !share.participants.is_empty());
        actions
    };
    for action in actions {
        let window_id = action.window_id;
        for writer in &action.detached {
            // `ShareEnded` first, as when the owner leaves: a displaced
            // desktop reads nothing after `WindowTakenOver`, so the notice
            // that tears its roster down has to arrive ahead of it.
            send_message(
                writer,
                &ServerMessage::ShareEnded {
                    window_id,
                    reason: scribe_common::protocol::ShareEndReason::ModeChangedToSingleController,
                },
            )
            .await;
            // The owning machine ("this machine") is now the sole controller.
            send_message(writer, &ControllerIdentity::Local.window_taken_over()).await;
            detach_sessions(&server.live_sessions, writer).await;
        }
        broadcast_share_roster(server, window_id, true).await;
        audit_membership_event(window_id, "mode-change", &ControllerIdentity::Local);
    }
}

/// Apply a live mode change to one share under the caller's write lock, returning
/// the effects to apply after the lock drops — or `None` when the share is already
/// in the target mode (a no-op reload must not drop control or demote anyone). Also
/// refreshes the share's `control_acquisition` / `participant_limit` snapshots.
fn apply_mode_change_to_share(
    window_id: WindowId,
    share: &mut WindowShare,
    snapshot: SharingSnapshot,
) -> Option<ModeChangeAction> {
    share.control_acquisition = snapshot.control_acquisition;
    share.participant_limit = snapshot.participant_limit;
    if share.mode == snapshot.mode {
        return None; // already in the target mode; nothing to reconcile
    }
    let mut action = ModeChangeAction { window_id, detached: Vec::new() };
    share.mode = snapshot.mode;
    share.grid = AuthoritativeGrid::default();
    for participant in share.participants.values_mut() {
        participant.viewports.clear();
    }
    match snapshot.mode {
        scribe_config::SharingMode::FreeForAll => {
            share.control = ControlState::FreeForAll;
        }
        scribe_config::SharingMode::SingleController => {
            // Detach every remote participant; the owner retains sole control.
            let remotes: Vec<ParticipantId> = share
                .participants
                .iter()
                .filter(|(_, p)| matches!(p.transport, ParticipantTransport::Remote))
                .map(|(id, _)| *id)
                .collect();
            for id in remotes {
                if let Some(p) = share.participants.remove(&id) {
                    action.detached.push(p.writer);
                }
            }
            if let Some(owner) = share.local_participant() {
                share.control = ControlState::LegacyExclusive { writer: Arc::clone(&owner.writer) };
            }
            // Detached remotes get ShareEnded instead of the final roster.
        }
    }
    Some(action)
}

/// Handle `AttachSessions` — take ownership of detached sessions, set the
/// client writer, and send back session + workspace info for each.
async fn handle_attach_sessions(
    session_ids: &[SessionId],
    dimensions: &[TerminalSize],
    context: &mut ClientDispatchContext<'_>,
) {
    // Feature 015 (T012): authorize the attach and learn whether to add the sink
    // additively (shared mode, a viewer joins) or replace it (SingleController /
    // legacy takeover re-point). A denied connection attaches nothing.
    let Some(mode) =
        connection_may_attach(&context.server.window_shares, context.window_id, context.writer)
            .await
    else {
        debug!(
            window_id = %context.window_id,
            "AttachSessions denied: connection may not attach to this window"
        );
        return;
    };
    let additive = !matches!(mode, scribe_config::SharingMode::SingleController);
    let authority = AttachAuthority::of(context);

    let (session_ids, dimensions) =
        filter_attachable_sessions(session_ids, dimensions, context).await;
    let (session_ids, dimensions) =
        admit_image_capable_sessions(session_ids, dimensions, context).await;
    if session_ids.is_empty() {
        return;
    }

    let attached = crate::attach_flow::attach_sessions(
        &session_ids,
        &dimensions,
        &context.server.live_sessions,
        crate::attach_flow::AttachClientContext {
            writer: context.writer,
            additive,
            authority: &authority,
        },
    )
    .await;
    if additive {
        for (&id, &size) in session_ids.iter().zip(&dimensions) {
            if attached.contains(&id) {
                store_participant_viewport(
                    context.server,
                    context.window_id,
                    context.writer,
                    id,
                    size,
                )
                .await;
            }
        }
    }
    admit_attached_sessions(&authority, &context.server.live_sessions, attached, context.writer)
        .await;
    ci_replay::refresh_window(context.server, context.window_id).await;
    session_access::notify_desktop_window(context.server, context.window_id).await;
}

/// Apply the image capability contract to one attach batch.
///
/// A capable viewer latches an unlatched session — that is what makes a
/// created-then-attached session image-enabled. A viewer lacking what a session
/// already latched is refused for that session with the typed mismatch instead
/// of being attached to a screen whose graphics it cannot draw; the rest of its
/// batch still attaches. Zero-viewer retention is unaffected: nothing here
/// clears a latch.
// @lat: [[terminal-images#Terminal Images#Incapable Viewer Refusal]]
async fn admit_image_capable_sessions(
    session_ids: Vec<SessionId>,
    dimensions: Vec<TerminalSize>,
    context: &ClientDispatchContext<'_>,
) -> (Vec<SessionId>, Vec<TerminalSize>) {
    if session_ids.is_empty() {
        return (session_ids, dimensions);
    }
    let viewer = context.writer.queue().image_capabilities();
    let include_dimensions = !dimensions.is_empty();
    let mut allowed_ids = Vec::with_capacity(session_ids.len());
    let mut allowed_dimensions = Vec::with_capacity(dimensions.len());
    let mut refusals = Vec::new();

    let sessions = context.server.live_sessions.read().await;
    for (idx, session_id) in session_ids.into_iter().enumerate() {
        let refusal = sessions.get(&session_id).and_then(|session| {
            let mut sharing = lock_image_sharing(&session.handles.image_sharing);
            match sharing.admit(viewer) {
                Ok(()) => {
                    sharing.latch(viewer);
                    None
                }
                Err(mismatch) => Some(mismatch),
            }
        });
        if let Some(mismatch) = refusal {
            refusals.push((session_id, mismatch));
            continue;
        }
        allowed_ids.push(session_id);
        if include_dimensions {
            allowed_dimensions.push(dimensions.get(idx).copied().unwrap_or_default());
        }
    }
    drop(sessions);

    for (session_id, mismatch) in refusals {
        warn!(
            %session_id,
            window_id = %context.window_id,
            "AttachSessions refused: viewer cannot render this session's latched images"
        );
        send_message(
            context.writer,
            &ServerMessage::TerminalImageCapabilityMismatch { session_id, mismatch },
        )
        .await;
    }

    (allowed_ids, allowed_dimensions)
}

async fn filter_attachable_sessions(
    session_ids: &[SessionId],
    dimensions: &[TerminalSize],
    context: &ClientDispatchContext<'_>,
) -> (Vec<SessionId>, Vec<TerminalSize>) {
    // The batch-level authorization (controller in `SingleController`, any
    // participant in a shared mode) is applied by the caller via
    // `connection_may_attach`; here we only drop sessions that belong to a
    // DIFFERENT window than this connection's.
    let wm = context.server.workspace_manager.read().await;
    let include_dimensions = !dimensions.is_empty();
    let mut allowed_ids = Vec::with_capacity(session_ids.len());
    let mut allowed_dimensions = Vec::with_capacity(dimensions.len().min(session_ids.len()));
    let mut denied_ids = Vec::new();

    for (idx, &session_id) in session_ids.iter().enumerate() {
        match wm.window_for_session(session_id) {
            Some(owner) if owner != context.window_id => {
                warn!(%session_id, owner = %owner, requester = %context.window_id, "AttachSessions denied for another window's session");
                denied_ids.push(session_id);
            }
            _ => {
                allowed_ids.push(session_id);
                if include_dimensions {
                    allowed_dimensions.push(dimensions.get(idx).copied().unwrap_or_default());
                }
            }
        }
    }
    drop(wm);

    for session_id in denied_ids {
        send_error(context.writer, &format!("AttachSessions denied for session {session_id}"))
            .await;
    }

    (allowed_ids, allowed_dimensions)
}

/// Handle `ConfigReloaded` — reload the config file and apply live changes.
async fn handle_config_reloaded(server: &IpcServerState) {
    let workspace_manager = &server.workspace_manager;
    let live_sessions = &server.live_sessions;
    let env_store = &server.env_store;

    // Drop the cached config + theme snapshot first so every reader below —
    // and the dynamic color-query path — resolves against the new file.
    scribe_config::invalidate_config_snapshot();

    // The owner keeps the last applied config when the file does not parse,
    // so returning here leaves every setting, and what a new session starts
    // from, exactly as the previous reload left it.
    let cfg = match server.config.reload() {
        Ok(Some(cfg)) => {
            info!("config reloaded successfully via client request");
            cfg
        }
        Ok(None) => {
            debug!("config reload requested, but this server has no config file to re-read");
            return;
        }
        Err(e) => {
            warn!("config reload failed: {e}");
            return;
        }
    };

    // Feature 013 (T007): poke the remote-control supervisor so it picks up the
    // reloaded `[remote]` config and starts, stops, or rebinds the listener live.
    // Synchronous notify — the actual apply runs on the supervisor task, never on
    // this dispatch loop, and the server is never restarted.
    //
    // First, before anything below: the supervisor reads the config that was
    // just applied, and the rest of a reload waits on the live registry, the
    // Git watcher's worker and the keystore. Switching remote access OFF must
    // not wait behind any of them with its listener still accepting.
    server.remote_control.request_reload();

    server.agent_api.refresh_policy(cfg.agent_api.clone());
    server.updater_handle.reconfigure(&cfg.update);

    let sessions = live_sessions.read().await;
    let mut changed_windows = HashSet::new();
    {
        let mut wm = workspace_manager.write().await;
        wm.set_roots(cfg.workspace_roots.clone());
        for (&session_id, session) in sessions.iter() {
            let fallback =
                session.meta.cwd.is_none().then(|| process_cwd(session.child_pid)).flatten();
            let named_msg = wm.seed_session_project(
                session_id,
                session.meta.cwd.as_deref().or(fallback.as_deref()),
            );
            if let Some(msg) = named_msg {
                send_to_client(&session.handles.client_writer, None, &msg);
                changed_windows.extend(wm.window_for_session(session_id));
            }
        }
    }
    apply_image_master_switch(cfg.images_enabled, &sessions);
    crate::github_ci::set_github_ci_enabled(cfg.github_ci.enabled);
    // What a watcher started by this reload has to be told about, read while
    // the registry is held; the switch itself happens after it is released.
    let github_ci_cwds: Vec<_> = if cfg.github_ci.enabled && !server.git_ref_watcher.is_running() {
        sessions.values().filter_map(|session| session.meta.cwd.clone()).collect()
    } else {
        Vec::new()
    };
    let sessions_len = sessions.len();
    drop(sessions);
    let github_ci_changed =
        switch_git_ref_watching(&server.git_ref_watcher, cfg.github_ci.enabled).await;
    apply_reload_to_sessions(&server.session_manager, live_sessions, &cfg).await;

    if github_ci_changed {
        for cwd in github_ci_cwds {
            observe_git_repository(&server.git_ref_watcher, &cwd);
        }
    }

    for window in changed_windows {
        ci_replay::refresh_window(server, window).await;
    }
    info!(
        scrollback_lines = cfg.scrollback_lines,
        preserve_ai_scrollback = cfg.ai_terminal.preserve_ai_scrollback,
        sessions = sessions_len,
        "config reload applied to live sessions"
    );

    apply_env_persistence_transition(env_store, live_sessions, cfg.env_persistence.enabled).await;
}

/// Spec 020: mirror `terminal.images.enabled` into the process-wide master
/// switch and into every live session's capability latch.
///
/// The process switch decides what the next connection or session is told; the
/// per-session write decides what an already-latched session does from now on.
/// Disabling unlatches, which is what stops advertising, PTY replies, and
/// fan-out immediately — including for a session with no viewer at all.
/// Re-enabling deliberately restores nothing: a capable viewer must latch
/// again, so an application is never told images came back without a renderer
/// behind them.
///
/// Retained bytes and committed scenes belong to each session's PTY reader,
/// which releases them when it observes the switch; this function only reports
/// how many sessions owe that release.
// @lat: [[terminal-images#Terminal Images#Image Master Switch]]
fn apply_image_master_switch(enabled: bool, sessions: &HashMap<SessionId, LiveSession>) -> usize {
    if set_images_master_enabled(enabled) == enabled {
        return 0;
    }
    let releasing = sessions
        .values()
        .filter(|session| {
            lock_image_sharing(&session.handles.image_sharing)
                .set_master_enabled(enabled)
                .releases_state()
        })
        .count();
    info!(
        images_enabled = enabled,
        sessions = sessions.len(),
        releasing,
        "terminal image master switch changed"
    );
    releasing
}

/// The handles a config reload updates on one session, cloned out of the
/// registry so its `Term` lock is awaited with the registry guard released.
struct ReloadTarget {
    session_id: SessionId,
    term: Arc<Mutex<alacritty_terminal::Term<scribe_pty::event_listener::ScribeEventListener>>>,
    scrollback_lines: Arc<AtomicUsize>,
    preserve_ai_scrollback: Arc<AtomicBool>,
    clipboard_command_tx: tokio::sync::mpsc::UnboundedSender<ClipboardCommand>,
}

impl LiveSession {
    /// Clone the handles [`apply_reload_to_sessions`] needs, so the reload
    /// walk can await each `Term` lock after the registry guard is dropped.
    fn stage_for_reload(&self, session_id: SessionId) -> ReloadTarget {
        ReloadTarget {
            session_id,
            term: Arc::clone(&self.handles.term),
            scrollback_lines: Arc::clone(&self.handles.scrollback_lines),
            preserve_ai_scrollback: Arc::clone(&self.handles.preserve_ai_scrollback),
            clipboard_command_tx: self.clipboard_command_tx.clone(),
        }
    }
}

/// Apply a reloaded server config to sessions. New ones: the manager's
/// [`SessionDefaults`] and shell-integration switch, of which this is the
/// only writer after startup. Live
/// ones: refresh the alacritty `TermConfig`, the scrollback cap, the
/// AI-scrollback flag, and the OSC 52 `ClipboardPolicyConfig` snapshot
/// (FR-010). Both from the one `cfg`. The walk reaches only sessions already
/// in the registry, so the defaults are written first and bump the manager's
/// epoch: a session registered after the walk staged its list sees the newer
/// epoch in [`converge_on_current_defaults`] and applies the same values to
/// itself. Extracted from
/// [`handle_config_reloaded`] so the parent stays below the cognitive-
/// complexity budget while keeping the per-session fan-out in one place.
///
/// The caller must not hold a registry guard. The handles are cloned under a
/// read guard that is released before the walk: each `Term` lock is awaited,
/// and a `Term` can be held for a whole replay build, so holding the registry
/// across the walk would stall every attach, create, and close behind it (see
/// [`LiveSessionRegistry`]).
async fn apply_reload_to_sessions(
    session_manager: &SessionManager,
    live_sessions: &LiveSessionRegistry,
    cfg: &crate::config::ScribeConfig,
) {
    let defaults = SessionDefaults::from(cfg);
    let new_scrollback = defaults.scrollback_lines;
    let term_config = build_term_config(new_scrollback);
    session_manager.set_session_defaults(defaults);
    session_manager.set_shell_integration_enabled(cfg.shell_integration_enabled);
    let staged: Vec<ReloadTarget> = {
        let sessions = live_sessions.read().await;
        sessions.iter().map(|(&id, session)| session.stage_for_reload(id)).collect()
    };
    let clipboard_policy = cfg.clipboard_policy.clone();
    for session in staged {
        let session_id = session.session_id;
        session.term.lock().await.set_options(term_config.clone());
        session.scrollback_lines.store(new_scrollback, Ordering::Relaxed);
        session
            .preserve_ai_scrollback
            .store(cfg.ai_terminal.preserve_ai_scrollback, Ordering::Relaxed);
        if session
            .clipboard_command_tx
            .send(ClipboardCommand::RefreshPolicy { policy: clipboard_policy.clone() })
            .is_err()
        {
            debug!(
                %session_id,
                "clipboard policy refresh dropped: command channel closed"
            );
        }
    }
}

/// T035: react to a `terminal.env_persistence.enabled` flip across a
/// `ConfigReloaded`.
///
/// On `false → true`: no proactive action — `hook_ingress` already
/// lazy-initializes per-session `env_store` machinery on the next
/// baseline-ready `EnvChanged`. Just emit a marker log. In practice that
/// event comes from the next *newly started* shell: a shell already
/// running emitted its baseline while the feature was off and had it
/// dropped at the gate, and there is no server→shell trigger to ask for
/// another. "Restart or re-init required" is the semantic, not a gap.
///
/// On `true → false`: stop every per-session persist timer (via
/// [`EnvStoreState::drop_scheduler`]) and best-effort delete every
/// envelope under `restore/env/<window_id>/` for every distinct
/// `env_window_id` in the live-session registry (via
/// [`env_store::store::delete_window_envelopes`]). Failures are logged at
/// warn and do not abort the reload — per FR-009 + R4.6 the disable
/// transition is an explicit user action that fully discards on-disk
/// state, but a partial-delete failure must not poison the rest of the
/// reload path.
///
/// `new_enabled` comes from the same config snapshot the rest of the reload
/// applied (a second disk read here could disagree with it). It is atomically
/// swapped into [`EnvStoreState`]'s cached `last_enabled`. No-op when the flag
/// did not change.
async fn apply_env_persistence_transition(
    env_store: &Arc<crate::env_store::EnvStoreState>,
    live_sessions: &LiveSessionRegistry,
    new_enabled: bool,
) {
    let old_enabled = env_store.swap_last_enabled(new_enabled);

    if old_enabled == new_enabled {
        return;
    }

    if old_enabled && !new_enabled {
        // Disable transition: stop schedulers across all sessions and
        // best-effort delete every envelope under each distinct
        // `env_window_id`. Snapshot session_ids + window_ids under the
        // read lock, then drop the lock before doing any async work that
        // could await for a non-trivial time.
        let (session_ids, window_ids): (Vec<SessionId>, HashSet<WindowId>) = {
            let sessions = live_sessions.read().await;
            let ids: Vec<SessionId> = sessions.keys().copied().collect();
            let wids: HashSet<WindowId> =
                sessions.values().map(|live| live.env_window_id).collect();
            (ids, wids)
        };

        for sid in &session_ids {
            env_store.drop_scheduler(*sid).await;
        }

        for wid in &window_ids {
            if let Err(e) = crate::env_store::store::delete_window_envelopes(*wid).await {
                warn!(
                    target: "scribe_server::ipc_server",
                    error = ?e,
                    window_id = %wid,
                    "delete_window_envelopes failed on env-persistence disable transition"
                );
            }
        }

        info!(
            target: "scribe_server::ipc_server",
            sessions = session_ids.len(),
            windows = window_ids.len(),
            "env persistence disabled; schedulers dropped and envelopes deleted"
        );
    } else {
        info!(
            target: "scribe_server::ipc_server",
            "env persistence enabled; per-session machinery will initialize on next EnvChanged event"
        );
    }
}

/// Broadcast `QuitRequested` to all connected clients, including the sender.
///
/// Deliberately no env-envelope sweep here. A quit ends the clients while
/// every session keeps running on this server, and each window's cold-restart
/// snapshot survives the quit precisely so a later server crash or reboot can
/// replay those panes — a replay that asks for its saved env by the same
/// launch id the envelope is filed under. Sweeping on quit silently broke that
/// restore for every quit-then-crash sequence. Envelope deletion stays where
/// destruction is actually requested: `CloseSession` / `CloseWindow`, the
/// feature-disable transition, and the orphan GC for launches no snapshot
/// still names. A stale envelope cannot leak into a fresh terminal either way:
/// new tabs mint a fresh launch id and read no envelope.
async fn handle_quit_all(sender_window_id: WindowId, window_shares: &WindowShares) {
    info!(%sender_window_id, "QuitAll requested — broadcasting QuitRequested");
    let quit_msg = ServerMessage::QuitRequested;
    for writer in connected_window_writers(window_shares).await {
        send_message(&writer, &quit_msg).await;
    }
}

async fn handle_list_windows(
    window_shares: &WindowShares,
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    writer: &SharedWriter,
) {
    let shares = window_shares.read().await;
    let wm = workspace_manager.read().await;

    let mut window_ids: HashSet<WindowId> = wm.window_ids_with_sessions();
    window_ids.extend(shares.keys().copied());

    // Feature 013: enrich each entry with the picker/indicator context —
    // workspace names for the window list (FR-005) and the current remote
    // controller's device + account when the window is remote-controlled
    // (FR-009b / SC-006). A locally-controlled or unconnected window carries
    // `controller = None`.
    let mut windows: Vec<WindowInfo> = window_ids
        .into_iter()
        .map(|window_id| WindowInfo {
            window_id,
            session_count: wm.sessions_for_window(window_id).len(),
            connected: shares.contains_key(&window_id),
            workspace_names: wm.workspace_names_for_window(window_id),
            controller: shares
                .get(&window_id)
                .and_then(WindowShare::controller_identity)
                .and_then(ControllerIdentity::to_controller_info),
            // Feature 015 (T022/T026): share occupancy for the connect picker —
            // the remote participants, the window's mode, and the total participant
            // count. Absent (empty / None / 0) for an unconnected window.
            participants: shares
                .get(&window_id)
                .map(WindowShare::remote_controller_infos)
                .unwrap_or_default(),
            mode: shares.get(&window_id).map(|share| share.mode),
            participant_count: shares.get(&window_id).map_or(0, |share| share.participants.len()),
        })
        .collect();
    windows.sort_by_key(|info| info.window_id.to_full_string());
    drop(wm);
    drop(shares);

    send_message(writer, &ServerMessage::WindowList { windows }).await;
}

async fn handle_dispatch_action(
    requested_window_id: Option<WindowId>,
    action: AutomationAction,
    window_shares: &WindowShares,
    sender_window_id: WindowId,
    writer: &SharedWriter,
) {
    if let Some(window_id) = requested_window_id
        && window_id != sender_window_id
    {
        send_error(writer, &format!("cannot dispatch action to another window: {window_id}")).await;
        return;
    }

    let shares = window_shares.read().await;
    let requested_window_id = requested_window_id.unwrap_or(sender_window_id);
    let target_window_id = shares.contains_key(&requested_window_id).then_some(requested_window_id);

    let target_share = target_window_id.and_then(|window_id| shares.get(&window_id));
    // A guest in a shared window offers its actions to the window's owner
    // this way, so membership is enough. A connection that lost the window
    // to a takeover is no longer a member.
    let sender_attached =
        target_share.is_some_and(|share| share_connection_is_attached(share, writer));
    let target_writer = target_share.and_then(|share| share.controller_writer().cloned());
    drop(shares);

    let Some(target_window_id) = target_window_id else {
        send_error(writer, &format!("window not connected: {requested_window_id}")).await;
        return;
    };
    if !sender_attached {
        let refusal = format!("this connection no longer holds window {target_window_id}");
        send_error(writer, &refusal).await;
        return;
    }
    let Some(target_writer) = target_writer else {
        send_error(writer, &format!("window not connected: {target_window_id}")).await;
        return;
    };

    if !try_send_message(&target_writer, &ServerMessage::RunAction { action }) {
        send_error(writer, &format!("failed to dispatch action to {target_window_id}")).await;
        return;
    }

    send_message(writer, &ServerMessage::ActionDispatched { window_id: target_window_id }).await;
}

// @lat: [[server#Server#Agent API#Actions and input#Focus resolves the session's window]]
/// The window an action targets: the caller's explicit choice, else the
/// window holding the session a focus-session action names, else `None` for
/// the caller's own fallback. A focus on a session no window holds is the
/// session's `Err`, so a stale tab reference fails instead of guessing.
async fn resolve_action_window(
    requested_window_id: Option<WindowId>,
    action: &AutomationAction,
    workspace_manager: &RwLock<WorkspaceManager>,
) -> Result<Option<WindowId>, SessionId> {
    let (None, AutomationAction::FocusSession { session_id }) = (requested_window_id, action)
    else {
        return Ok(requested_window_id);
    };
    workspace_manager.read().await.window_for_session(*session_id).map(Some).ok_or(*session_id)
}

/// Route a local one-shot CLI action without registering or impersonating a
/// window. Unlike a post-`Hello` client, the transient caller has no window of
/// its own: an explicit target is allowed, a focus-session action targets the
/// session's window, and any other omission is unambiguous only when exactly
/// one window is connected.
async fn handle_transient_dispatch_action(
    requested_window_id: Option<WindowId>,
    action: AutomationAction,
    window_shares: &WindowShares,
    workspace_manager: &RwLock<WorkspaceManager>,
    writer: &SharedWriter,
) {
    let requested_window_id =
        match resolve_action_window(requested_window_id, &action, workspace_manager).await {
            Ok(window_id) => window_id,
            Err(session_id) => {
                send_error(writer, &format!("no open tab or pane for session {session_id}")).await;
                return;
            }
        };
    let shares = window_shares.read().await;
    let target_window_id = match requested_window_id {
        Some(window_id) if shares.contains_key(&window_id) => Some(window_id),
        Some(window_id) => {
            drop(shares);
            send_error(writer, &format!("window not connected: {window_id}")).await;
            return;
        }
        None if shares.is_empty() => {
            drop(shares);
            send_error(writer, "cannot dispatch action: no connected windows").await;
            return;
        }
        None if shares.len() > 1 => {
            let count = shares.len();
            drop(shares);
            send_error(
                writer,
                &format!("cannot dispatch action without --window: {count} connected windows"),
            )
            .await;
            return;
        }
        None => shares.keys().next().copied(),
    };

    let Some(target_window_id) = target_window_id else {
        drop(shares);
        send_error(writer, "cannot dispatch action: no connected windows").await;
        return;
    };
    let target_writer =
        shares.get(&target_window_id).and_then(|share| share.controller_writer().cloned());
    drop(shares);

    let Some(target_writer) = target_writer else {
        send_error(writer, &format!("window not connected: {target_window_id}")).await;
        return;
    };
    if !try_send_message(&target_writer, &ServerMessage::RunAction { action }) {
        send_error(writer, &format!("failed to dispatch action to {target_window_id}")).await;
        return;
    }

    send_message(writer, &ServerMessage::ActionDispatched { window_id: target_window_id }).await;
}

struct AgentActionContext {
    state: crate::agent_api::AgentApiState,
    caller: usize,
    window_shares: WindowShares,
    workspace_manager: Arc<RwLock<WorkspaceManager>>,
}

async fn run_agent_action(
    context: AgentActionContext,
    requested_window_id: Option<WindowId>,
    action: AutomationAction,
    origin_session_id: Option<SessionId>,
) -> Result<scribe_common::agent::AgentActionResult, scribe_common::agent::AgentError> {
    let requested_window_id =
        resolve_action_window(requested_window_id, &action, &context.workspace_manager)
            .await
            .map_err(|session_id| scribe_common::agent::AgentError::NotFound {
                message: format!("session {session_id} is not open"),
            })?;
    let (target_window_id, target_writer) = {
        let shares = context.window_shares.read().await;
        let target_window_id = if let Some(window_id) = requested_window_id {
            window_id
        } else {
            let mut window_ids = shares.keys().copied();
            match (window_ids.next(), window_ids.next()) {
                (Some(window_id), None) => window_id,
                _ => {
                    return Err(scribe_common::agent::AgentError::AmbiguousTarget {
                        message: format!(
                            "action target omitted with {} connected windows",
                            shares.len()
                        ),
                    });
                }
            }
        };
        let writer = shares
            .get(&target_window_id)
            .and_then(WindowShare::controller_writer)
            .cloned()
            .ok_or_else(|| scribe_common::agent::AgentError::NotFound {
                message: format!("window {target_window_id} not connected"),
            })?;
        (target_window_id, writer)
    };

    let affected_session = {
        let workspaces = context.workspace_manager.read().await;
        affected_action_session(&workspaces, target_window_id, &action, origin_session_id)
    };
    let _activity = affected_session
        .map(|session_id| context.state.activity().acquire(session_id, context.caller));

    context
        .state
        .run_correlated_action(
            action_client_key(&target_writer),
            action,
            AGENT_ACTION_COMPLETION_TIMEOUT,
            |message| async move { try_send_message(&target_writer, &message) },
        )
        .await
}

fn affected_action_session(
    workspace_manager: &WorkspaceManager,
    target_window_id: WindowId,
    action: &AutomationAction,
    origin_session_id: Option<SessionId>,
) -> Option<SessionId> {
    let session_id = match action {
        AutomationAction::FocusSession { session_id } => *session_id,
        _ => origin_session_id?,
    };
    (workspace_manager.window_for_session(session_id) == Some(target_window_id))
        .then_some(session_id)
}

#[cfg(test)]
thread_local! {
    /// Test-only stand-in for the OS keystore probe: when set, the probe
    /// reports success without touching the runner's real keystore, so the
    /// `EnvPreflight` reply path can be driven deterministically.
    static ENV_PREFLIGHT_PROBE_STUBBED: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// The keystore probe behind [`handle_env_preflight`].
async fn env_preflight_probe() -> Result<(), crate::env_store::keystore::KeystoreError> {
    #[cfg(test)]
    if ENV_PREFLIGHT_PROBE_STUBBED.with(std::cell::Cell::get) {
        return Ok(());
    }
    crate::env_store::keystore::preflight().await
}

/// Run the OS keystore preflight probe on behalf of the settings UI and
/// reply with `ServerMessage::EnvPreflightResult`.
///
/// `EnvPreflight` is a user-triggered, infrequent request (toggle in
/// Settings → Terminal → General). The handler awaits the keystore probe
/// inline — `keystore::preflight()` already wraps the synchronous keyring
/// calls in `spawn_blocking`, so the dispatch loop is not stalled. No
/// retry, throttle, or rate limit is applied here per design.
///
/// Reached two ways: as a window message from a registered client, and as a
/// transient first frame from the settings window, which registers nothing.
async fn handle_env_preflight(writer: &SharedWriter) {
    let result = match env_preflight_probe().await {
        Ok(()) => ServerMessage::EnvPreflightResult { ok: true, error: None },
        Err(e) => {
            tracing::warn!(
                target: "scribe_server::ipc_server",
                error = ?e,
                "env preflight failed"
            );
            ServerMessage::EnvPreflightResult {
                ok: false,
                error: Some(crate::env_store::keystore::to_preflight_error(&e)),
            }
        }
    };
    send_message(writer, &result).await;
}

/// Send a `ServerMessage` to the client, logging errors.
pub async fn send_message(writer: &SharedWriter, msg: &ServerMessage) {
    let _ = try_send_message(writer, msg);
}

/// Select one owning-machine client that advertised agent prompt support.
/// Stable window ordering keeps originless or stale callers from spraying the
/// same prompt across several windows; the policy engine correlates the reply.
async fn first_local_agent_api_writer(window_shares: &WindowShares) -> Option<SharedWriter> {
    window_shares
        .read()
        .await
        .iter()
        .filter_map(|(window_id, share)| {
            share.local_agent_api_writer().map(|writer| (window_id, writer))
        })
        .min_by_key(|(window_id, _)| window_id.to_full_string())
        .map(|(_, writer)| writer)
}

fn agent_request_origin_session_id(
    request: &scribe_common::agent::AgentRequest,
) -> Option<SessionId> {
    match request {
        scribe_common::agent::AgentRequest::World { origin_session_id, .. }
        | scribe_common::agent::AgentRequest::Siblings { origin_session_id, .. }
        | scribe_common::agent::AgentRequest::ReadScreen { origin_session_id, .. }
        | scribe_common::agent::AgentRequest::DispatchAction { origin_session_id, .. }
        | scribe_common::agent::AgentRequest::WriteInput { origin_session_id, .. }
        | scribe_common::agent::AgentRequest::Capabilities { origin_session_id, .. } => {
            *origin_session_id
        }
    }
}

/// Select a local prompt writer from caller orientation when it still names a
/// live window. A known origin never falls back to another window: an incapable
/// origin window makes prompt policy deny headlessly. Missing origins retain the
/// stable fallback for external CLI callers.
async fn local_agent_api_writer_for_request(
    window_shares: &WindowShares,
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    request: &scribe_common::agent::AgentRequest,
) -> Option<SharedWriter> {
    let Some(origin_session_id) = agent_request_origin_session_id(request) else {
        return first_local_agent_api_writer(window_shares).await;
    };
    let origin_window_id = workspace_manager.read().await.window_for_session(origin_session_id);
    let Some(origin_window_id) = origin_window_id else {
        return first_local_agent_api_writer(window_shares).await;
    };
    window_shares.read().await.get(&origin_window_id).and_then(WindowShare::local_agent_api_writer)
}

/// What one capability prompt is about, copied out of the request so the prompt
/// sender can describe it without borrowing the request.
enum AgentPromptSubject {
    /// A screen read or an input write against one session.
    Session(SessionId),
    /// A window automation action.
    Action { action: AutomationAction, window: Option<WindowId> },
    /// Server-wide metadata, where the raw target already says everything.
    Server,
}

impl From<&scribe_common::agent::AgentRequest> for AgentPromptSubject {
    fn from(request: &scribe_common::agent::AgentRequest) -> Self {
        use scribe_common::agent::AgentRequest as Request;
        match request {
            Request::ReadScreen { session_id, .. } | Request::WriteInput { session_id, .. } => {
                Self::Session(*session_id)
            }
            Request::DispatchAction { action, window, .. } => {
                Self::Action { action: action.clone(), window: *window }
            }
            Request::World { .. } | Request::Siblings { .. } | Request::Capabilities { .. } => {
                Self::Server
            }
        }
    }
}

/// Everything one capability prompt needs on its way to a local window: the
/// chosen writer plus the registries that turn the request into the display
/// context the consent dialog renders.
struct AgentPromptDelivery {
    client: SharedWriter,
    live_sessions: LiveSessionRegistry,
    workspace_manager: Arc<RwLock<WorkspaceManager>>,
    origin_session_id: Option<SessionId>,
    subject: AgentPromptSubject,
}

impl AgentPromptDelivery {
    /// Bind one chosen prompt writer to the registries that describe `request`.
    fn new(
        server: &IpcServerState,
        request: &scribe_common::agent::AgentRequest,
        client: SharedWriter,
    ) -> Self {
        Self {
            client,
            live_sessions: Arc::clone(&server.live_sessions),
            workspace_manager: Arc::clone(&server.workspace_manager),
            origin_session_id: agent_request_origin_session_id(request),
            subject: AgentPromptSubject::from(request),
        }
    }

    /// Fill in the display context and send the prompt.
    async fn send(self, mut message: ServerMessage) {
        if let ServerMessage::AgentPromptRequest { context, .. } = &mut message {
            *context = self.context().await;
        }
        send_message(&self.client, &message).await;
    }

    /// Resolve the display context one consent dialog needs to be answerable.
    ///
    /// Runs in the transport at prompt-send time, not in the policy engine: the
    /// engine stays metadata-only so `PromptKey` and burst parking are
    /// unchanged, and nothing here is read for a request policy did not decide
    /// to prompt for. An originless or stale caller resolves to no origin at
    /// all, which the dialog renders as an explicit unknown session.
    async fn context(&self) -> scribe_common::protocol::AgentPromptContext {
        let mut context = scribe_common::protocol::AgentPromptContext::default();
        {
            let sessions = self.live_sessions.read().await;
            if let Some(origin) = self.origin_session_id.and_then(|id| sessions.get(&id)) {
                context.origin_title = Some(session_display_title(origin));
                context.origin_cwd =
                    origin.meta.cwd.as_ref().map(|cwd| cwd.to_string_lossy().into_owned());
                context.origin_task_label = origin.meta.task_label.clone();
            }
            if let AgentPromptSubject::Session(session_id) = &self.subject {
                context.target_description = sessions.get(session_id).map(describe_target_session);
            }
        }
        if let AgentPromptSubject::Action { action, window } = &self.subject {
            let workspace_names = match window {
                Some(window_id) => {
                    self.workspace_manager.read().await.workspace_names_for_window(*window_id)
                }
                None => Vec::new(),
            };
            context.target_description =
                Some(describe_target_action(action, *window, &workspace_names));
        }
        context
    }
}

/// A live session's best display name. Falls back to the shell it is running
/// when no OSC title has landed yet, so a session Scribe *did* resolve never
/// renders as the dialog's unknown-session case.
fn session_display_title(session: &LiveSession) -> String {
    session.meta.title.clone().unwrap_or_else(|| session.meta.shell_name.clone())
}

/// "<title> — <cwd>" for the session a screen read or input write is aimed at.
fn describe_target_session(session: &LiveSession) -> String {
    let mut description = session_display_title(session);
    if let Some(cwd) = session.meta.cwd.as_ref() {
        description.push_str(" — ");
        description.push_str(&cwd.to_string_lossy());
    }
    description
}

/// "<action> in <window>" for a dispatched automation action, naming the target
/// window by its workspaces where they are named.
fn describe_target_action(
    action: &AutomationAction,
    window: Option<WindowId>,
    workspace_names: &[String],
) -> String {
    let mut description = action_phrase(action);
    if let Some(window_id) = window {
        description.push_str(" in ");
        if workspace_names.is_empty() {
            description.push_str(&window_id.to_string());
        } else {
            description.push_str(&workspace_names.join(", "));
        }
    }
    description
}

/// Plain-language name for one automation action, for the consent dialog.
/// Exhaustive on purpose: a new action must be named here rather than reaching
/// a user as a debug rendering.
fn action_phrase(action: &AutomationAction) -> String {
    match action {
        AutomationAction::OpenSettings => "Open settings".into(),
        AutomationAction::OpenFind => "Open find".into(),
        AutomationAction::NewTab => "Open a new tab".into(),
        AutomationAction::NewClaudeTab => "Open a new Claude tab".into(),
        AutomationAction::NewClaudeResumeTab => "Resume a Claude tab".into(),
        AutomationAction::NewCodexTab => "Open a new Codex tab".into(),
        AutomationAction::NewCodexResumeTab => "Resume a Codex tab".into(),
        AutomationAction::SplitVertical => "Split the pane vertically".into(),
        AutomationAction::SplitHorizontal => "Split the pane horizontally".into(),
        AutomationAction::ClosePane => "Close the pane".into(),
        AutomationAction::CloseTab => "Close the tab".into(),
        AutomationAction::NewWindow => "Open a new window".into(),
        AutomationAction::SwitchProfile { name } => format!("Switch to profile {name}"),
        AutomationAction::OpenUpdateDialog => "Open the update dialog".into(),
        AutomationAction::FocusSession { .. } => "Focus a session".into(),
    }
}

/// Spec 027 transient one-shot: route an `AgentRequest` through the agent
/// dispatcher and reply on the same connection, which then closes without
/// registering a window or attaching a session. The protected registry seams
/// are closures over this server's live-session, share, and workspace state;
/// they run only after the dispatcher's policy gate admits the request.
async fn handle_transient_agent_request(
    server: &IpcServerState,
    writer: &SharedWriter,
    request: &scribe_common::agent::AgentRequest,
) {
    if request.requests_progress_ack()
        && !matches!(request, scribe_common::agent::AgentRequest::Capabilities { .. })
    {
        send_message(
            writer,
            &ServerMessage::AgentRequestAccepted { request_id: request.request_id() },
        )
        .await;
    }
    let prompt_writer = local_agent_api_writer_for_request(
        &server.window_shares,
        &server.workspace_manager,
        request,
    )
    .await;
    let live_sessions = Arc::clone(&server.live_sessions);
    let world_sessions = Arc::clone(&server.live_sessions);
    let world_shares = Arc::clone(&server.window_shares);
    let world_workspaces = Arc::clone(&server.workspace_manager);
    let world_transfers = Arc::clone(&server.workspace_transfers);
    let agent_api = server.agent_api.clone();
    let action_shares = Arc::clone(&server.window_shares);
    let action_workspaces = Arc::clone(&server.workspace_manager);
    let action_caller = action_client_key(writer);
    let action_origin = match request {
        scribe_common::agent::AgentRequest::DispatchAction { origin_session_id, .. } => {
            *origin_session_id
        }
        _ => None,
    };
    let dispatch = Box::pin(crate::agent_api::dispatch(
        &server.agent_api,
        action_caller,
        request,
        crate::agent_api::DispatchSources {
            capture_world: move || async move {
                // Spec 029: world/siblings snapshots must reflect a workspace
                // transfer atomically, so the capture waits out any commit in
                // flight by holding the transfer gate across the copy.
                let _transfer_gate = world_transfers.lock().await;
                crate::agent_api::world::capture(
                    &world_sessions,
                    &world_shares,
                    &world_workspaces,
                    copy_live_session_for_agent,
                )
                .await
            },
            lookup_session: move |session_id| async move {
                let sessions = live_sessions.read().await;
                sessions.get(&session_id).map(|session| crate::agent_api::AgentSessionTarget {
                    term: Arc::clone(&session.handles.term),
                    pty_write: Arc::clone(&session.handles.pty_write),
                    input_authority: Arc::clone(&session.handles.input_authority),
                    input_handoff: Arc::clone(&session.handles.input_handoff),
                    title: session.meta.title.clone(),
                    cwd: session.meta.cwd.clone(),
                })
            },
            run_action: move |window_id, action| async move {
                run_agent_action(
                    AgentActionContext {
                        state: agent_api,
                        caller: action_caller,
                        window_shares: action_shares,
                        workspace_manager: action_workspaces,
                    },
                    window_id,
                    action,
                    action_origin,
                )
                .await
            },
        },
        // Display context is resolved on the way out, so only a request that
        // actually raised a prompt reads session state for it.
        prompt_writer.map(|client| {
            let delivery = AgentPromptDelivery::new(server, request, client);
            move |message| delivery.send(message)
        }),
    ))
    .await;
    send_message(writer, &ServerMessage::AgentResponse(dispatch.response().clone())).await;
}

/// Copy one live session's allowlisted metadata for an agent world capture.
/// Defined here rather than in `agent_api::world` so `LiveSession`'s private
/// fields — including retained prompt state — stay private to this module.
/// The workspace-manager mapping names the session's window; a session not
/// yet assigned there falls back to its stable creation-time owner.
fn copy_live_session_for_agent(
    session_id: SessionId,
    session: &LiveSession,
    window: Option<WindowId>,
) -> crate::agent_api::world::CapturedSession {
    crate::agent_api::world::CapturedSession {
        session_id,
        window_id: window.unwrap_or(session.env_window_id),
        workspace_id: session.workspace_id,
        title: session.meta.title.clone(),
        cwd: session.meta.cwd.clone(),
        ai_state: session.meta.ai_state.clone(),
        ai_provider_hint: session.meta.ai_provider_hint,
        task_label: session.meta.task_label.clone(),
        tab_id: None,
    }
}

async fn connection_supports_agent_api(
    window_shares: &WindowShares,
    window_id: WindowId,
    writer: &SharedWriter,
) -> bool {
    window_shares
        .read()
        .await
        .get(&window_id)
        .and_then(|share| share.participant_for_writer(writer))
        .is_some_and(|participant| participant.caps().has(Cap::AgentApi))
}

async fn handle_agent_prompt_response(
    context: &ClientDispatchContext<'_>,
    prompt_id: scribe_common::protocol::PromptId,
    decision: scribe_common::protocol::ClipboardDecision,
) {
    if context.is_remote
        || !connection_supports_agent_api(
            &context.server.window_shares,
            context.window_id,
            context.writer,
        )
        .await
    {
        debug!(?prompt_id, "ignored agent prompt response from an incapable client");
    } else if !context.server.agent_api.resolve_prompt(prompt_id, decision) {
        debug!(?prompt_id, "ignored unknown or stale agent prompt response");
    }
}

/// Send an agent-only frame to participants that advertised `agent_api`.
///
/// Keeping the capability filter beside the participant registry makes every
/// agent activity/prompt broadcast fail closed for old clients.
async fn send_agent_api_message(
    window_shares: &WindowShares,
    window_id: WindowId,
    msg: &ServerMessage,
) {
    let writers = window_shares
        .read()
        .await
        .get(&window_id)
        .map(WindowShare::agent_api_writers)
        .unwrap_or_default();
    for writer in writers {
        send_message(&writer, msg).await;
    }
}

/// Hand one `ServerMessage` to a connection's bounded output queue. Never blocks
/// on the socket: overflow is absorbed inside the queue, so this returns `false`
/// only when the connection is already closed.
fn try_send_message(writer: &SharedWriter, msg: &ServerMessage) -> bool {
    writer.send(msg)
}

fn action_client_key(writer: &SharedWriter) -> usize {
    Arc::as_ptr(writer).cast::<()>() as usize
}

/// Fan a `ServerMessage` out to every sink attached to a session (feature 015 T007,
/// D1). No-op when detached (the set is empty).
///
/// `commit` is the [`TermCommit`] cursor value that already includes this frame's
/// effect on the shared `Term`, or `None` for frames a replay snapshot cannot
/// carry (metadata, exit, workspace naming). Sinks still awaiting their attach
/// replay buffer the frame against that cursor; `Live` sinks enqueue it. Nothing
/// here awaits, so the per-session set's lock is never held across a sink send
/// and no participant can back-pressure the PTY path.
fn send_to_client(client_writer: &ClientWriter, commit: Option<u64>, msg: &ServerMessage) {
    lock_sinks(client_writer).fan_out(commit, msg);
}

/// Fan typed image records out to the capable sinks only, returning how many
/// viewers received them. Zero viewers is a normal, non-error outcome: an
/// image-latched session keeps parsing and retaining state while unwatched.
pub fn send_image_records(
    client_writer: &ClientWriter,
    session_id: SessionId,
    required: TerminalImageCapabilities,
    messages: &[ServerMessage],
) -> usize {
    lock_sinks(client_writer).fan_out_images(session_id, required, messages)
}

/// How many capable sinks currently owe this session a combined image replay.
pub fn image_replay_debt(
    client_writer: &ClientWriter,
    required: TerminalImageCapabilities,
) -> usize {
    lock_sinks(client_writer).image_replay_debt(required)
}

/// Deliver one planned combined replay burst to every capable sink that owes
/// one, clearing its debt. The burst is planned once regardless of how many
/// sinks receive it.
pub fn send_image_replay(
    client_writer: &ClientWriter,
    required: TerminalImageCapabilities,
    records: &[ServerMessage],
) -> usize {
    let degraded = quota_exceeded_image_replay(records);
    lock_sinks(client_writer).fan_out_image_replay(required, records, &degraded)
}

fn quota_exceeded_image_replay(records: &[ServerMessage]) -> Vec<ServerMessage> {
    let Some(ServerMessage::TerminalImageReplay {
        session_id,
        message: TerminalImageReplayMessage::Begin { generation, after_sequence, active_screen, .. },
    }) = records.first()
    else {
        return Vec::new();
    };
    let observed_bytes = u64::try_from(keep_batch_cost(records)).unwrap_or(u64::MAX);
    terminal_image_replay::quota_exceeded_replay(
        *generation,
        *after_sequence,
        active_screen.unwrap_or(TerminalScreenKind::Primary),
        observed_bytes,
    )
    .into_iter()
    .map(|message| ServerMessage::TerminalImageReplay { session_id: *session_id, message })
    .collect()
}

/// Install an attaching connection's sink on a session in the buffering state,
/// before its replay snapshot is taken (see [`AttachedSinks::begin_attach`]).
pub async fn begin_sink_attach(
    client_writer: &ClientWriter,
    writer: &SharedWriter,
    additive: bool,
) {
    let queue = writer.queue();
    lock_sinks(client_writer).begin_attach(writer, queue, additive);
}

/// Release a buffering sink once its replay is on the wire (see
/// [`AttachedSinks::finish_attach`]).
pub fn finish_sink_attach(
    client_writer: &ClientWriter,
    writer: &SharedWriter,
    snapshot_commit: u64,
    session_id: SessionId,
) {
    lock_sinks(client_writer).finish_attach(writer, snapshot_commit, session_id);
}

/// Send an error message to the client.
async fn send_error(writer: &SharedWriter, message: &str) {
    let msg = ServerMessage::Error { message: message.to_owned(), create_launch_id: None };
    send_message(writer, &msg).await;
}

/// Refuse one `CreateSession`, naming the request so its sender can retire it.
///
/// A bare [`send_error`] cannot say which request failed, and the client pairs
/// its creates with their answers; the echoed id keeps one refusal from
/// shifting every later pairing. `None` (a request that named no id, or a
/// remote connection whose id was cleared) is the plain error older clients
/// already receive.
async fn refuse_create(writer: &SharedWriter, create_launch_id: Option<String>, message: &str) {
    let msg = ServerMessage::Error { message: message.to_owned(), create_launch_id };
    send_message(writer, &msg).await;
}

// ── PTY reader task ─────────────────────────────────────────────

/// The dual-path read loop: raw bytes to UI (fast path) + Term state + metadata.
///
/// Uses `ClientWriter` (optional) so the task keeps running even when no
/// client is connected. Output is silently dropped when detached, but the
/// `Term` state continues to be updated.
///
/// A panic inside the loop is caught here and ends the session through the
/// same finalizer as any other stop. The loop runs the terminal emulator, the
/// graphics framer and the reply formatters over whatever the program prints,
/// and a panic there used to end this task with nothing else told: the session
/// stayed registered with nobody draining its PTY, so the pane froze without a
/// word until the user closed it or the program died.
async fn pty_reader_task(mut state: PtyReaderState) {
    use futures_util::FutureExt as _;

    // Unwind safety: after a panic the state is only handed to the finalizer,
    // which reads the session's ids and its shared exit handles. Those are
    // behind locks that are released by the unwind and do not poison (or are
    // recovered where they do), and nothing the loop was mutating is read.
    let running = std::panic::AssertUnwindSafe(run_pty_reader(&mut state)).catch_unwind();
    let stop = match running.await {
        Ok(stop) => stop,
        Err(panic) => {
            error!(
                session_id = %state.session_id,
                panic = panic_text(panic.as_ref()),
                "PTY reader task panicked; ending its session"
            );
            ReaderStop::Panicked
        }
    };

    finalize_pty_reader(state, stop).await;
}

/// The reader's loop: read, process, repeat, until something ends it.
async fn run_pty_reader(state: &mut PtyReaderState) -> ReaderStop {
    let mut buf = vec![0u8; PTY_READ_BUF_SIZE];
    loop {
        match next_pty_read_action(state, &mut buf).await {
            PtyReadAction::Continue => {}
            PtyReadAction::End(stop) => return stop,
            PtyReadAction::Data(bytes_read) => {
                let Some(bytes) = buf.get(..bytes_read) else { return ReaderStop::ReadError };
                process_pty_chunk(state, bytes).await;
            }
        }
    }
}

/// The message a panic carried, when it carried text.
fn panic_text(panic: &(dyn std::any::Any + Send)) -> &str {
    panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("panic with a non-text payload")
}

/// Why the reader loop stopped. Decides which exit path the reader takes into
/// the session exit funnel (spec 017 US1-3).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReaderStop {
    /// The PTY master reported EOF — every slave fd is closed.
    Eof,
    /// The master fd errored, so no further output can arrive.
    ReadError,
    /// Teardown cancelled this reader; the canceller drives the funnel.
    Cancelled,
    /// The loop panicked. The PTY is intact and the child may be alive, but
    /// nothing reads the session any more.
    Panicked,
}

impl ReaderStop {
    /// Whether the master stream itself ended, rather than the reader being
    /// told to stop.
    ///
    /// Both variants mean the same thing here: Linux answers a read on a
    /// master whose last slave closed with `EIO`, not a zero-length read, so
    /// the common "the shell exited" case arrives as `ReadError`. Neither
    /// proves the child is dead, which is why an armed child-exit watcher
    /// owns the exit status for both.
    const fn ends_master_stream(self) -> bool {
        matches!(self, Self::Eof | Self::ReadError)
    }
}

enum PtyReadAction {
    Continue,
    Data(usize),
    End(ReaderStop),
}

async fn next_pty_read_action(state: &mut PtyReaderState, buf: &mut [u8]) -> PtyReadAction {
    // Ahead of the select, so a requested pause wins over every arm that
    // would read the PTY or mutate the Term and image seam, the sync-timeout
    // arm included. The arm inside the select only wakes a reader that is
    // already waiting; this check is what takes the reader out of it.
    if state.pause.is_requested() {
        return settle_then_park(state, buf).await;
    }
    // The one place the settle is re-armed: the reader has seen for itself
    // that no pause is in force.
    state.pause_settle = PauseSettle::Idle;

    let Some(read_result) = select_pty_read_or_clipboard(state, buf).await else {
        return PtyReadAction::Continue;
    };
    read_action(state, read_result)
}

/// What the reader loop does with one finished read.
fn read_action(state: &PtyReaderState, read_result: ReadResult) -> PtyReadAction {
    match read_result {
        ReadResult::Data(n) => PtyReadAction::Data(n),
        ReadResult::Eof => PtyReadAction::End(ReaderStop::Eof),
        ReadResult::Cancelled => PtyReadAction::End(ReaderStop::Cancelled),
        ReadResult::Err(e) => {
            warn!(session_id = %state.session_id, "PTY read error: {e}");
            PtyReadAction::End(ReaderStop::ReadError)
        }
    }
}

/// How long a reader asked to pause waits for output that is already on its
/// way before it decides the stream has gone quiet.
const PAUSE_SETTLE_QUIET_GAP: std::time::Duration = std::time::Duration::from_millis(5);

/// The most time a reader spends settling before it parks regardless. Well
/// inside [`READER_PAUSE_TIMEOUT`], so settling never looks like a wedge.
const PAUSE_SETTLE_MAX: std::time::Duration = std::time::Duration::from_millis(100);

/// Where a reader is in the settle that precedes a park.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PauseSettle {
    /// The reader last saw no pause in force.
    Idle,
    /// Settling: output still arriving may be read until this instant.
    Until(tokio::time::Instant),
    /// The reader has parked, and so acknowledged, since it last saw no pause
    /// in force. It may not read again until it has.
    ///
    /// A handoff accepts an acknowledgement left over from an earlier attempt
    /// (see `SessionExitGate::reader_quiesced`): the next attempt can raise
    /// its pause after this reader saw the resume but before it took its
    /// acknowledgement down, find the stale one, and snapshot. That is only
    /// sound if the reader then parks again without reading, so having parked
    /// spends the settle, and leaving the park does not give it back.
    Spent,
    /// The settle is over and the reader is finishing what it ended inside,
    /// one sequence at a time. This is what is left of the bounds on that:
    /// when to stop waiting, and how many more bytes may be taken.
    Aligning { until: tokio::time::Instant, bytes_left: usize },
    /// The settle is over and so is the attempt to finish what it ended
    /// inside. Nothing more is read.
    Aligned,
}

impl PauseSettle {
    /// How long the reader may still take arriving output before it parks,
    /// starting the settle if this is its first step.
    fn remaining(&mut self, now: tokio::time::Instant) -> std::time::Duration {
        match *self {
            Self::Idle => {
                *self = Self::Until(now + PAUSE_SETTLE_MAX);
                PAUSE_SETTLE_MAX
            }
            Self::Until(end) => end.saturating_duration_since(now),
            Self::Spent | Self::Aligning { .. } | Self::Aligned => std::time::Duration::ZERO,
        }
    }

    /// The bounds left for finishing what the settle ended inside: when to
    /// stop waiting and how many bytes may still be taken. `None` unless the
    /// reader is at the end of a settle it actually ran; a reader that
    /// skipped the settle skips this as well.
    fn align_bounds(self, now: tokio::time::Instant) -> Option<(tokio::time::Instant, usize)> {
        match self {
            Self::Until(_) => Some((now + PAUSE_ALIGN_MAX, PAUSE_ALIGN_MAX_BYTES)),
            Self::Aligning { until, bytes_left } => Some((until, bytes_left)),
            Self::Idle | Self::Spent | Self::Aligned => None,
        }
    }
}

/// The most a reader takes off the PTY, past its settle, to finish a sequence
/// the settle ended inside.
const PAUSE_ALIGN_MAX_BYTES: usize = 4096;

/// The longest a reader waits for those bytes. With [`PAUSE_SETTLE_MAX`] this
/// stays far inside [`READER_PAUSE_TIMEOUT`].
const PAUSE_ALIGN_MAX: std::time::Duration = std::time::Duration::from_millis(50);

/// Bring this reader to rest for a handoff pause: take the output that is
/// already arriving, apply what a synchronized update is holding back, then
/// park without issuing another read until the pause lifts or the session is
/// cancelled.
///
/// # Why the reader does not park the instant it is asked
///
/// Everything this process has read must be in the Term the handoff
/// snapshots, because the successor only ever sees what is still in the
/// kernel. Three places can hold consumed bytes back from the Term:
///
/// * **A read boundary inside a sequence.** The kernel hands output over in
///   pieces, so a chunk can end inside a UTF-8 character or an escape
///   sequence. The first part then sits in the text parser, or in a PTY
///   filter's partial match (`Ed3Filter`, `ClaudePickerTruncationFilter`),
///   and none of that state crosses a handoff. The reader therefore keeps
///   reading while output is still arriving and stops at the first gap of
///   [`PAUSE_SETTLE_QUIET_GAP`]: a program writes a sequence whole, so a gap
///   between its writes is nearly always a boundary between sequences. When
///   output never pauses the settle runs out of time instead, wherever the
///   last read happened to end; see "Ending between sequences" below.
/// * **A synchronized update (DEC 2026).** The ANSI processor buffers a whole
///   frame, up to megabytes, until its end marker or a 150 ms timeout. A
///   parked reader never reaches that timeout, so the buffer is flushed here
///   exactly as the timeout would have flushed it. The successor then draws
///   the rest of the frame as it arrives instead of losing its beginning.
/// * **A filter's held prefix that never completed.** Deliberately left held.
///   Flushing it would feed the Term and every client the first half of an
///   escape sequence, and on a failed handoff it would let through the very
///   sequence the filter exists to drop once the rest arrived. The reader
///   reads on until the filter has let go instead (below). A prefix only
///   remains when the rest did not arrive within the bounds on that, and is
///   then in neither the snapshot nor the kernel: a handoff that commits
///   loses it.
///
/// Settling runs one read at a time through the ordinary loop: a chunk goes
/// back to `pty_reader_task` to be processed like any other and the reader
/// returns here, so the acknowledgement always follows the last byte applied.
///
/// # Ending between sequences
///
/// The parser's partial state does not cross a handoff, so a reader that
/// parks inside a sequence hands its successor the tail of that sequence,
/// which a fresh parser draws as text: the last bytes of an `ESC[?2026l`
/// appearing in a pane as `026l`. The reader follows what it reads with a
/// [`SequenceBoundary`](scribe_pty::sequence_boundary::SequenceBoundary),
/// and when the settle ends with a sequence or a multi-byte character open
/// it reads on to the end of it and no further
/// ([`finish_what_the_settle_left_open`]).
///
/// Between sequences is not yet enough. A filter can be withholding bytes it
/// has matched so far, and the picker filter's signature is five whole
/// sequences long: after its `❯`, after either of its control sequences and
/// after its `…`, the stream is between sequences while the filter holds
/// three to fifteen bytes that are in neither the `Term` nor the kernel. So
/// the reader also asks the filter ([`stopped_mid_stream`]) and reads one
/// more sequence at a time until it has either dropped the signature or let
/// the bytes through. The ED 3 filter withholds only the start of a single
/// control sequence and the LF filter withholds nothing, so they need no
/// question of their own.
///
/// All of this happens once per pause, within one small budget of bytes and
/// time, and only at the end of a settle the reader ran: a reader that
/// already acknowledged, or that the handoff stopped waiting for, reads
/// nothing.
///
/// Being between sequences is about the byte stream, not about what the
/// program is drawing. A reader between sequences but inside an open
/// synchronized update is where it should be: the update's buffered bytes
/// are flushed below, and its end marker reaches the successor whole.
///
/// # Parked
///
/// Nothing is consumed while parked: output the child writes waits in the
/// kernel's PTY buffer, and queued clipboard commands wait in their channel,
/// for whichever server reads next. A successful handoff never resumes, so
/// this task simply ends with the process. Cancellation still wins, so a
/// close or shutdown that lands during a pause stops the reader through the
/// ordinary exit funnel instead of waiting on a resume that may never come.
///
/// # Answers owed to the program
///
/// The acknowledgement also means this reader writes nothing to the PTY until
/// it is resumed. Once the successor acknowledges, the session is its to
/// type into, and an answer arriving late from this process would land in
/// the middle of that input. So the answers still queued in [`PtyReplies`]
/// get the settle to go out, and no longer: after the stream has gone quiet
/// they have what is left of [`PAUSE_SETTLE_MAX`], with nothing more read. A
/// program that is not reading its input therefore cannot hold the park up.
/// What has not gone out by then stays in the queue, untouched while parked:
/// a failed handoff resumes the reader and they are written, and a committed
/// one loses them with this process, which is what became of an answer still
/// in flight at a handoff before there was a queue. A reader that skips the
/// settle, because it already acknowledged or the handoff stopped waiting
/// for it, writes nothing on its way to the park either. A reader the
/// handoff stops waiting for while it is inside the settle is woken by that
/// and goes to the park at once, ahead of any read or write that became
/// possible at the same moment.
///
/// [`PtyReplies::hold`] runs before the acknowledgement so that a parked
/// reader does not sit on the PTY writer: keystrokes still reach the program
/// during the pause. The one exception is an answer the PTY took only part
/// of, which keeps the writer until a resume so that nothing can land inside
/// it.
async fn settle_then_park(state: &mut PtyReaderState, buf: &mut [u8]) -> PtyReadAction {
    // A reader the handoff has stopped waiting for was snapshotted without
    // its acknowledgement. Whatever it reads now is lost to the successor,
    // and after the ACK it would be reading the successor's PTY, so it skips
    // the settle and goes to rest at once.
    let now = tokio::time::Instant::now();
    let abandoned = state.handles.exit_gate.is_pause_wait_abandoned();
    let settle_left =
        if abandoned { std::time::Duration::ZERO } else { state.pause_settle.remaining(now) };
    if !settle_left.is_zero() {
        let quiet_gap = settle_left.min(PAUSE_SETTLE_QUIET_GAP);
        let read = tokio::select! {
            biased;
            () = state.cancel.cancelled() => return PtyReadAction::End(ReaderStop::Cancelled),
            () = state.pause.resumed() => return PtyReadAction::Continue,
            // Given up on mid-settle: back through the check above, which
            // now skips the settle. Ahead of the arms that read and write.
            () = state.handles.exit_gate.pause_wait_abandoned() => return PtyReadAction::Continue,
            () = state.replies.written() => return PtyReadAction::Continue,
            read = tokio::time::timeout(quiet_gap, read_pty_bytes(&mut state.pty_read, buf)) => read,
        };
        if let Ok(read_result) = read {
            return read_action(state, read_result);
        }
        if let Some(interrupted) = write_replies_until(state, now + settle_left).await {
            return interrupted;
        }
    }

    // The settle is over: the stream went quiet or the settle ran out of
    // time. Either can leave a sequence open, and the second usually does.
    if !abandoned && let Some(action) = finish_what_the_settle_left_open(state, buf).await {
        return action;
    }

    if state.ansi_processor.sync_timeout().sync_timeout().is_some() {
        flush_pending_sync_update(state).await;
    }

    // Spent before the acknowledgement goes up and not restored on the way
    // out: see `PauseSettle::Spent`.
    state.pause_settle = PauseSettle::Spent;
    state.replies.hold();
    state.handles.exit_gate.set_reader_parked(true);
    // No arm here writes: see "Answers owed to the program" above.
    let action = tokio::select! {
        () = state.cancel.cancelled() => PtyReadAction::End(ReaderStop::Cancelled),
        () = state.pause.resumed() => PtyReadAction::Continue,
    };
    state.handles.exit_gate.set_reader_parked(false);
    action
}

/// Whether this reader has read part of something that only it holds the
/// start of: a sequence or a character its parsers are in the middle of, or
/// bytes a filter is withholding.
///
/// The second is not implied by the first. The picker filter's signature is
/// five whole sequences, and it withholds what it has matched at four points
/// where the stream is between sequences. Those bytes are in neither the
/// `Term` nor the kernel. The ED 3 filter withholds only the start of one
/// control sequence and the LF filter withholds nothing, so being between
/// sequences covers both.
fn stopped_mid_stream(state: &PtyReaderState) -> bool {
    !state.boundary.at_boundary()
        || (ai_provider_uses_claude_picker_filter(state.ai_provider)
            && state.claude_picker_filter.is_holding())
}

/// Take one step towards ending the settle between sequences with nothing
/// withheld, within the bounds on doing so. Returns the action to take, or
/// `None` to go on and park.
///
/// A step reads to the end of one sequence ([`read_to_sequence_boundary`])
/// and hands it to the ordinary loop, which brings the reader back here. One
/// step finishes an open sequence. A filter that is withholding bytes takes
/// a step for each further sequence it wants to see, since only the filter
/// itself, given the bytes, says whether it is done. All the steps of one
/// pause share [`PAUSE_ALIGN_MAX_BYTES`] and [`PAUSE_ALIGN_MAX`].
///
/// When the bounds run out the reader parks where it is, which is what every
/// such park did before: inside a large image payload or a string never
/// terminated, the rest is drawn as text by whoever reads next, and bytes a
/// filter was still withholding are lost if the handoff commits.
async fn finish_what_the_settle_left_open(
    state: &mut PtyReaderState,
    buf: &mut [u8],
) -> Option<PtyReadAction> {
    let (until, bytes_left) = state.pause_settle.align_bounds(tokio::time::Instant::now())?;
    if !stopped_mid_stream(state) {
        return None;
    }
    let (taken, ended) = read_to_sequence_boundary(state, buf, until, bytes_left).await;
    if taken > 0 {
        let bytes_left = bytes_left.saturating_sub(taken);
        state.pause_settle = PauseSettle::Aligning { until, bytes_left };
        return Some(PtyReadAction::Data(taken));
    }
    state.pause_settle = PauseSettle::Aligned;
    if let Some(ended) = ended {
        return Some(read_action(state, ended));
    }
    debug!(
        session_id = %state.session_id,
        open = ?state.boundary.open(),
        filter_holding = state.claude_picker_filter.is_holding(),
        bytes_left,
        "stopped reading for a pause with a sequence open or bytes withheld"
    );
    state.handles.exit_gate.is_cancelled().then_some(PtyReadAction::End(ReaderStop::Cancelled))
}

/// Read up to the end of the next sequence and not one byte further, taking
/// at most `budget` bytes and waiting no later than `until`.
///
/// The bytes are taken one at a time, because a read cannot be taken back and
/// everything after the sequence belongs to whoever reads next. A copy of the
/// boundary tracker follows them as they are taken. They are left at the
/// start of `buf` for the ordinary loop to process as one chunk, exactly as
/// if a single read had happened to end there.
///
/// A program in the middle of a write has the rest of its sequence in the
/// kernel already, so this normally costs a few bytes and no waiting. The
/// answers owed to the program are stood down first, so nothing of this
/// reader's holds the PTY writer meanwhile.
///
/// Returns how many bytes were taken, and how the stream ended if it ended
/// before any was.
async fn read_to_sequence_boundary(
    state: &mut PtyReaderState,
    buf: &mut [u8],
    until: tokio::time::Instant,
    budget: usize,
) -> (usize, Option<ReadResult>) {
    state.replies.hold();
    let mut ahead = state.boundary;
    let budget = budget.min(buf.len());
    let out_of_time = tokio::time::sleep_until(until);
    tokio::pin!(out_of_time);
    let mut taken = 0usize;
    while taken < budget && (taken == 0 || !ahead.at_boundary()) {
        let Some(byte) = buf.get_mut(taken..=taken) else { break };
        let read = tokio::select! {
            biased;
            () = state.cancel.cancelled() => break,
            () = state.pause.resumed() => break,
            () = state.handles.exit_gate.pause_wait_abandoned() => break,
            () = &mut out_of_time => break,
            read = read_pty_bytes(&mut state.pty_read, byte) => read,
        };
        match read {
            ReadResult::Data(_) => {
                ahead.advance(byte);
                taken += 1;
            }
            // The stream ended. What was taken is processed first; with
            // nothing taken the end is reported as any other read reports it.
            ended if taken == 0 => return (0, Some(ended)),
            _ended => break,
        }
    }
    (taken, None)
}

/// Give the answers still owed to the program until `settle_end` to reach the
/// PTY, reading nothing. Returns the action to take when the session was
/// cancelled or the pause lifted first, and `None` when the reader should go
/// on to park, with whatever was not written still queued.
async fn write_replies_until(
    state: &mut PtyReaderState,
    settle_end: tokio::time::Instant,
) -> Option<PtyReadAction> {
    let out_of_time = tokio::time::sleep_until(settle_end);
    tokio::pin!(out_of_time);
    while !state.replies.is_idle() {
        tokio::select! {
            biased;
            () = state.cancel.cancelled() => return Some(PtyReadAction::End(ReaderStop::Cancelled)),
            () = state.pause.resumed() => return Some(PtyReadAction::Continue),
            // The handoff has stopped waiting and may be acknowledged at any
            // moment. Ahead of the write, so that an answer the PTY takes at
            // the same instant is not sent after it.
            () = state.handles.exit_gate.pause_wait_abandoned() => break,
            () = &mut out_of_time => break,
            () = state.replies.written() => {}
        }
    }
    None
}

/// Apply the bytes a synchronized update is still buffering and leave sync
/// mode, as the update's own timeout does.
///
/// Shared by the sync-timeout arm of the read select and by
/// [`settle_then_park`], which must not park with consumed bytes still
/// outside the Term.
async fn flush_pending_sync_update(state: &mut PtyReaderState) {
    let images_handle = Arc::clone(&state.handles.terminal_images);
    let mut images = images_handle.lock().await;
    let span =
        stop_term_sync(&state.handles.term, &images.grid_observer(), &mut state.ansi_processor)
            .await;
    state.handles.search_cache.invalidate();
    state.handles.term_commit.advance(1);
    crate::state_dump::mark_dirty();
    publish_grid_span(
        state.session_id,
        &mut images,
        &span,
        &state.handles.client_writer,
        &state.handles.image_sharing,
    );
    images.set_presentation_pending(false);
    drop(images);
    maybe_capture_preserved_ai_scrollback_baseline(state).await;
}

/// Race a PTY read against the reader's cancellation signal, the handoff pause
/// request, the optional ANSI sync-timeout sleep, the OSC 52
/// [`ClipboardCommand`] channel, and the answers still owed to the program
/// ([`PtyReplies`]). Returns `Some(read_result)` when the PTY produced bytes
/// (or an error/EOF) or the reader was cancelled, and `None` when a pause was
/// requested, the sync timeout fired, a clipboard command was consumed, or an
/// owed answer was written — all "continue the outer loop" signals for
/// [`next_pty_read_action`], which settles and parks on a requested pause
/// before it comes back here.
///
/// Every branch is cancel-safe (`AsyncReadExt::read`,
/// [`next_clipboard_command`], `sleep_until`, [`PtyReplies::written`], and the
/// gate's `watch`-backed waiters), so losing a race never drops a wakeup or a
/// byte.
async fn select_pty_read_or_clipboard(
    state: &mut PtyReaderState,
    buf: &mut [u8],
) -> Option<ReadResult> {
    if let Some(deadline) = state.ansi_processor.sync_timeout().sync_timeout() {
        let sleep = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline));
        tokio::pin!(sleep);
        tokio::select! {
            () = &mut sleep => {
                flush_pending_sync_update(state).await;
                None
            }
            () = state.cancel.cancelled() => Some(ReadResult::Cancelled),
            () = state.pause.requested() => None,
            () = state.replies.written() => None,
            result = read_pty_bytes(&mut state.pty_read, buf) => Some(result),
            cmd = next_clipboard_command(&mut state.clipboard_command_rx) => {
                handle_clipboard_command(state, cmd).await;
                None
            }
        }
    } else {
        tokio::select! {
            () = state.cancel.cancelled() => Some(ReadResult::Cancelled),
            () = state.pause.requested() => None,
            () = state.replies.written() => None,
            result = read_pty_bytes(&mut state.pty_read, buf) => Some(result),
            cmd = next_clipboard_command(&mut state.clipboard_command_rx) => {
                handle_clipboard_command(state, cmd).await;
                None
            }
        }
    }
}

/// Yield the next OSC 52 [`ClipboardCommand`], parking forever once the
/// channel closes (spec 017 US1-3).
///
/// The only sender is [`LiveSession::clipboard_command_tx`], so the channel
/// closes the moment the registry entry is dropped — which happens while the
/// reader is still running on every path that ends a session from outside it:
/// a `CloseWindow`, whose cancel lands only after the reply, and the
/// child-exit watcher, whose reader may hold a master that never ends because
/// a descendant still owns the slave. `recv` on a closed receiver completes
/// instantly and forever, which turned that arm into a hot loop burning a core
/// per orphaned reader. Parking makes it go quiet and leaves stopping the
/// reader to cancellation. Cancel-safe, like the `recv` it wraps: buffered
/// commands are still drained before the close is observed.
async fn next_clipboard_command(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<ClipboardCommand>,
) -> ClipboardCommand {
    match rx.recv().await {
        Some(cmd) => cmd,
        None => std::future::pending().await,
    }
}

/// Apply one `ClipboardCommand`. Shared by the reader's `select!` arm and the
/// between-chunks drain in [`process_metadata_events`].
async fn handle_clipboard_command(state: &mut PtyReaderState, cmd: ClipboardCommand) {
    match cmd {
        ClipboardCommand::PromptResponse { request_id, decision, from } => {
            handle_clipboard_prompt_response(state, request_id, decision, &from).await;
        }
        ClipboardCommand::BridgeReadReply { request_id, payload, from } => {
            handle_clipboard_bridge_read_reply(state, request_id, payload, &from).await;
        }
        ClipboardCommand::RefreshPolicy { policy } => {
            handle_clipboard_policy_refresh(state, policy);
            // Spec 020: the `ConfigReloaded` that broadcast this refresh is
            // also where the image master switch can flip, and it reaches
            // every live session. The PTY reader owns the image seam
            // exclusively, so the release has to happen on this task — which
            // this arm already woke.
            release_images_if_disabled(state).await;
        }
    }
}

/// Drop every image resource this session still holds once the master switch
/// is off.
///
/// Cancels outstanding decode admissions, discards partial framing, releases
/// retained buffers, and clears committed definitions and placements, so a
/// disabled Scribe cannot replay a scene to a later viewer or keep pixels
/// resident. The seam itself skips a session that holds nothing, so a config
/// reload across many text-only sessions costs one predicate each.
///
/// Nothing is published and no PTY reply is written — a disabled session has
/// no capable sinks and owes no discovery answer. The terminal's text is
/// untouched, so the application's own textual fallback keeps rendering.
// @lat: [[terminal-images#Terminal Images#Image Master Switch]]
async fn release_images_if_disabled(state: &mut PtyReaderState) {
    if images_master_enabled() {
        return;
    }
    let mut images = state.handles.terminal_images.lock().await;
    let held = images.state();
    match images.release_for_policy_disable() {
        Ok(None) => {}
        Ok(Some(_)) => info!(
            session_id = %state.session_id,
            definitions = held.definition_count,
            placements = held.placement_count,
            "released terminal image state after the master switch went off"
        ),
        Err(error) => warn!(
            session_id = %state.session_id,
            %error,
            "terminal image release after disable failed"
        ),
    }
}

/// Spec 010 T036: replace the per-session policy snapshot in place when
/// `ConfigReloaded` broadcasts a fresh `terminal.clipboard.*` set. Leaves
/// `outstanding_prompt` untouched so an in-flight prompt still resolves
/// against the operation it was opened for; subsequent OSC 52 ops use the
/// new policy.
fn handle_clipboard_policy_refresh(
    state: &mut PtyReaderState,
    policy: scribe_common::config::ClipboardPolicyConfig,
) {
    debug!(
        session_id = %state.session_id,
        read_mode = ?policy.read_mode,
        write_mode = ?policy.write_mode,
        max_write_bytes = policy.max_write_bytes,
        "applying OSC 52 policy refresh to live session"
    );
    state.clipboard_burst.policy = policy;
}

async fn process_pty_chunk(state: &mut PtyReaderState, bytes: &[u8]) {
    // The raw bytes, ahead of the filters, so that the start of a sequence a
    // filter is withholding counts as open. A filter withholding whole
    // sequences is asked separately: see `stopped_mid_stream`.
    state.boundary.advance(bytes);
    capture_osc_metadata_events(state, bytes);
    prepare_preserved_ai_scrollback_epoch(state);
    let effective = apply_pty_filters(state, bytes);
    let suppressed_ed3 = state.ed3_filter.take_suppressed();
    let capture_baseline_after_feed =
        suppressed_ed3 && state.preserved_ai_scrollback.needs_baseline();
    // The trim already ran against the Term and advanced the commit cursor past
    // itself, so `trimmed_commit` is the cursor value an attach snapshot must be
    // at or beyond for the trim to be redundant.
    let trimmed = if suppressed_ed3 { handle_suppressed_ai_ed3(state).await } else { None };

    if let Some((rows, trimmed_commit)) = trimmed {
        send_trim_scrollback(&state.handles.client_writer, state.session_id, rows, trimmed_commit);
    }

    // The chunk's own cursor value: what the counter reaches once step 2 feeds it
    // into the Term. Stamping the client-bound frames with it BEFORE the feed is
    // safe because the reader task is the only writer of this session's cursor.
    let chunk_commit =
        state.handles.term_commit.get().saturating_add(chunk_len(effective.as_ref()));

    if capture_baseline_after_feed {
        state.pending_ai_scrollback_baseline = true;
    }

    // Advance the reader-owned image seam before ordinary delivery, then feed
    // every effective byte exactly once through the same real Alacritty Term.
    // The observer splits processor calls only at completed image boundaries;
    // client delivery remains one unchanged read.
    let session_id = state.session_id;
    let images_handle = Arc::clone(&state.handles.terminal_images);
    let mut images = images_handle.lock().await;
    let client_writer = &state.handles.client_writer;
    let term = &state.handles.term;
    let term_commit = &state.handles.term_commit;
    let search_cache = &state.handles.search_cache;
    let ansi_processor = &mut state.ansi_processor;
    // One capability snapshot covers the whole read: what decides whether its
    // images are decoded also decides whether they are published and answered.
    let capability = *lock_image_sharing(&state.handles.image_sharing);
    let image_result = process_pty_reader_ingress(
        PtyReaderIngress {
            terminal_images: &mut images,
            images_enabled: capability.images_enabled(),
        },
        effective.as_ref(),
        |delivered_bytes| {
            // Step 1: Fast path — forward filtered bytes to the UI client.
            send_pty_output(client_writer, session_id, delivered_bytes, chunk_commit);
        },
        |observer, delivered_bytes, image_result| {
            feed_term_image_result_observed(
                term,
                term_commit,
                search_cache,
                ansi_processor,
                ObservedImageResultFeed { observer, bytes: delivered_bytes, image_result },
            )
        },
        |rejection| {
            warn!(
                session_id = %session_id,
                error = %rejection.error,
                image_sequence = rejection.image_sequence.0,
                "terminal image state rejected PTY chunk"
            );
        },
    )
    .await;
    // Publish canonical mutations before releasing the same lock used by
    // viewport capture. No reader can pair this text with the previous scene.
    let replies = image_result.as_ref().map_or_else(
        |_| Vec::new(),
        |commit| publish_image_commit(state, &mut images, commit, capability),
    );
    images.set_presentation_pending(state.ansi_processor.sync_timeout().sync_timeout().is_some());
    drop(images);

    // Reply I/O cannot hold up coherent view capture. Image replies still
    // precede the Term's metadata replies, including a following DA1 query.
    for reply in replies {
        debug!(session_id = %state.session_id, sequence = reply.sequence.0,
            bytes = reply.bytes.len(), "writing terminal image reply to PTY");
        send_pty_reply(state, PtyReply::Bytes(reply.bytes)).await;
    }

    maybe_capture_preserved_ai_scrollback_baseline(state).await;

    // Step 2b: a prompt returning while mouse-reporting modes are still
    // active means the foreground program died without cleanup (e.g. a
    // force-closed SSH session whose remote TUI never sent DECRST) —
    // inject the reset so client Terms, this Term, and future replay
    // snapshots all clear together.
    clear_stale_mouse_modes_at_prompt(state).await;

    // Step 2c: runs after the stale-mode reset so a 1004 the reset just
    // cleared is not treated as newly enabled.
    deliver_focus_state_when_reporting_enables(state).await;

    // Steps 3–5: Metadata uses original bytes (OSC parser doesn't care about CSI ED 3).
    process_metadata_events(state).await;
}

/// Commit and publish while ingress still holds the image lock, then return
/// ordered PTY replies for delivery after releasing that lock. An unlatched or
/// disabled session neither publishes records nor answers discovery probes.
///
/// `capability` is the snapshot the read was framed under, so a latch or a
/// master-switch write landing mid-read cannot publish images the read
/// refused to decode, or withhold ones it decoded.
fn publish_image_commit(
    state: &mut PtyReaderState,
    images: &mut PtyTerminalImageState,
    commit: &SessionTerminalCommit,
    capability: SessionImageSharing,
) -> Vec<PtyImageReply> {
    let (enabled, required) = (capability.images_enabled(), capability.effective());
    if !enabled {
        return Vec::new();
    }
    // The seam backs each definition with the canonical RGBA it retained while
    // committing this read, so the provider adds nothing here. A definition the
    // session could not pay to retain is withdrawn together with every
    // placement naming it, and the viewer converges on a scene holding exactly
    // what the server can prove.
    let CommittedImageRead { messages, rejected } = match images.commit_read(commit, &mut |_| None)
    {
        Ok(read) => read,
        Err(error) => {
            warn!(
                session_id = %state.session_id,
                error = %error,
                "terminal image publication rejected a committed read"
            );
            // Nothing in this read took effect, so nothing in it may be told
            // it succeeded.
            return plan_pty_replies(commit, enabled, ImageCommitVerdict::Failed);
        }
    };
    // Planned only now: whether a command succeeded is what the commit above
    // just decided.
    let replies = plan_pty_replies(commit, enabled, ImageCommitVerdict::Committed(&rejected));
    record_image_application_evidence(
        state,
        images,
        commit,
        u64::try_from(replies.len()).unwrap_or(u64::MAX),
    );
    let session_id = state.session_id;
    if !messages.is_empty() {
        let frames: Vec<ServerMessage> = messages
            .into_iter()
            .map(|message| ServerMessage::TerminalImageLive { session_id, message })
            .collect();
        let viewers =
            send_image_records(&state.handles.client_writer, session_id, required, &frames);
        debug!(
            %session_id,
            records = frames.len(),
            viewers,
            "fanned terminal image records to capable viewers"
        );
    }
    deliver_image_replay(&state.handles.client_writer, state.session_id, images, required);
    replies
}

/// Commit an out-of-band grid effect while its image lock still excludes capture.
fn publish_grid_span(
    session_id: SessionId,
    images: &mut PtyTerminalImageState,
    span: &ObservedTerminalGridSpan,
    client_writer: &ClientWriter,
    sharing: &SharedImageSharing,
) {
    images.record_grid_observation(&span.observation);
    let capability = *lock_image_sharing(sharing);
    if !capability.images_enabled() {
        return;
    }
    let messages = match images.commit_span_and_publish(span, &mut |_| None) {
        Ok(messages) => messages,
        Err(error) => {
            warn!(%session_id, %error, "terminal image grid publication failed");
            return;
        }
    };
    let frames: Vec<_> = messages
        .into_iter()
        .map(|message| ServerMessage::TerminalImageLive { session_id, message })
        .collect();
    if !frames.is_empty() {
        send_image_records(client_writer, session_id, capability.effective(), &frames);
    }
    deliver_image_replay(client_writer, session_id, images, capability.effective());
}

/// Pay a just-attached sink's replay debt without waiting for a PTY read.
///
/// The commit path drains debt on the session's next committed read, which on a
/// quiet pane never comes: a viewer attaching to an idle image session would
/// paint text with no images until the application happened to write a byte.
/// The attach path calls this once its sink is live, so the two ways a sink
/// accrues debt each have a drain that fires when they happen.
// @lat: [[terminal-images#Terminal Images#Combined Image Replay#Replay debt]]
pub async fn drain_image_replay_debt(
    client_writer: &ClientWriter,
    session_id: SessionId,
    images: &SessionImageState,
    sharing: &SharedImageSharing,
) {
    let (enabled, required) = {
        let sharing = lock_image_sharing(sharing);
        (sharing.images_enabled(), sharing.effective())
    };
    // An unlatched or disabled session has no scene to owe, so the common
    // image-free attach never touches the image lock at all.
    if !enabled {
        return;
    }
    let images = images.lock().await;
    deliver_image_replay(client_writer, session_id, &images, required);
}

/// Give every capable sink that owes one the session's whole canonical scene.
///
/// A sink owes a replay when it just attached or when its queued output was
/// shed — the two ways a viewer's scene stops being knowable. One burst is
/// planned from canonical state and fanned to all of them, so the recovery cost
/// is independent of viewer count and the server never keeps a per-sink copy.
// @lat: [[terminal-images#Terminal Images#Combined Image Replay]]
fn deliver_image_replay(
    client_writer: &ClientWriter,
    session_id: SessionId,
    images: &PtyTerminalImageState,
    required: TerminalImageCapabilities,
) {
    let debt = image_replay_debt(client_writer, required);
    if debt == 0 {
        return;
    }
    let snapshot = images.state();
    let definitions = images.canonical_definitions();
    let placements = images.canonical_placements();
    let plan = terminal_image_replay::plan_replay(
        &terminal_image_replay::ReplayInputs {
            generation: snapshot.generation,
            through_sequence: snapshot.sequence,
            active_screen: snapshot.active_screen,
            definitions: &definitions,
            placements: &placements,
        },
        &mut |definition| images.canonical_rgba(definition),
    );
    let records: Vec<ServerMessage> = plan
        .records
        .into_iter()
        .map(|message| ServerMessage::TerminalImageReplay { session_id, message })
        .collect();
    let viewers = send_image_replay(client_writer, required, &records);
    debug!(
        %session_id,
        generation = snapshot.generation.0,
        through_sequence = snapshot.sequence.0,
        records = records.len(),
        chunks = plan.counters.chunks,
        rgba_bytes = plan.counters.total_rgba_bytes,
        withdrawn_definitions = plan.counters.withdrawn_definitions,
        debt,
        viewers,
        "replayed the canonical terminal image scene to capable viewers"
    );
}

/// Write one line naming what a real application's graphics did, when it
/// changes.
///
/// This summary records protocol choices, planned PTY replies, and placement
/// kinds in the committed scene without retaining any terminal payload.
// @lat: [[terminal-images#Terminal Images#Pinned Application Corpus]]
fn record_image_application_evidence(
    state: &mut PtyReaderState,
    images: &PtyTerminalImageState,
    commit: &SessionTerminalCommit,
    replies: u64,
) {
    let mut evidence = state.image_evidence;
    evidence.replies += replies;
    for output in commit.outputs.as_slice() {
        let SessionTerminalOutput::Image { boundary, .. } = output else { continue };
        match boundary {
            TerminalImageBoundary::Kitty { decoded, .. } => {
                evidence.kitty_commands += 1;
                evidence.kitty_transfers += u64::from(decoded.is_some());
            }
            TerminalImageBoundary::Sixel { .. } => evidence.sixel_images += 1,
            TerminalImageBoundary::Failure { framing, reason } => {
                evidence.failures += 1;
                debug!(
                    session_id = %state.session_id,
                    protocol = ?framing.protocol,
                    category = ?framing.category,
                    reason = ?reason,
                    limit = ?framing.limit,
                    "terminal image application output failed"
                );
            }
            TerminalImageBoundary::SixelMode { .. } => {}
        }
    }
    evidence.classic_placements = 0;
    evidence.placeholder_placements = 0;
    evidence.sixel_placements = 0;
    for (_, placement) in images.canonical_placements() {
        match placement.kind {
            TerminalImagePlacementKind::KittyClassic => evidence.classic_placements += 1,
            TerminalImagePlacementKind::KittyUnicodePlaceholder => {
                evidence.placeholder_placements += 1;
            }
            TerminalImagePlacementKind::Sixel => evidence.sixel_placements += 1,
        }
    }
    if evidence == state.image_evidence {
        return;
    }
    state.image_evidence = evidence;
    debug!(
        session_id = %state.session_id,
        replies = evidence.replies,
        kitty_commands = evidence.kitty_commands,
        kitty_transfers = evidence.kitty_transfers,
        sixel_images = evidence.sixel_images,
        failures = evidence.failures,
        classic_placements = evidence.classic_placements,
        placeholder_placements = evidence.placeholder_placements,
        sixel_placements = evidence.sixel_placements,
        "terminal image application evidence"
    );
}

/// Reset mouse-reporting / focus-event modes left enabled when a shell
/// prompt returns (OSC 133 `A`), i.e. the foreground program exited or
/// died without cleaning up. Stale modes turn every mouse movement into
/// `\x1b[<…M` reports that the shell merely echoes as garbage until the
/// user runs `reset`; because the modes also live in this Term they would
/// otherwise even survive reattach via `SessionReplay`.
///
/// The DECRST bytes are injected into both consumers of the output
/// stream — the server Term (mode source for replay snapshots) and the
/// client-bound `PtyOutput` path (every attached client's Term parses
/// them and stops forwarding mouse events).
async fn clear_stale_mouse_modes_at_prompt(state: &mut PtyReaderState) {
    if !prompt_returned_without_new_command(&state.osc_events) {
        return;
    }
    let resets = {
        let term_guard = state.handles.term.lock().await;
        stale_mouse_mode_resets(*term_guard.mode())
    };
    let Some(resets) = resets else { return };
    debug!(
        session_id = %state.session_id,
        "prompt returned with mouse-reporting modes active; injecting DECRST"
    );
    let commit = feed_term(
        &state.handles.term,
        &state.handles.term_commit,
        &state.handles.search_cache,
        &mut state.ansi_processor,
        &resets,
    )
    .await;
    send_pty_output(&state.handles.client_writer, state.session_id, &resets, commit);
}

/// Deliver the session's current focus state when the application newly
/// enables focus reporting (DECSET 1004).
///
/// Focus events are relayed only to sessions with the mode active, so an
/// application that enables it *after* the client's last focus report — an AI
/// CLI doing so during startup in the already-focused pane — would otherwise
/// never learn it holds focus, and one that gates its own cursor on focus-in
/// (Claude Code) draws none until some unrelated focus change. Reporting the
/// state at enable time mirrors tmux.
async fn deliver_focus_state_when_reporting_enables(state: &mut PtyReaderState) {
    let active = {
        let term_guard = state.handles.term.lock().await;
        term_guard.mode().contains(alacritty_terminal::term::TermMode::FOCUS_IN_OUT)
    };
    if !focus_mode_newly_enabled(&mut state.focus_mode_was_active, active) {
        return;
    }
    let focused =
        state.handles.has_focus.load(Ordering::Relaxed) || mobile_input_active(state).await;
    let event = if focused { FOCUS_GAINED } else { FOCUS_LOST };
    debug!(
        session_id = %state.session_id,
        focused,
        "focus reporting enabled; delivering current focus state"
    );
    send_pty_reply(state, PtyReply::Bytes(event.to_vec())).await;
}

const FOCUS_GAINED: &[u8] = b"\x1b[I";
const FOCUS_LOST: &[u8] = b"\x1b[O";

/// Latch `active` into `was_active`, reporting whether this chunk turned
/// focus reporting on — the off→on edge that owes the PTY the current focus
/// state. Every other transition (steady states, the disable edge) owes
/// nothing: those are either already covered by `handle_focus_changed` or
/// meaningless to an application that just turned reporting off.
fn focus_mode_newly_enabled(was_active: &mut bool, active: bool) -> bool {
    let newly_enabled = active && !*was_active;
    *was_active = active;
    newly_enabled
}

/// `true` when the chunk contains a shell `PromptStart` mark with no
/// `CommandStart` after it.
///
/// The trailing-`CommandStart` guard covers type-ahead: when the user has
/// already typed the next command before the prompt rendered, one PTY
/// chunk can carry `133;A … 133;C` plus the new program's own DECSET —
/// resetting then would break the program that just legitimately enabled
/// mouse reporting.
fn prompt_returned_without_new_command(events: &[MetadataEvent]) -> bool {
    let last_prompt_start = events.iter().rposition(|event| {
        matches!(event, MetadataEvent::PromptMark { kind: PromptMarkKind::PromptStart, .. })
    });
    let Some(idx) = last_prompt_start else {
        return false;
    };
    !events.get(idx..).unwrap_or(&[]).iter().any(|event| {
        matches!(event, MetadataEvent::PromptMark { kind: PromptMarkKind::CommandStart, .. })
    })
}

/// Build the DECRST byte sequence clearing whichever mouse-reporting and
/// focus-event modes are active, or `None` when none are.
///
/// Scope is exactly the garbage-producing set: the mouse protocols
/// (1000/1002/1003), their encodings (1005/1006), and focus events
/// (1004). Bracketed paste and application cursor/keypad are deliberately
/// untouched — shells legitimately manage those across prompts.
fn stale_mouse_mode_resets(mode: alacritty_terminal::term::TermMode) -> Option<Vec<u8>> {
    use alacritty_terminal::term::TermMode;

    const MODES: &[(TermMode, u16)] = &[
        (TermMode::MOUSE_REPORT_CLICK, 1000),
        (TermMode::MOUSE_DRAG, 1002),
        (TermMode::MOUSE_MOTION, 1003),
        (TermMode::FOCUS_IN_OUT, 1004),
        (TermMode::UTF8_MOUSE, 1005),
        (TermMode::SGR_MOUSE, 1006),
    ];

    // Fire only when a report-generating mode is on; a lingering encoding
    // bit (1005/1006) alone emits nothing and is not worth a reset.
    if !mode.intersects(TermMode::MOUSE_MODE.union(TermMode::FOCUS_IN_OUT)) {
        return None;
    }

    let mut bytes = Vec::new();
    for (bit, param) in MODES {
        if mode.contains(*bit) {
            bytes.extend_from_slice(format!("\x1b[?{param}l").as_bytes());
        }
    }
    (!bytes.is_empty()).then_some(bytes)
}

fn apply_pty_filters<'a>(state: &mut PtyReaderState, bytes: &'a [u8]) -> Cow<'a, [u8]> {
    let chunk_has_ed3_provider = chunk_mentions_ed3_provider(&state.osc_events);
    let preserve = state.handles.preserve_ai_scrollback.load(Ordering::Relaxed);
    if !preserve {
        reset_preserved_ai_scrollback_epoch(state);
    }
    let ed3_output =
        if preserve && should_apply_ed3_filter(state.ai_provider, chunk_has_ed3_provider) {
            state.ed3_filter.filter(bytes)
        } else {
            scribe_pty::ed3_filter::Ed3Output::Unchanged(bytes)
        };
    let after_ed3 = match ed3_output {
        scribe_pty::ed3_filter::Ed3Output::Unchanged(filtered_bytes) => {
            Cow::Borrowed(filtered_bytes)
        }
        scribe_pty::ed3_filter::Ed3Output::Filtered(filtered_bytes) => Cow::Owned(filtered_bytes),
    };

    let after_claude_picker = if ai_provider_uses_claude_picker_filter(state.ai_provider) {
        match state.claude_picker_filter.filter(after_ed3.as_ref()) {
            scribe_pty::claude_picker_filter::ClaudePickerOutput::Unchanged(_) => after_ed3,
            scribe_pty::claude_picker_filter::ClaudePickerOutput::Filtered(filtered_bytes) => {
                Cow::Owned(filtered_bytes)
            }
        }
    } else {
        after_ed3
    };

    // Always-on workaround for alacritty_terminal 0.26.0's `linefeed` bug:
    // bare LF after a print-at-last-column with DECAWM advances the cursor
    // by 2 rows instead of 1 because `input_needs_wrap` is not cleared.
    // Inserting `\r` before any bare LF makes the parser run
    // `carriage_return` first, which clears the deferred-wrap flag.
    match state.lf_crlf_filter.filter(after_claude_picker.as_ref()) {
        scribe_pty::lf_crlf_filter::LfCrlfOutput::Unchanged(_) => after_claude_picker,
        scribe_pty::lf_crlf_filter::LfCrlfOutput::Filtered(filtered_bytes) => {
            Cow::Owned(filtered_bytes)
        }
    }
}

/// Trim this Term's duplicate AI-redraw history, returning the kept row count
/// and the commit-cursor value the trim advanced to (so the matching
/// `TrimScrollback` frame can be tagged with it).
async fn handle_suppressed_ai_ed3(state: &mut PtyReaderState) -> Option<(usize, u64)> {
    let current_history = {
        let term_guard = state.handles.term.lock().await;
        term_guard.grid().history_size()
    };
    let kept_rows = state.preserved_ai_scrollback.trim_target(current_history)?;
    let commit = trim_term_scrollback(
        &state.handles.term,
        &state.handles.term_commit,
        kept_rows,
        state.handles.scrollback_lines.load(Ordering::Relaxed),
    )
    .await;
    Some((kept_rows, commit))
}

async fn maybe_capture_preserved_ai_scrollback_baseline(state: &mut PtyReaderState) {
    if !state.pending_ai_scrollback_baseline || state.ansi_processor.sync_bytes_count() != 0 {
        return;
    }

    let history = {
        let term_guard = state.handles.term.lock().await;
        term_guard.grid().history_size()
    };
    state.preserved_ai_scrollback.set_baseline(history);
    state.pending_ai_scrollback_baseline = false;
}

/// Trim the Term's scrollback and advance the commit cursor past the trim,
/// returning its new value.
///
/// A scrollback trim carries no bytes, so it ticks the cursor by one: an attach
/// snapshot taken before the trim sits below that value and therefore still
/// flushes the client's `TrimScrollback`, while one taken after already contains
/// the trim and drops it.
async fn trim_term_scrollback(
    term: &Arc<Mutex<alacritty_terminal::Term<scribe_pty::event_listener::ScribeEventListener>>>,
    term_commit: &TermCommit,
    kept_rows: usize,
    max_rows: usize,
) -> u64 {
    let mut term_guard = term.lock().await;
    trim_term_scrollback_inner(&mut term_guard, kept_rows, max_rows);
    term_commit.advance(1)
}

fn trim_term_scrollback_inner(
    term: &mut alacritty_terminal::Term<scribe_pty::event_listener::ScribeEventListener>,
    kept_rows: usize,
    max_rows: usize,
) {
    let kept_rows = kept_rows.min(max_rows);
    let grid = term.grid_mut();
    grid.update_history(kept_rows);
    grid.update_history(max_rows);
}

/// Route the reader's own exit into the session funnel (spec 017 US1-3).
///
/// The end of the master stream only proves that every slave fd closed, which
/// a live child can do on its own, so when a child-exit watcher is armed the
/// reader stops reading and leaves emission to it. Handoff-inherited sessions
/// never arm a watcher and keep that path with `exit_code: None`. Cancellation
/// still calls the funnel: the canceller normally wins the CAS, but the reader
/// is the backstop if it is torn down before the canceller gets there.
///
/// A reader that panicked calls the funnel too, watcher or not. Its child is
/// probably still alive, so no exit is coming for a watcher to report, and a
/// session nobody reads is over as far as its window is concerned: the funnel
/// publishes `SessionExited` and removes the registry entry with its session
/// slot. For a session this server spawned, removing the entry tears its
/// `Pty` down, which sends SIGHUP. A handoff-restored session has no `Pty`
/// and the funnel signals nothing, unlike a close: its program is hung up by
/// the kernel once the last master fd closes, as this reader's state drops.
async fn finalize_pty_reader(state: PtyReaderState, stop: ReaderStop) {
    info!(session_id = %state.session_id, ?stop, "PTY reader task exited");
    // Release the watcher's drain wait before anything else, whichever way the
    // loop ended: it is parked on this until the PTY stops producing.
    state.handles.exit_gate.mark_reader_done();
    if stop.ends_master_stream() && state.handles.exit_gate.has_watcher() {
        debug!(
            session_id = %state.session_id,
            "PTY master stream ended with a child-exit watcher armed — deferring session exit"
        );
        return;
    }
    finalize_session_exit(
        &state.handles.exit_gate,
        SessionExitContext {
            session_id: state.session_id,
            client_writer: &state.handles.client_writer,
            live_sessions: &state.live_sessions,
            window_shares: &state.window_shares,
            workspace_manager: &state.workspace_manager,
        },
        ChildExit::UNKNOWN,
    )
    .await;
}

/// Everything the one-shot session finalizer touches, assembled by whichever
/// exit path reaches the funnel. Close paths clone these off the `LiveSession`
/// via [`LiveSession::exit_handles`] before dropping it; the reader owns them
/// directly.
struct SessionExitContext<'a> {
    session_id: SessionId,
    client_writer: &'a ClientWriter,
    live_sessions: &'a LiveSessionRegistry,
    window_shares: &'a WindowShares,
    workspace_manager: &'a Arc<RwLock<WorkspaceManager>>,
}

/// The single idempotent session-exit finalizer (spec 017 US1-3).
///
/// Reader EOF, reader cancellation, an explicit `CloseSession`/`CloseWindow`,
/// and the child-exit watcher all end here. The CAS in
/// [`SessionExitGate::claim_exit`] elects exactly one of them to publish
/// `SessionExited` and unwire the session, so a close racing the child's own
/// death can neither double-emit nor drop the notification. `exit` is
/// [`ChildExit::UNKNOWN`] for every path except the watcher, which is the only
/// observer of a real wait status.
///
/// Winning the CAS also cancels the reader, because the winner is not always a
/// path that already did (spec 017 US1-3). Both close handlers cancel before
/// they get here, but the child-exit watcher does not, and its session's
/// reader can still be parked on a master that will never end — a descendant
/// that inherited the slave fd keeps it open long after the child is gone.
/// Left running, that reader outlives the registry entry it belongs to,
/// feeding a `Term` and sinks nobody can reach. The watcher has already waited
/// out its drain grace by the time it arrives, so nothing still deliverable is
/// cut short.
///
/// This runs on the reader task too, so it never joins the reader; it takes
/// the two write guards in the documented order (`live_sessions`, then
/// `workspace_manager`) and holds neither across an `.await`. That is exactly
/// why [`join_reader_bounded`] must be called with no guard held.
async fn finalize_session_exit(
    gate: &SessionExitGate,
    ctx: SessionExitContext<'_>,
    exit: ChildExit,
) {
    if !gate.claim_exit() {
        debug!(session_id = %ctx.session_id, "session exit already finalized");
        return;
    }
    gate.cancel();
    // The reader/watch path owns the only session-end route where the entry is
    // still live here. Clear first so the owner cannot retain a halo after the
    // terminal that produced it is gone.
    set_focused_issue(ctx.session_id, None, ctx.live_sessions, ctx.window_shares).await;
    let exit_msg = ServerMessage::SessionExited {
        session_id: ctx.session_id,
        exit_code: exit.exit_code,
        signal: exit.signal,
    };
    send_to_client(ctx.client_writer, None, &exit_msg);
    // An exited session is nobody's to address. Every attachment ends here,
    // while the sinks stay for a `SessionExited` one of them is still
    // buffering behind its attach replay.
    lock_sinks(ctx.client_writer).revoke_all();
    // Bind the removed session: dropping it inline would run `Pty::Drop`
    // (SIGHUP + blocking `waitpid`) while the registry write guard is still
    // held. Teardown happens after the guard is gone, on the blocking pool.
    let mut removed = ctx.live_sessions.write().await.remove(&ctx.session_id);
    if let Some(pty) = removed.as_mut().and_then(LiveSession::take_pty) {
        pty.teardown();
    }
    drop(removed);
    let mut workspace_manager = ctx.workspace_manager.write().await;
    let window = workspace_manager.window_for_session(ctx.session_id);
    let renamed = workspace_manager.remove_session(ctx.session_id);
    workspace_manager.remove_session_from_window(ctx.session_id);
    drop(workspace_manager);
    if let Some(window) = window {
        if let Some(message) = renamed {
            publish_workspace_names(
                ctx.window_shares,
                ctx.workspace_manager,
                window,
                vec![message],
            )
            .await;
        }
        ci_replay::refresh(ctx.workspace_manager, ctx.window_shares, window).await;
    }
    crate::state_dump::mark_dirty();
    info!(session_id = %ctx.session_id, ?exit, "session exit finalized");
}

/// Result of a PTY read attempt, or of the cancellation racing it.
enum ReadResult {
    Data(usize),
    Eof,
    /// The session's exit gate was cancelled while the read was parked.
    Cancelled,
    Err(std::io::Error),
}

/// Read bytes from the PTY read half.
async fn read_pty_bytes(
    pty_read: &mut ReadHalf<scribe_pty::async_fd::AsyncPtyFd>,
    buf: &mut [u8],
) -> ReadResult {
    use tokio::io::AsyncReadExt as _;

    match pty_read.read(buf).await {
        Ok(0) => ReadResult::Eof,
        Ok(n) => ReadResult::Data(n),
        Err(e) => ReadResult::Err(e),
    }
}

/// Send raw PTY output to the client (fast path). No-op when detached, and a
/// no-op for an empty chunk. `commit` is the [`TermCommit`] value this chunk
/// reaches once the Term has consumed it.
///
/// [`apply_pty_filters`] can consume a whole read — a chunk that is exactly
/// `\x1b[3J`, or one held entirely in a filter's partial-match state — and a
/// zero-byte frame would still be allocated, serialized, queued, coalesced,
/// and parsed by every attached client for no visible effect. Dropping it here
/// covers every producer, and costs the client nothing: an empty chunk leaves
/// the commit cursor where it was, while an accompanying `TrimScrollback`
/// frame carries the cursor value the attach path needs.
fn send_pty_output(client_writer: &ClientWriter, session_id: SessionId, bytes: &[u8], commit: u64) {
    if bytes.is_empty() {
        return;
    }
    let msg = ServerMessage::PtyOutput { session_id, data: bytes.to_vec() };
    send_to_client(client_writer, Some(commit), &msg);
}

/// Tell clients to trim their mirrored scrollback to `history_rows`. `commit` is
/// the [`TermCommit`] value the matching Term-side trim advanced the cursor to.
fn send_trim_scrollback(
    client_writer: &ClientWriter,
    session_id: SessionId,
    history_rows: usize,
    commit: u64,
) {
    let msg = ServerMessage::TrimScrollback {
        session_id,
        history_rows: u32::try_from(history_rows).unwrap_or(u32::MAX),
    };
    send_to_client(client_writer, Some(commit), &msg);
}

/// Feed bytes into the terminal emulator via the ANSI processor and advance the
/// session's commit cursor past them, returning its new value.
///
/// Both happen under one `Term` lock so "the cursor reads C" and "the Term has
/// consumed everything tagged ≤ C" can never disagree — the invariant the attach
/// snapshot relies on to decide which buffered frames it already contains. The
/// guard is dropped before returning, i.e. before any subsequent `.await`.
///
/// The find overlay's cached scrollback snapshot is dropped in the same critical
/// section (spec 017 US8-2): these bytes are exactly the "new session output"
/// that invalidates it, and releasing it here frees its allocation immediately
/// instead of at whatever later keystroke would have noticed.
async fn feed_term(
    term: &Arc<Mutex<alacritty_terminal::Term<scribe_pty::event_listener::ScribeEventListener>>>,
    term_commit: &TermCommit,
    search_cache: &SearchSnapshotCache,
    ansi_processor: &mut AnsiProcessor,
    bytes: &[u8],
) -> u64 {
    let mut term_guard = term.lock().await;
    ansi_processor.advance(&mut *term_guard, bytes);
    search_cache.invalidate();
    crate::state_dump::mark_dirty();
    term_commit.advance(chunk_len(bytes))
}

/// One owned image result and its exact source bytes for the real Term feed.
struct ObservedImageResultFeed<'a> {
    observer: TerminalGridObserverHandle,
    bytes: &'a [u8],
    image_result: Result<SessionTerminalCommit, SessionTerminalError>,
}

async fn feed_term_image_result_observed(
    term: &Arc<Mutex<alacritty_terminal::Term<scribe_pty::event_listener::ScribeEventListener>>>,
    term_commit: &TermCommit,
    search_cache: &SearchSnapshotCache,
    ansi_processor: &mut AnsiProcessor,
    feed: ObservedImageResultFeed<'_>,
) -> (Result<SessionTerminalCommit, SessionTerminalError>, Option<ObservedTerminalGridSpan>) {
    feed_terminal_image_result_production(
        ProductionTerminalFeed::new(&feed.observer, term, ansi_processor),
        feed.bytes,
        feed.image_result,
        || {
            search_cache.invalidate();
            crate::state_dump::mark_dirty();
            term_commit.advance(chunk_len(feed.bytes));
        },
    )
    .await
}

/// Flush a synchronized update after its timeout elapses.
async fn stop_term_sync(
    term: &Arc<Mutex<alacritty_terminal::Term<scribe_pty::event_listener::ScribeEventListener>>>,
    observer: &TerminalGridObserverHandle,
    ansi_processor: &mut AnsiProcessor,
) -> ObservedTerminalGridSpan {
    flush_terminal_observed_production(observer, term, ansi_processor).await
}

fn capture_osc_metadata_events(state: &mut PtyReaderState, bytes: &[u8]) {
    run_osc_interceptor(&mut state.osc_parser, bytes, &mut state.osc_events);
}

/// Parse OSC sequences from bytes using the interceptor. Pure computation, no async.
///
/// Events are pushed into `out`, which the caller clears between iterations to
/// avoid allocating a new `Vec` on every PTY read.
fn run_osc_interceptor(osc_parser: &mut VteParser, bytes: &[u8], out: &mut Vec<MetadataEvent>) {
    let mut interceptor = OscInterceptor::new(out);
    osc_parser.advance(&mut interceptor, bytes);
}

/// Run the OSC interceptor, drain the metadata channel, classify events,
/// and — if a title changed but no OSC 7 arrived — fall back to
/// `/proc/pid/cwd` for CWD detection.
async fn process_metadata_events(state: &mut PtyReaderState) {
    let mut saw_title_change = false;
    let mut saw_cwd_change = false;

    // OSC interceptor events captured before the UI fast path.
    let mut events_this_iter = std::mem::take(&mut state.osc_events);
    for event in events_this_iter.drain(..) {
        handle_session_event(
            SessionEvent::Metadata(event),
            state,
            &mut saw_title_change,
            &mut saw_cwd_change,
        )
        .await;
    }
    state.osc_events = events_this_iter;

    // ScribeEventListener channel events.
    while let Ok(event) = state.event_rx.try_recv() {
        handle_session_event(event, state, &mut saw_title_change, &mut saw_cwd_change).await;
    }

    // Spec 010 C4: any OSC 52 client→reader command that arrived during
    // PTY processing (after the select! in `next_pty_read_action`
    // returned bytes) gets drained here so the reader stays consistent
    // with `ClipboardBurstState` / `pending_clipboard_*` between chunks.
    while let Ok(cmd) = state.clipboard_command_rx.try_recv() {
        handle_clipboard_command(state, cmd).await;
    }

    // Fallback: title changed but no OSC 7 → read /proc/pid/cwd.
    if saw_title_change && !saw_cwd_change {
        check_proc_cwd(state).await;
    }
}

async fn handle_session_event(
    event: SessionEvent,
    state: &mut PtyReaderState,
    saw_title_change: &mut bool,
    saw_cwd_change: &mut bool,
) {
    match event {
        SessionEvent::Metadata(event) => {
            update_ai_provider_state(state, &event);
            // AiProviderArmed is a server-internal pre-arm signal —
            // no ServerMessage variant exists for it and the client
            // doesn't need to track it.
            if matches!(event, MetadataEvent::AiProviderArmed { .. }) {
                return;
            }
            classify_event(&event, saw_title_change, saw_cwd_change, &mut state.last_proc_cwd);
            send_metadata_event(
                event,
                state.session_id,
                &state.handles.client_writer,
                MetadataRuntime {
                    workspace_manager: &state.workspace_manager,
                    live_sessions: &state.live_sessions,
                    window_shares: &state.window_shares,
                    git_ref_watcher: &state.git_ref_watcher,
                },
            )
            .await;
        }
        SessionEvent::ClipboardStore(kind, text) => {
            handle_clipboard_store(state, kind, text).await;
        }
        SessionEvent::ClipboardLoad(kind, format) => {
            handle_clipboard_load(state, kind, format).await;
        }
        SessionEvent::ColorRequest(index, format) => {
            let color = current_term_color(&state.handles.term, index).await;
            let response = format(color);
            send_pty_reply(state, PtyReply::Bytes(response.into_bytes())).await;
        }
        SessionEvent::PtyWrite(text) => {
            // The authoritative Term answers DA1 for this session; Sixel
            // discovery is attribute 4 appended to that same reply, exactly
            // once and only while the capability is actually live.
            let sixel_enabled = lock_image_sharing(&state.handles.image_sharing).images_enabled();
            let response = augment_device_attributes(&text, sixel_enabled);
            send_pty_reply(state, PtyReply::Bytes(response.into_owned().into_bytes())).await;
        }
        SessionEvent::TextAreaSizeRequest(format) => {
            let size = current_window_size(state).await;
            let response = format(size);
            send_pty_reply(state, PtyReply::Bytes(response.into_bytes())).await;
        }
    }
}

/// Read the cached `clipboard_gating` capability bit for this session's
/// window (spec 010 C7). Returns `false` when no client is attached or the
/// attached client did not advertise support; the caller treats that path
/// as a headless deny per research decision 7.
async fn client_clipboard_gating(state: &PtyReaderState) -> bool {
    let window_id = clipboard_route_window(state).await;
    state.window_shares.read().await.get(&window_id).is_some_and(WindowShare::clipboard_gating)
}

/// The window a session-initiated route belongs to NOW.
///
/// [`PtyReaderState`]'s `window_id` is the owner the reader started under, and
/// a workspace transfer or move re-homes a live session without restarting its
/// reader. Session-initiated routes therefore resolve the authoritative
/// session→window mapping per send — the same ownership source
/// [`session_owned_by_window`] gates key, resize, and close on — so a moved
/// session reaches its new window instead of the one it left. `started_in`
/// remains the fallback for sessions the manager never mapped (legacy
/// no-window flows). The workspace-manager guard is released before the caller
/// takes any share guard, keeping the shares → workspace-manager order.
async fn session_route_window(
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    session_id: SessionId,
    started_in: WindowId,
) -> WindowId {
    let owner = workspace_manager.read().await.window_for_session(session_id);
    owner.unwrap_or(started_in)
}

/// [`session_route_window`] for one reader's own session.
async fn clipboard_route_window(state: &PtyReaderState) -> WindowId {
    session_route_window(&state.workspace_manager, state.session_id, state.window_id).await
}

/// Whether *any* client writer is currently attached to this session. Used
/// in tandem with `client_clipboard_gating` to gate OSC 52 prompt and bridge
/// dispatch — both checks must succeed before a `ServerMessage::Clipboard*`
/// variant goes on the wire.
fn session_has_attached_client(state: &PtyReaderState) -> bool {
    !lock_sinks(&state.handles.client_writer).is_empty()
}

/// Feature 015 (T030, D7/FR-013): route a session-initiated OSC 52 request to the
/// window's one controller, which in a shared window is the owning machine — this
/// is exactly `controller_participant`, and it is the same participant whose
/// `clipboard_gating` bit [`client_clipboard_gating`] already checked. A default-safe route: an
/// unattended viewer never gets a surprise clipboard prompt. Sends to ONE sink, not
/// the participant fan-out; a no-op when the window has no share.
///
/// Returns the connection the message went to. A prompt or a bridge read
/// records it as the only connection whose answer is taken.
async fn send_clipboard_to_target(
    state: &PtyReaderState,
    msg: &ServerMessage,
) -> Option<SharedWriter> {
    let window_id = clipboard_route_window(state).await;
    let target = state
        .window_shares
        .read()
        .await
        .get(&window_id)
        .and_then(|share| share.controller_writer().cloned());
    if let Some(writer) = &target {
        send_message(writer, msg).await;
    }
    target
}

/// Handle an OSC 52 `ClipboardStore` event (spec 010 contract C4 write arm).
/// Replaces the legacy in-memory `ServerClipboard` store with a policy
/// check, size-cap enforcement, and a dispatch onto either the host
/// clipboard bridge (Allow), the prompt RPC (Prompt — first / cross-op
/// hit), the deferred queue (Prompt — same-op same-burst), the burst-
/// reuse fast path (Prompt — cached decision within `burst_window_ms`),
/// or a silent drop (Deny / headless / oversize / queue-overflow).
//
// @lat: [[server#Sessions#Clipboard Gating]]
async fn handle_clipboard_store(
    state: &mut PtyReaderState,
    kind: alacritty_terminal::term::ClipboardType,
    text: String,
) {
    use scribe_common::config::ClipboardMode;

    if mobile_input_active(state).await {
        return;
    }
    let policy = state.clipboard_burst.policy.clone();
    let selection = clipboard_selection_from(kind);

    // FR-009 / FR-015: cap enforcement runs before the policy branch so the
    // size cap covers every write path uniformly — allow-mode forwards,
    // prompt-mode prompts, prompt-mode burst-reuse hits, and the deferred-
    // queue drain on prompt resolution all share this single check (T050).
    // An oversize write is silently dropped (no host clipboard mutation, no
    // PTY reply); the debug log lets operators observe the rejection on
    // demand per UX-002.
    let payload_len = text.len() as u64;
    if payload_len > policy.max_write_bytes {
        debug!(
            session_id = %state.session_id,
            bytes = payload_len,
            cap = policy.max_write_bytes,
            write_mode = ?policy.write_mode,
            selection = ?selection,
            "OSC 52 write rejected: payload exceeds max_write_bytes",
        );
        return;
    }

    let headless = !session_has_attached_client(state) || !client_clipboard_gating(state).await;

    match policy.write_mode {
        ClipboardMode::Deny => {}
        ClipboardMode::Allow => {
            if headless {
                return;
            }
            send_clipboard_to_target(
                state,
                &ServerMessage::ClipboardBridgeWrite {
                    session_id: state.session_id,
                    selection,
                    payload: text,
                },
            )
            .await;
        }
        ClipboardMode::Prompt => {
            if headless {
                return;
            }
            handle_clipboard_store_prompt(state, selection, text).await;
        }
    }
}

/// Prompt-mode dispatch for an OSC 52 write (spec 010 FR-016 / FR-017):
/// defer onto the bounded queue when a same-op prompt is open, reuse the
/// cached decision when still within the burst window, otherwise open a
/// fresh prompt. Extracted from [`handle_clipboard_store`] to keep both
/// functions inside the line-count / cognitive-complexity budgets.
async fn handle_clipboard_store_prompt(
    state: &mut PtyReaderState,
    selection: scribe_common::protocol::ClipboardSelection,
    text: String,
) {
    use scribe_common::protocol::ClipboardOp;

    if state.clipboard_burst.outstanding_prompt.is_some() {
        defer_clipboard_write_during_prompt(state, selection, text);
        return;
    }
    if let Some(cached) = state.clipboard_burst.reusable_decision(ClipboardOp::Write) {
        apply_clipboard_write_decision(state, cached, selection, text).await;
        return;
    }
    let request_id = allocate_prompt_id();
    let preview = clipboard_write_preview(&text);
    let addressee = send_clipboard_to_target(
        state,
        &ServerMessage::ClipboardPromptRequest {
            session_id: state.session_id,
            request_id,
            op: ClipboardOp::Write,
            selection,
            preview: Some(preview),
        },
    )
    .await;
    state.clipboard_burst.outstanding_prompt = Some(request_id);
    state.pending_clipboard_prompt = Some(PendingClipboardPrompt {
        request_id,
        op: ClipboardOp::Write,
        selection,
        write_payload: Some(text),
        read_formatter: None,
        addressee,
    });
}

/// Park an OSC 52 write request behind an open prompt (FR-016). Mismatched
/// ops and queue overflows fall back to the silent-drop path with a
/// `debug!` log so operators can observe the cap being hit.
fn defer_clipboard_write_during_prompt(
    state: &mut PtyReaderState,
    selection: scribe_common::protocol::ClipboardSelection,
    text: String,
) {
    use scribe_common::protocol::ClipboardOp;

    if !matches!(state.pending_clipboard_prompt.as_ref().map(|p| p.op), Some(ClipboardOp::Write)) {
        debug!(
            session_id = %state.session_id,
            "OSC 52 write ignored: prompt in flight for different op",
        );
        return;
    }
    let deferred = crate::clipboard_state::DeferredRequest {
        request_id: allocate_prompt_id(),
        op: ClipboardOp::Write,
        selection,
        payload_for_write: Some(text),
        read_formatter: None,
    };
    if !state.clipboard_burst.try_defer(deferred) {
        debug!(
            session_id = %state.session_id,
            cap = crate::clipboard_state::MAX_PENDING_FOR_PROMPT,
            "OSC 52 write dropped: pending_for_prompt cap reached",
        );
    }
}

async fn mobile_input_active(state: &PtyReaderState) -> bool {
    let sessions = state.live_sessions.read().await;
    sessions.get(&state.session_id).is_some_and(|session| {
        !crate::session_control::permits_legacy(&session.handles.input_authority)
    })
}

/// Handle an OSC 52 `ClipboardLoad` event (spec 010 contract C4 read arm).
//
// @lat: [[server#Sessions#Clipboard Gating]]
async fn handle_clipboard_load(
    state: &mut PtyReaderState,
    kind: alacritty_terminal::term::ClipboardType,
    formatter: ClipboardReplyFormatter,
) {
    use scribe_common::config::ClipboardMode;

    if mobile_input_active(state).await {
        queue_empty_pty_reply(state, &formatter);
        return;
    }
    let policy_read = state.clipboard_burst.policy.read_mode;
    let selection = clipboard_selection_from(kind);

    // FR-013 / research decision 7: a denied or headless read short-
    // circuits to an empty OSC 52 reply so the PTY-side program does not
    // see clipboard contents.
    let headless = !session_has_attached_client(state) || !client_clipboard_gating(state).await;

    match policy_read {
        ClipboardMode::Deny => {
            queue_empty_pty_reply(state, &formatter);
        }
        ClipboardMode::Allow => {
            if headless {
                queue_empty_pty_reply(state, &formatter);
                return;
            }
            forward_clipboard_read(state, selection, formatter).await;
        }
        ClipboardMode::Prompt => {
            if headless {
                queue_empty_pty_reply(state, &formatter);
                return;
            }
            handle_clipboard_load_prompt(state, selection, formatter).await;
        }
    }
}

/// Prompt-mode dispatch for an OSC 52 read (spec 010 FR-016 / FR-017):
/// defer onto the bounded queue when a same-op prompt is open, reuse the
/// cached decision when still within the burst window, otherwise open a
/// fresh prompt. Mirror of [`handle_clipboard_store_prompt`].
async fn handle_clipboard_load_prompt(
    state: &mut PtyReaderState,
    selection: scribe_common::protocol::ClipboardSelection,
    formatter: ClipboardReplyFormatter,
) {
    use scribe_common::protocol::ClipboardOp;

    if state.clipboard_burst.outstanding_prompt.is_some() {
        defer_clipboard_read_during_prompt(state, selection, &formatter);
        return;
    }
    if let Some(cached) = state.clipboard_burst.reusable_decision(ClipboardOp::Read) {
        apply_clipboard_read_decision(state, cached, selection, formatter).await;
        return;
    }
    let request_id = allocate_prompt_id();
    let addressee = send_clipboard_to_target(
        state,
        &ServerMessage::ClipboardPromptRequest {
            session_id: state.session_id,
            request_id,
            op: ClipboardOp::Read,
            selection,
            preview: None,
        },
    )
    .await;
    state.clipboard_burst.outstanding_prompt = Some(request_id);
    state.pending_clipboard_prompt = Some(PendingClipboardPrompt {
        request_id,
        op: ClipboardOp::Read,
        selection,
        write_payload: None,
        read_formatter: Some(formatter),
        addressee,
    });
}

/// Ask the window's controller for its clipboard, and park `formatter` for
/// the reply under a fresh id together with who was asked.
async fn forward_clipboard_read(
    state: &mut PtyReaderState,
    selection: scribe_common::protocol::ClipboardSelection,
    formatter: ClipboardReplyFormatter,
) {
    let request_id = allocate_prompt_id();
    let addressee = send_clipboard_to_target(
        state,
        &ServerMessage::ClipboardBridgeReadRequest {
            session_id: state.session_id,
            request_id,
            selection,
        },
    )
    .await;
    state.pending_clipboard_reads.insert(request_id, PendingClipboardRead { formatter, addressee });
}

/// Park an OSC 52 read request behind an open prompt (FR-016). Mismatched
/// ops empty-reply to unblock the PTY; queue overflows do the same plus a
/// `debug!` log.
fn defer_clipboard_read_during_prompt(
    state: &mut PtyReaderState,
    selection: scribe_common::protocol::ClipboardSelection,
    formatter: &ClipboardReplyFormatter,
) {
    use scribe_common::protocol::ClipboardOp;

    if !matches!(state.pending_clipboard_prompt.as_ref().map(|p| p.op), Some(ClipboardOp::Read)) {
        debug!(
            session_id = %state.session_id,
            "OSC 52 read ignored: prompt in flight for different op",
        );
        queue_empty_pty_reply(state, formatter);
        return;
    }
    let deferred = crate::clipboard_state::DeferredRequest {
        request_id: allocate_prompt_id(),
        op: ClipboardOp::Read,
        selection,
        payload_for_write: None,
        read_formatter: Some(Arc::clone(formatter)),
    };
    if !state.clipboard_burst.try_defer(deferred) {
        debug!(
            session_id = %state.session_id,
            cap = crate::clipboard_state::MAX_PENDING_FOR_PROMPT,
            "OSC 52 read dropped: pending_for_prompt cap reached",
        );
        queue_empty_pty_reply(state, formatter);
    }
}

/// Queue an empty OSC 52 reply for the given formatter. Used by deny /
/// headless / overflow paths where the PTY-side program must not block on a
/// never-emitted reply. The read loop writes it, in order with every other
/// reply.
fn queue_empty_pty_reply(state: &mut PtyReaderState, formatter: &ClipboardReplyFormatter) {
    state.replies.push(PtyReply::Bytes(formatter("").into_bytes()));
}

/// Apply a resolved `ClipboardDecision` to a Write request whose payload
/// already passed the size-cap check. Used by the burst-reuse fast path
/// and by `handle_clipboard_prompt_response`'s drain loop.
async fn apply_clipboard_write_decision(
    state: &mut PtyReaderState,
    decision: scribe_common::protocol::ClipboardDecision,
    selection: scribe_common::protocol::ClipboardSelection,
    payload: String,
) {
    use scribe_common::protocol::ClipboardDecision;
    let allowed = matches!(decision, ClipboardDecision::AllowOnce | ClipboardDecision::AlwaysAllow);
    if !allowed {
        // Deny: silent drop (no host clipboard mutation, no PTY reply).
        return;
    }
    send_clipboard_to_target(
        state,
        &ServerMessage::ClipboardBridgeWrite { session_id: state.session_id, selection, payload },
    )
    .await;
}

/// Apply a resolved `ClipboardDecision` to a Read request. On Allow,
/// forwards a `ClipboardBridgeReadRequest` to the client and stashes the
/// formatter for the reply fan-in; on Deny, formats an empty OSC 52 reply
/// inline.
async fn apply_clipboard_read_decision(
    state: &mut PtyReaderState,
    decision: scribe_common::protocol::ClipboardDecision,
    selection: scribe_common::protocol::ClipboardSelection,
    formatter: ClipboardReplyFormatter,
) {
    use scribe_common::protocol::ClipboardDecision;
    let allowed = matches!(decision, ClipboardDecision::AllowOnce | ClipboardDecision::AlwaysAllow);
    if allowed {
        forward_clipboard_read(state, selection, formatter).await;
    } else {
        // Deny: PTY-side program sees an empty OSC 52 reply (UX-002).
        send_pty_reply(state, PtyReply::Bytes(formatter("").into_bytes())).await;
    }
}

/// Apply the user's `ClipboardPromptResponse` decision (spec 010 C4 prompt
/// resolution). Clears the in-flight prompt slot, records the decision for
/// the FR-017 burst-reuse window, drains every deferred same-op request
/// out of `pending_for_prompt`, and on `AlwaysAllow` / `AlwaysDeny`
/// mutates the in-memory policy snapshot so the next OSC 52 op outside
/// the burst window already sees the new mode without waiting for the
/// `ConfigReloaded` round-trip (T043).
async fn handle_clipboard_prompt_response(
    state: &mut PtyReaderState,
    request_id: scribe_common::protocol::PromptId,
    decision: scribe_common::protocol::ClipboardDecision,
    from: &SharedWriter,
) {
    let Some(pending) = take_matching_pending_prompt(state, request_id, from) else {
        return;
    };
    let effective = if mobile_input_active(state).await {
        scribe_common::protocol::ClipboardDecision::DenyOnce
    } else {
        decision
    };
    state.clipboard_burst.outstanding_prompt = None;
    state.clipboard_burst.record_decision(pending.op, effective);
    apply_always_decision_to_policy(state, pending.op, effective);

    // A mobile input holder never inherits a pending desktop clipboard grant.
    apply_pending_prompt_decision(state, pending, effective).await;
    drain_pending_for_prompt(state, effective).await;
}

/// Take the in-flight `pending_clipboard_prompt` only if its `request_id`
/// matches and the answer comes from the connection the prompt was sent to;
/// otherwise restore the slot so the right reply can still land. Returns
/// `None` (after logging) when the slot was empty, the id mismatched, or
/// someone else answered.
///
/// Every connection attached to the session can reach this, a guest of a
/// shared window included, and an id is a process-wide counter anyone can
/// guess. Without the second check a guest could approve the host's prompt,
/// "always" included.
fn take_matching_pending_prompt(
    state: &mut PtyReaderState,
    request_id: scribe_common::protocol::PromptId,
    from: &SharedWriter,
) -> Option<PendingClipboardPrompt> {
    let Some(pending) = state.pending_clipboard_prompt.take() else {
        debug!(
            session_id = %state.session_id,
            ?request_id,
            "ClipboardPromptResponse with no in-flight prompt — ignoring",
        );
        return None;
    };
    if pending.request_id != request_id {
        debug!(
            session_id = %state.session_id,
            ?request_id,
            expected = ?pending.request_id,
            "ClipboardPromptResponse request_id mismatch — ignoring",
        );
        state.pending_clipboard_prompt = Some(pending);
        return None;
    }
    if !is_clipboard_addressee(pending.addressee.as_ref(), from) {
        warn!(
            session_id = %state.session_id,
            ?request_id,
            "ClipboardPromptResponse from a connection the prompt was not sent to — ignoring",
        );
        state.pending_clipboard_prompt = Some(pending);
        return None;
    }
    Some(pending)
}

/// Spec 010 T043: flip the in-memory policy axis when the user picks
/// `AlwaysAllow` / `AlwaysDeny`. The client writes the change to disk in
/// parallel; the eventual `ConfigReloaded` round-trip is idempotent
/// against the same value.
fn apply_always_decision_to_policy(
    state: &mut PtyReaderState,
    op: scribe_common::protocol::ClipboardOp,
    decision: scribe_common::protocol::ClipboardDecision,
) {
    use scribe_common::config::ClipboardMode;
    use scribe_common::protocol::{ClipboardDecision, ClipboardOp};

    let new_mode = match decision {
        ClipboardDecision::AlwaysAllow => ClipboardMode::Allow,
        ClipboardDecision::AlwaysDeny => ClipboardMode::Deny,
        ClipboardDecision::AllowOnce | ClipboardDecision::DenyOnce => return,
    };
    match op {
        ClipboardOp::Read => state.clipboard_burst.policy.read_mode = new_mode,
        ClipboardOp::Write => state.clipboard_burst.policy.write_mode = new_mode,
    }
}

/// Apply a resolved decision to the originating pending prompt — write
/// payloads are forwarded via [`apply_clipboard_write_decision`]; reads
/// are forwarded via [`apply_clipboard_read_decision`] when a formatter
/// is present.
async fn apply_pending_prompt_decision(
    state: &mut PtyReaderState,
    pending: PendingClipboardPrompt,
    decision: scribe_common::protocol::ClipboardDecision,
) {
    use scribe_common::protocol::ClipboardOp;

    match pending.op {
        ClipboardOp::Write => {
            if let Some(payload) = pending.write_payload {
                apply_clipboard_write_decision(state, decision, pending.selection, payload).await;
            }
        }
        ClipboardOp::Read => {
            if let Some(formatter) = pending.read_formatter {
                apply_clipboard_read_decision(state, decision, pending.selection, formatter).await;
            } else {
                debug!(
                    session_id = %state.session_id,
                    "ClipboardPromptResponse Read path missing formatter — empty reply skipped",
                );
            }
        }
    }
}

/// Drain every deferred OSC 52 request out of the burst queue and replay
/// the same `decision` against each one (FR-016 / T040). The queue is
/// emptied by [`crate::clipboard_state::ClipboardBurstState::drain_pending`].
async fn drain_pending_for_prompt(
    state: &mut PtyReaderState,
    decision: scribe_common::protocol::ClipboardDecision,
) {
    use scribe_common::protocol::ClipboardOp;

    for deferred in state.clipboard_burst.drain_pending() {
        let request_id = deferred.request_id;
        debug!(
            session_id = %state.session_id,
            ?request_id,
            op = ?deferred.op,
            ?decision,
            "draining deferred OSC 52 request against resolved prompt decision",
        );
        match deferred.op {
            ClipboardOp::Write => {
                if let Some(payload) = deferred.payload_for_write {
                    apply_clipboard_write_decision(state, decision, deferred.selection, payload)
                        .await;
                }
            }
            ClipboardOp::Read => {
                if let Some(formatter) = deferred.read_formatter {
                    apply_clipboard_read_decision(state, decision, deferred.selection, formatter)
                        .await;
                }
            }
        }
    }
}

/// Apply the client's `ClipboardBridgeReadReply` (spec 010 C4 read fan-in).
async fn handle_clipboard_bridge_read_reply(
    state: &mut PtyReaderState,
    request_id: scribe_common::protocol::PromptId,
    payload: Result<String, scribe_common::protocol::BridgeError>,
    from: &SharedWriter,
) {
    let Some(pending) = state.pending_clipboard_reads.get(&request_id) else {
        debug!(
            session_id = %state.session_id,
            ?request_id,
            "ClipboardBridgeReadReply with no matching pending read",
        );
        return;
    };
    // The text is written to the program as the host's clipboard, so only
    // the connection that was asked for it may supply it. The read stays
    // pending for that connection's own reply.
    if !is_clipboard_addressee(pending.addressee.as_ref(), from) {
        warn!(
            session_id = %state.session_id,
            ?request_id,
            "ClipboardBridgeReadReply from a connection the read was not sent to — ignoring",
        );
        return;
    }
    let Some(PendingClipboardRead { formatter, .. }) =
        state.pending_clipboard_reads.remove(&request_id)
    else {
        return;
    };
    // `BridgeError` collapses onto an empty payload per UX-002 and research
    // decision 7's headless mapping.
    let authority = state
        .live_sessions
        .read()
        .await
        .get(&state.session_id)
        .map(|session| Arc::clone(&session.handles.input_authority));
    let reply = ClipboardReply::new(authority, formatter, payload.unwrap_or_default());
    send_pty_reply(state, PtyReply::Clipboard(reply)).await;
}

/// What an OSC 52 read is answered with, decided while the PTY writer is
/// held: the clipboard's text, or nothing when the session's input authority
/// has moved on from `generation`. An answer that waited, in the queue or on
/// the writer, through a phone taking or giving back control cannot inherit
/// the authority it was requested under.
///
/// A lease that has run out by the clock but has not been expired yet has
/// not moved the generation, and still refuses: an answer queued while a
/// phone held the session must not be released by the lease lapsing.
fn clipboard_reply_text(
    authority: Option<&crate::session_control::SharedAuthority>,
    generation: Option<u64>,
    formatter: &ClipboardReplyFormatter,
    text: &str,
) -> String {
    let allowed = authority.zip(generation).is_some_and(|(authority, generation)| {
        crate::session_control::permits_legacy_unbroken_at(authority, generation)
    });
    formatter(if allowed { text } else { "" })
}

fn update_ai_provider_state(state: &mut PtyReaderState, event: &MetadataEvent) {
    // ai_provider lifecycle:
    //
    //   AiStateChanged                          → SET (AI tool announced itself)
    //   AiProviderArmed { provider }            → SET (shell preexec pre-arm,
    //                                                  covers `<tool> --resume`'s
    //                                                  pre-OSC-1337 ED 3)
    //   AiStateCleared                          → CLEAR (explicit inactive)
    //   PromptMark { kind: PromptStart, .. }    → CLEAR (shell prompt returned;
    //                                                    the AI tool has exited
    //                                                    and we're back in plain
    //                                                    shell — vim/less/etc.
    //                                                    must not be filtered)
    //
    // On both clear paths, reset the preserved-scrollback trim baseline so a
    // stale AI-era baseline can't trim a later main-screen redraw back into
    // AI-era content. Without this reset, `preserved_ai_scrollback` would still
    // hold a baseline pointing into history that no longer represents an active
    // AI epoch, and a subsequent same-epoch ED 3 (after pre-arm re-engages)
    // would trim to the wrong row.
    match event {
        MetadataEvent::AiStateChanged(ai_state) => {
            state.ai_provider = Some(ai_state.provider);
        }
        MetadataEvent::AiProviderArmed { provider } => {
            state.ai_provider = Some(*provider);
        }
        MetadataEvent::AiStateCleared
        | MetadataEvent::PromptMark { kind: PromptMarkKind::PromptStart, .. } => {
            state.ai_provider = None;
            state.preserved_ai_scrollback.reset();
            state.pending_ai_scrollback_baseline = false;
        }
        _ => {}
    }
}

fn prepare_preserved_ai_scrollback_epoch(state: &mut PtyReaderState) {
    if state.osc_events.iter().any(metadata_starts_ai_scrollback_epoch) {
        reset_preserved_ai_scrollback_epoch(state);
    }
}

fn reset_preserved_ai_scrollback_epoch(state: &mut PtyReaderState) {
    state.preserved_ai_scrollback.reset();
    state.pending_ai_scrollback_baseline = false;
}

fn metadata_starts_ai_scrollback_epoch(event: &MetadataEvent) -> bool {
    match event {
        MetadataEvent::AiStateChanged(ai_state) => matches!(
            ai_state.state,
            AiState::IdlePrompt
                | AiState::WaitingForInput
                | AiState::PermissionPrompt
                | AiState::Error
                | AiState::WaitingForBackground
        ),
        MetadataEvent::AiStateCleared | MetadataEvent::PromptReceived { .. } => true,
        _ => false,
    }
}

fn should_apply_ed3_filter(ai_provider: Option<AiProvider>, chunk_has_ed3_provider: bool) -> bool {
    ai_provider_uses_ed3_filter(ai_provider) || chunk_has_ed3_provider
}

fn chunk_mentions_ed3_provider(events: &[MetadataEvent]) -> bool {
    events.iter().any(|event| match event {
        MetadataEvent::AiStateChanged(ai_state) => {
            ai_provider_uses_ed3_filter(Some(ai_state.provider))
        }
        MetadataEvent::AiProviderArmed { provider } => ai_provider_uses_ed3_filter(Some(*provider)),
        _ => false,
    })
}

async fn current_term_color(
    term: &Arc<Mutex<alacritty_terminal::Term<scribe_pty::event_listener::ScribeEventListener>>>,
    index: usize,
) -> alacritty_terminal::vte::ansi::Rgb {
    let term_guard = term.lock().await;
    if index >= alacritty_terminal::term::color::COUNT {
        return alacritty_terminal::vte::ansi::Rgb { r: 0, g: 0, b: 0 };
    }

    if let Some(color) = term_guard.colors()[index] {
        return color;
    }
    drop(term_guard);

    fallback_term_color(index).unwrap_or(alacritty_terminal::vte::ansi::Rgb { r: 0, g: 0, b: 0 })
}

/// Resolve a palette index the live `Term` has no override for against the
/// configured theme.
///
/// Reads the process-wide snapshot rather than `load_config` + `resolve_theme`
/// so a 256-index OSC 4 probe costs zero disk reads once warm; the snapshot is
/// dropped by [`handle_config_reloaded`] whenever the file changes.
///
/// This is the one setting read outside [`crate::config::CurrentConfig`] for
/// a reason of shape rather than timing: the server's projection carries no
/// appearance or theme, and resolving a theme can read a second file. A file
/// that does not parse yields `None` here, which is black for the caller.
fn fallback_term_color(index: usize) -> Option<alacritty_terminal::vte::ansi::Rgb> {
    let snapshot = scribe_config::config_snapshot().ok()?;

    theme_color_for_index(&snapshot.theme, index).map(theme_color_to_rgb)
}

fn theme_color_for_index(theme: &scribe_common::theme::Theme, index: usize) -> Option<[f32; 4]> {
    use alacritty_terminal::vte::ansi::NamedColor;

    match index {
        0..=15 => theme.ansi_colors.get(index).copied(),
        x if x == NamedColor::Foreground as usize || x == NamedColor::BrightForeground as usize => {
            Some(theme.foreground)
        }
        x if x == NamedColor::Background as usize => Some(theme.background),
        x if x == NamedColor::Cursor as usize => Some(theme.cursor),
        x if x == NamedColor::DimForeground as usize => Some(dim_theme_color(theme.foreground)),
        _ => dim_ansi_theme_color(theme, index),
    }
}

fn dim_ansi_theme_color(theme: &scribe_common::theme::Theme, index: usize) -> Option<[f32; 4]> {
    use alacritty_terminal::vte::ansi::NamedColor;

    let base_index = match index {
        x if x == NamedColor::DimBlack as usize => 0,
        x if x == NamedColor::DimRed as usize => 1,
        x if x == NamedColor::DimGreen as usize => 2,
        x if x == NamedColor::DimYellow as usize => 3,
        x if x == NamedColor::DimBlue as usize => 4,
        x if x == NamedColor::DimMagenta as usize => 5,
        x if x == NamedColor::DimCyan as usize => 6,
        x if x == NamedColor::DimWhite as usize => 7,
        _ => return None,
    };

    theme.ansi_colors.get(base_index).copied().map(dim_theme_color)
}

fn dim_theme_color(color: [f32; 4]) -> [f32; 4] {
    [color[0] * 0.67, color[1] * 0.67, color[2] * 0.67, color[3]]
}

fn theme_color_to_rgb(color: [f32; 4]) -> alacritty_terminal::vte::ansi::Rgb {
    alacritty_terminal::vte::ansi::Rgb {
        r: scribe_common::theme::channel_to_u8(color[0]),
        g: scribe_common::theme::channel_to_u8(color[1]),
        b: scribe_common::theme::channel_to_u8(color[2]),
    }
}

/// The grid and cell size a text-area size query (`CSI 14 t`) is answered
/// from.
///
/// The cell size is the grid observer's, which only an applied resize sets
/// ([`resize_term`], an attach's included), in the step that also sets the
/// PTY's winsize, so the answer matches the pixel size `TIOCGWINSZ` reports. A
/// copy the reader kept from session start went stale at the first zoom, font
/// change or reattach from a client with different cells.
async fn current_window_size(state: &PtyReaderState) -> alacritty_terminal::event::WindowSize {
    let observed = state.handles.grid_observer.observation();
    let term_guard = state.handles.term.lock().await;
    let rows = term_guard.grid().screen_lines();
    let cols = term_guard.grid().columns();
    alacritty_terminal::event::WindowSize {
        num_lines: u16::try_from(rows).unwrap_or(u16::MAX),
        num_cols: u16::try_from(cols).unwrap_or(u16::MAX),
        cell_width: observed.cell_width_pixels.max(1),
        cell_height: observed.cell_height_pixels.max(1),
    }
}

/// How long the reader waits for an answer it has just queued before it goes
/// back to draining the PTY with the answer still on its way.
///
/// A PTY takes an answer at once unless the program has stopped reading its
/// input, so in practice the wait is over before it starts and the answer is
/// out before the reader looks at anything else, as it always was. When the
/// program is not reading, this is how long its output stands still, once per
/// backlog, where it used to stand still until the program read or died.
const PTY_REPLY_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Queue `reply` for the session's program and wait a bounded moment for the
/// queue to empty.
///
/// The wait ends early when the session is cancelled or a handoff asks the
/// reader to pause, and is skipped while an earlier wait on the same backlog
/// already ran out. Whatever is still queued afterwards is written from the
/// read loop (see [`PtyReplies`]).
async fn send_pty_reply(state: &mut PtyReaderState, reply: PtyReply) {
    state.replies.push(reply);
    // A handoff that stopped waiting for this reader may already have been
    // acknowledged, and then the PTY is the successor's to write to. The
    // answer stays queued; see `settle_then_park`.
    if state.handles.exit_gate.is_pause_wait_abandoned() {
        return;
    }
    let wait = tokio::time::sleep(PTY_REPLY_WAIT);
    tokio::pin!(wait);
    while state.replies.awaited() {
        tokio::select! {
            biased;
            () = state.cancel.cancelled() => return,
            () = state.replies.written() => {}
            () = state.pause.requested() => return,
            () = &mut wait => {
                state.replies.leave_behind();
                return;
            }
        }
    }
}

/// Update the `saw_title_change` / `saw_cwd_change` flags and keep
/// `last_proc_cwd` in sync with any OSC 7 events.
fn classify_event(
    event: &MetadataEvent,
    saw_title: &mut bool,
    saw_cwd: &mut bool,
    last_cwd: &mut Option<std::path::PathBuf>,
) {
    match event {
        MetadataEvent::TitleChanged(_) | MetadataEvent::IconTitleChanged(_) => *saw_title = true,
        MetadataEvent::CwdChanged(cwd) => {
            *saw_cwd = true;
            *last_cwd = Some(cwd.clone());
        }
        _ => {}
    }
}

fn process_cwd(child_pid: u32) -> Option<PathBuf> {
    if child_pid == 0 {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{child_pid}/cwd")).ok()
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos_proc::macos_proc_cwd(child_pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// A shell that changes its title but emits no OSC 7 can still report a cd.
async fn check_proc_cwd(state: &mut PtyReaderState) {
    let Some(cwd) = process_cwd(state.child_pid) else { return };
    if state.last_proc_cwd.as_ref() == Some(&cwd) {
        return;
    }
    state.last_proc_cwd = Some(cwd.clone());
    let event = MetadataEvent::CwdChanged(cwd);
    send_metadata_event(
        event,
        state.session_id,
        &state.handles.client_writer,
        MetadataRuntime {
            workspace_manager: &state.workspace_manager,
            live_sessions: &state.live_sessions,
            window_shares: &state.window_shares,
            git_ref_watcher: &state.git_ref_watcher,
        },
    )
    .await;
}

/// Maximum number of parent directories to traverse when searching for a
/// `.git/HEAD` file. Prevents unbounded walks on deep or unusual directory
/// trees where no git repository is ever found.
const GIT_WALK_DEPTH_LIMIT: usize = 50;

/// Detect the current git branch by walking up from `cwd` looking for `.git/HEAD`.
///
/// Returns `Some(branch_name)` if on a named branch, `Some(short_sha)` if in
/// detached HEAD state, or `None` if not inside a git repository.
/// Stops after `GIT_WALK_DEPTH_LIMIT` iterations to avoid walking all the
/// way to `/` on very deep directory trees.
pub fn detect_git_branch(cwd: &Path) -> Option<String> {
    let mut dir = cwd.to_path_buf();
    let mut depth = 0usize;
    loop {
        if depth >= GIT_WALK_DEPTH_LIMIT {
            return None;
        }
        depth += 1;

        let head = dir.join(".git/HEAD");
        if let Ok(content) = std::fs::read_to_string(&head) {
            return content
                .strip_prefix("ref: refs/heads/")
                .map(|b| b.trim().to_owned())
                .or_else(|| Some(content.trim().chars().take(8).collect()));
        }
        if !dir.pop() {
            return None;
        }
    }
}

/// How long a branch lookup waits for the `.git/HEAD` walk. The walk is a
/// handful of small reads and normally returns in well under a millisecond;
/// the bound is for a directory on a mount that no longer answers (a hard NFS
/// mount, an sshfs without keepalives), where `open` never returns.
const GIT_BRANCH_WALK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Walks that outlived [`GIT_BRANCH_WALK_TIMEOUT`], by the directory they
/// started in.
///
/// A timed-out walk cannot be cancelled: its thread stays parked in the kernel
/// on the blocking pool until the mount answers. Remembering it here keeps one
/// dead mount to one parked thread, because a lookup for a directory whose
/// walk is still parked answers "no branch" at once instead of starting
/// another, however often the session list is rebuilt. The entry is forgotten
/// once its walk returns, so a mount that recovers is walked again.
struct ParkedGitWalks(std::sync::Mutex<BTreeMap<PathBuf, tokio::task::JoinHandle<Option<String>>>>);

/// The process-wide set: a dead mount is dead for every session sitting in it.
static PARKED_GIT_WALKS: ParkedGitWalks = ParkedGitWalks::new();

impl ParkedGitWalks {
    const fn new() -> Self {
        Self(std::sync::Mutex::new(BTreeMap::new()))
    }

    /// Whether a walk of `cwd` is still parked. One that has since returned is
    /// forgotten, so the caller walks the directory afresh.
    fn is_parked(&self, cwd: &Path) -> bool {
        // The critical section is a map probe, so poisoning cannot occur in
        // practice; recover rather than propagate if it does.
        let mut walks = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let parked = walks.get(cwd).is_some_and(|walk| !walk.is_finished());
        if !parked {
            walks.remove(cwd);
        }
        parked
    }

    fn park(&self, cwd: &Path, walk: tokio::task::JoinHandle<Option<String>>) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(cwd.to_path_buf(), walk);
    }
}

/// [`detect_git_branch`] for async callers: off the Tokio workers and under
/// [`GIT_BRANCH_WALK_TIMEOUT`], so a directory that never answers costs the
/// caller the deadline once instead of a worker for good.
async fn detect_git_branch_bounded(cwd: &Path) -> Option<String> {
    bounded_git_walk(&PARKED_GIT_WALKS, cwd, GIT_BRANCH_WALK_TIMEOUT, detect_git_branch).await
}

/// Run `walk` for `cwd` on the blocking pool and wait at most `limit` for it.
/// A walk that misses the deadline is parked in `parked` and reported as "no
/// branch", as is every lookup of that directory until the walk returns.
async fn bounded_git_walk<F>(
    parked: &ParkedGitWalks,
    cwd: &Path,
    limit: std::time::Duration,
    walk: F,
) -> Option<String>
where
    F: FnOnce(&Path) -> Option<String> + Send + 'static,
{
    if parked.is_parked(cwd) {
        return None;
    }
    let dir = cwd.to_path_buf();
    let mut running = tokio::task::spawn_blocking(move || walk(&dir));
    match tokio::time::timeout(limit, &mut running).await {
        Ok(Ok(branch)) => branch,
        Ok(Err(error)) => {
            warn!(cwd = %cwd.display(), "git branch walk failed: {error}");
            None
        }
        Err(_) => {
            warn!(
                cwd = %cwd.display(),
                "git branch walk timed out; reporting no branch until the directory answers"
            );
            parked.park(cwd, running);
            None
        }
    }
}

/// How long a resolved branch stays usable for a directory the session is
/// still sitting in. A `ListSessions` read can arrive at any time and has no
/// invalidation signal of its own, so the TTL bounds how stale a branch
/// switched from outside Scribe (`git checkout` in another terminal) can be.
const GIT_BRANCH_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(5);

/// A branch resolution and the directory it was taken in.
struct CachedGitBranch {
    cwd: std::path::PathBuf,
    branch: Option<String>,
    resolved_at: std::time::Instant,
}

/// Per-session memo of the last [`detect_git_branch`] walk, keyed on the
/// directory it was taken in — a `(session, cwd)` key, since the cache lives
/// on the session.
///
/// A CWD report that survives [`record_cwd_report`] changes the key and is
/// therefore the invalidation signal; [`GIT_BRANCH_CACHE_TTL`] bounds staleness
/// for a session that never moves. Interior mutability so a resolved branch can
/// be stored back while holding only a read guard on the live-session registry;
/// no caller walks `.git/HEAD` with a registry guard held.
#[derive(Default)]
struct GitBranchCache(std::sync::Mutex<Option<CachedGitBranch>>);

/// Outcome of a [`GitBranchCache`] lookup. `Hit(None)` — "cached: this
/// directory is not in a repository" — is a real answer and must stay
/// distinguishable from a miss.
enum BranchLookup {
    Hit(Option<String>),
    Miss,
}

impl GitBranchCache {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<CachedGitBranch>> {
        // The critical section is a path compare and a clone, so poisoning
        // cannot occur in practice; recover rather than propagate if it does.
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The cached branch for `cwd`, or a miss when the entry names another
    /// directory, has expired, or was never taken.
    fn fresh(&self, cwd: &Path) -> BranchLookup {
        let entry = self.lock();
        match entry.as_ref() {
            Some(entry)
                if entry.cwd == cwd && entry.resolved_at.elapsed() < GIT_BRANCH_CACHE_TTL =>
            {
                BranchLookup::Hit(entry.branch.clone())
            }
            _ => BranchLookup::Miss,
        }
    }

    fn store(&self, cwd: &Path, branch: Option<String>) {
        *self.lock() = Some(CachedGitBranch {
            cwd: cwd.to_path_buf(),
            branch,
            resolved_at: std::time::Instant::now(),
        });
    }
}

/// Resolve a session's branch through its [`GitBranchCache`] without holding
/// the registry guard across the filesystem walk.
async fn resolve_session_git_branch(
    session_id: SessionId,
    cwd: &Path,
    live_sessions: &LiveSessionRegistry,
) -> Option<String> {
    let lookup = live_sessions
        .read()
        .await
        .get(&session_id)
        .map_or(BranchLookup::Miss, |s| s.git_branch_cache.fresh(cwd));
    if let BranchLookup::Hit(branch) = lookup {
        return branch;
    }
    let branch = detect_git_branch_bounded(cwd).await;
    if let Some(session) = live_sessions.read().await.get(&session_id) {
        session.git_branch_cache.store(cwd, branch.clone());
    }
    branch
}

/// Resolve the branch of every session whose [`GitBranchCache`] missed during
/// a `SessionList` build, off the registry and workspace-manager guards the
/// caller has already released.
///
/// Panes are independent sessions with independent memos, so a split window
/// sitting in one repository misses once per pane. The walk is therefore keyed
/// on the directory rather than the session: distinct directories cost one
/// `.git/HEAD` walk each, however many panes share them. Every pending session
/// is then fed its answer so the next read is a hit.
///
/// The walks run together through [`detect_git_branch_bounded`], so the reply
/// waits at most one [`GIT_BRANCH_WALK_TIMEOUT`] however many directories have
/// stopped answering, and a timed-out directory is cached as "no branch".
async fn resolve_pending_git_branches(
    pending: &[(SessionId, std::path::PathBuf)],
    live_sessions: &LiveSessionRegistry,
) -> HashMap<SessionId, Option<String>> {
    let distinct: Vec<&Path> =
        pending.iter().map(|(_, cwd)| cwd.as_path()).collect::<HashSet<_>>().into_iter().collect();
    let branches =
        futures_util::future::join_all(distinct.iter().map(|cwd| detect_git_branch_bounded(cwd)))
            .await;
    let by_cwd: HashMap<&Path, Option<String>> = distinct.into_iter().zip(branches).collect();

    let sessions = live_sessions.read().await;
    let mut resolved = HashMap::with_capacity(pending.len());
    for (session_id, cwd) in pending {
        let branch = by_cwd.get(cwd.as_path()).cloned().flatten();
        if let Some(session) = sessions.get(session_id) {
            session.git_branch_cache.store(cwd, branch.clone());
        }
        resolved.insert(*session_id, branch);
    }
    resolved
}

/// Carry forward optional `AiProcessState` metadata (`context`, `model`,
/// `tool`, `agent`, `conversation_id`) from the previously-stored live
/// session state when the incoming `AiStateChanged` left those fields as
/// `None`. State-only hooks emit `<Provider>State=<state>` without any
/// metadata, which would otherwise clobber the live `context=NN` last
/// set by the statusLine producer.
async fn merge_partial_ai_state(
    server_msg: &mut ServerMessage,
    session_id: SessionId,
    live_sessions: &LiveSessionRegistry,
) {
    let ServerMessage::AiStateChanged { ai_state, .. } = server_msg else {
        return;
    };
    let prev = live_sessions.read().await.get(&session_id).and_then(|s| s.meta.ai_state.clone());
    if let Some(prev) = prev {
        ai_state.merge_partial_from_previous(&prev);
    }
}

/// Apply a context-only refresh from a status-line / usage-poll producer.
///
/// The refresh patches `context` on the live `AiProcessState` for the
/// matching provider and re-broadcasts a full `AiStateChanged` so connected
/// clients see the new percentage without the producer ever asserting a
/// state of its own. Four drop conditions, all silent:
///
/// - The session has no live `ai_state` yet — nothing to patch. The first
///   real state event (Stop hook, `PreToolUse`, etc.) will establish state;
///   the next refresh will then take effect.
/// - The live state's provider differs from the refresh's provider. Cross-
///   provider context bleed (e.g. Codex's `CodexContext=NN` arriving while
///   the live state is Claude's) is rejected as a defensive guard.
/// - The session is gone (closed during the await race).
/// - The refresh repeats the percentage already on the live state. Status
///   lines poll on a timer and re-report the same fill for as long as the
///   context does not move, so the patch is a no-op and the frame would tell
///   every attached client nothing it does not already hold.
async fn send_ai_context_change(
    provider: AiProvider,
    context: u8,
    session_id: SessionId,
    client_writer: &ClientWriter,
    live_sessions: &LiveSessionRegistry,
) {
    let updated_state = {
        let mut sessions = live_sessions.write().await;
        let Some(session) = sessions.get_mut(&session_id) else {
            return;
        };
        let Some(ai_state) = session.meta.ai_state.as_mut() else {
            return;
        };
        if ai_state.provider != provider {
            return;
        }
        if ai_state.context == Some(context) {
            return;
        }
        ai_state.context = Some(context);
        ai_state.clone()
    };
    let server_msg = ServerMessage::AiStateChanged { session_id, ai_state: updated_state };
    send_to_client(client_writer, None, &server_msg);
}

/// Persist metadata from a `ServerMessage` into the live session registry.
async fn persist_session_metadata(
    server_msg: &ServerMessage,
    session_id: SessionId,
    live_sessions: &LiveSessionRegistry,
) {
    match server_msg {
        ServerMessage::TitleChanged { title, .. } => {
            update_live_session(session_id, live_sessions, |session| {
                session.meta.title = (!title.trim().is_empty()).then(|| title.clone());
            })
            .await;
        }
        ServerMessage::IconTitleChanged { title, .. } => {
            update_live_session(session_id, live_sessions, |session| {
                session.meta.icon_title = (!title.trim().is_empty()).then(|| title.clone());
            })
            .await;
        }
        ServerMessage::CodexTaskLabelChanged { task_label, .. }
            if !task_label.trim().is_empty() =>
        {
            update_live_session(session_id, live_sessions, |session| {
                session.meta.task_label = Some(task_label.clone());
            })
            .await;
        }
        ServerMessage::TaskLabelChanged { task_label, .. } if !task_label.trim().is_empty() => {
            update_live_session(session_id, live_sessions, |session| {
                session.meta.task_label = Some(task_label.clone());
            })
            .await;
        }
        ServerMessage::CodexTaskLabelCleared { .. } => {
            update_live_session(session_id, live_sessions, |session| {
                session.meta.task_label = None;
            })
            .await;
        }
        ServerMessage::TaskLabelCleared { .. } => {
            update_live_session(session_id, live_sessions, |session| {
                session.meta.task_label = None;
            })
            .await;
        }
        ServerMessage::SessionContextChanged { context, .. } => {
            update_live_session(session_id, live_sessions, |session| {
                session.meta.context = Some(context.clone());
            })
            .await;
        }
        ServerMessage::AiStateChanged { ai_state, .. } => {
            let at = std::time::SystemTime::now();
            update_live_session(session_id, live_sessions, |session| {
                retain_ai_state(session, ai_state, at);
            })
            .await;
        }
        ServerMessage::AiStateCleared { .. } => {
            update_live_session(session_id, live_sessions, |session| {
                session.meta.ai_state = None;
                session.meta.ai_provider_hint = None;
                session.meta.task_label = None;
                // Same boundary the client's `AiChrome::forget` uses: the
                // provider exiting must take the prompt bar with it, or the
                // next client to attach paints a bar for a dead conversation.
                session.meta.prompt_state = None;
            })
            .await;
        }
        ServerMessage::PromptReceived { text, .. } => {
            update_live_session(session_id, live_sessions, |session| {
                session
                    .meta
                    .prompt_state
                    .get_or_insert_with(Default::default)
                    .record_prompt(text, std::time::SystemTime::now());
            })
            .await;
        }
        _ => {}
    }
}

/// Fold one `AiStateChanged` onto the chrome a session retains for the next
/// client to attach.
///
/// A state edge naming a *different* conversation retires the previous one's
/// prompt history, the same edge the client's `AiChrome::note_conversation`
/// folds. Without the server half, the next `SessionList` — or a snapshot
/// written after the switch — repaints the retired conversation's rows and
/// resumes its count from where the dead conversation left off.
fn retain_ai_state(
    session: &mut LiveSession,
    ai_state: &scribe_common::ai_state::AiProcessState,
    at: std::time::SystemTime,
) {
    if session.meta.ai_state.as_ref().is_some_and(|prev| ai_state.switched_conversation_from(prev))
    {
        session.meta.prompt_state = None;
    }
    if let Some(prompts) = session.meta.prompt_state.as_mut() {
        prompts.note_prompt_progress(&ai_state.state, at);
    }
    session.ai_state_revision = session.ai_state_revision.wrapping_add(1);
    session.meta.ai_state = Some(ai_state.clone());
}

async fn update_live_session(
    session_id: SessionId,
    live_sessions: &LiveSessionRegistry,
    update: impl FnOnce(&mut LiveSession),
) {
    if let Some(session) = live_sessions.write().await.get_mut(&session_id) {
        update(session);
    }
}

/// Record a CWD report and answer whether it differs from the previous one.
///
/// Shells emit OSC 7 from their prompt hook, so a session that never leaves
/// its directory still reports the same path on every command. Everything
/// downstream of this check — the registry write, the `CwdChanged` and
/// `GitBranch` frames, the `.git/HEAD` walk, the workspace-manager write
/// lock — is waste for such a repeat, and a report that does get through is
/// the invalidation signal for anything caching per-CWD state.
fn record_cwd_report(session: &mut LiveSession, cwd: &Path) -> bool {
    if session.meta.cwd_source == CwdSource::Report && session.meta.cwd.as_deref() == Some(cwd) {
        return false;
    }
    session.meta.cwd = Some(cwd.to_path_buf());
    session.meta.cwd_source = CwdSource::Report;
    true
}

/// A dormant tab still belongs to a window. Deliver its directory without installing
/// a terminal sink; attached participants already get the frame through attach buffering.
async fn publish_cwd_report(
    session_id: SessionId,
    cwd: &Path,
    client_writer: &ClientWriter,
    runtime: MetadataRuntime<'_>,
) -> bool {
    let changed_window = {
        let mut sessions = runtime.live_sessions.write().await;
        if sessions.get_mut(&session_id).is_some_and(|s| !record_cwd_report(s, cwd)) {
            return false;
        }
        let shares = runtime.window_shares.read().await;
        let mut wm = runtime.workspace_manager.write().await;
        let named = wm.on_cwd_changed(session_id, cwd);
        let window = wm.window_for_session(session_id);
        let message = ServerMessage::CwdChanged { session_id, cwd: cwd.to_owned() };
        let mut sinks = lock_sinks(client_writer);
        sinks.fan_out(None, &message);
        if let Some(name) = &named {
            sinks.fan_out(None, name);
        }
        let participants =
            window.and_then(|id| shares.get(&id)).into_iter().flat_map(|s| s.participants.values());
        for participant in participants {
            let Some(queue) = &participant.cwd_queue else { continue };
            if sinks.contains(&participant.writer) {
                continue;
            }
            queue.enqueue(&message);
            if let Some(name) = &named {
                queue.enqueue(name);
            }
        }
        named.and(window)
    };
    if let Some(window) = changed_window {
        ci_replay::refresh(runtime.workspace_manager, runtime.window_shares, window).await;
    }
    true
}

/// Bring Git ref watching into line with the reloaded setting and say whether
/// that changed anything. Switching it off stops the watcher's worker and
/// waits for it, for a bounded time, and the worker may be inside a `git`
/// subprocess: that wait belongs on the blocking pool, and never under the
/// live-session registry, where it would hold up every session being created
/// or closed.
async fn switch_git_ref_watching(
    git_ref_watcher: &Arc<GitRefWatcherControl>,
    enabled: bool,
) -> bool {
    let git_ref_watcher = Arc::clone(git_ref_watcher);
    tokio::task::spawn_blocking(move || git_ref_watcher.set_enabled(enabled)).await.unwrap_or_else(
        |error| {
            warn!(%error, "switching Git ref watching did not finish");
            false
        },
    )
}

/// Hand an observed session CWD to Git without blocking a Tokio worker.
///
/// This runs on a PTY reader for every directory change, so the gate is the
/// lock-free setting rather than the watcher's own mutex. The two differ only
/// when the watcher could not start, and then `watch_cwd` declines on the
/// blocking pool.
fn observe_git_repository(git_ref_watcher: &Arc<GitRefWatcherControl>, cwd: &Path) {
    if !crate::github_ci::github_ci_enabled() {
        return;
    }
    let git_ref_watcher = Arc::clone(git_ref_watcher);
    let cwd = cwd.to_path_buf();
    tokio::task::spawn_blocking(move || {
        if let Err(error) = git_ref_watcher.watch_cwd(&cwd) {
            debug!(%error, cwd = %cwd.display(), "Git repository watch skipped");
        }
    });
}

/// Convert a `MetadataEvent` to a `ServerMessage` and send it.
/// For `CwdChanged`, also notifies the workspace manager and sends git branch.
/// Workspace naming always runs (even when detached) so names are ready on
/// reconnect. Directory and workspace-name changes also reach the window's unattached participants.
///
/// A `CwdChanged` repeating the session's last reported directory is dropped
/// by [`record_cwd_report`] before any of that work happens.
///
/// Exposed publicly so `hook_ingress` can feed the same pipeline.
pub async fn send_metadata_event(
    event: MetadataEvent,
    session_id: SessionId,
    client_writer: &ClientWriter,
    runtime: MetadataRuntime<'_>,
) {
    let MetadataRuntime { live_sessions, window_shares, git_ref_watcher, .. } = runtime;
    // Context-only refreshes patch the existing live state instead of
    // creating a new `AiStateChanged`. They never carry a state value, so
    // they cannot synthesize one — when no live state has been established
    // yet, the event is dropped silently.
    if let MetadataEvent::AiContextChanged { provider, context } = event {
        send_ai_context_change(provider, context, session_id, client_writer, live_sessions).await;
        return;
    }

    // PromptStart from shell integration after the AI tool exits means the
    // pane is back at a plain shell prompt. `update_ai_provider_state`
    // already drops the server-side ai_provider on this signal (see the
    // ai_provider lifecycle comment), but without an accompanying
    // ServerMessage the client keeps its prompt bar, notification tracker,
    // and cold-restart launch binding pointing at a dead AI tool. Capture
    // the transition before persistence so the follow-up emission below
    // brings the client view in line with the server's interpretation. Prompt
    // history and the provider hint count too: a keystroke may have dismissed
    // the visible attention state just before the shell prompt returns.
    let synthesize_ai_cleared =
        matches!(&event, MetadataEvent::PromptMark { kind: PromptMarkKind::PromptStart, .. })
            && live_sessions.read().await.get(&session_id).is_some_and(|s| {
                s.meta.ai_state.is_some()
                    || s.meta.ai_provider_hint.is_some()
                    || s.meta.prompt_state.is_some()
            });

    let Some((mut server_msg, cwd_for_workspace)) = convert_metadata_event(event, session_id)
    else {
        return;
    };

    if let Some(cwd) = cwd_for_workspace {
        if !publish_cwd_report(session_id, &cwd, client_writer, runtime).await {
            return;
        }
        observe_git_repository(git_ref_watcher, &cwd);
        // Send git branch information for the new CWD. A detached session has
        // no sink to render the branch, so the walk is pure waste — the
        // `SessionList` reply that precedes the next attach resolves it.
        let attached = !lock_sinks(client_writer).is_empty();
        if attached {
            let branch = resolve_session_git_branch(session_id, &cwd, live_sessions).await;
            let git_msg = ServerMessage::GitBranch { session_id, branch };
            send_to_client(client_writer, None, &git_msg);
        }
        return;
    }

    merge_partial_ai_state(&mut server_msg, session_id, live_sessions).await;
    let clears_focused_issue = matches!(&server_msg, ServerMessage::AiStateCleared { .. });
    persist_session_metadata(&server_msg, session_id, live_sessions).await;
    send_to_client(client_writer, None, &server_msg);
    if clears_focused_issue {
        set_focused_issue(session_id, None, live_sessions, window_shares).await;
    }

    if synthesize_ai_cleared {
        let clear_msg = ServerMessage::AiStateCleared { session_id };
        persist_session_metadata(&clear_msg, session_id, live_sessions).await;
        send_to_client(client_writer, None, &clear_msg);
        set_focused_issue(session_id, None, live_sessions, window_shares).await;
    }
}

/// Convert a `MetadataEvent` to a `ServerMessage` and an optional CWD.
/// Returns `None` for server-internal events that have no client-facing
/// `ServerMessage` (e.g. `AiProviderArmed`). The inner second tuple element
/// is `Some(cwd)` only for `CwdChanged` events, which also need workspace
/// naming and git-branch updates.
fn convert_metadata_event(
    event: MetadataEvent,
    session_id: SessionId,
) -> Option<(ServerMessage, Option<std::path::PathBuf>)> {
    match event {
        MetadataEvent::CwdChanged(cwd) => {
            let msg = ServerMessage::CwdChanged { session_id, cwd: cwd.clone() };
            Some((msg, Some(cwd)))
        }
        MetadataEvent::SessionContextChanged(context) => {
            Some((ServerMessage::SessionContextChanged { session_id, context }, None))
        }
        MetadataEvent::TitleChanged(title) => {
            Some((ServerMessage::TitleChanged { session_id, title }, None))
        }
        MetadataEvent::IconTitleChanged(title) => {
            Some((ServerMessage::IconTitleChanged { session_id, title }, None))
        }
        // Codex labels keep the wire spelling they had before labels carried
        // a provider, which is the one clients read for Codex.
        MetadataEvent::TaskLabelChanged { provider: AiProvider::CodexCode, label } => {
            Some((ServerMessage::CodexTaskLabelChanged { session_id, task_label: label }, None))
        }
        MetadataEvent::TaskLabelChanged { provider, label } => Some((
            ServerMessage::TaskLabelChanged { session_id, provider, task_label: label },
            None,
        )),
        MetadataEvent::TaskLabelCleared { provider: AiProvider::CodexCode } => {
            Some((ServerMessage::CodexTaskLabelCleared { session_id }, None))
        }
        MetadataEvent::TaskLabelCleared { provider } => {
            Some((ServerMessage::TaskLabelCleared { session_id, provider }, None))
        }
        MetadataEvent::AiStateChanged(ai_state) => {
            Some((ServerMessage::AiStateChanged { session_id, ai_state }, None))
        }
        MetadataEvent::AiStateCleared => Some((ServerMessage::AiStateCleared { session_id }, None)),
        // Neither variant has a direct client-facing `ServerMessage`.
        // `AiProviderArmed` is a server-internal pre-arm signal handled inside
        // `update_ai_provider_state`; `handle_session_event` short-circuits
        // before reaching here, so this arm is purely defensive.
        // `AiContextChanged` is patched onto the live `AiProcessState` and
        // re-broadcast as `AiStateChanged` directly from `send_metadata_event`.
        MetadataEvent::AiProviderArmed { .. } | MetadataEvent::AiContextChanged { .. } => None,
        MetadataEvent::Bell => Some((ServerMessage::Bell { session_id }, None)),
        MetadataEvent::PromptMark { kind, click_events, exit_code } => {
            Some((ServerMessage::PromptMark { session_id, kind, click_events, exit_code }, None))
        }
        MetadataEvent::PromptReceived { provider, text } => {
            Some((ServerMessage::PromptReceived { session_id, provider, text }, None))
        }
    }
}

// ── Handoff helpers ──────────────────────────────────────────────

/// Create a new, empty live session registry.
pub fn new_live_session_registry() -> LiveSessionRegistry {
    Arc::new(RwLock::new(HashMap::new()))
}

/// Create a new empty `WindowShares` registry (feature 015 T006). Replaces the
/// pre-015 `new_connected_clients` / `new_window_clipboard_gating` /
/// `new_window_controllers` constructors.
pub fn new_window_shares() -> WindowShares {
    Arc::new(RwLock::new(HashMap::new()))
}

/// One session's handoff record plus the lock handles that finish it off the
/// registry guard: its `Term`, image seam, and resize fd.
type StagedHandoffSession = (
    HandoffSession,
    Arc<Mutex<alacritty_terminal::Term<scribe_pty::event_listener::ScribeEventListener>>>,
    SessionImageState,
    Arc<OwnedFd>,
);

impl LiveSession {
    /// Copy this session's sync metadata and clone its lock handles, so the
    /// handoff walk can await the Term and image-seam locks with the registry
    /// guard already released.
    fn stage_for_handoff(&self, session_id: SessionId) -> StagedHandoffSession {
        let handoff = self.meta.to_handoff(HandoffIdentity {
            session_id,
            workspace_id: self.workspace_id,
            child_pid: self.child_pid,
            child_identity: self.child_identity,
            env_window_id: self.env_window_id,
            env_envelope_id: self.env_envelope_id.clone(),
        });
        (
            handoff,
            Arc::clone(&self.handles.term),
            Arc::clone(&self.handles.terminal_images),
            Arc::clone(&self.handles.resize_fd),
        )
    }
}

/// Serialise all live sessions for a hot-reload handoff.
///
/// Returns `(sessions, fds)` where the fds are in the same order as the
/// session vec. The caller must send these fds via `SCM_RIGHTS`.
pub async fn serialize_live_for_handoff(
    live_sessions: &LiveSessionRegistry,
) -> (Vec<HandoffSession>, Vec<Arc<OwnedFd>>) {
    serialize_live_sessions(live_sessions, None).await
}

/// [`serialize_live_for_handoff`] for the handoff itself: every session that
/// goes into the payload is covered by `readers` before it is snapshotted.
///
/// [`pause_pty_readers_for_handoff`] read the registry once, earlier, and a
/// session created since then has a reader nobody paused. The set serialized
/// here and the set paused must be the same set, so the gates are taken under
/// the very guard that stages the sessions and the pause is extended to any
/// it does not hold, waiting at most `timeout` for those readers to park.
pub async fn serialize_paused_live_for_handoff(
    live_sessions: &LiveSessionRegistry,
    readers: &mut ReaderPause,
    timeout: std::time::Duration,
) -> (Vec<HandoffSession>, Vec<Arc<OwnedFd>>) {
    serialize_live_sessions(live_sessions, Some((readers, timeout))).await
}

async fn serialize_live_sessions(
    live_sessions: &LiveSessionRegistry,
    cover: Option<(&mut ReaderPause, std::time::Duration)>,
) -> (Vec<HandoffSession>, Vec<Arc<OwnedFd>>) {
    // Copy the sync metadata and clone the per-session lock handles under the
    // registry guard, then release it: the Term and image-seam locks below are
    // awaited, and the registry must never be held across an `.await` (see
    // [`LiveSessionRegistry`]), or every attach/create/close stalls for the
    // whole snapshot walk.
    let (staged, gates): (Vec<StagedHandoffSession>, Vec<Arc<SessionExitGate>>) = {
        let sessions = live_sessions.read().await;
        sessions
            .iter()
            .map(|(&id, live)| (live.stage_for_handoff(id), Arc::clone(&live.handles.exit_gate)))
            .unzip()
    };
    if let Some((readers, timeout)) = cover {
        let (added, unparked) = readers.cover(gates, timeout).await;
        if added > 0 {
            warn!(
                added,
                unparked,
                "sessions appeared after the handoff pause went out; paused them before the snapshot"
            );
        }
    }
    let mut handoff_sessions = Vec::with_capacity(staged.len());
    let mut fds = Vec::with_capacity(staged.len());
    // One export per payload, so the shared image-byte ceiling is charged
    // across every session rather than per session. With the master switch off
    // nothing is exported and the payload stays v6, which is what makes a
    // rollback to a pre-image server a config change instead of a cold restart.
    let mut images =
        crate::terminal_image_handoff::HandoffImageExport::new(images_master_enabled());

    for (mut handoff, term, terminal_images, resize_fd) in staged {
        let session_id = handoff.session_id;
        let term = term.lock().await;
        let snapshot = snapshot_term(&term);
        handoff.cols = u16::try_from(term.grid().columns()).unwrap_or(u16::MAX);
        handoff.rows = u16::try_from(term.grid().screen_lines()).unwrap_or(u16::MAX);
        drop(term);

        // Encode as a v5 replay (compressed ANSI). If encoding fails, log and
        // leave session_replay None — the receiver then restores this session
        // with a blank screen; its shell and PTY still carry over.
        handoff.session_replay = match scribe_common::screen_replay::build_session_replay(&snapshot)
        {
            Ok(replay) => Some(replay),
            Err(e) => {
                tracing::warn!(%session_id, "build_session_replay failed: {e}");
                None
            }
        };

        let has_ai_state = handoff.ai_state.is_some();
        tracing::debug!(%session_id, has_ai_state, "serializing live session for handoff");

        // A handoff parks this session's reader before it calls in here (see
        // `pause_pty_readers_for_handoff`), so the seam is quiescent and the
        // export matches the Term snapshot above. The crash-recovery dump
        // shares this collector with the readers live: there the lock only
        // keeps the export whole, and the reader may commit a chunk between
        // the snapshot and this export.
        let seam = terminal_images.lock().await;
        handoff.image_state =
            images.session(seam.session(), &mut |definition| seam.canonical_rgba(definition));
        drop(seam);

        handoff_sessions.push(handoff);
        fds.push(resize_fd);
    }

    let counters = images.counters();
    if counters.sessions > 0 {
        info!(
            sessions = counters.sessions,
            definitions = counters.definitions,
            placements = counters.placements,
            chunks = counters.chunks,
            rgba_bytes = counters.total_rgba_bytes,
            dropped_scenes = counters.dropped_scenes,
            partial_framers = counters.partial_framers,
            pending_transfers = counters.pending_transfers,
            "exported terminal image state for handoff"
        );
    }

    (handoff_sessions, fds)
}

/// Defuse all Pty objects so the old server's exit does not send `SIGHUP` to
/// child processes. Call after a successful handoff, before shutdown.
///
/// `alacritty_terminal::tty::Pty::drop()` explicitly calls
/// `kill(child_pid, SIGHUP)`. Since the new server already holds the PTY
/// master fds (via `SCM_RIGHTS`), the children must stay alive.
/// `std::mem::forget` prevents the `Drop` impl from running.
/// Move all sessions from the `SessionManager` into the live registry and
/// start their PTY reader tasks in detached mode (no client writer).
///
/// Called at the start of `run_server_loop` so that sessions restored from a
/// hot-reload handoff are available for `ListSessions` / `AttachSessions`
/// before any client connects. For a normal (non-upgrade) startup this is a
/// no-op because the `SessionManager` starts empty.
pub async fn activate_pending_sessions(
    session_manager: &SessionManager,
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    live_sessions: &LiveSessionRegistry,
    window_shares: &WindowShares,
    git_ref_watcher: &Arc<GitRefWatcherControl>,
) {
    let pending = session_manager.pending_session_ids().await;

    for (session_id, workspace_id) in pending {
        if let Some(session) = session_manager.take_session(session_id).await {
            // Look up the handoff-restored membership owner. A preserved
            // `env_window_id` on the session remains authoritative for env
            // cleanup; this value is the backward-compatible fallback for
            // payloads that predate those handoff fields.
            let window_id = {
                let mut wm = workspace_manager.write().await;
                wm.seed_session_project(session_id, session.meta.cwd.as_deref());
                wm.window_for_session(session_id).unwrap_or_else(WindowId::new)
            };
            // Boxed for the same future-size budget as `handle_create_session`'s
            // call: `start_session` assembles the whole `LiveSession` on its
            // frame, and this loop's future rides inside every startup path.
            Box::pin(start_session(
                StartSessionIds { session: session_id, workspace: workspace_id, window: window_id },
                session,
                None,
                SessionRuntimeContext {
                    workspace_manager,
                    live_sessions,
                    git_ref_watcher,
                    window_shares,
                    session_manager,
                },
            ))
            .await;
            info!(%session_id, "activated restored session (detached)");
        }
    }
}

/// Stop every PTY reader before the process exits (spec 017 US1-3).
///
/// Shutdown was otherwise the one exit path that abandoned tasks parked on a
/// PTY read, so it runs the same cancel-then-bounded-join the close handlers
/// use. It publishes nothing: each gate's exit CAS is claimed up front, so the
/// funnel a cancelled reader reaches finds it taken and returns without
/// emitting `SessionExited` or re-entering the registry. There is no socket
/// left to notify by then, and the children stay with the `PtyGuard`s still
/// parked on their sessions, whose `Drop` hangs them up off-worker as the
/// registry unwinds — the pre-existing shutdown behaviour, unchanged.
///
/// Never call this on the handoff path; see [`defuse_for_handoff`].
///
/// A reader a failed or abandoned handoff left parked is stopped the same
/// way: cancellation wins over the pause.
pub async fn shutdown_pty_readers(live_sessions: &LiveSessionRegistry) {
    // Snapshot under a read guard and drop it before joining: a reader that
    // claimed the funnel first is still entitled to the registry write lock on
    // its way out, and the join must not be holding anything when it takes it.
    let gates: Vec<(SessionId, Arc<SessionExitGate>)> = {
        let sessions = live_sessions.read().await;
        sessions
            .iter()
            .map(|(&sid, session)| (sid, Arc::clone(&session.handles.exit_gate)))
            .collect()
    };
    if gates.is_empty() {
        return;
    }
    info!(count = gates.len(), "stopping PTY readers for shutdown");
    for (_, gate) in &gates {
        let _claimed = gate.claim_exit();
        gate.cancel();
    }
    // One deadline for the whole set, as in `CloseWindow`: every reader was
    // cancelled above, so they wind down in parallel and shutdown is bounded
    // once rather than once per session.
    let deadline = join_deadline();
    for (session_id, gate) in &gates {
        join_reader_bounded(*session_id, gate, deadline).await;
    }
}

/// How long a handoff waits for the PTY readers to park before it snapshots
/// regardless.
///
/// A reader acknowledges once it has settled, at most [`PAUSE_SETTLE_MAX`]
/// after its current chunk, so this only bites when one is wedged somewhere
/// the pause cannot reach. Proceeding there costs that one
/// session the output it reads after its snapshot — the behaviour every
/// session had before the pause existed — which beats stalling the upgrade.
pub const READER_PAUSE_TIMEOUT: std::time::Duration = READER_JOIN_TIMEOUT;

/// Park every PTY reader ahead of a handoff snapshot.
///
/// The master fds the handoff passes share one open file description with the
/// ones this process keeps, so a byte this process reads after a session's
/// snapshot never reaches the successor's Term. Call this before
/// [`serialize_paused_live_for_handoff`], pass it the returned
/// [`ReaderPause`], and hold that until the handoff's outcome is known:
/// dropping it resumes every reader, and only `commit` — after the
/// successor's ACK — leaves them parked.
///
/// This first pass parks the bulk of the readers in parallel before the
/// snapshot holds any lock; the snapshot itself then covers whatever session
/// was created in between.
///
/// The wait is bounded by `timeout`. Readers that had not parked by then are
/// logged and the handoff proceeds without them.
///
/// The crash-recovery dump must not call this: its readers stay live.
pub async fn pause_pty_readers_for_handoff(
    live_sessions: &LiveSessionRegistry,
    timeout: std::time::Duration,
) -> ReaderPause {
    // Clone the gates out and release the registry before waiting: a reader
    // finishing its chunk may need the registry on the way to its park.
    let gates: Vec<Arc<SessionExitGate>> = {
        let sessions = live_sessions.read().await;
        sessions.values().map(|session| Arc::clone(&session.handles.exit_gate)).collect()
    };
    let pause = ReaderPause::request(gates);
    let unparked = pause.wait_parked(timeout).await;
    if unparked == 0 {
        debug!(readers = pause.len(), "PTY readers parked for handoff");
    } else {
        warn!(
            unparked,
            readers = pause.len(),
            bound_ms = timeout.as_millis(),
            "PTY readers did not all park for handoff — snapshotting anyway"
        );
    }
    pause
}

/// Hand every live child to the incoming server on hot-reload.
///
/// Deliberately outside the close protocol in [`crate::session_exit`]: these
/// sessions are not ending. Cancelling their readers would drive the exit
/// funnel and publish `SessionExited` for panes the new server is about to
/// keep serving, so [`shutdown_pty_readers`] must not run on this path either.
/// The readers were parked by [`pause_pty_readers_for_handoff`] before the
/// snapshot and stay parked: they die with the process, having read nothing
/// the successor did not get, while the master fds live on in the new one.
pub async fn defuse_for_handoff(live_sessions: &LiveSessionRegistry) {
    let mut sessions = live_sessions.write().await;
    for (&session_id, session) in sessions.iter_mut() {
        if let Some(pty) = session.take_pty() {
            // `defuse` leaks the inner `Pty` through `ManuallyDrop`, so
            // `Pty::drop` never runs and the child keeps living under the new
            // server, which already holds the master fd.
            pty.defuse();
            info!(%session_id, "defused Pty to prevent SIGHUP on exit");
        }
    }
}

/// Spawn the long-running env-status broadcaster (T036).
///
/// Subscribes to the [`crate::env_store::EnvStoreState`]'s status-transition
/// broadcast channel and, for each `(session_id, internal_state)` tick,
/// looks up the owning session's [`ClientWriter`] from `live_sessions` and
/// sends `ServerMessage::EnvStatus` to the client. Mirrors the fail-open
/// pattern used by [`crate::hook_ingress::handle`]: a missing live-session
/// entry (session closed between transition and forward) is logged at
/// debug and the event is dropped.
///
/// The task ends only when the broadcast sender is dropped (i.e. the
/// `EnvStoreState` itself goes away on server shutdown). `Lagged` errors
/// are also logged at debug and recovery continues — the current status is
/// always retrievable via [`crate::env_store::EnvStoreState::get_status`],
/// so a missed broadcast is informational only.
pub fn spawn_env_status_forwarder(
    env_store: &Arc<crate::env_store::EnvStoreState>,
    live_sessions: LiveSessionRegistry,
) {
    let mut rx = env_store.subscribe_status();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok((session_id, internal_state)) => {
                    forward_env_status(&live_sessions, session_id, internal_state).await;
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    // Subscriber fell behind by more than the channel
                    // capacity. The current status is recoverable via
                    // `EnvStoreState::get_status`; we just log and resume.
                    debug!(
                        target: "scribe_server::ipc_server",
                        skipped,
                        "env-status forwarder lagged; resuming"
                    );
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    // All senders dropped — the env-store is gone. Server
                    // is shutting down; exit cleanly.
                    debug!(
                        target: "scribe_server::ipc_server",
                        "env-status broadcast closed; forwarder exiting"
                    );
                    return;
                }
            }
        }
    });
}

/// Helper for the env-status forwarder loop: resolves the session's client
/// writer and forwards one transition. Extracted from
/// [`spawn_env_status_forwarder`] to flatten the loop body and keep block
/// nesting under Clippy's `excessive_nesting` threshold.
async fn forward_env_status(
    live_sessions: &LiveSessionRegistry,
    session_id: SessionId,
    internal_state: crate::env_store::EnvStatusState,
) {
    let client_writer = {
        let sessions = live_sessions.read().await;
        sessions.get(&session_id).map(|s| Arc::clone(&s.handles.client_writer))
    };
    let Some(client_writer) = client_writer else {
        // Session closed between the persist task's transition emit and
        // our forward — drop silently. Mirrors `hook_ingress::handle`'s
        // contract.
        debug!(
            target: "scribe_server::ipc_server",
            ?session_id,
            "EnvStatus transition for unknown session — dropped"
        );
        return;
    };

    let msg = ServerMessage::EnvStatus { session_id, state: env_status_to_wire(&internal_state) };
    send_to_client(&client_writer, None, &msg);
    debug!(
        target: "scribe_server::ipc_server",
        ?session_id,
        ?internal_state,
        "forwarded EnvStatus transition to client"
    );
}

/// Spawn the agent prompt-dismissal forwarder (spec 027).
///
/// The policy engine withdraws a prompt on timeout, on policy refresh, and when
/// its last requester goes away, but holds no writer references. This task
/// takes its withdrawal stream and broadcasts one
/// [`ServerMessage::AgentPromptDismiss`] to every capable local window, so the
/// window that actually rendered the dialog closes it without a decision.
/// Broadcasting avoids tracking which window that was; a client ignores a
/// prompt id it never showed. The task ends when the `agent_api` state — the
/// sender side — is dropped at server shutdown.
pub fn spawn_agent_prompt_dismiss_forwarder(server: &IpcServerState) {
    let Some(mut dismissals) = server.agent_api.take_prompt_dismissals() else {
        return;
    };
    let window_shares = Arc::clone(&server.window_shares);
    tokio::spawn(async move {
        while let Some(prompt_id) = dismissals.recv().await {
            forward_agent_prompt_dismiss(&window_shares, prompt_id).await;
        }
    });
}

/// Helper for the dismissal forwarder loop: sends one withdrawal to every
/// owning-machine client that advertised `agent_api`.
async fn forward_agent_prompt_dismiss(
    window_shares: &WindowShares,
    prompt_id: scribe_common::protocol::PromptId,
) {
    let writers = window_shares
        .read()
        .await
        .values()
        .filter_map(WindowShare::local_agent_api_writer)
        .collect::<Vec<_>>();
    let msg = ServerMessage::AgentPromptDismiss { prompt_id };
    for writer in writers {
        send_message(&writer, &msg).await;
    }
}

/// Spawn the agent-activity indicator forwarder (spec 027).
///
/// Consumes the [`crate::agent_api::activity::AgentActivityTracker`]'s
/// transition stream taken from the server's `agent_api` state and sends each
/// one as [`ServerMessage::AgentActivity`] to the owning window's
/// participants — capability-filtered, so a client that never advertised
/// `agent_api` in `Hello` receives nothing. The task ends when the tracker's
/// sender side (the `agent_api` state) is dropped at server shutdown.
pub fn spawn_agent_activity_forwarder(server: &IpcServerState) {
    let Some(mut transitions) = server.agent_api.take_activity_transitions() else {
        return;
    };
    let workspace_manager = Arc::clone(&server.workspace_manager);
    let window_shares = Arc::clone(&server.window_shares);
    tokio::spawn(async move {
        while let Some((session_id, active)) = transitions.recv().await {
            forward_agent_activity(&workspace_manager, &window_shares, session_id, active).await;
        }
    });
}

/// Tell a window which of its sessions an agent is acting on right now.
///
/// A connection asks for its session list once, when it starts or
/// reconnects, and it starts from no indicators at all. The tracker only
/// speaks on an edge, so without this a still-active agent stayed invisible
/// in a reconnected window until its lease ended and another began.
/// Replaying the active edge goes through the same forwarder as the live
/// ones, after the list this follows: capability-filtered, and harmless to a
/// participant that already shows it.
async fn replay_agent_activity(server: &IpcServerState, window_id: WindowId) {
    let sessions = server.workspace_manager.read().await.sessions_for_window(window_id);
    server.agent_api.activity().rebroadcast_active(&sessions);
}

/// Helper for the agent-activity forwarder loop: resolves the session's
/// window and sends one transition to its `agent_api`-capable participants.
async fn forward_agent_activity(
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    window_shares: &WindowShares,
    session_id: SessionId,
    active: bool,
) {
    let window_id = workspace_manager.read().await.window_for_session(session_id);
    let Some(window_id) = window_id else {
        // Session closed between the lease transition and our forward — drop
        // silently, mirroring `forward_env_status`.
        debug!(
            target: "scribe_server::ipc_server",
            ?session_id,
            "AgentActivity transition for unknown session — dropped"
        );
        return;
    };
    let msg = ServerMessage::AgentActivity { session_id, active };
    send_agent_api_message(window_shares, window_id, &msg).await;
}

/// Convert the server-internal [`crate::env_store::EnvStatusState`] to its
/// wire-protocol counterpart for emission on
/// [`ServerMessage::EnvStatus`]. Kept as a free function so the `env_store`
/// module stays free of `scribe_common::protocol` imports.
fn env_status_to_wire(
    s: &crate::env_store::EnvStatusState,
) -> scribe_common::protocol::EnvStatusState {
    use scribe_common::protocol::EnvStatusState as Wire;
    match s {
        crate::env_store::EnvStatusState::Active => Wire::Active,
        crate::env_store::EnvStatusState::Degraded { reason } => {
            Wire::Degraded { reason: reason.clone() }
        }
    }
}

/// The known windows in a stable order, so every decision taken over them is
/// reproducible.
///
/// `windows_with_sessions` is a `HashSet`, and walking it directly made both
/// the adoption pick and the spawn fan-out depend on hash iteration order —
/// the same class of bug the window session list had. An unnamed `Hello` (a
/// client that found no claimable snapshot) then adopted an arbitrary window,
/// differently on every process, so nothing downstream could line up with the
/// window it landed on.
fn windows_in_stable_order(windows_with_sessions: &HashSet<WindowId>) -> Vec<WindowId> {
    let mut ordered: Vec<WindowId> = windows_with_sessions.iter().copied().collect();
    ordered.sort_unstable_by_key(|wid| wid.to_full_string());
    ordered
}

/// Decide which `WindowId` to assign to a connecting client, and which
/// other unconnected windows should be spawned as separate processes.
///
/// When `hello_window_id` is `Some`, the client already knows its ID
/// (e.g. it was launched with `--window-id`) and may claim it only if no
/// current client owns that window. When `None`, this is a fresh launch — if
/// there are unconnected windows with sessions (restart scenario), the client
/// adopts one instead of creating a new ID, in
/// [`windows_in_stable_order`].
fn resolve_window_assignment<V>(
    hello_window_id: Option<WindowId>,
    windows_with_sessions: &HashSet<WindowId>,
    connected: &HashMap<WindowId, V>,
) -> (WindowId, Vec<WindowId>) {
    let ordered = windows_in_stable_order(windows_with_sessions);
    let next_unconnected = || {
        ordered
            .iter()
            .find(|wid| !connected.contains_key(wid))
            .copied()
            .unwrap_or_else(WindowId::new)
    };
    let assigned = match hello_window_id {
        Some(window_id) if !connected.contains_key(&window_id) => window_id,
        Some(window_id) => {
            warn!(%window_id, "requested window is already connected; assigning a different window");
            next_unconnected()
        }
        None => next_unconnected(),
    };

    let other_windows: Vec<WindowId> = ordered
        .into_iter()
        .filter(|wid| *wid != assigned && !connected.contains_key(wid))
        .collect();

    (assigned, other_windows)
}

#[cfg(test)]
mod tests {
    mod agent_compat;
    mod attach_authority;
    mod ci_delivery;
    mod config_applied;
    mod local_input;
    mod reader_panic;
    mod reader_replies;
    mod remote_pty;
    mod remote_reconcile;
    mod session_graphics;
    mod session_input;
    mod session_observer;

    use super::*;
    use scribe_common::ai_state::{AiProcessState, AiProvider, AiState};
    use scribe_common::framing::{read_message, write_server_message};
    use tokio::io::AsyncWriteExt as _;

    /// An OSC 52 answer as one awaited write: sample the authority, take the
    /// writer, decide, write. The reader's queue does the same steps around
    /// the same [`clipboard_reply_text`] (see `pty_replies`), with the sample
    /// taken when the answer is queued; this is that sequence in the shape
    /// the control-change test in `session_input` drives it.
    async fn write_clipboard_reply(
        writer: &Mutex<tokio::io::WriteHalf<scribe_pty::async_fd::AsyncPtyFd>>,
        authority: Option<crate::session_control::SharedAuthority>,
        formatter: &ClipboardReplyFormatter,
        text: &str,
    ) -> std::io::Result<()> {
        let generation = authority.as_ref().map(|authority| {
            authority.lock().unwrap_or_else(std::sync::PoisonError::into_inner).generation()
        });
        let mut writer = writer.lock().await;
        let response = clipboard_reply_text(authority.as_ref(), generation, formatter, text);
        writer.write_all(response.as_bytes()).await
    }
    use scribe_common::protocol::{CiRunState, CiRunStatus, SessionInfo};
    use std::os::unix::net::UnixStream as StdUnixStream;

    /// The repair `RequestSnapshot` asks for must be the bounded whole-pane
    /// replay, not the per-cell snapshot that outgrows `MAX_MESSAGE_SIZE` and is
    /// dropped before a byte reaches the socket.
    #[tokio::test]
    async fn request_snapshot_is_answered_with_the_bounded_whole_pane_replay() {
        let (server_sock, client_sock) = unix_stream_pair();
        let (_server_read, server_write) = tokio::io::split(server_sock);
        let (mut client_read, _client_write) = tokio::io::split(client_sock);
        let writer = test_shared_writer(server_write);

        let (session_id, live_sessions, _slaves) = live_session_with_sink(120, 30, &writer).await;

        handle_request_snapshot(session_id, &writer, &live_sessions).await;

        let received = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            read_message::<ServerMessage, _>(&mut client_read),
        )
        .await
        .expect("the repair reached the client")
        .expect("the repair decoded");
        assert!(
            matches!(received, ServerMessage::SessionReplay { session_id: id, .. } if id == session_id),
            "RequestSnapshot must answer with a SessionReplay"
        );
    }

    // @lat: [[test#Test Harness#Server lifecycle#A peer cannot quit or update the host]]
    #[test]
    fn a_peer_cannot_quit_or_update_the_host() {
        for request in
            [ClientMessage::QuitAll, ClientMessage::TriggerUpdate, ClientMessage::DismissUpdate]
        {
            assert_eq!(
                remote_access(&request),
                RemoteAccess::LocalOnly,
                "{request:?} must be refused"
            );
        }
        assert_eq!(remote_access(&ClientMessage::ListWindows), RemoteAccess::Peer);
        // Quitting is in-session only: no pre-`Hello` frame reaches it.
        assert!(!is_transient_first_frame(&ClientMessage::QuitAll));
    }

    // @lat: [[test#Test Harness#Server lifecycle#A peer cannot answer the host's approval prompt]]
    #[tokio::test]
    async fn a_peer_cannot_answer_the_hosts_approval_prompt() {
        let (socket, _reader) = unix_stream_pair();
        let writer = test_shared_writer(socket);
        let server = transfer_server_state(
            Arc::new(RwLock::new(WorkspaceManager::new(Vec::new()))),
            new_live_session_registry(),
            new_window_shares(),
        );
        let ticket = server.remote_control.pending_approvals.begin().expect("a pending approval");
        let request_id = ticket.request_id();
        let mut context = ClientDispatchContext {
            server: &server,
            writer: &writer,
            window_id: WindowId::new(),
            is_remote: true,
        };

        let approve = ClientMessage::LanApprovalDecision { request_id, approve: true };
        dispatch_message(approve, &mut context).await;
        context.is_remote = false;
        let decline = ClientMessage::LanApprovalDecision { request_id, approve: false };
        dispatch_message(decline, &mut context).await;

        // The peer's approval never resolved the hold; the host's own answer did.
        assert!(matches!(ticket.wait(APPROVAL_TIMEOUT).await, ApprovalOutcome::Declined));
    }

    // @lat: [[test#Test Harness#Server lifecycle#Agent requests are a transient local action]]
    #[test]
    fn agent_requests_are_transient_local_actions() {
        assert!(is_transient_first_frame(&ClientMessage::AgentRequest(
            scribe_common::agent::AgentRequest::Capabilities {
                request_id: 1,
                agent_label: "test".into(),
                origin_session_id: None,
                progress_ack: false,
            },
        )));
    }

    // @lat: [[test#Test Harness#Server lifecycle#The settings keystore probe registers no window]]
    #[tokio::test]
    async fn settings_env_preflight_is_answered_without_registering_a_window() {
        assert!(is_transient_first_frame(&ClientMessage::EnvPreflight));

        ENV_PREFLIGHT_PROBE_STUBBED.with(|stubbed| stubbed.set(true));
        let shares = new_window_shares();
        let server = transfer_server_state(
            Arc::new(RwLock::new(WorkspaceManager::new(Vec::new()))),
            new_live_session_registry(),
            Arc::clone(&shares),
        );
        let (writer, mut client) = ci_test_writer();

        let window =
            establish_local_first_frame(ClientMessage::EnvPreflight, &server, &writer).await;
        ENV_PREFLIGHT_PROBE_STUBBED.with(|stubbed| stubbed.set(false));

        assert_eq!(window, None, "the probe is a one-shot action, not a window claim");
        assert!(shares.read().await.is_empty(), "no phantom legacy window is registered");
        let reply = read_message::<ServerMessage, _>(&mut client).await.expect("probe reply");
        assert!(matches!(reply, ServerMessage::EnvPreflightResult { ok: true, error: None }));
    }

    /// A workspace manager holding one empty region in each given window.
    fn empty_regions(windows: &[WindowId]) -> (Arc<RwLock<WorkspaceManager>>, Vec<WorkspaceId>) {
        let mut manager = WorkspaceManager::new(Vec::new());
        let mut regions = Vec::new();
        for &window_id in windows {
            let workspace_id = manager.create_workspace();
            manager.set_window_tree(
                window_id,
                WorkspaceTreeNode::Leaf {
                    workspace_id,
                    session_ids: Vec::new(),
                    pane_trees: Vec::new(),
                    active_tab_index: 0,
                },
            );
            regions.push(workspace_id);
        }
        (Arc::new(RwLock::new(manager)), regions)
    }

    fn remote_peer(writer: &SharedWriter) -> Participant {
        Participant::new(
            writer,
            ControllerIdentity::Remote { device_name: "peer".to_owned() },
            ParticipantTransport::Remote,
        )
    }

    #[tokio::test]
    async fn a_peer_cannot_close_another_windows_empty_workspace() {
        let host_window = WindowId::new();
        let peer_window = WindowId::new();
        let (workspaces, regions) = empty_regions(&[host_window, peer_window]);
        let (host_workspace, peer_workspace) = (regions[0], regions[1]);
        let (writer, _client) = ci_test_writer();
        // The peer took `peer_window` over and is its registered controller.
        let shares = new_window_shares();
        shares
            .write()
            .await
            .insert(peer_window, WindowShare::new_single_controller(remote_peer(&writer)));
        let server =
            transfer_server_state(Arc::clone(&workspaces), new_live_session_registry(), shares);
        let mut context = ClientDispatchContext {
            server: &server,
            writer: &writer,
            window_id: peer_window,
            is_remote: true,
        };

        let close = |workspace_id| ClientMessage::CloseWorkspace { workspace_id };
        dispatch_message(close(host_workspace), &mut context).await;
        dispatch_message(close(peer_workspace), &mut context).await;

        let workspaces = workspaces.read().await;
        assert!(workspaces.workspace_info(host_workspace).is_some(), "the host's region survives");
        assert!(workspaces.workspace_info(peer_workspace).is_none(), "the peer's own one closes");
    }

    #[tokio::test]
    async fn a_peer_that_lost_its_window_cannot_close_the_windows_workspace() {
        let window_id = WindowId::new();
        let (workspaces, regions) = empty_regions(&[window_id]);
        let (displaced, _displaced_client) = ci_test_writer();
        let (unregistered, _unregistered_client) = ci_test_writer();
        let (host, _host_client) = ci_test_writer();
        // The host took the window back. One peer was displaced by that; the
        // other reconnected afterwards and was welcomed without being registered.
        let shares = new_window_shares();
        shares
            .write()
            .await
            .insert(window_id, WindowShare::new_single_controller(Participant::local(&host)));
        let server =
            transfer_server_state(Arc::clone(&workspaces), new_live_session_registry(), shares);

        for writer in [&displaced, &unregistered] {
            let mut context =
                ClientDispatchContext { server: &server, writer, window_id, is_remote: true };
            let close = ClientMessage::CloseWorkspace { workspace_id: regions[0] };
            dispatch_message(close, &mut context).await;
        }

        assert!(workspaces.read().await.workspace_info(regions[0]).is_some());
    }

    /// A desktop that lost its window keeps its window id and the sessions it
    /// had attached. Asking about the window, or for a new workspace in it,
    /// is answered only while the sender still belongs to the window: these
    /// used to be served to anyone holding the id, a session's screen
    /// included.
    // @lat: [[test#Test Harness#A Peer Without Its Window]]
    #[tokio::test]
    async fn a_peer_that_lost_its_window_is_told_nothing_about_it() {
        let mut fixture = transfer_fixture([None, None]).await;
        let (lost, mut lost_client) = ci_test_writer();
        let (session, workspace) = (fixture.left_session, fixture.left_workspace);
        let frames = || {
            [
                ClientMessage::ListSessions,
                ClientMessage::Subscribe { session_ids: vec![session] },
                ClientMessage::RequestSnapshot { session_id: session },
                ClientMessage::RequestBeadsBoard {
                    workspace_id: workspace,
                    protocol_version: BEADS_BOARD_PROTOCOL_VERSION,
                },
                ClientMessage::CreateWorkspace,
            ]
        };

        // Displaced, or welcomed to a window someone else holds: not in its
        // share either way. It is still attached to the window's sessions,
        // so nothing but its place in the share stands in its way.
        for id in [session, fixture.right_session] {
            attach_alongside(&fixture.server.live_sessions, id, &lost).await;
        }
        let mut stranger = ClientDispatchContext {
            server: &fixture.server,
            writer: &lost,
            window_id: fixture.source_window,
            is_remote: true,
        };
        for frame in frames() {
            dispatch_message(frame, &mut stranger).await;
        }
        let answered = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            read_message::<ServerMessage, _>(&mut lost_client),
        );
        assert!(answered.await.is_err(), "a peer without the window was answered");

        // The same frames from the connection the share names are served:
        // the list first, and the new workspace last.
        let mut member = ClientDispatchContext {
            server: &fixture.server,
            writer: &fixture.writer,
            window_id: fixture.source_window,
            is_remote: true,
        };
        for frame in frames() {
            dispatch_message(frame, &mut member).await;
        }
        let known = [workspace, fixture.right_workspace];
        let mut served = Vec::new();
        while !served.iter().any(|frame| {
            matches!(frame, ServerMessage::WorkspaceInfo { workspace_id, .. }
                if !known.contains(workspace_id))
        }) {
            served.push(next_frame(&mut fixture.client_read, "the member's replies").await);
        }
        assert!(matches!(
            served.first(),
            Some(ServerMessage::SessionList { sessions, .. }) if sessions.len() == 2
        ));
        assert!(served.iter().any(|frame| {
            matches!(frame, ServerMessage::BeadsBoard { workspace_id, .. }
                if *workspace_id == workspace)
        }));
    }

    #[tokio::test]
    async fn a_peer_that_lost_its_window_cannot_replace_its_layout() {
        let window_id = WindowId::new();
        let (workspaces, _regions) = empty_regions(&[window_id]);
        let (peer, _peer_client) = ci_test_writer();
        let (host, _host_client) = ci_test_writer();
        let shares = new_window_shares();
        shares
            .write()
            .await
            .insert(window_id, WindowShare::new_single_controller(Participant::local(&host)));
        let server = transfer_server_state(
            Arc::clone(&workspaces),
            new_live_session_registry(),
            Arc::clone(&shares),
        );
        let mut context =
            ClientDispatchContext { server: &server, writer: &peer, window_id, is_remote: true };
        let reported = WorkspaceTreeNode::Leaf {
            workspace_id: WorkspaceId::new(),
            session_ids: Vec::new(),
            pane_trees: Vec::new(),
            active_tab_index: 0,
        };
        let report = ClientMessage::ReportWorkspaceTree { tree: reported.clone() };

        dispatch_message(report.clone(), &mut context).await;
        assert_ne!(workspaces.read().await.window_tree(window_id), Some(&reported));

        // The same report is the window's layout once the peer holds the window.
        shares
            .write()
            .await
            .insert(window_id, WindowShare::new_single_controller(remote_peer(&peer)));
        dispatch_message(report, &mut context).await;
        assert_eq!(workspaces.read().await.window_tree(window_id), Some(&reported));
    }

    #[tokio::test]
    async fn a_peer_that_lost_its_window_cannot_open_a_tab_mirror() {
        let window_id = WindowId::new();
        let (peer, mut peer_client) = ci_test_writer();
        let (host, _host_client) = ci_test_writer();
        let shares = new_window_shares();
        shares
            .write()
            .await
            .insert(window_id, WindowShare::new_single_controller(Participant::local(&host)));
        let server = transfer_server_state(
            Arc::new(RwLock::new(WorkspaceManager::new(Vec::new()))),
            new_live_session_registry(),
            Arc::clone(&shares),
        );
        let mut context =
            ClientDispatchContext { server: &server, writer: &peer, window_id, is_remote: true };
        let session_id = SessionId::new();
        let viewport = ClientMessage::MirrorViewport { session_id, size: TerminalSize::default() };

        dispatch_message(viewport.clone(), &mut context).await;
        send_error(&peer, "sent after the refused mirror").await;
        shares
            .write()
            .await
            .insert(window_id, WindowShare::new_single_controller(remote_peer(&peer)));
        dispatch_message(viewport, &mut context).await;

        // The refused viewport was not answered, so the marker comes first; the
        // one sent while holding the window gets its feed state.
        let marker = read_message::<ServerMessage, _>(&mut peer_client).await.expect("marker");
        assert!(matches!(marker, ServerMessage::Error { .. }), "{marker:?}");
        let feed = read_message::<ServerMessage, _>(&mut peer_client).await.expect("feed");
        assert!(
            matches!(feed, ServerMessage::MirrorFeed { session_id: mirrored, .. } if mirrored == session_id)
        );
    }

    #[tokio::test]
    async fn a_peer_that_lost_its_window_cannot_answer_its_clipboard_prompt() {
        let fixture = transfer_fixture([None, None]).await;
        let (answers, mut answered) = new_clipboard_command_channel();
        fixture
            .server
            .live_sessions
            .write()
            .await
            .get_mut(&fixture.left_session)
            .expect("live session")
            .clipboard_command_tx = answers;
        let answer = ClientMessage::ClipboardPromptResponse {
            request_id: scribe_common::protocol::PromptId(1),
            decision: scribe_common::protocol::ClipboardDecision::AlwaysAllow,
        };

        // The peer attached the session while it held the window and its
        // sinks have not been taken out yet, as in the moment after a
        // takeover re-binds the share; the share no longer has the peer.
        let (peer, _peer_client) = ci_test_writer();
        attach_alongside(&fixture.server.live_sessions, fixture.left_session, &peer).await;
        assert!(session_attached(&fixture.server.live_sessions, fixture.left_session, &peer).await);
        let mut lost = ClientDispatchContext {
            server: &fixture.server,
            writer: &peer,
            window_id: fixture.source_window,
            is_remote: true,
        };
        dispatch_message(answer.clone(), &mut lost).await;
        assert!(answered.try_recv().is_err(), "the peer's answer reached the session");

        let mut controller = ClientDispatchContext {
            server: &fixture.server,
            writer: &fixture.writer,
            window_id: fixture.source_window,
            is_remote: false,
        };
        dispatch_message(answer, &mut controller).await;
        assert!(matches!(answered.try_recv(), Ok(ClipboardCommand::PromptResponse { .. })));
    }

    /// One save can switch remote access off and change something slow, such
    /// as stopping the Git watcher while its worker is inside `git`. The
    /// supervisor is poked as soon as the file is applied, so the listener
    /// does not stay up for as long as the rest of the reload takes.
    // @lat: [[test#Test Harness#Remote Listener Retry]]
    #[tokio::test]
    async fn a_config_reload_pokes_the_remote_supervisor_before_its_other_work() {
        let dir = std::env::temp_dir().join(format!(
            "scribe-reload-order-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        let path = dir.join("config.toml");
        std::fs::write(&path, "[update]\nenabled = false\n").expect("write the config");
        let server = IpcServerState {
            config: Arc::new(crate::config::CurrentConfig::load_from(Some(path))),
            ..transfer_server_state(
                Arc::new(RwLock::new(WorkspaceManager::new(Vec::new()))),
                new_live_session_registry(),
                new_window_shares(),
            )
        };

        // Everything a reload does after applying the file starts by reading
        // the live registry, so holding it stands in for all of that work.
        let registry = server.live_sessions.write().await;
        let reload = handle_config_reloaded(&server);
        tokio::pin!(reload);
        let poked = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::select! {
                () = &mut reload => false,
                () = server.remote_control.reload.notified() => true,
            }
        });
        assert_eq!(poked.await, Ok(true), "the supervisor waited for the rest of the reload");

        drop(registry);
        reload.await;
        std::fs::remove_dir_all(dir).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn a_peer_cannot_make_the_host_reload_its_config() {
        let server = transfer_server_state(
            Arc::new(RwLock::new(WorkspaceManager::new(Vec::new()))),
            new_live_session_registry(),
            new_window_shares(),
        );
        let (writer, _client) = ci_test_writer();
        let mut context = ClientDispatchContext {
            server: &server,
            writer: &writer,
            window_id: WindowId::new(),
            is_remote: true,
        };

        dispatch_message(ClientMessage::ConfigReloaded, &mut context).await;

        // A reload ends by poking the remote-control supervisor, and a poke
        // nobody is waiting for is kept for the next waiter.
        let poke = std::pin::pin!(server.remote_control.reload.notified());
        assert!(futures_util::poll!(poke).is_pending(), "the peer's frame reloaded the config");
    }

    #[tokio::test]
    async fn a_peer_cannot_probe_the_hosts_keystore() {
        ENV_PREFLIGHT_PROBE_STUBBED.with(|stubbed| stubbed.set(true));
        let server = transfer_server_state(
            Arc::new(RwLock::new(WorkspaceManager::new(Vec::new()))),
            new_live_session_registry(),
            new_window_shares(),
        );
        let (writer, mut client) = ci_test_writer();
        let mut context = ClientDispatchContext {
            server: &server,
            writer: &writer,
            window_id: WindowId::new(),
            is_remote: true,
        };

        dispatch_message(ClientMessage::EnvPreflight, &mut context).await;
        send_error(&writer, "sent after the peer's probe").await;
        context.is_remote = false;
        dispatch_message(ClientMessage::EnvPreflight, &mut context).await;
        ENV_PREFLIGHT_PROBE_STUBBED.with(|stubbed| stubbed.set(false));

        // The peer's probe was dropped unanswered, so the marker comes first
        // and only the host's own probe has a result.
        let marker = read_message::<ServerMessage, _>(&mut client).await.expect("marker");
        assert!(matches!(marker, ServerMessage::Error { .. }), "{marker:?}");
        let reply = read_message::<ServerMessage, _>(&mut client).await.expect("probe reply");
        assert!(matches!(reply, ServerMessage::EnvPreflightResult { ok: true, error: None }));
    }

    // @lat: [[test#Test Harness#Pi Provider Compatibility#Remote and handoff version gates]]
    #[tokio::test]
    async fn remote_version_mismatch_returns_the_typed_refusal() {
        let (mut server, mut client) = tokio::io::duplex(4096);
        let older = RemoteHello {
            device_name: "laptop".to_owned(),
            desktop_version: REMOTE_PROTOCOL_VERSION - 1,
            session_profile: None,
        };
        Refusal { transport: Transport::Tailnet, hello: &older }
            .send(&mut server, LanRefusal::IncompatibleVersion)
            .await;

        let reply: ServerMessage = read_message(&mut client).await.expect("handshake reply");
        assert!(matches!(
            reply,
            ServerMessage::LanApprovalResult {
                approved: false,
                refusal: Some(LanRefusal::IncompatibleVersion),
                version_mismatch: Some(mismatch),
            } if mismatch.server_version == REMOTE_PROTOCOL_VERSION
                && mismatch.client_version == REMOTE_PROTOCOL_VERSION - 1
        ));
    }

    // @lat: [[protocol#Server Messages#Launch identity is local-only]]
    #[test]
    fn session_list_exposes_launch_identity_only_to_local_clients() {
        let local = WindowId::new();
        let other = WindowId::new();

        assert_eq!(
            list_session_launch_id(false, local, local, Some("launch-42")),
            Some("launch-42".to_owned())
        );
        assert_eq!(list_session_launch_id(true, local, local, Some("launch-42")), None);
        assert_eq!(list_session_launch_id(false, local, other, Some("launch-42")), None);
        assert_eq!(list_session_launch_id(false, local, local, None), None);

        assert!(requires_window_control(&ClientMessage::CreateSession {
            workspace_id: WorkspaceId::new(),
            split_direction: None,
            cwd: None,
            size: None,
            command: None,
            ai_launch: None,
            shell_tool: None,
            env_envelope_id: Some("launch-42".to_owned()),
        }));
    }

    // @lat: [[test#Test Harness#Pi Provider Compatibility#Local capability negotiation]]
    #[tokio::test]
    async fn old_client_output_downgrades_pi_and_never_sends_the_unknown_enum() {
        let (server, client) = unix_stream_pair();
        let (_server_read, server_write) = tokio::io::split(server);
        let (mut client_read, _client_write) = tokio::io::split(client);
        let writer = test_shared_writer(server_write);
        let session_id = SessionId::new();

        send_message(
            &writer,
            &ServerMessage::AiStateChanged {
                session_id,
                ai_state: AiProcessState::new_with_provider(AiProvider::Pi, AiState::Processing),
            },
        )
        .await;
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(20),
                read_message::<ServerMessage, _>(&mut client_read),
            )
            .await
            .is_err(),
            "an old client must not receive AiProvider::Pi"
        );

        let mut ai_state = AiProcessState::new_with_provider(AiProvider::Pi, AiState::Processing);
        ai_state.context = Some(55);
        send_message(
            &writer,
            &ServerMessage::SessionList {
                sessions: vec![SessionInfo {
                    session_id,
                    workspace_id: WorkspaceId::new(),
                    launch_id: Some("launch-pi".to_owned()),
                    shell_name: "bash".to_owned(),
                    title: None,
                    icon_title: None,
                    context: None,
                    task_label: Some("Pi task".to_owned()),
                    codex_task_label: None,
                    cwd: None,
                    git_branch: None,
                    ai_state: Some(ai_state),
                    ai_provider_hint: Some(AiProvider::Pi),
                    ai_launch_origin: None,
                    shell_tool: None,
                    prompt_state: Some(scribe_common::protocol::SessionPromptState::default()),
                }],
                workspace_tree: None,
                workspaces: Vec::new(),
            },
        )
        .await;
        let list: ServerMessage = read_message(&mut client_read).await.expect("legacy list frame");
        let ServerMessage::SessionList { sessions, .. } = list else {
            panic!("expected SessionList");
        };
        let session = sessions.first().expect("one session");
        assert_eq!(session.shell_tool, Some(ShellTool::Pi));
        assert!(session.ai_state.is_none());
        assert!(session.ai_provider_hint.is_none());
        assert!(session.task_label.is_none());
        assert!(session.prompt_state.is_none());

        writer.queue().set_capability(Cap::PiProvider, true);
        send_message(
            &writer,
            &ServerMessage::AiStateChanged {
                session_id,
                ai_state: AiProcessState::new_with_provider(AiProvider::Pi, AiState::Processing),
            },
        )
        .await;
        let supported: ServerMessage =
            read_message(&mut client_read).await.expect("structured Pi frame");
        assert!(matches!(
            supported,
            ServerMessage::AiStateChanged { ai_state: received_state, .. }
                if received_state.provider == AiProvider::Pi
        ));
    }

    // @lat: [[test#Test Harness#Pi Provider Compatibility#Background wait compatibility]]
    #[tokio::test]
    async fn old_client_output_reports_background_wait_as_processing() {
        let (server, client) = unix_stream_pair();
        let (_server_read, server_write) = tokio::io::split(server);
        let (mut client_read, _client_write) = tokio::io::split(client);
        let writer = test_shared_writer(server_write);
        writer.queue().set_capability(Cap::PiProvider, true);
        let session_id = SessionId::new();
        let waiting =
            AiProcessState::new_with_provider(AiProvider::Pi, AiState::WaitingForBackground);
        let live = ServerMessage::AiStateChanged { session_id, ai_state: waiting.clone() };
        let received_state = |msg: ServerMessage| match msg {
            ServerMessage::AiStateChanged { ai_state, .. } => ai_state.state,
            ServerMessage::SessionList { mut sessions, .. } => {
                sessions.remove(0).ai_state.expect("listed AI state").state
            }
            other => panic!("unexpected frame {other:?}"),
        };

        send_message(&writer, &live).await;
        let live_frame = read_message(&mut client_read).await.expect("live frame");
        assert_eq!(received_state(live_frame), AiState::Processing);

        send_message(
            &writer,
            &ServerMessage::SessionList {
                sessions: vec![SessionInfo {
                    session_id,
                    workspace_id: WorkspaceId::new(),
                    launch_id: None,
                    shell_name: "bash".to_owned(),
                    title: None,
                    icon_title: None,
                    context: None,
                    task_label: None,
                    codex_task_label: None,
                    cwd: None,
                    git_branch: None,
                    ai_state: Some(waiting),
                    ai_provider_hint: Some(AiProvider::Pi),
                    ai_launch_origin: None,
                    shell_tool: None,
                    prompt_state: None,
                }],
                workspace_tree: None,
                workspaces: Vec::new(),
            },
        )
        .await;
        let list_frame = read_message(&mut client_read).await.expect("list frame");
        assert_eq!(received_state(list_frame), AiState::Processing);

        writer.queue().set_capability(Cap::AiBackgroundWait, true);
        send_message(&writer, &live).await;
        let capable_frame = read_message(&mut client_read).await.expect("capable frame");
        assert_eq!(received_state(capable_frame), AiState::WaitingForBackground);
    }

    #[tokio::test]
    async fn old_client_output_drops_pi_task_label_and_prompt_events() {
        let (server, client) = unix_stream_pair();
        let (_server_read, server_write) = tokio::io::split(server);
        let (mut client_read, _client_write) = tokio::io::split(client);
        let writer = test_shared_writer(server_write);
        let session_id = SessionId::new();

        for msg in [
            ServerMessage::TaskLabelChanged {
                session_id,
                provider: AiProvider::Pi,
                task_label: "Pi task".to_owned(),
            },
            ServerMessage::TaskLabelCleared { session_id, provider: AiProvider::Pi },
            ServerMessage::PromptReceived {
                session_id,
                provider: AiProvider::Pi,
                text: "fix the bug".to_owned(),
            },
        ] {
            send_message(&writer, &msg).await;
        }
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(20),
                read_message::<ServerMessage, _>(&mut client_read),
            )
            .await
            .is_err(),
            "an old client must not receive Pi task-label or prompt events"
        );

        writer.queue().set_capability(Cap::PiProvider, true);
        send_message(
            &writer,
            &ServerMessage::TaskLabelChanged {
                session_id,
                provider: AiProvider::Pi,
                task_label: "Pi task".to_owned(),
            },
        )
        .await;
        let supported: ServerMessage =
            read_message(&mut client_read).await.expect("structured Pi frame");
        assert!(matches!(
            supported,
            ServerMessage::TaskLabelChanged { provider: AiProvider::Pi, .. }
        ));
    }

    // @lat: [[protocol#Server Messages#Launch identity is local-only]]
    #[tokio::test]
    async fn shared_session_creation_requires_membership_and_isolates_restore_identity() {
        let local = test_writer();
        let remote = test_writer();
        let lost_control = test_writer();
        let window_id = WindowId::new();
        let mut share = WindowShare::new(
            Participant::local(&local),
            scribe_config::SharingMode::FreeForAll,
            scribe_config::ControlAcquisition::FreeClaim,
            None,
        );
        share.add_participant(Participant::new(
            &remote,
            ControllerIdentity::Remote { device_name: "peer".to_owned() },
            ParticipantTransport::Remote,
        ));
        let shares = new_window_shares();
        shares.write().await.insert(window_id, share);
        let create = ClientMessage::CreateSession {
            workspace_id: WorkspaceId::new(),
            split_direction: None,
            cwd: None,
            size: None,
            command: None,
            ai_launch: None,
            shell_tool: None,
            env_envelope_id: Some("launch-42".to_owned()),
        };

        assert!(connection_may_type(&shares, window_id, &local, &create).await);
        assert!(!connection_may_type(&shares, window_id, &remote, &create).await);
        assert!(!connection_may_type(&shares, window_id, &lost_control, &create).await);

        let mut fresh = create.clone();
        if let ClientMessage::CreateSession { env_envelope_id, .. } = &mut fresh {
            *env_envelope_id = None;
        }
        assert!(connection_may_type(&shares, window_id, &remote, &fresh).await);
        assert!(!connection_may_type(&shares, window_id, &lost_control, &fresh).await);
        let close = ClientMessage::CloseSession { session_id: SessionId::new() };
        assert!(!connection_may_type(&shares, window_id, &remote, &close).await);

        // A new remote window has no local participant, even on a sharing host.
        let mut registry = shares.write().await;
        registry.get_mut(&window_id).unwrap().remove_participant_by_writer(&local);
        let solo = &registry[&window_id];
        assert!(share_connection_may_type(solo, &remote, &fresh));
        assert!(share_connection_may_type(solo, &remote, &close));
        assert!(!share_connection_may_type(solo, &remote, &create));
        resolve_window_detach(&mut registry, window_id, &remote);
        assert!(!registry.contains_key(&window_id));
    }

    /// The frames a transfer or move used to fabricate to ask for this rule,
    /// and `CloseWindow`, which dispatch still asks it for.
    fn window_management_frames() -> Vec<ClientMessage> {
        let workspace_id = WorkspaceId::new();
        let target_window_id = WindowId::new();
        vec![
            ClientMessage::TransferWorkspace { transfer_id: 0, workspace_id, target_window_id },
            ClientMessage::MoveWorkspace {
                move_id: 0,
                workspace_id,
                target_window_id,
                target_workspace_id: WorkspaceId::new(),
                operation: WorkspaceMoveOperation::Swap,
            },
            ClientMessage::TransferTab {
                transfer_id: 0,
                workspace_id,
                tab_session_id: SessionId::new(),
                target_window_id,
            },
            ClientMessage::CloseWindow { window_id: target_window_id },
        ]
    }

    #[tokio::test]
    async fn window_management_keeps_the_rule_of_a_frame_without_a_typing_class() {
        let local = test_writer();
        let remote = test_writer();
        let outsider = test_writer();
        let peer = |writer: &SharedWriter| {
            Participant::new(
                writer,
                ControllerIdentity::Remote { device_name: "peer".to_owned() },
                ParticipantTransport::Remote,
            )
        };
        let mut shared = WindowShare::new(
            Participant::local(&local),
            scribe_config::SharingMode::FreeForAll,
            scribe_config::ControlAcquisition::FreeClaim,
            None,
        );
        shared.add_participant(peer(&remote));
        let mut shared_without_host = WindowShare::new(
            Participant::local(&local),
            scribe_config::SharingMode::FreeForAll,
            scribe_config::ControlAcquisition::FreeClaim,
            None,
        );
        shared_without_host.add_participant(peer(&remote));
        shared_without_host.remove_participant_by_writer(&local);
        let local_window = WindowShare::new_single_controller(Participant::local(&local));
        let remote_window = WindowShare::new_single_controller(peer(&remote));

        // A shared window is managed from the host only; a sole controller
        // manages its own window, a remote one included.
        assert!(share_connection_may_manage(&shared, &local));
        assert!(!share_connection_may_manage(&shared, &remote));
        assert!(!share_connection_may_manage(&shared_without_host, &remote));
        assert!(share_connection_may_manage(&local_window, &local));
        assert!(share_connection_may_manage(&remote_window, &remote));
        assert!(!share_connection_may_manage(&remote_window, &local));

        for share in [&shared, &shared_without_host, &local_window, &remote_window] {
            assert_manages_as_it_types(share, &local);
            assert_manages_as_it_types(share, &remote);
            assert_manages_as_it_types(share, &outsider);
        }
    }

    fn assert_manages_as_it_types(share: &WindowShare, writer: &SharedWriter) {
        let may_manage = share_connection_may_manage(share, writer);
        for frame in window_management_frames() {
            assert_eq!(share_connection_may_type(share, writer, &frame), may_manage, "{frame:?}");
        }
    }

    #[tokio::test]
    async fn a_fresh_remote_window_can_create_its_first_terminal_then_tabs_and_panes() {
        let (socket, _reader) = unix_stream_pair();
        let writer = test_shared_writer(socket);
        let window_id = WindowId::new();
        let workspace_id = WorkspaceId::new();
        let participant = Participant::new(
            &writer,
            ControllerIdentity::Remote { device_name: "laptop".into() },
            ParticipantTransport::Remote,
        );
        let shares = new_window_shares();
        shares.write().await.insert(
            window_id,
            WindowShare::new(
                participant,
                scribe_config::SharingMode::FreeForAll,
                scribe_config::ControlAcquisition::FreeClaim,
                None,
            ),
        );
        let server = transfer_server_state(
            Arc::new(RwLock::new(WorkspaceManager::new(Vec::new()))),
            new_live_session_registry(),
            shares,
        );
        let mut ctx =
            ClientDispatchContext { server: &server, writer: &writer, window_id, is_remote: true };
        for index in 1..=3 {
            // Tabs and splits use the same wire request, including a client launch ID.
            dispatch_message(
                ClientMessage::CreateSession {
                    workspace_id,
                    split_direction: None,
                    cwd: None,
                    size: Some(viewport(80, 24)),
                    command: Some(vec!["/bin/cat".into()]),
                    ai_launch: None,
                    shell_tool: None,
                    env_envelope_id: Some(format!("client-launch-{index}")),
                },
                &mut ctx,
            )
            .await;
            assert_eq!(attached_sessions(&server.live_sessions, &writer).await.len(), index);
        }
        let ids = server.workspace_manager.read().await.sessions_for_window(window_id);
        assert_eq!(ids.len(), 3);
        for session_id in ids {
            assert!(server.live_sessions.read().await[&session_id].env_envelope_id.is_none());
            dispatch_message(ClientMessage::CloseSession { session_id }, &mut ctx).await;
        }
        assert!(attached_sessions(&server.live_sessions, &writer).await.is_empty());
    }

    /// Read frames until `wanted` picks one out, bounded so a missing reply
    /// fails the test instead of hanging it.
    async fn next_frame_matching<T>(
        reader: &mut tokio::net::UnixStream,
        wanted: impl Fn(ServerMessage) -> Option<T>,
    ) -> T {
        tokio::time::timeout(std::time::Duration::from_secs(10), find_frame(reader, wanted))
            .await
            .expect("the server never sent the expected frame")
    }

    async fn find_frame<T>(
        reader: &mut tokio::net::UnixStream,
        wanted: impl Fn(ServerMessage) -> Option<T>,
    ) -> T {
        loop {
            let frame: ServerMessage = read_message(reader).await.expect("server frame");
            if let Some(found) = wanted(frame) {
                return found;
            }
        }
    }

    fn create_naming(launch_id: Option<&str>, program: &str) -> ClientMessage {
        ClientMessage::CreateSession {
            workspace_id: WorkspaceId::new(),
            split_direction: None,
            cwd: None,
            size: Some(viewport(80, 24)),
            command: Some(vec![program.to_owned()]),
            ai_launch: None,
            shell_tool: None,
            env_envelope_id: launch_id.map(str::to_owned),
        }
    }

    /// The client pairs each `CreateSession` with its answer. Both the answer
    /// and a refusal echo the launch id the request named, so one refused
    /// create cannot shift every later pairing; the `AttachSessions`
    /// acknowledgement and a request that named no id echo nothing, which is
    /// the frame older clients already decode.
    // @lat: [[protocol#Server Messages#Session Events#Create answers name their request]]
    #[tokio::test]
    async fn a_create_answer_and_a_create_refusal_name_the_request_they_answer() {
        let (socket, mut reader) = unix_stream_pair();
        let writer = test_shared_writer(socket);
        let window_id = WindowId::new();
        let participant = Participant::local(&writer);
        let shares = new_window_shares();
        shares.write().await.insert(
            window_id,
            WindowShare::new(
                participant,
                scribe_config::SharingMode::FreeForAll,
                scribe_config::ControlAcquisition::FreeClaim,
                None,
            ),
        );
        let server = transfer_server_state(
            Arc::new(RwLock::new(WorkspaceManager::new(Vec::new()))),
            new_live_session_registry(),
            shares,
        );
        let mut ctx =
            ClientDispatchContext { server: &server, writer: &writer, window_id, is_remote: false };
        let created = |frame| match frame {
            ServerMessage::SessionCreated { session_id, create_launch_id, .. } => {
                Some((session_id, create_launch_id))
            }
            _ => None,
        };

        // A refusal names its request, and so does the answer that follows it.
        dispatch_message(
            create_naming(Some("launch-refused"), "/nonexistent/scribe-refused-create"),
            &mut ctx,
        )
        .await;
        let refused = next_frame_matching(&mut reader, |frame| match frame {
            ServerMessage::Error { message, create_launch_id } => Some((message, create_launch_id)),
            _ => None,
        })
        .await;
        assert!(refused.0.starts_with("failed to create session"), "{}", refused.0);
        assert_eq!(refused.1.as_deref(), Some("launch-refused"));

        dispatch_message(create_naming(Some("launch-kept"), "/bin/cat"), &mut ctx).await;
        let (kept, kept_echo) = next_frame_matching(&mut reader, created).await;
        assert_eq!(kept_echo.as_deref(), Some("launch-kept"));

        // A request that named no id is answered exactly as before.
        dispatch_message(create_naming(None, "/bin/cat"), &mut ctx).await;
        let (unnamed, unnamed_echo) = next_frame_matching(&mut reader, created).await;
        assert_ne!(unnamed, kept);
        assert_eq!(unnamed_echo, None);

        // The attach acknowledgement reuses the variant but answers no create,
        // even for a session that was created under a launch id.
        dispatch_message(
            ClientMessage::AttachSessions {
                session_ids: vec![kept],
                dimensions: vec![viewport(80, 24)],
            },
            &mut ctx,
        )
        .await;
        let (attached, attach_echo) = next_frame_matching(&mut reader, created).await;
        assert_eq!(attached, kept);
        assert_eq!(attach_echo, None, "an attach acknowledgement must not claim a create");

        let live = server.workspace_manager.read().await.sessions_for_window(window_id);
        assert_eq!(live.len(), 2, "the refused create must leave no session behind");
        for session_id in live {
            dispatch_message(ClientMessage::CloseSession { session_id }, &mut ctx).await;
        }
    }

    /// A session that ended on its own leaves the live registry without a
    /// close. The sweep retires its env-store state, and leaves alone a
    /// session that is still running.
    // @lat: [[test#Test Harness#Env Store Session Lifecycle]]
    #[tokio::test]
    async fn the_sweep_retires_env_state_of_sessions_that_are_no_longer_live() {
        let fixture = transfer_fixture([None, None]).await;
        let env_store = &fixture.server.env_store;
        let (ended, running) = (fixture.left_session, fixture.right_session);
        // Baselines only: no persist is scheduled, so nothing here reaches
        // the keystore or the state directory.
        for session_id in [ended, running] {
            let baseline = crate::env_store::StartupBaseline {
                vars: BTreeMap::from([("HOME".to_owned(), "/home/me".to_owned())]),
                captured_at: std::time::Instant::now(),
            };
            env_store.record_baseline(session_id, baseline).await;
        }

        retire_ended_env_sessions(env_store, &fixture.server.live_sessions).await;
        assert!(env_store.has_baseline(ended).await && env_store.has_baseline(running).await);

        // What the exit funnel does to the registry when a shell exits.
        drop(fixture.server.live_sessions.write().await.remove(&ended));
        retire_ended_env_sessions(env_store, &fixture.server.live_sessions).await;
        assert!(!env_store.has_baseline(ended).await, "an ended session kept its environment");
        assert!(env_store.has_baseline(running).await, "a running session lost its baseline");
        assert_eq!(env_store.tracked_sessions().await, [running]);
    }

    /// An explicit close takes the session's env-store state with it. The
    /// store used to keep every closed session's baseline (its full exported
    /// environment), delta and persist scheduler until the server exited,
    /// and a scheduler left armed could write the envelope back after the
    /// close had deleted it.
    #[tokio::test]
    async fn explicit_close_forgets_the_sessions_env_store_state() {
        let (socket, _reader) = unix_stream_pair();
        let writer = test_shared_writer(socket);
        let window_id = WindowId::new();
        let participant = Participant::local(&writer);
        let shares = new_window_shares();
        shares.write().await.insert(
            window_id,
            WindowShare::new(
                participant,
                scribe_config::SharingMode::FreeForAll,
                scribe_config::ControlAcquisition::FreeClaim,
                None,
            ),
        );
        let server = transfer_server_state(
            Arc::new(RwLock::new(WorkspaceManager::new(Vec::new()))),
            new_live_session_registry(),
            shares,
        );
        let mut ctx =
            ClientDispatchContext { server: &server, writer: &writer, window_id, is_remote: false };
        for _ in 0..2 {
            let create = ClientMessage::CreateSession {
                workspace_id: WorkspaceId::new(),
                split_direction: None,
                cwd: None,
                size: Some(viewport(80, 24)),
                command: Some(vec!["/bin/cat".into()]),
                ai_launch: None,
                shell_tool: None,
                env_envelope_id: None,
            };
            dispatch_message(create, &mut ctx).await;
        }
        let ids = server.workspace_manager.read().await.sessions_for_window(window_id);
        assert_eq!(ids.len(), 2);
        // Baseline and delta only: no persist is scheduled, so nothing here
        // reaches the keystore or the state directory.
        for &session_id in &ids {
            let baseline = crate::env_store::StartupBaseline {
                vars: std::collections::BTreeMap::from([("PATH".to_owned(), "/bin".to_owned())]),
                captured_at: std::time::Instant::now(),
            };
            server.env_store.record_baseline(session_id, baseline).await;
            let change = crate::env_store::EnvChangeEvent {
                added: vec![("FOO".to_owned(), "bar".to_owned())],
                removed: Vec::new(),
            };
            assert!(server.env_store.fold_event(session_id, change).await);
        }

        dispatch_message(ClientMessage::CloseSession { session_id: ids[0] }, &mut ctx).await;
        assert!(!server.env_store.has_baseline(ids[0]).await, "CloseSession must forget");
        assert!(server.env_store.current_delta(ids[0]).await.is_none());
        assert!(server.env_store.has_baseline(ids[1]).await, "an open session keeps its state");

        dispatch_message(ClientMessage::CloseWindow { window_id }, &mut ctx).await;
        assert!(!server.env_store.has_baseline(ids[1]).await, "CloseWindow must forget");
        assert!(server.env_store.current_delta(ids[1]).await.is_none());
    }

    #[tokio::test]
    async fn beads_detail_and_flow_reject_remote_viewers_and_mismatched_workspaces() {
        let base = Path::new("/work");
        let repo = base.join("scribe");
        let window_id = WindowId::new();
        let shared_window = WindowId::new();
        let other_window = WindowId::new();
        let local = test_writer();
        let shared_owner = test_writer();
        let remote = test_writer();
        let mut share = WindowShare::new(
            Participant::local(&shared_owner),
            scribe_config::SharingMode::FreeForAll,
            scribe_config::ControlAcquisition::FreeClaim,
            None,
        );
        share.add_participant(Participant::new(
            &remote,
            ControllerIdentity::Remote { device_name: "peer".to_owned() },
            ParticipantTransport::Remote,
        ));
        let shares = new_window_shares();
        {
            let mut shares = shares.write().await;
            shares
                .insert(window_id, WindowShare::new_single_controller(Participant::local(&local)));
            shares.insert(shared_window, share);
        }

        let mut manager = WorkspaceManager::new(vec![base.to_path_buf()]);
        let workspace_id = manager.create_workspace();
        let session_id = SessionId::new();
        manager.add_session(workspace_id, session_id, None);
        manager.assign_session_to_window(window_id, session_id);
        manager.on_cwd_changed(session_id, &repo.join("src"));
        let manager = Arc::new(RwLock::new(manager));

        assert_eq!(
            // Flow calls this exact helper, so the local-owner and workspace
            // proof covers both request types without a second authorization path.
            beads_detail_request_root(
                &manager,
                &shares,
                BeadsDetailRequest { window_id, writer: &local, is_remote: false, workspace_id },
            )
            .await,
            Some(repo)
        );
        {
            let shares = shares.read().await;
            let shared_window_state = shares.get(&shared_window);
            assert!(!beads_detail_connection_available(shared_window_state, &shared_owner, false));
            assert!(!beads_detail_connection_available(shared_window_state, &remote, true));
        }
        assert!(
            beads_detail_request_root(
                &manager,
                &shares,
                BeadsDetailRequest {
                    window_id: other_window,
                    writer: &local,
                    is_remote: false,
                    workspace_id,
                },
            )
            .await
            .is_none()
        );
    }

    // @lat: [[protocol#Client Messages#Beads issue writes]]
    #[tokio::test]
    async fn beads_writes_require_the_shown_root_and_acknowledge_only_the_requester() {
        let window_id = WindowId::new();
        // A path beneath this executable cannot be a directory or invoke bd.
        let base = std::env::current_exe().unwrap();
        let root = base.join("missing");
        let other = base.join("other");
        let mut manager = WorkspaceManager::new(vec![base]);
        let workspace = add_ci_workspace(&mut manager, window_id, &root);
        let session = manager.sessions_for_window(window_id)[0];
        let (writer, mut client) = ci_test_writer();
        let shares = new_window_shares();
        shares.write().await.insert(window_id, ci_share(&writer, false));
        let server = transfer_server_state(
            Arc::new(RwLock::new(manager)),
            new_live_session_registry(),
            shares,
        );
        let context =
            ClientDispatchContext { server: &server, writer: &writer, window_id, is_remote: false };
        let write = |workspace_id, guard| {
            handle_beads_issue_write(
                (workspace_id, guard),
                "issue".into(),
                BeadsIssueWrite::Claim,
                BeadsIssueWriteGuards::default(),
                &context,
            )
        };

        // A foreign workspace gets nothing, even for a missing guard.
        write(WorkspaceId::new(), None).await;
        for guard in [None, Some(other.clone())] {
            write(workspace, guard.clone()).await;
            assert!(matches!(next_frame(&mut client, "guard refusal").await,
                ServerMessage::BeadsIssueWriteResult { workspace_id, issue_id, project_root,
                    result: BeadsIssueWriteResult::PreconditionFailed }
                    if workspace_id == workspace && issue_id == "issue" && project_root == guard));
        }

        let pending = write(workspace, Some(root.clone()));
        tokio::pin!(pending);
        let held = park_beads_write_before_its_result(&server, pending.as_mut()).await;
        server.workspace_manager.write().await.on_cwd_changed(session, &other);
        drop(held);
        pending.await;
        assert!(matches!(next_frame(&mut client, "write outcome after switch").await,
            ServerMessage::BeadsIssueWriteResult { project_root: Some(path),
                result: BeadsIssueWriteResult::Failed { .. }, .. } if path == root));

        let second_write = write(workspace, Some(other));
        tokio::pin!(second_write);
        let mut displaced =
            park_beads_write_before_its_result(&server, second_write.as_mut()).await;
        let (replacement, mut replacement_client) = ci_test_writer();
        displaced.insert(window_id, ci_share(&replacement, false));
        drop(displaced);
        second_write.await;
        for (sink, reader) in [(&writer, &mut client), (&replacement, &mut replacement_client)] {
            send_message(sink, &ServerMessage::QuitRequested).await;
            assert!(matches!(next_frame(reader, "sentinel").await, ServerMessage::QuitRequested));
        }
    }

    /// Run a Beads write up to the point where it sends its result and hold it
    /// there, by returning the window-share write guard it is waiting behind.
    ///
    /// The handler checks the request under one share read guard and sends the
    /// result under a second. A writer queued while it holds the first is
    /// granted the lock when that guard drops, and tokio's `RwLock` is fair, so
    /// the handler's second read waits behind it. Holding the workspace manager
    /// is what keeps the handler inside its first guard long enough to queue.
    async fn park_beads_write_before_its_result<'a, F>(
        server: &'a IpcServerState,
        mut write: std::pin::Pin<&mut F>,
    ) -> tokio::sync::RwLockWriteGuard<'a, HashMap<WindowId, WindowShare>>
    where
        F: std::future::Future<Output = ()>,
    {
        let workspaces = server.workspace_manager.write().await;
        assert!(futures_util::poll!(write.as_mut()).is_pending());
        let shares = server.window_shares.write();
        tokio::pin!(shares);
        assert!(futures_util::poll!(shares.as_mut()).is_pending());
        drop(workspaces);
        assert!(futures_util::poll!(write.as_mut()).is_pending());
        shares.await
    }

    /// A frame the server cannot decode costs only that frame, whether its
    /// type is one this build has no name for or one it knows with a body it
    /// cannot read: the payload was consumed whole, so the loop reads on and
    /// still answers the request behind it.
    // @lat: [[server#Server#Startup#Frame Error Policy]]
    #[tokio::test]
    async fn the_message_loop_reads_past_frames_it_cannot_decode() {
        #[derive(serde::Serialize)]
        #[serde(tag = "type")]
        enum NewerClient {
            FromTheFuture { detail: String },
            CloseSession { session_id: u8 },
        }
        let window_id = WindowId::new();
        let (writer, mut client) = ci_test_writer();
        let shares = new_window_shares();
        shares.write().await.insert(window_id, ci_share(&writer, false));
        let server = transfer_server_state(
            Arc::new(RwLock::new(WorkspaceManager::new(Vec::new()))),
            new_live_session_registry(),
            shares,
        );
        let conn = ConnState { server: &server, writer: &writer };
        let (mut frames, mut reader) = tokio::io::duplex(4096);
        let serving = Box::pin(run_client_message_loop(&mut reader, window_id, conn, None));

        write_message(&mut frames, &NewerClient::FromTheFuture { detail: "x".into() })
            .await
            .unwrap();
        write_message(&mut frames, &NewerClient::CloseSession { session_id: 7 }).await.unwrap();
        write_message(&mut frames, &ClientMessage::ListWindows).await.unwrap();
        drop(frames);

        let exit = tokio::time::timeout(std::time::Duration::from_secs(3), serving).await;
        assert!(matches!(exit, Ok(LoopExit::Disconnected)), "the loop stopped early");
        assert!(matches!(
            next_frame(&mut client, "window list").await,
            ServerMessage::WindowList { .. }
        ));
    }

    /// A Beads request that waits on `bd` must not hold the frames behind it:
    /// the loop queues it for the connection's lane and reads on, and the
    /// lane still answers in send order.
    #[tokio::test]
    async fn a_stalled_beads_request_does_not_hold_the_connection_loop() {
        let window_id = WindowId::new();
        // A path beneath this executable cannot be a directory or invoke bd.
        let base = std::env::current_exe().unwrap();
        let mut manager = WorkspaceManager::new(vec![base.clone()]);
        let workspace_id = add_ci_workspace(&mut manager, window_id, &base.join("missing"));
        let (writer, mut client) = ci_test_writer();
        let shares = new_window_shares();
        shares.write().await.insert(window_id, ci_share(&writer, false));
        let server = transfer_server_state(
            Arc::new(RwLock::new(manager)),
            new_live_session_registry(),
            shares,
        );
        let conn = ConnState { server: &server, writer: &writer };
        let (mut frames, mut reader) = tokio::io::duplex(4096);
        let serving = run_client_message_loop(&mut reader, window_id, conn, None);
        tokio::pin!(serving);
        assert!(futures_util::poll!(&mut serving).is_pending());

        // A write without the shown root is refused without reaching `bd`, and
        // the handler reads the window's share before it refuses. Holding the
        // share registry therefore stalls the request the way a slow `bd` would.
        let held = server.window_shares.write().await;
        for issue_id in ["first", "second"] {
            let write = ClientMessage::BeadsIssueWrite {
                workspace_id,
                issue_id: issue_id.into(),
                verb: BeadsIssueWrite::Claim,
                guards: BeadsIssueWriteGuards::default(),
                expected_project_root: None,
            };
            write_message(&mut frames, &write).await.unwrap();
        }
        drop(frames);

        // The loop reads past both stalled writes to the end of the stream.
        let exit = tokio::time::timeout(std::time::Duration::from_secs(3), serving).await;
        assert!(
            matches!(exit, Ok(LoopExit::Disconnected)),
            "the loop waited behind a stalled Beads request"
        );

        drop(held);
        for expected in ["first", "second"] {
            assert!(matches!(next_frame(&mut client, "write refusal").await,
                ServerMessage::BeadsIssueWriteResult { issue_id,
                    result: BeadsIssueWriteResult::PreconditionFailed, .. }
                    if issue_id == expected));
        }
    }

    // @lat: [[lat.md/test#Test Harness#Server handoff#Upgrade takeover replaces a live socket]]
    #[tokio::test]
    async fn upgrade_takeover_replaces_a_live_socket_in_place() {
        let dir = std::env::temp_dir().join(format!("scribe-takeover-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("server.sock");
        drop(std::fs::remove_file(&path));
        let staging = staging_socket_path(&path);
        drop(std::fs::remove_file(&staging));

        // Stand in for the old server: bound and listening, exactly as it still
        // is when the receiver takes the path over ahead of the handoff ACK.
        let old = std::os::unix::net::UnixListener::bind(&path).expect("old server binds");
        // Stand in for a receiver killed after staging its socket but before
        // rename. The next receiver must clear this orphan before binding.
        let stale = std::os::unix::net::UnixListener::bind(&staging).expect("stale staging binds");

        let (lock, successor) =
            acquire_server_socket(&path, true).expect("takeover over a live socket");

        assert!(lock.is_none(), "an upgrade receiver must not take the singleton lock");
        assert!(!staging_socket_path(&path).exists(), "staging socket left behind");
        assert!(path.exists(), "the socket path must survive the takeover");

        // The path now routes to the successor. Proving the old listener is
        // bypassed is the point: its inode is orphaned by the rename, so a
        // client that connects after the takeover can only reach the new server.
        let _client =
            std::os::unix::net::UnixStream::connect(&path).expect("connect after takeover");
        successor.accept().await.expect("successor accepts the connection");
        old.set_nonblocking(true).expect("nonblocking");
        assert!(old.accept().is_err(), "the orphaned listener must receive nothing");
        stale.set_nonblocking(true).expect("nonblocking");
        assert!(stale.accept().is_err(), "the stale staging listener must receive nothing");

        drop(old);
        drop(stale);
        drop(std::fs::remove_dir_all(&dir));
    }

    // @lat: [[lat.md/server#Server#Sessions#Retained Prompt History#Retained prompt history]]
    #[test]
    fn retained_prompt_history_latches_the_first_and_tracks_the_latest() {
        use std::time::{Duration, UNIX_EPOCH};

        let mut state: Option<scribe_common::protocol::SessionPromptState> = None;
        let at = UNIX_EPOCH + Duration::from_secs(1_700_000_000);

        state.get_or_insert_with(Default::default).record_prompt("build the thing", at);
        state
            .get_or_insert_with(Default::default)
            .record_prompt("now ship it", at + Duration::from_secs(30));

        let mut prompts = state.expect("a submitted prompt creates the record");
        assert_eq!(prompts.prompt_count, 2);
        assert_eq!(prompts.first_prompt.as_deref(), Some("build the thing"));
        assert_eq!(prompts.latest_prompt.as_deref(), Some("now ship it"));
        assert_eq!(prompts.latest_prompt_at, Some(1_700_000_030));

        // The run ends: the timer freezes once and idle edges do not push it.
        prompts.note_prompt_progress(&AiState::IdlePrompt, at + Duration::from_secs(75));
        prompts.note_prompt_progress(&AiState::WaitingForInput, at + Duration::from_mins(10));
        assert_eq!(prompts.latest_prompt_finished_at, Some(1_700_000_075));

        // Back to work: the timer runs again.
        prompts.note_prompt_progress(&AiState::Processing, at + Duration::from_mins(12));
        assert_eq!(prompts.latest_prompt_finished_at, None);
    }

    fn unix_stream_pair() -> (tokio::net::UnixStream, tokio::net::UnixStream) {
        let (left, right) = StdUnixStream::pair().unwrap();
        left.set_nonblocking(true).unwrap();
        right.set_nonblocking(true).unwrap();
        (
            tokio::net::UnixStream::from_std(left).unwrap(),
            tokio::net::UnixStream::from_std(right).unwrap(),
        )
    }

    fn ci_test_writer() -> (SharedWriter, tokio::net::UnixStream) {
        let (server, client) = unix_stream_pair();
        let (_read, write) = tokio::io::split(server);
        (test_shared_writer(write), client)
    }

    fn ci_share(writer: &SharedWriter, capable: bool) -> WindowShare {
        let mut participant = Participant::local(writer);
        if capable {
            participant.ci =
                Some(ci_replay::CiSubscription::new(SharedCiViews::default(), writer.queue()));
        }
        WindowShare::new_single_controller(participant)
    }

    fn agent_share(writer: &SharedWriter, capable: bool) -> WindowShare {
        let controller = ControllerIdentity::Local;
        let claim = HelloClaim {
            requested_window_id: None,
            intent: ClaimIntent::Plain,
            terminal_images: TerminalImageCapabilities::default(),
            controller: &controller,
        };
        writer.queue().set_capability(Cap::AgentApi, capable);
        WindowShare::new_single_controller(Participant::from_claim(&claim, writer))
    }

    fn add_ci_workspace(
        manager: &mut WorkspaceManager,
        window_id: WindowId,
        cwd: &Path,
    ) -> WorkspaceId {
        let workspace_id = manager.create_workspace();
        let session_id = SessionId::new();
        manager.add_session(workspace_id, session_id, None);
        manager.assign_session_to_window(window_id, session_id);
        manager.on_cwd_changed(session_id, cwd);
        workspace_id
    }

    // @lat: [[test#Test Harness#E2E Functional Tests#Real Beads Board Refresh#Server Beads Issue Writes#Root fan-out]]
    #[tokio::test]
    async fn beads_board_refresh_reaches_each_authorized_same_root_workspace() {
        let base = Path::new("/work");
        let repo = base.join("scribe");
        let other_repo = base.join("other");
        let first_window = WindowId::new();
        let second_window = WindowId::new();
        let other_window = WindowId::new();
        let mut manager = WorkspaceManager::new(vec![base.to_path_buf()]);
        let first_workspace = add_ci_workspace(&mut manager, first_window, &repo.join("src"));
        let second_workspace = add_ci_workspace(&mut manager, second_window, &repo.join("tests"));
        let other_workspace = add_ci_workspace(&mut manager, other_window, &other_repo.join("src"));
        let manager = Arc::new(RwLock::new(manager));

        let (first_writer, mut first_client) = ci_test_writer();
        let (second_writer, mut second_client) = ci_test_writer();
        let (other_writer, mut other_client) = ci_test_writer();
        let shares = new_window_shares();
        {
            let mut shares = shares.write().await;
            shares.insert(first_window, ci_share(&first_writer, false));
            shares.insert(second_window, ci_share(&second_writer, false));
            shares.insert(other_window, ci_share(&other_writer, false));
        }

        push_beads_board_for_root(
            &manager,
            &shares,
            &repo,
            BeadsBoardState::Unavailable { message: "refreshed".into() },
            // The original requester has since switched to a different project.
            Some((other_window, other_workspace, Arc::clone(&other_writer))),
        )
        .await;

        for (client, expected_workspace) in
            [(&mut first_client, first_workspace), (&mut second_client, second_workspace)]
        {
            let message: ServerMessage = read_message(client).await.unwrap();
            assert!(matches!(
                message,
                ServerMessage::BeadsBoard {
                    workspace_id,
                    protocol_version: BEADS_BOARD_PROTOCOL_VERSION,
                    state: BeadsBoardState::Unavailable { message },
                } if workspace_id == expected_workspace && message == "refreshed"
            ));
        }
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(20),
                read_message::<ServerMessage, _>(&mut other_client),
            )
            .await
            .is_err(),
            "a workspace rooted in another repo received the Beads board"
        );
    }

    fn ci_state(head_sha: &str) -> CiRunState {
        CiRunState {
            repository: "acme/scribe".into(),
            head_sha: head_sha.into(),
            branch: "main".into(),
            workflows: Vec::new(),
            rollup: CiRunStatus::Queued,
            observed_at_epoch_secs: None,
            replay: false,
            stale: false,
        }
    }

    #[tokio::test]
    async fn agent_frames_reach_only_participants_that_advertise_agent_api() {
        let capable_window = WindowId::new();
        let incapable_window = WindowId::new();
        let (capable_writer, mut capable_client) = ci_test_writer();
        let (incapable_writer, mut incapable_client) = ci_test_writer();
        let shares = new_window_shares();
        {
            let mut shares = shares.write().await;
            shares.insert(capable_window, agent_share(&capable_writer, true));
            shares.insert(incapable_window, agent_share(&incapable_writer, false));
        }

        let activity = ServerMessage::AgentActivity { session_id: SessionId::new(), active: true };
        super::send_agent_api_message(&shares, capable_window, &activity).await;
        super::send_agent_api_message(&shares, incapable_window, &activity).await;
        assert!(matches!(
            read_message(&mut capable_client).await.unwrap(),
            ServerMessage::AgentActivity { active: true, .. }
        ));
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(20),
                read_message::<ServerMessage, _>(&mut incapable_client),
            )
            .await
            .is_err()
        );

        let prompt = ServerMessage::AgentPromptRequest {
            prompt_id: scribe_common::protocol::PromptId(9),
            agent_label: "test-agent".into(),
            capability: scribe_common::agent::AgentCapability::ReadMetadata,
            target: "server".into(),
            context: scribe_common::protocol::AgentPromptContext::default(),
        };
        super::send_agent_api_message(&shares, capable_window, &prompt).await;
        super::send_agent_api_message(&shares, incapable_window, &prompt).await;
        assert!(matches!(
            read_message(&mut capable_client).await.unwrap(),
            ServerMessage::AgentPromptRequest {
                prompt_id: scribe_common::protocol::PromptId(9),
                ..
            }
        ));
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(20),
                read_message::<ServerMessage, _>(&mut incapable_client),
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn agent_prompts_route_to_the_later_sorted_origin_window() {
        let earlier_window: WindowId =
            "00000000-0000-0000-0000-000000000001".parse().expect("valid earlier window id");
        let origin_window: WindowId =
            "ffffffff-ffff-ffff-ffff-ffffffffffff".parse().expect("valid origin window id");
        let origin_session = SessionId::new();
        let mut manager = WorkspaceManager::new(Vec::new());
        let workspace = manager.create_workspace();
        manager.add_session(workspace, origin_session, None);
        manager.assign_session_to_window(origin_window, origin_session);
        let manager = Arc::new(RwLock::new(manager));

        let (earlier_writer, mut earlier_client) = ci_test_writer();
        let (origin_writer, mut origin_client) = ci_test_writer();
        let shares = new_window_shares();
        {
            let mut shares = shares.write().await;
            shares.insert(earlier_window, agent_share(&earlier_writer, true));
            shares.insert(origin_window, agent_share(&origin_writer, true));
        }
        let request = scribe_common::agent::AgentRequest::World {
            request_id: 1,
            agent_label: "origin-test".into(),
            origin_session_id: Some(origin_session),
            progress_ack: true,
            ai_background_wait: true,
        };

        let mut server =
            transfer_server_state(manager, super::new_live_session_registry(), Arc::clone(&shares));
        server.agent_api =
            crate::agent_api::AgentApiState::new(scribe_common::config::AgentApiConfig {
                read_metadata: scribe_common::agent::AgentPolicyMode::Prompt,
                ..scribe_common::config::AgentApiConfig::default()
            });
        let (request_writer, mut request_client) = ci_test_writer();
        let dispatch = super::handle_transient_agent_request(&server, &request_writer, &request);
        tokio::pin!(dispatch);
        tokio::select! {
            () = &mut dispatch => panic!("prompted request completed before acknowledgement"),
            message = read_message::<ServerMessage, _>(&mut request_client) => assert!(matches!(
                message.unwrap(),
                ServerMessage::AgentRequestAccepted { request_id: 1 }
            )),
        }
        let prompt_id = tokio::select! {
            () = &mut dispatch => panic!("prompted request completed before delivery"),
            message = read_message::<ServerMessage, _>(&mut origin_client) => {
                let ServerMessage::AgentPromptRequest { prompt_id, capability, .. } =
                    message.expect("read origin prompt")
                else {
                    panic!("expected agent prompt request");
                };
                assert_eq!(capability, scribe_common::agent::AgentCapability::ReadMetadata);
                prompt_id
            }
        };
        assert!(
            server
                .agent_api
                .resolve_prompt(prompt_id, scribe_common::protocol::ClipboardDecision::AllowOnce,)
        );
        dispatch.await;
        assert!(matches!(
            read_message(&mut request_client).await.unwrap(),
            ServerMessage::AgentResponse(response) if response.result.is_ok()
        ));
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(20),
                read_message::<ServerMessage, _>(&mut earlier_client),
            )
            .await
            .is_err(),
            "a capable but non-origin window received the prompt"
        );
    }

    #[tokio::test]
    async fn agent_action_dispatch_emits_progress_ack_before_completion() {
        let window_id = WindowId::new();
        let manager = Arc::new(RwLock::new(WorkspaceManager::new(Vec::new())));
        let (action_writer, mut action_client) = ci_test_writer();
        let shares = new_window_shares();
        shares.write().await.insert(window_id, agent_share(&action_writer, true));
        let mut server =
            transfer_server_state(manager, super::new_live_session_registry(), Arc::clone(&shares));
        server.agent_api =
            crate::agent_api::AgentApiState::new(scribe_common::config::AgentApiConfig {
                dispatch_action: scribe_common::agent::AgentPolicyMode::Allow,
                ..scribe_common::config::AgentApiConfig::default()
            });
        let request = scribe_common::agent::AgentRequest::DispatchAction {
            request_id: 2,
            agent_label: "action-test".into(),
            origin_session_id: None,
            progress_ack: true,
            action: AutomationAction::OpenSettings,
            window: Some(window_id),
        };
        let (request_writer, mut request_client) = ci_test_writer();
        let dispatch = super::handle_transient_agent_request(&server, &request_writer, &request);
        tokio::pin!(dispatch);

        tokio::select! {
            () = &mut dispatch => panic!("action request completed before acknowledgement"),
            message = read_message::<ServerMessage, _>(&mut request_client) => assert!(matches!(
                message.unwrap(),
                ServerMessage::AgentRequestAccepted { request_id: 2 }
            )),
        }
        let (correlation_id, action) = tokio::select! {
            () = &mut dispatch => panic!("action request completed before dispatch"),
            message = read_message::<ServerMessage, _>(&mut action_client) => match message.unwrap() {
                ServerMessage::RunActionCorrelated { correlation_id, action } => (correlation_id, action),
                message => panic!("expected correlated action, got {message:?}"),
            },
        };
        assert!(matches!(action, AutomationAction::OpenSettings));
        assert!(server.agent_api.complete_action(
            action_client_key(&action_writer),
            correlation_id,
            scribe_common::agent::AgentActionOutcome::Completed,
            None,
        ));
        dispatch.await;
        assert!(matches!(
            read_message::<ServerMessage, _>(&mut request_client).await.unwrap(),
            ServerMessage::AgentResponse(response) if response.result.is_ok()
        ));
    }

    #[tokio::test]
    async fn agent_prompts_deny_when_the_known_origin_window_is_incapable() {
        let origin_window = WindowId::new();
        let fallback_window = WindowId::new();
        let origin_session = SessionId::new();
        let mut manager = WorkspaceManager::new(Vec::new());
        let workspace = manager.create_workspace();
        manager.add_session(workspace, origin_session, None);
        manager.assign_session_to_window(origin_window, origin_session);
        let manager = Arc::new(RwLock::new(manager));

        let (origin_writer, mut origin_client) = ci_test_writer();
        let (fallback_writer, mut fallback_client) = ci_test_writer();
        let shares = new_window_shares();
        {
            let mut shares = shares.write().await;
            shares.insert(origin_window, agent_share(&origin_writer, false));
            shares.insert(fallback_window, agent_share(&fallback_writer, true));
        }
        let request = scribe_common::agent::AgentRequest::World {
            request_id: 2,
            agent_label: "origin-test".into(),
            origin_session_id: Some(origin_session),
            progress_ack: false,
            ai_background_wait: true,
        };

        assert!(
            super::local_agent_api_writer_for_request(&shares, &manager, &request).await.is_none(),
            "an incapable origin must not fall back to another window"
        );

        let mut server =
            transfer_server_state(manager, super::new_live_session_registry(), Arc::clone(&shares));
        server.agent_api =
            crate::agent_api::AgentApiState::new(scribe_common::config::AgentApiConfig {
                read_metadata: scribe_common::agent::AgentPolicyMode::Prompt,
                ..scribe_common::config::AgentApiConfig::default()
            });
        let (request_writer, mut request_client) = ci_test_writer();
        super::handle_transient_agent_request(&server, &request_writer, &request).await;
        assert!(matches!(
            read_message(&mut request_client).await.unwrap(),
            ServerMessage::AgentResponse(response)
                if matches!(response.result, Err(scribe_common::agent::AgentError::Denied { .. }))
        ));
        for client in [&mut origin_client, &mut fallback_client] {
            assert!(
                tokio::time::timeout(
                    std::time::Duration::from_millis(20),
                    read_message::<ServerMessage, _>(client),
                )
                .await
                .is_err(),
                "known incapable origin must not prompt another window"
            );
        }
    }

    /// Stand up a prompt-mode agent server with one capable and one incapable
    /// local window, and start the withdrawal forwarder against it.
    async fn agent_dismiss_fixture(
        prompt_timeout_ms: u64,
    ) -> (IpcServerState, tokio::net::UnixStream, tokio::net::UnixStream) {
        let capable_window = WindowId::new();
        let incapable_window = WindowId::new();
        let (capable_writer, capable_client) = ci_test_writer();
        let (incapable_writer, incapable_client) = ci_test_writer();
        let shares = new_window_shares();
        {
            let mut shares = shares.write().await;
            shares.insert(capable_window, agent_share(&capable_writer, true));
            shares.insert(incapable_window, agent_share(&incapable_writer, false));
        }
        let manager = Arc::new(RwLock::new(WorkspaceManager::new(Vec::new())));
        let mut server = transfer_server_state(manager, super::new_live_session_registry(), shares);
        server.agent_api =
            crate::agent_api::AgentApiState::new(scribe_common::config::AgentApiConfig {
                read_metadata: scribe_common::agent::AgentPolicyMode::Prompt,
                prompt_timeout_ms,
                ..scribe_common::config::AgentApiConfig::default()
            });
        super::spawn_agent_prompt_dismiss_forwarder(&server);
        (server, capable_client, incapable_client)
    }

    fn originless_world_request(request_id: u64) -> scribe_common::agent::AgentRequest {
        scribe_common::agent::AgentRequest::World {
            request_id,
            agent_label: "dismiss-test".into(),
            origin_session_id: None,
            progress_ack: false,
            ai_background_wait: true,
        }
    }

    #[tokio::test]
    async fn an_expired_agent_prompt_is_withdrawn_from_capable_local_windows() {
        let (server, mut capable_client, mut incapable_client) = agent_dismiss_fixture(60).await;
        let request = originless_world_request(1);
        let (request_writer, _request_client) = ci_test_writer();

        let dispatch = super::handle_transient_agent_request(&server, &request_writer, &request);
        tokio::pin!(dispatch);
        let prompt_id = tokio::select! {
            () = &mut dispatch => panic!("prompted request completed before delivery"),
            message = read_message::<ServerMessage, _>(&mut capable_client) => {
                let ServerMessage::AgentPromptRequest { prompt_id, .. } =
                    message.expect("read prompt")
                else {
                    panic!("expected agent prompt request");
                };
                prompt_id
            }
        };
        // The prompt times out unanswered; the dialog is still on screen.
        dispatch.await;

        assert!(matches!(
            read_message::<ServerMessage, _>(&mut capable_client).await.unwrap(),
            ServerMessage::AgentPromptDismiss { prompt_id: dismissed } if dismissed == prompt_id
        ));
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(20),
                read_message::<ServerMessage, _>(&mut incapable_client),
            )
            .await
            .is_err(),
            "a window that never advertised agent_api must not receive withdrawals"
        );
    }

    #[tokio::test]
    async fn a_policy_refresh_withdraws_the_prompts_it_cancels() {
        let (server, mut capable_client, mut incapable_client) =
            agent_dismiss_fixture(60_000).await;
        let request = originless_world_request(2);
        let (request_writer, _request_client) = ci_test_writer();

        let dispatch = super::handle_transient_agent_request(&server, &request_writer, &request);
        tokio::pin!(dispatch);
        let prompt_id = tokio::select! {
            () = &mut dispatch => panic!("prompted request completed before delivery"),
            message = read_message::<ServerMessage, _>(&mut capable_client) => {
                let ServerMessage::AgentPromptRequest { prompt_id, .. } =
                    message.expect("read prompt")
                else {
                    panic!("expected agent prompt request");
                };
                prompt_id
            }
        };

        server.agent_api.refresh_policy(scribe_common::config::AgentApiConfig {
            read_metadata: scribe_common::agent::AgentPolicyMode::Prompt,
            ..scribe_common::config::AgentApiConfig::default()
        });
        dispatch.await;

        assert!(matches!(
            read_message::<ServerMessage, _>(&mut capable_client).await.unwrap(),
            ServerMessage::AgentPromptDismiss { prompt_id: dismissed } if dismissed == prompt_id
        ));
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(20),
                read_message::<ServerMessage, _>(&mut incapable_client),
            )
            .await
            .is_err(),
            "a window that never advertised agent_api must not receive withdrawals"
        );
    }

    #[tokio::test]
    async fn a_session_prompt_carries_origin_and_target_display_context() {
        let (sink_writer, _sink_client) = ci_test_writer();
        let (session_id, live_sessions, _slaves) =
            live_session_with_sink(80, 24, &sink_writer).await;
        {
            let mut sessions = live_sessions.write().await;
            let session = sessions.get_mut(&session_id).expect("live session");
            session.meta.title = Some(String::from("nvim"));
            session.meta.cwd = Some(std::path::PathBuf::from("/home/dev/scribe"));
            session.meta.task_label = Some(String::from("fix the consent dialog"));
        }

        let window_id = WindowId::new();
        let mut manager = WorkspaceManager::new(Vec::new());
        let workspace = manager.create_workspace();
        manager.add_session(workspace, session_id, None);
        manager.assign_session_to_window(window_id, session_id);
        let manager = Arc::new(RwLock::new(manager));
        let (prompt_writer, mut prompt_client) = ci_test_writer();
        let shares = new_window_shares();
        shares.write().await.insert(window_id, agent_share(&prompt_writer, true));

        let mut server = transfer_server_state(manager, live_sessions, shares);
        server.agent_api =
            crate::agent_api::AgentApiState::new(scribe_common::config::AgentApiConfig {
                read_content: scribe_common::agent::AgentPolicyMode::Prompt,
                ..scribe_common::config::AgentApiConfig::default()
            });
        let request = scribe_common::agent::AgentRequest::ReadScreen {
            request_id: 3,
            agent_label: "context-test".into(),
            origin_session_id: Some(session_id),
            progress_ack: false,
            session_id,
            scrollback_lines: None,
        };
        let (request_writer, _request_client) = ci_test_writer();

        let dispatch = super::handle_transient_agent_request(&server, &request_writer, &request);
        tokio::pin!(dispatch);
        let (prompt_id, context) = tokio::select! {
            () = &mut dispatch => panic!("prompted request completed before delivery"),
            message = read_message::<ServerMessage, _>(&mut prompt_client) => {
                let ServerMessage::AgentPromptRequest { prompt_id, context, .. } =
                    message.expect("read prompt")
                else {
                    panic!("expected agent prompt request");
                };
                (prompt_id, context)
            }
        };

        assert_eq!(context.origin_title.as_deref(), Some("nvim"));
        assert_eq!(context.origin_cwd.as_deref(), Some("/home/dev/scribe"));
        assert_eq!(context.origin_task_label.as_deref(), Some("fix the consent dialog"));
        assert_eq!(context.target_description.as_deref(), Some("nvim — /home/dev/scribe"));

        assert!(
            server
                .agent_api
                .resolve_prompt(prompt_id, scribe_common::protocol::ClipboardDecision::DenyOnce)
        );
        dispatch.await;
    }

    #[tokio::test]
    async fn a_dispatch_action_prompt_carries_the_action_name_and_window() {
        let window_id = WindowId::new();
        let (prompt_writer, mut prompt_client) = ci_test_writer();
        let shares = new_window_shares();
        shares.write().await.insert(window_id, agent_share(&prompt_writer, true));
        let manager = Arc::new(RwLock::new(WorkspaceManager::new(Vec::new())));
        let mut server = transfer_server_state(manager, super::new_live_session_registry(), shares);
        server.agent_api =
            crate::agent_api::AgentApiState::new(scribe_common::config::AgentApiConfig {
                dispatch_action: scribe_common::agent::AgentPolicyMode::Prompt,
                ..scribe_common::config::AgentApiConfig::default()
            });
        let request = scribe_common::agent::AgentRequest::DispatchAction {
            request_id: 4,
            agent_label: "action-context-test".into(),
            origin_session_id: None,
            progress_ack: false,
            action: AutomationAction::OpenSettings,
            window: Some(window_id),
        };
        let (request_writer, _request_client) = ci_test_writer();

        let dispatch = super::handle_transient_agent_request(&server, &request_writer, &request);
        tokio::pin!(dispatch);
        let (prompt_id, context) = tokio::select! {
            () = &mut dispatch => panic!("prompted request completed before delivery"),
            message = read_message::<ServerMessage, _>(&mut prompt_client) => {
                let ServerMessage::AgentPromptRequest { prompt_id, context, .. } =
                    message.expect("read prompt")
                else {
                    panic!("expected agent prompt request");
                };
                (prompt_id, context)
            }
        };

        assert_eq!(
            context.target_description.as_deref(),
            Some(format!("Open settings in {window_id}").as_str())
        );
        // An external CLI caller has no origin session to name.
        assert_eq!(context.origin_title, None);

        assert!(
            server
                .agent_api
                .resolve_prompt(prompt_id, scribe_common::protocol::ClipboardDecision::DenyOnce)
        );
        dispatch.await;
    }

    #[test]
    fn a_dispatch_action_prompt_names_the_action_and_its_window() {
        let window_id = WindowId::new();
        assert_eq!(
            super::describe_target_action(
                &AutomationAction::OpenSettings,
                Some(window_id),
                &[String::from("scribe")],
            ),
            "Open settings in scribe"
        );
        // An unnamed workspace still identifies the window it targets.
        assert_eq!(
            super::describe_target_action(&AutomationAction::CloseTab, Some(window_id), &[]),
            format!("Close the tab in {window_id}")
        );
        // A server-targeted action names no window because it has none.
        assert_eq!(
            super::describe_target_action(
                &AutomationAction::SwitchProfile { name: String::from("work") },
                None,
                &[],
            ),
            "Switch to profile work"
        );
    }

    #[tokio::test]
    async fn agent_activity_transitions_route_to_the_owning_windows_capable_participants() {
        let capable_window = WindowId::new();
        let incapable_window = WindowId::new();
        let mut manager = WorkspaceManager::new(Vec::new());
        let capable_session = SessionId::new();
        let capable_workspace = manager.create_workspace();
        manager.add_session(capable_workspace, capable_session, None);
        manager.assign_session_to_window(capable_window, capable_session);
        let incapable_session = SessionId::new();
        let incapable_workspace = manager.create_workspace();
        manager.add_session(incapable_workspace, incapable_session, None);
        manager.assign_session_to_window(incapable_window, incapable_session);
        let manager = Arc::new(RwLock::new(manager));

        let (capable_writer, mut capable_client) = ci_test_writer();
        let (incapable_writer, mut incapable_client) = ci_test_writer();
        let shares = new_window_shares();
        {
            let mut shares = shares.write().await;
            shares.insert(capable_window, agent_share(&capable_writer, true));
            shares.insert(incapable_window, agent_share(&incapable_writer, false));
        }

        // Unknown session: dropped without reaching any participant.
        super::forward_agent_activity(&manager, &shares, SessionId::new(), true).await;
        super::forward_agent_activity(&manager, &shares, capable_session, true).await;
        super::forward_agent_activity(&manager, &shares, incapable_session, true).await;

        assert!(matches!(
            read_message(&mut capable_client).await.unwrap(),
            ServerMessage::AgentActivity { session_id, active: true }
                if session_id == capable_session
        ));
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(20),
                read_message::<ServerMessage, _>(&mut incapable_client),
            )
            .await
            .is_err(),
            "a participant without the agent_api bit received an AgentActivity frame"
        );
    }

    /// A client that reconnects starts with no agent indicators and asks for
    /// its session list. The agent still acting on one of its sessions raised
    /// its edge before the reconnect, so the list is followed by that edge
    /// again, and by nothing for the session nobody is acting on.
    // @lat: [[test#Test Harness#Agent Activity After Reconnect]]
    #[tokio::test]
    async fn a_session_list_is_followed_by_the_agent_activity_already_under_way() {
        let mut fixture = transfer_fixture([None, None]).await;
        fixture.writer.queue().set_capability(Cap::AgentApi, true);
        spawn_agent_activity_forwarder(&fixture.server);
        let busy = fixture.left_session;
        let lease = fixture.server.agent_api.activity().acquire(busy, 1);
        let first = next_frame(&mut fixture.client_read, "the first edge").await;
        assert!(matches!(
            first,
            ServerMessage::AgentActivity { session_id, active: true } if session_id == busy
        ));

        let mut ctx = ClientDispatchContext {
            server: &fixture.server,
            writer: &fixture.writer,
            window_id: fixture.source_window,
            is_remote: false,
        };
        dispatch_message(ClientMessage::ListSessions, &mut ctx).await;

        let list = next_frame(&mut fixture.client_read, "the session list").await;
        assert!(matches!(list, ServerMessage::SessionList { sessions, .. } if sessions.len() == 2));
        let replayed = next_frame(&mut fixture.client_read, "the replayed edge").await;
        assert!(matches!(
            replayed,
            ServerMessage::AgentActivity { session_id, active: true } if session_id == busy
        ));
        let quiet = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            read_message::<ServerMessage, _>(&mut fixture.client_read),
        );
        assert!(quiet.await.is_err(), "an idle session was announced as active");
        drop(lease);
    }

    // @lat: [[protocol#Server Messages#CI Run State#Capability and repository scoping]]
    #[tokio::test]
    async fn ci_updates_reach_only_capable_clients_rooted_in_the_repo() {
        let base = Path::new("/work");
        let repo = base.join("scribe");
        let other_repo = base.join("other");
        let capable_window = WindowId::new();
        let incapable_window = WindowId::new();
        let other_window = WindowId::new();
        let mut manager = WorkspaceManager::new(vec![base.to_path_buf()]);
        add_ci_workspace(&mut manager, capable_window, &repo.join("src"));
        add_ci_workspace(&mut manager, incapable_window, &repo.join("tests"));
        add_ci_workspace(&mut manager, other_window, &other_repo.join("src"));
        let manager = Arc::new(RwLock::new(manager));

        let (capable_writer, mut capable_client) = ci_test_writer();
        let (incapable_writer, mut incapable_client) = ci_test_writer();
        let (other_writer, mut other_client) = ci_test_writer();
        let shares = new_window_shares();
        {
            let mut shares = shares.write().await;
            shares.insert(capable_window, ci_share(&capable_writer, true));
            shares.insert(incapable_window, ci_share(&incapable_writer, false));
            shares.insert(other_window, ci_share(&other_writer, true));
        }

        publish_ci_run_delta(
            &manager,
            &shares,
            &SharedCiViews::default(),
            &repo,
            CiRunDelta::Set(ci_state("head-a")),
        )
        .await;

        let message: ServerMessage = read_message(&mut capable_client).await.unwrap();
        assert!(matches!(
            message,
            ServerMessage::CiRunState { repo_root, delta: CiRunDelta::Set(state) }
                if repo_root == repo && state.head_sha == "head-a"
        ));
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(20),
                read_message::<ServerMessage, _>(&mut incapable_client),
            )
            .await
            .is_err(),
            "an incapable client received an unknown CI frame"
        );
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(20),
                read_message::<ServerMessage, _>(&mut other_client),
            )
            .await
            .is_err(),
            "a window rooted in another repo received the update"
        );
    }

    // @lat: [[test#GitHub CI Tracking#Detail interest authorization]]
    #[tokio::test]
    async fn ci_detail_interest_allows_capable_viewers_only_for_visible_roots() {
        let base = Path::new("/work");
        let repo = base.join("scribe");
        let window_id = WindowId::new();
        let mut manager = WorkspaceManager::new(vec![base.to_path_buf()]);
        add_ci_workspace(&mut manager, window_id, &repo.join("src"));
        let manager = Arc::new(RwLock::new(manager));
        let (writer, _client) = ci_test_writer();
        let shares = new_window_shares();
        shares.write().await.insert(window_id, ci_share(&writer, true));

        assert!(
            ci_detail_interest_allowed(
                &manager,
                &shares,
                CiDetailInterestRequest {
                    window_id,
                    writer: &writer,
                    repo_root: &repo,
                    interested: true,
                },
            )
            .await
        );
        assert!(
            !ci_detail_interest_allowed(
                &manager,
                &shares,
                CiDetailInterestRequest {
                    window_id,
                    writer: &writer,
                    repo_root: &base.join("other"),
                    interested: true,
                },
            )
            .await
        );
        assert!(
            ci_detail_interest_allowed(
                &manager,
                &shares,
                CiDetailInterestRequest {
                    window_id,
                    writer: &writer,
                    repo_root: &base.join("old-root"),
                    interested: false,
                },
            )
            .await
        );
    }

    // @lat: [[protocol#Server Messages#CI Run State#Synchronized dismissal]]
    #[tokio::test]
    async fn dismissing_a_head_clears_all_capable_views_and_leaves_other_heads_alone() {
        let base = Path::new("/work");
        let repo = base.join("scribe");
        let sender_window = WindowId::new();
        let peer_window = WindowId::new();
        let mut manager = WorkspaceManager::new(vec![base.to_path_buf()]);
        add_ci_workspace(&mut manager, sender_window, &repo.join("src"));
        add_ci_workspace(&mut manager, peer_window, &repo.join("tests"));
        let manager = Arc::new(RwLock::new(manager));

        let (sender_writer, mut sender_client) = ci_test_writer();
        let (peer_writer, mut peer_client) = ci_test_writer();
        let (viewer, _viewer_client) = ci_test_writer();
        let shares = new_window_shares();
        {
            let mut shares = shares.write().await;
            let mut share = ci_share(&sender_writer, true);
            share.control = ControlState::FreeForAll;
            share.add_participant(
                ci_share(&viewer, true).participants.into_values().next().unwrap(),
            );
            shares.insert(sender_window, share);
            shares.insert(peer_window, ci_share(&peer_writer, true));
        }
        let dismissals = SharedCiViews::default();

        let dismissal = || CiDismissRequest {
            window_id: sender_window,
            writer: &sender_writer,
            is_remote: false,
            repo_root: repo.clone(),
            head_sha: "head-a".into(),
        };
        apply_ci_dismissal(&manager, &shares, &dismissals, dismissal()).await;
        assert!(dismissals.read().await.dismissed.is_empty(), "cannot pre-dismiss a future head");
        publish_ci_run_delta(
            &manager,
            &shares,
            &dismissals,
            &repo,
            CiRunDelta::Set(ci_state("head-a")),
        )
        .await;
        apply_ci_dismissal(
            &manager,
            &shares,
            &dismissals,
            CiDismissRequest { writer: &viewer, ..dismissal() },
        )
        .await;
        assert!(dismissals.read().await.dismissed.is_empty(), "local viewer cannot dismiss");
        apply_ci_dismissal(&manager, &shares, &dismissals, dismissal()).await;

        for client in [&mut sender_client, &mut peer_client] {
            assert_ci_shown_then_cleared(client, &repo, "head-a").await;
        }
        assert_eq!(dismissals.read().await.dismissed.get(&repo), Some(&vec!["head-a".to_owned()]));

        publish_ci_run_delta(
            &manager,
            &shares,
            &dismissals,
            &repo,
            CiRunDelta::Set(ci_state("head-b")),
        )
        .await;
        assert!(matches!(
            next_frame(&mut peer_client, "concurrent head").await,
            ServerMessage::CiRunState { delta: CiRunDelta::Set(state), .. } if state.head_sha == "head-b"
        ));
        assert_eq!(
            dismissals.read().await.dismissed.get(&repo),
            Some(&vec!["head-a".to_owned()]),
            "a concurrent head's own updates must not un-dismiss another band"
        );

        assert_dismissal_survives_concurrent_head(
            &manager,
            &shares,
            &dismissals,
            &repo,
            &mut peer_client,
        )
        .await;
    }

    async fn assert_ci_shown_then_cleared(
        client: &mut (impl tokio::io::AsyncRead + Unpin),
        repo: &Path,
        head: &str,
    ) {
        assert!(matches!(
            next_frame(client, "shown before dismissal").await,
            ServerMessage::CiRunState { repo_root, delta: CiRunDelta::Set(state) }
                if repo_root == repo && state.head_sha == head
        ));
        assert!(matches!(
            next_frame(client, "cleared by owner").await,
            ServerMessage::CiRunState { repo_root, delta: CiRunDelta::Cleared { head_sha } }
                if repo_root == repo && head_sha == head
        ));
    }

    /// A dismissed band must stay gone while another head at the same root keeps
    /// publishing, and its memory must leave with the head's `Cleared`.
    async fn assert_dismissal_survives_concurrent_head(
        manager: &Arc<RwLock<WorkspaceManager>>,
        shares: &WindowShares,
        dismissals: &SharedCiViews,
        repo: &Path,
        peer_client: &mut (impl tokio::io::AsyncRead + Unpin),
    ) {
        publish_ci_run_delta(
            manager,
            shares,
            dismissals,
            repo,
            CiRunDelta::Set(ci_state("head-a")),
        )
        .await;
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(20),
                read_message::<ServerMessage, _>(peer_client),
            )
            .await
            .is_err(),
            "the dismissed head reappeared after a concurrent head published"
        );

        publish_ci_run_delta(
            manager,
            shares,
            dismissals,
            repo,
            CiRunDelta::Cleared { head_sha: "head-a".into() },
        )
        .await;
        assert!(
            !dismissals.read().await.dismissed.contains_key(repo),
            "retiring the head drops the dismissal it existed to suppress"
        );
    }

    /// Drive one buffering sink and read back what actually reached its socket.
    fn buffered_attach_frames(
        emitted: &[(Option<u64>, ServerMessage)],
        snapshot_commit: u64,
    ) -> (AttachedSinks, SharedWriter, tokio::io::ReadHalf<tokio::net::UnixStream>) {
        let (server, client) = unix_stream_pair();
        let (_server_read, server_write) = tokio::io::split(server);
        let (client_read, _client_write) = tokio::io::split(client);
        let writer = test_shared_writer(server_write);
        let queue = writer.queue();

        let mut sinks = AttachedSinks::default();
        sinks.begin_attach(&writer, queue, false);
        for (commit, msg) in emitted {
            sinks.fan_out(*commit, msg);
        }
        sinks.finish_attach(&writer, snapshot_commit, SessionId::new());
        (sinks, writer, client_read)
    }

    pub(super) fn pty_frame(session_id: SessionId, data: &str) -> ServerMessage {
        ServerMessage::PtyOutput { session_id, data: data.as_bytes().to_vec() }
    }

    /// A buffering sink must drop exactly the frames its replay snapshot already
    /// carries, keep every frame the snapshot cannot carry, and flush the
    /// survivors in emission order — the whole point of the commit cursor.
    #[tokio::test]
    async fn buffering_sink_drops_snapshotted_frames_and_flushes_the_rest_in_order() {
        let session_id = SessionId::new();
        let emitted = vec![
            (Some(10), pty_frame(session_id, "before")),
            (Some(20), ServerMessage::TrimScrollback { session_id, history_rows: 7 }),
            (None, ServerMessage::TitleChanged { session_id, title: String::from("t") }),
            (Some(30), pty_frame(session_id, "after")),
            (Some(30), ServerMessage::ScrollBottom { session_id }),
        ];
        let (mut sinks, _writer, mut client_read) = buffered_attach_frames(&emitted, 20);

        // Everything at or below the snapshot's cursor is already in the replay.
        let first = read_message::<ServerMessage, _>(&mut client_read).await.unwrap();
        assert!(
            matches!(first, ServerMessage::TitleChanged { .. }),
            "untagged frames always flush, got {first:?}"
        );
        let second = read_message::<ServerMessage, _>(&mut client_read).await.unwrap();
        assert!(
            matches!(&second, ServerMessage::PtyOutput { data, .. } if data == b"after"),
            "frames past the snapshot flush in emission order, got {second:?}"
        );
        let third = read_message::<ServerMessage, _>(&mut client_read).await.unwrap();
        assert!(
            matches!(third, ServerMessage::ScrollBottom { .. }),
            "a bottom-snap rides its chunk's cursor, got {third:?}"
        );

        // The sink is Live now: further output goes straight through.
        sinks.fan_out(Some(40), &pty_frame(session_id, "live"));
        let fourth = read_message::<ServerMessage, _>(&mut client_read).await.unwrap();
        assert!(
            matches!(&fourth, ServerMessage::PtyOutput { data, .. } if data == b"live"),
            "post-flush output goes straight to the queue, got {fourth:?}"
        );
    }

    #[tokio::test]
    async fn resize_repair_cannot_overwrite_a_later_echo() {
        let (server, mut client) = unix_stream_pair();
        let writer = test_shared_writer(server);
        let (id, sessions, _slaves) = live_session_with_sink(80, 24, &writer).await;
        let (term, sinks) = {
            let registry = sessions.read().await;
            (
                Arc::clone(&registry[&id].handles.term),
                Arc::clone(&registry[&id].handles.client_writer),
            )
        };
        // Hold capture while the reader publishes a chunk ahead of feeding it.
        let guard = term.lock().await;
        let repair = broadcast_post_resize_snapshot(id, &sessions);
        tokio::pin!(repair);
        assert!(futures_util::poll!(&mut repair).is_pending());
        send_to_client(&sinks, Some(1), &pty_frame(id, "echo"));
        drop(guard);
        repair.await;
        let first = read_message::<ServerMessage, _>(&mut client).await.unwrap();
        assert!(matches!(first, ServerMessage::SessionReplay { .. }));
        let second = read_message::<ServerMessage, _>(&mut client).await.unwrap();
        assert!(matches!(second, ServerMessage::PtyOutput { data, .. } if data == b"echo"));
    }

    /// A pre-replay buffer that outgrows its budget must not hand the client a
    /// truncated backlog: it sheds everything and leans on the resync replay.
    #[tokio::test]
    async fn overflowing_attach_buffer_sheds_its_backlog_instead_of_replaying_it() {
        let session_id = SessionId::new();
        let huge = "x".repeat(OUTPUT_QUEUE_PTY_BYTES / 2 + 1);
        let emitted = vec![
            (Some(10), pty_frame(session_id, &huge)),
            (Some(20), pty_frame(session_id, &huge)),
            (Some(30), pty_frame(session_id, "shed-too")),
            (None, ServerMessage::SessionExited { session_id, exit_code: Some(0), signal: None }),
        ];
        let (mut sinks, _writer, mut client_read) = buffered_attach_frames(&emitted, 0);
        let exit = read_message::<ServerMessage, _>(&mut client_read).await.unwrap();
        assert!(matches!(exit, ServerMessage::SessionExited { .. }));

        sinks.fan_out(Some(40), &pty_frame(session_id, "live"));
        let first = read_message::<ServerMessage, _>(&mut client_read).await.unwrap();
        assert!(
            matches!(&first, ServerMessage::PtyOutput { data, .. } if data == b"live"),
            "the shed backlog must not reach the wire, got {first:?}"
        );
    }

    /// A filter that swallows a whole chunk must not put a zero-byte
    /// `PtyOutput` on the wire. The companion frame proves the drop happened at
    /// the framing step rather than somewhere the queue would have hidden it.
    #[tokio::test]
    async fn empty_pty_chunk_is_never_framed() {
        let session_id = SessionId::new();
        let (server, client) = unix_stream_pair();
        let (_server_read, server_write) = tokio::io::split(server);
        let (mut client_read, _client_write) = tokio::io::split(client);
        let writer = test_shared_writer(server_write);
        let queue = writer.queue();

        let mut sinks = AttachedSinks::default();
        sinks.begin_attach(&writer, queue, false);
        sinks.finish_attach(&writer, 0, session_id);
        let client_writer: ClientWriter = Arc::new(std::sync::Mutex::new(sinks));

        send_pty_output(&client_writer, session_id, b"", 10);
        send_to_client(&client_writer, Some(10), &ServerMessage::ScrollBottom { session_id });

        let first = read_message::<ServerMessage, _>(&mut client_read).await.unwrap();
        assert!(
            matches!(first, ServerMessage::ScrollBottom { .. }),
            "an empty chunk must not be framed at all, got {first:?}"
        );
    }

    #[tokio::test]
    async fn suppressed_ai_ed3_forwards_filtered_output_without_scroll_bottom() {
        let (server, client) = unix_stream_pair();
        let (_server_read, server_write) = tokio::io::split(server);
        let (mut client_read, _client_write) = tokio::io::split(client);
        let writer = test_shared_writer(server_write);
        let (session_id, _live_sessions, slaves) = live_session_with_sink(80, 24, &writer).await;

        nix::unistd::write(
            &slaves[0],
            b"\x1b]1337;ScribeAiLaunch=claude_code\x07before\x1b[3Jafter",
        )
        .unwrap();

        let first: ServerMessage =
            tokio::time::timeout(std::time::Duration::from_secs(3), read_message(&mut client_read))
                .await
                .expect("filtered output arrived")
                .expect("filtered output decoded");
        assert!(matches!(
            first,
            ServerMessage::PtyOutput { session_id: id, data }
                if id == session_id
                    && data.windows(4).all(|window| window != b"\x1b[3J")
                    && data.ends_with(b"beforeafter")
        ));
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(100),
                read_message::<ServerMessage, _>(&mut client_read),
            )
            .await
            .is_err(),
            "a suppressed ED 3 must not synthesize ScrollBottom after its output"
        );
    }

    #[tokio::test]
    async fn non_ai_ed3_stays_on_the_pty_output_wire() {
        let (server, client) = unix_stream_pair();
        let (_server_read, server_write) = tokio::io::split(server);
        let (mut client_read, _client_write) = tokio::io::split(client);
        let writer = test_shared_writer(server_write);
        let (session_id, _live_sessions, slaves) = live_session_with_sink(80, 24, &writer).await;

        nix::unistd::write(&slaves[0], b"before\x1b[3Jafter").unwrap();

        let message: ServerMessage =
            tokio::time::timeout(std::time::Duration::from_secs(3), read_message(&mut client_read))
                .await
                .expect("plain ED 3 arrived")
                .expect("plain ED 3 decoded");
        assert!(matches!(
            message,
            ServerMessage::PtyOutput { session_id: id, data }
                if id == session_id && data.ends_with(b"before\x1b[3Jafter")
        ));
    }

    #[tokio::test]
    async fn plain_pty_append_stays_a_single_output_frame() {
        let (server, client) = unix_stream_pair();
        let (_server_read, server_write) = tokio::io::split(server);
        let (mut client_read, _client_write) = tokio::io::split(client);
        let writer = test_shared_writer(server_write);
        let (session_id, _live_sessions, slaves) = live_session_with_sink(80, 24, &writer).await;

        nix::unistd::write(&slaves[0], b"plain append").unwrap();

        let message: ServerMessage =
            tokio::time::timeout(std::time::Duration::from_secs(3), read_message(&mut client_read))
                .await
                .expect("plain append arrived")
                .expect("plain append decoded");
        assert!(matches!(
            message,
            ServerMessage::PtyOutput { session_id: id, data }
                if id == session_id && data.ends_with(b"plain append")
        ));
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(100),
                read_message::<ServerMessage, _>(&mut client_read),
            )
            .await
            .is_err(),
            "a plain append must not add a synthetic positional frame"
        );
    }

    /// Stand up one live session over a real PTY pair, with `writer`'s sink as
    /// its sole attached client.
    ///
    /// The handoff-restore path is the only way to reach a `LiveSession` without
    /// forking a child: it takes the master fd we opened here and wires the same
    /// registry entry `start_session` builds for a spawned shell. The returned
    /// slave fds must outlive the test — dropping one EOFs the reader task,
    /// which unwires the session.
    pub(super) async fn live_session_with_sink(
        cols: u16,
        rows: u16,
        writer: &SharedWriter,
    ) -> (SessionId, LiveSessionRegistry, Vec<std::os::fd::OwnedFd>) {
        let pty = nix::pty::openpty(None, None).unwrap();
        let session_id = SessionId::new();
        let state = crate::handoff::HandoffState {
            version: 5,
            sessions: vec![crate::handoff::HandoffSession {
                cols,
                rows,
                shell_name: String::from("bash"),
                ..crate::handoff::HandoffSession::minimal(session_id, WorkspaceId::new())
            }],
            workspaces: vec![],
            workspace_tree: None,
            windows: vec![],
            ci_windows: vec![],
            transfer_ledger: vec![],
        };

        let manager = SessionManager::restore_from_handoff(&state, vec![pty.master], 100);
        let workspaces = Arc::new(RwLock::new(WorkspaceManager::new(vec![])));
        let live_sessions = new_live_session_registry();
        let shares = new_window_shares();
        let git_ref_watcher = Arc::new(GitRefWatcherControl::new(false));
        activate_pending_sessions(&manager, &workspaces, &live_sessions, &shares, &git_ref_watcher)
            .await;

        for _ in 0..100 {
            if live_sessions.read().await.contains_key(&session_id) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        {
            let sessions = live_sessions.read().await;
            let session = sessions.get(&session_id).expect("session reached the live registry");
            attach_sole_sink(session, writer);
        }
        (session_id, live_sessions, vec![pty.slave])
    }

    /// Leave `writer` attached to `session` as its creator would be: the sole
    /// sink, live, with the attachment admitted.
    pub(super) fn attach_sole_sink(session: &LiveSession, writer: &SharedWriter) {
        let mut sinks = lock_sinks(&session.handles.client_writer);
        sinks.set_sole(Arc::clone(writer), writer.queue());
        sinks.admit(writer);
    }

    /// The live sessions `writer`'s connection is attached to.
    pub(super) async fn attached_sessions(
        live_sessions: &LiveSessionRegistry,
        writer: &SharedWriter,
    ) -> HashSet<SessionId> {
        let sessions = live_sessions.read().await;
        sessions.iter().filter(|(_, s)| s.is_attached(writer)).map(|(id, _)| *id).collect()
    }

    /// Leave `writer` attached to `session_id` beside whoever already is, as
    /// a completed shared attach would: a live sink, admitted.
    pub(super) async fn attach_alongside(
        live_sessions: &LiveSessionRegistry,
        session_id: SessionId,
        writer: &SharedWriter,
    ) {
        let sessions = live_sessions.read().await;
        let mut sinks = lock_sinks(&sessions[&session_id].handles.client_writer);
        sinks.begin_attach(writer, writer.queue(), true);
        sinks.finish_attach(writer, 0, session_id);
        sinks.admit(writer);
    }

    /// The attach check itself refuses a connection another controller's
    /// attach displaced. The connection used to keep the session in a set of
    /// its own that nothing revoked, so this check passed and only the
    /// window-control check behind it stood between the connection and the
    /// session.
    #[tokio::test]
    async fn a_connection_another_attach_displaced_fails_the_attach_check_itself() {
        let (displaced, mut displaced_client) = ci_test_writer();
        let (id, live_sessions, _slaves) = live_session_with_sink(80, 24, &displaced).await;
        assert!(session_attached(&live_sessions, id, &displaced).await);

        // The new controller's exclusive attach, as a takeover is followed by.
        let (controller, _controller_client) = ci_test_writer();
        let authority = AttachAuthority::sole_controller(&controller);
        let attached = crate::attach_flow::attach_sessions(
            &[id],
            &[],
            &live_sessions,
            crate::attach_flow::AttachClientContext {
                writer: &controller,
                additive: false,
                authority: &authority,
            },
        )
        .await;
        assert!(
            !session_attached(&live_sessions, id, &controller).await,
            "an attach is admitted by its handler, after the whole batch"
        );
        admit_attached_sessions(&authority, &live_sessions, attached, &controller).await;

        assert!(session_attached(&live_sessions, id, &controller).await);
        assert!(!session_attached(&live_sessions, id, &displaced).await);
        handle_request_snapshot(id, &displaced, &live_sessions).await;
        let refused = next_frame(&mut displaced_client, "the refusal").await;
        assert!(
            matches!(&refused, ServerMessage::Error { message, .. } if message.contains("unattached")),
            "{refused:?}"
        );
    }

    /// A session's exit ends every participant's attachment. It used to
    /// remove the session only from the set of whichever connection attached
    /// last, so in a shared window every other participant kept a dead id.
    #[tokio::test]
    async fn a_session_exit_ends_every_participants_attachment() {
        let (host, mut host_client) = ci_test_writer();
        let (guest, mut guest_client) = ci_test_writer();
        let (id, live_sessions, _slaves) = live_session_with_sink(80, 24, &host).await;
        attach_alongside(&live_sessions, id, &guest).await;
        let handles = live_sessions.read().await[&id].exit_handles();

        finalize_session_exit(
            &handles.exit_gate,
            SessionExitContext {
                session_id: id,
                client_writer: &handles.client_writer,
                live_sessions: &live_sessions,
                window_shares: &new_window_shares(),
                workspace_manager: &Arc::new(RwLock::new(WorkspaceManager::new(Vec::new()))),
            },
            ChildExit::UNKNOWN,
        )
        .await;

        for (who, writer, client) in
            [("host", &host, &mut host_client), ("guest", &guest, &mut guest_client)]
        {
            let exited = next_frame(client, "the exit").await;
            assert!(matches!(exited, ServerMessage::SessionExited { .. }), "{who}: {exited:?}");
            assert!(
                !lock_sinks(&handles.client_writer).is_attached(writer),
                "{who} kept the session"
            );
            assert!(!session_attached(&live_sessions, id, writer).await, "{who}");
        }
    }

    /// Start one handoff-restored session from explicit `defaults`. The slave
    /// fd keeps its reader alive and must outlive the test's assertions.
    async fn live_session_from_defaults(
        defaults: SessionDefaults,
    ) -> (SessionId, LiveSessionRegistry, std::os::fd::OwnedFd) {
        let pty = nix::pty::openpty(None, None).unwrap();
        let session_id = SessionId::new();
        let state = crate::handoff::HandoffState {
            version: 5,
            sessions: vec![crate::handoff::HandoffSession {
                cols: 80,
                rows: 24,
                ..crate::handoff::HandoffSession::minimal(session_id, WorkspaceId::new())
            }],
            workspaces: vec![],
            workspace_tree: None,
            windows: vec![],
            ci_windows: vec![],
            transfer_ledger: vec![],
        };
        let manager = SessionManager::restore_with_defaults(&state, vec![pty.master], defaults);
        let live_sessions = new_live_session_registry();
        activate_pending_sessions(
            &manager,
            &Arc::new(RwLock::new(WorkspaceManager::new(vec![]))),
            &live_sessions,
            &new_window_shares(),
            &Arc::new(GitRefWatcherControl::new(false)),
        )
        .await;
        (session_id, live_sessions, pty.slave)
    }

    /// Session start opens no config file: the flags a session shares with its
    /// reader are the ones the manager stamped on it. The values here match no
    /// default, so a start that fell back to one, or to the developer's own
    /// `config.toml`, would not produce them.
    #[tokio::test]
    async fn a_started_session_takes_its_config_state_from_its_stamp() {
        let defaults = SessionDefaults {
            scrollback_lines: 7,
            preserve_ai_scrollback: false,
            clipboard_policy: scribe_common::config::ClipboardPolicyConfig::default(),
        };
        let (session_id, live_sessions, _slave) = live_session_from_defaults(defaults).await;

        let sessions = live_sessions.read().await;
        let handles = &sessions.get(&session_id).expect("session reached the registry").handles;
        assert_eq!(handles.scrollback_lines.load(Ordering::Relaxed), 7);
        assert!(!handles.preserve_ai_scrollback.load(Ordering::Relaxed));
    }

    /// A `scrollback_lines` above the documented maximum reaches a new session
    /// already clamped, so the limit its reader trims AI redraw history to is
    /// the depth its grid was built with rather than the raw file value.
    #[tokio::test]
    async fn a_session_started_above_the_scrollback_cap_trims_to_the_clamp() {
        let over_cap: scribe_common::config::ScribeConfig =
            toml::from_str("[terminal]\nscrollback_lines = 250000\n").expect("config parses");
        let defaults = SessionDefaults::from(&crate::config::project_config(over_cap));
        let (session_id, live_sessions, _slave) = live_session_from_defaults(defaults).await;

        let sessions = live_sessions.read().await;
        let handles = &sessions.get(&session_id).expect("session reached the registry").handles;
        assert_eq!(
            handles.scrollback_lines.load(Ordering::Relaxed),
            usize::try_from(scribe_common::config::MAX_SCROLLBACK_LINES).expect("fits usize"),
        );
    }

    /// The text on a Term's visible grid, one string per row.
    async fn visible_rows(
        term: &Arc<
            Mutex<alacritty_terminal::Term<scribe_pty::event_listener::ScribeEventListener>>,
        >,
    ) -> Vec<String> {
        let snapshot = snapshot_term(&*term.lock().await);
        snapshot
            .cells
            .chunks(usize::from(snapshot.cols))
            .map(|row| row.iter().map(|cell| cell.c).collect::<String>().trim_end().to_owned())
            .collect()
    }

    /// One not-yet-started session, as `handle_create_session` holds it
    /// between taking it from the manager and starting it.
    async fn unstarted_session() -> (ManagedSession, std::os::fd::OwnedFd) {
        let pty = nix::pty::openpty(None, None).unwrap();
        let session_id = SessionId::new();
        let state = crate::handoff::HandoffState {
            version: 5,
            sessions: vec![crate::handoff::HandoffSession {
                cols: 200,
                rows: 10,
                ..crate::handoff::HandoffSession::minimal(session_id, WorkspaceId::new())
            }],
            workspaces: vec![],
            workspace_tree: None,
            windows: vec![],
            ci_windows: vec![],
            transfer_ledger: vec![],
        };
        let manager = SessionManager::restore_from_handoff(&state, vec![pty.master], 100);
        (manager.take_session(session_id).await.expect("restored session"), pty.slave)
    }

    /// While the server runs on the fail-closed fallback, a new session opens
    /// with a line saying `config.toml` was not applied and why. Once a reload
    /// has applied the file, new sessions open clean again.
    #[tokio::test]
    async fn a_new_session_says_so_while_the_server_is_on_the_config_fallback() {
        let unusable = scribe_common::error::ScribeError::ConfigError {
            reason: String::from("config parse error: TOML parse error at line 3, column 9"),
        };
        let on_fallback = crate::config::CurrentConfig::at_startup(Err(unusable));
        let (mut warned, _warned_slave) = unstarted_session().await;

        assert!(seed_config_fallback_notice(&mut warned, &on_fallback).await);
        let painted = visible_rows(&warned.term).await;
        assert!(
            painted.iter().any(|row| row.contains("config.toml was not applied")
                && row.contains("TOML parse error at line 3, column 9")),
            "the notice names the file and the reason: {painted:?}"
        );
        assert!(
            painted.iter().any(|row| row.contains("restricted settings are in effect")),
            "the notice says what the fallback means: {painted:?}"
        );

        let applied = crate::config::CurrentConfig::new(crate::config::ScribeConfig::default());
        let (mut clean, _clean_slave) = unstarted_session().await;
        assert!(!seed_config_fallback_notice(&mut clean, &applied).await);
        let blank = visible_rows(&clean.term).await;
        assert!(blank.iter().all(String::is_empty), "nothing is painted otherwise: {blank:?}");
    }

    /// A TOML error quotes the line of the file it failed on. Only its first
    /// line is shown, without control characters and at a bounded length, so
    /// nothing a config file contains can reach a terminal as an escape
    /// sequence.
    #[test]
    fn the_fallback_notice_shows_one_sanitized_line_of_the_error() {
        let hostile = format!(
            "config error: parse error at line 1\x1b]52;c;aGk=\x07 {}\n  |\n1 | \x1b[2Jtheme",
            "x".repeat(4 * CONFIG_NOTICE_REASON_CHARS)
        );
        let notice = config_fallback_notice(&hostile);

        assert!(notice.contains("config error: parse error at line 1]52;c;aGk= xxx"));
        assert!(!notice.contains("theme"), "later lines of the error are dropped");
        assert!(!notice.contains("\x1b]52"), "no escape sequence from the error survives");
        assert!(!notice.contains('\x07'));
        assert!(
            notice.chars().filter(|c| *c == 'x').count() < 2 * CONFIG_NOTICE_REASON_CHARS,
            "the reason is bounded"
        );
        // Its own formatting is the only escape sequence left: reset, dim on, dim off.
        assert_eq!(notice.matches('\x1b').count(), 3);
    }

    async fn install_flow_owner(
        session_id: SessionId,
        live_sessions: &LiveSessionRegistry,
        writer: &SharedWriter,
    ) -> WindowShares {
        let window_id = WindowId::new();
        live_sessions.write().await.get_mut(&session_id).expect("live session").env_window_id =
            window_id;
        let shares = new_window_shares();
        shares
            .write()
            .await
            .insert(window_id, WindowShare::new_single_controller(Participant::local(writer)));
        shares
    }

    // @lat: [[server#Beads Flow source cache#Focused issue liveness]]
    #[tokio::test]
    async fn focused_issue_reaches_only_the_local_flow_owner_and_clears() {
        let (server, client) = unix_stream_pair();
        let (_server_read, server_write) = tokio::io::split(server);
        let (mut client_read, _client_write) = tokio::io::split(client);
        let writer = test_shared_writer(server_write);
        let (session_id, live_sessions, _slaves) = live_session_with_sink(80, 24, &writer).await;
        let shares = install_flow_owner(session_id, &live_sessions, &writer).await;

        set_focused_issue(session_id, Some(String::from("scribe-lpi2.8")), &live_sessions, &shares)
            .await;
        assert!(matches!(
            read_message::<ServerMessage, _>(&mut client_read).await.unwrap(),
            ServerMessage::IssueFocused { session_id: id, issue_id: Some(issue) }
                if id == session_id && issue == "scribe-lpi2.8"
        ));

        set_focused_issue(session_id, None, &live_sessions, &shares).await;
        assert!(matches!(
            read_message::<ServerMessage, _>(&mut client_read).await.unwrap(),
            ServerMessage::IssueFocused { session_id: id, issue_id: None } if id == session_id
        ));
        assert!(live_sessions.read().await[&session_id].focused_issue.is_none());
    }

    // @lat: [[server#Beads Flow source cache#Focused issue liveness]]
    #[tokio::test]
    async fn focused_issue_drops_unknown_and_withholds_remote_or_shared_delivery() {
        let (server, client) = unix_stream_pair();
        let (_server_read, server_write) = tokio::io::split(server);
        let (mut client_read, _client_write) = tokio::io::split(client);
        let writer = test_shared_writer(server_write);
        let (session_id, live_sessions, _slaves) = live_session_with_sink(80, 24, &writer).await;
        let shares = install_flow_owner(session_id, &live_sessions, &writer).await;

        set_focused_issue(
            SessionId::new(),
            Some(String::from("scribe-missing")),
            &live_sessions,
            &shares,
        )
        .await;
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(50),
                read_message::<ServerMessage, _>(&mut client_read)
            )
            .await
            .is_err(),
            "an unknown session must not receive a frame"
        );

        let window_id = live_sessions.read().await[&session_id].env_window_id;
        shares.write().await.insert(
            window_id,
            WindowShare::new(
                Participant::local(&writer),
                scribe_config::SharingMode::FreeForAll,
                scribe_config::ControlAcquisition::FreeClaim,
                None,
            ),
        );
        set_focused_issue(session_id, Some(String::from("scribe-lpi2.8")), &live_sessions, &shares)
            .await;
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(50),
                read_message::<ServerMessage, _>(&mut client_read)
            )
            .await
            .is_err(),
            "a shared participant must not receive a liveness frame"
        );

        let remote = Participant::new(
            &writer,
            ControllerIdentity::Remote { device_name: String::from("remote-device") },
            ParticipantTransport::Remote,
        );
        shares.write().await.insert(window_id, WindowShare::new_single_controller(remote));
        set_focused_issue(session_id, None, &live_sessions, &shares).await;
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(50),
                read_message::<ServerMessage, _>(&mut client_read)
            )
            .await
            .is_err(),
            "a remote participant must not receive a liveness frame"
        );
    }

    // @lat: [[server#Beads Flow source cache#Focused issue liveness]]
    #[tokio::test]
    async fn state_clear_and_session_exit_clear_the_focused_issue() {
        let (server, client) = unix_stream_pair();
        let (_server_read, server_write) = tokio::io::split(server);
        let (mut client_read, _client_write) = tokio::io::split(client);
        let writer = test_shared_writer(server_write);
        let (session_id, live_sessions, _slaves) = live_session_with_sink(80, 24, &writer).await;
        let shares = install_flow_owner(session_id, &live_sessions, &writer).await;
        let workspace_manager = Arc::new(RwLock::new(WorkspaceManager::new(Vec::new())));
        let git_ref_watcher = Arc::new(GitRefWatcherControl::new(false));
        let client_writer =
            Arc::clone(&live_sessions.read().await[&session_id].handles.client_writer);

        set_focused_issue(session_id, Some(String::from("scribe-lpi2.8")), &live_sessions, &shares)
            .await;
        let _ = read_message::<ServerMessage, _>(&mut client_read).await.unwrap();
        send_metadata_event(
            MetadataEvent::AiStateCleared,
            session_id,
            &client_writer,
            MetadataRuntime {
                workspace_manager: &workspace_manager,
                live_sessions: &live_sessions,
                window_shares: &shares,
                git_ref_watcher: &git_ref_watcher,
            },
        )
        .await;
        assert!(matches!(
            read_message::<ServerMessage, _>(&mut client_read).await.unwrap(),
            ServerMessage::AiStateCleared { session_id: id } if id == session_id
        ));
        assert!(matches!(
            read_message::<ServerMessage, _>(&mut client_read).await.unwrap(),
            ServerMessage::IssueFocused { session_id: id, issue_id: None } if id == session_id
        ));

        set_focused_issue(session_id, Some(String::from("scribe-lpi2.8")), &live_sessions, &shares)
            .await;
        let _ = read_message::<ServerMessage, _>(&mut client_read).await.unwrap();
        let window_id = live_sessions.read().await[&session_id].env_window_id;
        clear_focused_issues_for_disconnect(&live_sessions, &shares, window_id, &writer).await;
        assert!(matches!(
            read_message::<ServerMessage, _>(&mut client_read).await.unwrap(),
            ServerMessage::IssueFocused { session_id: id, issue_id: None } if id == session_id
        ));

        set_focused_issue(session_id, Some(String::from("scribe-lpi2.8")), &live_sessions, &shares)
            .await;
        let _ = read_message::<ServerMessage, _>(&mut client_read).await.unwrap();
        let handles = live_sessions.read().await[&session_id].exit_handles();
        finalize_session_exit(
            &handles.exit_gate,
            SessionExitContext {
                session_id,
                client_writer: &handles.client_writer,
                live_sessions: &live_sessions,
                window_shares: &shares,
                workspace_manager: &workspace_manager,
            },
            ChildExit::UNKNOWN,
        )
        .await;
        assert!(matches!(
            read_message::<ServerMessage, _>(&mut client_read).await.unwrap(),
            ServerMessage::IssueFocused { session_id: id, issue_id: None } if id == session_id
        ));
        assert!(matches!(
            read_message::<ServerMessage, _>(&mut client_read).await.unwrap(),
            ServerMessage::SessionExited { session_id: id, .. } if id == session_id
        ));
        assert!(!live_sessions.read().await.contains_key(&session_id));
    }

    // @lat: [[lat.md/server#Server#Sessions#Retained Prompt History#SessionEnd clears reattach chrome]]
    #[tokio::test]
    async fn state_cleared_drops_all_reattach_chrome_after_attention_dismissal() {
        let (server, _client) = unix_stream_pair();
        let (_server_read, server_write) = tokio::io::split(server);
        let writer = test_shared_writer(server_write);
        let (session_id, live_sessions, _slaves) = live_session_with_sink(80, 24, &writer).await;

        persist_session_metadata(
            &ServerMessage::TaskLabelChanged {
                session_id,
                provider: AiProvider::CodexCode,
                task_label: String::from("finish the release"),
            },
            session_id,
            &live_sessions,
        )
        .await;
        let ai_state =
            AiProcessState::new_with_provider(AiProvider::CodexCode, AiState::WaitingForInput);
        persist_session_metadata(
            &ServerMessage::AiStateChanged { session_id, ai_state },
            session_id,
            &live_sessions,
        )
        .await;
        persist_session_metadata(
            &ServerMessage::PromptReceived {
                session_id,
                provider: AiProvider::CodexCode,
                text: String::from("finish the release"),
            },
            session_id,
            &live_sessions,
        )
        .await;

        {
            let mut sessions = live_sessions.write().await;
            sessions.get_mut(&session_id).unwrap().meta.ai_launch_origin = Some(true);
            dismiss_persisted_attention_state(sessions.get_mut(&session_id).unwrap());
        }
        persist_session_metadata(
            &ServerMessage::AiStateCleared { session_id },
            session_id,
            &live_sessions,
        )
        .await;

        let sessions = live_sessions.read().await;
        let retained = sessions.get(&session_id).unwrap();
        assert_eq!(retained.meta.ai_launch_origin, Some(true));
        assert!(retained.meta.ai_state.is_none());
        assert!(retained.meta.ai_provider_hint.is_none());
        assert!(retained.meta.prompt_state.is_none());
        assert!(retained.meta.task_label.is_none());
    }

    #[tokio::test]
    async fn terminal_title_sources_persist_and_reset_independently() {
        let (server, _client) = unix_stream_pair();
        let (_server_read, server_write) = tokio::io::split(server);
        let writer = test_shared_writer(server_write);
        let (session_id, live_sessions, _slaves) = live_session_with_sink(80, 24, &writer).await;

        persist_session_metadata(
            &ServerMessage::TitleChanged { session_id, title: String::from("editor") },
            session_id,
            &live_sessions,
        )
        .await;
        assert_eq!(
            live_sessions.read().await.get(&session_id).unwrap().meta.title.as_deref(),
            Some("editor")
        );

        persist_session_metadata(
            &ServerMessage::IconTitleChanged { session_id, title: String::from("icon") },
            session_id,
            &live_sessions,
        )
        .await;
        persist_session_metadata(
            &ServerMessage::TitleChanged { session_id, title: String::from("newer window") },
            session_id,
            &live_sessions,
        )
        .await;
        {
            let sessions = live_sessions.read().await;
            let retained = sessions.get(&session_id).unwrap();
            assert_eq!(retained.meta.title.as_deref(), Some("newer window"));
            assert_eq!(retained.meta.icon_title.as_deref(), Some("icon"));
        }

        persist_session_metadata(
            &ServerMessage::IconTitleChanged { session_id, title: String::new() },
            session_id,
            &live_sessions,
        )
        .await;
        assert!(live_sessions.read().await.get(&session_id).unwrap().meta.icon_title.is_none());

        persist_session_metadata(
            &ServerMessage::TitleChanged { session_id, title: String::new() },
            session_id,
            &live_sessions,
        )
        .await;
        assert!(live_sessions.read().await.get(&session_id).unwrap().meta.title.is_none());
    }

    /// The grid a frame repaints the pane at, or `None` for any other frame.
    fn repainted_grid(msg: &ServerMessage) -> Option<(u16, u16)> {
        match msg {
            ServerMessage::ScreenSnapshot { snapshot, .. } => Some((snapshot.cols, snapshot.rows)),
            ServerMessage::SessionReplay { replay, .. } => Some((replay.cols, replay.rows)),
            _ => None,
        }
    }

    /// Read frames off `client_read` until one of them repaints the pane,
    /// returning the grid it repaints at. `None` once the socket is done.
    async fn next_repainted_grid<R>(client_read: &mut R) -> Option<(u16, u16)>
    where
        R: tokio::io::AsyncRead + Unpin,
    {
        loop {
            let msg = read_message::<ServerMessage, _>(client_read).await.ok()?;
            if let Some(grid) = repainted_grid(&msg) {
                return Some(grid);
            }
        }
    }

    /// [`next_repainted_grid`] under a deadline, so a server that pushes nothing
    /// fails the assertion instead of hanging the suite.
    async fn await_screen_repair<R>(client_read: &mut R) -> Option<(u16, u16)>
    where
        R: tokio::io::AsyncRead + Unpin,
    {
        let deadline = std::time::Duration::from_secs(3);
        tokio::time::timeout(deadline, next_repainted_grid(client_read)).await.unwrap_or(None)
    }

    /// A drag's reports collapse into a leading apply plus a trailing one, and
    /// the client asks for the authoritative screen only when *it* changes size
    /// — so the trailing apply is the last thing that touches the grid and
    /// nobody asks about it afterwards. The server therefore owes the attached
    /// client a bounded whole-pane replay at the size the drag stopped on;
    /// without it the pane renders the pre-reflow grid until the next drag.
    // @lat: [[server#Sessions#Terminal Resize]]
    #[tokio::test]
    async fn a_coalesced_resize_burst_pushes_a_snapshot_at_the_size_it_settled_on() {
        let (server_sock, client_sock) = unix_stream_pair();
        let (_server_read, server_write) = tokio::io::split(server_sock);
        let (mut client_read, _client_write) = tokio::io::split(client_sock);
        let writer = test_shared_writer(server_write);

        let (session_id, live_sessions, _slaves) = live_session_with_sink(120, 30, &writer).await;

        let report = |cols: u16| TerminalSize { cols, rows: 30, cell_width: 8, cell_height: 16 };
        // Leading apply, then two reports the pacer holds: only the newest of
        // them matures, as the size the drag stopped on.
        handle_resize(session_id, report(100), &live_sessions, &writer).await;
        handle_resize(session_id, report(90), &live_sessions, &writer).await;
        handle_resize(session_id, report(80), &live_sessions, &writer).await;

        let grid = await_screen_repair(&mut client_read).await;
        assert_eq!(
            grid,
            Some((80, 30)),
            "the trailing apply must hand the client the grid it landed on"
        );
    }

    /// The grid a session's `Term` currently holds, as (cols, rows).
    async fn live_term_grid(
        live_sessions: &LiveSessionRegistry,
        session_id: SessionId,
    ) -> (usize, usize) {
        use alacritty_terminal::grid::Dimensions as _;
        let term = {
            let sessions = live_sessions.read().await;
            Arc::clone(&sessions.get(&session_id).expect("session is still live").handles.term)
        };
        let guard = term.lock().await;
        (guard.grid().columns(), guard.grid().screen_lines())
    }

    #[tokio::test]
    async fn shared_attach_preserves_the_grid_and_in_flight_desktop_input() {
        use tokio::io::AsyncReadExt as _;
        let mut fixture = transfer_fixture([None, None]).await;
        let id = fixture.left_session;
        let window_id = fixture.source_window;
        let server = &fixture.server;
        let (socket, mut viewer_read) = unix_stream_pair();
        let viewer = test_shared_writer(socket);
        let mut share = WindowShare::new(
            Participant::local(&fixture.writer),
            scribe_config::SharingMode::FreeForAll,
            scribe_config::ControlAcquisition::FreeClaim,
            None,
        );
        share.add_participant(Participant::new(
            &viewer,
            ControllerIdentity::Remote { device_name: "peer".to_owned() },
            ParticipantTransport::Remote,
        ));
        server.window_shares.write().await.insert(window_id, share);
        let authority = Arc::clone(&server.live_sessions.read().await[&id].handles.input_authority);
        let generation = authority.lock().unwrap().generation();
        let mut remote =
            ClientDispatchContext { server, writer: &viewer, window_id, is_remote: true };
        store_participant_viewport(server, window_id, &fixture.writer, id, viewport(80, 24)).await;
        handle_attach_sessions(&[id], &[viewport(140, 50)], &mut remote).await;
        assert_eq!(await_screen_repair(&mut viewer_read).await, Some((80, 24)));
        assert_eq!(live_term_grid(&server.live_sessions, id).await, (80, 24));
        let fd = fixture.slaves[0].try_clone().unwrap();
        let mut slave = scribe_pty::async_fd::AsyncPtyFd::new(fd).unwrap();
        for i in 0..10 {
            dispatch_message(
                ClientMessage::Resize { session_id: id, size: viewport(79 - i, 20) },
                &mut remote,
            )
            .await;
            dispatch_message(
                ClientMessage::KeyInput {
                    session_id: id,
                    data: format!("{i}\n").into_bytes(),
                    dismisses_attention: false,
                    generation: Some(generation),
                },
                &mut remote,
            )
            .await;
        }
        let mut input = [0; 20];
        tokio::time::timeout(std::time::Duration::from_secs(2), slave.read_exact(&mut input))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&input, b"0\n1\n2\n3\n4\n5\n6\n7\n8\n9\n");
        assert_eq!(await_screen_repair(&mut fixture.client_read).await, Some((70, 20)));
        assert_eq!(await_screen_repair(&mut viewer_read).await, Some((70, 20)));
    }

    /// A trailing apply used to be gated on registry presence alone, so a drag
    /// that ended in a disconnect kept its armed timer: the next client could
    /// attach at a different geometry and watch the pre-detach size land on top
    /// of it up to an interval later. Detach now drops the size the timer is
    /// holding, and the attach-time resize tells the pacer it applied, so the
    /// stale timer finds nothing and the fresh grid stands.
    #[tokio::test]
    async fn a_stale_trailing_resize_never_lands_on_a_fresh_attach() {
        let (server_sock, _client_sock) = unix_stream_pair();
        let (_server_read, server_write) = tokio::io::split(server_sock);
        let writer = test_shared_writer(server_write);

        let (session_id, live_sessions, _slaves) = live_session_with_sink(120, 30, &writer).await;
        let report = |cols: u16| TerminalSize { cols, rows: 30, cell_width: 8, cell_height: 16 };

        // Mid-drag: a leading apply, then a report the pacer holds behind an
        // armed trailing timer.
        handle_resize(session_id, report(100), &live_sessions, &writer).await;
        handle_resize(session_id, report(90), &live_sessions, &writer).await;
        let armed_at = std::time::Instant::now();

        // The dragging client disconnects with that timer still counting down.
        detach_sessions(&live_sessions, &writer).await;

        // A new client attaches at its own geometry, which the attach-time
        // resize drives straight into the `Term`.
        let (next_server_sock, _next_client_sock) = unix_stream_pair();
        let (_next_read, next_write) = tokio::io::split(next_server_sock);
        let next_writer = test_shared_writer(next_write);
        let reattached = crate::attach_flow::attach_sessions(
            &[session_id],
            &[report(140)],
            &live_sessions,
            crate::attach_flow::AttachClientContext {
                writer: &next_writer,
                additive: false,
                authority: &AttachAuthority::sole_controller(&next_writer),
            },
        )
        .await;
        assert!(reattached.contains(&session_id), "the session must come back attached");
        assert!(
            armed_at.elapsed() < RESIZE_APPLY_INTERVAL,
            "the detach and reattach have to fit inside the pacing interval, or the \
             timer this test is about has already matured on its own"
        );

        // The timer the departed drag armed finally matures.
        apply_trailing_resize(session_id, &live_sessions).await;

        assert_eq!(
            live_term_grid(&live_sessions, session_id).await,
            (140, 30),
            "a pre-detach report must not reflow the grid the new client attached at"
        );
    }

    #[tokio::test]
    async fn attach_sessions_returns_empty_when_registry_has_no_matching_sessions() {
        let live_sessions = new_live_session_registry();

        let (server, _client) = unix_stream_pair();
        let (_read, write) = tokio::io::split(server);
        let writer: SharedWriter = test_shared_writer(write);

        let attached = crate::attach_flow::attach_sessions(
            &[SessionId::new()],
            &[],
            &live_sessions,
            crate::attach_flow::AttachClientContext {
                writer: &writer,
                additive: false,
                authority: &AttachAuthority::sole_controller(&writer),
            },
        )
        .await;

        assert!(attached.is_empty());
    }

    /// Fresh first launch — no prior sessions exist.
    /// Should create a new window ID and no other windows.
    #[test]
    fn fresh_launch_no_sessions_creates_new_window() {
        let sessions: HashSet<WindowId> = HashSet::new();
        let connected: HashMap<WindowId, bool> = HashMap::new();

        let (assigned, others) = resolve_window_assignment(None, &sessions, &connected);

        // Should get a new (unique) window ID, and no windows to spawn.
        assert!(!sessions.contains(&assigned), "should be a brand-new ID");
        assert!(others.is_empty());
    }

    /// Restart with 1 window — one unconnected window has sessions.
    /// The connecting client should adopt that window, not create a new one.
    #[test]
    fn restart_single_window_reuses_existing() {
        let w1 = WindowId::new();
        let sessions: HashSet<WindowId> = [w1].into_iter().collect();
        let connected: HashMap<WindowId, bool> = HashMap::new();

        let (assigned, others) = resolve_window_assignment(None, &sessions, &connected);

        assert_eq!(assigned, w1, "should reuse the existing window");
        assert!(others.is_empty(), "no other windows to spawn");
    }

    /// Restart with multiple windows — client adopts one, rest in `other_windows`.
    #[test]
    fn restart_multi_window_adopts_one_spawns_rest() {
        let w1 = WindowId::new();
        let w2 = WindowId::new();
        let w3 = WindowId::new();
        let sessions: HashSet<WindowId> = [w1, w2, w3].into_iter().collect();
        let connected: HashMap<WindowId, bool> = HashMap::new();

        let (assigned, others) = resolve_window_assignment(None, &sessions, &connected);

        assert!(sessions.contains(&assigned), "should adopt an existing window");
        assert_eq!(others.len(), 2, "should spawn the other 2 windows");
        assert!(!others.contains(&assigned), "assigned must not appear in others");
        for o in &others {
            assert!(sessions.contains(o), "other_windows must be known windows");
        }
    }

    /// An unnamed `Hello` must land on the same window every time, and fan the
    /// rest out in the same order, however the set was built.
    // @lat: [[server#Workspaces#Window Assignment#Adoption order is stable]]
    #[test]
    fn adoption_order_does_not_depend_on_set_iteration() {
        let ids: Vec<WindowId> = (0..8).map(|_| WindowId::new()).collect();
        let connected: HashMap<WindowId, bool> = HashMap::new();
        let forwards: HashSet<WindowId> = ids.iter().copied().collect();
        let backwards: HashSet<WindowId> = ids.iter().rev().copied().collect();

        let (assigned, others) = resolve_window_assignment(None, &forwards, &connected);
        assert_eq!(
            resolve_window_assignment(None, &backwards, &connected),
            (assigned, others.clone())
        );

        // And the order is the id order, not an accident of insertion.
        let mut expected: Vec<WindowId> = ids;
        expected.sort_unstable_by_key(|wid| wid.to_full_string());
        assert_eq!(assigned, expected[0]);
        assert_eq!(others, expected[1..]);
    }

    /// Explicit --window-id always used, even if it doesn't match any session.
    #[test]
    fn explicit_window_id_used_as_is() {
        let w1 = WindowId::new();
        let w_explicit = WindowId::new();
        let sessions: HashSet<WindowId> = [w1].into_iter().collect();
        let connected: HashMap<WindowId, bool> = HashMap::new();

        let (assigned, others) = resolve_window_assignment(Some(w_explicit), &sessions, &connected);

        assert_eq!(assigned, w_explicit, "should use the explicit ID");
        assert_eq!(others, vec![w1], "unconnected session window should be in others");
    }

    /// New window spawned while another is already connected — should not
    /// steal the connected window's ID.
    #[test]
    fn does_not_steal_connected_window() {
        let w1 = WindowId::new();
        let sessions: HashSet<WindowId> = [w1].into_iter().collect();
        let connected: HashMap<WindowId, bool> = [(w1, true)].into_iter().collect();

        let (assigned, others) = resolve_window_assignment(None, &sessions, &connected);

        assert_ne!(assigned, w1, "must not steal connected window");
        assert!(others.is_empty(), "w1 is connected so not in others");
    }

    /// Mix of connected and unconnected windows — only adopts an unconnected one.
    #[test]
    fn adopts_unconnected_skips_connected() {
        let w1 = WindowId::new();
        let w2 = WindowId::new();
        let sessions: HashSet<WindowId> = [w1, w2].into_iter().collect();
        let connected: HashMap<WindowId, bool> = [(w1, true)].into_iter().collect();

        let (assigned, others) = resolve_window_assignment(None, &sessions, &connected);

        assert_eq!(assigned, w2, "should adopt the unconnected window");
        assert!(others.is_empty(), "w1 is connected, w2 is assigned — nothing left");
    }

    /// Explicit window-id that matches a session — no duplication in others.
    #[test]
    fn explicit_id_matching_session_not_in_others() {
        let w1 = WindowId::new();
        let w2 = WindowId::new();
        let sessions: HashSet<WindowId> = [w1, w2].into_iter().collect();
        let connected: HashMap<WindowId, bool> = HashMap::new();

        let (assigned, others) = resolve_window_assignment(Some(w1), &sessions, &connected);

        assert_eq!(assigned, w1);
        assert_eq!(others, vec![w2], "only the other unconnected window");
    }

    pub(super) fn test_writer() -> SharedWriter {
        let (server, _client) = unix_stream_pair();
        let (_read, write) = tokio::io::split(server);
        test_shared_writer(write)
    }

    /// One claim with its own writer — extracted so the concurrency test
    /// stays flat (no nested async block inside a loop).
    async fn claim_for(
        registry: WindowShares,
        all: HashSet<WindowId>,
        requested: WindowId,
    ) -> WindowId {
        let writer = test_writer();
        let (assigned, _) = claim_window(&registry, Some(requested), &all, &writer).await;
        assigned
    }

    /// Defect 1: a window already claimed by one connection must never be
    /// handed to a second connection, even when the claim+register is the
    /// only thing serialising them. Sequential form is deterministic. Now
    /// exercises the `WindowShare` registry and the preserved `Arc::ptr_eq`
    /// participant-identity invariant (feature 015 T009).
    #[tokio::test]
    async fn claim_window_rejects_already_claimed_window() {
        let w1 = WindowId::new();
        let all: HashSet<WindowId> = [w1].into_iter().collect();
        let registry = new_window_shares();

        let writer_a = test_writer();
        let (assigned_a, _) = claim_window(&registry, Some(w1), &all, &writer_a).await;
        assert_eq!(assigned_a, w1, "first client adopts the requested window");

        let writer_b = test_writer();
        let (assigned_b, _) = claim_window(&registry, Some(w1), &all, &writer_b).await;
        assert_ne!(assigned_b, w1, "second client must NOT get the same window");

        let shares = registry.read().await;
        assert!(
            shares.get(&w1).expect("w1 still owned").is_controlled_by(&writer_a),
            "w1 must still belong to the original writer, not be overwritten",
        );
    }

    /// Defect 1 under true concurrency: N simultaneous Hellos for the same
    /// window ID must each end up owning a distinct window, and exactly one
    /// must win the requested ID (the rest get fresh IDs).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_claims_for_same_window_never_collide() {
        let w1 = WindowId::new();
        let all: HashSet<WindowId> = [w1].into_iter().collect();
        let registry = new_window_shares();

        let handles: Vec<_> = (0..16)
            .map(|_| tokio::spawn(claim_for(Arc::clone(&registry), all.clone(), w1)))
            .collect();

        let mut assigned: Vec<WindowId> = Vec::new();
        for h in handles {
            assigned.push(h.await.unwrap());
        }

        let unique: HashSet<WindowId> = assigned.iter().copied().collect();
        assert_eq!(
            unique.len(),
            assigned.len(),
            "every concurrent claim must get a unique window ID; collision = duplicate window",
        );
        assert_eq!(
            assigned.iter().filter(|&&id| id == w1).count(),
            1,
            "exactly one concurrent claim wins the requested window ID",
        );
    }

    /// Defect 3: once a window is legitimately re-adopted by a new client,
    /// a late/duplicate detach carrying the *old* connection's writer must
    /// not evict the new owner. Driven through the real `claim_window` /
    /// `release_window_if_owned` path over the `WindowShare` registry, so the
    /// `Arc::ptr_eq` participant-identity guard is exercised end to end
    /// (feature 015 T009).
    #[tokio::test]
    async fn stale_detach_does_not_evict_new_owner() {
        let w1 = WindowId::new();
        let all: HashSet<WindowId> = [w1].into_iter().collect();
        let registry = new_window_shares();

        // Client A connects and adopts w1.
        let writer_a = test_writer();
        let (a_assigned, _) = claim_window(&registry, Some(w1), &all, &writer_a).await;
        assert_eq!(a_assigned, w1);

        // A disconnects cleanly — it owns w1, so the share is released.
        {
            let mut shares = registry.write().await;
            assert!(release_window_if_owned(&mut shares, w1, &writer_a));
            assert!(!shares.contains_key(&w1), "owner detach frees the window");
        }

        // Client B reconnects and legitimately re-adopts the now-free w1.
        let writer_b = test_writer();
        let (b_assigned, _) = claim_window(&registry, Some(w1), &all, &writer_b).await;
        assert_eq!(b_assigned, w1, "B adopts w1 once it is free");

        // A late/duplicate detach from A's old writer must NOT evict B.
        {
            let mut shares = registry.write().await;
            let now_empty = release_window_if_owned(&mut shares, w1, &writer_a);
            assert!(!now_empty, "registry not empty — B still owns w1");
            assert!(
                shares.get(&w1).expect("w1 retained").is_controlled_by(&writer_b),
                "stale detach from the old writer must not evict the new owner",
            );
        }

        // B's own detach releases it.
        {
            let mut shares = registry.write().await;
            assert!(release_window_if_owned(&mut shares, w1, &writer_b));
            assert!(!shares.contains_key(&w1), "owner detach removes the entry");
        }
    }

    #[test]
    fn ai_clear_rewrite_applies_to_claude_and_codex() {
        let claude = AiProcessState::new_with_provider(AiProvider::ClaudeCode, AiState::Processing);
        let codex = AiProcessState::new_with_provider(AiProvider::CodexCode, AiState::Processing);
        let supported_events = [
            MetadataEvent::AiStateChanged(codex.clone()),
            MetadataEvent::AiStateChanged(claude.clone()),
        ];
        let unsupported_events = [MetadataEvent::AiStateCleared];
        let chunk_has_supported = chunk_mentions_ed3_provider(&supported_events);
        let chunk_has_no_supported = chunk_mentions_ed3_provider(&unsupported_events);

        assert!(ai_state_uses_ed3_filter(Some(&claude)));
        assert!(ai_state_uses_ed3_filter(Some(&codex)));
        assert!(!ai_state_uses_ed3_filter(None));
        assert!(chunk_has_supported);
        assert!(!chunk_has_no_supported);
        assert!(should_apply_ed3_filter(None, chunk_has_supported));
        assert!(!should_apply_ed3_filter(None, chunk_has_no_supported));
    }

    #[test]
    fn ai_scrollback_preservation_covers_pi() {
        let pi = AiProcessState::new_with_provider(AiProvider::Pi, AiState::Processing);
        let events = [MetadataEvent::AiStateChanged(pi.clone())];

        assert!(ai_state_uses_ed3_filter(Some(&pi)));
        assert!(chunk_mentions_ed3_provider(&events));
        assert!(should_apply_ed3_filter(None, chunk_mentions_ed3_provider(&events)));
    }

    #[test]
    fn pi_never_triggers_the_claude_picker_filter() {
        assert!(ai_provider_uses_claude_picker_filter(Some(AiProvider::ClaudeCode)));
        assert!(!ai_provider_uses_claude_picker_filter(Some(AiProvider::CodexCode)));
        assert!(!ai_provider_uses_claude_picker_filter(Some(AiProvider::Pi)));
        assert!(!ai_provider_uses_claude_picker_filter(None));
    }

    #[test]
    fn codex_task_label_metadata_preserves_legacy_wire_variant() {
        let session_id = SessionId::new();
        let Some((changed_message, changed_cwd)) = convert_metadata_event(
            MetadataEvent::TaskLabelChanged {
                provider: AiProvider::CodexCode,
                label: String::from("refactor parser"),
            },
            session_id,
        ) else {
            panic!("convert_metadata_event returned None for TaskLabelChanged");
        };

        assert!(changed_cwd.is_none());
        assert!(matches!(
            changed_message,
            ServerMessage::CodexTaskLabelChanged { session_id: sid, task_label }
                if sid == session_id && task_label == "refactor parser"
        ));

        let Some((cleared_message, cleared_cwd)) = convert_metadata_event(
            MetadataEvent::TaskLabelCleared { provider: AiProvider::CodexCode },
            session_id,
        ) else {
            panic!("convert_metadata_event returned None for TaskLabelCleared");
        };

        assert!(cleared_cwd.is_none());
        assert!(matches!(
            cleared_message,
            ServerMessage::CodexTaskLabelCleared { session_id: sid } if sid == session_id
        ));
    }

    #[test]
    fn pi_task_label_uses_the_generic_wire_variant_not_codex_legacy() {
        let session_id = SessionId::new();
        let Some((changed_message, changed_cwd)) = convert_metadata_event(
            MetadataEvent::TaskLabelChanged {
                provider: AiProvider::Pi,
                label: String::from("fix the flaky test"),
            },
            session_id,
        ) else {
            panic!("convert_metadata_event returned None for TaskLabelChanged");
        };

        assert!(changed_cwd.is_none());
        assert!(matches!(
            changed_message,
            ServerMessage::TaskLabelChanged {
                session_id: sid,
                provider: AiProvider::Pi,
                task_label,
            } if sid == session_id && task_label == "fix the flaky test"
        ));

        let Some((cleared_message, cleared_cwd)) = convert_metadata_event(
            MetadataEvent::TaskLabelCleared { provider: AiProvider::Pi },
            session_id,
        ) else {
            panic!("convert_metadata_event returned None for TaskLabelCleared");
        };

        assert!(cleared_cwd.is_none());
        assert!(matches!(
            cleared_message,
            ServerMessage::TaskLabelCleared { session_id: sid, provider: AiProvider::Pi }
                if sid == session_id
        ));
    }

    #[tokio::test]
    async fn dispatch_action_routes_to_target_and_acknowledges_requester() {
        let window_shares = new_window_shares();
        let window_id = WindowId::new();

        let (request_server, mut request_client) = unix_stream_pair();
        let (_request_read, request_write) = tokio::io::split(request_server);
        let request_writer: SharedWriter = test_shared_writer(request_write);

        let (target_server, mut target_client) = unix_stream_pair();
        let (_target_read, target_write) = tokio::io::split(target_server);
        let target_writer: SharedWriter = test_shared_writer(target_write);

        // The requester is a guest in the target's shared window, which is how
        // a client offers a window-arranging action to the window's owner.
        let mut share = WindowShare::new(
            Participant::local(&target_writer),
            scribe_config::SharingMode::FreeForAll,
            scribe_config::ControlAcquisition::FreeClaim,
            None,
        );
        share.add_participant(Participant::new(
            &request_writer,
            ControllerIdentity::Remote { device_name: "guest".to_owned() },
            ParticipantTransport::Remote,
        ));
        window_shares.write().await.insert(window_id, share);

        handle_dispatch_action(
            Some(window_id),
            AutomationAction::OpenSettings,
            &window_shares,
            window_id,
            &request_writer,
        )
        .await;

        let routed: ServerMessage = read_message(&mut target_client).await.unwrap();
        assert!(matches!(
            routed,
            ServerMessage::RunAction { action: AutomationAction::OpenSettings }
        ));

        let ack: ServerMessage = read_message(&mut request_client).await.unwrap();
        assert!(
            matches!(ack, ServerMessage::ActionDispatched { window_id: ack_id } if ack_id == window_id)
        );
    }

    #[tokio::test]
    async fn dispatch_action_is_refused_from_a_connection_that_lost_the_window() {
        let window_shares = new_window_shares();
        let window_id = WindowId::new();
        let (displaced_writer, mut displaced_client) = ci_test_writer();
        let (controller_writer, mut controller_client) = ci_test_writer();
        // The takeover left the window with its new controller only.
        window_shares.write().await.insert(
            window_id,
            WindowShare::new_single_controller(Participant::local(&controller_writer)),
        );

        handle_dispatch_action(
            None,
            AutomationAction::CloseTab,
            &window_shares,
            window_id,
            &displaced_writer,
        )
        .await;
        handle_dispatch_action(
            None,
            AutomationAction::OpenSettings,
            &window_shares,
            window_id,
            &controller_writer,
        )
        .await;

        let refusal: ServerMessage = read_message(&mut displaced_client).await.unwrap();
        assert!(
            matches!(refusal, ServerMessage::Error { message, .. } if message.contains("no longer holds"))
        );
        // The controller's own action is the first thing its client is asked
        // to run: the displaced connection's `CloseTab` never reached it.
        let routed: ServerMessage = read_message(&mut controller_client).await.unwrap();
        assert!(matches!(
            routed,
            ServerMessage::RunAction { action: AutomationAction::OpenSettings }
        ));
    }

    fn action_workspaces(assignments: &[(WindowId, SessionId)]) -> Arc<RwLock<WorkspaceManager>> {
        let mut manager = WorkspaceManager::new(Vec::new());
        let workspace_id = manager.create_workspace();
        for &(window_id, session_id) in assignments {
            manager.add_session(workspace_id, session_id, None);
            manager.assign_session_to_window(window_id, session_id);
        }
        Arc::new(RwLock::new(manager))
    }

    /// One connected controller window wired to a live socket pair: the
    /// window/share/socket/controller setup every correlated action-activity
    /// test dispatches against before diverging on origin, workspace mapping,
    /// and completion outcome.
    struct TargetWindow {
        window_shares: WindowShares,
        window_id: WindowId,
        writer: SharedWriter,
        client: tokio::net::UnixStream,
    }

    async fn new_target_window() -> TargetWindow {
        let window_shares = new_window_shares();
        let window_id = WindowId::new();
        let (target_server, client) = unix_stream_pair();
        let (_target_read, target_write) = tokio::io::split(target_server);
        let writer: SharedWriter = test_shared_writer(target_write);
        window_shares
            .write()
            .await
            .insert(window_id, WindowShare::new_single_controller(Participant::local(&writer)));
        TargetWindow { window_shares, window_id, writer, client }
    }

    async fn read_correlated_action(
        client: &mut tokio::net::UnixStream,
    ) -> (u64, AutomationAction) {
        match read_message(client).await.unwrap() {
            ServerMessage::RunActionCorrelated { correlation_id, action } => {
                (correlation_id, action)
            }
            message => panic!("expected correlated action, got {message:?}"),
        }
    }

    // @lat: [[test#Test Harness#Agent API action activity]]
    #[tokio::test(start_paused = true)]
    async fn agent_action_activity_spans_correlated_completion_and_overlapping_leases() {
        let state = crate::agent_api::AgentApiState::new(scribe_common::config::AgentApiConfig {
            activity_dwell_ms: 37,
            ..scribe_common::config::AgentApiConfig::default()
        });
        let mut transitions = state.take_activity_transitions().unwrap();
        let TargetWindow {
            window_shares,
            window_id,
            writer: target_writer,
            client: mut target_client,
        } = new_target_window().await;
        let origin = SessionId::new();
        let workspaces = action_workspaces(&[(window_id, origin)]);
        let run = tokio::spawn(run_agent_action(
            AgentActionContext {
                state: state.clone(),
                caller: 41,
                window_shares,
                workspace_manager: workspaces,
            },
            None,
            AutomationAction::NewTab,
            Some(origin),
        ));

        assert_eq!(transitions.recv().await, Some((origin, true)));
        let (correlation_id, action) = read_correlated_action(&mut target_client).await;
        assert!(matches!(action, AutomationAction::NewTab));
        assert!(!run.is_finished(), "activity must remain leased until completion");

        let overlap = state.activity().acquire(origin, 42);
        assert!(transitions.try_recv().is_err(), "overlap must not re-announce activity");
        let created_session_id = SessionId::new();
        assert!(state.complete_action(
            action_client_key(&target_writer),
            correlation_id,
            scribe_common::agent::AgentActionOutcome::Completed,
            Some(created_session_id),
        ));
        let result = run.await.unwrap().unwrap();
        assert_eq!(result.created_session_id, Some(created_session_id));

        tokio::time::advance(std::time::Duration::from_millis(37)).await;
        tokio::task::yield_now().await;
        assert!(transitions.try_recv().is_err(), "overlap keeps activity visible");
        drop(overlap);
        tokio::time::advance(std::time::Duration::from_millis(37)).await;
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        assert_eq!(transitions.try_recv().ok(), Some((origin, false)));
    }

    // @lat: [[test#Test Harness#Agent API action activity]]
    #[tokio::test]
    async fn absent_stale_or_mismatched_action_origin_emits_no_activity() {
        let state = crate::agent_api::AgentApiState::default();
        let mut transitions = state.take_activity_transitions().unwrap();
        let TargetWindow {
            window_shares, writer: target_writer, client: mut target_client, ..
        } = new_target_window().await;
        let other_window = WindowId::new();
        let mismatched = SessionId::new();
        let stale_origin = SessionId::new();
        let workspaces = action_workspaces(&[(other_window, mismatched)]);

        for (caller, origin) in [(51, None), (52, Some(stale_origin)), (53, Some(mismatched))] {
            let run = tokio::spawn(run_agent_action(
                AgentActionContext {
                    state: state.clone(),
                    caller,
                    window_shares: Arc::clone(&window_shares),
                    workspace_manager: Arc::clone(&workspaces),
                },
                None,
                AutomationAction::OpenFind,
                origin,
            ));
            let (correlation_id, _) = read_correlated_action(&mut target_client).await;
            assert!(state.complete_action(
                action_client_key(&target_writer),
                correlation_id,
                scribe_common::agent::AgentActionOutcome::Completed,
                None,
            ));
            run.await.unwrap().unwrap();
            assert!(
                transitions.try_recv().is_err(),
                "absent, stale, or cross-window origin must not emit activity"
            );
        }
    }

    // @lat: [[test#Test Harness#Agent API action activity]]
    #[tokio::test]
    async fn focus_session_activity_uses_explicit_target_over_origin() {
        let state = crate::agent_api::AgentApiState::default();
        let mut transitions = state.take_activity_transitions().unwrap();
        let TargetWindow {
            window_shares,
            window_id: target_window,
            writer: target_writer,
            client: mut target_client,
        } = new_target_window().await;
        let other_window = WindowId::new();
        let focused = SessionId::new();
        let mismatched = SessionId::new();
        let workspaces = action_workspaces(&[(target_window, focused), (other_window, mismatched)]);
        let run = tokio::spawn(run_agent_action(
            AgentActionContext {
                state: state.clone(),
                caller: 61,
                window_shares,
                workspace_manager: workspaces,
            },
            None,
            AutomationAction::FocusSession { session_id: focused },
            Some(mismatched),
        ));

        assert_eq!(transitions.recv().await, Some((focused, true)));
        let (correlation_id, _) = read_correlated_action(&mut target_client).await;
        assert!(state.complete_action(
            action_client_key(&target_writer),
            correlation_id,
            scribe_common::agent::AgentActionOutcome::Completed,
            None,
        ));
        run.await.unwrap().unwrap();
    }

    // @lat: [[test#Test Harness#Agent API action activity]]
    #[tokio::test]
    async fn agent_action_without_exactly_one_window_is_ambiguous_without_activity() {
        let state = crate::agent_api::AgentApiState::default();
        let mut transitions = state.take_activity_transitions().unwrap();
        let window_shares = new_window_shares();
        let origin = SessionId::new();
        let empty_workspaces = action_workspaces(&[]);
        assert!(matches!(
            run_agent_action(
                AgentActionContext {
                    state: state.clone(),
                    caller: 1,
                    window_shares: Arc::clone(&window_shares),
                    workspace_manager: empty_workspaces,
                },
                None,
                AutomationAction::OpenFind,
                Some(origin),
            )
            .await,
            Err(scribe_common::agent::AgentError::AmbiguousTarget { .. })
        ));

        let mut assignments = Vec::new();
        for _ in 0..2 {
            let (server, _client) = unix_stream_pair();
            let (_read, write) = tokio::io::split(server);
            let writer = test_shared_writer(write);
            let window_id = WindowId::new();
            window_shares
                .write()
                .await
                .insert(window_id, WindowShare::new_single_controller(Participant::local(&writer)));
            assignments.push((window_id, origin));
        }
        let mapped_workspaces = action_workspaces(&assignments[..1]);
        assert!(matches!(
            run_agent_action(
                AgentActionContext {
                    state: state.clone(),
                    caller: 1,
                    window_shares: Arc::clone(&window_shares),
                    workspace_manager: mapped_workspaces,
                },
                None,
                AutomationAction::OpenFind,
                Some(origin),
            )
            .await,
            Err(scribe_common::agent::AgentError::AmbiguousTarget { .. })
        ));
        assert!(transitions.try_recv().is_err(), "ambiguous actions must emit no activity");
    }

    // @lat: [[server#Server#Agent API#Actions and input#Focus resolves the session's window]]
    #[tokio::test]
    async fn focus_session_without_a_window_reaches_the_sessions_window() {
        let TargetWindow {
            window_shares,
            window_id: owner,
            writer: owner_writer,
            client: mut owner_client,
        } = new_target_window().await;
        let (bystander_server, _bystander_client) = unix_stream_pair();
        let (_read, bystander_write) = tokio::io::split(bystander_server);
        let bystander_writer = test_shared_writer(bystander_write);
        let bystander = WindowId::new();
        window_shares.write().await.insert(
            bystander,
            WindowShare::new_single_controller(Participant::local(&bystander_writer)),
        );
        let tab = SessionId::new();
        let workspaces = action_workspaces(&[(owner, tab), (bystander, SessionId::new())]);
        let focus = |session_id| AutomationAction::FocusSession { session_id };

        // The transient path a clicked link and `scribe action` use.
        let (request_server, mut request_client) = unix_stream_pair();
        let (_request_read, request_write) = tokio::io::split(request_server);
        let request_writer = test_shared_writer(request_write);
        handle_transient_dispatch_action(
            None,
            focus(tab),
            &window_shares,
            &workspaces,
            &request_writer,
        )
        .await;
        assert!(matches!(
            read_message(&mut owner_client).await.unwrap(),
            ServerMessage::RunAction { action: AutomationAction::FocusSession { session_id } } if session_id == tab
        ));
        assert!(matches!(
            read_message(&mut request_client).await.unwrap(),
            ServerMessage::ActionDispatched { window_id } if window_id == owner
        ));
        handle_transient_dispatch_action(
            None,
            focus(SessionId::new()),
            &window_shares,
            &workspaces,
            &request_writer,
        )
        .await;
        assert!(matches!(
            read_message(&mut request_client).await.unwrap(),
            ServerMessage::Error { .. }
        ));

        // The agent path resolves the same window instead of `ambiguous_target`.
        let state = crate::agent_api::AgentApiState::default();
        let context = || AgentActionContext {
            state: state.clone(),
            caller: 71,
            window_shares: Arc::clone(&window_shares),
            workspace_manager: Arc::clone(&workspaces),
        };
        let run = tokio::spawn(run_agent_action(context(), None, focus(tab), None));
        let (correlation_id, action) = read_correlated_action(&mut owner_client).await;
        assert!(
            matches!(action, AutomationAction::FocusSession { session_id } if session_id == tab)
        );
        assert!(state.complete_action(
            action_client_key(&owner_writer),
            correlation_id,
            scribe_common::agent::AgentActionOutcome::Completed,
            None,
        ));
        run.await.unwrap().unwrap();
        assert!(matches!(
            run_agent_action(context(), None, focus(SessionId::new()), None).await,
            Err(scribe_common::agent::AgentError::NotFound { .. })
        ));
    }

    #[tokio::test]
    async fn dispatch_action_reports_missing_window() {
        let window_shares = new_window_shares();
        let missing_window = WindowId::new();

        let (request_server, mut request_client) = unix_stream_pair();
        let (_request_read, request_write) = tokio::io::split(request_server);
        let request_writer: SharedWriter = test_shared_writer(request_write);

        handle_dispatch_action(
            Some(missing_window),
            AutomationAction::OpenSettings,
            &window_shares,
            missing_window,
            &request_writer,
        )
        .await;

        let response: ServerMessage = read_message(&mut request_client).await.unwrap();
        assert!(
            matches!(response, ServerMessage::Error { message, .. } if message.contains("window not connected"))
        );
    }

    /// Codex (and other Ratatui apps) gate their shaded prompt-panel painting
    /// on the OSC 10 (foreground) and OSC 11 (background) query responses.
    /// If `\e]10;?\e\\` doesn't get answered, Codex never sends OSC 11 and never
    /// emits the `\e[48;2;…m` SGR for the panel. These tests verify that the
    /// alacritty → `ScribeEventListener` path emits a well-formed `ColorRequest`
    /// with a formatter that produces the correct wire response.
    fn make_term_with_listener() -> (
        alacritty_terminal::Term<scribe_pty::event_listener::ScribeEventListener>,
        tokio::sync::mpsc::UnboundedReceiver<scribe_pty::event_listener::SessionEvent>,
    ) {
        use alacritty_terminal::Term;
        use alacritty_terminal::grid::Dimensions;
        use scribe_pty::event_listener::{ScribeEventListener, SessionEvent};
        use tokio::sync::mpsc;

        struct Tiny;
        impl Dimensions for Tiny {
            fn total_lines(&self) -> usize {
                1
            }
            fn screen_lines(&self) -> usize {
                1
            }
            fn columns(&self) -> usize {
                1
            }
        }

        let (event_tx, event_rx) = mpsc::unbounded_channel::<SessionEvent>();
        let listener = ScribeEventListener::new(SessionId::new(), event_tx);
        let term = Term::new(crate::session_manager::build_term_config(1), &Tiny, listener);
        (term, event_rx)
    }

    #[test]
    fn osc_10_query_emits_color_request_for_foreground_with_well_formed_response() {
        use alacritty_terminal::vte::ansi::{NamedColor, Processor, Rgb};
        use scribe_pty::event_listener::SessionEvent;

        let (mut term, mut event_rx) = make_term_with_listener();
        let mut processor: Processor<alacritty_terminal::vte::ansi::StdSyncHandler> =
            Processor::new();
        processor.advance(&mut term, b"\x1b]10;?\x1b\\");

        let event = event_rx.try_recv().expect("OSC 10 query should emit a ColorRequest event");
        let SessionEvent::ColorRequest(index, formatter) = event else {
            panic!("expected ColorRequest variant");
        };
        assert_eq!(
            index,
            NamedColor::Foreground as usize,
            "OSC 10 must map to NamedColor::Foreground (256)"
        );

        let response = formatter(Rgb { r: 0xeb, g: 0xdb, b: 0xb2 });
        assert!(response.starts_with("\x1b]10;rgb:"), "wire prefix wrong: {response:?}");
        assert!(response.ends_with("\x1b\\"), "ST terminator missing: {response:?}");
        assert!(
            response.contains("ebeb/dbdb/b2b2"),
            "8-bit channels must be encoded as duplicated 16-bit hex pairs: {response:?}"
        );
    }

    #[test]
    fn osc_11_query_emits_color_request_for_background_with_well_formed_response() {
        use alacritty_terminal::vte::ansi::{NamedColor, Processor, Rgb};
        use scribe_pty::event_listener::SessionEvent;

        let (mut term, mut event_rx) = make_term_with_listener();
        let mut processor: Processor<alacritty_terminal::vte::ansi::StdSyncHandler> =
            Processor::new();
        processor.advance(&mut term, b"\x1b]11;?\x1b\\");

        let event = event_rx.try_recv().expect("OSC 11 query should emit a ColorRequest event");
        let SessionEvent::ColorRequest(index, formatter) = event else {
            panic!("expected ColorRequest variant");
        };
        assert_eq!(
            index,
            NamedColor::Background as usize,
            "OSC 11 must map to NamedColor::Background (257)"
        );

        let response = formatter(Rgb { r: 0x28, g: 0x28, b: 0x28 });
        assert!(response.starts_with("\x1b]11;rgb:"), "wire prefix wrong: {response:?}");
        assert!(response.ends_with("\x1b\\"), "ST terminator missing: {response:?}");
        assert!(
            response.contains("2828/2828/2828"),
            "8-bit channels must be encoded as duplicated 16-bit hex pairs: {response:?}"
        );
    }

    /// Verifies the fallback color-lookup table that `current_term_color` uses
    /// when alacritty's runtime palette has no override for the queried index.
    /// If this returned `None` for Foreground / Background, the OSC reply would
    /// degrade to opaque black (see `current_term_color`), which is the most
    /// likely cause of Codex skipping its bg-shading code path.
    #[test]
    fn theme_color_for_index_returns_named_slots_for_osc_10_11_12() {
        use alacritty_terminal::vte::ansi::NamedColor;
        use scribe_common::theme::{Theme, ThemeColors};
        use std::borrow::Cow;

        let fg = [0.92, 0.86, 0.70, 1.0];
        let bg = [0.16, 0.16, 0.16, 1.0];
        let cursor = [0.5, 0.5, 0.5, 1.0];
        let theme = Theme::from_colors(&ThemeColors {
            name: Cow::Borrowed("test"),
            foreground: fg,
            background: bg,
            cursor,
            cursor_accent: bg,
            selection: [0.25, 0.25, 0.28, 1.0],
            selection_foreground: fg,
            ansi_colors: [[0.0, 0.0, 0.0, 1.0]; 16],
        });

        assert_eq!(
            theme_color_for_index(&theme, NamedColor::Foreground as usize),
            Some(fg),
            "OSC 10 must resolve to theme.foreground, not the black fallback"
        );
        assert_eq!(
            theme_color_for_index(&theme, NamedColor::Background as usize),
            Some(bg),
            "OSC 11 must resolve to theme.background, not the black fallback"
        );
        assert_eq!(
            theme_color_for_index(&theme, NamedColor::Cursor as usize),
            Some(cursor),
            "OSC 12 must resolve to theme.cursor, not the black fallback"
        );
    }

    /// Resolve a `Hello` claim against a map holding exactly `window` as a
    /// connected window, with no windows carrying sessions.
    fn resolve_claim_against_connected(
        requested: Option<WindowId>,
        window: WindowId,
        intent: ClaimIntent,
        controller: &ControllerIdentity,
        sharing_mode: scribe_config::SharingMode,
    ) -> ClaimResolution {
        // The value type is irrelevant to `resolve_window_claim` (it only asks
        // whether a window is connected), but a zero-sized one trips a lint, so
        // the map carries the window id again.
        let connected: HashMap<WindowId, WindowId> = HashMap::from([(window, window)]);
        let mode = claim_mode_for(intent, controller, sharing_mode);
        resolve_window_claim(requested, mode, &HashSet::new(), &connected)
    }

    // @lat: [[server#Remote Control#Sharing#Local Additive Join]]
    #[test]
    fn local_share_join_requires_explicit_intent() {
        let window = WindowId::new();

        assert!(matches!(
            resolve_claim_against_connected(
                Some(window),
                window,
                ClaimIntent::Plain,
                &ControllerIdentity::Local,
                scribe_config::SharingMode::SingleController,
            ),
            ClaimResolution::Assign { assigned, .. } if assigned != window
        ));
        let mode = scribe_config::SharingMode::FreeForAll;
        assert!(matches!(
            resolve_claim_against_connected(
                Some(window),
                window,
                ClaimIntent::Plain,
                &ControllerIdentity::Local,
                mode,
            ),
            ClaimResolution::Assign { assigned, .. } if assigned != window
        ));
        assert!(
            matches!(
                resolve_claim_against_connected(
                    Some(window),
                    window,
                    ClaimIntent::Join,
                    &ControllerIdentity::Local,
                    mode,
                ),
                ClaimResolution::AdditiveJoin { window_id } if window_id == window
            ),
            "{mode:?} must admit a local additive join"
        );

        assert!(matches!(
            resolve_claim_against_connected(
                Some(window),
                window,
                ClaimIntent::Takeover,
                &ControllerIdentity::Local,
                scribe_config::SharingMode::FreeForAll,
            ),
            ClaimResolution::Takeover { .. }
        ));
        assert!(matches!(
            resolve_claim_against_connected(
                None,
                window,
                ClaimIntent::Plain,
                &ControllerIdentity::Local,
                scribe_config::SharingMode::FreeForAll,
            ),
            ClaimResolution::Assign { assigned, .. } if assigned != window
        ));
    }

    // @lat: [[server#Remote Control#Sharing#A remote never displaces a shared window]]
    #[test]
    fn a_remote_claim_takes_over_under_take_control_and_only_joins_a_share() {
        let window = WindowId::new();
        let remote = ControllerIdentity::Remote { device_name: "peer".to_owned() };
        let claim = |intent, controller: &ControllerIdentity, mode| {
            resolve_claim_against_connected(Some(window), window, intent, controller, mode)
        };
        let (take, share) =
            (scribe_config::SharingMode::SingleController, scribe_config::SharingMode::FreeForAll);

        // Take control: arriving lands displaced, and the explicit claim takes it.
        assert!(matches!(
            claim(ClaimIntent::Plain, &remote, take),
            ClaimResolution::LostControl { .. }
        ));
        assert!(matches!(
            claim(ClaimIntent::Takeover, &remote, take),
            ClaimResolution::Takeover { window_id, .. } if window_id == window
        ));
        // Share: a remote joins however it asks, so no one is taken from.
        for intent in [ClaimIntent::Plain, ClaimIntent::Takeover] {
            assert!(matches!(
                claim(intent, &remote, share),
                ClaimResolution::AdditiveJoin { window_id } if window_id == window
            ));
        }
        // The owning machine can always take its own window back.
        assert!(matches!(
            claim(ClaimIntent::Takeover, &ControllerIdentity::Local, share),
            ClaimResolution::Takeover { window_id, .. } if window_id == window
        ));
    }

    /// Whether `writer` is one of the sinks a session's output fans out to.
    async fn has_sink(
        server: &IpcServerState,
        session_id: SessionId,
        writer: &SharedWriter,
    ) -> bool {
        let sessions = server.live_sessions.read().await;
        let session = sessions.get(&session_id).expect("live session");
        lock_sinks(&session.handles.client_writer).contains(writer)
    }

    /// The owner switches a shared window back to take control. Its remote
    /// guests are detached, and each is told why before the frame that
    /// displaces it: a displaced desktop reads nothing after
    /// `WindowTakenOver`, so a `ShareEnded` sent second never tore its roster
    /// down.
    // @lat: [[test#Test Harness#A Peer Without Its Window]]
    #[tokio::test]
    async fn guests_of_a_share_switched_to_take_control_hear_why_before_they_are_displaced() {
        let fixture = transfer_fixture([None, None]).await;
        let (guest, mut guest_client) = ci_test_writer();
        let window = fixture.source_window;
        {
            let mut shares = fixture.server.window_shares.write().await;
            let share = shares.get_mut(&window).expect("the fixture's share");
            share.mode = scribe_config::SharingMode::FreeForAll;
            share.control = ControlState::FreeForAll;
            share.add_participant(remote_peer(&guest));
        }

        // The default snapshot is take control.
        reconcile_shares_for_mode_change(&fixture.server, SharingSnapshot::default()).await;

        let notice = next_frame(&mut guest_client, "the share ending").await;
        assert!(matches!(
            notice,
            ServerMessage::ShareEnded {
                reason: scribe_common::protocol::ShareEndReason::ModeChangedToSingleController,
                ..
            }
        ));
        let displaced = next_frame(&mut guest_client, "the lost-control notice").await;
        assert!(matches!(displaced, ServerMessage::WindowTakenOver { .. }));
        assert!(
            connection_may_attach(&fixture.server.window_shares, window, &guest).await.is_none()
        );
    }

    /// The owner of a shared window disconnects. The share goes with it, so
    /// its remote guests stop being members. Each is told so in the frame a
    /// desktop acts on, after the notice that says why, and stops receiving
    /// the window's output.
    // @lat: [[test#Test Harness#A Peer Without Its Window]]
    #[tokio::test]
    async fn guests_of_a_share_its_owner_left_are_told_they_lost_the_window() {
        let fixture = transfer_fixture([None, None]).await;
        let (guest, mut guest_client) = ci_test_writer();
        let window = fixture.source_window;
        {
            let mut shares = fixture.server.window_shares.write().await;
            let share = shares.get_mut(&window).expect("the fixture's share");
            share.mode = scribe_config::SharingMode::FreeForAll;
            share.control = ControlState::FreeForAll;
            share.add_participant(remote_peer(&guest));
        }
        {
            let sessions = fixture.server.live_sessions.read().await;
            let session = sessions.get(&fixture.left_session).expect("live session");
            lock_sinks(&session.handles.client_writer).set_sole(Arc::clone(&guest), guest.queue());
        }
        assert!(has_sink(&fixture.server, fixture.left_session, &guest).await);
        assert!(
            connection_may_attach(&fixture.server.window_shares, window, &guest).await.is_some()
        );

        let owner = &fixture.writer;
        detach_client_window(window, &fixture.server, owner, false).await;

        let notice = next_frame(&mut guest_client, "the share ending").await;
        assert!(matches!(
            notice,
            ServerMessage::ShareEnded {
                reason: scribe_common::protocol::ShareEndReason::OwnerClosed,
                ..
            }
        ));
        let displaced = next_frame(&mut guest_client, "the lost-control notice").await;
        assert!(matches!(displaced, ServerMessage::WindowTakenOver { .. }));
        assert!(
            connection_may_attach(&fixture.server.window_shares, window, &guest).await.is_none()
        );
        assert!(
            !has_sink(&fixture.server, fixture.left_session, &guest).await,
            "a guest without the window kept its sink"
        );
    }

    /// Sharing is on. The owning machine takes its window back, which always
    /// leaves a single-controller share, and the remote it displaced dials
    /// again. The config makes that claim a join, but the share has one
    /// member, its controller: adding the remote welcomed a connection that
    /// every membership check then refused, with nothing to tell its client.
    // @lat: [[test#Test Harness#A Peer Without Its Window]]
    #[tokio::test]
    async fn a_remote_rejoining_a_window_the_owner_took_back_lands_as_lost_control() {
        let window = WindowId::new();
        let (owner, _owner_client) = ci_test_writer();
        let (guest, _guest_client) = ci_test_writer();
        let shares = new_window_shares();
        let mut guest_share = WindowShare::new_single_controller(remote_peer(&guest));
        guest_share.mode = scribe_config::SharingMode::FreeForAll;
        guest_share.control = ControlState::FreeForAll;
        shares.write().await.insert(window, guest_share);
        let sharing = SharingSnapshot {
            mode: scribe_config::SharingMode::FreeForAll,
            ..SharingSnapshot::default()
        };
        let remote = ControllerIdentity::Remote { device_name: "peer".to_owned() };
        let claim = |intent, controller| HelloClaim {
            requested_window_id: Some(window),
            intent,
            terminal_images: TerminalImageCapabilities::default(),
            controller,
        };
        let windows = HashSet::from([window]);

        let reclaim = claim(ClaimIntent::Takeover, &ControllerIdentity::Local);
        let took = resolve_and_register_claim(&shares, &reclaim, &windows, &owner, sharing).await;
        assert!(matches!(took, ClaimOutcome::Owned { displaced, .. } if displaced.len() == 1));

        for intent in [ClaimIntent::Plain, ClaimIntent::Takeover] {
            let rejoin = claim(intent, &remote);
            let landed =
                resolve_and_register_claim(&shares, &rejoin, &windows, &guest, sharing).await;
            assert!(matches!(
                landed,
                ClaimOutcome::LostControl { window_id, controller: ControllerIdentity::Local }
                    if window_id == window
            ));
        }
        assert_eq!(shares.read().await.get(&window).map(|share| share.participants.len()), Some(1));
        assert!(connection_may_attach(&shares, window, &guest).await.is_none());
        assert!(connection_may_attach(&shares, window, &owner).await.is_some());
    }

    // @lat: [[server#Sessions#PTY Reader Task]]
    #[tokio::test]
    async fn closed_clipboard_channel_parks_the_reader_arm() {
        let (tx, mut rx) = new_clipboard_command_channel();
        tx.send(ClipboardCommand::RefreshPolicy {
            policy: scribe_common::config::ClipboardPolicyConfig::default(),
        })
        .unwrap();
        drop(tx);

        // Buffered commands still arrive after the close.
        assert!(matches!(
            next_clipboard_command(&mut rx).await,
            ClipboardCommand::RefreshPolicy { .. }
        ));

        let drained = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            next_clipboard_command(&mut rx),
        )
        .await;
        assert!(
            drained.is_err(),
            "a drained, closed clipboard channel must park the select arm, not complete instantly"
        );
    }

    // @lat: [[server#Sessions#PTY Reader Task#Focus State On Reporting Enable]]
    #[test]
    fn focus_state_is_delivered_only_on_the_enable_edge() {
        let mut was_active = false;
        assert!(focus_mode_newly_enabled(&mut was_active, true), "off→on owes the state");
        assert!(!focus_mode_newly_enabled(&mut was_active, true), "steady on owes nothing");
        assert!(!focus_mode_newly_enabled(&mut was_active, false), "disable edge owes nothing");
        assert!(!focus_mode_newly_enabled(&mut was_active, false), "steady off owes nothing");
        assert!(focus_mode_newly_enabled(&mut was_active, true), "re-enable owes it again");
    }

    #[tokio::test]
    async fn finalizing_a_session_exit_cancels_its_reader() {
        let gate = SessionExitGate::new();
        let live_sessions = new_live_session_registry();
        let window_shares = new_window_shares();
        let workspace_manager = Arc::new(RwLock::new(WorkspaceManager::new(Vec::new())));
        let client_writer = initial_client_writer(None);

        finalize_session_exit(
            &gate,
            SessionExitContext {
                session_id: SessionId::new(),
                client_writer: &client_writer,
                live_sessions: &live_sessions,
                window_shares: &window_shares,
                workspace_manager: &workspace_manager,
            },
            ChildExit::UNKNOWN,
        )
        .await;

        assert!(
            gate.is_cancelled(),
            "the exit funnel must stop the reader, including on the watcher path where nothing else does"
        );
    }

    /// Build a shared-mode share holding one local participant, the shape a
    /// viewport report needs (`SingleController` never reaches that path).
    async fn shared_window_with_participant(writer: &SharedWriter) -> (WindowShares, WindowId) {
        let window_shares = new_window_shares();
        let window_id = WindowId::new();
        window_shares.write().await.insert(
            window_id,
            WindowShare::new(
                Participant::local(writer),
                scribe_config::SharingMode::FreeForAll,
                scribe_config::ControlAcquisition::FreeClaim,
                None,
            ),
        );
        (window_shares, window_id)
    }

    fn viewport(cols: u16, rows: u16) -> TerminalSize {
        TerminalSize { cols, rows, cell_width: 8, cell_height: 16 }
    }

    #[tokio::test]
    async fn shared_viewports_compete_only_within_the_same_session() {
        let owner = test_writer();
        let viewer = test_writer();
        let (shares, window) = shared_window_with_participant(&owner).await;
        let (a, b) = (SessionId::new(), SessionId::new());
        shares.write().await.get_mut(&window).unwrap().add_participant(Participant::local(&viewer));
        record_viewport_report(&shares, window, &owner, a, viewport(80, 47)).await;
        record_viewport_report(&shares, window, &viewer, a, viewport(90, 37)).await;
        record_viewport_report(&shares, window, &owner, b, viewport(71, 42)).await;
        let mut shares = shares.write().await;
        let share = shares.get_mut(&window).unwrap();
        assert_eq!(share.smallest_viewport(a), Some((37, 80)));
        assert_eq!(share.smallest_viewport(b), Some((42, 71)));
        share.grid.pending.clear();
        share.remove_participant_by_writer(&viewer);
        assert_eq!(share.grid.pending, HashSet::from([a]));
        assert_eq!(share.smallest_viewport(a), Some((47, 80)));
    }

    /// Repeated reports must neither spawn more timers nor postpone the first apply.
    #[tokio::test(start_paused = true)]
    async fn repeated_viewport_reports_settle_to_one_trailing_apply() {
        let writer = test_writer();
        let (window_shares, window_id) = shared_window_with_participant(&writer).await;

        let session = SessionId::new();
        let mut armed = Vec::new();
        for step in 0..12u16 {
            let report = viewport(120 - step, 40);
            armed.extend(
                record_viewport_report(&window_shares, window_id, &writer, session, report).await,
            );
        }

        assert_eq!(armed.len(), 1, "a report burst arms exactly one trailing timer");
        let start = tokio::time::Instant::now();
        assert!(await_viewport_batch(&window_shares, window_id, armed[0]).await);
        assert!(start.elapsed() <= std::time::Duration::from_millis(51));
        let mut shares = window_shares.write().await;
        let share = shares.get_mut(&window_id).unwrap();
        assert_eq!(share.smallest_viewport(session), Some((40, 109)));
        share.grid.pending.clear();
        assert!(share.grid.finish_batch(armed[0]).is_none());
        assert!(share.grid.scheduled.is_none());
    }

    /// A report that arrives after the previous burst settled must arm a fresh
    /// timer — the debounce coalesces a burst, it does not swallow later resizes.
    #[tokio::test(start_paused = true)]
    async fn a_report_after_the_burst_settles_arms_a_fresh_timer() {
        let writer = test_writer();
        let (window_shares, window_id) = shared_window_with_participant(&writer).await;

        let session = SessionId::new();
        let first =
            record_viewport_report(&window_shares, window_id, &writer, session, viewport(100, 30))
                .await
                .expect("the first report arms a timer");
        assert!(await_viewport_batch(&window_shares, window_id, first).await);
        window_shares.write().await.get_mut(&window_id).unwrap().grid.pending.clear();
        let during_apply =
            record_viewport_report(&window_shares, window_id, &writer, session, viewport(90, 30))
                .await;
        assert!(during_apply.is_none(), "no overlapping apply during a slow replay");
        let second = window_shares
            .write()
            .await
            .get_mut(&window_id)
            .unwrap()
            .grid
            .finish_batch(first)
            .expect("a later report arms its own trailing apply");
        assert_eq!(second - tokio::time::Instant::now(), RESIZE_APPLY_INTERVAL);
    }

    /// A window closing mid-debounce must not drive a resize into a share that no
    /// longer exists; the waiter reports "nothing to apply" instead.
    #[tokio::test(start_paused = true)]
    async fn a_window_closing_mid_debounce_cancels_its_trailing_apply() {
        let writer = test_writer();
        let (window_shares, window_id) = shared_window_with_participant(&writer).await;

        let deadline = record_viewport_report(
            &window_shares,
            window_id,
            &writer,
            SessionId::new(),
            viewport(100, 30),
        )
        .await
        .expect("the first report arms a timer");
        window_shares.write().await.remove(&window_id);

        assert!(
            !await_viewport_batch(&window_shares, window_id, deadline).await,
            "a departed window has no grid to apply"
        );
    }

    /// Replay a report stream through a [`ResizePacer`], standing in for the
    /// trailing task: a timer armed at a deadline fires the moment the clock
    /// passes it, and one final drain settles the stream. Returns the instant of
    /// every apply and the size it carried.
    fn pace_reports(
        reports: &[(std::time::Instant, TerminalSize)],
    ) -> Vec<(std::time::Instant, TerminalSize)> {
        let mut pacer = ResizePacer::default();
        let mut applies = Vec::new();
        let mut deadline: Option<std::time::Instant> = None;
        for (at, report) in reports.iter().copied() {
            match deadline {
                Some(due) if due <= at => {
                    applies.extend(pacer.take_pending(due).map(|pending| (due, pending)));
                    deadline = None;
                }
                _ => {}
            }
            match pacer.admit(report, at) {
                ResizeAdmission::ApplyNow => applies.push((at, report)),
                ResizeAdmission::Arm(delay) => deadline = Some(at + delay),
                ResizeAdmission::Coalesced => {}
            }
        }
        if let Some(due) = deadline {
            applies.extend(pacer.take_pending(due).map(|pending| (due, pending)));
        }
        applies
    }

    /// Finding #25: a drag republished a pane's grid every frame and each report
    /// drove its own `Term` reflow plus `TIOCSWINSZ`, so the applies ran at event
    /// rate. The stream must now collapse to applies no closer than 250 ms apart,
    /// and the last one must carry the size the drag stopped at.
    #[test]
    fn a_resize_drag_paces_applies_to_four_per_second() {
        let base = std::time::Instant::now();
        let reports: Vec<_> = (0..60u16)
            .map(|step| {
                let at = base + std::time::Duration::from_millis(u64::from(step) * 16);
                (at, viewport(120 - step, 40))
            })
            .collect();

        let applies = pace_reports(&reports);

        assert!(
            applies.len() < reports.len() / 4,
            "60 reports over ~1s must not cost 60 reflows, got {}",
            applies.len()
        );
        for pair in applies.windows(2) {
            assert!(
                pair[1].0.duration_since(pair[0].0) >= RESIZE_APPLY_INTERVAL,
                "applies must stay at least one interval apart"
            );
        }
        assert_eq!(
            applies.last().expect("a drag applies at least once").1,
            reports.last().expect("the drag reported at least once").1,
            "the drag settles on the size it stopped at, not on a mid-drag one"
        );
    }

    /// Pacing must not tax an isolated resize: the first report of a stream, and
    /// any report a full interval after the previous apply, goes straight through.
    #[test]
    fn an_isolated_resize_applies_without_delay() {
        let base = std::time::Instant::now();
        let mut pacer = ResizePacer::default();

        assert!(
            matches!(pacer.admit(viewport(100, 30), base), ResizeAdmission::ApplyNow),
            "nothing has been applied yet, so the first report cannot be late"
        );
        let settled = base + RESIZE_APPLY_INTERVAL;
        assert!(
            matches!(pacer.admit(viewport(90, 30), settled), ResizeAdmission::ApplyNow),
            "a report a full interval later is a fresh resize, not part of a burst"
        );
        assert!(
            pacer.take_pending(settled).is_none(),
            "an immediate apply leaves no trailing work behind"
        );
    }

    // ── Workspace transfer (spec 029) ───────────────────────────────

    /// Fetcher that must never run: the transfer transaction touches no
    /// release machinery.
    struct UnusedReleaseFetcher;

    impl crate::releases::ReleaseFetcher for UnusedReleaseFetcher {
        fn fetch_releases(&self) -> crate::releases::FetchReleasesFuture<'_> {
            Box::pin(async { panic!("release fetcher must not run in transfer tests") })
        }
    }

    /// A full `IpcServerState` over the given registries, with every
    /// unrelated subsystem inert.
    fn transfer_server_state(
        workspace_manager: Arc<RwLock<WorkspaceManager>>,
        live_sessions: LiveSessionRegistry,
        window_shares: WindowShares,
    ) -> IpcServerState {
        IpcServerState {
            config: Arc::new(crate::config::CurrentConfig::new(
                crate::config::ScribeConfig::default(),
            )),
            session_manager: Arc::new(SessionManager::with_scrollback(100)),
            workspace_manager,
            beads_boards: BeadsBoardCache::default(),
            live_sessions,
            window_shares: Arc::clone(&window_shares),
            ci_views: Arc::default(),
            github_ci_tracker: GithubCiTrackerHandle::default(),
            updater_handle: Arc::new(crate::updater::spawn_updater(
                window_shares,
                scribe_common::config::UpdateConfig {
                    enabled: false,
                    ..scribe_common::config::UpdateConfig::default()
                },
            )),
            release_catalog: Arc::new(Mutex::new(crate::releases::ReleaseCatalog::default())),
            release_fetcher: Arc::new(UnusedReleaseFetcher),
            env_store: Arc::new(crate::env_store::EnvStoreState::default()),
            remote_control: RemoteControl::in_memory(),
            git_ref_watcher: Arc::new(GitRefWatcherControl::new(false)),
            agent_api: crate::agent_api::AgentApiState::new(
                scribe_common::config::AgentApiConfig::default(),
            ),
            recovered_sessions: Arc::new(std::sync::Mutex::new(HashMap::new())),
            workspace_transfers: crate::workspace_transfer::new_transfer_gate(),
            mirror_streams: Arc::default(),
        }
    }

    /// One source window holding two single-session workspaces side by side,
    /// its controller advertising the transfer capability, live over real
    /// PTY pairs. The returned socket reads the controller-bound frames.
    struct TransferFixture {
        server: IpcServerState,
        writer: SharedWriter,
        client_read: tokio::io::ReadHalf<tokio::net::UnixStream>,
        source_window: WindowId,
        left_workspace: WorkspaceId,
        right_workspace: WorkspaceId,
        left_session: SessionId,
        right_session: SessionId,
        slaves: Vec<std::os::fd::OwnedFd>,
    }

    fn transfer_leaf(workspace_id: WorkspaceId, session_ids: Vec<SessionId>) -> WorkspaceTreeNode {
        let pane_trees = session_ids.iter().map(|_| None).collect();
        WorkspaceTreeNode::Leaf { workspace_id, session_ids, pane_trees, active_tab_index: 0 }
    }

    struct TransferHandoff {
        state: crate::handoff::HandoffState,
        masters: Vec<std::os::fd::OwnedFd>,
        slaves: Vec<std::os::fd::OwnedFd>,
    }

    fn transfer_handoff(
        sessions: &[(WindowId, SessionId, WorkspaceId, Option<&str>)],
    ) -> TransferHandoff {
        let mut handoff_sessions = Vec::new();
        let mut masters = Vec::new();
        let mut slaves = Vec::new();
        for &(window_id, session_id, workspace_id, envelope) in sessions {
            let pty = nix::pty::openpty(None, None).unwrap();
            handoff_sessions.push(crate::handoff::HandoffSession {
                shell_name: String::from("bash"),
                env_window_id: Some(window_id),
                env_envelope_id: envelope.map(str::to_owned),
                ..crate::handoff::HandoffSession::minimal(session_id, workspace_id)
            });
            masters.push(pty.master);
            slaves.push(pty.slave);
        }
        TransferHandoff {
            state: crate::handoff::HandoffState {
                version: crate::handoff::HANDOFF_VERSION,
                sessions: handoff_sessions,
                workspaces: vec![],
                workspace_tree: None,
                windows: vec![],
                ci_windows: vec![],
                transfer_ledger: vec![],
            },
            masters,
            slaves,
        }
    }

    fn transfer_manager(
        source_window: WindowId,
        left: (WorkspaceId, SessionId),
        right: (WorkspaceId, SessionId),
    ) -> WorkspaceManager {
        let mut manager = WorkspaceManager::new(vec![]);
        for (workspace_id, session_id) in [left, right] {
            manager.add_session(workspace_id, session_id, None);
            manager.assign_session_to_window(source_window, session_id);
        }
        manager.set_window_tree(
            source_window,
            WorkspaceTreeNode::Split {
                direction: scribe_common::protocol::LayoutDirection::Horizontal,
                ratio: 0.5,
                first: Box::new(transfer_leaf(left.0, vec![left.1])),
                second: Box::new(transfer_leaf(right.0, vec![right.1])),
            },
        );
        manager
    }

    async fn attach_transfer_controller(
        live_sessions: &LiveSessionRegistry,
        writer: &SharedWriter,
        session_ids: &[SessionId],
    ) {
        let live = live_sessions.read().await;
        for &session_id in session_ids {
            if let Some(session) = live.get(&session_id) {
                attach_sole_sink(session, writer);
            }
        }
    }

    async fn transfer_fixture(env_envelope_ids: [Option<&str>; 2]) -> TransferFixture {
        transfer_fixture_with_handoff(env_envelope_ids, |_| {}).await
    }

    async fn transfer_fixture_with_handoff(
        env_envelope_ids: [Option<&str>; 2],
        configure: impl FnOnce(&mut [HandoffSession]),
    ) -> TransferFixture {
        let (server_stream, client_stream) = unix_stream_pair();
        let (_server_read, server_write) = tokio::io::split(server_stream);
        let (client_read, _client_write) = tokio::io::split(client_stream);
        let writer = test_shared_writer(server_write);
        let source_window = WindowId::new();
        let left = (WorkspaceId::new(), SessionId::new());
        let right = (WorkspaceId::new(), SessionId::new());
        let mut handoff = transfer_handoff(&[
            (source_window, left.1, left.0, env_envelope_ids[0]),
            (source_window, right.1, right.0, env_envelope_ids[1]),
        ]);
        configure(&mut handoff.state.sessions);
        let workspace_manager = Arc::new(RwLock::new(transfer_manager(source_window, left, right)));
        let manager = SessionManager::restore_from_handoff(&handoff.state, handoff.masters, 100);
        let live_sessions = new_live_session_registry();
        let shares = new_window_shares();
        activate_pending_sessions(
            &manager,
            &workspace_manager,
            &live_sessions,
            &shares,
            &Arc::new(GitRefWatcherControl::new(false)),
        )
        .await;
        wait_for_live_sessions(&live_sessions, 2).await;
        attach_transfer_controller(&live_sessions, &writer, &[left.1, right.1]).await;
        let participant = Participant::local(&writer);
        writer.queue().set_capability(Cap::WorkspaceTransfer, true);
        writer.queue().set_capability(Cap::TabTransfer, true);
        shares.write().await.insert(source_window, WindowShare::new_single_controller(participant));
        TransferFixture {
            server: transfer_server_state(workspace_manager, live_sessions, shares),
            writer,
            client_read,
            source_window,
            left_workspace: left.0,
            right_workspace: right.0,
            left_session: left.1,
            right_session: right.1,
            slaves: handoff.slaves,
        }
    }

    // @lat: [[server#Workspaces#CWD Fallback Detection]]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn subscribe_probes_launch_cwd_and_replays_shell_reports_once_per_session() {
        let expected = std::env::current_dir().unwrap();
        let reported = PathBuf::from("/work/reported");
        let mut fixture = transfer_fixture_with_handoff([None, None], |sessions| {
            sessions[0].cwd = Some(PathBuf::from("/work/launch"));
            sessions[0].cwd_reported = Some(false);
            sessions[1].cwd = Some(reported.clone());
            sessions[1].cwd_reported = Some(true);
        })
        .await;
        let server = &fixture.server;
        let id = fixture.left_session;
        for _ in 0..2 {
            handle_subscribe(
                &[id, id, fixture.right_session],
                &server.workspace_manager,
                &fixture.writer,
                &server.live_sessions,
            )
            .await;
            assert!(matches!(next_frame(&mut fixture.client_read, "fallback CWD").await,
                ServerMessage::CwdChanged { session_id, cwd } if session_id == id && cwd == expected));
            assert!(matches!(next_frame(&mut fixture.client_read, "reported CWD").await,
                ServerMessage::CwdChanged { session_id, cwd } if session_id == fixture.right_session && cwd == reported));
        }
        let mut sessions = server.live_sessions.write().await;
        assert_eq!(sessions[&id].meta.cwd.as_ref(), Some(&expected));
        assert_eq!(sessions[&fixture.right_session].meta.cwd.as_ref(), Some(&reported));
        assert_eq!(sessions[&id].stage_for_handoff(id).0.cwd_reported, Some(false));
        let right = fixture.right_session;
        assert_eq!(sessions[&right].stage_for_handoff(right).0.cwd_reported, Some(true));
        let session = sessions.get_mut(&right).unwrap();
        assert!(record_cwd_report(session, &reported));
        assert!(!record_cwd_report(session, &reported));
    }

    // @lat: [[server#Sessions#CWD Change Suppression]]
    async fn expect_project_report<R: tokio::io::AsyncRead + Unpin>(
        reader: &mut R,
        id: SessionId,
        dir: &str,
    ) {
        assert!(matches!(next_frame(reader, "CWD").await,
            ServerMessage::CwdChanged { session_id, cwd } if session_id == id && cwd == Path::new(dir)));
        assert!(matches!(next_frame(reader, "workspace").await,
            ServerMessage::WorkspaceNamed { project_root: Some(path), .. } if path == Path::new(dir)));
    }

    #[tokio::test]
    async fn cwd_report_reaches_only_attached_sinks_and_its_windows_dormant_viewers() {
        let mut fixture = transfer_fixture([None, None]).await;
        let server = &fixture.server;
        let id = fixture.left_session;
        let sinks = Arc::clone(&server.live_sessions.read().await[&id].handles.client_writer);
        let (viewer, mut dormant) = ci_test_writer();
        let (other, mut bystander) = ci_test_writer();
        let (joining, mut before_welcome) = ci_test_writer();
        let mut viewer_participant = Participant::local(&viewer);
        viewer_participant.cwd_queue = Some(viewer.queue());
        let mut other_participant = Participant::local(&other);
        other_participant.cwd_queue = Some(other.queue());
        let owner_queue = fixture.writer.queue();
        {
            let mut shares = server.window_shares.write().await;
            let share = shares.get_mut(&fixture.source_window).unwrap();
            share.participant_for_writer_mut(&fixture.writer).unwrap().cwd_queue =
                Some(owner_queue);
            share.add_participant(viewer_participant);
            share.add_participant(Participant::local(&joining));
            shares.insert(WindowId::new(), WindowShare::new_single_controller(other_participant));
        }
        server.workspace_manager.write().await.set_roots(vec![PathBuf::from("/work")]);
        let runtime = MetadataRuntime {
            workspace_manager: &server.workspace_manager,
            live_sessions: &server.live_sessions,
            window_shares: &server.window_shares,
            git_ref_watcher: &server.git_ref_watcher,
        };
        let first = "/work/first";
        send_metadata_event(MetadataEvent::CwdChanged(first.into()), id, &sinks, runtime).await;
        expect_project_report(&mut fixture.client_read, id, first).await;
        expect_project_report(&mut dormant, id, first).await;
        assert!(matches!(next_frame(&mut fixture.client_read, "attached branch").await,
            ServerMessage::GitBranch { session_id, .. } if session_id == id));
        assert!(lock_sinks(&sinks).detach(&fixture.writer));
        let second = "/work/second";
        send_metadata_event(MetadataEvent::CwdChanged(second.into()), id, &sinks, runtime).await;
        expect_project_report(&mut fixture.client_read, id, second).await;
        expect_project_report(&mut dormant, id, second).await;
        assert!(lock_sinks(&sinks).is_empty());
        // Queue a marker behind any duplicate or misrouted frames on each connection.
        for writer in [&fixture.writer, &viewer, &other, &joining] {
            send_message(writer, &ServerMessage::Bell { session_id: id }).await;
        }
        assert!(matches!(
            next_frame(&mut fixture.client_read, "owner marker").await,
            ServerMessage::Bell { .. }
        ));
        for reader in [&mut dormant, &mut bystander, &mut before_welcome] {
            assert!(matches!(
                next_frame(reader, "window marker").await,
                ServerMessage::Bell { .. }
            ));
        }
    }

    // @lat: [[server#Sessions#Git Branch Detection#Branch Resolution in ListSessions]]
    #[tokio::test]
    async fn session_list_rechecks_cwd_and_project_after_a_branch_miss() {
        let mut fixture = transfer_fixture([None, None]).await;
        let server = &fixture.server;
        let id = fixture.left_session;
        let old = PathBuf::from("/work/old");
        let new = PathBuf::from("/work/new/src");
        server.live_sessions.write().await.get_mut(&id).unwrap().meta.cwd = Some(old.clone());
        let mut wm = server.workspace_manager.write().await;
        wm.set_roots(vec![PathBuf::from("/work")]);
        wm.on_cwd_changed(id, &old);

        // Stall the first snapshot at the workspace guard. Queue a live writer
        // behind its read guard so the change lands during branch resolution.
        let list = handle_list_sessions(
            &server.live_sessions,
            &server.workspace_manager,
            &fixture.writer,
            fixture.source_window,
            false,
        );
        let change = async {
            let mut sessions = server.live_sessions.write().await;
            sessions.get_mut(&id).unwrap().meta.cwd = Some(new.clone());
            server.workspace_manager.write().await.on_cwd_changed(id, &new);
        };
        tokio::join!(biased; list, change, async { drop(wm) });

        let ServerMessage::SessionList { sessions, workspaces, .. } =
            next_frame(&mut fixture.client_read, "refreshed session list").await
        else {
            panic!("expected session list");
        };
        let session = sessions.iter().find(|s| s.session_id == id).unwrap();
        let region =
            workspaces.iter().find(|ws| ws.workspace_id == fixture.left_workspace).unwrap();
        assert_eq!(session.cwd.as_ref(), Some(&new));
        assert_eq!(region.project_root.as_deref(), Some(Path::new("/work/new")));
    }

    async fn wait_for_live_sessions(live_sessions: &LiveSessionRegistry, expected: usize) {
        for _ in 0..100 {
            if live_sessions.read().await.len() == expected {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("live-session fixture did not activate {expected} sessions");
    }

    impl TransferFixture {
        async fn run(
            &mut self,
            transfer_id: u64,
            workspace_id: WorkspaceId,
            target_window_id: WindowId,
        ) -> WorkspaceTransferResult {
            let mut context = ClientDispatchContext {
                server: &self.server,
                writer: &self.writer,
                window_id: self.source_window,
                is_remote: false,
            };
            run_workspace_transfer(transfer_id, workspace_id, target_window_id, &mut context).await
        }

        async fn run_tab(
            &mut self,
            transfer_id: u64,
            workspace_id: WorkspaceId,
            tab_session_id: SessionId,
            target_window_id: WindowId,
        ) -> WorkspaceTransferResult {
            let mut context = ClientDispatchContext {
                server: &self.server,
                writer: &self.writer,
                window_id: self.source_window,
                is_remote: false,
            };
            run_tab_transfer(
                transfer_id,
                workspace_id,
                tab_session_id,
                target_window_id,
                &mut context,
            )
            .await
        }

        /// Byte-serialized workspace-manager image plus each live session's
        /// env coordinates — the "byte-identical refusal" oracle.
        async fn state_snapshot(&self) -> (Vec<u8>, Vec<(SessionId, WindowId)>) {
            let wm = self.server.workspace_manager.read().await;
            let (workspaces, tree, mut windows) = wm.serialize_for_handoff();
            windows.sort_by_key(|window| window.window_id.to_full_string());
            let mut encoded = rmp_serde::to_vec_named(&workspaces).expect("workspaces");
            encoded.extend(rmp_serde::to_vec_named(&tree).expect("tree"));
            encoded.extend(rmp_serde::to_vec_named(&windows).expect("windows"));
            drop(wm);
            let sessions = self.server.live_sessions.read().await;
            let mut env: Vec<(SessionId, WindowId)> =
                sessions.iter().map(|(&id, live)| (id, live.env_window_id)).collect();
            env.sort_by_key(|(id, _)| id.to_full_string());
            (encoded, env)
        }
    }

    struct MoveFixture {
        server: IpcServerState,
        source_writer: SharedWriter,
        target_writer: SharedWriter,
        source_read: tokio::io::ReadHalf<tokio::net::UnixStream>,
        target_read: tokio::io::ReadHalf<tokio::net::UnixStream>,
        source_window: WindowId,
        target_window: WindowId,
        workspaces: [WorkspaceId; 4],
        sessions: [SessionId; 4],
        _slaves: Vec<std::os::fd::OwnedFd>,
    }

    fn fixture_tree(items: &[(WorkspaceId, SessionId)]) -> WorkspaceTreeNode {
        let mut trees =
            items.iter().map(|&(workspace, session)| transfer_leaf(workspace, vec![session]));
        let first = trees.next().expect("fixture window has a workspace");
        trees.fold(first, |first, second| WorkspaceTreeNode::Split {
            direction: scribe_common::protocol::LayoutDirection::Horizontal,
            ratio: 0.5,
            first: Box::new(first),
            second: Box::new(second),
        })
    }

    fn move_fixture_manager(
        source_count: usize,
        source_window: WindowId,
        target_window: WindowId,
        workspaces: &[WorkspaceId; 4],
        sessions: &[SessionId; 4],
    ) -> WorkspaceManager {
        let mut state = WorkspaceManager::new(vec![]);
        for index in 0..4 {
            let window = if index < source_count { source_window } else { target_window };
            state.add_session(workspaces[index], sessions[index], None);
            state.assign_session_to_window(window, sessions[index]);
        }
        let tree = |range: std::ops::Range<usize>| {
            fixture_tree(
                &range.map(|index| (workspaces[index], sessions[index])).collect::<Vec<_>>(),
            )
        };
        state.set_window_tree(source_window, tree(0..source_count));
        state.set_window_tree(target_window, tree(source_count..4));
        state
    }

    type MoveFixtureConnection =
        (SharedWriter, tokio::io::ReadHalf<tokio::net::UnixStream>, Participant);

    async fn move_fixture_connection(
        live_sessions: &LiveSessionRegistry,
        session_ids: &[SessionId],
    ) -> MoveFixtureConnection {
        let (server_stream, client_stream) = unix_stream_pair();
        let (_server_read, server_write) = tokio::io::split(server_stream);
        let (client_read, _client_write) = tokio::io::split(client_stream);
        let writer = test_shared_writer(server_write);
        attach_transfer_controller(live_sessions, &writer, session_ids).await;
        let participant = Participant::local(&writer);
        writer.queue().set_capability(Cap::WorkspaceMove, true);
        writer.queue().set_capability(Cap::TabTransfer, true);
        (writer, client_read, participant)
    }

    async fn move_fixture(source_count: usize, envelope_ids: [Option<&str>; 4]) -> MoveFixture {
        assert!((1..4).contains(&source_count));
        let source_window = WindowId::new();
        let target_window = WindowId::new();
        let workspaces = std::array::from_fn(|_| WorkspaceId::new());
        let sessions = std::array::from_fn(|_| SessionId::new());
        let handoff_rows: Vec<_> = (0..4)
            .map(|index| {
                (
                    if index < source_count { source_window } else { target_window },
                    sessions[index],
                    workspaces[index],
                    envelope_ids[index],
                )
            })
            .collect();
        let handoff = transfer_handoff(&handoff_rows);
        let workspace_manager = Arc::new(RwLock::new(move_fixture_manager(
            source_count,
            source_window,
            target_window,
            &workspaces,
            &sessions,
        )));
        let session_manager =
            SessionManager::restore_from_handoff(&handoff.state, handoff.masters, 100);
        let live_sessions = new_live_session_registry();
        let shares = new_window_shares();
        activate_pending_sessions(
            &session_manager,
            &workspace_manager,
            &live_sessions,
            &shares,
            &Arc::new(GitRefWatcherControl::new(false)),
        )
        .await;
        wait_for_live_sessions(&live_sessions, 4).await;

        let (source_writer, source_read, source_participant) =
            move_fixture_connection(&live_sessions, &sessions[..source_count]).await;
        let (target_writer, target_read, target_participant) =
            move_fixture_connection(&live_sessions, &sessions[source_count..]).await;

        {
            let mut shares = shares.write().await;
            shares.insert(source_window, WindowShare::new_single_controller(source_participant));
            shares.insert(target_window, WindowShare::new_single_controller(target_participant));
        }
        MoveFixture {
            server: transfer_server_state(workspace_manager, live_sessions, shares),
            source_writer,
            target_writer,
            source_read,
            target_read,
            source_window,
            target_window,
            workspaces,
            sessions,
            _slaves: handoff.slaves,
        }
    }

    impl MoveFixture {
        async fn run(
            &mut self,
            move_id: u64,
            target_workspace_index: usize,
            operation: WorkspaceMoveOperation,
        ) -> RecordedWorkspaceMove {
            let mut context = ClientDispatchContext {
                server: &self.server,
                writer: &self.source_writer,
                window_id: self.source_window,
                is_remote: false,
            };
            run_workspace_move(
                WorkspaceMoveCommand {
                    move_id,
                    workspace_id: self.workspaces[0],
                    target_window_id: self.target_window,
                    target_workspace_id: self.workspaces[target_workspace_index],
                    operation,
                },
                &mut context,
            )
            .await
        }

        async fn run_tab_subtree(
            &mut self,
            move_id: u64,
            source_workspace_index: usize,
            target_workspace_index: usize,
            operation: WorkspaceMoveOperation,
        ) -> RecordedWorkspaceMove {
            let mut context = ClientDispatchContext {
                server: &self.server,
                writer: &self.source_writer,
                window_id: self.source_window,
                is_remote: false,
            };
            run_workspace_move(
                WorkspaceMoveCommand {
                    move_id,
                    workspace_id: self.workspaces[source_workspace_index],
                    target_window_id: self.source_window,
                    target_workspace_id: self.workspaces[target_workspace_index],
                    operation,
                },
                &mut context,
            )
            .await
        }

        fn ledger_request(
            &self,
            target_workspace_index: usize,
            operation: WorkspaceMoveOperation,
        ) -> crate::workspace_transfer::WorkspaceMoveRequest {
            WorkspaceMoveCommand {
                move_id: 0,
                workspace_id: self.workspaces[0],
                target_window_id: self.target_window,
                target_workspace_id: self.workspaces[target_workspace_index],
                operation,
            }
            .ledger_request(self.source_window)
        }

        async fn state_snapshot(&self) -> (Vec<u8>, Vec<(SessionId, WindowId)>, Vec<WindowId>) {
            let manager = self.server.workspace_manager.read().await;
            let (mut workspaces, tree, mut windows) = manager.serialize_for_handoff();
            workspaces.sort_by_key(|workspace| workspace.id.to_full_string());
            windows.sort_by_key(|window| window.window_id.to_full_string());
            let encoded = rmp_serde::to_vec_named(&(workspaces, tree, windows))
                .expect("serialize move state");
            drop(manager);
            let sessions = self.server.live_sessions.read().await;
            let mut env: Vec<_> = sessions
                .iter()
                .map(|(&session_id, live)| (session_id, live.env_window_id))
                .collect();
            env.sort_by_key(|(session_id, _)| session_id.to_full_string());
            let mut share_windows: Vec<_> =
                self.server.window_shares.read().await.keys().copied().collect();
            share_windows.sort_by_key(|window| window.to_full_string());
            (encoded, env, share_windows)
        }
    }

    struct TransferViewerFixture {
        client_read: tokio::io::ReadHalf<tokio::net::UnixStream>,
        writer: SharedWriter,
    }

    async fn add_transfer_viewer(fixture: &TransferFixture) -> TransferViewerFixture {
        let (viewer_server, viewer_client) = unix_stream_pair();
        let (_viewer_read, viewer_write) = tokio::io::split(viewer_server);
        let (client_read, _viewer_client_write) = tokio::io::split(viewer_client);
        let writer = test_shared_writer(viewer_write);
        let viewer = Participant::new(
            &writer,
            ControllerIdentity::Remote { device_name: String::from("viewer") },
            ParticipantTransport::Remote,
        );
        let mut shares = fixture.server.window_shares.write().await;
        if let Some(share) = shares.get_mut(&fixture.source_window) {
            share.mode = scribe_config::SharingMode::FreeForAll;
            share.control = ControlState::FreeForAll;
            share.add_participant(viewer);
        }
        drop(shares);
        let queue = writer.queue();
        let live = fixture.server.live_sessions.read().await;
        for session_id in [fixture.left_session, fixture.right_session] {
            let mut sinks = lock_sinks(&live[&session_id].handles.client_writer);
            sinks.begin_attach(&writer, queue.clone(), true);
            sinks.finish_attach(&writer, 0, session_id);
            sinks.admit(&writer);
        }
        drop(live);
        TransferViewerFixture { client_read, writer }
    }

    async fn read_transfer_refresh(
        reader: &mut tokio::io::ReadHalf<tokio::net::UnixStream>,
        expected_session: SessionId,
        expected_tree: WorkspaceTreeNode,
    ) {
        let refresh: ServerMessage =
            tokio::time::timeout(std::time::Duration::from_secs(3), read_message(reader))
                .await
                .expect("refresh frame arrived")
                .expect("refresh frame decoded");
        assert!(matches!(
            refresh,
            ServerMessage::SessionList { sessions: listed, workspace_tree: Some(tree), .. }
                if listed.iter().map(|info| info.session_id).collect::<Vec<_>>()
                    == vec![expected_session]
                    && tree == expected_tree
        ));
    }

    async fn read_move_close(
        reader: &mut tokio::io::ReadHalf<tokio::net::UnixStream>,
        move_id: u64,
        source_window: WindowId,
    ) {
        let result: ServerMessage = read_message(reader).await.expect("move result");
        let closed: ServerMessage = read_message(reader).await.expect("window close");
        assert!(matches!(
            result,
            ServerMessage::WorkspaceMoveResult {
                move_id: result_id,
                result: WorkspaceMoveResult::Moved
            } if result_id == move_id
        ));
        assert!(matches!(
            closed,
            ServerMessage::WindowClosed { window_id } if window_id == source_window
        ));
    }

    async fn set_fixture_transfer_capability(fixture: &TransferFixture, supported: bool) {
        let shares = fixture.server.window_shares.read().await;
        if let Some(share) = shares.get(&fixture.source_window) {
            for participant in share.participants.values() {
                participant.writer.queue().set_capability(Cap::WorkspaceTransfer, supported);
            }
        }
    }

    // @lat: [[server#Workspace Transfer#In-gate commit]]
    #[tokio::test]
    async fn workspace_transfer_commits_atomically_and_severs_source_attachments() {
        let mut fixture = transfer_fixture([None, None]).await;
        let target = WindowId::new();
        let mut viewer = add_transfer_viewer(&fixture).await;

        let result = fixture.run(7, fixture.left_workspace, target).await;
        assert_eq!(result, WorkspaceTransferResult::Transferred);

        // Ownership and both trees moved in one transaction.
        {
            let wm = fixture.server.workspace_manager.read().await;
            assert_eq!(wm.window_for_session(fixture.left_session), Some(target));
            assert_eq!(wm.window_for_session(fixture.right_session), Some(fixture.source_window));
            assert_eq!(
                wm.window_tree(target),
                Some(&transfer_leaf(fixture.left_workspace, vec![fixture.left_session]))
            );
            assert_eq!(
                wm.window_tree(fixture.source_window),
                Some(&transfer_leaf(fixture.right_workspace, vec![fixture.right_session]))
            );
        }
        // The moved session's stable env owner re-bound; the staying one kept.
        {
            let sessions = fixture.server.live_sessions.read().await;
            assert_eq!(sessions[&fixture.left_session].env_window_id, target);
            assert_eq!(sessions[&fixture.right_session].env_window_id, fixture.source_window);
            // Severance: the moved session lost every source sink; the
            // staying session kept its controller sink.
            assert!(lock_sinks(&sessions[&fixture.left_session].handles.client_writer).is_empty());
            assert!(
                !lock_sinks(&sessions[&fixture.right_session].handles.client_writer).is_empty()
            );
        }
        // Neither source connection is attached to the moved session any
        // more; both are still attached to the one that stayed.
        let live_sessions = &fixture.server.live_sessions;
        let attached = attached_sessions(live_sessions, &fixture.writer).await;
        assert!(!attached.contains(&fixture.left_session));
        assert!(attached.contains(&fixture.right_session));
        let viewer_ids = attached_sessions(live_sessions, &viewer.writer).await;
        assert!(!viewer_ids.contains(&fixture.left_session));
        assert!(viewer_ids.contains(&fixture.right_session));

        // Post-commit viewer refresh: both source connections get a
        // SessionList without the moved session, carrying the collapsed tree.
        let expected_tree = transfer_leaf(fixture.right_workspace, vec![fixture.right_session]);
        read_transfer_refresh(
            &mut fixture.client_read,
            fixture.right_session,
            expected_tree.clone(),
        )
        .await;
        read_transfer_refresh(&mut viewer.client_read, fixture.right_session, expected_tree).await;
    }

    // @lat: [[server#Workspace Transfer#Transfer gate and ledger]]
    #[tokio::test]
    async fn workspace_transfer_retry_replays_the_recorded_result() {
        let mut fixture = transfer_fixture([None, None]).await;
        let target = WindowId::new();

        assert_eq!(
            fixture.run(42, fixture.left_workspace, target).await,
            WorkspaceTransferResult::Transferred
        );
        // Without the ledger this retry would refuse (the workspace moved
        // and the target id now collides); the recorded result replays.
        assert_eq!(
            fixture.run(42, fixture.left_workspace, target).await,
            WorkspaceTransferResult::Transferred
        );
        // A fresh id re-executes and gets the honest refusal.
        assert_eq!(
            fixture.run(43, fixture.left_workspace, target).await,
            WorkspaceTransferResult::Refused {
                reason: WorkspaceTransferRefusal::TargetWindowIdCollision
            }
        );
        // Refusals replay from the ledger too.
        assert_eq!(
            fixture.run(43, fixture.left_workspace, target).await,
            WorkspaceTransferResult::Refused {
                reason: WorkspaceTransferRefusal::TargetWindowIdCollision
            }
        );
    }

    // @lat: [[server#Workspace Transfer#Typed refusals leave state byte-identical]]
    #[tokio::test]
    async fn workspace_transfer_refusals_leave_server_state_byte_identical() {
        let mut fixture = transfer_fixture([None, None]).await;
        let before = fixture.state_snapshot().await;

        // Capability, control, handoff, and validation refusals in turn.
        set_fixture_transfer_capability(&fixture, false).await;
        assert_eq!(
            fixture.run(1, fixture.left_workspace, WindowId::new()).await,
            WorkspaceTransferResult::Refused { reason: WorkspaceTransferRefusal::CapabilityAbsent }
        );
        set_fixture_transfer_capability(&fixture, true).await;

        fixture.server.workspace_transfers.lock().await.begin_handoff();
        assert_eq!(
            fixture.run(2, fixture.left_workspace, WindowId::new()).await,
            WorkspaceTransferResult::Refused {
                reason: WorkspaceTransferRefusal::HandoffInProgress
            }
        );
        fixture.server.workspace_transfers.lock().await.abort_handoff();

        assert_eq!(
            fixture.run(3, WorkspaceId::new(), WindowId::new()).await,
            WorkspaceTransferResult::Refused { reason: WorkspaceTransferRefusal::UnknownWorkspace }
        );
        assert_eq!(
            fixture.run(4, fixture.left_workspace, fixture.source_window).await,
            WorkspaceTransferResult::Refused {
                reason: WorkspaceTransferRefusal::TargetWindowIdCollision
            }
        );

        assert_eq!(fixture.state_snapshot().await, before, "refusals mutate nothing");
    }

    // @lat: [[server#Workspace Transfer#Typed refusals leave state byte-identical]]
    #[tokio::test]
    async fn workspace_transfer_requires_window_control() {
        let fixture = transfer_fixture([None, None]).await;
        let target = WindowId::new();

        // A second capable participant that does NOT hold control.
        let (viewer_stream, _viewer_client) = unix_stream_pair();
        let (_viewer_read, viewer_write) = tokio::io::split(viewer_stream);
        let viewer_writer = test_shared_writer(viewer_write);
        {
            let mut shares = fixture.server.window_shares.write().await;
            let share = shares.get_mut(&fixture.source_window).expect("share");
            viewer_writer.queue().set_capability(Cap::WorkspaceTransfer, true);
            share.add_participant(Participant::local(&viewer_writer));
        }

        let mut context = ClientDispatchContext {
            server: &fixture.server,
            writer: &viewer_writer,
            window_id: fixture.source_window,
            is_remote: false,
        };
        assert_eq!(
            run_workspace_transfer(9, fixture.left_workspace, target, &mut context).await,
            WorkspaceTransferResult::Refused { reason: WorkspaceTransferRefusal::NoWindowControl }
        );
    }

    // @lat: [[server#Workspace Transfer#Staged env re-bind]]
    #[tokio::test]
    async fn workspace_transfer_env_stage_failure_refuses_restore_safe_and_retries() {
        let mut fixture = transfer_fixture([Some("launch-left"), None]).await;
        let before = fixture.state_snapshot().await;
        let target = WindowId::new();

        // Injected failure at the first (only) staging call: the typed
        // refusal lands before the commit point and nothing mutates.
        TRANSFER_ENV_FAIL_AT.with(|fail| fail.set(Some(0)));
        TRANSFER_ENV_STAGE_CALLS.with(|calls| calls.set(0));
        assert_eq!(
            fixture.run(50, fixture.left_workspace, target).await,
            WorkspaceTransferResult::Refused {
                reason: WorkspaceTransferRefusal::EnvironmentRebindFailed
            }
        );
        assert_eq!(fixture.state_snapshot().await, before, "failed staging mutates nothing");

        // With the fault cleared, a fresh transfer id commits: the failure
        // was restore-safe and retryable.
        TRANSFER_ENV_FAIL_AT.with(|fail| fail.set(None));
        assert_eq!(
            fixture.run(51, fixture.left_workspace, target).await,
            WorkspaceTransferResult::Transferred
        );
        let sessions = fixture.server.live_sessions.read().await;
        assert_eq!(sessions[&fixture.left_session].env_window_id, target);
    }

    async fn prepare_tab_subtree_fixture(
        fixture: &MoveFixture,
    ) -> scribe_common::protocol::PaneTreeNode {
        let split = scribe_common::protocol::PaneTreeNode::Split {
            direction: scribe_common::protocol::LayoutDirection::Horizontal,
            ratio: 0.4,
            first: Box::new(scribe_common::protocol::PaneTreeNode::Leaf {
                session_id: fixture.sessions[0],
            }),
            second: Box::new(scribe_common::protocol::PaneTreeNode::Leaf {
                session_id: fixture.sessions[1],
            }),
        };
        let mut manager = fixture.server.workspace_manager.write().await;
        assert!(manager.move_session(fixture.sessions[1], fixture.workspaces[0]).is_some());
        manager.set_window_tree(
            fixture.source_window,
            WorkspaceTreeNode::Split {
                direction: scribe_common::protocol::LayoutDirection::Vertical,
                ratio: 0.5,
                first: Box::new(WorkspaceTreeNode::Leaf {
                    workspace_id: fixture.workspaces[0],
                    session_ids: vec![fixture.sessions[0]],
                    pane_trees: vec![Some(split.clone())],
                    active_tab_index: 0,
                }),
                second: Box::new(transfer_leaf(fixture.workspaces[2], vec![fixture.sessions[2]])),
            },
        );
        drop(manager);
        fixture
            .server
            .live_sessions
            .write()
            .await
            .get_mut(&fixture.sessions[1])
            .expect("pane session is live")
            .workspace_id = fixture.workspaces[0];
        split
    }

    // @lat: [[server#Workspace Move#Atomic tab-subtree transfer]]
    #[tokio::test]
    async fn tab_subtree_move_keeps_pty_routes_and_refreshes_the_window_once() {
        let mut fixture = move_fixture(3, [None; 4]).await;
        let split = prepare_tab_subtree_fixture(&fixture).await;

        assert_eq!(
            fixture
                .run_tab_subtree(
                    116,
                    0,
                    2,
                    WorkspaceMoveOperation::MoveTab {
                        tab_session_id: fixture.sessions[0],
                        target_index: 1,
                    },
                )
                .await,
            RecordedWorkspaceMove { result: WorkspaceMoveResult::Moved, source_closed: false }
        );

        {
            let manager = fixture.server.workspace_manager.read().await;
            assert_eq!(
                manager.window_for_session(fixture.sessions[0]),
                Some(fixture.source_window)
            );
            assert_eq!(
                manager.window_for_session(fixture.sessions[1]),
                Some(fixture.source_window)
            );
            assert_eq!(
                manager.window_tree(fixture.source_window),
                Some(&WorkspaceTreeNode::Leaf {
                    workspace_id: fixture.workspaces[2],
                    session_ids: vec![fixture.sessions[2], fixture.sessions[0]],
                    pane_trees: vec![None, Some(split)],
                    active_tab_index: 1,
                })
            );
        }
        let live = fixture.server.live_sessions.read().await;
        for session in &fixture.sessions[..3] {
            assert_eq!(live[session].env_window_id, fixture.source_window);
            assert!(!lock_sinks(&live[session].handles.client_writer).is_empty());
        }
        assert_eq!(live[&fixture.sessions[0]].workspace_id, fixture.workspaces[2]);
        assert_eq!(live[&fixture.sessions[1]].workspace_id, fixture.workspaces[2]);
        drop(live);
        let attached =
            attached_sessions(&fixture.server.live_sessions, &fixture.source_writer).await;
        assert!(fixture.sessions[..3].iter().all(|session| attached.contains(session)));

        let list = read_move_frame(&mut fixture.source_read).await;
        assert!(matches!(
            list,
            ServerMessage::SessionList { workspace_tree: Some(WorkspaceTreeNode::Leaf {
                workspace_id,
                active_tab_index: 1,
                ..
            }), .. } if workspace_id == fixture.workspaces[2]
        ));
        assert_no_further_frame(&mut fixture.source_read).await;
    }

    // @lat: [[server#Workspace Move#Typed refusals]]
    #[tokio::test]
    async fn tab_subtree_refusal_and_handoff_gate_leave_live_state_unchanged() {
        let mut fixture = move_fixture(2, [None; 4]).await;
        let before = fixture.state_snapshot().await;
        assert_eq!(
            fixture
                .run_tab_subtree(
                    117,
                    0,
                    1,
                    WorkspaceMoveOperation::MoveTab {
                        tab_session_id: SessionId::new(),
                        target_index: 0,
                    },
                )
                .await,
            refused_workspace_move(WorkspaceMoveRefusal::NotWorkspaceOwner)
        );
        fixture.server.workspace_transfers.lock().await.begin_handoff();
        assert_eq!(
            fixture
                .run_tab_subtree(
                    118,
                    0,
                    1,
                    WorkspaceMoveOperation::MoveTab {
                        tab_session_id: fixture.sessions[0],
                        target_index: 0,
                    },
                )
                .await,
            refused_workspace_move(WorkspaceMoveRefusal::HandoffInProgress)
        );
        fixture.server.workspace_transfers.lock().await.abort_handoff();
        assert_eq!(fixture.state_snapshot().await, before);
    }

    // @lat: [[server#Workspace Move#Atomic tab-subtree transfer]]
    #[tokio::test]
    async fn cross_window_tab_move_without_tab_transfer_capability_refuses() {
        let mut fixture = move_fixture(2, [None; 4]).await;
        fixture.source_writer.queue().set_capability(Cap::TabTransfer, false);
        let before = fixture.state_snapshot().await;
        assert_eq!(
            fixture
                .run(
                    210,
                    2,
                    WorkspaceMoveOperation::MoveTab {
                        tab_session_id: fixture.sessions[0],
                        target_index: 0,
                    },
                )
                .await,
            refused_workspace_move(WorkspaceMoveRefusal::CapabilityAbsent)
        );
        assert_eq!(
            fixture.state_snapshot().await,
            before,
            "a refused cross-window tab move mutates nothing"
        );
    }

    // @lat: [[server#Workspace Move#Atomic tab-subtree transfer]]
    #[tokio::test]
    async fn cross_window_tab_move_refreshes_both_windows() {
        let mut fixture = move_fixture(2, [None; 4]).await;
        assert_eq!(
            fixture
                .run(
                    211,
                    2,
                    WorkspaceMoveOperation::MoveTab {
                        tab_session_id: fixture.sessions[0],
                        target_index: 0,
                    },
                )
                .await,
            RecordedWorkspaceMove { result: WorkspaceMoveResult::Moved, source_closed: false }
        );
        {
            let wm = fixture.server.workspace_manager.read().await;
            assert_eq!(wm.window_for_session(fixture.sessions[0]), Some(fixture.target_window));
        }
        {
            let live = fixture.server.live_sessions.read().await;
            assert_eq!(live[&fixture.sessions[0]].env_window_id, fixture.target_window);
            assert_eq!(live[&fixture.sessions[0]].workspace_id, fixture.workspaces[2]);
            assert!(lock_sinks(&live[&fixture.sessions[0]].handles.client_writer).is_empty());
        }
        // Each SingleController window gets exactly one full SessionList (no
        // roster frame in that mode).
        let source_list = read_move_frame(&mut fixture.source_read).await;
        assert!(matches!(source_list, ServerMessage::SessionList { workspace_tree: Some(_), .. }));
        assert_no_further_frame(&mut fixture.source_read).await;
        let target_list = read_move_frame(&mut fixture.target_read).await;
        assert!(matches!(target_list, ServerMessage::SessionList { workspace_tree: Some(_), .. }));
        assert_no_further_frame(&mut fixture.target_read).await;
    }

    // @lat: [[server#Workspace Move#Sole-source reattachment]]
    #[tokio::test]
    async fn cross_window_tab_move_closes_the_emptied_source_window() {
        let mut fixture = move_fixture(1, [None; 4]).await;
        let mut context = ClientDispatchContext {
            server: &fixture.server,
            writer: &fixture.source_writer,
            window_id: fixture.source_window,
            is_remote: false,
        };
        let command = WorkspaceMoveCommand {
            move_id: 212,
            workspace_id: fixture.workspaces[0],
            target_window_id: fixture.target_window,
            target_workspace_id: fixture.workspaces[1],
            operation: WorkspaceMoveOperation::MoveTab {
                tab_session_id: fixture.sessions[0],
                target_index: 1,
            },
        };
        handle_workspace_move(command, &mut context).await;

        // The requester (source connection) hears the move, then the close.
        read_move_close(&mut fixture.source_read, 212, fixture.source_window).await;
        // The destination window is refreshed with one full SessionList.
        let target_list = read_move_frame(&mut fixture.target_read).await;
        assert!(matches!(target_list, ServerMessage::SessionList { workspace_tree: Some(_), .. }));
        assert_no_further_frame(&mut fixture.target_read).await;

        assert!(!fixture.server.window_shares.read().await.contains_key(&fixture.source_window));
        let wm = fixture.server.workspace_manager.read().await;
        assert!(wm.window_tree(fixture.source_window).is_none());
        assert_eq!(wm.window_for_session(fixture.sessions[0]), Some(fixture.target_window));
    }

    // @lat: [[server#Workspace Transfer#Transfer gate and ledger]]
    #[tokio::test]
    async fn tab_transfer_retry_replays_the_recorded_result() {
        let mut fixture = transfer_fixture([None, None]).await;
        let target = WindowId::new();
        assert_eq!(
            fixture.run_tab(60, fixture.left_workspace, fixture.left_session, target).await,
            WorkspaceTransferResult::Transferred
        );
        // The ledger replays the recorded success even though the workspace
        // has moved and the target id now collides.
        assert_eq!(
            fixture.run_tab(60, fixture.left_workspace, fixture.left_session, target).await,
            WorkspaceTransferResult::Transferred
        );
        // A fresh id re-executes and gets the honest refusal.
        assert_eq!(
            fixture.run_tab(61, fixture.left_workspace, fixture.left_session, target).await,
            WorkspaceTransferResult::Refused {
                reason: WorkspaceTransferRefusal::TargetWindowIdCollision
            }
        );
    }

    /// Leave on `session` what a re-home must clear: a held mobile lease, an
    /// armed trailing resize, and a sink no window participant owns — so the
    /// pending size cannot be dropped merely because the last sink left. The
    /// returned socket ends keep that sink's connection open.
    async fn arm_rehome_leftovers(
        live_sessions: &LiveSessionRegistry,
        session: SessionId,
    ) -> (SharedWriter, tokio::net::UnixStream) {
        let (stream, peer) = unix_stream_pair();
        let (_read, write) = tokio::io::split(stream);
        let outsider = test_shared_writer(write);
        let live = live_sessions.read().await;
        let now = std::time::Instant::now();
        live[&session]
            .handles
            .input_authority
            .lock()
            .unwrap()
            .claim(crate::session_control::ConnectionId(1), "phone".into(), now)
            .unwrap();
        {
            let mut sinks = lock_sinks(&live[&session].handles.client_writer);
            sinks.begin_attach(&outsider, outsider.queue(), true);
            sinks.finish_attach(&outsider, 0, session);
        }
        let mut pacer = lock_resize_pacer(&live[&session].resize_pacer);
        pacer.admit(viewport(80, 24), now);
        pacer.admit(viewport(100, 30), now);
        assert!(pacer.pending.is_some(), "the fixture armed a trailing resize");
        drop(pacer);
        drop(live);
        (outsider, peer)
    }

    async fn assert_rehome_cleared(live_sessions: &LiveSessionRegistry, session: SessionId) {
        let live = live_sessions.read().await;
        let authority = &live[&session].handles.input_authority;
        assert!(
            authority.lock().unwrap().holder(std::time::Instant::now()).is_none(),
            "a re-homed session kept its mobile input lease"
        );
        assert!(
            crate::session_control::permits_legacy(authority),
            "desktop typing is still locked out of a re-homed session"
        );
        assert!(
            !lock_sinks(&live[&session].handles.client_writer).is_empty(),
            "the fixture's outside sink should outlive the severance"
        );
        assert!(
            lock_resize_pacer(&live[&session].resize_pacer).pending.is_none(),
            "a re-homed session kept the old window's pending resize"
        );
    }

    // @lat: [[server#Workspace Transfer#Viewer severance and authoritative ownership]]
    #[tokio::test]
    async fn workspace_transfer_revokes_the_lease_and_drops_the_pending_resize() {
        let mut fixture = transfer_fixture([None, None]).await;
        let _outsider =
            arm_rehome_leftovers(&fixture.server.live_sessions, fixture.left_session).await;
        assert_eq!(
            fixture.run(80, fixture.left_workspace, WindowId::new()).await,
            WorkspaceTransferResult::Transferred
        );
        assert_rehome_cleared(&fixture.server.live_sessions, fixture.left_session).await;
    }

    // @lat: [[server#Workspace Move#Tab tear-out into a new window]]
    #[tokio::test]
    async fn tab_transfer_revokes_the_lease_and_drops_the_pending_resize() {
        let mut fixture = transfer_fixture([None, None]).await;
        let _outsider =
            arm_rehome_leftovers(&fixture.server.live_sessions, fixture.left_session).await;
        assert_eq!(
            fixture
                .run_tab(81, fixture.left_workspace, fixture.left_session, WindowId::new())
                .await,
            WorkspaceTransferResult::Transferred
        );
        assert_rehome_cleared(&fixture.server.live_sessions, fixture.left_session).await;
    }

    // @lat: [[server#Workspace Move#Share route migration]]
    #[tokio::test]
    async fn cross_window_move_revokes_the_lease_and_drops_the_pending_resize() {
        let mut fixture = move_fixture(2, [None; 4]).await;
        let _outsider =
            arm_rehome_leftovers(&fixture.server.live_sessions, fixture.sessions[0]).await;
        let operation = WorkspaceMoveOperation::MoveTab {
            tab_session_id: fixture.sessions[0],
            target_index: 0,
        };
        assert_eq!(fixture.run(82, 2, operation).await.result, WorkspaceMoveResult::Moved);
        assert_rehome_cleared(&fixture.server.live_sessions, fixture.sessions[0]).await;
    }

    // @lat: [[server#Workspace Transfer#Typed refusals leave state byte-identical]]
    #[tokio::test]
    async fn transfer_without_window_control_is_refused_before_a_target_collision() {
        let fixture = transfer_fixture([None, None]).await;

        // A capable participant that does NOT hold control, asking for a
        // target id that is already a window.
        let (viewer_stream, _viewer_client) = unix_stream_pair();
        let (_viewer_read, viewer_write) = tokio::io::split(viewer_stream);
        let viewer_writer = test_shared_writer(viewer_write);
        viewer_writer.queue().set_capability(Cap::WorkspaceTransfer, true);
        viewer_writer.queue().set_capability(Cap::TabTransfer, true);
        {
            let mut shares = fixture.server.window_shares.write().await;
            let share = shares.get_mut(&fixture.source_window).expect("share");
            share.add_participant(Participant::local(&viewer_writer));
        }
        let mut context = ClientDispatchContext {
            server: &fixture.server,
            writer: &viewer_writer,
            window_id: fixture.source_window,
            is_remote: false,
        };
        let colliding = fixture.source_window;
        let no_control =
            WorkspaceTransferResult::Refused { reason: WorkspaceTransferRefusal::NoWindowControl };
        assert_eq!(
            run_workspace_transfer(90, fixture.left_workspace, colliding, &mut context).await,
            no_control
        );
        let (workspace, tab) = (fixture.left_workspace, fixture.left_session);
        assert_eq!(run_tab_transfer(91, workspace, tab, colliding, &mut context).await, no_control);
    }

    // @lat: [[server#Workspace Transfer]]
    #[tokio::test]
    async fn transfer_tab_claim_window_lists_the_minted_workspace() {
        let (server_stream, client_stream) = unix_stream_pair();
        let (_server_read, server_write) = tokio::io::split(server_stream);
        let (_client_read, _client_write) = tokio::io::split(client_stream);
        let writer = test_shared_writer(server_write);
        let source_window = WindowId::new();
        let workspace = WorkspaceId::new();
        let tabs = [SessionId::new(), SessionId::new()];
        let handoff = transfer_handoff(&[
            (source_window, tabs[0], workspace, None),
            (source_window, tabs[1], workspace, None),
        ]);
        let mut wm = WorkspaceManager::new(vec![]);
        for &session in &tabs {
            wm.add_session(workspace, session, None);
            wm.assign_session_to_window(source_window, session);
        }
        wm.set_window_tree(source_window, transfer_leaf(workspace, tabs.to_vec()));
        let workspace_manager = Arc::new(RwLock::new(wm));
        let manager = SessionManager::restore_from_handoff(&handoff.state, handoff.masters, 100);
        let live_sessions = new_live_session_registry();
        let shares = new_window_shares();
        activate_pending_sessions(
            &manager,
            &workspace_manager,
            &live_sessions,
            &shares,
            &Arc::new(GitRefWatcherControl::new(false)),
        )
        .await;
        wait_for_live_sessions(&live_sessions, 2).await;
        attach_transfer_controller(&live_sessions, &writer, &tabs).await;
        let participant = Participant::local(&writer);
        writer.queue().set_capability(Cap::TabTransfer, true);
        shares.write().await.insert(source_window, WindowShare::new_single_controller(participant));
        let server = transfer_server_state(workspace_manager, live_sessions, shares);
        let _slaves = handoff.slaves;

        let target = WindowId::new();
        let mut context = ClientDispatchContext {
            server: &server,
            writer: &writer,
            window_id: source_window,
            is_remote: false,
        };
        assert_eq!(
            run_tab_transfer(70, workspace, tabs[0], target, &mut context).await,
            WorkspaceTransferResult::Transferred
        );

        // The claim of the new window must list the minted workspace.
        let (claim_server, claim_client) = unix_stream_pair();
        let (_claim_server_read, claim_server_write) = tokio::io::split(claim_server);
        let (mut claim_read, _claim_client_write) = tokio::io::split(claim_client);
        let claim_writer = test_shared_writer(claim_server_write);
        handle_list_sessions(
            &server.live_sessions,
            &server.workspace_manager,
            &claim_writer,
            target,
            false,
        )
        .await;
        let list = read_move_frame(&mut claim_read).await;
        let ServerMessage::SessionList { sessions, workspaces, workspace_tree, .. } = list else {
            panic!("expected a SessionList for the claimed window");
        };
        assert_eq!(
            sessions.iter().map(|info| info.session_id).collect::<Vec<_>>(),
            vec![tabs[0]],
            "the new window lists only the moved tab"
        );
        assert_eq!(workspaces.len(), 1, "the new window lists exactly its minted workspace");
        assert_ne!(workspaces[0].workspace_id, workspace, "a fresh workspace was minted");
        assert_eq!(sessions[0].workspace_id, workspaces[0].workspace_id);
        assert!(matches!(
            workspace_tree,
            Some(WorkspaceTreeNode::Leaf { workspace_id, .. })
                if workspace_id == workspaces[0].workspace_id
        ));
    }

    // @lat: [[server#Workspace Move#Edge insertion]]
    #[tokio::test]
    async fn workspace_move_edge_preserves_live_sessions_and_refreshes_both_windows() {
        let mut fixture = move_fixture(2, [None; 4]).await;
        let outcome = fixture
            .run(
                100,
                2,
                WorkspaceMoveOperation::InsertAtEdge {
                    edge: scribe_common::protocol::WorkspaceTreeEdge::Left,
                },
            )
            .await;
        assert_eq!(
            outcome,
            RecordedWorkspaceMove { result: WorkspaceMoveResult::Moved, source_closed: false }
        );

        let manager = fixture.server.workspace_manager.read().await;
        assert_eq!(manager.sessions_for_window(fixture.source_window), vec![fixture.sessions[1]]);
        assert_eq!(
            manager.sessions_for_window(fixture.target_window),
            vec![fixture.sessions[0], fixture.sessions[2], fixture.sessions[3]]
        );
        assert_eq!(manager.window_for_session(fixture.sessions[0]), Some(fixture.target_window));
        drop(manager);
        let sessions = fixture.server.live_sessions.read().await;
        assert_eq!(sessions.len(), 4, "the move creates no replacement session");
        assert_eq!(sessions[&fixture.sessions[0]].workspace_id, fixture.workspaces[0]);
        assert_eq!(sessions[&fixture.sessions[0]].env_window_id, fixture.target_window);
        assert!(lock_sinks(&sessions[&fixture.sessions[0]].handles.client_writer).is_empty());
        assert!(!lock_sinks(&sessions[&fixture.sessions[1]].handles.client_writer).is_empty());
        drop(sessions);
        let live_sessions = &fixture.server.live_sessions;
        let source_attached = attached_sessions(live_sessions, &fixture.source_writer).await;
        let target_attached = attached_sessions(live_sessions, &fixture.target_writer).await;
        assert!(!source_attached.contains(&fixture.sessions[0]));
        assert!(source_attached.contains(&fixture.sessions[1]));
        assert!(target_attached.contains(&fixture.sessions[2]));
        assert!(!target_attached.contains(&fixture.sessions[0]));

        for reader in [&mut fixture.source_read, &mut fixture.target_read] {
            let refresh: ServerMessage =
                tokio::time::timeout(std::time::Duration::from_secs(3), read_message(reader))
                    .await
                    .expect("move refresh arrived")
                    .expect("move refresh decoded");
            assert!(matches!(refresh, ServerMessage::SessionList { .. }));
        }
    }

    // @lat: [[server#Workspace Move#Bidirectional swap]]
    #[tokio::test]
    async fn workspace_move_swap_flips_both_live_owners_in_one_transaction() {
        let mut fixture = move_fixture(2, [None; 4]).await;
        let outcome = fixture.run(101, 2, WorkspaceMoveOperation::Swap).await;
        assert_eq!(
            outcome,
            RecordedWorkspaceMove { result: WorkspaceMoveResult::Moved, source_closed: false }
        );

        let manager = fixture.server.workspace_manager.read().await;
        assert_eq!(manager.sessions_for_window(fixture.source_window).len(), 2);
        assert_eq!(manager.sessions_for_window(fixture.target_window).len(), 2);
        assert_eq!(manager.window_for_session(fixture.sessions[0]), Some(fixture.target_window));
        assert_eq!(manager.window_for_session(fixture.sessions[2]), Some(fixture.source_window));
        drop(manager);
        let sessions = fixture.server.live_sessions.read().await;
        assert_eq!(sessions.len(), 4);
        assert_eq!(sessions[&fixture.sessions[0]].workspace_id, fixture.workspaces[0]);
        assert_eq!(sessions[&fixture.sessions[2]].workspace_id, fixture.workspaces[2]);
        assert_eq!(sessions[&fixture.sessions[0]].env_window_id, fixture.target_window);
        assert_eq!(sessions[&fixture.sessions[2]].env_window_id, fixture.source_window);
        assert!(lock_sinks(&sessions[&fixture.sessions[0]].handles.client_writer).is_empty());
        assert!(lock_sinks(&sessions[&fixture.sessions[2]].handles.client_writer).is_empty());
        drop(sessions);
        assert!(fixture.server.window_shares.read().await.contains_key(&fixture.source_window));
        assert!(fixture.server.window_shares.read().await.contains_key(&fixture.target_window));
    }

    // @lat: [[server#Workspace Move#Sole-source reattachment]]
    #[tokio::test]
    async fn sole_source_edge_replays_move_and_close_before_and_after_handoff() {
        let mut fixture = move_fixture(1, [None; 4]).await;
        let mut context = ClientDispatchContext {
            server: &fixture.server,
            writer: &fixture.source_writer,
            window_id: fixture.source_window,
            is_remote: false,
        };
        let command = WorkspaceMoveCommand {
            move_id: 102,
            workspace_id: fixture.workspaces[0],
            target_window_id: fixture.target_window,
            target_workspace_id: fixture.workspaces[1],
            operation: WorkspaceMoveOperation::InsertAtEdge {
                edge: scribe_common::protocol::WorkspaceTreeEdge::Right,
            },
        };
        handle_workspace_move(command, &mut context).await;
        read_move_close(&mut fixture.source_read, 102, fixture.source_window).await;
        handle_workspace_move(command, &mut context).await;
        read_move_close(&mut fixture.source_read, 102, fixture.source_window).await;
        assert!(!fixture.server.window_shares.read().await.contains_key(&fixture.source_window));
        assert!(
            fixture
                .server
                .workspace_manager
                .read()
                .await
                .sessions_for_window(fixture.source_window)
                .is_empty()
        );

        let (state, _fds) = crate::handoff::serialize_state(
            &fixture.server.live_sessions,
            &fixture.server.workspace_manager,
            &fixture.server.github_ci_tracker,
            &fixture.server.workspace_transfers,
        )
        .await;
        let bytes = rmp_serde::to_vec_named(&state).expect("serialize handoff");
        let decoded: crate::handoff::HandoffState =
            rmp_serde::from_slice(&bytes).expect("decode handoff");
        let restored = crate::workspace_transfer::restored_transfer_gate(decoded.transfer_ledger);
        assert_eq!(
            restored.lock().await.recorded_move(102, command.ledger_request(fixture.source_window)),
            Some(RecordedWorkspaceMove { result: WorkspaceMoveResult::Moved, source_closed: true })
        );
    }

    // @lat: [[server#Workspace Move#Typed refusals]]
    #[tokio::test]
    async fn sole_source_swap_refusal_is_recorded_without_mutation() {
        let mut fixture = move_fixture(1, [None; 4]).await;
        let snapshot = fixture.state_snapshot().await;
        assert_eq!(
            fixture.run(103, 1, WorkspaceMoveOperation::Swap).await,
            refused_workspace_move(WorkspaceMoveRefusal::SoleWorkspace)
        );
        assert_eq!(fixture.state_snapshot().await, snapshot);
        assert_eq!(
            fixture
                .server
                .workspace_transfers
                .lock()
                .await
                .recorded_move(103, fixture.ledger_request(1, WorkspaceMoveOperation::Swap)),
            Some(refused_workspace_move(WorkspaceMoveRefusal::SoleWorkspace))
        );
    }

    // @lat: [[server#Workspace Transfer#Transfer gate and ledger]]
    #[tokio::test]
    async fn a_reused_move_id_with_a_different_request_runs_instead_of_replaying() {
        let mut fixture = move_fixture(1, [None; 4]).await;
        assert_eq!(
            fixture.run(104, 1, WorkspaceMoveOperation::Swap).await,
            refused_workspace_move(WorkspaceMoveRefusal::SoleWorkspace)
        );
        // The same id from a client that restarted its numbering, for a move
        // that can commit: it must run, not replay the earlier refusal.
        let edge = WorkspaceMoveOperation::InsertAtEdge {
            edge: scribe_common::protocol::WorkspaceTreeEdge::Right,
        };
        let moved = fixture.run(104, 1, edge).await;
        assert_eq!(moved.result, WorkspaceMoveResult::Moved);
        assert!(
            fixture
                .server
                .workspace_manager
                .read()
                .await
                .sessions_for_window(fixture.source_window)
                .is_empty(),
            "the second request really moved the workspace"
        );
    }

    // @lat: [[server#Workspace Move#Typed refusals]]
    #[tokio::test]
    async fn workspace_move_rechecks_capability_control_and_handoff_without_mutation() {
        let mut fixture = move_fixture(2, [None; 4]).await;
        fixture.source_writer.queue().set_capability(Cap::WorkspaceMove, false);
        let capability_snapshot = fixture.state_snapshot().await;
        assert_eq!(
            fixture.run(104, 2, WorkspaceMoveOperation::Swap).await,
            refused_workspace_move(WorkspaceMoveRefusal::CapabilityAbsent)
        );
        assert_eq!(fixture.state_snapshot().await, capability_snapshot);

        {
            fixture.source_writer.queue().set_capability(Cap::WorkspaceMove, true);
            let mut shares = fixture.server.window_shares.write().await;
            shares
                .get_mut(&fixture.target_window)
                .and_then(|share| share.participant_for_writer_mut(&fixture.target_writer))
                .expect("target participant")
                .identity = ControllerIdentity::Remote { device_name: String::from("remote") };
        }
        let control_snapshot = fixture.state_snapshot().await;
        assert_eq!(
            fixture.run(105, 2, WorkspaceMoveOperation::Swap).await,
            refused_workspace_move(WorkspaceMoveRefusal::NoTargetWindowControl)
        );
        assert_eq!(fixture.state_snapshot().await, control_snapshot);

        fixture.server.workspace_transfers.lock().await.begin_handoff();
        let handoff_snapshot = fixture.state_snapshot().await;
        assert_eq!(
            fixture.run(106, 2, WorkspaceMoveOperation::Swap).await,
            refused_workspace_move(WorkspaceMoveRefusal::HandoffInProgress)
        );
        assert_eq!(fixture.state_snapshot().await, handoff_snapshot);
        fixture.server.workspace_transfers.lock().await.abort_handoff();
    }

    // @lat: [[server#Workspace Move#Typed refusals]]
    #[tokio::test]
    async fn workspace_move_env_failure_discards_staging_without_mutation() {
        let mut fixture = move_fixture(2, [Some("move-env"), None, None, None]).await;
        TRANSFER_ENV_FAIL_AT.with(|fail| fail.set(Some(0)));
        TRANSFER_ENV_STAGE_CALLS.with(|calls| calls.set(0));
        let snapshot = fixture.state_snapshot().await;
        assert_eq!(
            fixture
                .run(
                    107,
                    2,
                    WorkspaceMoveOperation::InsertAtEdge {
                        edge: scribe_common::protocol::WorkspaceTreeEdge::Bottom,
                    },
                )
                .await,
            refused_workspace_move(WorkspaceMoveRefusal::EnvironmentRebindFailed)
        );
        assert_eq!(fixture.state_snapshot().await, snapshot);
        TRANSFER_ENV_FAIL_AT.with(|fail| fail.set(None));
    }

    struct MoveViewer {
        client_read: tokio::io::ReadHalf<tokio::net::UnixStream>,
        writer: SharedWriter,
    }

    /// Flip one fixture window into a shared one: its local owner and a
    /// remote participant both attached to the window's sessions.
    async fn share_window_with_viewer(
        fixture: &MoveFixture,
        window_id: WindowId,
        session_ids: &[SessionId],
    ) -> MoveViewer {
        let (viewer_server, viewer_client) = unix_stream_pair();
        let (_viewer_read, viewer_write) = tokio::io::split(viewer_server);
        let (client_read, _viewer_client_write) = tokio::io::split(viewer_client);
        let writer = test_shared_writer(viewer_write);
        let viewer = Participant::new(
            &writer,
            ControllerIdentity::Remote { device_name: String::from("viewer") },
            ParticipantTransport::Remote,
        );
        {
            let mut shares = fixture.server.window_shares.write().await;
            let share = shares.get_mut(&window_id).expect("fixture window share");
            share.add_participant(viewer);
            share.mode = scribe_config::SharingMode::FreeForAll;
            share.control = ControlState::FreeForAll;
        }
        let queue = writer.queue();
        let live = fixture.server.live_sessions.read().await;
        for &session_id in session_ids {
            let mut sinks = lock_sinks(&live[&session_id].handles.client_writer);
            sinks.begin_attach(&writer, queue.clone(), true);
            sinks.finish_attach(&writer, 0, session_id);
            sinks.admit(&writer);
        }
        drop(live);
        MoveViewer { client_read, writer }
    }

    async fn read_move_frame(
        reader: &mut tokio::io::ReadHalf<tokio::net::UnixStream>,
    ) -> ServerMessage {
        tokio::time::timeout(std::time::Duration::from_secs(3), read_message(reader))
            .await
            .expect("post-move frame arrived")
            .expect("post-move frame decoded")
    }

    async fn assert_no_further_frame(reader: &mut tokio::io::ReadHalf<tokio::net::UnixStream>) {
        let extra = tokio::time::timeout(std::time::Duration::from_millis(250), async {
            let frame: ServerMessage = read_message(reader).await.expect("frame decoded");
            frame
        })
        .await;
        assert!(extra.is_err(), "a second post-move refresh followed: {:?}", extra.ok());
    }

    /// Assert one connection's whole post-move refresh: exactly one full
    /// `SessionList` and one full `ShareRoster`, and nothing behind them.
    async fn assert_post_move_refresh(
        reader: &mut tokio::io::ReadHalf<tokio::net::UnixStream>,
        window_id: WindowId,
    ) {
        let list = read_move_frame(reader).await;
        assert!(
            matches!(list, ServerMessage::SessionList { workspace_tree: Some(_), .. }),
            "expected one full session list, got {list:?}"
        );
        let roster = read_move_frame(reader).await;
        assert!(
            matches!(roster, ServerMessage::ShareRoster { window_id: roster_window, .. }
                if roster_window == window_id),
            "expected one full share roster, got {roster:?}"
        );
        assert_no_further_frame(reader).await;
    }

    // @lat: [[server#Workspace Move#Share route migration]]
    #[tokio::test]
    async fn workspace_move_swap_severs_both_sides_routes_symmetrically() {
        let mut fixture = move_fixture(2, [None; 4]).await;
        let source_viewer =
            share_window_with_viewer(&fixture, fixture.source_window, &fixture.sessions[..2]).await;
        let target_viewer =
            share_window_with_viewer(&fixture, fixture.target_window, &fixture.sessions[2..]).await;
        // A drag's trailing resize is still armed on a session about to leave.
        {
            let live = fixture.server.live_sessions.read().await;
            let mut pacer = lock_resize_pacer(&live[&fixture.sessions[0]].resize_pacer);
            let now = std::time::Instant::now();
            pacer.admit(viewport(80, 24), now);
            pacer.admit(viewport(100, 30), now);
            assert!(pacer.pending.is_some(), "the fixture armed a trailing resize");
        }

        assert_eq!(
            fixture.run(110, 2, WorkspaceMoveOperation::Swap).await,
            RecordedWorkspaceMove { result: WorkspaceMoveResult::Moved, source_closed: false }
        );

        let live = fixture.server.live_sessions.read().await;
        for moved in [fixture.sessions[0], fixture.sessions[2]] {
            assert!(
                lock_sinks(&live[&moved].handles.client_writer).is_empty(),
                "a moved session kept a sink from the window it left"
            );
            assert!(
                lock_resize_pacer(&live[&moved].resize_pacer).pending.is_none(),
                "a moved session kept the old window's pending resize"
            );
        }
        for stayed in [fixture.sessions[1], fixture.sessions[3]] {
            assert!(
                !lock_sinks(&live[&stayed].handles.client_writer).is_empty(),
                "a session that stayed lost its window's sink"
            );
        }
        drop(live);

        for (participant, left, arrived) in [
            (&fixture.source_writer, fixture.sessions[0], fixture.sessions[2]),
            (&source_viewer.writer, fixture.sessions[0], fixture.sessions[2]),
            (&fixture.target_writer, fixture.sessions[2], fixture.sessions[0]),
            (&target_viewer.writer, fixture.sessions[2], fixture.sessions[0]),
        ] {
            let ids = attached_sessions(&fixture.server.live_sessions, participant).await;
            assert!(!ids.contains(&left), "a source participant still addresses a moved session");
            assert!(!ids.contains(&arrived), "a source participant adopted an arriving session");
        }
    }

    // @lat: [[server#Workspace Move#Share route migration]]
    #[tokio::test]
    async fn workspace_move_refreshes_each_window_with_one_list_and_roster() {
        let mut fixture = move_fixture(2, [None; 4]).await;
        let mut source_viewer =
            share_window_with_viewer(&fixture, fixture.source_window, &fixture.sessions[..2]).await;
        let mut target_viewer =
            share_window_with_viewer(&fixture, fixture.target_window, &fixture.sessions[2..]).await;

        assert_eq!(
            fixture.run(111, 2, WorkspaceMoveOperation::Swap).await,
            RecordedWorkspaceMove { result: WorkspaceMoveResult::Moved, source_closed: false }
        );

        let source_window = fixture.source_window;
        let target_window = fixture.target_window;
        for (reader, window_id) in [
            (&mut fixture.source_read, source_window),
            (&mut source_viewer.client_read, source_window),
            (&mut fixture.target_read, target_window),
            (&mut target_viewer.client_read, target_window),
        ] {
            assert_post_move_refresh(reader, window_id).await;
        }
    }

    // @lat: [[server#Workspace Move#Share route migration]]
    #[tokio::test]
    async fn stale_source_frames_for_a_moved_session_are_refused() {
        let mut fixture = move_fixture(2, [None; 4]).await;
        assert_eq!(
            fixture
                .run(
                    112,
                    2,
                    WorkspaceMoveOperation::InsertAtEdge {
                        edge: scribe_common::protocol::WorkspaceTreeEdge::Left,
                    },
                )
                .await,
            RecordedWorkspaceMove { result: WorkspaceMoveResult::Moved, source_closed: false }
        );

        let moved = fixture.sessions[0];
        let mut source_context = ClientDispatchContext {
            server: &fixture.server,
            writer: &fixture.source_writer,
            window_id: fixture.source_window,
            is_remote: false,
        };
        for message in [
            ClientMessage::KeyInput {
                session_id: moved,
                data: vec![b'x'],
                dismisses_attention: false,
                generation: None,
            },
            ClientMessage::Resize { session_id: moved, size: viewport(80, 24) },
            ClientMessage::SearchRequest { session_id: moved, query: String::from("x"), limit: 1 },
            ClientMessage::SearchClosed { session_id: moved },
            ClientMessage::CloseSession { session_id: moved },
        ] {
            assert!(
                !session_message_is_authorized(&message, &source_context).await,
                "the source window still authorizes {message:?} for a moved session"
            );
            dispatch_session_message(message, &mut source_context).await;
        }
        assert!(
            fixture.server.live_sessions.read().await.contains_key(&moved),
            "a stale source close reached a moved session"
        );

        let target_context = ClientDispatchContext {
            server: &fixture.server,
            writer: &fixture.target_writer,
            window_id: fixture.target_window,
            is_remote: false,
        };
        assert!(
            session_message_is_authorized(
                &ClientMessage::CloseSession { session_id: moved },
                &target_context,
            )
            .await,
            "the destination window must own the moved session"
        );
    }

    // @lat: [[server#Workspace Move#Share route migration]]
    #[tokio::test]
    async fn a_stale_source_disconnect_cannot_detach_the_destination() {
        let mut fixture = move_fixture(2, [None; 4]).await;
        assert_eq!(
            fixture.run(115, 2, WorkspaceMoveOperation::Swap).await,
            RecordedWorkspaceMove { result: WorkspaceMoveResult::Moved, source_closed: false }
        );

        // The destination attaches the arrived session, as its client does on
        // the post-move `SessionList`.
        let moved = fixture.sessions[0];
        attach_transfer_controller(&fixture.server.live_sessions, &fixture.target_writer, &[moved])
            .await;

        // The source connection's disconnect cleanup asks every live session
        // for its sink, the moved one included.
        detach_sessions(&fixture.server.live_sessions, &fixture.source_writer).await;

        let live = fixture.server.live_sessions.read().await;
        assert!(
            !lock_sinks(&live[&moved].handles.client_writer).is_empty(),
            "a stale source disconnect detached the destination's sink"
        );
        drop(live);
        assert!(
            session_attached(&fixture.server.live_sessions, moved, &fixture.target_writer).await,
            "a stale source disconnect ended the destination's attachment"
        );
    }

    // @lat: [[server#Workspace Move#Typed refusals]]
    #[tokio::test]
    async fn a_remote_participant_cannot_initiate_a_workspace_move() {
        let fixture = move_fixture(2, [None; 4]).await;
        let (remote_server, _remote_client) = unix_stream_pair();
        let (_remote_read, remote_write) = tokio::io::split(remote_server);
        let remote_writer = test_shared_writer(remote_write);
        {
            let mut shares = fixture.server.window_shares.write().await;
            let share = shares.get_mut(&fixture.source_window).expect("source share");
            let remote = Participant::new(
                &remote_writer,
                ControllerIdentity::Remote { device_name: String::from("peer") },
                ParticipantTransport::Remote,
            );
            remote_writer.queue().set_capability(Cap::WorkspaceMove, true);
            share.add_participant(remote);
            // The remote peer took the source window over and controls it.
            share.mode = scribe_config::SharingMode::SingleController;
            share.control = ControlState::LegacyExclusive { writer: Arc::clone(&remote_writer) };
        }
        let snapshot = fixture.state_snapshot().await;
        let mut context = ClientDispatchContext {
            server: &fixture.server,
            writer: &remote_writer,
            window_id: fixture.source_window,
            is_remote: true,
        };
        let outcome = run_workspace_move(
            WorkspaceMoveCommand {
                move_id: 113,
                workspace_id: fixture.workspaces[0],
                target_window_id: fixture.target_window,
                target_workspace_id: fixture.workspaces[2],
                operation: WorkspaceMoveOperation::Swap,
            },
            &mut context,
        )
        .await;
        assert_eq!(
            outcome,
            refused_workspace_move(WorkspaceMoveRefusal::NoSourceWindowControl),
            "a remote participant with control initiated a move"
        );
        assert_eq!(fixture.state_snapshot().await, snapshot);
    }

    // @lat: [[server#Workspace Move#Share route migration]]
    #[tokio::test]
    async fn session_routes_follow_a_moved_session_to_its_new_window() {
        let mut fixture = move_fixture(2, [None; 4]).await;
        let moved = fixture.sessions[0];
        let started_in = fixture.source_window;
        let manager = &fixture.server.workspace_manager;
        assert_eq!(session_route_window(manager, moved, started_in).await, fixture.source_window);

        assert_eq!(
            fixture.run(114, 2, WorkspaceMoveOperation::Swap).await,
            RecordedWorkspaceMove { result: WorkspaceMoveResult::Moved, source_closed: false }
        );

        let moved_manager = &fixture.server.workspace_manager;
        assert_eq!(
            session_route_window(moved_manager, moved, started_in).await,
            fixture.target_window,
            "the moved session's clipboard route still names the window it left"
        );
        assert_eq!(
            session_route_window(moved_manager, fixture.sessions[2], fixture.target_window).await,
            fixture.source_window
        );
        // A session the manager never mapped keeps its reader's start window.
        assert_eq!(
            session_route_window(moved_manager, SessionId::new(), started_in).await,
            started_in,
            "an unmapped legacy session lost its start-time route"
        );
    }

    // @lat: [[server#Workspace Transfer#Viewer severance and authoritative ownership]]
    #[tokio::test]
    async fn authoritative_session_owner_allows_legacy_unmapped_and_rejects_other_windows() {
        let fixture = transfer_fixture([None, None]).await;
        assert!(
            session_owned_by_window(
                &fixture.server.workspace_manager,
                fixture.left_session,
                fixture.source_window,
            )
            .await
        );
        let other_window = WindowId::new();
        assert!(
            !session_owned_by_window(
                &fixture.server.workspace_manager,
                fixture.left_session,
                other_window,
            )
            .await
        );
        assert!(
            session_owned_by_window(
                &fixture.server.workspace_manager,
                SessionId::new(),
                other_window,
            )
            .await
        );
    }

    // @lat: [[server#Workspace Transfer#Viewer severance and authoritative ownership]]
    #[tokio::test]
    async fn session_mutations_from_a_stale_window_are_dropped() {
        let fixture = transfer_fixture([None, None]).await;
        let stale_window = WindowId::new();
        // Through the dispatcher: a stale window's CloseSession is dropped…
        let mut stale_context = ClientDispatchContext {
            server: &fixture.server,
            writer: &fixture.writer,
            window_id: stale_window,
            is_remote: false,
        };
        dispatch_session_message(
            ClientMessage::CloseSession { session_id: fixture.left_session },
            &mut stale_context,
        )
        .await;
        assert!(
            fixture.server.live_sessions.read().await.contains_key(&fixture.left_session),
            "a stale window must not close a session it no longer owns"
        );
        dispatch_workspace_message(
            ClientMessage::MoveSession {
                session_id: fixture.left_session,
                target_workspace: fixture.right_workspace,
            },
            &mut stale_context,
        )
        .await;
        assert_eq!(
            fixture.server.live_sessions.read().await[&fixture.left_session].workspace_id,
            fixture.left_workspace,
            "a stale window must not re-file a moved session"
        );
        dispatch_workspace_message(
            ClientMessage::ReportWorkspaceTree {
                tree: transfer_leaf(fixture.left_workspace, vec![fixture.left_session]),
            },
            &mut stale_context,
        )
        .await;
        assert!(
            fixture.server.workspace_manager.read().await.window_tree(stale_window).is_none(),
            "a stale tree report must not claim another window's session"
        );

        // …while the owning window's close still lands.
        let mut owner_context = ClientDispatchContext {
            server: &fixture.server,
            writer: &fixture.writer,
            window_id: fixture.source_window,
            is_remote: false,
        };
        dispatch_session_message(
            ClientMessage::CloseSession { session_id: fixture.left_session },
            &mut owner_context,
        )
        .await;
        assert!(
            !fixture.server.live_sessions.read().await.contains_key(&fixture.left_session),
            "the owning window's close lands"
        );
    }

    // @lat: [[server#Workspace Transfer#Viewer severance and authoritative ownership]]
    #[tokio::test]
    async fn workspace_transfer_rebroadcasts_active_leases_to_the_destination() {
        let mut fixture = transfer_fixture([None, None]).await;
        let mut transitions =
            fixture.server.agent_api.take_activity_transitions().expect("transitions");
        let _lease = fixture.server.agent_api.activity().acquire(fixture.left_session, 1);
        assert_eq!(transitions.try_recv().ok(), Some((fixture.left_session, true)));

        let target = WindowId::new();
        assert_eq!(
            fixture.run(60, fixture.left_workspace, target).await,
            WorkspaceTransferResult::Transferred
        );
        // The in-flight lease re-announced; resolving its window now names
        // the destination, which is what routes the frame there.
        assert_eq!(transitions.try_recv().ok(), Some((fixture.left_session, true)));
        assert_eq!(
            fixture.server.workspace_manager.read().await.window_for_session(fixture.left_session),
            Some(target)
        );
    }

    async fn next_frame<R: tokio::io::AsyncRead + Unpin>(
        reader: &mut R,
        what: &str,
    ) -> ServerMessage {
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            read_message::<ServerMessage, _>(reader),
        )
        .await
        .unwrap_or_else(|_| panic!("{what}: no frame arrived"))
        .unwrap_or_else(|error| panic!("{what}: frame did not decode: {error}"))
    }

    // @lat: [[server#Tab Mirror Streams#A stream and its viewer are paired per session]]
    #[tokio::test]
    async fn mirror_stream_relays_frames_to_the_viewing_window_and_reports_its_loss() {
        let mut fixture = transfer_fixture([None, None]).await;
        let session_id = fixture.left_session;
        let size = TerminalSize { cols: 160, rows: 50, ..TerminalSize::default() };
        let server = &fixture.server;
        let client_read = &mut fixture.client_read;
        let context = ClientDispatchContext {
            server,
            writer: &fixture.writer,
            window_id: fixture.source_window,
            is_remote: false,
        };

        // The window asks before any stream exists: no feed yet.
        dispatch_mirror_message(ClientMessage::MirrorViewport { session_id, size }, &context).await;
        assert!(matches!(
            next_frame(client_read, "feed refusal").await,
            ServerMessage::MirrorFeed { session_id: id, available: false } if id == session_id
        ));

        let (helper_side, server_side) = unix_stream_pair();
        let (mut helper_read, mut helper_write) = tokio::io::split(helper_side);
        let (mut stream_read, stream_write) = tokio::io::split(server_side);
        let stream_writer = test_shared_writer(stream_write);
        let serving =
            crate::mirror_stream::serve(&mut stream_read, server, &stream_writer, session_id);
        let exercise = async {
            // The stream attaches: it is handed the waiting viewport and the
            // window hears the feed is live.
            assert!(matches!(
                next_frame(&mut helper_read, "viewport on attach").await,
                ServerMessage::MirrorViewport { session_id: id, size: got }
                    if id == session_id && got == size
            ));
            assert!(matches!(
                next_frame(client_read, "feed available").await,
                ServerMessage::MirrorFeed { session_id: id, available: true } if id == session_id
            ));

            // A frame goes up to the window; a wheel step goes down to the stream.
            let data = b"\x1b[2Jhello".to_vec();
            let frame = ClientMessage::MirrorFrame { session_id, size, data: data.clone() };
            write_message(&mut helper_write, &frame).await.expect("frame written");
            assert!(matches!(
                next_frame(client_read, "relayed frame").await,
                ServerMessage::MirrorOutput { session_id: id, data: got, .. }
                    if id == session_id && got == data
            ));
            dispatch_mirror_message(ClientMessage::MirrorScroll { session_id, delta: 3 }, &context)
                .await;
            assert!(matches!(
                next_frame(&mut helper_read, "scroll").await,
                ServerMessage::MirrorScroll { session_id: id, delta: 3 } if id == session_id
            ));

            // A window that does not own the session is ignored: the stream
            // sees nothing before the viewport the real viewer sends next.
            let stranger = ClientDispatchContext { window_id: WindowId::new(), ..context };
            dispatch_mirror_message(
                ClientMessage::MirrorScroll { session_id, delta: 9 },
                &stranger,
            )
            .await;
            let smaller = TerminalSize { cols: 80, rows: 24, ..TerminalSize::default() };
            let viewport = ClientMessage::MirrorViewport { session_id, size: smaller };
            dispatch_mirror_message(viewport, &context).await;
            assert!(matches!(
                next_frame(&mut helper_read, "resized viewport").await,
                ServerMessage::MirrorViewport { session_id: id, size: got }
                    if id == session_id && got == smaller
            ));
            assert!(matches!(
                next_frame(client_read, "feed still available").await,
                ServerMessage::MirrorFeed { session_id: id, available: true } if id == session_id
            ));

            // The stream closing returns the mirror to its own rendering.
            tokio::io::AsyncWriteExt::shutdown(&mut helper_write).await.expect("helper closed");
            assert!(matches!(
                next_frame(client_read, "feed lost").await,
                ServerMessage::MirrorFeed { session_id: id, available: false } if id == session_id
            ));
        };
        tokio::join!(serving, exercise);
    }

    /// A config reload waits on each session's `Term`, which a replay build
    /// can hold for a long time. It must wait without the registry guard, or
    /// one queued registry writer stalls every keystroke and attach behind it.
    #[tokio::test]
    async fn a_config_reload_waits_for_a_busy_term_without_the_registry_guard() {
        let fixture = transfer_fixture([None, None]).await;
        let live_sessions = &fixture.server.live_sessions;
        let handles = |sessions: &HashMap<SessionId, LiveSession>, id: SessionId| {
            let session = &sessions[&id];
            (
                Arc::clone(&session.handles.scrollback_lines),
                Arc::clone(&session.handles.preserve_ai_scrollback),
            )
        };
        let (busy_term, left, right) = {
            let sessions = live_sessions.read().await;
            (
                Arc::clone(&sessions[&fixture.left_session].handles.term),
                handles(&sessions, fixture.left_session),
                handles(&sessions, fixture.right_session),
            )
        };
        let mut cfg = crate::config::ScribeConfig {
            scrollback_lines: 7,
            shell_integration_enabled: false,
            ..Default::default()
        };
        cfg.ai_terminal.preserve_ai_scrollback = false;

        let held = busy_term.lock().await;
        let reload = apply_reload_to_sessions(&fixture.server.session_manager, live_sessions, &cfg);
        tokio::pin!(reload);
        assert!(futures_util::poll!(&mut reload).is_pending(), "the reload must wait for the Term");
        assert!(
            live_sessions.try_write().is_ok(),
            "a registry writer must not queue behind a reload waiting on a Term"
        );

        drop(held);
        reload.await;
        for (scrollback_lines, preserve_ai_scrollback) in [left, right] {
            assert_eq!(scrollback_lines.load(Ordering::Relaxed), 7);
            assert!(!preserve_ai_scrollback.load(Ordering::Relaxed));
        }
        // The same reload is what the next created session starts from.
        assert_eq!(fixture.server.session_manager.session_defaults(), SessionDefaults::from(&cfg));
        assert!(!fixture.server.session_manager.shell_integration_enabled());
    }

    /// Wait for a parked walk of `cwd` to return and be forgotten.
    async fn parked_walk_returned(parked: &ParkedGitWalks, cwd: &Path) {
        while parked.is_parked(cwd) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    /// A `.git/HEAD` walk on a mount that no longer answers must cost the
    /// caller the deadline once and the blocking pool one thread, not a Tokio
    /// worker per lookup.
    #[tokio::test]
    async fn a_hung_git_walk_times_out_once_and_is_not_restarted_while_parked() {
        const HEALTHY: std::time::Duration = std::time::Duration::from_secs(3);
        let parked = ParkedGitWalks::new();
        let dead = Path::new("/mnt/dead/project");
        let (release, hung) = std::sync::mpsc::channel::<()>();
        let walks = Arc::new(AtomicUsize::new(0));

        let hung_walks = Arc::clone(&walks);
        let hung_walk = move |_: &Path| {
            hung_walks.fetch_add(1, Ordering::Relaxed);
            // Blocks until the test drops `release`.
            hung.recv().is_err().then(|| "late".to_owned())
        };
        let first =
            bounded_git_walk(&parked, dead, std::time::Duration::from_millis(20), hung_walk).await;
        assert_eq!(first, None, "a walk past its deadline reports no branch");

        // While that walk is parked the directory answers at once, and no
        // second thread is sent after the first.
        let repeat_walks = Arc::clone(&walks);
        let repeat_walk = move |_: &Path| {
            repeat_walks.fetch_add(1, Ordering::Relaxed);
            Some("main".to_owned())
        };
        assert_eq!(bounded_git_walk(&parked, dead, HEALTHY, repeat_walk).await, None);
        assert_eq!(walks.load(Ordering::Relaxed), 1, "a parked directory was walked again");

        // Other directories are unaffected.
        let alive = bounded_git_walk(&parked, Path::new("/srv/alive"), HEALTHY, |_| {
            Some("main".to_owned())
        })
        .await;
        assert_eq!(alive.as_deref(), Some("main"));

        // The mount answers: the parked walk returns and the directory is
        // walked afresh.
        drop(release);
        tokio::time::timeout(HEALTHY, parked_walk_returned(&parked, dead))
            .await
            .expect("the released walk returns");
        let recovered = bounded_git_walk(&parked, dead, HEALTHY, |_| Some("main".to_owned())).await;
        assert_eq!(recovered.as_deref(), Some("main"));
    }

    /// A reader that has parked may not settle again until it has itself seen
    /// the pause lifted: a later handoff attempt can accept the acknowledgement
    /// it left up, and whatever it read after that would miss the snapshot.
    // @lat: [[server#Server#Handoff#Reader Pause]]
    #[tokio::test(start_paused = true)]
    async fn a_parked_reader_cannot_settle_again_until_it_saw_the_pause_lift() {
        let now = tokio::time::Instant::now();
        let mut settle = PauseSettle::Idle;

        // A first step starts the settle; later steps count it down.
        assert_eq!(settle.remaining(now), PAUSE_SETTLE_MAX);
        assert_eq!(settle.remaining(now + PAUSE_SETTLE_MAX / 4), PAUSE_SETTLE_MAX * 3 / 4);
        assert_eq!(settle.remaining(now + PAUSE_SETTLE_MAX * 2), std::time::Duration::ZERO);

        // Parked with most of the cap unused, then asked again at once.
        let mut parked_early = PauseSettle::Until(now + PAUSE_SETTLE_MAX);
        assert!(!parked_early.remaining(now).is_zero());
        parked_early = PauseSettle::Spent;
        assert_eq!(
            parked_early.remaining(now),
            std::time::Duration::ZERO,
            "time left on the cap must not let a parked reader read again"
        );
        assert_eq!(parked_early, PauseSettle::Spent, "asking again must not re-arm it");
    }

    /// With no handoff in sight the drain wait is exactly the grace it always
    /// was, and a reader that finishes ends it at once.
    #[tokio::test(start_paused = true)]
    async fn the_child_exit_drain_grace_is_unchanged_without_a_pause() {
        let gate = SessionExitGate::new();
        let started = tokio::time::Instant::now();
        assert!(!wait_for_reader_drain(&gate).await, "a reader that never finishes times out");
        assert_eq!(started.elapsed(), CHILD_EXIT_DRAIN_GRACE);

        gate.mark_reader_done();
        let drained_at = tokio::time::Instant::now();
        assert!(wait_for_reader_drain(&gate).await);
        assert_eq!(drained_at.elapsed(), std::time::Duration::ZERO);
    }

    /// A parked reader drains nothing, so the grace must not run out against
    /// it: a failed handoff would otherwise finalize the session with its
    /// last output unread. A pause that commits is never lifted, so the
    /// watcher never finalizes a session the successor owns.
    // @lat: [[server#Server#Handoff#Reader Pause]]
    #[tokio::test(start_paused = true)]
    async fn the_child_exit_drain_grace_does_not_run_while_readers_are_paused() {
        let gate = Arc::new(SessionExitGate::new());
        let pause = crate::session_exit::ReaderPause::request(vec![Arc::clone(&gate)]);
        let mut drain = std::pin::pin!(wait_for_reader_drain(&gate));

        tokio::time::advance(CHILD_EXIT_DRAIN_GRACE * 10).await;
        assert!(futures_util::poll!(&mut drain).is_pending(), "the grace ran against a pause");

        // The handoff failed: the reader gets a whole grace from here, not
        // what the paused stretch left of one.
        drop(pause);
        assert!(futures_util::poll!(&mut drain).is_pending());
        tokio::time::advance(CHILD_EXIT_DRAIN_GRACE * 9 / 10).await;
        assert!(futures_util::poll!(&mut drain).is_pending(), "the grace must restart in full");

        // A second attempt begins mid-grace and then commits.
        crate::session_exit::ReaderPause::request(vec![Arc::clone(&gate)]).commit();
        tokio::time::advance(CHILD_EXIT_DRAIN_GRACE * 10).await;
        assert!(
            futures_util::poll!(&mut drain).is_pending(),
            "a committed handoff must never let this server finalize the session"
        );
    }

    /// A failed `accept` must park the accept loop for the backoff, not hand
    /// control straight back: `EMFILE` leaves the connection in the backlog,
    /// so an immediate retry fails again and the loop spins.
    #[tokio::test(start_paused = true)]
    async fn a_failed_accept_pauses_the_loop_before_retrying() {
        let started = tokio::time::Instant::now();
        let mut pause = std::pin::pin!(pause_after_accept_error());

        assert!(futures_util::poll!(&mut pause).is_pending(), "the retry must not be immediate");
        tokio::time::advance(ACCEPT_ERROR_BACKOFF / 2).await;
        assert!(futures_util::poll!(&mut pause).is_pending(), "the pause ended early");

        pause.await;
        assert_eq!(started.elapsed(), ACCEPT_ERROR_BACKOFF);
    }
}
