//! Keybinding parser and layout-action dispatch for the GPUI client.
//!
//! This is a port of the winit-driven keybinding system in
//! `crates/scribe-client/src/input.rs`, retargeted at GPUI's
//! [`gpui::Keystroke`] / [`gpui::Modifiers`] model via the intermediate
//! [`KeyInput`] the terminal byte encoder already defines. It reproduces the
//! full [`Bindings`] parser (every configurable action from
//! [`scribe_common::config::KeybindingsConfig`]), all [`LayoutAction`] and
//! [`KeyAction`] variants named in the parity inventory, and the three-level
//! dispatch order the legacy client used: layout shortcuts, then palette /
//! settings / find, then fixed terminal-shortcut escape sequences, before the
//! generic byte encoder handles the key.
//!
//! Every bindable action is one row of the table at `bindable_actions!`
//! below: its name, which is its key under `[keybindings]`, and what it fires.
//! The [`Bindings`] struct, its parser and the dispatch order all come from
//! that table.

use gpui::Modifiers;
use scribe_common::config::{KeyComboList, KeybindingsConfig};

use crate::input::{KeyInput, KeyToken, NamedKey};

/// A set of parsed keybindings for a single action (one or more combos).
pub type BindingSet = Vec<Keybinding>;

/// Returns `true` if any binding in `set` matches the key event.
#[must_use]
pub fn any_matches(set: &BindingSet, input: &KeyInput) -> bool {
    set.iter().any(|b| b.matches(input))
}

/// A parsed key match target: either a single character or a named key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyMatch {
    /// A single character key (e.g. `'w'`, `'\\'`, `'-'`).
    Character(char),
    /// A named key (e.g. `Tab`, `Enter`).
    Named(NamedKey),
}

/// A parsed keybinding: required modifier state + key target.
#[derive(Debug, Clone, Copy)]
pub struct Keybinding {
    /// The exact modifier state required for this keybinding. Only the
    /// control/alt/shift/platform flags participate; the function flag is
    /// ignored so it never blocks an otherwise-matching chord.
    pub modifiers: Modifiers,
    /// The key that must be pressed.
    pub key: KeyMatch,
}

/// Shared display names for settings and command palette keycaps.
pub(crate) fn key_cap_label(token: &str) -> String {
    let named = match token.to_lowercase().as_str() {
        "ctrl" => "Ctrl",
        "shift" => "Shift",
        "alt" => "Alt",
        "cmd" | "super" => {
            if cfg!(target_os = "macos") {
                "Cmd"
            } else {
                "Super"
            }
        }
        "escape" | "esc" => "Esc",
        "enter" | "return" => "Enter",
        "space" => "Space",
        "backspace" => "Backspace",
        "delete" => "Delete",
        "tab" => "Tab",
        "pageup" => "Page Up",
        "pagedown" => "Page Down",
        "home" => "Home",
        "end" => "End",
        "left" => "Left",
        "right" => "Right",
        "up" => "Up",
        "down" => "Down",
        _ => return token.to_uppercase(),
    };
    named.to_owned()
}

impl Keybinding {
    /// Parse a keybinding string like `"ctrl+shift+w"` into a `Keybinding`.
    ///
    /// Returns `None` if the string is malformed or the key part is
    /// unrecognised. The modifier vocabulary matches the legacy client:
    /// `ctrl`, `shift`, `alt`, and `cmd`/`super` (mapped to GPUI's platform
    /// modifier).
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        let mut modifiers = Modifiers::default();
        let mut key_part: Option<String> = None;

        for part in s.split('+') {
            let lower = part.trim().to_lowercase();
            match lower.as_str() {
                "ctrl" => modifiers.control = true,
                "shift" => modifiers.shift = true,
                "alt" => modifiers.alt = true,
                "cmd" | "super" => modifiers.platform = true,
                _ => key_part = Some(lower),
            }
        }

        let key = match key_part?.as_str() {
            "tab" => KeyMatch::Named(NamedKey::Tab),
            "enter" | "return" => KeyMatch::Named(NamedKey::Enter),
            "space" => KeyMatch::Named(NamedKey::Space),
            "backspace" => KeyMatch::Named(NamedKey::Backspace),
            "escape" | "esc" => KeyMatch::Named(NamedKey::Escape),
            "delete" => KeyMatch::Named(NamedKey::Delete),
            "left" => KeyMatch::Named(NamedKey::ArrowLeft),
            "right" => KeyMatch::Named(NamedKey::ArrowRight),
            "up" => KeyMatch::Named(NamedKey::ArrowUp),
            "down" => KeyMatch::Named(NamedKey::ArrowDown),
            "pageup" => KeyMatch::Named(NamedKey::PageUp),
            "pagedown" => KeyMatch::Named(NamedKey::PageDown),
            "home" => KeyMatch::Named(NamedKey::Home),
            "end" => KeyMatch::Named(NamedKey::End),
            ch if ch.chars().count() == 1 => KeyMatch::Character(ch.chars().next()?),
            _ => return None,
        };

