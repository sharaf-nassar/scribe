//! Display-only terminal state adapted from Zed's terminal model.
//!
//! The state owns no PTY. It receives bytes from Scribe IPC, advances Zed's
//! Alacritty fork, and exposes a render-ready grid snapshot to GPUI.
//!
//! It is also the shell's single seam onto the ported terminal-navigation
//! modules, because they all need the live `Term` this type owns: the viewport
//! is scrolled here ([`DisplayOnlyTerminal::scroll`]), vi / copy mode is
//! toggled and driven here through [`scribe_client::vi_mode`], the
//! split-scroll pin is folded into the snapshot through
//! [`scribe_client::split_scroll`], a click resolves its
//! [`scribe_client::smart_selection`] candidates here, and an OSC 133 mark
//! reads its anchor row — and a mark-relative jump lands on one — through the
//! absolute-row helpers this type exposes.
//!
//! A window shows one grid per pane, so [`PaneGrids`] keys a [`PaneGrid`] per
//! session: the coalescing drain already carries a `SessionId` with every
//! batch, and the paint path asks for the pane belonging to the session each
//! pane is showing.
//!
//! Each [`PaneGrid`] is split in two halves with opposite locking needs.
//! [`PaneStream`] — the sync-frame queue and the grid it feeds — is held for as
//! long as a VTE parse takes, which under a firehose is longer than a frame.
//! [`PaneFrame`] is the projection the renderer reads, republished out of the
//! stream after every change, so a paint never queues behind a parse and one
//! pane's firehose never stalls another's.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use scribe_common::ids::SessionId;
use scribe_common::terminal_images::{
    TerminalGridEffect, TerminalImageLiveMessage, TerminalImageReplayMessage,
};

pub use alacritty_terminal_gpui::grid::Scroll;
pub use alacritty_terminal_gpui::term::cell::Flags;
use alacritty_terminal_gpui::{
    event::VoidListener,
    grid::Dimensions as _,
    index::{Column, Line},
    term::{Config, Osc52, Term, TermDamage, TermMode},
};
use scribe_client::input::{KittyFlags, TerminalMode as KeyboardMode};
use scribe_client::mouse_reporting::{MotionReporting, MouseModes, MouseReportMode};
use scribe_client::scrollbar::ScrollMetrics;
use scribe_client::selection::{
    SelectionMode, SelectionPoint, SelectionSpan, SelectionState, viewport_spans,
};
use scribe_client::smart_selection::{CompiledSmartSelection, SmartSelectionCandidate};
use scribe_client::split_scroll::{
    SplitScrollEligibility, align_pin_rows_to_logical_lines, compute_pin_rows,
    split_scroll_eligible,
};
use scribe_client::terminal_image_scene::{
    CommittedImageScene, LiveImageScene, LiveSceneApply, LiveSceneError,
    filter_terminal_image_placeholders,
};
use scribe_client::url_detect::{PaneUrlCache, SpanKind};
use scribe_client::vi_mode::{self, ViMotion};
use scribe_client::viewport::{LiveRows, ViewportMap};
use vte::ansi::{Color, CursorShape as TerminalCursorShape, Handler as _};

use crate::session_lifecycle::{Evictions, PromptAnchor};
use crate::sync_frames::{
    FeedOutputResult, OutputTarget, SyncFrameQueue, flush_before_rebuild,
    present_next_burst as present_queued_burst,
};

/// One rendered terminal cell: its character plus the raw SGR state the paint
/// path needs to colour and decorate it.
///
/// The colour fields stay in alacritty's own `Color` space rather than being
/// resolved here, so a live theme edit repaints existing content without
/// re-running the parser: [`crate::terminal_element::TerminalElement`] resolves
/// them when preparing a changed row or theme.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    /// The character in this cell (a blank cell holds a space).
    pub c: char,
    /// Raw foreground colour before bold-bright / INVERSE / DIM are applied.
    pub fg: Color,
    /// Raw background colour before INVERSE is applied.
    pub bg: Color,
    /// SGR attributes: BOLD, ITALIC, UNDERLINE, STRIKEOUT, INVERSE, DIM,
    /// HIDDEN, and the wide-char bookkeeping flags.
    pub flags: Flags,
    /// Up to three Kitty placeholder coordinate marks retained from Alacritty.
    pub zerowidth: [char; 3],
    /// Number of initialized entries in [`Self::zerowidth`].
    pub zerowidth_len: u8,
    /// Raw underline colour, which Kitty placeholders use as placement ID.
    pub underline_color: Option<Color>,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            c: ' ',
            fg: Color::Named(vte::ansi::NamedColor::Foreground),
            bg: Color::Named(vte::ansi::NamedColor::Background),
            flags: Flags::empty(),
            zerowidth: ['\0'; 3],
            zerowidth_len: 0,
            underline_color: None,
        }
    }
}

impl Cell {
    /// Combining marks retained for Kitty placeholder resolution.
    #[must_use]
    pub fn zerowidth(&self) -> &[char] {
        self.zerowidth.get(..usize::from(self.zerowidth_len)).unwrap_or(&self.zerowidth)
    }
}

/// A cell address inside a [`Content`] snapshot, in viewport coordinates.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ViewportPoint {
    /// Row index into [`Content::rows`].
    pub row: usize,
    /// Column index into the row.
    pub col: usize,
}

/// A viewport cell captured for asynchronous work.
///
/// The absolute row identifies the cell's grid line from the oldest surviving
/// scrollback line. Re-resolve this anchor through
/// [`DisplayOnlyTerminal::revalidate_anchor`] before applying an asynchronous
/// result, so changed content cannot receive an annotation for an old click.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ContentAnchor {
    /// Grid line counted from the oldest surviving scrollback line.
    pub abs_row: usize,
    /// Column within [`Self::abs_row`].
    pub col: usize,
    revision: u64,
}

/// Shape requested by the terminal application for the live shell cursor.
///
/// `Block` remains the default-config sentinel, matching the legacy renderer:
/// an explicit beam or underline from DECSCUSR wins, while a block uses the
/// user's `appearance.cursor_shape`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShellCursorShape {
    /// Use the configured block/beam/underline fallback.
    Block,
    /// Draw a vertical beam.
    Beam,
    /// Draw a rule at the bottom of the cell.
    Underline,
}

/// Shell cursor projected into the immutable viewport snapshot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ShellCursor {
    /// Cursor cell in viewport coordinates.
    pub point: ViewportPoint,
    /// Shape selected by the terminal application.
    pub shape: ShellCursorShape,
}

/// Where a pane's shell cursor sits, plus the viewport placement needed to
/// resolve an absolute scrollback row back onto the painted grid.
///
/// Read once per frame by the IME path: `abs_row`/`col` become the composition
/// anchor and the OS candidate window's spot, and the remaining fields are the
/// live half of
/// [`PreeditGeometry`](scribe_client::preedit::PreeditGeometry) the paint
/// pass completes with its own pixel metrics.
#[derive(Clone, Copy, Debug)]
pub struct CursorPlacement {
    /// The cursor's row counted from the oldest surviving scrollback line.
    pub abs_row: usize,
    /// The cursor's column.
    pub col: usize,
    /// Grid width in columns.
    pub columns: u16,
    /// The viewport rows that show the live screen: all of them at the live
    /// bottom, the split-scroll pin while it is up, and `None` while plain
    /// scrollback hides the live screen.
    pub live: Option<LiveSpan>,
}

/// A run of viewport rows that shows live lines, in the absolute-row space an
/// IME composition anchors in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveSpan {
    /// Viewport row of the first live row.
    pub first_row: usize,
    /// Absolute scrollback row that row shows.
    pub top_abs_row: usize,
    /// How many rows the run holds.
    pub rows: usize,
}

impl LiveSpan {
    /// Place `live` in absolute rows, given `history` rows of scrollback.
    ///
    /// On a nearly empty screen the pin can reach above the oldest line. Those
    /// leading rows show no line of their own, so the span starts below them.
    fn new(live: LiveRows, history: usize) -> Self {
        let above = usize::try_from(live.first_line.unsigned_abs()).unwrap_or(usize::MAX);
        if live.first_line >= 0 {
            let top_abs_row = history.saturating_add(above);
            return Self { first_row: live.first_row, top_abs_row, rows: live.rows };
        }
        let skipped = above.saturating_sub(history);
        Self {
            first_row: live.first_row.saturating_add(skipped),
            top_abs_row: history.saturating_sub(above),
            rows: live.rows.saturating_sub(skipped),
        }
    }

    /// The viewport row that shows absolute row `abs_row`, if this run does.
    #[must_use]
    pub fn row_of(&self, abs_row: usize) -> Option<usize> {
        let within = abs_row.checked_sub(self.top_abs_row)?;
        (within < self.rows).then(|| self.first_row + within)
    }
}

/// Immutable grid snapshot consumed by [`crate::terminal_element::TerminalElement`].
#[derive(Clone, Default)]
pub struct Content {
    /// Immutable visible rows. Identity survives unchanged cells across publications.
    /// Blank cells keep every row at terminal width.
    pub rows: Vec<Arc<Vec<Cell>>>,
    /// Rows the pane is scrolled above its live bottom.
    pub display_offset: usize,
    /// How many trailing rows of [`Self::rows`] show the *live* screen while
    /// the rows above them show scrollback — the split-scroll pin. `0` whenever
    /// split-scroll is inactive, which is the ordinary case.
    pub pin_rows: usize,
    /// The live grid line the first pinned row shows. Read only while
    /// [`Self::pin_rows`] is non-zero.
    pub first_pin_line: i32,
    /// Where the vi / copy-mode cursor sits in this snapshot, or `None` when vi
    /// mode is off or the cursor scrolled out of the painted viewport.
    pub vi_cursor: Option<ViewportPoint>,
    /// Focus-independent shell cursor state projected into the painted
    /// viewport. `None` while DECTCEM hides it, vi mode owns the keyboard
    /// cursor, or ordinary scrollback has moved the live cursor off-screen.
    pub shell_cursor: Option<ShellCursor>,
}

impl Content {
    /// Which grid line each row of this snapshot shows.
    #[must_use]
    pub fn viewport_map(&self) -> ViewportMap {
        ViewportMap::pinned(
            self.rows.len(),
            self.display_offset,
            self.pin_rows,
            self.first_pin_line,
        )
    }
}

/// Plain-text views of a snapshot. The paint path consumes cells directly, so
/// these exist for assertions that only care about what the grid says.
#[cfg(test)]
impl Content {
    /// The plain text of one visible row.
    pub fn row_text(&self, row: usize) -> String {
        self.rows
            .get(row)
            .map(|cells| cells.iter().map(|cell| cell.c).collect())
            .unwrap_or_default()
    }

    /// The whole viewport as newline-joined plain text.
    pub fn text(&self) -> String {
        (0..self.rows.len()).map(|row| self.row_text(row)).collect::<Vec<_>>().join("\n")
    }
}

#[derive(Clone, Copy)]
struct TerminalDimensions {
    columns: usize,
    lines: usize,
}

impl alacritty_terminal_gpui::grid::Dimensions for TerminalDimensions {
    fn total_lines(&self) -> usize {
        self.lines
    }

