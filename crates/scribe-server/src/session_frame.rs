//! Capture a display viewport directly from the authoritative terminal.
//!
//! Mobile consumers never resume an ANSI parser from a lossy screen replay.
//! Saved cursors, inactive grids and partial sequences stay in the server Term.

use alacritty_terminal::{
    Term,
    grid::Dimensions as _,
    index::{Column, Line, Point},
    term::{TermMode, cell::Flags},
};
use scribe_pty::event_listener::ScribeEventListener;
use scribe_remote_core::frame::{
    Cell, CellStyle, Color, Cursor, CursorShape, DecModes, Frame, FrameError, InputModes,
    MAX_CELL_BYTES, MAX_HISTORY_OFFSET, Run, Underline, push_cell, validate_size,
};
use vte::ansi::{Color as TerminalColor, CursorShape as TerminalCursorShape};

/// Capture while the caller holds the session's Term lock. This never mutates
/// its display offset, input modes, cursor, grid or PTY dimensions.
// @lat: [[protocol#Protocol#Mobile Display Frames]]
pub fn capture(term: &Term<ScribeEventListener>, history_offset: u32) -> Result<Frame, FrameError> {
    let columns = u16::try_from(term.columns()).map_err(|_| FrameError::Dimensions)?;
    let rows = u16::try_from(term.screen_lines()).map_err(|_| FrameError::Dimensions)?;
    validate_size(columns, rows)?;
    let mode = *term.mode();
    let alternate_screen = mode.contains(TermMode::ALT_SCREEN);
    let available_history = if alternate_screen {
        0
    } else {
        u32::try_from(term.history_size()).unwrap_or(u32::MAX).min(MAX_HISTORY_OFFSET)
    };
    let offset = history_offset.min(available_history);
    let offset_line = i32::try_from(offset).map_err(|_| FrameError::State)?;
    let lines = (0..rows)
        .map(|row| capture_row(term, Line(i32::from(row) - offset_line), columns))
        .collect::<Result<Vec<_>, _>>()?;
    let frame = Frame {
        columns,
        rows,
        lines,
        cursor: capture_cursor(term, offset == 0)?,
        modes: capture_modes(mode),
        alternate_screen,
        history_offset: offset,
        available_history,
        images: None,
    };
    frame.validate()?;
    Ok(frame)
}

fn capture_row(
    term: &Term<ScribeEventListener>,
    line: Line,
    columns: u16,
) -> Result<Vec<Run>, FrameError> {
    let mut row = Vec::new();
    // GridIterator advances before yielding, matching Grid::display_iter.
    let start = Point::new(line - 1, Column(usize::from(columns) - 1));
    for source in term.grid().iter_from(start).take(usize::from(columns)) {
        push_cell(&mut row, capture_cell(source.cell)?)?;
    }
    Ok(row)
}

fn capture_cell(source: &alacritty_terminal::term::cell::Cell) -> Result<Cell, FrameError> {
    let base = if source.c.is_control() { ' ' } else { source.c };
    let mut text = base.to_string();
    for mark in source.zerowidth().unwrap_or_default() {
        if text.len().saturating_add(mark.len_utf8()) > MAX_CELL_BYTES {
            return Err(FrameError::Cell);
        }
        text.push(*mark);
    }
    Ok(Cell {
        text,
        foreground: capture_color(source.fg),
        background: capture_color(source.bg),
        underline_color: source.underline_color().map(capture_color),
        underline: capture_underline(source.flags),
        style: capture_style(source.flags),
    })
}

fn capture_style(flags: Flags) -> CellStyle {
    let bits = [
        (Flags::BOLD, CellStyle::BOLD),
        (Flags::DIM, CellStyle::DIM),
        (Flags::ITALIC, CellStyle::ITALIC),
        (Flags::INVERSE, CellStyle::INVERSE),
        (Flags::HIDDEN, CellStyle::HIDDEN),
        (Flags::STRIKEOUT, CellStyle::STRIKE),
        (Flags::WIDE_CHAR, CellStyle::WIDE),
        (Flags::WIDE_CHAR_SPACER, CellStyle::WIDE_SPACER),
        (Flags::WRAPLINE, CellStyle::WRAP),
    ]
    .into_iter()
    .filter(|(source, _)| flags.contains(*source))
    .fold(0, |bits, (_, target)| bits | target);
    CellStyle(bits)
}

