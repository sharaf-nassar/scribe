//! Session-scoped observation messages. No legacy window or host-admin commands.

use serde::{Deserialize, Serialize};

use crate::frame::Frame;

/// Exactly one request is processed at a time per authenticated connection.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    List {
        request_id: u64,
    },
    Attach {
        request_id: u64,
        session_id: String,
    },
    Read {
        request_id: u64,
        attachment_id: String,
        history_offset: u32,
        /// Client renders canonical images; otherwise image-bearing views refuse.
        #[serde(default)]
        images: bool,
    },
    /// One bounded slice of canonical RGBA for a definition the frame described.
    Pixels {
        request_id: u64,
        attachment_id: String,
        revision: u64,
        image_id: u64,
        generation: u64,
        offset: u64,
        length: u32,
    },
    Detach {
        request_id: u64,
        attachment_id: String,
    },
    Ping {
        request_id: u64,
    },
    Claim {
        request_id: u64,
        attachment_id: String,
    },
    Release {
        request_id: u64,
        attachment_id: String,
        epoch: u64,
    },
    /// `epoch` names the lease this connection holds, or is zero on a host
    /// that shares the session and grants no lease.
    Input {
        request_id: u64,
        attachment_id: String,
        epoch: u64,
        sequence: u64,
        action: InputAction,
    },
    /// The controller's explicit grid for its one session; ends with its control.
    Resize {
        request_id: u64,
        attachment_id: String,
        epoch: u64,
        columns: u16,
        rows: u16,
    },
    /// How the host's windows are divided into workspaces, tabs and panes.
    /// Sent only to a host whose welcome announced `layout`.
    Layout {
        request_id: u64,
    },
    /// The current screen of up to [`MAX_PREVIEWS`] sessions, without
    /// attaching to any of them. Text only: images are never included.
    Previews {
        request_id: u64,
        session_ids: Vec<String>,
    },
    /// The CI runs and issue-board state of one workspace's project, when
    /// they are not the revision `known`. Asking starts nothing on the host.
    /// Sent only to a host whose welcome announced `project`.
    Project {
        request_id: u64,
        workspace_id: String,
        #[serde(default)]
        known: Option<u64>,
    },
    /// The issues of that project's board, lane by lane, when they are not
    /// the revision `known`. Asking says someone is looking at the board, so
    /// the host reads it again when its copy has aged. Under the same
    /// announcement as [`Request::Project`].
    Board {
        request_id: u64,
        workspace_id: String,
        #[serde(default)]
        known: Option<u64>,
    },
}

/// Most sessions one [`Request::Previews`] may name.
pub const MAX_PREVIEWS: usize = 12;

/// One session's screen for a picker. A session that ended is simply absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preview {
    pub session_id: String,
    pub frame: Frame,
}

impl Request {
    #[must_use]
    pub const fn id(&self) -> u64 {
        match self {
            Self::List { request_id }
            | Self::Attach { request_id, .. }
            | Self::Read { request_id, .. }
            | Self::Pixels { request_id, .. }
            | Self::Detach { request_id, .. }
            | Self::Ping { request_id }
            | Self::Claim { request_id, .. }
            | Self::Release { request_id, .. }
            | Self::Input { request_id, .. }
            | Self::Resize { request_id, .. }
            | Self::Layout { request_id }
            | Self::Previews { request_id, .. }
            | Self::Project { request_id, .. }
            | Self::Board { request_id, .. } => *request_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEntry {
    pub session_id: String,
    pub workspace_id: String,
    pub window_id: Option<String>,
    pub title: String,
    pub cwd: Option<String>,
    pub shell: String,
    pub workspace: Option<String>,
    /// An [`AgentState`] by its name, so that a peer older than a state reads
    /// it as no state it knows.
    pub ai_state: Option<String>,
}

/// What an AI agent in a session is doing, as the session list reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentState {
    IdlePrompt,
    Processing,
    WaitingForInput,
    PermissionPrompt,
    Error,
    WaitingForBackground,
}

impl AgentState {
    pub const ALL: [Self; 6] = [
        Self::IdlePrompt,
        Self::Processing,
        Self::WaitingForInput,
        Self::PermissionPrompt,
        Self::Error,
        Self::WaitingForBackground,
    ];

    /// The name this state travels under. Fixed here, apart from how any
    /// type is spelled in code, because phones already in use match it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::IdlePrompt => "IdlePrompt",
            Self::Processing => "Processing",
            Self::WaitingForInput => "WaitingForInput",
            Self::PermissionPrompt => "PermissionPrompt",
            Self::Error => "Error",
            Self::WaitingForBackground => "WaitingForBackground",
        }
    }

