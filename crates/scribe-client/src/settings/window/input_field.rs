//! One native text input of the settings window.
//!
//! The window has three places a user types into: the workspace-root path
//! field, the shared inline editor behind text, color and exact-number rows,
//! and the theme menu's filter. Each needs the same four things: a focus
//! handle, the text, the range an input method is still composing, and the
//! rejection shown under the field. They used to be four loose fields per
//! input on the window, kept in step by assigning each one wherever the text
//! changed. Here they are one value, and the operations that must move
//! together (replacing the text drops the composition and the stale rejection)
//! are single calls.

use std::ops::Range;

use gpui::{FocusHandle, Window};

/// A text input's focus handle, text, in-flight composition and rejection.
pub(super) struct InputField {
    handle: FocusHandle,
    text: String,
    /// The UTF-8 range of `text` an input method is still composing.
    marked_range: Option<Range<usize>>,
    /// Why the last commit of this text was refused, shown under the field.
    error: Option<String>,
}

impl InputField {
    pub(super) fn new(handle: FocusHandle) -> Self {
        Self { handle, text: String::new(), marked_range: None, error: None }
    }

    pub(super) fn handle(&self) -> &FocusHandle {
        &self.handle
    }

    pub(super) fn is_focused(&self, window: &Window) -> bool {
        self.handle.is_focused(window)
    }

    pub(super) fn text(&self) -> &str {
        &self.text
    }

    pub(super) fn marked_range(&self) -> Option<&Range<usize>> {
        self.marked_range.as_ref()
    }

    pub(super) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Show `error` under the field.
    pub(super) fn set_error(&mut self, error: String) {
        self.error = Some(error);
    }

    pub(super) fn clear_error(&mut self) {
        self.error = None;
    }

    /// End any in-flight composition without touching the text.
    pub(super) fn clear_composition(&mut self) {
        self.marked_range = None;
    }

    /// Put `text` in the field and leave the composition and rejection as
    /// they are. Use [`Self::replace`] unless one of them must survive.
    pub(super) fn set_text(&mut self, text: &str) {
        text.clone_into(&mut self.text);
    }

    /// Put `text` in the field as a fresh value: the composition and the
    /// rejection belonged to the text it replaces.
    pub(super) fn replace(&mut self, text: &str) {
        self.set_text(text);
        self.marked_range = None;
        self.error = None;
    }

    /// Empty the field entirely.
    pub(super) fn clear(&mut self) {
        self.text.clear();
        self.marked_range = None;
        self.error = None;
    }

    /// Cancel an edit: back to `original`, with nothing of the edit left.
    pub(super) fn revert_to(&mut self, original: &str) {
        super::revert_inline_input(
            &mut self.text,
            original,
            &mut self.marked_range,
            &mut self.error,
        );
    }

    /// The text and the composition range together, for the platform input
    /// handler, which edits both in one step.
    pub(super) fn editing(&mut self) -> (&mut String, &mut Option<Range<usize>>) {
        (&mut self.text, &mut self.marked_range)
    }
}

#[cfg(test)]
mod tests {
    use super::InputField;

    fn field(cx: &mut gpui::TestAppContext) -> InputField {
        InputField::new(cx.update(|app| app.focus_handle()))
    }

    // @lat: [[test#GPUI Settings Window#Text inputs keep their parts together]]
    #[gpui::test]
    fn replacing_the_text_drops_what_belonged_to_the_old_text(cx: &mut gpui::TestAppContext) {
        let mut input = field(cx);
        input.set_text("~/wor");
        input.editing().1.replace(2..5);
        input.set_error("not a directory".to_owned());

        // A bare text write is the one operation that leaves the rest alone.
        input.set_text("~/work");
        assert_eq!(input.marked_range(), Some(&(2..5)));
        assert_eq!(input.error(), Some("not a directory"));

        input.replace("/srv/code");
        assert_eq!(input.text(), "/srv/code");
        assert_eq!(input.marked_range(), None);
        assert_eq!(input.error(), None);
    }

    // @lat: [[test#GPUI Settings Window#Text inputs keep their parts together]]
    #[gpui::test]
    fn reverting_and_clearing_leave_nothing_of_the_edit(cx: &mut gpui::TestAppContext) {
        let mut input = field(cx);
        input.set_text("Fira Cod");
        input.editing().1.replace(5..8);
        input.set_error("unknown font".to_owned());

        input.revert_to("JetBrains Mono");
        assert_eq!(input.text(), "JetBrains Mono");
        assert_eq!(input.marked_range(), None);
        assert_eq!(input.error(), None);

        input.set_error("refused".to_owned());
        input.clear_error();
        assert_eq!(input.error(), None);

        input.editing().1.replace(0..3);
        input.clear_composition();
        assert_eq!((input.text(), input.marked_range()), ("JetBrains Mono", None));

        input.set_error("refused".to_owned());
        input.clear();
        assert_eq!((input.text(), input.marked_range(), input.error()), ("", None, None));
    }
}
