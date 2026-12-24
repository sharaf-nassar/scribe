//! A local window's input lanes: one pane whose program stopped reading its
//! input must not hold the rest of the window's connection.

use super::*;
use std::time::Duration;
use tokio::io::{AsyncReadExt as _, DuplexStream};
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(3);

/// Serve the fixture's window as a local connection: no sever channel.
fn local_loop(fixture: &TransferFixture) -> (DuplexStream, tokio::task::JoinHandle<LoopExit>) {
    let (client, mut reader) = tokio::io::duplex(64 * 1024);
    let server = fixture.server.clone();
    let writer = Arc::clone(&fixture.writer);
    let attached_ids = Arc::clone(&fixture.attached_ids);
    let window = fixture.source_window;
    let task = tokio::spawn(async move {
        let conn = ConnState { server: &server, writer: &writer, attached_ids: &attached_ids };
        Box::pin(run_client_message_loop(&mut reader, window, conn, None)).await
    });
    (client, task)
}

/// Point the session's input at a socket that holds about 4 KiB, and return
/// the end a program would read. Left unread, it is a program that stopped
/// reading its input.
async fn program_input(fixture: &TransferFixture, id: SessionId) -> tokio::net::UnixStream {
    let (host, peer) = unix_stream_pair();
    socket2::SockRef::from(&host).set_send_buffer_size(4096).unwrap();
    let fd = scribe_pty::async_fd::AsyncPtyFd::new(host.into_std().unwrap().into()).unwrap();
    let (_, writer) = tokio::io::split(fd);
    let mut sessions = fixture.server.live_sessions.write().await;
    sessions.get_mut(&id).unwrap().handles.pty_write = Arc::new(Mutex::new(writer));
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

fn paste(session_id: SessionId, text: &str) -> ClientMessage {
    ClientMessage::PasteInput { session_id, text: text.to_owned(), generation: None }
}

/// Send one frame, failing instead of hanging if the loop stopped reading.
async fn send(client: &mut DuplexStream, message: &ClientMessage) {
    timeout(LIMIT, write_message(client, message))
        .await
        .expect("the connection stopped reading its frames")
        .unwrap();
}

/// Read the window's frames until `wanted` picks one out.
async fn frame<T>(fixture: &mut TransferFixture, wanted: impl Fn(ServerMessage) -> Option<T>) -> T {
    timeout(LIMIT, async {
        loop {
            let frame: ServerMessage = read_message(&mut fixture.client_read).await.unwrap();
            if let Some(found) = wanted(frame) {
                return found;
            }
        }
    })
    .await
    .expect("the window never received the expected frame")
}

/// A request the loop answers on its own task: proof that it is still
/// reading and dispatching, and that every frame sent before it was served.
async fn probe(client: &mut DuplexStream, fixture: &mut TransferFixture) {
    send(client, &ClientMessage::ListWindows).await;
    frame(fixture, |frame| matches!(frame, ServerMessage::WindowList { .. }).then_some(())).await;
}

async fn expect_bytes(peer: &mut tokio::net::UnixStream, expected: &[u8]) {
    let mut bytes = vec![0; expected.len()];
    timeout(LIMIT, peer.read_exact(&mut bytes)).await.unwrap().unwrap();
    assert_eq!(bytes, expected);
}

/// Everything the program's end holds right now.
fn buffered(peer: &tokio::net::UnixStream) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 8192];
    while let Ok(read) = peer.try_read(&mut chunk) {
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(chunk.get(..read).unwrap());
    }
    bytes
}