    fn screen_lines(&self) -> usize {
        self.lines
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

/// Alacritty terminal with Zed's display-only ownership model.
/// A link the pointer is over: what activating it opens, and where to draw it.
///
/// One value serves both consumers so the underline can never cover a
/// different span than the one a click would follow.
pub struct HoveredLink {
    /// Whether this is an explicit OSC 8 hyperlink, a heuristic URL, or a path.
    /// Each opens through a different route: OSC 8 through the scheme-allowlist
    /// gate, a URL through the allowlist directly, a path through the OS
    /// handler with the pane's CWD.
    pub kind: SpanKind,
    /// The URI or path text, verbatim.
    pub target: String,
    /// The viewport rows the span covers, one span per row. A wrapped or
    /// hard-break-joined link covers several, and a continuation row starts at
    /// its indent rather than column 0.
    pub rows: Vec<SelectionSpan>,
}

pub struct DisplayOnlyTerminal {
    term: Term<VoidListener>,
    output_processor: vte::ansi::Processor,
    /// Shared rather than owned so republishing the render projection after a
    /// parse is a refcount bump instead of a copy of every painted row.
    content: Arc<Content>,
    /// Monotonic epoch for work captured against this pane's visible content.
    content_revision: u64,
    /// Whether an advance changed grid state [`Self::content`] has not been
    /// rebuilt for yet. Set by [`Self::advance_output`] and cleared by every
    /// rebuild, so the pacer can drain through a backlog and pay for one
    /// snapshot instead of one per frame.
    content_stale: bool,
    /// Config + AI-provider gate for split-scroll, pushed in by the shell on
    /// every frame. The live half of the decision (scrolled up, normal screen)
    /// is read off the terminal itself in [`Self::active_pin_rows`].
    split_scroll: SplitScrollEligibility,
    /// Live mouse-drag selection over this pane's grid. Ranges are absolute
    /// grid lines, so scrolling moves the highlight with the content rather
    /// than leaving it pinned to the screen.
    selection: SelectionState,
    /// Set for the duration of a mouse-drag selection gesture. A repaint that
    /// lands while this is set leaves the selection alone — it is the one the
    /// drag itself is building — so [`Self::begin_selection`] sets it and
    /// [`Self::end_selection_drag`] must be called unconditionally when the
    /// gesture ends, even on a release a mouse-tracking application claimed
    /// before `finish_selection` ever ran.
    selection_dragging: bool,
    /// Atomically published CPU-only terminal-image state. GPU resources stay
    /// outside this model and land with the renderer bead.
    image_scene: LiveImageScene,
    /// Detected URL / path / OSC 8 spans over the visible grid, rescanned
    /// lazily. Invalidated by [`Self::make_content`], which is the one place
    /// every path that can move a visible cell already funnels through.
    urls: PaneUrlCache,
    /// Scrollback capacity of this grid, restored after a
    /// [`Self::trim_history`] shrinks the ring to drop rows. Follows the
    /// configured `terminal.scrollback_lines` through
    /// [`Self::set_scrollback_lines`].
    scrollback_lines: usize,
    /// Capacity asked for on the alternate screen, where the primary grid it
    /// applies to is hidden. [`Self::trim_to_scrollback`] takes it up.
    deferred_scrollback: Option<usize>,
    /// Rows this grid has dropped off the top of its scrollback without an
    /// explicit trim. See [`Self::evictions`].
    evictions: Evictions,
    /// Scrollback rows above the viewport a tab mirror taller than this pane
    /// asked to see; `0` (no mirror) publishes none.
    history_rows: usize,
    /// Those rows, oldest first, rebuilt with every snapshot while requested.
    history: Arc<Vec<Arc<Vec<Cell>>>>,
}

/// The scrollback capacity a display grid has before a configured value
/// reaches it.
fn default_scrollback_lines() -> usize {
    Config::default().scrolling_history
}

/// Ring rows kept above the configured scrollback so an eviction can be seen.
///
/// Once Alacritty's ring is full it drops the oldest row for every row that
/// scrolls in, and the history size stops changing, so nothing can tell how
/// many rows left. The display ring is therefore this much larger than
/// `scrollback_lines`, and [`DisplayOnlyTerminal::settle_overflow`] trims it
/// back after every step that can scroll, which turns each eviction into a
/// counted trim. Kept under the grid storage's own 1,000-row cache, so the
/// trim after an ordinary step never frees or reallocates a row.
const EVICTION_HEADROOM: usize = 512;

/// The most rows the ring is widened by for the one step that replays a
/// synchronized update ([`DisplayOnlyTerminal::ring_limit_for_step`]).
///
/// A replay that scrolls up to `EVICTION_HEADROOM + SYNC_REPLAY_HEADROOM`
/// rows (2,560) through a full ring is counted exactly, which covers an
/// agent's full re-render. A larger one fills the ring and retires the marks
/// instead.
///
/// The cap bounds what a program can make the client allocate. The extra
/// rows exist only during the step: 2,560 rows are about 5 MB at 80 columns
/// and 12 MB at 200. Alacritty's storage keeps at most 1,000 spare rows, so
/// a replay that scrolls more than that frees its extra rows at the trim and
/// allocates them again next time; one that scrolls less reuses them.
const SYNC_REPLAY_HEADROOM: usize = 2048;

/// How many rows the display ring holds for `scrollback_lines` of scrollback.
fn ring_capacity(scrollback_lines: usize) -> usize {
    scrollback_lines.saturating_add(EVICTION_HEADROOM)
}

/// Gives every display grid its own id, so eviction counts from two grids are
/// never compared.
static NEXT_GRID_ID: AtomicU64 = AtomicU64::new(1);

/// The display grid's `Term` options at a given scrollback capacity.
fn display_term_config(scrollback_lines: usize) -> Config {
    Config {
        kitty_keyboard: true,
        osc52: Osc52::Disabled,
        scrolling_history: ring_capacity(scrollback_lines),
        ..Config::default()
    }
}

impl DisplayOnlyTerminal {
    /// Creates an empty terminal at the dimensions sent with `AttachSessions`,
    /// with the grid library's default scrollback capacity.
    pub fn new(columns: usize, lines: usize) -> Self {
        Self::with_scrollback(columns, lines, default_scrollback_lines())
    }

    /// Creates an empty terminal whose ring keeps `scrollback_lines` rows of
    /// history, the capacity the server builds the session's own grid with.
    pub fn with_scrollback(columns: usize, lines: usize, scrollback_lines: usize) -> Self {
        let dimensions = TerminalDimensions { columns, lines };
        let term = Term::new(display_term_config(scrollback_lines), &dimensions, VoidListener);
        let mut terminal = Self {
            term,
            output_processor: vte::ansi::Processor::new(),
            content: Arc::default(),
            content_revision: 0,
            content_stale: false,
            scrollback_lines,
            deferred_scrollback: None,
            evictions: Evictions { grid: NEXT_GRID_ID.fetch_add(1, Ordering::Relaxed), rows: 0 },
            history_rows: 0,
            history: Arc::default(),
            split_scroll: SplitScrollEligibility::default(),
            selection: SelectionState::new(),
            selection_dragging: false,
            image_scene: LiveImageScene::default(),
            urls: PaneUrlCache::new(),
        };
        terminal.make_content();
        terminal
    }

    /// Advances one committed frame and reports whether it changed visible
    /// state and whether a synchronized update is still buffering in the
    /// parser. Bytes wholly absorbed by an open synchronized update change
    /// nothing visible, mirroring the winit client's `Pane::feed_output`.
    ///
    /// The content snapshot is deliberately *not* rebuilt here. The pacer
    /// presents one committed burst per redraw and drains through everything
    /// behind it, so every frame but the last of a pass is parsed and then
    /// overwritten before anything paints; rebuilding each one would spend the
    /// pane lock on screens no one ever sees. [`Self::publish_content`] does it
    /// once, for the state the burst actually leaves behind.
    ///
    /// A burst that actually changes visible state also drops the active
    /// selection, unless [`Self::selection_dragging`] says the pointer is still
    /// down building one. Selection ranges are absolute grid lines indexed
    /// straight into the live `Term` ([`SelectionState::copy_text`]), so
    /// nothing else notices when a redraw overwrites the cells they point at —
    /// the highlight would otherwise keep painting whatever now occupies those
    /// rows instead of disappearing with the content it described.
    ///
    /// The bytes are parsed in steps short enough that ordinary output cannot
    /// fill the ring's headroom, and [`Self::settle_overflow`] counts the rows
    /// each step pushed past the configured scrollback. Away from a full ring
    /// the whole frame is one step. A synchronized update is replayed inside
    /// the step that ends it; [`Self::ring_limit_for_step`] makes room for it.
    pub fn advance_output(&mut self, bytes: &[u8]) -> FeedOutputResult {
        if !bytes.is_empty() {
            self.bump_content_revision();
        }
        let mut needs_redraw = false;
        let mut rest = bytes;
        loop {
            let limit = self.ring_limit_for_step();
            let (step, later) = rest.split_at(self.overflow_safe_len(rest.len()));
            self.output_processor.advance(&mut self.term, step);
            needs_redraw |= self.output_processor.sync_bytes_count() < step.len();
            self.settle_scroll_overflow(limit);
            rest = later;
            if rest.is_empty() {
                break;
            }
        }
        self.content_stale |= needs_redraw;
        if needs_redraw && !self.selection_dragging {
            self.selection.clear();
        }
        FeedOutputResult { needs_redraw, sync_pending: self.parser_sync_deadline().is_some() }
    }

    /// Rebuilds the content snapshot when advances left it stale, reporting
    /// whether it rebuilt.
    ///
    /// Every completed presentation calls this before it returns, so a snapshot
    /// read off the pane is never behind the grid: what the pacer skips is the
    /// rebuild per intermediate frame, never the rebuild itself.
    pub fn publish_content(&mut self) -> bool {
        if !self.content_stale {
            return false;
        }
        self.make_content();
        true
    }

    /// Replace the terminal from authoritative ANSI and publish the final
    /// viewport exactly once.
    ///
    /// The pane queue must be flushed first. That makes the viewport captured
    /// here authoritative when queued output includes a real ED 3. A scrolled
    /// anchor is shifted by any oldest rows the replacement dropped, while a
    /// live-bottom viewport stays at the live bottom.
    ///
    /// The replay rewrites the ring from empty, so what its parse pushed
    /// through the ring says nothing about the rows that were there before.
    /// The eviction count moves by the oldest rows the replacement no longer
    /// holds, the same amount the scrolled anchor moves by. A reshaped grid
    /// re-wraps its rows, so no row count carries across it.
    ///
    /// Only the net change in size is visible here. A snapshot taken after the
    /// server's own full ring evicted rows this client never parsed (a
    /// reconnect after missed output) has the same size and different rows,
    /// and nothing on the client can tell how many: anchors recorded before
    /// such a rebuild are off by the rows missed.
    fn rebuild(&mut self, bytes: &[u8], columns: usize, lines: usize, kept_rows: usize) -> bool {
        let evicted_before = self.evictions.rows;
        let old_history = self.history_size();
        let viewport_top = (self.display_offset() > 0).then(|| self.viewport_top_abs());
        let reshaped = columns > 0 && lines > 0 && self.dimensions() != (columns, lines);
        if reshaped {
            self.term.resize(TerminalDimensions { columns, lines });
            self.bump_content_revision();
            // Unconditional, unlike the repaint below: a live drag's range is
            // in the old geometry too.
            self.selection.clear();
        }
        let rebuilt = self.advance_output(bytes).needs_redraw;
        let trimmed = self.trim_history_without_publish(kept_rows) > 0;
        let new_history = self.history_size();
        let dropped = old_history.saturating_sub(new_history);
        self.evictions.rows = evicted_before;
        if !reshaped {
            self.count_evicted(dropped);
        }
        let restored = viewport_top.is_some_and(|old_top| {
            self.scroll_to_abs_without_publish(old_top.saturating_sub(dropped).min(new_history))
        });
        self.content_stale |= reshaped || trimmed || restored;
        self.publish_content();
        rebuilt || reshaped || trimmed || restored
    }

    /// Advances one committed frame and publishes the snapshot it produced.
    ///
    /// The unpaced pairing of [`Self::advance_output`] and
    /// [`Self::publish_content`], for tests that drive the grid a frame at a
    /// time and read it back; production output goes through the drain, which
    /// publishes once per burst instead.
    #[cfg(test)]
    pub fn feed_output(&mut self, bytes: &[u8]) -> FeedOutputResult {
        let result = self.advance_output(bytes);
        self.publish_content();
        result
    }

    /// Deadline of the parser-side synchronized update, if one is open.
    #[must_use]
    pub fn parser_sync_deadline(&self) -> Option<Instant> {
        self.output_processor.sync_timeout().sync_timeout()
    }

    /// Commits an expired parser-side synchronized update at `now`, refreshing
    /// the content snapshot. Returns `true` when an update was flushed.
    ///
    /// The held bytes repaint the grid just as a committed frame does, so this
    /// drops the selection under the same rule as [`Self::advance_output`].
    pub fn flush_parser_sync_timeout(&mut self, now: Instant) -> bool {
        if self.parser_sync_deadline().is_some_and(|deadline| deadline <= now) {
            // The replay scrolls like any parse step, so it is counted like one.
            let limit = self.ring_limit_for_step();
            self.output_processor.stop_sync(&mut self.term);
            self.settle_scroll_overflow(limit);
            if !self.selection_dragging {
                self.selection.clear();
            }
            self.make_content();
            true
        } else {
            false
        }
    }

    /// Returns the content captured after the most recent output frame.
    pub fn content(&self) -> Arc<Content> {
        Arc::clone(&self.content)
    }

    /// Current content epoch for this pane.
    #[must_use]
    pub fn content_revision(&self) -> u64 {
        self.content_revision
    }

    /// Capture a visible cell as a revision-guarded absolute grid anchor.
    #[must_use]
    pub fn anchor_at(&self, at: ViewportPoint) -> Option<ContentAnchor> {
        self.content.rows.get(at.row)?.get(at.col)?;
        Some(ContentAnchor {
            abs_row: self.absolute_line_for_viewport_row(at.row)?,
            col: at.col,
            revision: self.content_revision,
        })
    }

    /// Resolve an anchor only when no content-changing event has intervened.
    ///
    /// Call this at asynchronous-result delivery time. `None` means the
    /// clicked content moved or the anchor is no longer visible.
    #[must_use]
    pub fn revalidate_anchor(&self, anchor: ContentAnchor) -> Option<ViewportPoint> {
        if anchor.revision != self.content_revision() {
            return None;
        }
        (0..self.content.rows.len()).find_map(|row| {
            (self.absolute_line_for_viewport_row(row) == Some(anchor.abs_row)
                && self.content.rows.get(row).is_some_and(|cells| cells.get(anchor.col).is_some()))
            .then_some(ViewportPoint { row, col: anchor.col })
        })
    }

    /// Apply one ordered live image record beside the text parser.
    pub fn apply_image_live(
        &mut self,
        message: TerminalImageLiveMessage,
    ) -> Result<bool, LiveSceneError> {
        let outcome = self.image_scene.apply(message)?;
        let LiveSceneApply::Committed(scene) = outcome else {
            return Ok(false);
        };
        for effect in &scene.last_grid_effects {
            self.apply_image_grid_effect(effect);
        }
        self.make_content_with_damage(
            scene
                .last_grid_effects
                .iter()
                .any(|effect| matches!(effect, TerminalGridEffect::Scroll { .. })),
        );
        Ok(true)
    }

    /// Apply one generation-tagged image replay record beside the text parser.
    ///
    /// The snapshot stages off-screen; only its commit swaps the pane's scene,
    /// and that commit also drains the live records that arrived behind it.
    pub fn apply_image_replay(
        &mut self,
        message: TerminalImageReplayMessage,
    ) -> Result<bool, LiveSceneError> {
        let outcome = self.image_scene.apply_replay(message)?;
        let LiveSceneApply::Committed(scene) = outcome else {
            return Ok(false);
        };
        for effect in &scene.last_grid_effects {
            self.apply_image_grid_effect(effect);
        }
        self.make_content_with_damage(
            scene
                .last_grid_effects
                .iter()
                .any(|effect| matches!(effect, TerminalGridEffect::Scroll { .. })),
        );
        Ok(true)
    }

    /// Current immutable CPU image scene for future paint/cache consumers.
    #[must_use]
    pub fn image_scene(&self) -> Arc<CommittedImageScene> {
        self.image_scene.committed()
    }

    fn apply_image_grid_effect(&mut self, effect: &TerminalGridEffect) {
        match *effect {
            TerminalGridEffect::MoveCursor { row, column } => {
                self.term.goto(row, usize::from(column));
            }
            TerminalGridEffect::Scroll { top, bottom, rows } if rows != 0 => {
                let lines = self.term.screen_lines();
                let start = usize::from(top).min(lines);
                let end = usize::from(bottom).saturating_add(1).min(lines);
                if start >= end {
                    return;
                }
                let region = Line(i32::try_from(start).unwrap_or(i32::MAX))
                    ..Line(i32::try_from(end).unwrap_or(i32::MAX));
                let positions =
                    usize::try_from(rows.unsigned_abs()).unwrap_or(usize::MAX).min(end - start);
                if rows > 0 {
                    self.term.grid_mut().scroll_up::<Color>(&region, positions);
                    self.settle_scroll_overflow(ring_capacity(self.scrollback_lines));
                } else {
                    self.term.grid_mut().scroll_down(&region, positions);
                }
            }
            TerminalGridEffect::Scroll { .. }
            | TerminalGridEffect::EraseCells { .. }
            | TerminalGridEffect::ResizeClip { .. }
            | TerminalGridEffect::SwitchScreen { .. }
            | TerminalGridEffect::SoftReset
            | TerminalGridEffect::HardReset => {}
        }
    }

    /// Current viewport geometry in terminal cells.
    ///
    /// The IPC reconnect path uses this to reattach every visible pane at the
    /// size it had before a server handoff, instead of temporarily expanding
    /// split panes to the startup window dimensions.
    #[must_use]
    pub fn dimensions(&self) -> (usize, usize) {
        (self.term.columns(), self.term.screen_lines())
    }

    /// Reshape the display grid to `columns` x `lines`.
    ///
    /// A pane split changes how much of the window a session owns, so the
    /// display grid has to follow the `Resize` the client sends the server:
    /// alacritty reflows its own rows here, and the authoritative repaint
    /// arrives right after as the `ScreenSnapshot` the caller requests. The
    /// content snapshot is rebuilt immediately so the very next frame paints at
    /// the new geometry instead of a grid the pane can no longer hold.
    ///
    /// Unconditionally drops the active selection, live drag included: its
    /// range is in the old geometry, and a column it ends on may no longer
    /// exist once the rows are narrower.
    pub fn resize(&mut self, columns: usize, lines: usize) {
        if columns == 0 || lines == 0 {
            return;
        }
        self.term.resize(TerminalDimensions { columns, lines });
        // A reflow can push rows past the configured scrollback. They are
        // trimmed like any overflow; a re-wrapped grid has no exact row count
        // to report, so a full ring is not treated as a lost count here.
        self.settle_overflow(ring_capacity(self.scrollback_lines));
        self.bump_content_revision();
        self.selection.clear();
        self.make_content();
    }

    #[cfg(test)]
    fn visible_text(&self) -> String {
        self.content.text()
    }

    /// Move the display viewport and rebuild the snapshot when it moved.
    ///
    /// Returns `true` when the display offset actually changed, so the caller
    /// can skip the repaint and the scroll-derived bookkeeping for a scroll
    /// that hit the end of the scrollback.
    pub fn scroll(&mut self, scroll: Scroll) -> bool {
        let changed = self.scroll_without_publish(scroll);
        if changed {
            self.make_content();
        }
        changed
    }

    fn scroll_without_publish(&mut self, scroll: Scroll) -> bool {
        let before = self.term.grid().display_offset();
        self.term.scroll_display(scroll);
        let changed = self.term.grid().display_offset() != before;
        if changed {
            self.bump_content_revision();
        }
        changed
    }

    /// How far the viewport is scrolled into the scrollback, in rows.
    #[must_use]
    pub fn display_offset(&self) -> usize {
        self.term.grid().display_offset()
    }

    /// Rows of committed scrollback above the live screen.
    #[must_use]
    pub fn history_size(&self) -> usize {
        self.term.grid().history_size()
    }

    /// Drop the oldest scrollback rows until only `kept_rows` remain, returning
    /// how many rows actually went.
    ///
    /// This replicates the trim the server performs on its own `Term` when it
    /// suppresses an AI session's ED 3: the sequence never reaches the client
    /// (it was filtered out of the byte stream), so without this the display
    /// grid would keep rows the server has already forgotten and every
    /// absolute-row anchor — prompt-jump targets and scrollbar command ticks —
    /// would drift a little further from the server's on every redraw.
    ///
    /// Shrinking and re-growing the ring is how alacritty exposes the drop, and
    /// it is the same two-step the server uses, so both ends land on the same
    /// surviving rows.
    ///
    /// Unconditionally drops the active selection when rows actually went:
    /// alacritty's `Line` addressing has no notion of a row that used to exist,
    /// so a selection anchored above the new history floor would index straight
    /// past the ring buffer's surviving length on the next read.
    pub fn trim_history(&mut self, kept_rows: usize) -> usize {
        let dropped = self.trim_history_without_publish(kept_rows);
        if dropped > 0 {
            self.make_content();
        }
        dropped
    }

    /// Change the ring's scrollback capacity, returning how many of the oldest
    /// rows a shrink dropped.
    ///
    /// Growing only raises the limit later output fills. Shrinking below the
    /// rows already held drops the oldest of them, exactly as the server's own
    /// grid does on the same config reload, so the caller forwards the count to
    /// the absolute-row anchors the way it does for [`Self::trim_history`], and
    /// the selection goes for the reason given there. A shrink while on the
    /// alternate screen is counted by the first step back on the primary.
    pub fn set_scrollback_lines(&mut self, scrollback_lines: usize) -> usize {
        if self.on_alt_screen() {
            // set_options would drop hidden rows that nothing can count.
            self.deferred_scrollback = Some(scrollback_lines);
            return 0;
        }
        if scrollback_lines == self.scrollback_lines {
            return 0;
        }
        self.scrollback_lines = scrollback_lines;
        let before = self.history_size();
        self.term.set_options(display_term_config(scrollback_lines));
        // The ring keeps headroom above the configured size, so the options
        // alone shrink it only to there.
        self.trim_history_without_publish(scrollback_lines);
        let dropped = before.saturating_sub(self.history_size());
        if dropped > 0 {
            self.bump_content_revision();
            self.make_content();
        }
        dropped
    }

    fn trim_history_without_publish(&mut self, kept_rows: usize) -> usize {
        let before = self.history_size();
        if kept_rows >= before {
            return 0;
        }
        let max_rows = self.scrollback_lines;
        let grid = self.term.grid_mut();
        grid.update_history(kept_rows.min(max_rows));
        grid.update_history(ring_capacity(max_rows));
        let dropped = before.saturating_sub(self.history_size());
        if dropped > 0 {
            self.clamp_to_history();
            self.selection.clear();
        }
        dropped
    }

    /// How many bytes the next parse step may take.
    ///
    /// One byte scrolls at most one row in ordinary output (a line feed, or a
    /// character wrapping at the last column), so a step shorter than the room
    /// left in the ring cannot fill it. Only a stream of multi-row scroll
    /// sequences can, and [`Self::settle_overflow`] reports that.
    ///
    /// On the alternate screen the primary screen's history cannot be read and
    /// may be full, and the step may leave the alternate screen part-way, so
    /// the room is taken to be the bare headroom.
    fn overflow_safe_len(&self, len: usize) -> usize {
        let room = if self.on_alt_screen() {
            EVICTION_HEADROOM
        } else {
            ring_capacity(self.scrollback_lines).saturating_sub(self.history_size())
        };
        len.min(room.saturating_sub(1).max(1))
    }

    fn on_alt_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    /// Make room for the step about to run and return the ring limit in force
    /// for it.
    ///
    /// The parser holds a synchronized update back and replays all of it in
    /// the step that ends it, so that one step can scroll a row per held byte
    /// on top of its own. The ring is widened by the held byte count for that
    /// step, up to [`SYNC_REPLAY_HEADROOM`] rows, so what a program can make
    /// the client allocate stays small. A replay that scrolls more fills the
    /// ring and takes the [`Self::forget_row_positions`] path: the anchors
    /// are retired, never misplaced. The widening is also never more than
    /// `scrollback + screen` rows, past which every row an anchor could name
    /// is gone anyway.
    ///
    /// On the alternate screen nothing is widened: the primary grid is out of
    /// reach there. A replay that leaves the alternate screen and then scrolls
    /// more than the headroom is the one case left to
    /// [`Self::forget_row_positions`].
    fn ring_limit_for_step(&mut self) -> usize {
        let ring = ring_capacity(self.scrollback_lines);
        let held = self.output_processor.sync_bytes_count();
        if held == 0 || self.on_alt_screen() {
            return ring;
        }
        let every_row = self.scrollback_lines.saturating_add(self.term.screen_lines());
        let limit = ring.saturating_add(held.min(every_row).min(SYNC_REPLAY_HEADROOM));
        self.term.grid_mut().update_history(limit);
        limit
    }

    /// Trim the ring back to the configured scrollback after a step that may
    /// have scrolled rows into it, counting the rows that left the top.
    /// `limit` is the ring limit that was in force for the step.
    ///
    /// Returns `true` when the ring was full: it may then have evicted rows
    /// before this trim could count them.
    ///
    /// A selection is left alone, unlike in [`Self::trim_history`]: its lines
    /// are relative to the live screen and this trim never leaves fewer rows
    /// of history than the step began with, so every selected line is still
    /// addressable, and a drag in progress survives streaming output. The
    /// exception is a deferred shrink ([`Self::set_scrollback_lines`]), which
    /// clears it when rows went.
    fn settle_overflow(&mut self, limit: usize) -> bool {
        // The alternate grid keeps no history, and must never be given a limit.
        let full = !self.on_alt_screen() && self.trim_to_scrollback(limit);
        self.clamp_to_history();
        full
    }

    fn trim_to_scrollback(&mut self, limit: usize) -> bool {
        let before = self.history_size();
        let deferred = self.deferred_scrollback.take();
        let scrollback = deferred.unwrap_or(self.scrollback_lines);
        self.scrollback_lines = scrollback;
        let grid = self.term.grid_mut();
        if before > scrollback {
            grid.update_history(scrollback);
        }
        // Also undoes a widening no overflow followed.
        grid.update_history(ring_capacity(scrollback));
        let dropped = before.saturating_sub(self.history_size());
        self.count_evicted(dropped);
        if deferred.is_some() && dropped > 0 {
            self.selection.clear();
        }
        before >= limit
    }

    /// Pull the viewport and the vi cursor back inside the history.
    ///
    /// Alacritty clamps both to the ring limit, which here is larger than the
    /// history the trim leaves. A scroll while the viewport is scrolled up
    /// raises the display offset by the rows scrolled, and carries a vi cursor
    /// at the top of the viewport with it; neither may end up above the
    /// oldest row, where there is nothing to show or to move over.
    fn clamp_to_history(&mut self) {
        let excess = self.display_offset().saturating_sub(self.history_size());
        if excess > 0 {
            let back = grid_i32(excess).saturating_neg();
            self.term.grid_mut().scroll_display(Scroll::Delta(back));
            self.bump_content_revision();
        }
        let oldest = self.term.grid().topmost_line();
        let cursor = &mut self.term.vi_mode_cursor.point;
        if cursor.line < oldest {
            cursor.line = oldest;
        }
    }

    /// [`Self::settle_overflow`] after a scroll whose row count is exact
    /// unless the ring filled, in which case every recorded position is
    /// retired ([`Self::forget_row_positions`]).
    fn settle_scroll_overflow(&mut self, limit: usize) {
        if self.settle_overflow(limit) {
            self.forget_row_positions();
        }
    }

    /// Add `rows` to the count of rows dropped without an explicit trim.
    fn count_evicted(&mut self, rows: usize) {
        let rows = u64::try_from(rows).unwrap_or(u64::MAX);
        self.evictions.rows = self.evictions.rows.saturating_add(rows);
    }

    /// Count an eviction of unknown size as every row this grid can address.
    ///
    /// Anchors recorded so far all name a row at or below
    /// `history + screen_lines`, so this retires them rather than leaving any
    /// pointing at a row that is no longer the one it marked.
    fn forget_row_positions(&mut self) {
        self.count_evicted(self.history_size().saturating_add(self.term.screen_lines()));
    }

    /// How many rows this grid has dropped off the top of its scrollback
    /// without an explicit trim: evicted by a full ring, or no longer held
    /// after a rebuild.
    ///
    /// Absolute rows count from the oldest surviving row, so an anchor stays
    /// on its row by subtracting the rows counted since it was recorded
    /// ([`crate::session_lifecycle::PromptMarks::settle_evictions`]).
    #[must_use]
    pub fn evictions(&self) -> Evictions {
        self.evictions
    }

    /// The viewport measurements the overlay scrollbar sizes its thumb from.
    ///
    /// Read on the paint pass rather than cached on [`Content`]: the snapshot
    /// is rebuilt only when visible cells change, while the thumb has to track
    /// a scrollback that grows on every committed row.
    #[must_use]
    pub fn scroll_metrics(&self) -> ScrollMetrics {
        ScrollMetrics {
            history_size: self.history_size(),
            screen_lines: self.term.screen_lines(),
            display_offset: self.display_offset(),
        }
    }

    /// The absolute scrollback row the top of the viewport is showing.
    ///
    /// Absolute rows count from the oldest surviving scrollback line, which is
    /// the space [`crate::session_lifecycle::PromptMarks`] anchors marks in, so
    /// a jump is a comparison in one coordinate system rather than a conversion.
    #[must_use]
    pub fn viewport_top_abs(&self) -> usize {
        self.history_size().saturating_sub(self.display_offset())
    }

    /// The grid geometry a prompt mark anchors against right now.
    ///
    /// Read after the mark's preceding output has been applied, so the cursor
    /// row is the row the shell drew the prompt on.
    #[must_use]
    pub fn prompt_anchor(&self) -> PromptAnchor {
        PromptAnchor {
            evictions: self.evictions,
            history: self.history_size(),
            screen_lines: self.term.screen_lines(),
            cursor_row: self.cursor_line(),
            cursor_col: self.term.grid().cursor.point.column.0,
        }
    }

    /// Where this pane's shell cursor sits and how its viewport is placed, in
    /// the absolute scrollback coordinates an IME composition anchors in.
    ///
    /// The preedit overlay is pinned to the line composition started on, so it
    /// needs the cursor in the same absolute space [`Self::viewport_top_abs`]
    /// reports; the remaining fields are what
    /// [`crate::preedit::compute_overlay`](scribe_client::preedit::compute_overlay)
    /// resolves that anchor back onto the visible grid with.
    #[must_use]
    pub fn cursor_placement(&self) -> CursorPlacement {
        let anchor = self.prompt_anchor();
        CursorPlacement {
            abs_row: anchor.history.saturating_add(anchor.cursor_row),
            col: anchor.cursor_col,
            columns: u16::try_from(self.term.columns()).unwrap_or(u16::MAX),
            live: self
                .viewport_map(self.content.pin_rows)
                .live_rows()
                .map(|live| LiveSpan::new(live, anchor.history)),
        }
    }

    /// Scroll the viewport so `abs_pos` becomes its top row.
    ///
    /// Returns `true` when the viewport actually moved. Both prompt jumps and
    /// the failure jump land here, so they cannot drift from each other or from
    /// [`Self::scroll`]'s snapshot bookkeeping.
    pub fn scroll_to_abs(&mut self, abs_pos: usize) -> bool {
        let changed = self.scroll_to_abs_without_publish(abs_pos);
        if changed {
            self.make_content();
        }
        changed
    }

    fn scroll_to_abs_without_publish(&mut self, abs_pos: usize) -> bool {
        let offset = self.history_size().saturating_sub(abs_pos);
        let delta = grid_i32(offset).saturating_sub(grid_i32(self.display_offset()));
        delta != 0 && self.scroll_without_publish(Scroll::Delta(delta))
    }

    /// Scroll the viewport to an absolute `display_offset`.
    ///
    /// The scrollbar's click-to-jump and thumb drag both compute a target
    /// offset directly (the track *is* the scrollback, so a Y position maps to
    /// an offset), and routing them through here keeps them on the same
    /// snapshot bookkeeping as [`Self::scroll`]. Returns `true` when the
    /// viewport actually moved.
    pub fn scroll_to_offset(&mut self, offset: usize) -> bool {
        let delta = grid_i32(offset).saturating_sub(grid_i32(self.display_offset()));
        if delta == 0 {
            return false;
        }
        self.scroll(Scroll::Delta(delta))
    }

    /// Push the config + AI-provider half of the split-scroll decision in.
    ///
    /// Returns `true` when the snapshot changed as a result, which happens both
    /// when the gate opens (the pin appears) and when it closes (the viewport
    /// goes back to a single scrolled region).
    pub fn set_split_scroll_eligibility(&mut self, eligibility: SplitScrollEligibility) -> bool {
        if self.split_scroll == eligibility {
            return false;
        }
        let before = self.content.pin_rows;
        self.split_scroll = eligibility;
        self.make_content();
        self.content.pin_rows != before
    }

    /// Publish `rows` of scrollback above the viewport with every snapshot, or
    /// stop with `0`, for a tab mirror taller than this pane.
    pub fn set_history_rows(&mut self, rows: usize) {
        if self.history_rows != rows {
            self.history_rows = rows;
            self.make_content();
        }
    }

    /// The requested scrollback rows just above the viewport, oldest first,
    /// reusing the previous snapshot's row for every line still `unchanged`.
    // A scroll rereads them all: 100 rows of 200 columns cost about 0.1 ms, and
    // absolute rows cannot tell a cleared and refilled history from the old one.
    fn read_history(&self, unchanged: impl Fn(i32) -> bool) -> Arc<Vec<Arc<Vec<Cell>>>> {
        if self.history_rows == 0 {
            return Arc::default();
        }
        let offset = self.display_offset();
        let take = self.history_rows.min(self.history_size().saturating_sub(offset));
        let previous_top = -grid_i32(self.content.display_offset + self.history.len());
        let columns = self.term.columns();
        Arc::new(
            (-grid_i32(offset + take)..-grid_i32(offset))
                .map(|line| {
                    usize::try_from(line - previous_top)
                        .ok()
                        .and_then(|row| self.history.get(row))
                        .filter(|_| unchanged(line))
                        .map_or_else(
                            || Arc::new(Self::read_row(&self.term, line, columns)),
                            Arc::clone,
                        )
                })
                .collect(),
        )
    }

    /// Every line of the buffer, oldest scrollback first through the live
    /// screen's last row, wherever the viewport is scrolled. A tab mirror reads
    /// it once when the user scrolls the mirror back.
    #[must_use]
    pub fn buffer_rows(&self) -> Vec<Arc<Vec<Cell>>> {
        let grid = self.term.grid();
        let columns = self.term.columns();
        (grid.topmost_line().0..=grid.bottommost_line().0)
            .map(|line| Arc::new(Self::read_row(&self.term, line, columns)))
            .collect()
    }

    /// How many rows the split-scroll pin currently occupies (`0` when off).
    #[must_use]
    pub fn pin_rows(&self) -> usize {
        self.content.pin_rows
    }

    /// Toggle vi / copy mode and refresh the snapshot's vi cursor.
    pub fn toggle_vi_mode(&mut self) {
        vi_mode::toggle_vi_mode(&mut self.term);
        self.make_content();
    }

    /// Drive the vi cursor with `motion`, refreshing the snapshot.
    ///
    /// The fork scrolls the display to keep the vi cursor visible, so a motion
    /// that walks off the top of the viewport moves the viewport with it.
    pub fn vi_motion(&mut self, motion: ViMotion) {
        vi_mode::vi_motion(&mut self.term, motion);
        self.make_content();
    }

    /// Whether vi / copy mode is currently active.
    #[must_use]
    pub fn is_vi_mode(&self) -> bool {
        vi_mode::is_vi_mode(&self.term)
    }

    /// Live keyboard-protocol state negotiated by this pane's application.
    ///
    /// The config switch opts out of Kitty enhancements only. DEC application
    /// cursor/keypad modes remain live because applications negotiate them
    /// independently through terminfo.
    #[must_use]
    pub fn keyboard_mode(&self, keyboard_protocol_enhanced: bool) -> KeyboardMode {
        let mode = self.term.mode();
        let kitty = if keyboard_protocol_enhanced {
            KittyFlags::legacy_set()
                .with_disambiguate(mode.contains(TermMode::DISAMBIGUATE_ESC_CODES))
                .with_report_event_types(mode.contains(TermMode::REPORT_EVENT_TYPES))
                .with_report_alternate_keys(mode.contains(TermMode::REPORT_ALTERNATE_KEYS))
                .with_report_all_keys(mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC))
                .with_report_associated_text(mode.contains(TermMode::REPORT_ASSOCIATED_TEXT))
        } else {
            KittyFlags::legacy_set()
        };

        KeyboardMode {
            kitty,
            app_cursor: mode.contains(TermMode::APP_CURSOR),
            app_keypad: mode.contains(TermMode::APP_KEYPAD),
        }
    }

    /// Whether the pane's application has enabled bracketed paste (DEC 2004).
    ///
    /// A paste is wrapped in the DEC 2004 markers only when this is set, and
    /// the spec-011 confirmation gate defers to the application entirely when
    /// it is: a program that opted into bracketed paste is already able to tell
    /// pasted bytes from typed ones.
    #[must_use]
    pub fn bracketed_paste(&self) -> bool {
        self.term.mode().contains(TermMode::BRACKETED_PASTE)
    }

    /// The mouse-related DEC private modes this pane's application has enabled.
    ///
    /// `MOUSE_MODE` is a *union* of three bits (1000 / 1002 / 1003) that
    /// alacritty stores mutually exclusively — each DECSET clears the union and
    /// sets exactly one bit — so the tracking test has to be `intersects`;
    /// `contains` would require all three and never match. Every other flag
    /// here is a single bit and keeps `contains`.
    #[must_use]
    pub fn mouse_modes(&self) -> MouseModes {
        let mode = self.term.mode();
        let motion = if mode.contains(TermMode::MOUSE_MOTION) {
            MotionReporting::Any
        } else if mode.contains(TermMode::MOUSE_DRAG) {
            MotionReporting::Drag
        } else {
            MotionReporting::None
        };
        MouseModes {
            tracking: mode.intersects(TermMode::MOUSE_MODE).then_some(motion),
            encoding: if mode.contains(TermMode::SGR_MOUSE) {
                MouseReportMode::Sgr
            } else {
                MouseReportMode::X10
            },
            alt_screen: mode.contains(TermMode::ALT_SCREEN),
            alternate_scroll: mode.contains(TermMode::ALTERNATE_SCROLL),
        }
    }

    /// Begin a mouse selection at a viewport cell with the given granularity.
    ///
    /// Cell granularity anchors on the exact cell; word and line granularity
    /// resolve their bounds off the live `Term` immediately, so a double- or
    /// triple-click selects something before the pointer has moved at all.
    pub fn begin_selection(&mut self, at: ViewportPoint, mode: SelectionMode) {
        let point = self.selection_point(at);
        match mode {
            SelectionMode::Cell => self.selection.start_cell(point),
            SelectionMode::Word => self.selection.start_word(&self.term, point),
            SelectionMode::Line => self.selection.start_line(&self.term, point),
        }
        self.selection_dragging = true;
    }

    /// Extend the active selection to a viewport cell as the pointer drags,
    /// keeping whichever granularity began the gesture. A no-op with no active
    /// selection, so a drag that started off the grid cannot start one.
    pub fn extend_selection(&mut self, at: ViewportPoint) {
        let point = self.selection_point(at);
        self.selection.drag_to(&self.term, point);
    }

    /// End the drag guard [`Self::begin_selection`] set, independent of
    /// whether the gesture went on to settle through `finish_selection`.
    ///
    /// The caller must run this unconditionally at release, before any
    /// early-return: a Shift-drag inside a mouse-tracking application can end
    /// with the release itself forwarded to the application (Shift let go
    /// before the button, or a bare release once tracking claims it), so a
    /// guard cleared only on the settled path would stay stuck set and
    /// permanently block a later repaint from ever dropping the selection
    /// this gesture leaves behind.
    pub fn end_selection_drag(&mut self) {
        self.selection_dragging = false;
    }

    /// Drop the active selection. Returns `true` when there was one to drop, so
    /// the caller can skip a repaint that would change nothing.
    pub fn clear_selection(&mut self) -> bool {
        let had = self.selection.range().is_some();
        self.selection.clear();
        had
    }

    /// Whether a non-empty selection is active on this pane.
    #[must_use]
    pub fn has_selection(&self) -> bool {
        self.selection.range().is_some_and(|range| !range.is_empty())
    }

    /// The selected text, `WRAPLINE`-joined and trailing-space trimmed, or
    /// `None` when nothing is selected.
    #[must_use]
    pub fn selection_text(&self) -> Option<String> {
        self.selection.copy_text(&self.term).map(|text| filter_terminal_image_placeholders(&text))
    }

    /// The active selection projected onto the painted viewport, one span per
    /// visible row. Empty when nothing is selected or the selection scrolled
    /// off screen.
    #[must_use]
    pub fn selection_spans(&self) -> Vec<SelectionSpan> {
        let Some(range) = self.selection.range() else {
            return Vec::new();
        };
        viewport_spans(&range, &self.viewport_map(self.content.pin_rows), self.term.columns())
    }

    /// Resolve a viewport cell onto the absolute grid line it reads from, which
    /// is the coordinate space every [`scribe_client::selection`] API
    /// speaks. Shared by the selection gestures and the smart-selection lookup
    /// so a click means the same cell to both.
    fn selection_point(&self, at: ViewportPoint) -> SelectionPoint {
        SelectionPoint { row: self.grid_line_for_viewport_row(at.row), col: at.col }
    }

    /// The smart-selection rules that match at a viewport cell, richest first.
    ///
    /// Only rules that carry at least one action are returned, because the
    /// caller lowers each one onto a context-menu row.
    #[must_use]
    pub fn smart_selection_actions(
        &self,
        rules: &CompiledSmartSelection,
        at: ViewportPoint,
    ) -> Vec<SmartSelectionCandidate> {
        rules.action_candidates_at(&self.term, self.selection_point(at))
    }

    /// The URL, path, or OSC 8 hyperlink under a viewport cell, with the
    /// viewport rows its underline covers.
    ///
    /// Takes `&mut self` because the scan is lazy: the cache rescans here on
    /// the first lookup after the grid moved, so an idle pane pays nothing and
    /// a pointer resting on one cell pays once.
    ///
    /// The scanner reads the plain scrolled viewport and has no notion of the
    /// split-scroll pin, so no link is offered while the pin is up: the lines
    /// it scanned behind the pin are not on screen, and the pinned lines were
    /// not scanned.
    #[must_use]
    pub fn link_at(&mut self, at: ViewportPoint) -> Option<HoveredLink> {
        if self.content.pin_rows > 0 {
            return None;
        }
        let anchor = self.anchor_at(at)?;
        debug_assert_eq!(self.revalidate_anchor(anchor), Some(at));
        self.urls.refresh(&self.term);
        let viewport = self.viewport_map(self.content.pin_rows);
        let span = self.urls.url_at(viewport.line_at(at.row), at.col)?;
        let rows = span
            .segments
            .iter()
            .flat_map(|segment| {
                viewport.rows_showing(segment.row).map(|row| SelectionSpan {
                    row,
                    start_col: segment.col_start,
                    end_col: segment.col_end,
                })
            })
            .collect();
        Some(HoveredLink { kind: span.kind, target: span.url.clone(), rows })
    }

    /// Convert a viewport row to its absolute scrollback row.
    fn absolute_line_for_viewport_row(&self, row: usize) -> Option<usize> {
        if row >= self.content.rows.len() {
            return None;
        }
        let line = self.grid_line_for_viewport_row(row);
        if line < 0 {
            self.history_size().checked_sub(usize::try_from(line.unsigned_abs()).ok()?)
        } else {
            self.history_size().checked_add(usize::try_from(line).ok()?)
        }
    }

    /// The grid line a viewport row reads from.
    ///
    /// Outside the split-scroll pin this is just the row shifted by the display
    /// offset. Inside the pin it is a *live* screen row: the pin shows
    /// `[cursor_line - pin_rows + 1, cursor_line]` no matter where the viewport
    /// is scrolled to, which is what keeps an AI tool's prompt composable.
    fn grid_line_for_viewport_row(&self, row: usize) -> i32 {
        self.viewport_map(self.content.pin_rows).line_at(row)
    }

    /// The row-to-line mapping of the live grid with `pin_rows` rows pinned.
    ///
    /// The one place the pin's anchor is derived: the pinned rows end on the
    /// shell cursor's line. Hit tests, the snapshot build and the selection
    /// projection all read the mapping from here.
    fn viewport_map(&self, pin_rows: usize) -> ViewportMap {
        let first_pin_line = grid_i32(self.cursor_line()) - grid_i32(pin_rows.saturating_sub(1));
        ViewportMap::pinned(
            self.term.screen_lines(),
            self.display_offset(),
            pin_rows,
            first_pin_line,
        )
    }

    /// The live screen row the shell cursor sits on.
    fn cursor_line(&self) -> usize {
        usize::try_from(self.term.grid().cursor.point.line.0).unwrap_or(0)
    }

    /// How many rows the split-scroll pin should occupy right now.
    ///
    /// Zero unless the config toggle, the AI provider, the scroll position, and
    /// the normal screen buffer all agree — the exact gate
    /// [`split_scroll_eligible`] encodes.
    fn active_pin_rows(&self) -> usize {
        let alt_screen = self.term.mode().contains(TermMode::ALT_SCREEN);
        if !split_scroll_eligible(self.split_scroll, self.display_offset(), alt_screen) {
            return 0;
        }
        let screen_lines = self.term.screen_lines();
        let pin_rows = compute_pin_rows(screen_lines);
        align_pin_rows_to_logical_lines(&self.term, pin_rows, self.cursor_line(), screen_lines)
            .min(screen_lines)
    }

    fn bump_content_revision(&mut self) {
        self.content_revision = self.content_revision.wrapping_add(1);
    }

    /// Converts the Alacritty display viewport into fixed-width display rows,
    /// carrying each cell's colour and attribute state to the paint path.
    ///
    /// The viewport is read through the grid's display offset, so a scrolled
    /// pane paints scrollback rather than the live screen. When split-scroll is
    /// active the trailing [`Content::pin_rows`] rows are read from the live
    /// screen instead, anchored on the shell cursor.
    fn make_content(&mut self) {
        self.make_content_with_damage(false);
    }

    /// Image-grid scrolls bypass Term damage; reread their rows before publishing.
    fn make_content_with_damage(&mut self, force_full_damage: bool) {
        // Every path that can move a visible cell — a parse, a scroll, a
        // resize, a history trim, a vi motion — rebuilds the snapshot here, so
        // this is the one place the link scan has to be invalidated from.
        self.urls.mark_dirty();
        let lines = self.term.screen_lines();
        let columns = self.term.columns();
        let pin_rows = self.active_pin_rows();
        let viewport = self.viewport_map(pin_rows);

        // Damage accumulates across skipped publications. Whatever moves a row to
        // another line (a scroll, clear, resize or screen switch) damages them all.
        let damaged = self.damaged_lines().filter(|_| !force_full_damage);
        // Pinned rows above the oldest line repeat it, and a trim changes which it is.
        let oldest = self.term.grid().topmost_line().0;
        let unchanged = |line: i32| {
            line >= oldest && damaged.as_ref().is_some_and(|damage| !damage.contains(&line))
        };
        let previous = self.content.viewport_map();
        let rows = (0..lines)
            .map(|row| {
                let line = viewport.line_at(row);
                let old = self.content.rows.get(row);
                if let Some(old) = old.filter(|_| previous.line_at(row) == line && unchanged(line))
                {
                    return Arc::clone(old);
                }
                let cells = Self::read_row(&self.term, line, columns);
                old.filter(|old| old.as_ref() == &cells).map_or_else(|| Arc::new(cells), Arc::clone)
            })
            .collect();
        // Before the content is replaced: the old rows are found by its offset.
        if self.history_rows > 0 || !self.history.is_empty() {
            self.history = self.read_history(unchanged);
        }

        let vi_cursor = self.viewport_vi_cursor(&viewport);
        let shell_cursor = self.viewport_shell_cursor(&viewport, columns);
        self.content = Arc::new(Content {
            rows,
            display_offset: self.display_offset(),
            pin_rows,
            first_pin_line: if pin_rows > 0 { viewport.line_at(viewport.top_rows()) } else { 0 },
            vi_cursor,
            shell_cursor,
        });
        self.content_stale = false;
        self.term.reset_damage();
    }

    /// The grid lines changed since the last snapshot, or `None` for all of them.
    fn damaged_lines(&mut self) -> Option<HashSet<i32>> {
        // Alacritty leaves out live lines scrolled below the viewport, which the pin
        // still shows, so read at offset zero. The grid's own scroll damages nothing.
        let offset = grid_i32(self.display_offset());
        self.term.grid_mut().scroll_display(Scroll::Bottom);
        let damaged = match self.term.damage() {
            TermDamage::Full => None,
            // Overwriting a wide character can clear a flag one line up, undamaged.
            TermDamage::Partial(damage) => Some(
                damage
                    .map(|damage| grid_i32(damage.line))
                    .flat_map(|line| [line - 1, line])
                    .collect(),
            ),
        };
        self.term.grid_mut().scroll_display(Scroll::Delta(offset));
        damaged
    }

    /// Project the live shell cursor onto the viewport the snapshot just built.
    ///
    /// Ordinary scrollback hides the live cursor. Split-scroll is the
    /// exception: its pinned tail is deliberately live, and `make_content`
    /// places the shell cursor on the pin's final row.
    fn viewport_shell_cursor(&self, viewport: &ViewportMap, columns: usize) -> Option<ShellCursor> {
        let mode = self.term.mode();
        if mode.contains(TermMode::VI) || !mode.contains(TermMode::SHOW_CURSOR) {
            return None;
        }
        let style = self.term.cursor_style().shape;
        let shape = match style {
            TerminalCursorShape::Hidden => return None,
            TerminalCursorShape::Beam => ShellCursorShape::Beam,
            TerminalCursorShape::Underline => ShellCursorShape::Underline,
            TerminalCursorShape::Block | TerminalCursorShape::HollowBlock => {
                ShellCursorShape::Block
            }
        };
        let row = viewport.live_rows()?.row_of(grid_i32(self.cursor_line()))?;
        let col = self.term.grid().cursor.point.column.0;
        (col < columns).then_some(ShellCursor { point: ViewportPoint { row, col }, shape })
    }

    /// The vi cursor in viewport coordinates, if it is on a painted scrollback
    /// row. The pin shows live rows, so a vi cursor never lands inside it.
    fn viewport_vi_cursor(&self, viewport: &ViewportMap) -> Option<ViewportPoint> {
        if !self.is_vi_mode() {
            return None;
        }
        let cursor = vi_mode::vi_cursor(&self.term);
        let row = viewport.top_row_showing(cursor.row)?;
        Some(ViewportPoint { row, col: cursor.col })
    }

    /// Read one grid line into display cells, clamped to the addressable range.
    ///
    /// Alacritty's `Grid` only offers a panicking `Index`, and the split-scroll
    /// pin can ask for a line above the scrollback on a nearly empty screen, so
    /// the clamp is what keeps a legal snapshot request from being a panic.
    fn read_row(term: &Term<VoidListener>, line: i32, columns: usize) -> Vec<Cell> {
        let grid = term.grid();
        let line = Line(line.clamp(grid.topmost_line().0, grid.bottommost_line().0));
        (0..columns).map(|column| Self::snapshot_cell(&grid[line][Column(column)])).collect()
    }

    fn snapshot_cell(cell: &alacritty_terminal_gpui::term::cell::Cell) -> Cell {
        let mut zerowidth = ['\0'; 3];
        let mut zerowidth_len = 0u8;
        let marks = cell.zerowidth().unwrap_or_default();
        for (target, mark) in zerowidth.iter_mut().zip(marks.iter().copied()) {
            *target = mark;
            zerowidth_len = zerowidth_len.saturating_add(1);
        }
        Cell {
            c: cell.c,
            fg: cell.fg,
            bg: cell.bg,
            flags: cell.flags,
            zerowidth,
            zerowidth_len,
            underline_color: cell.underline_color(),
        }
    }
}

/// Narrow a grid extent to the signed line space Alacritty indexes with.
///
/// Row counts come out of `usize` APIs but grid lines are `i32` (negative rows
/// are scrollback), and no terminal has `i32::MAX` rows, so saturating is the
/// honest conversion.
fn grid_i32(value: usize) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

impl OutputTarget for DisplayOnlyTerminal {
    fn advance_output(&mut self, bytes: &[u8]) -> FeedOutputResult {
        DisplayOnlyTerminal::advance_output(self, bytes)
    }

