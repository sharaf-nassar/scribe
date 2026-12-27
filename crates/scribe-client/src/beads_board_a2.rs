//! Pure A2 lane presentation and adaptive layout model.
//!
//! `specs/028-beads-board-contract.md` is the canonical prose contract;
//! `.impeccable/mocks/beads-board-directions.html`'s **A2 · Ledger + rail**
//! section (and only that section, plus A3, neither owned here) is the
//! normative mock. This module derives what a later renderer paints --
//! visible rows, queue totals, void copy, the Ready blocked-count hint, a
//! shared-epic head, per-row metadata placement, collapsed-tab descriptors,
//! pinned-lane tracks, and width allocation -- from one board snapshot plus
//! lane state, board width, height, and text scale. It contains zero GPUI
//! types or paint calls, so every geometry decision here is a plain
//! `#[test]` away from a window: painting A2 from this model is a later
//! bead's job.
//!
//! Lane state (which of Blocked/Done, if either, is pinned open) is taken as
//! input from its one owner, [`crate::beads_board::BeadsBoards`]
//! (`collapsed_lane_state`); this module never tracks or mutates it.
//!
//! Geometry and type-size constants below are mirrored from
//! `.impeccable/mocks/a2a3-contract.json`'s `geometry` and `typography`
//! blocks (the generated machine contract `scribe-zwtv.2` landed) rather than
//! re-transcribed from the mock by hand. `tests::manifest` reads that
//! committed JSON with `include_str!` and asserts every constant still
//! matches it. It also requires every geometry key and every typography role
//! in the manifest to be either checked against a constant or listed with the
//! reason it is not, so a value the mock gains cannot go unowned in Rust.

use std::ops::Range;

use scribe_common::protocol::{BeadsBoardItem, BeadsBoardSnapshot, BeadsIssueQueue};

use crate::beads_board::{CollapsedLaneState, short_epic};

// ---- Geometry, mirrored from `a2a3-contract.json`'s `geometry.a2` block ----

/// Height shared by the A2 ledger and A3 Flow modules.
pub const BEADS_BOARD_HEIGHT: f32 = 197.0;
/// A row's total height: 19px title line + 15px subline + 4px interline gap,
/// plus centring slack the row's own `align-content` absorbs (A2-G4).
pub const ROW_H: f32 = 51.0;
pub const ROW_TITLE_H: f32 = 19.0;
pub const ROW_SUB_H: f32 = 15.0;
pub const ROW_INTERLINE_GAP: f32 = 4.0;
/// Row grid: 20px priority column + 6px gap before the title (A2-G5).
pub const ROW_PRIORITY_W: f32 = 20.0;
pub const ROW_PRIORITY_GAP: f32 = 6.0;
/// Minimum gap the sub line's right-aligned epic keeps from the centred age
/// (A2-G5).
pub const EPIC_SEPARATION_MIN: f32 = 12.0;
/// A collapsed Blocked/Done rail tab's fixed width (A2-G7).
pub const TAB_W: f32 = 36.0;
/// One glyph's line box in a collapsed tab's stacked spine (A2-G7).
pub const TAB_SPINE_LINE_H: f32 = 10.5;
/// The hover/focus drawer's own bounds (A2-G8): an overlay laid over the
/// lanes rather than a track that joins their flex row, so opening it never
/// reflows them (A2-I1). `top`/`bottom` leave it short of the strip's own
/// headband and floor; `right` clears the still-visible rail tabs beside it.
pub const DRAWER_TOP: f32 = 5.0;
pub const DRAWER_BOTTOM: f32 = 4.0;
pub const DRAWER_RIGHT: f32 = 96.0;
pub const DRAWER_W: f32 = 452.0;
pub const DRAWER_PAD_H: f32 = 13.0;
pub const DRAWER_BORDER_W: f32 = 1.0;
pub const DRAWER_RADIUS: f32 = 3.0;
/// The native drag ghost's own box (A2-S4): a compact 320x36 card carrying
/// the row grammar it was lifted from, not the raised card A2 replaced.
pub const GHOST_W: f32 = 320.0;
pub const GHOST_H: f32 = 36.0;
pub const GHOST_PAD_LEFT: f32 = 8.0;
pub const GHOST_PAD_RIGHT: f32 = 10.0;
pub const GHOST_RADIUS: f32 = 3.0;
/// What the lifted row itself fades to while its ghost is in flight
/// (A2-S4's "source dims").
pub const DRAG_SOURCE_OPACITY: f32 = 0.38;
/// One lane head's own height (A2-G3).
pub const HEAD_H: f32 = 17.0;
/// Gap between a lane or drawer head's name and its count.
pub const HEAD_GAP: f32 = 8.0;
/// A lane head's state seam (A2-G3).
pub const SEAM_H: f32 = 2.0;
/// The header hairline band across the whole strip: `LANES_PADDING_TOP +
/// HEAD_H + SEAM_H` (A2-G1, A2-G3).
pub const HEADBAND_H: f32 = 24.0;
/// The strip's own bottom resize grip (A2-G1, A2-G9).
pub const FLOOR_H: f32 = 3.0;
pub const LANES_PADDING_TOP: f32 = 5.0;
pub const LANES_PADDING_RIGHT: f32 = 10.0;
pub const LANES_PADDING_BOTTOM: f32 = 7.0;
/// The left control gutter the text-size steppers sit in (A2-G1, A2-R1).
pub const LANES_PADDING_LEFT: f32 = 44.0;
/// Gap between adjacent lane/tab tracks (A2-G1, A2-R1).
pub const TRACK_GAP: f32 = 16.0;
/// Borderless text-size stepper geometry (A2-G2).
pub const ZOOM_LEFT: f32 = 8.0;
pub const ZOOM_TOP: f32 = 5.0;
pub const ZOOM_GLYPH_W: f32 = 12.0;
pub const ZOOM_GLYPH_H: f32 = 17.0;
pub const ZOOM_GAP: f32 = 1.0;
/// Overflow-chevron geometry (A2-G9).
pub const CHEV_SIZE: f32 = 10.0;
pub const CHEV_RIGHT: f32 = 1.0;
pub const CHEV_BOTTOM: f32 = 0.0;
/// Centered floor-grip geometry (A2-G9).
pub const FLOOR_GRIP_W: f32 = 34.0;
pub const FLOOR_GRIP_H: f32 = 1.0;
pub const FLOOR_GRIP_TOP: f32 = 1.0;
/// Flow paint geometry (A3-G1, A3-G8).
pub const FLOW_BAND_HEIGHT: f32 = 34.0;
pub const FLOW_RULER_HEIGHT: f32 = 15.0;
pub const FLOW_GRAPH_HEIGHT: f32 = 139.0;
pub const FLOW_GRAPH_TOP: f32 = 49.0;
pub const FLOW_HBAR_TOP: f32 = 188.0;
pub const FLOW_HBAR_HEIGHT: f32 = 2.0;
pub const FLOW_PROGRESS_WIDTH: f32 = 150.0;
pub const FLOW_FADE_WIDTH: f32 = 48.0;
pub const FLOW_CHIP_OFFSET_X: f32 = 14.0;
pub const FLOW_CHIP_GAP_Y: f32 = 6.0;
pub const FLOW_NODE_WIDTH: f32 = 214.0;
pub const FLOW_NODE_HEIGHT: f32 = 24.0;
pub const FLOW_NODE_GUTTER: f32 = 28.0;
pub const FLOW_NODE_ROW_GAP: f32 = 10.0;
pub const FLOW_NODE_LEFT_PAD: f32 = 30.0;
pub const FLOW_NODE_PAD_H: f32 = 6.0;
pub const FLOW_NODE_GAP: f32 = 6.0;
pub const FLOW_DOT_SIZE: f32 = 8.0;
pub const FLOW_CHIP_PAD_V: f32 = 3.0;
pub const FLOW_CHIP_PAD_H: f32 = 7.0;
pub const FLOW_CHIP_RADIUS: f32 = 2.0;
pub const FLOW_BAND_PAD_LEFT: f32 = 14.0;
pub const FLOW_BAND_GAP: f32 = 10.0;
/// The band's tally progress bar's own height (A3-G1).
pub const FLOW_PROGRESS_HEIGHT: f32 = 2.0;

// ---- Type sizes, mirrored from `a2a3-contract.json`'s `typography` block ----
//
// One constant per manifest role, named for the role rather than shared by
// value: most of these are 9.5px today, and a role the mock moves has to be
// able to move here on its own.

/// A lane or drawer head's queue name (`qname`).
pub const QNAME_SIZE: f32 = 9.5;
/// A lane or drawer head's count (`qcount`).
pub const QCOUNT_SIZE: f32 = 11.0;
/// A row's title (`row_title`).
pub const ROW_TITLE_SIZE: f32 = 12.0;
/// A row's priority mark (`row_pri`).
pub const ROW_PRIORITY_SIZE: f32 = 9.5;
/// A row's issue id (`row_id`).
pub const ROW_ID_SIZE: f32 = 9.5;
/// A row's relative age (`row_age`).
pub const ROW_AGE_SIZE: f32 = 9.5;
/// An epic name, on a row's sub line or hoisted to a lane head (`row_epic`).
pub const EPIC_SIZE: f32 = 9.5;
/// A collapsed tab's count (`tab_count`).
pub const TAB_COUNT_SIZE: f32 = 11.0;
/// One glyph of a collapsed tab's spine (`tab_spine`).
pub const TAB_SPINE_SIZE: f32 = 9.5;
/// A text-size stepper's glyph (`zoom_glyph`).
pub const ZOOM_GLYPH_SIZE: f32 = 11.0;
/// The Flow band's exit controls (`back`).
pub const FLOW_BACK_SIZE: f32 = 9.0;
/// The Flow band's mode pair (`modes`).
pub const FLOW_MODES_SIZE: f32 = 9.0;
/// The Flow band's epic title (`epic`) and the chevron beside it
/// (`epic_chevron`).
pub const FLOW_EPIC_SIZE: f32 = 9.5;
pub const FLOW_EPIC_CHEVRON_SIZE: f32 = 10.0;
/// The Flow band's closed count (`tally`).
pub const FLOW_TALLY_SIZE: f32 = 17.0;
/// A rank ruler label (`rank_label`).
pub const FLOW_RANK_LABEL_SIZE: f32 = 9.5;
/// A traced node's floating count chip (`chip`).
pub const FLOW_CHIP_SIZE: f32 = 9.5;
/// A Flow node's priority mark, id and title (`node_pri`, `node_id`,
/// `node_title`).
pub const FLOW_NODE_PRIORITY_SIZE: f32 = 9.5;
pub const FLOW_NODE_ID_SIZE: f32 = 9.5;
pub const FLOW_NODE_TITLE_SIZE: f32 = 12.0;
/// Narrowest region that keeps the fixed drawer to the right of the fixed
/// text-control gutter: `44 + 452 + 96` (A2-G2, A2-G8). Tests use this
/// derived floor for the all-state narrow matrix rather than inventing a
/// breakpoint-specific renderer.
pub const MIN_BOARD_W: f32 = LANES_PADDING_LEFT + DRAWER_W + DRAWER_RIGHT;
/// A pinned Blocked/Done lane's share of an active lane's width, from
/// `specs/028-beads-board-contract.md`'s "Narrow-region allocation" closed
/// decision and the mock's own `.85fr` pinned-state track, which the
/// generated contract carries as `geometry.a2.pinned_lane_share`.
const PINNED_LANE_SHARE: f32 = 0.85;

