//! What the view measured for its panes and what it last told the server.
//!
//! One question — "which grid does this session's `AttachSessions` or `Resize`
//! carry, and has the server already heard it?" — is asked from the GPUI
//! thread (tab switches, the publish pass) and from the IPC reader (attach,
//! reconnect). Only the view can measure, so it owns the one cache,
//! [`PaneGeometry`]. The reader reaches it through [`ReaderGeometry`] and
//! nothing else: it reads the focused pane's grid, and it names the sessions
//! whose attach announced no grid so the next publish sends theirs even if
//! nothing moved.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use scribe_common::ids::SessionId;
use scribe_common::protocol::TerminalSize;

use crate::terminal_element::GridBounds;

#[derive(Debug)]
struct ReaderState {
    /// The focused pane's grid, as the view last measured it.
    focused: TerminalSize,
    /// Sessions attached without a grid since the view last published.
    deferred: Vec<SessionId>,
}

/// The IPC reader's side of the pane geometry.
///
/// The reader attaches on its own thread and can measure nothing. An attach
/// that has no grid of its own to announce therefore carries the focused
/// pane's, mirrored here by [`PaneGeometry::set_focused`]; and an attach that
/// announces no grid at all is parked through [`Self::defer`], because the
/// view's cache would otherwise still hold the size it sent before and skip
/// the session forever.
#[derive(Debug, Clone)]
pub struct ReaderGeometry(Arc<Mutex<ReaderState>>);

impl ReaderGeometry {
    pub fn new(focused: TerminalSize) -> Self {
        Self(Arc::new(Mutex::new(ReaderState { focused, deferred: Vec::new() })))
    }

    /// The focused pane's live grid. `None` only for a poisoned store.
    pub fn focused(&self) -> Option<TerminalSize> {
        self.0.lock().ok().map(|state| state.focused)
    }

    /// These sessions were attached with a zero [`TerminalSize`]: the server
    /// replayed each at its current dimensions and has not heard this window's
    /// grid for it. The next publish announces it.
    pub fn defer(&self, sessions: impl IntoIterator<Item = SessionId>) {
        if let Ok(mut state) = self.0.lock() {
            state.deferred.extend(sessions);
        } else {
            tracing::warn!("pane-geometry mutex poisoned; a deferred pane may keep a stale size");
        }
    }

    fn set_focused(&self, size: TerminalSize) {
        if let Ok(mut state) = self.0.lock() {
            state.focused = size;
        } else {
            tracing::warn!("pane-geometry mutex poisoned; the reader keeps the old grid");
        }
    }

    fn take_deferred(&self) -> Vec<SessionId> {
        self.0.lock().map(|mut state| std::mem::take(&mut state.deferred)).unwrap_or_default()
    }
}

/// The view's pane geometry: the rects paint measured, and the grid each
/// session's server side was last told.
pub struct PaneGeometry {
    /// Pixel rect of the whole grid *area* — every pane plus the dividers
    /// between them — as of the last painted frame, recorded by the measuring
    /// canvas. This is what a pane's cell count is divided out of, so a font
    /// change re-lays the grid into the window it actually has instead of a
    /// box derived from the font itself.
    pub grid_area: GridBounds,
    /// Where each pane painted its grid last frame, filled in by that pane's
    /// own grid canvas so a pointer position can be lowered onto a cell.
    ///
    /// Keyed by session because the pointer gestures that need a rect do not
    /// all belong to the focused pane: the wheel and the overlay scrollbar act
    /// on whichever pane is under the pointer, and a split window paints their
    /// rects side by side. One sink per pane is the only thing that keeps a hit
    /// test agreeing with what paint actually drew.
    pub pane_bounds: HashMap<SessionId, GridBounds>,
    /// The grid last announced to the server for each pane's session, so a
    /// redraw only re-sends `Resize` when a pane's size actually changed.
    announced: HashMap<SessionId, TerminalSize>,
    /// Geometry of the focused pane, which is where a new tab or a split's
    /// session opens. Starts at the whole window and shrinks with the layout.
    focused: TerminalSize,
    /// Grid-area size the pane geometry was last published for, so a window
    /// resize (or a chrome band appearing) republishes exactly once.
    published_area: Option<(f32, f32)>,
    reader: ReaderGeometry,
}

impl PaneGeometry {
    /// `focused` seeds the focused pane's grid until a layout is measured.
    /// The reader's copy keeps whatever it was created with until then.
    pub fn new(focused: TerminalSize, reader: ReaderGeometry) -> Self {
        Self {
            grid_area: GridBounds::default(),
            pane_bounds: HashMap::new(),
            announced: HashMap::new(),
            focused,
            published_area: None,
            reader,
        }
    }

    /// The focused pane's grid.
    pub const fn focused(&self) -> TerminalSize {
        self.focused
    }

    /// Record the focused pane's grid on both sides of the window.
    ///
    /// A new tab and a split both open into the focused pane, so the size they
    /// announce has to be that pane's, not the window's. The IPC reader
    /// attaches into that same pane from its own thread, so the value is
    /// mirrored to it here and nowhere else.
    pub fn set_focused(&mut self, size: TerminalSize) {
        self.focused = size;
        self.reader.set_focused(size);
    }

    /// The grid the server was last told for `session`, if any.
    pub fn announced(&self, session: SessionId) -> Option<TerminalSize> {
        self.announced.get(&session).copied()
    }

    /// Record that `session` is being told `size`, returning what it was told
    /// before.
    pub fn announce(&mut self, session: SessionId, size: TerminalSize) -> Option<TerminalSize> {
        self.announced.insert(session, size)
    }

