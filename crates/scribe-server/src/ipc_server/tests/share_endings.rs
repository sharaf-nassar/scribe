//! What a remote desktop is told, and is left with, when the owning machine's
//! view of a window they share goes away.
//!
//! The window is one the remote desktop created and the owning machine then
//! opened, unless a test says otherwise. Whatever happens the remote must end
//! in one of two states: still in the window, with output, input and control,
//! or out of it, told why and then displaced, with nothing left attached.

use super::clipboard_target::{Adopted, adopted, allowing, program_reads, remote, unheld_window};
use super::reader_replies::{Asked, Controller, WRITE};
use super::*;

const SILENCE: std::time::Duration = std::time::Duration::from_millis(300);

/// Everything `desktop` is sent until it has been sent nothing for a while.
async fn told(desktop: &mut Controller) -> Vec<ServerMessage> {
    told_on(&mut desktop.client).await
}

/// Everything sent down `client` until nothing is for a while.
async fn told_on(client: &mut tokio::net::UnixStream) -> Vec<ServerMessage> {
    let mut frames = Vec::new();
    while let Ok(frame) = tokio::time::timeout(SILENCE, read_message(client)).await {
        frames.push(frame.unwrap());
    }
    frames
}

/// The frames a desktop learns its place in the window from, by name.
fn standing(frames: &[ServerMessage]) -> Vec<String> {
    frames
        .iter()
        .filter_map(|frame| match frame {
            ServerMessage::ShareRoster { participants, .. } => {
                Some(format!("roster of {}", participants.len()))
            }
            ServerMessage::ShareEnded { reason, .. } => Some(format!("ended: {reason:?}")),
            ServerMessage::WindowTakenOver { .. } => Some("displaced".to_owned()),
            ServerMessage::WindowClosed { .. } => Some("closed".to_owned()),
            ServerMessage::QuitRequested => Some("quit".to_owned()),
            ServerMessage::SessionExited { .. } => Some("exited".to_owned()),
            _ => None,
        })
        .collect()
}

/// Whether `desktop` is still in the window: of its share, and attached to its
/// left session with a sink.
async fn is_in_the_window(desktop: &Controller, session: SessionId) -> (bool, bool) {
    let server = &desktop.server;
    let window = desktop.window_id;
    let member =
        connection_may_attach(&server.window_shares, window, &desktop.writer).await.is_some();
    let sessions = server.live_sessions.read().await;
    let attached = sessions
        .get(&session)
        .is_some_and(|live| lock_sinks(&live.handles.client_writer).contains(&desktop.writer));
    (member, attached)
}

/// The owning machine only opened a view of a window the remote user was
/// working in, so that client crashing, being updated or losing its connection
/// takes the view away and nothing else. The remote is told who is left, and
/// goes on with output, input, control of the window and its copies.
// @lat: [[server#Remote Control#Sharing#When the owning machine's view goes]]
#[tokio::test]
async fn a_remote_keeps_the_window_it_created_when_the_owning_machines_view_drops() {
    let Adopted { fixture, mut program, mut laptop, mut owner } = adopted(allowing()).await;
    let session = fixture.left_session;
    owner.types(session).await;
    told(&mut laptop).await;

    detach_client_window(owner.window_id, &fixture.server, &owner.writer, false).await;

    assert_eq!(standing(&told(&mut laptop).await), ["roster of 1"]);
    assert_eq!(is_in_the_window(&laptop, session).await, (true, true));
    assert_eq!(is_in_the_window(&owner, session).await, (false, false), "a dead sink was left");
    let shares = fixture.server.window_shares.read().await;
    assert!(shares[&laptop.window_id].is_controlled_by(&laptop.writer), "nobody controls it");
    drop(shares);

    program.write_all(b"still here").await.unwrap();
    let output = told(&mut laptop).await;
    assert!(output.iter().any(|frame| matches!(frame, ServerMessage::PtyOutput { .. })));
    let data = b"typed after".to_vec();
    let key = ClientMessage::KeyInput {
        session_id: session,
        data,
        dismisses_attention: false,
        generation: None,
    };
    laptop.sends(key).await;
    program_reads(&mut program, b"typed after").await;
    program.write_all(WRITE).await.unwrap();
    assert_eq!(laptop.asked().await, Asked::Write);
    assert!(owner.is_left_alone().await, "the copy also went to the client that left");
}

