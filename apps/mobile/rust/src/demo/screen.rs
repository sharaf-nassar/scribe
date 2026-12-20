//! A demo session's screen: styled lines kept unwrapped, laid out to whatever
//! grid is asked for. Keeping the lines and not a grid is what lets a session
//! reflow when a phone fits it to itself and back.

use std::collections::VecDeque;

use scribe_remote_core::frame::{
    Cell, CellStyle, Color, Cursor, CursorShape, Frame, InputModes, MAX_CELL_BYTES,
    MAX_HISTORY_OFFSET, Run, Underline,
};
use unicode_width::UnicodeWidthChar;

/// Lines a session keeps. Older ones are dropped, as a terminal's are.
const KEPT: usize = 400;

/// A colour and style for a stretch of text.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Ink {
    color: Color,
    style: u16,
}

impl Ink {
    /// The terminal's own text colour.
    pub(crate) const PLAIN: Self = Self { color: Color::Named(256), style: 0 };
    pub(crate) const BOLD: Self = Self { color: Color::Named(256), style: CellStyle::BOLD };
    pub(crate) const RED: Self = Self::ansi(1);
    pub(crate) const GREEN: Self = Self::ansi(2);
    pub(crate) const YELLOW: Self = Self::ansi(3);
    pub(crate) const BLUE: Self = Self::ansi(4);
    pub(crate) const MAGENTA: Self = Self::ansi(5);
    pub(crate) const CYAN: Self = Self::ansi(6);
    /// Quiet text such as hints and timestamps, in the grey the app's own
    /// secondary text has. Terminal bright black is 2.4:1 on this ground.
    pub(crate) const QUIET: Self =
        Self { color: Color::Rgb { r: 0x9a, g: 0xa0, b: 0xa8 }, style: 0 };

    pub(crate) const fn ansi(index: u8) -> Self {
        Self { color: Color::Indexed(index), style: 0 }
    }

    pub(crate) const fn bold(self) -> Self {
        Self { color: self.color, style: self.style | CellStyle::BOLD }
    }
}

/// One unwrapped line: stretches of text, each in one ink.
pub(crate) type Line = Vec<(Ink, String)>;

pub(crate) fn line(ink: Ink, text: &str) -> Line {
    vec![(ink, text.to_owned())]
}

#[derive(Default)]
pub(crate) struct Screen {
    lines: VecDeque<Line>,
}

impl Screen {
    pub(crate) fn push(&mut self, line: Line) {
        if self.lines.len() == KEPT {
            self.lines.pop_front();
        }
        self.lines.push_back(line);
    }

    /// Add `text` in one ink, a line for each of its lines.
    pub(crate) fn say(&mut self, ink: Ink, text: &str) {
        for part in text.split('\n') {
            self.push(line(ink, part));
        }
    }

    pub(crate) fn clear(&mut self) {
        self.lines.clear();
    }

    /// The viewport `history_offset` rows back from the end, on a grid of
    /// `columns` by `rows`. `prompt` is the line being typed, drawn last with
    /// the cursor after it; without one the cursor is hidden.
    pub(crate) fn frame(
        &self,
        prompt: Option<&Line>,
        columns: u16,
        rows: u16,
        history_offset: u32,
    ) -> Frame {
        let width = usize::from(columns);
        let height = usize::from(rows);
        let mut wrapped: Vec<Vec<Cell>> =
            self.lines.iter().chain(prompt).flat_map(|line| wrap(line, width)).collect();
        let mut cursor = None;
        if prompt.is_some() {
            // A line that ends exactly at the edge leaves the cursor on the next.
            if wrapped.last().is_some_and(|row| row.len() >= width) {
                wrapped.push(Vec::new());
            }
            cursor = wrapped.last().map(|row| (wrapped.len() - 1, row.len()));
        }
        let hidden = wrapped.len().saturating_sub(height);
        let available = u32::try_from(hidden).unwrap_or(u32::MAX).min(MAX_HISTORY_OFFSET);
        let offset = history_offset.min(available);
        let top = hidden - usize::try_from(offset).unwrap_or(0).min(hidden);
        let lines = (top..top + height)
            .map(|row| runs(wrapped.get(row).map_or(&[][..], Vec::as_slice), width))
            .collect();
        let shown = cursor.filter(|(row, _)| (top..top + height).contains(row));
        Frame {
            columns,
            rows,
            lines,
            cursor: Cursor {
                column: shown.map_or(0, |(_, column)| u16::try_from(column).unwrap_or(0)),
                row: shown.map_or(0, |(row, _)| u16::try_from(row - top).unwrap_or(0)),
                shape: CursorShape::Block,
                visible: shown.is_some(),
            },
            modes: InputModes::default(),
            alternate_screen: false,
            history_offset: offset,
            available_history: available,
            images: None,
        }
    }
}

fn cell(text: String, ink: Ink, style: u16) -> Cell {
    Cell {
        text,
        foreground: ink.color,
        background: Color::Named(257),
        underline_color: None,
        underline: Underline::None,
        style: CellStyle(ink.style | style),
    }
}

/// Lay one line out as rows of at most `width` cells. An empty line is one
/// empty row.
fn wrap(line: &Line, width: usize) -> Vec<Vec<Cell>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let glyphs = line.iter().flat_map(|(ink, text)| text.chars().map(move |glyph| (*ink, glyph)));
    for (ink, glyph) in glyphs {
        place(&mut rows, &mut row, glyph, ink, width);
    }
    rows.push(row);
    rows
}

/// Put one character after the last on `row`, starting a new row when it
/// does not fit. A wide character takes two cells and is never split.
fn place(rows: &mut Vec<Vec<Cell>>, row: &mut Vec<Cell>, glyph: char, ink: Ink, width: usize) {
    // A control character has no width, and nothing wider than the grid fits.
    let Some(cells) = glyph.width().filter(|cells| *cells <= width) else { return };
    if cells == 0 {
        // A combining mark joins the cell before it.
        let room = |cell: &&mut Cell| cell.text.len() + glyph.len_utf8() <= MAX_CELL_BYTES;
        if let Some(last) = row.last_mut().filter(room) {
            last.text.push(glyph);
        }
        return;
    }
    if row.len() + cells > width {
        rows.push(std::mem::take(row));
    }
    if cells == 2 {
        row.push(cell(glyph.into(), ink, CellStyle::WIDE));
        row.push(cell(" ".into(), ink, CellStyle::WIDE_SPACER));
    } else {
        row.push(cell(glyph.into(), ink, 0));
    }
}

/// One row of the grid: `cells` padded with blanks to `width`, equal
/// neighbours folded into runs.
fn runs(cells: &[Cell], width: usize) -> Vec<Run> {
    let blank = cell(" ".into(), Ink::PLAIN, 0);
    let padding = std::iter::repeat_n(&blank, width.saturating_sub(cells.len()));
    let mut row: Vec<Run> = Vec::new();
    for cell in cells.iter().take(width).chain(padding) {
        match row.last_mut() {
            Some(last) if last.cell == *cell && last.count < u16::MAX => last.count += 1,
            _ => row.push(Run { count: 1, cell: cell.clone() }),
        }
    }
    row
}

#[cfg(test)]
impl Screen {
    /// The screen's text, a line to a row, for tests to read.
    pub(crate) fn text(&self) -> String {
        let lines: Vec<String> = self
            .lines
            .iter()
            .map(|line| line.iter().map(|(_, text)| text.as_str()).collect())
            .collect();
        lines.join("\n")
    }
}
