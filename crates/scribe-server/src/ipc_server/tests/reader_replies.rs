//! The reader's answers to terminal queries must not park it on a program
//! that is not reading its input.

use super::*;
use std::time::Duration;
use tokio::io::AsyncReadExt as _;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(3);

/// The left session's PTY writer, as its reader holds it, and the program's
/// end of that PTY in raw mode.
async fn program(
    fixture: &TransferFixture,
) -> (
    Arc<Mutex<tokio::io::WriteHalf<scribe_pty::async_fd::AsyncPtyFd>>>,
    scribe_pty::async_fd::AsyncPtyFd,
) {
    let writer = {
        let sessions = fixture.server.live_sessions.read().await;
        Arc::clone(&sessions.get(&fixture.left_session).unwrap().handles.pty_write)
    };
    let fd = fixture.slaves.first().unwrap().try_clone().unwrap();
    let mut attributes = rustix::termios::tcgetattr(&fd).unwrap();
    attributes.make_raw();
    rustix::termios::tcsetattr(&fd, rustix::termios::OptionalActions::Now, &attributes).unwrap();
    (writer, scribe_pty::async_fd::AsyncPtyFd::new(fd).unwrap())
}

/// Wait for the window to be sent session output containing `needle`.
async fn output_containing(fixture: &mut TransferFixture, needle: &[u8], limit: Duration) {
    let id = fixture.left_session;
    timeout(limit, async {
        let mut seen = Vec::new();
        while !seen.windows(needle.len()).any(|window| window == needle) {
            let frame: ServerMessage = read_message(&mut fixture.client_read).await.unwrap();
            if let ServerMessage::PtyOutput { session_id, data } = frame
                && session_id == id
            {
                seen.extend_from_slice(&data);
            }
        }
    })
    .await
    .expect("the reader stopped draining the program's output");
}

/// The deadlock this pins: an input writer is parked on a program that is
/// not reading, the program asks the terminal a question, and the reader
/// waits behind that writer to answer. A reader that is waiting is not
/// draining output, so the program blocks on its own output and never gets
/// back to reading its input.
#[tokio::test]
async fn a_reply_the_pty_will_not_take_does_not_stop_the_reader_draining_output() {
    let mut fixture = transfer_fixture([None, None]).await;
    let (writer, mut program) = program(&fixture).await;
    let parked_input = writer.lock().await;

    // A device-attributes query, which the reader owes an answer to.
    program.write_all(b"\x1b[c").await.unwrap();
    output_containing(&mut fixture, b"\x1b[c", LIMIT).await;

    // The program keeps printing. The reader waits its bounded moment for
    // the answer and then reads on with the answer still owed.
    program.write_all(b"still printing").await.unwrap();
    output_containing(&mut fixture, b"still printing", PTY_REPLY_WAIT + LIMIT).await;

    // The answer was kept, not dropped: it goes out once the PTY takes it.
    drop(parked_input);
    let mut answer = [0u8; 3];
    timeout(LIMIT, program.read_exact(&mut answer)).await.unwrap().unwrap();
    assert_eq!(&answer, b"\x1b[?", "a device-attributes answer");
}

/// How long a reader that must stay silent is watched for a write.
const SILENCE: Duration = Duration::from_millis(250);

async fn exit_gate(fixture: &TransferFixture) -> Arc<SessionExitGate> {
    let sessions = fixture.server.live_sessions.read().await;
    Arc::clone(&sessions.get(&fixture.left_session).unwrap().handles.exit_gate)
}

/// Whether the program is sent anything within [`SILENCE`].
async fn program_hears_nothing(program: &mut scribe_pty::async_fd::AsyncPtyFd) -> bool {
    timeout(SILENCE, program.read(&mut [0u8; 16])).await.is_err()
}

async fn expect_device_attributes(program: &mut scribe_pty::async_fd::AsyncPtyFd) {
    let mut answer = [0u8; 3];
    timeout(LIMIT, program.read_exact(&mut answer)).await.unwrap().unwrap();
    assert_eq!(&answer, b"\x1b[?", "a device-attributes answer");
}

/// A reader that owes its program an answer the PTY will not take, asked to
/// park for a handoff. Returns once it has acknowledged, with the PTY writer
/// free again so that only the reader's own restraint keeps the answer back.
async fn parked_with_an_answer_owed()
-> (TransferFixture, scribe_pty::async_fd::AsyncPtyFd, ReaderPause) {
    let mut fixture = transfer_fixture([None, None]).await;
    let (writer, mut program) = program(&fixture).await;
    let gate = exit_gate(&fixture).await;
    let parked_input = writer.lock().await;
    program.write_all(b"\x1b[c").await.unwrap();
    output_containing(&mut fixture, b"\x1b[c", LIMIT).await;

    // The program is not taking the answer, and that must not hold the park
    // up: the reader acknowledges well inside the handoff's own bound.
    let pause = ReaderPause::request(vec![Arc::clone(&gate)]);
    let unparked = pause.wait_parked(READER_PAUSE_TIMEOUT / 2).await;
    assert_eq!(unparked, 0, "an answer the PTY would not take stalled the park");
    assert!(gate.is_reader_parked());
    drop(parked_input);
    assert!(writer.try_lock().is_ok(), "a parked reader kept its place in line for the writer");
    (fixture, program, pause)
}

