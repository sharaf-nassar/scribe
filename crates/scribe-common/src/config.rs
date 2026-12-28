use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use serde::{Deserialize, Serialize};

use crate::agent::AgentPolicyMode;
use crate::ai_state::AiProvider;
use crate::app::current_config_dir;
use crate::error::ScribeError;
use crate::theme::{self, Theme, ThemeColors, hex_to_rgba, rgba_to_hex};

// ---------------------------------------------------------------------------
// KeyComboList — a keybinding field that holds one or more key combos
// ---------------------------------------------------------------------------

/// Maximum number of key combos allowed per action.
pub const MAX_BINDINGS: usize = 5;

/// A list of key combo strings for a single keybinding action.
///
/// Deserializes from either a bare TOML string (`"ctrl+shift+w"`) for backward
/// compatibility, or a TOML array (`["ctrl+shift+w", "ctrl+w"]`).  Always
/// serializes as an array.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyComboList(pub Vec<String>);

impl KeyComboList {
    /// Create a list containing a single combo.
    pub fn single(s: &str) -> Self {
        Self(vec![String::from(s)])
    }

    /// Create from a vec, clamping to [`MAX_BINDINGS`].
    pub fn from_vec(mut v: Vec<String>) -> Self {
        v.truncate(MAX_BINDINGS);
        Self(v)
    }

    /// Borrow the underlying combo strings.
    pub fn as_slice(&self) -> &[String] {
        &self.0
    }
}

impl Serialize for KeyComboList {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

/// Visitor for deserializing a [`KeyComboList`] from either a string or array.
struct KeyComboVisitor;

impl<'de> serde::de::Visitor<'de> for KeyComboVisitor {
    type Value = KeyComboList;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a string or array of strings")
    }

    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(KeyComboList(vec![v.to_owned()]))
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut v = Vec::with_capacity(seq.size_hint().unwrap_or(1));
        while let Some(s) = seq.next_element::<String>()? {
            v.push(s);
        }
        v.truncate(MAX_BINDINGS);
        Ok(KeyComboList(v))
    }
}

impl<'de> Deserialize<'de> for KeyComboList {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(KeyComboVisitor)
    }
}

// ---------------------------------------------------------------------------
// Defaults
// ---------------------------------------------------------------------------
//
// A config struct with a hand-written `Default` carries `#[serde(default)]` on
// the struct itself, so a key missing from its table is filled from that
// `Default` and a field's default is stated in exactly one place. A new key is
// a field plus a line in the `Default` impl; it takes no serde attribute.
//
// The exceptions are deliberate. [`AiStateEntry`] has a required colour and no
// `Default`, so its optional fields keep their own attributes. The structs
// that derive `Default` (every field at its type's default) keep per-field
// `#[serde(default)]`. And [`ClipboardPolicyConfig`] and [`AgentApiConfig`]
// deserialize by hand, through a raw mirror, in order to clamp.

// ---------------------------------------------------------------------------
// Numeric bounds
// ---------------------------------------------------------------------------

/// An inclusive numeric range for one setting.
///
/// Each range below is the only statement of its numbers. The settings window
/// builds the control's stepper from it and its write path clamps with it, so
/// the two cannot drift apart the way separately typed literals did.
///
/// There are two kinds, told apart by name:
///
/// - `*_BOUND` is a limit on the setting itself. [`ScribeConfig::clamped`]
///   applies it whenever a config is read from a file, so no part of the
///   program ever sees a value outside it.
/// - `*_SETTINGS_RANGE` is only what the settings window offers and writes.
///   The runtime acts on these values as given (a listener port, a timeout, a
///   participant limit), so a file may hold a value outside the range and
///   loading does not change it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bound<T> {
    pub min: T,
    pub max: T,
}

impl<T: Copy + PartialOrd> Bound<T> {
    #[must_use]
    pub const fn new(min: T, max: T) -> Self {
        Self { min, max }
    }

    /// `value`, moved to the nearer end when it lies outside the range. A
    /// value that compares with neither end (a float NaN) is returned as is.
    #[must_use]
    pub fn clamp(self, value: T) -> T {
        if value < self.min {
            self.min
        } else if value > self.max {
            self.max
        } else {
            value
        }
    }
}

/// Terminal font size in pixels. The renderer never draws below the lower end,
/// which is why it is the floor here too.
pub const FONT_SIZE_BOUND: Bound<f32> = Bound::new(6.0, 72.0);
/// Regular and bold font weight, on the OpenType 100–900 scale.
pub const FONT_WEIGHT_BOUND: Bound<u16> = Bound::new(100, 900);
/// Extra pixels between text rows.
pub const LINE_PADDING_BOUND: Bound<u16> = Bound::new(0, 20);
/// Window background opacity.
pub const OPACITY_BOUND: Bound<f32> = Bound::new(0.0, 1.0);
/// `appearance.scrollbar_width`, a key the GPUI client no longer draws from.
pub const SCROLLBAR_WIDTH_BOUND: Bound<f32> = Bound::new(0.0, 20.0);
/// Width of the focused pane's border.
pub const FOCUS_BORDER_WIDTH_BOUND: Bound<f32> = Bound::new(1.0, 10.0);
/// Vertical room added around the tab row.
pub const TAB_BAR_PADDING_BOUND: Bound<f32> = Bound::new(0.0, 20.0);
/// Height of the status bar.
pub const STATUS_BAR_HEIGHT_BOUND: Bound<f32> = Bound::new(8.0, 48.0);
/// Height of a tab.
pub const TAB_HEIGHT_BOUND: Bound<f32> = Bound::new(16.0, 60.0);
/// An explicit prompt-bar font size. Unset, the bar follows the terminal font
/// and this does not apply.
pub const PROMPT_BAR_FONT_SIZE_BOUND: Bound<f32> = Bound::new(8.0, 32.0);
/// Height of the AI state indicator bar.
pub const INDICATOR_HEIGHT_BOUND: Bound<f32> = Bound::new(1.0, 10.0);
/// Scrollback depth; see [`MAX_SCROLLBACK_LINES`].
pub const SCROLLBACK_LINES_BOUND: Bound<u32> = Bound::new(0, MAX_SCROLLBACK_LINES);
/// OSC 52 write cap; see [`CLIPBOARD_MAX_WRITE_BYTES_CEILING`].
pub const CLIPBOARD_MAX_WRITE_BYTES_BOUND: Bound<u64> =
    Bound::new(0, CLIPBOARD_MAX_WRITE_BYTES_CEILING);

/// Shortest update-check interval the server runs, in seconds. A shorter
/// stored interval is raised to this on load.
pub const UPDATE_CHECK_INTERVAL_MIN_SECS: u64 = 300;
/// The update-check interval the settings window offers, in whole hours. A
/// file may hold a longer interval, or one between five minutes and an hour.
pub const UPDATE_CHECK_INTERVAL_HOURS_SETTINGS_RANGE: Bound<u64> = Bound::new(1, 168);
/// Auto-clear timeout of an AI indicator state, in seconds. A negative value
/// means nothing and is raised to zero on load; the upper end is not enforced.
pub const AI_STATE_TIMEOUT_SECS_SETTINGS_RANGE: Bound<f32> = Bound::new(0.0, 120.0);
/// Pulse period of an AI indicator state, in milliseconds. Slower pulses in a
/// file are honoured across the whole `u32` range.
pub const AI_STATE_PULSE_MS_SETTINGS_RANGE: Bound<u32> = Bound::new(0, 5000);
/// Desktop notification timeout in seconds, used with the custom timeout mode.
pub const NOTIFICATION_TIMEOUT_SECS_SETTINGS_RANGE: Bound<u32> = Bound::new(0, 120);
/// A remote-control listener port (tailnet and LAN alike). The server binds
/// whatever the file says.
pub const REMOTE_PORT_SETTINGS_RANGE: Bound<u16> = Bound::new(1024, 65535);
/// Remote participants per shared window, where `0` stands for no limit.
pub const REMOTE_PARTICIPANT_LIMIT_SETTINGS_RANGE: Bound<u32> = Bound::new(0, 64);

// ---------------------------------------------------------------------------
// Top-level config
// ---------------------------------------------------------------------------

/// Unified configuration for Scribe, shared between server and client.
///
/// Deserialized from `~/.config/scribe/config.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScribeConfig {
    #[serde(default)]
    pub appearance: AppearanceConfig,
    #[serde(default)]
    pub theme: Option<ThemeConfig>,
    #[serde(default)]
    pub terminal: TerminalConfig,
    #[serde(default)]
    pub keybindings: KeybindingsConfig,
    #[serde(default)]
    pub workspaces: WorkspacesConfig,
    #[serde(default)]
    pub github_ci: GithubCiConfig,
    /// Policy and bounds for the local agent control surface. An absent table
    /// keeps every capability denied and uses bounded defaults.
    #[serde(default)]
    pub agent_api: AgentApiConfig,
    #[serde(default)]
    pub update: UpdateConfig,
    #[serde(default)]
    pub notifications: NotificationsConfig,
    #[serde(default)]
    pub remote: RemoteConfig,
}

// ---------------------------------------------------------------------------
// Appearance
// ---------------------------------------------------------------------------

#[allow(
    clippy::struct_excessive_bools,
    reason = "Appearance groups independent user-facing on/off toggles (ligatures, cursor blink, animations), not a state machine that would be cleaner as an enum."
)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    pub font: String,
    pub font_size: f32,
    pub font_weight: u16,
    pub font_weight_bold: u16,
    pub ligatures: bool,
    /// Whether the GPUI client plays UI transitions and smooth scrolling.
    /// Doubles as the reduce-motion user setting; the GPUI client's
    /// `SCRIBE_DISABLE_ANIMATIONS` env override force-disables it for E2E
    /// determinism. Ignored by the legacy client.
    pub animations: bool,
    pub line_padding: u16,
    pub cursor_shape: CursorShape,
    pub cursor_blink: bool,
    /// Whether a pane's settled text is held on the GPU as one texture and
    /// recomposited, instead of re-issuing every glyph each frame.
    ///
    /// Linux only: the retained path lives in the wgpu renderer, and macOS
    /// draws through Metal, so this key does nothing there. It was measured
    /// lowering both CPU and GPU cost per frame, but on a single NVIDIA/Vulkan
    /// machine, which is why it can be turned off without a rebuild. Changing
    /// it takes effect on the next repaint; content the prototype does not
    /// support falls back to ordinary painting on its own.
    pub retained_gpu_bases: bool,
    pub opacity: f32,
    pub theme: String,
    pub scrollbar_width: f32,
    pub scrollbar_color: Option<String>,
    /// Override color for active pane and workspace focus borders (`#rrggbb`).
    /// Falls back to the theme accent color when `None`.
    pub focus_border_color: Option<String>,
    pub focus_border_width: f32,
    /// Vertical padding added to `tab_height` for the effective tab bar row height.
    pub tab_bar_padding: f32,
    pub status_bar_height: f32,
    pub tab_height: f32,
    /// Override color for the second prompt bar row background (`#rrggbb`).
    #[serde(alias = "prompt_bar_bg")]
    pub prompt_bar_second_row_bg: Option<String>,
    /// Override color for the first prompt bar row background (`#rrggbb`).
    pub prompt_bar_first_row_bg: Option<String>,
    /// Override color for prompt bar text (`#rrggbb`).
    pub prompt_bar_text: Option<String>,
    /// Override color for the first prompt icon (`#rrggbb`).
    pub prompt_bar_icon_first: Option<String>,
    /// Override color for the latest prompt icon (`#rrggbb`).
    pub prompt_bar_icon_latest: Option<String>,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            font: default_font(),
            font_size: default_font_size(),
            font_weight: default_font_weight(),
            font_weight_bold: default_font_weight_bold(),
            ligatures: true,
            animations: true,
            line_padding: 0,
            cursor_shape: CursorShape::default(),
            cursor_blink: true,
            retained_gpu_bases: true,
            opacity: default_opacity(),
            theme: default_theme_name(),
            scrollbar_width: default_scrollbar_width(),
            scrollbar_color: None,
            focus_border_color: None,
            focus_border_width: default_focus_border_width(),
            tab_bar_padding: default_tab_bar_padding(),
            status_bar_height: default_status_bar_height(),
            tab_height: default_tab_height(),
            prompt_bar_second_row_bg: None,
            prompt_bar_first_row_bg: None,
            prompt_bar_text: None,
            prompt_bar_icon_first: None,
            prompt_bar_icon_latest: None,
        }
    }
}

fn default_font() -> String {
    String::from("JetBrains Mono")
}

fn default_font_size() -> f32 {
    14.0
}

fn default_font_weight() -> u16 {
    400
}

fn default_font_weight_bold() -> u16 {
    700
}

fn default_true() -> bool {
    true
}

fn default_notification_timeout_secs() -> u32 {
    10
}

fn default_opacity() -> f32 {
    1.0
}

fn default_theme_name() -> String {
    String::from("minimal-dark")
}

fn default_scrollbar_width() -> f32 {
    6.0
}

fn default_focus_border_width() -> f32 {
    2.0
}

fn default_tab_bar_padding() -> f32 {
    8.0
}

fn default_status_bar_height() -> f32 {
    36.0
}

fn default_tab_height() -> f32 {
    28.0
}

// ---------------------------------------------------------------------------
// Content padding
//
// The GPUI client paints a pane's grid edge to edge, so there is no
// `content_padding` setting: reserving pixels the paint path never inset was
// how the reported grid came to be wider than the rendered one.

impl AppearanceConfig {
    /// Return a copy with every bounded appearance value held to its
    /// [`Bound`].
    #[must_use]
    pub fn clamped(self) -> Self {
        Self {
            font_size: FONT_SIZE_BOUND.clamp(self.font_size),
            font_weight: FONT_WEIGHT_BOUND.clamp(self.font_weight),
            font_weight_bold: FONT_WEIGHT_BOUND.clamp(self.font_weight_bold),
            line_padding: LINE_PADDING_BOUND.clamp(self.line_padding),
            opacity: OPACITY_BOUND.clamp(self.opacity),
            scrollbar_width: SCROLLBAR_WIDTH_BOUND.clamp(self.scrollbar_width),
            focus_border_width: FOCUS_BORDER_WIDTH_BOUND.clamp(self.focus_border_width),
            tab_bar_padding: TAB_BAR_PADDING_BOUND.clamp(self.tab_bar_padding),
            status_bar_height: STATUS_BAR_HEIGHT_BOUND.clamp(self.status_bar_height),
            tab_height: TAB_HEIGHT_BOUND.clamp(self.tab_height),
            ..self
        }
    }
}