/// The rail always has exactly 5 tracks -- Backlog, Ready, In progress, and
/// one cell each for Blocked/Done, whichever of tab or pinned-lane width they
/// currently carry -- so there are always 4 gaps between them regardless of
/// pin state: pinning replaces a tab's cell with a wider one, it never adds a
/// cell (the mock's `grid-template-columns` always lists exactly 5 track
/// sizes, pinned or not).
const RAIL_GAPS: f32 = TRACK_GAP * 4.0;

/// Vertical chrome reserved outside the row list -- the headband, the lane's
/// own bottom padding, and the floor -- held fixed regardless of text scale
/// while only the repeating row unit scales. This mirrors how
/// `check-contract.py`'s A3 `row_capacity` formula holds `graph_h` fixed and
/// scales only the node/row-gap unit; A2 has no per-scale row-count table of
/// its own to check against, so this split is calibrated against the one
/// number the manifest does give: `visible_row_count` must reproduce
/// `body_rows: 3` at the default 197px strip and 1.0 scale (see
/// `tests::manifest`).
const VERTICAL_CHROME: f32 = HEADBAND_H + LANES_PADDING_BOTTOM + FLOOR_H;

/// Upper bound on rows a `visible_row_count` search considers. Generous: even
/// a very tall, very small-scale board falls far short of it, and the search
/// stops as soon as a row no longer fits.
const MAX_ROWS: usize = 256;

/// Rows a scrolled lane keeps beyond the whole rows it shows: the partial row
/// a pixel offset exposes at the body's top edge and the one it exposes at the
/// bottom. This bound is the point of windowing at all -- a queue the server
/// caps at 200 items builds at most `visible_rows + 2` row elements per frame
/// however far it is scrolled, which is what `scribe-jfob` filed unvirtualised
/// lanes as a perf bug for.
const WINDOW_BLEED: usize = 2;

/// How deep a lane body's clipped-edge fade reaches, before text scale: the
/// row's own sub-line height, so the mask that holds A2-S6 ("no clipped
/// partial row is visible") is a row-unit measure rather than a second number
/// to keep in step with the row.
pub const LANE_FADE_H: f32 = ROW_SUB_H;

/// Which of the two collapsible queues, if either, is pinned open as a full
/// lane right now. Sourced from
/// [`crate::beads_board::BeadsBoards::collapsed_lane_state`] for Blocked and
/// Done; this module takes lane state as input and never owns or mutates it.
/// `Tab` and `Open` (a transient hover/focus drawer, which overlays the lanes
/// without reflowing them per A2-I1) allocate identical track width; only
/// `Pinned` changes the rail's width split.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RailState {
    pub blocked: CollapsedLaneState,
    pub done: CollapsedLaneState,
}

/// Each lane's own vertical scroll offset in pixels (A2-I7), sourced from
/// [`crate::beads_board::BeadsBoards::lane_scroll`]. Like [`RailState`], this
/// module takes lane scroll as input and never owns or mutates it; zero is a
/// lane resting on its own first row, which is every lane until one is
/// wheeled.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LaneScroll {
    pub backlog: f32,
    pub ready: f32,
    pub in_progress: f32,
    pub blocked: f32,
    pub done: f32,
}

impl LaneScroll {
    /// `queue`'s own offset, for the one owner that moves or resets it.
    pub fn at_mut(&mut self, queue: BeadsIssueQueue) -> &mut f32 {
        match queue {
            BeadsIssueQueue::Backlog => &mut self.backlog,
            BeadsIssueQueue::Ready => &mut self.ready,
            BeadsIssueQueue::InProgress => &mut self.in_progress,
            BeadsIssueQueue::Blocked => &mut self.blocked,
            BeadsIssueQueue::Done => &mut self.done,
        }
    }
}

/// Everything [`layout`] needs besides the lane scroll it is called with: one
/// board snapshot, the rail's collapsed-lane state, and the viewport it is
/// laid out into. Scroll stays out of it because [`queue_at`] shares this
/// bundle and resolves horizontal tracks alone, which no vertical offset moves.
#[derive(Clone, Copy)]
pub struct A2Input<'a> {
    pub snapshot: &'a BeadsBoardSnapshot,
    pub rail: RailState,
    pub board_width: f32,
    pub board_height: f32,
    pub text_scale: f32,
    pub heads: HeadWidths,
}

/// What the three always-present lane heads measure in the fonts they paint
/// in. Taken as data because this module has no font shaper, and the same
/// value has to reach painting and hit testing.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct HeadWidths {
    pub backlog: f32,
    pub ready: f32,
    pub in_progress: f32,
    /// One count digit. The count's face is monospace, so a count that gains
    /// a digit needs no new measurement.
    pub digit: f32,
}

impl HeadWidths {
    /// The width a head needs to show `name` and `total` whole.
    fn legible(self, name: f32, total: u32) -> f32 {
        let digits = count_to_f32(total.to_string().len());
        // GPUI rounds each text box up to a whole pixel.
        name.ceil() + HEAD_GAP + (digits * self.digit).ceil()
    }
}

/// A lane's copy for holding nothing, queue-specific per A2-S5.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoidCopy {
    pub headline: &'static str,
    /// Ready's subordinate blocked-count hint (A2-S5); every other queue's
    /// void copy is a headline alone.
    pub subordinate: Option<String>,
}

/// One visible row: the source item plus this row's own resolved epic text
/// (already short-formed via [`crate::beads_board::short_epic`]), `None` when
/// the lane hoisted a shared epic to its head (A2-S8) or the item carries
/// none. `id` and age (from `item.updated_at`, via [`compact_relative_age`])
/// are always shown regardless of `epic`: the sub line's three columns are
/// independent slots, not a run-on string, so the age lands on the row's true
/// centre whether or not a row carries an epic (A2-G5).
#[derive(Debug)]
pub struct RowView<'a> {
    pub item: &'a BeadsBoardItem,
    pub epic: Option<String>,
}

/// One queue's presentation, uniform across all five queues and across
/// collapsed/open/pinned rendering: a Blocked/Done tab reads `total`/`void`
/// (and `width`, always [`TAB_W`] when not pinned) and ignores `rows`; an
/// open drawer or a pinned lane paints `rows` too. One shape serves both, so
/// a collapsed-tab descriptor and a pinned-lane track are the same struct in
/// two different rendering modes rather than two parallel types.
#[derive(Debug)]
pub struct QueueLane<'a> {
    pub queue: BeadsIssueQueue,
    /// The queue's true total (A2-BD1's authoritative count), not merely
    /// `rows.len()` or however many items this snapshot carries -- a queue
    /// can hold more than the server's per-queue item cap.
    pub total: u32,
    /// This lane's shared epic, hoisted to the head and dropped from every
    /// row, when every item in `items` (not only the visible slice) names the
    /// same one (A2-S8). `None` for a mixed lane, which keeps per-row epic
    /// text instead.
    pub epic: Option<String>,
    /// The window of items this lane's body paints at its current scroll
    /// offset: the row the offset lands in, the whole rows after it, and at
    /// most [`WINDOW_BLEED`] more for the partial rows a pixel offset exposes
    /// at each edge (A2-I7). Never the whole queue, however far it scrolls.
    pub rows: Vec<RowView<'a>>,
    /// Pixels the row box is drawn above the body's top edge, in
    /// `[0, row_height)`: the sub-row remainder of the clamped offset, since
    /// `rows` starts at the row that offset lands in (A2-I7).
    pub row_offset: f32,
    /// The indices into `rows` that sit wholly inside the body. Only these
    /// take Tab stops (A2-I6): the window's bleed rows exist for pixel-smooth
    /// scroll, and a keyboard focus that lands on one is invisible.
    pub whole_rows: Range<usize>,
    /// Which of the body's edges cut a row, and so wear a fade. At rest both
    /// edges land on row boundaries, so an overflowing lane's last whole row
    /// stays unfaded while `overflow` still raises the `⌄` cue.
    pub cut: LaneCut,
    /// Whether this queue holds rows below the body's bottom edge, the board's
    /// `⌄` overflow cue (A2-S6, A2-G9). False once a lane is scrolled to its
    /// end, since nothing remains to point at.
    pub overflow: bool,
    /// Queue-specific empty-state copy, present only when `total == 0`
    /// (A2-S5).
    pub void: Option<VoidCopy>,
    /// This lane's or tab's allocated track width (A2-R1).
    pub width: f32,
}

/// The full A2 presentation for one board: shared row geometry plus every
/// queue's lane, in `BeadsBoardSnapshot`'s own field order.
#[derive(Debug)]
pub struct A2Layout<'a> {
    /// Effective rail state at this width. A persisted pin may temporarily be
    /// a `Tab` here when its 0.85 share would starve an active lane (A2-R2);
    /// the caller's stored [`RailState`] remains untouched, so widening the
    /// same region restores it automatically.
    pub rail: RailState,
    /// A row's height at the input's text scale.
    pub row_height: f32,
    /// Whole rows a lane's body is tall enough to show at once (A2-G10). A
    /// scrolled lane's own `rows` window carries up to [`WINDOW_BLEED`] more
    /// than this for the partial rows its clipped edges expose.
    pub visible_rows: usize,
    pub backlog: QueueLane<'a>,
    pub ready: QueueLane<'a>,
    pub in_progress: QueueLane<'a>,
    pub blocked: QueueLane<'a>,
    pub done: QueueLane<'a>,
}

/// Derive the full A2 presentation from one snapshot, lane state, viewport,
/// and each lane's own scroll offset. Infallible: every input, however
/// narrow, short, oddly scaled, or far out of scroll range, clamps to a safe
/// (non-negative, non-overflowing, in-range) layout rather than refusing.
pub fn layout(input: A2Input<'_>, scroll: LaneScroll) -> A2Layout<'_> {
    let A2Input { snapshot, rail, board_width, board_height, text_scale, heads } = input;
    let visible_rows = visible_row_count(board_height, text_scale);
    let row_height = ROW_H * valid_text_scale(text_scale);
    let allocation = rail_allocation(snapshot, rail, board_width, (heads, text_scale));
    let widths = allocation.widths;
    let blocked_total = snapshot.blocked_total;

    A2Layout {
        rail: allocation.rail,
        row_height,
        visible_rows,
        backlog: queue_lane(QueueLaneArgs {
            queue: BeadsIssueQueue::Backlog,
            total: snapshot.backlog_total,
            items: &snapshot.backlog,
            visible_rows,
            row_height,
            offset: scroll.backlog,
            blocked_total,
            width: widths.backlog,
        }),
        ready: queue_lane(QueueLaneArgs {
            queue: BeadsIssueQueue::Ready,
            total: snapshot.ready_total,
            items: &snapshot.ready,
            visible_rows,
            row_height,
            offset: scroll.ready,
            blocked_total,
            width: widths.ready,
        }),
        in_progress: queue_lane(QueueLaneArgs {
            queue: BeadsIssueQueue::InProgress,
            total: snapshot.in_progress_total,
            items: &snapshot.in_progress,
            visible_rows,
            row_height,
            offset: scroll.in_progress,
            blocked_total,
            width: widths.in_progress,
        }),
        blocked: queue_lane(QueueLaneArgs {
            queue: BeadsIssueQueue::Blocked,
            total: snapshot.blocked_total,
            items: &snapshot.blocked,
            visible_rows,
            row_height,
            offset: scroll.blocked,
            blocked_total,
            width: widths.blocked,
        }),
        done: queue_lane(QueueLaneArgs {
            queue: BeadsIssueQueue::Done,
            total: snapshot.done_total,
            items: &snapshot.done,
            visible_rows,
            row_height,
            offset: scroll.done,
            blocked_total,
            width: widths.done,
        }),
    }
}

#[derive(Clone, Copy)]
struct QueueLaneArgs<'a> {
    queue: BeadsIssueQueue,
    total: u32,
    items: &'a [BeadsBoardItem],
    visible_rows: usize,
    row_height: f32,
    /// This lane's own vertical scroll offset in pixels, clamped here.
    offset: f32,
    blocked_total: u32,
    width: f32,
}