        Some(Self { modifiers, key })
    }

    /// Returns `true` if `input` matches this keybinding.
    ///
    /// Only key-down (press or auto-repeat) events can match; the modifier
    /// state must match exactly on the four real modifier flags (the GPUI
    /// function flag is ignored). Character matches compare against the
    /// unshifted base character case-insensitively, mirroring winit's
    /// `key_without_modifiers`, so `ctrl+w` fires regardless of caps state.
    #[must_use]
    pub fn matches(&self, input: &KeyInput) -> bool {
        if !input.is_down() {
            return false;
        }
        match self.key {
            KeyMatch::Character(c) => self.character_matches(c, input),
            KeyMatch::Named(named) => {
                modifiers_match(self.modifiers, input.modifiers)
                    && input.token == KeyToken::Named(named)
            }
        }
    }

    /// Match a character binding, allowing for GPUI's shifted-symbol spelling.
    ///
    /// GPUI can spell shifted symbols in two different ways. Linux backends
    /// often resolve the keysym at the active modifier level and drop the shift
    /// flag for single-character non-letter keys, so pressing `ctrl+shift+\`
    /// arrives as control plus the key `|` with shift clear. macOS can keep
    /// the shift flag *and* still report the shifted glyph (`}` for
    /// `cmd+shift+]`). Every shifted-symbol default binding —
    /// `split_vertical`, `split_horizontal`, `zoom_in`, `next_tab`, and
    /// `prev_tab` — is unreachable without accepting both spellings, so a
    /// shift-carrying character binding also matches its US-layout shifted
    /// glyph whether GPUI folded shift away or preserved it.
    fn character_matches(&self, target: char, input: &KeyInput) -> bool {
        let Some(base) = input.base else {
            return false;
        };
        if modifiers_match(self.modifiers, input.modifiers) {
            if base.eq_ignore_ascii_case(&target) {
                return true;
            }
            if self.modifiers.shift && shifted_ascii(target).is_some_and(|shifted| base == shifted)
            {
                return true;
            }
        }
        if !self.modifiers.shift || input.modifiers.shift {
            return false;
        }
        let Some(shifted) = shifted_ascii(target) else {
            return false;
        };
        let folded = Modifiers { shift: false, ..self.modifiers };
        modifiers_match(folded, input.modifiers) && base == shifted
    }
}

/// The glyph a US-layout key produces with Shift held, for the keys whose
/// shifted form is a distinct symbol.
///
/// Letters are absent on purpose: GPUI already reports them by their own
/// lowercase key and keeps the shift flag, so they match the ordinary way.
const fn shifted_ascii(key: char) -> Option<char> {
    let shifted = match key {
        '`' => '~',
        '1' => '!',
        '2' => '@',
        '3' => '#',
        '4' => '$',
        '5' => '%',
        '6' => '^',
        '7' => '&',
        '8' => '*',
        '9' => '(',
        '0' => ')',
        '-' => '_',
        '=' => '+',
        '[' => '{',
        ']' => '}',
        '\\' => '|',
        ';' => ':',
        '\'' => '"',
        ',' => '<',
        '.' => '>',
        '/' => '?',
        _ => return None,
    };
    Some(shifted)
}

/// The other glyph on the same US-layout key: the shifted form of an
/// unshifted digit or symbol, or the unshifted form of a shifted one.
#[must_use]
pub fn us_shift_counterpart(key: char) -> Option<char> {
    const UNSHIFTED: &str = "`1234567890-=[]\\;',./";
    shifted_ascii(key).or_else(|| UNSHIFTED.chars().find(|base| shifted_ascii(*base) == Some(key)))
}

/// Compare two modifier states on the four real modifiers, ignoring the GPUI
/// function flag (which no keybinding string can request).
fn modifiers_match(required: Modifiers, actual: Modifiers) -> bool {
    required.control == actual.control
        && required.alt == actual.alt
        && required.shift == actual.shift
        && required.platform == actual.platform
}