/// The owning machine comes back to that window with a plain claim naming it,
/// which is what a restore or a redial sends. It used to be answered with a
/// different, empty window, because the one it named was connected. It rejoins
/// the share, and still learns which other windows to reopen. A second local
/// client making the same claim is not taken for the owner coming back.
// @lat: [[server#Remote Control#Sharing#When the owning machine's view goes]]
#[tokio::test]
async fn the_owning_machine_comes_back_to_the_window_it_left() {
    let Adopted { fixture, program: _program, mut laptop, owner } = adopted(allowing()).await;
    detach_client_window(owner.window_id, &fixture.server, &owner.writer, false).await;
    let other = WindowId::new();
    {
        let mut manager = fixture.server.workspace_manager.write().await;
        manager.assign_session_to_window(other, SessionId::new());
    }
    told(&mut laptop).await;

    let claim = || HelloClaim {
        requested_window_id: Some(owner.window_id),
        intent: ClaimIntent::Plain,
        terminal_images: TerminalImageCapabilities::default(),
        controller: &ControllerIdentity::Local,
    };
    let (back, mut back_client) = ci_test_writer();
    assert_eq!(handle_client_hello(claim(), &fixture.server, &back).await, owner.window_id);
    let welcome = next_frame(&mut back_client, "the welcome").await;
    assert!(
        matches!(&welcome, ServerMessage::Welcome { other_windows, .. } if *other_windows == [other]),
        "{welcome:?}"
    );
    assert_eq!(standing(&told(&mut laptop).await), ["roster of 2"]);

    let (second, _second_client) = ci_test_writer();
    assert_ne!(handle_client_hello(claim(), &fixture.server, &second).await, owner.window_id);
}

/// Quitting Scribe on the owning machine ends its shares, whoever started
/// them. The remote is told so when that client goes, and can claim the window
/// again: its sessions kept running and nobody holds it.
// @lat: [[server#Remote Control#Sharing#When the owning machine's view goes]]
#[tokio::test]
async fn quitting_on_the_owning_machine_ends_the_share_and_leaves_the_window_to_reclaim() {
    let Adopted { fixture, program: _program, mut laptop, mut owner } = adopted(allowing()).await;
    told(&mut laptop).await;
    told(&mut owner).await;

    owner.sends(ClientMessage::QuitAll).await;
    assert_eq!(standing(&told(&mut owner).await), ["quit"]);
    assert_eq!(standing(&told(&mut laptop).await), Vec::<String>::new(), "asked to quit too");
    detach_client_window(owner.window_id, &fixture.server, &owner.writer, false).await;

    assert_eq!(standing(&told(&mut laptop).await), ["ended: OwnerClosed", "displaced"]);
    assert_eq!(is_in_the_window(&laptop, fixture.left_session).await, (false, false));

    let mut again = Controller::joins(&fixture, remote(), ClaimIntent::Takeover).await;
    assert_eq!(is_in_the_window(&again, fixture.left_session).await, (true, true));
    assert_eq!(standing(&told(&mut again).await), ["roster of 1"]);
}

/// A quit is about the owning machine's app. A remote desktop alone in a
/// window is neither asked to exit nor put out of it.
// @lat: [[server#Remote Control#Sharing#When the owning machine's view goes]]
#[tokio::test]
async fn a_quit_leaves_a_remote_alone_in_its_window() {
    let Adopted { fixture, program: _program, mut laptop, owner } = adopted(allowing()).await;
    detach_client_window(owner.window_id, &fixture.server, &owner.writer, false).await;
    told(&mut laptop).await;

    handle_quit_all(WindowId::new(), &fixture.server.window_shares).await;

    assert_eq!(standing(&told(&mut laptop).await), Vec::<String>::new());
    assert_eq!(is_in_the_window(&laptop, fixture.left_session).await, (true, true));
}

/// Kill Window ends the window's sessions, for everyone. A remote desktop used
/// to be sent only the sessions' exits, and its window closed itself on the
/// last one without a word. It is told first that the window was closed, and
/// is out of it before the sessions end.
// @lat: [[server#Remote Control#Sharing#When the owning machine's view goes]]
#[tokio::test]
async fn closing_a_window_tells_the_remotes_in_it_before_its_sessions_end() {
    let Adopted { fixture, program: _program, mut laptop, mut owner } = adopted(allowing()).await;
    told(&mut laptop).await;
    told(&mut owner).await;

    owner.sends(ClientMessage::CloseWindow { window_id: owner.window_id }).await;

    assert_eq!(standing(&told(&mut laptop).await), ["ended: WindowClosed", "displaced"]);
    assert_eq!(is_in_the_window(&laptop, fixture.left_session).await, (false, false));
    let closed = standing(&told(&mut owner).await);
    assert_eq!(closed.first().map(String::as_str), Some("closed"), "{closed:?}");
}