/// The finding this pins: a paste larger than the PTY holds, into a pane
/// whose program is not reading, used to park the window's only dispatch
/// future. Nothing else the window sent was served until the program read or
/// died: not another pane's keys, not a resize, not the close of that pane.
#[tokio::test]
async fn a_pane_that_stopped_reading_does_not_hold_the_rest_of_its_window() {
    let mut fixture = transfer_fixture([None, None]).await;
    let (stuck_id, free_id) = (fixture.left_session, fixture.right_session);
    let stuck = program_input(&fixture, stuck_id).await;
    let mut free = program_input(&fixture, free_id).await;
    let barrier =
        Arc::clone(&fixture.server.live_sessions.read().await[&stuck_id].handles.input_handoff);
    let (mut client, task) = local_loop(&fixture);

    let text = "x".repeat(256 * 1024);
    send(&mut client, &paste(stuck_id, &text)).await;
    send(&mut client, &key(stuck_id, b"queued")).await;

    // Another pane's input is written while the paste waits.
    send(&mut client, &key(free_id, b"other")).await;
    expect_bytes(&mut free, b"other").await;

    // So is a resize of the stuck pane itself.
    let size = TerminalSize { cols: 101, rows: 31, cell_width: 8, cell_height: 16 };
    send(&mut client, &ClientMessage::Resize { session_id: stuck_id, size }).await;
    probe(&mut client, &mut fixture).await;
    let applied = rustix::termios::tcgetwinsize(fixture.slaves.first().unwrap()).unwrap();
    assert_eq!((applied.ws_col, applied.ws_row), (101, 31));
    assert!(barrier.try_lock().is_err(), "the paste is still waiting on its program");

    // And so is its close, which discards the input still queued for it.
    send(&mut client, &ClientMessage::CloseSession { session_id: stuck_id }).await;
    frame(&mut fixture, |frame| {
        matches!(frame, ServerMessage::SessionExited { session_id, .. } if session_id == stuck_id)
            .then_some(())
    })
    .await;
    assert!(!fixture.server.live_sessions.read().await.contains_key(&stuck_id));
    let _released = timeout(LIMIT, barrier.lock()).await.expect("the close left the paste parked");
    probe(&mut client, &mut fixture).await;
    let delivered = buffered(&stuck);
    assert!(delivered.len() < text.len(), "the program never read, so the paste cannot be whole");
    assert!(delivered.iter().all(|byte| *byte == b'x'), "queued input reached a closed session");

    // The connection is the same one, and still serves the other pane.
    send(&mut client, &key(free_id, b"again")).await;
    expect_bytes(&mut free, b"again").await;
    drop(client);
    assert!(matches!(timeout(LIMIT, task).await.unwrap().unwrap(), LoopExit::Disconnected));
}