/// What a bound chord does when it fires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fires {
    /// A layout command (split, close, focus, tabs, clipboard, and so on).
    Layout(LayoutAction),
    /// Open the command palette overlay.
    Palette,
    /// Open the settings window.
    Settings,
    /// Open the find-in-scrollback overlay.
    Find,
    /// Send this fixed escape sequence to the PTY.
    Terminal(&'static [u8]),
}

impl Fires {
    fn key_action(self) -> KeyAction {
        match self {
            Self::Layout(action) => KeyAction::Layout(action),
            Self::Palette => KeyAction::OpenCommandPalette,
            Self::Settings => KeyAction::OpenSettings,
            Self::Find => KeyAction::OpenFind,
            Self::Terminal(bytes) => KeyAction::Terminal(bytes.to_vec()),
        }
    }
}

/// One action's parsed bindings beside what they fire.
struct Bound<'a> {
    set: &'a BindingSet,
    fires: Fires,
}

/// Declare every bindable action once.
///
/// Each row is `name => what it fires`. From the rows come the [`Bindings`]
/// struct with one field per action, [`Bindings::parse`], which reads the
/// config field of the same name, and the dispatch table, whose order is the
/// order of the rows.
///
/// A row whose name is not a field of [`KeybindingsConfig`] does not compile.
/// A config field with no row is caught by the precedence test, which starts
/// from the config's keys. An action used to be a field here, a line in the
/// parser and a row in one of five dispatch tables, and a forgotten table row
/// left a shortcut that parsed, could be configured, and never fired.
macro_rules! bindable_actions {
    ($( $name:ident => $fires:expr, )+) => {
        /// All parsed keybindings for the client, one set per bindable action.
        #[derive(Debug, Clone)]
        pub struct Bindings {
            $( pub $name: BindingSet, )+
        }

        impl Bindings {
            /// Every bindable action's name, which is its key under
            /// `[keybindings]`, in dispatch order.
            pub const NAMES: &'static [&'static str] = &[$( stringify!($name), )+];

            /// Parse all keybindings from config.
            ///
            /// Defaults are defined in [`KeybindingsConfig::default()`] (the
            /// single source of truth). Serde fills them in for any missing
            /// config fields, so every list is non-empty by the time it
            /// reaches here. Invalid entries are skipped with a warning.
            #[must_use]
            pub fn parse(config: &KeybindingsConfig) -> Self {
                Self { $( $name: parse_set(&config.$name), )+ }
            }

            /// Every action's bindings with what they fire, in dispatch order.
            fn table(&self) -> [Bound<'_>; Self::NAMES.len()] {
                [$( Bound { set: &self.$name, fires: $fires }, )+]
            }
        }
    };
}