/// Closing the last tab closes the window, and to the remotes in it that is
/// what happened. Closing one of several is theirs to see like any exit.
// @lat: [[server#Remote Control#Sharing#When the owning machine's view goes]]
#[tokio::test]
async fn closing_a_windows_last_session_tells_the_remotes_the_window_closed() {
    let Adopted { fixture, program: _program, mut laptop, owner } = adopted(allowing()).await;
    let both = vec![fixture.left_session, fixture.right_session];
    owner.sends(ClientMessage::AttachSessions { session_ids: both, dimensions: Vec::new() }).await;
    told(&mut laptop).await;

    owner.sends(ClientMessage::CloseSession { session_id: fixture.right_session }).await;
    assert_eq!(is_in_the_window(&laptop, fixture.left_session).await, (true, true));
    // The laptop lists that tab but never showed it.
    assert_eq!(standing(&told(&mut laptop).await), ["exited"]);

    owner.sends(ClientMessage::CloseSession { session_id: fixture.left_session }).await;
    assert_eq!(standing(&told(&mut laptop).await), ["ended: WindowClosed", "displaced"]);
}

/// A window the owning machine opened and shared is its own: its client
/// leaving, for whatever reason, ends the share for the guests, as it does for
/// a window that became the owning machine's when it took sole control of it.
// @lat: [[server#Remote Control#Sharing#When the owning machine's view goes]]
#[tokio::test]
async fn a_share_of_the_owning_machines_own_window_ends_with_its_client() {
    let Adopted { fixture, program: _program, laptop, owner } = adopted(allowing()).await;
    let switch = |mode| {
        let snapshot = SharingSnapshot { mode, ..SharingSnapshot::default() };
        reconcile_shares_for_mode_change(&fixture.server, snapshot)
    };
    switch(scribe_config::SharingMode::SingleController).await;
    assert_eq!(is_in_the_window(&laptop, fixture.left_session).await, (false, false));
    switch(scribe_config::SharingMode::FreeForAll).await;
    let mut guest = Controller::joins(&fixture, remote(), ClaimIntent::Plain).await;
    told(&mut guest).await;

    detach_client_window(owner.window_id, &fixture.server, &owner.writer, false).await;

    assert_eq!(standing(&told(&mut guest).await), ["ended: OwnerClosed", "displaced"]);
    assert_eq!(is_in_the_window(&guest, fixture.left_session).await, (false, false));
}

/// Losing the window takes a tab mirror the remote had open with it: its feed
/// is output of a session that is no longer the remote's to watch.
// @lat: [[server#Remote Control#Sharing#When the owning machine's view goes]]
#[tokio::test]
async fn a_remote_put_out_of_the_window_loses_its_tab_mirror() {
    let Adopted { fixture, program: _program, laptop, owner } = adopted(allowing()).await;
    let size = TerminalSize { cols: 80, rows: 24, ..TerminalSize::default() };
    laptop.sends(ClientMessage::MirrorViewport { session_id: fixture.left_session, size }).await;
    assert!(!fixture.server.mirror_streams.lock().await.is_empty(), "no mirror was opened");

    owner.sends(ClientMessage::QuitAll).await;
    detach_client_window(owner.window_id, &fixture.server, &owner.writer, false).await;

    assert!(fixture.server.mirror_streams.lock().await.is_empty(), "the feed outlived it");
}

/// Who started a share says who it outlives, not whose window it is: the
/// owning machine still dismisses its own CI runs in a window a remote desktop
/// created and is still in.
// @lat: [[protocol#Server Messages#CI Run State#Synchronized dismissal]]
#[tokio::test]
async fn the_owning_machine_dismisses_ci_in_a_window_a_remote_started() {
    let base = Path::new("/work");
    let repo = base.join("scribe");
    let window_id = WindowId::new();
    let mut manager = WorkspaceManager::new(vec![base.to_path_buf()]);
    add_ci_workspace(&mut manager, window_id, &repo.join("src"));
    let manager = Arc::new(RwLock::new(manager));
    let (host, _host_client) = ci_test_writer();
    let (guest, _guest_client) = ci_test_writer();
    let mut share = WindowShare::new(
        remote_peer(&guest),
        scribe_config::SharingMode::FreeForAll,
        scribe_config::ControlAcquisition::FreeClaim,
        None,
    );
    share.add_participant(ci_share(&host, true).participants.into_values().next().unwrap());
    assert!(share.outlives_owner() && share.is_owner_connection(&host));
    let shares = new_window_shares();
    shares.write().await.insert(window_id, share);
    let views = SharedCiViews::default();
    publish_ci_run_delta(&manager, &shares, &views, &repo, CiRunDelta::Set(ci_state("head-a")))
        .await;

    let dismissal = CiDismissRequest {
        window_id,
        writer: &host,
        is_remote: false,
        repo_root: repo.clone(),
        head_sha: "head-a".into(),
    };
    apply_ci_dismissal(&manager, &shares, &views, dismissal).await;

    assert_eq!(views.read().await.dismissed.get(&repo), Some(&vec!["head-a".to_owned()]));
}