    fn publish_content(&mut self) {
        DisplayOnlyTerminal::publish_content(self);
    }
}

/// A pane's mutable half: the synchronized-frame queue in front of the grid,
/// and the grid those committed frames advance.
///
/// The two are locked together because they are one pipeline — a committed
/// frame leaves the queue and enters the parser in the same step. Nothing on
/// the paint path takes this lock: a VTE parse holds it for as long as a whole
/// batch of firehose output takes to apply.
pub struct PaneStream {
    /// Committed `CSI ? 2026` bursts waiting to reach the grid.
    pub queue: SyncFrameQueue,
    /// The display grid those bursts advance.
    pub terminal: DisplayOnlyTerminal,
}

impl PaneStream {
    /// Flush queued output, replace the grid, and publish one final snapshot.
    pub fn rebuild(
        &mut self,
        bytes: &[u8],
        columns: usize,
        lines: usize,
        kept_rows: usize,
    ) -> bool {
        let flushed = flush_before_rebuild(&mut self.queue, &mut self.terminal);
        let rebuilt = self.terminal.rebuild(bytes, columns, lines, kept_rows);
        flushed || rebuilt
    }

    /// The nearest raw-frame or parser synchronized-update deadline.
    #[must_use]
    pub fn sync_deadline(&self) -> Option<Instant> {
        match (self.terminal.parser_sync_deadline(), self.queue.raw_sync_deadline()) {
            (Some(parser), Some(raw)) => Some(parser.min(raw)),
            (Some(only), None) | (None, Some(only)) => Some(only),
            (None, None) => None,
        }
    }
}

/// Everything the paint pass reads off a pane, republished after every change.
///
/// The projection exists so the renderer never waits on a [`PaneStream`]: a
/// firehose holds that lock for the length of a VTE parse, and a frame that had
/// to queue behind one is a dropped frame. Every field is captured from the
/// same grid state in one pass, so a paint can never mix a fresh grid with a
/// stale cursor or selection.
pub struct PaneFrame {
    /// Input routing follows the last complete frame, never a half-parsed replay.
    pub vi_mode: bool,
    pub mouse_modes: MouseModes,
    keyboard_mode: KeyboardMode,
    /// The grid snapshot the pane paints.
    pub content: Arc<Content>,
    /// CPU image scene captured at the same commit as the text projection.
    pub image_scene: Arc<CommittedImageScene>,
    /// Viewport measurements the overlay scrollbar sizes its thumb from.
    pub metrics: ScrollMetrics,
    /// The grid's eviction count at this capture, which absolute-row anchors
    /// are settled against before they are compared with [`Self::metrics`].
    pub evictions: Evictions,
    /// The active selection projected onto the painted viewport.
    pub selection_spans: Vec<SelectionSpan>,
    /// Cursor placement the IME anchors a composition on.
    pub cursor: CursorPlacement,
    /// Viewport geometry in cells, which reconnect reattaches panes at.
    pub dimensions: (usize, usize),
    /// The split-scroll gate the grid was last given, so the shell can tell
    /// whether this projection already reflects the gate it wants to push.
    pub split_scroll: SplitScrollEligibility,
    /// Whether the application is on the alternate screen, which a tab mirror
    /// scales instead of re-wrapping.
    pub alt_screen: bool,
    /// Scrollback rows above the viewport a tab mirror asked for, oldest first.
    pub history: Arc<Vec<Arc<Vec<Cell>>>>,
    /// How many such rows were requested, so a mirror asks again only to grow.
    pub history_rows: usize,
}

impl PaneFrame {
    fn capture(terminal: &DisplayOnlyTerminal) -> Self {
        Self {
            vi_mode: terminal.is_vi_mode(),
            mouse_modes: terminal.mouse_modes(),
            keyboard_mode: terminal.keyboard_mode(true),
            history: Arc::clone(&terminal.history),
            history_rows: terminal.history_rows,
            alt_screen: terminal.term.mode().contains(TermMode::ALT_SCREEN),
            content: terminal.content(),
            image_scene: terminal.image_scene(),
            metrics: terminal.scroll_metrics(),
            evictions: terminal.evictions(),
            selection_spans: terminal.selection_spans(),
            cursor: terminal.cursor_placement(),
            dimensions: terminal.dimensions(),
            split_scroll: terminal.split_scroll,
        }
    }
}

/// Local edits are idempotent: input is sent immediately, only its viewport
/// effects can wait for an in-flight parse. Never store input bytes here.
#[derive(Default)]
struct ViewEdits {
    clear_selection: bool,
    scroll_bottom: bool,
    dimensions: Option<(usize, usize)>,
    split_scroll: Option<SplitScrollEligibility>,
    history_rows: Option<usize>,
}

impl ViewEdits {
    // A render may repeat a request while the new frame is being captured.
    // An already-satisfied request must not restart that capture indefinitely.
    fn changes(&self, frame: &PaneFrame, selection_active: bool) -> bool {
        (self.clear_selection && selection_active)
            || (self.scroll_bottom && frame.content.display_offset != 0)
            || self.dimensions.is_some_and(|size| size != frame.dimensions)
            || self.split_scroll.is_some_and(|gate| gate != frame.split_scroll)
            || self.history_rows.is_some_and(|rows| rows != frame.history_rows)
    }