// The order of the rows is the dispatch order: when a config binds one chord
// to several actions, the first row that has it fires. Layout actions come
// first, then the overlays, then the fixed escape sequences, and the order
// inside each is the one the client has always had. It is pinned by
// `a_shared_chord_goes_to_the_same_action_it_always_did`; do not sort it.
bindable_actions! {
    // Panes
    split_vertical => Fires::Layout(LayoutAction::SplitVertical),
    split_horizontal => Fires::Layout(LayoutAction::SplitHorizontal),
    close_pane => Fires::Layout(LayoutAction::ClosePane),
    cycle_pane => Fires::Layout(LayoutAction::FocusNext),
    focus_left => Fires::Layout(LayoutAction::FocusLeft),
    focus_right => Fires::Layout(LayoutAction::FocusRight),
    focus_up => Fires::Layout(LayoutAction::FocusUp),
    focus_down => Fires::Layout(LayoutAction::FocusDown),
    equalize => Fires::Layout(LayoutAction::Equalize),

    // Workspaces
    workspace_split_vertical => Fires::Layout(LayoutAction::WorkspaceSplitVertical),
    workspace_split_horizontal => Fires::Layout(LayoutAction::WorkspaceSplitHorizontal),
    workspace_focus_left => Fires::Layout(LayoutAction::WorkspaceFocusLeft),
    workspace_focus_right => Fires::Layout(LayoutAction::WorkspaceFocusRight),
    workspace_focus_up => Fires::Layout(LayoutAction::WorkspaceFocusUp),
    workspace_focus_down => Fires::Layout(LayoutAction::WorkspaceFocusDown),

    // Tabs and windows
    new_window => Fires::Layout(LayoutAction::NewWindow),
    new_claude_tab => Fires::Layout(LayoutAction::NewClaudeTab),
    new_claude_resume_tab => Fires::Layout(LayoutAction::NewClaudeResumeTab),
    new_codex_tab => Fires::Layout(LayoutAction::NewCodexTab),
    new_codex_resume_tab => Fires::Layout(LayoutAction::NewCodexResumeTab),
    new_pi_tab => Fires::Layout(LayoutAction::NewPiTab),
    new_tab => Fires::Layout(LayoutAction::NewTab),
    close_tab => Fires::Layout(LayoutAction::CloseTab),
    next_tab => Fires::Layout(LayoutAction::NextTab),
    prev_tab => Fires::Layout(LayoutAction::PrevTab),
    select_tab_1 => Fires::Layout(LayoutAction::SelectTab(0)),
    select_tab_2 => Fires::Layout(LayoutAction::SelectTab(1)),
    select_tab_3 => Fires::Layout(LayoutAction::SelectTab(2)),
    select_tab_4 => Fires::Layout(LayoutAction::SelectTab(3)),
    select_tab_5 => Fires::Layout(LayoutAction::SelectTab(4)),
    select_tab_6 => Fires::Layout(LayoutAction::SelectTab(5)),
    select_tab_7 => Fires::Layout(LayoutAction::SelectTab(6)),
    select_tab_8 => Fires::Layout(LayoutAction::SelectTab(7)),
    select_tab_9 => Fires::Layout(LayoutAction::SelectTab(8)),

    // Clipboard, scrollback and zoom
    copy => Fires::Layout(LayoutAction::CopySelection),
    paste => Fires::Layout(LayoutAction::PasteClipboard),
    scroll_up => Fires::Layout(LayoutAction::ScrollUp),
    scroll_down => Fires::Layout(LayoutAction::ScrollDown),
    scroll_top => Fires::Layout(LayoutAction::ScrollTop),
    scroll_bottom => Fires::Layout(LayoutAction::ScrollBottom),
    prompt_jump_up => Fires::Layout(LayoutAction::PromptJumpUp),
    prompt_jump_down => Fires::Layout(LayoutAction::PromptJumpDown),
    jump_to_failure => Fires::Layout(LayoutAction::JumpToFailure),
    zoom_in => Fires::Layout(LayoutAction::ZoomIn),
    zoom_out => Fires::Layout(LayoutAction::ZoomOut),
    zoom_reset => Fires::Layout(LayoutAction::ZoomReset),

    // Overlays, after every layout action
    command_palette => Fires::Palette,
    settings => Fires::Settings,
    find => Fires::Find,

    // Terminal shortcuts: fixed escape sequences sent to the PTY, last
    word_left => Fires::Terminal(b"\x1b[1;5D"),
    word_right => Fires::Terminal(b"\x1b[1;5C"),
    delete_word_backward => Fires::Terminal(&[0x1b, 0x7f]),
    delete_word_backward_ctrl => Fires::Terminal(&[0x08]),
    delete_word_forward => Fires::Terminal(b"\x1b[3;5~"),
    line_start => Fires::Terminal(b"\x1b[1;5H"),
    line_end => Fires::Terminal(b"\x1b[1;5F"),
}

/// Parse a combo list into a [`BindingSet`], skipping invalid entries.
///
/// Returns an empty set if the list is empty or all entries are invalid.
/// Defaults are provided by [`KeybindingsConfig::default()`] via serde, so the
/// list is always populated for well-formed configs.
fn parse_set(list: &KeyComboList) -> BindingSet {
    list.as_slice()
        .iter()
        .filter_map(|s| {
            let kb = Keybinding::parse(s);
            if kb.is_none() {
                tracing::warn!(binding = s.as_str(), "invalid keybinding string, skipping");
            }
            kb
        })
        .collect()
}

