//! One table for every fixed settings key: how the window reads the key's
//! current value, and how an edit writes it.
//!
//! A setting used to be spelled in a getter match in [`super::values`], in a
//! prefix router and again in a leaf match in [`super::apply`], on top of the
//! control row in [`super::model`]. Nothing tied the copies together, so a
//! read arm and a write arm could name different fields. Here a key is typed
//! once, with its reader and its writer side by side, and both
//! [`super::values::current_value`] and [`super::apply::apply_config_key`] are
//! a lookup in [`FIELDS`].
//!
//! What is not in the table is what cannot be: the four key families whose
//! members are computed (`theme.<color>`, `ai_states.<state>.<field>`,
//! `workspaces.badge_colors.<n>`, `keybindings.<action>`) and the structural
//! commands (`workspaces.add_root`, `terminal.smart_selection`, and so on).
//! Those stay as functions in the two modules above.
//!
//! Values travel as [`serde_json::Value`], the shape the window's controls
//! produce: booleans for toggles, numbers for steppers, strings for choices,
//! colors and text. Enums go through their serde tokens in both directions, so
//! the token a choice control offers is by construction the token accepted.

use scribe_common::config::{
    AiIntegrationToggle, CLIPBOARD_MAX_WRITE_BYTES_BOUND, FOCUS_BORDER_WIDTH_BOUND,
    FONT_SIZE_BOUND, FONT_WEIGHT_BOUND, INDICATOR_HEIGHT_BOUND, LINE_PADDING_BOUND,
    NOTIFICATION_TIMEOUT_SECS_SETTINGS_RANGE, OPACITY_BOUND, PROMPT_BAR_FONT_SIZE_BOUND,
    REMOTE_PARTICIPANT_LIMIT_SETTINGS_RANGE, REMOTE_PORT_SETTINGS_RANGE, SCROLLBACK_LINES_BOUND,
    SCROLLBAR_WIDTH_BOUND, STATUS_BAR_HEIGHT_BOUND, ScribeConfig, TAB_BAR_PADDING_BOUND,
    TAB_HEIGHT_BOUND, UPDATE_CHECK_INTERVAL_HOURS_SETTINGS_RANGE,
};
use serde_json::{Value, json};

use super::apply::{apply_optional_hex_color, apply_theme_preset_key};

/// A fixed settings key with its reader and its writer.
pub(super) struct Field {
    key: &'static str,
    read: fn(&ScribeConfig) -> Value,
    write: fn(&mut ScribeConfig, &Value) -> Result<(), String>,
}

impl Field {
    /// The key's current value, in the shape its control renders.
    pub(super) fn read(&self, config: &ScribeConfig) -> Value {
        (self.read)(config)
    }

    /// Store `value` under the key, or say why it cannot be stored.
    pub(super) fn write(&self, config: &mut ScribeConfig, value: &Value) -> Result<(), String> {
        (self.write)(config, value)
    }
}

/// The table entry for `key`, or `None` for a computed key family, a
/// structural command, or a key nothing knows.
pub(super) fn field(key: &str) -> Option<&'static Field> {
    FIELDS.iter().find(|field| field.key == key)
}

fn boolean(value: &Value, key: &str) -> Result<bool, String> {
    value.as_bool().ok_or_else(|| format!("{key} must be a boolean"))
}

fn numeric<T: serde::de::DeserializeOwned>(value: &Value, key: &str) -> Result<T, String> {
    serde_json::from_value(value.clone()).map_err(|_| format!("{key} must be a number"))
}

fn token<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

fn from_token<T: serde::de::DeserializeOwned>(value: &Value, key: &str) -> Result<T, String> {
    let text = value.as_str().ok_or_else(|| format!("{key} must be a string"))?;
    serde_json::from_value(Value::String(text.to_owned()))
        .map_err(|error| format!("invalid {key}: {error}"))
}

fn optional_color(value: Option<&str>) -> Value {
    Value::String(value.unwrap_or("").to_owned())
}

/// A boolean stored as itself.
macro_rules! flag {
    ($key:literal, $($field:tt)+) => {
        Field {
            key: $key,
            read: |config| Value::Bool(config.$($field)+),
            write: |config, value| {
                config.$($field)+ = boolean(value, $key)?;
                Ok(())
            },
        }
    };
}

/// A number held to its shared range on the way in. The range is the same
/// constant the control's stepper is built from.
macro_rules! bounded {
    ($key:literal, $kind:ty, $range:expr, $($field:tt)+) => {
        Field {
            key: $key,
            read: |config| json!(config.$($field)+),
            write: |config, value| {
                config.$($field)+ = $range.clamp(numeric::<$kind>(value, $key)?);
                Ok(())
            },
        }
    };
}

/// An enum, read and written through its serde tokens.
macro_rules! choice {
    ($key:literal, $($field:tt)+) => {
        Field {
            key: $key,
            read: |config| token(&config.$($field)+),
            write: |config, value| {
                config.$($field)+ = from_token(value, $key)?;
                Ok(())
            },
        }
    };
}