    fn apply(self, terminal: &mut DisplayOnlyTerminal) {
        if self.clear_selection {
            terminal.clear_selection();
        }
        if let Some((columns, lines)) = self.dimensions
            && terminal.dimensions() != (columns, lines)
        {
            terminal.resize(columns, lines);
        }
        if let Some(rows) = self.history_rows {
            terminal.set_history_rows(rows);
        }
        if let Some(eligibility) = self.split_scroll {
            terminal.set_split_scroll_eligibility(eligibility);
        }
        if self.scroll_bottom {
            terminal.scroll(Scroll::Bottom);
        }
    }
}

struct Publication {
    frame: Arc<PaneFrame>,
    sync_deadline: Option<Instant>,
    frames_queued: bool,
    selection_active: bool,
    pending: Option<ViewEdits>,
}

/// One pane: the parse pipeline plus the render projection published from it.
///
/// Held behind an [`Arc`] so a caller resolves the pane under the [`PaneGrids`]
/// lock and then works on it with that lock released — which is what keeps a
/// VTE parse off the registry and out of every other pane's way.
pub struct PaneGrid {
    stream: Mutex<PaneStream>,
    published: Mutex<Publication>,
}

impl PaneGrid {
    #[cfg(test)]
    fn new(columns: usize, lines: usize) -> Self {
        Self::with_scrollback(columns, lines, default_scrollback_lines())
    }

