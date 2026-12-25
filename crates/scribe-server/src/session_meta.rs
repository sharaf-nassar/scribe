//! The metadata a session keeps for as long as it lives, carried as one value.
//!
//! A session's retained metadata travels launch or handoff restore →
//! [`ManagedSession`](crate::session_manager::ManagedSession) → the live
//! registry entry → `SessionList` and the next handoff. [`SessionMeta`] is
//! that set, moved whole between the two in-process owners, and this module
//! holds its only mappings to and from the wire: a field added here has to be
//! placed in each of them, and nowhere else.
//!
//! The wire structs keep their own flat, named-map shape
//! ([`HandoffSession`], [`SessionInfo`]); nothing here is serialized directly.

use std::path::PathBuf;

use scribe_common::ai_state::{AiProcessState, AiProvider};
use scribe_common::ids::{SessionId, WindowId, WorkspaceId};
use scribe_common::protocol::{
    ResumeProgram, SessionContext, SessionInfo, SessionPromptState, ShellTool,
};

use crate::child_identity::ChildIdentity;
use crate::handoff::HandoffSession;

/// Where a session's `cwd` came from. Only a report from this process can
/// suppress the next matching OSC 7.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CwdSource {
    /// The launch directory, or a restored one the shell never reported.
    Unconfirmed,
    /// Reported to a predecessor server and carried here by handoff.
    RestoredReport,
    /// Reported by the shell to this process.
    Report,
}

/// Per-session metadata retained from creation until the session ends, and
/// across reconnect and handoff.
pub struct SessionMeta {
    /// Basename of the session shell or command entrypoint.
    pub shell_name: String,
    /// Last-known terminal title (OSC 0/2). `None` until the first title event.
    pub title: Option<String>,
    /// Last-known icon/tab title (OSC 0/1). `None` until the first one.
    pub icon_title: Option<String>,
    /// Last-known provider task label, kept apart from the OSC 0/2 title.
    pub task_label: Option<String>,
    /// Effective PTY launch directory, then the last-known working directory
    /// (OSC 7).
    pub cwd: Option<PathBuf>,
    pub cwd_source: CwdSource,
    /// Last-known remote/tmux context reported by shell integration.
    pub context: Option<SessionContext>,
    /// Last-known AI process state (OSC 1337).
    pub ai_state: Option<AiProcessState>,
    /// Launch-time AI provider hint derived from the session command, used
    /// when the session CLI does not emit explicit provider metadata.
    pub ai_provider_hint: Option<AiProvider>,
    pub ai_launch_origin: Option<bool>,
    /// Launch-only tool identity retained across warm and handoff restore.
    pub shell_tool: Option<ShellTool>,
    /// Prompt history for the running conversation, retained alongside
    /// `ai_state` so a client that attaches after the prompts were submitted
    /// still gets a prompt bar. Cleared with `ai_state`: the provider exiting
    /// ends the conversation the history belongs to.
    pub prompt_state: Option<SessionPromptState>,
    /// Latest known terminal cell size in pixels, for PTY winsize replies.
    pub cell_width: u16,
    pub cell_height: u16,
}

/// What a handoff record says about a session besides its [`SessionMeta`].
pub struct HandoffIdentity {
    pub session_id: SessionId,
    pub workspace_id: WorkspaceId,
    pub child_pid: u32,
    pub child_identity: Option<ChildIdentity>,
    pub env_window_id: WindowId,
    pub env_envelope_id: Option<String>,
}

/// What a `SessionList` row says about a session besides its [`SessionMeta`].
pub struct SessionListing {
    pub session_id: SessionId,
    pub workspace_id: WorkspaceId,
    pub launch_id: Option<String>,
    pub git_branch: Option<String>,
    /// The command that brings the session's program back, for a peer that
    /// may be told it.
    pub resume_program: Option<ResumeProgram>,
}

impl SessionMeta {
    /// The provider this session is running: the live AI state's when there
    /// is one, else the launch-time hint.
    pub fn effective_ai_provider(&self) -> Option<AiProvider> {
        self.ai_state.as_ref().map(|state| state.provider).or(self.ai_provider_hint)
    }

