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
