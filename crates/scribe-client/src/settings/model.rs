//! Declarative page/control model for the GPUI settings window.
//!
//! The old standalone webview wrote every edit through a `{key, value}` message
//! that [`crate::settings::apply::apply_settings_change`] routed to the config
//! file. This module describes the current page inventory as a data-driven
//! model: each [`SettingsPage`] owns an ordered list of [`Control`]s keyed by the
//! exact dotted config key the apply path understands, and the GPUI window
//! renders them generically.

use scribe_common::config::{
    AI_STATE_PULSE_MS_SETTINGS_RANGE, AI_STATE_TIMEOUT_SECS_SETTINGS_RANGE, Bound,
    CLIPBOARD_MAX_WRITE_BYTES_BOUND, FOCUS_BORDER_WIDTH_BOUND, FONT_SIZE_BOUND, FONT_WEIGHT_BOUND,
    INDICATOR_HEIGHT_BOUND, LINE_PADDING_BOUND, NOTIFICATION_TIMEOUT_SECS_SETTINGS_RANGE,
    OPACITY_BOUND, PROMPT_BAR_FONT_SIZE_BOUND, REMOTE_PARTICIPANT_LIMIT_SETTINGS_RANGE,
    REMOTE_PORT_SETTINGS_RANGE, SCROLLBACK_LINES_BOUND, SCROLLBAR_WIDTH_BOUND,
    STATUS_BAR_HEIGHT_BOUND, TAB_BAR_PADDING_BOUND, TAB_HEIGHT_BOUND,
    UPDATE_CHECK_INTERVAL_HOURS_SETTINGS_RANGE,
};

/// The settings pages. `Notifications` keeps its previous discriminant so
/// removing the standalone Releases page does not renumber existing AccessKit IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsPage {
    Appearance,
    Colors,
    Ai,
    Terminal,
    Environment,
    Keybindings,
    Workspaces,
    Updates,
    Notifications = 9,
    Remote,
    AgentApi,
}

impl SettingsPage {
    /// Every settings page.
    #[must_use]
    pub fn all() -> [SettingsPage; 11] {
        [
            SettingsPage::Appearance,
            SettingsPage::Colors,
            SettingsPage::Ai,
            SettingsPage::Terminal,
            SettingsPage::Environment,
            SettingsPage::Keybindings,
            SettingsPage::Workspaces,
            SettingsPage::Updates,
            SettingsPage::Notifications,
            SettingsPage::Remote,
            SettingsPage::AgentApi,
        ]
    }

    /// The sidebar nav label for this page.
    #[must_use]
    pub fn nav_label(self) -> &'static str {
        match self {
            SettingsPage::Appearance => "Appearance",
            SettingsPage::Colors => "Colors",
            SettingsPage::Ai => "AI",
            SettingsPage::Terminal => "Terminal",
            SettingsPage::Environment => "Environment",
            SettingsPage::Keybindings => "Keybindings",
            SettingsPage::Workspaces => "Workspaces",
            SettingsPage::Updates => "Updates",
            SettingsPage::Notifications => "Notifications",
            SettingsPage::Remote => "Remote",
            SettingsPage::AgentApi => "Agent API",
        }
    }
}

/// Config key of the env-persistence toggle, whose ON transition is gated on an
/// `EnvPreflight` round-trip in [`crate::settings::window::SettingsWindow`].
pub const ENV_PERSISTENCE_KEY: &str = "terminal.env_persistence.enabled";

/// Action key: re-probe the OS keystore without changing the toggle.
pub const ENV_PREFLIGHT_ACTION: &str = "action.env_preflight";

/// Action key: re-read the LAN trust state (`GetLanEnv`, `ListTrustedNetworks`,
/// `ListTrustedDevices`) from the local server. Rendered by the window inside
/// the Remote page's runtime "Local network" section rather than listed in
/// [`page_controls`], because the whole section is server state, not config.
pub const REFRESH_TRUST_ACTION: &str = "action.refresh_trust";

/// Action key: `AddCurrentNetworkTrusted`. Rendered alongside
/// [`REFRESH_TRUST_ACTION`] in the Remote page's runtime section.
pub const ADD_CURRENT_NETWORK_ACTION: &str = "action.add_current_network";