fn queue_lane(args: QueueLaneArgs<'_>) -> QueueLane<'_> {
    let QueueLaneArgs {
        queue,
        total,
        items,
        visible_rows,
        row_height,
        offset,
        blocked_total,
        width,
    } = args;
    let hoisted = common_epic(items);
    let span = scroll_span(items.len(), visible_rows, row_height);
    // The store clamps every wheel against this same span, so an offset out
    // of range here is a lane whose rows or viewport shrank under it. Clamping
    // rather than trusting it is what keeps that frame in range.
    let offset = if offset.is_finite() { offset.clamp(0.0, span) } else { 0.0 };
    let first = rows_above(offset, row_height, items.len());
    let last = items.len().min(first.saturating_add(visible_rows).saturating_add(WINDOW_BLEED));
    let visible = items.get(first..last).unwrap_or_default();
    let edges =
        RowEdges { first, offset, row_height, body: count_to_f32(visible_rows) * row_height };
    let whole_rows = edges.whole(visible.len());
    let cut = edges.cut(&whole_rows, visible.len());
    let rows = visible
        .iter()
        .map(|item| RowView {
            item,
            epic: if hoisted.is_some() {
                None
            } else {
                item.parent_epic_name.as_deref().map(short_epic)
            },
        })
        .collect();

    QueueLane {
        queue,
        total,
        epic: hoisted.map(short_epic),
        rows,
        row_offset: offset - count_to_f32(first) * row_height,
        cut,
        whole_rows,
        overflow: span - offset > f32::EPSILON,
        void: (total == 0).then(|| void_copy(queue, blocked_total)),
        width,
    }
}

/// How far `queue`'s lane can be wheeled before its last row rests on the
/// body's floor: every row's height less the body's own, never negative
/// (A2-I7). The one formula both the board store's wheel clamp and
/// [`layout`]'s own re-clamp read, so a painted lane and the offset behind it
/// can never disagree about where the end is.
pub fn lane_scroll_span(input: A2Input<'_>, queue: BeadsIssueQueue) -> f32 {
    scroll_span(
        queue_items(input.snapshot, queue).len(),
        visible_row_count(input.board_height, input.text_scale),
        ROW_H * valid_text_scale(input.text_scale),
    )
}

fn scroll_span(items: usize, visible_rows: usize, row_height: f32) -> f32 {
    ((count_to_f32(items) - count_to_f32(visible_rows)) * row_height).max(0.0)
}

/// Wheel deltas accumulate float error, so a row edge within this many pixels
/// of the body's edge paints flush and counts as on the boundary: neither cut
/// nor fading, and whole for Tab order.
const ROW_EDGE_SLACK: f32 = 0.01;

/// Which of a lane body's edges cut a row, which is what their fades mask
/// (A2-I7, A2-S6). An edge landing on a row boundary cuts nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LaneCut {
    pub above: bool,
    pub below: bool,
}

/// Where one lane's window rows sit against its body, in body pixels.
struct RowEdges {
    /// The queue index of the window's first row.
    first: usize,
    offset: f32,
    row_height: f32,
    /// The body's own height: its whole visible rows.
    body: f32,
}

impl RowEdges {
    /// The top of window row `index`, relative to the body's top edge.
    fn top(&self, index: usize) -> f32 {
        count_to_f32(self.first + index) * self.row_height - self.offset
    }

    /// The window rows that sit wholly inside the body. Rows are contiguous,
    /// so the whole ones are too.
    fn whole(&self, rows: usize) -> Range<usize> {
        let start = (0..rows).find(|&index| self.top(index) >= -ROW_EDGE_SLACK).unwrap_or(rows);
        let end = (start..rows)
            .take_while(|&index| self.top(index) + self.row_height <= self.body + ROW_EDGE_SLACK)
            .last()
            .map_or(start, |index| index + 1);
        start..end
    }

    /// Which edges cut a row, given the window's whole range: the row before
    /// it is cut when more than the slack of it still shows, and the row after
    /// it when it starts that far inside the body.
    fn cut(&self, whole: &Range<usize>, rows: usize) -> LaneCut {
        LaneCut {
            above: whole.start > 0 && self.top(whole.start - 1) + self.row_height > ROW_EDGE_SLACK,
            below: whole.end < rows && self.top(whole.end) < self.body - ROW_EDGE_SLACK,
        }
    }
}

/// How many whole rows sit entirely above `offset` -- the index of the row
/// the body's top edge cuts. Counted the way [`visible_row_count`] counts
/// rows, rather than through a float-to-integer cast that would have to
/// defend its own truncation.
fn rows_above(offset: f32, row_height: f32, rows: usize) -> usize {
    if row_height <= 0.0 {
        return 0;
    }
    (0..rows).take_while(|&index| count_to_f32(index + 1) * row_height <= offset).count()
}

/// The items one queue's lane paints, in the snapshot's own field order.
///
/// `pub(crate)` so the board store can compare one queue's membership across
/// two snapshots through this same mapping instead of writing a second one.
pub(crate) fn queue_items(
    snapshot: &BeadsBoardSnapshot,
    queue: BeadsIssueQueue,
) -> &[BeadsBoardItem] {
    match queue {
        BeadsIssueQueue::Backlog => &snapshot.backlog,
        BeadsIssueQueue::Ready => &snapshot.ready,
        BeadsIssueQueue::InProgress => &snapshot.in_progress,
        BeadsIssueQueue::Blocked => &snapshot.blocked,
        BeadsIssueQueue::Done => &snapshot.done,
    }
}

/// [`queue_items`]'s mutable twin, for the optimistic drop that moves a card
/// between two queues before the server's own snapshot lands.
pub(crate) fn queue_items_mut(
    snapshot: &mut BeadsBoardSnapshot,
    queue: BeadsIssueQueue,
) -> &mut Vec<BeadsBoardItem> {
    match queue {
        BeadsIssueQueue::Backlog => &mut snapshot.backlog,
        BeadsIssueQueue::Ready => &mut snapshot.ready,
        BeadsIssueQueue::InProgress => &mut snapshot.in_progress,
        BeadsIssueQueue::Blocked => &mut snapshot.blocked,
        BeadsIssueQueue::Done => &mut snapshot.done,
    }
}

/// The count one queue's head shows, which can exceed the rows the snapshot
/// carries for it.
pub(crate) fn queue_total_mut(
    snapshot: &mut BeadsBoardSnapshot,
    queue: BeadsIssueQueue,
) -> &mut u32 {
    match queue {
        BeadsIssueQueue::Backlog => &mut snapshot.backlog_total,
        BeadsIssueQueue::Ready => &mut snapshot.ready_total,
        BeadsIssueQueue::InProgress => &mut snapshot.in_progress_total,
        BeadsIssueQueue::Blocked => &mut snapshot.blocked_total,
        BeadsIssueQueue::Done => &mut snapshot.done_total,
    }
}

/// The five queues in rail order, left to right.
///
/// Every loop over "each lane" and every step to a neighbouring lane walks
/// this, so the order is written once. [`queue_position`] is its inverse.
pub(crate) const QUEUES: [BeadsIssueQueue; 5] = [
    BeadsIssueQueue::Backlog,
    BeadsIssueQueue::Ready,
    BeadsIssueQueue::InProgress,
    BeadsIssueQueue::Blocked,
    BeadsIssueQueue::Done,
];

/// `queue`'s place in [`QUEUES`], counted from Backlog at zero.
///
/// An exhaustive match rather than a search of the array, so a new queue is
/// a compile error here before it can be missing from the rail.
pub(crate) const fn queue_position(queue: BeadsIssueQueue) -> usize {
    match queue {
        BeadsIssueQueue::Backlog => 0,
        BeadsIssueQueue::Ready => 1,
        BeadsIssueQueue::InProgress => 2,
        BeadsIssueQueue::Blocked => 3,
        BeadsIssueQueue::Done => 4,
    }
}

/// The card `issue_id` names and the queue holding it, if this snapshot
/// carries it at all.
pub(crate) fn find_card<'a>(
    snapshot: &'a BeadsBoardSnapshot,
    issue_id: &str,
) -> Option<(BeadsIssueQueue, &'a BeadsBoardItem)> {
    QUEUES.into_iter().find_map(|queue| {
        queue_items(snapshot, queue)
            .iter()
            .find(|card| card.id == issue_id)
            .map(|card| (queue, card))
    })
}

/// A lane's shared epic (A2-S8): `Some` only when every item shares one
/// parent-epic id, keyed by id (the stable identity) with the already-shared
/// display name returned. Considers every item this snapshot carries for the
/// queue, not only the whole-row-clipped visible slice, so a hidden
/// differently-epic'd item (beyond the visible rows) still keeps a lane from
/// hoisting -- matching the mock's own drawer example, which hoists off all
/// four items it lists even though only three are ever visible at once.
fn common_epic(items: &[BeadsBoardItem]) -> Option<&str> {
    let first = items.first()?;
    let epic_id = first.parent_epic_id.as_deref()?;
    let epic_name = first.parent_epic_name.as_deref()?;
    let shared = items.iter().all(|item| item.parent_epic_id.as_deref() == Some(epic_id));
    shared.then_some(epic_name)
}

/// Queue-specific empty-lane copy (A2-S5). Only Backlog and Ready appear in
/// the mock verbatim ("nothing waiting", "none ready to start" with its
/// subordinate blocked count); In progress, Blocked, and Done are inferred in
/// the same voice, since a real board can show any of the five with zero
/// items (a fresh project, or an emptied pinned/open collapsible lane).
fn void_copy(queue: BeadsIssueQueue, blocked_total: u32) -> VoidCopy {
    match queue {
        BeadsIssueQueue::Backlog => VoidCopy { headline: "nothing waiting", subordinate: None },
        BeadsIssueQueue::Ready => VoidCopy {
            headline: "none ready to start",
            subordinate: (blocked_total > 0).then(|| format!("{blocked_total} blocked")),
        },
        BeadsIssueQueue::InProgress => {
            VoidCopy { headline: "nothing in progress", subordinate: None }
        }
        BeadsIssueQueue::Blocked => VoidCopy { headline: "nothing blocked", subordinate: None },
        BeadsIssueQueue::Done => VoidCopy { headline: "nothing done yet", subordinate: None },
    }
}

/// This queue's head label, shared by lane heads and collapsed-tab spines so
/// both read from one literal set instead of each repeating it.
pub fn queue_name(queue: BeadsIssueQueue) -> &'static str {
    match queue {
        BeadsIssueQueue::Backlog => "Backlog",
        BeadsIssueQueue::Ready => "Ready",
        BeadsIssueQueue::InProgress => "In progress",
        BeadsIssueQueue::Blocked => "Blocked",
        BeadsIssueQueue::Done => "Done",
    }
}