/// `participant_limit` bounds the devices let in from outside. The owning
/// machine is not one of them: it opens a window a remote has filled, and comes
/// back to one, while a second device is refused.
// @lat: [[server#Remote Control#Sharing#When the owning machine's view goes]]
#[tokio::test]
async fn the_participant_limit_does_not_keep_the_owning_machine_out() {
    let fixture = unheld_window(allowing()).await;
    fixture.server.remote_control.sharing.lock().unwrap().participant_limit = Some(1);
    let session = fixture.left_session;
    let laptop = Controller::joins(&fixture, remote(), ClaimIntent::Plain).await;

    let opened = Controller::joins(&fixture, ControllerIdentity::Local, ClaimIntent::Join).await;
    assert_eq!(is_in_the_window(&opened, session).await, (true, true), "kept out on opening it");
    detach_client_window(opened.window_id, &fixture.server, &opened.writer, false).await;
    let back = Controller::joins(&fixture, ControllerIdentity::Local, ClaimIntent::Plain).await;
    assert_eq!(is_in_the_window(&back, session).await, (true, true), "kept out on coming back");

    let second = Controller::joins(&fixture, remote(), ClaimIntent::Plain).await;
    assert_eq!(
        is_in_the_window(&second, session).await,
        (false, false),
        "the limit let one more in"
    );
    assert_eq!(is_in_the_window(&laptop, session).await, (true, true));
}

/// Moving a window's last workspace into another window closes the emptied one.
/// A remote desktop in it is told so, as when the window is killed, instead of
/// the bare `WindowClosed` its client obeys by vanishing. A second client on
/// this machine, which can see where the workspace went, still gets that.
// @lat: [[server#Remote Control#Sharing#When the owning machine's view goes]]
#[tokio::test]
async fn moving_a_windows_last_workspace_away_tells_the_remotes_in_it() {
    let fixture = move_fixture(1, [None; 4]).await;
    let window = fixture.source_window;
    let session = fixture.sessions[0];
    let (guest, mut guest_client) = ci_test_writer();
    let (viewer, mut viewer_client) = ci_test_writer();
    {
        let mut shares = fixture.server.window_shares.write().await;
        let share = shares.get_mut(&window).unwrap();
        share.mode = scribe_config::SharingMode::FreeForAll;
        share.control = ControlState::FreeForAll;
        share.add_participant(remote_peer(&guest));
        share.add_participant(Participant::local(&viewer));
    }
    for writer in [&guest, &viewer] {
        attach_alongside(&fixture.server.live_sessions, session, writer).await;
    }

    let command = WorkspaceMoveCommand {
        move_id: 401,
        workspace_id: fixture.workspaces[0],
        target_window_id: fixture.target_window,
        target_workspace_id: fixture.workspaces[1],
        operation: WorkspaceMoveOperation::InsertAtEdge {
            edge: scribe_common::protocol::WorkspaceTreeEdge::Right,
        },
    };
    let mut context = ClientDispatchContext {
        server: &fixture.server,
        writer: &fixture.source_writer,
        window_id: window,
        is_remote: false,
    };
    handle_workspace_move(command, &mut context).await;

    assert!(!fixture.server.window_shares.read().await.contains_key(&window), "it did not close");
    assert_eq!(standing(&told_on(&mut guest_client).await), ["ended: WindowClosed", "displaced"]);
    assert_eq!(standing(&told_on(&mut viewer_client).await), ["closed"]);
    assert!(!has_sink(&fixture.server, session, &guest).await);
}