/// Action key: copy the Android app's download link. Rendered by the window
/// in the Remote page's "Phone app" section, beside the QR code for the link.
pub const COPY_ANDROID_LINK_ACTION: &str = "action.copy_android_link";

/// Action-key prefix for a per-row `RemoveTrustedNetwork`; the trusted-network
/// record id is appended after the colon.
pub const REMOVE_TRUSTED_NETWORK_PREFIX: &str = "action.remove_trusted_network:";

/// Action-key prefix for a per-row `RevokeTrustedDevice`; the device's lowercase
/// hex `device_id` is appended after the colon.
pub const REVOKE_TRUSTED_DEVICE_PREFIX: &str = "action.revoke_trusted_device:";

/// How a [`Control`] is edited. Interactive kinds map to a concrete gesture the
/// GPUI window wires to [`crate::settings::apply::apply_settings_change`].
#[derive(Debug, Clone)]
pub enum ControlKind {
    /// Boolean toggle; click flips it.
    Toggle,
    /// One-of-N string/enum; click cycles to the next option. The stored tuple
    /// is `(config_value, display_label)` pairs in cycle order.
    Choice(Vec<(&'static str, &'static str)>),
    /// Numeric stepper with `-`/`+` buttons.
    Stepper { min: f64, max: f64, step: f64, decimals: u8 },
    /// A color value; rendered as a swatch plus an editable text field.
    Color,
    /// A free-text value (font family, path); rendered read-only.
    Text,
    /// A fire-and-forget action button (add root, reset, check for updates…).
    Action,
    /// A keybinding action row; renders the action's current combo list.
    Keybinding,
}

/// A single labelled control on a settings page, keyed by the dotted config key
/// the apply path routes on.
#[derive(Debug, Clone)]
pub struct Control {
    /// The dotted config key (e.g. `appearance.font_size`), or the action name
    /// for [`ControlKind::Keybinding`] rows (e.g. `split_vertical`).
    pub key: String,
    /// Human-readable label.
    pub label: String,
    /// How the control is edited/displayed.
    pub kind: ControlKind,
}

impl Control {
    fn new(key: &str, label: &str, kind: ControlKind) -> Self {
        Self { key: key.to_owned(), label: label.to_owned(), kind }
    }
}

fn toggle(key: &str, label: &str) -> Control {
    Control::new(key, label, ControlKind::Toggle)
}

/// A stepper over one of the shared ranges in [`scribe_common::config`], the
/// same constant the write path clamps with. `step` and `decimals` are how the
/// control moves and prints; they are not part of the range.
fn stepper<T: Copy + Into<f64>>(
    key: &str,
    label: &str,
    range: Bound<T>,
    (step, decimals): (f64, u8),
) -> Control {
    let (min, max) = (range.min.into(), range.max.into());
    Control::new(key, label, ControlKind::Stepper { min, max, step, decimals })
}

/// A `u64` range as the `u32` one a stepper can widen losslessly. Every
/// `u64` setting with a stepper has a range that fits.
fn narrow(range: Bound<u64>) -> Bound<u32> {
    let side = |value: u64| u32::try_from(value).unwrap_or(u32::MAX);
    Bound::new(side(range.min), side(range.max))
}

fn choice(key: &str, label: &str, options: Vec<(&'static str, &'static str)>) -> Control {
    Control::new(key, label, ControlKind::Choice(options))
}

fn color(key: &str, label: &str) -> Control {
    Control::new(key, label, ControlKind::Color)
}

fn text(key: &str, label: &str) -> Control {
    Control::new(key, label, ControlKind::Text)
}

fn action(key: &str, label: &str) -> Control {
    Control::new(key, label, ControlKind::Action)
}