    /// The state a name stands for, or `None` for one this build predates.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.name() == name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    SessionNotFound,
    StaleAttachment,
    InvalidRequest,
    ResourceLimit,
    ImagesUnavailable,
    /// The scene changed; request a new frame before more pixels.
    StaleScene,
    Disabled,
    AccessRevoked,
    InternalError,
    DesktopUpdateRequired,
    ApprovalRequired,
    /// The desktop denied this connection's request, or it lapsed unanswered.
    ApprovalDenied,
    ControlLost,
    InputBusy,
    RepeatedInput,
    NotReady,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InputAction {
    /// Committed IME text, with an optional explicit Enter in the same transaction.
    Text {
        text: String,
        #[serde(default)]
        submit: bool,
    },
    /// One virtual keystroke. Only Pressed is accepted; the server appends a
    /// release when the application's keyboard protocol requests it.
    Key { key: crate::keyboard::KeyInput },
    /// One wheel notch over a zero-based cell. Requires `InputModes.wheel`.
    Wheel { column: u16, row: u16, up: bool },
    /// An explicit paste, bracketed by the host when the application asked for
    /// that. Tabs and line breaks are the only control characters accepted.
    Paste { text: String },
}

/// This connection's relationship to the session's input lease.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlRole {
    /// Observing; `can_claim` says whether a claim may be attempted.
    #[default]
    Observer,
    /// This connection's request-and-grant petition awaits the desktop.
    Pending,
    /// This connection holds the lease named by `epoch`.
    Holder,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlStatus {
    pub holder: Option<String>,
    pub epoch: Option<u64>,
    #[serde(default)]
    pub role: ControlRole,
    pub can_claim: bool,
    pub refusal: Option<Refusal>,
    /// The host shares its sessions: this connection types alongside the
    /// computer with no lease, naming epoch zero. Absent from older hosts.
    #[serde(default)]
    pub shared: bool,
}

impl ControlStatus {
    #[must_use]
    pub fn yours(&self) -> bool {
        self.role == ControlRole::Holder
    }

    /// Whether input from this connection is accepted: it holds the lease, or
    /// the host shares the session.
    #[must_use]
    pub fn can_type(&self) -> bool {
        self.shared || self.yours()
    }

    #[must_use]
    pub fn pending(&self) -> bool {
        self.role == ControlRole::Pending
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputOutcome {
    Written,
    NoBytes,
    Uncertain,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Shutdown {
        reason: Refusal,
    },
    Welcome {
        version: u16,
        connection_id: String,
        /// Whether host acquisition policy permits explicit free claims.
        control_available: bool,
        /// Whether the host answers [`Request::Layout`] and
        /// [`Request::Previews`]. Absent from hosts that predate them.
        #[serde(default)]
        layout: bool,
        /// Whether the host answers [`Request::Project`] and
        /// [`Request::Board`]. Absent from hosts that predate them.
        #[serde(default)]
        project: bool,
    },
    Sessions {
        request_id: u64,
        sessions: Vec<SessionEntry>,
    },
    Attached {
        request_id: u64,
        attachment_id: String,
        session_id: String,
    },
    Frame {
        request_id: u64,
        attachment_id: String,
        frame: Box<Frame>,
        #[serde(default)]
        control: ControlStatus,
    },
    Control {
        request_id: u64,
        control: ControlStatus,
    },
    Input {
        request_id: u64,
        sequence: u64,
        outcome: InputOutcome,
    },
    Detached {
        request_id: u64,
    },
    Resized {
        request_id: u64,
        columns: u16,
        rows: u16,
    },
    Pixels {
        request_id: u64,
        revision: u64,
        image_id: u64,
        generation: u64,
        offset: u64,
        data: crate::terminal_images::BoundedImageBytes,
        final_chunk: bool,
    },
    Pong {
        request_id: u64,
    },
    Layout {
        request_id: u64,
        windows: Vec<crate::layout::Window>,
    },
    Previews {
        request_id: u64,
        previews: Vec<Preview>,
    },
    /// `project` is absent when `revision` is the one the request named.
    Project {
        request_id: u64,
        revision: u64,
        /// Seconds since 1970 on the host, to read a run's times against.
        now_epoch_secs: u64,
        project: Option<crate::project::Project>,
    },
    /// `lanes` are absent when `revision` is the one the request named, and
    /// where the host has no read of a board to show, which is revision zero.
    Board {
        request_id: u64,
        revision: u64,
        lanes: Option<Box<crate::project::Lanes>>,
    },
    Refused {
        request_id: u64,
        reason: Refusal,
    },
}

impl Response {
    #[must_use]
    pub const fn request_id(&self) -> Option<u64> {
        match self {
            Self::Welcome { .. } | Self::Shutdown { .. } => None,
            Self::Sessions { request_id, .. }
            | Self::Attached { request_id, .. }
            | Self::Frame { request_id, .. }
            | Self::Detached { request_id }
            | Self::Resized { request_id, .. }
            | Self::Pixels { request_id, .. }
            | Self::Pong { request_id }
            | Self::Layout { request_id, .. }
            | Self::Previews { request_id, .. }
            | Self::Project { request_id, .. }
            | Self::Board { request_id, .. }
            | Self::Refused { request_id, .. }
            | Self::Control { request_id, .. }
            | Self::Input { request_id, .. } => Some(*request_id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AgentState;

    /// Phones in use match these names, so they cannot change with the code.
    #[test]
    fn agent_states_travel_under_their_fixed_names() {
        let names: Vec<_> = AgentState::ALL.into_iter().map(AgentState::name).collect();
        assert_eq!(
            names,
            [
                "IdlePrompt",
                "Processing",
                "WaitingForInput",
                "PermissionPrompt",
                "Error",
                "WaitingForBackground"
            ]
        );
        for state in AgentState::ALL {
            assert_eq!(AgentState::named(state.name()), Some(state));
        }
        assert_eq!(AgentState::named("SomethingNewer"), None);
    }
}