/// Each of the five lane/tab tracks' allocated width (A2-R1, the closed
/// "Narrow-region allocation" decision): the 44px left gutter, 10px right
/// padding, 16px inter-track gaps, and each unpinned 36px rail tab are
/// reserved first; an empty active lane (Backlog/Ready/In progress) gets only
/// its own legible header width; the rest divides equally among nonempty
/// active lanes, with a pinned Blocked/Done lane counted as
/// [`PINNED_LANE_SHARE`] of one such share. However narrow the board, no
/// track ever goes negative or pushes the total past `board_width`: A2 never
/// gains a horizontal scrollbar.
#[derive(Debug, Clone, Copy)]
pub struct RailWidths {
    pub backlog: f32,
    pub ready: f32,
    pub in_progress: f32,
    pub blocked: f32,
    pub done: f32,
}

impl RailWidths {
    /// Every track paired with its own width, in the rail's left-to-right
    /// order -- the order [`layout`] returns its lanes in and the renderer
    /// paints them in, so a caller walking the strip cannot pair a queue with
    /// a neighbour's width.
    pub fn tracks(self) -> [(BeadsIssueQueue, f32); 5] {
        [
            (BeadsIssueQueue::Backlog, self.backlog),
            (BeadsIssueQueue::Ready, self.ready),
            (BeadsIssueQueue::InProgress, self.in_progress),
            (BeadsIssueQueue::Blocked, self.blocked),
            (BeadsIssueQueue::Done, self.done),
        ]
    }
}

/// Which queue the board-relative point (`x`, `y`) lands on, or `None` for
/// the left control gutter, an inter-track gap, the right padding, or a point
/// outside the board entirely.
///
/// This is the drag hit test (A2-I5, A2-BD6), and it resolves the pointer
/// through the same [`rail_widths`] split and drawer bounds the renderer
/// paints from: an adaptive rail can move every track under the pointer
/// between two frames, and the one thing that must never happen is a drop
/// writing to a queue other than the one it visibly landed on. A track is hit
/// over the strip's whole height, headband and floor included, since a
/// pointer above or below a lane still names that lane and nothing else.
pub fn queue_at(input: A2Input<'_>, x: f32, y: f32) -> Option<BeadsIssueQueue> {
    let A2Input { snapshot, rail, board_width, board_height, text_scale, heads } = input;
    if !(0.0..board_width).contains(&x) || !(0.0..board_height).contains(&y) {
        return None;
    }
    let allocation = rail_allocation(snapshot, rail, board_width, (heads, text_scale));
    // An open drawer lies over the lanes without reflowing them (A2-G8,
    // A2-I1), so inside its bounds it owns the pointer rather than the track
    // it happens to cover.
    if let Some(queue) = open_drawer(allocation.rail)
        && (board_width - DRAWER_RIGHT - DRAWER_W..board_width - DRAWER_RIGHT).contains(&x)
        && (DRAWER_TOP..board_height - DRAWER_BOTTOM).contains(&y)
    {
        return Some(queue);
    }
    let mut left = LANES_PADDING_LEFT;
    for (queue, width) in allocation.widths.tracks() {
        if (left..left + width).contains(&x) {
            return Some(queue);
        }
        left += width + TRACK_GAP;
    }
    None
}

/// The one queue whose transient drawer is open, if either is (A2-I1 opens at
/// most one per workspace).
fn open_drawer(rail: RailState) -> Option<BeadsIssueQueue> {
    if rail.blocked == CollapsedLaneState::Open {
        Some(BeadsIssueQueue::Blocked)
    } else if rail.done == CollapsedLaneState::Open {
        Some(BeadsIssueQueue::Done)
    } else {
        None
    }
}

pub fn rail_widths(
    snapshot: &BeadsBoardSnapshot,
    rail: RailState,
    board_width: f32,
    text: (HeadWidths, f32),
) -> RailWidths {
    rail_allocation(snapshot, rail, board_width, text).widths
}

/// The narrowest a pin may squeeze a lane that holds work to, at text scale
/// 1.0 (A2-R2). Much below this a row's id and age run into each other, which
/// is well before the lane's own head stops fitting.
const MIN_SQUEEZED_LANE_W: f32 = 101.0;

#[derive(Debug, Clone, Copy)]
struct RailAllocation {
    rail: RailState,
    widths: RailWidths,
}

/// Allocate the requested rail, temporarily replacing a persisted pin with a
/// tab when its share would make any of the three always-present active lanes
/// narrower than that lane's existing measured legible-header width. The
/// threshold therefore comes from the contract's own allocation primitive,
/// not from a second breakpoint number (A2-R2).
fn rail_allocation(
    snapshot: &BeadsBoardSnapshot,
    requested: RailState,
    board_width: f32,
    (heads, text_scale): (HeadWidths, f32),
) -> RailAllocation {
    let widths = requested_rail_widths(snapshot, requested, board_width, heads);
    let has_pin = requested.blocked == CollapsedLaneState::Pinned
        || requested.done == CollapsedLaneState::Pinned;
    if !has_pin || !active_lanes_starved(widths, snapshot, (heads, text_scale)) {
        return RailAllocation { rail: requested, widths };
    }

    let rail =
        RailState { blocked: collapse_pin(requested.blocked), done: collapse_pin(requested.done) };
    RailAllocation { rail, widths: requested_rail_widths(snapshot, rail, board_width, heads) }
}

fn collapse_pin(state: CollapsedLaneState) -> CollapsedLaneState {
    if state == CollapsedLaneState::Pinned { CollapsedLaneState::Tab } else { state }
}

fn active_lanes_starved(
    widths: RailWidths,
    snapshot: &BeadsBoardSnapshot,
    (heads, text_scale): (HeadWidths, f32),
) -> bool {
    let min_with_work = MIN_SQUEEZED_LANE_W * valid_text_scale(text_scale);
    [
        (widths.backlog, heads.backlog, snapshot.backlog_total),
        (widths.ready, heads.ready, snapshot.ready_total),
        (widths.in_progress, heads.in_progress, snapshot.in_progress_total),
    ]
    .into_iter()
    .any(|(width, name, total)| {
        let min = if total > 0 { min_with_work } else { heads.legible(name, total) };
        width + 0.01 < min
    })
}

fn requested_rail_widths(
    snapshot: &BeadsBoardSnapshot,
    rail: RailState,
    board_width: f32,
    heads: HeadWidths,
) -> RailWidths {
    let board_width = if board_width.is_finite() { board_width.max(0.0) } else { 0.0 };
    let blocked_pinned = rail.blocked == CollapsedLaneState::Pinned;
    let done_pinned = rail.done == CollapsedLaneState::Pinned;
    let pinned_count = usize::from(blocked_pinned) + usize::from(done_pinned);
    let tabs = 2_usize.saturating_sub(pinned_count);

    let fixed = LANES_PADDING_LEFT + LANES_PADDING_RIGHT + RAIL_GAPS + TAB_W * count_to_f32(tabs);
    let available = (board_width - fixed).max(0.0);

    let backlog_nonempty = snapshot.backlog_total > 0;
    let ready_nonempty = snapshot.ready_total > 0;
    let in_progress_nonempty = snapshot.in_progress_total > 0;
    let n_nonempty = usize::from(backlog_nonempty)
        + usize::from(ready_nonempty)
        + usize::from(in_progress_nonempty);

    let (backlog_w, ready_w, in_progress_w, unit) = if n_nonempty == 0 && pinned_count == 0 {
        // Nothing has work and nothing is pinned: split evenly rather than
        // leaving freed width as dead space beside three legible-only heads.
        let each = available / 3.0;
        (each, each, each, each)
    } else {
        active_lane_widths(ActiveLaneWants {
            backlog: ActiveLane {
                legible: heads.legible(heads.backlog, snapshot.backlog_total),
                nonempty: backlog_nonempty,
            },
            ready: ActiveLane {
                legible: heads.legible(heads.ready, snapshot.ready_total),
                nonempty: ready_nonempty,
            },
            in_progress: ActiveLane {
                legible: heads.legible(heads.in_progress, snapshot.in_progress_total),
                nonempty: in_progress_nonempty,
            },
            pinned_count,
            available,
        })
    };

    RailWidths {
        backlog: backlog_w,
        ready: ready_w,
        in_progress: in_progress_w,
        blocked: if blocked_pinned { PINNED_LANE_SHARE * unit } else { TAB_W },
        done: if done_pinned { PINNED_LANE_SHARE * unit } else { TAB_W },
    }
}

/// One active (never-collapsible) lane's legible head width and whether it holds work,
/// bundled together because [`active_lane_widths`] always needs both at once.
#[derive(Debug, Clone, Copy)]
struct ActiveLane {
    legible: f32,
    nonempty: bool,
}

#[derive(Clone, Copy)]
struct ActiveLaneWants {
    backlog: ActiveLane,
    ready: ActiveLane,
    in_progress: ActiveLane,
    pinned_count: usize,
    available: f32,
}

/// This lane's share of `available` if it turns out empty: nothing, if it
/// holds work (an occupied lane's width comes from `unit` instead).
fn empty_want(lane: ActiveLane) -> f32 {
    if lane.nonempty { 0.0 } else { lane.legible }
}

/// The non-degenerate half of [`rail_widths`]: at least one active lane holds
/// work, or a lane is pinned, so there is always a nonzero total share to
/// divide the pool by.
fn active_lane_widths(wants: ActiveLaneWants) -> (f32, f32, f32, f32) {
    let ActiveLaneWants { backlog, ready, in_progress, pinned_count, available } = wants;
    let n_nonempty = usize::from(backlog.nonempty)
        + usize::from(ready.nonempty)
        + usize::from(in_progress.nonempty);

    let backlog_empty_want = empty_want(backlog);
    let ready_empty_want = empty_want(ready);
    let in_progress_empty_want = empty_want(in_progress);
    let empty_want_total = backlog_empty_want + ready_empty_want + in_progress_empty_want;

    let (backlog_empty_width, ready_empty_width, in_progress_empty_width, pool) =
        if empty_want_total <= available {
            (
                backlog_empty_want,
                ready_empty_want,
                in_progress_empty_want,
                available - empty_want_total,
            )
        } else if empty_want_total > 0.0 {
            // Even every empty lane's own minimum does not fit: shrink them
            // proportionally rather than letting any one go negative.
            let shrink = available / empty_want_total;
            (
                backlog_empty_want * shrink,
                ready_empty_want * shrink,
                in_progress_empty_want * shrink,
                0.0,
            )
        } else {
            (backlog_empty_want, ready_empty_want, in_progress_empty_want, available)
        };

    let shares = count_to_f32(n_nonempty) + PINNED_LANE_SHARE * count_to_f32(pinned_count);
    let unit = pool / shares;
    (
        if backlog.nonempty { unit } else { backlog_empty_width },
        if ready.nonempty { unit } else { ready_empty_width },
        if in_progress.nonempty { unit } else { in_progress_empty_width },
        unit,
    )
}

fn valid_text_scale(text_scale: f32) -> f32 {
    if text_scale.is_finite() && text_scale > 0.0 { text_scale } else { 0.0 }
}