/// The keybindings page: its sections in the order shown, and each section's
/// actions in the order shown.
///
/// An action's name is its key under `[keybindings]`, which is also what
/// [`crate::settings::apply::apply_config_key`] routes under `keybindings.*`.
/// The page's order is a layout decision and is not the dispatch order of
/// [`crate::keybindings::Bindings::NAMES`]; that the two name the same actions
/// is checked by a test.
pub const KEYBINDING_SECTIONS: &[(&str, &[&str])] = &[
    (
        "Tabs",
        &[
            "new_tab",
            "new_claude_tab",
            "new_claude_resume_tab",
            "new_codex_tab",
            "new_codex_resume_tab",
            "new_pi_tab",
            "close_tab",
            "next_tab",
            "prev_tab",
            "select_tab_1",
            "select_tab_2",
            "select_tab_3",
            "select_tab_4",
            "select_tab_5",
            "select_tab_6",
            "select_tab_7",
            "select_tab_8",
            "select_tab_9",
        ],
    ),
    (
        "Panes",
        &[
            "split_vertical",
            "split_horizontal",
            "close_pane",
            "cycle_pane",
            "focus_left",
            "focus_right",
            "focus_up",
            "focus_down",
            "equalize",
        ],
    ),
    (
        "Workspaces",
        &[
            "workspace_split_vertical",
            "workspace_split_horizontal",
            "workspace_focus_left",
            "workspace_focus_right",
            "workspace_focus_up",
            "workspace_focus_down",
        ],
    ),
    ("Clipboard", &["copy", "paste"]),
    (
        "Navigation",
        &[
            "scroll_up",
            "scroll_down",
            "scroll_top",
            "scroll_bottom",
            "find",
            "jump_to_failure",
            "prompt_jump_up",
            "prompt_jump_down",
        ],
    ),
    (
        APPLICATION_SECTION,
        &["zoom_in", "zoom_out", "zoom_reset", "command_palette", "settings", "new_window"],
    ),
    (
        "Terminal editing",
        &[
            "word_left",
            "word_right",
            "delete_word_backward",
            "delete_word_backward_ctrl",
            "delete_word_forward",
            "line_start",
            "line_end",
        ],
    ),
];

/// The section for actions that belong to the application as a whole, and the
/// answer for a name the page does not list.
const APPLICATION_SECTION: &str = "Application";

/// The canonical keybinding action names, in display order.
#[must_use]
pub fn keybinding_actions() -> Vec<&'static str> {
    KEYBINDING_SECTIONS.iter().flat_map(|(_, actions)| actions.iter().copied()).collect()
}

/// The section heading `action` is shown under on the keybindings page.
#[must_use]
pub fn keybinding_section(action: &str) -> &'static str {
    KEYBINDING_SECTIONS
        .iter()
        .find_map(|(section, actions)| actions.contains(&action).then_some(*section))
        .unwrap_or(APPLICATION_SECTION)
}

/// The AI assistant states surfaced on the AI page, keyed as the apply path
/// expects under `ai_states.<state>.<field>`.
#[must_use]
pub fn ai_states() -> Vec<(&'static str, &'static str)> {
    vec![
        ("processing", "Processing"),
        ("waiting_for_input", "Waiting for input"),
        ("waiting_for_background", "Waiting for background"),
        ("permission_prompt", "Permission prompt"),
        ("error", "Error"),
    ]
}

/// Build the ordered control list for a page.
#[must_use]
pub fn page_controls(page: SettingsPage) -> Vec<Control> {
    match page {
        SettingsPage::Appearance => appearance_controls(),
        SettingsPage::Colors => colors_controls(),
        SettingsPage::Ai => ai_controls(),
        SettingsPage::Terminal => terminal_controls(),
        SettingsPage::Environment => environment_controls(),
        SettingsPage::Keybindings => keybinding_controls(),
        SettingsPage::Workspaces => workspace_controls(),
        SettingsPage::Updates => update_controls(),
        SettingsPage::Notifications => notification_controls(),
        SettingsPage::Remote => remote_controls(),
        SettingsPage::AgentApi => agent_api_controls(),
    }
}