/// Layout commands intercepted before normal key translation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutAction {
    // Panes
    /// Split the focused pane vertically (side-by-side).
    SplitVertical,
    /// Split the focused pane horizontally (top/bottom).
    SplitHorizontal,
    /// Close the focused pane.
    ClosePane,
    /// Cycle focus to the next pane.
    FocusNext,
    /// Move focus to the pane on the left.
    FocusLeft,
    /// Move focus to the pane on the right.
    FocusRight,
    /// Move focus to the pane above.
    FocusUp,
    /// Move focus to the pane below.
    FocusDown,
    /// Reset every workspace-region and pane split to equal space.
    Equalize,

    // Workspaces
    /// Split the window to create a workspace side-by-side.
    WorkspaceSplitVertical,
    /// Split the window to create a workspace top/bottom.
    WorkspaceSplitHorizontal,
    /// Move focus to the workspace on the left.
    WorkspaceFocusLeft,
    /// Move focus to the workspace on the right.
    WorkspaceFocusRight,
    /// Move focus to the workspace above.
    WorkspaceFocusUp,
    /// Move focus to the workspace below.
    WorkspaceFocusDown,

    // Tabs
    /// Create a new tab in the focused workspace.
    NewTab,
    /// Open a new tab running Claude Code in the focused workspace.
    NewClaudeTab,
    /// Open a new tab resuming Claude Code in the focused workspace.
    NewClaudeResumeTab,
    /// Open a new tab running Codex in the focused workspace.
    NewCodexTab,
    /// Open a new tab resuming Codex in the focused workspace.
    NewCodexResumeTab,
    /// Open a new tab running Pi in the focused workspace.
    NewPiTab,
    /// Close the active tab in the focused workspace.
    CloseTab,
    /// Switch to the next tab.
    NextTab,
    /// Switch to the previous tab.
    PrevTab,
    /// Jump to a specific tab (0-indexed).
    SelectTab(usize),

    // Window
    /// Open a new window.
    NewWindow,

    // Clipboard
    /// Copy the current selection to the clipboard.
    CopySelection,
    /// Paste from the clipboard into the focused session.
    PasteClipboard,

    // Navigation
    /// Scroll up by one page in the focused pane.
    ScrollUp,
    /// Scroll down by one page in the focused pane.
    ScrollDown,
    /// Scroll to the top of the scrollback buffer.
    ScrollTop,
    /// Scroll to the bottom (live view).
    ScrollBottom,
    /// Jump to the previous prompt mark.
    PromptJumpUp,
    /// Jump to the next prompt mark.
    PromptJumpDown,
    /// Jump to the most recent failed command.
    JumpToFailure,

    // View
    /// Increase the font size.
    ZoomIn,
    /// Decrease the font size.
    ZoomOut,
    /// Reset the font size to the configured default.
    ZoomReset,
}

/// A shell-owned overlay the client opens from a fixed, non-configurable chord.
///
/// These are the surfaces that have no `KeybindingsConfig` field yet, so the
/// shell hard-codes a chord for them. Because they are not in the binding
/// tables, nothing stops a hard-coded chord from colliding with a user-facing
/// action — which is exactly how the Linux `close_tab` default (`ctrl+shift+q`)
/// became unreachable. [`translate_overlay_chord`] resolves that collision in
/// one place, in favour of the configured binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayChord {
    /// Cycle the failed-link annotation visual-test demo. A test seam: see
    /// [`TEST_SEAM_CHORDS`].
    AnnotationDemo,
    /// Open the close-confirmation dialog.
    CloseDialog,
    /// Open a demo clipboard-confirmation dialog. A test seam: see
    /// [`TEST_SEAM_CHORDS`].
    ClipboardDialog,
    /// Toggle vi / copy mode over the terminal grid.
    ///
    /// Vi mode is a shell-owned keyboard mode rather than a painted overlay,
    /// but it lands here for the same reason the surfaces above do:
    /// [`KeybindingsConfig`] has no field for it, so the shell has to name a
    /// chord, and naming it here is what makes it yield to a user rebind that
    /// happens to land on the same keys.
    ViMode,
}

/// The fixed chord for each user-facing [`OverlayChord`].
///
/// Every entry is deliberately kept off the default binding table so the
/// overlays stay reachable out of the box: `ctrl+shift+q` (`close_tab`) and
/// `ctrl+shift+n` (`new_window`) are user actions and are therefore NOT used
/// here. A rebind can still move a user action onto one of these chords, which
/// [`translate_overlay_chord`] resolves in the user's favour.
pub const OVERLAY_CHORDS: [(&str, OverlayChord); 2] =
    [("ctrl+shift+d", OverlayChord::CloseDialog), ("ctrl+shift+space", OverlayChord::ViMode)];

/// Environment switch that arms [`TEST_SEAM_CHORDS`].
///
/// An environment variable rather than a cargo feature because the visual E2E
/// suite drives the staged release binaries: a feature would make the tested
/// binary differ from the shipped one. `docker/entrypoint-visual.sh` exports
/// it for every visual script.
pub const TEST_SEAM_CHORDS_ENV: &str = "SCRIBE_VISUAL_TEST_SEAMS";

