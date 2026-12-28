use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::agent::{AgentActionOutcome, AgentCapability, AgentRequest, AgentResponse};
use crate::ai_state::{AiProcessState, AiProvider, AiState};
use crate::config::SharingMode;
use crate::hook;
use crate::ids::{SessionId, WindowId, WorkspaceId};
use crate::terminal_images::{
    RemoteProtocolMismatch, TerminalImageCapabilities, TerminalImageCapabilityMismatch,
    TerminalImageLiveMessage, TerminalImageReplayMessage,
};

mod beads;
mod ci;
mod remote;
#[cfg(test)]
mod tests;
mod tree;

pub use beads::{
    BEADS_BOARD_PROTOCOL_VERSION, BeadsBoardItem, BeadsBoardSnapshot, BeadsBoardState,
    BeadsEpicGraph, BeadsEpicGraphOutcome, BeadsEpicGraphRefusal, BeadsGraphEdge, BeadsGraphNode,
    BeadsIssueComment, BeadsIssueDetail, BeadsIssueLink, BeadsIssueQueue, BeadsIssueQueueBasis,
    BeadsIssueWrite, BeadsIssueWriteGuards, BeadsIssueWriteResult, MAX_FLOW_NODES,
};
pub use ci::{
    CI_FAILED_SHOWN_SECS, CI_PASSED_SHOWN_SECS, CiJob, CiJobStep, CiRunConclusion, CiRunDelta,
    CiRunDetails, CiRunState, CiRunStatus, CiWorkflowRun, CiWorkflowStatus, MAX_CI_TRACKED_HEADS,
    show_ci_head,
};
pub use remote::{LanPeerInfo, LanRefusal, RemotePeerInfo, TrustedDeviceInfo, TrustedNetworkInfo};
pub use tree::{
    LayoutDirection, PaneTreeNode, WorkspaceTreeEdge, WorkspaceTreeError, WorkspaceTreeNode,
    active_tab_index_after_departure, workspace_tree_contains,
};

/// Version of the remote-only wire protocol. Exchanged in the
/// [`ClientMessage::LanHello`] preamble every remote device sends, on the
/// local network and over Tailscale alike, and gated by an exact-match check
/// reported as [`LanRefusal::IncompatibleVersion`] inside
/// [`ServerMessage::LanApprovalResult`]; bump on ANY change to
/// remote-visible message semantics. Never used on the local Unix socket. A
/// local client and server are installed together, but a window is a process
/// that can outlive a server upgrade, so that pair may be two different builds.
/// It is kept working by the serde-default capability fields of
/// [`ClientMessage::Hello`] and [`ServerMessage::Welcome`] and by the shims
/// listed under "Local Compatibility Shims" in `lat.md/protocol.md`.
///
/// Bumped to `2` for feature 014: the LAN device-approval and discovery/trust
/// messages are additive under the same exact-match policy, so a 013-only peer
/// and a 013+014 peer never interoperate over a remote transport.
///
/// Bumped to `3` for feature 015 (multi-machine collaborative window sharing):
/// the new share-control [`ClientMessage`] variants and roster/notice
/// [`ServerMessage`] variants are additive under the same exact-match policy, so
/// a v2 peer and a v3 peer never share a window (FR-014, D4).
///
/// Bumped to `4` for feature 018: [`ClientMessage::CreateSession`] gains the
/// additive structured AI-launch request used by server-owned command building.
///
/// Bumped to `5` for terminal-images v1: remote peers must share the typed
/// image capability, live-update, and replay contract exactly.
///
/// Bumped to `6` for the remote-visible CI run state and dismissal messages.
///
/// Bumped to `7` because suppressed AI ED 3 no longer emits `ScrollBottom`,
/// changing the terminal-frame semantics visible to remote peers.
///
/// Bumped to `8` because remote session metadata may now carry
/// [`AiProvider::Pi`].
///
/// Bumped to `9` for the Beads Flow view: the epic-graph request/reply pair and
/// the `beads_flow` capability are additive under the same exact-match policy,
/// so a v8 peer never negotiates a graph it cannot render.
///
/// Bumped to `10` for per-cell underline styles in `CellDecorationFlags`: a
/// v9 peer replays every underline as SGR `4` (single), so the two sides no
/// longer agree on what a reattached grid looks like.
///
/// Bumped to `11` because remote session metadata and live AI state may now
/// carry [`AiState::WaitingForBackground`].
///
/// Bumped to `13` when sharing became two modes: the take-turns mode went,
/// and with it the control claim, request, grant and denial messages and
/// the roster's holder. (`12` added per-session control notices.)
///
/// Bumped to `14` when Tailscale stopped being a protocol of its own. A
/// device reaching a machine over Tailscale now runs the same mutual TLS and
/// device approval as one on the local network, so the plaintext
/// `RemoteHandshake` preamble, its reply and the Tailscale-account refusals
/// are gone, and a v13 peer dialing over Tailscale would speak a preamble
/// nothing answers.
pub const REMOTE_PROTOCOL_VERSION: u32 = 14;

/// Generation of the local protocol this build speaks. The desktop client
/// announces it in [`ClientMessage::Hello`] and the server in
/// [`ServerMessage::Welcome`], as `protocol_generation`.
///
/// It names a build to its peer, which logs it; nothing is refused or gated
/// on it. A peer that announces none was built before the field existed.
///
/// Raise it by one in the commit that adds a local compatibility shim, and
/// give that shim's row under "Local Compatibility Shims" in
/// `lat.md/protocol.md` the new number: peers at or past it do not need the
/// shim, so it can be deleted once the oldest supported local peer is there.
///
/// Generation `1` is the first build to announce one. Such a build needs none
/// of the shims that predate the field.
pub const LOCAL_PROTOCOL_GENERATION: u32 = 1;

/// One desktop paste protected against input-control handoff, including large prompts.
/// Larger pastes are refused before any bytes reach the PTY.
pub const MAX_ATOMIC_PASTE_BYTES: usize = 4 * 1024 * 1024;

/// OSC 52 operation type (spec 010 E2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardOp {
    Read,
    Write,
}

/// OSC 52 selection target (spec 010 E2). Per FR-004 / FR-011 both axes share
/// the same policy mode; `Primary` resolves to the system clipboard on
/// non-X11 platforms at the `arboard` layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardSelection {
    Clipboard,
    Primary,
}

/// User decision returned from the OSC 52 confirmation overlay (spec 010 E2).
/// `AlwaysAllow` / `AlwaysDeny` trigger a persisted policy update on the
/// originating axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardDecision {
    AllowOnce,
    DenyOnce,
    AlwaysAllow,
    AlwaysDeny,
}

/// Why the client-side OSC 52 host clipboard bridge could not service a
/// request (spec 010 E2). Mapped server-side onto an empty OSC 52 reply per
/// UX-002.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeError {
    /// `arboard` failed to initialize or returned an error (compositor
    /// restart, X11 selection ownership lost, etc.).
    Unavailable,
    /// The host clipboard contained no usable text payload.
    Empty,
}

/// Opaque identifier for an in-flight OSC 52 confirmation prompt (spec 010).
///
/// Serializes transparently as a `u64`; the server-side issuer is responsible
/// for monotonic allocation and uniqueness within a session lifetime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PromptId(pub u64);

/// Display-only context for an agent capability prompt (spec 027), resolved by
/// the server at prompt-send time so the consent dialog can name the calling
/// session and what it wants to touch.
///
/// Every field is serde-defaulted and optional: a frame from a server that
/// predates this context decodes with all of them absent, and the dialog falls
/// back to its unknown-session copy. None of it reaches the policy engine's
/// prompt key, so burst reuse and parking are unaffected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPromptContext {
    /// Terminal title of the session the call came from.
    #[serde(default)]
    pub origin_title: Option<String>,
    /// Working directory of the session the call came from.
    #[serde(default)]
    pub origin_cwd: Option<String>,
    /// Provider task label of the session the call came from — what that agent
    /// is currently working on, as Scribe shows it elsewhere.
    #[serde(default)]
    pub origin_task_label: Option<String>,
    /// Human description of the target: title and CWD for a session read or
    /// write, action name and window for a dispatched action.
    #[serde(default)]
    pub target_description: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TerminalSize {
    pub cols: u16,
    pub rows: u16,
    #[serde(default)]
    pub cell_width: u16,
    #[serde(default)]
    pub cell_height: u16,
}

impl TerminalSize {
    #[must_use]
    pub fn has_grid(self) -> bool {
        self.cols > 0 && self.rows > 0
    }

    #[must_use]
    pub fn has_pixels(self) -> bool {
        self.cell_width > 0 && self.cell_height > 0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AutomationAction {
    OpenSettings,
    OpenFind,
    NewTab,
    NewClaudeTab,
    NewClaudeResumeTab,
    NewCodexTab,
    NewCodexResumeTab,
    SplitVertical,
    SplitHorizontal,
    ClosePane,
    CloseTab,
    NewWindow,
    SwitchProfile {
        name: String,
    },
    OpenUpdateDialog,
    /// Raise the window and switch to the tab containing this session.
    FocusSession {
        session_id: SessionId,
    },
}

/// Feature 013: identity of the controller currently holding a window,
/// surfaced in window-listing / picker / indicator UIs (FR-005, FR-009b,
/// SC-006). Present on a [`WindowInfo`] only while a REMOTE device controls
/// the window; a locally-controlled or unconnected window carries `None` (the
/// owning machine needs no device label for itself). Mirrors the `device_name`
/// of [`ServerMessage::WindowTakenOver`] so the two identity surfaces never
/// drift. A device is named by what it advertises: no transport gives the
/// owner an account to show beside it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(into = "ControllerWire")]
pub struct ControllerInfo {
    /// The name the controlling device advertises.
    pub device_name: String,
}

/// The account name that once stood beside a device's name, as it is still
/// written: empty. A window is a process that outlives a server upgrade, and
/// a client built before the name went cannot decode a frame without it. Its
/// reader ends the connection on a frame it cannot decode, so such a window
/// would reconnect, be sent the same roster, and reconnect again without end.
/// Nothing reads it. It can go once no client older than remote protocol 14
/// can still be running against a newer server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LegacyLogin;

impl Serialize for LegacyLogin {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str("")
    }
}

impl<'de> Deserialize<'de> for LegacyLogin {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        serde::de::IgnoredAny::deserialize(deserializer).map(|_| Self)
    }
}

/// [`ControllerInfo`] as it is written, with [`LegacyLogin`].
#[derive(Serialize)]
struct ControllerWire {
    device_name: String,
    login_name: LegacyLogin,
}

impl From<ControllerInfo> for ControllerWire {
    fn from(info: ControllerInfo) -> Self {
        Self { device_name: info.device_name, login_name: LegacyLogin }
    }
}

/// [`ParticipantInfo`] as it is written, with [`LegacyLogin`].
#[derive(Serialize)]
struct ParticipantWire {
    participant_id: u64,
    device_name: String,
    login_name: LegacyLogin,
    is_local: bool,
}