impl ScribeConfig {
    /// Return a copy with every `*_BOUND` applied, plus the two floors the
    /// runtime itself enforces (the update-check interval and a state timeout).
    ///
    /// Every path that reads a config from a file goes through this, so a
    /// hand-edited value outside a bound is corrected before anything uses it
    /// rather than at the first place that happens to clamp. The
    /// `*_SETTINGS_RANGE` values are left alone; see [`Bound`].
    #[must_use]
    pub fn clamped(mut self) -> Self {
        self.appearance = self.appearance.clamped();

        let terminal = &mut self.terminal;
        terminal.scrollback_lines = SCROLLBACK_LINES_BOUND.clamp(terminal.scrollback_lines);
        terminal.prompt_bar.font_size =
            terminal.prompt_bar.font_size.map(|size| PROMPT_BAR_FONT_SIZE_BOUND.clamp(size));
        terminal.ai_session.indicator_height =
            INDICATOR_HEIGHT_BOUND.clamp(terminal.ai_session.indicator_height);
        terminal.clipboard_policy.max_write_bytes =
            CLIPBOARD_MAX_WRITE_BYTES_BOUND.clamp(terminal.clipboard_policy.max_write_bytes);
        let states = &mut terminal.ai_session.ai_states;
        for entry in [
            &mut states.processing,
            &mut states.waiting_for_input,
            &mut states.permission_prompt,
            &mut states.error,
            &mut states.waiting_for_background,
        ] {
            entry.timeout_secs = entry.timeout_secs.max(AI_STATE_TIMEOUT_SECS_SETTINGS_RANGE.min);
        }

        self.update.check_interval_secs =
            self.update.check_interval_secs.max(UPDATE_CHECK_INTERVAL_MIN_SECS);
        self
    }
}

// ---------------------------------------------------------------------------
// Cursor shape
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CursorShape {
    #[default]
    Block,
    Beam,
    Underline,
}

// ---------------------------------------------------------------------------
// Prompt bar position
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PromptBarPosition {
    #[default]
    Top,
    Bottom,
}

// ---------------------------------------------------------------------------
// Theme (inline custom definition)
// ---------------------------------------------------------------------------

/// Optional inline theme definition in the config file.
///
/// When `appearance.theme == "custom"`, these values are used to build a
/// runtime `Theme`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeConfig {
    pub name: String,
    pub foreground: String,
    pub background: String,
    pub cursor: String,
    pub cursor_accent: String,
    pub selection: String,
    pub selection_foreground: String,
    pub colors: Vec<String>,
}

// ---------------------------------------------------------------------------
// AI State Colors
// ---------------------------------------------------------------------------

/// A color reference that can be either a fixed hex colour or an ANSI palette
/// index (0–15) that adapts to the active theme.
///
/// TOML format: `"#rrggbb"` for hex, `"ansi:N"` for palette index.
#[derive(Debug, Clone, PartialEq)]
pub enum AiColor {
    /// Fixed sRGB colour parsed from `#rrggbb`.
    /// Note: alpha is not preserved through serialization (hex is RGB only).
    Hex([f32; 4]),
    /// ANSI palette index (0–15), resolved at render time.
    Ansi(u8),
}

impl AiColor {
    /// Resolve to a concrete `[f32; 4]` colour given the current ANSI palette.
    #[must_use]
    pub fn resolve(&self, ansi_colors: &[[f32; 4]; 16]) -> [f32; 4] {
        match self {
            Self::Hex(c) => *c,
            Self::Ansi(idx) => {
                ansi_colors.get(usize::from(*idx)).copied().unwrap_or([1.0, 1.0, 1.0, 1.0])
            }
        }
    }
}

impl Serialize for AiColor {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Hex(c) => serializer.serialize_str(&rgba_to_hex(*c)),
            Self::Ansi(idx) => serializer.serialize_str(&format!("ansi:{idx}")),
        }
    }
}

impl<'de> Deserialize<'de> for AiColor {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        if let Some(rest) = s.strip_prefix("ansi:") {
            let idx: u8 = rest.parse().map_err(serde::de::Error::custom)?;
            if idx > 15 {
                return Err(serde::de::Error::custom("ANSI index must be 0–15"));
            }
            Ok(Self::Ansi(idx))
        } else {
            hex_to_rgba(&s).map(Self::Hex).map_err(serde::de::Error::custom)
        }
    }
}

/// Per-state configuration for a single AI indicator state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiStateEntry {
    /// Show a coloured bar under the tab label.
    #[serde(default = "default_true")]
    pub tab_indicator: bool,
    /// Show a coloured border around the pane.
    #[serde(default = "default_true")]
    pub pane_border: bool,
    /// Indicator colour (hex or ANSI palette index).
    pub color: AiColor,
    /// Pulse animation duration in milliseconds. `0` means no pulsing.
    #[serde(default = "default_pulse_duration")]
    pub pulse_ms: u32,
    /// Auto-clear timeout in seconds. `0` means the state persists until
    /// explicitly replaced by another state.
    #[serde(default)]
    pub timeout_secs: f32,
}

fn default_pulse_duration() -> u32 {
    1000
}

/// Configuration for AI indicator states shared by supported coding tools.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AiStateStylesConfig {
    pub processing: AiStateEntry,
    pub waiting_for_input: AiStateEntry,
    pub permission_prompt: AiStateEntry,
    pub error: AiStateEntry,
    pub waiting_for_background: AiStateEntry,
}

impl Default for AiStateStylesConfig {
    fn default() -> Self {
        Self {
            processing: default_processing_entry(),
            waiting_for_input: default_waiting_for_input_entry(),
            permission_prompt: default_permission_prompt_entry(),
            error: default_error_entry(),
            waiting_for_background: default_waiting_for_background_entry(),
        }
    }
}

/// Backward-compatible type name retained for downstream code.
pub type ClaudeStatesConfig = AiStateStylesConfig;

// ---------------------------------------------------------------------------
// AI Context Thresholds
// ---------------------------------------------------------------------------

/// Which usage band a context-window percentage falls into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextBand {
    /// Below the warn threshold — usage is nominal.
    Ok,
    /// At or above warn, below danger.
    Warn,
    /// At or above the danger threshold.
    Danger,
}

/// Color and threshold configuration for the AI context-window usage indicator.
///
/// Thresholds are percentages (0–100). A percentage at or above `danger` is
/// `Danger`; at or above `warn` is `Warn`; below `warn` is `Ok`.
///
/// Two-boundary band model. If a partial TOML override produces an inverted
/// config (`warn > danger`), the `Warn` band collapses to empty — values at or
/// above `danger` resolve to `Danger`, values below stay `Ok`. Inverted configs
/// are accepted (no parse error) so partial overrides remain forgiving; users
/// who want a Warn band must keep `warn <= danger`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiContextThresholds {
    /// Percentage at which usage enters the Warn band (default: 70).
    pub warn: u8,
    /// Percentage at which usage enters the Danger band (default: 90).
    pub danger: u8,
    /// Hex color for the Ok band (default: `#5fa05f`).
    pub ok_color: String,
    /// Hex color for the Warn band (default: `#d4a017`).
    pub warn_color: String,
    /// Hex color for the Danger band (default: `#c83030`).
    pub danger_color: String,
}

fn default_warn_threshold() -> u8 {
    70
}
fn default_danger_threshold() -> u8 {
    90
}
fn default_ok_color() -> String {
    "#5fa05f".into()
}
fn default_warn_color() -> String {
    "#d4a017".into()
}
fn default_danger_color() -> String {
    "#c83030".into()
}

impl Default for AiContextThresholds {
    fn default() -> Self {
        Self {
            warn: default_warn_threshold(),
            danger: default_danger_threshold(),
            ok_color: default_ok_color(),
            warn_color: default_warn_color(),
            danger_color: default_danger_color(),
        }
    }
}

impl AiContextThresholds {
    /// Classify a percentage value into a [`ContextBand`].
    ///
    /// Values at or above `danger` resolve to `Danger`; values at or above `warn`
    /// (but below `danger`) resolve to `Warn`; values below `warn` resolve to `Ok`.
    ///
    /// If `warn > danger` is configured (inverted), the `Warn` band is empty: all
    /// values >= `danger` hit `Danger` first, and all values < `danger` are < `warn`
    /// by definition, so they remain `Ok`. This is a conservative failure mode.
    #[must_use]
    pub fn band(&self, pct: u8) -> ContextBand {
        if pct >= self.danger {
            ContextBand::Danger
        } else if pct >= self.warn {
            ContextBand::Warn
        } else {
            ContextBand::Ok
        }
    }

    /// Return the configured hex color string for the band at `pct`.
    #[must_use]
    pub fn color_for(&self, pct: u8) -> &str {
        match self.band(pct) {
            ContextBand::Ok => &self.ok_color,
            ContextBand::Warn => &self.warn_color,
            ContextBand::Danger => &self.danger_color,
        }
    }
}

fn default_processing_entry() -> AiStateEntry {
    AiStateEntry {
        tab_indicator: true,
        pane_border: true,
        color: AiColor::Ansi(2),
        pulse_ms: 1400,
        timeout_secs: 0.0,
    }
}

/// Violet (`#a855f7`), so it never reads as a background wait's orange.
fn default_waiting_for_input_entry() -> AiStateEntry {
    AiStateEntry {
        tab_indicator: true,
        pane_border: true,
        color: AiColor::Hex([168.0 / 255.0, 85.0 / 255.0, 247.0 / 255.0, 1.0]),
        pulse_ms: 2000,
        timeout_secs: 0.0,
    }
}

fn default_permission_prompt_entry() -> AiStateEntry {
    AiStateEntry {
        tab_indicator: true,
        pane_border: true,
        color: AiColor::Ansi(1),
        pulse_ms: 1500,
        timeout_secs: 0.0,
    }
}

/// Red (`#a51d2d`).
fn default_error_entry() -> AiStateEntry {
    AiStateEntry {
        tab_indicator: true,
        pane_border: true,
        color: AiColor::Hex([165.0 / 255.0, 29.0 / 255.0, 45.0 / 255.0, 1.0]),
        pulse_ms: 0,
        timeout_secs: 3.0,
    }
}

/// Orange (`#f97316`), steady: nobody needs to act while the agent waits.
fn default_waiting_for_background_entry() -> AiStateEntry {
    AiStateEntry {
        tab_indicator: true,
        pane_border: true,
        color: AiColor::Hex([249.0 / 255.0, 115.0 / 255.0, 22.0 / 255.0, 1.0]),
        pulse_ms: 0,
        timeout_secs: 0.0,
    }
}

// ---------------------------------------------------------------------------
// Terminal
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StatusBarComputeStatsConfig {
    pub cpu: bool,
    pub gpu: bool,
}

