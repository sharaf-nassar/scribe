//! Who owns the keyboard.
//!
//! Key presses and composed (IME) text each arrive through a different GPUI
//! seam. Both ask [`TerminalView::keyboard_owner`] where typed input belongs,
//! so a surface that takes the keyboard is added in one place instead of one
//! predicate list per seam. A key release asks nothing: it follows the press
//! it pairs with ([`ForwardedPresses`]).

use super::TerminalView;
use scribe_client::input::{KeyInput, TerminalMode};
use scribe_client::keybindings::translate_key_action;
use scribe_common::ids::SessionId;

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

    /// Note that `event`'s press was sent to `session`'s PTY, so its release
    /// is owed there. `mode` is that pane's keyboard mode at the press. The
    /// caller passes the session it sent to, so the record cannot name
    /// another one.
    pub(super) fn note_press_sent(
        &mut self,
        session: SessionId,
        event: &gpui::KeyDownEvent,
        mode: TerminalMode,
    ) {
        let reports_releases = mode.kitty.report_event_types();
        self.keys.forwarded.sent(Some(session), &event.keystroke.key, reports_releases);
    }

    /// Whether `event` releases a key whose press `session`'s PTY got, where
    /// `session` is the focused session the caller read once for this event.
    ///
    /// A release follows its press, not the keyboard owner at the time it
    /// arrives: it is forwarded when the application saw the key go down and
    /// dropped when something else consumed the press (an overlay, a binding,
    /// vi mode, the Beads editor, the suspend guard). `mode` is the pane's
    /// keyboard mode now; an application that no longer reports releases is
    /// owed none.
    pub(super) fn release_is_owed(
        &mut self,
        session: Option<SessionId>,
        event: &gpui::KeyUpEvent,
        mode: TerminalMode,
    ) -> bool {
        if !mode.kitty.report_event_types() {
            self.keys.forwarded.clear();
            return false;
        }
        self.keys.forwarded.take_release(session, &event.keystroke.key)
    }

    /// Whether the keyboard owner, or the session it types into, changed
    /// since the last call.
    ///
    /// A composition belongs to the owner and the pane it started under, so
    /// the paint pass retires one that outlived either.
    pub(super) fn keyboard_owner_changed(&mut self) -> bool {
        let owner = (self.keyboard_owner(), self.focused_session());
        let changed = owner != self.keys.preedit_owner;
        self.keys.preedit_owner = owner;
        changed
    }
}

/// How many forwarded presses are remembered at once. A person holds a
/// handful of keys; the bound only stops a stream of lost releases from
/// growing the set.
const MAX_FORWARDED_PRESSES: usize = 32;

/// Keys whose press was sent to a PTY and whose release it is still owed.
///
/// Keyed by the name GPUI gives the key itself (`c`, `up`, `enter`), which
/// does not change with the modifiers held, so letting go of Ctrl before the
/// letter still pairs. GPUI exposes no keycode; a key whose name does change
/// between press and release is treated as never pressed.
#[derive(Debug, Default)]
pub struct ForwardedPresses {
    /// The session the presses went to. A release is owed to no other.
    session: Option<SessionId>,
    keys: Vec<String>,
}

impl ForwardedPresses {
    fn position(&self, key: &str) -> Option<usize> {
        self.keys.iter().position(|held| held.eq_ignore_ascii_case(key))
    }

    /// A new press of `key` begins, so a release still owed for an earlier
    /// press of it was lost and is void.
    pub(super) fn begin_press(&mut self, key: &str) {
        if let Some(index) = self.position(key) {
            self.keys.remove(index);
        }
    }

    /// The press of `key` was sent to `session`'s PTY.
    ///
    /// Nothing is owed to an application that does not report releases, and
    /// a press for another session voids what the previous one was owed.
    pub(super) fn sent(&mut self, session: Option<SessionId>, key: &str, reports_releases: bool) {
        if !reports_releases || session.is_none() {
            self.clear();
            return;
        }
        if self.session != session {
            self.clear();
            self.session = session;
        }
        if self.position(key).is_some() {
            return;
        }
        if self.keys.len() >= MAX_FORWARDED_PRESSES {
            self.keys.remove(0);
        }
        self.keys.push(key.to_owned());
    }

    /// Take the release `session` is owed for `key`, if it is owed one.
    pub(super) fn take_release(&mut self, session: Option<SessionId>, key: &str) -> bool {
        if self.session != session {
            self.clear();
            return false;
        }
        let Some(index) = self.position(key) else { return false };
        self.keys.remove(index);
        true
    }

    /// Forget every owed release: the window lost the keyboard, or the
    /// application stopped reporting releases.
    pub(super) fn clear(&mut self) {
        self.session = None;
        self.keys.clear();
    }
}

/// Key-routing state that outlives one event.
#[derive(Debug)]
pub struct KeyRouting {
    /// Presses the focused pane's PTY received and is owed a release for.
    pub(super) forwarded: ForwardedPresses,
    /// The owner and the focused session under which the composition on
    /// screen, if any, was started.
    preedit_owner: (KeyboardOwner, Option<SessionId>),
}

impl Default for KeyRouting {
    fn default() -> Self {
        Self {
            forwarded: ForwardedPresses::default(),
            preedit_owner: (KeyboardOwner::Terminal, None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ForwardedPresses, MAX_FORWARDED_PRESSES};
    use scribe_common::ids::SessionId;

    // @lat: [[test#GPUI Client Headless Suites#GPUI Negotiated Keyboard Routing#A release follows its press#The owed set is bounded and per session]]
    #[test]
    fn the_owed_set_is_bounded_and_per_session() {
        let (first, second) = (Some(SessionId::new()), Some(SessionId::new()));
        let mut owed = ForwardedPresses::default();

        // A release pairs whatever the case of the name, and only once.
        owed.sent(first, "c", true);
        assert!(owed.take_release(first, "C"));
        assert!(!owed.take_release(first, "c"));

        // An application that does not report releases is owed none, and a
        // press seen in that mode voids what was owed before it.
        owed.sent(first, "a", true);
        owed.sent(first, "b", false);
        assert!(!owed.take_release(first, "a"));

        // A new press of a key voids the release an earlier press was owed.
        owed.sent(first, "z", true);
        owed.begin_press("z");
        assert!(!owed.take_release(first, "z"));

        // Another session is owed nothing for the first one's presses.
        owed.sent(first, "up", true);
        assert!(!owed.take_release(second, "up"));
        assert!(!owed.take_release(first, "up"), "the other session's release voided it");
        owed.sent(first, "up", true);
        owed.sent(second, "down", true);
        assert!(!owed.take_release(first, "up"));

        // The oldest press is dropped once the bound is reached.
        let mut full = ForwardedPresses::default();
        for index in 0..=MAX_FORWARDED_PRESSES {
            full.sent(first, &format!("f{index}"), true);
        }
        assert!(!full.take_release(first, "f0"));
        assert!(full.take_release(first, "f1"));
    }
}