/// The fixed chords for the visual-test seams.
///
/// These paint demo state a scripted test needs a deterministic way to raise.
/// They are claimed only while [`TEST_SEAM_CHORDS_ENV`] is truthy, so on an
/// ordinary launch both chords stay ordinary keystrokes for the terminal
/// application.
pub const TEST_SEAM_CHORDS: [(&str, OverlayChord); 2] = [
    ("ctrl+shift+u", OverlayChord::AnnotationDemo),
    ("ctrl+shift+k", OverlayChord::ClipboardDialog),
];

/// Whether [`TEST_SEAM_CHORDS`] are claimed by this process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestSeamChords {
    /// An ordinary launch: the seam chords are plain keystrokes.
    Off,
    /// A visual-test launch: the seam chords open their demos.
    Armed,
}

impl TestSeamChords {
    /// Resolve the switch from [`TEST_SEAM_CHORDS_ENV`]. Call once at startup.
    #[must_use]
    pub fn from_env() -> Self {
        let armed = std::env::var_os(TEST_SEAM_CHORDS_ENV)
            .as_deref()
            .is_some_and(crate::animation::env_is_truthy);
        if armed { Self::Armed } else { Self::Off }
    }
}

/// Match a key event against the shell-owned overlay chords.
///
/// A configured binding always wins: when `input` resolves to any
/// [`KeyAction`], this returns `None` so the caller falls through to the
/// binding dispatcher instead of swallowing the keystroke. That precedence is
/// what keeps every bound action reachable no matter which chord the shell
/// hard-codes, and it survives a rebind in either direction.
///
/// [`TestSeamChords::Armed`] adds [`TEST_SEAM_CHORDS`] to the table; without
/// it those chords are not claimed and reach the terminal encoder like any
/// other key.
#[must_use]
pub fn translate_overlay_chord(
    input: &KeyInput,
    bindings: &Bindings,
    test_seams: TestSeamChords,
) -> Option<OverlayChord> {
    if !input.is_down() {
        return None;
    }
    if translate_key_action(input, bindings).is_some() {
        return None;
    }
    let seams: &[(&str, OverlayChord)] = match test_seams {
        TestSeamChords::Armed => &TEST_SEAM_CHORDS,
        TestSeamChords::Off => &[],
    };
    OVERLAY_CHORDS.iter().chain(seams).find_map(|(combo, chord)| {
        Keybinding::parse(combo).is_some_and(|binding| binding.matches(input)).then_some(*chord)
    })
}

/// Result of translating a key event against the bindings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyAction {
    /// Terminal byte sequence to send to the PTY.
    Terminal(Vec<u8>),
    /// Layout command (split, close, focus, tabs, clipboard, etc.).
    Layout(LayoutAction),
    /// Open the settings window.
    OpenSettings,
    /// Open the command palette overlay.
    OpenCommandPalette,
    /// Open the find-in-scrollback overlay.
    OpenFind,
}

/// Match a key event against the binding table, returning the intercepted
/// action if one fires.
///
/// The first row of the table that has the chord fires, which gives the
/// legacy dispatch order: layout shortcuts, then palette, settings and find,
/// then the fixed terminal-shortcut escape sequences. The caller runs its
/// generic terminal byte encoder when this returns `None`. All intercepts are
/// press/repeat gated, matching the legacy `Pressed` gate.
#[must_use]
pub fn translate_key_action(input: &KeyInput, bindings: &Bindings) -> Option<KeyAction> {
    if !input.is_down() {
        return None;
    }
    bindings
        .table()
        .iter()
        .find(|row| any_matches(row.set, input))
        .map(|row| row.fires.key_action())
}

/// Check for layout shortcuts using the provided bindings.
#[must_use]
pub fn translate_layout_shortcut(input: &KeyInput, bindings: &Bindings) -> Option<LayoutAction> {
    bindings.table().iter().find_map(|row| match row.fires {
        Fires::Layout(action) if any_matches(row.set, input) => Some(action),
        _ => None,
    })
}

/// Check configurable terminal shortcut bindings.
///
/// Each binding maps a key combination to a fixed escape sequence sent to the
/// PTY.
#[must_use]
pub fn translate_terminal_shortcut(input: &KeyInput, bindings: &Bindings) -> Option<Vec<u8>> {
    bindings.table().iter().find_map(|row| match row.fires {
        Fires::Terminal(bytes) if any_matches(row.set, input) => Some(bytes.to_vec()),
        _ => None,
    })
}

#[cfg(test)]
mod tests;