impl Default for StatusBarComputeStatsConfig {
    fn default() -> Self {
        Self { cpu: true, gpu: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StatusBarUsageStatsConfig {
    #[serde(default, flatten)]
    pub compute: StatusBarComputeStatsConfig,
    pub memory: bool,
}

impl Default for StatusBarUsageStatsConfig {
    fn default() -> Self {
        Self { compute: StatusBarComputeStatsConfig::default(), memory: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StatusBarStatsConfig {
    #[serde(default, flatten)]
    pub usage: StatusBarUsageStatsConfig,
    pub network: bool,
}

impl Default for StatusBarStatsConfig {
    fn default() -> Self {
        Self { usage: StatusBarUsageStatsConfig::default(), network: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalClipboardConfig {
    pub copy_on_select: bool,
    pub claude_copy_cleanup: bool,
}

impl Default for TerminalClipboardConfig {
    fn default() -> Self {
        Self { copy_on_select: true, claude_copy_cleanup: true }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmartSelectionActivation {
    DoubleClick,
    #[default]
    QuadClick,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmartSelectionPrecision {
    VeryLow,
    Low,
    #[default]
    Normal,
    High,
    VeryHigh,
}

impl SmartSelectionPrecision {
    #[must_use]
    pub const fn rank(self) -> u8 {
        match self {
            Self::VeryLow => 0,
            Self::Low => 1,
            Self::Normal => 2,
            Self::High => 3,
            Self::VeryHigh => 4,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmartSelectionParameterMode {
    #[default]
    Legacy,
    Interpolated,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmartSelectionActionKind {
    OpenFile,
    OpenUrl,
    RunCommand,
    RunCoprocess,
    SendText,
    RunCommandInWindow,
    #[default]
    Copy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SmartSelectionAction {
    pub kind: SmartSelectionActionKind,
    pub parameter: String,
    pub parameter_mode: SmartSelectionParameterMode,
}

impl Default for SmartSelectionAction {
    fn default() -> Self {
        Self {
            kind: SmartSelectionActionKind::Copy,
            parameter: String::new(),
            parameter_mode: SmartSelectionParameterMode::Legacy,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SmartSelectionRule {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub regex: String,
    pub precision: SmartSelectionPrecision,
    pub actions: Vec<SmartSelectionAction>,
}

impl Default for SmartSelectionRule {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            enabled: true,
            regex: String::new(),
            precision: SmartSelectionPrecision::Normal,
            actions: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SmartSelectionConfig {
    #[serde(deserialize_with = "deserialize_smart_selection_activation")]
    pub activation: SmartSelectionActivation,
    pub rules: Vec<SmartSelectionRule>,
}

impl Default for SmartSelectionConfig {
    fn default() -> Self {
        Self {
            activation: default_smart_selection_activation(),
            rules: default_smart_selection_rules(),
        }
    }
}

fn default_smart_selection_activation() -> SmartSelectionActivation {
    SmartSelectionActivation::QuadClick
}

fn deserialize_smart_selection_activation<'de, D>(
    deserializer: D,
) -> Result<SmartSelectionActivation, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    Ok(match value.as_str() {
        "double_click" => SmartSelectionActivation::DoubleClick,
        _ => SmartSelectionActivation::QuadClick,
    })
}

fn default_smart_selection_rules() -> Vec<SmartSelectionRule> {
    vec![
        smart_selection_rule(
            "whitespace_word",
            "Whitespace-bounded word",
            r"\S+",
            SmartSelectionPrecision::VeryLow,
            Vec::new(),
        ),
        smart_selection_rule(
            "namespace_identifier",
            "Namespace identifier",
            r"[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)+",
            SmartSelectionPrecision::Normal,
            Vec::new(),
        ),
        smart_selection_rule(
            "path",
            "Path",
            r#"(?:~|\.{1,2})?/[^\s"'<>|]+|[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)+"#,
            SmartSelectionPrecision::High,
            vec![smart_selection_action(SmartSelectionActionKind::OpenFile, "")],
        ),
        smart_selection_rule(
            "quoted_string",
            "Quoted string",
            r#""(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'"#,
            SmartSelectionPrecision::Normal,
            Vec::new(),
        ),
        smart_selection_rule(
            "include_path",
            "Java/Python include path",
            r"[A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*){2,}",
            SmartSelectionPrecision::High,
            Vec::new(),
        ),
        smart_selection_rule(
            "uri",
            "URI",
            r#"(?:mailto|https?|ssh|telnet):[^\s"'<>|]+"#,
            SmartSelectionPrecision::VeryHigh,
            vec![smart_selection_action(SmartSelectionActionKind::OpenUrl, "")],
        ),
        smart_selection_rule(
            "objective_c_selector",
            "Objective-C selector",
            r"@selector\([A-Za-z_][A-Za-z0-9_]*(?::[A-Za-z_][A-Za-z0-9_]*)*:?\)|[A-Za-z_][A-Za-z0-9_]*(?::[A-Za-z_][A-Za-z0-9_]*)+:",
            SmartSelectionPrecision::High,
            Vec::new(),
        ),
        smart_selection_rule(
            "email",
            "Email address",
            r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}",
            SmartSelectionPrecision::VeryHigh,
            vec![smart_selection_action(SmartSelectionActionKind::OpenUrl, "mailto:\\0")],
        ),
    ]
}

fn smart_selection_rule(
    id: &str,
    name: &str,
    regex: &str,
    precision: SmartSelectionPrecision,
    actions: Vec<SmartSelectionAction>,
) -> SmartSelectionRule {
    SmartSelectionRule {
        id: id.to_owned(),
        name: name.to_owned(),
        enabled: true,
        regex: regex.to_owned(),
        precision,
        actions,
    }
}

fn smart_selection_action(kind: SmartSelectionActionKind, parameter: &str) -> SmartSelectionAction {
    SmartSelectionAction {
        kind,
        parameter: parameter.to_owned(),
        parameter_mode: SmartSelectionParameterMode::Legacy,
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AiIntegrationToggle(bool);

impl AiIntegrationToggle {
    #[must_use]
    pub fn new(enabled: bool) -> Self {
        Self(enabled)
    }

    #[must_use]
    pub fn enabled(self) -> bool {
        self.0
    }
}

impl Default for AiIntegrationToggle {
    fn default() -> Self {
        Self(true)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TerminalAiIntegrationConfig {
    #[serde(default, rename = "claude_code_integration")]
    pub claude_code: AiIntegrationToggle,
    #[serde(default, rename = "codex_code_integration")]
    pub codex_code: AiIntegrationToggle,
    #[serde(default, rename = "pi_integration")]
    pub pi: AiIntegrationToggle,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalAiSessionConfig {
    /// When `true` (default), block `CSI 3 J` (clear scrollback) from AI
    /// sessions so the user's scrollback history is preserved. When `false`,
    /// the sequence is passed through, matching standard terminal behaviour.
    pub preserve_ai_scrollback: bool,
    /// Per-state configuration for AI indicators.
    #[serde(alias = "claude_states")]
    pub ai_states: AiStateStylesConfig,
    /// Thresholds and colors for the AI context-window usage indicator.
    pub context_thresholds: AiContextThresholds,
    /// Height of the AI state indicator bar in pixels.
    pub indicator_height: f32,
    pub shell_integration: ShellIntegrationConfig,
}

impl Default for TerminalAiSessionConfig {
    fn default() -> Self {
        Self {
            preserve_ai_scrollback: true,
            ai_states: AiStateStylesConfig::default(),
            context_thresholds: AiContextThresholds::default(),
            indicator_height: default_indicator_height(),
            shell_integration: ShellIntegrationConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TerminalScrollConfig {
    /// When `true`, the OS-reported scroll direction is used as-is (natural
    /// scrolling).  When `false` (default), the scroll delta is inverted for
    /// traditional terminal behaviour.
    #[serde(default)]
    pub natural_scroll: bool,
    /// Optional viewport mode that pins the live terminal bottom while
    /// scrolled up in AI panes so the user can compose prompts while reading
    /// scrollback.
    #[serde(default)]
    pub scroll_pin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalPromptBarConfig {
    /// Show first/latest prompt text in AI terminal panes.
    #[serde(rename = "prompt_bar")]
    pub enabled: bool,
    /// Font size for prompt bar text. `None` — the default — follows
    /// `appearance.font_size`, so the strip reads at the same size as the
    /// terminal text beside it; a value here is an explicit override.
    #[serde(rename = "prompt_bar_font_size")]
    pub font_size: Option<f32>,
    /// Where the prompt bar appears relative to the terminal content.
    #[serde(rename = "prompt_bar_position")]
    pub position: PromptBarPosition,
}

impl Default for TerminalPromptBarConfig {
    fn default() -> Self {
        Self { enabled: true, font_size: None, position: PromptBarPosition::default() }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TerminalFocusConfig {
    /// Focus a painted terminal pane when the pointer enters it without a
    /// button held. Disabled by default; click-to-focus remains unchanged.
    #[serde(default)]
    pub focus_follows_mouse: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TerminalEnvPersistenceConfig {
    /// Persist exported terminal environment variables across Scribe sessions
    /// so new shells inherit them. Disabled by default (FR-009).
    #[serde(default)]
    pub enabled: bool,
}

/// Program Resume Protocol (OSC 7577) policy.
///
/// A resume command is one a program in the pane asked for, run later without
/// the user typing it, so only commands a rule names are run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramResumeConfig {
    /// Hand new panes an `OSC7577_TOKEN` and accept reports made with it.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Commands resumed after a restart. A rule matches a command with the
    /// same number of arguments, each equal to the rule's or covered by `*`,
    /// which stands for exactly one argument.
    #[serde(default = "default_program_resume_trust")]
    pub trust: Vec<Vec<String>>,
    /// Keep the protocol on for a server running as root. Off by default: a
    /// program that kept the token but has fewer rights would otherwise have
    /// its command run with root's.
    #[serde(default)]
    pub allow_root: bool,
}

impl Default for ProgramResumeConfig {
    fn default() -> Self {
        Self { enabled: true, trust: default_program_resume_trust(), allow_root: false }
    }
}

impl ProgramResumeConfig {
    /// Whether a server running as this user can issue tokens or replay commands.
    #[must_use]
    pub const fn enabled_for_user(&self, is_root: bool) -> bool {
        self.enabled && (!is_root || self.allow_root)
    }

    /// Whether a rule names `argv`.
    #[must_use]
    pub fn trusts(&self, argv: &[String]) -> bool {
        self.trust.iter().any(|rule| {
            rule.len() == argv.len()
                && rule.iter().zip(argv).all(|(pattern, arg)| pattern == "*" || pattern == arg)
        })
    }
}

/// What a Pi started without flags reports: `pi --session <id>`.
fn default_program_resume_trust() -> Vec<Vec<String>> {
    vec![vec!["pi".to_owned(), "--session".to_owned(), "*".to_owned()]]
}

/// Per-axis OSC 52 clipboard policy mode (spec 010 E1).
///
/// Used by both `read_mode` and `write_mode` of [`ClipboardPolicyConfig`];
/// applies uniformly to the clipboard and primary selection per FR-004.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardMode {
    /// Silently deny the OSC 52 op (no prompt, no host clipboard mutation).
    Deny,
    /// Silently allow the op (no prompt, host clipboard is mutated / read).
    Allow,
    /// Surface a confirmation overlay before honoring the op.
    #[default]
    Prompt,
}

/// OSC 52 clipboard policy (spec 010 E1).
///
/// Two policy axes (`read_mode`, `write_mode`) applied uniformly to the
/// clipboard and primary selection, plus a maximum-write-bytes cap, an
/// opt-in focus-gate-for-writes toggle, and a burst-decision-reuse window.
/// Defaults match kitty's `clipboard_control` posture: read = Prompt,
/// write = Allow, max = 16 MiB, focus-gate = off, burst window = 500 ms.
//
// @lat: [[common#Configuration#Terminal]]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClipboardPolicyConfig {
    pub read_mode: ClipboardMode,
    pub write_mode: ClipboardMode,
    pub max_write_bytes: u64,
    pub focus_gate_writes: bool,
    pub burst_window_ms: u64,
}

impl Default for ClipboardPolicyConfig {
    fn default() -> Self {
        Self {
            read_mode: ClipboardMode::Prompt,
            write_mode: ClipboardMode::Allow,
            max_write_bytes: default_clipboard_max_write_bytes(),
            focus_gate_writes: false,
            burst_window_ms: default_clipboard_burst_window_ms(),
        }
    }
}

/// Maximum permitted value for `max_write_bytes` (512 MiB), matching kitty's
/// `clipboard_max_size` ceiling so a user migrating from kitty can preserve
/// their existing limit verbatim. Per FR-009.
pub const CLIPBOARD_MAX_WRITE_BYTES_CEILING: u64 = 512 * 1024 * 1024;

/// Maximum permitted value for `burst_window_ms` (10 s). Bounds the
/// decision-reuse window to a sane upper limit per data-model E1.
pub const CLIPBOARD_BURST_WINDOW_MS_CEILING: u64 = 10_000;

fn default_clipboard_max_write_bytes() -> u64 {
    16 * 1024 * 1024
}

fn default_clipboard_burst_window_ms() -> u64 {
    500
}

/// Mirror of [`ClipboardPolicyConfig`] used as the serde `from`-target so we
/// can clamp `max_write_bytes` and `burst_window_ms` at deserialize time.
#[derive(Deserialize)]
struct ClipboardPolicyConfigRaw {
    #[serde(default)]
    read_mode: Option<ClipboardMode>,
    #[serde(default)]
    write_mode: Option<ClipboardMode>,
    #[serde(default)]
    max_write_bytes: Option<u64>,
    #[serde(default)]
    focus_gate_writes: Option<bool>,
    #[serde(default)]
    burst_window_ms: Option<u64>,
}

impl<'de> Deserialize<'de> for ClipboardPolicyConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = ClipboardPolicyConfigRaw::deserialize(deserializer)?;
        let defaults = ClipboardPolicyConfig::default();
        let max_write_bytes = raw
            .max_write_bytes
            .unwrap_or(defaults.max_write_bytes)
            .min(CLIPBOARD_MAX_WRITE_BYTES_CEILING);
        let burst_window_ms = raw
            .burst_window_ms
            .unwrap_or(defaults.burst_window_ms)
            .min(CLIPBOARD_BURST_WINDOW_MS_CEILING);
        Ok(Self {
            read_mode: raw.read_mode.unwrap_or(defaults.read_mode),
            write_mode: raw.write_mode.unwrap_or(defaults.write_mode),
            max_write_bytes,
            focus_gate_writes: raw.focus_gate_writes.unwrap_or(defaults.focus_gate_writes),
            burst_window_ms,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalConfig {
    pub scrollback_lines: u32,
    #[serde(default, flatten)]
    pub clipboard: TerminalClipboardConfig,
    pub smart_selection: SmartSelectionConfig,
    #[serde(default, flatten)]
    pub ai_integration: TerminalAiIntegrationConfig,
    #[serde(default, flatten)]
    pub ai_session: TerminalAiSessionConfig,
    /// Which system stats are shown in the status bar.
    pub status_bar_stats: StatusBarStatsConfig,
    #[serde(default, flatten)]
    pub scroll: TerminalScrollConfig,
    pub env_persistence: TerminalEnvPersistenceConfig,
    #[serde(default, flatten)]
    pub prompt_bar: TerminalPromptBarConfig,
    #[serde(default, flatten)]
    pub focus: TerminalFocusConfig,
    /// Enable the enhanced (Kitty) keyboard protocol when an application
    /// negotiates it. When `false`, key encoding stays legacy regardless of
    /// negotiation.
    pub keyboard_protocol_enhanced: bool,
    /// OSC 52 clipboard read/write policy (spec 010). Stored under the
    /// `terminal.clipboard` TOML sub-table; distinct from the flattened
    /// `TerminalClipboardConfig` above whose fields live as top-level
    /// `terminal.*` keys for backward compatibility.
    #[serde(rename = "clipboard")]
    pub clipboard_policy: ClipboardPolicyConfig,
    /// Require confirmation before sending a risky paste (multi-line or
    /// containing control/escape bytes) to the PTY, but only when the focused
    /// application has not enabled bracketed paste (spec 011). Opt-in; defaults
    /// off, so absent configs keep today's unconditional paste behavior.
    pub paste_confirmation: bool,
    /// Terminal graphics (Kitty/Sixel) master switch, stored under the
    /// `terminal.images` TOML sub-table (spec 020). Default-on; turning it off
    /// is the rollback path that stops advertising, replying, decoding, and
    /// retaining image data without touching the text pipeline.
    pub images: TerminalImagesConfig,
    /// Program Resume Protocol (OSC 7577) policy, stored under the
    /// `terminal.program_resume` TOML sub-table.
    #[serde(default)]
    pub program_resume: ProgramResumeConfig,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            scrollback_lines: default_scrollback_lines(),
            clipboard: TerminalClipboardConfig::default(),
            smart_selection: SmartSelectionConfig::default(),
            ai_integration: TerminalAiIntegrationConfig::default(),
            ai_session: TerminalAiSessionConfig::default(),
            status_bar_stats: StatusBarStatsConfig::default(),
            scroll: TerminalScrollConfig::default(),
            env_persistence: TerminalEnvPersistenceConfig::default(),
            prompt_bar: TerminalPromptBarConfig::default(),
            focus: TerminalFocusConfig::default(),
            keyboard_protocol_enhanced: true,
            clipboard_policy: ClipboardPolicyConfig::default(),
            paste_confirmation: false,
            images: TerminalImagesConfig::default(),
            program_resume: ProgramResumeConfig::default(),
        }
    }
}

/// Terminal-image master switch (spec 020 rollback control).
///
/// One boolean, deliberately in its own sub-table so the rollback knob is
/// discoverable as `terminal.images.enabled` rather than buried among the
/// flattened legacy `terminal.*` keys.
// @lat: [[terminal-images#Terminal Images#Image Master Switch]]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalImagesConfig {
    /// Whether Scribe may advertise, parse, decode, retain, and render
    /// terminal graphics at all. Off means every session degrades to text.
    pub enabled: bool,
}

impl Default for TerminalImagesConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

impl TerminalConfig {
    #[must_use]
    pub fn ai_provider_enabled(&self, provider: AiProvider) -> bool {
        match provider {
            AiProvider::ClaudeCode => self.ai_integration.claude_code.enabled(),
            AiProvider::CodexCode => self.ai_integration.codex_code.enabled(),
            AiProvider::Pi => self.ai_integration.pi.enabled(),
            // The synthetic System provider has no AI integration toggle —
            // env-delta is gated on `terminal.env_persistence.enabled` and
            // checked at the hook-ingress call site instead.
            AiProvider::System => false,
        }
    }
}

// ---------------------------------------------------------------------------
// Shell integration
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ShellIntegrationConfig {
    pub enabled: bool,
}

impl Default for ShellIntegrationConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

fn default_scrollback_lines() -> u32 {
    10_000
}

/// Largest `terminal.scrollback_lines` any grid is built with, to bound memory.
///
/// The server's session grids, the client's display grids, and the settings
/// control all clamp to this one number, so a saved value can never mean a
/// different history depth on each side.
pub const MAX_SCROLLBACK_LINES: u32 = 100_000;

fn default_indicator_height() -> f32 {
    2.0
}

// ---------------------------------------------------------------------------
// Keybindings
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct KeybindingsConfig {
    // Panes
    pub split_vertical: KeyComboList,
    pub split_horizontal: KeyComboList,
    pub close_pane: KeyComboList,
    pub cycle_pane: KeyComboList,
    pub focus_left: KeyComboList,
    pub focus_right: KeyComboList,
    pub focus_up: KeyComboList,
    pub focus_down: KeyComboList,
    pub equalize: KeyComboList,

    // Workspaces
    pub workspace_split_vertical: KeyComboList,
    pub workspace_split_horizontal: KeyComboList,
    pub workspace_focus_left: KeyComboList,
    pub workspace_focus_right: KeyComboList,
    pub workspace_focus_up: KeyComboList,
    pub workspace_focus_down: KeyComboList,

    // Tabs
    pub new_tab: KeyComboList,
    pub new_claude_tab: KeyComboList,
    pub new_claude_resume_tab: KeyComboList,
    pub new_codex_tab: KeyComboList,
    pub new_codex_resume_tab: KeyComboList,
    pub new_pi_tab: KeyComboList,
    pub close_tab: KeyComboList,
    pub next_tab: KeyComboList,
    pub prev_tab: KeyComboList,
    pub select_tab_1: KeyComboList,
    pub select_tab_2: KeyComboList,
    pub select_tab_3: KeyComboList,
    pub select_tab_4: KeyComboList,
    pub select_tab_5: KeyComboList,
    pub select_tab_6: KeyComboList,
    pub select_tab_7: KeyComboList,
    pub select_tab_8: KeyComboList,
    pub select_tab_9: KeyComboList,

    // Clipboard
    pub copy: KeyComboList,
    pub paste: KeyComboList,

    // Navigation
    pub scroll_up: KeyComboList,
    pub scroll_down: KeyComboList,
    pub scroll_top: KeyComboList,
    pub scroll_bottom: KeyComboList,
    pub find: KeyComboList,
    pub prompt_jump_up: KeyComboList,
    pub prompt_jump_down: KeyComboList,
    pub jump_to_failure: KeyComboList,

    // View
    pub zoom_in: KeyComboList,
    pub zoom_out: KeyComboList,
    pub zoom_reset: KeyComboList,

    // Window
    pub new_window: KeyComboList,

    // General
    pub command_palette: KeyComboList,
    pub settings: KeyComboList,

    // Terminal shortcuts (send escape sequences to PTY)
    pub word_left: KeyComboList,
    pub word_right: KeyComboList,
    pub delete_word_backward: KeyComboList,
    pub delete_word_backward_ctrl: KeyComboList,
    pub delete_word_forward: KeyComboList,
    pub line_start: KeyComboList,
    pub line_end: KeyComboList,
}

impl Default for KeybindingsConfig {
    fn default() -> Self {
        Self {
            split_vertical: default_split_vertical(),
            split_horizontal: default_split_horizontal(),
            close_pane: default_close_pane(),
            cycle_pane: default_cycle_pane(),
            focus_left: default_focus_left(),
            focus_right: default_focus_right(),
            focus_up: default_focus_up(),
            focus_down: default_focus_down(),
            equalize: default_equalize(),
            workspace_split_vertical: default_workspace_split_vertical(),
            workspace_split_horizontal: default_workspace_split_horizontal(),
            workspace_focus_left: default_workspace_focus_left(),
            workspace_focus_right: default_workspace_focus_right(),
            workspace_focus_up: default_workspace_focus_up(),
            workspace_focus_down: default_workspace_focus_down(),
            new_tab: default_new_tab(),
            new_claude_tab: default_new_claude_tab(),
            new_claude_resume_tab: default_new_claude_resume_tab(),
            new_codex_tab: default_new_codex_tab(),
            new_codex_resume_tab: default_new_codex_resume_tab(),
            new_pi_tab: default_new_pi_tab(),
            close_tab: default_close_tab(),
            next_tab: default_next_tab(),
            prev_tab: default_prev_tab(),
            select_tab_1: default_select_tab_1(),
            select_tab_2: default_select_tab_2(),
            select_tab_3: default_select_tab_3(),
            select_tab_4: default_select_tab_4(),
            select_tab_5: default_select_tab_5(),
            select_tab_6: default_select_tab_6(),
            select_tab_7: default_select_tab_7(),
            select_tab_8: default_select_tab_8(),
            select_tab_9: default_select_tab_9(),
            copy: default_copy(),
            paste: default_paste(),
            scroll_up: default_scroll_up(),
            scroll_down: default_scroll_down(),
            scroll_top: default_scroll_top(),
            scroll_bottom: default_scroll_bottom(),
            find: default_find(),
            prompt_jump_up: default_prompt_jump_up(),
            prompt_jump_down: default_prompt_jump_down(),
            jump_to_failure: default_jump_to_failure(),
            zoom_in: default_zoom_in(),
            zoom_out: default_zoom_out(),
            zoom_reset: default_zoom_reset(),
            new_window: default_new_window(),
            command_palette: default_command_palette(),
            settings: default_settings(),
            word_left: default_word_left(),
            word_right: default_word_right(),
            delete_word_backward: default_delete_word_backward(),
            delete_word_backward_ctrl: default_delete_word_backward_ctrl(),
            delete_word_forward: default_delete_word_forward(),
            line_start: default_line_start(),
            line_end: default_line_end(),
        }
    }
}

/// Return a [`KeyComboList`] with the macOS combo on macOS, otherwise the
/// other combo.  Evaluated entirely at compile time — the optimizer removes
/// the dead branch.
fn platform_combo(macos: &str, other: &str) -> KeyComboList {
    if cfg!(target_os = "macos") {
        KeyComboList::single(macos)
    } else {
        KeyComboList::single(other)
    }
}

fn default_split_vertical() -> KeyComboList {
    platform_combo("cmd+d", "ctrl+shift+\\")
}

fn default_split_horizontal() -> KeyComboList {
    platform_combo("cmd+shift+d", "ctrl+shift+-")
}

fn default_close_pane() -> KeyComboList {
    platform_combo("super+ctrl+w", "ctrl+shift+w")
}

fn default_cycle_pane() -> KeyComboList {
    KeyComboList::single("ctrl+tab")
}

fn default_focus_left() -> KeyComboList {
    platform_combo("cmd+alt+left", "shift+ctrl+alt+left")
}

fn default_focus_right() -> KeyComboList {
    platform_combo("cmd+alt+right", "shift+ctrl+alt+right")
}

fn default_focus_up() -> KeyComboList {
    platform_combo("cmd+alt+up", "shift+ctrl+alt+up")
}

fn default_focus_down() -> KeyComboList {
    platform_combo("cmd+alt+down", "shift+ctrl+alt+down")
}

/// Same combo on every platform: `ctrl+shift+e` is unclaimed by any other
/// default (and by the shell's overlay chords) on both macOS and Linux, so the
/// action needs no `platform_combo` split.
fn default_equalize() -> KeyComboList {
    KeyComboList::single("ctrl+shift+e")
}

fn default_workspace_split_vertical() -> KeyComboList {
    platform_combo("cmd+ctrl+\\", "ctrl+alt+\\")
}

fn default_workspace_split_horizontal() -> KeyComboList {
    platform_combo("cmd+ctrl+-", "ctrl+alt+-")
}

fn default_workspace_focus_left() -> KeyComboList {
    KeyComboList::single("ctrl+alt+left")
}

fn default_workspace_focus_right() -> KeyComboList {
    KeyComboList::single("ctrl+alt+right")
}

fn default_workspace_focus_up() -> KeyComboList {
    KeyComboList::single("ctrl+alt+up")
}

fn default_workspace_focus_down() -> KeyComboList {
    KeyComboList::single("ctrl+alt+down")
}

fn default_new_tab() -> KeyComboList {
    platform_combo("cmd+t", "ctrl+shift+t")
}

fn default_new_claude_tab() -> KeyComboList {
    KeyComboList::single("ctrl+alt+c")
}

fn default_new_claude_resume_tab() -> KeyComboList {
    KeyComboList::single("ctrl+alt+r")
}

fn default_new_codex_tab() -> KeyComboList {
    platform_combo("cmd+alt+x", "ctrl+alt+x")
}

fn default_new_codex_resume_tab() -> KeyComboList {
    platform_combo("cmd+alt+e", "ctrl+alt+e")
}

fn default_new_pi_tab() -> KeyComboList {
    KeyComboList::single("ctrl+alt+z")
}

fn default_close_tab() -> KeyComboList {
    platform_combo("cmd+shift+w", "ctrl+shift+q")
}

fn default_next_tab() -> KeyComboList {
    platform_combo("cmd+shift+]", "ctrl+pagedown")
}

fn default_prev_tab() -> KeyComboList {
    platform_combo("cmd+shift+[", "ctrl+pageup")
}

fn default_select_tab_1() -> KeyComboList {
    platform_combo("cmd+1", "alt+1")
}

fn default_select_tab_2() -> KeyComboList {
    platform_combo("cmd+2", "alt+2")
}

fn default_select_tab_3() -> KeyComboList {
    platform_combo("cmd+3", "alt+3")
}

fn default_select_tab_4() -> KeyComboList {
    platform_combo("cmd+4", "alt+4")
}

fn default_select_tab_5() -> KeyComboList {
    platform_combo("cmd+5", "alt+5")
}

fn default_select_tab_6() -> KeyComboList {
    platform_combo("cmd+6", "alt+6")
}

fn default_select_tab_7() -> KeyComboList {
    platform_combo("cmd+7", "alt+7")
}

fn default_select_tab_8() -> KeyComboList {
    platform_combo("cmd+8", "alt+8")
}

fn default_select_tab_9() -> KeyComboList {
    platform_combo("cmd+9", "alt+9")
}

fn default_copy() -> KeyComboList {
    platform_combo("cmd+c", "ctrl+shift+c")
}

fn default_paste() -> KeyComboList {
    platform_combo("cmd+v", "ctrl+shift+v")
}

fn default_scroll_up() -> KeyComboList {
    KeyComboList::single("shift+pageup")
}

fn default_scroll_down() -> KeyComboList {
    KeyComboList::single("shift+pagedown")
}

fn default_scroll_top() -> KeyComboList {
    platform_combo("cmd+home", "shift+home")
}

fn default_scroll_bottom() -> KeyComboList {
    platform_combo("cmd+end", "shift+end")
}

fn default_prompt_jump_up() -> KeyComboList {
    KeyComboList::single("ctrl+shift+z")
}

fn default_prompt_jump_down() -> KeyComboList {
    KeyComboList::single("ctrl+shift+x")
}

fn default_jump_to_failure() -> KeyComboList {
    KeyComboList::single("ctrl+shift+b")
}

fn default_find() -> KeyComboList {
    platform_combo("cmd+f", "ctrl+shift+f")
}

fn default_zoom_in() -> KeyComboList {
    platform_combo("cmd+=", "ctrl+=")
}

fn default_zoom_out() -> KeyComboList {
    platform_combo("cmd+-", "ctrl+-")
}

fn default_zoom_reset() -> KeyComboList {
    platform_combo("cmd+0", "ctrl+0")
}

fn default_new_window() -> KeyComboList {
    platform_combo("cmd+n", "ctrl+shift+n")
}

fn default_settings() -> KeyComboList {
    platform_combo("cmd+,", "ctrl+,")
}

fn default_command_palette() -> KeyComboList {
    platform_combo("cmd+shift+p", "ctrl+shift+p")
}

fn default_word_left() -> KeyComboList {
    KeyComboList::single("ctrl+left")
}

fn default_word_right() -> KeyComboList {
    KeyComboList::single("ctrl+right")
}

fn default_delete_word_backward() -> KeyComboList {
    KeyComboList::single("alt+backspace")
}

fn default_delete_word_backward_ctrl() -> KeyComboList {
    KeyComboList::single("ctrl+backspace")
}

fn default_delete_word_forward() -> KeyComboList {
    KeyComboList::single("ctrl+delete")
}

fn default_line_start() -> KeyComboList {
    KeyComboList::single("ctrl+home")
}

fn default_line_end() -> KeyComboList {
    KeyComboList::single("ctrl+end")
}

#[cfg(target_os = "macos")]
fn migrate_legacy_macos_keybindings(config: &mut ScribeConfig, raw_content: &str) -> bool {
    let legacy_hint = raw_content.contains("\ncycle_workspace") || raw_content.contains("\ndriver");
    let score = legacy_macos_keybinding_score(&config.keybindings);
    if !(score >= 14 || (legacy_hint && score >= 4)) {
        return false;
    }

    let kb = &mut config.keybindings;
    let mut changed = false;

    changed |=
        migrate_keybinding(&mut kb.split_vertical, default_split_vertical(), &["ctrl+shift+\\"]);
    changed |=
        migrate_keybinding(&mut kb.split_horizontal, default_split_horizontal(), &["ctrl+shift+-"]);
    changed |= migrate_keybinding(&mut kb.close_pane, default_close_pane(), &["ctrl+shift+w"]);
    changed |= migrate_keybinding(
        &mut kb.focus_left,
        default_focus_left(),
        &["ctrl+alt+left", "shift+ctrl+alt+left"],
    );
    changed |= migrate_keybinding(
        &mut kb.focus_right,
        default_focus_right(),
        &["ctrl+alt+right", "shift+ctrl+alt+right"],
    );
    changed |= migrate_keybinding(
        &mut kb.focus_up,
        default_focus_up(),
        &["ctrl+alt+up", "shift+ctrl+alt+up"],
    );
    changed |= migrate_keybinding(
        &mut kb.focus_down,
        default_focus_down(),
        &["ctrl+alt+down", "shift+ctrl+alt+down"],
    );
    changed |= migrate_keybinding(
        &mut kb.workspace_split_vertical,
        default_workspace_split_vertical(),
        &["ctrl+alt+\\"],
    );
    changed |= migrate_keybinding(
        &mut kb.workspace_split_horizontal,
        default_workspace_split_horizontal(),
        &["ctrl+alt+-"],
    );
    changed |= migrate_keybinding(&mut kb.new_tab, default_new_tab(), &["ctrl+shift+t"]);
    changed |= migrate_keybinding(&mut kb.close_tab, default_close_tab(), &["ctrl+shift+q"]);
    changed |= migrate_keybinding(&mut kb.next_tab, default_next_tab(), &["ctrl+pagedown"]);
    changed |= migrate_keybinding(&mut kb.prev_tab, default_prev_tab(), &["ctrl+pageup"]);
    changed |=
        migrate_keybinding(&mut kb.select_tab_1, default_select_tab_1(), &["ctrl+1", "alt+1"]);
    changed |=
        migrate_keybinding(&mut kb.select_tab_2, default_select_tab_2(), &["ctrl+2", "alt+2"]);
    changed |=
        migrate_keybinding(&mut kb.select_tab_3, default_select_tab_3(), &["ctrl+3", "alt+3"]);
    changed |=
        migrate_keybinding(&mut kb.select_tab_4, default_select_tab_4(), &["ctrl+4", "alt+4"]);
    changed |=
        migrate_keybinding(&mut kb.select_tab_5, default_select_tab_5(), &["ctrl+5", "alt+5"]);
    changed |=
        migrate_keybinding(&mut kb.select_tab_6, default_select_tab_6(), &["ctrl+6", "alt+6"]);
    changed |=
        migrate_keybinding(&mut kb.select_tab_7, default_select_tab_7(), &["ctrl+7", "alt+7"]);
    changed |=
        migrate_keybinding(&mut kb.select_tab_8, default_select_tab_8(), &["ctrl+8", "alt+8"]);
    changed |=
        migrate_keybinding(&mut kb.select_tab_9, default_select_tab_9(), &["ctrl+9", "alt+9"]);
    changed |= migrate_keybinding(&mut kb.copy, default_copy(), &["ctrl+shift+c"]);
    changed |= migrate_keybinding(&mut kb.paste, default_paste(), &["ctrl+shift+v"]);
    changed |= migrate_keybinding(&mut kb.scroll_top, default_scroll_top(), &["shift+home"]);
    changed |= migrate_keybinding(&mut kb.scroll_bottom, default_scroll_bottom(), &["shift+end"]);
    changed |= migrate_keybinding(&mut kb.find, default_find(), &["ctrl+shift+f"]);
    changed |= migrate_keybinding(&mut kb.zoom_in, default_zoom_in(), &["ctrl+="]);
    changed |= migrate_keybinding(&mut kb.zoom_out, default_zoom_out(), &["ctrl+-"]);
    changed |= migrate_keybinding(&mut kb.zoom_reset, default_zoom_reset(), &["ctrl+0"]);
    changed |= migrate_keybinding(&mut kb.new_window, default_new_window(), &["ctrl+shift+n"]);
    changed |= migrate_keybinding(&mut kb.settings, default_settings(), &["ctrl+,"]);
    changed |=
        migrate_keybinding(&mut kb.command_palette, default_command_palette(), &["ctrl+shift+p"]);

    changed
}

#[cfg(target_os = "macos")]
fn legacy_macos_keybinding_score(kb: &KeybindingsConfig) -> usize {
    usize::from(keybinding_matches_any(&kb.split_vertical, &["ctrl+shift+\\"]))
        + usize::from(keybinding_matches_any(&kb.split_horizontal, &["ctrl+shift+-"]))
        + usize::from(keybinding_matches_any(&kb.close_pane, &["ctrl+shift+w"]))
        + usize::from(keybinding_matches_any(
            &kb.focus_left,
            &["ctrl+alt+left", "shift+ctrl+alt+left"],
        ))
        + usize::from(keybinding_matches_any(
            &kb.focus_right,
            &["ctrl+alt+right", "shift+ctrl+alt+right"],
        ))
        + usize::from(keybinding_matches_any(&kb.focus_up, &["ctrl+alt+up", "shift+ctrl+alt+up"]))
        + usize::from(keybinding_matches_any(
            &kb.focus_down,
            &["ctrl+alt+down", "shift+ctrl+alt+down"],
        ))
        + usize::from(keybinding_matches_any(&kb.workspace_split_vertical, &["ctrl+alt+\\"]))
        + usize::from(keybinding_matches_any(&kb.workspace_split_horizontal, &["ctrl+alt+-"]))
        + usize::from(keybinding_matches_any(&kb.new_tab, &["ctrl+shift+t"]))
        + usize::from(keybinding_matches_any(&kb.close_tab, &["ctrl+shift+q"]))
        + usize::from(keybinding_matches_any(&kb.next_tab, &["ctrl+pagedown"]))
        + usize::from(keybinding_matches_any(&kb.prev_tab, &["ctrl+pageup"]))
        + usize::from(keybinding_matches_any(&kb.select_tab_1, &["ctrl+1", "alt+1"]))
        + usize::from(keybinding_matches_any(&kb.select_tab_2, &["ctrl+2", "alt+2"]))
        + usize::from(keybinding_matches_any(&kb.select_tab_3, &["ctrl+3", "alt+3"]))
        + usize::from(keybinding_matches_any(&kb.select_tab_4, &["ctrl+4", "alt+4"]))
        + usize::from(keybinding_matches_any(&kb.select_tab_5, &["ctrl+5", "alt+5"]))
        + usize::from(keybinding_matches_any(&kb.select_tab_6, &["ctrl+6", "alt+6"]))
        + usize::from(keybinding_matches_any(&kb.select_tab_7, &["ctrl+7", "alt+7"]))
        + usize::from(keybinding_matches_any(&kb.select_tab_8, &["ctrl+8", "alt+8"]))
        + usize::from(keybinding_matches_any(&kb.select_tab_9, &["ctrl+9", "alt+9"]))
        + usize::from(keybinding_matches_any(&kb.copy, &["ctrl+shift+c"]))
        + usize::from(keybinding_matches_any(&kb.paste, &["ctrl+shift+v"]))
        + usize::from(keybinding_matches_any(&kb.scroll_top, &["shift+home"]))
        + usize::from(keybinding_matches_any(&kb.scroll_bottom, &["shift+end"]))
        + usize::from(keybinding_matches_any(&kb.find, &["ctrl+shift+f"]))
        + usize::from(keybinding_matches_any(&kb.zoom_in, &["ctrl+="]))
        + usize::from(keybinding_matches_any(&kb.zoom_out, &["ctrl+-"]))
        + usize::from(keybinding_matches_any(&kb.zoom_reset, &["ctrl+0"]))
        + usize::from(keybinding_matches_any(&kb.new_window, &["ctrl+shift+n"]))
        + usize::from(keybinding_matches_any(&kb.settings, &["ctrl+,"]))
        + usize::from(keybinding_matches_any(&kb.command_palette, &["ctrl+shift+p"]))
}

#[cfg(target_os = "macos")]
fn migrate_keybinding(
    binding: &mut KeyComboList,
    mac_default: KeyComboList,
    legacy: &[&str],
) -> bool {
    if keybinding_matches_any(binding, legacy) {
        *binding = mac_default;
        true
    } else {
        false
    }
}

#[cfg(target_os = "macos")]
fn keybinding_matches_any(binding: &KeyComboList, candidates: &[&str]) -> bool {
    // Slice pattern instead of a length check plus an index: a single-binding
    // list is the only shape this migration applies to, and destructuring says
    // so without a panicking index.
    let [current] = binding.as_slice() else {
        return false;
    };
    candidates.iter().any(|candidate| current.eq_ignore_ascii_case(candidate))
}

// ---------------------------------------------------------------------------
// Workspaces
// ---------------------------------------------------------------------------

fn default_badge_colors() -> Vec<String> {
    vec![
        "#a78bfa".to_owned(),
        "#38bdf8".to_owned(),
        "#6ee7b7".to_owned(),
        "#fb7185".to_owned(),
        "#fbbf24".to_owned(),
        "#a3e635".to_owned(),
        "#f472b6".to_owned(),
        "#22d3ee".to_owned(),
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspacesConfig {
    pub roots: Vec<String>,
    pub badge_colors: Vec<String>,
}

impl WorkspacesConfig {
    /// Resolve once per config snapshot, preserving the user's match order.
    #[must_use]
    pub fn expanded_roots(&self) -> Vec<PathBuf> {
        self.roots
            .iter()
            .filter_map(|raw| {
                let root = raw
                    .strip_prefix("~/")
                    .and_then(|rest| dirs::home_dir().map(|home| home.join(rest)))
                    .unwrap_or_else(|| PathBuf::from(raw));
                if !root.is_absolute() {
                    tracing::warn!(?root, "ignoring non-absolute workspace root");
                    return None;
                }
                Some(root)
            })
            .collect()
    }
}

/// A workspace is the first directory below a configured root. Match paths
/// lexically: an OSC 7 report must never trigger filesystem traversal.
#[must_use]
pub fn workspace_project(cwd: &Path, roots: &[PathBuf]) -> Option<(String, PathBuf)> {
    roots.iter().find_map(|root| {
        let mut suffix = cwd.strip_prefix(root).ok()?.components();
        let std::path::Component::Normal(name) = suffix.next()? else { return None };
        if suffix.any(|component| component == std::path::Component::ParentDir) {
            return None;
        }
        Some((name.to_string_lossy().into_owned(), root.join(name)))
    })
}

impl Default for WorkspacesConfig {
    fn default() -> Self {
        Self { roots: Vec::new(), badge_colors: default_badge_colors() }
    }
}

// ---------------------------------------------------------------------------
// GitHub CI
// ---------------------------------------------------------------------------

/// Global opt-in for GitHub Actions status tracking.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GithubCiConfig {
    #[serde(default)]
    pub enabled: bool,
}

// ---------------------------------------------------------------------------
// Update
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Beta,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct UpdateConfig {
    pub enabled: bool,
    pub check_interval_secs: u64,
    pub channel: UpdateChannel,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            enabled: default_update_enabled(),
            check_interval_secs: default_update_check_interval_secs(),
            channel: UpdateChannel::default(),
        }
    }
}

fn default_update_enabled() -> bool {
    true
}

fn default_update_check_interval_secs() -> u64 {
    86_400
}

// ---------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------

/// When to fire desktop notifications for AI session state changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotifyCondition {
    /// Only fire when the OS window is not focused.
    #[default]
    WhenUnfocused,
    /// Fire even when the session is already visible in the focused window.
    Always,
    /// Also fire when the session is on a background tab.
    WhenUnfocusedOrBackgroundTab,
}

/// How Linux desktop notification expiry should be handled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotifyTimeoutMode {
    /// Let the desktop notification server choose its default timeout.
    #[default]
    SystemDefault,
    /// Use the configured `timeout_secs` value.
    Custom,
    /// Keep the notification visible until the user dismisses it.
    Never,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationsConfig {
    /// Enable desktop notifications when an AI session finishes processing.
    pub enabled: bool,
    /// When notifications should fire relative to window/tab focus.
    pub condition: NotifyCondition,
    /// Linux-only timeout mode for desktop notifications.
    pub timeout_mode: NotifyTimeoutMode,
    /// Timeout used when `timeout_mode` is `Custom`.
    pub timeout_secs: u32,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            condition: NotifyCondition::default(),
            timeout_mode: NotifyTimeoutMode::default(),
            timeout_secs: default_notification_timeout_secs(),
        }
    }
}

// ---------------------------------------------------------------------------
// Agent API (spec 027 — local agent control surface)
// ---------------------------------------------------------------------------

/// Maximum agent API response size (256 KiB).
pub const AGENT_MAX_RESPONSE_BYTES_CEILING: u64 = 256 * 1024;
/// Maximum agent API scrollback request (10,000 lines).
pub const AGENT_MAX_SCROLLBACK_LINES_CEILING: u32 = 10_000;
/// Maximum agent API input size (64 KiB).
pub const AGENT_MAX_INPUT_BYTES_CEILING: u64 = 65_536;
/// Maximum agent API prompt wait (5 minutes).
pub const AGENT_PROMPT_TIMEOUT_MS_CEILING: u64 = 300_000;
/// Maximum agent API burst reuse window (5 seconds).
pub const AGENT_BURST_WINDOW_MS_CEILING: u64 = 5_000;
/// Maximum agent API activity indicator dwell (10 seconds).
pub const AGENT_ACTIVITY_DWELL_MS_CEILING: u64 = 10_000;

fn default_agent_max_response_bytes() -> u64 {
    AGENT_MAX_RESPONSE_BYTES_CEILING
}

fn default_agent_max_scrollback_lines() -> u32 {
    1_000
}

fn default_agent_max_input_bytes() -> u64 {
    4_096
}

fn default_agent_prompt_timeout_ms() -> u64 {
    60_000
}

fn default_agent_burst_window_ms() -> u64 {
    500
}

fn default_agent_activity_dwell_ms() -> u64 {
    1_500
}

/// Default-safe policy and bounded limits for the local agent API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentApiConfig {
    pub read_metadata: AgentPolicyMode,
    pub read_content: AgentPolicyMode,
    pub dispatch_action: AgentPolicyMode,
    pub dispatch_destructive_action: AgentPolicyMode,
    pub write_input: AgentPolicyMode,
    pub max_response_bytes: u64,
    pub max_scrollback_lines: u32,
    pub max_input_bytes: u64,
    pub prompt_timeout_ms: u64,
    pub burst_window_ms: u64,
    pub activity_dwell_ms: u64,
}

impl Default for AgentApiConfig {
    fn default() -> Self {
        Self {
            read_metadata: AgentPolicyMode::Deny,
            read_content: AgentPolicyMode::Deny,
            dispatch_action: AgentPolicyMode::Deny,
            dispatch_destructive_action: AgentPolicyMode::Deny,
            write_input: AgentPolicyMode::Deny,
            max_response_bytes: default_agent_max_response_bytes(),
            max_scrollback_lines: default_agent_max_scrollback_lines(),
            max_input_bytes: default_agent_max_input_bytes(),
            prompt_timeout_ms: default_agent_prompt_timeout_ms(),
            burst_window_ms: default_agent_burst_window_ms(),
            activity_dwell_ms: default_agent_activity_dwell_ms(),
        }
    }
}

#[derive(Deserialize)]
struct AgentApiConfigRaw {
    #[serde(default)]
    read_metadata: Option<AgentPolicyMode>,
    #[serde(default)]
    read_content: Option<AgentPolicyMode>,
    #[serde(default)]
    dispatch_action: Option<AgentPolicyMode>,
    #[serde(default)]
    dispatch_destructive_action: Option<AgentPolicyMode>,
    #[serde(default)]
    write_input: Option<AgentPolicyMode>,
    #[serde(default)]
    max_response_bytes: Option<u64>,
    #[serde(default)]
    max_scrollback_lines: Option<u32>,
    #[serde(default)]
    max_input_bytes: Option<u64>,
    #[serde(default)]
    prompt_timeout_ms: Option<u64>,
    #[serde(default)]
    burst_window_ms: Option<u64>,
    #[serde(default)]
    activity_dwell_ms: Option<u64>,
}

impl<'de> Deserialize<'de> for AgentApiConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = AgentApiConfigRaw::deserialize(deserializer)?;
        let defaults = Self::default();
        Ok(Self {
            read_metadata: raw.read_metadata.unwrap_or(defaults.read_metadata),
            read_content: raw.read_content.unwrap_or(defaults.read_content),
            dispatch_action: raw.dispatch_action.unwrap_or(defaults.dispatch_action),
            dispatch_destructive_action: raw
                .dispatch_destructive_action
                .unwrap_or(defaults.dispatch_destructive_action),
            write_input: raw.write_input.unwrap_or(defaults.write_input),
            max_response_bytes: raw
                .max_response_bytes
                .unwrap_or(defaults.max_response_bytes)
                .min(AGENT_MAX_RESPONSE_BYTES_CEILING),
            max_scrollback_lines: raw
                .max_scrollback_lines
                .unwrap_or(defaults.max_scrollback_lines)
                .min(AGENT_MAX_SCROLLBACK_LINES_CEILING),
            max_input_bytes: raw
                .max_input_bytes
                .unwrap_or(defaults.max_input_bytes)
                .min(AGENT_MAX_INPUT_BYTES_CEILING),
            prompt_timeout_ms: raw
                .prompt_timeout_ms
                .unwrap_or(defaults.prompt_timeout_ms)
                .min(AGENT_PROMPT_TIMEOUT_MS_CEILING),
            burst_window_ms: raw
                .burst_window_ms
                .unwrap_or(defaults.burst_window_ms)
                .min(AGENT_BURST_WINDOW_MS_CEILING),
            activity_dwell_ms: raw
                .activity_dwell_ms
                .unwrap_or(defaults.activity_dwell_ms)
                .min(AGENT_ACTIVITY_DWELL_MS_CEILING),
        })
    }
}

// ---------------------------------------------------------------------------
// Remote (feature 013 — remote window control over Tailscale)
// ---------------------------------------------------------------------------

/// The `[remote]` TOML table (feature 013). Controls the opt-in Tailscale
/// remote-control listener. A missing table deserializes to these defaults —
/// the feature stays fully off — because the field carries `#[serde(default)]`
/// on [`ScribeConfig`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RemoteConfig {
    /// Whether remote window control is enabled. Default `false`: the TCP
    /// listener exists only while this is `true` (FR-001), and disabling it
    /// severs live remote connections within 2 s (FR-016).
    pub enabled: bool,
    /// TCP port for the remote listener, bound on the machine's tailnet
    /// addresses only, never `0.0.0.0` (FR-002). Rebound live on change via the
    /// config-reload path; no server restart.
    pub port: u16,
    /// The nested `[remote.lan]` sub-table (feature 014 — LAN remote window
    /// control without Tailscale). A separate opt-in from the tailnet
    /// `enabled`/`port` fields above; a missing `[remote.lan]` table
    /// deserializes to [`LanRemoteConfig`] defaults (the LAN transport stays
    /// off).
    pub lan: LanRemoteConfig,
    /// Feature 015: how a shared window admits and authorizes remote
    /// participants (FR-004). Default [`SharingMode::SingleController`] keeps
    /// feature 013's exclusive single-writer behavior, so an existing config
    /// file loads with legacy behavior (FR-014). Applied live over the
    /// config-reload path; no server restart.
    pub sharing_mode: SharingMode,
    /// How a phone takes control of a session: at once, or after this
    /// machine approves. Default [`ControlAcquisition::FreeClaim`].
    pub control_acquisition: ControlAcquisition,
    /// Feature 015: maximum number of REMOTE participants a shared window
    /// admits; the local owner is always exempt (FR-007, FR-018). `None`
    /// (default) means unlimited; an over-limit join is refused with the
    /// existing busy-style refusal.
    pub participant_limit: Option<u32>,
}

impl Default for RemoteConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            port: default_remote_port(),
            lan: LanRemoteConfig::default(),
            sharing_mode: SharingMode::default(),
            control_acquisition: ControlAcquisition::default(),
            participant_limit: None,
        }
    }
}

fn default_remote_port() -> u16 {
    46061
}

/// How a remote device gets to type, another desktop joining a window as
/// much as a phone opening a session. There are exactly two ways. The owning
/// machine's [`RemoteConfig`] holds this; a live share snapshots it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SharingMode {
    /// Take control: one device types. A desktop takes over the window and
    /// displaces whoever held it; a phone takes one session with a lease.
    /// The default, and what a config file that predates sharing gets.
    ///
    /// `shared_single_typist` named a third, take-turns mode that no longer
    /// exists; a file that still says it loads as this, the closest of the two.
    #[default]
    #[serde(alias = "shared_single_typist")]
    SingleController,
    /// Share: every attached device types alongside this machine, interleaved
    /// in arrival order, and nothing is taken from anyone.
    FreeForAll,
}

/// How a phone takes control of a session while the mode is
/// [`SharingMode::SingleController`]. Default `FreeClaim`. Nothing is taken
/// while devices share, so it has no effect then.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlAcquisition {
    /// The phone takes control as soon as it asks.
    #[default]
    FreeClaim,
    /// The phone asks and this machine approves or declines.
    RequestAndGrant,
}

/// The `[remote.lan]` TOML sub-table (feature 014 — LAN remote window control
/// without Tailscale). Nested under [`RemoteConfig`]; a missing table
/// deserializes to these defaults — the LAN transport stays fully off —
/// because [`RemoteConfig`] fills a missing key from its own `Default`. This
/// is a separate opt-in from the tailnet `[remote]` listener (FR-012).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct LanRemoteConfig {
    /// Whether LAN remote window control is enabled. Default `false`: a
    /// separate opt-in from the tailnet `[remote]` listener (FR-012). Even when
    /// `true`, the LAN transport is dormant unless the machine is on a trusted
    /// network (FR-018).
    pub enabled: bool,
    /// TCP port for the LAN listener, bound on the physical LAN address only
    /// (distinct from the tailnet `46061`). Rebound live on change via the
    /// config-reload path; no server restart.
    pub port: u16,
}

impl Default for LanRemoteConfig {
    fn default() -> Self {
        Self { enabled: false, port: default_lan_port() }
    }
}

fn default_lan_port() -> u16 {
    46062
}

// ---------------------------------------------------------------------------
// Load / Save
// ---------------------------------------------------------------------------

/// Load the Scribe config from `~/.config/scribe/config.toml`.
///
/// Returns `ScribeConfig::default()` if the file does not exist.
pub fn load_config() -> Result<ScribeConfig, ScribeError> {
    let Some(config_dir) = current_config_dir() else {
        tracing::info!("no config directory found, using defaults");
        return Ok(ScribeConfig::default());
    };

    load_config_from(&config_dir.join("config.toml"))
}

/// [`load_config`] for an explicit file, for a caller that has to name the
/// file it reads: one that reloads the same path later, or a test.
///
/// Returns `ScribeConfig::default()` if the file does not exist.
pub fn load_config_from(config_path: &Path) -> Result<ScribeConfig, ScribeError> {
    read_config_text(config_path)?.parse(config_path)
}

/// Time given to an editor to replace an empty or removed config before applying defaults.
pub const EMPTY_CONFIG_SETTLE: std::time::Duration = std::time::Duration::from_millis(1500);

/// The bytes inspected for a live reload are also the ones parsed.
pub enum ConfigText {
    Written(String),
    Absent,
}

impl ConfigText {
    #[must_use]
    pub fn blank_or_absent(&self) -> bool {
        match self {
            Self::Written(text) => text.trim().is_empty(),
            Self::Absent => true,
        }
    }

    pub fn parse(&self, path: &Path) -> Result<ScribeConfig, ScribeError> {
        match self {
            Self::Written(text) if !self.blank_or_absent() => parse_config(text, path),
            Self::Written(_) | Self::Absent => Ok(ScribeConfig::default()),
        }
    }
}

/// A dangling symlink is an unreadable config, not a fresh install.
pub fn read_config_text(path: &Path) -> Result<ConfigText, ScribeError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(ConfigText::Written(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match std::fs::symlink_metadata(path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ConfigText::Absent),
                Ok(_) => Err(ScribeError::ConfigError {
                    reason: format!(
                        "{} is a symlink to a file that does not exist",
                        path.display()
                    ),
                }),
                Err(e) => Err(ScribeError::ConfigError {
                    reason: format!("failed to inspect {}: {e}", path.display()),
                }),
            }
        }
        Err(error) => Err(ScribeError::ConfigError {
            reason: format!("failed to read {}: {error}", path.display()),
        }),
    }
}

/// Parse the text of a config file, as [`load_config_from`] does once it has
/// read it. For a caller that has to decide something from the text it read
/// (whether there is anything in it, say) and must then parse that same
/// text, not read the file a second time. `config_path` is only named in
/// logs.
pub fn parse_config(content: &str, config_path: &Path) -> Result<ScribeConfig, ScribeError> {
    let mut config: ScribeConfig = toml::from_str(content)
        .map_err(|e| ScribeError::ConfigError { reason: format!("config parse error: {e}") })?;

    config = config.clamped();

    #[cfg(target_os = "macos")]
    if migrate_legacy_macos_keybindings(&mut config, content) {
        tracing::info!(?config_path, "migrated legacy non-mac keybindings to macOS defaults");
    }
    tracing::debug!(?config_path, "parsed config");

    Ok(config)
}

/// Serialize the config to TOML and write it to `~/.config/scribe/config.toml`.
///
/// Creates parent directories if they do not exist.
pub fn save_config(config: &ScribeConfig) -> Result<(), ScribeError> {
    let Some(config_dir) = current_config_dir() else {
        return Err(ScribeError::ConfigError {
            reason: String::from("could not determine config directory"),
        });
    };

    std::fs::create_dir_all(&config_dir).map_err(|e| ScribeError::ConfigError {
        reason: format!("failed to create config directory {}: {e}", config_dir.display()),
    })?;

    let config_path = config_dir.join("config.toml");
    let content = toml::to_string_pretty(config)
        .map_err(|e| ScribeError::ConfigError { reason: format!("TOML serialize error: {e}") })?;

    write_atomic(&config_path, content.as_bytes())?;

    tracing::info!(?config_path, "config saved");
    invalidate_config_snapshot();
    Ok(())
}

/// Replace `path` with `content` through a same-directory temp file, fsync,
/// and rename, so a crash or full disk mid-write can never leave a truncated
/// file that the next load parses as defaults and the next save persists.
pub fn write_atomic(path: &std::path::Path, content: &[u8]) -> Result<(), ScribeError> {
    use std::io::Write as _;
    let io_err = |e: std::io::Error| ScribeError::ConfigError {
        reason: format!("failed to write {}: {e}", path.display()),
    };
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let result = (|| {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(content)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        drop(std::fs::remove_file(&tmp));
    }
    result.map_err(io_err)
}

// ---------------------------------------------------------------------------
// Cached snapshot
// ---------------------------------------------------------------------------

/// A parsed config paired with the theme resolved from it.
///
/// Handed out behind an `Arc` by [`config_snapshot`] so callers on a hot path
/// pay neither the disk read nor the parse.
#[derive(Debug)]
pub struct ConfigSnapshot {
    pub config: ScribeConfig,
    pub theme: Theme,
}

static CONFIG_SNAPSHOT: RwLock<Option<Arc<ConfigSnapshot>>> = RwLock::new(None);

/// Return the cached config + resolved theme, loading them from disk on the
/// first call after startup or after an invalidation.
///
/// Dynamic color queries (OSC 4/10/11/12) resolve one palette entry per
/// sequence, so an uncached [`load_config`] + [`resolve_theme`] there turns a
/// 256-index probe into 256 config reads — plus another 256 theme-file reads
/// when the active theme lives outside the built-in presets. A load failure is
/// not cached: the next call retries the disk so a transiently unreadable
/// config does not pin an error for the life of the process.
pub fn config_snapshot() -> Result<Arc<ConfigSnapshot>, ScribeError> {
    if let Some(snapshot) = CONFIG_SNAPSHOT.read().unwrap_or_else(PoisonError::into_inner).clone() {
        return Ok(snapshot);
    }

    let config = load_config()?;
    let theme = resolve_theme(&config);
    let snapshot = Arc::new(ConfigSnapshot { config, theme });

    let mut cache = CONFIG_SNAPSHOT.write().unwrap_or_else(PoisonError::into_inner);
    // A concurrent caller may have populated the cache while this one was
    // reading from disk; keep whichever landed first so every holder of a
    // snapshot Arc observes the same generation.
    Ok(Arc::clone(cache.get_or_insert(snapshot)))
}

/// Drop the cached snapshot so the next [`config_snapshot`] re-reads disk.
///
/// Called from every path that knows the config file changed: the server's
/// `ConfigReloaded` handler and [`save_config`].
pub fn invalidate_config_snapshot() {
    CONFIG_SNAPSHOT.write().unwrap_or_else(PoisonError::into_inner).take();
}

// ---------------------------------------------------------------------------
// Theme resolution
// ---------------------------------------------------------------------------

/// Resolve the active `Theme` from the config.
///
/// Resolution order:
/// 1. If `appearance.theme` matches a built-in preset name, use that preset.
/// 2. If `appearance.theme == "custom"`, parse the inline `[theme]` section.
/// 3. Otherwise, attempt to load `~/.config/scribe/themes/{name}.toml`.
/// 4. On any failure, log a warning and fall back to `minimal-dark`.
pub fn resolve_theme(config: &ScribeConfig) -> Theme {
    let name = &config.appearance.theme;

    // Reject path-traversal attempts in theme names.
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        tracing::warn!(theme = %name, "theme name contains invalid characters, using default");
        return theme::minimal_dark();
    }

    // 1. Built-in presets
    if let Some(preset) = theme::resolve_preset(name) {
        return preset;
    }

    // 2. Inline custom theme
    if name == "custom" {
        return config.theme.as_ref().map_or_else(
            || {
                tracing::warn!("theme set to 'custom' but no [theme] section found");
                theme::minimal_dark()
            },
            build_theme_from_config,
        );
    }

    // 3. External theme file
    load_theme_file(name)
}

/// Build a `Theme` from an inline `ThemeConfig`.
fn build_theme_from_config(tc: &ThemeConfig) -> Theme {
    match try_build_theme_from_config(tc) {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(error = %e, "failed to parse inline theme, using default");
            theme::minimal_dark()
        }
    }
}

/// Fallible conversion from `ThemeConfig` to `Theme`.
fn try_build_theme_from_config(tc: &ThemeConfig) -> Result<Theme, ScribeError> {
    let foreground = hex_to_rgba(&tc.foreground)?;
    let background = hex_to_rgba(&tc.background)?;
    let cursor = hex_to_rgba(&tc.cursor)?;
    let cursor_accent = hex_to_rgba(&tc.cursor_accent)?;
    let selection = hex_to_rgba(&tc.selection)?;
    let selection_foreground = hex_to_rgba(&tc.selection_foreground)?;

    if tc.colors.len() != 16 {
        return Err(ScribeError::ThemeParse {
            reason: format!("expected 16 ANSI colors, got {}", tc.colors.len()),
        });
    }

    let mut ansi_colors = [[0.0_f32; 4]; 16];
    for (idx, hex) in tc.colors.iter().enumerate() {
        if let Some(slot) = ansi_colors.get_mut(idx) {
            *slot = hex_to_rgba(hex)?;
        }
    }

    Ok(Theme::from_colors(&ThemeColors {
        name: Cow::Owned(tc.name.clone()),
        foreground,
        background,
        cursor,
        cursor_accent,
        selection,
        selection_foreground,
        ansi_colors,
    }))
}

/// Try to load a theme from `~/.config/scribe/themes/{name}.toml`.
fn load_theme_file(name: &str) -> Theme {
    let result = try_load_theme_file(name);
    match result {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(theme = %name, error = %e, "failed to load theme file, using default");
            theme::minimal_dark()
        }
    }
}

/// Fallible theme file loading.
fn try_load_theme_file(name: &str) -> Result<Theme, ScribeError> {
    let config_dir = current_config_dir().ok_or_else(|| ScribeError::ConfigError {
        reason: String::from("could not determine config directory"),
    })?;

    let theme_path = config_dir.join("themes").join(format!("{name}.toml"));

    let content = std::fs::read_to_string(&theme_path).map_err(|e| ScribeError::ConfigError {
        reason: format!("failed to read {}: {e}", theme_path.display()),
    })?;

    let tc: ThemeConfig = toml::from_str(&content)
        .map_err(|e| ScribeError::ConfigError { reason: format!("theme parse error: {e}") })?;

    try_build_theme_from_config(&tc)
}

#[cfg(test)]
mod tests {
    use super::{
        AiContextThresholds, AiIntegrationToggle, ContextBand, RemoteConfig, ScribeConfig,
        SharingMode,
    };
    use crate::agent::AgentPolicyMode;
    use crate::ai_state::AiProvider;

    /// What a struct holds when its table is present but empty must be what
    /// `Default` gives when the table is absent, and so must what it holds when
    /// any one key is left out of an otherwise complete table. Compared through
    /// `Debug`, which every config struct derives and which shows every field.
    fn assert_empty_table_is_default<T>(name: &str)
    where
        T: Default + std::fmt::Debug + serde::Serialize + serde::de::DeserializeOwned,
    {
        let wanted = format!("{:#?}", T::default());
        let parsed: T = toml::from_str("")
            .unwrap_or_else(|error| panic!("{name} does not parse from an empty table: {error}"));
        assert_eq!(
            format!("{parsed:#?}"),
            wanted,
            "{name}: an empty table and an absent one give different defaults"
        );

        let toml::Value::Table(complete) =
            toml::Value::try_from(T::default()).expect("a config struct serializes")
        else {
            panic!("{name} does not serialize as a table");
        };
        for key in complete.keys() {
            let mut partial = complete.clone();
            partial.remove(key);
            let reparsed: T = toml::Value::Table(partial)
                .try_into()
                .unwrap_or_else(|error| panic!("{name} without `{key}` does not parse: {error}"));
            assert_eq!(
                format!("{reparsed:#?}"),
                wanted,
                "{name}: a missing `{key}` is not its default"
            );
        }
    }

    // @lat: [[test#Test Harness#Config bounds#An empty table equals the default]]
    /// `[keybindings]` as a fresh install writes it off macOS. See
    /// [`keybindings_keep_their_key_names_and_defaults`].
    const DEFAULT_KEYBINDINGS: &str = r#"split_vertical = ['ctrl+shift+\']
split_horizontal = ["ctrl+shift+-"]
close_pane = ["ctrl+shift+w"]
cycle_pane = ["ctrl+tab"]
focus_left = ["shift+ctrl+alt+left"]
focus_right = ["shift+ctrl+alt+right"]
focus_up = ["shift+ctrl+alt+up"]
focus_down = ["shift+ctrl+alt+down"]
equalize = ["ctrl+shift+e"]
workspace_split_vertical = ['ctrl+alt+\']
workspace_split_horizontal = ["ctrl+alt+-"]
workspace_focus_left = ["ctrl+alt+left"]
workspace_focus_right = ["ctrl+alt+right"]
workspace_focus_up = ["ctrl+alt+up"]
workspace_focus_down = ["ctrl+alt+down"]
new_tab = ["ctrl+shift+t"]
new_claude_tab = ["ctrl+alt+c"]
new_claude_resume_tab = ["ctrl+alt+r"]
new_codex_tab = ["ctrl+alt+x"]
new_codex_resume_tab = ["ctrl+alt+e"]
new_pi_tab = ["ctrl+alt+z"]
close_tab = ["ctrl+shift+q"]
next_tab = ["ctrl+pagedown"]
prev_tab = ["ctrl+pageup"]
select_tab_1 = ["alt+1"]
select_tab_2 = ["alt+2"]
select_tab_3 = ["alt+3"]
select_tab_4 = ["alt+4"]
select_tab_5 = ["alt+5"]
select_tab_6 = ["alt+6"]
select_tab_7 = ["alt+7"]
select_tab_8 = ["alt+8"]
select_tab_9 = ["alt+9"]
copy = ["ctrl+shift+c"]
paste = ["ctrl+shift+v"]
scroll_up = ["shift+pageup"]
scroll_down = ["shift+pagedown"]
scroll_top = ["shift+home"]
scroll_bottom = ["shift+end"]
find = ["ctrl+shift+f"]
prompt_jump_up = ["ctrl+shift+z"]
prompt_jump_down = ["ctrl+shift+x"]
jump_to_failure = ["ctrl+shift+b"]
zoom_in = ["ctrl+="]
zoom_out = ["ctrl+-"]
zoom_reset = ["ctrl+0"]
new_window = ["ctrl+shift+n"]
command_palette = ["ctrl+shift+p"]
settings = ["ctrl+,"]
word_left = ["ctrl+left"]
word_right = ["ctrl+right"]
delete_word_backward = ["alt+backspace"]
delete_word_backward_ctrl = ["ctrl+backspace"]
delete_word_forward = ["ctrl+delete"]
line_start = ["ctrl+home"]
line_end = ["ctrl+end"]
"#;

    /// The key of every `key = value` line of a flat TOML table, in order.
    fn toml_keys(table: &str) -> Vec<&str> {
        table.lines().filter_map(|line| line.split_once(" = ")).map(|(key, _)| key).collect()
    }

    /// `[keybindings]` is a file format. Every key name is one a user's
    /// `config.toml` may hold, and every default is what a user who never set
    /// the key has been pressing. Neither may change as a side effect of how
    /// the code that reads them is organised, so both are written out here.
    /// The names are pinned everywhere; the defaults off macOS, where they
    /// differ by design.
    #[test]
    fn keybindings_keep_their_key_names_and_defaults() {
        let text = toml::to_string(&super::KeybindingsConfig::default()).expect("serialize");
        assert_eq!(toml_keys(&text), toml_keys(DEFAULT_KEYBINDINGS), "{text}");
        assert_eq!(toml_keys(DEFAULT_KEYBINDINGS).len(), 56);
        #[cfg(not(target_os = "macos"))]
        assert_eq!(text, DEFAULT_KEYBINDINGS);
    }

    #[test]
    fn every_config_struct_parses_from_an_empty_table_as_its_default() {
        assert_empty_table_is_default::<ScribeConfig>("ScribeConfig");
        assert_empty_table_is_default::<super::AppearanceConfig>("AppearanceConfig");
        assert_empty_table_is_default::<super::AiStateStylesConfig>("AiStateStylesConfig");
        assert_empty_table_is_default::<AiContextThresholds>("AiContextThresholds");
        assert_empty_table_is_default::<super::StatusBarComputeStatsConfig>(
            "StatusBarComputeStats",
        );
        assert_empty_table_is_default::<super::StatusBarUsageStatsConfig>("StatusBarUsageStats");
        assert_empty_table_is_default::<super::StatusBarStatsConfig>("StatusBarStatsConfig");
        assert_empty_table_is_default::<super::TerminalClipboardConfig>("TerminalClipboardConfig");
        assert_empty_table_is_default::<super::SmartSelectionAction>("SmartSelectionAction");
        assert_empty_table_is_default::<super::SmartSelectionRule>("SmartSelectionRule");
        assert_empty_table_is_default::<super::SmartSelectionConfig>("SmartSelectionConfig");
        assert_empty_table_is_default::<super::TerminalAiIntegrationConfig>(
            "TerminalAiIntegration",
        );
        assert_empty_table_is_default::<super::TerminalAiSessionConfig>("TerminalAiSessionConfig");
        assert_empty_table_is_default::<super::TerminalScrollConfig>("TerminalScrollConfig");
        assert_empty_table_is_default::<super::TerminalPromptBarConfig>("TerminalPromptBarConfig");
        assert_empty_table_is_default::<super::TerminalFocusConfig>("TerminalFocusConfig");
        assert_empty_table_is_default::<super::TerminalEnvPersistenceConfig>(
            "TerminalEnvPersistence",
        );
        assert_empty_table_is_default::<super::ClipboardPolicyConfig>("ClipboardPolicyConfig");
        assert_empty_table_is_default::<super::TerminalConfig>("TerminalConfig");
        assert_empty_table_is_default::<super::TerminalImagesConfig>("TerminalImagesConfig");
        assert_empty_table_is_default::<super::ShellIntegrationConfig>("ShellIntegrationConfig");
        assert_empty_table_is_default::<super::KeybindingsConfig>("KeybindingsConfig");
        assert_empty_table_is_default::<super::WorkspacesConfig>("WorkspacesConfig");
        assert_empty_table_is_default::<super::GithubCiConfig>("GithubCiConfig");
        assert_empty_table_is_default::<super::UpdateConfig>("UpdateConfig");
        assert_empty_table_is_default::<super::NotificationsConfig>("NotificationsConfig");
        assert_empty_table_is_default::<super::AgentApiConfig>("AgentApiConfig");
        assert_empty_table_is_default::<RemoteConfig>("RemoteConfig");
        assert_empty_table_is_default::<super::LanRemoteConfig>("LanRemoteConfig");
    }

    // @lat: [[test#Test Harness#Config bounds#An empty table equals the default]]
    #[test]
    fn a_bare_table_header_in_the_file_changes_nothing() {
        let absent = format!("{:#?}", ScribeConfig::default());
        for header in [
            "appearance",
            "terminal",
            "terminal.smart_selection",
            "terminal.ai_states",
            "terminal.context_thresholds",
            "terminal.shell_integration",
            "terminal.status_bar_stats",
            "terminal.env_persistence",
            "terminal.clipboard",
            "terminal.images",
            "keybindings",
            "workspaces",
            "github_ci",
            "agent_api",
            "update",
            "notifications",
            "remote",
            "remote.lan",
        ] {
            let parsed: ScribeConfig = toml::from_str(&format!("[{header}]\n"))
                .unwrap_or_else(|error| panic!("[{header}] alone does not parse: {error}"));
            assert_eq!(format!("{parsed:#?}"), absent, "an empty [{header}] changed a default");
        }
    }

    /// The appearance values every bound applies to, as comparable numbers.
    fn bounded_appearance(config: &ScribeConfig) -> [f64; 10] {
        let a = &config.appearance;
        [
            f64::from(a.font_size),
            f64::from(a.font_weight),
            f64::from(a.font_weight_bold),
            f64::from(a.line_padding),
            f64::from(a.opacity),
            f64::from(a.scrollbar_width),
            f64::from(a.focus_border_width),
            f64::from(a.tab_bar_padding),
            f64::from(a.status_bar_height),
            f64::from(a.tab_height),
        ]
    }

    fn assert_close(actual: impl Into<f64>, expected: impl Into<f64>, what: &str) {
        let (actual, expected) = (actual.into(), expected.into());
        assert!((actual - expected).abs() < 1e-6, "{what}: {actual} is not {expected}");
    }

    fn assert_appearance(config: &ScribeConfig, expected: [f64; 10]) {
        for (index, (actual, wanted)) in
            bounded_appearance(config).into_iter().zip(expected).enumerate()
        {
            assert_close(actual, wanted, &format!("bounded appearance value {index}"));
        }
    }

    fn loaded(text: &str) -> ScribeConfig {
        toml::from_str::<ScribeConfig>(text).expect("parses").clamped()
    }

    // @lat: [[test#Test Harness#Config bounds#A loaded config is inside every bound]]
    #[test]
    fn values_above_a_bound_load_at_its_maximum() {
        let big = loaded(
            r#"
[appearance]
font_size = 500.0
font_weight = 5000
font_weight_bold = 5000
line_padding = 900
opacity = 7.0
scrollbar_width = 500.0
focus_border_width = 500.0
tab_bar_padding = 500.0
status_bar_height = 500.0
tab_height = 500.0

[terminal]
scrollback_lines = 4000000000
prompt_bar_font_size = 500.0
indicator_height = 500.0

[terminal.ai_states.error]
color = "ansi:1"
pulse_ms = 60000
timeout_secs = 9000.0

[update]
check_interval_secs = 31536000

[notifications]
timeout_secs = 9000

[remote]
port = 80
participant_limit = 500

[remote.lan]
port = 443
"#,
        );
        assert_appearance(
            &big,
            [
                f64::from(super::FONT_SIZE_BOUND.max),
                f64::from(super::FONT_WEIGHT_BOUND.max),
                f64::from(super::FONT_WEIGHT_BOUND.max),
                f64::from(super::LINE_PADDING_BOUND.max),
                f64::from(super::OPACITY_BOUND.max),
                f64::from(super::SCROLLBAR_WIDTH_BOUND.max),
                f64::from(super::FOCUS_BORDER_WIDTH_BOUND.max),
                f64::from(super::TAB_BAR_PADDING_BOUND.max),
                f64::from(super::STATUS_BAR_HEIGHT_BOUND.max),
                f64::from(super::TAB_HEIGHT_BOUND.max),
            ],
        );
        assert_eq!(big.terminal.scrollback_lines, super::MAX_SCROLLBACK_LINES);
        assert_eq!(big.terminal.prompt_bar.font_size, Some(super::PROMPT_BAR_FONT_SIZE_BOUND.max));
        assert_close(
            big.terminal.ai_session.indicator_height,
            super::INDICATOR_HEIGHT_BOUND.max,
            "indicator height",
        );

        // What the runtime acts on as given is not narrowed by loading: a slow
        // pulse, a long timeout or interval, a chosen port, a large limit.
        let error = &big.terminal.ai_session.ai_states.error;
        assert_eq!(error.pulse_ms, 60_000);
        assert_close(error.timeout_secs, 9000.0, "state timeout");
        assert_eq!(big.update.check_interval_secs, 31_536_000);
        assert_eq!(big.notifications.timeout_secs, 9000);
        assert_eq!((big.remote.port, big.remote.lan.port), (80, 443));
        assert_eq!(big.remote.participant_limit, Some(500));
    }

    // @lat: [[test#Test Harness#Config bounds#A loaded config is inside every bound]]
    #[test]
    fn values_below_a_bound_load_at_its_minimum() {
        let small = loaded(
            r#"
[appearance]
font_size = 1.0
font_weight = 1
font_weight_bold = 1
opacity = -3.0
scrollbar_width = -3.0
focus_border_width = 0.0
tab_bar_padding = -3.0
status_bar_height = 1.0
tab_height = 1.0

[terminal]
prompt_bar_font_size = 1.0
indicator_height = 0.0

[terminal.ai_states.error]
color = "ansi:1"
timeout_secs = -5.0

[update]
check_interval_secs = 1
"#,
        );
        assert_appearance(
            &small,
            [
                f64::from(super::FONT_SIZE_BOUND.min),
                f64::from(super::FONT_WEIGHT_BOUND.min),
                f64::from(super::FONT_WEIGHT_BOUND.min),
                f64::from(super::LINE_PADDING_BOUND.min),
                f64::from(super::OPACITY_BOUND.min),
                f64::from(super::SCROLLBAR_WIDTH_BOUND.min),
                f64::from(super::FOCUS_BORDER_WIDTH_BOUND.min),
                f64::from(super::TAB_BAR_PADDING_BOUND.min),
                f64::from(super::STATUS_BAR_HEIGHT_BOUND.min),
                f64::from(super::TAB_HEIGHT_BOUND.min),
            ],
        );
        assert_eq!(
            small.terminal.prompt_bar.font_size,
            Some(super::PROMPT_BAR_FONT_SIZE_BOUND.min)
        );
        assert_close(
            small.terminal.ai_session.indicator_height,
            super::INDICATOR_HEIGHT_BOUND.min,
            "indicator height",
        );
        // The two floors the runtime enforces itself.
        assert_close(small.terminal.ai_session.ai_states.error.timeout_secs, 0.0, "state timeout");
        assert_eq!(small.update.check_interval_secs, super::UPDATE_CHECK_INTERVAL_MIN_SECS);

        // An unset prompt-bar size stays unset, and defaults are untouched.
        let untouched = ScribeConfig::default().clamped();
        assert_eq!(untouched.terminal.prompt_bar.font_size, None);
        assert_eq!(
            toml::to_string(&untouched).expect("serializes"),
            toml::to_string(&ScribeConfig::default()).expect("serializes")
        );
    }

    // @lat: [[test#Test Harness#Pi Provider Compatibility#Provider identity and config]]
    // @lat: [[test#Test Harness#Mobile Shared Input]]
    #[test]
    fn sharing_has_two_modes_and_the_retired_one_loads_as_take_control() {
        let mode = |text: &str| {
            let toml = format!("[remote]\nsharing_mode = \"{text}\"\n");
            toml::from_str::<ScribeConfig>(&toml).ok().map(|config| config.remote.sharing_mode)
        };
        assert_eq!(mode("single_controller"), Some(SharingMode::SingleController));
        assert_eq!(mode("free_for_all"), Some(SharingMode::FreeForAll));
        // A file written while a third mode existed still loads, as the closer
        // of the two, and is saved back under the name that remains.
        assert_eq!(mode("shared_single_typist"), Some(SharingMode::SingleController));
        let saved = toml::to_string(&RemoteConfig::default()).unwrap();
        assert!(saved.contains("sharing_mode = \"single_controller\""), "{saved}");
        assert_eq!(mode("take_turns"), None);
    }

    #[test]
    fn pi_integration_defaults_on_and_gates_only_pi() {
        let default = ScribeConfig::default();
        assert!(default.terminal.ai_integration.pi.enabled());
        assert!(default.terminal.ai_provider_enabled(AiProvider::Pi));
        assert!(default.terminal.ai_provider_enabled(AiProvider::ClaudeCode));
        assert!(default.terminal.ai_provider_enabled(AiProvider::CodexCode));
        assert!(!default.terminal.ai_provider_enabled(AiProvider::System));

        let parsed: ScribeConfig = toml::from_str(
            "[terminal]\npi_integration = false\nclaude_code_integration = true\ncodex_code_integration = true\n",
        )
        .expect("Pi integration toggle parses");
        assert!(!parsed.terminal.ai_provider_enabled(AiProvider::Pi));
        assert!(parsed.terminal.ai_provider_enabled(AiProvider::ClaudeCode));
        assert!(parsed.terminal.ai_provider_enabled(AiProvider::CodexCode));

        let mut explicit = ScribeConfig::default();
        explicit.terminal.ai_integration.pi = AiIntegrationToggle::new(false);
        let written = toml::to_string_pretty(&explicit).expect("config serializes");
        assert!(written.contains("pi_integration = false"));
    }

    // @lat: [[test#Test Harness#Program Resume#Only a trusted command is resumed]]
    #[test]
    fn program_resume_trusts_a_plain_pi_by_default_and_user_rules_exactly() {
        let argv = |args: &[&str]| args.iter().map(|&arg| arg.to_owned()).collect::<Vec<_>>();
        let default = ScribeConfig::default().terminal.program_resume;
        assert!(default.enabled);
        assert!(default.trusts(&argv(&["pi", "--session", "0199-abc"])));
        // One `*` is one argument: no flag rides in behind the session id.
        assert!(!default.trusts(&argv(&["pi", "--session", "0199-abc", "--no-extensions"])));
        assert!(!default.trusts(&argv(&["pi", "--session"])));
        assert!(!default.trusts(&argv(&["/tmp/pi", "--session", "0199-abc"])));
        assert!(!default.trusts(&[]));

        // Naming the table keeps the defaults a key does not mention.
        let parsed: ScribeConfig = toml::from_str("[terminal.program_resume]\nenabled = false\n")
            .expect("program resume toggle parses");
        assert!(!parsed.terminal.program_resume.enabled);
        assert_eq!(parsed.terminal.program_resume.trust, default.trust);

        // A user list replaces the default rather than adding to it.
        let ruled: ScribeConfig = toml::from_str(
            "[terminal.program_resume]\ntrust = [[\"pi\", \"--session\", \"*\", \"-t\", \"read,grep\"]]\n",
        )
        .expect("program resume rules parse");
        let ruled = ruled.terminal.program_resume;
        assert!(ruled.enabled);
        assert!(ruled.trusts(&argv(&["pi", "--session", "0199", "-t", "read,grep"])));
        assert!(!ruled.trusts(&argv(&["pi", "--session", "0199", "-t", "bash"])));
        assert!(!ruled.trusts(&argv(&["pi", "--session", "0199"])));
    }

    // @lat: [[test#GitHub CI Opt-in#Config parsing]]
    #[test]
    fn github_ci_defaults_off_and_parses_explicit_opt_in() {
        let default = toml::Value::try_from(ScribeConfig::default()).expect("config serializes");
        assert_eq!(
            default.get("github_ci").and_then(|v| v.get("enabled")).and_then(toml::Value::as_bool),
            Some(false)
        );

        let parsed: ScribeConfig =
            toml::from_str("[github_ci]\nenabled = true\n").expect("GitHub CI config parses");
        let parsed = toml::Value::try_from(parsed).expect("parsed config serializes");
        assert_eq!(
            parsed.get("github_ci").and_then(|v| v.get("enabled")).and_then(toml::Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn agent_api_config_defaults_deny_and_absent_table_matches() {
        let default = ScribeConfig::default().agent_api;
        let parsed: ScribeConfig = toml::from_str("").expect("empty config should parse");
        assert_eq!(parsed.agent_api, default);
        assert_eq!(default.read_metadata, AgentPolicyMode::Deny);
        assert_eq!(default.read_content, AgentPolicyMode::Deny);
        assert_eq!(default.dispatch_action, AgentPolicyMode::Deny);
        assert_eq!(default.dispatch_destructive_action, AgentPolicyMode::Deny);
        assert_eq!(default.write_input, AgentPolicyMode::Deny);
    }

    #[test]
    fn agent_api_config_clamps_limits_and_tolerates_unknown_keys() {
        let parsed: ScribeConfig = toml::from_str(
            "[agent_api]\n\
             read_content = \"allow\"\n\
             max_response_bytes = 262145\n\
             max_scrollback_lines = 10001\n\
             max_input_bytes = 65537\n\
             prompt_timeout_ms = 300001\n\
             burst_window_ms = 5001\n\
             activity_dwell_ms = 10001\n\
             future_limit = 42\n",
        )
        .expect("agent API config should parse");
        let config = parsed.agent_api;
        assert_eq!(config.read_content, AgentPolicyMode::Allow);
        assert_eq!(config.max_response_bytes, 256 * 1024);
        assert_eq!(config.max_scrollback_lines, 10_000);
        assert_eq!(config.max_input_bytes, 65_536);
        assert_eq!(config.prompt_timeout_ms, 300_000);
        assert_eq!(config.burst_window_ms, 5_000);
        assert_eq!(config.activity_dwell_ms, 10_000);
    }

    #[test]
    fn ai_context_thresholds_defaults() {
        let t = AiContextThresholds::default();
        assert_eq!(t.warn, 70);
        assert_eq!(t.danger, 90);
        assert_eq!(t.band(0), ContextBand::Ok);
        assert_eq!(t.band(50), ContextBand::Ok);
        assert_eq!(t.band(70), ContextBand::Warn);
        assert_eq!(t.band(89), ContextBand::Warn);
        assert_eq!(t.band(90), ContextBand::Danger);
        assert_eq!(t.band(100), ContextBand::Danger);
        assert_eq!(t.color_for(50), "#5fa05f");
        assert_eq!(t.color_for(75), "#d4a017");
        assert_eq!(t.color_for(95), "#c83030");
    }

    #[test]
    fn ai_context_thresholds_deserialize_partial() {
        // Allow users to override only some keys; missing keys take defaults.
        let toml = r##"
warn = 60
danger_color = "#ff0000"
"##;
        let t: AiContextThresholds = toml::from_str(toml).expect("partial config should parse");
        assert_eq!(t.warn, 60);
        assert_eq!(t.danger, 90); // default
        assert_eq!(t.danger_color, "#ff0000");
        assert_eq!(t.ok_color, "#5fa05f"); // default
    }

    #[test]
    fn ai_context_thresholds_inverted_config_collapses_warn() {
        // Inverted (warn > danger): Warn band collapses to empty due to the
        // order-of-checks in band(). Values >= danger resolve to Danger; values
        // < danger are < warn by definition, so they resolve to Ok. Conservative
        // failure mode keeps usage reporting as Danger rather than missing the
        // Warn band entirely due to inverted config.
        let t = AiContextThresholds {
            warn: 95,
            danger: 70,
            ok_color: "#000".into(),
            warn_color: "#111".into(),
            danger_color: "#222".into(),
        };
        assert_eq!(t.band(50), ContextBand::Ok);
        assert_eq!(t.band(70), ContextBand::Danger);
        assert_eq!(t.band(99), ContextBand::Danger);
    }

    #[test]
    fn ai_context_thresholds_pct_above_100_resolves_to_danger() {
        let t = AiContextThresholds::default();
        assert_eq!(t.band(150), ContextBand::Danger);
        assert_eq!(t.band(255), ContextBand::Danger);
    }

    // @lat: [[common#Configuration#Terminal#Prompt bar font size follows the terminal]]
    #[test]
    fn prompt_bar_font_size_defaults_to_following_the_terminal() {
        let default = super::ScribeConfig::default();
        assert_eq!(default.terminal.prompt_bar.font_size, None);

        // `prompt_bar` is a flattened table, so an unset override has to survive
        // the same `toml::to_string_pretty` round trip `save_config` performs
        // rather than erroring or writing a placeholder.
        let written = toml::to_string_pretty(&default).expect("default config serializes");
        assert!(
            !written.contains("prompt_bar_font_size"),
            "an unset override writes no key: {written}"
        );

        let parsed: super::ScribeConfig =
            toml::from_str("[terminal]\nprompt_bar_font_size = 22.0\n")
                .expect("explicit override parses");
        assert_eq!(parsed.terminal.prompt_bar.font_size, Some(22.0));
    }

    // @lat: [[common#Configuration#Terminal#Focus follows mouse defaults off and persists an opt-in]]
    #[test]
    fn focus_follows_mouse_defaults_off_and_persists_true() {
        let default = super::ScribeConfig::default();
        assert!(!default.terminal.focus.focus_follows_mouse);

        let parsed: super::ScribeConfig =
            toml::from_str("[terminal]\nfocus_follows_mouse = true\n")
                .expect("explicit opt-in parses");
        assert!(parsed.terminal.focus.focus_follows_mouse);

        let written = toml::to_string_pretty(&parsed).expect("config serializes");
        let round_trip: super::ScribeConfig = toml::from_str(&written).expect("config reparses");
        assert!(round_trip.terminal.focus.focus_follows_mouse);
    }

    // @lat: [[test#GPUI Settings Window#Retired tab width stays retired]]
    #[test]
    fn legacy_tab_width_parses_and_is_dropped_on_save() {
        let parsed: super::ScribeConfig =
            toml::from_str("[appearance]\ntab_width = 8\ntab_height = 32.0\n")
                .expect("legacy tab width must parse");
        // Settings saves with this serializer, so a normal save retires the key.
        let written = toml::to_string_pretty(&parsed).expect("config serializes");
        assert!(!written.contains("tab_width"), "retired key was saved: {written}");
    }
}

#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use super::{KeyComboList, ScribeConfig, migrate_legacy_macos_keybindings};

    #[test]
    fn migrates_legacy_non_mac_defaults_when_config_looks_stale() {
        let mut config = ScribeConfig::default();
        config.keybindings.split_vertical = KeyComboList::single("ctrl+shift+\\");
        config.keybindings.close_pane = KeyComboList::single("ctrl+shift+w");
        config.keybindings.new_tab = KeyComboList::single("ctrl+shift+t");
        config.keybindings.copy = KeyComboList::single("ctrl+shift+c");
        config.keybindings.paste = KeyComboList::single("ctrl+shift+v");
        config.keybindings.find = KeyComboList::single("ctrl+shift+f");
        config.keybindings.new_window = KeyComboList::single("ctrl+shift+n");
        config.keybindings.settings = KeyComboList::single("ctrl+,");

        let raw = "[keybindings]\ndriver = [\"ctrl+shift+d\"]\n";
        assert!(migrate_legacy_macos_keybindings(&mut config, raw));

        assert_eq!(config.keybindings.split_vertical, KeyComboList::single("cmd+d"));
        assert_eq!(config.keybindings.close_pane, KeyComboList::single("super+ctrl+w"));
        assert_eq!(config.keybindings.new_tab, KeyComboList::single("cmd+t"));
        assert_eq!(config.keybindings.copy, KeyComboList::single("cmd+c"));
        assert_eq!(config.keybindings.paste, KeyComboList::single("cmd+v"));
        assert_eq!(config.keybindings.find, KeyComboList::single("cmd+f"));
        assert_eq!(config.keybindings.new_window, KeyComboList::single("cmd+n"));
        assert_eq!(config.keybindings.settings, KeyComboList::single("cmd+,"));
    }

    #[test]
    fn leaves_one_off_non_mac_customizations_alone() {
        let mut config = ScribeConfig::default();
        config.keybindings.close_pane = KeyComboList::single("ctrl+shift+w");

        assert!(!migrate_legacy_macos_keybindings(&mut config, ""));
        assert_eq!(config.keybindings.close_pane, KeyComboList::single("ctrl+shift+w"));
    }
}