fn capture_underline(flags: Flags) -> Underline {
    [
        (Flags::DOUBLE_UNDERLINE, Underline::Double),
        (Flags::UNDERCURL, Underline::Curly),
        (Flags::DOTTED_UNDERLINE, Underline::Dotted),
        (Flags::DASHED_UNDERLINE, Underline::Dashed),
        (Flags::UNDERLINE, Underline::Single),
    ]
    .into_iter()
    .find_map(|(flag, value)| flags.contains(flag).then_some(value))
    .unwrap_or_default()
}

fn capture_color(color: TerminalColor) -> Color {
    match crate::session_manager::convert_color(color) {
        scribe_common::screen::ScreenColor::Named(value) => Color::Named(value),
        scribe_common::screen::ScreenColor::Indexed(value) => Color::Indexed(value),
        scribe_common::screen::ScreenColor::Rgb { r, g, b } => Color::Rgb { r, g, b },
    }
}

fn capture_cursor(term: &Term<ScribeEventListener>, live: bool) -> Result<Cursor, FrameError> {
    let point = term.grid().cursor.point;
    let shape = match term.cursor_style().shape {
        TerminalCursorShape::Block | TerminalCursorShape::Hidden => CursorShape::Block,
        TerminalCursorShape::Beam => CursorShape::Beam,
        TerminalCursorShape::Underline => CursorShape::Underline,
        TerminalCursorShape::HollowBlock => CursorShape::Hollow,
    };
    Ok(Cursor {
        column: u16::try_from(point.column.0).map_err(|_| FrameError::State)?,
        row: u16::try_from(point.line.0).map_err(|_| FrameError::State)?,
        shape,
        visible: live
            && term.mode().contains(TermMode::SHOW_CURSOR)
            && term.cursor_style().shape != TerminalCursorShape::Hidden,
    })
}

pub fn capture_modes(mode: TermMode) -> InputModes {
    let kitty = [
        (TermMode::DISAMBIGUATE_ESC_CODES, 1),
        (TermMode::REPORT_EVENT_TYPES, 2),
        (TermMode::REPORT_ALTERNATE_KEYS, 4),
        (TermMode::REPORT_ALL_KEYS_AS_ESC, 8),
        (TermMode::REPORT_ASSOCIATED_TEXT, 16),
    ]
    .into_iter()
    .filter(|(flag, _)| mode.contains(*flag))
    .fold(0, |bits, (_, flag)| bits | flag);
    let mouse =
        [(TermMode::MOUSE_MOTION, 3), (TermMode::MOUSE_DRAG, 2), (TermMode::MOUSE_REPORT_CLICK, 1)]
            .into_iter()
            .find_map(|(flag, value)| mode.contains(flag).then_some(value))
            .unwrap_or_default();
    let dec = [
        (TermMode::APP_CURSOR, DecModes::APPLICATION_CURSOR),
        (TermMode::APP_KEYPAD, DecModes::APPLICATION_KEYPAD),
        (TermMode::BRACKETED_PASTE, DecModes::BRACKETED_PASTE),
        (TermMode::FOCUS_IN_OUT, DecModes::FOCUS_EVENTS),
        (TermMode::SGR_MOUSE, DecModes::SGR_MOUSE),
        (TermMode::UTF8_MOUSE, DecModes::UTF8_MOUSE),
    ]
    .into_iter()
    .filter(|(flag, _)| mode.contains(*flag))
    .fold(0, |bits, (_, flag)| bits | flag);
    let wheel = mouse != 0 && mode.contains(TermMode::ALT_SCREEN | TermMode::SGR_MOUSE);
    InputModes { dec: DecModes(dec), kitty, mouse, wheel }
}