/// A takeover ends the displaced remote's tab mirror as it ends its output. The
/// feed went on, and with it the screen of a session it had lost.
// @lat: [[server#Remote Control#Sharing#When the owning machine's view goes]]
#[tokio::test]
async fn a_takeover_ends_the_displaced_remotes_tab_mirror() {
    let Adopted { fixture, program: _program, laptop, owner: _owner } = adopted(allowing()).await;
    let size = TerminalSize { cols: 80, rows: 24, ..TerminalSize::default() };
    laptop.sends(ClientMessage::MirrorViewport { session_id: fixture.left_session, size }).await;
    assert!(!fixture.server.mirror_streams.lock().await.is_empty(), "no mirror was opened");

    Controller::joins(&fixture, ControllerIdentity::Local, ClaimIntent::Takeover).await;

    assert!(fixture.server.mirror_streams.lock().await.is_empty(), "the feed outlived it");
}

/// The remote that started the window left it to the owning machine. Whoever
/// joins after that is a guest in the owning machine's window, which ends for
/// it with that machine's client.
// @lat: [[server#Remote Control#Sharing#When the owning machine's view goes]]
#[tokio::test]
async fn a_window_its_starter_left_to_the_owning_machine_is_that_machines() {
    let Adopted { fixture, program: _program, laptop, owner } = adopted(allowing()).await;
    detach_client_window(laptop.window_id, &fixture.server, &laptop.writer, false).await;
    let mut guest = Controller::joins(&fixture, remote(), ClaimIntent::Plain).await;
    told(&mut guest).await;

    detach_client_window(owner.window_id, &fixture.server, &owner.writer, false).await;

    assert_eq!(standing(&told(&mut guest).await), ["ended: OwnerClosed", "displaced"]);
}

/// Taking a window over does not make it one the taker started. The owning
/// machine's own window, taken by a remote and then shared, is still its own;
/// one a remote started is still that when another remote takes it.
// @lat: [[server#Remote Control#Sharing#When the owning machine's view goes]]
#[tokio::test]
async fn a_takeover_does_not_change_who_started_a_window() {
    let held_after = |fixture: TransferFixture| {
        Box::pin(async move {
            let server = &fixture.server;
            let mut taker = Controller::joins(&fixture, remote(), ClaimIntent::Takeover).await;
            let snapshot = SharingSnapshot {
                mode: scribe_config::SharingMode::FreeForAll,
                ..SharingSnapshot::default()
            };
            *server.remote_control.sharing.lock().unwrap() = snapshot;
            reconcile_shares_for_mode_change(server, snapshot).await;
            let owner =
                Controller::joins(&fixture, ControllerIdentity::Local, ClaimIntent::Join).await;
            told(&mut taker).await;
            detach_client_window(owner.window_id, server, &owner.writer, false).await;
            is_in_the_window(&taker, fixture.left_session).await.0
        })
    };

    // The fixture's window is the owning machine's, under take control.
    let own = transfer_fixture([None, None]).await;
    assert!(!held_after(own).await, "a takeover made the window the remote's");

    let started = unheld_window(allowing()).await;
    started.server.remote_control.sharing.lock().unwrap().mode =
        scribe_config::SharingMode::SingleController;
    Controller::joins(&started, remote(), ClaimIntent::Plain).await;
    assert!(held_after(started).await, "a takeover made the window the owning machine's");
}

/// Whether a session is the window's last is asked when the remotes are taken
/// out, not before: one filed while the close waited its turn keeps the window
/// open, and them in it.
// @lat: [[server#Remote Control#Sharing#When the owning machine's view goes]]
#[tokio::test]
async fn a_session_filed_while_the_last_one_closes_keeps_the_remotes_in() {
    let Adopted { fixture, program: _program, mut laptop, owner } = adopted(allowing()).await;
    let server = fixture.server.clone();
    let closing = fixture.left_session;
    server.workspace_manager.write().await.remove_session_from_window(fixture.right_session);
    told(&mut laptop).await;

    let shares = server.window_shares.write().await;
    let context = ClientDispatchContext {
        server: &server,
        writer: &owner.writer,
        window_id: owner.window_id,
        is_remote: false,
    };
    let close = handle_close_session(closing, &context);
    tokio::pin!(close);
    assert!(futures_util::poll!(&mut close).is_pending());
    let mut manager = server.workspace_manager.write().await;
    manager.assign_session_to_window(laptop.window_id, fixture.right_session);
    drop(manager);
    drop(shares);
    close.await;

    assert_eq!(standing(&told(&mut laptop).await), ["exited"]);
    let window = laptop.window_id;
    assert!(connection_may_attach(&server.window_shares, window, &laptop.writer).await.is_some());
}

