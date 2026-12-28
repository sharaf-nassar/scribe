use super::*;
use std::time::Duration;
use tokio::io::{AsyncReadExt as _, DuplexStream};
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(3);

fn remote_loop(
    fixture: &TransferFixture,
) -> (DuplexStream, remote::SeverSender, tokio::task::JoinHandle<LoopExit>) {
    let (client, mut reader) = tokio::io::duplex(64 * 1024);
    let (disconnect, signal) = tokio::sync::oneshot::channel();
    let server = fixture.server.clone();
    let writer = Arc::clone(&fixture.writer);
    let window = fixture.source_window;
    let task = tokio::spawn(async move {
        let conn = ConnState { server: &server, writer: &writer };
        Box::pin(run_client_message_loop(&mut reader, window, conn, Some(signal))).await
    });
    (client, disconnect, task)
}

async fn capture(fixture: &TransferFixture, id: SessionId) -> tokio::net::UnixStream {
    let (host, peer) = unix_stream_pair();
    socket2::SockRef::from(&host).set_send_buffer_size(4096).unwrap();
    let fd = scribe_pty::async_fd::AsyncPtyFd::new(host.into_std().unwrap().into()).unwrap();
    let (_, writer) = tokio::io::split(fd);
    let term = {
        let mut sessions = fixture.server.live_sessions.write().await;
        let session = sessions.get_mut(&id).unwrap();
        session.handles.pty_write = Arc::new(Mutex::new(writer));
        Arc::clone(&session.handles.term)
    };
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut *term.lock().await, b"\x1b[?1004h\x1b[?2004h");
    peer
}

fn key(session_id: SessionId, data: &[u8]) -> ClientMessage {
    ClientMessage::KeyInput {
        session_id,
        data: data.to_vec(),
        generation: None,
        dismisses_attention: false,
    }
}

async fn probe(client: &mut DuplexStream, fixture: &mut TransferFixture) {
    write_message(client, &ClientMessage::ListWindows).await.unwrap();
    let reply: ServerMessage =
        timeout(LIMIT, read_message(&mut fixture.client_read)).await.unwrap().unwrap();
    assert!(matches!(reply, ServerMessage::WindowList { .. }));
}

async fn expect_bytes(peer: &mut tokio::net::UnixStream, expected: &[u8]) {
    let mut bytes = vec![0; expected.len()];
    timeout(LIMIT, peer.read_exact(&mut bytes)).await.unwrap().unwrap();
    assert_eq!(bytes, expected);
}

#[tokio::test]
async fn blocked_paste_keeps_focus_keys_and_probes_moving_in_other_panes() {
    let mut fixture = transfer_fixture([None, None]).await;
    let (left, right) = (fixture.left_session, fixture.right_session);
    let mut blocked = capture(&fixture, left).await;
    let mut free = capture(&fixture, right).await;
    let writer = Arc::clone(&fixture.server.live_sessions.read().await[&left].handles.pty_write);
    let held = writer.lock().await;
    let (mut client, _sever, task) = remote_loop(&fixture);
    let text = "é".repeat(3000);
    let expected = format!("\x1b[200~{text}\x1b[201~\x1b[Oafter");
    for msg in [
        ClientMessage::PasteInput { session_id: left, text, generation: None },
        ClientMessage::FocusChanged { lost: Some(left), gained: Some(right) },
        key(left, b"after"),
        key(right, b"other"),
    ] {
        write_message(&mut client, &msg).await.unwrap();
    }
    probe(&mut client, &mut fixture).await;
    expect_bytes(&mut free, b"\x1b[Iother").await;
    assert!(
        fixture.server.live_sessions.try_write().unwrap()[&right]
            .handles
            .has_focus
            .load(Ordering::Relaxed)
    );
    drop(held);
    expect_bytes(&mut blocked, expected.as_bytes()).await;
    drop(client);
    assert!(matches!(timeout(LIMIT, task).await.unwrap().unwrap(), LoopExit::Disconnected));
}

