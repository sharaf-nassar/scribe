//! Authoritative display frames, independent of ANSI parser checkpoint state.

use serde::{Deserialize, Serialize};

use crate::terminal_images::{
    ImageLimits, TerminalImageDefinition, TerminalImagePlacement, TerminalScreenKind,
};

/// Maximum cells in a single mobile viewport, checked before grid allocation.
pub const MAX_CELLS: usize = 65_536;
/// Bounds combining marks and untrusted cell strings.
pub const MAX_CELL_BYTES: usize = 128;
/// History is requested as a viewport, never allocated from a remote row count.
pub const MAX_HISTORY_OFFSET: u32 = 2_000;
/// Canonical RGBA a phone may retain for one attached session.
pub const MAX_MOBILE_SCENE_BYTES: u64 = 8 * 1024 * 1024;
/// One pixel request returns at most this many canonical bytes.
pub const MAX_PIXEL_CHUNK_BYTES: u32 = 256 * 1024;
/// Unbounded padding pixel values are refused; images use 4 bytes per pixel.
pub const RGBA_BYTES_PER_PIXEL: u64 = 4;

/// Committed image scene captured with the same locks as the text grid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneImages {
    /// Changes whenever canonical image state or scene ownership changes.
    pub revision: u64,
    pub definitions: Vec<TerminalImageDefinition>,
    /// Placements on the captured screen, in canonical operation order.
    pub placements: Vec<TerminalImagePlacement>,
    pub screen: TerminalScreenKind,
    /// Whether the whole scene fits the mobile retained-pixel budget.
    pub within_budget: bool,
    /// Pixel size of one cell on the host, so placements scale correctly.
    pub cell_width_pixels: u16,
    pub cell_height_pixels: u16,
}