impl From<ParticipantInfo> for ParticipantWire {
    fn from(info: ParticipantInfo) -> Self {
        Self {
            participant_id: info.participant_id,
            device_name: info.device_name,
            login_name: LegacyLogin,
            is_local: info.is_local,
        }
    }
}

/// Feature 015: one attached participant in a shared window, as broadcast in a
/// [`ServerMessage::ShareRoster`] (contracts/remote-protocol-v3.md). Reuses the
/// `device_name` of [`ControllerInfo`] so the identity surface never drifts,
/// plus the roster-only `is_local` flag.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(into = "ParticipantWire")]
pub struct ParticipantInfo {
    /// Server-monotonic participant id, stable for the connection's lifetime.
    pub participant_id: u64,
    /// Participant's short device name.
    pub device_name: String,
    /// `true` for the owning (local) machine's own participant.
    pub is_local: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowInfo {
    pub window_id: WindowId,
    pub session_count: usize,
    pub connected: bool,
    /// Feature 013: display names of the workspaces in this window, in the
    /// window's stored session order (deduplicated; unnamed workspaces
    /// omitted). Feeds the remote connect picker's window list (FR-005).
    /// Empty from an older server or a window with no named workspaces.
    #[serde(default)]
    pub workspace_names: Vec<String>,
    /// Feature 013: the remote controller currently holding this window, or
    /// `None` when it is unconnected or controlled locally (FR-009b, SC-006).
    /// Additive: older servers omit it and it decodes as `None`. A shared
    /// window, where everyone types, names none.
    #[serde(default)]
    pub controller: Option<ControllerInfo>,
    /// Feature 015: remote participants attached to this shared window; empty
    /// from an older server or a locally-controlled / unconnected window
    /// (contracts/remote-protocol-v3.md). Reuses [`ControllerInfo`] per entry.
    #[serde(default)]
    pub participants: Vec<ControllerInfo>,
    /// Feature 015: the window's sharing mode; `None` decodes from an older
    /// server that predates sharing.
    #[serde(default)]
    pub mode: Option<SharingMode>,
    /// Feature 015: number of attached participants, so the connect picker can
    /// show share occupancy instead of feature 013's binary in-use flag.
    #[serde(default)]
    pub participant_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionContext {
    #[serde(default)]
    pub remote: bool,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub tmux_session: Option<String>,
}

/// Whether an AI launch starts a new conversation or resumes one.
///
/// This type is also persisted in client restore-state TOML. Its serde variant
/// names are therefore intentionally the Rust names `New` and `Resume`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AiResumeMode {
    New,
    Resume,
}

/// Structured AI launch intent for server-owned provider command construction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiLaunchSpec {
    pub provider: AiProvider,
    pub resume_mode: AiResumeMode,
    pub conversation_id: Option<String>,
}

/// The command a program asked to be brought back with after a terminal
/// restart, from an accepted Program Resume Protocol (OSC 7577) report.
///
/// Every `argv` element reaches the resumed program as one argument,
/// unchanged: the server never builds shell source text from it. This type is
/// also persisted in client restore-state TOML.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeProgram {
    /// The program, a bare command name or an absolute path, then its arguments.
    pub argv: Vec<String>,
    /// The directory to resume in: the report's `cwd` key, else the reporting
    /// process's own directory when the report was accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
}

/// A launch-only CLI a tab runs after its shell's startup files.
///
/// Deliberately *not* an [`AiProvider`]: a shell tool has no hook channel, no
/// conversation, and no resume mode, so it is never tracked as AI chrome. The
/// wire carries the variant rather than a binary name so the server's shell
/// command string can never be composed from client-supplied text.
///
/// This type is also persisted in client restore-state TOML, hence the
/// explicit `snake_case` renaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellTool {
    Pi,
}

impl ShellTool {
    /// The binary command the tab's shell runs.
    #[must_use]
    pub fn binary_name(self) -> &'static str {
        match self {
            ShellTool::Pi => "pi",
        }
    }
}

/// Build Pi launch metadata for a peer's negotiated local capability.
///
/// Unsupported peers keep the legacy [`ShellTool::Pi`] representation so they
/// never deserialize the newer [`AiProvider::Pi`] enum value.
#[must_use]
pub fn pi_launch_metadata(pi_provider: bool) -> (Option<AiLaunchSpec>, Option<ShellTool>) {
    if pi_provider {
        (
            Some(AiLaunchSpec {
                provider: AiProvider::Pi,
                resume_mode: AiResumeMode::New,
                conversation_id: None,
            }),
            None,
        )
    } else {
        (None, Some(ShellTool::Pi))
    }
}

/// Typed outcome of a workspace transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceTransferResult {
    Transferred,
    Refused { reason: WorkspaceTransferRefusal },
}

/// Why the server declined a workspace transfer before committing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceTransferRefusal {
    UnknownWorkspace,
    NotWorkspaceOwner,
    NoWindowControl,
    CapabilityAbsent,
    SoleWorkspace,
    TargetWindowIdCollision,
    HandoffInProgress,
    /// The pre-commit env DEK/envelope re-bind to the target window's
    /// coordinates failed; the source window is byte-identical and staged
    /// copies were discarded, so cold restore stays intact.
    EnvironmentRebindFailed,
}

/// Typed outcome of a workspace move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMoveResult {
    Moved,
    Refused { reason: WorkspaceMoveRefusal },
}

/// Why the server declined a workspace move before committing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMoveRefusal {
    UnknownWorkspace,
    NotWorkspaceOwner,
    SoleWorkspace,
    TargetWindowUnavailable,
    TargetWorkspaceUnavailable,
    NoSourceWindowControl,
    NoTargetWindowControl,
    CapabilityAbsent,
    HandoffInProgress,
    /// The pre-commit env DEK/envelope re-bind to the target window's
    /// coordinates failed; the source window is byte-identical and staged
    /// copies were discarded, so cold restore stays intact.
    EnvironmentRebindFailed,
}

/// Structural operation requested for a workspace move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMoveOperation {
    InsertAtEdge {
        edge: WorkspaceTreeEdge,
    },
    Swap,
    /// Move one complete tab and its pane subtree between regions of the same
    /// window, inserting it at `target_index` in the destination leaf.
    MoveTab {
        tab_session_id: SessionId,
        target_index: usize,
    },
}

