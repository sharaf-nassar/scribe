//! Shared DTOs for Scribe's local agent control surface.

use std::path::PathBuf;
use std::str::FromStr as _;

use serde::{Deserialize, Serialize};

use crate::ai_state::{AiProvider, AiState};
use crate::config::SharingMode;
use crate::ids::{SessionId, WindowId, WorkspaceId};
use crate::protocol::AutomationAction;

// @lat: [[common#Common#Agent Control Contract]]
/// One request made through the local agent API.
#[derive(Debug, Clone, Serialize, Deserialize)]
// `ClientMessage` already uses `type` as its outer tag. A distinct nested key
// keeps `ClientMessage::AgentRequest(AgentRequest)` decodable on MessagePack.
#[serde(tag = "request_type", rename_all = "snake_case")]
pub enum AgentRequest {
    World {
        request_id: u64,
        agent_label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_session_id: Option<SessionId>,
        #[serde(default)]
        progress_ack: bool,
        /// Whether the caller can decode `AiState::WaitingForBackground`.
        #[serde(default)]
        ai_background_wait: bool,
    },
    Siblings {
        request_id: u64,
        agent_label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_session_id: Option<SessionId>,
        #[serde(default)]
        progress_ack: bool,
        /// Whether the caller can decode `AiState::WaitingForBackground`.
        #[serde(default)]
        ai_background_wait: bool,
    },
    ReadScreen {
        request_id: u64,
        agent_label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_session_id: Option<SessionId>,
        #[serde(default)]
        progress_ack: bool,
        session_id: SessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scrollback_lines: Option<u32>,
    },
    DispatchAction {
        request_id: u64,
        agent_label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_session_id: Option<SessionId>,
        #[serde(default)]
        progress_ack: bool,
        action: AutomationAction,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window: Option<WindowId>,
    },
    WriteInput {
        request_id: u64,
        agent_label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_session_id: Option<SessionId>,
        #[serde(default)]
        progress_ack: bool,
        session_id: SessionId,
        text: String,
        submit: bool,
    },
    Capabilities {
        request_id: u64,
        agent_label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_session_id: Option<SessionId>,
        #[serde(default)]
        progress_ack: bool,
    },
}

impl AgentRequest {
    /// The caller-generated id correlated by progress and terminal replies.
    #[must_use]
    pub const fn request_id(&self) -> u64 {
        match self {
            Self::World { request_id, .. }
            | Self::Siblings { request_id, .. }
            | Self::ReadScreen { request_id, .. }
            | Self::DispatchAction { request_id, .. }
            | Self::WriteInput { request_id, .. }
            | Self::Capabilities { request_id, .. } => *request_id,
        }
    }

    /// Whether the caller accepts a progress acknowledgement before completion.
    #[must_use]
    pub const fn requests_progress_ack(&self) -> bool {
        match self {
            Self::World { progress_ack, .. }
            | Self::Siblings { progress_ack, .. }
            | Self::ReadScreen { progress_ack, .. }
            | Self::DispatchAction { progress_ack, .. }
            | Self::WriteInput { progress_ack, .. }
            | Self::Capabilities { progress_ack, .. } => *progress_ack,
        }
    }
}

/// Reply to one [`AgentRequest`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentResponse {
    pub request_id: u64,
    pub result: Result<AgentPayload, AgentError>,
}

impl AgentResponse {
    /// Downgrade snapshot states for callers that did not advertise support.
    ///
    /// The payloads are matched without a wildcard, so a new one does not
    /// compile until it is said whether it carries session states.
    pub fn make_background_wait_compatible(&mut self) {
        match &mut self.result {
            Ok(AgentPayload::World { snapshot } | AgentPayload::Siblings { snapshot }) => {
                for state in
                    snapshot.sessions.iter_mut().filter_map(|session| session.ai_state.as_mut())
                {
                    state.make_background_wait_compatible();
                }
            }
            Ok(
                AgentPayload::ReadScreen { .. }
                | AgentPayload::DispatchAction { .. }
                | AgentPayload::WriteInput
                | AgentPayload::Capabilities { .. },
            )
            | Err(_) => {}
        }
    }
}

/// Scheme and kind that open a copied tab reference: `scribe://tab/<uuid>`.
pub const TAB_REFERENCE_PREFIX: &str = "scribe://tab/";

