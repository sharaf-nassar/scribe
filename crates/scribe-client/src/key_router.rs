//! Who owns the keyboard.
//!
//! Key presses and composed (IME) text each arrive through a different GPUI
//! seam. Both ask [`TerminalView::keyboard_owner`] where typed input belongs,
//! so a surface that takes the keyboard is added in one place instead of one
//! predicate list per seam. A key release asks nothing: it follows the press
//! it pairs with ([`ForwardedPresses`]).

use super::TerminalView;
use scribe_client::input::{KeyInput, TerminalMode};
use scribe_client::keybindings::{translate_key_action, us_shift_counterpart};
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
    /// Nobody here has used this window yet: it opened on its own to show a
    /// window another device created. It takes no keys and no composed text,
    /// so it cannot type into that device's shell.
    Passive,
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
        } else if self.passive_since.is_some() {
            KeyboardOwner::Passive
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

    /// The release to encode when `event` releases a key whose press
    /// `session`'s PTY got, where `session` is the focused session the caller
    /// read once for this event. `None` when nothing is owed.
    ///
    /// A release follows its press, not the keyboard owner at the time it
    /// arrives: it is forwarded when the application saw the key go down and
    /// dropped when something else consumed the press (an overlay, a binding,
    /// vi mode, the Beads editor, the suspend guard). `mode` is the pane's
    /// keyboard mode now; an application that no longer reports releases is
    /// owed none.
    pub(super) fn owed_release(
        &mut self,
        session: Option<SessionId>,
        event: &gpui::KeyUpEvent,
        mode: TerminalMode,
    ) -> Option<gpui::KeyUpEvent> {
        if !mode.kitty.report_event_types() {
            self.keys.forwarded.clear();
            return None;
        }
        self.keys.forwarded.release_for(session, event)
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
/// Keyed by the name GPUI gives the key itself (`c`, `up`, `enter`). For
/// letters and named keys that does not change with the modifiers held, so
/// letting go of Ctrl before the letter still pairs.
///
/// GPUI exposes no keycode, and on Linux it names a digit or symbol key by
/// the glyph it produces with the modifiers held at that event: Shift+1 goes
/// down as `!` and, with Shift let go first, comes up as `1`.
/// [`Self::release_for`] pairs those two in the one case that is safe. Every
/// other renamed key is treated as never pressed and its release is dropped,
/// which leaves the application with a held key: a shifted symbol released
/// while a second key is held, a glyph a non-US layout puts on Shift, a
/// third-level (`AltGr`) glyph, and a keypad key across a Num Lock change.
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

    /// The release to encode for `event`, when `session` is owed one.
    ///
    /// Usually the event itself. When the released name is owed nothing and
    /// the only key that is owed is the other glyph of the same US-layout key
    /// (`1` and `!`), they are taken to be one key whose name changed with
    /// Shift, and the release is given the name the application saw go down.
    ///
    /// The fallback needs exactly one key owed. On other layouts the two
    /// glyphs can sit on different keys (AZERTY has `!` on a key of its own
    /// and `1` on Shift+`&`), so with a second key held the pair could be two
    /// different keys; then nothing is paired.
    pub(super) fn release_for(
        &mut self,
        session: Option<SessionId>,
        event: &gpui::KeyUpEvent,
    ) -> Option<gpui::KeyUpEvent> {
        if self.take_release(session, &event.keystroke.key) {
            return Some(event.clone());
        }
        let recorded = self.take_renamed(&event.keystroke.key)?;
        let mut keystroke = event.keystroke.clone();
        keystroke.key = recorded;
        keystroke.key_char = None;
        Some(gpui::KeyUpEvent { keystroke })
    }

    /// Take the one owed key when it is the US-layout Shift counterpart of
    /// `released`, returning the name it was recorded under.
    fn take_renamed(&mut self, released: &str) -> Option<String> {
        let [owed] = self.keys.as_slice() else { return None };
        let mut released_glyphs = released.chars();
        let mut owed_glyphs = owed.chars();
        let (Some(released_glyph), None) = (released_glyphs.next(), released_glyphs.next()) else {
            return None;
        };
        let (Some(owed_glyph), None) = (owed_glyphs.next(), owed_glyphs.next()) else {
            return None;
        };
        if us_shift_counterpart(released_glyph) != Some(owed_glyph) {
            return None;
        }
        self.keys.pop()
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

        // A digit or symbol key is named by the glyph it produces, so Shift+1
        // goes down as `!` and comes up as `1` when Shift is let go first.
        let release = |key: &str| gpui::KeyUpEvent {
            keystroke: gpui::Keystroke {
                modifiers: gpui::Modifiers::default(),
                key: key.into(),
                key_char: Some(key.into()),
            },
        };
        let mut renamed = ForwardedPresses::default();
        renamed.sent(first, "!", true);
        let paired = renamed.release_for(first, &release("1")).expect("the same key");
        assert_eq!((paired.keystroke.key.as_str(), paired.keystroke.key_char), ("!", None));
        assert!(renamed.release_for(first, &release("1")).is_none(), "owed once");
        // The other direction: `1` goes down, Shift is pressed, `!` comes up.
        renamed.sent(first, "1", true);
        assert_eq!(
            renamed.release_for(first, &release("!")).map(|up| up.keystroke.key),
            Some("1".into())
        );
        // With a second key held the two glyphs may be two keys: no pairing.
        renamed.sent(first, "!", true);
        renamed.sent(first, "a", true);
        assert!(renamed.release_for(first, &release("1")).is_none());
        assert!(renamed.take_release(first, "!"), "the held key is still owed its own release");
        // A glyph another layout puts on Shift is not the US counterpart.
        let mut other_layout = ForwardedPresses::default();
        other_layout.sent(first, "\"", true);
        assert!(other_layout.release_for(first, &release("2")).is_none());

        // The oldest press is dropped once the bound is reached.
        let mut full = ForwardedPresses::default();
        for index in 0..=MAX_FORWARDED_PRESSES {
            full.sent(first, &format!("f{index}"), true);
        }
        assert!(!full.take_release(first, "f0"));
        assert!(full.take_release(first, "f1"));
    }
}