// ── UI → Server ──────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ClientMessage {
    /// Whole paste protected by the session input-handoff barrier.
    PasteInput {
        session_id: SessionId,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        generation: Option<u64>,
    },
    KeyInput {
        session_id: SessionId,
        data: Vec<u8>,
        /// Required once session-control inventories are negotiated.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        generation: Option<u64>,
        /// Whether this input should dismiss client-attention AI states such
        /// as waiting-for-input and permission prompts.
        #[serde(default)]
        dismisses_attention: bool,
    },
    Resize {
        session_id: SessionId,
        size: TerminalSize,
    },
    CreateSession {
        workspace_id: WorkspaceId,
        /// When this session creates a new workspace (via a split), the
        /// direction of that split.  `None` when adding a tab to an
        /// existing workspace.
        split_direction: Option<LayoutDirection>,
        /// Working directory for the new shell.  When `Some`, the PTY is
        /// spawned in this directory (used to inherit the active tab's CWD).
        /// `None` falls back to `$HOME`.
        #[serde(default)]
        cwd: Option<PathBuf>,
        /// Initial terminal dimensions.  When provided the PTY is created at
        /// this size instead of the 80×24 default, avoiding a resize race
        /// where the shell's first output is formatted for the wrong width.
        #[serde(default)]
        size: Option<TerminalSize>,
        /// Optional command to run instead of the default shell.
        /// When `Some`, the PTY spawns this command directly (e.g. `["codex"]`).
        /// The first element is the program, remaining elements are arguments.
        #[serde(default)]
        command: Option<Vec<String>>,
        /// Structured AI launch intent. AI clients leave `command` empty when
        /// this is present; the server owns shell resolution and argv.
        #[serde(default)]
        ai_launch: Option<AiLaunchSpec>,
        /// Launch-only tool intent. Like `ai_launch` the server owns shell
        /// resolution and argv, so `command` stays empty; unlike it the tool
        /// is never tracked as an AI provider.
        #[serde(default)]
        shell_tool: Option<ShellTool>,
        /// Cold-restart restore association: the `LaunchRecord.launch_id` whose
        /// persisted env envelope (if present) should be decrypted and applied
        /// to this freshly-spawned PTY. `None` for plain new sessions.
        #[serde(default)]
        env_envelope_id: Option<String>,
        /// Cold-restart replay of a program's own resume command (OSC 7577).
        /// The server runs it only when `terminal.program_resume` trusts it,
        /// and otherwise starts a plain shell rather than a different command.
        /// Boxed so a rare replay does not widen every `ClientMessage`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume_program: Option<Box<ResumeProgram>>,
    },
    CloseSession {
        session_id: SessionId,
    },
    CreateWorkspace,
    /// Close a workspace by ID — sent when its last region collapses. The
    /// client closes the region's sessions first, so this normally names an
    /// already-empty workspace.
    CloseWorkspace {
        workspace_id: WorkspaceId,
    },
    /// Atomically move one workspace into a freshly claimed target window.
    ///
    /// The client mints `transfer_id` to correlate this request with
    /// [`ServerMessage::WorkspaceTransferResult`]. The server derives both
    /// post-transfer trees from its authoritative state; no client tree crosses
    /// this boundary.
    TransferWorkspace {
        transfer_id: u64,
        workspace_id: WorkspaceId,
        target_window_id: WindowId,
    },
    /// Atomically move one workspace into an existing destination window, or
    /// one complete tab subtree between regions of this window.
    ///
    /// The client mints `move_id` to correlate this request with
    /// [`ServerMessage::WorkspaceMoveResult`]. The server derives the resulting
    /// tree(s) from authoritative state; no client tree crosses this boundary.
    MoveWorkspace {
        move_id: u64,
        workspace_id: WorkspaceId,
        target_window_id: WindowId,
        target_workspace_id: WorkspaceId,
        operation: WorkspaceMoveOperation,
    },
    /// Atomically tear one complete tab subtree out of its workspace into a
    /// freshly claimed target window.
    ///
    /// The client mints `transfer_id` to correlate this request with
    /// [`ServerMessage::WorkspaceTransferResult`] (shared with
    /// [`ClientMessage::TransferWorkspace`]). When the named tab is the sole
    /// tab of its workspace the moved workspace keeps its identity, name, and
    /// accent; otherwise the server mints a fresh workspace for the tab. The
    /// server derives the resulting trees from authoritative state; no client
    /// tree crosses this boundary.
    TransferTab {
        transfer_id: u64,
        workspace_id: WorkspaceId,
        tab_session_id: SessionId,
        target_window_id: WindowId,
    },
    /// Request the cached Beads board for one authoritative server workspace.
    RequestBeadsBoard {
        workspace_id: WorkspaceId,
        protocol_version: u32,
    },
    /// Request an uncached, complete issue read for one workspace board.
    RequestBeadsIssueDetail {
        workspace_id: WorkspaceId,
        issue_id: String,
    },
    /// Request the dependency graph for one epic, to open the Flow view.
    ///
    /// Separately bounded from the board snapshot so the board's per-queue cap
    /// cannot hole an epic whose closed members fall past it.
    RequestBeadsEpicGraph {
        workspace_id: WorkspaceId,
        epic_id: String,
    },
    /// Request one typed issue mutation. The server owns `bd` argv composition.
    BeadsIssueWrite {
        workspace_id: WorkspaceId,
        issue_id: String,
        verb: BeadsIssueWrite,
        guards: BeadsIssueWriteGuards,
        /// Required for mutation; omitted by older peers. Never used as the execution path.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_project_root: Option<PathBuf>,
    },
    /// Move a session to a different workspace. The workspace-split flow seeds
    /// its session through the old workspace (the new one does not exist yet)
    /// and sends this once the new region's pane adopts it, re-keying the
    /// server's membership so `SessionList`, CWD auto-naming, and handoff
    /// persistence agree with the client's regions.
    MoveSession {
        session_id: SessionId,
        target_workspace: WorkspaceId,
    },
    Subscribe {
        session_ids: Vec<SessionId>,
    },
    RequestSnapshot {
        session_id: SessionId,
    },
    /// Request a list of all live sessions on the server.
    ListSessions,
    /// Attach to existing (detached) sessions, taking ownership.
    ///
    /// When `dimensions` is non-empty, the server resizes each session's
    /// Term and PTY to the given terminal size **before** taking the
    /// snapshot.  This ensures the snapshot matches the client's pane
    /// grid and avoids a post-attach SIGWINCH that corrupts content.
    AttachSessions {
        session_ids: Vec<SessionId>,
        /// Per-session terminal sizes parallel to `session_ids`.
        #[serde(default)]
        dimensions: Vec<TerminalSize>,
    },
    /// Notify server that config file has been updated.
    ConfigReloaded,
    /// Report the current workspace split tree so the server can persist it
    /// for reconnect and handoff.  Sent by the client after every tree
    /// mutation (split, close, divider drag).
    ReportWorkspaceTree {
        tree: WorkspaceTreeNode,
    },
    /// Search for text in the terminal scrollback/screen.
    SearchRequest {
        session_id: SessionId,
        query: String,
        /// Maximum number of matches to return.
        limit: u32,
    },
    /// The find overlay closed: the server may drop the scrollback snapshot it
    /// cached to answer this session's query edits (spec 017 US8-2).
    ///
    /// Purely an advisory release. A server that never receives it still drops
    /// the snapshot on the session's next output, and a client that never
    /// sends it only delays that release.
    SearchClosed {
        session_id: SessionId,
    },
    /// Opt in to per-session controller notices after this connection's Hello.
    SessionControlsReady,
    /// Explicitly release a mobile holder from one session owned by this window.
    ReclaimSession {
        session_id: SessionId,
    },
    /// Answer a pending mobile control request for one owned session.
    SessionControlDecision {
        session_id: SessionId,
        request_id: u64,
        accept: bool,
    },
    /// First message after connect — identifies this window to the server.
    /// `None` means the client is starting fresh and the server should assign
    /// or create a window.
    Hello {
        window_id: Option<WindowId>,
        /// Spec 010: client advertises OSC 52 clipboard-gating support. When
        /// `false`, the server treats the session as headless for prompt /
        /// bridge purposes and never emits the new clipboard variants.
        /// Defaults to `false` so older clients deserialize cleanly.
        #[serde(default)]
        clipboard_gating: bool,
        /// Feature 013: claim a currently-connected window (takeover). Defaults
        /// to `false` via serde, so every existing local client — which never
        /// sets it — keeps today's behavior exactly: a connected window is
        /// never displaced. `true` is an explicit user action (picker attach or
        /// lost-control reclaim) that atomically swaps the window's writer.
        #[serde(default)]
        takeover: bool,
        /// Explicit local intent to join a connected window's share. Missing
        /// stays false so stale restore claims from older clients cannot join.
        #[serde(default)]
        join_window: bool,
        /// Terminal-image renderer features. Missing means incapable so local
        /// old/new handshakes remain safely decodable.
        #[serde(default)]
        terminal_images: TerminalImageCapabilities,
        /// CI run-bar protocol support. Missing means incapable so a new server
        /// never sends an unknown top-level variant to an older local client.
        #[serde(default)]
        ci_run_bar: bool,
        /// Structured Pi provider support. Missing means the peer must use only
        /// legacy [`ShellTool::Pi`] launch and session metadata.
        #[serde(default)]
        pi_provider: bool,
        /// Agent control-surface protocol support. Missing means this participant
        /// must not receive agent activity or prompt frames.
        #[serde(default)]
        agent_api: bool,
        /// Workspace-transfer protocol support. Missing means the peer cannot
        /// participate in a transfer transaction.
        #[serde(default)]
        workspace_transfer: bool,
        /// Workspace-move protocol support. Missing means the peer cannot
        /// participate in an existing-window workspace or tab-subtree move.
        #[serde(default)]
        workspace_move: bool,
        /// Tab-transfer protocol support. Missing means the peer cannot
        /// participate in a cross-window [`WorkspaceMoveOperation::MoveTab`] or
        /// a [`ClientMessage::TransferTab`] transaction.
        #[serde(default)]
        tab_transfer: bool,
        /// [`AiState::WaitingForBackground`] support. Missing means the peer
        /// cannot decode it and receives `Processing` in its place.
        #[serde(default)]
        ai_background_wait: bool,
        /// [`ServerMessage::LanApprovalDismiss`] support. Missing means the
        /// peer cannot decode it and keeps an answered prompt until dismissed
        /// by hand.
        #[serde(default)]
        lan_approval_dismiss: bool,
        /// [`ServerMessage::ResumeProgramChanged`] support. Missing means the
        /// peer cannot decode it and never learns a session's resume command.
        /// Not written when `false`, so a `Hello` that does not announce it
        /// keeps the bytes it had before the field existed.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        program_resume: bool,
        /// Accept `MessagePack` binary payloads for PTY output and session replay.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        binary_output: bool,
        /// The sender's [`LOCAL_PROTOCOL_GENERATION`]. Absent from a client
        /// built before the field, and from harnesses that stand in for one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        protocol_generation: Option<u32>,
    },
    /// Close this window and destroy all its sessions.  Sent when the user
    /// chooses "Close this window only" from the close dialog.
    CloseWindow {
        window_id: WindowId,
    },
    /// Request all connected clients to save state and close gracefully.
    QuitAll,
    /// User confirmed the update — download and install.
    TriggerUpdate,
    /// User dismissed the update notification.
    DismissUpdate,
    /// Hide CI for this tracked head. The server validates the repo against the
    /// sender's window and synchronizes the clear across capable attached clients.
    DismissCiRun {
        repo_root: PathBuf,
        head_sha: String,
    },
    /// Start or stop fetching job detail for one visible CI head.
    SetCiRunDetailsInterest {
        repo_root: PathBuf,
        head_sha: String,
        interested: bool,
    },
    /// User explicitly requested an update check (e.g. "Check now" button in
    /// settings). The server replies with a single `UpdateCheckResult` on the
    /// same connection. May be sent as the first message on a transient
    /// connection that never registers a window, or after a `Hello` on a
    /// regular client connection.
    CheckForUpdates,
    /// User opened the Releases settings panel. The server replies with a
    /// single `ReleaseList` on the same connection. Mirrors the request shape
    /// of `CheckForUpdates`: no payload, sent over a transient or registered
    /// connection.
    ListReleases,
    /// Request a list of windows known to the server.
    ListWindows,
    /// Ask a connected client window to run an automation action.
    DispatchAction {
        window_id: Option<WindowId>,
        action: AutomationAction,
    },
    /// One-shot request through the local agent control surface.
    AgentRequest(AgentRequest),
    /// User resolution for a pending agent capability prompt.
    AgentPromptResponse {
        prompt_id: PromptId,
        decision: ClipboardDecision,
    },
    /// Completion report for a correlated agent-dispatched action.
    ActionCompleted {
        correlation_id: u64,
        outcome: AgentActionOutcome,
        #[serde(default)]
        created_session_id: Option<SessionId>,
    },
    /// Notify server of pane focus change so it can send CSI focus events
    /// to PTY applications that have enabled DECSET 1004 (`FOCUS_IN_OUT`).
    FocusChanged {
        /// Session that gained focus. `None` when window lost OS focus.
        gained: Option<SessionId>,
        /// Session that lost focus. `None` when window gained OS focus
        /// (previous focus is unknown from the first focus event).
        lost: Option<SessionId>,
    },
    /// Transient one-shot connection from `scribe-hook-helper`. Carries one
    /// `HookEvent` from an AI tool hook subprocess. The server dispatches via
    /// `hook_ingress::handle` and closes the connection — no Welcome, no
    /// window registration, no reply expected.
    HookEvent(hook::HookEvent),
    /// Triggered by the settings UI when the user attempts to enable
    /// `terminal.env_persistence.enabled`. The server replies with exactly one
    /// `ServerMessage::EnvPreflightResult`. No fields.
    EnvPreflight,
    /// Spec 010: user resolution for a pending OSC 52 confirmation overlay.
    /// Echoes the `request_id` from the matching
    /// `ServerMessage::ClipboardPromptRequest`.
    ClipboardPromptResponse {
        request_id: PromptId,
        decision: ClipboardDecision,
    },
    /// Spec 010: reply to `ServerMessage::ClipboardBridgeReadRequest` carrying
    /// the host clipboard payload (or a `BridgeError` if `arboard` failed).
    ClipboardBridgeReadReply {
        request_id: PromptId,
        payload: Result<String, BridgeError>,
    },
    /// Feature 013 local-only request: enumerate the machines on this one's
    /// tailnet for the connect picker. Served from THIS machine's own `LocalAPI`
    /// view; refused (like any non-`LanHello` first frame) on a remote
    /// transport so a remote peer cannot enumerate a third machine's tailnet
    /// view.
    ListRemotePeers,
    /// Feature 013 local-only settings request: report whether Tailscale is
    /// detected on this machine, for the Settings → Remote section. The server
    /// replies with exactly one [`ServerMessage::RemoteEnv`]. Like
    /// [`ListRemotePeers`] it is served from THIS machine's own `LocalAPI`
    /// view and refused as a non-`LanHello` first frame on a remote transport.
    /// No fields.
    GetRemoteEnv,
    /// The remote preamble — the FIRST frame a remote (TLS) client sends once
    /// the mutual-TLS handshake completes, before any `Hello`, on the local
    /// network and over Tailscale alike. NEVER sent on the local Unix socket.
    /// Named for the transport it was built for (feature 014). Identity is the
    /// pinned TLS client certificate (`device_id = SHA-256(SPKI)`), NOT this
    /// message; the `device_name` is the peer's advertised display label only.
    /// Carries no window or session data so the owning side can run the
    /// device-approval and exact-match version gates before any state is
    /// revealed (SEC-001, contracts/lan-protocol.md).
    LanHello {
        /// Peer's advertised display name (banner / approval prompt / audit).
        device_name: String,
        /// [`REMOTE_PROTOCOL_VERSION`] of the dialer; gated by exact match.
        remote_protocol_version: u32,
    },
    /// Feature 014 local-only reply carrying the owning user's decision on a
    /// pending LAN device approval. Sent by the OWNING machine's own local client
    /// in response to a [`ServerMessage::LanApprovalRequest`], echoing its
    /// `request_id`. Refused over any remote transport — the GUI, never the
    /// remote TLS stream, answers the prompt (contracts/lan-protocol.md).
    LanApprovalDecision {
        /// Correlates with the originating [`ServerMessage::LanApprovalRequest`].
        request_id: u64,
        /// `true` writes a trusted device and proceeds; `false` refuses
        /// ([`LanRefusal::Declined`]).
        approve: bool,
    },
    /// Feature 014 local-only request: enumerate LAN peers discovered via mDNS on
    /// the current network for the connect picker. Served from THIS machine's own
    /// discovery view and refused (like any non-`LanHello`
    /// first frame) over a remote transport. Answered with exactly one
    /// [`ServerMessage::LanPeerList`]. No fields.
    ListLanPeers,
    /// Feature 014 local-only request: list this machine's approved LAN devices
    /// for the Settings → Remote "Local network" section. Answered with exactly
    /// one [`ServerMessage::TrustedDeviceList`]. Local socket only. No fields.
    ListTrustedDevices,
    /// Feature 014 local-only request: revoke a trusted LAN device by its
    /// hex-encoded `device_id` (the `device_id_hex` from [`TrustedDeviceInfo`]).
    /// Removes the pin and severs only that device's live LAN connection, forcing
    /// re-approval on the next attempt (FR-010). Local socket only.
    RevokeTrustedDevice {
        /// Lowercase hex of the 32-byte `device_id = SHA-256(SPKI)`.
        device_id: String,
    },
    /// Feature 014 local-only request: list the user's trusted networks and
    /// whether the current network is among them. Answered with exactly one
    /// [`ServerMessage::TrustedNetworkList`]. Local socket only. No fields.
    ListTrustedNetworks,
    /// Feature 014 local-only request: mark the network the machine is currently
    /// on as trusted (fingerprinted by gateway MAC + subnet). Acked, or errored
    /// when the network cannot be fingerprinted (zero gateway MAC / VPN-only).
    /// Local socket only. No fields.
    AddCurrentNetworkTrusted,
    /// Feature 014 local-only request: remove a trusted network by its record
    /// `id` (the `id` from [`TrustedNetworkInfo`]). Removing the current network
    /// makes the LAN surface go dormant. Local socket only.
    RemoveTrustedNetwork {
        /// The [`TrustedNetworkInfo`] record id to remove.
        id: String,
    },
    /// Feature 014 local-only settings request: report this machine's LAN
    /// environment for the Settings → Remote "Local network" section — this
    /// device's OWN identity fingerprint (word list + hex) for the optional
    /// out-of-band MITM compare (FR-006), and whether the CURRENT network can be
    /// fingerprinted as a trusted network (drives the "Add current network"
    /// control's enabled/disabled state and explanatory note). Served from THIS
    /// machine's own view and refused as a non-`LanHello`
    /// first frame over any remote transport, exactly like [`GetRemoteEnv`], so a
    /// remote peer can never read a third machine's identity. Answered with
    /// exactly one [`ServerMessage::LanEnv`]. No fields.
    GetLanEnv,
    /// Feature 014 (LAN dial-identity fix) local-only request: hand this
    /// machine's OWN device identity (public certificate DER + sealed `PKCS#8`
    /// private-key DER) to a co-located connecting `scribe-client` so the dialer
    /// can build its mutual-TLS identity WITHOUT reading the OS keyring from a
    /// different binary. On macOS the sealed device key's legacy `SecKeychain`
    /// per-item ACL trusts ONLY the creating binary (`scribe-server`), so a
    /// cross-binary read is denied (errSecInteractionNotAllowed) with no usable
    /// prompt; the server therefore stays the SOLE keychain accessor and serves the
    /// identity here. Refused as a non-`Hello` first frame over any remote transport
    /// (exactly like [`GetLanEnv`]), so a remote peer can never exfiltrate this
    /// machine's private device key. Answered with exactly one
    /// [`ServerMessage::LanDialIdentity`]. No fields.
    GetLanDialIdentity,
    /// First frame of a long-lived local connection from `scribe-hook-helper
    /// --mirror-stream`, run by the Pi extension inside `session_id`. The
    /// program behind the session offers to render its own screen a second
    /// time at whatever size a tab mirror asks for; the connection then
    /// carries [`ClientMessage::MirrorFrame`]s up and
    /// [`ServerMessage::MirrorViewport`]s down until either side closes.
    MirrorStreamAttach {
        session_id: SessionId,
    },
    /// One rendered mirror frame from a mirror stream: the ANSI bytes that
    /// bring a `size` grid from the previous frame to this one.
    MirrorFrame {
        session_id: SessionId,
        size: TerminalSize,
        data: Vec<u8>,
    },
    /// A window's tab mirror of `session_id` wants frames rendered at `size`.
    /// Sent on open and on every resize; answered by
    /// [`ServerMessage::MirrorFeed`] saying whether a stream can serve it.
    MirrorViewport {
        session_id: SessionId,
        size: TerminalSize,
    },
    /// A tab mirror of `session_id` closed: stop rendering frames for it.
    MirrorClose {
        session_id: SessionId,
    },
    /// The wheel moved over a mirror fed by a stream: scroll the mirror's
    /// own viewport by `delta` rows (positive is back into history).
    MirrorScroll {
        session_id: SessionId,
        delta: i32,
    },
}

