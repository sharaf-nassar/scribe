//! Which grid line each painted viewport row shows, and the reverse.
//!
//! Two row spaces meet in the paint path:
//!
//! - a *viewport row* indexes the painted rows, `0` at the top of the pane;
//! - a *grid line* is Alacritty's `Line`: `0` is the top row of the live
//!   screen and negative lines are scrollback.
//!
//! A plain scrolled viewport shows line `row - display_offset` on every row.
//! With the split-scroll pin, the trailing rows show live lines around the
//! shell cursor instead, so the same line can be on screen twice and a line
//! behind the pin is not on screen at all. [`ViewportMap`] holds that rule
//! once, so a hit test and the highlight it produces cannot disagree.

/// Convert a row count to the signed space grid lines live in.
fn line_i32(rows: usize) -> i32 {
    i32::try_from(rows).unwrap_or(i32::MAX)
}

/// The mapping between one viewport's rows and the grid lines they show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ViewportMap {
    rows: usize,
    display_offset: usize,
    pin_rows: usize,
    first_pin_line: i32,
}

/// The contiguous run of viewport rows that show the live screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveRows {
    /// Viewport row of the first live row.
    pub first_row: usize,
    /// The grid line that row shows.
    pub first_line: i32,
    /// How many rows the run holds.
    pub rows: usize,
}

impl ViewportMap {
    /// A `rows`-row viewport scrolled `display_offset` rows into scrollback,
    /// with no pin.
    #[must_use]
    pub fn scrolled(rows: usize, display_offset: usize) -> Self {
        Self { rows, display_offset, pin_rows: 0, first_pin_line: 0 }
    }

    /// The same viewport with its trailing `pin_rows` rows pinned to the live
    /// lines that start at `first_pin_line`. `pin_rows == 0` is no pin.
    #[must_use]
    pub fn pinned(
        rows: usize,
        display_offset: usize,
        pin_rows: usize,
        first_pin_line: i32,
    ) -> Self {
        Self { rows, display_offset, pin_rows: pin_rows.min(rows), first_pin_line }
    }

    /// How many rows the viewport paints.
    #[must_use]
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// How far the scrolled rows are above the live bottom.
    #[must_use]
    pub fn display_offset(&self) -> usize {
        self.display_offset
    }

    /// How many leading rows show the scrolled viewport rather than the pin.
    #[must_use]
    pub fn top_rows(&self) -> usize {
        self.rows.saturating_sub(self.pin_rows)
    }

    /// The grid line viewport row `row` shows.
    #[must_use]
    pub fn line_at(&self, row: usize) -> i32 {
        let top_rows = self.top_rows();
        if self.pin_rows > 0 && row >= top_rows {
            self.first_pin_line.saturating_add(line_i32(row - top_rows))
        } else {
            line_i32(row).saturating_sub(line_i32(self.display_offset))
        }
    }

    /// The scrolled (unpinned) row that shows `line`, if one does.
    #[must_use]
    pub fn top_row_showing(&self, line: i32) -> Option<usize> {
        let row = usize::try_from(line.checked_add(line_i32(self.display_offset))?).ok()?;
        (row < self.top_rows()).then_some(row)
    }

    /// The pinned row that shows `line`, if one does.
    #[must_use]
    pub fn pin_row_showing(&self, line: i32) -> Option<usize> {
        let within = usize::try_from(line.checked_sub(self.first_pin_line)?).ok()?;
        (within < self.pin_rows).then(|| self.top_rows() + within)
    }

    /// Every viewport row that shows `line`: none, one, or (when the pin
    /// repeats a line the scrolled rows also show) two, top first.
    pub fn rows_showing(&self, line: i32) -> impl Iterator<Item = usize> {
        self.top_row_showing(line).into_iter().chain(self.pin_row_showing(line))
    }