    /// Forget what `session` was told: its pane is gone.
    pub fn forget(&mut self, session: SessionId) {
        self.announced.remove(&session);
    }

    /// Keep the announced size of only the sessions `keep` accepts.
    pub fn retain_announced(&mut self, mut keep: impl FnMut(SessionId) -> bool) {
        self.announced.retain(|session, _| keep(*session));
    }

    /// Take the sessions attached without a grid since the last call and
    /// forget what each was told, so the caller's publish announces them even
    /// where the measured layout did not move.
    pub fn take_deferred(&mut self) -> Vec<SessionId> {
        let deferred = self.reader.take_deferred();
        for session in &deferred {
            self.announced.remove(session);
        }
        deferred
    }

    /// Latch `measured` as the grid area geometry is published for, reporting
    /// whether it differs from the last one.
    pub fn area_changed(&mut self, measured: (f32, f32)) -> bool {
        if self.published_area == Some(measured) {
            return false;
        }
        self.published_area = Some(measured);
        true
    }

    /// Drop every measurement and everything announced.
    ///
    /// A chrome band changed height, so each rect paint recorded describes a
    /// layout that no longer exists. Clearing the measured area keeps the old
    /// terminal height from being published in the render that schedules the
    /// new layout; the grid canvas records its real bounds during prepaint and
    /// the deferred geometry path then republishes every pane.
    pub fn invalidate_all(&mut self) {
        self.grid_area.set(None);
        self.published_area = None;
        self.announced.clear();
        for bounds in self.pane_bounds.values() {
            bounds.set(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, point, px, size};

    use super::*;

    fn grid(cols: u16, rows: u16) -> TerminalSize {
        TerminalSize { cols, rows, cell_width: 8, cell_height: 16 }
    }

    #[test]
    fn the_reader_reads_the_focused_grid_only_the_view_writes() {
        let reader = ReaderGeometry::new(grid(120, 36));
        let mut geometry = PaneGeometry::new(grid(100, 30), reader.clone());
        assert_eq!(reader.focused(), Some(grid(120, 36)), "construction publishes nothing");
        assert_eq!(geometry.focused(), grid(100, 30));

        geometry.set_focused(grid(80, 24));
        assert_eq!(geometry.focused(), grid(80, 24));
        assert_eq!(reader.focused(), Some(grid(80, 24)));
    }

    #[test]
    fn a_deferred_session_is_forgotten_once_so_the_next_publish_announces_it() {
        let reader = ReaderGeometry::new(grid(120, 36));
        let mut geometry = PaneGeometry::new(grid(120, 36), reader.clone());
        let (deferred, settled) = (SessionId::new(), SessionId::new());
        assert_eq!(geometry.announce(deferred, grid(90, 20)), None);
        assert_eq!(geometry.announce(settled, grid(90, 20)), None);

        reader.defer([deferred]);
        assert_eq!(geometry.take_deferred(), vec![deferred]);
        assert_eq!(geometry.announced(deferred), None, "the cache would skip it forever");
        assert_eq!(geometry.announced(settled), Some(grid(90, 20)));
        assert!(geometry.take_deferred().is_empty());
        assert_eq!(geometry.announce(settled, grid(91, 20)), Some(grid(90, 20)));
    }

    #[test]
    fn the_measured_area_is_latched_once_per_size() {
        let mut geometry = PaneGeometry::new(grid(120, 36), ReaderGeometry::new(grid(120, 36)));
        assert!(geometry.area_changed((800.0, 600.0)));
        assert!(!geometry.area_changed((800.0, 600.0)));
        assert!(geometry.area_changed((800.0, 580.0)));
    }

    #[test]
    fn a_chrome_change_drops_every_measurement_and_announcement() {
        let mut geometry = PaneGeometry::new(grid(120, 36), ReaderGeometry::new(grid(120, 36)));
        let session = SessionId::new();
        let rect = Bounds::new(point(px(0.), px(0.)), size(px(800.), px(600.)));
        geometry.grid_area.set(Some(rect));
        geometry.pane_bounds.entry(session).or_default().set(Some(rect));
        geometry.announce(session, grid(90, 20));
        geometry.set_focused(grid(90, 20));
        assert!(geometry.area_changed((800.0, 600.0)));

        geometry.invalidate_all();
        assert_eq!(geometry.grid_area.get(), None);
        assert_eq!(geometry.pane_bounds.get(&session).and_then(|bounds| bounds.get()), None);
        assert!(geometry.pane_bounds.contains_key(&session), "the canvas keeps its sink");
        assert_eq!(geometry.announced(session), None);
        assert!(geometry.area_changed((800.0, 600.0)), "the same area publishes again");
        assert_eq!(geometry.focused(), grid(90, 20), "the focused grid is not a measurement");
    }

    #[test]
    fn a_closed_session_drops_out_and_an_open_one_keeps_its_size() {
        let mut geometry = PaneGeometry::new(grid(120, 36), ReaderGeometry::new(grid(120, 36)));
        let [closed, hidden, gone] = std::array::from_fn(|_| SessionId::new());
        for session in [closed, hidden, gone] {
            geometry.announce(session, grid(90, 20));
        }
        geometry.forget(closed);
        geometry.retain_announced(|session| session == hidden);
        assert_eq!(geometry.announced(closed), None);
        assert_eq!(geometry.announced(gone), None);
        assert_eq!(geometry.announced(hidden), Some(grid(90, 20)));
    }
}
