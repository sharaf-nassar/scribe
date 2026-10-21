//! Shared terminal-image layering, placement and placeholder coordinate rules.
//! Platform renderers adapt their rectangles and colors at the boundary.

use std::collections::HashMap;

use crate::{
    frame::{Color, Frame},
    image_scene::{CommittedImageScene, KITTY_IMAGE_PLACEHOLDER},
    kitty_placeholder::kitty_placeholder_diacritic_index,
    terminal_images::{
        ImageBoundError, TerminalImageId, TerminalImagePlacement, TerminalImagePlacementKind,
        TerminalImageProtocol, TerminalPlacementId,
    },
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    #[must_use]
    pub fn intersect(self, other: Self) -> Option<Self> {
        let left = self.left.max(other.left);
        let top = self.top.max(other.top);
        let right = (self.left + self.width).min(other.left + other.width);
        let bottom = (self.top + self.height).min(other.top + other.height);
        (right > left && bottom > top).then_some(Self {
            left,
            top,
            width: right - left,
            height: bottom - top,
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ImageGridGeometry {
    pub viewport: Rect,
    pub cell_width: f32,
    pub line_height: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlacementGeometry {
    pub destination: Rect,
    pub clip: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImagePaintPhase {
    BehindCellBackgrounds,
    Negative,
    Nonnegative,
}

#[must_use]
pub fn image_phase(placement: &TerminalImagePlacement) -> ImagePaintPhase {
    const KITTY_BACKGROUND_Z_CUTOFF: i32 = -1_073_741_824;
    if placement.protocol == TerminalImageProtocol::Sixel
        || placement.z_index < KITTY_BACKGROUND_Z_CUTOFF
    {
        ImagePaintPhase::BehindCellBackgrounds
    } else if placement.z_index < 0 {
        ImagePaintPhase::Negative
    } else {
        ImagePaintPhase::Nonnegative
    }
}

#[must_use]
pub fn image_sort_key(
    phase: ImagePaintPhase,
    placement: &TerminalImagePlacement,
    chronology: usize,
) -> (u8, i32, u64, u64, usize) {
    if phase == ImagePaintPhase::BehindCellBackgrounds
        && placement.protocol == TerminalImageProtocol::Sixel
    {
        // Sixel follows deepest Kitty images and keeps completion chronology.
        (1, 0, 0, 0, chronology)
    } else {
        (0, placement.z_index, placement.image_id.0, placement.id.0, chronology)
    }
}

#[must_use]
pub fn default_placeholder_placements(
    scene: &CommittedImageScene,
) -> HashMap<TerminalImageId, TerminalPlacementId> {
    scene
        .placements()
        .iter()
        .filter(|placement| placement.kind == TerminalImagePlacementKind::KittyUnicodePlaceholder)
        .fold(HashMap::new(), |mut choices, placement| {
            choices
                .entry(placement.image_id)
                .and_modify(|id| *id = (*id).min(placement.id))
                .or_insert(placement.id);
            choices
        })
}

#[must_use]
pub fn classic_geometry(
    placement: &TerminalImagePlacement,
    geometry: ImageGridGeometry,
) -> Option<PlacementGeometry> {
    let ImageGridGeometry { viewport, cell_width, line_height } = geometry;
    let destination = Rect {
        left: viewport.left
            + cell_width * f32::from(placement.anchor.column)
            + f32::from(placement.pixel_offset_x),
        top: viewport.top
            + line_height * grid_row_f32(placement.anchor.row)
            + f32::from(placement.pixel_offset_y),
        width: cell_width * f32::from(placement.destination.columns),
        height: line_height * f32::from(placement.destination.rows),
    };
    let mut clip = destination.intersect(viewport)?;
    if let Some(cell_clip) = placement.cell_clip {
        let logical = Rect {
            left: viewport.left + cell_width * clip_f32(cell_clip.left),
            top: viewport.top + line_height * clip_f32(cell_clip.top),
            width: cell_width * clip_f32(cell_clip.right.saturating_sub(cell_clip.left)),
            height: line_height * clip_f32(cell_clip.bottom.saturating_sub(cell_clip.top)),
        };
        clip = clip.intersect(logical)?;
    }
    Some(PlacementGeometry { destination, clip })
}

/// Color equality controls inheritance; either renderer may supply its native
/// color enum without coupling this decoder to Alacritty or a GUI library.
#[derive(Debug, Clone, Copy)]
pub struct PlaceholderCellState<C> {
    pub row: u16,
    pub column: u16,
    pub image_msb: Option<u16>,
    pub foreground: C,
    pub underline: Option<C>,
}

#[must_use]
pub fn decode_placeholder_cell<C: Copy + PartialEq>(
    marks: impl IntoIterator<Item = char>,
    foreground: C,
    underline: Option<C>,
    previous: Option<PlaceholderCellState<C>>,
) -> Option<PlaceholderCellState<C>> {
    let marks =
        marks.into_iter().map(kitty_placeholder_diacritic_index).collect::<Option<Vec<_>>>()?;
    let inherits = |prior: PlaceholderCellState<C>| {
        prior.foreground == foreground && prior.underline == underline
    };
    let (row, column, image_msb) = match marks.as_slice() {
        [] => {
            let prior = previous.filter(|prior| inherits(*prior))?;
            (prior.row, prior.column.checked_add(1)?, prior.image_msb)
        }
        [row] => {
            let prior = previous.filter(|prior| inherits(*prior) && prior.row == *row)?;
            (*row, prior.column.checked_add(1)?, prior.image_msb)
        }
        [row, column] => {
            let inherited_msb = previous
                .filter(|prior| {
                    inherits(*prior)
                        && prior.row == *row
                        && prior.column.checked_add(1) == Some(*column)
                })
                .and_then(|prior| prior.image_msb);
            (*row, *column, inherited_msb)
        }
        [row, column, image_msb] => (*row, *column, Some(*image_msb)),
        _ => return None,
    };
    Some(PlaceholderCellState { row, column, image_msb, foreground, underline })
}

#[must_use]
pub fn placeholder_image_id(
    low: Option<u64>,
    image_msb: Option<u16>,
    identity_bits: u8,
) -> Option<u64> {
    let low = low?;
    match identity_bits {
        8 => Some(low & 0xff),
        24 => Some(low & 0x00ff_ffff),
        32 => Some((u64::from(image_msb?) << 24) | (low & 0x00ff_ffff)),
        _ => None,
    }
}

#[must_use]
pub fn placeholder_placement_matches(
    placement: &TerminalImagePlacement,
    underline_id: Option<u64>,
    placement_id_in_underline: bool,
    default: Option<TerminalPlacementId>,
) -> bool {
    let requested =
        placement_id_in_underline.then_some(underline_id).flatten().filter(|id| *id != 0);
    requested.map_or_else(|| default == Some(placement.id), |id| id == placement.id.0)
}

pub fn placeholder_cell_geometry(
    placement: &TerminalImagePlacement,
    image_cell: (u16, u16),
    grid_cell: (usize, usize),
    geometry: ImageGridGeometry,
) -> Result<Option<PlacementGeometry>, ImageBoundError> {
    let ImageGridGeometry { viewport, cell_width, line_height } = geometry;
    let (row_index, column_index) = grid_cell;
    let cell = Rect {
        left: viewport.left + cell_width * grid_index_f32(column_index),
        top: viewport.top + line_height * grid_index_f32(row_index),
        width: cell_width,
        height: line_height,
    };
    let source_width = f32::from(
        u16::try_from(placement.source.width).map_err(|_| ImageBoundError::InvalidDimensions)?,
    );
    let source_height = f32::from(
        u16::try_from(placement.source.height).map_err(|_| ImageBoundError::InvalidDimensions)?,
    );
    let slot_width = cell_width * f32::from(placement.destination.columns);
    let slot_height = line_height * f32::from(placement.destination.rows);
    let fit = (slot_width / source_width).min(slot_height / source_height);
    let fitted_width = source_width * fit;
    let fitted_height = source_height * fit;
    let destination = Rect {
        left: cell.left - cell_width * f32::from(image_cell.1)
            + f32::from(placement.pixel_offset_x)
            + (slot_width - fitted_width) / 2.0,
        top: cell.top - line_height * f32::from(image_cell.0)
            + f32::from(placement.pixel_offset_y)
            + (slot_height - fitted_height) / 2.0,
        width: fitted_width,
        height: fitted_height,
    };
    let Some(clip) = cell.intersect(destination).and_then(|clip| clip.intersect(viewport)) else {
        return Ok(None);
    };
    Ok(Some(PlacementGeometry { destination, clip }))
}

/// Kitty identity carried by a frame colour; named colours carry none.
#[must_use]
pub fn frame_color_id(color: Option<Color>) -> Option<u64> {
    match color {
        Some(Color::Indexed(index)) => Some(u64::from(index)),
        Some(Color::Rgb { r, g, b }) => {
            Some((u64::from(r) << 16) | (u64::from(g) << 8) | u64::from(b))
        }
        Some(Color::Named(_)) | None => None,
    }
}

/// Per-cell geometry for every frame cell that carries this placeholder
/// placement. Cells keep their combining marks, so decoding needs no parser.
pub fn frame_placeholder_cells(
    frame: &Frame,
    placement: &TerminalImagePlacement,
    default_placement: Option<TerminalPlacementId>,
    grid: ImageGridGeometry,
) -> Result<Vec<PlacementGeometry>, ImageBoundError> {
    let Some(metadata) = placement.placeholder else { return Ok(Vec::new()) };
    let mut cells = Vec::new();
    for (row_index, row) in frame.lines.iter().enumerate() {
        let mut previous = None;
        // Runs expand to one entry per cell so inheritance sees every column.
        let expanded =
            row.iter().flat_map(|run| std::iter::repeat_n(&run.cell, usize::from(run.count)));
        for (column, cell) in expanded.enumerate() {
            previous = decode_frame_placeholder(cell, previous);
            let Some(state) = previous else { continue };
            if !placeholder_cell_belongs(cell, state, placement, metadata, default_placement) {
                continue;
            }
            let geometry = placeholder_cell_geometry(
                placement,
                (state.row, state.column),
                (row_index, column),
                grid,
            )?;
            cells.extend(geometry);
        }
    }
    Ok(cells)
}

fn decode_frame_placeholder(
    cell: &crate::frame::Cell,
    previous: Option<PlaceholderCellState<Color>>,
) -> Option<PlaceholderCellState<Color>> {
    let mut chars = cell.text.chars();
    if chars.next() != Some(KITTY_IMAGE_PLACEHOLDER) {
        return None;
    }
    decode_placeholder_cell(chars, cell.foreground, cell.underline_color, previous)
}

fn placeholder_cell_belongs(
    cell: &crate::frame::Cell,
    state: PlaceholderCellState<Color>,
    placement: &TerminalImagePlacement,
    metadata: crate::terminal_images::PlaceholderMetadata,
    default_placement: Option<TerminalPlacementId>,
) -> bool {
    let identity = placeholder_image_id(
        frame_color_id(Some(cell.foreground)),
        state.image_msb,
        metadata.image_identity_bits,
    );
    identity == Some(placement.image_id.0)
        && placeholder_placement_matches(
            placement,
            frame_color_id(cell.underline_color),
            metadata.placement_id_in_underline,
            default_placement,
        )
        && state.column < placement.destination.columns
        && state.row < placement.destination.rows
}

fn grid_index_f32(value: usize) -> f32 {
    f32::from(u16::try_from(value).unwrap_or(u16::MAX))
}

fn grid_row_f32(value: i32) -> f32 {
    f32::from(i16::try_from(value).unwrap_or(if value.is_negative() { i16::MIN } else { i16::MAX }))
}

fn clip_f32(value: i32) -> f32 {
    let value = value.clamp(0, 65_536);
    let high = u16::try_from(value / 32_768).unwrap_or(2);
    let low = u16::try_from(value % 32_768).unwrap_or(0);
    f32::from(high).mul_add(32_768.0, f32::from(low))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal_images::{
        CellExtent, PixelRect, PlaceholderMetadata, TerminalCellAnchor, TerminalImageCellClip,
        TerminalImageGeneration,
    };

    // @lat: [[test#Test Harness#Portable Image Geometry]]
    #[test]
    fn geometry_preserves_source_fit_clipping_and_layer_order() {
        let mut placement = TerminalImagePlacement {
            id: TerminalPlacementId(2),
            image_id: TerminalImageId(7),
            generation: TerminalImageGeneration(1),
            protocol: TerminalImageProtocol::Kitty,
            kind: TerminalImagePlacementKind::KittyClassic,
            anchor: TerminalCellAnchor { row: 1, column: 2 },
            source: PixelRect { x: 4, y: 4, width: 20, height: 10 },
            destination: CellExtent { columns: 4, rows: 2 },
            pixel_offset_x: 3,
            pixel_offset_y: 5,
            z_index: -1,
            scrolls_with_grid: true,
            move_cursor: false,
            cell_clip: Some(TerminalImageCellClip { top: 0, left: 3, bottom: 4, right: 5 }),
            placeholder: None,
        };
        let grid = ImageGridGeometry {
            viewport: Rect { left: 10.0, top: 20.0, width: 100.0, height: 80.0 },
            cell_width: 10.0,
            line_height: 20.0,
        };
        let classic = classic_geometry(&placement, grid).unwrap();
        assert_eq!(classic.destination, Rect { left: 33.0, top: 45.0, width: 40.0, height: 40.0 });
        assert_eq!(classic.clip, Rect { left: 40.0, top: 45.0, width: 20.0, height: 40.0 });
        assert_eq!(image_phase(&placement), ImagePaintPhase::Negative);
        placement.z_index = 0;
        assert_eq!(image_phase(&placement), ImagePaintPhase::Nonnegative);
        placement.z_index = i32::MIN;
        let deep = image_sort_key(image_phase(&placement), &placement, 5);
        placement.protocol = TerminalImageProtocol::Sixel;
        assert_eq!(image_phase(&placement), ImagePaintPhase::BehindCellBackgrounds);
        assert!(deep < image_sort_key(image_phase(&placement), &placement, 0));
        assert!(
            image_sort_key(image_phase(&placement), &placement, 0)
                < image_sort_key(image_phase(&placement), &placement, 1)
        );
        placement.protocol = TerminalImageProtocol::Kitty;
        placement.kind = TerminalImagePlacementKind::KittyUnicodePlaceholder;
        placement.cell_clip = None;
        placement.placeholder = Some(PlaceholderMetadata {
            image_identity_bits: 24,
            placement_id_in_underline: true,
            background_alpha: 0,
        });
        let virtual_cell =
            placeholder_cell_geometry(&placement, (1, 2), (2, 4), grid).unwrap().unwrap();
        assert_eq!(
            virtual_cell.destination,
            Rect { left: 33.0, top: 55.0, width: 40.0, height: 20.0 }
        );
        assert_eq!(virtual_cell.clip, Rect { left: 50.0, top: 60.0, width: 10.0, height: 15.0 });
        let mut scene = CommittedImageScene {
            primary_placements: vec![placement.clone()],
            ..CommittedImageScene::default()
        };
        placement.id = TerminalPlacementId(3);
        scene.primary_placements.push(placement.clone());
        let default = default_placeholder_placements(&scene)[&placement.image_id];
        assert_eq!(default, TerminalPlacementId(2));
        assert!(!placeholder_placement_matches(&placement, None, true, Some(default)));
        assert!(placeholder_placement_matches(&placement, Some(3), true, Some(default)));
        placement.source.width = 65_536;
        assert_eq!(
            placeholder_cell_geometry(&placement, (0, 0), (0, 0), grid),
            Err(ImageBoundError::InvalidDimensions)
        );
    }

    #[test]
    fn frame_placeholder_cells_project_only_matching_cells() {
        use crate::frame::{Cell, CellStyle, Cursor, CursorShape, InputModes, Run, Underline};
        let run = |text: &str, foreground: Color| Run {
            count: 1,
            cell: Cell {
                text: text.into(),
                foreground,
                background: Color::Named(257),
                underline_color: None,
                underline: Underline::None,
                style: CellStyle::default(),
            },
        };
        let id = Color::Indexed(7);
        let frame = Frame {
            columns: 3,
            rows: 2,
            lines: vec![
                vec![
                    run("\u{10eeee}\u{0305}\u{0305}", id),
                    run("\u{10eeee}", id),
                    run("\u{10eeee}\u{0305}\u{030e}", Color::Indexed(8)),
                ],
                vec![
                    run("\u{10eeee}\u{030d}\u{0305}", id),
                    run("x", id),
                    run("\u{10eeee}\u{030d}\u{030d}", Color::Named(256)),
                ],
            ],
            cursor: Cursor { column: 0, row: 0, shape: CursorShape::Block, visible: false },
            modes: InputModes::default(),
            alternate_screen: false,
            history_offset: 0,
            available_history: 0,
            images: None,
        };
        let placement = TerminalImagePlacement {
            id: TerminalPlacementId(1),
            image_id: TerminalImageId(7),
            generation: TerminalImageGeneration(1),
            protocol: TerminalImageProtocol::Kitty,
            kind: TerminalImagePlacementKind::KittyUnicodePlaceholder,
            anchor: TerminalCellAnchor { row: 0, column: 0 },
            source: PixelRect { x: 0, y: 0, width: 2, height: 2 },
            destination: CellExtent { columns: 2, rows: 2 },
            pixel_offset_x: 0,
            pixel_offset_y: 0,
            z_index: 0,
            scrolls_with_grid: true,
            move_cursor: false,
            cell_clip: None,
            placeholder: Some(PlaceholderMetadata {
                image_identity_bits: 24,
                placement_id_in_underline: false,
                background_alpha: 0,
            }),
        };
        let grid = ImageGridGeometry {
            viewport: Rect { left: 0.0, top: 0.0, width: 3.0, height: 2.0 },
            cell_width: 1.0,
            line_height: 1.0,
        };
        let cells = frame_placeholder_cells(&frame, &placement, Some(TerminalPlacementId(1)), grid)
            .unwrap();
        let clips: Vec<_> = cells.iter().map(|placed| placed.clip).collect();
        assert_eq!(
            clips,
            vec![
                Rect { left: 0.0, top: 0.0, width: 1.0, height: 1.0 },
                Rect { left: 1.0, top: 0.0, width: 1.0, height: 1.0 },
                Rect { left: 0.0, top: 1.0, width: 1.0, height: 1.0 },
            ]
        );
        assert!(
            cells.iter().all(|placed| placed.destination
                == Rect { left: 0.0, top: 0.0, width: 2.0, height: 2.0 })
        );
        assert_eq!(frame_color_id(Some(Color::Rgb { r: 1, g: 2, b: 3 })), Some(0x01_0203));
    }

    #[test]
    fn placeholder_inheritance_uses_color_and_coordinate_identity() {
        let first =
            decode_placeholder_cell(['\u{0305}', '\u{030d}', '\u{030e}'], 7u32, Some(2), None)
                .unwrap();
        assert_eq!((first.row, first.column, first.image_msb), (0, 1, Some(2)));
        let next = decode_placeholder_cell([], 7, Some(2), Some(first)).unwrap();
        assert_eq!((next.row, next.column, next.image_msb), (0, 2, Some(2)));
        assert!(decode_placeholder_cell([], 8, Some(2), Some(next)).is_none());
        assert!(decode_placeholder_cell(['?'], 7, Some(2), Some(next)).is_none());
        assert_eq!(placeholder_image_id(Some(0xab_cdef), Some(2), 32), Some(0x02ab_cdef));
        assert_eq!(placeholder_image_id(Some(0xab_cdef), None, 32), None);
        assert_eq!(placeholder_image_id(None, Some(2), 32), None);
    }
}