    fn with_scrollback(columns: usize, lines: usize, scrollback_lines: usize) -> Self {
        let terminal = DisplayOnlyTerminal::with_scrollback(columns, lines, scrollback_lines);
        let published = Arc::new(PaneFrame::capture(&terminal));
        Self {
            stream: Mutex::new(PaneStream { queue: SyncFrameQueue::default(), terminal }),
            published: Mutex::new(Publication {
                frame: published,
                sync_deadline: None,
                frames_queued: false,
                selection_active: false,
                pending: None,
            }),
        }
    }

    /// Whether a panic while this pane was being edited left it unusable.
    ///
    /// Every edit degrades a poisoned pane to a no-op, so such a pane stays
    /// frozen on its last published frame until it is replaced; see
    /// [`PaneGrids::forget_poisoned`].
    #[must_use]
    pub fn is_poisoned(&self) -> bool {
        self.stream.is_poisoned() || self.published.is_poisoned()
    }

    /// Runs `edit` against the pane's parse pipeline and republishes the
    /// projection the paint pass reads.
    ///
    /// `None` when the pane's lock is poisoned, matching how the rest of the
    /// client degrades a poisoned pane to a no-op instead of panicking the
    /// thread that touched it.
    ///
    /// The second result flags a local edit folded into this publication,
    /// even when the output itself didn't require a redraw.
    pub fn with_stream<R>(&self, edit: impl FnOnce(&mut PaneStream) -> R) -> Option<(R, bool)> {
        let Ok(mut stream) = self.stream.lock() else {
            tracing::warn!("pane stream mutex poisoned; dropping a grid update");
            return None;
        };
        let result = edit(&mut stream);
        Some((result, self.publish(stream)))
    }

    fn publish(&self, mut stream: MutexGuard<'_, PaneStream>) -> bool {
        let mut edited = false;
        loop {
            let frame = Arc::new(PaneFrame::capture(&stream.terminal));
            let Ok(mut published) = self.published.lock() else { return edited };
            let selection_active = stream.terminal.selection.range().is_some();
            if let Some(pending) =
                published.pending.take().filter(|edits| edits.changes(&frame, selection_active))
            {
                drop(published);
                pending.apply(&mut stream.terminal);
                edited = true;
                continue;
            }
            published.sync_deadline = stream.sync_deadline();
            published.frames_queued = stream.queue.has_frames();
            published.selection_active = selection_active;
            let previous = std::mem::replace(&mut published.frame, frame);
            // A contending request must either reach this pass or acquire the
            // idle stream itself. Release the stream before opening that gate.
            drop(stream);
            drop(published);
            drop(previous);
            return edited;
        }
    }

    /// Hand off to a busy publisher without waiting for its parse. The only
    /// reverse lock acquisition is a try-lock under the publication lock.
    fn edit_view(&self, edit: impl FnOnce(&mut ViewEdits)) {
        let Ok(mut published) = self.published.lock() else { return };
        let mut pending = published.pending.take().unwrap_or_default();
        edit(&mut pending);
        let Ok(mut stream) = self.stream.try_lock() else {
            published.pending = Some(pending);
            return;
        };
        drop(published);
        pending.apply(&mut stream.terminal);
        self.publish(stream);
    }

    /// Runs `edit` against the pane's grid. Shorthand for the common
    /// [`Self::with_stream`] that never touches the frame queue.
    pub fn with_terminal<R>(&self, edit: impl FnOnce(&mut DisplayOnlyTerminal) -> R) -> Option<R> {
        self.with_stream(|stream| edit(&mut stream.terminal)).map(|(result, _)| result)
    }

    /// Optional paint-time lookups can wait for the next publication.
    pub fn try_read<R>(&self, read: impl FnOnce(&mut DisplayOnlyTerminal) -> R) -> Option<R> {
        let mut stream = self.stream.try_lock().ok()?;
        let result = read(&mut stream.terminal);
        let published = self.published.lock().ok()?;
        if published.pending.is_some() {
            drop(published);
            self.publish(stream);
        } else {
            drop(stream);
        }
        Some(result)
    }

    /// The published render projection.
    #[must_use]
    pub fn frame(&self) -> Option<Arc<PaneFrame>> {
        self.published.lock().ok().map(|published| Arc::clone(&published.frame))
    }

    pub fn clear_selection(&self) -> bool {
        if !self.published.lock().is_ok_and(|published| published.selection_active) {
            return false;
        }
        self.edit_view(|pending| pending.clear_selection = true);
        true
    }

    pub fn scroll_bottom_for_input(&self) {
        self.edit_view(|pending| {
            pending.split_scroll = Some(SplitScrollEligibility::default());
            pending.scroll_bottom = true;
        });
    }

    pub fn resize(&self, dimensions: (usize, usize)) -> bool {
        // Even a matching old publication can be mid-reshape to replay geometry.
        if self.try_read(|terminal| terminal.dimensions()) == Some(dimensions) {
            return false;
        }
        self.edit_view(|pending| pending.dimensions = Some(dimensions));
        true
    }

    pub fn set_split_scroll_eligibility(&self, eligibility: SplitScrollEligibility) {
        self.edit_view(|pending| pending.split_scroll = Some(eligibility));
    }

    /// Publish `rows` of scrollback with every frame, or stop with `0`.
    pub fn set_history_rows(&self, rows: usize) {
        self.edit_view(|pending| pending.history_rows = Some(rows));
    }

    /// Opting out of Kitty leaves the published DEC modes intact.
    #[must_use]
    pub fn keyboard_mode(&self, keyboard_protocol_enhanced: bool) -> Option<KeyboardMode> {
        let mut mode = self.frame()?.keyboard_mode;
        if !keyboard_protocol_enhanced {
            mode.kitty = KittyFlags::legacy_set();
        }
        Some(mode)
    }

    /// The nearest raw-frame or parser synchronized-update deadline.
    #[must_use]
    pub fn sync_deadline(&self) -> Option<Instant> {
        self.published.lock().ok()?.sync_deadline
    }

    /// Whether committed bursts remain queued behind the pacer.
    #[must_use]
    pub fn has_queued_frames(&self) -> bool {
        self.published.lock().is_ok_and(|published| published.frames_queued)
    }

    /// Presents this pane's next queued burst, returning how many repaints that
    /// owes.
    ///
    /// One call is one redraw's worth of output. The emptiness check runs first
    /// so the common case — a pane the drain already caught up — costs a read
    /// lock rather than a republished projection.
    pub fn present_next_burst(&self) -> usize {
        if !self.has_queued_frames() {
            return 0;
        }
        self.with_stream(|stream| {
            usize::from(present_queued_burst(&mut stream.queue, &mut stream.terminal))
        })
        .map_or(0, |(redraws, edited)| redraws.max(usize::from(edited)))
    }

    /// Commits every synchronized update on this pane whose deadline has
    /// passed, returning how many repaints that owes.
    ///
    /// The parser side goes first so a raw frame flushed in the same pass lands
    /// after the bytes the parser was already holding, which is the order they
    /// arrived in. The flushed frame is presented under the same pacing every
    /// other committed burst is, so an expiry cannot jump the queue ahead of the
    /// frames already waiting on it.
    pub fn flush_expired_sync(&self, now: Instant) -> usize {
        if self.sync_deadline().is_none_or(|deadline| deadline > now) {
            return 0;
        }
        self.with_stream(|stream| {
            let mut redraws = usize::from(stream.terminal.flush_parser_sync_timeout(now));
            if stream.queue.flush_raw_timeout(now) {
                redraws +=
                    usize::from(present_queued_burst(&mut stream.queue, &mut stream.terminal));
            }
            redraws
        })
        .map_or(0, |(redraws, edited)| redraws.max(usize::from(edited)))
    }
}

/// One display grid per session, so a split window paints each pane from its
/// own terminal state instead of interleaving every pane into one grid.
///
/// Grids are created lazily: the first output batch for a session mints one at
/// the window's default geometry, and the pane layout resizes it as soon as it
/// knows how much of the window that session owns.
///
/// The registry's own lock guards the map, never a parse: callers take an
/// [`Arc<PaneGrid>`] out of it and release the registry before touching the
/// pane. Forgetting a session therefore never waits on the batch being parsed
/// into it — the removed handle simply outlives the map entry.
pub struct PaneGrids {
    /// Geometry a freshly minted grid starts at, before the pane layout has
    /// published a per-pane size for its session.
    default_columns: usize,
    default_lines: usize,
    /// Scrollback capacity a freshly minted grid is built with: the configured
    /// `terminal.scrollback_lines` once the window has read it.
    scrollback_lines: usize,
    grids: HashMap<SessionId, Arc<PaneGrid>>,
}

impl PaneGrids {
    /// Create an empty set whose grids default to `columns` x `lines`.
    pub fn new(columns: usize, lines: usize) -> Self {
        Self {
            default_columns: columns,
            default_lines: lines,
            scrollback_lines: default_scrollback_lines(),
            grids: HashMap::new(),
        }
    }

    /// Set the scrollback capacity later grids are built with, reporting
    /// whether it changed.
    ///
    /// Grids are minted lazily and outlive a config reload, so on a change the
    /// caller also applies the capacity to every live pane through
    /// [`DisplayOnlyTerminal::set_scrollback_lines`], with this lock released.
    pub fn set_scrollback_lines(&mut self, scrollback_lines: usize) -> bool {
        let changed = self.scrollback_lines != scrollback_lines;
        self.scrollback_lines = scrollback_lines;
        changed
    }

    /// Take a handle on `session_id`'s pane, creating it at the default
    /// geometry. Release the registry lock before using the handle.
    pub fn pane(&mut self, session_id: SessionId) -> Arc<PaneGrid> {
        let (columns, lines) = (self.default_columns, self.default_lines);
        let scrollback_lines = self.scrollback_lines;
        Arc::clone(self.grids.entry(session_id).or_insert_with(|| {
            Arc::new(PaneGrid::with_scrollback(columns, lines, scrollback_lines))
        }))
    }

    /// A handle on `session_id`'s pane only when one already exists, so a
    /// lookup for an exited session never recreates its grid.
    #[must_use]
    pub fn existing(&self, session_id: SessionId) -> Option<Arc<PaneGrid>> {
        self.grids.get(&session_id).map(Arc::clone)
    }

    /// Every live pane, so a caller can walk them all with the registry lock
    /// already released.
    #[must_use]
    pub fn entries(&self) -> Vec<(SessionId, Arc<PaneGrid>)> {
        self.grids.iter().map(|(id, pane)| (*id, Arc::clone(pane))).collect()
    }

    pub fn panes(&self) -> Vec<Arc<PaneGrid>> {
        self.grids.values().map(Arc::clone).collect()
    }

    /// The published projection for `session_id`, or `None` when no output has
    /// ever reached that session's pane.
    #[must_use]
    pub fn frame(&self, session_id: SessionId) -> Option<Arc<PaneFrame>> {
        self.grids.get(&session_id).and_then(|pane| pane.frame())
    }

    /// Current viewport geometry for `session_id`, when its grid exists.
    #[must_use]
    pub fn dimensions(&self, session_id: SessionId) -> Option<(usize, usize)> {
        self.frame(session_id).map(|frame| frame.dimensions)
    }

    /// The scrollbar viewport metrics for `session_id`, or `None` when that
    /// session has no grid yet (nothing to scroll, so nothing to draw).
    pub fn scroll_metrics(&self, session_id: SessionId) -> Option<ScrollMetrics> {
        self.frame(session_id).map(|frame| frame.metrics)
    }

    /// Drop an exited session's grid.
    pub fn forget(&mut self, session_id: SessionId) {
        self.grids.remove(&session_id);
    }

    /// Drop every grid a panic left poisoned and name the sessions, so the
    /// next lookup mints a fresh grid the server's repaint can fill.
    pub fn forget_poisoned(&mut self) -> Vec<SessionId> {
        let poisoned: Vec<SessionId> = self
            .grids
            .iter()
            .filter_map(|(session_id, pane)| pane.is_poisoned().then_some(*session_id))
            .collect();
        for session_id in &poisoned {
            self.grids.remove(session_id);
        }
        poisoned
    }
}

#[cfg(test)]
mod tests {
    use scribe_client::input::{KeyInput, KeyLocation, KeyState, KeyToken, NamedKey, encode};
    use scribe_common::config::SmartSelectionConfig;
    use scribe_common::protocol::PromptMarkKind;

    use super::*;
    use crate::session_lifecycle::{CommandMark, CommandStatus, PromptMarks};
    use crate::sync_frames::{SyncFrameQueue, drain_all_committed};

    /// A terminal holding `lines` numbered rows, the last one unterminated so
    /// the shell cursor sits on it exactly as it would after a prompt.
    fn terminal_with_numbered_lines(
        columns: usize,
        screen_lines: usize,
        lines: usize,
    ) -> DisplayOnlyTerminal {
        let mut terminal = DisplayOnlyTerminal::new(columns, screen_lines);
        let body = (1..=lines).map(|n| format!("l{n:02}")).collect::<Vec<_>>().join("\r\n");
        terminal.feed_output(body.as_bytes());
        terminal
    }

    fn pinned() -> SplitScrollEligibility {
        SplitScrollEligibility { scroll_pin_enabled: true, ai_provider_enabled: true }
    }

    fn assert_all_kitty_flags(flags: KittyFlags) {
        assert!(flags.disambiguate());
        assert!(flags.report_event_types());
        assert!(flags.report_alternate_keys());
        assert!(flags.report_all_keys());
        assert!(flags.report_associated_text());
    }

    // @lat: [[test#GPUI Client Headless Suites#GPUI Negotiated Keyboard Routing#Kitty set reset push and pop stay live]]
    #[test]
    fn kitty_set_reset_push_and_pop_stay_live() {
        let mut terminal = DisplayOnlyTerminal::new(20, 2);

        terminal.feed_output(b"\x1b[>31u");
        assert_all_kitty_flags(terminal.keyboard_mode(true).kitty);

        terminal.feed_output(b"\x1b[=4;3u");
        let reset = terminal.keyboard_mode(true).kitty;
        assert!(reset.disambiguate());
        assert!(reset.report_event_types());
        assert!(!reset.report_alternate_keys());
        assert!(reset.report_all_keys());
        assert!(reset.report_associated_text());

        terminal.feed_output(b"\x1b[>2u");
        let pushed = terminal.keyboard_mode(true).kitty;
        assert!(!pushed.disambiguate());
        assert!(pushed.report_event_types());
        assert!(!pushed.report_alternate_keys());
        assert!(!pushed.report_all_keys());
        assert!(!pushed.report_associated_text());

        terminal.feed_output(b"\x1b[<u");
        assert_all_kitty_flags(terminal.keyboard_mode(true).kitty);
    }

    // @lat: [[test#GPUI Client Headless Suites#GPUI Negotiated Keyboard Routing#Keyboard modes stay screen and pane local]]
    #[test]
    fn keyboard_modes_stay_screen_and_pane_local() {
        let mut first = DisplayOnlyTerminal::new(20, 2);
        let second = DisplayOnlyTerminal::new(20, 2);

        first.feed_output(b"\x1b[>1u");
        assert!(first.keyboard_mode(true).kitty.disambiguate());
        assert!(second.keyboard_mode(true).kitty.legacy());

        first.feed_output(b"\x1b[?1049h");
        assert!(first.keyboard_mode(true).kitty.legacy());
        first.feed_output(b"\x1b[>2u");
        assert!(first.keyboard_mode(true).kitty.report_event_types());

        first.feed_output(b"\x1b[?1049l");
        let main = first.keyboard_mode(true).kitty;
        assert!(main.disambiguate());
        assert!(!main.report_event_types());

        first.feed_output(b"\x1b[?1049h");
        let alternate = first.keyboard_mode(true).kitty;
        assert!(!alternate.disambiguate());
        assert!(alternate.report_event_types());
    }

    // @lat: [[test#GPUI Client Headless Suites#GPUI Negotiated Keyboard Routing#DEC modes survive the Kitty opt out]]
    #[test]
    fn dec_modes_survive_the_kitty_opt_out() {
        let mut terminal = DisplayOnlyTerminal::new(20, 2);
        terminal.feed_output(b"\x1b[>31u\x1b[?1h\x1b=");

        let enabled = terminal.keyboard_mode(true);
        assert_all_kitty_flags(enabled.kitty);
        assert!(enabled.app_cursor);
        assert!(enabled.app_keypad);

        let disabled = terminal.keyboard_mode(false);
        assert!(disabled.kitty.legacy());
        assert!(disabled.app_cursor);
        assert!(disabled.app_keypad);

        let arrow = KeyInput {
            token: KeyToken::Named(NamedKey::ArrowUp),
            base: None,
            text: None,
            modifiers: gpui::Modifiers::default(),
            location: KeyLocation::Standard,
            state: KeyState::Pressed,
        };
        let numpad = KeyInput {
            token: KeyToken::Char('1'),
            base: Some('1'),
            text: Some(String::from("1")),
            location: KeyLocation::Numpad,
            ..arrow.clone()
        };
        assert_eq!(encode(&arrow, disabled), Some(b"\x1bOA".to_vec()));
        assert_eq!(encode(&numpad, disabled), Some(b"\x1bOq".to_vec()));

        terminal.feed_output(b"\x1b[?1l\x1b>");
        let reset = terminal.keyboard_mode(false);
        assert!(!reset.app_cursor);
        assert!(!reset.app_keypad);
        assert_eq!(encode(&arrow, reset), Some(b"\x1b[A".to_vec()));
        assert_eq!(encode(&numpad, reset), Some(b"1".to_vec()));
    }