impl ClientMessage {
    /// A [`ClientMessage::Hello`] for `window_id` that advertises nothing and
    /// asks for nothing: every other field holds the value a missing key
    /// decodes to, so it is what a client older than every capability sends.
    ///
    /// For harnesses and tests, which then set only the fields they exercise
    /// and so need no edit when `Hello` gains one. The desktop client, the
    /// server's capability reader and the golden wire fixture name every field
    /// instead, so a new field stops the build there until it is decided.
    #[must_use]
    pub fn bare_hello(window_id: Option<WindowId>) -> Self {
        Self::Hello {
            window_id,
            clipboard_gating: false,
            takeover: false,
            join_window: false,
            terminal_images: TerminalImageCapabilities::default(),
            ci_run_bar: false,
            pi_provider: false,
            agent_api: false,
            workspace_transfer: false,
            workspace_move: false,
            tab_transfer: false,
            ai_background_wait: false,
            lan_approval_dismiss: false,
            program_resume: false,
            binary_output: false,
            protocol_generation: None,
        }
    }
}

// ── Server → UI ──────────────────────────────────────────────────

/// A mobile controller of one session, independent of window sharing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInputHolder {
    pub session_id: SessionId,
    pub device_name: String,
}

/// A mobile request awaiting the desktop's grant or denial.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionControlRequest {
    pub session_id: SessionId,
    pub request_id: u64,
    pub device_name: String,
}

/// What a connected phone or tablet may do in the session it has open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionDeviceRole {
    /// Watching; typing is off for it.
    Viewing,
    /// Typing alongside this computer, with nothing taken from it.
    Sharing,
    /// Asked for control and awaits this computer's answer.
    Requesting,
    /// Holds the session's input; this computer's typing there is refused.
    Controlling,
}

