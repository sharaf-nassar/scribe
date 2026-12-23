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
    /// A reason newer than this build, so that a phone older than its host
    /// reads it as a refusal instead of dropping the connection. Never sent.
    #[serde(other)]
    Unknown,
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
    /// A role newer than this build. It reads as neither holding nor
    /// pending, so the phone observes. Never sent.
    #[serde(other)]
    Unknown,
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
    use super::{AgentState, ControlRole, ControlStatus, Refusal, Response};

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

    const REFUSALS: [(Refusal, &str); 16] = [
        (Refusal::SessionNotFound, "session_not_found"),
        (Refusal::StaleAttachment, "stale_attachment"),
        (Refusal::InvalidRequest, "invalid_request"),
        (Refusal::ResourceLimit, "resource_limit"),
        (Refusal::ImagesUnavailable, "images_unavailable"),
        (Refusal::StaleScene, "stale_scene"),
        (Refusal::Disabled, "disabled"),
        (Refusal::AccessRevoked, "access_revoked"),
        (Refusal::InternalError, "internal_error"),
        (Refusal::DesktopUpdateRequired, "desktop_update_required"),
        (Refusal::ApprovalRequired, "approval_required"),
        (Refusal::ApprovalDenied, "approval_denied"),
        (Refusal::ControlLost, "control_lost"),
        (Refusal::InputBusy, "input_busy"),
        (Refusal::RepeatedInput, "repeated_input"),
        (Refusal::NotReady, "not_ready"),
    ];

    const ROLES: [(ControlRole, &str); 3] = [
        (ControlRole::Observer, "observer"),
        (ControlRole::Pending, "pending"),
        (ControlRole::Holder, "holder"),
    ];

    /// The bytes a plain string of `name` travels as: what every refusal and
    /// role has always been on the wire.
    fn text(name: &str) -> Vec<u8> {
        rmp_serde::to_vec_named(name).unwrap()
    }

    /// Phones in use match these names, so they cannot change with the code,
    /// and the catch-all added beside them changes none of their bytes.
    #[test]
    fn refusals_and_roles_travel_under_their_fixed_names() {
        for (reason, name) in REFUSALS {
            assert_eq!(rmp_serde::to_vec_named(&reason).unwrap(), text(name));
            assert_eq!(rmp_serde::from_slice::<Refusal>(&text(name)).unwrap(), reason);
        }
        for (role, name) in ROLES {
            assert_eq!(rmp_serde::to_vec_named(&role).unwrap(), text(name));
            assert_eq!(rmp_serde::from_slice::<ControlRole>(&text(name)).unwrap(), role);
        }
    }

    /// One reply as a host writes it, with `reason` and `role` as free text so
    /// a host newer than this build can be stood in for.
    #[derive(serde::Serialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum Sent<'a> {
        Refused { request_id: u64, reason: &'a str },
        Shutdown { reason: &'a str },
        Control { request_id: u64, control: SentControl<'a> },
    }

    #[derive(serde::Serialize)]
    struct SentControl<'a> {
        holder: Option<&'a str>,
        epoch: Option<u64>,
        role: &'a str,
        can_claim: bool,
        refusal: Option<&'a str>,
        shared: bool,
    }

    fn read(sent: &Sent<'_>) -> Response {
        rmp_serde::from_slice(&rmp_serde::to_vec_named(sent).unwrap()).unwrap()
    }

    /// A host newer than the phone may refuse for a reason, or report a role,
    /// the phone has no word for. The reply must still decode, or the phone
    /// drops the connection on every frame that carries it.
    #[test]
    fn a_refusal_or_role_this_build_predates_reads_as_unknown() {
        let refused = read(&Sent::Refused { request_id: 7, reason: "some_future_reason" });
        assert!(matches!(refused, Response::Refused { request_id: 7, reason: Refusal::Unknown }));
        let shutdown = read(&Sent::Shutdown { reason: "some_future_reason" });
        assert!(matches!(shutdown, Response::Shutdown { reason: Refusal::Unknown }));

        let control = SentControl {
            holder: Some("Desk"),
            epoch: None,
            role: "some_future_role",
            can_claim: false,
            refusal: Some("some_future_reason"),
            shared: false,
        };
        let Response::Control { control, .. } = read(&Sent::Control { request_id: 8, control })
        else {
            panic!("a control reply");
        };
        assert_eq!(
            control,
            ControlStatus {
                holder: Some("Desk".into()),
                epoch: None,
                role: ControlRole::Unknown,
                can_claim: false,
                refusal: Some(Refusal::Unknown),
                shared: false,
            }
        );
        // An unknown role neither holds nor petitions: the phone observes.
        assert!(!control.yours() && !control.pending() && !control.can_type());
    }

    /// The same replies with names this build knows read exactly as before,
    /// so the stand-in above is the shape a real host sends.
    #[test]
    fn known_refusals_and_roles_still_read_as_themselves() {
        let refused = read(&Sent::Refused { request_id: 7, reason: "control_lost" });
        assert!(matches!(refused, Response::Refused { reason: Refusal::ControlLost, .. }));
        let control = SentControl {
            holder: None,
            epoch: Some(3),
            role: "holder",
            can_claim: false,
            refusal: Some("approval_denied"),
            shared: false,
        };
        let sent = Sent::Control { request_id: 8, control };
        let real = Response::Control {
            request_id: 8,
            control: ControlStatus {
                holder: None,
                epoch: Some(3),
                role: ControlRole::Holder,
                can_claim: false,
                refusal: Some(Refusal::ApprovalDenied),
                shared: false,
            },
        };
        assert_eq!(
            rmp_serde::to_vec_named(&sent).unwrap(),
            rmp_serde::to_vec_named(&real).unwrap()
        );
    }
}
