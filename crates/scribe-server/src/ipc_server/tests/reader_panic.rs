//! A PTY reader that panics must end its session through the exit funnel,
//! not leave it registered with nobody reading it.

use super::*;
use std::io::Write as _;

/// The fault is injected through the session's own event channel: the Term's
/// listener hands the reader reply formatters over it, and the reader runs
/// them on its task after each chunk of output. The session is built the way
/// a restored one is, with that channel's sender kept by the test.
#[tokio::test]
async fn a_reader_that_panics_ends_its_session_through_the_exit_funnel() {
    let window = WindowId::new();
    let (workspace, session_id) = (WorkspaceId::new(), SessionId::new());
    let handoff = transfer_handoff(&[(window, session_id, workspace, None)]);
    let manager = SessionManager::restore_from_handoff(&handoff.state, handoff.masters, 100);
    let mut session = manager.take_session(session_id).await.unwrap();
    let (events, event_rx) = tokio::sync::mpsc::unbounded_channel();
    session.event_rx = event_rx;

    let workspace_manager = {
        let mut workspaces = WorkspaceManager::new(vec![]);
        workspaces.add_session(workspace, session_id, None);
        workspaces.assign_session_to_window(window, session_id);
        Arc::new(RwLock::new(workspaces))
    };
    let live_sessions = new_live_session_registry();
    let shares = new_window_shares();
    let (writer, mut client) = ci_test_writer();
    Box::pin(start_session(
        StartSessionIds { session: session_id, workspace, window },
        session,
        Some(&writer),
        SessionRuntimeContext {
            workspace_manager: &workspace_manager,
            live_sessions: &live_sessions,
            git_ref_watcher: &Arc::new(GitRefWatcherControl::new(false)),
            window_shares: &shares,
            session_manager: &manager,
        },
    ))
    .await;
    // As create does once the session is registered.
    let authority = AttachAuthority::sole_controller(&writer);
    admit_attached_sessions(&authority, &live_sessions, [session_id], &writer).await;
    let (gate, sinks) = {
        let sessions = live_sessions.read().await;
        let handles = &sessions[&session_id].handles;
        (Arc::clone(&handles.exit_gate), Arc::clone(&handles.client_writer))
    };
    assert!(lock_sinks(&sinks).is_attached(&writer));

    let faulty = Arc::new(|_| -> String { panic!("injected reader fault") });
    assert!(events.send(SessionEvent::ColorRequest(0, faulty)).is_ok());
    let mut program = std::fs::File::from(handoff.slaves.into_iter().next().unwrap());
    program.write_all(b"output\n").unwrap();

    // The window is told the session is over, as for any other exit.
    let exited = next_frame_matching(&mut client, |frame| match frame {
        ServerMessage::SessionExited { session_id: exited, exit_code, signal } => {
            Some((exited, exit_code, signal))
        }
        _ => None,
    })
    .await;
    assert_eq!(exited, (session_id, None, None));

    // The task ended by returning, with the session unwired everywhere. The
    // session's slot is a field of the registry entry and goes with it.
    let joined = gate.join_reader_by(join_deadline()).await;
    assert!(matches!(joined, ReaderJoin::Joined), "{joined:?}");
    assert!(gate.is_finalized() && gate.is_cancelled());
    assert!(!live_sessions.read().await.contains_key(&session_id), "the entry was left behind");
    assert!(!lock_sinks(&sinks).is_attached(&writer), "the window is still attached");
    assert_eq!(workspace_manager.read().await.window_for_session(session_id), None);
}

#[test]
fn a_panic_is_logged_with_the_text_it_carried() {
    let literal: Box<dyn std::any::Any + Send> = Box::new("index out of bounds");
    let formatted: Box<dyn std::any::Any + Send> = Box::new(String::from("len is 3"));
    let other: Box<dyn std::any::Any + Send> = Box::new(7u8);
    assert_eq!(panic_text(literal.as_ref()), "index out of bounds");
    assert_eq!(panic_text(formatted.as_ref()), "len is 3");
    assert_eq!(panic_text(other.as_ref()), "panic with a non-text payload");
}