/// A client from before this branch answers the kill banner by claiming the
/// window again. The id is dead: the claim lists no sessions, which such a
/// client takes as its last shell having exited and closes on, and leaves
/// nothing behind on this machine.
// @lat: [[server#Remote Control#Sharing#When the owning machine's view goes]]
#[tokio::test]
async fn claiming_a_window_that_was_killed_leaves_nothing_behind() {
    let Adopted { fixture, program: _program, laptop, owner } = adopted(allowing()).await;
    let window = owner.window_id;
    owner.sends(ClientMessage::CloseWindow { window_id: window }).await;
    assert!(!fixture.server.window_shares.read().await.contains_key(&window));
    detach_client_window(window, &fixture.server, &owner.writer, false).await;
    detach_client_window(window, &fixture.server, &laptop.writer, false).await;

    let mut again = Controller::joins(&fixture, remote(), ClaimIntent::Takeover).await;
    told(&mut again).await;
    again.sends(ClientMessage::ListSessions).await;
    let answer = told(&mut again).await;
    assert!(
        matches!(answer.as_slice(), [ServerMessage::SessionList { sessions, .. }] if sessions.is_empty()),
        "{answer:?}"
    );
    detach_client_window(window, &fixture.server, &again.writer, false).await;

    assert!(!fixture.server.window_shares.read().await.contains_key(&window));
    assert!(fixture.server.live_sessions.read().await.is_empty(), "a session was started for it");
    let windows = fixture.server.workspace_manager.read().await.window_ids_with_sessions();
    assert!(!windows.contains(&window));
}

/// The owning machine also comes back to a window it opened itself: a remote
/// took it over under take control, and sharing was then switched on. Who
/// started it decides nothing here, only that remotes alone share it.
// @lat: [[server#Remote Control#Sharing#When the owning machine's view goes]]
#[tokio::test]
async fn the_owning_machine_comes_back_to_its_own_window_once_it_is_shared() {
    let fixture = transfer_fixture([None, None]).await;
    let mut taker = Controller::joins(&fixture, remote(), ClaimIntent::Takeover).await;
    let snapshot = SharingSnapshot {
        mode: scribe_config::SharingMode::FreeForAll,
        ..SharingSnapshot::default()
    };
    *fixture.server.remote_control.sharing.lock().unwrap() = snapshot;
    reconcile_shares_for_mode_change(&fixture.server, snapshot).await;
    told(&mut taker).await;

    // Fails in here if the claim is answered with another window.
    let back = Controller::joins(&fixture, ControllerIdentity::Local, ClaimIntent::Plain).await;

    assert_eq!(is_in_the_window(&back, fixture.left_session).await, (true, true));
    assert_eq!(standing(&told(&mut taker).await), ["roster of 2"]);
}

/// A remote loses the window while its request to open a tab mirror is being
/// handled. The sweep that ends its mirrors finds none yet, and the viewer
/// went in behind it. Here the request is held at the mirror registry until
/// the remote is out of the share.
// @lat: [[server#Remote Control#Sharing#When the owning machine's view goes]]
#[tokio::test]
async fn a_mirror_opened_while_the_window_is_lost_does_not_stay() {
    let Adopted { fixture, program: _program, laptop, owner: _owner } = adopted(allowing()).await;
    let server = fixture.server.clone();
    let mirrors = server.mirror_streams.lock().await;
    let open = {
        let (server, writer, window_id) =
            (server.clone(), Arc::clone(&laptop.writer), laptop.window_id);
        let session_id = fixture.left_session;
        tokio::spawn(async move {
            let mut context = ClientDispatchContext {
                server: &server,
                writer: &writer,
                window_id,
                is_remote: true,
            };
            let size = TerminalSize { cols: 80, rows: 24, ..TerminalSize::default() };
            dispatch_message(ClientMessage::MirrorViewport { session_id, size }, &mut context)
                .await;
        })
    };
    tokio::time::sleep(SILENCE).await;
    let mut shares = server.window_shares.write().await;
    shares.get_mut(&laptop.window_id).unwrap().remove_participant_by_writer(&laptop.writer);
    drop(shares);
    drop(mirrors);
    open.await.unwrap();

    assert!(server.mirror_streams.lock().await.is_empty(), "the feed outlived the window");
}