/// How many whole rows fit in `board_height` at `text_scale` (A2-G10):
/// [`VERTICAL_CHROME`] is fixed, only the row unit scales, and the result is
/// floored so a part-height final row is never shown (A2-S6). Never panics or
/// returns a nonsensical count for a degenerate scale.
pub fn visible_row_count(board_height: f32, text_scale: f32) -> usize {
    if !text_scale.is_finite() || text_scale <= 0.0 {
        return 0;
    }
    let row_h = ROW_H * text_scale;
    let available = (board_height - VERTICAL_CHROME).max(0.0);
    (1..=MAX_ROWS).take_while(|&rows| count_to_f32(rows) * row_h <= available).count()
}

/// A small integer as `f32`, saturating through `u16` rather than an `as`
/// cast: every value this module counts (rows, lanes, characters) fits
/// comfortably under `u16::MAX`, and the round trip is exact.
///
/// `pub(crate)` so the renderer can size a lane's fixed-height row box from
/// the same `visible_rows` this module already computes, instead of
/// re-deriving its own usize-to-f32 conversion.
pub(crate) fn count_to_f32(value: usize) -> f32 {
    u16::try_from(value).map_or(f32::from(u16::MAX), f32::from)
}

/// A compact age like `"9d"`, `"3h"`, or `"0m"` for an item's
/// [`BeadsBoardItem::updated_at`] (A2-BD2), or `None` for an empty or
/// unparseable timestamp -- `bd`'s data crosses a trust boundary verbatim, so
/// a malformed value degrades to no age rather than a panic or a garbage
/// string. Owned here (rather than by a later rendering bead) because every
/// A2 row needs it and there is otherwise nothing else to duplicate it.
pub fn compact_relative_age(updated_at: &str, now_epoch_s: i64) -> Option<String> {
    let then = parse_iso8601_utc(updated_at)?;
    let elapsed = (now_epoch_s - then).max(0);
    Some(if elapsed < 3600 {
        format!("{}m", elapsed / 60)
    } else if elapsed < 86_400 {
        format!("{}h", elapsed / 3600)
    } else {
        format!("{}d", elapsed / 86_400)
    })
}

/// Parse a `bd`-shaped RFC3339/ISO-8601 timestamp
/// (`YYYY-MM-DDTHH:MM:SS(.fff)?Z` or a terminal signed `HH:MM` offset) into
/// Unix epoch seconds.
fn parse_iso8601_utc(s: &str) -> Option<i64> {
    let (s, utc_offset_s) = if let Some(s) = s.strip_suffix('Z') {
        (s, 0)
    } else {
        let offset_start = s.rfind(['+', '-'])?;
        let (s, offset) = s.split_at(offset_start);
        let (sign, offset) = match offset.strip_prefix('+') {
            Some(offset) => (1, offset),
            None => (-1, offset.strip_prefix('-')?),
        };
        let (hour, minute) = offset.split_once(':')?;
        if hour.len() != 2 || minute.len() != 2 {
            return None;
        }
        let hour: i64 = hour.parse().ok()?;
        let minute: i64 = minute.parse().ok()?;
        if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) {
            return None;
        }
        (s, sign * (hour * 3600 + minute * 60))
    };
    let (date, time) = s.split_once('T')?;
    let mut date_parts = date.splitn(3, '-');
    let year: i64 = date_parts.next()?.parse().ok()?;
    let month: i64 = date_parts.next()?.parse().ok()?;
    let day: i64 = date_parts.next()?.parse().ok()?;
    if date_parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    let time = time.split('.').next()?;
    let mut time_parts = time.splitn(3, ':');
    let hour: i64 = time_parts.next()?.parse().ok()?;
    let minute: i64 = time_parts.next()?.parse().ok()?;
    let second: i64 = time_parts.next()?.parse().ok()?;
    // Seconds allow 60 to tolerate a rare leap second without hard-failing.
    if time_parts.next().is_some() || hour > 23 || minute > 59 || second > 60 {
        return None;
    }

    Some(
        days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second
            - utc_offset_s,
    )
}