impl SceneImages {
    pub fn validate(&self) -> Result<(), FrameError> {
        let limits = ImageLimits::V1;
        if self.definitions.len()
            > usize::try_from(limits.max_images_per_session).unwrap_or(usize::MAX)
            || self.placements.len()
                > usize::try_from(limits.max_placements_per_session).unwrap_or(usize::MAX)
            || self.cell_width_pixels == 0
            || self.cell_height_pixels == 0
        {
            return Err(FrameError::State);
        }
        let mut total = 0u64;
        for definition in &self.definitions {
            definition.validate().map_err(|_| FrameError::State)?;
            total = total.checked_add(definition.rgba_bytes).ok_or(FrameError::State)?;
        }
        if self.within_budget && total > MAX_MOBILE_SCENE_BYTES {
            return Err(FrameError::State);
        }
        for placement in &self.placements {
            let definition = self
                .definitions
                .iter()
                .find(|definition| {
                    definition.id == placement.image_id
                        && definition.generation == placement.generation
                })
                .ok_or(FrameError::State)?;
            placement.validate_scalars().map_err(|_| FrameError::State)?;
            let right =
                u64::from(placement.source.x).saturating_add(u64::from(placement.source.width));
            let bottom =
                u64::from(placement.source.y).saturating_add(u64::from(placement.source.height));
            if right > u64::from(definition.width) || bottom > u64::from(definition.height) {
                return Err(FrameError::State);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Color {
    Named(u16),
    Indexed(u8),
    Rgb { r: u8, g: u8, b: u8 },
}

/// Frozen style bits; never transmit a terminal-library bitflags layout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CellStyle(pub u16);

impl CellStyle {
    pub const BOLD: u16 = 1;
    pub const DIM: u16 = 1 << 1;
    pub const ITALIC: u16 = 1 << 2;
    pub const INVERSE: u16 = 1 << 3;
    pub const HIDDEN: u16 = 1 << 4;
    pub const STRIKE: u16 = 1 << 5;
    pub const WIDE: u16 = 1 << 6;
    pub const WIDE_SPACER: u16 = 1 << 7;
    pub const WRAP: u16 = 1 << 8;
    const KNOWN: u16 = (1 << 9) - 1;

    #[must_use]
    pub const fn contains(self, bit: u16) -> bool {
        self.0 & bit != 0
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Underline {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

/// One grid cell, including its complete combining-character payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cell {
    pub text: String,
    pub foreground: Color,
    pub background: Color,
    pub underline_color: Option<Color>,
    pub underline: Underline,
    pub style: CellStyle,
}

/// Adjacent equal cells share one record. Counts never cross row boundaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub count: u16,
    pub cell: Cell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CursorShape {
    Block,
    Beam,
    Underline,
    Hollow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub column: u16,
    pub row: u16,
    pub shape: CursorShape,
    pub visible: bool,
}

/// Effective input modes, captured with the frame from the authoritative Term.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputModes {
    pub dec: DecModes,
    /// Kitty progressive enhancement bits in their documented wire positions.
    pub kitty: u8,
    /// 0=off, 1=click, 2=button motion, 3=all motion.
    pub mouse: u8,
    /// This host accepts wheel input for the application in this frame.
    #[serde(default)]
    pub wheel: bool,
}

/// Frozen DEC input flags, independent of Alacritty's internal layout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DecModes(pub u8);

impl DecModes {
    pub const APPLICATION_CURSOR: u8 = 1;
    pub const APPLICATION_KEYPAD: u8 = 1 << 1;
    pub const BRACKETED_PASTE: u8 = 1 << 2;
    pub const FOCUS_EVENTS: u8 = 1 << 3;
    pub const SGR_MOUSE: u8 = 1 << 4;
    pub const UTF8_MOUSE: u8 = 1 << 5;

    #[must_use]
    pub const fn contains(self, flag: u8) -> bool {
        self.0 & flag != 0
    }
}

/// A whole viewport. Replacing this value requires no prior output bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    pub columns: u16,
    pub rows: u16,
    pub lines: Vec<Vec<Run>>,
    pub cursor: Cursor,
    pub modes: InputModes,
    pub alternate_screen: bool,
    pub history_offset: u32,
    pub available_history: u32,
    /// Absent until the client negotiates graphics; present scenes may be empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<SceneImages>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    #[error("terminal viewport exceeds supported dimensions")]
    Dimensions,
    #[error("terminal frame has an invalid row or run length")]
    RowLength,
    #[error("terminal cell exceeds its text or style limit")]
    Cell,
    #[error("terminal frame has invalid cursor, history or input modes")]
    State,
}

impl Frame {
    /// Validate before rendering or expanding any run into cell allocations.
    pub fn validate(&self) -> Result<(), FrameError> {
        validate_size(self.columns, self.rows)?;
        if self.lines.len() != usize::from(self.rows) {
            return Err(FrameError::RowLength);
        }
        for row in &self.lines {
            validate_row(row, self.columns)?;
        }
        if self.cursor.column >= self.columns
            || self.cursor.row >= self.rows
            || self.history_offset > self.available_history
            || self.history_offset > MAX_HISTORY_OFFSET
            || self.modes.dec.0 > 63
            || self.modes.kitty > 31
            || self.modes.mouse > 3
        {
            return Err(FrameError::State);
        }
        if let Some(images) = &self.images {
            images.validate()?;
        }
        Ok(())
    }
}

pub fn validate_size(columns: u16, rows: u16) -> Result<(), FrameError> {
    if columns == 0 || rows == 0 || usize::from(columns) * usize::from(rows) > MAX_CELLS {
        return Err(FrameError::Dimensions);
    }
    Ok(())
}

fn validate_row(row: &[Run], columns: u16) -> Result<(), FrameError> {
    let mut width = 0usize;
    for run in row {
        if run.count == 0 || width.saturating_add(usize::from(run.count)) > usize::from(columns) {
            return Err(FrameError::RowLength);
        }
        validate_cell(&run.cell)?;
        width += usize::from(run.count);
    }
    if width != usize::from(columns) {
        return Err(FrameError::RowLength);
    }
    Ok(())
}

pub fn validate_cell(cell: &Cell) -> Result<(), FrameError> {
    if cell.text.is_empty()
        || cell.text.len() > MAX_CELL_BYTES
        || cell.text.chars().any(char::is_control)
        || cell.style.0 & !CellStyle::KNOWN != 0
        || !valid_color(cell.foreground)
        || !valid_color(cell.background)
        || cell.underline_color.is_some_and(|color| !valid_color(color))
    {
        return Err(FrameError::Cell);
    }
    Ok(())
}

const fn valid_color(color: Color) -> bool {
    match color {
        Color::Named(value) => value <= 268,
        Color::Indexed(_) | Color::Rgb { .. } => true,
    }
}

/// Append a validated cell to one bounded row, coalescing adjacent duplicates.
pub fn push_cell(row: &mut Vec<Run>, cell: Cell) -> Result<(), FrameError> {
    validate_cell(&cell)?;
    if let Some(last) = row.last_mut().filter(|last| last.cell == cell) {
        last.count = last.count.checked_add(1).ok_or(FrameError::RowLength)?;
    } else {
        row.push(Run { count: 1, cell });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compressed_rows_are_validated_before_expansion() {
        let cell = Cell {
            text: "e\u{301}".into(),
            foreground: Color::Named(256),
            background: Color::Named(257),
            underline_color: None,
            underline: Underline::None,
            style: CellStyle::default(),
        };
        let mut row = Vec::new();
        push_cell(&mut row, cell.clone()).unwrap();
        push_cell(&mut row, cell).unwrap();
        assert_eq!(row.len(), 1);
        let mut frame = Frame {
            columns: 2,
            rows: 1,
            lines: vec![row],
            cursor: Cursor { column: 0, row: 0, shape: CursorShape::Block, visible: true },
            modes: InputModes::default(),
            alternate_screen: false,
            history_offset: 0,
            available_history: 0,
            images: None,
        };
        frame.validate().unwrap();
        frame.columns = 1;
        assert_eq!(frame.validate(), Err(FrameError::RowLength));
        frame.columns = 2;
        frame.cursor.column = 2;
        assert_eq!(frame.validate(), Err(FrameError::State));
        assert_eq!(validate_size(u16::MAX, u16::MAX), Err(FrameError::Dimensions));
    }

    // @lat: [[test#Test Harness#Mobile Authoritative Frames]]
    #[test]
    fn hostile_scene_metadata_is_refused_before_any_pixel_request() {
        use crate::terminal_images::{
            CellExtent, PixelRect, TerminalCellAnchor, TerminalImageGeneration, TerminalImageId,
            TerminalImagePlacementKind, TerminalImageProtocol, TerminalPlacementId,
        };
        let definition = TerminalImageDefinition::new(
            TerminalImageId(1),
            TerminalImageGeneration(1),
            4,
            2,
            false,
        )
        .unwrap();
        let placement = TerminalImagePlacement {
            id: TerminalPlacementId(1),
            image_id: TerminalImageId(1),
            generation: TerminalImageGeneration(1),
            protocol: TerminalImageProtocol::Kitty,
            kind: TerminalImagePlacementKind::KittyClassic,
            anchor: TerminalCellAnchor { row: 0, column: 0 },
            source: PixelRect { x: 0, y: 0, width: 4, height: 2 },
            destination: CellExtent { columns: 2, rows: 1 },
            pixel_offset_x: 0,
            pixel_offset_y: 0,
            z_index: 0,
            scrolls_with_grid: true,
            move_cursor: false,
            cell_clip: None,
            placeholder: None,
        };
        let scene = SceneImages {
            revision: 1,
            definitions: vec![definition.clone()],
            placements: vec![placement.clone()],
            screen: TerminalScreenKind::Primary,
            within_budget: true,
            cell_width_pixels: 8,
            cell_height_pixels: 16,
        };
        scene.validate().unwrap();
        // A lying byte length would over-allocate the pixel buffer.
        let mut lying = scene.clone();
        lying.definitions[0].rgba_bytes = u64::MAX;
        assert_eq!(lying.validate(), Err(FrameError::State));
        // A source rectangle outside the image reads past its pixels.
        let mut outside = scene.clone();
        outside.placements[0].source.width = 5;
        assert_eq!(outside.validate(), Err(FrameError::State));
        // A placement naming an absent or stale definition has nothing to paint.
        let mut stale = scene.clone();
        stale.placements[0].generation = TerminalImageGeneration(2);
        assert_eq!(stale.validate(), Err(FrameError::State));
        // A scene claiming to fit while exceeding the phone budget is refused.
        let mut huge = scene.clone();
        huge.definitions = (0..3)
            .map(|index| {
                TerminalImageDefinition::new(
                    TerminalImageId(index),
                    TerminalImageGeneration(1),
                    1024,
                    1024,
                    true,
                )
                .unwrap()
            })
            .collect();
        huge.placements.clear();
        assert_eq!(huge.validate(), Err(FrameError::State));
        huge.within_budget = false;
        huge.validate().unwrap();
        let mut zero = scene;
        zero.cell_width_pixels = 0;
        assert_eq!(zero.validate(), Err(FrameError::State));
    }
}