/// A phone or tablet connected through the session profile. Every such
/// connection is listed, whichever window its session belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDevice {
    pub device_name: String,
    /// The session it has open; `None` while it only browses.
    pub session_id: Option<SessionId>,
    pub role: SessionDeviceRole,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ServerMessage {
    /// Full state for this window, sent only after `SessionControlsReady`.
    /// Requests are complete too: an absent request was granted, denied,
    /// cancelled or expired, so the desktop prompt follows the inventory.
    /// `devices` is the whole machine's list, so presence shows in every
    /// window.
    SessionControls {
        holders: Vec<SessionInputHolder>,
        generations: std::collections::HashMap<SessionId, u64>,
        #[serde(default)]
        requests: Vec<SessionControlRequest>,
        #[serde(default)]
        devices: Vec<SessionDevice>,
    },
    /// Fast path: raw PTY output bytes.
    PtyOutput {
        session_id: SessionId,
        #[serde(deserialize_with = "crate::framing::deserialize_output_bytes")]
        data: Vec<u8>,
    },
    /// Full per-cell screen state, sent in response to `RequestSnapshot`.
    /// Used by tooling (`scribe-cli`, `scribe-test`) for JSON dumps and
    /// visual diffs. The reattach path uses `SessionReplay` instead.
    ScreenSnapshot {
        session_id: SessionId,
        snapshot: crate::screen::ScreenSnapshot,
    },
    /// zstd-compressed ANSI replay of a session's visible grid + scrollback.
    /// Sent after `AttachSessions` in place of the legacy per-cell
    /// `ScreenSnapshot`. The client decompresses the bytes and feeds them
    /// through its VTE processor to rebuild the pane's `Term` durably.
    SessionReplay {
        session_id: SessionId,
        replay: crate::screen_replay::SessionReplay,
    },
    AiStateChanged {
        session_id: SessionId,
        ai_state: AiProcessState,
    },
    AiStateCleared {
        session_id: SessionId,
    },
    CwdChanged {
        session_id: SessionId,
        cwd: PathBuf,
    },
    /// The command that brings a session's program back changed, or (`None`)
    /// there is no longer one. Sent only to clients that advertised
    /// `Hello.program_resume`.
    ResumeProgramChanged {
        session_id: SessionId,
        program: Option<ResumeProgram>,
    },
    SessionContextChanged {
        session_id: SessionId,
        context: SessionContext,
    },
    TitleChanged {
        session_id: SessionId,
        title: String,
    },
    IconTitleChanged {
        session_id: SessionId,
        title: String,
    },
    CodexTaskLabelChanged {
        session_id: SessionId,
        task_label: String,
    },
    CodexTaskLabelCleared {
        session_id: SessionId,
    },
    TaskLabelChanged {
        session_id: SessionId,
        provider: AiProvider,
        task_label: String,
    },
    TaskLabelCleared {
        session_id: SessionId,
        provider: AiProvider,
    },
    /// A user prompt was submitted in a supported AI coding session.
    PromptReceived {
        session_id: SessionId,
        provider: AiProvider,
        text: String,
    },
    WorkspaceNamed {
        workspace_id: WorkspaceId,
        name: String,
        /// Absolute path to the project directory (root + first CWD component).
        #[serde(default)]
        project_root: Option<PathBuf>,
    },
    /// One bounded CI state replacement or clear for workspaces rooted in `repo_root`.
    CiRunState {
        repo_root: PathBuf,
        delta: CiRunDelta,
    },
    /// Expanded job detail for an interested client and visible head.
    CiRunDetails {
        repo_root: PathBuf,
        details: CiRunDetails,
    },
    SessionCreated {
        session_id: SessionId,
        workspace_id: WorkspaceId,
        /// Basename of the shell binary (e.g. "zsh", "bash").
        shell_name: String,
        /// Original typed AI launch, independent of observed provider state.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ai_launch_origin: Option<bool>,
        /// Which `CreateSession` this answers: the `env_envelope_id` that
        /// request carried, echoed so its sender matches the answer by name
        /// instead of by arrival order. Only the genuine create answer carries
        /// it. The `AttachSessions` acknowledgement, a request that named no
        /// id and every remote connection (whose id the server clears) leave
        /// it out, and so does an older server; the client then falls back to
        /// arrival order.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        create_launch_id: Option<String>,
    },
    SessionExited {
        session_id: SessionId,
        /// Exit status of a child that terminated normally. `None` when the
        /// child was signalled, when the session was closed explicitly, and
        /// for handoff-inherited sessions, whose child predates this server
        /// process and carries no wait status it can observe.
        exit_code: Option<i32>,
        /// Signal number that terminated the child, when it died on a signal.
        /// Kept separate from `exit_code` rather than folded into it as a
        /// negative value, so a status and a signal are never confusable.
        /// Additive: older senders omit the key.
        #[serde(default)]
        signal: Option<i32>,
    },
    Bell {
        session_id: SessionId,
    },
    Error {
        message: String,
        /// Set only when this refuses a `CreateSession`: the `env_envelope_id`
        /// that request carried, so its sender retires exactly that request.
        /// Absent on every other error, on a refusal of a request that named
        /// no id, on remote connections and from an older server.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        create_launch_id: Option<String>,
    },
    /// Git branch for the session's CWD (None if not in a git repo).
    GitBranch {
        session_id: SessionId,
        branch: Option<String>,
    },
    /// List of all live sessions, sent in response to `ListSessions`.
    SessionList {
        sessions: Vec<SessionInfo>,
        /// Full workspace split tree, if one has been reported by a client.
        /// `None` when no client has connected yet or when upgrading from an
        /// older server that did not persist the tree.
        workspace_tree: Option<WorkspaceTreeNode>,
        /// Per-workspace metadata (name, accent color, split direction, project
        /// root) for every workspace referenced by `sessions`. Batched here so
        /// the reattach flow does not need a per-session `WorkspaceInfo`
        /// fan-out.
        #[serde(default)]
        workspaces: Vec<WorkspaceListEntry>,
    },
    /// Full workspace state sent to client on creation or reconnect.
    WorkspaceInfo {
        workspace_id: WorkspaceId,
        name: Option<String>,
        /// Hex color string (e.g. "#a78bfa") from the rotating accent palette.
        accent_color: String,
        /// Direction of the split that created this workspace.  `None` for
        /// the initial (unsplit) workspace.
        split_direction: Option<LayoutDirection>,
        /// Absolute path to the project directory (root + first CWD component).
        #[serde(default)]
        project_root: Option<PathBuf>,
    },
    /// Cached Beads-board state for `RequestBeadsBoard`.
    BeadsBoard {
        workspace_id: WorkspaceId,
        protocol_version: u32,
        state: BeadsBoardState,
    },
    /// Complete issue data, or `None` when the requested issue vanished.
    BeadsIssueDetail {
        workspace_id: WorkspaceId,
        issue_id: String,
        detail: Option<Box<BeadsIssueDetail>>,
    },
    /// Correlated reply for `RequestBeadsEpicGraph`. The workspace and epic ids
    /// are repeated so a client can discard a reply it no longer wants.
    BeadsEpicGraph {
        workspace_id: WorkspaceId,
        epic_id: String,
        outcome: BeadsEpicGraphOutcome,
    },
    /// Current Beads issue a live agent session is working on. `None` clears
    /// the binding when the agent leaves, its session ends, or its client
    /// disconnects.
    IssueFocused {
        session_id: SessionId,
        issue_id: Option<String>,
    },
    /// Correlated outcome for one typed issue write.
    BeadsIssueWriteResult {
        workspace_id: WorkspaceId,
        issue_id: String,
        result: BeadsIssueWriteResult,
        /// Echoes the request guard, including on refusal. Older servers omit it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_root: Option<PathBuf>,
    },
    /// Correlated outcome of one [`ClientMessage::TransferWorkspace`] request.
    WorkspaceTransferResult {
        transfer_id: u64,
        result: WorkspaceTransferResult,
    },
    /// Correlated outcome of one [`ClientMessage::MoveWorkspace`] request.
    WorkspaceMoveResult {
        move_id: u64,
        result: WorkspaceMoveResult,
    },
    /// Search results for a `SearchRequest`.
    SearchResults {
        session_id: SessionId,
        query: String,
        matches: Vec<SearchMatch>,
    },
    /// Response to `Hello` — confirms the assigned window ID and lists other
    /// windows that need to be spawned (for session restoration on startup).
    Welcome {
        window_id: WindowId,
        /// Session-control readiness and generation-tagged input are supported.
        #[serde(default)]
        session_controls: bool,
        /// Window IDs that have detached sessions but no connected client.
        /// The receiving client should spawn a new process for each.
        other_windows: Vec<WindowId>,
        /// Spec 010: server advertises OSC 52 clipboard-gating support. When
        /// `false`, the client should not expect the new clipboard variants
        /// and should keep its legacy user-driven paste path. Defaults to
        /// `false` so older servers deserialize cleanly.
        #[serde(default)]
        clipboard_gating: bool,
        /// Feature 015: this connection's own server-assigned `participant_id`
        /// in the window's share, so a remote client can match itself in a
        /// [`ServerMessage::ShareRoster`] exactly (e.g. its own `is_holder`)
        /// instead of comparing device names. `None` from an older server or
        /// when the claim did not register a participant (a lost-control
        /// landing). Additive, `#[serde(default)]` so local / legacy flows are
        /// unaffected (contracts/remote-protocol-v3.md).
        #[serde(default)]
        participant_id: Option<u64>,
        /// Effective terminal-image subset for this connection. Missing from an
        /// older local server means unsupported.
        #[serde(default)]
        terminal_images: TerminalImageCapabilities,
        /// Server support for the additive Beads issue-detail messages.
        /// Missing from an older local server means the board remains read-only.
        #[serde(default)]
        beads_detail: bool,
        /// Server support for typed Beads issue writes. This stays independent
        /// from detail reads because bd 1.1.0 cannot enforce write guards.
        #[serde(default)]
        beads_write: bool,
        /// Server support for the additive epic-graph request behind the Flow
        /// view. Independent from detail reads and writes: a server may serve
        /// cards without serving graphs. Missing from an older local server
        /// means the client never leaves the Lanes rendering.
        #[serde(default)]
        beads_flow: bool,
        /// Structured Pi provider support. Missing means the client must keep
        /// using legacy [`ShellTool::Pi`] metadata.
        #[serde(default)]
        pi_provider: bool,
        /// Agent control-surface protocol support negotiated with the client.
        /// Missing from older servers means unsupported.
        #[serde(default)]
        agent_api: bool,
        /// Workspace-transfer protocol support negotiated with the client.
        /// Missing from older servers means unsupported.
        #[serde(default)]
        workspace_transfer: bool,
        /// Workspace-move protocol support negotiated with the client.
        /// Missing from older servers means unsupported.
        #[serde(default)]
        workspace_move: bool,
        /// Tab-transfer protocol support negotiated with the client. Missing
        /// from older servers means unsupported.
        #[serde(default)]
        tab_transfer: bool,
        /// Set only while the server runs on its fail-closed config fallback
        /// because `config.toml` could not be applied: one sanitized line
        /// saying why, for the client to show. Absent from a server running
        /// the user's config, on remote connections and from an older server.
        /// A `Welcome` that lacks it is also what tells a reconnecting client
        /// the fallback has ended.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        config_fallback: Option<String>,
        /// The server's [`LOCAL_PROTOCOL_GENERATION`]. Absent from a server
        /// built before the field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        protocol_generation: Option<u32>,
    },
    /// One bounded live terminal-image record at an output boundary.
    TerminalImageLive {
        session_id: SessionId,
        message: TerminalImageLiveMessage,
    },
    /// One bounded generation-tagged image replay record.
    TerminalImageReplay {
        session_id: SessionId,
        message: TerminalImageReplayMessage,
    },
    /// Typed refusal for an incapable viewer of an image-enabled session.
    TerminalImageCapabilityMismatch {
        session_id: SessionId,
        mismatch: TerminalImageCapabilityMismatch,
    },
    /// Confirms that the server permanently removed a window and its sessions.
    WindowClosed {
        window_id: WindowId,
    },
    /// List of windows known to the server and whether they are connected.
    WindowList {
        windows: Vec<WindowInfo>,
    },
    /// Request for a connected client window to execute an automation action.
    RunAction {
        action: AutomationAction,
    },
    /// Correlated automation request originating from the agent API.
    RunActionCorrelated {
        correlation_id: u64,
        action: AutomationAction,
    },
    /// Confirms that a requested automation action was routed to a target window.
    ActionDispatched {
        window_id: WindowId,
    },
    /// Confirms an opt-in agent request before it may wait for consent or action completion.
    AgentRequestAccepted {
        request_id: u64,
    },
    /// Reply to a one-shot agent control-surface request.
    AgentResponse(AgentResponse),
    /// Prompt a capable client to approve an agent capability request.
    AgentPromptRequest {
        prompt_id: PromptId,
        agent_label: String,
        capability: AgentCapability,
        target: String,
        /// Display-only origin and target context, absent from an older server.
        #[serde(default)]
        context: AgentPromptContext,
    },
    /// Withdraw a capability prompt that can no longer be answered, so a parked
    /// or displayed consent dialog closes instead of waiting forever. Clients
    /// ignore a prompt id they never showed.
    AgentPromptDismiss {
        prompt_id: PromptId,
    },
    /// Shows agent activity for a session to capable participants.
    AgentActivity {
        session_id: SessionId,
        active: bool,
    },
    /// Server requests this client to save state and close gracefully.
    /// Sent in response to a client's `QuitAll`, including the sender.
    QuitRequested,
    /// A newer version is available for download.
    UpdateAvailable {
        version: String,
        release_url: String,
    },
    /// Progress update during download/install.
    UpdateProgress {
        state: UpdateProgressState,
    },
    /// Result of a manual `CheckForUpdates` request, sent back over the
    /// requesting connection. When an update is available the server also
    /// broadcasts the usual `UpdateAvailable` to every connected client.
    UpdateCheckResult {
        state: UpdateCheckResultState,
    },
    /// Result of a `ListReleases` request, sent back over the requesting
    /// connection. Mirrors the shape of `UpdateCheckResult`: a single struct
    /// variant that wraps the result-state enum so the wire format follows
    /// the existing pattern.
    ReleaseList {
        state: ReleaseListResultState,
    },
    /// A shell prompt-mark event from OSC 133.
    PromptMark {
        session_id: SessionId,
        kind: PromptMarkKind,
        /// Whether the shell requested click-to-move (OSC 133;A with `click_events=1`).
        click_events: bool,
        /// Exit code from the previous command (only for `CommandEnd` / D mark).
        exit_code: Option<i32>,
    },
    /// The server trimmed AI-added redraw history after suppressing ED 3.
    /// The client should shrink its scrollback to `history_rows` before
    /// applying subsequent PTY bytes so committed transcript history stays intact
    /// without accumulating duplicate full-screen redraw frames.
    TrimScrollback {
        session_id: SessionId,
        history_rows: u32,
    },
    /// Legacy bottom-snap frame retained for named `MessagePack` compatibility.
    /// Clients preserve a nonzero `display_offset` so an old server cannot
    /// override a viewport the user is reading.
    ScrollBottom {
        session_id: SessionId,
    },
    /// Reply to `ClientMessage::EnvPreflight`. `ok = true` ⇒ the OS secret
    /// store is reachable and usable for our identifier; the settings layer
    /// commits the toggle. `ok = false` ⇒ `error` carries the actionable
    /// reason for the UI.
    EnvPreflightResult {
        ok: bool,
        #[serde(default)]
        error: Option<PreflightError>,
    },
    /// Per-session runtime status for env-capture. Sent on transitions only,
    /// not periodically. Drives the status-bar warning glyph in the client.
    EnvStatus {
        session_id: SessionId,
        state: EnvStatusState,
    },
    /// Spec 010: server requests user confirmation for an OSC 52 read or write
    /// originating from `session_id`. The client renders a clipboard prompt
    /// dialog and replies with `ClientMessage::ClipboardPromptResponse`
    /// carrying the same `request_id`. `preview` carries a head-and-tail
    /// truncated write payload preview per FR-006; always `None` for reads.
    ClipboardPromptRequest {
        session_id: SessionId,
        request_id: PromptId,
        op: ClipboardOp,
        selection: ClipboardSelection,
        #[serde(default)]
        preview: Option<String>,
    },
    /// Spec 010: server forwards an allowed OSC 52 write to the client's host
    /// clipboard bridge. No reply expected (OSC 52 has no write-ack).
    ClipboardBridgeWrite {
        session_id: SessionId,
        selection: ClipboardSelection,
        payload: String,
    },
    /// Spec 010: server requests the client to read the host clipboard for an
    /// allowed OSC 52 read. The client replies with
    /// `ClientMessage::ClipboardBridgeReadReply` carrying the matching
    /// `request_id`.
    ClipboardBridgeReadRequest {
        session_id: SessionId,
        request_id: PromptId,
        selection: ClipboardSelection,
    },
    /// Feature 013: sent to a client whose window was claimed by another
    /// controller. The displaced client stops sending input for that window,
    /// freezes and dims its last frame under a banner naming the new
    /// controller, and offers one-action reclaim.
    WindowTakenOver {
        /// New controller's device name (or "this machine" for a local reclaim).
        device_name: String,
        /// Written empty for clients that still require it.
        #[serde(default)]
        login_name: LegacyLogin,
    },
    /// Feature 013 best-effort final frame before the server closes a remote
    /// connection for a policy reason (v1: remote access disabled). The close
    /// follows regardless of whether this frame is delivered.
    RemoteDisconnect {
        reason: LanRefusal,
    },
    /// Feature 013 reply to [`ClientMessage::ListRemotePeers`] — the machines
    /// on this one's tailnet for the connect picker. Local socket only.
    RemotePeerList {
        peers: Vec<RemotePeerInfo>,
    },
    /// Feature 013 reply to [`ClientMessage::GetRemoteEnv`] — this machine's
    /// remote environment for the Settings → Remote section (FR-015).
    /// `tailscale_detected` is `false` when the `LocalAPI` could not be reached
    /// at all, which drives the passive "Tailscale not detected" notice; any
    /// `LocalAPI` error fails closed to it. Local socket only.
    RemoteEnv {
        tailscale_detected: bool,
    },
    /// Owning → connecting notice that the connection is held
    /// pending device approval on the owning machine. MUST be sent before any
    /// window data so the connecting client can show a "waiting for approval on
    /// <peer>" state (FR-014, US2.5). No window or session data flows until a
    /// [`ServerMessage::LanApprovalResult`] with `approved = true`
    /// (contracts/lan-protocol.md). No fields.
    LanApprovalPending,
    /// Feature 014: owning → connecting terminal outcome of the LAN approval
    /// gate. `approved = true` means proceed to `Hello`; `approved = false` means
    /// refused, with `refusal` naming the typed [`LanRefusal`] reason (present
    /// iff `!approved`). On refusal the server closes the connection after this
    /// frame (contracts/lan-protocol.md).
    LanApprovalResult {
        approved: bool,
        /// Present iff `!approved`; names the typed refusal reason.
        #[serde(default)]
        refusal: Option<LanRefusal>,
        /// Present for [`LanRefusal::IncompatibleVersion`]: both versions and
        /// which side to update, so the refusal is more than "incompatible".
        #[serde(default)]
        version_mismatch: Option<RemoteProtocolMismatch>,
    },
    /// Feature 014: owning server → its OWN local client — an unknown LAN device
    /// has completed the mutual-TLS handshake and is pending the user's approval.
    /// Carries the peer's advertised name, identity fingerprint words, and the
    /// trusted network it arrived on for the approval prompt; `name_collision` is
    /// an informational hint (never a trust key) that an already-trusted device
    /// shares this advertised name. Answered with
    /// [`ClientMessage::LanApprovalDecision`] carrying the same `request_id`.
    /// Local socket only — never sent over a remote transport.
    LanApprovalRequest {
        /// Correlates this push with the [`ClientMessage::LanApprovalDecision`].
        request_id: u64,
        /// Requesting device's advertised name (display only).
        device_name: String,
        /// The peer's identity fingerprint words (research D8).
        fingerprint_words: String,
        /// The trusted network the request arrived on.
        network_label: String,
        /// `true` when an already-trusted device shares this advertised name
        /// (informational hint only).
        name_collision: bool,
    },
    /// Owning server → its own local clients: the approval `request_id` no
    /// longer needs an answer, because another window answered it or its hold
    /// timed out. Every window shown the [`ServerMessage::LanApprovalRequest`]
    /// drops its prompt without sending a decision. Local socket only, and only
    /// to clients that advertised `Hello.lan_approval_dismiss`.
    LanApprovalDismiss {
        /// The request the prompt was raised for.
        request_id: u64,
    },
    /// Feature 014 reply to [`ClientMessage::ListLanPeers`] — LAN peers discovered
    /// via mDNS on the current network, for the connect picker. Local socket only.
    LanPeerList {
        peers: Vec<LanPeerInfo>,
    },
    /// Feature 014 reply to [`ClientMessage::ListTrustedDevices`] — this machine's
    /// approved LAN devices for the Settings "Local network" section. Local
    /// socket only.
    TrustedDeviceList {
        devices: Vec<TrustedDeviceInfo>,
    },
    /// Feature 014 reply to [`ClientMessage::ListTrustedNetworks`] — the user's
    /// trusted networks and whether the current network is one of them
    /// (`current_trusted` drives the active/dormant status line, UX-004). Local
    /// socket only.
    TrustedNetworkList {
        networks: Vec<TrustedNetworkInfo>,
        current_trusted: bool,
    },
    /// Feature 014 reply to [`ClientMessage::GetLanEnv`] — this machine's own LAN
    /// environment for the Settings "Local network" section. `device_id_hex`
    /// (lowercase hex of `device_id = SHA-256(SPKI)`) and `fingerprint_words`
    /// are this machine's OWN identity, both absent until the identity has been
    /// generated (first LAN enable). `current_network_addable` is `true` when the
    /// network the machine is currently on can be fingerprinted as a trusted
    /// network (non-zero gateway MAC, physical LAN, not VPN-only); when `false`,
    /// `current_network_reason` carries the short note for the disabled "Add
    /// current network" control. Any local error fails closed to identity `None`
    /// with `current_network_addable = false`. Local socket only.
    LanEnv {
        #[serde(default)]
        device_id_hex: Option<String>,
        #[serde(default)]
        fingerprint_words: Option<String>,
        current_network_addable: bool,
        #[serde(default)]
        current_network_reason: Option<String>,
    },
    /// Feature 014 (LAN dial-identity fix) reply to
    /// [`ClientMessage::GetLanDialIdentity`] — this machine's OWN device identity
    /// for a co-located connecting `scribe-client` to build its mutual-TLS dialer
    /// without touching the OS keyring. `available` is `true` only when the server
    /// resolved (minting on first use, like the owning side) a usable identity; in
    /// that case `cert_der` is the public certificate DER and `private_key_pkcs8_der`
    /// is the sealed `PKCS#8` private-key DER. On any keyring/state-dir error
    /// `available` is `false` and both byte fields are empty, so the client fails
    /// closed and never dials without an identity. `private_key_pkcs8_der` is PRIVATE
    /// key material: this message is local-socket only (never crosses a remote
    /// transport) and is never logged.
    LanDialIdentity {
        available: bool,
        cert_der: Vec<u8>,
        private_key_pkcs8_der: Vec<u8>,
    },
    /// Feature 015: full-state roster broadcast to every participant of a shared
    /// window on every join, leave, control transfer, ejection, and mode change
    /// (FR-008, D8). Never a delta — always the complete current roster
    /// (contracts/remote-protocol-v3.md). Additive v3 message.
    ShareRoster {
        window_id: WindowId,
        /// The complete current participant list.
        participants: Vec<ParticipantInfo>,
        /// The window's active sharing mode.
        mode: SharingMode,
    },
    /// Feature 015: sent to every remote participant of a share when the owning
    /// machine closes the window/session or flips to `SingleController`
    /// (FR-017). For a `SingleController` flip, remote participants also receive
    /// the legacy [`ServerMessage::WindowTakenOver`] for the frozen displaced UI;
    /// `ShareEnded` is the mode-neutral roster/notice signal. Additive v3
    /// message.
    ShareEnded {
        window_id: WindowId,
        reason: ShareEndReason,
    },
    /// To a mirror stream: render frames for `session_id` at `size`, or stop
    /// when `size` is zero. Replaces any earlier viewport.
    MirrorViewport {
        session_id: SessionId,
        size: TerminalSize,
    },
    /// To a mirror stream: scroll its viewport by `delta` rows.
    MirrorScroll {
        session_id: SessionId,
        delta: i32,
    },
    /// To the window mirroring `session_id`: whether a mirror stream is
    /// serving its viewport. `false` returns the mirror to its own rendering.
    MirrorFeed {
        session_id: SessionId,
        available: bool,
    },
    /// To the window mirroring `session_id`: one frame from its stream, the
    /// ANSI bytes for a `size` grid.
    MirrorOutput {
        session_id: SessionId,
        size: TerminalSize,
        data: Vec<u8>,
    },
}