    /// The metadata a predecessor server handed off for this session.
    ///
    /// A sender that only wrote the legacy Codex label still restores a task
    /// label. A restored directory counts as shell-reported unless the sender
    /// said otherwise; senders that predate the flag preserve their known CWD
    /// rather than have it probed again. Cell sizes are clamped to one pixel,
    /// since older senders omit them.
    pub fn from_handoff(handoff: &HandoffSession) -> Self {
        let reported = handoff.cwd.is_some() && handoff.cwd_reported.unwrap_or(true);
        Self {
            shell_name: handoff.shell_name.clone(),
            title: handoff.title.clone(),
            icon_title: handoff.icon_title.clone(),
            task_label: handoff.task_label.clone().or_else(|| handoff.codex_task_label.clone()),
            cwd: handoff.cwd.clone(),
            cwd_source: if reported { CwdSource::RestoredReport } else { CwdSource::Unconfirmed },
            context: handoff.context.clone(),
            ai_state: handoff.ai_state.clone(),
            ai_provider_hint: handoff.ai_provider_hint,
            ai_launch_origin: handoff.ai_launch_origin,
            shell_tool: handoff.shell_tool,
            prompt_state: handoff.prompt_state.clone(),
            cell_width: handoff.cell_width.max(1),
            cell_height: handoff.cell_height.max(1),
        }
    }

    /// This session's handoff record, before the handoff walk fills in the
    /// grid size, replay and image state it reads under the session's own
    /// locks, and replaces the cell size written here, the last one reported,
    /// with the last one applied.
    ///
    /// The legacy Codex label mirrors the task label for older receivers, and
    /// the provider hint carries the effective provider so it survives the AI
    /// state being cleared on the other side.
    pub fn to_handoff(&self, identity: HandoffIdentity) -> HandoffSession {
        HandoffSession {
            session_id: identity.session_id,
            workspace_id: identity.workspace_id,
            child_pid: identity.child_pid,
            child_identity: identity.child_identity,
            cols: 0,
            rows: 0,
            cell_width: self.cell_width,
            cell_height: self.cell_height,
            snapshot: None,
            session_replay: None,
            title: self.title.clone(),
            icon_title: self.icon_title.clone(),
            shell_name: self.shell_name.clone(),
            task_label: self.task_label.clone(),
            codex_task_label: self.task_label.clone(),
            cwd: self.cwd.clone(),
            cwd_reported: Some(self.cwd_source != CwdSource::Unconfirmed),
            context: self.context.clone(),
            ai_state: self.ai_state.clone(),
            ai_provider_hint: self.effective_ai_provider(),
            ai_launch_origin: self.ai_launch_origin,
            shell_tool: self.shell_tool,
            prompt_state: self.prompt_state.clone(),
            env_window_id: Some(identity.env_window_id),
            env_envelope_id: identity.env_envelope_id,
            image_state: None,
            // Not metadata: the caller hands over the session's own state.
            program_resume: crate::program_resume::ProgramResumeState::default(),
        }
    }

    /// This session's `SessionList` row. The legacy Codex label mirrors the
    /// task label, and the provider hint carries the effective provider.
    pub fn session_info(&self, listing: SessionListing) -> SessionInfo {
        SessionInfo {
            session_id: listing.session_id,
            workspace_id: listing.workspace_id,
            launch_id: listing.launch_id,
            shell_name: self.shell_name.clone(),
            title: self.title.clone(),
            icon_title: self.icon_title.clone(),
            context: self.context.clone(),
            task_label: self.task_label.clone(),
            codex_task_label: self.task_label.clone(),
            cwd: self.cwd.clone(),
            git_branch: listing.git_branch,
            ai_state: self.ai_state.clone(),
            ai_provider_hint: self.effective_ai_provider(),
            ai_launch_origin: self.ai_launch_origin,
            shell_tool: self.shell_tool,
            prompt_state: self.prompt_state.clone(),
            resume_program: listing.resume_program,
        }
    }
}