// @lat: [[common#Common#Agent Control Contract#Tab references]]
/// The reference a tab's "Copy Tab Reference" puts on the clipboard.
///
/// A tab is named by its root session, the id the strip and the reported
/// workspace tree already key it by, so the reference resolves through every
/// command that takes a session id.
#[must_use]
pub fn tab_reference(tab: SessionId) -> String {
    format!("{TAB_REFERENCE_PREFIX}{}", tab.to_full_string())
}

/// The tab a complete `scribe://tab/<uuid>` reference names, or `None` for any
/// other text: what a clicked link must be before Scribe opens it as a tab.
#[must_use]
pub fn tab_reference_session(value: &str) -> Option<SessionId> {
    SessionId::from_str(value.strip_prefix(TAB_REFERENCE_PREFIX)?).ok()
}

/// The session a bare session UUID or a pasted tab reference names.
///
/// # Errors
///
/// Returns the UUID parse error when the value is neither form.
pub fn session_from_reference(value: &str) -> Result<SessionId, uuid::Error> {
    let value = value.trim();
    SessionId::from_str(value.strip_prefix(TAB_REFERENCE_PREFIX).unwrap_or(value))
}

/// Version of the local agent control surface this build implements.
/// Reported by [`AgentPayload::Capabilities`] so a caller can detect an
/// unsupported build instead of guessing from a refusal.
pub const AGENT_SURFACE_VERSION: u32 = 1;

/// Successful payloads returned by the local agent API.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentPayload {
    World { snapshot: AgentWorldSnapshot },
    Siblings { snapshot: AgentWorldSnapshot },
    ReadScreen { screen: AgentScreenText },
    DispatchAction { result: AgentActionResult },
    WriteInput,
    Capabilities { version: u32, capabilities: Vec<AgentCapabilityStatus> },
}

/// Capability checked before an agent operation is serviced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentCapability {
    ReadMetadata,
    ReadContent,
    DispatchAction,
    DispatchDestructiveAction,
    WriteInput,
}

impl AgentCapability {
    /// Map an automation action to its policy gate.
    #[must_use]
    pub fn for_action(action: &AutomationAction) -> Self {
        match action {
            AutomationAction::ClosePane
            | AutomationAction::CloseTab
            | AutomationAction::OpenUpdateDialog => Self::DispatchDestructiveAction,
            AutomationAction::OpenSettings
            | AutomationAction::OpenFind
            | AutomationAction::NewTab
            | AutomationAction::NewClaudeTab
            | AutomationAction::NewClaudeResumeTab
            | AutomationAction::NewCodexTab
            | AutomationAction::NewCodexResumeTab
            | AutomationAction::SplitVertical
            | AutomationAction::SplitHorizontal
            | AutomationAction::NewWindow
            | AutomationAction::SwitchProfile { .. }
            | AutomationAction::FocusSession { .. } => Self::DispatchAction,
        }
    }
}

/// Policy decision for one agent capability.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentPolicyMode {
    #[default]
    Deny,
    Allow,
    Prompt,
}

/// One capability's identity paired with its currently effective policy
/// mode, as reported by [`AgentPayload::Capabilities`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCapabilityStatus {
    pub capability: AgentCapability,
    pub mode: AgentPolicyMode,
}

/// Typed failure returned by the local agent API.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum AgentError {
    Denied { message: String },
    PromptTimeout { message: String },
    NotFound { message: String },
    AmbiguousTarget { message: String },
    Unsupported { message: String },
    TooLarge { message: String },
    Busy { message: String },
    VersionMismatch { message: String },
    ActionFailed { message: String },
    Internal { message: String },
}

/// Consistent server-wide view returned by `World` and `Siblings`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentWorldSnapshot {
    pub windows: Vec<AgentWindow>,
    pub workspaces: Vec<AgentWorkspace>,
    pub sessions: Vec<AgentSession>,
    pub snapshot_id: u64,
    pub captured_at: u64,
}

/// Window metadata exposed to an agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentWindow {
    pub window_id: WindowId,
    pub workspace_names: Vec<String>,
    pub session_count: usize,
    pub connected: bool,
    pub sharing_mode: SharingMode,
    pub participant_count: usize,
}

/// Workspace metadata exposed to an agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentWorkspace {
    pub workspace_id: WorkspaceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub window_id: WindowId,
    pub session_ids: Vec<SessionId>,
}

