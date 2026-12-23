//! Which client frames a remote desktop may have dispatched after its `Hello`.
//!
//! A peer shares [`dispatch_message`](super::dispatch_message) with the local
//! clients, so every [`ClientMessage`] variant is classified here once. The
//! match has no wildcard arm: a new variant does not compile until it is given
//! a class, so none becomes remote-reachable by omission.

use super::ClientMessage;

/// What an established remote connection may do with one kind of frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RemoteAccess {
    /// Dropped before dispatch when the sender is remote.
    LocalOnly,
    /// Dispatched to the same handler a local client reaches. That handler may
    /// still refuse a peer on state the frame alone does not show, such as a
    /// workspace the peer's window does not own.
    Peer,
}

/// Classify one frame read from a connection that has completed `Hello`.
///
/// The first frame is not covered: before `Hello` a remote connection may send
/// only `Hello` and `ListWindows` (`establish_client_window`).
///
/// rustfmt keeps one variant per line, so this match grows by a line per
/// variant towards Clippy's 80-line function cap.
pub(super) fn remote_access(msg: &ClientMessage) -> RemoteAccess {
    match msg {
        // This machine's app: quit every client, install or dismiss an update.
        ClientMessage::QuitAll
        | ClientMessage::TriggerUpdate
        | ClientMessage::DismissUpdate
        // Its update check, release notes and keystore probe. Only this
        // machine's settings window asks for them, on a local socket.
        | ClientMessage::CheckForUpdates
        | ClientMessage::ListReleases
        | ClientMessage::EnvPreflight
        // A reload of this machine's own config file. A remote window sends it
        // when its own machine's file changes, which says nothing about this
        // one.
        | ClientMessage::ConfigReloaded
        // This machine's own tailnet and LAN view, and its approval prompt.
        | ClientMessage::ListRemotePeers
        | ClientMessage::ListLanPeers
        | ClientMessage::LanApprovalDecision { .. }
        // First frames and one-shot local requests. Nothing routes them after
        // `Hello`, on a local connection either.
        | ClientMessage::Hello { .. }
        | ClientMessage::LanHello { .. }
        | ClientMessage::AgentRequest(_)
        | ClientMessage::HookEvent(_)
        | ClientMessage::GetRemoteEnv
        | ClientMessage::GetLanEnv
        | ClientMessage::GetLanDialIdentity
        | ClientMessage::ListTrustedDevices
        | ClientMessage::RevokeTrustedDevice { .. }
        | ClientMessage::ListTrustedNetworks
        | ClientMessage::AddCurrentNetworkTrusted
        | ClientMessage::RemoveTrustedNetwork { .. }
        | ClientMessage::MirrorStreamAttach { .. }
        | ClientMessage::MirrorFrame { .. } => RemoteAccess::LocalOnly,
        // Sessions.
        ClientMessage::CreateSession { .. }
        | ClientMessage::KeyInput { .. }
        | ClientMessage::PasteInput { .. }
        | ClientMessage::CloseSession { .. }
        | ClientMessage::Resize { .. }
        | ClientMessage::AttachSessions { .. }
        | ClientMessage::FocusChanged { .. }
        | ClientMessage::SearchRequest { .. }
        | ClientMessage::SearchClosed { .. }
        | ClientMessage::SessionControlsReady
        | ClientMessage::ReclaimSession { .. }
        | ClientMessage::SessionControlDecision { .. }
        | ClientMessage::ClipboardPromptResponse { .. }
        | ClientMessage::ClipboardBridgeReadReply { .. }
        | ClientMessage::MirrorViewport { .. }
        | ClientMessage::MirrorClose { .. }
        | ClientMessage::MirrorScroll { .. }
        // Workspaces and their Beads boards.
        | ClientMessage::Subscribe { .. }
        | ClientMessage::RequestSnapshot { .. }
        | ClientMessage::CreateWorkspace
        | ClientMessage::CloseWorkspace { .. }
        | ClientMessage::MoveSession { .. }
        | ClientMessage::ListSessions
        | ClientMessage::RequestBeadsBoard { .. }
        | ClientMessage::RequestBeadsIssueDetail { .. }
        | ClientMessage::RequestBeadsEpicGraph { .. }
        | ClientMessage::BeadsIssueWrite { .. }
        | ClientMessage::ReportWorkspaceTree { .. }
        // Windows.
        | ClientMessage::CloseWindow { .. }
        | ClientMessage::DismissCiRun { .. }
        | ClientMessage::SetCiRunDetailsInterest { .. }
        | ClientMessage::ListWindows
        | ClientMessage::DispatchAction { .. }
        | ClientMessage::ActionCompleted { .. }
        | ClientMessage::AgentPromptResponse { .. }
        | ClientMessage::TransferWorkspace { .. }
        | ClientMessage::MoveWorkspace { .. }
        | ClientMessage::TransferTab { .. } => RemoteAccess::Peer,
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::{ClientMessage, RemoteAccess, remote_access};
    use scribe_common::agent::{AgentActionOutcome, AgentRequest};
    use scribe_common::ai_state::AiProvider;
    use scribe_common::hook::{HookEvent, HookEventKind};
    use scribe_common::ids::{SessionId, WindowId, WorkspaceId};
    use scribe_common::protocol::{
        AutomationAction, BeadsIssueWrite, BeadsIssueWriteGuards, ClipboardDecision, PromptId,
        TerminalSize, WorkspaceMoveOperation, WorkspaceTreeNode,
    };
    use scribe_common::terminal_images::TerminalImageCapabilities;
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    /// The variants a remote desktop cannot have dispatched today.
    const LOCAL_ONLY: [&str; 24] = [
        "AddCurrentNetworkTrusted",
        "AgentRequest",
        "CheckForUpdates",
        "ConfigReloaded",
        "DismissUpdate",
        "EnvPreflight",
        "GetLanDialIdentity",
        "GetLanEnv",
        "GetRemoteEnv",
        "Hello",
        "HookEvent",
        "LanApprovalDecision",
        "LanHello",
        "ListLanPeers",
        "ListReleases",
        "ListRemotePeers",
        "ListTrustedDevices",
        "ListTrustedNetworks",
        "MirrorFrame",
        "MirrorStreamAttach",
        "QuitAll",
        "RemoveTrustedNetwork",
        "RevokeTrustedDevice",
        "TriggerUpdate",
    ];

    /// The variants a remote desktop reaches the handler of today.
    const PEER: [&str; 38] = [
        "ActionCompleted",
        "AgentPromptResponse",
        "AttachSessions",
        "BeadsIssueWrite",
        "ClipboardBridgeReadReply",
        "ClipboardPromptResponse",
        "CloseSession",
        "CloseWindow",
        "CloseWorkspace",
        "CreateSession",
        "CreateWorkspace",
        "DismissCiRun",
        "DispatchAction",
        "FocusChanged",
        "KeyInput",
        "ListSessions",
        "ListWindows",
        "MirrorClose",
        "MirrorScroll",
        "MirrorViewport",
        "MoveSession",
        "MoveWorkspace",
        "PasteInput",
        "ReclaimSession",
        "ReportWorkspaceTree",
        "RequestBeadsBoard",
        "RequestBeadsEpicGraph",
        "RequestBeadsIssueDetail",
        "RequestSnapshot",
        "Resize",
        "SearchClosed",
        "SearchRequest",
        "SessionControlDecision",
        "SessionControlsReady",
        "SetCiRunDetailsInterest",
        "Subscribe",
        "TransferTab",
        "TransferWorkspace",
    ];

    fn session_samples() -> Vec<ClientMessage> {
        let session_id = SessionId::new();
        let size = TerminalSize::default();
        vec![
            ClientMessage::PasteInput { session_id, text: String::new(), generation: None },
            ClientMessage::KeyInput {
                session_id,
                data: Vec::new(),
                generation: None,
                dismisses_attention: false,
            },
            ClientMessage::Resize { session_id, size },
            ClientMessage::CreateSession {
                workspace_id: WorkspaceId::new(),
                split_direction: None,
                cwd: None,
                size: None,
                command: None,
                ai_launch: None,
                shell_tool: None,
                env_envelope_id: None,
            },
            ClientMessage::CloseSession { session_id },
            ClientMessage::AttachSessions { session_ids: Vec::new(), dimensions: Vec::new() },
            ClientMessage::ConfigReloaded,
            ClientMessage::FocusChanged { gained: None, lost: None },
            ClientMessage::SearchRequest { session_id, query: String::new(), limit: 1 },
            ClientMessage::SearchClosed { session_id },
            ClientMessage::SessionControlsReady,
            ClientMessage::ReclaimSession { session_id },
            ClientMessage::SessionControlDecision { session_id, request_id: 1, accept: true },
            ClientMessage::ClipboardPromptResponse {
                request_id: PromptId(1),
                decision: ClipboardDecision::DenyOnce,
            },
            ClientMessage::ClipboardBridgeReadReply {
                request_id: PromptId(1),
                payload: Ok(String::new()),
            },
            ClientMessage::MirrorStreamAttach { session_id },
            ClientMessage::MirrorFrame { session_id, size, data: Vec::new() },
            ClientMessage::MirrorViewport { session_id, size },
            ClientMessage::MirrorClose { session_id },
            ClientMessage::MirrorScroll { session_id, delta: 1 },
        ]
    }

    fn workspace_samples() -> Vec<ClientMessage> {
        let workspace_id = WorkspaceId::new();
        let session_id = SessionId::new();
        let target_window_id = WindowId::new();
        vec![
            ClientMessage::CreateWorkspace,
            ClientMessage::CloseWorkspace { workspace_id },
            ClientMessage::TransferWorkspace { transfer_id: 1, workspace_id, target_window_id },
            ClientMessage::MoveWorkspace {
                move_id: 1,
                workspace_id,
                target_window_id,
                target_workspace_id: WorkspaceId::new(),
                operation: WorkspaceMoveOperation::Swap,
            },
            ClientMessage::TransferTab {
                transfer_id: 1,
                workspace_id,
                tab_session_id: session_id,
                target_window_id,
            },
            ClientMessage::RequestBeadsBoard { workspace_id, protocol_version: 1 },
            ClientMessage::RequestBeadsIssueDetail { workspace_id, issue_id: String::new() },
            ClientMessage::RequestBeadsEpicGraph { workspace_id, epic_id: String::new() },
            ClientMessage::BeadsIssueWrite {
                workspace_id,
                issue_id: String::new(),
                verb: BeadsIssueWrite::Claim,
                guards: BeadsIssueWriteGuards::default(),
                expected_project_root: None,
            },
            ClientMessage::MoveSession { session_id, target_workspace: workspace_id },
            ClientMessage::Subscribe { session_ids: Vec::new() },
            ClientMessage::RequestSnapshot { session_id },
            ClientMessage::ListSessions,
            ClientMessage::ReportWorkspaceTree {
                tree: WorkspaceTreeNode::Leaf {
                    workspace_id,
                    session_ids: Vec::new(),
                    pane_trees: Vec::new(),
                    active_tab_index: 0,
                },
            },
        ]
    }

    fn hello_sample() -> ClientMessage {
        ClientMessage::Hello {
            window_id: None,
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
            binary_output: false,
        }
    }

    fn window_samples() -> Vec<ClientMessage> {
        let repo_root = PathBuf::from("/repo");
        vec![
            hello_sample(),
            ClientMessage::CloseWindow { window_id: WindowId::new() },
            ClientMessage::QuitAll,
            ClientMessage::TriggerUpdate,
            ClientMessage::DismissUpdate,
            ClientMessage::DismissCiRun { repo_root: repo_root.clone(), head_sha: String::new() },
            ClientMessage::SetCiRunDetailsInterest {
                repo_root,
                head_sha: String::new(),
                interested: true,
            },
            ClientMessage::CheckForUpdates,
            ClientMessage::ListReleases,
            ClientMessage::ListWindows,
            ClientMessage::DispatchAction { window_id: None, action: AutomationAction::NewTab },
            ClientMessage::AgentRequest(AgentRequest::World {
                request_id: 1,
                agent_label: String::new(),
                origin_session_id: None,
                progress_ack: false,
                ai_background_wait: false,
            }),
            ClientMessage::AgentPromptResponse {
                prompt_id: PromptId(1),
                decision: ClipboardDecision::DenyOnce,
            },
            ClientMessage::ActionCompleted {
                correlation_id: 1,
                outcome: AgentActionOutcome::Completed,
                created_session_id: None,
            },
            ClientMessage::HookEvent(HookEvent {
                session_id: SessionId::new(),
                provider: AiProvider::ClaudeCode,
                kind: HookEventKind::StateCleared,
            }),
            ClientMessage::EnvPreflight,
        ]
    }

    fn remote_samples() -> Vec<ClientMessage> {
        vec![
            ClientMessage::ListRemotePeers,
            ClientMessage::GetRemoteEnv,
            ClientMessage::LanHello { device_name: String::new(), remote_protocol_version: 1 },
            ClientMessage::LanApprovalDecision { request_id: 1, approve: true },
            ClientMessage::ListLanPeers,
            ClientMessage::ListTrustedDevices,
            ClientMessage::RevokeTrustedDevice { device_id: String::new() },
            ClientMessage::ListTrustedNetworks,
            ClientMessage::AddCurrentNetworkTrusted,
            ClientMessage::RemoveTrustedNetwork { id: String::new() },
            ClientMessage::GetLanEnv,
            ClientMessage::GetLanDialIdentity,
        ]
    }

    /// One sample of every variant, for each table that classifies them all.
    pub(in crate::ipc_server) fn samples() -> Vec<ClientMessage> {
        [session_samples(), workspace_samples(), window_samples(), remote_samples()].concat()
    }

    /// The variant's name, as the first word of its `Debug` form.
    pub(in crate::ipc_server) fn variant_name(msg: &ClientMessage) -> String {
        let debug = format!("{msg:?}");
        debug.split(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or_default().to_owned()
    }

    fn names_classified(samples: &[ClientMessage], class: RemoteAccess) -> BTreeSet<String> {
        samples.iter().filter(|msg| remote_access(msg) == class).map(variant_name).collect()
    }

    #[test]
    fn the_settings_windows_requests_stay_on_the_owning_machine() {
        for request in [
            ClientMessage::CheckForUpdates,
            ClientMessage::ListReleases,
            ClientMessage::EnvPreflight,
        ] {
            assert_eq!(remote_access(&request), RemoteAccess::LocalOnly, "{request:?}");
        }
    }

    // @lat: [[test#Test Harness#Server lifecycle#A remote desktop's reach is a pinned table]]
    #[test]
    fn remote_access_classifies_every_variant_as_pinned() {
        let samples = samples();
        let expected = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();

        let local_only: BTreeSet<String> = expected(&LOCAL_ONLY);
        let peer: BTreeSet<String> = expected(&PEER);
        assert_eq!(names_classified(&samples, RemoteAccess::LocalOnly), local_only);
        assert_eq!(names_classified(&samples, RemoteAccess::Peer), peer);
        // One sample per variant, so the two lists above name all of them.
        assert_eq!(samples.len(), LOCAL_ONLY.len() + PEER.len());
    }
}