/// The acknowledgement means the reader neither reads nor writes the PTY
/// until it is resumed. After the successor's ACK the session is the
/// successor's to type into, so an answer this process still owed is held
/// through the pause and written only if the handoff fails.
// @lat: [[server#Server#Handoff#Reader Pause]]
#[tokio::test]
async fn a_parked_reader_holds_the_answer_it_owes_until_a_failed_handoff_resumes_it() {
    let (_fixture, mut program, pause) = parked_with_an_answer_owed().await;
    assert!(program_hears_nothing(&mut program).await, "a parked reader wrote to its PTY");

    drop(pause);
    expect_device_attributes(&mut program).await;
}

// @lat: [[server#Server#Handoff#Reader Pause]]
#[tokio::test]
async fn a_reader_parked_by_a_committed_handoff_never_writes_the_answer_it_owed() {
    let (fixture, mut program, pause) = parked_with_an_answer_owed().await;
    let gate = exit_gate(&fixture).await;

    pause.commit();
    assert!(program_hears_nothing(&mut program).await, "the old server wrote after the ACK");
    assert!(gate.is_reader_parked() && gate.is_pause_requested());
}

/// A reader the handoff stopped waiting for was snapshotted without its
/// acknowledgement, and the successor may own the PTY by the time it comes
/// unstuck. It finishes the chunk it had taken, queues the answer that chunk
/// owes, and parks without writing it.
// @lat: [[server#Server#Handoff#Reader Pause]]
#[tokio::test]
async fn a_reader_the_handoff_gave_up_on_queues_its_answer_without_writing_it() {
    let mut fixture = transfer_fixture([None, None]).await;
    let (_writer, mut program) = program(&fixture).await;
    let gate = exit_gate(&fixture).await;
    let (term, images) = {
        let sessions = fixture.server.live_sessions.read().await;
        let handles = &sessions.get(&fixture.left_session).unwrap().handles;
        (Arc::clone(&handles.term), Arc::clone(&handles.terminal_images))
    };

    // Wedge the reader mid-chunk on the Term, with the query already taken.
    let term_guard = term.lock().await;
    program.write_all(b"\x1b[c").await.unwrap();
    output_containing(&mut fixture, b"\x1b[c", LIMIT).await;
    timeout(LIMIT, async {
        while images.try_lock().is_ok() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the reader never reached the Term");

    let pause = ReaderPause::request(vec![Arc::clone(&gate)]);
    assert_eq!(pause.wait_parked(Duration::from_millis(50)).await, 1);
    assert!(gate.is_pause_wait_abandoned());

    drop(term_guard);
    timeout(LIMIT, async {
        while !gate.is_reader_parked() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the straggler never parked");
    assert!(program_hears_nothing(&mut program).await, "a straggler wrote to its PTY");

    drop(pause);
    expect_device_attributes(&mut program).await;
}

/// Let every task that is ready run, without letting the clock move.
async fn run_ready_tasks() {
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}

/// The handoff can stop waiting for a reader that is already inside its
/// settle, giving the answers it owes their last moment. From then on the
/// successor may be acknowledged at any time, so the reader must not write
/// even an answer the PTY would take at that very instant.
///
/// The clock is frozen for the part that has to land inside the settle, so
/// the reader is where the test needs it for as long as the test needs.
// @lat: [[server#Server#Handoff#Reader Pause]]
#[tokio::test]
async fn a_reader_given_up_on_during_its_settle_stops_writing_at_once() {
    let mut fixture = transfer_fixture([None, None]).await;
    let (writer, mut program) = program(&fixture).await;
    let gate = exit_gate(&fixture).await;
    let (term, images) = {
        let sessions = fixture.server.live_sessions.read().await;
        let handles = &sessions.get(&fixture.left_session).unwrap().handles;
        (Arc::clone(&handles.term), Arc::clone(&handles.terminal_images))
    };

    // The reader has taken a query off the PTY and is wedged on the Term.
    // The PTY writer is busy, so the answer will not go out at once.
    let parked_input = writer.lock().await;
    let term_guard = term.lock().await;
    program.write_all(b"\x1b[c").await.unwrap();
    output_containing(&mut fixture, b"\x1b[c", LIMIT).await;
    timeout(LIMIT, async {
        while images.try_lock().is_ok() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the reader never reached the Term");
    let pause = ReaderPause::request(vec![Arc::clone(&gate)]);

    // It comes unstuck late, finishes the chunk, and settles: quiet first,
    // then waiting for the PTY to take the answer.
    tokio::time::pause();
    drop(term_guard);
    run_ready_tasks().await;
    tokio::time::advance(PAUSE_SETTLE_QUIET_GAP + Duration::from_millis(1)).await;
    run_ready_tasks().await;
    assert!(!gate.is_reader_parked(), "the settle ended before the test could act inside it");

    // The handoff gives up on it, and in the same instant the PTY writer
    // comes free.
    assert_eq!(pause.wait_parked(Duration::ZERO).await, 1);
    drop(parked_input);
    run_ready_tasks().await;
    tokio::time::resume();

    timeout(LIMIT, async {
        while !gate.is_reader_parked() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the reader never parked");
    assert!(
        program_hears_nothing(&mut program).await,
        "an answer was written after the handoff gave up"
    );
    assert!(writer.try_lock().is_ok(), "the parked reader kept the PTY writer");

    drop(pause);
    expect_device_attributes(&mut program).await;
}

/// The cell size the left session's grid observer holds.
async fn observed_cells(fixture: &TransferFixture) -> (u16, u16) {
    let sessions = fixture.server.live_sessions.read().await;
    let observed = sessions[&fixture.left_session].handles.grid_observer.observation();
    (observed.cell_width_pixels, observed.cell_height_pixels)
}

/// Ask for the text area in pixels from the program's side and read the reply.
async fn text_area_pixels(
    program: &mut scribe_pty::async_fd::AsyncPtyFd,
    expected: &[u8],
) -> String {
    program.write_all(b"\x1b[14t").await.unwrap();
    let mut answer = vec![0u8; expected.len()];
    timeout(LIMIT, program.read_exact(&mut answer)).await.unwrap().unwrap();
    String::from_utf8_lossy(&answer).into_owned()
}

/// A program that asks for the text area in pixels (`CSI 14 t`) is answered at
/// the cell size of the grid it is on now. The reader used to answer from the
/// cell size the session started with, so after a zoom, a font change or a
/// reattach from a client with different cells the answer disagreed with the
/// pixel size `TIOCGWINSZ` reports for the same grid.
#[tokio::test]
async fn a_text_area_size_query_is_answered_at_the_resized_cell_size() {
    let fixture = transfer_fixture([None, None]).await;
    let (_writer, mut program) = program(&fixture).await;
    let size = TerminalSize { cols: 100, rows: 30, cell_width: 9, cell_height: 18 };
    assert_ne!(
        observed_cells(&fixture).await,
        (9, 18),
        "the session must not start at these cells"
    );
    apply_session_resize(fixture.left_session, size, &fixture.server.live_sessions).await;

    program.write_all(b"\x1b[14t").await.unwrap();

    let expected = b"\x1b[4;540;900t";
    let mut answer = vec![0u8; expected.len()];
    timeout(LIMIT, program.read_exact(&mut answer)).await.unwrap().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&answer),
        String::from_utf8_lossy(expected),
        "rows x cell height, then columns x cell width, at the resized cells"
    );
    let reported = rustix::termios::tcgetwinsize(fixture.slaves.first().unwrap()).unwrap();
    assert_eq!((reported.ws_ypixel, reported.ws_xpixel), (540, 900), "the same as TIOCGWINSZ");
}

/// An attach whose size names cells but no grid resizes nothing, so it must
/// not change the cells a text-area size query is answered at either. It used
/// to set them on its way in, before deciding whether to resize, and the
/// answer then disagreed with `TIOCGWINSZ` until the next real resize.
#[tokio::test]
async fn an_attach_that_resizes_nothing_does_not_change_the_cells_a_query_is_answered_at() {
    let fixture = transfer_fixture([None, None]).await;
    let (_writer, mut program) = program(&fixture).await;
    let (id, live_sessions) = (fixture.left_session, &fixture.server.live_sessions);
    let applied = TerminalSize { cols: 100, rows: 30, cell_width: 9, cell_height: 18 };
    apply_session_resize(id, applied, live_sessions).await;

    let cells_only = TerminalSize { cols: 0, rows: 0, cell_width: 11, cell_height: 23 };
    let authority = AttachAuthority::sole_controller(&fixture.writer);
    let client = crate::attach_flow::AttachClientContext {
        writer: &fixture.writer,
        additive: false,
        authority: &authority,
    };
    let attached =
        crate::attach_flow::attach_sessions(&[id], &[cells_only], live_sessions, client).await;
    assert!(attached.contains(&id));

    let expected = b"\x1b[4;540;900t";
    let answer = text_area_pixels(&mut program, expected).await;
    assert_eq!(answer, String::from_utf8_lossy(expected), "still the applied cells");
    let reported = rustix::termios::tcgetwinsize(fixture.slaves.first().unwrap()).unwrap();
    assert_eq!((reported.ws_ypixel, reported.ws_xpixel), (540, 900), "the same as TIOCGWINSZ");
}

/// The host's frames, read by one task so that a wait which times out never
/// abandons a frame half read.
fn host_frames(
    fixture: &mut TransferFixture,
) -> tokio::sync::mpsc::UnboundedReceiver<ServerMessage> {
    let (closed, _) = tokio::io::split(unix_stream_pair().0);
    let mut read = std::mem::replace(&mut fixture.client_read, closed);
    let (tx, frames) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok(frame) = read_message::<ServerMessage, _>(&mut read).await {
            if tx.send(frame).is_err() {
                break;
            }
        }
    });
    frames
}

/// The next frame `wanted` picks out, if one arrives within `wait`.
async fn frame_within<T>(
    frames: &mut tokio::sync::mpsc::UnboundedReceiver<ServerMessage>,
    wait: Duration,
    wanted: impl Fn(&ServerMessage) -> Option<T>,
) -> Option<T> {
    let deadline = tokio::time::Instant::now() + wait;
    while let Ok(Some(frame)) = tokio::time::timeout_at(deadline, frames.recv()).await {
        if let Some(found) = wanted(&frame) {
            return Some(found);
        }
    }
    None
}

fn clipboard_read_asked(frame: &ServerMessage) -> Option<scribe_common::protocol::PromptId> {
    match frame {
        ServerMessage::ClipboardBridgeReadRequest { request_id, .. } => Some(*request_id),
        _ => None,
    }
}

/// An OSC 52 prompt and the clipboard read behind it are each sent to one
/// connection, the host of a shared window, and only that connection's answer
/// is taken. Any connection attached to the session can send the answering
/// frames, and a prompt id is a counter anyone can guess. A guest who could
/// approve the host's prompt would have the host's clipboard handed to a
/// program the guest is watching; one who could answer the read would choose
/// what the program is told the clipboard holds.
// @lat: [[server#Sessions#Clipboard Gating]]
#[tokio::test]
async fn only_the_connection_a_clipboard_request_went_to_may_answer_it() {
    use scribe_common::protocol::{ClipboardDecision, ClipboardOp};

    let mut fixture = transfer_fixture([None, None]).await;
    let guest = add_transfer_viewer(&fixture).await;
    fixture.writer.queue().set_capability(Cap::ClipboardGating, true);
    let (_writer, mut program) = program(&fixture).await;
    let mut frames = host_frames(&mut fixture);
    let server = fixture.server.clone();
    let window_id = fixture.source_window;
    let mut host = ClientDispatchContext {
        server: &server,
        writer: &fixture.writer,
        window_id,
        is_remote: false,
    };
    let mut peer = ClientDispatchContext {
        server: &server,
        writer: &guest.writer,
        window_id,
        is_remote: true,
    };
    {
        let sessions = server.live_sessions.read().await;
        let policy = scribe_common::config::ClipboardPolicyConfig {
            read_mode: scribe_common::config::ClipboardMode::Prompt,
            ..scribe_common::config::ClipboardPolicyConfig::default()
        };
        let refresh = ClipboardCommand::RefreshPolicy { policy };
        assert!(sessions[&fixture.left_session].clipboard_command_tx.send(refresh).is_ok());
    }

    // The program asks for the clipboard, and the host is asked whether it may.
    program.write_all(b"\x1b]52;c;?\x07").await.unwrap();
    let prompt = frame_within(&mut frames, LIMIT, |frame| match frame {
        ServerMessage::ClipboardPromptRequest { request_id, op: ClipboardOp::Read, .. } => {
            Some(*request_id)
        }
        _ => None,
    })
    .await
    .expect("the host was never asked");

    // The guest approves it, for good. Nothing is read, and the prompt is
    // still the host's to answer.
    let approve =
        |decision| ClientMessage::ClipboardPromptResponse { request_id: prompt, decision };
    dispatch_message(approve(ClipboardDecision::AlwaysAllow), &mut peer).await;
    assert_eq!(frame_within(&mut frames, SILENCE, clipboard_read_asked).await, None);
    dispatch_message(approve(ClipboardDecision::AllowOnce), &mut host).await;
    let read = frame_within(&mut frames, LIMIT, clipboard_read_asked)
        .await
        .expect("the host's own answer was not taken");

    // The guest supplies the clipboard. The program is told nothing, and the
    // read is still the host's to answer.
    let supply = |text: &str| ClientMessage::ClipboardBridgeReadReply {
        request_id: read,
        payload: Ok(text.to_owned()),
    };
    dispatch_message(supply("planted"), &mut peer).await;
    assert!(program_hears_nothing(&mut program).await, "the guest's text reached the program");
    dispatch_message(supply("mine"), &mut host).await;
    let mut told = Vec::new();
    timeout(LIMIT, async {
        while !told.windows(8).any(|window| window == b"bWluZQ==") {
            let mut chunk = [0u8; 64];
            let len = program.read(&mut chunk).await.unwrap();
            told.extend_from_slice(chunk.get(..len).unwrap());
        }
    })
    .await
    .expect("the host's clipboard never reached the program");
}

/// A shared-window fixture whose host advertises clipboard gating and whose
/// left session prompts for clipboard reads.
async fn prompting_for_reads() -> (TransferFixture, scribe_pty::async_fd::AsyncPtyFd) {
    let fixture = transfer_fixture([None, None]).await;
    fixture.writer.queue().set_capability(Cap::ClipboardGating, true);
    let (_writer, program) = program(&fixture).await;
    let sessions = fixture.server.live_sessions.read().await;
    let policy = scribe_common::config::ClipboardPolicyConfig {
        read_mode: scribe_common::config::ClipboardMode::Prompt,
        ..scribe_common::config::ClipboardPolicyConfig::default()
    };
    let refresh = ClipboardCommand::RefreshPolicy { policy };
    assert!(sessions[&fixture.left_session].clipboard_command_tx.send(refresh).is_ok());
    drop(sessions);
    (fixture, program)
}

fn clipboard_read_prompted(frame: &ServerMessage) -> Option<scribe_common::protocol::PromptId> {
    match frame {
        ServerMessage::ClipboardPromptRequest {
            request_id,
            op: scribe_common::protocol::ClipboardOp::Read,
            ..
        } => Some(*request_id),
        _ => None,
    }
}

/// The next clipboard prompt or bridge read sent down `connection`.
async fn next_clipboard_frame(
    connection: &mut (impl tokio::io::AsyncRead + Unpin),
) -> ServerMessage {
    loop {
        let frame: ServerMessage = read_message(connection).await.unwrap();
        let clipboard = matches!(
            frame,
            ServerMessage::ClipboardPromptRequest { .. }
                | ServerMessage::ClipboardBridgeReadRequest { .. }
        );
        if clipboard {
            return frame;
        }
    }
}

/// The id of the next clipboard read prompt sent down `connection`.
async fn next_clipboard_read_prompt(
    connection: &mut (impl tokio::io::AsyncRead + Unpin),
) -> scribe_common::protocol::PromptId {
    loop {
        let frame: ServerMessage = read_message(connection).await.unwrap();
        if let Some(prompt) = clipboard_read_prompted(&frame) {
            return prompt;
        }
    }
}

/// Read the program's side until it holds `wanted` OSC 52 replies, and
/// require every one of them to be empty.
async fn expect_empty_clipboard_replies(
    program: &mut scribe_pty::async_fd::AsyncPtyFd,
    wanted: usize,
) {
    const HEAD: &[u8] = b"\x1b]52;c;";
    let mut told = Vec::new();
    let heads = |bytes: &[u8]| bytes.windows(HEAD.len()).filter(|window| *window == HEAD).count();
    timeout(LIMIT, async {
        // A reply is its head and then a terminator, BEL or ESC \.
        while heads(&told) < wanted || told.ends_with(HEAD) {
            let mut chunk = [0u8; 64];
            let len = program.read(&mut chunk).await.unwrap();
            told.extend_from_slice(chunk.get(..len).unwrap());
        }
    })
    .await
    .expect("the program was left waiting for its clipboard reply");
    for (at, _) in told.windows(HEAD.len()).enumerate().filter(|(_, window)| *window == HEAD) {
        let after = told.get(at + HEAD.len()).copied();
        assert!(matches!(after, Some(0x07 | 0x1b)), "a reply carried text: {told:?}");
    }
}

/// A prompt is answerable only by the connection it was sent to, so when
/// that connection goes the prompt has to end with it. It used to stay
/// pending until the session did: every later read was deferred behind it
/// and its program left waiting, which for that session was the end of
/// clipboard reads. Now the prompt, and what was deferred behind it, is
/// denied, and the next request asks whoever controls the window then.
// @lat: [[server#Sessions#Clipboard Gating#Only the addressee answers]]
#[tokio::test]
async fn a_clipboard_prompt_ends_when_the_connection_it_was_sent_to_leaves() {
    let (mut fixture, mut program) = prompting_for_reads().await;
    let mut frames = host_frames(&mut fixture);
    let (server, window, id) =
        (fixture.server.clone(), fixture.source_window, fixture.left_session);

    // Two reads: the first raises the prompt, the second waits behind it.
    program.write_all(b"\x1b]52;c;?\x07\x1b]52;c;?\x07").await.unwrap();
    frame_within(&mut frames, LIMIT, clipboard_read_prompted).await.expect("the host was asked");
    assert_eq!(frame_within(&mut frames, SILENCE, clipboard_read_prompted).await, None);

    detach_client_window(window, &server, &fixture.writer, false).await;
    expect_empty_clipboard_replies(&mut program, 2).await;

    // Another connection takes the unconnected window and attaches.
    let (next, mut next_client) = ci_test_writer();
    next.queue().set_capability(Cap::ClipboardGating, true);
    let claim = HelloClaim {
        requested_window_id: Some(window),
        intent: ClaimIntent::Plain,
        terminal_images: TerminalImageCapabilities::default(),
        controller: &ControllerIdentity::Local,
    };
    assert_eq!(handle_client_hello(claim, &server, &next).await, window);
    attach_sole_sink(&server.live_sessions.read().await[&id], &next);
    program.write_all(b"\x1b]52;c;?\x07").await.unwrap();
    let asked = async {
        while clipboard_read_prompted(&read_message(&mut next_client).await.unwrap()).is_none() {}
    };
    timeout(LIMIT, asked).await.expect("the new controller was not asked");
}

/// A remote controller's "always" counts for the request it answers and no
/// further. It used to change the session's clipboard mode for good, so the
/// mode stayed on allow after the owner took the window back, and every later
/// program in that session read the host's clipboard unasked.
// @lat: [[server#Sessions#Clipboard Gating#Only the addressee answers]]
#[tokio::test]
async fn a_remote_controllers_always_allow_is_an_allow_once() {
    use scribe_common::protocol::ClipboardDecision;

    assert_eq!(
        clipboard_decision_from(ClipboardDecision::AlwaysAllow, false),
        ClipboardDecision::AlwaysAllow
    );
    assert_eq!(
        clipboard_decision_from(ClipboardDecision::AlwaysDeny, true),
        ClipboardDecision::DenyOnce
    );

    let (mut fixture, mut program) = prompting_for_reads().await;
    let mut frames = host_frames(&mut fixture);
    let server = fixture.server.clone();
    // The window's controller, reached over a remote transport. No burst
    // window, so the second read cannot reuse the first decision.
    let mut peer = ClientDispatchContext {
        server: &server,
        writer: &fixture.writer,
        window_id: fixture.source_window,
        is_remote: true,
    };
    {
        let sessions = server.live_sessions.read().await;
        let policy = scribe_common::config::ClipboardPolicyConfig {
            read_mode: scribe_common::config::ClipboardMode::Prompt,
            burst_window_ms: 0,
            ..scribe_common::config::ClipboardPolicyConfig::default()
        };
        let refresh = ClipboardCommand::RefreshPolicy { policy };
        assert!(sessions[&fixture.left_session].clipboard_command_tx.send(refresh).is_ok());
    }

    program.write_all(b"\x1b]52;c;?\x07").await.unwrap();
    let prompt = frame_within(&mut frames, LIMIT, clipboard_read_prompted)
        .await
        .expect("the peer was asked");
    let always = ClientMessage::ClipboardPromptResponse {
        request_id: prompt,
        decision: ClipboardDecision::AlwaysAllow,
    };
    dispatch_message(always, &mut peer).await;
    let read = frame_within(&mut frames, LIMIT, clipboard_read_asked).await.expect("allowed once");
    let reply =
        ClientMessage::ClipboardBridgeReadReply { request_id: read, payload: Ok(String::new()) };
    dispatch_message(reply, &mut peer).await;
    expect_empty_clipboard_replies(&mut program, 1).await;

    // The next read is asked about again instead of going straight through.
    program.write_all(b"\x1b]52;c;?\x07").await.unwrap();
    let next = frame_within(&mut frames, LIMIT, |frame| {
        clipboard_read_prompted(frame).map(|_| true).or(clipboard_read_asked(frame).map(|_| false))
    })
    .await;
    assert_eq!(next, Some(true), "the peer's \"always\" outlived the request it answered");
}

/// A handoff carries the cell size last applied, not the one last reported.
/// The successor answers `CSI 14 t` from what it is handed, and the PTY it
/// inherits keeps the winsize of the last applied resize, so a report that
/// was recorded and never applied must not travel: here an attach that named
/// cells and no grid.
#[tokio::test]
async fn a_handoff_carries_the_applied_cell_size_not_an_unapplied_report() {
    let fixture = transfer_fixture([None, None]).await;
    let (id, live_sessions) = (fixture.left_session, &fixture.server.live_sessions);
    let applied = TerminalSize { cols: 100, rows: 30, cell_width: 9, cell_height: 18 };
    apply_session_resize(id, applied, live_sessions).await;
    let cells_only = TerminalSize { cols: 0, rows: 0, cell_width: 11, cell_height: 23 };
    drop(
        live_sessions.write().await.get_mut(&id).unwrap().prepare_attach_data(id, Some(cells_only)),
    );
    {
        let sessions = live_sessions.read().await;
        let reported = (sessions[&id].meta.cell_width, sessions[&id].meta.cell_height);
        assert_eq!(reported, (11, 23), "the report was not recorded");
    }

    let (handed, _fds) = serialize_live_for_handoff(live_sessions).await;
    let session = handed.iter().find(|session| session.session_id == id).expect("handed off");
    assert_eq!((session.cell_width, session.cell_height), (9, 18));
    let pty = rustix::termios::tcgetwinsize(fixture.slaves.first().unwrap()).unwrap();
    assert_eq!(
        (pty.ws_xpixel / pty.ws_col, pty.ws_ypixel / pty.ws_row),
        (session.cell_width, session.cell_height),
        "the cells handed off are not the PTY's"
    );
}

/// A re-home tells the window a session LEFT that it can no longer answer the
/// session's clipboard requests, and only that window. It used to tell both.
/// The reader resolves whom to ask per request, so a read raised around the
/// move was sent to the new window's controller and then denied by the notice
/// naming that same controller: the program got an empty reply and the user
/// a dialog that did nothing. Here the reader holds the read, parked on the
/// `Term`, until the move has committed and the new window has attached.
// @lat: [[server#Sessions#Clipboard Gating#Only the addressee answers]]
#[tokio::test]
async fn a_rehome_does_not_cancel_a_prompt_sent_to_the_window_it_moved_into() {
    let mut fixture = move_fixture(2, [None; 4]).await;
    let id = fixture.sessions[0];
    fixture.target_writer.queue().set_capability(Cap::ClipboardGating, true);
    let fd = fixture.slaves.first().unwrap().try_clone().unwrap();
    let mut attributes = rustix::termios::tcgetattr(&fd).unwrap();
    attributes.make_raw();
    rustix::termios::tcsetattr(&fd, rustix::termios::OptionalActions::Now, &attributes).unwrap();
    let mut program = scribe_pty::async_fd::AsyncPtyFd::new(fd).unwrap();
    let term = {
        let sessions = fixture.server.live_sessions.read().await;
        let policy = scribe_common::config::ClipboardPolicyConfig {
            read_mode: scribe_common::config::ClipboardMode::Prompt,
            ..scribe_common::config::ClipboardPolicyConfig::default()
        };
        let refresh = ClipboardCommand::RefreshPolicy { policy };
        assert!(sessions[&id].clipboard_command_tx.send(refresh).is_ok());
        Arc::clone(&sessions[&id].handles.term)
    };

    // The reader takes the read off the PTY and waits for the Term to parse it.
    let busy_term = term.lock().await;
    program.write_all(b"\x1b]52;c;?\x07").await.unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;

    // The session swaps into the other window, whose client attaches it.
    let moved = fixture.run(301, 2, WorkspaceMoveOperation::Swap).await;
    assert_eq!(moved.result, WorkspaceMoveResult::Moved);
    attach_sole_sink(&fixture.server.live_sessions.read().await[&id], &fixture.target_writer);
    drop(busy_term);

    let prompt = timeout(LIMIT, next_clipboard_read_prompt(&mut fixture.target_read))
        .await
        .expect("the new window's controller was not asked");
    assert!(program_hears_nothing(&mut program).await, "the prompt was answered for its user");

    // And it is still theirs to answer.
    let mut controller = ClientDispatchContext {
        server: &fixture.server,
        writer: &fixture.target_writer,
        window_id: fixture.target_window,
        is_remote: false,
    };
    let deny = ClientMessage::ClipboardPromptResponse {
        request_id: prompt,
        decision: scribe_common::protocol::ClipboardDecision::DenyOnce,
    };
    dispatch_message(deny, &mut controller).await;
    expect_empty_clipboard_replies(&mut program, 1).await;
}

/// A connection that takes `window` over and attaches `session`, with
/// clipboard gating, and the client's end of it.
async fn takes_over(
    fixture: &TransferFixture,
    controller: &ControllerIdentity,
) -> (SharedWriter, tokio::net::UnixStream) {
    let (writer, client) = ci_test_writer();
    writer.queue().set_capability(Cap::ClipboardGating, true);
    let claim = HelloClaim {
        requested_window_id: Some(fixture.source_window),
        intent: ClaimIntent::Takeover,
        terminal_images: TerminalImageCapabilities::default(),
        controller,
    };
    assert_eq!(handle_client_hello(claim, &fixture.server, &writer).await, fixture.source_window);
    let sessions = fixture.server.live_sessions.read().await;
    attach_sole_sink(&sessions[&fixture.left_session], &writer);
    (writer, client)
}

/// [`prompting_for_reads`] with a burst window that cannot run out under a
/// test, so a second read is always inside it.
async fn prompting_for_reads_in_one_long_burst()
-> (TransferFixture, scribe_pty::async_fd::AsyncPtyFd) {
    let (fixture, program) = prompting_for_reads().await;
    let sessions = fixture.server.live_sessions.read().await;
    let policy = scribe_common::config::ClipboardPolicyConfig {
        read_mode: scribe_common::config::ClipboardMode::Prompt,
        burst_window_ms: 10_000,
        ..scribe_common::config::ClipboardPolicyConfig::default()
    };
    let refresh = ClipboardCommand::RefreshPolicy { policy };
    assert!(sessions[&fixture.left_session].clipboard_command_tx.send(refresh).is_ok());
    drop(sessions);
    (fixture, program)
}

/// Inside the burst window a decision spares the connection that made it a
/// second prompt, and nobody else: a request that would go to a different
/// connection prompts, whether or not the reader was told the first one had
/// gone. Here the window's controller is replaced with no notice at all.
// @lat: [[server#Sessions#Clipboard Gating#Only the addressee answers]]
#[tokio::test]
async fn a_clipboard_decision_is_reused_only_for_the_connection_that_made_it() {
    use scribe_common::protocol::ClipboardDecision;

    let (mut fixture, mut program) = prompting_for_reads_in_one_long_burst().await;
    let (server, window_id, id) =
        (fixture.server.clone(), fixture.source_window, fixture.left_session);
    let host = Arc::clone(&fixture.writer);
    let mut as_host =
        ClientDispatchContext { server: &server, writer: &host, window_id, is_remote: false };

    program.write_all(b"\x1b]52;c;?\x07").await.unwrap();
    let request_id =
        timeout(LIMIT, next_clipboard_read_prompt(&mut fixture.client_read)).await.unwrap();
    let allow = ClientMessage::ClipboardPromptResponse {
        request_id,
        decision: ClipboardDecision::AllowOnce,
    };
    dispatch_message(allow, &mut as_host).await;
    let read = timeout(LIMIT, next_clipboard_frame(&mut fixture.client_read)).await.unwrap();
    assert!(matches!(read, ServerMessage::ClipboardBridgeReadRequest { .. }), "{read:?}");

    // The same connection again: its own decision stands, no second prompt.
    program.write_all(b"\x1b]52;c;?\x07").await.unwrap();
    let again = timeout(LIMIT, next_clipboard_frame(&mut fixture.client_read)).await.unwrap();
    assert!(matches!(again, ServerMessage::ClipboardBridgeReadRequest { .. }), "{again:?}");

    // Another connection controls the window now, and the reader was not told.
    let (other, mut other_client) = ci_test_writer();
    other.queue().set_capability(Cap::ClipboardGating, true);
    let share = WindowShare::new_single_controller(Participant::local(&other));
    server.window_shares.write().await.insert(window_id, share);
    attach_alongside(&server.live_sessions, id, &other).await;
    program.write_all(b"\x1b]52;c;?\x07").await.unwrap();
    let first = timeout(LIMIT, next_clipboard_frame(&mut other_client)).await.unwrap();
    assert!(
        matches!(first, ServerMessage::ClipboardPromptRequest { .. }),
        "one connection's decision was used for another's clipboard: {first:?}"
    );
}

/// The burst cache holds one user's answer, not a grant on the window. A
/// remote controller allows a read; the owner takes the window back; a read
/// inside the burst window used to reuse the peer's "allow" and go to the
/// owner as a bridge read, so the owner's clipboard reached the program with
/// nobody asked. The owner is prompted instead.
// @lat: [[server#Sessions#Clipboard Gating#Only the addressee answers]]
#[tokio::test]
async fn a_peers_clipboard_decision_is_not_reused_after_the_owner_takes_the_window_back() {
    use scribe_common::protocol::ClipboardDecision;

    let (fixture, mut program) = prompting_for_reads_in_one_long_burst().await;
    let (server, window_id) = (fixture.server.clone(), fixture.source_window);

    let remote = ControllerIdentity::Remote { device_name: "peer".to_owned() };
    let (peer, mut peer_client) = takes_over(&fixture, &remote).await;
    let mut as_peer =
        ClientDispatchContext { server: &server, writer: &peer, window_id, is_remote: true };
    program.write_all(b"\x1b]52;c;?\x07").await.unwrap();
    let request_id = timeout(LIMIT, next_clipboard_read_prompt(&mut peer_client)).await.unwrap();
    let allow = ClientMessage::ClipboardPromptResponse {
        request_id,
        decision: ClipboardDecision::AllowOnce,
    };
    dispatch_message(allow, &mut as_peer).await;
    let read = timeout(LIMIT, next_clipboard_frame(&mut peer_client)).await.unwrap();
    let ServerMessage::ClipboardBridgeReadRequest { request_id: read_id, .. } = read else {
        panic!("the peer's allow did not reach its own clipboard: {read:?}");
    };
    let reply =
        ClientMessage::ClipboardBridgeReadReply { request_id: read_id, payload: Ok(String::new()) };
    dispatch_message(reply, &mut as_peer).await;
    expect_empty_clipboard_replies(&mut program, 1).await;

    let (_owner, mut owner_client) = takes_over(&fixture, &ControllerIdentity::Local).await;
    program.write_all(b"\x1b]52;c;?\x07").await.unwrap();
    let first = timeout(LIMIT, next_clipboard_frame(&mut owner_client)).await.unwrap();
    assert!(
        matches!(first, ServerMessage::ClipboardPromptRequest { .. }),
        "the owner's clipboard was read on the peer's say-so: {first:?}"
    );
}

/// What a decision allows is served through the connection that made it. The
/// window's controller can change between an answer and its use, and the
/// reader used to look the controller up again at that point: one
/// connection's "allow" then asked another connection for its clipboard.
/// Here the host is asked, the window passes to someone else before the
/// reader has heard of it, and the host's answer arrives.
// @lat: [[server#Sessions#Clipboard Gating#Only the addressee answers]]
#[tokio::test]
async fn a_clipboard_allow_is_served_through_the_connection_that_gave_it() {
    let (mut fixture, mut program) = prompting_for_reads().await;
    let (server, window_id, id) =
        (fixture.server.clone(), fixture.source_window, fixture.left_session);
    program.write_all(b"\x1b]52;c;?\x07").await.unwrap();
    let request_id =
        timeout(LIMIT, next_clipboard_read_prompt(&mut fixture.client_read)).await.unwrap();

    let (other, mut other_client) = ci_test_writer();
    other.queue().set_capability(Cap::ClipboardGating, true);
    let share = WindowShare::new_single_controller(Participant::local(&other));
    server.window_shares.write().await.insert(window_id, share);
    attach_alongside(&server.live_sessions, id, &other).await;
    let allow = ClipboardCommand::PromptResponse {
        request_id,
        decision: scribe_common::protocol::ClipboardDecision::AllowOnce,
        from: Arc::clone(&fixture.writer),
    };
    assert!(server.live_sessions.read().await[&id].clipboard_command_tx.send(allow).is_ok());

    let asked = timeout(LIMIT, next_clipboard_frame(&mut fixture.client_read)).await.unwrap();
    assert!(matches!(asked, ServerMessage::ClipboardBridgeReadRequest { .. }), "{asked:?}");
    let stray = timeout(SILENCE, next_clipboard_frame(&mut other_client)).await;
    assert!(stray.is_err(), "another connection's clipboard was asked for: {stray:?}");
}