/// Session metadata exposed to an agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSession {
    pub session_id: SessionId,
    pub window_id: WindowId,
    pub workspace_id: WorkspaceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<AiProvider>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_state: Option<AiState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_fill_percent: Option<u8>,
    /// The tab this session is a pane of, named by the tab's root session:
    /// the id a copied `scribe://tab/` reference carries. Absent until the
    /// session's window reports a layout naming it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<SessionId>,
    pub is_caller: bool,
}

/// Text captured from one terminal session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentScreenText {
    pub session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    pub text: String,
    pub lines: u32,
    pub truncated: bool,
    pub captured_at: u64,
    pub snapshot_id: u64,
}

/// Completion state for a dispatched automation action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentActionOutcome {
    Completed,
    Failed,
}

/// Result of a dispatched automation action.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentActionResult {
    pub action: AutomationAction,
    pub outcome: AgentActionOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_session_id: Option<SessionId>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session_id() -> SessionId {
        SessionId::new()
    }

    fn window_id() -> WindowId {
        WindowId::new()
    }

    fn workspace_id() -> WorkspaceId {
        WorkspaceId::new()
    }

    fn action() -> AutomationAction {
        AutomationAction::OpenSettings
    }

    fn snapshot() -> AgentWorldSnapshot {
        AgentWorldSnapshot {
            windows: vec![AgentWindow {
                window_id: window_id(),
                workspace_names: vec![String::from("main")],
                session_count: 1,
                connected: true,
                sharing_mode: SharingMode::SingleController,
                participant_count: 0,
            }],
            workspaces: vec![AgentWorkspace {
                workspace_id: workspace_id(),
                name: Some(String::from("main")),
                window_id: window_id(),
                session_ids: vec![session_id()],
            }],
            sessions: vec![AgentSession {
                session_id: session_id(),
                window_id: window_id(),
                workspace_id: workspace_id(),
                title: Some(String::from("shell")),
                cwd: Some(PathBuf::from("/tmp")),
                provider: Some(AiProvider::Pi),
                ai_state: Some(AiState::Processing),
                task_label: Some(String::from("build")),
                context_fill_percent: Some(42),
                tab_id: Some(session_id()),
                is_caller: true,
            }],
            snapshot_id: 7,
            captured_at: 8,
        }
    }

    fn screen() -> AgentScreenText {
        AgentScreenText {
            session_id: session_id(),
            title: Some(String::from("shell")),
            cwd: Some(PathBuf::from("/tmp")),
            text: String::from("output"),
            lines: 1,
            truncated: false,
            captured_at: 8,
            snapshot_id: 7,
        }
    }

    fn result() -> AgentActionResult {
        AgentActionResult {
            action: action(),
            outcome: AgentActionOutcome::Completed,
            created_session_id: Some(session_id()),
        }
    }

    fn capabilities() -> AgentPayload {
        AgentPayload::Capabilities {
            version: AGENT_SURFACE_VERSION,
            capabilities: vec![AgentCapabilityStatus {
                capability: AgentCapability::ReadMetadata,
                mode: AgentPolicyMode::Deny,
            }],
        }
    }

    fn assert_redacted<T: Serialize>(value: &T) {
        let encoded = rmp_serde::to_vec_named(value);
        assert!(encoded.is_ok(), "agent DTO should serialize: {encoded:?}");
        let bytes = encoded.unwrap_or_default();
        for key in [
            "launch_id",
            "prompt_state",
            "prompt",
            "first_prompt",
            "latest_prompt",
            "conversation_id",
            "model",
            "tool",
            "agent",
        ] {
            let encoded_key = rmp_serde::to_vec(key).unwrap_or_default();
            assert!(
                !bytes.windows(encoded_key.len()).any(|window| window == encoded_key),
                "serialized DTO leaked forbidden key {key:?}"
            );
        }
    }

    #[test]
    fn agent_requests_exclude_session_and_ai_metadata() {
        let sid = session_id();
        let wid = window_id();
        let requests = [
            AgentRequest::World {
                request_id: 1,
                agent_label: String::from("runner"),
                origin_session_id: Some(sid),
                progress_ack: false,
                ai_background_wait: true,
            },
            AgentRequest::Siblings {
                request_id: 1,
                agent_label: String::from("runner"),
                origin_session_id: Some(sid),
                progress_ack: false,
                ai_background_wait: true,
            },
            AgentRequest::ReadScreen {
                request_id: 1,
                agent_label: String::from("runner"),
                origin_session_id: Some(sid),
                progress_ack: false,
                session_id: sid,
                scrollback_lines: Some(10),
            },
            AgentRequest::DispatchAction {
                request_id: 1,
                agent_label: String::from("runner"),
                origin_session_id: Some(sid),
                progress_ack: false,
                action: action(),
                window: Some(wid),
            },
            AgentRequest::WriteInput {
                request_id: 1,
                agent_label: String::from("runner"),
                origin_session_id: Some(sid),
                progress_ack: false,
                session_id: sid,
                text: String::from("input"),
                submit: true,
            },
            AgentRequest::Capabilities {
                request_id: 1,
                agent_label: String::from("runner"),
                origin_session_id: Some(sid),
                progress_ack: false,
            },
        ];
        for request in &requests {
            assert_redacted(request);
        }
    }

    #[test]
    fn agent_responses_exclude_session_and_ai_metadata() {
        let payloads = [
            AgentPayload::World { snapshot: snapshot() },
            AgentPayload::Siblings { snapshot: snapshot() },
            AgentPayload::ReadScreen { screen: screen() },
            AgentPayload::DispatchAction { result: result() },
            AgentPayload::WriteInput,
            capabilities(),
        ];
        for payload in &payloads {
            assert_redacted(payload);
            assert_redacted(&AgentResponse { request_id: 1, result: Ok(payload.clone()) });
        }

        assert_redacted(&AgentCapability::ReadMetadata);
        assert_redacted(&AgentPolicyMode::Deny);
        assert_redacted(&AgentError::Denied { message: String::from("denied") });
        let world = snapshot();
        assert_redacted(&world);
        assert_eq!((world.windows.len(), world.workspaces.len(), world.sessions.len()), (1, 1, 1));
        for window in &world.windows {
            assert_redacted(window);
        }
        for workspace in &world.workspaces {
            assert_redacted(workspace);
        }
        for session in &world.sessions {
            assert_redacted(session);
        }
        assert_redacted(&screen());
        assert_redacted(&result());
        assert_redacted(&AgentActionOutcome::Completed);
    }

    #[test]
    fn automation_actions_use_their_intended_capability_gate() {
        let destructive = [
            AutomationAction::ClosePane,
            AutomationAction::CloseTab,
            AutomationAction::OpenUpdateDialog,
        ];
        for action in &destructive {
            assert_eq!(
                AgentCapability::for_action(action),
                AgentCapability::DispatchDestructiveAction
            );
        }

        let ordinary = [
            AutomationAction::OpenSettings,
            AutomationAction::OpenFind,
            AutomationAction::NewTab,
            AutomationAction::NewClaudeTab,
            AutomationAction::NewClaudeResumeTab,
            AutomationAction::NewCodexTab,
            AutomationAction::NewCodexResumeTab,
            AutomationAction::SplitVertical,
            AutomationAction::SplitHorizontal,
            AutomationAction::NewWindow,
            AutomationAction::SwitchProfile { name: String::from("work") },
            AutomationAction::FocusSession { session_id: session_id() },
        ];
        for action in &ordinary {
            assert_eq!(AgentCapability::for_action(action), AgentCapability::DispatchAction);
        }
    }

    // @lat: [[common#Common#Agent Control Contract#Tab references]]
    #[test]
    fn tab_references_resolve_to_the_session_they_name() {
        let tab = session_id();
        let reference = tab_reference(tab);
        assert_eq!(reference, format!("scribe://tab/{}", tab.to_full_string()));
        assert_eq!(session_from_reference(&reference).ok(), Some(tab));
        assert_eq!(session_from_reference(&format!(" {reference}\n")).ok(), Some(tab));
        assert_eq!(session_from_reference(&tab.to_full_string()).ok(), Some(tab));
        for invalid in ["scribe://tab/", "scribe://window/x", "tab", ""] {
            assert!(session_from_reference(invalid).is_err(), "{invalid:?} is not a reference");
        }
        assert_eq!(tab_reference_session(&reference), Some(tab));
        assert_eq!(tab_reference_session(&tab.to_full_string()), None, "links need the scheme");
        assert_eq!(tab_reference_session(&format!("{reference}x")), None);
    }

    #[test]
    fn policy_defaults_to_deny() {
        assert_eq!(AgentPolicyMode::default(), AgentPolicyMode::Deny);
    }
}