fn appearance_controls() -> Vec<Control> {
    vec![
        text("appearance.font_family", "Font family"),
        stepper("appearance.font_size", "Font size", FONT_SIZE_BOUND, (1.0, 0)),
        stepper("appearance.font_weight", "Font weight", FONT_WEIGHT_BOUND, (100.0, 0)),
        stepper("appearance.bold_weight", "Bold weight", FONT_WEIGHT_BOUND, (100.0, 0)),
        toggle("appearance.ligatures", "Ligatures"),
        stepper("appearance.line_padding", "Line padding", LINE_PADDING_BOUND, (1.0, 0)),
        choice(
            "appearance.cursor_shape",
            "Cursor shape",
            vec![("block", "Block"), ("beam", "Beam"), ("underline", "Underline")],
        ),
        toggle("appearance.cursor_blink", "Cursor blink"),
        stepper("appearance.opacity", "Opacity", OPACITY_BOUND, (0.05, 2)),
        stepper("appearance.scrollbar_width", "Scrollbar width", SCROLLBAR_WIDTH_BOUND, (1.0, 0)),
        stepper("appearance.tab_bar_padding", "Tab bar padding", TAB_BAR_PADDING_BOUND, (1.0, 0)),
        stepper(
            "appearance.status_bar_height",
            "Status bar height",
            STATUS_BAR_HEIGHT_BOUND,
            (1.0, 0),
        ),
        stepper("appearance.tab_height", "Tab height", TAB_HEIGHT_BOUND, (1.0, 0)),
        stepper(
            "appearance.focus_border_width",
            "Focus border width",
            FOCUS_BORDER_WIDTH_BOUND,
            (1.0, 0),
        ),
        color("appearance.focus_border_color", "Focus border color"),
    ]
}

fn colors_controls() -> Vec<Control> {
    let mut controls = vec![
        // Resolved presets live in the settings window's cache. Keeping only
        // this escape hatch here makes cloned focus targets constant-sized.
        choice("theme.preset", "Preset", vec![("custom", "Custom")]),
        color("theme.foreground", "Foreground"),
        color("theme.background", "Background"),
        color("theme.cursor", "Cursor"),
        color("theme.cursor_text", "Cursor text"),
        color("theme.selection", "Selection"),
        color("theme.selection_text", "Selection text"),
    ];
    for i in 0..8 {
        controls.push(color(&format!("theme.ansi_normal.{i}"), &format!("ANSI normal {i}")));
    }
    for i in 0..8 {
        controls.push(color(&format!("theme.ansi_bright.{i}"), &format!("ANSI bright {i}")));
    }
    // Prompt-bar color overrides (Colors page tail in the old surface).
    controls.push(color("appearance.prompt_bar_first_row_bg", "First Row"));
    controls.push(color("appearance.prompt_bar_second_row_bg", "Second Row"));
    controls.push(color("appearance.prompt_bar_text", "Text"));
    controls.push(color("appearance.prompt_bar_icon_first", "First Icon"));
    controls.push(color("appearance.prompt_bar_icon_latest", "Latest Icon"));
    controls
}

fn ai_controls() -> Vec<Control> {
    let mut controls = vec![
        toggle("terminal.prompt_bar", "Prompt bar"),
        stepper(
            "terminal.prompt_bar_font_size",
            "Prompt bar font size",
            PROMPT_BAR_FONT_SIZE_BOUND,
            (1.0, 0),
        ),
        choice(
            "terminal.prompt_bar_position",
            "Prompt bar position",
            vec![("top", "Top"), ("bottom", "Bottom")],
        ),
        toggle("terminal.preserve_ai_scrollback", "Preserve AI scrollback"),
        stepper("terminal.indicator_height", "Indicator height", INDICATOR_HEIGHT_BOUND, (1.0, 0)),
        toggle("terminal.claude_code_integration", "Claude Code integration"),
        toggle("terminal.codex_code_integration", "Codex integration"),
        toggle("terminal.pi_integration", "Pi integration"),
    ];
    // The AI assistant states table: per-state indicator config.
    for (state, label) in ai_states() {
        controls.push(toggle(
            &format!("ai_states.{state}.tab_indicator"),
            &format!("{label}: tab indicator"),
        ));
        controls.push(toggle(
            &format!("ai_states.{state}.pane_border"),
            &format!("{label}: pane border"),
        ));
        controls.push(color(&format!("ai_states.{state}.color"), &format!("{label}: color")));
        controls.push(stepper(
            &format!("ai_states.{state}.pulse_ms"),
            &format!("{label}: pulse (ms)"),
            AI_STATE_PULSE_MS_SETTINGS_RANGE,
            (50.0, 0),
        ));
        controls.push(stepper(
            &format!("ai_states.{state}.timeout_secs"),
            &format!("{label}: timeout (s)"),
            AI_STATE_TIMEOUT_SECS_SETTINGS_RANGE,
            (1.0, 1),
        ));
    }
    controls
}