/// A tab that moves to another window takes its mirror away from the
/// participants of the window it left, who may no longer watch it.
// @lat: [[server#Remote Control#Sharing#When the owning machine's view goes]]
#[tokio::test]
async fn a_mirror_of_a_tab_that_moved_away_ends() {
    let fixture = move_fixture(2, [None; 4]).await;
    let window = fixture.source_window;
    let session_id = fixture.sessions[0];
    let (guest, mut guest_client) = ci_test_writer();
    {
        let mut shares = fixture.server.window_shares.write().await;
        let share = shares.get_mut(&window).unwrap();
        share.mode = scribe_config::SharingMode::FreeForAll;
        share.control = ControlState::FreeForAll;
        share.add_participant(remote_peer(&guest));
    }
    let context = |writer, is_remote| ClientDispatchContext {
        server: &fixture.server,
        writer,
        window_id: window,
        is_remote,
    };
    let size = TerminalSize { cols: 80, rows: 24, ..TerminalSize::default() };
    let open = ClientMessage::MirrorViewport { session_id, size };
    dispatch_message(open, &mut context(&guest, true)).await;
    assert!(!fixture.server.mirror_streams.lock().await.is_empty(), "no mirror was opened");
    told_on(&mut guest_client).await;

    let command = WorkspaceMoveCommand {
        move_id: 402,
        workspace_id: fixture.workspaces[0],
        target_window_id: fixture.target_window,
        target_workspace_id: fixture.workspaces[2],
        operation: WorkspaceMoveOperation::Swap,
    };
    handle_workspace_move(command, &mut context(&fixture.source_writer, false)).await;

    assert!(
        fixture.server.workspace_manager.read().await.window_for_session(session_id)
            == Some(fixture.target_window),
        "the tab did not move"
    );
    assert!(fixture.server.mirror_streams.lock().await.is_empty(), "the feed outlived the move");
    assert!(
        told_on(&mut guest_client)
            .await
            .iter()
            .any(|frame| { matches!(frame, ServerMessage::MirrorFeed { available: false, .. }) })
    );
}

// @lat: [[server#Remote Control#Sharing#When the owning machine's view goes]]
#[tokio::test]
async fn closing_the_last_two_sessions_at_once_still_tells_the_remotes() {
    let Adopted { fixture, program: _program, mut laptop, owner } = adopted(allowing()).await;
    owner
        .sends(ClientMessage::AttachSessions {
            session_ids: vec![fixture.right_session],
            dimensions: Vec::new(),
        })
        .await;
    told(&mut laptop).await;
    tokio::join!(biased;
        owner.sends(ClientMessage::CloseSession { session_id: fixture.right_session }),
        owner.sends(ClientMessage::CloseSession { session_id: fixture.left_session }),
    );
    assert_eq!(standing(&told(&mut laptop).await), ["ended: WindowClosed", "displaced"]);
}

/// A closed session's exit is owed to who was in the window when the close
/// took it out. Between that and the exit funnel the laptop leaves, keeping
/// the sink no detach can find any more, and a newcomer joins that never saw
/// the session. Only the owner, still there, is told, and once.
// @lat: [[server#Sessions#PTY Reader Task]]
#[tokio::test]
async fn a_closed_sessions_exit_goes_only_to_who_saw_it_close_and_stayed() {
    let Adopted { fixture, program: _program, mut laptop, mut owner } = adopted(allowing()).await;
    let server = &fixture.server;
    let id = fixture.left_session;
    told(&mut laptop).await;
    told(&mut owner).await;
    let context = ClientDispatchContext {
        server,
        writer: &owner.writer,
        window_id: owner.window_id,
        is_remote: false,
    };
    let mut closed = take_for_close(&context, Some(id)).await.expect("the owner may close");
    let handles = closed.sessions.pop().expect("the closed session").1.exit_handles();

    detach_client_window(owner.window_id, server, &laptop.writer, false).await;
    let mut newcomer = Controller::joins(&fixture, remote(), ClaimIntent::Join).await;
    told(&mut newcomer).await;
    let exit_context = SessionExitContext {
        session_id: id,
        client_writer: &handles.client_writer,
        live_sessions: &server.live_sessions,
        window_shares: &server.window_shares,
        workspace_manager: &server.workspace_manager,
    };
    finalize_session_exit(&handles.exit_gate, exit_context, ChildExit::UNKNOWN).await;

    let exits = |frames: Vec<ServerMessage>| {
        frames.iter().filter(|frame| matches!(frame, ServerMessage::SessionExited { .. })).count()
    };
    assert_eq!(exits(told(&mut owner).await), 1, "the owner");
    assert_eq!(exits(told(&mut laptop).await), 0, "the laptop that left");
    assert_eq!(exits(told(&mut newcomer).await), 0, "the newcomer");
}

