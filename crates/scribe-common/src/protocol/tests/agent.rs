//! Agent control frames and the Pi provider downgrade helpers.

use super::*;

#[test]
fn new_agent_wire_frames_round_trip() {
    let request = ClientMessage::AgentRequest(AgentRequest::Capabilities {
        request_id: 7,
        agent_label: "test-agent".into(),
        origin_session_id: None,
        progress_ack: false,
    });
    let request_bytes = rmp_serde::to_vec_named(&request).expect("serialize agent request");
    let request_decoded: ClientMessage =
        rmp_serde::from_slice(&request_bytes).expect("deserialize agent request");
    assert!(matches!(
        request_decoded,
        ClientMessage::AgentRequest(AgentRequest::Capabilities { request_id: 7, .. })
    ));

    let response = ServerMessage::AgentResponse(AgentResponse {
        request_id: 7,
        result: Ok(AgentPayload::Capabilities {
            version: AGENT_SURFACE_VERSION,
            capabilities: vec![AgentCapabilityStatus {
                capability: AgentCapability::ReadMetadata,
                mode: AgentPolicyMode::Deny,
            }],
        }),
    });
    let response_bytes = rmp_serde::to_vec_named(&response).expect("serialize agent response");
    let response_decoded: ServerMessage =
        rmp_serde::from_slice(&response_bytes).expect("deserialize agent response");
    assert!(matches!(
        response_decoded,
        ServerMessage::AgentResponse(AgentResponse { request_id: 7, .. })
    ));

    for message in [
        ClientMessage::AgentPromptResponse {
            prompt_id: PromptId(8),
            decision: ClipboardDecision::AllowOnce,
        },
        ClientMessage::ActionCompleted {
            correlation_id: 9,
            outcome: AgentActionOutcome::Completed,
            created_session_id: None,
        },
    ] {
        let client_bytes = rmp_serde::to_vec_named(&message).expect("serialize agent client frame");
        let _: ClientMessage =
            rmp_serde::from_slice(&client_bytes).expect("deserialize agent client frame");
    }

    for message in [
        ServerMessage::AgentRequestAccepted { request_id: 7 },
        ServerMessage::AgentPromptRequest {
            prompt_id: PromptId(10),
            agent_label: "test-agent".into(),
            capability: AgentCapability::ReadMetadata,
            target: "server".into(),
            context: AgentPromptContext {
                origin_title: Some("zsh".into()),
                origin_cwd: Some("/home/u/proj".into()),
                origin_task_label: Some("fix the parser".into()),
                target_description: Some("scribe — /home/u/proj".into()),
            },
        },
        ServerMessage::AgentPromptDismiss { prompt_id: PromptId(10) },
        ServerMessage::AgentActivity { session_id: SessionId::new(), active: true },
        ServerMessage::RunActionCorrelated {
            correlation_id: 11,
            action: AutomationAction::OpenSettings,
        },
    ] {
        let server_bytes = rmp_serde::to_vec_named(&message).expect("serialize agent server frame");
        let _: ServerMessage =
            rmp_serde::from_slice(&server_bytes).expect("deserialize agent server frame");
    }
}

/// An `AgentPromptRequest` from a server that predates the display context
/// must still decode, with every context field defaulted to absent.
#[test]
fn agent_prompt_request_without_display_context_decodes_with_defaults() {
    #[derive(Serialize)]
    #[serde(tag = "type")]
    enum PromptWithoutContext {
        AgentPromptRequest {
            prompt_id: PromptId,
            agent_label: String,
            capability: AgentCapability,
            target: String,
        },
    }

    let legacy = PromptWithoutContext::AgentPromptRequest {
        prompt_id: PromptId(3),
        agent_label: "old-agent".into(),
        capability: AgentCapability::WriteInput,
        target: "session-1".into(),
    };
    let bytes = rmp_serde::to_vec_named(&legacy).expect("serialize legacy prompt frame");
    let decoded: ServerMessage =
        rmp_serde::from_slice(&bytes).expect("deserialize legacy prompt frame");

    let ServerMessage::AgentPromptRequest { prompt_id, context, .. } = decoded else {
        panic!("legacy frame did not decode as an agent prompt request");
    };
    assert_eq!(prompt_id, PromptId(3));
    assert_eq!(context, AgentPromptContext::default());
}

