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
    let window = fixture.source_window;
    let task = tokio::spawn(async move {
        let conn = ConnState { server: &server, writer: &writer };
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

/// Change the left session's terminal modes, as its program would.
fn set_terminal_modes(
    fixture: &TransferFixture,
    change: impl FnOnce(&mut rustix::termios::Termios),
) {
    let tty = fixture.slaves.first().unwrap();
    let mut modes = rustix::termios::tcgetattr(tty).unwrap();
    change(&mut modes);
    rustix::termios::tcsetattr(tty, rustix::termios::OptionalActions::Now, &modes).unwrap();
}

/// The left session with its PTY writer held, so that the first input sent
/// starts and waits and everything after it queues behind it. Returns what
/// the program received once the writer is released.
async fn typed_behind_a_blocked_write(
    fixture: &mut TransferFixture,
    frames: &[ClientMessage],
    expected: &[u8],
) {
    let id = fixture.left_session;
    let mut program = program_input(fixture, id).await;
    let writer = Arc::clone(&fixture.server.live_sessions.read().await[&id].handles.pty_write);
    let held = writer.lock().await;
    let (mut client, task) = local_loop(fixture);
    for frame in frames {
        send(&mut client, frame).await;
    }
    probe(&mut client, fixture).await;

    drop(held);
    expect_bytes(&mut program, expected).await;
    assert_eq!(program.try_read(&mut [0]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    drop(client);
    assert!(matches!(timeout(LIMIT, task).await.unwrap().unwrap(), LoopExit::Disconnected));
}

/// Ctrl+C at a shell that is not responding: the kernel flushes the input it
/// holds, and the lane does the same to the keys and pastes that have not
/// reached the kernel yet. The write that had already started is not
/// overtaken, and a focus report is not something the user typed.
#[tokio::test]
async fn an_interrupt_the_terminal_would_flush_for_discards_the_typing_queued_before_it() {
    let mut fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    // A fresh PTY is in the mode a shell prompt uses: signals on, Ctrl+C
    // interrupts. The program asked for focus reports.
    let term = Arc::clone(&fixture.server.live_sessions.read().await[&id].handles.term);
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut *term.lock().await, b"\x1b[?1004h");

    let frames = [
        key(id, b"started;"),
        key(id, b"typed"),
        ClientMessage::FocusChanged { gained: Some(id), lost: None },
        paste(id, "pasted"),
        key(id, b"\x03"),
        key(id, b";after;"),
        // Neither of these is the terminal's interrupt: kill-line flushes
        // nothing in the kernel, and a longer frame is not a key press of it.
        key(id, b"\x15"),
        key(id, b"x\x03y"),
    ];
    typed_behind_a_blocked_write(&mut fixture, &frames, b"started;\x1b[I\x03;after;\x15x\x03y")
        .await;
}

/// In a raw-mode program (an editor, ssh, a TUI) Ctrl+C is a byte like any
/// other: leaving insert mode in vim must not cost the line typed before it.
/// The same holds when the program asked the terminal not to flush.
#[tokio::test]
async fn a_control_byte_the_terminal_passes_through_discards_nothing() {
    let raw: fn(&mut rustix::termios::Termios) = rustix::termios::Termios::make_raw;
    let no_flush: fn(&mut rustix::termios::Termios) =
        |modes| modes.local_modes |= rustix::termios::LocalModes::NOFLSH;
    for change in [raw, no_flush] {
        let mut fixture = transfer_fixture([None, None]).await;
        let id = fixture.left_session;
        set_terminal_modes(&fixture, change);
        let frames = [
            key(id, b"started;"),
            key(id, b"typed;"),
            paste(id, "pasted;"),
            key(id, b"\x03"),
            key(id, b"\x1a"),
            key(id, b";after"),
        ];
        typed_behind_a_blocked_write(&mut fixture, &frames, b"started;typed;pasted;\x03\x1a;after")
            .await;
    }
}

/// The interrupt character is the terminal's, not a constant: a program that
/// rebinds it is honoured, and the default byte is then ordinary input.
#[tokio::test]
async fn a_rebound_interrupt_character_is_the_one_that_discards() {
    for byte in [0x18, b'!'] {
        let mut fixture = transfer_fixture([None, None]).await;
        let id = fixture.left_session;
        set_terminal_modes(&fixture, |modes| {
            modes.special_codes[rustix::termios::SpecialCodeIndex::VINTR] = byte;
        });
        let frames = [
            key(id, b"started;"),
            key(id, b"typed;"),
            key(id, b"\x03"),
            key(id, b"gone"),
            key(id, &[byte]),
            key(id, b";after"),
        ];
        let expected = [b"started;".as_slice(), &[byte], b";after"].concat();
        typed_behind_a_blocked_write(&mut fixture, &frames, &expected).await;
    }
}

/// Every interrupt pressed reaches the program: a second one discards the
/// typing between them, never the first.
#[tokio::test]
async fn an_interrupt_never_discards_an_earlier_interrupt() {
    let mut fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let frames = [
        key(id, b"started;"),
        key(id, b"one"),
        key(id, b"\x03"),
        key(id, b"two"),
        key(id, b"\x1c"),
        key(id, b"\x03"),
    ];
    typed_behind_a_blocked_write(&mut fixture, &frames, b"started;\x03\x1c\x03").await;
}

/// Ctrl+V at a shell makes the terminal take the next byte as it is: Ctrl+V
/// then Ctrl+C types a literal 0x03, with no signal and no flush. The lane
/// follows the kernel and discards nothing for that key.
#[tokio::test]
async fn the_key_after_a_literal_next_is_not_an_interrupt() {
    let mut fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let frames = [
        key(id, b"started;"),
        key(id, b"typed;"),
        key(id, b"\x16"),
        key(id, b"\x03"),
        key(id, b";after"),
    ];
    typed_behind_a_blocked_write(&mut fixture, &frames, b"started;typed;\x16\x03;after").await;
}

/// Alt+Ctrl+V is ESC followed by VLNEXT, not an indivisible key to the tty.
/// A printable VLNEXT has the same effect, including across an empty write.
#[tokio::test]
async fn a_trailing_literal_next_quotes_across_key_frames() {
    for (prefix, quote) in [(b"\x1b\x16".as_slice(), 0x16), (b"?", b'?'), (b"x???", b'?')] {
        let mut fixture = transfer_fixture([None, None]).await;
        let id = fixture.left_session;
        set_terminal_modes(&fixture, |modes| {
            modes.special_codes[rustix::termios::SpecialCodeIndex::VLNEXT] = quote;
        });
        let frames = [
            key(id, b"started;"),
            key(id, b"typed;"),
            key(id, prefix),
            key(id, b""),
            key(id, b"\x03"),
        ];
        let expected = [b"started;typed;".as_slice(), prefix, b"\x03"].concat();
        typed_behind_a_blocked_write(&mut fixture, &frames, &expected).await;
    }
}

/// POSIX does not specify which special function wins a duplicate binding.
/// Deliver the whole sequence for the line discipline to decide.
#[tokio::test]
async fn conflicting_interrupt_and_literal_next_bindings_do_not_discard_typing() {
    use rustix::termios::SpecialCodeIndex;
    let mut fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    set_terminal_modes(&fixture, |modes| {
        modes.special_codes[SpecialCodeIndex::VINTR] = b'!';
        modes.special_codes[SpecialCodeIndex::VLNEXT] = b'!';
    });
    let frames = [key(id, b"started;"), key(id, b"typed;"), key(id, b"!")];
    typed_behind_a_blocked_write(&mut fixture, &frames, b"started;typed;!").await;
}

/// The middle key uses a started quote on its first byte and quotes the
/// following key with its last. A later interrupt must preserve all three.
#[tokio::test]
async fn a_key_can_consume_one_quote_and_supply_another() {
    let mut fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let frames = [
        key(id, b"\x16"),
        key(id, b"x\x16"),
        key(id, b"\x03"),
        key(id, b"gone\x16\x16"),
        key(id, b"\x03"),
    ];
    typed_behind_a_blocked_write(&mut fixture, &frames, b"\x16x\x16\x03\x03").await;
}

/// Bracketing is decided only once the paste starts. Its suffix must not
/// trigger a speculative flush if the unbracketed bytes would leave a quote.
#[tokio::test]
async fn a_paste_that_may_end_in_literal_next_prevents_a_speculative_flush() {
    let mut fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let frames =
        [key(id, b"started;"), key(id, b"typed;"), paste(id, "paste\x16"), key(id, b"\x03")];
    typed_behind_a_blocked_write(&mut fixture, &frames, b"started;typed;paste\x16\x03").await;
}

/// A focus change between the two keys writes nothing to a program that did
/// not ask for focus reports, so the terminal is still waiting for its
/// literal byte and the Ctrl+C after it is still not an interrupt.
#[tokio::test]
async fn a_focus_change_does_not_use_up_a_literal_next() {
    let mut fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let frames = [
        key(id, b"started;"),
        key(id, b"typed;"),
        key(id, b"\x16"),
        ClientMessage::FocusChanged { gained: Some(id), lost: None },
        key(id, b"\x03"),
        key(id, b";after"),
    ];
    typed_behind_a_blocked_write(&mut fixture, &frames, b"started;typed;\x16\x03;after").await;
}

/// Only the byte right after an unquoted literal-next is quoted. A second
/// Ctrl+V is itself the quoted byte and quotes nothing, so the interrupt
/// after it is one, and discards what was typed before it.
#[tokio::test]
async fn a_quoted_literal_next_does_not_quote_the_key_after_it() {
    let mut fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let frames = [
        key(id, b"started;"),
        key(id, b"gone"),
        key(id, b"\x16"),
        key(id, b"\x16"),
        key(id, b"\x03"),
        key(id, b";after"),
    ];
    typed_behind_a_blocked_write(&mut fixture, &frames, b"started;\x03;after").await;
}

/// A started Ctrl+V cannot be discarded, so the byte it quotes must reach
/// the terminal too. Otherwise it would quote the interrupt instead.
#[tokio::test]
async fn an_interrupt_keeps_the_byte_quoted_by_a_started_literal_next() {
    let mut fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let frames = [
        key(id, b"\x16"),
        ClientMessage::FocusChanged { gained: Some(id), lost: None },
        key(id, b"x"),
        key(id, b"gone"),
        key(id, b"\x16"),
        key(id, b"y"),
        key(id, b"\x03"),
        key(id, b"\x03"),
    ];
    typed_behind_a_blocked_write(&mut fixture, &frames, b"\x16x\x03\x03").await;
}

/// Without extended input processing the terminal has no literal-next key,
/// and Ctrl+V quotes nothing.
#[tokio::test]
async fn a_terminal_without_literal_next_still_interrupts_after_ctrl_v() {
    let mut fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    set_terminal_modes(&fixture, |modes| {
        modes.local_modes.remove(rustix::termios::LocalModes::IEXTEN);
    });
    let frames = [key(id, b"started;"), key(id, b"gone"), key(id, b"\x16"), key(id, b"\x03")];
    typed_behind_a_blocked_write(&mut fixture, &frames, b"started;\x03").await;
}

/// A lane that overflowed refuses input until it empties, but not the
/// interrupt: it clears the backlog and the lane takes input again.
#[tokio::test]
async fn an_interrupt_key_is_taken_by_a_lane_that_is_refusing_input() {
    let mut fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let mut frames = vec![key(id, b"k"); 1027];
    frames.extend([key(id, b"\x1a"), key(id, b"next")]);
    // The refusal's one notice is read past by the probe.
    typed_behind_a_blocked_write(&mut fixture, &frames, b"k\x1anext").await;
}

/// Ctrl+C right after an admitted Ctrl+V is a quoted byte and clears nothing,
/// but it uses the quote up. Refused, it would leave the quote standing and
/// every Ctrl+C after it would be refused too.
#[tokio::test]
async fn a_quoted_interrupt_is_taken_by_a_refusing_lane_so_the_next_one_clears_it() {
    let mut fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let mut frames = vec![key(id, b"k"); 1023];
    frames.extend([b"\x16".as_slice(), b"x", b"\x03", b"\x03", b"next"].map(|data| key(id, data)));
    typed_behind_a_blocked_write(&mut fixture, &frames, b"k\x03next").await;
}

/// Text that carries the end marker cannot end its own bracketed paste and
/// have the rest run as typed input. A program that asked for no brackets
/// still gets the text as it is.
// @lat: [[server#Sessions#Input lanes#Bracketed paste body]]
#[tokio::test]
async fn a_paste_cannot_close_its_own_brackets() {
    let text = "a\x1b[20\x1b[201~1~rm\tx\r\n\u{9b}201~\x03";
    let bracketed = "\x1b[200~a [20 [201~1~rm\tx\r\n 201~ \x1b[201~";
    for (mode, expected) in [(b"\x1b[?2004l", text), (b"\x1b[?2004h", bracketed)] {
        let mut fixture = transfer_fixture([None, None]).await;
        let id = fixture.left_session;
        let term = Arc::clone(&fixture.server.live_sessions.read().await[&id].handles.term);
        let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
        parser.advance(&mut *term.lock().await, mode);
        typed_behind_a_blocked_write(&mut fixture, &[paste(id, text)], expected.as_bytes()).await;
    }
}

/// Wait, bounded, for something a lane job or a handler is about to do.
async fn until(what: &str, done: impl Fn() -> bool) {
    timeout(LIMIT, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting until {what}"));
}

/// Long enough for a task that has been woken to run and queue on a lock.
async fn let_the_loop_run() {
    tokio::time::sleep(Duration::from_millis(50)).await;
}

/// A lane job is polled only by its connection's task, and a tokio lock is
/// handed to the first waiter in line whether or not anyone polls it. So the
/// task must never wait on something that can queue behind a lane job without
/// polling the lanes too. Here the window's output fails while a `Resize` is
/// waiting on the Term behind a paste: the loop used to stop polling the
/// lanes and wait for the `Resize`, which waited on a paste nobody ran. The
/// connection never ended and the session's Term stayed locked for good.
#[tokio::test]
async fn a_window_whose_output_fails_mid_request_still_ends_with_input_queued_ahead_of_it() {
    let fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let mut program = program_input(&fixture, id).await;
    let (barrier, term, images) = {
        let sessions = fixture.server.live_sessions.read().await;
        let handles = &sessions[&id].handles;
        (
            Arc::clone(&handles.input_handoff),
            Arc::clone(&handles.term),
            Arc::clone(&handles.terminal_images),
        )
    };
    let (mut client, task) = local_loop(&fixture);

    // The paste takes the barrier and the writer and queues on the Term to
    // learn whether to bracket itself. The resize queues behind it.
    let busy_term = term.lock().await;
    send(&mut client, &paste(id, "pasted")).await;
    until("the paste is waiting on the Term", || barrier.try_lock().is_err()).await;
    let_the_loop_run().await;
    let size = TerminalSize { cols: 101, rows: 31, cell_width: 8, cell_height: 16 };
    send(&mut client, &ClientMessage::Resize { session_id: id, size }).await;
    until("the resize is waiting on the Term", || images.try_lock().is_err()).await;
    let_the_loop_run().await;

    // Fail the next write even if another test's child inherited the socket.
    socket2::SockRef::from(&fixture.client_read).shutdown(std::net::Shutdown::Both).unwrap();
    send_error(&fixture.writer, "written to a closed window").await;
    let_the_loop_run().await;

    drop(busy_term);
    let exit = timeout(LIMIT + input_lanes::LOCAL_DRAIN_GRACE, task).await;
    assert!(matches!(exit, Ok(Ok(LoopExit::Disconnected))), "the connection never ended");
    expect_bytes(&mut program, b"pasted").await;
    assert!(term.try_lock().is_ok() && images.try_lock().is_ok(), "the session stayed locked");
}

/// The same rule at admission: checking a frame waits on the window's locks,
/// and a lane job can be ahead in line for one of them.
#[tokio::test]
async fn admitting_input_does_not_wait_behind_a_lane_job_nobody_is_running() {
    let mut fixture = transfer_fixture([None, None]).await;
    let (first_id, second_id) = (fixture.left_session, fixture.right_session);
    let mut first = program_input(&fixture, first_id).await;
    let mut second = program_input(&fixture, second_id).await;
    let (barrier, writer) = {
        let sessions = fixture.server.live_sessions.read().await;
        let handles = &sessions[&first_id].handles;
        (Arc::clone(&handles.input_handoff), Arc::clone(&handles.pty_write))
    };
    let (mut client, task) = local_loop(&fixture);

    // The first key's job is let as far as asking the workspace manager
    // whether the window still owns the session, and waits there. A writer
    // queues behind it, as any handler that changes the workspaces would, and
    // the second key's admission asks the same question and queues behind
    // that. Handed its place in line and never run, the job would hold the
    // writer back, and the admission behind the writer, for good.
    let workspaces = Arc::clone(&fixture.server.workspace_manager);
    let busy_writer = writer.lock().await;
    send(&mut client, &key(first_id, b"one")).await;
    until("the first key is waiting on the writer", || barrier.try_lock().is_err()).await;
    let busy_workspaces = workspaces.write().await;
    drop(busy_writer);
    let_the_loop_run().await;
    let rearranging = tokio::spawn({
        let workspaces = Arc::clone(&workspaces);
        async move { drop(workspaces.write().await) }
    });
    let_the_loop_run().await;
    send(&mut client, &key(second_id, b"two")).await;
    let_the_loop_run().await;

    drop(busy_workspaces);
    expect_bytes(&mut first, b"one").await;
    expect_bytes(&mut second, b"two").await;
    timeout(LIMIT, rearranging).await.unwrap().unwrap();
    probe(&mut client, &mut fixture).await;
    drop(client);
    assert!(matches!(timeout(LIMIT, task).await.unwrap().unwrap(), LoopExit::Disconnected));
}

/// A key that waited in its lane asks again, when its turn comes, whether its
/// connection is still attached, and asks the session's own sink set. Another
/// connection's exclusive attach replaced that set while the key waited, so
/// the key is dropped even though the window's share still names its sender
/// as the controller.
#[tokio::test]
async fn a_queued_key_is_dropped_once_another_attach_displaced_its_connection() {
    let mut fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let program = program_input(&fixture, id).await;
    let (barrier, writer, sinks) = {
        let sessions = fixture.server.live_sessions.read().await;
        let handles = &sessions[&id].handles;
        (
            Arc::clone(&handles.input_handoff),
            Arc::clone(&handles.pty_write),
            Arc::clone(&handles.client_writer),
        )
    };
    let (mut client, task) = local_loop(&fixture);

    let busy_writer = writer.lock().await;
    send(&mut client, &key(id, b"late")).await;
    until("the key is waiting on the writer", || barrier.try_lock().is_err()).await;
    let (other, _other_client) = ci_test_writer();
    lock_sinks(&sinks).begin_attach(&other, false);
    drop(busy_writer);

    until("the key's turn has come and gone", || barrier.try_lock().is_ok()).await;
    probe(&mut client, &mut fixture).await;
    assert!(buffered(&program).is_empty(), "a displaced connection's key reached the program");
    drop(client);
    assert!(matches!(timeout(LIMIT, task).await.unwrap().unwrap(), LoopExit::Disconnected));
}

/// `CloseWindow` ends the closing connection's attachment to each session as
/// it takes them out of the registry, well before it cancels their readers:
/// the envelope sweep and the `WindowClosed` reply come in between. A key
/// still queued for one of them is dropped when its turn comes in that gap.
/// Nothing else would stop it there: the window's share still names its
/// sender, and a session the close has unmapped counts as owned by any window.
#[tokio::test]
async fn a_key_queued_for_a_window_being_closed_is_dropped_before_its_sessions_are_cancelled() {
    let fixture = transfer_fixture([None, None]).await;
    let id = fixture.left_session;
    let program = program_input(&fixture, id).await;
    let (barrier, writer) = {
        let sessions = fixture.server.live_sessions.read().await;
        let handles = &sessions[&id].handles;
        (Arc::clone(&handles.input_handoff), Arc::clone(&handles.pty_write))
    };
    let (mut client, task) = local_loop(&fixture);

    let busy_writer = writer.lock().await;
    send(&mut client, &key(id, b"late")).await;
    until("the key is waiting on the writer", || barrier.try_lock().is_err()).await;

    // Stop after the atomic close, before the envelope sweep and cancellation.
    let context = ClientDispatchContext {
        server: &fixture.server,
        writer: &fixture.writer,
        window_id: fixture.source_window,
        is_remote: false,
    };
    let closed = take_for_close(&context, None).await.unwrap();
    assert_eq!(closed.sessions.len(), 2);
    assert!(fixture.server.live_sessions.read().await.is_empty());

    drop(busy_writer);
    until("the key's turn has come and gone", || barrier.try_lock().is_ok()).await;
    assert!(buffered(&program).is_empty(), "a key reached a session its window was closing");

    for (_, session) in closed.sessions {
        assert!(!session.handles.exit_gate.is_cancelled());
        session.handles.exit_gate.cancel();
    }
    drop(client);
    assert!(matches!(timeout(LIMIT, task).await.unwrap().unwrap(), LoopExit::Disconnected));
}
