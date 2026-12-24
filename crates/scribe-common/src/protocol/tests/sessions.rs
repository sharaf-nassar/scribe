//! Session create and launch-identity frames.

use super::*;

#[derive(Serialize)]
#[serde(tag = "type")]
enum ClientMessageWithoutAiLaunch {
    CreateSession {
        workspace_id: WorkspaceId,
        split_direction: Option<LayoutDirection>,
        cwd: Option<PathBuf>,
        size: Option<TerminalSize>,
        command: Option<Vec<String>>,
        env_envelope_id: Option<String>,
    },
}

#[derive(Serialize)]
struct SessionInfoWithoutLaunchIdentity {
    session_id: SessionId,
    workspace_id: WorkspaceId,
    shell_name: String,
    title: Option<String>,
    cwd: Option<PathBuf>,
}

// @lat: [[protocol#Server Messages#Launch identity is local-only]]
#[test]
fn session_info_launch_identity_is_additive_and_omitted_when_absent() {
    let legacy = SessionInfoWithoutLaunchIdentity {
        session_id: SessionId::new(),
        workspace_id: WorkspaceId::new(),
        shell_name: "bash".to_owned(),
        title: None,
        cwd: None,
    };
    let bytes = rmp_serde::to_vec_named(&legacy).expect("serialize legacy SessionInfo");
    let decoded: SessionInfo = rmp_serde::from_slice(&bytes).expect("decode legacy SessionInfo");
    assert!(decoded.launch_id.is_none());

    let redacted = rmp_serde::to_vec_named(&decoded).expect("serialize redacted SessionInfo");
    assert!(!redacted.windows(b"launch_id".len()).any(|key| key == b"launch_id"));
}

#[test]
fn ai_launch_origin_session_created_and_info_are_additive() {
    #[derive(Serialize, Deserialize)]
    #[serde(tag = "type")]
    enum OldCreated {
        SessionCreated { session_id: SessionId, workspace_id: WorkspaceId, shell_name: String },
    }
    let session_id = SessionId::new();
    let workspace_id = WorkspaceId::new();
    let old = OldCreated::SessionCreated { session_id, workspace_id, shell_name: "bash".into() };
    let legacy_bytes = rmp_serde::to_vec_named(&old).unwrap();
    assert!(matches!(
        rmp_serde::from_slice::<ServerMessage>(&legacy_bytes).unwrap(),
        ServerMessage::SessionCreated { ai_launch_origin: None, .. }
    ));
    let old_info = SessionInfoWithoutLaunchIdentity {
        session_id,
        workspace_id,
        shell_name: "bash".into(),
        title: None,
        cwd: None,
    };
    let mut info: SessionInfo =
        rmp_serde::from_slice(&rmp_serde::to_vec_named(&old_info).unwrap()).unwrap();
    assert_eq!(info.ai_launch_origin, None);
    for origin in [None, Some(false), Some(true)] {
        let message = ServerMessage::SessionCreated {
            session_id,
            workspace_id,
            shell_name: "bash".into(),
            ai_launch_origin: origin,
            create_launch_id: None,
        };
        let bytes = rmp_serde::to_vec_named(&message).unwrap();
        assert!(
            matches!(rmp_serde::from_slice::<ServerMessage>(&bytes).unwrap(), ServerMessage::SessionCreated { ai_launch_origin, .. } if ai_launch_origin == origin)
        );
        rmp_serde::from_slice::<OldCreated>(&bytes).unwrap();
        info.ai_launch_origin = origin;
        info.ai_provider_hint = Some(AiProvider::Pi);
        info.make_pi_provider_compatible(false);
        assert_eq!(info.ai_launch_origin, origin);
        let roundtrip: SessionInfo =
            rmp_serde::from_slice(&rmp_serde::to_vec_named(&info).unwrap()).unwrap();
        assert_eq!(roundtrip.ai_launch_origin, origin);
    }
}