#[test]
fn pi_compatibility_helpers_choose_structured_or_legacy_metadata() {
    let (structured, structured_tool) = pi_launch_metadata(true);
    assert!(matches!(
        structured,
        Some(AiLaunchSpec {
            provider: AiProvider::Pi,
            resume_mode: AiResumeMode::New,
            conversation_id: None,
        })
    ));
    assert_eq!(structured_tool, None);

    let (legacy, legacy_tool) = pi_launch_metadata(false);
    assert_eq!(legacy, None);
    assert_eq!(legacy_tool, Some(ShellTool::Pi));

    let session_id = SessionId::new();
    let mut ai_state = AiProcessState::new_with_provider(AiProvider::Pi, AiState::Processing);
    ai_state.context = Some(42);
    let mut message = ServerMessage::SessionList {
        sessions: vec![SessionInfo {
            session_id,
            workspace_id: WorkspaceId::new(),
            launch_id: Some("launch-pi".to_owned()),
            shell_name: "bash".to_owned(),
            title: None,
            icon_title: None,
            context: None,
            task_label: Some("ship Pi".to_owned()),
            codex_task_label: None,
            cwd: None,
            git_branch: None,
            ai_state: Some(ai_state),
            ai_provider_hint: Some(AiProvider::Pi),
            ai_launch_origin: None,
            shell_tool: None,
            prompt_state: Some(SessionPromptState::default()),
            resume_program: None,
        }],
        workspace_tree: None,
        workspaces: Vec::new(),
    };
    assert!(message.make_pi_provider_compatible(false));
    let ServerMessage::SessionList { sessions, .. } = message else {
        panic!("expected SessionList");
    };
    let session = sessions.first().expect("one session");
    assert_eq!(session.shell_tool, Some(ShellTool::Pi));
    assert!(session.ai_state.is_none());
    assert!(session.ai_provider_hint.is_none());
    assert!(session.task_label.is_none());
    assert!(session.prompt_state.is_none());

    let mut live = ServerMessage::AiStateChanged {
        session_id,
        ai_state: AiProcessState::new_with_provider(AiProvider::Pi, AiState::Processing),
    };
    assert!(!live.make_pi_provider_compatible(false));
}

/// The five frames that carry an AI provider or state, each as Pi in a
/// background wait where the frame has room for one.
fn frames_carrying_ai_values(session_id: SessionId) -> Vec<ServerMessage> {
    let waiting =
        || AiProcessState::new_with_provider(AiProvider::Pi, AiState::WaitingForBackground);
    vec![
        ServerMessage::AiStateChanged { session_id, ai_state: waiting() },
        ServerMessage::TaskLabelChanged {
            session_id,
            provider: AiProvider::Pi,
            task_label: "ship Pi".to_owned(),
        },
        ServerMessage::TaskLabelCleared { session_id, provider: AiProvider::Pi },
        ServerMessage::PromptReceived {
            session_id,
            provider: AiProvider::Pi,
            text: "ship Pi".to_owned(),
        },
        ServerMessage::SessionList {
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
                ai_state: Some(waiting()),
                ai_provider_hint: None,
                ai_launch_origin: None,
                shell_tool: None,
                prompt_state: None,
                resume_program: None,
            }],
            workspace_tree: None,
            workspaces: Vec::new(),
        },
    ]
}

/// The background-wait state a frame still reports, if it reports a state.
fn reported_state(message: &ServerMessage) -> Option<&AiState> {
    match message {
        ServerMessage::AiStateChanged { ai_state, .. } => Some(&ai_state.state),
        ServerMessage::SessionList { sessions, .. } => {
            sessions.first().and_then(|session| session.ai_state.as_ref()).map(|ai| &ai.state)
        }
        _ => None,
    }
}

// @lat: [[test#Test Harness#Pi Provider Compatibility#One classification of AI frames]]
#[test]
fn every_frame_carrying_ai_values_is_classified_once_for_both_downgrades() {
    let session_id = SessionId::new();
    for frame in frames_carrying_ai_values(session_id) {
        assert!(frame.carries_ai_metadata(), "{frame:?}");

        // A peer that advertised both capabilities is sent the frame as it is.
        let mut capable = frame.clone();
        assert!(capable.make_pi_provider_compatible(true));
        assert!(matches!(reported_state(&capable), None | Some(AiState::WaitingForBackground)));

        // Without Pi, a live Pi frame is withheld and a session row is
        // rewritten; either way no Pi value is left to decode.
        let mut without_pi = frame.clone();
        let kept = without_pi.make_pi_provider_compatible(false);
        assert_eq!(kept, matches!(frame, ServerMessage::SessionList { .. }), "{frame:?}");

        // Without background wait, whatever state the frame carries is one an
        // older client can decode.
        let mut without_wait = frame.clone();
        without_wait.make_background_wait_compatible();
        assert!(matches!(reported_state(&without_wait), None | Some(AiState::Processing)));
    }

    // A frame with no AI values is left alone by both.
    let mut plain = ServerMessage::Bell { session_id };
    assert!(!plain.carries_ai_metadata());
    assert!(plain.make_pi_provider_compatible(false));
    plain.make_background_wait_compatible();
    assert!(matches!(plain, ServerMessage::Bell { .. }));
}