    // @lat: [[test#GPUI Terminal Viewport#Link lookup follows the scrolled viewport]]
    #[gpui::test]
    fn link_lookup_follows_the_scrolled_viewport() {
        let mut terminal = DisplayOnlyTerminal::new(40, 3);
        terminal.feed_output(b"see https://example.com/a\r\nrun ./build.sh\r\nplain");

        // Row 0 is the URL line: every cell of the URL resolves to one span
        // carrying the whole thing, and the words around it resolve to nothing.
        let link = terminal.link_at(ViewportPoint { row: 0, col: 6 }).expect("URL under the cell");
        assert!(matches!(link.kind, SpanKind::Url));
        assert_eq!(link.target, "https://example.com/a");
        assert_eq!(link.rows, vec![SelectionSpan { row: 0, start_col: 4, end_col: 24 }]);
        assert!(terminal.link_at(ViewportPoint { row: 0, col: 1 }).is_none());

        // A relative path is a Path, not a URL: the two open through different
        // routes, and only one of them is resolved against the pane's CWD.
        let path = terminal.link_at(ViewportPoint { row: 1, col: 6 }).expect("path under the cell");
        assert!(matches!(path.kind, SpanKind::Path));
        assert_eq!(path.target, "./build.sh");
        assert_eq!(path.rows, vec![SelectionSpan { row: 1, start_col: 4, end_col: 13 }]);

        // Push both lines into scrollback, then scroll one row back up. The same
        // viewport row now paints different content, so the lookup has to answer
        // for what is there now — a cache that outlived the scroll would still
        // hand back the URL that used to be on row 0.
        terminal.feed_output(b"\r\nmore\r\nlines");
        assert!(terminal.link_at(ViewportPoint { row: 0, col: 6 }).is_none());
        assert!(terminal.scroll(Scroll::Delta(1)));
        let scrolled =
            terminal.link_at(ViewportPoint { row: 0, col: 6 }).expect("path after the scroll");
        assert_eq!(scrolled.target, "./build.sh");
        assert_eq!(scrolled.rows, vec![SelectionSpan { row: 0, start_col: 4, end_col: 13 }]);
    }

    // @lat: [[test#GPUI Terminal Viewport#Content anchors expire after a content change]]
    #[test]
    fn content_revision_bumps_for_feed_scroll_and_resize() {
        let mut terminal = terminal_with_numbered_lines(20, 3, 5);

        let after_setup = terminal.content_revision();
        terminal.feed_output(b"\r\nl06");
        assert_eq!(terminal.content_revision(), after_setup + 1);

        let after_feed = terminal.content_revision();
        assert!(terminal.scroll(Scroll::Delta(1)));
        assert_eq!(terminal.content_revision(), after_feed + 1);

        let after_scroll = terminal.content_revision();
        terminal.resize(21, 3);
        assert_eq!(terminal.content_revision(), after_scroll + 1);
    }

    // @lat: [[test#GPUI Terminal Viewport#Content anchors expire after a content change]]
    #[test]
    fn content_revision_stays_stable_without_a_content_change() {
        let mut terminal = terminal_with_numbered_lines(20, 3, 5);
        let revision = terminal.content_revision();

        let _ = terminal.content();
        assert_eq!(terminal.dimensions(), (20, 3));
        terminal.begin_selection(ViewportPoint { row: 0, col: 0 }, SelectionMode::Cell);
        terminal.end_selection_drag();
        terminal.clear_selection();
        terminal.set_split_scroll_eligibility(pinned());

        assert_eq!(terminal.content_revision(), revision);
    }

    // @lat: [[test#GPUI Terminal Viewport#Content anchors expire after a content change]]
    #[test]
    fn content_anchor_round_trips_until_the_content_revision_changes() {
        let mut terminal = terminal_with_numbered_lines(20, 3, 5);
        assert!(terminal.scroll(Scroll::Delta(2)));
        let clicked = ViewportPoint { row: 1, col: 1 };

        let anchor = terminal.anchor_at(clicked).expect("visible click becomes an anchor");
        assert_eq!(anchor.abs_row, 1);
        assert_eq!(terminal.revalidate_anchor(anchor), Some(clicked));

        let revision = terminal.content_revision();
        terminal.feed_output(b"\r\nl06");
        assert_ne!(terminal.content_revision(), revision);
        assert_eq!(terminal.revalidate_anchor(anchor), None);
    }

    // @lat: [[test#GPUI Terminal Viewport#Scrolling paints scrollback and returns to the live bottom]]
    #[gpui::test]
    fn scrolling_paints_scrollback_and_returns_to_the_bottom() {
        let mut terminal = terminal_with_numbered_lines(20, 3, 5);
        // The unscrolled viewport is the live tail.
        assert_eq!(terminal.display_offset(), 0);
        assert_eq!(terminal.content().row_text(0).trim_end(), "l03");

        assert!(terminal.scroll(Scroll::Delta(2)));
        assert_eq!(terminal.display_offset(), 2);
        // Only a snapshot that honours the display offset can show these.
        assert_eq!(terminal.content().row_text(0).trim_end(), "l01");
        assert_eq!(terminal.content().row_text(2).trim_end(), "l03");

        // Scrolling past the oldest row is a no-op rather than a move.
        assert!(!terminal.scroll(Scroll::Delta(5)));

        assert!(terminal.scroll(Scroll::Bottom));
        assert_eq!(terminal.display_offset(), 0);
        assert_eq!(terminal.content().row_text(0).trim_end(), "l03");
    }

    // @lat: [[test#GPUI Terminal Viewport#Prompt marks anchor and scroll in absolute rows]]
    #[gpui::test]
    fn prompt_marks_anchor_and_scroll_in_absolute_rows() {
        let mut terminal = terminal_with_numbered_lines(20, 3, 5);
        // Five lines through a three-row screen leaves two rows of history and
        // the cursor on the last screen row.
        let anchor = terminal.prompt_anchor();
        assert_eq!(anchor.history, 2);
        assert_eq!(anchor.screen_lines, 3);
        assert_eq!(anchor.history + anchor.cursor_row, 4);
        // At the live bottom the viewport top is the first row after history.
        assert_eq!(terminal.viewport_top_abs(), 2);

        // Jumping to the absolute row of the oldest line puts it on top.
        assert!(terminal.scroll_to_abs(0));
        assert_eq!(terminal.viewport_top_abs(), 0);
        assert_eq!(terminal.content().row_text(0).trim_end(), "l01");
        // Re-issuing the same jump is a no-op rather than a redundant repaint.
        assert!(!terminal.scroll_to_abs(0));
        // And jumping back down lands on the row that mark named.
        assert!(terminal.scroll_to_abs(2));
        assert_eq!(terminal.content().row_text(0).trim_end(), "l03");
    }

    /// A 20x4 grid with eight rows of scrollback, fed `lines` numbered lines.
    fn small_ring_with_numbered_lines(lines: usize) -> DisplayOnlyTerminal {
        let mut terminal = DisplayOnlyTerminal::with_scrollback(20, 4, 8);
        let body = (1..=lines).map(|n| format!("l{n:04}")).collect::<Vec<_>>().join("\r\n");
        terminal.feed_output(body.as_bytes());
        terminal
    }

    /// The text of absolute row `abs_row`, read by scrolling it into view.
    fn text_at_abs(terminal: &mut DisplayOnlyTerminal, abs_row: usize) -> String {
        terminal.scroll_to_abs(abs_row);
        let row = abs_row.saturating_sub(terminal.viewport_top_abs());
        let text = terminal.content().row_text(row).trim_end().to_owned();
        terminal.scroll(Scroll::Bottom);
        text
    }

    // @lat: [[test#GPUI Terminal Viewport#A full ring counts the rows it evicts]]
    #[gpui::test]
    fn a_full_ring_counts_the_rows_it_evicts() {
        // Eleven lines leave seven rows of history: the ring is not full yet.
        let mut terminal = small_ring_with_numbered_lines(11);
        assert_eq!((terminal.history_size(), terminal.evictions().rows), (7, 0));

        // Forty lines push 36 rows through a ring that keeps eight.
        let mut saturated = small_ring_with_numbered_lines(40);
        assert_eq!(saturated.history_size(), 8, "the ring still holds the configured rows");
        assert_eq!(saturated.evictions().rows, 28);
        assert_eq!(text_at_abs(&mut saturated, 0), "l0029");

        // One frame far larger than the ring's headroom is still counted
        // exactly, because it is parsed in steps that cannot fill the ring.
        let big = small_ring_with_numbered_lines(5000);
        assert_eq!(big.history_size(), 8);
        assert_eq!(big.evictions().rows, 5000 - 4 - 8);

        // An explicit trim is reported by its caller, not counted here.
        assert_eq!(terminal.trim_history(4), 3);
        assert_eq!(terminal.evictions().rows, 0);
        assert_ne!(terminal.evictions().grid, saturated.evictions().grid);
    }

    // @lat: [[test#GPUI Terminal Viewport#Marks follow their rows after the ring saturates]]
    #[gpui::test]
    fn marks_follow_their_rows_after_the_ring_saturates() {
        let mut terminal = small_ring_with_numbered_lines(10);
        let mut marks = PromptMarks::new();
        let session = SessionId::new();
        // The cursor is on `l0010`: a prompt drawn there is marked on that row.
        marks.record(session, PromptMarkKind::PromptStart, None, terminal.prompt_anchor());
        let marked = marks.marks(session)[0].abs_pos;
        assert_eq!(text_at_abs(&mut terminal, marked), "l0010");

        // Six more lines fill the ring and evict four rows. The stored row is
        // now four rows too low until the marks settle against the grid.
        terminal.feed_output(b"\r\nl0011\r\nl0012\r\nl0013\r\nl0014\r\nl0015\r\nl0016");
        assert_eq!(terminal.evictions().rows, 4);
        assert_eq!(text_at_abs(&mut terminal, marked), "l0014", "the unsettled mark drifted");
        marks.settle_evictions(session, terminal.evictions());
        let settled = marks.marks(session)[0].abs_pos;
        assert_eq!(text_at_abs(&mut terminal, settled), "l0010");

        // A second prompt is recorded in the same space as the first.
        marks.record(session, PromptMarkKind::PromptStart, None, terminal.prompt_anchor());
        let rows: Vec<_> = marks.marks(session).iter().map(|mark| mark.abs_pos).collect();
        assert_eq!(text_at_abs(&mut terminal, rows[0]), "l0010");
        assert_eq!(text_at_abs(&mut terminal, rows[1]), "l0016");

        // Once `l0010` itself leaves the ring, its mark is retired.
        terminal.feed_output(b"\r\nl0017\r\nl0018\r\nl0019\r\nl0020\r\nl0021\r\nl0022");
        marks.settle_evictions(session, terminal.evictions());
        let left: Vec<_> = marks.marks(session).iter().map(|mark| mark.abs_pos).collect();
        assert_eq!(left.len(), 1);
        assert_eq!(text_at_abs(&mut terminal, left[0]), "l0016");
    }

    // @lat: [[test#GPUI Terminal Viewport#An uncountable eviction retires every mark]]
    #[gpui::test]
    fn an_uncountable_eviction_retires_every_mark() {
        let mut terminal = DisplayOnlyTerminal::with_scrollback(20, 24, 8);
        terminal.feed_output(b"prompt");
        let mut marks = PromptMarks::new();
        let session = SessionId::new();
        marks.record(session, PromptMarkKind::PromptStart, None, terminal.prompt_anchor());

        // `CSI 24 S` scrolls a whole screen in five bytes, so one parse step
        // can fill the ring and evict rows nothing counted.
        terminal.feed_output("\x1b[24S".repeat(200).as_bytes());
        assert_eq!(terminal.history_size(), 8);
        marks.settle_evictions(session, terminal.evictions());
        assert!(marks.marks(session).is_empty(), "a mark survived an eviction of unknown size");
    }

    const BEGIN_SYNC: &str = "\x1b[?2026h";
    const END_SYNC: &str = "\x1b[?2026l";

    /// `count` numbered lines, each ended by a line feed, starting at `first`.
    fn numbered_lines(first: usize, count: usize) -> String {
        let mut lines =
            (first..first + count).map(|n| format!("l{n:04}")).collect::<Vec<_>>().join("\r\n");
        lines.push_str("\r\n");
        lines
    }

    /// A 20x4 grid whose 2000-row ring is full, with a mark on its cursor row.
    fn full_ring_with_a_mark() -> (DisplayOnlyTerminal, PromptMarks, SessionId, String) {
        let mut terminal = DisplayOnlyTerminal::with_scrollback(20, 4, 2000);
        terminal.feed_output(numbered_lines(1, 2100).as_bytes());
        terminal.feed_output(b"prompt");
        assert_eq!(terminal.history_size(), 2000);
        let mut marks = PromptMarks::new();
        let session = SessionId::new();
        marks.record(session, PromptMarkKind::PromptStart, None, terminal.prompt_anchor());
        let marked = marks.marks(session)[0].abs_pos;
        let text = text_at_abs(&mut terminal, marked);
        assert_eq!(text, "prompt");
        (terminal, marks, session, text)
    }

    /// Where the one surviving mark sits after settling, and the text there.
    fn settled_mark(
        terminal: &mut DisplayOnlyTerminal,
        marks: &mut PromptMarks,
        session: SessionId,
    ) -> Option<String> {
        marks.settle_evictions(session, terminal.evictions());
        let row = marks.marks(session).first()?.abs_pos;
        Some(text_at_abs(terminal, row))
    }

    // @lat: [[test#GPUI Terminal Viewport#A synchronized update is counted through a full ring]]
    #[gpui::test]
    fn a_synchronized_update_is_counted_through_a_full_ring() {
        let (mut terminal, mut marks, session, text) = full_ring_with_a_mark();
        let before = terminal.evictions().rows;
        // The parser holds the update back and replays all 600 lines in the
        // step that ends it: more rows than the ring's headroom in one step.
        let update = format!("\r\n{BEGIN_SYNC}{}{END_SYNC}", numbered_lines(3000, 599));
        terminal.feed_output(update.as_bytes());
        assert_eq!(terminal.history_size(), 2000);
        assert_eq!(terminal.evictions().rows, before + 600);
        assert_eq!(settled_mark(&mut terminal, &mut marks, session), Some(text));
    }

    // @lat: [[test#GPUI Terminal Viewport#A synchronized update is counted through a full ring]]
    #[gpui::test]
    fn a_step_that_leaves_the_alternate_screen_is_counted() {
        let (mut terminal, mut marks, session, text) = full_ring_with_a_mark();
        let before = terminal.evictions().rows;
        terminal.feed_output(b"\x1b[?1049h");
        // One short frame that returns to the primary screen and then scrolls
        // 600 rows through its full ring. Sized by the alternate screen's empty
        // history, it would be parsed in a single step.
        let frame = format!("\x1b[?1049l{}", "\n".repeat(600));
        terminal.feed_output(frame.as_bytes());
        assert_eq!(terminal.evictions().rows, before + 600);
        assert_eq!(settled_mark(&mut terminal, &mut marks, session), Some(text));
    }

    // @lat: [[test#GPUI Terminal Viewport#A synchronized update is counted through a full ring]]
    #[gpui::test]
    fn an_update_larger_than_the_ring_retires_the_marks_it_evicted() {
        let mut terminal = small_ring_with_numbered_lines(40);
        let mut marks = PromptMarks::new();
        let session = SessionId::new();
        marks.record(session, PromptMarkKind::PromptStart, None, terminal.prompt_anchor());
        // Six hundred lines through a ring of eight rows under a four-row
        // screen: the marked row is long gone, whatever the exact count.
        let update = format!("\r\n{BEGIN_SYNC}{}{END_SYNC}", numbered_lines(3000, 599));
        terminal.feed_output(update.as_bytes());
        assert_eq!(terminal.history_size(), 8);
        assert_eq!(settled_mark(&mut terminal, &mut marks, session), None);
    }

    // @lat: [[test#GPUI Terminal Viewport#A synchronized update is counted through a full ring]]
    #[gpui::test]
    fn a_replay_past_the_widening_cap_retires_the_marks() {
        let replay = |lines: usize| {
            let mut terminal = DisplayOnlyTerminal::with_scrollback(20, 4, 6000);
            terminal.feed_output(numbered_lines(1, 6100).as_bytes());
            terminal.feed_output(b"prompt");
            let mut marks = PromptMarks::new();
            let session = SessionId::new();
            marks.record(session, PromptMarkKind::PromptStart, None, terminal.prompt_anchor());
            let update = format!("\r\n{BEGIN_SYNC}{}{END_SYNC}", numbered_lines(7000, lines - 1));
            terminal.feed_output(update.as_bytes());
            assert_eq!(terminal.history_size(), 6000);
            settled_mark(&mut terminal, &mut marks, session)
        };
        // Within the headroom plus the cap the count is exact, and the mark is
        // still in the ring: 2,500 rows of 6,000 left it behind.
        assert_eq!(replay(2500).as_deref(), Some("prompt"));
        // Past it the ring fills. The marked row is still there, but the count
        // is unknown, so the mark is retired rather than left on a wrong row,
        // and the ring was never grown past the cap to find out.
        assert_eq!(replay(3000), None);
    }