/// Feature 015: why a shared window's session ended for its remote participants
/// (contracts/remote-protocol-v3.md, [`ServerMessage::ShareEnded`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShareEndReason {
    /// The owning machine closed the window.
    OwnerClosed,
    /// The shared session itself closed.
    WindowClosed,
    /// The owner flipped the sharing mode to `SingleController`, ending the
    /// share for all remote participants.
    ModeChangedToSingleController,
}

// ── Shared types ─────────────────────────────────────────────────

/// Shell prompt-mark variant from OSC 133.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PromptMarkKind {
    /// OSC 133;A — prompt start.
    PromptStart,
    /// OSC 133;B — prompt end / command start.
    PromptEnd,
    /// OSC 133;C — command start (after prompt).
    CommandStart,
    /// OSC 133;D — command end (with optional exit code).
    CommandEnd,
}

/// Per-workspace metadata carried in `SessionList` responses.
///
/// Replaces the per-session `WorkspaceInfo` fan-out that used to follow every
/// `AttachSessions` reply. Clients apply one entry per workspace up front so
/// the attach pipeline can ship session replays in parallel without waiting
/// for redundant metadata messages.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceListEntry {
    pub workspace_id: WorkspaceId,
    pub name: Option<String>,
    /// Hex color string (e.g. "#a78bfa") from the rotating accent palette.
    pub accent_color: String,
    /// Direction of the split that created this workspace. `None` for the
    /// initial (unsplit) workspace.
    pub split_direction: Option<LayoutDirection>,
    /// Absolute path to the project directory (root + first CWD component).
    #[serde(default)]
    pub project_root: Option<PathBuf>,
}

