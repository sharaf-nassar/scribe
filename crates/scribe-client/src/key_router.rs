//! Who owns the keyboard.
//!
//! Key presses, key releases and composed (IME) text each arrive through a
//! different GPUI seam. Every seam asks [`TerminalView::keyboard_owner`] where
//! typed input belongs, so a surface that takes the keyboard is added in one
//! place instead of one predicate list per seam.

use super::TerminalView;
use scribe_client::input::{KeyInput, KeyState};
use scribe_client::keybindings::translate_key_action;

/// The surface typed input belongs to, highest precedence first.
///
/// Only surfaces decided by view state are listed. Claimants that look at one
/// keystroke and may decline it (the Beads editor, the Escape steps, the
/// shell chords, configured bindings) stay in the press router.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyboardOwner {
    /// The "remote connection lost" dialog.
    DisconnectDialog,
    /// The reconnect overlay of a recovering remote window.
    Reconnect,
    /// A remote controller holds this window.
    Displaced,
    /// A phone's request for control is waiting for an answer.
    SharePrompt,
    /// The remote connect picker.
    RemotePicker,
    /// The command palette.
    Palette,
    /// A modal dialog.
    Dialog,
    /// The find overlay's query field.
    Find,
    /// Vi / copy mode over the focused pane. It owns bare keys only; see
    /// [`TerminalView::vi_swallows`].
    Vi,
    /// The focused pane's PTY.
    Terminal,
}

impl TerminalView {
    /// Decide the keyboard owner from the current view state.
    pub(super) fn keyboard_owner(&self) -> KeyboardOwner {
        if self.disconnect_dialog.is_some() {
            KeyboardOwner::DisconnectDialog
        } else if self.remote_recovering() {
            KeyboardOwner::Reconnect
        } else if self.window_displaced() {
            KeyboardOwner::Displaced
        } else if self.share_prompt_pending() {
            KeyboardOwner::SharePrompt
        } else if self.remote_connect.is_active() {
            KeyboardOwner::RemotePicker
        } else if self.command_palette.is_some() {
            KeyboardOwner::Palette
        } else if self.dialog.is_some() {
            KeyboardOwner::Dialog
        } else if self.find_overlay.is_some() {
            KeyboardOwner::Find
        } else if self.focused_pane_in_vi_mode() {
            KeyboardOwner::Vi
        } else {
            KeyboardOwner::Terminal
        }
    }

    fn focused_pane_in_vi_mode(&self) -> bool {
        self.focused_session()
            .and_then(|session| self.pane_frame(session))
            .is_some_and(|frame| frame.vi_mode)
    }

    /// Whether vi / copy mode keeps `keystroke` from the bindings and the PTY.
    ///
    /// Modified keys and configured bindings pass through, so a bound chord
    /// still works while navigating. `pressed` is the keystroke lowered as a
    /// press, which is how the bindings are matched.
    pub(super) fn vi_swallows(
        &self,
        keystroke: &gpui::Keystroke,
        pressed: Option<KeyInput>,
    ) -> bool {
        let modifiers = keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return false;
        }
        pressed.is_none_or(|input| translate_key_action(&input, self.config.bindings()).is_none())
    }

    /// Whether the release of a key may reach the focused pane's encoder.
    ///
    /// A release follows the owner of the keyboard at the time it arrives: it
    /// reaches the PTY only when a press of the same key would.
    pub(super) fn release_reaches_terminal(&self, event: &gpui::KeyUpEvent) -> bool {
        match self.keyboard_owner() {
            KeyboardOwner::Terminal => true,
            KeyboardOwner::Vi => {
                let pressed = KeyInput::from_key_up(event)
                    .map(|input| KeyInput { state: KeyState::Pressed, ..input });
                !self.vi_swallows(&event.keystroke, pressed)
            }
            KeyboardOwner::DisconnectDialog
            | KeyboardOwner::Reconnect
            | KeyboardOwner::Displaced
            | KeyboardOwner::SharePrompt
            | KeyboardOwner::RemotePicker
            | KeyboardOwner::Palette
            | KeyboardOwner::Dialog
            | KeyboardOwner::Find => false,
        }
    }
}
