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
        resume_program: None,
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
        resume_program: None,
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

/// `CreateSession` and a `SessionList` row as they were before Program Resume.
#[derive(Serialize, Deserialize)]
#[serde(tag = "type")]
enum ClientMessageWithoutResumeProgram {
    CreateSession {
        workspace_id: WorkspaceId,
        split_direction: Option<LayoutDirection>,
        cwd: Option<PathBuf>,
        size: Option<TerminalSize>,
        command: Option<Vec<String>>,
        ai_launch: Option<AiLaunchSpec>,
        shell_tool: Option<ShellTool>,
        env_envelope_id: Option<String>,
    },
}

#[derive(Serialize, Deserialize)]
struct SessionInfoWithoutResumeProgram {
    session_id: SessionId,
    workspace_id: WorkspaceId,
    shell_name: String,
    title: Option<String>,
    cwd: Option<PathBuf>,
}

fn resume_program() -> ResumeProgram {
    ResumeProgram {
        // An argument is data on the wire too, quotes and expansions included.
        argv: ["pi", "--session", "a \"b\" $(c)", ""].map(String::from).to_vec(),
        cwd: Some(PathBuf::from("/tmp/project")),
    }
}

fn create_session_with(resume_program: Option<ResumeProgram>) -> ClientMessage {
    ClientMessage::CreateSession {
        workspace_id: WorkspaceId::new(),
        split_direction: None,
        cwd: None,
        size: None,
        command: None,
        ai_launch: None,
        shell_tool: None,
        env_envelope_id: Some("launch-44".to_owned()),
        resume_program: resume_program.map(Box::new),
    }
}

// @lat: [[test#Test Harness#Program Resume#The wire additions are additive]]
#[test]
fn create_session_resume_program_is_additive_and_omitted_when_absent() {
    // Without one, the frame is the frame a build before the field wrote.
    let plain = rmp_serde::to_vec_named(&create_session_with(None)).expect("serialize");
    let as_before: ClientMessageWithoutResumeProgram =
        rmp_serde::from_slice(&plain).expect("old schema decodes");
    assert_eq!(rmp_serde::to_vec_named(&as_before).expect("old schema encodes"), plain);
    let from_old: ClientMessage = rmp_serde::from_slice(&plain).expect("decode old frame");
    assert!(matches!(from_old, ClientMessage::CreateSession { resume_program: None, .. }));

    // With one it round-trips whole, and an older server ignores the key and
    // starts the plain shell the rest of the frame asks for.
    let replay = rmp_serde::to_vec_named(&create_session_with(Some(resume_program())))
        .expect("serialize replay");
    let decoded: ClientMessage = rmp_serde::from_slice(&replay).expect("decode replay");
    assert!(matches!(
        decoded,
        ClientMessage::CreateSession { resume_program: Some(program), .. }
            if *program == resume_program()
    ));
    let _: ClientMessageWithoutResumeProgram =
        rmp_serde::from_slice(&replay).expect("old server schema decodes a replay");

    // A program that named no directory writes no `cwd` key.
    let bare = ResumeProgram { argv: vec!["pi".to_owned()], cwd: None };
    let bytes = rmp_serde::to_vec_named(&bare).expect("serialize bare program");
    assert_eq!(bytes.first(), Some(&0x81), "a one-key map");
    assert_eq!(rmp_serde::from_slice::<ResumeProgram>(&bytes).expect("decode"), bare);
}

// @lat: [[test#Test Harness#Program Resume#The wire additions are additive]]
#[test]
fn resume_program_reaches_a_client_in_its_own_frame_and_in_a_session_row() {
    let session_id = SessionId::new();
    for program in [Some(resume_program()), None] {
        let changed = ServerMessage::ResumeProgramChanged { session_id, program: program.clone() };
        let bytes = rmp_serde::to_vec_named(&changed).expect("serialize ResumeProgramChanged");
        let decoded: ServerMessage = rmp_serde::from_slice(&bytes).expect("decode");
        assert!(matches!(
            decoded,
            ServerMessage::ResumeProgramChanged { session_id: id, program: decoded }
                if id == session_id && decoded == program
        ));
        // It carries nothing an AI capability downgrades.
        assert!(!changed.carries_ai_metadata());
    }

    // A row from a server that predates the field says nothing about one.
    let legacy = SessionInfoWithoutResumeProgram {
        session_id,
        workspace_id: WorkspaceId::new(),
        shell_name: "bash".to_owned(),
        title: None,
        cwd: None,
    };
    let legacy_bytes = rmp_serde::to_vec_named(&legacy).expect("serialize legacy row");
    let mut row: SessionInfo = rmp_serde::from_slice(&legacy_bytes).expect("decode legacy row");
    assert_eq!(row.resume_program, None);

    // A row without one writes no key; a row with one round-trips, and an
    // older client reads the rest of it.
    let without = rmp_serde::to_vec_named(&row).expect("serialize row");
    row.resume_program = Some(resume_program());
    let with = rmp_serde::to_vec_named(&row).expect("serialize row with a program");
    assert!(with.len() > without.len());
    assert!(!without.windows(14).any(|window| window == b"resume_program"));
    let decoded: SessionInfo = rmp_serde::from_slice(&with).expect("decode row");
    assert_eq!(decoded.resume_program, Some(resume_program()));
    let older: SessionInfoWithoutResumeProgram =
        rmp_serde::from_slice(&with).expect("old client schema decodes the row");
    assert_eq!(older.session_id, session_id);
}
