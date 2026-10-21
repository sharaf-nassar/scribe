//! Isolated mobile feasibility probe. No sockets, PTYs or desktop runtime.
//!
//! The image scene now lives in the shared `scribe-remote-core` crate, which
//! this probe links directly; the palette stays source-included because it has
//! not been promoted out of the desktop client.

pub use scribe_remote_core::image_scene;
#[path = "../../../../crates/scribe-client/src/palette.rs"]
pub mod palette;

use alacritty_terminal::{
    event::VoidListener,
    grid::{Dimensions, Scroll},
    index::{Column, Line},
    term::{Config, Osc52, Term, TermMode, cell::Flags},
};
use scribe_common::screen::{
    CellFlags, CursorStyle, DecPrivateMode, ScreenCell, ScreenColor, ScreenSnapshot,
};
use scribe_common::screen_replay::{build_session_replay, decompress_session_replay};
use scribe_common::terminal_images::*;
use vte::ansi::{Color, NamedColor, Processor};

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("probe grid must be between 1x1 and 240x120")]
    Grid,
    #[error("probe output chunk exceeds 1 MiB")]
    Chunk,
    #[error(transparent)]
    Replay(#[from] std::io::Error),
    #[error(transparent)]
    Image(#[from] image_scene::LiveSceneError),
    #[error(transparent)]
    ImageBound(#[from] ImageBoundError),
}

#[derive(Clone, Copy)]
struct Size {
    cols: usize,
    rows: usize,
}
impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    pub text: String,
    pub foreground: u32,
    pub background: u32,
    pub wide_spacer: bool,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

pub struct Frame {
    pub cols: u16,
    pub rows: u16,
    pub cells: Vec<Cell>,
    pub cursor_col: u16,
    pub cursor_row: u16,
    pub cursor_visible: bool,
    pub history_offset: u32,
}

pub struct ProbeTerminal {
    term: Term<VoidListener>,
    parser: Processor,
    colors: palette::ColorPalette,
}

impl ProbeTerminal {
    pub fn new(cols: u16, rows: u16) -> Result<Self, ProbeError> {
        if cols == 0 || rows == 0 || cols > 240 || rows > 120 {
            return Err(ProbeError::Grid);
        }
        let size = Size { cols: cols.into(), rows: rows.into() };
        let config = Config {
            kitty_keyboard: true,
            osc52: Osc52::Disabled,
            scrolling_history: 2_000,
            ..Config::default()
        };
        Ok(Self {
            term: Term::new(config, &size, VoidListener),
            parser: Processor::new(),
            colors: palette::ColorPalette::new(),
        })
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Result<(), ProbeError> {
        if bytes.len() > 1024 * 1024 {
            return Err(ProbeError::Chunk);
        }
        self.parser.advance(&mut self.term, bytes);
        Ok(())
    }

    pub fn scroll(&mut self, lines: i32) {
        self.term.scroll_display(Scroll::Delta(lines));
    }

    pub fn frame(&self) -> Frame {
        let grid = self.term.grid();
        let offset = grid.display_offset();
        let cells = (0..grid.screen_lines() * grid.columns())
            .map(|index| {
                let row = index / grid.columns();
                let col = index % grid.columns();
                let cell = &grid[Line(row as i32 - offset as i32)][Column(col)];
                let mut text = cell.c.to_string();
                if let Some(marks) = cell.zerowidth() {
                    text.extend(marks);
                }
                let (mut fg, mut bg) = (cell.fg, cell.bg);
                if cell.flags.contains(Flags::INVERSE) {
                    std::mem::swap(&mut fg, &mut bg);
                }
                if cell.flags.contains(Flags::HIDDEN) {
                    fg = bg;
                }
                Cell {
                    text,
                    foreground: self.color(fg),
                    background: self.color(bg),
                    wide_spacer: cell.flags.contains(Flags::WIDE_CHAR_SPACER),
                    bold: cell.flags.contains(Flags::BOLD),
                    italic: cell.flags.contains(Flags::ITALIC),
                    underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
                }
            })
            .collect();
        Frame {
            cols: grid.columns() as u16,
            rows: grid.screen_lines() as u16,
            cells,
            cursor_col: grid.cursor.point.column.0 as u16,
            cursor_row: grid.cursor.point.line.0.max(0) as u16,
            cursor_visible: offset == 0 && self.term.mode().contains(TermMode::SHOW_CURSOR),
            history_offset: offset as u32,
        }
    }

    fn color(&self, color: Color) -> u32 {
        match color {
            Color::Named(NamedColor::Foreground) => 0xffe6e8ed,
            Color::Named(NamedColor::Background) => 0xff101216,
            Color::Named(NamedColor::Cursor) => 0xff9dcdb6,
            other => {
                let [r, g, b, _] = self.colors.resolve(other);
                0xff000000
                    | ((r * 255.0).round() as u32) << 16
                    | ((g * 255.0).round() as u32) << 8
                    | (b * 255.0).round() as u32
            }
        }
    }

    /// Model the current wire fields to test what the production replay format
    /// can express. This is not a replacement for the server snapshot function.
    fn wire_snapshot(&self) -> ScreenSnapshot {
        let grid = self.term.grid();
        let cells = (0..grid.screen_lines())
            .flat_map(|row| {
                (0..grid.columns()).map(move |col| {
                    let cell = &grid[Line(row as i32)][Column(col)];
                    let mut flags = CellFlags::default();
                    flags.set_bold(cell.flags.contains(Flags::BOLD));
                    flags.set_italic(cell.flags.contains(Flags::ITALIC));
                    flags.set_wide(cell.flags.contains(Flags::WIDE_CHAR));
                    ScreenCell {
                        c: cell.c,
                        fg: wire_color(cell.fg),
                        bg: wire_color(cell.bg),
                        flags,
                    }
                })
            })
            .collect();
        let active_dec_modes = [
            (TermMode::BRACKETED_PASTE, DecPrivateMode::BracketedPaste),
            (TermMode::APP_CURSOR, DecPrivateMode::AppCursor),
            (TermMode::APP_KEYPAD, DecPrivateMode::AppKeypad),
        ]
        .into_iter()
        .filter(|(flag, _)| self.term.mode().contains(*flag))
        .map(|(_, mode)| mode)
        .collect();
        ScreenSnapshot {
            cells,
            cols: grid.columns() as u16,
            rows: grid.screen_lines() as u16,
            cursor_col: grid.cursor.point.column.0 as u16,
            cursor_row: grid.cursor.point.line.0.max(0) as u16,
            cursor_style: CursorStyle::Block,
            cursor_visible: self.term.mode().contains(TermMode::SHOW_CURSOR),
            alt_screen: self.term.mode().contains(TermMode::ALT_SCREEN),
            active_dec_modes,
            scrollback: Vec::new(),
            scrollback_rows: 0,
        }
    }

    pub fn replay_visible(&self) -> Result<Self, ProbeError> {
        let snapshot = self.wire_snapshot();
        let replay = build_session_replay(&snapshot)?;
        let bytes = decompress_session_replay(&replay)?;
        let mut restored = Self::new(snapshot.cols, snapshot.rows)?;
        restored.feed(&bytes)?;
        Ok(restored)
    }
}

fn wire_color(color: Color) -> ScreenColor {
    match color {
        Color::Named(value) => ScreenColor::Named(value as u16),
        Color::Indexed(value) => ScreenColor::Indexed(value),
        Color::Spec(value) => ScreenColor::Rgb { r: value.r, g: value.g, b: value.b },
    }
}

pub struct FidelityResult {
    pub name: String,
    pub preserved: bool,
}

pub fn fidelity_report() -> Result<Vec<FidelityResult>, ProbeError> {
    let cases = [
        ("ASCII and ANSI colors", "\x1b[31mred\x1b[0m", ""),
        ("Combining characters", "e\u{301}", ""),
        ("Active SGR for next output", "\x1b[31mred", "X"),
        ("Inactive primary screen", "primary\x1b[?1049halternate", "\x1b[?1049l"),
        ("Escape sequence split at attach", "\x1b[", "31mX"),
        ("Kitty keyboard state", "\x1b[>1u", ""),
    ];
    cases
        .iter()
        .map(|(name, before, after)| {
            let mut live = ProbeTerminal::new(40, 8)?;
            live.feed(before.as_bytes())?;
            let mut restored = live.replay_visible()?;
            live.feed(after.as_bytes())?;
            restored.feed(after.as_bytes())?;
            Ok(FidelityResult {
                name: (*name).into(),
                preserved: live.frame().cells == restored.frame().cells
                    && live.term.mode() == restored.term.mode(),
            })
        })
        .collect()
}

/// One genuine canonical scene committed through the production CPU assembler.
pub fn image_fixture() -> Result<std::sync::Arc<image_scene::CommittedImageScene>, ProbeError> {
    let generation = TerminalImageGeneration(1);
    let sequence = TerminalOutputSequence(1);
    let id = TerminalImageId(1);
    let rgba: Vec<u8> =
        (0..64)
            .flat_map(|i| {
                if (i / 8 + i % 8) % 2 == 0 { [157, 205, 182, 255] } else { [46, 76, 64, 255] }
            })
            .collect();
    let definition = TerminalImageDefinition::new(id, generation, 8, 8, false)?;
    let placement = TerminalImagePlacement {
        id: TerminalPlacementId(1),
        image_id: id,
        generation,
        protocol: TerminalImageProtocol::Kitty,
        kind: TerminalImagePlacementKind::KittyClassic,
        anchor: TerminalCellAnchor { row: 4, column: 2 },
        source: PixelRect { x: 0, y: 0, width: 8, height: 8 },
        destination: CellExtent { columns: 8, rows: 4 },
        pixel_offset_x: 0,
        pixel_offset_y: 0,
        z_index: 0,
        scrolls_with_grid: true,
        move_cursor: false,
        cell_clip: None,
        placeholder: None,
    };
    let mut scene = image_scene::LiveImageScene::default();
    for message in [
        TerminalImageReplayMessage::Begin {
            generation,
            after_sequence: sequence,
            definition_count: 1,
            placement_count: 1,
            total_rgba_bytes: rgba.len() as u64,
            active_screen: Some(TerminalScreenKind::Primary),
            rejection: None,
        },
        TerminalImageReplayMessage::Definition { generation, definition },
        TerminalImageReplayMessage::DefinitionChunk {
            generation,
            chunk: TerminalImageDataChunk {
                id,
                generation,
                offset: 0,
                data: BoundedImageBytes::new(rgba)?,
                final_chunk: true,
            },
        },
        TerminalImageReplayMessage::Placement { generation, placement, screen: None },
        TerminalImageReplayMessage::Commit { generation, through_sequence: sequence },
    ] {
        scene.apply_replay(message)?;
    }
    Ok(scene.committed())
}

// The included palette's tests use the desktop crate's bitwise color oracle.
#[cfg(test)]
fn assert_rgba_eq(actual: [f32; 4], expected: [f32; 4]) {
    assert_eq!(actual.map(f32::to_bits), expected.map(f32::to_bits));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mobile_probe_preserves_live_unicode_and_exposes_replay_gaps() -> Result<(), ProbeError> {
        assert!(matches!(ProbeTerminal::new(0, 24), Err(ProbeError::Grid)));
        let mut terminal = ProbeTerminal::new(40, 8)?;
        for byte in "e\u{301} 界".as_bytes() {
            terminal.feed(&[*byte])?;
        }
        assert_eq!(terminal.frame().cells[0].text, "e\u{301}");
        assert!(terminal.frame().cells.iter().any(|cell| cell.wide_spacer));
        let report = fidelity_report()?;
        assert!(report[0].preserved);
        assert!(report[1..].iter().all(|case| !case.preserved));
        let image = image_fixture()?;
        assert_eq!(image.definitions[0].rgba.len(), 8 * 8 * 4);
        assert_eq!(image.placements().len(), 1);
        Ok(())
    }
}