fn terminal_controls() -> Vec<Control> {
    vec![
        stepper(
            "terminal.scrollback_lines",
            "Scrollback lines",
            SCROLLBACK_LINES_BOUND,
            (1000.0, 0),
        ),
        toggle("terminal.copy_on_select", "Copy on select"),
        toggle("terminal.claude_copy_cleanup", "AI copy cleanup"),
        toggle("terminal.natural_scroll", "Natural scroll"),
        toggle("terminal.focus_follows_mouse", "Focus follows mouse"),
        toggle("terminal.keyboard_protocol_enhanced", "Enhanced keyboard protocol"),
        toggle("terminal.paste_confirmation", "Paste confirmation"),
        toggle("terminal.images.enabled", "Terminal images"),
        choice(
            "terminal.clipboard.read_mode",
            "Clipboard read (OSC 52)",
            vec![("deny", "Deny"), ("prompt", "Prompt"), ("allow", "Allow")],
        ),
        choice(
            "terminal.clipboard.write_mode",
            "Clipboard write (OSC 52)",
            vec![("deny", "Deny"), ("prompt", "Prompt"), ("allow", "Allow")],
        ),
        stepper(
            "terminal.clipboard.max_write_bytes",
            "Clipboard max write bytes",
            narrow(CLIPBOARD_MAX_WRITE_BYTES_BOUND),
            (1_048_576.0, 0),
        ),
        toggle("terminal.clipboard.focus_gate_writes", "Focus-gate clipboard writes"),
        toggle("terminal.status_bar_stats.cpu", "Status bar: CPU"),
        toggle("terminal.status_bar_stats.memory", "Status bar: memory"),
        toggle("terminal.status_bar_stats.gpu", "Status bar: GPU"),
        toggle("terminal.status_bar_stats.network", "Status bar: network"),
        toggle("github_ci.enabled", "GitHub CI run status"),
    ]
}

/// The Environment page: the env-persistence opt-in plus the manual keystore
/// probe. Both reach `ClientMessage::EnvPreflight` — the toggle gates its ON
/// transition on a passing probe (the server's keystore round-trip), and the
/// action re-runs the probe on its own so a user can diagnose a locked keychain
/// without flipping the setting.
fn environment_controls() -> Vec<Control> {
    vec![
        toggle(ENV_PERSISTENCE_KEY, "Persist environment"),
        action(ENV_PREFLIGHT_ACTION, "Check keystore availability"),
    ]
}

fn keybinding_controls() -> Vec<Control> {
    keybinding_actions()
        .into_iter()
        .map(|a| Control::new(a, &keybinding_label(a), ControlKind::Keybinding))
        .collect()
}