/// An optional `#rrggbb` override; the empty string clears it.
macro_rules! tint {
    ($key:literal, $($field:tt)+) => {
        Field {
            key: $key,
            read: |config| optional_color(config.$($field)+.as_deref()),
            write: |config, value| apply_optional_hex_color(value, &mut config.$($field)+, $key),
        }
    };
}

/// An AI integration switch, stored behind its newtype.
macro_rules! integration {
    ($key:literal, $($field:tt)+) => {
        Field {
            key: $key,
            read: |config| Value::Bool(config.$($field)+.enabled()),
            write: |config, value| {
                config.$($field)+ = AiIntegrationToggle::new(boolean(value, $key)?);
                Ok(())
            },
        }
    };
}

/// Every fixed key the settings window reads or writes.
///
/// Every range named here is a constant from [`scribe_common::config`], the
/// same one the control's stepper in [`super::model`] is built from.
static FIELDS: &[Field] = &[
    // ── Appearance ───────────────────────────────────────────────
    Field {
        key: "appearance.font_family",
        read: |config| Value::String(config.appearance.font.clone()),
        write: |config, value| {
            value
                .as_str()
                .ok_or("appearance.font_family must be a string")?
                .clone_into(&mut config.appearance.font);
            Ok(())
        },
    },
    bounded!("appearance.font_size", f32, FONT_SIZE_BOUND, appearance.font_size),
    bounded!("appearance.font_weight", u16, FONT_WEIGHT_BOUND, appearance.font_weight),
    bounded!("appearance.bold_weight", u16, FONT_WEIGHT_BOUND, appearance.font_weight_bold),
    flag!("appearance.ligatures", appearance.ligatures),
    bounded!("appearance.line_padding", u16, LINE_PADDING_BOUND, appearance.line_padding),
    choice!("appearance.cursor_shape", appearance.cursor_shape),
    flag!("appearance.cursor_blink", appearance.cursor_blink),
    bounded!("appearance.opacity", f32, OPACITY_BOUND, appearance.opacity),
    bounded!("appearance.scrollbar_width", f32, SCROLLBAR_WIDTH_BOUND, appearance.scrollbar_width),
    bounded!("appearance.tab_bar_padding", f32, TAB_BAR_PADDING_BOUND, appearance.tab_bar_padding),
    bounded!(
        "appearance.status_bar_height",
        f32,
        STATUS_BAR_HEIGHT_BOUND,
        appearance.status_bar_height
    ),
    bounded!("appearance.tab_height", f32, TAB_HEIGHT_BOUND, appearance.tab_height),
    bounded!(
        "appearance.focus_border_width",
        f32,
        FOCUS_BORDER_WIDTH_BOUND,
        appearance.focus_border_width
    ),
    tint!("appearance.focus_border_color", appearance.focus_border_color),
    tint!("appearance.prompt_bar_first_row_bg", appearance.prompt_bar_first_row_bg),
    tint!("appearance.prompt_bar_second_row_bg", appearance.prompt_bar_second_row_bg),
    // The second row's key before the first row had one of its own. Older
    // settings surfaces wrote it; nothing reads it back.
    Field {
        key: "appearance.prompt_bar_bg",
        read: |_| Value::Null,
        write: |config, value| {
            apply_optional_hex_color(
                value,
                &mut config.appearance.prompt_bar_second_row_bg,
                "appearance.prompt_bar_bg",
            )
        },
    },
    tint!("appearance.prompt_bar_text", appearance.prompt_bar_text),
    tint!("appearance.prompt_bar_icon_first", appearance.prompt_bar_icon_first),
    tint!("appearance.prompt_bar_icon_latest", appearance.prompt_bar_icon_latest),
    // Stored as `appearance.theme`; choosing anything but `custom` also drops
    // the inline theme.
    Field {
        key: "theme.preset",
        read: |config| Value::String(config.appearance.theme.clone()),
        write: apply_theme_preset_key,
    },
    // ── Terminal ─────────────────────────────────────────────────
    bounded!("terminal.scrollback_lines", u32, SCROLLBACK_LINES_BOUND, terminal.scrollback_lines),
    flag!("terminal.copy_on_select", terminal.clipboard.copy_on_select),
    flag!("terminal.claude_copy_cleanup", terminal.clipboard.claude_copy_cleanup),
    flag!("terminal.natural_scroll", terminal.scroll.natural_scroll),
    flag!("terminal.focus_follows_mouse", terminal.focus.focus_follows_mouse),
    flag!("terminal.keyboard_protocol_enhanced", terminal.keyboard_protocol_enhanced),
    flag!("terminal.paste_confirmation", terminal.paste_confirmation),
    // Spec 020: the terminal-image master switch. The server applies it live
    // on `ConfigReloaded`.
    flag!("terminal.images.enabled", terminal.images.enabled),
    flag!("terminal.env_persistence.enabled", terminal.env_persistence.enabled),
    integration!("terminal.claude_code_integration", terminal.ai_integration.claude_code),
    integration!("terminal.codex_code_integration", terminal.ai_integration.codex_code),
    integration!("terminal.pi_integration", terminal.ai_integration.pi),
    flag!("terminal.prompt_bar", terminal.prompt_bar.enabled),
    // Unset, the strip follows the terminal font, so the stepper opens on the
    // size the user is looking at. Moving it pins an explicit size; the strip
    // stops following `appearance.font_size` until the key is deleted.
    Field {
        key: "terminal.prompt_bar_font_size",
        read: |config| {
            json!(config.terminal.prompt_bar.font_size.unwrap_or(config.appearance.font_size))
        },
        write: |config, value| {
            let size = numeric::<f32>(value, "terminal.prompt_bar_font_size")?;
            config.terminal.prompt_bar.font_size = Some(PROMPT_BAR_FONT_SIZE_BOUND.clamp(size));
            Ok(())
        },
    },
    choice!("terminal.prompt_bar_position", terminal.prompt_bar.position),
    flag!("terminal.preserve_ai_scrollback", terminal.ai_session.preserve_ai_scrollback),
    bounded!(
        "terminal.indicator_height",
        f32,
        INDICATOR_HEIGHT_BOUND,
        terminal.ai_session.indicator_height
    ),
    flag!("terminal.status_bar_stats.cpu", terminal.status_bar_stats.usage.compute.cpu),
    flag!("terminal.status_bar_stats.memory", terminal.status_bar_stats.usage.memory),
    flag!("terminal.status_bar_stats.gpu", terminal.status_bar_stats.usage.compute.gpu),
    flag!("terminal.status_bar_stats.network", terminal.status_bar_stats.network),
    // Spec 010: the OSC 52 clipboard policy. The Rust field is
    // `clipboard_policy`; the TOML table is `terminal.clipboard`. The byte cap
    // is held to the same ceiling the config applies when it loads.
    choice!("terminal.clipboard.read_mode", terminal.clipboard_policy.read_mode),
    choice!("terminal.clipboard.write_mode", terminal.clipboard_policy.write_mode),
    bounded!(
        "terminal.clipboard.max_write_bytes",
        u64,
        CLIPBOARD_MAX_WRITE_BYTES_BOUND,
        terminal.clipboard_policy.max_write_bytes
    ),
    flag!("terminal.clipboard.focus_gate_writes", terminal.clipboard_policy.focus_gate_writes),
    // ── Agent API ────────────────────────────────────────────────
    choice!("agent_api.read_metadata", agent_api.read_metadata),
    choice!("agent_api.read_content", agent_api.read_content),
    choice!("agent_api.dispatch_action", agent_api.dispatch_action),
    choice!("agent_api.dispatch_destructive_action", agent_api.dispatch_destructive_action),
    choice!("agent_api.write_input", agent_api.write_input),
    // ── GitHub CI, updates, notifications ────────────────────────
    flag!("github_ci.enabled", github_ci.enabled),
    flag!("update.enabled", update.enabled),
    // Shown in hours, stored in seconds.
    Field {
        key: "update.check_interval_hours",
        read: |config| json!(config.update.check_interval_secs / 3600),
        write: |config, value| {
            let hours = numeric::<u64>(value, "update.check_interval_hours")?;
            config.update.check_interval_secs =
                UPDATE_CHECK_INTERVAL_HOURS_SETTINGS_RANGE.clamp(hours) * 3600;
            Ok(())
        },
    },
    choice!("update.channel", update.channel),
    flag!("notifications.enabled", notifications.enabled),
    choice!("notifications.condition", notifications.condition),
    choice!("notifications.timeout_mode", notifications.timeout_mode),
    bounded!(
        "notifications.timeout_secs",
        u32,
        NOTIFICATION_TIMEOUT_SECS_SETTINGS_RANGE,
        notifications.timeout_secs
    ),
    // ── Remote ───────────────────────────────────────────────────
    // Feature 013 (tailnet) and 014 (LAN): two separate opt-in listeners. The
    // server applies all of these live on `ConfigReloaded`; it is never
    // restarted for them.
    flag!("remote.enabled", remote.enabled),
    bounded!("remote.port", u16, REMOTE_PORT_SETTINGS_RANGE, remote.port),
    flag!("remote.lan.enabled", remote.lan.enabled),
    bounded!("remote.lan.port", u16, REMOTE_PORT_SETTINGS_RANGE, remote.lan.port),
    // Feature 015: who may type into a shared window, and how a phone takes
    // control while one device types.
    choice!("remote.sharing_mode", remote.sharing_mode),
    choice!("remote.control_acquisition", remote.control_acquisition),
    // Shown as a count where 0 means no limit; stored as `None` for that.
    Field {
        key: "remote.participant_limit",
        read: |config| json!(config.remote.participant_limit.unwrap_or(0)),
        write: |config, value| {
            let limit = REMOTE_PARTICIPANT_LIMIT_SETTINGS_RANGE
                .clamp(numeric::<u32>(value, "remote.participant_limit")?);
            config.remote.participant_limit = (limit != 0).then_some(limit);
            Ok(())
        },
    },
];

#[cfg(test)]
mod tests {
    use super::FIELDS;

    #[test]
    fn every_table_key_is_listed_once() {
        let mut keys: Vec<&str> = FIELDS.iter().map(|field| field.key).collect();
        let listed = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), listed, "a settings key appears twice in the field table");
    }
}
