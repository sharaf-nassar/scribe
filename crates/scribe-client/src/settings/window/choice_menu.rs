//! The settings window's one open choice dropdown.
//!
//! At most one choice control has its menu open at a time, so everything a
//! menu needs is single-slot: which control it belongs to, the row the
//! keyboard is on, the theme menu's filter text, the scroll position, and the
//! preset previewed under the pointer. These were five separate fields on the
//! window, and "the menu is closed" was maintained by clearing them one at a
//! time on every path that closes it. One path forgot two of them, and a
//! hovered preset stayed painted over the page after Escape.
//!
//! Here the fields are private and there is one [`ChoiceMenu::close`]. Nothing
//! outside this module can close the menu partway.

use gpui::{FocusHandle, Pixels, ScrollHandle, point, px};
use scribe_common::theme::Theme;

use super::DismissedTransient;
use super::input_field::InputField;

/// The state of the open choice dropdown, or of none being open.
pub(super) struct ChoiceMenu {
    /// Config key of the choice control whose dropdown is open, or `None` when
    /// no menu is showing.
    open: Option<String>,
    /// Token of the open menu row moved by Up/Down. This stays separate from
    /// the applied value so keyboard browsing never previews or commits early.
    highlight: Option<String>,
    /// The theme menu's filter. It never shows a rejection.
    filter: InputField,
    /// Scroll position of the dropdown. Shared because only one is ever open,
    /// and rewound on open so the live value is on screen even in the
    /// ~190-entry theme preset list.
    scroll: ScrollHandle,
    /// The theme under the pointer in the preset menu. While it is set the
    /// palette grid and the terminal preview render *it* rather than the saved
    /// theme, so a preset is judged before it is committed. Cleared when the
    /// pointer leaves the row or the menu closes; it never touches config.
    preview: Option<Theme>,
}

impl ChoiceMenu {
    pub(super) fn new(filter_handle: FocusHandle) -> Self {
        Self {
            open: None,
            highlight: None,
            filter: InputField::new(filter_handle),
            scroll: ScrollHandle::new(),
            preview: None,
        }
    }

    /// The key of the control whose menu is open.
    pub(super) fn open_key(&self) -> Option<&str> {
        self.open.as_deref()
    }

    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub(super) fn is_open_for(&self, key: &str) -> bool {
        self.open.as_deref() == Some(key)
    }

    /// Mark `key`'s menu as the open one. The caller has closed any other
    /// first, so nothing of a previous menu is carried into this one.
    pub(super) fn open(&mut self, key: &str) {
        self.open = Some(key.to_owned());
    }

    /// Close the menu and drop everything that belonged to it: the highlight,
    /// the filter text with its composition, and the hovered preview. Returns
    /// whether a menu was open.
    pub(super) fn close(&mut self) -> bool {
        let was_open = self.open.take().is_some();
        self.preview = None;
        self.highlight = None;
        self.filter.clear();
        was_open
    }

    /// One Escape press against the menu and, behind it, the page search:
    /// filter text is cleared first, then the menu is closed, then the search
    /// query is cleared. Each press unwinds one layer.
    pub(super) fn dismiss(&mut self, search_query: &mut String) -> Option<DismissedTransient> {
        let dismissed =
            super::dismiss_choice_or_search(self.filter.editing().0, &mut self.open, search_query);
        match dismissed {
            Some(DismissedTransient::ChoiceFilter) => self.filter.clear_composition(),
            // The open key is already taken; the rest of the menu goes with it.
            Some(DismissedTransient::ChoiceMenu) => {
                self.close();
            }
            Some(DismissedTransient::PageSearch) | None => {}
        }
        dismissed
    }

    pub(super) fn highlight(&self) -> Option<&str> {
        self.highlight.as_deref()
    }

    pub(super) fn set_highlight(&mut self, token: Option<String>) {
        self.highlight = token;
    }

    pub(super) fn filter(&self) -> &InputField {
        &self.filter
    }

    pub(super) fn filter_mut(&mut self) -> &mut InputField {
        &mut self.filter
    }

    pub(super) fn scroll(&self) -> &ScrollHandle {
        &self.scroll
    }

    /// Scroll the dropdown so the row at `offset` is in view.
    pub(super) fn scroll_to(&self, offset: Pixels) {
        self.scroll.set_offset(point(px(0.0), offset));
    }

    pub(super) fn preview(&self) -> Option<&Theme> {
        self.preview.as_ref()
    }

    pub(super) fn set_preview(&mut self, theme: Option<Theme>) {
        self.preview = theme;
    }
}

#[cfg(test)]
mod tests {
    use super::{ChoiceMenu, DismissedTransient};

    fn open_theme_menu(cx: &mut gpui::TestAppContext) -> ChoiceMenu {
        let mut menu = ChoiceMenu::new(cx.update(|app| app.focus_handle()));
        menu.open("theme.preset");
        menu.set_highlight(Some("nord".to_owned()));
        menu.filter_mut().set_text("no");
        menu.filter_mut().editing().1.replace(0..2);
        menu.set_preview(Some(scribe_common::theme::minimal_dark()));
        menu
    }

    fn is_fully_closed(menu: &ChoiceMenu) -> bool {
        !menu.is_open()
            && menu.highlight().is_none()
            && menu.preview().is_none()
            && menu.filter().text().is_empty()
            && menu.filter().marked_range().is_none()
    }

    // @lat: [[test#GPUI Settings Window#A choice menu closes as a whole]]
    #[gpui::test]
    fn closing_the_menu_leaves_nothing_of_it(cx: &mut gpui::TestAppContext) {
        let mut menu = open_theme_menu(cx);
        assert!(menu.is_open_for("theme.preset"));
        assert!(!menu.is_open_for("appearance.cursor_shape"));

        assert!(menu.close());
        assert!(is_fully_closed(&menu));
        // Closing a closed menu reports that nothing was open.
        assert!(!menu.close());
    }

    // @lat: [[test#GPUI Settings Window#A choice menu closes as a whole]]
    #[gpui::test]
    fn escape_unwinds_filter_then_menu_then_search(cx: &mut gpui::TestAppContext) {
        let mut menu = open_theme_menu(cx);
        let mut search = "font".to_owned();

        // First press: only the filter text and its composition go.
        assert_eq!(menu.dismiss(&mut search), Some(DismissedTransient::ChoiceFilter));
        assert!(menu.is_open());
        assert!(menu.filter().text().is_empty());
        assert!(menu.filter().marked_range().is_none());
        assert!(menu.preview().is_some());

        // Second press: the menu closes whole, preview and highlight included.
        assert_eq!(menu.dismiss(&mut search), Some(DismissedTransient::ChoiceMenu));
        assert!(is_fully_closed(&menu));
        assert_eq!(search, "font");

        // Third press: the page search behind it.
        assert_eq!(menu.dismiss(&mut search), Some(DismissedTransient::PageSearch));
        assert!(search.is_empty());
        assert_eq!(menu.dismiss(&mut search), None);
    }
}