/// The reader-facing name of a keybinding action: `new_claude_resume_tab` →
/// `New Claude resume tab`.
///
/// Sentence case is what every other page's labels use, so the keybindings page
/// stops reading as a column of raw config identifiers. Only the proper nouns,
/// the one abbreviation, and the one action whose trailing word is a modifier
/// name need a table; the rest generate.
#[must_use]
pub fn keybinding_label(action: &str) -> String {
    if action == "delete_word_backward_ctrl" {
        return "Delete word backward (Ctrl)".to_owned();
    }
    let words = action
        .split('_')
        .map(|word| match word {
            "claude" => "Claude",
            "codex" => "Codex",
            "pi" => "Pi",
            "prev" => "previous",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(" ");
    let mut label = String::with_capacity(words.len());
    let mut chars = words.chars();
    if let Some(first) = chars.next() {
        label.extend(first.to_uppercase());
        label.push_str(chars.as_str());
    }
    label
}

/// The Workspaces page's generic controls. The config-backed root collection
/// renders directly in the settings window because its rows are dynamic.
fn workspace_controls() -> Vec<Control> {
    vec![action("workspaces.reset_badge_colors", "Reset badge colors")]
}

/// Build one editable badge-color control per configured palette entry.
#[must_use]
pub fn workspace_badge_color_controls(count: usize) -> Vec<Control> {
    (0..count)
        .map(|index| {
            color(
                &format!("workspaces.badge_colors.{index}"),
                &format!("Badge color {}", index + 1),
            )
        })
        .collect()
}

fn agent_api_controls() -> Vec<Control> {
    let modes = vec![("deny", "Deny"), ("prompt", "Prompt"), ("allow", "Allow")];
    vec![
        choice("agent_api.read_metadata", "Read metadata", modes.clone()),
        choice("agent_api.read_content", "Read content", modes.clone()),
        choice("agent_api.dispatch_action", "Dispatch actions", modes.clone()),
        choice(
            "agent_api.dispatch_destructive_action",
            "Dispatch destructive actions",
            modes.clone(),
        ),
        choice("agent_api.write_input", "Write input", modes),
    ]
}

fn update_controls() -> Vec<Control> {
    vec![
        toggle("update.enabled", "Automatic updates"),
        stepper(
            "update.check_interval_hours",
            "Check interval (hours)",
            narrow(UPDATE_CHECK_INTERVAL_HOURS_SETTINGS_RANGE),
            (1.0, 0),
        ),
        action("action.check_for_updates", "Check for updates"),
    ]
}

fn notification_controls() -> Vec<Control> {
    vec![
        toggle("notifications.enabled", "Notifications"),
        choice(
            "notifications.condition",
            "Condition",
            vec![
                ("when_unfocused", "When unfocused"),
                ("when_unfocused_or_background_tab", "Unfocused or background tab"),
                ("always", "Always"),
            ],
        ),
        choice(
            "notifications.timeout_mode",
            "Timeout mode",
            vec![("system_default", "System default"), ("custom", "Custom"), ("never", "Never")],
        ),
        stepper(
            "notifications.timeout_secs",
            "Timeout (seconds)",
            NOTIFICATION_TIMEOUT_SECS_SETTINGS_RANGE,
            (1.0, 0),
        ),
    ]
}

fn remote_controls() -> Vec<Control> {
    vec![
        toggle("remote.enabled", "Tailnet remote control"),
        stepper("remote.port", "Tailnet port", REMOTE_PORT_SETTINGS_RANGE, (1.0, 0)),
        toggle("remote.lan.enabled", "LAN remote control"),
        stepper("remote.lan.port", "LAN port", REMOTE_PORT_SETTINGS_RANGE, (1.0, 0)),
        choice(
            "remote.sharing_mode",
            "When another device connects",
            vec![("single_controller", "Take control"), ("free_for_all", "Share")],
        ),
        choice(
            "remote.control_acquisition",
            "A phone taking control",
            vec![("free_claim", "At once"), ("request_and_grant", "Ask this computer")],
        ),
        stepper(
            "remote.participant_limit",
            "Computers per shared window (0 = no limit)",
            REMOTE_PARTICIPANT_LIMIT_SETTINGS_RANGE,
            (1.0, 0),
        ),
    ]
}

/// The quiet second line under a control's label: what its current `value`
/// does. Only controls whose label cannot say it carry one, and each fits
/// the label column on one line.
#[must_use]
pub fn control_description(key: &str, value: &str) -> Option<&'static str> {
    Some(match (key, value) {
        ("remote.sharing_mode", "single_controller") => {
            "One device types: a computer takes the window, a phone a session."
        }
        ("remote.sharing_mode", "free_for_all") => "Every device types alongside this computer.",
        ("remote.control_acquisition", "free_claim") => "A phone that asks gets control.",
        ("remote.control_acquisition", "request_and_grant") => {
            "This computer approves each phone's request."
        }
        _ => return None,
    })
}

/// Why a control does nothing right now, given the value of the setting it
/// depends on, or `None` when it is live or stands alone.
///
/// One table, so the row's dimming, its stated reason and the keyboard
/// traversal filter can never disagree about what is gated.
#[must_use]
pub fn gate(key: &str) -> Option<Gate> {
    Some(match key {
        "notifications.condition" | "notifications.timeout_mode" | "notifications.timeout_secs" => {
            Gate {
                parent: "notifications.enabled",
                closed_by: "false",
                reason: "Notifications are off.",
            }
        }
        "remote.control_acquisition" => Gate {
            parent: "remote.sharing_mode",
            closed_by: "free_for_all",
            reason: "Nothing is taken while devices share.",
        },
        _ => return None,
    })
}

/// A dependency that makes a control inert: while `parent` holds `closed_by`
/// the control is dimmed, read-only and explained by `reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gate {
    pub parent: &'static str,
    /// The parent's value, as text, under which the control is inert.
    pub closed_by: &'static str,
    pub reason: &'static str,
}