/// A shell ends by itself, and a close takes the session out of its window
/// before the exit funnel gets there. The funnel is the only one left to tell
/// the window, and each desktop in it is told once.
// @lat: [[server#Sessions#PTY Reader Task]]
#[tokio::test]
async fn a_close_that_overtakes_an_exit_leaves_nobody_untold() {
    let Adopted { fixture, program: _program, mut laptop, mut owner } = adopted(allowing()).await;
    let server = &fixture.server;
    let id = fixture.right_session;
    told(&mut laptop).await;
    told(&mut owner).await;
    let handles = server.live_sessions.read().await[&id].exit_handles();
    let context = SessionExitContext {
        session_id: id,
        client_writer: &handles.client_writer,
        live_sessions: &server.live_sessions,
        window_shares: &server.window_shares,
        workspace_manager: &server.workspace_manager,
    };
    let mut exit = Box::pin(finalize_session_exit(&handles.exit_gate, context, ChildExit::UNKNOWN));
    {
        // What `take_for_close` does, under the guard the funnel waits for.
        let mut sessions = server.live_sessions.write().await;
        assert!(futures_util::poll!(&mut exit).is_pending());
        sessions.remove(&id);
        let mut manager = server.workspace_manager.write().await;
        manager.remove_session(id);
        manager.remove_session_from_window(id);
        let shares = server.window_shares.read().await;
        let everyone = shares[&owner.window_id].participants.keys().copied().collect();
        handles.exit_gate.note_owed_exit(owner.window_id, everyone);
    }
    exit.await;
    for desktop in [&mut laptop, &mut owner] {
        let frames = told(desktop).await;
        let exits = frames.iter().filter(|f| matches!(f, ServerMessage::SessionExited { .. }));
        assert_eq!(exits.count(), 1);
    }
}

#[tokio::test]
async fn a_takeover_between_dispatch_and_close_preserves_the_new_controllers_sessions() {
    let fixture = transfer_fixture([None, None]).await;
    let server = &fixture.server;
    let old = Controller::joins(&fixture, remote(), ClaimIntent::Takeover).await;
    let window_id = old.window_id;
    let close = ClientMessage::CloseWindow { window_id };
    assert!(connection_may_type(&server.window_shares, window_id, &old.writer, &close).await);
    let next = Controller::joins(&fixture, remote(), ClaimIntent::Takeover).await;
    let context = ClientDispatchContext { server, writer: &old.writer, window_id, is_remote: true };
    // Even in the gap between changing the share and detaching the old sink,
    // neither the session close nor the window close may commit.
    attach_alongside(&server.live_sessions, fixture.left_session, &old.writer).await;
    handle_close_session(fixture.left_session, &context).await;
    handle_close_window(window_id, &context).await;
    assert_eq!(server.live_sessions.read().await.len(), 2);
    assert_eq!(is_in_the_window(&next, fixture.left_session).await, (true, true));
}

#[tokio::test]
async fn enabling_sharing_while_the_host_attaches_keeps_the_new_viewer() {
    let fixture = transfer_fixture([None, None]).await;
    let server = &fixture.server;
    let host = Controller::joins(&fixture, ControllerIdentity::Local, ClaimIntent::Takeover).await;
    let busy = server.workspace_manager.write().await;
    let id = fixture.left_session;
    let size = viewport(123, 37);
    let attach =
        host.sends(ClientMessage::AttachSessions { session_ids: vec![id], dimensions: vec![size] });
    tokio::pin!(attach);
    assert!(futures_util::poll!(&mut attach).is_pending());
    drop(busy);
    let snapshot = SharingSnapshot {
        mode: scribe_config::SharingMode::FreeForAll,
        ..SharingSnapshot::default()
    };
    *server.remote_control.sharing.lock().unwrap() = snapshot;
    reconcile_shares_for_mode_change(server, snapshot).await;
    let guest = Controller::joins(&fixture, remote(), ClaimIntent::Join).await;
    assert_eq!(is_in_the_window(&guest, id).await, (true, true));
    attach.await;
    assert_eq!(is_in_the_window(&guest, id).await, (true, true));
    let shares = server.window_shares.read().await;
    let owner = shares[&host.window_id].participant_for_writer(&host.writer).unwrap();
    assert_eq!(owner.viewports.get(&id), Some(&size));
}