#[tokio::test]
async fn queued_focus_keys_and_paste_do_not_cross_a_control_cycle() {
    let mut fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let mut peer = capture(&fixture, id).await;
    let (writer, authority) = {
        let sessions = fixture.server.live_sessions.read().await;
        (
            Arc::clone(&sessions[&id].handles.pty_write),
            Arc::clone(&sessions[&id].handles.input_authority),
        )
    };
    let held = writer.lock().await;
    let (mut client, _sever, task) = remote_loop(&fixture);
    for msg in [
        ClientMessage::FocusChanged { gained: Some(id), lost: None },
        key(id, b"old"),
        ClientMessage::PasteInput { session_id: id, text: "stale".into(), generation: None },
    ] {
        write_message(&mut client, &msg).await.unwrap();
    }
    probe(&mut client, &mut fixture).await;
    assert!(fixture.server.live_sessions.try_write().is_ok());
    authority.lock().unwrap().revoke();
    drop(held);
    write_message(&mut client, &key(id, b"new")).await.unwrap();
    expect_bytes(&mut peer, b"new").await;
    drop(client);
    timeout(LIMIT, task).await.unwrap().unwrap();
}

#[tokio::test]
async fn displaced_writer_cannot_start_input_after_the_pty_becomes_writable() {
    use futures_util::FutureExt as _;
    let mut fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let mut peer = capture(&fixture, id).await;
    let (writer, handoff) = {
        let sessions = fixture.server.live_sessions.read().await;
        (
            Arc::clone(&sessions[&id].handles.pty_write),
            Arc::clone(&sessions[&id].handles.input_handoff),
        )
    };
    // Fill the actual descriptor, leaving the writer mutex available.
    let mut held = writer.lock().await;
    let filler = vec![b'x'; MAX_KEY_INPUT_BYTES];
    let mut count = held.write(&filler).await.unwrap();
    while let Some(result) = held.write(&filler).now_or_never() {
        count += result.unwrap();
    }
    drop(held);
    let (mut client, _sever, task) = remote_loop(&fixture);
    write_message(&mut client, &key(id, b"displaced")).await.unwrap();
    probe(&mut client, &mut fixture).await;
    assert!(handoff.try_lock().is_err());
    fixture.server.window_shares.write().await.remove(&fixture.source_window);
    expect_bytes(&mut peer, &vec![b'x'; count]).await;
    let _finished = timeout(LIMIT, handoff.lock()).await.unwrap();
    assert_eq!(peer.try_read(&mut [0]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    drop(client);
    timeout(LIMIT, task).await.unwrap().unwrap();
}

#[tokio::test]
async fn sever_finishes_only_the_started_paste_without_replaying_a_prefix() {
    let mut fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let mut peer = capture(&fixture, id).await;
    let handoff = Arc::clone(&fixture.server.live_sessions.read().await[&id].handles.input_handoff);
    let (mut client, sever, task) = remote_loop(&fixture);
    let text = "abcdef".repeat(128 * 1024);
    let suffix = format!("{text}\x1b[201~\x1b[I");
    let paste = ClientMessage::PasteInput { session_id: id, text, generation: None };
    timeout(LIMIT, write_message(&mut client, &paste)).await.unwrap().unwrap();
    expect_bytes(&mut peer, b"\x1b[200~").await;
    write_message(&mut client, &key(id, b"discard")).await.unwrap();
    probe(&mut client, &mut fixture).await;
    sever.send(scribe_remote_core::session::Refusal::Disabled).unwrap();
    assert!(matches!(timeout(LIMIT, task).await.unwrap().unwrap(), LoopExit::Severed));
    assert!(handoff.try_lock().is_err());
    // A local participant's focus report must wait for the closing marker.
    let focus =
        handle_focus_changed(Some(id), None, &fixture.server.live_sessions, &fixture.writer);
    tokio::join!(biased; focus, expect_bytes(&mut peer, suffix.as_bytes()));
    assert!(handoff.try_lock().is_ok());
    assert_eq!(peer.try_read(&mut [0]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
}

#[tokio::test]
async fn eof_wins_when_a_queued_key_becomes_writable_at_disconnect() {
    let mut fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let peer = capture(&fixture, id).await;
    let writer = Arc::clone(&fixture.server.live_sessions.read().await[&id].handles.pty_write);
    let held = writer.lock().await;
    let (mut client, _sever, task) = remote_loop(&fixture);
    write_message(&mut client, &key(id, b"cancel")).await.unwrap();
    probe(&mut client, &mut fixture).await;
    // Both wakeups reach the same turn of the current-thread runtime.
    drop(client);
    drop(held);
    assert!(matches!(timeout(LIMIT, task).await.unwrap().unwrap(), LoopExit::Disconnected));
    assert_eq!(peer.try_read(&mut [0]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
}

#[tokio::test]
async fn sever_during_dispatch_drops_uncommitted_input_before_finishing_the_request() {
    let fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let peer = capture(&fixture, id).await;
    let (writer, handoff) = {
        let sessions = fixture.server.live_sessions.read().await;
        (
            Arc::clone(&sessions[&id].handles.pty_write),
            Arc::clone(&sessions[&id].handles.input_handoff),
        )
    };
    let held = writer.lock().await;
    let (mut client, mut reader) = tokio::io::duplex(4096);
    let (sever, signal) = tokio::sync::oneshot::channel();
    let conn = ConnState { server: &fixture.server, writer: &fixture.writer };
    let task = run_client_message_loop(&mut reader, fixture.source_window, conn, Some(signal));
    tokio::pin!(task);
    write_message(&mut client, &key(id, b"cancel")).await.unwrap();
    assert!(futures_util::poll!(&mut task).is_pending());
    assert!(handoff.try_lock().is_err());
    let busy = fixture.server.workspace_manager.write().await;
    write_message(&mut client, &ClientMessage::ListWindows).await.unwrap();
    assert!(futures_util::poll!(&mut task).is_pending());
    sever.send(scribe_remote_core::session::Refusal::Disabled).unwrap();
    drop(held);
    assert!(futures_util::poll!(&mut task).is_pending());
    assert!(handoff.try_lock().is_ok(), "revoked input still waiting behind dispatch");
    drop(busy);
    assert!(matches!(timeout(LIMIT, task).await.unwrap(), LoopExit::Severed));
    assert_eq!(peer.try_read(&mut [0]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
}

#[tokio::test]
async fn blocked_input_overflow_disconnects_without_writing_queued_keys() {
    let mut fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let peer = capture(&fixture, id).await;
    let (writer, handoff) = {
        let sessions = fixture.server.live_sessions.read().await;
        (
            Arc::clone(&sessions[&id].handles.pty_write),
            Arc::clone(&sessions[&id].handles.input_handoff),
        )
    };
    let held = writer.lock().await;
    let (mut client, _sever, task) = remote_loop(&fixture);
    timeout(LIMIT, async {
        for _ in 0..=1024 {
            write_message(&mut client, &key(id, b"x")).await.unwrap();
        }
        let reply: ServerMessage = read_message(&mut fixture.client_read).await.unwrap();
        assert!(
            matches!(reply, ServerMessage::Error { message, .. } if message.contains("backlog"))
        );
        assert!(matches!(task.await.unwrap(), LoopExit::Disconnected));
    })
    .await
    .unwrap();
    drop(held);
    assert!(handoff.try_lock().is_ok());
    assert_eq!(peer.try_read(&mut [0]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
}

/// A tab switch on a slow link: the attach, then what was typed before the
/// answer to it could arrive, stamped with the generation from before it.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach moves the input generation only to end control]]
#[tokio::test]
async fn typing_sent_right_behind_an_attach_reaches_the_program() {
    let fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let mut peer = capture(&fixture, id).await;
    let (mut client, _sever, task) = remote_loop(&fixture);
    let generation = Some(0);
    for msg in [
        ClientMessage::AttachSessions { session_ids: vec![id], dimensions: Vec::new() },
        ClientMessage::KeyInput {
            session_id: id,
            data: b"ls".to_vec(),
            generation,
            dismisses_attention: false,
        },
        ClientMessage::PasteInput { session_id: id, text: "dir".into(), generation },
    ] {
        write_message(&mut client, &msg).await.unwrap();
    }
    expect_bytes(&mut peer, b"ls\x1b[200~dir\x1b[201~").await;
    drop(client);
    timeout(LIMIT, task).await.unwrap().unwrap();
}