    /// The rows that show the live screen: the pin when there is one, the
    /// whole viewport at the live bottom, and none while plainly scrolled.
    #[must_use]
    pub fn live_rows(&self) -> Option<LiveRows> {
        if self.pin_rows > 0 {
            Some(LiveRows {
                first_row: self.top_rows(),
                first_line: self.first_pin_line,
                rows: self.pin_rows,
            })
        } else if self.display_offset == 0 {
            Some(LiveRows { first_row: 0, first_line: 0, rows: self.rows })
        } else {
            None
        }
    }
}

impl LiveRows {
    /// The viewport row that shows live `line`, if it is in this run.
    #[must_use]
    pub fn row_of(&self, line: i32) -> Option<usize> {
        let within = usize::try_from(line.checked_sub(self.first_line)?).ok()?;
        (within < self.rows).then(|| self.first_row + within)
    }
}

#[cfg(test)]
mod tests {
    use super::{LiveRows, ViewportMap};

    // @lat: [[test#GPUI Terminal Viewport#Viewport rows map to grid lines and back]]
    #[test]
    fn a_scrolled_viewport_shifts_every_row_by_the_offset() {
        let map = ViewportMap::scrolled(8, 4);
        assert_eq!(
            (0..8).map(|row| map.line_at(row)).collect::<Vec<_>>(),
            [-4, -3, -2, -1, 0, 1, 2, 3]
        );
        for row in 0..8 {
            assert_eq!(map.rows_showing(map.line_at(row)).collect::<Vec<_>>(), [row]);
        }
        assert_eq!(map.rows_showing(-5).count(), 0, "above the viewport");
        assert_eq!(map.rows_showing(4).count(), 0, "below the viewport");
        assert_eq!(map.live_rows(), None, "plain scrollback hides the live screen");
        assert_eq!(
            ViewportMap::scrolled(8, 0).live_rows(),
            Some(LiveRows { first_row: 0, first_line: 0, rows: 8 })
        );
    }

    // @lat: [[test#GPUI Terminal Viewport#Viewport rows map to grid lines and back]]
    #[test]
    fn pinned_rows_show_live_lines_whatever_the_offset() {
        // Eight rows, scrolled four up, with the last five pinned to the live
        // lines 3..=7 (a cursor on line 7).
        let map = ViewportMap::pinned(8, 4, 5, 3);
        assert_eq!(map.top_rows(), 3);
        assert_eq!(
            (0..8).map(|row| map.line_at(row)).collect::<Vec<_>>(),
            [-4, -3, -2, 3, 4, 5, 6, 7]
        );
        // Line 3 is pinned on row 3; the plain offset would name row 7.
        assert_eq!(map.rows_showing(3).collect::<Vec<_>>(), [3]);
        assert_eq!(map.rows_showing(7).collect::<Vec<_>>(), [7]);
        // Lines -1..=2 sit behind the pin and are on no row.
        for hidden in -1..=2 {
            assert_eq!(map.rows_showing(hidden).count(), 0, "line {hidden}");
        }
        let live = map.live_rows().unwrap();
        assert_eq!(live, LiveRows { first_row: 3, first_line: 3, rows: 5 });
        assert_eq!(live.row_of(7), Some(7));
        assert_eq!(live.row_of(2), None);
    }

    // @lat: [[test#GPUI Terminal Viewport#Viewport rows map to grid lines and back]]
    #[test]
    fn a_line_shown_by_both_halves_is_on_two_rows() {
        // Scrolled one row up with three rows pinned to lines 1..=3: line 1 is
        // the scrolled row 2 and the pinned row 3.
        let map = ViewportMap::pinned(6, 1, 3, 1);
        assert_eq!((0..6).map(|row| map.line_at(row)).collect::<Vec<_>>(), [-1, 0, 1, 1, 2, 3]);
        assert_eq!(map.rows_showing(1).collect::<Vec<_>>(), [2, 3]);
        assert_eq!(map.top_row_showing(1), Some(2));
        assert_eq!(map.pin_row_showing(1), Some(3));
    }
}
