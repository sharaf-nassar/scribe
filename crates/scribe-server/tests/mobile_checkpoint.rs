//! Mobile state-transfer evidence against the real server Term and replay path.

use std::sync::Arc;

use alacritty_terminal::{
    Term,
    grid::Dimensions,
    index::{Column, Line, Point},
};
use scribe_common::{
    ids::SessionId,
    screen_replay::{build_session_replay, decompress_session_replay},
};
use scribe_pty::event_listener::ScribeEventListener;
use scribe_remote_core::frame::{Cell, Color, DecModes, Frame, FrameError};
use scribe_server::{
    session_frame::capture,
    session_manager::{build_term_config, snapshot_term},
};
use tokio::sync::{Mutex, mpsc};
use vte::ansi::Processor;

struct Size;
impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        8
    }
    fn screen_lines(&self) -> usize {
        8
    }
    fn columns(&self) -> usize {
        40
    }
}

fn new_term() -> Term<ScribeEventListener> {
    let (sender, _) = mpsc::unbounded_channel();
    Term::new(build_term_config(100), &Size, ScribeEventListener::new(SessionId::new(), sender))
}

fn first_cell(frame: &Frame) -> Result<&Cell, FrameError> {
    frame.lines.first().and_then(|line| line.first()).map(|run| &run.cell).ok_or(FrameError::Cell)
}

// @lat: [[test#Test Harness#Mobile Authoritative Frames]]
#[tokio::test]
async fn server_replay_gaps_require_authoritative_frames() {
    let cases = [
        ("plain ANSI", "\x1b[31mred\x1b[0m", "", true),
        ("combining marks", "e\u{301}", "", false),
        ("current SGR", "\x1b[31mred", "X", false),
        ("inactive primary grid", "primary\x1b[?1049halternate", "\x1b[?1049l", false),
        ("partial parser sequence", "\x1b[", "31mX", false),
        ("Kitty keyboard mode", "\x1b[>1u", "", false),
    ];
    for (name, before, after, preserved) in cases {
        let mut source = new_term();
        let mut processor: Processor = Processor::new();
        processor.advance(&mut source, before.as_bytes());
        let term = Arc::new(Mutex::new(source));
        let registry = scribe_server::ipc_server::new_live_session_registry();
        let commit = scribe_server::ipc_server::TermCommit::default();
        // Exercise production attach capture, not the probe's fixture projection.
        let (replay, _) = scribe_server::attach_flow::take_session_replay(
            SessionId::new(),
            &term,
            &commit,
            &registry,
        )
        .await
        .unwrap();
        let mut resumed = new_term();
        let mut resumed_processor: Processor = Processor::new();
        resumed_processor.advance(&mut resumed, &decompress_session_replay(&replay).unwrap());
        let mut live_source = term.lock().await;
        processor.advance(&mut *live_source, after.as_bytes());
        resumed_processor.advance(&mut resumed, after.as_bytes());
        let expected = capture(&live_source, 0).unwrap();
        assert_eq!(expected == capture(&resumed, 0).unwrap(), preserved, "{name}");
        expected.validate().unwrap();
        let bytes = rmp_serde::to_vec_named(&expected).unwrap();
        let decoded: Frame = rmp_serde::from_slice(&bytes).unwrap();
        decoded.validate().unwrap();
        assert_eq!(decoded, expected, "{name}");
    }
}

#[test]
fn capture_reads_current_server_state_without_mutation() {
    let mut term = new_term();
    let mut parser: Processor = Processor::new();
    parser.advance(&mut term, "e\u{301}\x1b[>1u\x1b[?2004h".as_bytes());
    let frame = capture(&term, 0).unwrap();
    assert_eq!(first_cell(&frame).unwrap().text, "e\u{301}");
    assert_eq!(frame.modes.kitty, 1);
    assert!(frame.modes.dec.contains(DecModes::BRACKETED_PASTE));
    let snapshot = snapshot_term(&term);
    let replay = build_session_replay(&snapshot).unwrap();
    assert!(
        !decompress_session_replay(&replay).unwrap().windows(2).any(|bytes| bytes == [0xcc, 0x81])
    );

    parser.advance(&mut term, b"\x1bcprimary\x1b[?1049halt");
    assert!(capture(&term, 0).unwrap().alternate_screen);
    parser.advance(&mut term, b"\x1b[?1049l");
    assert_eq!(first_cell(&capture(&term, 0).unwrap()).unwrap().text, "p");
    parser.advance(&mut term, b"\x1bc\x1b[");
    assert_eq!(first_cell(&capture(&term, 0).unwrap()).unwrap().text, " ");
    parser.advance(&mut term, b"31mX");
    let completed = capture(&term, 0).unwrap();
    assert_eq!(first_cell(&completed).unwrap().text, "X");
    assert_eq!(first_cell(&completed).unwrap().foreground, Color::Named(1));

    parser.advance(&mut term, b"\x1bc");
    for _ in 0..20 {
        parser.advance(&mut term, b"history\r\n");
    }
    let old_offset = term.grid().display_offset();
    let old_cursor = term.grid().cursor.point;
    let history = capture(&term, 10).unwrap();
    assert_eq!(history.history_offset, 10);
    assert!(!history.cursor.visible);
    assert_eq!(term.grid().display_offset(), old_offset);
    assert_eq!(term.grid().cursor.point, old_cursor);
    assert_eq!(term.columns(), 40);
    assert_eq!(term.screen_lines(), 8);
    let point = Point::new(Line(-1), Column(39));
    assert_eq!(term.grid().iter_from(point).next().map(|cell| cell.c), Some('h'));
}