    // @lat: [[test#GPUI Terminal Viewport#A timed-out synchronized update is trimmed and counted]]
    #[gpui::test]
    fn a_timed_out_synchronized_update_is_trimmed_and_counted() {
        let (mut terminal, mut marks, session, text) = full_ring_with_a_mark();
        let before = terminal.evictions().rows;
        // The update never ends; its bytes are replayed when it times out.
        let update = format!("\r\n{BEGIN_SYNC}{}", numbered_lines(3000, 599));
        terminal.feed_output(update.as_bytes());
        assert_eq!(
            terminal.evictions().rows,
            before + 1,
            "only the line feed ahead of it scrolled"
        );
        let later = Instant::now() + std::time::Duration::from_secs(1);
        assert!(terminal.flush_parser_sync_timeout(later));
        assert_eq!(terminal.history_size(), 2000, "the replay left rows over the configured size");
        assert_eq!(terminal.scroll_metrics().history_size, 2000);
        assert_eq!(terminal.evictions().rows, before + 600);
        assert_eq!(settled_mark(&mut terminal, &mut marks, session), Some(text));

        // The same with no scrollback at all.
        let mut bare = DisplayOnlyTerminal::with_scrollback(20, 4, 0);
        bare.feed_output(format!("{BEGIN_SYNC}{}", numbered_lines(1, 100)).as_bytes());
        assert!(bare.flush_parser_sync_timeout(later));
        assert_eq!(bare.history_size(), 0);
    }

    // @lat: [[client#GPUI Client Spike#Per-Pane Grids And Sizing#Scrollback capacity]]
    #[gpui::test]
    fn shrinking_hidden_primary_history_keeps_prompt_marks_on_their_rows() {
        let (mut terminal, mut marks, session, text) = full_ring_with_a_mark();
        let before = terminal.evictions().rows;
        terminal.feed_output(b"\x1b[?1049h\x1b[Heditor");
        assert_eq!(terminal.set_scrollback_lines(10), 0);
        assert!(terminal.visible_text().contains("editor"));
        terminal.feed_output(b"\x1b[?1049l\r\nnext");
        assert_eq!(terminal.history_size(), 10);
        assert_eq!(terminal.evictions().rows, before + 1991);
        assert_eq!(settled_mark(&mut terminal, &mut marks, session), Some(text.clone()));

        // Only the capacity in force on return counts, and it applies to rows
        // printed in the same step as the exit.
        terminal.feed_output(b"\x1b[?1049h");
        assert_eq!(terminal.set_scrollback_lines(0), 0);
        assert_eq!(terminal.set_scrollback_lines(3000), 0);
        terminal.feed_output(format!("\x1b[?1049l{}", "\r\n".repeat(600)).as_bytes());
        assert_eq!(terminal.evictions().rows, before + 1991);
        assert_eq!(settled_mark(&mut terminal, &mut marks, session), Some(text));
        terminal.feed_output(numbered_lines(1, 4000).as_bytes());
        assert_eq!(terminal.history_size(), 3000, "the new capacity is in force");
    }

    // @lat: [[client#GPUI Client Spike#Per-Pane Grids And Sizing#Scrollback capacity]]
    #[gpui::test]
    fn vi_motion_is_safe_immediately_after_history_shrinks() {
        for reload in [true, false] {
            let mut terminal = DisplayOnlyTerminal::with_scrollback(20, 4, 5000);
            terminal.feed_output(numbered_lines(1, 5100).as_bytes());
            terminal.toggle_vi_mode();
            terminal.scroll(Scroll::Top);
            terminal.vi_motion(ViMotion::High);
            assert_eq!(vi_mode::vi_cursor(&terminal.term).row, -5000);
            let dropped =
                if reload { terminal.set_scrollback_lines(0) } else { terminal.trim_history(0) };
            assert_eq!(dropped, 5000);
            assert_eq!(terminal.display_offset(), 0);
            assert!(terminal.content().vi_cursor.is_some());
            terminal.vi_motion(ViMotion::Right);
            assert_eq!(vi_mode::vi_cursor(&terminal.term).row, 0);
        }
    }

    // @lat: [[test#GPUI Terminal Viewport#The viewport and the vi cursor stay inside the history]]
    #[gpui::test]
    fn the_viewport_and_the_vi_cursor_stay_inside_the_history() {
        // A vi cursor at the top of a viewport scrolled to the oldest row.
        let mut terminal = small_ring_with_numbered_lines(40);
        terminal.toggle_vi_mode();
        terminal.scroll(Scroll::Top);
        terminal.vi_motion(ViMotion::High);
        let oldest = |grid: &DisplayOnlyTerminal| -grid_i32(grid.history_size());
        assert_eq!(vi_mode::vi_cursor(&terminal.term).row, oldest(&terminal));
        // Output scrolls through the full ring. Alacritty carries the viewport
        // and the cursor up with it, into rows the trim then drops.
        terminal.feed_output(b"\r\nmore\r\nrows\r\nhere");
        assert_eq!(terminal.history_size(), 8);
        assert_eq!(vi_mode::vi_cursor(&terminal.term).row, oldest(&terminal));
        assert_eq!(terminal.display_offset(), 8);
        // The cursor is on a painted row and can move.
        terminal.vi_motion(ViMotion::Right);
        assert!(terminal.content().vi_cursor.is_some());

        // A scroll inside a region that does not start at the top row adds no
        // history, but still raises the offset of a scrolled viewport.
        let mut region = small_ring_with_numbered_lines(40);
        region.scroll(Scroll::Top);
        assert_eq!(region.display_offset(), 8);
        region.feed_output(b"\x1b[2;4r\x1b[4;1H\n\n\n");
        assert_eq!(region.history_size(), 8);
        assert!(region.display_offset() <= region.history_size(), "the viewport left the history");
    }

    // @lat: [[test#GPUI Terminal Viewport#A live drag survives output through a full ring]]
    #[gpui::test]
    fn a_live_drag_survives_output_through_a_full_ring() {
        let mut terminal = small_ring_with_numbered_lines(40);
        // A drag in progress while output streams through the full ring: the
        // counted trim must not drop the selection the way an explicit one does.
        terminal.scroll(Scroll::Top);
        terminal.begin_selection(ViewportPoint { row: 0, col: 0 }, SelectionMode::Word);
        let evicted = terminal.evictions().rows;
        terminal.feed_output(b"\r\nmore\r\nrows");
        assert_eq!(terminal.evictions().rows, evicted + 2);
        assert!(terminal.has_selection());
        assert_eq!(terminal.selection_text().as_deref(), Some("l0031"));
    }

    // @lat: [[test#GPUI Terminal Viewport#Scrollback trim drops rows and shifts marks]]
    #[gpui::test]
    fn scrollback_trim_drops_rows_and_shifts_marks() {
        let mut terminal = terminal_with_numbered_lines(20, 3, 12);
        // Twelve lines through a three-row screen leaves nine rows of history.
        assert_eq!(terminal.history_size(), 9);
        let mut marks = PromptMarks::new();
        let session = SessionId::new();
        for row in [2usize, 6, 8] {
            marks.record(
                session,
                PromptMarkKind::PromptStart,
                None,
                PromptAnchor { history: row, screen_lines: 3, ..PromptAnchor::default() },
            );
        }

        // Trimming back to four rows drops the five oldest, and the surviving
        // rows really are gone from the grid, not merely renumbered.
        let dropped = terminal.trim_history(4);
        assert_eq!(dropped, 5);
        assert_eq!(terminal.history_size(), 4);
        assert_eq!(terminal.scroll_metrics().history_size, 4);
        terminal.scroll_to_abs(0);
        assert_eq!(terminal.content().row_text(0).trim_end(), "l06");

        // The two marks below the cut shift down by the drop; the one inside it
        // (row 2 of 9, now gone) is retired, because the row it named no longer
        // exists to jump to or tick.
        marks.on_trim(session, dropped);
        assert_eq!(
            marks.marks(session),
            [
                CommandMark { abs_pos: 1, status: CommandStatus::Unknown },
                CommandMark { abs_pos: 3, status: CommandStatus::Unknown },
            ]
        );

        // A trim that keeps everything the grid already holds is a no-op.
        assert_eq!(terminal.trim_history(9), 0);
    }

    // @lat: [[test#GPUI Terminal Viewport#Split-scroll pins the live rows under the scrollback]]
    #[gpui::test]
    fn split_scroll_pins_live_rows_under_scrollback() {
        let mut terminal = terminal_with_numbered_lines(20, 8, 12);
        terminal.scroll(Scroll::Delta(4));
        // The gate is closed until the shell says the pane is an eligible AI
        // pane, so a plain scrolled pane paints one contiguous region.
        assert_eq!(terminal.pin_rows(), 0);
        assert_eq!(terminal.content().row_text(7).trim_end(), "l08");

        assert!(terminal.set_split_scroll_eligibility(pinned()));
        let content = terminal.content();
        assert_eq!(content.pin_rows, 5);
        // Top three rows are scrollback at the current offset...
        assert_eq!(content.row_text(0).trim_end(), "l01");
        assert_eq!(content.row_text(2).trim_end(), "l03");
        // ...and the pinned tail is the live screen, ending on the cursor row,
        // which is what keeps an AI tool's prompt composable while scrolled.
        assert_eq!(content.row_text(3).trim_end(), "l08");
        assert_eq!(content.row_text(7).trim_end(), "l12");

        // Closing the gate restores the single scrolled region.
        assert!(terminal.set_split_scroll_eligibility(SplitScrollEligibility::default()));
        assert_eq!(terminal.pin_rows(), 0);
        assert_eq!(terminal.content().row_text(7).trim_end(), "l08");
    }

    // @lat: [[test#GPUI Terminal Viewport#A pinned row repaints when its line changes]]
    #[test]
    fn a_pinned_row_repaints_when_its_line_changes() {
        let mut terminal = terminal_with_numbered_lines(20, 8, 12);
        terminal.scroll(Scroll::Delta(4));
        assert!(terminal.set_split_scroll_eligibility(pinned()));
        let before = terminal.content();

        // Line 7 sits below the scrolled viewport, where Alacritty reports no
        // damage, and the pin shows it on row 7.
        terminal.feed_output(b"\rnew");
        let after = terminal.content();
        assert_eq!(after.row_text(7).trim_end(), "new");
        assert_eq!(after.display_offset, 4);
        assert!(before.rows.iter().zip(&after.rows).take(7).all(|(a, b)| Arc::ptr_eq(a, b)));

        // With the cursor on line 0 the pin starts above the oldest line and
        // repeats it. A trim changes which line that is, and damages nothing.
        terminal.feed_output(b"\x1b[H");
        assert_eq!(terminal.content().row_text(3).trim_end(), "l01");
        terminal.trim_history(2);
        assert_eq!(terminal.content().row_text(3).trim_end(), "l03");
    }

    // @lat: [[test#GPUI Terminal Viewport#Mirror history is reread only when its lines may have changed]]
    #[test]
    fn mirror_history_is_reread_only_when_its_lines_may_have_changed() {
        let text = |pane: &DisplayOnlyTerminal| {
            let row = |cells: &Arc<Vec<Cell>>| cells.iter().map(|cell| cell.c).collect::<String>();
            pane.history.iter().map(|cells| row(cells).trim_end().to_owned()).collect::<Vec<_>>()
        };
        let mut terminal = terminal_with_numbered_lines(20, 3, 6);
        terminal.set_history_rows(3);
        assert_eq!(text(&terminal), ["l01", "l02", "l03"]);

        let before = Arc::clone(&terminal.history);
        terminal.feed_output(b"\rnew");
        assert!(before.iter().zip(terminal.history.iter()).all(|(a, b)| Arc::ptr_eq(a, b)));

        terminal.feed_output(b"\r\nl07");
        assert_eq!(text(&terminal), ["l02", "l03", "l04"]);

        // The same history size and eviction count, over different rows.
        terminal.feed_output(b"\x1b[3J\r\nn08\r\nn09\r\nn10\r\nn11");
        assert_eq!(text(&terminal), ["new", "l07", "n08"]);

        // Overwriting a wide character that wrapped onto line 0 changes the
        // newest history row, without damage.
        let wide = format!("\x1b[2J\x1b[3;1H{}\u{6f22}\r\n\n", "a".repeat(19));
        terminal.feed_output(wide.as_bytes());
        let spacer = |pane: &DisplayOnlyTerminal| {
            pane.history[2][19].flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
        };
        assert!(spacer(&terminal));
        terminal.feed_output(b"\x1b[Hx");
        assert!(!spacer(&terminal));
    }

    // @lat: [[test#GPUI Terminal Viewport#A selection inside the pin highlights the row it copies]]
    #[gpui::test]
    fn a_selection_inside_the_pin_highlights_the_row_it_copies() {
        let mut terminal = terminal_with_numbered_lines(20, 8, 12);
        terminal.scroll(Scroll::Delta(4));
        assert!(terminal.set_split_scroll_eligibility(pinned()));

        // Row 3 is the first pinned row and shows the live line `l08`. The
        // plain offset used to paint this highlight on row 7, over `l12`.
        terminal.begin_selection(ViewportPoint { row: 3, col: 0 }, SelectionMode::Word);
        assert_eq!(terminal.selection_text().as_deref(), Some("l08"));
        assert_eq!(
            terminal.selection_spans(),
            [SelectionSpan { row: 3, start_col: 0, end_col: 2 }]
        );

        // The last pinned row used to project past the bottom and paint nothing.
        terminal.begin_selection(ViewportPoint { row: 7, col: 0 }, SelectionMode::Word);
        assert_eq!(terminal.selection_text().as_deref(), Some("l12"));
        assert_eq!(
            terminal.selection_spans(),
            [SelectionSpan { row: 7, start_col: 0, end_col: 2 }]
        );

        // A drag from the last scrolled row into the pin selects `l03..=l08`.
        // The lines between them sit behind the pin, so only the two rows that
        // show a selected line are painted, not the pinned rows below.
        terminal.begin_selection(ViewportPoint { row: 2, col: 0 }, SelectionMode::Cell);
        terminal.extend_selection(ViewportPoint { row: 3, col: 2 });
        assert_eq!(terminal.selection_text().as_deref(), Some("l03\nl04\nl05\nl06\nl07\nl08"));
        assert_eq!(
            terminal.selection_spans(),
            [
                SelectionSpan { row: 2, start_col: 0, end_col: 19 },
                SelectionSpan { row: 3, start_col: 0, end_col: 2 },
            ]
        );
    }

    // @lat: [[test#GPUI Terminal Viewport#The pin keeps the live cursor a composition target]]
    #[gpui::test]
    fn the_pin_keeps_the_live_cursor_a_composition_target() {
        let mut terminal = terminal_with_numbered_lines(20, 8, 12);
        let history = terminal.history_size();
        let bottom = terminal.cursor_placement();
        assert_eq!(bottom.live, Some(LiveSpan { first_row: 0, top_abs_row: history, rows: 8 }));
        assert_eq!(bottom.live.and_then(|live| live.row_of(bottom.abs_row)), Some(7));

        // Plain scrollback hides the live screen, so nothing is composed over it.
        terminal.scroll(Scroll::Delta(4));
        assert_eq!(terminal.cursor_placement().live, None);

        // The pin shows the live lines 3..=7 on rows 3..=7 and ends on the
        // cursor, which is where a composition has to be drawn.
        assert!(terminal.set_split_scroll_eligibility(pinned()));
        let pinned_placement = terminal.cursor_placement();
        let live = pinned_placement.live.expect("the pin is live");
        assert_eq!(live, LiveSpan { first_row: 3, top_abs_row: history + 3, rows: 5 });
        assert_eq!(live.row_of(pinned_placement.abs_row), Some(7));
        assert_eq!(live.row_of(history + 2), None, "a line behind the pin is not on screen");
    }

    // @lat: [[test#GPUI Terminal Viewport#The pin keeps the live cursor a composition target]]
    #[test]
    fn a_pin_reaching_above_the_oldest_line_starts_below_it() {
        // Five pinned rows on rows 3..=7 that would start two lines above the
        // only history row: the first row shows no line of its own.
        let live = LiveRows { first_row: 3, first_line: -2, rows: 5 };
        let span = LiveSpan::new(live, 1);
        assert_eq!(span, LiveSpan { first_row: 4, top_abs_row: 0, rows: 4 });
        assert_eq!(span.row_of(0), Some(4));
        assert_eq!(LiveSpan::new(live, 6), LiveSpan { first_row: 3, top_abs_row: 4, rows: 5 });
    }

    // @lat: [[test#GPUI Terminal Viewport#Vi mode publishes a cursor the paint path can draw]]
    #[gpui::test]
    fn vi_mode_publishes_a_viewport_cursor() {
        let mut terminal = terminal_with_numbered_lines(20, 4, 3);
        assert!(!terminal.is_vi_mode());
        assert!(terminal.content().vi_cursor.is_none());

        terminal.toggle_vi_mode();
        assert!(terminal.is_vi_mode());
        let start = terminal.content().vi_cursor.expect("vi mode publishes a cursor");

        terminal.vi_motion(ViMotion::Up);
        let moved = terminal.content().vi_cursor.expect("the cursor survives a motion");
        assert_eq!(moved.row + 1, start.row);
        assert_eq!(moved.col, start.col);

        terminal.toggle_vi_mode();
        assert!(terminal.content().vi_cursor.is_none());
    }

    // @lat: [[test#GPUI Terminal Viewport#Smart selection resolves through the scrolled viewport]]
    #[gpui::test]
    fn smart_selection_resolves_through_the_scrolled_viewport() {
        let rules = CompiledSmartSelection::compile(&SmartSelectionConfig::default());
        let mut terminal = DisplayOnlyTerminal::new(60, 3);
        terminal.feed_output(b"visit https://example.com/spec now\r\ntwo\r\nthree\r\nfour");

        // The URL scrolled into history; addressing it needs the viewport row
        // to be resolved against the display offset, not the live screen.
        assert!(terminal.scroll(Scroll::Delta(1)));
        let hits = terminal.smart_selection_actions(&rules, ViewportPoint { row: 0, col: 10 });
        let uri = hits.iter().find(|hit| hit.rule_name == "URI").expect("the URI rule matched");
        assert_eq!(uri.text, "https://example.com/spec");

        // Blank space matches no actionable rule, so an ordinary right-click
        // over an empty pane still gets a plain menu.
        assert!(
            terminal.smart_selection_actions(&rules, ViewportPoint { row: 2, col: 50 }).is_empty()
        );
    }

