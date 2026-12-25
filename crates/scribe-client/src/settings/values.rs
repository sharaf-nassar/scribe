//! Current-value reader for the GPUI settings window.
//!
//! The window renders each [`crate::settings::model::Control`] against the live
//! [`scribe_common::config::ScribeConfig`] and, for the interactive kinds,
//! needs the current value to compute the toggled/cycled/stepped next value it
//! hands to [`crate::settings::apply::apply_settings_change`]. This module is
//! the read side of that round-trip: it maps a UI control key back to its
//! current config value as a [`serde_json::Value`], the same shape the apply
//! path consumes. Fixed keys are read through the table in [`super::fields`],
//! beside their writers; the computed key families are read here. Keys the
//! reader does not recognise yield [`serde_json::Value::Null`] so the window
//! can fall back to a neutral render.

use scribe_common::config::ScribeConfig;
use serde_json::{Value, json};

/// Read the current value of a control `key` from `config`.
///
/// Booleans come back as [`Value::Bool`], numeric steppers as [`Value::Number`],
/// and choice/color/text controls as [`Value::String`]. Enum fields are routed
/// through `serde_json::to_value` so the returned token matches exactly what the
/// apply path accepts. Unknown keys return [`Value::Null`].
#[must_use]
pub fn current_value(config: &ScribeConfig, key: &str) -> Value {
    if let Some(field) = super::fields::field(key) {
        return field.read(config);
    }
    theme_color_value(config, key)
        .or_else(|| ai_value(config, key))
        .or_else(|| badge_color_value(config, key))
        .unwrap_or(Value::Null)
}

fn enum_str<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

fn theme_color_value(config: &ScribeConfig, key: &str) -> Option<Value> {
    if !key.starts_with("theme.") {
        return None;
    }
    let resolved;
    let (foreground, background, cursor, cursor_accent, selection, selection_foreground, colors) =
        if let Some(theme) = config.theme.as_ref() {
            (
                theme.foreground.clone(),
                theme.background.clone(),
                theme.cursor.clone(),
                theme.cursor_accent.clone(),
                theme.selection.clone(),
                theme.selection_foreground.clone(),
                theme.colors.clone(),
            )
        } else {
            resolved = scribe_common::config::resolve_theme(config);
            (
                scribe_common::theme::rgba_to_hex(resolved.foreground),
                scribe_common::theme::rgba_to_hex(resolved.background),
                scribe_common::theme::rgba_to_hex(resolved.cursor),
                scribe_common::theme::rgba_to_hex(resolved.cursor_accent),
                scribe_common::theme::rgba_to_hex(resolved.selection),
                scribe_common::theme::rgba_to_hex(resolved.selection_foreground),
                resolved
                    .ansi_colors
                    .iter()
                    .map(|color| scribe_common::theme::rgba_to_hex(*color))
                    .collect(),
            )
        };
    let v = match key {
        "theme.foreground" => foreground,
        "theme.background" => background,
        "theme.cursor" => cursor,
        "theme.cursor_text" => cursor_accent,
        "theme.selection" => selection,
        "theme.selection_text" => selection_foreground,
        _ => {
            if let Some(idx) = key.strip_prefix("theme.ansi_normal.").and_then(|s| s.parse().ok()) {
                colors.get::<usize>(idx).cloned().unwrap_or_default()
            } else if let Some(idx) =
                key.strip_prefix("theme.ansi_bright.").and_then(|s| s.parse::<usize>().ok())
            {
                colors.get(idx + 8).cloned().unwrap_or_default()
            } else {
                return Some(Value::Null);
            }
        }
    };
    Some(Value::String(v))
}

fn ai_value(config: &ScribeConfig, key: &str) -> Option<Value> {
    let rest = key.strip_prefix("ai_states.").or_else(|| key.strip_prefix("claude_states."))?;
    let (state, field) = rest.split_once('.')?;
    let states = &config.terminal.ai_session.ai_states;
    let entry = match state {
        "processing" => &states.processing,
        "idle_prompt" | "waiting_for_input" => &states.waiting_for_input,
        "waiting_for_background" => &states.waiting_for_background,
        "permission_prompt" => &states.permission_prompt,
        "error" => &states.error,
        _ => return Some(Value::Null),
    };
    let v = match field {
        "tab_indicator" => Value::Bool(entry.tab_indicator),
        "pane_border" => Value::Bool(entry.pane_border),
        "color" => enum_str(&entry.color),
        "pulse_ms" => json!(entry.pulse_ms),
        "timeout_secs" => json!(entry.timeout_secs),
        _ => Value::Null,
    };
    Some(v)
}

fn badge_color_value(config: &ScribeConfig, key: &str) -> Option<Value> {
    let index = key.strip_prefix("workspaces.badge_colors.")?.parse::<usize>().ok()?;
    Some(config.workspaces.badge_colors.get(index).cloned().map_or(Value::Null, Value::String))
}

/// Read the current key-combo list for a keybinding `action`.
///
/// [`scribe_common::config::KeybindingsConfig`] serializes each action under a
/// field whose name is exactly the action string the UI keys on, so the combo
/// list is read by serializing the struct once and indexing it. The apply
/// path's setter writes through the same map, so neither needs a per-action
/// match that could drift from the other.
#[must_use]
pub fn keybinding_combos(config: &ScribeConfig, action: &str) -> Vec<String> {
    let Ok(Value::Object(map)) = serde_json::to_value(&config.keybindings) else {
        return Vec::new();
    };
    match map.get(action) {
        Some(Value::Array(items)) => {
            items.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()
        }
        Some(Value::String(s)) => vec![s.clone()],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::current_value;

    #[test]
    fn reads_dynamic_workspace_badge_colors() {
        let mut config = scribe_common::config::ScribeConfig::default();
        config.workspaces.badge_colors = vec!["#112233".to_owned(), "#abcdef".to_owned()];

        assert_eq!(current_value(&config, "workspaces.badge_colors.1"), "#abcdef");
        assert!(current_value(&config, "workspaces.badge_colors.2").is_null());
        assert!(current_value(&config, "workspaces.badge_colors.nope").is_null());
    }

    #[test]
    fn reads_focus_follows_mouse_value() {
        let mut config = scribe_common::config::ScribeConfig::default();
        assert_eq!(current_value(&config, "terminal.focus_follows_mouse"), false);

        config.terminal.focus.focus_follows_mouse = true;
        assert_eq!(current_value(&config, "terminal.focus_follows_mouse"), true);
    }

    #[test]
    fn reads_agent_api_policy_modes() {
        let mut config = scribe_common::config::ScribeConfig::default();
        config.agent_api.read_metadata = scribe_common::agent::AgentPolicyMode::Allow;
        config.agent_api.read_content = scribe_common::agent::AgentPolicyMode::Prompt;

        assert_eq!(current_value(&config, "agent_api.read_metadata"), "allow");
        assert_eq!(current_value(&config, "agent_api.read_content"), "prompt");
        assert_eq!(current_value(&config, "agent_api.dispatch_action"), "deny");
        assert_eq!(current_value(&config, "agent_api.dispatch_destructive_action"), "deny");
        assert_eq!(current_value(&config, "agent_api.write_input"), "deny");
    }
}
