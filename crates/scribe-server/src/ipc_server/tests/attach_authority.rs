//! An attach waits before it installs its sink: for the session's replay
//! order, for a replay build slot, for the build. The connection's right to
//! the session can end while it waits, and the sink must then not go in.

use super::*;
use std::time::Duration;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(3);

/// A shared window whose remote guest has asked to attach the left session
/// again, with that attach parked just before its sink goes in.
struct ParkedAttach {
    fixture: TransferFixture,
    guest: TransferViewerFixture,
    /// Held: the attach is waiting for it. Dropping it lets the attach go on.
    order: tokio::sync::OwnedMutexGuard<()>,
    attach: tokio::task::JoinHandle<()>,
}

async fn parked_guest_attach() -> ParkedAttach {
    let fixture = transfer_fixture([None, None]).await;
    let guest = add_transfer_viewer(&fixture).await;
    let id = fixture.left_session;
    let order = {
        let sessions = fixture.server.live_sessions.read().await;
        Arc::clone(&lock_sinks(&sessions[&id].handles.client_writer).replay_order)
    };
    let held = Arc::clone(&order).lock_owned().await;
    let waiting = Arc::strong_count(&order);

    let (server, writer, window_id) =
        (fixture.server.clone(), Arc::clone(&guest.writer), fixture.source_window);
    let attach = tokio::spawn(async move {
        let mut context =
            ClientDispatchContext { server: &server, writer: &writer, window_id, is_remote: true };
        handle_attach_sessions(&[id], &[], &mut context).await;
    });
    // The attach task takes its own handle on the order lock just before it
    // waits for it.
    timeout(LIMIT, async {
        while Arc::strong_count(&order) == waiting {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("the attach never reached its replay order");
    tokio::time::sleep(Duration::from_millis(20)).await;
    ParkedAttach { fixture, guest, order: held, attach }
}

impl ParkedAttach {
    /// Let the parked attach finish and require that it left the guest off
    /// the session: no sink, no attachment, and no replay of it sent.
    async fn finish_and_expect_nothing_attached(mut self) {
        drop(self.order);
        timeout(LIMIT, self.attach).await.expect("the attach never finished").unwrap();

        let id = self.fixture.left_session;
        let live_sessions = &self.fixture.server.live_sessions;
        assert!(!has_sink(&self.fixture.server, id, &self.guest.writer).await, "a sink went in");
        assert!(!session_attached(live_sessions, id, &self.guest.writer).await);
        while let Ok(Ok(frame)) = timeout(
            Duration::from_millis(200),
            read_message::<ServerMessage, _>(&mut self.guest.client_read),
        )
        .await
        {
            let replayed = matches!(
                &frame,
                ServerMessage::SessionReplay { session_id, .. }
                | ServerMessage::SessionCreated { session_id, .. } if *session_id == id
            );
            assert!(!replayed, "the guest was sent the session after losing it: {frame:?}");
        }
    }
}

/// The window goes back to single control while a guest's attach is queued.
/// The switch removes the guest from the share and takes its sinks out; the
/// queued attach used to put one straight back and be admitted.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach is authorized again when its sink goes in]]
#[tokio::test]
async fn an_attach_queued_across_a_switch_to_single_control_installs_nothing() {
    let parked = parked_guest_attach().await;

    reconcile_shares_for_mode_change(&parked.fixture.server, SharingSnapshot::default()).await;

    parked.finish_and_expect_nothing_attached().await;
}

/// The owner of a shared window disconnects while a guest's attach is queued.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach is authorized again when its sink goes in]]
#[tokio::test]
async fn an_attach_queued_across_the_owner_leaving_installs_nothing() {
    let parked = parked_guest_attach().await;
    let (window, owner) = (parked.fixture.source_window, Arc::clone(&parked.fixture.writer));

    detach_client_window(window, &parked.fixture.server, &owner, false).await;

    parked.finish_and_expect_nothing_attached().await;
}

/// The session's workspace moves to another window while a guest's attach is
/// queued. The guest has no part in that window, and an attach admitted there
/// would pass `Subscribe`, `RequestSnapshot` and a clipboard answer, which
/// check only membership of the guest's own window and the attachment.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach is authorized again when its sink goes in]]
#[tokio::test]
async fn an_attach_queued_across_a_workspace_transfer_installs_nothing() {
    let mut parked = parked_guest_attach().await;
    let workspace = parked.fixture.left_workspace;

    let moved = parked.fixture.run(31, workspace, WindowId::new()).await;
    assert_eq!(moved, WorkspaceTransferResult::Transferred);

    parked.finish_and_expect_nothing_attached().await;
}

/// The second line: a sink that went in while its connection still had the
/// window is removed, not admitted, when the batch is admitted after the
/// connection lost it.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach is authorized again when its sink goes in]]
#[tokio::test]
async fn admitting_a_connection_that_lost_its_window_removes_its_sink() {
    let fixture = transfer_fixture([None, None]).await;
    let guest = add_transfer_viewer(&fixture).await;
    let (id, live_sessions) = (fixture.left_session, &fixture.server.live_sessions);
    let authority = AttachAuthority {
        window_shares: Arc::clone(&fixture.server.window_shares),
        workspace_manager: Arc::clone(&fixture.server.workspace_manager),
        window_id: fixture.source_window,
        is_remote: true,
    };

    // Still a participant: admitted, and the sink stays.
    admit_attached_sessions(&authority, live_sessions, [id], &guest.writer).await;
    assert!(session_attached(live_sessions, id, &guest.writer).await);

    let mut shares = fixture.server.window_shares.write().await;
    shares.get_mut(&fixture.source_window).unwrap().remove_participant_by_writer(&guest.writer);
    drop(shares);
    admit_attached_sessions(&authority, live_sessions, [id], &guest.writer).await;
    assert!(!has_sink(&fixture.server, id, &guest.writer).await);
    assert!(has_sink(&fixture.server, id, &fixture.writer).await, "the owner's sink was touched");

    // A session another window owns is refused the same way.
    let other = fixture.right_session;
    fixture.server.workspace_manager.write().await.assign_session_to_window(WindowId::new(), other);
    admit_attached_sessions(&authority, live_sessions, [other], &fixture.writer).await;
    assert!(!has_sink(&fixture.server, other, &fixture.writer).await);
}

/// A create is an attach too: the creator's initial sink is admitted only if
/// the creator still has the window once the session has started.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach is authorized again when its sink goes in]]
#[tokio::test]
async fn a_creator_that_lost_its_window_is_not_left_attached_to_what_it_created() {
    let fixture = transfer_fixture([None, None]).await;
    let (writer, mut client) = ci_test_writer();
    let creator = Creator {
        writer: &writer,
        split_direction: None,
        resume_requested: false,
        seeded: true,
        handoff_latch: &fixture.server.handoff_latch,
    };
    let id = fixture.left_session;
    let ids = StartSessionIds {
        session: id,
        workspace: fixture.left_workspace,
        window: fixture.source_window,
    };
    let server = &fixture.server;
    {
        let sessions = server.live_sessions.read().await;
        let shares = server.window_shares.read().await;
        let mut wm = server.workspace_manager.write().await;
        let session = &sessions[&id];
        // Displaced during spawn: not even a temporary live sink may see startup bytes.
        assert!(!admit_created_session(&creator, ids, session, &shares, &mut wm));
        let output = ServerMessage::PtyOutput { session_id: id, data: b"startup".to_vec() };
        send_to_client(&session.handles.client_writer, Some(1), &output);
    }
    assert!(!has_sink(server, id, &writer).await);
    assert!(!session_attached(&server.live_sessions, id, &writer).await);
    writer.send(&ServerMessage::Bell { session_id: id });
    let refusal = next_frame(&mut client, "refusal").await;
    assert!(matches!(refusal, ServerMessage::Error { .. }), "{refusal:?}");
    assert!(matches!(next_frame(&mut client, "marker").await, ServerMessage::Bell { .. }));
}

/// A create refused at registration is answered by name, so its sender can
/// retire the pane it opened, and gives back the history it had claimed.
// @lat: [[protocol#Server Messages#Session Events#Create answers name their request]]
#[tokio::test]
async fn a_refused_create_keeps_the_recovered_history_for_retry() {
    let fixture = transfer_fixture([None, None]).await;
    let server = &fixture.server;
    let (mut snapshots, _) = serialize_live_for_handoff(&server.live_sessions).await;
    let replay = snapshots.pop().unwrap().session_replay.unwrap();
    let launch = "recovered";
    server.recovered_sessions.lock().unwrap().insert(launch.into(), Arc::unwrap_or_clone(replay));
    let (writer, mut client) = ci_test_writer();
    // Dispatch has already authorized the create, but this writer has since lost the window.
    let mut context = ClientDispatchContext {
        server,
        writer: &writer,
        window_id: fixture.source_window,
        is_remote: false,
    };
    let request =
        CreateSessionRequest::from_message(create_naming(Some(launch), "/bin/cat")).unwrap();
    handle_create_session(request, &mut context).await;
    assert_eq!(server.live_sessions.read().await.len(), 2);
    assert_eq!(
        server.workspace_manager.read().await.sessions_for_window(fixture.source_window).len(),
        2
    );
    assert!(server.recovered_sessions.lock().unwrap().contains_key(launch));
    writer.send(&ServerMessage::Bell { session_id: fixture.left_session });
    let refusal = next_frame(&mut client, "refusal").await;
    assert!(
        matches!(&refusal, ServerMessage::Error { create_launch_id: Some(id), .. } if id == launch),
        "{refusal:?}"
    );
    assert!(matches!(next_frame(&mut client, "marker").await, ServerMessage::Bell { .. }));
}

/// A create from a connection that no longer controls its window is refused
/// whether or not it names itself. A peer's launch id was cleared on arrival
/// and stays cleared in the refusal.
// @lat: [[protocol#Server Messages#Session Events#Create answers name their request]]
#[tokio::test]
async fn a_create_from_a_connection_that_lost_its_window_is_always_answered() {
    let fixture = transfer_fixture([None, None]).await;
    let (displaced, mut client) = ci_test_writer();
    for (is_remote, launch, echoed) in
        [(true, Some("peer"), None), (false, None, None), (false, Some("local"), Some("local"))]
    {
        let mut context = ClientDispatchContext {
            server: &fixture.server,
            writer: &displaced,
            window_id: fixture.source_window,
            is_remote,
        };
        dispatch_message(create_naming(launch, "/bin/cat"), &mut context).await;
        displaced.send(&ServerMessage::Bell { session_id: fixture.left_session });
        let refusal = next_frame(&mut client, "refusal").await;
        let ServerMessage::Error { create_launch_id, .. } = refusal else {
            panic!("a create from {launch:?} was not answered: {refusal:?}");
        };
        assert_eq!(create_launch_id.as_deref(), echoed);
        assert!(matches!(next_frame(&mut client, "marker").await, ServerMessage::Bell { .. }));
    }
    assert_eq!(fixture.server.live_sessions.read().await.len(), 2);
}

/// An upgrade lists the sessions it hands over once. A create that registered
/// after that was in nobody's list, and its shell died with this server.
// @lat: [[server#Server#Handoff#Creates during a handoff]]
#[tokio::test]
async fn a_create_that_meets_an_upgrade_is_refused_by_name_until_the_upgrade_fails() {
    let fixture = transfer_fixture([None, None]).await;
    let server = &fixture.server;
    let (mut snapshots, _) = serialize_live_for_handoff(&server.live_sessions).await;
    let replay = snapshots.pop().unwrap().session_replay.unwrap();
    server.recovered_sessions.lock().unwrap().insert("late".into(), Arc::unwrap_or_clone(replay));
    let (window_id, writer, mut client) = sole_controller_of_a_new_window(server, false).await;
    let mut context =
        ClientDispatchContext { server, writer: &writer, window_id, is_remote: false };
    let answer = |frame| match frame {
        ServerMessage::Error { message, create_launch_id } => Some((message, create_launch_id)),
        ServerMessage::SessionCreated { create_launch_id, .. } => {
            Some(("created".to_owned(), create_launch_id))
        }
        _ => None,
    };
    let refused = |launch: &str| {
        ("Scribe is upgrading. Try again in a moment.".to_owned(), Some(launch.to_owned()))
    };

    // The shell has been spawned and waits for the registry, which the
    // upgrade is reading, when the upgrade begins.
    let capture = server.live_sessions.read().await;
    let upgrade = async {
        // The create claims the history once its shell exists.
        while server.recovered_sessions.lock().unwrap().contains_key("late") {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        server.workspace_transfers.lock().await.begin_handoff();
        drop(capture);
    };
    let create = create_naming(Some("late"), "/bin/cat");
    let create = Box::pin(dispatch_message(create, &mut context));
    timeout(LIMIT, async { tokio::join!(create, upgrade) }).await.expect("the create hung");
    assert_eq!(next_frame_matching(&mut client, answer).await, refused("late"));
    assert_eq!(server.live_sessions.read().await.len(), 2, "a session the upgrade never listed");
    assert!(server.recovered_sessions.lock().unwrap().contains_key("late"));

    // While it runs, no shell is started at all: this one could not be.
    let early = create_naming(Some("early"), "/nonexistent/shell");
    dispatch_message(early, &mut context).await;
    assert_eq!(next_frame_matching(&mut client, answer).await, refused("early"));

    server.workspace_transfers.lock().await.abort_handoff();
    dispatch_message(create_naming(Some("after"), "/bin/cat"), &mut context).await;
    let after = next_frame_matching(&mut client, answer).await;
    assert_eq!(after, ("created".to_owned(), Some("after".to_owned())));
}

#[tokio::test]
async fn a_session_list_rechecks_the_recipient_after_branch_resolution() {
    let mut fixture = transfer_fixture([None, None]).await;
    let server = &fixture.server;
    let id = fixture.left_session;
    server.live_sessions.write().await.get_mut(&id).unwrap().meta.cwd = Some("/work/old".into());
    // Queue displacement behind the first snapshot's share guard. It wins
    // when the Git lookup releases the registries.
    let busy = server.workspace_manager.write().await;
    let list = handle_list_sessions(server, &fixture.writer, fixture.source_window, true);
    let displace = async {
        server.window_shares.write().await.remove(&fixture.source_window);
    };
    tokio::join!(biased; list, displace, async { drop(busy) });
    fixture.writer.send(&ServerMessage::Bell { session_id: id });
    assert!(matches!(
        next_frame(&mut fixture.client_read, "marker").await,
        ServerMessage::Bell { .. }
    ));
}

/// A re-home ends the attachment of every sink left on the moved session, not
/// only the participants' it removes. No sink should belong to a connection
/// outside both windows, since whatever removes a connection from its share
/// takes its sinks out; this is the backstop for one that does. The sink
/// stays, and its connection is no longer attached.
#[tokio::test]
async fn a_rehome_ends_the_attachment_of_a_sink_no_participant_owns() {
    let mut fixture = transfer_fixture([None, None]).await;
    let (displaced, _client) = ci_test_writer();
    let (id, workspace) = (fixture.left_session, fixture.left_workspace);
    attach_alongside(&fixture.server.live_sessions, id, &displaced).await;
    assert!(session_attached(&fixture.server.live_sessions, id, &displaced).await);

    let moved = fixture.run(32, workspace, WindowId::new()).await;
    assert_eq!(moved, WorkspaceTransferResult::Transferred);

    assert!(has_sink(&fixture.server, id, &displaced).await, "only participants are detached");
    assert!(!session_attached(&fixture.server.live_sessions, id, &displaced).await);
}

/// A takeover takes the displaced connection's sinks out, as its own
/// disconnect would. It used to leave them: a session the new controller
/// never attached, a background tab, went on streaming to the connection that
/// had lost the window, and stayed attached to it, until it hung up.
// @lat: [[server#Server#Sessions#Detach and Reattach#Attachment is read from the sink set]]
#[tokio::test]
async fn a_takeover_detaches_the_displaced_connection_from_every_session() {
    let mut fixture = transfer_fixture([None, None]).await;
    let (server, window) = (fixture.server.clone(), fixture.source_window);
    let sessions = [fixture.left_session, fixture.right_session];
    let take = |controller| HelloClaim {
        requested_window_id: Some(window),
        intent: ClaimIntent::Takeover,
        terminal_images: TerminalImageCapabilities::default(),
        controller,
    };

    let (peer, _peer_client) = ci_test_writer();
    let remote = ControllerIdentity::Remote { device_name: "peer".to_owned() };
    assert_eq!(handle_client_hello(take(&remote), &server, &peer).await, window);

    let notice = next_frame(&mut fixture.client_read, "the takeover notice").await;
    assert!(matches!(notice, ServerMessage::WindowTakenOver { .. }), "{notice:?}");
    for id in sessions {
        assert!(!has_sink(&server, id, &fixture.writer).await, "the displaced sink stayed");
        assert!(!session_attached(&server.live_sessions, id, &fixture.writer).await);
    }

    // The new controller attaches one session and leaves the other alone.
    let mut controller = ClientDispatchContext {
        server: &server,
        writer: &peer,
        window_id: window,
        is_remote: true,
    };
    handle_attach_sessions(&sessions[..1], &[], &mut controller).await;
    assert!(session_attached(&server.live_sessions, sessions[0], &peer).await);

    // The owner takes the window back on a new connection and attaches as
    // any connection does; the peer is detached in its turn.
    let (owner, _owner_client) = ci_test_writer();
    assert_eq!(
        handle_client_hello(take(&ControllerIdentity::Local), &server, &owner).await,
        window
    );
    assert!(!has_sink(&server, sessions[0], &peer).await);
    let mut reclaimed = ClientDispatchContext {
        server: &server,
        writer: &owner,
        window_id: window,
        is_remote: false,
    };
    handle_attach_sessions(&sessions, &[], &mut reclaimed).await;
    for id in sessions {
        assert!(session_attached(&server.live_sessions, id, &owner).await);
    }
}

/// The left session's `Term` and image seam, as its attach pipeline holds them.
async fn left_term_and_images(
    fixture: &TransferFixture,
) -> (
    Arc<Mutex<alacritty_terminal::Term<scribe_pty::event_listener::ScribeEventListener>>>,
    SessionImageState,
) {
    let sessions = fixture.server.live_sessions.read().await;
    let handles = &sessions[&fixture.left_session].handles;
    (Arc::clone(&handles.term), Arc::clone(&handles.terminal_images))
}

/// The gate holds its locks only while the sink goes in. A sever right behind
/// it takes the sink out again, and the attach must stop there: here it is
/// waiting for the `Term` to build its replay when the window goes back to
/// single control, and it used to finish the build and send the removed guest
/// the screen.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach is authorized again when its sink goes in]]
#[tokio::test]
async fn an_attach_severed_after_its_sink_went_in_sends_no_replay() {
    let fixture = transfer_fixture([None, None]).await;
    let mut guest = add_transfer_viewer(&fixture).await;
    let id = fixture.left_session;
    let (term, _images) = left_term_and_images(&fixture).await;
    let busy_term = term.lock().await;

    let (server, writer, window_id) =
        (fixture.server.clone(), Arc::clone(&guest.writer), fixture.source_window);
    let attach = tokio::spawn(async move {
        let mut context =
            ClientDispatchContext { server: &server, writer: &writer, window_id, is_remote: true };
        handle_attach_sessions(&[id], &[], &mut context).await;
    });
    // Announced, so the sink is in and the attach is waiting for the Term.
    loop {
        let frame = next_frame(&mut guest.client_read, "the attach announcement").await;
        if matches!(frame, ServerMessage::SessionCreated { session_id, .. } if session_id == id) {
            break;
        }
    }
    tokio::time::sleep(Duration::from_millis(20)).await;

    reconcile_shares_for_mode_change(&fixture.server, SharingSnapshot::default()).await;
    drop(busy_term);
    timeout(LIMIT, attach).await.expect("the attach never finished").unwrap();

    assert!(!has_sink(&fixture.server, id, &guest.writer).await);
    assert!(!session_attached(&fixture.server.live_sessions, id, &guest.writer).await);
    while let Ok(Ok(frame)) = timeout(
        Duration::from_millis(200),
        read_message::<ServerMessage, _>(&mut guest.client_read),
    )
    .await
    {
        assert!(
            !matches!(&frame, ServerMessage::SessionReplay { .. }),
            "the guest was sent the screen after losing the session"
        );
    }
}

/// The same for an exclusive attach, which also resizes: the owner's attach
/// is waiting for the `Term` to apply its geometry when a peer takes the
/// window over. The grid and the PTY keep the size they had, and the
/// displaced owner is sent nothing about the session.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach is authorized again when its sink goes in]]
#[tokio::test]
async fn a_displaced_controllers_attach_in_flight_resizes_nothing() {
    use alacritty_terminal::grid::Dimensions as _;

    let mut fixture = transfer_fixture([None, None]).await;
    let (server, window_id, id) =
        (fixture.server.clone(), fixture.source_window, fixture.left_session);
    let (term, images) = left_term_and_images(&fixture).await;
    let busy_term = term.lock().await;
    let before = (busy_term.columns(), busy_term.screen_lines());
    let wanted = TerminalSize { cols: 100, rows: 30, cell_width: 9, cell_height: 18 };
    assert_ne!(before, (100, 30), "the fixture must not start at the size the attach asks for");

    let owner = Arc::clone(&fixture.writer);
    let attach = tokio::spawn({
        let server = server.clone();
        async move {
            let mut context = ClientDispatchContext {
                server: &server,
                writer: &owner,
                window_id,
                is_remote: false,
            };
            handle_attach_sessions(&[id], &[wanted], &mut context).await;
        }
    });
    // The resize takes the image seam and then waits for the Term.
    timeout(LIMIT, async {
        while images.try_lock().is_ok() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("the attach never reached its resize");

    let (peer, _peer_client) = ci_test_writer();
    let take = HelloClaim {
        requested_window_id: Some(window_id),
        intent: ClaimIntent::Takeover,
        terminal_images: TerminalImageCapabilities::default(),
        controller: &ControllerIdentity::Remote { device_name: "peer".to_owned() },
    };
    assert_eq!(handle_client_hello(take, &server, &peer).await, window_id);
    drop(busy_term);
    timeout(LIMIT, attach).await.expect("the attach never finished").unwrap();

    let after = term.lock().await;
    assert_eq!((after.columns(), after.screen_lines()), before, "the grid was resized");
    let pty = rustix::termios::tcgetwinsize(fixture.slaves.first().unwrap()).unwrap();
    assert_ne!((pty.ws_col, pty.ws_row), (100, 30), "the PTY was resized");
    assert!(!session_attached(&server.live_sessions, id, &fixture.writer).await);
    let notice = next_frame(&mut fixture.client_read, "the takeover notice").await;
    assert!(matches!(notice, ServerMessage::WindowTakenOver { .. }), "{notice:?}");
    let more = timeout(
        Duration::from_millis(200),
        read_message::<ServerMessage, _>(&mut fixture.client_read),
    );
    assert!(more.await.is_err(), "the displaced owner was sent more about the session");
}

/// A takeover while the displaced controller's exclusive attach is still
/// queued. An exclusive attach replaces the session's whole sink set, so one
/// that went ahead after the takeover would throw the new controller's sink
/// out and put the displaced connection's in its place. The gate refuses it:
/// the new controller's sink stays and the displaced connection gets none.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach is authorized again when its sink goes in]]
#[tokio::test]
async fn a_displaced_controllers_queued_attach_leaves_the_new_controllers_sink() {
    let fixture = transfer_fixture([None, None]).await;
    let (server, window_id, id) =
        (fixture.server.clone(), fixture.source_window, fixture.left_session);
    let order = {
        let sessions = server.live_sessions.read().await;
        Arc::clone(&lock_sinks(&sessions[&id].handles.client_writer).replay_order)
    };
    let held = Arc::clone(&order).lock_owned().await;
    let waiting = Arc::strong_count(&order);

    let owner = Arc::clone(&fixture.writer);
    let attach = tokio::spawn({
        let server = server.clone();
        async move {
            let mut context = ClientDispatchContext {
                server: &server,
                writer: &owner,
                window_id,
                is_remote: false,
            };
            handle_attach_sessions(&[id], &[], &mut context).await;
        }
    });
    timeout(LIMIT, async {
        while Arc::strong_count(&order) == waiting {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("the attach never reached its replay order");
    tokio::time::sleep(Duration::from_millis(20)).await;

    // The peer takes the window and is attached to the session.
    let (peer, _peer_client) = ci_test_writer();
    let take = HelloClaim {
        requested_window_id: Some(window_id),
        intent: ClaimIntent::Takeover,
        terminal_images: TerminalImageCapabilities::default(),
        controller: &ControllerIdentity::Remote { device_name: "peer".to_owned() },
    };
    assert_eq!(handle_client_hello(take, &server, &peer).await, window_id);
    attach_sole_sink(&server.live_sessions.read().await[&id], &peer);

    drop(held);
    timeout(LIMIT, attach).await.expect("the attach never finished").unwrap();

    assert!(
        session_attached(&server.live_sessions, id, &peer).await,
        "the controller lost its sink"
    );
    assert!(!has_sink(&server, id, &fixture.writer).await, "the displaced connection got a sink");
}

/// Closing takes control of the window and nothing else. A window attaches
/// only the tabs it shows, so its controller may close one it never attached,
/// and is told when that session has ended. A connection that has lost the
/// window is refused, and a refused close changes nothing: the session keeps
/// running and keeps its window.
#[tokio::test]
async fn a_close_takes_control_of_the_window_and_not_an_attachment() {
    let fixture = transfer_fixture([None, None]).await;
    let (server, window_id, id) =
        (fixture.server.clone(), fixture.source_window, fixture.left_session);
    // A peer takes the window over and attaches nothing.
    let (peer, mut peer_client) = ci_test_writer();
    let take = HelloClaim {
        requested_window_id: Some(window_id),
        intent: ClaimIntent::Takeover,
        terminal_images: TerminalImageCapabilities::default(),
        controller: &ControllerIdentity::Remote { device_name: "peer".to_owned() },
    };
    assert_eq!(handle_client_hello(take, &server, &peer).await, window_id);

    // The displaced owner's close passed dispatch just before that.
    let displaced = ClientDispatchContext {
        server: &server,
        writer: &fixture.writer,
        window_id,
        is_remote: false,
    };
    handle_close_session(id, &displaced).await;
    assert!(server.live_sessions.read().await.contains_key(&id), "the session was closed");
    let owner = server.workspace_manager.read().await.window_for_session(id);
    assert_eq!(owner, Some(window_id), "a refused close took the session out of its window");

    let mut controller =
        ClientDispatchContext { server: &server, writer: &peer, window_id, is_remote: true };
    dispatch_message(ClientMessage::CloseSession { session_id: id }, &mut controller).await;
    assert!(!server.live_sessions.read().await.contains_key(&id), "the close did nothing");
    let exited = |frame| {
        matches!(frame, ServerMessage::SessionExited { session_id, .. } if session_id == id)
            .then_some(())
    };
    next_frame_matching(&mut peer_client, exited).await;
}

/// A shell that ends by itself in a tab the window never showed has no sink to
/// report on. The window hears it all the same, or the dead tab stays in its
/// strip.
#[tokio::test]
async fn a_shell_that_exits_in_a_tab_never_shown_is_reported_to_its_window() {
    let fixture = transfer_fixture([None, None]).await;
    let (server, id) = (fixture.server.clone(), fixture.left_session);
    // A client that has the window and has attached none of its tabs.
    let (writer, mut client) = ci_test_writer();
    let claim = HelloClaim {
        requested_window_id: Some(fixture.source_window),
        intent: ClaimIntent::Takeover,
        terminal_images: TerminalImageCapabilities::default(),
        controller: &ControllerIdentity::Local,
    };
    assert_eq!(handle_client_hello(claim, &server, &writer).await, fixture.source_window);
    assert!(!has_sink(&server, id, &writer).await);

    let handles = server.live_sessions.read().await[&id].exit_handles();
    let context = SessionExitContext {
        session_id: id,
        client_writer: &handles.client_writer,
        live_sessions: &server.live_sessions,
        window_shares: &server.window_shares,
        workspace_manager: &server.workspace_manager,
    };
    finalize_session_exit(&handles.exit_gate, context, ChildExit::UNKNOWN).await;
    let exited = |frame| {
        matches!(frame, ServerMessage::SessionExited { session_id, .. } if session_id == id)
            .then_some(())
    };
    next_frame_matching(&mut client, exited).await;
}

/// A session that belongs to no window is an orphan from this machine's own
/// windows. The owning machine's clients are offered it and may adopt it,
/// which is how it gets a window again. A remote peer is not offered it and
/// may not attach it, however it names it: the peer had no part in the window
/// it came from.
#[tokio::test]
async fn a_peer_is_never_offered_and_cannot_attach_a_session_no_window_owns() {
    let (elsewhere, _elsewhere_client) = ci_test_writer();
    let (id, live_sessions, _slaves) = live_session_with_sink(80, 24, &elsewhere).await;
    let shares = new_window_shares();
    let server = transfer_server_state(
        Arc::new(RwLock::new(WorkspaceManager::new(Vec::new()))),
        live_sessions,
        Arc::clone(&shares),
    );
    let listed = |frame: ServerMessage| match frame {
        ServerMessage::SessionList { sessions, .. } => Some(sessions.len()),
        _ => None,
    };

    for (is_remote, offered) in [(true, 0), (false, 1)] {
        let (writer, mut client) = ci_test_writer();
        let window_id = WindowId::new();
        let participant =
            if is_remote { remote_peer(&writer) } else { Participant::local(&writer) };
        shares.write().await.insert(window_id, WindowShare::new_single_controller(participant));
        let mut context =
            ClientDispatchContext { server: &server, writer: &writer, window_id, is_remote };

        dispatch_message(ClientMessage::ListSessions, &mut context).await;
        assert_eq!(next_frame_matching(&mut client, listed).await, offered, "remote={is_remote}");

        handle_attach_sessions(&[id], &[], &mut context).await;
        let attached = session_attached(&server.live_sessions, id, &writer).await;
        assert_eq!(attached, !is_remote, "remote={is_remote}");
    }
}

/// A server holding one running session that no window owns, filed under a
/// workspace, with a second workspace to move it to.
async fn server_with_an_orphan() -> (IpcServerState, SessionId, [WorkspaceId; 2], Vec<OwnedFd>) {
    let (elsewhere, _elsewhere_client) = ci_test_writer();
    let (id, live_sessions, slaves) = live_session_with_sink(80, 24, &elsewhere).await;
    let workspaces = [WorkspaceId::new(), WorkspaceId::new()];
    let mut manager = WorkspaceManager::new(Vec::new());
    manager.add_session(workspaces[0], id, None);
    manager.add_session(workspaces[1], SessionId::new(), None);
    let server =
        transfer_server_state(Arc::new(RwLock::new(manager)), live_sessions, new_window_shares());
    (server, id, workspaces, slaves)
}

/// A connection that alone controls a new window of `server`.
async fn sole_controller_of_a_new_window(
    server: &IpcServerState,
    is_remote: bool,
) -> (WindowId, SharedWriter, tokio::net::UnixStream) {
    let (writer, client) = ci_test_writer();
    let window_id = WindowId::new();
    let participant = if is_remote { remote_peer(&writer) } else { Participant::local(&writer) };
    let share = WindowShare::new_single_controller(participant);
    server.window_shares.write().await.insert(window_id, share);
    (window_id, writer, client)
}

// @lat: [[server#Server#Sessions#Detach and Reattach#Lossless Attach]]
#[tokio::test]
async fn an_exit_while_attach_waits_for_authority_installs_no_sink() {
    let (server, id, _, _slaves) = server_with_an_orphan().await;
    let (window_id, writer, mut client) = sole_controller_of_a_new_window(&server, false).await;
    let authority = AttachAuthority::of(&ClientDispatchContext {
        server: &server,
        writer: &writer,
        window_id,
        is_remote: false,
    });
    let handles = server.live_sessions.read().await[&id].exit_handles();
    let held = server.workspace_manager.write().await;
    let ids = [id];
    let attach = crate::attach_flow::attach_sessions(
        &ids,
        &[],
        &server.live_sessions,
        crate::attach_flow::AttachClientContext { writer: &writer, authority: &authority },
    );
    tokio::pin!(attach);
    assert!(futures_util::poll!(&mut attach).is_pending());
    // The worker holds the share read guard only after both replay waits.
    timeout(LIMIT, async {
        while server.window_shares.try_write().is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("attach never reached the workspace check");

    let exit = finalize_session_exit(
        &handles.exit_gate,
        SessionExitContext {
            session_id: id,
            client_writer: &handles.client_writer,
            live_sessions: &server.live_sessions,
            window_shares: &server.window_shares,
            workspace_manager: &server.workspace_manager,
        },
        ChildExit::UNKNOWN,
    );
    tokio::pin!(exit);
    let sessions = server.live_sessions.read().await;
    assert!(futures_util::poll!(&mut exit).is_pending());
    assert!(handles.exit_gate.is_finalized());
    assert!(listed_session_ids(&sessions, &held, (window_id, false)).is_empty());
    drop(sessions);
    // The exit has been sent before the finalizer needs the workspace guard.
    assert!(futures_util::poll!(&mut exit).is_pending());
    assert!(!server.live_sessions.try_read().unwrap().contains_key(&id));
    drop(held);
    timeout(LIMIT, exit).await.unwrap();
    assert!(timeout(LIMIT, attach).await.unwrap().is_empty());
    assert!(!lock_sinks(&handles.client_writer).contains(&writer));
    send_error(&writer, "after attach").await;
    let first = next_frame(&mut client, "the marker").await;
    assert!(matches!(first, ServerMessage::Error { .. }), "post-exit frame: {first:?}");
}

// @lat: [[server#Server#Sessions#Detach and Reattach#Lossless Attach]]
#[tokio::test]
async fn the_first_local_adopter_can_still_list_unowned_siblings() {
    let (server, id, _, _slaves) = server_with_an_orphan().await;
    let (other, _receiver) = ci_test_writer();
    let (sibling, more, _more_slaves) = live_session_with_sink(80, 24, &other).await;
    server.live_sessions.write().await.extend(more.write().await.drain());
    server.workspace_manager.write().await.add_session(WorkspaceId::new(), sibling, None);
    let (window_id, writer, _client) = sole_controller_of_a_new_window(&server, false).await;
    let listed = async |window, remote| {
        let sessions = server.live_sessions.read().await;
        let workspaces = server.workspace_manager.read().await;
        listed_session_ids(&sessions, &workspaces, (window, remote))
    };
    assert_eq!(listed(window_id, false).await.len(), 2);
    let mut context =
        ClientDispatchContext { server: &server, writer: &writer, window_id, is_remote: false };
    handle_attach_sessions(&[id], &[], &mut context).await;

    assert_eq!(listed(window_id, false).await, vec![id, sibling]);
    assert_eq!(listed(window_id, true).await, vec![id]);
    assert_eq!(server.workspace_manager.read().await.window_for_session(sibling), None);
    let next = WindowId::new();
    assert!(listed(next, false).await.is_empty());

    // Closing the adopter must leave the unclaimed sibling recoverable.
    server.live_sessions.write().await.remove(&id);
    {
        let mut workspaces = server.workspace_manager.write().await;
        workspaces.remove_session(id);
        workspaces.remove_window(window_id);
    }
    assert_eq!(listed(next, false).await, vec![sibling]);
    assert!(listed(next, true).await.is_empty());
}

/// The window that adopted one session of a windowless restore shows the others
/// as tabs without owning them. Its local client can close one, and is told
/// when the shell of one ends. A peer in that window, and any other window,
/// were never offered them.
// @lat: [[server#Server#Sessions#Detach and Reattach#Lossless Attach]]
#[tokio::test]
async fn a_tab_no_window_owns_closes_and_ends_for_the_window_it_is_listed_to() {
    let fixture = transfer_fixture([None, None]).await;
    let (server, window_id) = (fixture.server.clone(), fixture.source_window);
    let (closed, ended) = (fixture.left_session, fixture.right_session);
    let close = ClientMessage::CloseSession { session_id: closed };
    let (writer, mut client) = ci_test_writer();
    let claim = HelloClaim {
        requested_window_id: Some(window_id),
        intent: ClaimIntent::Takeover,
        terminal_images: TerminalImageCapabilities::default(),
        controller: &ControllerIdentity::Local,
    };
    assert_eq!(handle_client_hello(claim, &server, &writer).await, window_id);
    let (peer, mut peer_client) = ci_test_writer();
    let mut guest = remote_peer(&peer);
    guest.welcomed = true;
    server.window_shares.write().await.get_mut(&window_id).unwrap().add_participant(guest);
    {
        // What a restore leaves once the window has adopted a third session.
        let mut workspaces = server.workspace_manager.write().await;
        workspaces.assign_session_to_window(window_id, SessionId::new());
        workspaces.remove_session_from_window(closed);
        workspaces.remove_session_from_window(ended);
    }
    // Before any window has adopted one, they are listed to every empty local
    // window. A peer that controls an empty window has no part in that.
    let (remote, controller, _receiver) = sole_controller_of_a_new_window(&server, true).await;
    let as_controller = ClientDispatchContext {
        server: &server,
        writer: &controller,
        window_id: remote,
        is_remote: true,
    };
    handle_close_session(closed, &as_controller).await;
    server.workspace_manager.write().await.note_orphan_adoption(window_id);
    let (elsewhere, other, _other_client) = sole_controller_of_a_new_window(&server, false).await;

    for (sender, sent_from, is_remote) in
        [(&peer, window_id, true), (&other, elsewhere, false), (&writer, window_id, false)]
    {
        assert!(server.live_sessions.read().await.contains_key(&closed), "closed too early");
        let mut from = ClientDispatchContext {
            server: &server,
            writer: sender,
            window_id: sent_from,
            is_remote,
        };
        dispatch_message(close.clone(), &mut from).await;
    }
    assert!(!server.live_sessions.read().await.contains_key(&closed), "the close did nothing");
    let shares = server.window_shares.read().await;
    assert!(shares[&window_id].participant_for_writer(&peer).is_some(), "the share was ended");
    drop(shares);

    let handles = server.live_sessions.read().await[&ended].exit_handles();
    let context = SessionExitContext {
        session_id: ended,
        client_writer: &handles.client_writer,
        live_sessions: &server.live_sessions,
        window_shares: &server.window_shares,
        workspace_manager: &server.workspace_manager,
    };
    finalize_session_exit(&handles.exit_gate, context, ChildExit::UNKNOWN).await;
    for expected in [closed, ended] {
        let exited = |frame| {
            matches!(frame, ServerMessage::SessionExited { session_id, .. } if session_id == expected)
                .then_some(())
        };
        next_frame_matching(&mut client, exited).await;
    }
    send_error(&peer, "after both").await;
    let is_marker = |frame| match frame {
        ServerMessage::SessionExited { .. } => panic!("a peer was told of it"),
        ServerMessage::Error { .. } => Some(()),
        _ => None,
    };
    next_frame_matching(&mut peer_client, is_marker).await;
}

/// The workspace `server` files `session` under.
async fn filed_under(server: &IpcServerState, session: SessionId) -> Option<WorkspaceId> {
    let (workspaces, ..) = server.workspace_manager.read().await.serialize_for_handoff();
    workspaces.iter().find(|workspace| workspace.session_ids.contains(&session)).map(|w| w.id)
}

/// The frames that name a session without attaching to it ask the same
/// ownership question as an attach. A peer naming a session no window owns
/// used to be taken as its owner: `MirrorViewport` made it the session's
/// mirror viewer, and `MoveSession` let it re-file the session into any
/// workspace, from which the next restore would hand the session to that
/// workspace's window. Both are refused for a peer and still work locally.
#[tokio::test]
async fn a_peer_can_neither_mirror_nor_refile_a_session_no_window_owns() {
    let (server, id, [filed, other], _slaves) = server_with_an_orphan().await;
    let mirror_feed = |frame: &ServerMessage| matches!(frame, ServerMessage::MirrorFeed { .. });
    let viewport = ClientMessage::MirrorViewport { session_id: id, size: TerminalSize::default() };
    let refile = ClientMessage::MoveSession { session_id: id, target_workspace: other };

    let (window_id, peer, mut peer_client) = sole_controller_of_a_new_window(&server, true).await;
    let mut as_peer =
        ClientDispatchContext { server: &server, writer: &peer, window_id, is_remote: true };
    dispatch_message(viewport.clone(), &mut as_peer).await;
    dispatch_message(refile.clone(), &mut as_peer).await;
    send_error(&peer, "sent after both refusals").await;
    let first = next_frame(&mut peer_client, "the marker").await;
    assert!(matches!(first, ServerMessage::Error { .. }), "the peer was answered: {first:?}");
    assert_eq!(filed_under(&server, id).await, Some(filed), "a peer re-filed an orphan");

    let (local_window, local, mut local_client) =
        sole_controller_of_a_new_window(&server, false).await;
    let mut as_local = ClientDispatchContext {
        server: &server,
        writer: &local,
        window_id: local_window,
        is_remote: false,
    };
    dispatch_message(viewport, &mut as_local).await;
    let feed = next_frame(&mut local_client, "the mirror's feed state").await;
    assert!(mirror_feed(&feed), "{feed:?}");
    dispatch_message(refile, &mut as_local).await;
    assert_eq!(filed_under(&server, id).await, Some(other));
}

/// A peer files its session only under a workspace of its own window, and a
/// session that leaves the window while the move waits stays where it went.
#[tokio::test]
async fn a_move_is_checked_against_the_window_when_it_is_carried_out() {
    let fixture = transfer_fixture([None, None]).await;
    let (server, window_id, id) = (&fixture.server, fixture.source_window, fixture.left_session);
    let hosts = WorkspaceId::new();
    {
        let mut workspaces = server.workspace_manager.write().await;
        let session = SessionId::new();
        workspaces.add_session(hosts, session, None);
        workspaces.assign_session_to_window(WindowId::new(), session);
    }
    let (peer, _peer_client) = ci_test_writer();
    let share = WindowShare::new_single_controller(remote_peer(&peer));
    server.window_shares.write().await.insert(window_id, share);
    let mut context = ClientDispatchContext { server, writer: &peer, window_id, is_remote: true };
    let refile = |target_workspace| ClientMessage::MoveSession { session_id: id, target_workspace };

    dispatch_message(refile(hosts), &mut context).await;
    let home = Some(fixture.left_workspace);
    assert_eq!(filed_under(server, id).await, home, "filed under another window's workspace");

    let busy = server.live_sessions.read().await;
    let leave = async {
        let mut workspaces = server.workspace_manager.write().await;
        workspaces.assign_session_to_window(WindowId::new(), id);
        drop(busy);
    };
    let queued = dispatch_message(refile(fixture.right_workspace), &mut context);
    tokio::join!(biased; queued, leave);
    assert_eq!(filed_under(server, id).await, home, "moved after it had left the window");

    // A takeover while the move waits leaves the window, the session and the
    // workspace where they were, but the peer is no longer the window's.
    server.workspace_manager.write().await.assign_session_to_window(window_id, id);
    let held = server.live_sessions.read().await;
    let take_over = async {
        let (owner, _owner_client) = ci_test_writer();
        let owners = WindowShare::new_single_controller(Participant::local(&owner));
        server.window_shares.write().await.insert(window_id, owners);
        drop(held);
    };
    let waiting = dispatch_message(refile(fixture.right_workspace), &mut context);
    tokio::join!(biased; waiting, take_over);
    assert_eq!(filed_under(server, id).await, home, "a displaced peer moved the session");
}

/// A local connection that attaches a session no window owns makes it a
/// session of its window. It used to stay unmapped: still attachable from
/// every other local window, and the tree its adopter reported was refused,
/// since a reported tree may only name the window's own sessions, so the
/// adopter's layout was not kept across a restart.
#[tokio::test]
async fn a_local_attach_of_a_session_no_window_owns_makes_it_the_windows() {
    let (server, id, [filed, _], _slaves) = server_with_an_orphan().await;
    let (window_id, adopter, _client) = sole_controller_of_a_new_window(&server, false).await;
    let mut context =
        ClientDispatchContext { server: &server, writer: &adopter, window_id, is_remote: false };

    handle_attach_sessions(&[id], &[], &mut context).await;

    assert!(session_attached(&server.live_sessions, id, &adopter).await);
    let owner = server.workspace_manager.read().await.window_for_session(id);
    assert_eq!(owner, Some(window_id), "the adopted session still belongs to no window");

    // Its window's tree may name it now, and is kept.
    let tree = transfer_leaf(filed, vec![id]);
    let report = ClientMessage::ReportWorkspaceTree { tree: tree.clone() };
    dispatch_message(report, &mut context).await;
    assert_eq!(server.workspace_manager.read().await.window_tree(window_id), Some(&tree));

    // And it is no other window's to attach.
    let (other_window, other, _other_client) =
        sole_controller_of_a_new_window(&server, false).await;
    let mut elsewhere = ClientDispatchContext {
        server: &server,
        writer: &other,
        window_id: other_window,
        is_remote: false,
    };
    handle_attach_sessions(&[id], &[], &mut elsewhere).await;
    assert!(!has_sink(&server, id, &other).await, "a second window attached an adopted session");
    assert!(session_attached(&server.live_sessions, id, &adopter).await);
}

/// Adopting a session gives it a window, which moves its input generation:
/// a phone's claim checked while it had none must not be granted afterwards.
/// Attaching it again changes nothing and moves nothing.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach moves the input generation only to end control]]
#[tokio::test]
async fn only_the_attach_that_adopts_a_session_moves_its_input_generation() {
    let (server, id, _, _slaves) = server_with_an_orphan().await;
    let authority = {
        let sessions = server.live_sessions.read().await;
        // No sink at all, or the attach would move it for displacing one.
        *lock_sinks(&sessions[&id].handles.client_writer) = AttachedSinks::default();
        Arc::clone(&sessions[&id].handles.input_authority)
    };
    let before = authority.lock().unwrap().generation();
    let (window_id, adopter, _client) = sole_controller_of_a_new_window(&server, false).await;
    let mut context =
        ClientDispatchContext { server: &server, writer: &adopter, window_id, is_remote: false };

    for _ in 0..2 {
        handle_attach_sessions(&[id], &[], &mut context).await;
        assert!(session_attached(&server.live_sessions, id, &adopter).await);
        assert_eq!(authority.lock().unwrap().generation(), before + 1);
    }
}

/// A shared window with its owner, a second local client that joined the
/// share, and a remote guest, all attached to the left session.
async fn shared_with_a_local_joiner()
-> (TransferFixture, TransferViewerFixture, SharedWriter, tokio::net::UnixStream) {
    let fixture = transfer_fixture([None, None]).await;
    let guest = add_transfer_viewer(&fixture).await;
    let (joiner, joiner_client) = ci_test_writer();
    {
        let mut shares = fixture.server.window_shares.write().await;
        let share = shares.get_mut(&fixture.source_window).expect("the fixture's share");
        share.add_participant(Participant::local(&joiner));
    }
    attach_alongside(&fixture.server.live_sessions, fixture.left_session, &joiner).await;
    (fixture, guest, joiner, joiner_client)
}

/// What a switch back to single control does to a share's members follows
/// spec 015 FR-017: remote participants are detached with a notice. A second
/// client of the owning machine that joined the share is not a peer and is
/// left as it is: still a member, still shown the session, with no new
/// attach and no typing, since it is not the controller.
// @lat: [[server#Remote Control#Sharing]]
#[tokio::test]
async fn a_switch_to_single_control_detaches_remote_guests_and_leaves_a_local_joiner() {
    let (fixture, guest, joiner, mut joiner_client) = shared_with_a_local_joiner().await;
    let (server, window_id, id) =
        (fixture.server.clone(), fixture.source_window, fixture.left_session);

    reconcile_shares_for_mode_change(&server, SharingSnapshot::default()).await;

    assert!(!has_sink(&server, id, &guest.writer).await, "the remote guest kept its sink");
    assert!(session_attached(&server.live_sessions, id, &joiner).await);
    let shares = server.window_shares.read().await;
    let share = shares.get(&window_id).expect("the share survives its mode change");
    assert!(share.participant_for_writer(&joiner).is_some(), "the local joiner left the share");
    assert!(share.participant_for_writer(&guest.writer).is_none());
    assert!(share.is_controlled_by(&fixture.writer));
    drop(shares);

    // It attaches nothing new: only the controller attaches now.
    let other = fixture.right_session;
    let mut context =
        ClientDispatchContext { server: &server, writer: &joiner, window_id, is_remote: false };
    handle_attach_sessions(&[other], &[], &mut context).await;
    assert!(!has_sink(&server, other, &joiner).await);
    // And it was not told the window was taken from it.
    while let Ok(Ok(frame)) =
        timeout(Duration::from_millis(200), read_message::<ServerMessage, _>(&mut joiner_client))
            .await
    {
        let told = matches!(
            frame,
            ServerMessage::WindowTakenOver { .. } | ServerMessage::ShareEnded { .. }
        );
        assert!(!told, "a local joiner was detached like a remote guest: {frame:?}");
    }
}

/// The owner of a shared window leaving ends the share for its remote guests,
/// which are told and detached. A local joiner keeps the sinks it has.
// @lat: [[server#Remote Control#Sharing]]
#[tokio::test]
async fn the_owner_leaving_detaches_remote_guests_and_leaves_a_local_joiner() {
    let (fixture, guest, joiner, _joiner_client) = shared_with_a_local_joiner().await;
    let (server, window_id, id) =
        (fixture.server.clone(), fixture.source_window, fixture.left_session);

    detach_client_window(window_id, &server, &fixture.writer, false).await;

    assert!(!has_sink(&server, id, &guest.writer).await, "the remote guest kept its sink");
    assert!(has_sink(&server, id, &joiner).await, "the local joiner lost its sink");
}