/// Prompt-bar history the server retains for a session, so a client that
/// attaches later can paint the bar immediately instead of waiting for the
/// next `PromptReceived` hook.
///
/// Mirrors the client's `PromptBarData` minus its purely local `dismissed`
/// flag. Instants travel as Unix-epoch seconds rather than `SystemTime`,
/// matching how the restore snapshot already persists them.
/// Every field carries `#[serde(default)]` so the record can be `#[serde(flatten)]`ed
/// into the client's persisted launch record, where snapshots written before a
/// field existed still have to load.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPromptState {
    /// Number of prompts submitted in the current conversation.
    #[serde(default)]
    pub prompt_count: u32,
    /// Text of the first prompt in the conversation.
    #[serde(default)]
    pub first_prompt: Option<String>,
    /// Text of the most recent prompt.
    #[serde(default)]
    pub latest_prompt: Option<String>,
    /// When the latest prompt was submitted (the bar's timer origin).
    #[serde(default)]
    pub latest_prompt_at: Option<u64>,
    /// When the AI last finished, freezing the bar's elapsed timer. Stamped
    /// on the first state edge that leaves `Processing`, so a reattaching
    /// client reads back the frozen figure rather than a timer that starts
    /// running again from the original prompt instant.
    #[serde(default)]
    pub latest_prompt_finished_at: Option<u64>,
}

impl SessionPromptState {
    /// Fold one submitted prompt onto the retained history: the first prompt is
    /// latched once, the latest one is replaced, and the elapsed timer restarts.
    ///
    /// Shared by the server's `PromptReceived` handler and the client's
    /// `AiChrome`, so a bar painted from a `SessionList` is the same bar the
    /// live hook path would have built.
    pub fn record_prompt(&mut self, text: &str, at: SystemTime) {
        self.prompt_count = self.prompt_count.saturating_add(1);
        if self.first_prompt.is_none() {
            self.first_prompt = Some(text.to_owned());
        }
        self.latest_prompt = Some(text.to_owned());
        self.latest_prompt_at = epoch_secs(at);
        self.latest_prompt_finished_at = None;
    }

    /// Freeze or resume the elapsed prompt timer for one AI state edge.
    ///
    /// Leaving `Processing` stamps the instant the timer freezes at, so the
    /// figure reads prompt-to-finish rather than wall-clock-since-prompt; a
    /// return to `Processing` clears the stamp and the timer ticks again. A
    /// background wait counts as work: the run resumes when the task finishes,
    /// and freezing through the wait would only make the figure jump then. The
    /// stamp is taken once per run rather than on every non-`Processing` edge,
    /// because an idle provider keeps emitting them and each one would push a
    /// frozen value forward.
    pub fn note_prompt_progress(&mut self, state: &AiState, at: SystemTime) {
        if matches!(state, AiState::Processing | AiState::WaitingForBackground) {
            self.latest_prompt_finished_at = None;
        } else if self.latest_prompt_finished_at.is_none() {
            self.latest_prompt_finished_at = epoch_secs(at);
        }
    }
}

/// Unix-epoch seconds for a wall-clock instant — the wire and on-disk form both
/// prompt timestamps travel in.
///
/// A clock set before 1970 encodes as no timestamp at all, which is exactly how
/// a record written before the field existed reads back.
#[must_use]
pub fn epoch_secs(at: SystemTime) -> Option<u64> {
    at.duration_since(SystemTime::UNIX_EPOCH).ok().map(|since| since.as_secs())
}

/// Inverse of [`epoch_secs`], used wherever a stored stamp is compared against
/// a live `SystemTime`.
#[must_use]
pub fn from_epoch_secs(secs: Option<u64>) -> Option<SystemTime> {
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs?))
}

/// Summary of a live session, sent in `SessionList` responses.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    pub session_id: SessionId,
    pub workspace_id: WorkspaceId,
    /// Stable launch/environment-envelope identity for local client restore.
    /// Omitted for remote clients and payloads from older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_id: Option<String>,
    /// Basename of the session shell or command entrypoint.
    pub shell_name: String,
    /// Last-known terminal title (from OSC 0/2). `None` before first title event.
    pub title: Option<String>,
    /// Last-known icon/tab title (from OSC 0/1). `None` before first title event.
    #[serde(default)]
    pub icon_title: Option<String>,
    /// Last-known shell/session context (remote host, tmux session).
    #[serde(default)]
    pub context: Option<SessionContext>,
    /// Last-known provider task label. `None` when the session is not showing one.
    #[serde(default)]
    pub task_label: Option<String>,
    /// Legacy Codex task label field retained for backward compatibility.
    #[serde(default)]
    pub codex_task_label: Option<String>,
    /// Last-known working directory (from OSC 7). `None` before first CWD event.
    pub cwd: Option<PathBuf>,
    /// Current git branch detected for `cwd`. `None` when not in a git repo or
    /// when `cwd` is unset. Populated once by the server in `SessionList` so
    /// clients avoid re-deriving it from the CWD on every reattach.
    #[serde(default)]
    pub git_branch: Option<String>,
    /// Last-known AI process state (from OSC 1337). `None` when no AI is active.
    #[serde(default)]
    pub ai_state: Option<AiProcessState>,
    /// Last-known AI provider for the session even when there is no active
    /// visible AI state. Used to preserve provider-aware client behavior on
    /// reconnect after an attention state was dismissed locally.
    #[serde(default)]
    pub ai_provider_hint: Option<AiProvider>,
    /// Launch-only shell tool retained so warm reattach preserves cold-restart
    /// identity. AI metadata remains authoritative when both are present.
    #[serde(default)]
    pub shell_tool: Option<ShellTool>,
    /// Prompt history retained for the session. `None` when the session has
    /// submitted no prompt, and absent entirely on payloads from servers that
    /// predate the field.
    #[serde(default)]
    pub prompt_state: Option<SessionPromptState>,
    /// Original typed AI launch. Absent metadata from old peers is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_launch_origin: Option<bool>,
    /// The command that brings the session's program back (OSC 7577), if it
    /// reported one. Absent on payloads from servers that predate the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_program: Option<ResumeProgram>,
}

impl SessionInfo {
    /// Replace structured Pi metadata with the legacy shell-tool shape when the
    /// receiving local peer did not advertise Pi provider support.
    pub fn make_pi_provider_compatible(&mut self, pi_provider: bool) {
        if pi_provider
            || (self.ai_state.as_ref().map(|state| state.provider) != Some(AiProvider::Pi)
                && self.ai_provider_hint != Some(AiProvider::Pi))
        {
            return;
        }
        self.ai_state = None;
        self.ai_provider_hint = None;
        self.shell_tool = Some(ShellTool::Pi);
        self.task_label = None;
        self.codex_task_label = None;
        self.prompt_state = None;
    }

    /// Report a background wait as `Processing` for a peer that cannot decode
    /// it, as [`AiState::make_background_wait_compatible`] does.
    pub fn make_background_wait_compatible(&mut self) {
        if let Some(ai_state) = &mut self.ai_state {
            ai_state.state.make_background_wait_compatible();
        }
    }
}