// @lat: [[protocol#Server Messages#Session Events#Create answers name their request]]
#[test]
fn create_launch_id_echo_is_additive_in_both_directions() {
    #[derive(Serialize, Deserialize)]
    #[serde(tag = "type")]
    enum OldServerMessage {
        SessionCreated { session_id: SessionId, workspace_id: WorkspaceId, shell_name: String },
        Error { message: String },
    }
    let session_id = SessionId::new();
    let workspace_id = WorkspaceId::new();
    let old_created =
        OldServerMessage::SessionCreated { session_id, workspace_id, shell_name: "bash".into() };
    let old_error = OldServerMessage::Error { message: "failed to create session".into() };
    let old_created_bytes = rmp_serde::to_vec_named(&old_created).unwrap();
    let old_error_bytes = rmp_serde::to_vec_named(&old_error).unwrap();

    // Old server, new client: the absent key decodes as "names no request".
    assert!(matches!(
        rmp_serde::from_slice::<ServerMessage>(&old_created_bytes).unwrap(),
        ServerMessage::SessionCreated { create_launch_id: None, .. }
    ));
    assert!(matches!(
        rmp_serde::from_slice::<ServerMessage>(&old_error_bytes).unwrap(),
        ServerMessage::Error { create_launch_id: None, .. }
    ));

    // A frame that names no request is byte-identical to the old encoding,
    // so the attach acknowledgement and every other error are unchanged.
    let created = |create_launch_id: Option<&str>| ServerMessage::SessionCreated {
        session_id,
        workspace_id,
        shell_name: "bash".into(),
        ai_launch_origin: None,
        create_launch_id: create_launch_id.map(str::to_owned),
    };
    let error = |create_launch_id: Option<&str>| ServerMessage::Error {
        message: "failed to create session".into(),
        create_launch_id: create_launch_id.map(str::to_owned),
    };
    assert_eq!(rmp_serde::to_vec_named(&created(None)).unwrap(), old_created_bytes);
    assert_eq!(rmp_serde::to_vec_named(&error(None)).unwrap(), old_error_bytes);

    // New server, old client: the extra key is skipped and the rest decodes.
    let named_created = rmp_serde::to_vec_named(&created(Some("launch-7"))).unwrap();
    let named_error = rmp_serde::to_vec_named(&error(Some("launch-7"))).unwrap();
    assert!(matches!(
        rmp_serde::from_slice::<OldServerMessage>(&named_created).unwrap(),
        OldServerMessage::SessionCreated { session_id: found, .. } if found == session_id
    ));
    assert!(matches!(
        rmp_serde::from_slice::<OldServerMessage>(&named_error).unwrap(),
        OldServerMessage::Error { message } if message == "failed to create session"
    ));
    assert!(matches!(
        rmp_serde::from_slice::<ServerMessage>(&named_created).unwrap(),
        ServerMessage::SessionCreated { create_launch_id: Some(id), .. } if id == "launch-7"
    ));
    assert!(matches!(
        rmp_serde::from_slice::<ServerMessage>(&named_error).unwrap(),
        ServerMessage::Error { create_launch_id: Some(id), .. } if id == "launch-7"
    ));
}

// @lat: [[protocol#Client Messages#Session Lifecycle#Structured AI launch survives MessagePack]]
#[test]
fn create_session_ai_launch_round_trips_through_msgpack_named() {
    let workspace_id = WorkspaceId::new();
    let original = ClientMessage::CreateSession {
        workspace_id,
        split_direction: None,
        cwd: Some(PathBuf::from("/tmp/project")),
        size: Some(TerminalSize { cols: 120, rows: 40, cell_width: 8, cell_height: 16 }),
        command: None,
        ai_launch: Some(AiLaunchSpec {
            provider: AiProvider::CodexCode,
            resume_mode: AiResumeMode::Resume,
            conversation_id: Some("conversation-42".to_owned()),
        }),
        shell_tool: None,
        env_envelope_id: Some("launch-42".to_owned()),
    };

    let bytes = rmp_serde::to_vec_named(&original).expect("serialize CreateSession");
    let decoded: ClientMessage = rmp_serde::from_slice(&bytes).expect("deserialize CreateSession");

    match decoded {
        ClientMessage::CreateSession {
            workspace_id: decoded_workspace_id,
            ai_launch: Some(ai_launch),
            command,
            ..
        } => {
            assert_eq!(decoded_workspace_id, workspace_id);
            assert_eq!(ai_launch.provider, AiProvider::CodexCode);
            assert_eq!(ai_launch.resume_mode, AiResumeMode::Resume);
            assert_eq!(ai_launch.conversation_id.as_deref(), Some("conversation-42"));
            assert!(command.is_none());
        }
        other => panic!("unexpected variant after round-trip: {other:?}"),
    }
}

// @lat: [[protocol#Client Messages#Session Lifecycle#Missing structured AI launch defaults safely]]
#[test]
fn create_session_missing_ai_launch_defaults_to_none() {
    let legacy = ClientMessageWithoutAiLaunch::CreateSession {
        workspace_id: WorkspaceId::new(),
        split_direction: None,
        cwd: None,
        size: None,
        command: None,
        env_envelope_id: Some("legacy-launch".to_owned()),
    };

    let bytes = rmp_serde::to_vec_named(&legacy).expect("serialize legacy CreateSession");
    let decoded: ClientMessage =
        rmp_serde::from_slice(&bytes).expect("deserialize legacy CreateSession");

    assert!(matches!(
        decoded,
        ClientMessage::CreateSession { ai_launch: None, shell_tool: None, .. }
    ));
}

// @lat: [[protocol#Client Messages#Session Lifecycle#Launch-only tool intent survives MessagePack]]
#[test]
fn create_session_shell_tool_round_trips_through_msgpack_named() {
    let original = ClientMessage::CreateSession {
        workspace_id: WorkspaceId::new(),
        split_direction: None,
        cwd: Some(PathBuf::from("/tmp/project")),
        size: None,
        command: None,
        ai_launch: None,
        shell_tool: Some(ShellTool::Pi),
        env_envelope_id: Some("launch-43".to_owned()),
    };

    let bytes = rmp_serde::to_vec_named(&original).expect("serialize CreateSession");
    let decoded: ClientMessage = rmp_serde::from_slice(&bytes).expect("deserialize CreateSession");

    // A tool tab carries no argv and no AI intent: the server owns both, and
    // the tool is never tracked as a provider.
    assert!(matches!(
        decoded,
        ClientMessage::CreateSession {
            command: None,
            ai_launch: None,
            shell_tool: Some(ShellTool::Pi),
            ..
        }
    ));
    assert_eq!(ShellTool::Pi.binary_name(), "pi");
}