/// A local window is never disconnected for typing into a busy program. What
/// does not fit one session's lane is discarded, the window is told once, and
/// the lane takes input again only after it has emptied.
#[tokio::test]
async fn a_full_local_lane_discards_the_excess_and_keeps_the_window_connected() {
    let mut fixture = transfer_fixture([None, None]).await;
    let (busy_id, free_id) = (fixture.left_session, fixture.right_session);
    let mut busy = program_input(&fixture, busy_id).await;
    let mut free = program_input(&fixture, free_id).await;
    let writer = Arc::clone(&fixture.server.live_sessions.read().await[&busy_id].handles.pty_write);
    let held = writer.lock().await;
    let (mut client, task) = local_loop(&fixture);

    // 1024 keys fit. The three after them do not.
    for _ in 0..1027 {
        send(&mut client, &key(busy_id, b"k")).await;
    }
    send(&mut client, &key(free_id, b"other")).await;
    expect_bytes(&mut free, b"other").await;

    // One notice for the whole gap, then the probe's answer: no second
    // notice, and no disconnect.
    send(&mut client, &ClientMessage::ListWindows).await;
    let notice: ServerMessage =
        timeout(LIMIT, read_message(&mut fixture.client_read)).await.unwrap().unwrap();
    assert!(
        matches!(&notice, ServerMessage::Error { message, .. } if message.contains("backlog")),
        "{notice:?}"
    );
    let answer: ServerMessage =
        timeout(LIMIT, read_message(&mut fixture.client_read)).await.unwrap().unwrap();
    assert!(matches!(answer, ServerMessage::WindowList { .. }), "{answer:?}");

    // The program reads again: it gets exactly what was admitted, and the
    // emptied lane takes input once more.
    drop(held);
    expect_bytes(&mut busy, &[b'k'; 1024]).await;
    send(&mut client, &key(busy_id, b"next")).await;
    expect_bytes(&mut busy, b"next").await;
    assert_eq!(busy.try_read(&mut [0]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    drop(client);
    assert!(matches!(timeout(LIMIT, task).await.unwrap().unwrap(), LoopExit::Disconnected));
}

/// Scripts and the test harness send input and hang up. Everything they sent
/// before the hangup is still written, as it was when the loop wrote each
/// frame before reading the next.
#[tokio::test]
async fn a_local_client_that_types_and_hangs_up_is_still_heard() {
    let fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let mut program = program_input(&fixture, id).await;
    let (mut client, task) = local_loop(&fixture);
    let text = "paste ".repeat(4096);
    send(&mut client, &paste(id, &text)).await;
    send(&mut client, &key(id, b"\r")).await;
    drop(client);
    expect_bytes(&mut program, format!("{text}\r").as_bytes()).await;
    assert!(matches!(timeout(LIMIT, task).await.unwrap().unwrap(), LoopExit::Disconnected));
}

/// A window that closes while one of its panes is not reading used to stay
/// registered for as long as that program lived. It now waits a bounded
/// moment, lets the paste it had started finish on its own, and discards the
/// input that had not started.
#[tokio::test]
async fn a_local_hangup_does_not_wait_for_a_pane_that_is_not_reading() {
    let fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let mut program = program_input(&fixture, id).await;
    let barrier = Arc::clone(&fixture.server.live_sessions.read().await[&id].handles.input_handoff);
    let (mut client, task) = local_loop(&fixture);
    let text = "y".repeat(64 * 1024);
    send(&mut client, &paste(id, &text)).await;
    send(&mut client, &key(id, b"unstarted")).await;
    drop(client);

    let waited = timeout(input_lanes::LOCAL_DRAIN_GRACE + LIMIT, task).await;
    assert!(matches!(waited, Ok(Ok(LoopExit::Disconnected))), "the hangup waited on the program");
    assert!(barrier.try_lock().is_err(), "a started paste keeps its barrier to the last byte");

    expect_bytes(&mut program, text.as_bytes()).await;
    let _finished = timeout(LIMIT, barrier.lock()).await.unwrap();
    assert_eq!(program.try_read(&mut [0]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
}

/// Ctrl+C at a pane that is not responding: the user wants what they typed
/// since thrown away, not run when the program comes back. The interrupt
/// takes the place of the keys and pastes still waiting in the lane. It does
/// not overtake the write that had already started.
#[tokio::test]
async fn an_interrupt_key_discards_the_typing_queued_behind_a_blocked_write() {
    let mut fixture = transfer_fixture([None, None]).await;
    let busy_id = fixture.left_session;
    let mut busy = program_input(&fixture, busy_id).await;
    let (writer, term) = {
        let sessions = fixture.server.live_sessions.read().await;
        let handles = &sessions[&busy_id].handles;
        (Arc::clone(&handles.pty_write), Arc::clone(&handles.term))
    };
    // The program asked for focus reports, so one can sit in the lane too.
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut *term.lock().await, b"\x1b[?1004h");
    let held = writer.lock().await;
    let (mut client, task) = local_loop(&fixture);

    send(&mut client, &key(busy_id, b"started;")).await;
    send(&mut client, &key(busy_id, b"typed")).await;
    send(&mut client, &ClientMessage::FocusChanged { gained: Some(busy_id), lost: None }).await;
    send(&mut client, &paste(busy_id, "pasted")).await;
    send(&mut client, &key(busy_id, b"\x03")).await;
    send(&mut client, &key(busy_id, b";after;")).await;
    // The interrupt byte inside a longer frame is ordinary input: it
    // discards nothing, and here it would have discarded ";after;".
    send(&mut client, &key(busy_id, b"x\x03y")).await;
    probe(&mut client, &mut fixture).await;

    // The started write, the focus report in its place, the interrupt, and
    // what was typed after it.
    drop(held);
    expect_bytes(&mut busy, b"started;\x1b[I\x03;after;x\x03y").await;
    assert_eq!(busy.try_read(&mut [0]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    drop(client);
    assert!(matches!(timeout(LIMIT, task).await.unwrap().unwrap(), LoopExit::Disconnected));
}

/// A lane that overflowed refuses input until it empties, but not the
/// interrupt: it clears the backlog and the lane takes input again.
#[tokio::test]
async fn an_interrupt_key_is_taken_by_a_lane_that_is_refusing_input() {
    let mut fixture = transfer_fixture([None, None]).await;
    let busy_id = fixture.left_session;
    let mut busy = program_input(&fixture, busy_id).await;
    let writer = Arc::clone(&fixture.server.live_sessions.read().await[&busy_id].handles.pty_write);
    let held = writer.lock().await;
    let (mut client, task) = local_loop(&fixture);

    for _ in 0..1027 {
        send(&mut client, &key(busy_id, b"k")).await;
    }
    send(&mut client, &key(busy_id, b"\x1a")).await;
    send(&mut client, &key(busy_id, b"next")).await;
    probe(&mut client, &mut fixture).await;

    drop(held);
    expect_bytes(&mut busy, b"k\x1anext").await;
    assert_eq!(busy.try_read(&mut [0]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    drop(client);
    assert!(matches!(timeout(LIMIT, task).await.unwrap().unwrap(), LoopExit::Disconnected));
}