/// Days since 1970-01-01 for a proleptic-Gregorian civil (Y-M-D) date.
/// Howard Hinnant's `days_from_civil` algorithm
/// (<https://howardhinnant.github.io/date_algorithms.html>): correct for any
/// year, including leap years, with no calendar table. `tests::civil_dates`
/// checks it against three independently well-known epoch values.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::beads_board::BEADS_BOARD_HEIGHT;

    fn snapshot_with(
        backlog: u32,
        ready: u32,
        in_progress: u32,
        blocked: u32,
        done: u32,
    ) -> BeadsBoardSnapshot {
        BeadsBoardSnapshot {
            backlog_total: backlog,
            ready_total: ready,
            in_progress_total: in_progress,
            blocked_total: blocked,
            done_total: done,
            ..Default::default()
        }
    }

    fn all_tabs() -> RailState {
        RailState { blocked: CollapsedLaneState::Tab, done: CollapsedLaneState::Tab }
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.05
    }

    fn item(id: &str, epic_id: Option<&str>, epic_name: Option<&str>) -> BeadsBoardItem {
        BeadsBoardItem {
            id: id.to_owned(),
            title: format!("issue {id}"),
            priority: 2,
            blocker_ids: Vec::new(),
            parent_epic_name: epic_name.map(str::to_owned),
            parent_epic_id: epic_id.map(str::to_owned),
            updated_at: String::new(),
        }
    }

    /// The heads as GPUI measured them on one Linux desktop.
    const HEADS: HeadWidths =
        HeadWidths { backlog: 41.91, ready: 29.48, in_progress: 57.86, digit: 6.6 };

    // ---- sparse real state (the mock's "Collapsed -- real state") --------

    #[test]
    fn sparse_real_state_gives_empty_lanes_their_own_legible_width() {
        let snapshot = snapshot_with(0, 0, 2, 4, 559);
        let widths = rail_widths(&snapshot, all_tabs(), 1200.0, (HEADS, 1.0));

        // Each empty lane keeps its own measured name, the gap, and its one
        // count digit, each rounded up to a whole pixel.
        assert!(close(widths.backlog, 42.0 + HEAD_GAP + 7.0));
        assert!(close(widths.ready, 30.0 + HEAD_GAP + 7.0));
        assert!(close(widths.blocked, TAB_W) && close(widths.done, TAB_W));
        // The sole nonempty active lane takes the entire remaining pool.
        let fixed = LANES_PADDING_LEFT + LANES_PADDING_RIGHT + RAIL_GAPS + TAB_W * 2.0;
        let pool = 1200.0 - fixed - widths.backlog - widths.ready;
        assert!(close(widths.in_progress, pool));
    }

    #[test]
    fn queues_are_listed_in_rail_position_order() {
        for (position, queue) in QUEUES.into_iter().enumerate() {
            assert_eq!(queue_position(queue), position, "{queue:?}");
        }
    }

    #[test]
    fn sparse_real_state_layout_matches_the_mock_content() {
        let snapshot = BeadsBoardSnapshot {
            backlog_total: 0,
            ready_total: 0,
            in_progress_total: 2,
            blocked_total: 4,
            done_total: 559,
            in_progress: vec![
                item("2a8z.3", Some("2a8z"), Some("pi-ai-integration")),
                item("2a8z.2", Some("2a8z"), Some("pi-ai-integration")),
            ],
            ..Default::default()
        };
        let out = layout(
            A2Input {
                snapshot: &snapshot,
                rail: all_tabs(),
                board_width: 1200.0,
                board_height: BEADS_BOARD_HEIGHT,
                text_scale: 1.0,
                heads: HEADS,
            },
            LaneScroll::default(),
        );

        assert_eq!(out.backlog.void.as_ref().map(|v| v.headline), Some("nothing waiting"));
        assert_eq!(out.ready.void.as_ref().unwrap().headline, "none ready to start");
        assert_eq!(out.ready.void.as_ref().unwrap().subordinate.as_deref(), Some("4 blocked"));
        assert!(out.backlog.void.as_ref().unwrap().subordinate.is_none());
        // Shared epic hoists to the lane head and drops from both rows.
        assert_eq!(out.in_progress.epic.as_deref(), Some("pi-ai-integration"));
        assert_eq!(out.in_progress.rows.len(), 2);
        assert!(out.in_progress.rows.iter().all(|row| row.epic.is_none()));
        assert!(!out.in_progress.overflow);
        assert_eq!(out.blocked.total, 4);
        assert_eq!(out.done.total, 559);
    }

    // ---- busy state with one pinned lane (the mock's "Blocked pinned") ---

    #[test]
    fn pinned_blocked_busy_state_uses_three_equal_shares_plus_a_pinned_share() {
        let snapshot = snapshot_with(12, 4, 5, 4, 559);
        let rail = RailState { blocked: CollapsedLaneState::Pinned, done: CollapsedLaneState::Tab };
        let widths = rail_widths(&snapshot, rail, 1200.0, (HEADS, 1.0));

        assert!(close(widths.backlog, widths.ready));
        assert!(close(widths.ready, widths.in_progress));
        assert!(close(widths.blocked, PINNED_LANE_SHARE * widths.backlog));
        assert!(close(widths.done, TAB_W));

        // `widths.done` already carries its own (unpinned) TAB_W, so the
        // fixed reservation here is only padding and gaps, not a second tab.
        let fixed = LANES_PADDING_LEFT + LANES_PADDING_RIGHT + RAIL_GAPS;
        let total = widths.backlog
            + widths.ready
            + widths.in_progress
            + widths.blocked
            + widths.done
            + fixed;
        assert!(close(total, 1200.0), "no horizontal scrollbar: tracks fill the board exactly");
    }

    #[test]
    fn mixed_epics_keep_per_row_epic_text() {
        let snapshot = BeadsBoardSnapshot {
            blocked_total: 4,
            blocked: vec![
                item("sc-91", Some("beads-integration"), Some("beads-integration")),
                item("sc-58", None, None),
                item("sc-36", None, None),
                item("sc-18", None, None),
            ],
            ..Default::default()
        };
        let rail = RailState { blocked: CollapsedLaneState::Pinned, done: CollapsedLaneState::Tab };
        let out = layout(
            A2Input {
                snapshot: &snapshot,
                rail,
                board_width: 1200.0,
                board_height: BEADS_BOARD_HEIGHT,
                text_scale: 1.0,
                heads: HEADS,
            },
            LaneScroll::default(),
        );

        assert!(
            out.blocked.epic.is_none(),
            "not every row shares an epic, so the lane does not hoist one"
        );
        assert_eq!(out.blocked.rows[0].epic.as_deref(), Some("beads-integration"));
        assert!(out.blocked.rows[1..].iter().all(|row| row.epic.is_none()));
    }

    // ---- overflow cue: only whole rows show, `⌄` marks the rest ---------

    #[test]
    fn overflow_marks_a_lane_holding_more_than_the_visible_rows() {
        let snapshot = backlog_of(5);
        let out = layout(backlog_input(&snapshot), LaneScroll::default());

        assert_eq!(out.visible_rows, 3);
        assert_eq!(out.backlog.rows.len(), 5, "three whole rows plus the window's own bleed");
        assert!(!out.backlog.cut.above, "an unscrolled lane rests on its own first row");
        assert!(close(out.backlog.row_offset, 0.0));
        assert!(out.backlog.overflow, "5 items over 3 visible rows must raise the overflow cue");
        assert!(out.backlog.void.is_none(), "a nonempty lane never carries void copy");
    }

    // ---- lane scroll: a bounded window over the rows, never all of them ---

    fn backlog_of(items: usize) -> BeadsBoardSnapshot {
        BeadsBoardSnapshot {
            backlog_total: u32::try_from(items).unwrap(),
            backlog: (0..items).map(|n| item(&format!("sc-{n}"), None, None)).collect(),
            ..Default::default()
        }
    }

    fn backlog_input(snapshot: &BeadsBoardSnapshot) -> A2Input<'_> {
        A2Input {
            snapshot,
            rail: all_tabs(),
            board_width: 1200.0,
            board_height: BEADS_BOARD_HEIGHT,
            text_scale: 1.0,
            heads: HEADS,
        }
    }

    fn backlog_at(snapshot: &BeadsBoardSnapshot, offset: f32) -> QueueLane<'_> {
        layout(backlog_input(snapshot), LaneScroll { backlog: offset, ..Default::default() })
            .backlog
    }

    /// `scribe-jfob` filed unvirtualised 200-row lanes as a perf bug, and
    /// giving lanes a scroll axis is exactly what could reintroduce them: the
    /// window stays bounded at every offset, at both ends, and at every text
    /// scale, however many rows the queue holds.
    #[test]
    fn a_scrolled_lane_windows_its_rows_and_never_builds_the_whole_queue() {
        let snapshot = backlog_of(200);
        let span = lane_scroll_span(backlog_input(&snapshot), BeadsIssueQueue::Backlog);
        assert!(close(span, ROW_H * (200.0 - 3.0)));

        let mut offset = 0.0_f32;
        while offset <= span + ROW_H {
            let lane = backlog_at(&snapshot, offset);
            assert!(
                lane.rows.len() <= 3 + WINDOW_BLEED,
                "offset {offset} built {} rows for a three-row body",
                lane.rows.len()
            );
            let clamped = offset.min(span);
            assert!((0.0..ROW_H).contains(&lane.row_offset), "offset {offset} left a whole row");
            // The window starts at the row the body's top edge cuts, so the
            // first painted row plus its own sub-row remainder is the offset.
            let first: usize = lane.rows[0].item.id.trim_start_matches("sc-").parse().unwrap();
            assert!(close(count_to_f32(first) * ROW_H + lane.row_offset, clamped));
            offset += 7.0;
        }
    }

    #[test]
    fn a_lane_at_either_end_reports_only_the_edge_it_is_clipped_on() {
        let snapshot = backlog_of(5);
        let span = lane_scroll_span(backlog_input(&snapshot), BeadsIssueQueue::Backlog);

        let home = backlog_at(&snapshot, 0.0);
        assert!(!home.cut.above, "nothing is cut above an unscrolled lane");
        assert!(home.overflow, "two rows still sit below the body");
        assert!(!home.cut.below, "at rest the bottom edge lands on a row boundary");

        let end = backlog_at(&snapshot, span);
        assert!(!end.overflow, "a lane at its end points the `⌄` cue at nothing");
        assert!(!end.cut.above, "the end lands on a row boundary, so nothing is cut above");
        assert!(!end.cut.below);
        assert_eq!(end.rows.last().unwrap().item.id, "sc-4", "the last row rests on the floor");

        let between = backlog_at(&snapshot, ROW_H * 0.5);
        assert!(between.cut.above && between.cut.below, "mid-row scroll cuts both edges");

        // A short lane has no axis at all, and an out-of-range offset from a
        // queue that shrank under the pointer clamps rather than paints past
        // its own rows.
        let short = backlog_of(2);
        assert!(close(lane_scroll_span(backlog_input(&short), BeadsIssueQueue::Backlog), 0.0));
        let clamped = backlog_at(&short, 4000.0);
        assert!(!clamped.cut.above);
        assert!(!clamped.overflow);
        assert_eq!(clamped.rows.len(), 2);
        assert!(close(backlog_at(&snapshot, f32::NAN).row_offset, 0.0));
    }

    /// Only rows wholly inside the body take Tab stops, and only an edge that
    /// actually cuts a row fades: the bleed rows a window carries for
    /// pixel-smooth scroll are neither focusable nor unfaded partial rows.
    // @lat: [[test#Test Harness#GPUI Client Headless Suites#Beads lane scroll#Whole rows own Tab order and fades]]
    #[test]
    fn only_whole_rows_are_tab_stops_and_only_cut_edges_fade() {
        let snapshot = backlog_of(5);
        let span = lane_scroll_span(backlog_input(&snapshot), BeadsIssueQueue::Backlog);

        let home = backlog_at(&snapshot, 0.0);
        assert_eq!(home.rows.len(), 5, "three visible rows plus two bleed rows");
        assert_eq!(home.whole_rows, 0..3, "the bleed rows below the body take no Tab stop");

        let between = backlog_at(&snapshot, ROW_H * 0.4);
        assert_eq!(between.whole_rows, 1..3, "both cut rows leave the Tab order");

        let end = backlog_at(&snapshot, span);
        assert_eq!(end.whole_rows, 0..3);
        assert_eq!(end.rows[0].item.id, "sc-2", "the whole range starts at the window's own top");

        // Accumulated wheel error either side of a row boundary still paints
        // flush: nothing is cut and every visible row stays whole.
        for drift in [ROW_H - 0.003, ROW_H + 0.003] {
            let lane = backlog_at(&snapshot, drift);
            assert!(!lane.cut.above && !lane.cut.below, "drift {drift} cut a row");
            assert_eq!(lane.whole_rows.len(), 3, "drift {drift} lost a whole row");
        }

        // At text scale 1.6 a default board shows one whole row; resting on
        // it must not fade it, though the cue still points at the rest.
        let scaled =
            layout(A2Input { text_scale: 1.6, ..backlog_input(&snapshot) }, LaneScroll::default());
        assert_eq!(scaled.visible_rows, 1);
        assert_eq!(scaled.backlog.whole_rows, 0..1);
        assert!(scaled.backlog.overflow && !scaled.backlog.cut.below);

        // A lane shorter than its body has every row whole and nothing cut.
        let short = backlog_of(2);
        let short_lane = backlog_at(&short, 0.0);
        assert_eq!(short_lane.whole_rows, 0..2);
        assert!(!short_lane.cut.above && !short_lane.cut.below);
    }

    // ---- row count: whole rows only, never a partial final row -----------

    #[test]
    fn three_whole_rows_at_default_height_and_scale_one() {
        assert_eq!(visible_row_count(BEADS_BOARD_HEIGHT, 1.0), 3);
    }

    #[test]
    fn row_scale_0_8_1_0_1_6_recompute_row_count_without_changing_board_height() {
        let at_0_8 = visible_row_count(BEADS_BOARD_HEIGHT, 0.8);
        let at_1_0 = visible_row_count(BEADS_BOARD_HEIGHT, 1.0);
        let at_1_6 = visible_row_count(BEADS_BOARD_HEIGHT, 1.6);
        // Bigger text never buys more rows out of the same fixed strip.
        assert!(at_0_8 >= at_1_0);
        assert!(at_1_0 >= at_1_6);
        assert_eq!(at_1_0, 3);
    }

    #[test]
    fn max_scale_resize_floor_keeps_one_whole_row_at_every_supported_scale() {
        let floor = VERTICAL_CHROME + ROW_H * 1.6;
        for scale in [0.8_f32, 1.0, 1.6] {
            assert!(visible_row_count(floor, scale) >= 1, "scale {scale} lost its readable row");
            let rows = visible_row_count(floor, scale);
            assert!(
                count_to_f32(rows) * ROW_H * scale <= floor - VERTICAL_CHROME + 0.01,
                "scale {scale} exposed a partial row"
            );
        }
    }

    #[test]
    fn no_partial_final_row_across_a_height_sweep() {
        let mut height = 0.0_f32;
        while height <= 600.0 {
            for scale in [0.8_f32, 1.0, 1.3, 1.6] {
                let rows = visible_row_count(height, scale);
                let row_h = ROW_H * scale;
                let available = (height - VERTICAL_CHROME).max(0.0);
                assert!(
                    count_to_f32(rows) * row_h <= available + 0.01,
                    "rows={rows} must fit inside available={available} at height={height} scale={scale}"
                );
                assert!(
                    count_to_f32(rows + 1) * row_h > available + 0.01,
                    "one more row must not also fit, or this is not the largest whole count"
                );
            }
            height += 7.0;
        }
    }

    // ---- narrow regions: never negative, never overflowing the board -----

    #[test]
    fn rail_widths_never_go_negative_or_overflow_a_narrow_to_wide_matrix() {
        let occupancies = [
            snapshot_with(0, 0, 0, 0, 0),
            snapshot_with(0, 0, 3, 4, 1),
            snapshot_with(5, 5, 5, 0, 0),
            snapshot_with(1, 0, 1, 4, 559),
        ];
        let rails = [
            all_tabs(),
            RailState { blocked: CollapsedLaneState::Pinned, done: CollapsedLaneState::Tab },
            RailState { blocked: CollapsedLaneState::Tab, done: CollapsedLaneState::Pinned },
            RailState { blocked: CollapsedLaneState::Open, done: CollapsedLaneState::Tab },
        ];

        let mut width = MIN_BOARD_W;
        while width <= 2000.0 {
            assert_rail_widths_fit_every_scale_and_state(&occupancies, &rails, width);
            width += 41.0;
        }
    }

    /// One board width, swept across every text scale, occupancy, and rail
    /// state combination.
    fn assert_rail_widths_fit_every_scale_and_state(
        occupancies: &[BeadsBoardSnapshot],
        rails: &[RailState],
        width: f32,
    ) {
        for scale in [0.8_f32, 1.0, 1.6] {
            for (snapshot, rail) in
                occupancies.iter().flat_map(|s| rails.iter().map(move |r| (s, *r)))
            {
                assert_rail_widths_fit(snapshot, rail, width, scale);
            }
        }
    }

    /// One matrix cell at or above the all-state narrow floor: every track is
    /// non-negative and the five tracks stay inside the board with no
    /// scrollbar.
    fn assert_rail_widths_fit(
        snapshot: &BeadsBoardSnapshot,
        rail: RailState,
        width: f32,
        scale: f32,
    ) {
        let w = rail_widths(snapshot, rail, width, (HEADS, scale));
        for value in [w.backlog, w.ready, w.in_progress, w.blocked, w.done] {
            assert!(value.is_finite() && value >= 0.0, "negative/NaN width at board_width={width}");
        }

        let reserved = w.backlog
            + w.ready
            + w.in_progress
            + w.blocked
            + w.done
            + RAIL_GAPS
            + LANES_PADDING_LEFT
            + LANES_PADDING_RIGHT;
        assert!(
            reserved <= width + 0.5,
            "scrollbar risk: reserved={reserved} exceeds board_width={width}"
        );
    }

    #[test]
    fn the_all_state_narrow_floor_keeps_the_drawer_clear_of_text_controls() {
        assert!(close(MIN_BOARD_W, 592.0));
        let drawer_left = MIN_BOARD_W - DRAWER_RIGHT - DRAWER_W;
        assert!(close(drawer_left, LANES_PADDING_LEFT));
    }

    #[test]
    fn a_starved_pin_auto_collapses_without_mutating_its_preference() {
        let snapshot = snapshot_with(12, 4, 5, 4, 559);
        let requested =
            RailState { blocked: CollapsedLaneState::Pinned, done: CollapsedLaneState::Tab };
        let narrow = layout(
            A2Input {
                snapshot: &snapshot,
                rail: requested,
                board_width: MIN_BOARD_W,
                board_height: BEADS_BOARD_HEIGHT,
                text_scale: 1.6,
                heads: HEADS,
            },
            LaneScroll::default(),
        );
        assert_eq!(narrow.rail.blocked, CollapsedLaneState::Tab);
        assert_eq!(narrow.rail.done, CollapsedLaneState::Tab);
        assert_eq!(requested.blocked, CollapsedLaneState::Pinned, "the preference is input state");

        let restored = layout(
            A2Input {
                snapshot: &snapshot,
                rail: requested,
                board_width: 1200.0,
                board_height: BEADS_BOARD_HEIGHT,
                text_scale: 1.6,
                heads: HEADS,
            },
            LaneScroll::default(),
        );
        assert_eq!(restored.rail, requested, "widening restores the persisted pin");

        // Half a default window at text scale 1.0: every head still fits, but
        // the rows under it do not.
        let half = A2Input {
            snapshot: &snapshot,
            rail: requested,
            board_width: 484.0,
            board_height: BEADS_BOARD_HEIGHT,
            text_scale: 1.0,
            heads: HEADS,
        };
        assert_eq!(layout(half, LaneScroll::default()).rail, all_tabs());
        let floor = A2Input { board_width: MIN_BOARD_W, ..half };
        assert_eq!(layout(floor, LaneScroll::default()).rail, requested);
    }

    #[test]
    fn every_named_a2_state_stays_inside_the_extreme_layout_matrix() {
        let empty = snapshot_with(0, 0, 0, 0, 0);
        let sparse = snapshot_with(0, 0, 2, 4, 559);
        let busy = snapshot_with(12, 4, 5, 4, 559);
        let states = [
            ("collapsed empty", &empty, all_tabs()),
            ("collapsed sparse", &sparse, all_tabs()),
            (
                "drawer",
                &sparse,
                RailState { blocked: CollapsedLaneState::Open, done: CollapsedLaneState::Tab },
            ),
            (
                "pinned busy",
                &busy,
                RailState { blocked: CollapsedLaneState::Pinned, done: CollapsedLaneState::Tab },
            ),
            ("drag geometry", &busy, all_tabs()),
        ];
        let heights = [VERTICAL_CHROME + ROW_H * 1.6, 600.0];
        let extremes: Vec<_> = [MIN_BOARD_W, 1200.0]
            .into_iter()
            .flat_map(|width| {
                heights.into_iter().flat_map(move |height| {
                    [0.8_f32, 1.0, 1.6].into_iter().map(move |scale| (width, height, scale))
                })
            })
            .collect();

        for (name, snapshot, rail) in states {
            for &(width, height, scale) in &extremes {
                let out = layout(
                    A2Input {
                        snapshot,
                        rail,
                        board_width: width,
                        board_height: height,
                        text_scale: scale,
                        heads: HEADS,
                    },
                    LaneScroll::default(),
                );
                assert_rail_widths_fit(snapshot, rail, width, scale);
                assert!(out.visible_rows >= 1, "{name} lost every row at {height}x{scale}");
                assert!(
                    [&out.backlog, &out.ready, &out.in_progress, &out.blocked, &out.done]
                        .into_iter()
                        .all(|lane| lane.rows.len() <= out.visible_rows + WINDOW_BLEED),
                    "{name} built more rows than its own window"
                );
            }
        }
    }

    // ---- drag hit testing: the same tracks the renderer paints -----------

    fn hit_input(snapshot: &BeadsBoardSnapshot, rail: RailState) -> A2Input<'_> {
        A2Input {
            snapshot,
            rail,
            board_width: 1200.0,
            board_height: BEADS_BOARD_HEIGHT,
            text_scale: 1.0,
            heads: HEADS,
        }
    }

    /// Every track's own midpoint must hit its own queue, walking the rail
    /// left to right exactly as the renderer lays it out.
    fn assert_every_track_midpoint_hits_itself(snapshot: &BeadsBoardSnapshot, rail: RailState) {
        let widths = rail_widths(snapshot, rail, 1200.0, (HEADS, 1.0));
        let mut left = LANES_PADDING_LEFT;
        for (queue, width) in widths.tracks() {
            assert_eq!(
                queue_at(hit_input(snapshot, rail), left + width / 2.0, 100.0),
                Some(queue),
                "{queue:?} track at {left}+{width} did not hit itself"
            );
            left += width + TRACK_GAP;
        }
    }

    #[test]
    fn every_track_hits_its_own_queue_in_every_rail_state() {
        let snapshot = snapshot_with(12, 4, 5, 4, 559);
        for rail in [
            all_tabs(),
            RailState { blocked: CollapsedLaneState::Pinned, done: CollapsedLaneState::Tab },
            RailState { blocked: CollapsedLaneState::Tab, done: CollapsedLaneState::Pinned },
        ] {
            assert_every_track_midpoint_hits_itself(&snapshot, rail);
        }
        // The sparse real state moves every boundary again: an empty lane
        // keeps only its header width, so a fixed five-equal-lanes split would
        // put In progress where Ready actually is.
        assert_every_track_midpoint_hits_itself(&snapshot_with(0, 0, 2, 4, 559), all_tabs());
    }

    #[test]
    fn the_collapsed_done_tab_is_hit_at_its_own_thirty_six_pixels() {
        let snapshot = snapshot_with(12, 4, 5, 4, 559);
        let right_edge = 1200.0 - LANES_PADDING_RIGHT;
        assert_eq!(
            queue_at(hit_input(&snapshot, all_tabs()), right_edge - TAB_W / 2.0, 100.0),
            Some(BeadsIssueQueue::Done)
        );
        assert_eq!(
            queue_at(hit_input(&snapshot, all_tabs()), right_edge - TAB_W - TRACK_GAP / 2.0, 100.0),
            None,
            "the gap between the two tabs belongs to neither"
        );
    }

    #[test]
    fn an_open_drawer_owns_the_lanes_it_covers() {
        let snapshot = snapshot_with(12, 4, 5, 4, 559);
        let rail = RailState { blocked: CollapsedLaneState::Tab, done: CollapsedLaneState::Open };
        let inside_x = 1200.0 - DRAWER_RIGHT - DRAWER_W / 2.0;

        assert_eq!(
            queue_at(hit_input(&snapshot, rail), inside_x, DRAWER_TOP + 1.0),
            Some(BeadsIssueQueue::Done),
            "a point inside the drawer targets the queue it previews"
        );
        // The drawer stops short of the strip's own floor, so the track it
        // covers gets the pointer back there.
        assert_eq!(
            queue_at(hit_input(&snapshot, rail), inside_x, BEADS_BOARD_HEIGHT - 1.0),
            Some(BeadsIssueQueue::InProgress)
        );
        assert_eq!(
            queue_at(hit_input(&snapshot, all_tabs()), inside_x, DRAWER_TOP + 1.0),
            Some(BeadsIssueQueue::InProgress),
            "a closed drawer never claims the pointer"
        );
    }

    #[test]
    fn the_gutter_padding_and_everything_outside_the_board_hit_nothing() {
        let snapshot = snapshot_with(12, 4, 5, 4, 559);
        let input = hit_input(&snapshot, all_tabs());
        for (x, y, what) in [
            (LANES_PADDING_LEFT - 1.0, 100.0, "the left control gutter"),
            (1200.0 - LANES_PADDING_RIGHT + 1.0, 100.0, "the right padding"),
            (-1.0, 100.0, "left of the board"),
            (1200.0, 100.0, "right of the board"),
            (600.0, -1.0, "above the board"),
            (600.0, BEADS_BOARD_HEIGHT, "below the board"),
        ] {
            assert_eq!(queue_at(input, x, y), None, "{what} must not name a queue");
        }
        // A track is hit over the strip's whole height, headband included.
        assert_eq!(queue_at(input, LANES_PADDING_LEFT + 1.0, 0.0), Some(BeadsIssueQueue::Backlog));
    }

    // ---- age formatting ----------------------------------------------------

    #[test]
    fn civil_dates_match_well_known_epoch_seconds() {
        assert_eq!(days_from_civil(1970, 1, 1) * 86_400, 0);
        assert_eq!(days_from_civil(2000, 1, 1) * 86_400, 946_684_800);
        assert_eq!(days_from_civil(2024, 1, 1) * 86_400, 1_704_067_200);
    }

    #[test]
    fn compact_relative_age_formats_known_offsets() {
        // now = 2027-01-15T12:00:00Z
        let now = days_from_civil(2027, 1, 15) * 86_400 + 12 * 3600;
        assert_eq!(compact_relative_age("2027-01-15T11:59:30Z", now).as_deref(), Some("0m"));
        assert_eq!(compact_relative_age("2027-01-15T10:00:00Z", now).as_deref(), Some("2h"));
        assert_eq!(compact_relative_age("2027-01-13T12:00:00Z", now).as_deref(), Some("2d"));
        assert_eq!(
            compact_relative_age("2027-01-15T12:00:01Z", now).as_deref(),
            Some("0m"),
            "clock skew clamps to zero"
        );
    }

    #[test]
    fn compact_relative_age_normalizes_numeric_utc_offsets() {
        // now = 2027-01-15T12:00:00Z
        let now = days_from_civil(2027, 1, 15) * 86_400 + 12 * 3600;
        assert_eq!(compact_relative_age("2027-01-15T12:00:00+02:00", now).as_deref(), Some("2h"));
        assert_eq!(compact_relative_age("2027-01-15T10:00:00-02:00", now).as_deref(), Some("0m"));
        assert_eq!(
            compact_relative_age("2027-01-15T11:30:00.999+00:30", now).as_deref(),
            Some("1h")
        );
    }

    #[test]
    fn compact_relative_age_rejects_malformed_or_empty_timestamps() {
        assert_eq!(compact_relative_age("", 0), None);
        assert_eq!(compact_relative_age("not-an-iso-timestamp", 0), None);
        assert_eq!(compact_relative_age("2027-01-15T12:00:00+24:00", 0), None);
        assert_eq!(compact_relative_age("2027-01-15T12:00:00+02:60", 0), None);
    }

    // ---- manifest consistency: consume the generated contract -------------

    mod manifest {
        use std::collections::{BTreeMap, BTreeSet};

        use serde::Deserialize;
        use serde_json::Value;

        use super::*;

        const MANIFEST_JSON: &str = include_str!("../../../.impeccable/mocks/a2a3-contract.json");

        #[derive(Deserialize)]
        struct Manifest {
            geometry: Sections,
            typography: Sections,
        }

        /// One manifest block's A2 and A3 halves, keyed as the generator
        /// wrote them. Read as open maps rather than into a struct with one
        /// field per key, so the key set itself can be checked: a struct
        /// would silently ignore a key the generator adds.
        #[derive(Deserialize)]
        struct Sections {
            a2: BTreeMap<String, Value>,
            a3: BTreeMap<String, Value>,
        }

        /// Every numeric `geometry.a2` key and the constant that restates it.
        const A2_GEOMETRY: &[(&str, f32)] = &[
            ("strip_h", BEADS_BOARD_HEIGHT),
            ("lanes_padding_top", LANES_PADDING_TOP),
            ("lanes_padding_right", LANES_PADDING_RIGHT),
            ("lanes_padding_bottom", LANES_PADDING_BOTTOM),
            ("lanes_padding_left", LANES_PADDING_LEFT),
            ("track_gap", TRACK_GAP),
            ("headband_h", HEADBAND_H),
            ("head_h", HEAD_H),
            ("seam_h", SEAM_H),
            ("row_h", ROW_H),
            ("row_title_h", ROW_TITLE_H),
            ("row_sub_h", ROW_SUB_H),
            ("row_interline_gap", ROW_INTERLINE_GAP),
            ("row_priority_w", ROW_PRIORITY_W),
            ("row_priority_gap", ROW_PRIORITY_GAP),
            ("tab_w", TAB_W),
            ("tab_spine_line_h", TAB_SPINE_LINE_H),
            ("pinned_lane_share", PINNED_LANE_SHARE),
            ("epic_separation_min", EPIC_SEPARATION_MIN),
            ("floor_h", FLOOR_H),
            ("drawer_top", DRAWER_TOP),
            ("drawer_bottom", DRAWER_BOTTOM),
            ("drawer_right", DRAWER_RIGHT),
            ("drawer_w", DRAWER_W),
            ("drawer_pad_h", DRAWER_PAD_H),
            ("drawer_border_w", DRAWER_BORDER_W),
            ("drawer_radius", DRAWER_RADIUS),
            ("ghost_w", GHOST_W),
            ("ghost_h", GHOST_H),
            ("ghost_pad_left", GHOST_PAD_LEFT),
            ("ghost_pad_right", GHOST_PAD_RIGHT),
            ("ghost_radius", GHOST_RADIUS),
            ("drag_source_opacity", DRAG_SOURCE_OPACITY),
            ("zoom_left", ZOOM_LEFT),
            ("zoom_top", ZOOM_TOP),
            ("zoom_glyph_w", ZOOM_GLYPH_W),
            ("zoom_glyph_h", ZOOM_GLYPH_H),
            ("zoom_gap", ZOOM_GAP),
            ("chev_size", CHEV_SIZE),
            ("chev_right", CHEV_RIGHT),
            ("chev_bottom", CHEV_BOTTOM),
            ("floor_grip_w", FLOOR_GRIP_W),
            ("floor_grip_h", FLOOR_GRIP_H),
            ("floor_grip_top", FLOOR_GRIP_TOP),
        ];

        /// `geometry.a2` keys with no constant of their own, and why.
        const A2_GEOMETRY_UNMIRRORED: &[(&str, &str)] = &[
            ("body_rows", "a count, checked against visible_row_count below"),
            ("body_h", "derived: row_h * body_rows, checked below"),
            ("lane_epic_margin_left", "a CSS keyword, which flex layout expresses directly"),
            ("qcount_margin_left", "a CSS keyword, which flex layout expresses directly"),
            ("sub_columns", "a CSS grid template, which flex layout expresses directly"),
        ];

        /// Every numeric `geometry.a3` key and the constant that restates it.
        /// The strip height and floor are the A2 strip's own: Flow paints
        /// inside the same board.
        const A3_GEOMETRY: &[(&str, f32)] = &[
            ("strip_h", BEADS_BOARD_HEIGHT),
            ("floor_h", FLOOR_H),
            ("floor_grip_w", FLOOR_GRIP_W),
            ("floor_grip_h", FLOOR_GRIP_H),
            ("floor_grip_top", FLOOR_GRIP_TOP),
            ("band_h", FLOW_BAND_HEIGHT),
            ("ruler_h", FLOW_RULER_HEIGHT),
            ("graph_h", FLOW_GRAPH_HEIGHT),
            ("graph_top", FLOW_GRAPH_TOP),
            ("hbar_top", FLOW_HBAR_TOP),
            ("hbar_h", FLOW_HBAR_HEIGHT),
            ("progress_w", FLOW_PROGRESS_WIDTH),
            ("progress_h", FLOW_PROGRESS_HEIGHT),
            ("fade_w", FLOW_FADE_WIDTH),
            ("chip_offset_x", FLOW_CHIP_OFFSET_X),
            ("chip_gap_y", FLOW_CHIP_GAP_Y),
            ("node_w", FLOW_NODE_WIDTH),
            ("node_h", FLOW_NODE_HEIGHT),
            ("gutter", FLOW_NODE_GUTTER),
            ("row_gap", FLOW_NODE_ROW_GAP),
            ("left_pad", FLOW_NODE_LEFT_PAD),
            ("node_pad_h", FLOW_NODE_PAD_H),
            ("node_gap", FLOW_NODE_GAP),
            ("dot_size", FLOW_DOT_SIZE),
            ("chip_pad_v", FLOW_CHIP_PAD_V),
            ("chip_pad_h", FLOW_CHIP_PAD_H),
            ("chip_radius", FLOW_CHIP_RADIUS),
            ("band_pad_left", FLOW_BAND_PAD_LEFT),
            ("band_gap", FLOW_BAND_GAP),
        ];

        /// `geometry.a3` keys with no constant of their own, and why.
        const A3_GEOMETRY_UNMIRRORED: &[(&str, &str)] = &[
            ("gap", "implied by the strip budget, checked below"),
            ("rank_pitch", "derived: node_w + gutter, checked below"),
            ("row_pitch", "derived: node_h + row_gap, checked below"),
            ("row_capacity", "a per-scale table the Flow layout's own tests pin"),
            ("viewport_w", "the mock's own canvas width, not a board dimension"),
            (
                "band_pad_right",
                "NOT honoured: the band pads both sides with band_pad_left (14, the mock says 10)",
            ),
        ];

        /// Each `typography.a2` role's font size and the constant paint uses.
        const A2_TYPE_SIZES: &[(&str, f32)] = &[
            ("qname", QNAME_SIZE),
            ("qcount", QCOUNT_SIZE),
            ("row_title", ROW_TITLE_SIZE),
            ("row_pri", ROW_PRIORITY_SIZE),
            ("row_id", ROW_ID_SIZE),
            ("row_age", ROW_AGE_SIZE),
            ("row_epic", EPIC_SIZE),
            ("tab_count", TAB_COUNT_SIZE),
            ("tab_spine", TAB_SPINE_SIZE),
            ("zoom_glyph", ZOOM_GLYPH_SIZE),
        ];

        /// Each `typography.a3` role's font size and the constant paint uses.
        const A3_TYPE_SIZES: &[(&str, f32)] = &[
            ("back", FLOW_BACK_SIZE),
            ("modes", FLOW_MODES_SIZE),
            ("epic", FLOW_EPIC_SIZE),
            ("epic_chevron", FLOW_EPIC_CHEVRON_SIZE),
            ("tally", FLOW_TALLY_SIZE),
            ("rank_label", FLOW_RANK_LABEL_SIZE),
            ("chip", FLOW_CHIP_SIZE),
            ("node_pri", FLOW_NODE_PRIORITY_SIZE),
            ("node_id", FLOW_NODE_ID_SIZE),
            ("node_title", FLOW_NODE_TITLE_SIZE),
        ];

        fn manifest() -> Manifest {
            serde_json::from_str(MANIFEST_JSON).expect("valid a2a3-contract.json")
        }

        /// A manifest value as a number. Compared in `f64`, the width JSON
        /// numbers parse to, against the constant widened from `f32`: every
        /// contract value is a short decimal, so a tight epsilon absorbs the
        /// widening and is as strict as equality in practice.
        fn number(label: &str, value: Option<&Value>) -> f64 {
            value
                .and_then(Value::as_f64)
                .unwrap_or_else(|| panic!("{label}: the manifest has no number here"))
        }

        fn assert_matches(label: &str, manifest_value: f64, constant: f32) {
            assert!(
                (manifest_value - f64::from(constant)).abs() < 1e-6,
                "{label}: manifest={manifest_value} constant={constant}"
            );
        }

        /// Assert each mirrored key against its constant, and that mirrored
        /// plus unmirrored names exactly the keys the manifest block has.
        fn assert_block(
            label: &str,
            block: &BTreeMap<String, Value>,
            mirrored: &[(&str, f32)],
            unmirrored: &[(&str, &str)],
        ) {
            for (key, constant) in mirrored {
                let name = format!("{label}.{key}");
                assert_matches(&name, number(&name, block.get(*key)), *constant);
            }
            let accounted: BTreeSet<&str> = mirrored
                .iter()
                .map(|(key, _)| *key)
                .chain(unmirrored.iter().map(|(key, _)| *key))
                .collect();
            let present: BTreeSet<&str> = block.keys().map(String::as_str).collect();
            assert_eq!(
                accounted, present,
                "{label}: every manifest key needs a constant or a stated reason it has none"
            );
            assert_eq!(
                accounted.len(),
                mirrored.len() + unmirrored.len(),
                "{label}: a key is listed twice"
            );
        }

        /// Assert each role's `font_size` against its constant, and that the
        /// table names exactly the roles the manifest block has.
        fn assert_type_sizes(label: &str, block: &BTreeMap<String, Value>, sizes: &[(&str, f32)]) {
            for (role, constant) in sizes {
                let name = format!("{label}.{role}.font_size");
                let size = block.get(*role).and_then(|metrics| metrics.get("font_size"));
                assert_matches(&name, number(&name, size), *constant);
            }
            let listed: BTreeSet<&str> = sizes.iter().map(|(role, _)| *role).collect();
            let present: BTreeSet<&str> = block.keys().map(String::as_str).collect();
            assert_eq!(listed, present, "{label}: every typography role needs a size constant");
        }

        #[test]
        fn constants_match_the_generated_contract() {
            let geometry = manifest().geometry;
            assert_block("a2", &geometry.a2, A2_GEOMETRY, A2_GEOMETRY_UNMIRRORED);
            assert_block("a3", &geometry.a3, A3_GEOMETRY, A3_GEOMETRY_UNMIRRORED);
        }

        #[test]
        fn type_sizes_match_the_generated_contract() {
            let typography = manifest().typography;
            assert_type_sizes("typography.a2", &typography.a2, A2_TYPE_SIZES);
            assert_type_sizes("typography.a3", &typography.a3, A3_TYPE_SIZES);
        }

        /// The keys with no constant of their own that Rust still depends on:
        /// each is a sum or product of constants above, so it is checked as
        /// one rather than restated.
        #[test]
        fn derived_contract_values_follow_from_the_constants() {
            let geometry = manifest().geometry;
            let a2 = |key: &str| number(key, geometry.a2.get(key));
            let a3 = |key: &str| number(key, geometry.a3.get(key));

            assert_matches("a2.body_h", a2("body_h"), ROW_H * 3.0);
            assert_matches("a2.body_rows", a2("body_rows"), 3.0);
            assert_eq!(
                visible_row_count(BEADS_BOARD_HEIGHT, 1.0),
                3,
                "visible_row_count's fixed-chrome/scaled-row split must reproduce the contract's default row count"
            );
            assert_matches("a3.rank_pitch", a3("rank_pitch"), FLOW_NODE_WIDTH + FLOW_NODE_GUTTER);
            assert_matches("a3.row_pitch", a3("row_pitch"), FLOW_NODE_HEIGHT + FLOW_NODE_ROW_GAP);
            assert_matches(
                "a3 strip budget",
                a3("gap"),
                BEADS_BOARD_HEIGHT - FLOW_HBAR_TOP - FLOW_HBAR_HEIGHT - FLOOR_H,
            );
        }
    }
}
