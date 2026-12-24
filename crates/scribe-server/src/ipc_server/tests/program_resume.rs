//! Where a Program Resume command may travel: only to and from this machine,
//! under the config the server is running on, and through a handoff.

use super::*;
use crate::program_resume::ProgramResumeState;
use scribe_common::config::ProgramResumeConfig;
use scribe_common::protocol::{AiLaunchSpec, AiResumeMode, ResumeProgram, ShellTool};

fn pi_session() -> ResumeProgram {
    ResumeProgram {
        argv: ["pi", "--session", "0199-abc"].map(String::from).to_vec(),
        cwd: Some(PathBuf::from("/")),
    }
}

/// A replay that names every launch intent beside its resume command.
fn replay(resume_program: Option<ResumeProgram>) -> CreateSessionRequest {
    CreateSessionRequest::from_message(ClientMessage::CreateSession {
        workspace_id: WorkspaceId::new(),
        split_direction: None,
        cwd: None,
        size: None,
        command: Some(vec!["/bin/cat".into()]),
        ai_launch: Some(AiLaunchSpec {
            provider: AiProvider::Pi,
            resume_mode: AiResumeMode::Resume,
            conversation_id: Some("/s/session.jsonl".into()),
        }),
        shell_tool: Some(ShellTool::Pi),
        env_envelope_id: Some("launch-42".into()),
        resume_program: resume_program.map(Box::new),
    })
    .expect("a CreateSession frame")
}

// @lat: [[test#Test Harness#Program Resume#A remote peer cannot replay a resume command]]
#[test]
fn a_resume_command_from_another_machine_starts_a_plain_shell() {
    // This machine's own client replays what this machine recorded.
    let local = replay(Some(pi_session())).without_remote_resume(false);
    assert_eq!(local.resume_program.as_deref(), Some(&pi_session()));
    assert!(local.ai_launch.is_some() && local.shell_tool.is_some() && local.command.is_some());

    // A remote peer was never told one, so what it sends is not a record of
    // this machine's. Nothing is run in its place: not the command, and not
    // the launch it rode in beside.
    let remote = replay(Some(pi_session())).without_remote_resume(true);
    assert!(remote.resume_program.is_none());
    assert!(remote.ai_launch.is_none() && remote.shell_tool.is_none() && remote.command.is_none());
    assert_eq!(remote.env_envelope_id.as_deref(), Some("launch-42"));

    // A remote create that names no resume command is left as it was sent.
    let plain = replay(None).without_remote_resume(true);
    assert!(plain.ai_launch.is_some() && plain.shell_tool.is_some() && plain.command.is_some());
}

// @lat: [[test#Test Harness#Program Resume#Only capable clients are told]]
#[tokio::test]
async fn a_session_list_names_a_resume_command_to_this_machine_only() {
    let mut fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    fixture.server.live_sessions.write().await.get_mut(&id).unwrap().program_resume =
        ProgramResumeState::new(None, Some(pi_session()));

    for (is_remote, expected) in [(false, Some(pi_session())), (true, None)] {
        handle_list_sessions(
            &fixture.server.live_sessions,
            &fixture.server.workspace_manager,
            &fixture.writer,
            fixture.source_window,
            is_remote,
        )
        .await;
        let ServerMessage::SessionList { sessions, .. } =
            next_frame(&mut fixture.client_read, "session list").await
        else {
            panic!("expected a session list");
        };
        let listed = sessions.iter().find(|session| session.session_id == id).expect("listed");
        assert_eq!(listed.resume_program, expected, "is_remote = {is_remote}");
    }
}

// @lat: [[test#Test Harness#Program Resume#Only a trusted command is resumed]]
#[tokio::test]
async fn the_resume_policy_of_a_spawn_is_the_applied_config_s() {
    let fixture = transfer_fixture([None, None]).await;
    let manager = &fixture.server.session_manager;
    // `allow_root` keeps the answer the same whoever runs the test.
    let nvim_only = ProgramResumeConfig {
        enabled: true,
        trust: vec![["nvim", "-S", "*"].map(String::from).to_vec()],
        allow_root: true,
    };
    let cfg = crate::config::ScribeConfig {
        program_resume: nvim_only.clone(),
        ..crate::config::ScribeConfig::default()
    };
    apply_reload_to_sessions(manager, &fixture.server.live_sessions, &cfg).await;
    assert_eq!(manager.program_resume_policy(), nvim_only);

    // A file that could not be applied at startup resumes nothing.
    let fallback = crate::config::ScribeConfig::fail_closed();
    apply_reload_to_sessions(manager, &fixture.server.live_sessions, &fallback).await;
    let policy = manager.program_resume_policy();
    assert!(!policy.enabled);
    assert!(!policy.trusts(&pi_session().argv));
}

// @lat: [[test#Test Harness#Program Resume#A handoff keeps the token and the command]]
#[tokio::test]
async fn a_restored_session_keeps_its_token_and_command_into_the_next_handoff() {
    let carried = ProgramResumeState::new(Some("token-of-the-pane".into()), Some(pi_session()));
    let fixture = transfer_fixture_with_handoff([None, None], |sessions| {
        sessions[0].program_resume = carried.clone();
    })
    .await;

    let sessions = fixture.server.live_sessions.read().await;
    let restored = &sessions[&fixture.left_session];
    assert_eq!(restored.program_resume.token(), Some("token-of-the-pane"));
    assert_eq!(restored.program_resume.current(), Some(&pi_session()));
    // The pane beside it was handed over with none and still has none.
    assert_eq!(sessions[&fixture.right_session].program_resume.token(), None);

    let (next, ..) = restored.stage_for_handoff(fixture.left_session);
    assert_eq!(next.program_resume.token(), Some("token-of-the-pane"));
    assert_eq!(next.program_resume.current(), Some(&pi_session()));
}