/// Every [`ServerMessage`] that carries no [`AiProvider`] and no [`AiState`]
/// for a `Hello` capability to govern, as one pattern.
///
/// [`ServerMessage::carries_ai_metadata`] and the downgrades behind it match
/// on this in place of a wildcard arm. A new variant therefore does not
/// compile until it is either listed here or given an arm there, and a
/// variant that starts to carry AI metadata has to be taken off this list.
macro_rules! server_frames_without_ai_metadata {
    () => {
        ServerMessage::SessionControls { .. }
            | ServerMessage::PtyOutput { .. }
            | ServerMessage::ScreenSnapshot { .. }
            | ServerMessage::SessionReplay { .. }
            | ServerMessage::AiStateCleared { .. }
            | ServerMessage::CwdChanged { .. }
            | ServerMessage::ResumeProgramChanged { .. }
            | ServerMessage::SessionContextChanged { .. }
            | ServerMessage::TitleChanged { .. }
            | ServerMessage::IconTitleChanged { .. }
            | ServerMessage::CodexTaskLabelChanged { .. }
            | ServerMessage::CodexTaskLabelCleared { .. }
            | ServerMessage::WorkspaceNamed { .. }
            | ServerMessage::CiRunState { .. }
            | ServerMessage::CiRunDetails { .. }
            | ServerMessage::SessionCreated { .. }
            | ServerMessage::SessionExited { .. }
            | ServerMessage::Bell { .. }
            | ServerMessage::Error { .. }
            | ServerMessage::GitBranch { .. }
            | ServerMessage::WorkspaceInfo { .. }
            | ServerMessage::BeadsBoard { .. }
            | ServerMessage::BeadsIssueDetail { .. }
            | ServerMessage::BeadsEpicGraph { .. }
            | ServerMessage::IssueFocused { .. }
            | ServerMessage::BeadsIssueWriteResult { .. }
            | ServerMessage::WorkspaceTransferResult { .. }
            | ServerMessage::WorkspaceMoveResult { .. }
            | ServerMessage::SearchResults { .. }
            | ServerMessage::Welcome { .. }
            | ServerMessage::TerminalImageLive { .. }
            | ServerMessage::TerminalImageReplay { .. }
            | ServerMessage::TerminalImageCapabilityMismatch { .. }
            | ServerMessage::WindowClosed { .. }
            | ServerMessage::WindowList { .. }
            | ServerMessage::RunAction { .. }
            | ServerMessage::RunActionCorrelated { .. }
            | ServerMessage::ActionDispatched { .. }
            | ServerMessage::AgentRequestAccepted { .. }
            // Its snapshot carries session states of its own. They are downgraded
            // where the reply is built, by the request's flag and not by a `Hello`
            // capability: see `AgentResponse::make_background_wait_compatible`.
            | ServerMessage::AgentResponse(_)
            | ServerMessage::AgentPromptRequest { .. }
            | ServerMessage::AgentPromptDismiss { .. }
            | ServerMessage::AgentActivity { .. }
            | ServerMessage::QuitRequested
            | ServerMessage::UpdateAvailable { .. }
            | ServerMessage::UpdateProgress { .. }
            | ServerMessage::UpdateCheckResult { .. }
            | ServerMessage::ReleaseList { .. }
            | ServerMessage::PromptMark { .. }
            | ServerMessage::TrimScrollback { .. }
            | ServerMessage::ScrollBottom { .. }
            | ServerMessage::EnvPreflightResult { .. }
            | ServerMessage::EnvStatus { .. }
            | ServerMessage::ClipboardPromptRequest { .. }
            | ServerMessage::ClipboardBridgeWrite { .. }
            | ServerMessage::ClipboardBridgeReadRequest { .. }
            | ServerMessage::WindowTakenOver { .. }
            | ServerMessage::RemoteDisconnect { .. }
            | ServerMessage::RemotePeerList { .. }
            | ServerMessage::RemoteEnv { .. }
            | ServerMessage::LanApprovalPending
            | ServerMessage::LanApprovalResult { .. }
            | ServerMessage::LanApprovalRequest { .. }
            | ServerMessage::LanApprovalDismiss { .. }
            | ServerMessage::LanPeerList { .. }
            | ServerMessage::TrustedDeviceList { .. }
            | ServerMessage::TrustedNetworkList { .. }
            | ServerMessage::LanEnv { .. }
            | ServerMessage::LanDialIdentity { .. }
            | ServerMessage::ShareRoster { .. }
            | ServerMessage::ShareEnded { .. }
            | ServerMessage::MirrorViewport { .. }
            | ServerMessage::MirrorScroll { .. }
            | ServerMessage::MirrorFeed { .. }
            | ServerMessage::MirrorOutput { .. }
    };
}

/// The AI values one [`ServerMessage`] carries, for the downgrades to edit.
enum AiMetadataMut<'a> {
    /// Nothing a `Hello` AI capability governs.
    None,
    /// A provider tag on a frame that means nothing without it.
    Provider(AiProvider),
    /// One session's AI state.
    State(&'a mut AiProcessState),
    /// Session rows, each with its own AI state and provider hint.
    Sessions(&'a mut [SessionInfo]),
}

impl ServerMessage {
    /// A [`ServerMessage::Welcome`] for `window_id` that advertises nothing:
    /// no other windows, no participant, and every capability at the value a
    /// missing key decodes to, so it is what a server older than every
    /// capability sends.
    ///
    /// For harnesses and tests, as [`ClientMessage::bare_hello`] is. The
    /// server's own `Welcome` and the golden wire fixture name every field.
    #[must_use]
    pub fn bare_welcome(window_id: WindowId) -> Self {
        Self::Welcome {
            window_id,
            session_controls: false,
            other_windows: Vec::new(),
            clipboard_gating: false,
            participant_id: None,
            terminal_images: TerminalImageCapabilities::default(),
            beads_detail: false,
            beads_write: false,
            beads_flow: false,
            pi_provider: false,
            agent_api: false,
            workspace_transfer: false,
            workspace_move: false,
            tab_transfer: false,
            config_fallback: None,
            protocol_generation: None,
        }
    }

    /// Whether this frame can carry an [`AiProvider`] or [`AiState`] that a
    /// peer has to have advertised support for. A sender checks it before it
    /// copies a frame to downgrade it.
    #[must_use]
    pub const fn carries_ai_metadata(&self) -> bool {
        match self {
            ServerMessage::AiStateChanged { .. }
            | ServerMessage::TaskLabelChanged { .. }
            | ServerMessage::TaskLabelCleared { .. }
            | ServerMessage::PromptReceived { .. }
            | ServerMessage::SessionList { .. } => true,
            server_frames_without_ai_metadata!() => false,
        }
    }

    /// The one place that says where a frame keeps its AI values. Both
    /// downgrades below read it, so neither restates the variants.
    fn ai_metadata_mut(&mut self) -> AiMetadataMut<'_> {
        match self {
            ServerMessage::AiStateChanged { ai_state, .. } => AiMetadataMut::State(ai_state),
            ServerMessage::TaskLabelChanged { provider, .. }
            | ServerMessage::TaskLabelCleared { provider, .. }
            | ServerMessage::PromptReceived { provider, .. } => AiMetadataMut::Provider(*provider),
            ServerMessage::SessionList { sessions, .. } => AiMetadataMut::Sessions(sessions),
            server_frames_without_ai_metadata!() => AiMetadataMut::None,
        }
    }

    /// Downgrade this frame for a peer that cannot deserialize
    /// [`AiProvider::Pi`]. Returns `false` when the frame must be withheld.
    pub fn make_pi_provider_compatible(&mut self, pi_provider: bool) -> bool {
        if pi_provider {
            return true;
        }
        match self.ai_metadata_mut() {
            AiMetadataMut::None => true,
            AiMetadataMut::Provider(provider) => provider != AiProvider::Pi,
            AiMetadataMut::State(ai_state) => ai_state.provider != AiProvider::Pi,
            AiMetadataMut::Sessions(sessions) => {
                for session in sessions {
                    session.make_pi_provider_compatible(false);
                }
                true
            }
        }
    }

    /// Report [`AiState::WaitingForBackground`] as `Processing` for a peer that
    /// did not advertise `Hello.ai_background_wait` and cannot decode it. Work
    /// is still underway, and `Processing` never raises a notification.
    pub fn make_background_wait_compatible(&mut self) {
        match self.ai_metadata_mut() {
            // A provider tag carries no state.
            AiMetadataMut::None | AiMetadataMut::Provider(_) => {}
            AiMetadataMut::State(ai_state) => ai_state.state.make_background_wait_compatible(),
            AiMetadataMut::Sessions(sessions) => {
                for session in sessions {
                    session.make_background_wait_compatible();
                }
            }
        }
    }
}

/// A single search match location in the terminal grid.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchMatch {
    pub row: i32,
    pub col_start: u16,
    pub col_end: u16,
}

/// Outcome of a manual update check requested via `CheckForUpdates`.
///
/// Mirrors what the periodic checker logs internally but is shaped for direct
/// user-facing feedback (e.g. "Up to date", "v1.2.3 available", "Check failed").
/// `UpdateAvailable` here always follows a fresh broadcast of the same version,
/// even when the version was previously dismissed — manual checks override
/// dismissal so the user always sees the up-to-date state of the world.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum UpdateCheckResultState {
    /// The current build is the latest released version on the active channel.
    NoUpdate,
    /// A newer version is available; the same data was also broadcast as
    /// `ServerMessage::UpdateAvailable` to every connected client.
    UpdateAvailable { version: String, release_url: String },
    /// The check failed (network error, GitHub API failure, etc.).
    Failed { reason: String },
}

/// One published Scribe release, in the post-render shape the settings webview
/// can display directly.
///
/// Built on the server side from a GitHub releases response: `tag_name` becomes
/// `version` (with the leading `v` stripped, mirroring the existing updater
/// convention), and the markdown `body` is run through `pulldown-cmark` and
/// `ammonia::clean` to produce the sanitized `body_html`. The settings binary
/// receives `Release` values verbatim and renders them as static HTML.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Release {
    /// `tag_name` from GitHub with the leading `v` stripped (e.g. "0.4.2").
    pub version: String,
    /// Optional human title from GitHub's `name` field. May equal `version`.
    pub name: Option<String>,
    /// ISO-8601 timestamp from GitHub's `published_at`, kept verbatim.
    pub published_at: String,
    /// Sanitized HTML, ready to be assigned to `innerHTML` in the webview.
    pub body_html: String,
    /// `true` when GitHub marks the release as a pre-release.
    pub prerelease: bool,
    /// Canonical GitHub URL for the "View on GitHub" panel-header link.
    pub html_url: String,
}

/// Outcome of a `ListReleases` request, parallel in structure to
/// [`UpdateCheckResultState`].
///
/// The `Stale` variant carries the cached release vector alongside a reason
/// string so the panel can render the cached data with a "may be stale"
/// indicator instead of dropping back to a pure error state — see FR-013 in
/// the feature spec.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ReleaseListResultState {
    /// Cache was within TTL, or the synchronous on-demand fetch just succeeded.
    Fresh { releases: Vec<Release> },
    /// Cache existed but was past TTL; a background refresh either failed or
    /// has not completed. The webview renders `releases` plus a stale banner
    /// citing `reason`.
    Stale { releases: Vec<Release>, reason: String },
    /// No cache exists and the on-demand fetch failed.
    Failed { reason: String },
}

/// Progress state for an in-flight update.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum UpdateProgressState {
    /// Downloading the update package.
    Downloading,
    /// Verifying the cryptographic signature.
    Verifying,
    /// Installing the update package.
    Installing,
    /// Installation completed successfully. Client should restart (macOS) or
    /// sessions will hot-reload automatically (Linux).
    Completed { version: String },
    /// Installation succeeded but the automatic restart failed; the user must
    /// restart manually to apply the update.
    CompletedRestartRequired { version: String },
    /// An error occurred during the update process.
    Failed { reason: String },
}

/// Reason the env-persistence preflight failed. Reported back to the settings
/// UI inside `ServerMessage::EnvPreflightResult` so the toggle can surface an
/// actionable message instead of committing a setting the keystore can't back.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PreflightError {
    /// macOS: login keychain is locked.
    KeychainLocked,
    /// Linux: D-Bus session bus or Secret Service not available.
    SecretServiceUnavailable,
    /// Either platform: keystore access denied for our identifier.
    KeystoreAccessDenied,
    /// Any other underlying error; `reason` is for diagnostics.
    ///
    /// A struct variant, not a newtype: `#[serde(tag = "type")]` is internal
    /// tagging, and a newtype variant wrapping a `String` cannot be serialized
    /// under it at all — every `EnvPreflightResult` carrying this variant failed
    /// to encode and was dropped before it reached the client.
    Unknown { reason: String },
}

/// Runtime state of env-capture for a single session, carried in
/// `ServerMessage::EnvStatus`. Sent only on transitions so the client can
/// drive its status-bar warning glyph without polling.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EnvStatusState {
    /// Env capture is healthy.
    Active,
    /// Keystore became unavailable; persistence has stopped. The on-disk
    /// envelope (if any) is untouched. No plaintext fallback.
    Degraded { reason: String },
}