    // @lat: [[test#GPUI Terminal Viewport#A repaint clears a selection but not a live drag]]
    #[gpui::test]
    fn a_repaint_clears_a_selection_but_not_a_live_drag() {
        let mut terminal = DisplayOnlyTerminal::new(40, 4);
        terminal.feed_output(b"\x1b[?1049h\x1b[?1000h\x1b[H\x1b[2Jexpanded body text\r\ncollapse");
        terminal.begin_selection(ViewportPoint { row: 0, col: 0 }, SelectionMode::Line);
        terminal.extend_selection(ViewportPoint { row: 0, col: 17 });
        assert_eq!(terminal.selection_text().as_deref(), Some("expanded body text"));

        // A repaint landing while the pointer is still down must not erase the
        // selection the drag itself is still building.
        terminal.feed_output(b"\r\nmore output arrives while the drag is still live");
        assert!(terminal.has_selection());

        // Release: `TerminalView::release_over_grid` clears the drag guard
        // unconditionally, even on a gesture whose release a mouse-tracking
        // application claimed before `finish_selection` ever ran.
        terminal.end_selection_drag();

        // pi's `collapse` control takes an unmodified click, so
        // `TerminalView::press_grid` forwards it to the mouse-tracking
        // application instead of starting a new selection (Shift is required
        // for that) — the completed selection above is still sitting over row
        // 0 when pi's own redraw lands.
        terminal.feed_output(
            b"\x1b[H\x1b[2Jtool . bash . cd /somewhere\r\ntool . bash . cd /elsewhere",
        );
        assert!(!terminal.has_selection());
        // The `copy` chord and context-menu Copy both read through
        // `selection_text()`, so this also proves neither can hand back the old
        // highlight's text after the repaint.
        assert_eq!(terminal.selection_text(), None);
    }

    // @lat: [[test#GPUI Terminal Viewport#A scrollback trim drops a selection it can no longer address]]
    #[gpui::test]
    fn a_scrollback_trim_drops_a_selection_it_can_no_longer_address() {
        let mut terminal = terminal_with_numbered_lines(20, 3, 12);
        assert_eq!(terminal.history_size(), 9);

        // Select the oldest surviving line, up in scrollback.
        assert!(terminal.scroll_to_abs(0));
        terminal.begin_selection(ViewportPoint { row: 0, col: 0 }, SelectionMode::Line);
        terminal.end_selection_drag();
        assert_eq!(terminal.selection_text().as_deref(), Some("l01"));

        // The server-driven trim this mirrors (an AI session's suppressed ED 3)
        // drops exactly the rows the selection is anchored in.
        let dropped = terminal.trim_history(4);
        assert_eq!(dropped, 5);
        assert!(!terminal.has_selection());
        assert_eq!(terminal.selection_text(), None);
    }

    // @lat: [[test#GPUI Terminal Viewport#The display ring follows the configured scrollback]]
    #[gpui::test]
    fn display_ring_honours_configured_scrollback() {
        let numbered =
            |count: usize| (1..=count).map(|n| format!("l{n:05}")).collect::<Vec<_>>().join("\r\n");

        // A small capacity caps the ring well below the library default.
        let mut small = DisplayOnlyTerminal::with_scrollback(20, 3, 50);
        small.feed_output(numbered(200).as_bytes());
        assert_eq!(small.history_size(), 50);

        // A trim regrows the ring to the configured capacity, not the default.
        assert_eq!(small.trim_history(4), 46);
        small.feed_output(numbered(200).as_bytes());
        assert_eq!(small.history_size(), 50);

        // A live shrink drops the oldest rows and reports how many went, with
        // the selection anchored in them; a live grow drops nothing.
        assert!(small.scroll_to_abs(0));
        small.begin_selection(ViewportPoint { row: 0, col: 0 }, SelectionMode::Line);
        small.end_selection_drag();
        assert_eq!(small.set_scrollback_lines(10), 40);
        assert_eq!(small.history_size(), 10);
        assert!(!small.has_selection());
        assert_eq!(small.set_scrollback_lines(10), 0);
        assert_eq!(small.set_scrollback_lines(60), 0);
        small.feed_output(numbered(200).as_bytes());
        assert_eq!(small.history_size(), 60);

        // A large capacity is not silently capped at the library default.
        let default_cap = default_scrollback_lines();
        let mut large = DisplayOnlyTerminal::with_scrollback(20, 3, default_cap + 500);
        large.feed_output(numbered(default_cap + 400).as_bytes());
        assert!(large.history_size() > default_cap);
    }

    // @lat: [[test#GPUI Terminal Viewport#A resize drops a selection it can no longer address]]
    #[gpui::test]
    fn a_resize_drops_a_selection_it_can_no_longer_address() {
        let mut terminal = DisplayOnlyTerminal::new(40, 4);
        terminal.feed_output(b"expanded body text");

        // A triple-click line selection ends on the last column, 39.
        terminal.begin_selection(ViewportPoint { row: 0, col: 0 }, SelectionMode::Line);
        terminal.end_selection_drag();
        assert_eq!(terminal.selection_text().as_deref(), Some("expanded body text"));

        // Half the columns go, so the range ends on a cell no row still has.
        terminal.resize(20, 4);
        assert!(!terminal.has_selection());
        assert_eq!(terminal.selection_text(), None);

        // A live drag is no exception, and neither is the reshape an
        // authoritative rebuild performs: both ranges are in the old geometry.
        terminal.begin_selection(ViewportPoint { row: 0, col: 0 }, SelectionMode::Line);
        assert!(terminal.has_selection());
        terminal.resize(10, 4);
        assert!(!terminal.has_selection());

        terminal.begin_selection(ViewportPoint { row: 0, col: 0 }, SelectionMode::Line);
        assert!(terminal.has_selection());
        assert!(terminal.rebuild(b"", 8, 4, usize::MAX));
        assert!(!terminal.has_selection());
        terminal.end_selection_drag();
        assert_eq!(terminal.selection_text(), None);
    }

    // @lat: [[test#GPUI Terminal Viewport#A parser sync timeout clears a selection]]
    #[gpui::test]
    fn a_parser_sync_timeout_clears_a_selection() {
        let mut terminal = DisplayOnlyTerminal::new(40, 3);
        terminal.feed_output(b"before the update");
        terminal.feed_output(b"\x1b[?2026h\x1b[H\x1b[2Jheld");
        let deadline = terminal.parser_sync_deadline().expect("parser sync armed");

        // The update is still held back, so the old row is what gets selected.
        terminal.begin_selection(ViewportPoint { row: 0, col: 0 }, SelectionMode::Line);
        terminal.end_selection_drag();
        assert_eq!(terminal.selection_text().as_deref(), Some("before the update"));

        // The flush repaints that row without a committed frame ever arriving.
        assert!(terminal.flush_parser_sync_timeout(deadline));
        assert!(!terminal.has_selection());
        assert_eq!(terminal.selection_text(), None);
    }

    // @lat: [[test#GPUI Sync Frame Queue#Split sync frame reaches terminal whole]]
    #[gpui::test]
    fn split_sync_frame_renders_committed_content() {
        let mut terminal = DisplayOnlyTerminal::new(40, 3);
        let mut queue = SyncFrameQueue::default();

        // A synchronized-update frame chunked across four IPC messages: the
        // BSU escape is split mid-sequence, the body straddles two messages,
        // and the ESU arrives last. The terminal must never see a torn frame.
        queue.queue_output_frames(b"\x1b[?20");
        queue.queue_output_frames(b"26hhello");
        queue.queue_output_frames(b" world");
        queue.queue_output_frames(b"\x1b[?2026l");

        let summary = drain_all_committed(&mut queue, &mut terminal);
        assert!(summary.needs_redraw);
        assert!(terminal.visible_text().starts_with("hello world"));
        assert!(terminal.parser_sync_deadline().is_none());
    }

    // @lat: [[test#GPUI Sync Frame Queue#Advancing a frame defers the snapshot]]
    #[gpui::test]
    fn advancing_frames_holds_the_snapshot_until_published() {
        let mut terminal = DisplayOnlyTerminal::new(20, 4);
        terminal.feed_output(b"first");
        let published = terminal.content();

        // Two frames the pacer would drain through on its way to the third:
        // the grid takes them, the snapshot every reader holds does not move.
        terminal.advance_output(b"\r\nsecond");
        terminal.advance_output(b"\r\nthird");
        assert!(Arc::ptr_eq(&published, &terminal.content()), "no rebuild for a skipped frame");
        assert_eq!(published.row_text(1).trim_end(), "");

        // Publishing once catches the snapshot up to everything advanced since
        // the last one, and a second publish has nothing left to rebuild.
        assert!(terminal.publish_content());
        assert_eq!(terminal.content().row_text(2).trim_end(), "third");
        let committed = terminal.content();
        assert!(Arc::ptr_eq(&published.rows[0], &committed.rows[0]));
        assert!(Arc::ptr_eq(&published.rows[3], &committed.rows[3]));
        assert!(!Arc::ptr_eq(&published.rows[1], &committed.rows[1]));
        assert!(!Arc::ptr_eq(&published.rows[2], &committed.rows[2]));
        assert!(!terminal.publish_content(), "a current snapshot is not rebuilt again");
        terminal.feed_output(b"\x1b[1;1H");
        let cursor_only = terminal.content();
        assert_ne!(committed.shell_cursor, cursor_only.shell_cursor);
        assert!(committed.rows.iter().zip(&cursor_only.rows).all(|(a, b)| Arc::ptr_eq(a, b)));
        terminal.advance_output(b"A");
        terminal.advance_output(b"\x1b[4;1HZ");
        terminal.publish_content();
        assert!(terminal.content().row_text(0).starts_with('A'));
        assert!(terminal.content().row_text(3).starts_with('Z'));
        assert!(Arc::ptr_eq(&committed.rows[1], &terminal.content().rows[1]));
    }

    // @lat: [[test#GPUI Sync Frame Queue#Advancing a frame defers the snapshot]]
    #[test]
    fn committed_image_scrolls_refresh_rows_outside_alacritty_damage() {
        use scribe_common::terminal_images::{
            TerminalImageGeneration, TerminalImageUpdate, TerminalOutputSequence,
        };
        for (top, bottom, rows, expected) in [
            (0, 3, 1, ["b", "c", "d", ""]),
            (0, 3, -1, ["", "a", "b", "c"]),
            (1, 2, 1, ["a", "c", "", "d"]),
            (1, 2, -1, ["a", "", "b", "d"]),
        ] {
            let mut terminal = DisplayOnlyTerminal::new(8, 4);
            terminal.feed_output(b"a\r\nb\r\nc\r\nd");
            let before = terminal.content();
            let scene = terminal.image_scene();
            let generation = TerminalImageGeneration(1);
            let sequence = TerminalOutputSequence(1);
            assert!(
                !terminal
                    .apply_image_live(TerminalImageLiveMessage::Begin { generation, sequence })
                    .unwrap()
            );
            assert!(
                !terminal
                    .apply_image_live(TerminalImageLiveMessage::Update {
                        generation,
                        sequence,
                        update: TerminalImageUpdate::GridEffect {
                            effect: TerminalGridEffect::Scroll { top, bottom, rows }
                        },
                    })
                    .unwrap()
            );
            assert!(Arc::ptr_eq(&before, &terminal.content()), "staged scroll must not leak text");
            assert!(Arc::ptr_eq(&scene, &terminal.image_scene()));
            assert!(
                terminal
                    .apply_image_live(TerminalImageLiveMessage::Commit { generation, sequence })
                    .unwrap()
            );
            let after = terminal.content();
            for (row, text) in expected.iter().enumerate() {
                assert_eq!(after.row_text(row).trim_end(), *text);
            }
            assert!(
                !Arc::ptr_eq(&before.rows[1], &after.rows[1]),
                "noncursor row must be replaced"
            );
            assert!(!Arc::ptr_eq(&scene, &terminal.image_scene()));
            if top == 1 {
                assert!(Arc::ptr_eq(&before.rows[0], &after.rows[0]));
                assert!(Arc::ptr_eq(&before.rows[3], &after.rows[3]));
            }
            terminal.feed_output(b"\x1b[1;1H");
            assert!(
                after.rows.iter().zip(&terminal.content().rows).all(|(a, b)| Arc::ptr_eq(a, b))
            );
        }
    }

    #[test]
    fn contended_view_edits_follow_a_read_and_coalesce_to_the_latest_size() {
        let pane = PaneGrid::new(20, 3);
        pane.try_read(|_| {
            pane.resize((30, 4));
            pane.resize((40, 5));
            pane.set_history_rows(2);
            assert_eq!(pane.frame().unwrap().dimensions, (20, 3));
        })
        .unwrap();
        let frame = pane.frame().unwrap();
        assert_eq!(frame.dimensions, (40, 5));
        assert_eq!(frame.history_rows, 2);
        let ((), edited) = pane.with_stream(|_| pane.set_history_rows(2)).unwrap();
        assert!(!edited, "an identical render request must not trigger another capture");
    }

    #[test]
    fn sync_deadline_and_pacer_remain_readable_during_a_parse() {
        let pane = PaneGrid::new(20, 3);
        pane.with_stream(|stream| {
            assert!(stream.queue.queue_output_frames(b"queued"));
            assert!(!stream.queue.queue_output_frames(b"\x1b[?2026hrest"));
        });
        let deadline = pane.sync_deadline().unwrap();
        pane.with_stream(|_| {
            assert!(pane.has_queued_frames());
            assert_eq!(pane.sync_deadline(), Some(deadline));
        });
        assert_eq!(pane.present_next_burst(), 1);
        assert!(!pane.has_queued_frames());
        assert_eq!(pane.flush_expired_sync(deadline), 1);
        assert_eq!(pane.sync_deadline(), None);
        assert!(pane.frame().unwrap().content.text().starts_with("queuedrest"));
    }

    // @lat: [[test#GPUI Terminal Viewport#A parse in flight blocks neither the registry nor a paint]]
    #[gpui::test]
    fn a_held_pane_stream_blocks_neither_the_registry_nor_a_paint() {
        let mut grids = PaneGrids::new(20, 2);
        let (busy, idle) = (SessionId::new(), SessionId::new());
        let (busy_pane, idle_pane) = (grids.pane(busy), grids.pane(idle));
        idle_pane.with_terminal(|terminal| terminal.feed_output(b"idle"));
        busy_pane.with_terminal(|terminal| terminal.feed_output(b"before"));

        // Stand in for a batch mid-parse: the busy pane's stream is held for as
        // long as the parse would take.
        let parsing = busy_pane.stream.lock().expect("stream lock");

        // The registry itself is still free, so a batch bound for another pane
        // — and every paint-path read, which resolves through the registry —
        // keeps running.
        assert!(grids.frame(idle).is_some_and(|frame| frame.content.text().starts_with("idle")));
        idle_pane.with_terminal(|terminal| terminal.feed_output(b"!"));

        // Even the busy pane still paints: the projection published before the
        // parse started is what a frame reads, not the grid under the lock.
        let published = grids.frame(busy).expect("busy pane projection");
        assert!(published.content.text().starts_with("before"));

        drop(parsing);
    }

    // @lat: [[test#GPUI Client Headless Suites#Cell-accurate paint path#Snapshot carries per-cell colour and attributes]]
    #[gpui::test]
    fn content_snapshot_carries_sgr_state() {
        use vte::ansi::NamedColor;

        let mut terminal = DisplayOnlyTerminal::new(20, 2);
        // Bold red on blue, then a true-colour underlined run, then a reset.
        terminal.feed_output(b"\x1b[1;31;44mA\x1b[0m\x1b[4;38;2;10;20;30mB\x1b[0mC");

        let content = terminal.content();
        let row = content.rows.first().expect("first row");
        let a = row.first().copied().expect("cell A");
        assert_eq!(a.c, 'A');
        assert_eq!(a.fg, Color::Named(NamedColor::Red));
        assert_eq!(a.bg, Color::Named(NamedColor::Blue));
        assert!(a.flags.contains(Flags::BOLD));

        let b = row.get(1).copied().expect("cell B");
        assert_eq!(b.c, 'B');
        assert_eq!(b.fg, Color::Spec(vte::ansi::Rgb { r: 10, g: 20, b: 30 }));
        assert!(b.flags.contains(Flags::UNDERLINE));
        assert!(!b.flags.contains(Flags::BOLD));

        let c = row.get(2).copied().expect("cell C");
        assert_eq!(c.c, 'C');
        assert_eq!(c.fg, Color::Named(NamedColor::Foreground));
        assert_eq!(c.bg, Color::Named(NamedColor::Background));
        assert!(c.flags.is_empty());

        // Blank cells still fill the row so every row keeps terminal width.
        assert_eq!(row.len(), 20);
        assert_eq!(content.row_text(0).trim_end(), "ABC");
    }

    // @lat: [[test#GPUI Sync Frame Queue#Flushes parser sync update on expiry]]
    #[gpui::test]
    fn parser_sync_update_flushes_after_expiry() {
        let mut terminal = DisplayOnlyTerminal::new(40, 3);

        // A committed frame that opens but never closes a synchronized update
        // arms the parser's own 150 ms timeout and holds the payload back.
        terminal.feed_output(b"\x1b[?2026hheld");
        let deadline = terminal.parser_sync_deadline().expect("parser sync armed");
        assert!(!terminal.visible_text().starts_with("held"));

        // Flushing at the deadline commits the buffered bytes and clears the
        // parser timeout so the drain stops waking for it.
        assert!(terminal.flush_parser_sync_timeout(deadline));
        assert!(terminal.parser_sync_deadline().is_none());
        assert!(terminal.visible_text().starts_with("held"));
    }
}