#[cfg(test)]
mod tests {
    use super::{ControlKind, SettingsPage, control_description, gate, page_controls};

    // @lat: [[test#GPUI Settings Window#Sharing choices say what each does]]
    #[test]
    fn remote_sharing_choices_are_named_and_described_for_every_value() {
        let controls = page_controls(SettingsPage::Remote);
        let options = |key: &str| {
            let control = controls.iter().find(|control| control.key == key).expect(key);
            let ControlKind::Choice(options) = &control.kind else { panic!("{key} is a choice") };
            (control.label.clone(), options.clone())
        };
        let (label, modes) = options("remote.sharing_mode");
        assert_eq!(label, "When another device connects");
        // Exactly two ways for a device to type, and no third.
        assert_eq!(modes, [("single_controller", "Take control"), ("free_for_all", "Share")]);
        let (_, acquisition) = options("remote.control_acquisition");
        for (key, values) in
            [("remote.sharing_mode", modes), ("remote.control_acquisition", acquisition)]
        {
            for (value, _) in values {
                // Each stays on one line of the label column.
                let text = control_description(key, value).expect(value);
                assert!(text.len() <= 66, "{text}");
            }
        }
        assert_eq!(control_description("remote.port", "46061"), None);
        // Nothing is taken while devices share, so how it is taken is moot.
        let closed = gate("remote.control_acquisition").expect("gated");
        assert_eq!((closed.parent, closed.closed_by), ("remote.sharing_mode", "free_for_all"));
        assert_eq!(gate("remote.sharing_mode"), None);
    }

    #[test]
    fn prompt_bar_override_labels_name_the_edited_parts() {
        let labels = page_controls(SettingsPage::Colors)
            .into_iter()
            .filter(|control| control.key.starts_with("appearance.prompt_bar_"))
            .map(|control| control.label)
            .collect::<Vec<_>>();

        assert_eq!(labels, ["First Row", "Second Row", "Text", "First Icon", "Latest Icon"]);
    }

    #[test]
    fn terminal_page_exposes_focus_follows_mouse_toggle() {
        let control = page_controls(SettingsPage::Terminal)
            .into_iter()
            .find(|control| control.key == "terminal.focus_follows_mouse")
            .expect("focus-follows-mouse control");

        assert_eq!(control.label, "Focus follows mouse");
        assert!(matches!(control.kind, ControlKind::Toggle));
    }

    // @lat: [[test#GPUI Settings Window#Retired tab width stays retired]]
    #[test]
    fn appearance_page_does_not_expose_tab_width() {
        assert!(
            page_controls(SettingsPage::Appearance)
                .iter()
                .all(|control| control.key != "appearance.tab_width")
        );
    }

    #[test]
    fn updates_page_uses_an_embedded_release_viewer_without_channel_or_list_button() {
        let keys = page_controls(SettingsPage::Updates)
            .into_iter()
            .map(|control| control.key)
            .collect::<Vec<_>>();

        assert_eq!(
            keys,
            ["update.enabled", "update.check_interval_hours", "action.check_for_updates"]
        );
    }

    #[test]
    fn agent_api_page_exposes_every_capability_policy() {
        let controls = page_controls(SettingsPage::AgentApi);
        let expected = [
            "agent_api.read_metadata",
            "agent_api.read_content",
            "agent_api.dispatch_action",
            "agent_api.dispatch_destructive_action",
            "agent_api.write_input",
        ];

        assert_eq!(
            controls.iter().map(|control| control.key.as_str()).collect::<Vec<_>>(),
            expected
        );
        for control in controls {
            assert!(matches!(
                control.kind,
                ControlKind::Choice(ref options)
                    if options == &vec![
                        ("deny", "Deny"),
                        ("prompt", "Prompt"),
                        ("allow", "Allow"),
                    ]
            ));
        }
    }
}
