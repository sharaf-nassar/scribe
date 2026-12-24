//! Config change application logic.
//!
//! Parses a settings change (`{key, value}`) and applies it to the config file
//! on disk. Fixed keys are written through the table in [`super::fields`];
//! this module keeps the computed key families, the structural commands, and
//! the color validation they share.

/// Apply a single settings change from the webview to the config file.
///
/// Parses the JSON change message, loads the current config, applies the
/// change, and writes the updated config back. The file watcher will detect
/// the change and trigger a `ConfigChanged` event.
pub fn apply_settings_change(change_json: &str) -> Result<(), String> {
    let msg: serde_json::Value =
        serde_json::from_str(change_json).map_err(|e| format!("invalid JSON: {e}"))?;

    let key = msg
        .get("key")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| String::from("missing 'key' field"))?;

    let value = msg.get("value").ok_or_else(|| String::from("missing 'value' field"))?;

    let mut config =
        scribe_common::config::load_config().map_err(|e| format!("failed to load config: {e}"))?;

    apply_config_key(&mut config, key, value)?;

    scribe_common::config::save_config(&config).map_err(|e| format!("failed to save config: {e}"))
}

/// Apply a single dotted key + value to the config struct.
///
/// A fixed key is one lookup in [`super::fields`], where its writer sits beside
/// the reader the window renders from. What remains here are the keys that
/// cannot be table rows: the computed families and the structural commands.
pub(crate) fn apply_config_key(
    config: &mut scribe_common::config::ScribeConfig,
    key: &str,
    value: &serde_json::Value,
) -> Result<(), String> {
    if let Some(field) = super::fields::field(key) {
        return field.write(config, value);
    }
    match key {
        "terminal.smart_selection" | "terminal.smart_selection.reset" => {
            apply_terminal_smart_selection_key(config, key, value)
        }
        key if key.starts_with("ai_states.") || key.starts_with("claude_states.") => {
            apply_ai_state_key(&mut config.terminal.ai_session.ai_states, key, value)
        }
        key if key.starts_with("keybindings.") => {
            apply_keybindings_key(&mut config.keybindings, key, value)
        }
        key if key.starts_with("workspaces.") => apply_workspace_key(config, key, value),
        key if key.starts_with("theme.") => apply_theme_color_key(config, key, value),
        // Loud rather than silent: an Ok here would save the config unchanged
        // and let the window report an edit that did nothing as saved.
        _ => Err(format!("unhandled settings key: {key}")),
    }
}

fn parse_number<T>(value: &serde_json::Value, field: &str) -> Result<T, String>
where
    T: serde::de::DeserializeOwned,
{
    serde_json::from_value(value.clone()).map_err(|_| format!("{field} must be a number"))
}

/// Store a preset token. The picker's tokens use underscores where the theme
/// names use hyphens, and leaving `custom` drops the inline theme.
pub(super) fn apply_theme_preset_key(
    config: &mut scribe_common::config::ScribeConfig,
    value: &serde_json::Value,
) -> Result<(), String> {
    let preset = value.as_str().ok_or("theme preset must be a string")?;
    // Convert preset name: "minimal_dark" -> "minimal-dark"
    config.appearance.theme = preset.replace('_', "-");
    if preset != "custom" {
        config.theme = None;
    }
    Ok(())
}

fn apply_terminal_smart_selection_key(
    config: &mut scribe_common::config::ScribeConfig,
    key: &str,
    value: &serde_json::Value,
) -> Result<(), String> {
    match key {
        "terminal.smart_selection" => {
            let smart_selection: scribe_common::config::SmartSelectionConfig =
                serde_json::from_value(value.clone())
                    .map_err(|e| format!("invalid smart_selection payload: {e}"))?;
            validate_smart_selection_config(&smart_selection)?;
            config.terminal.smart_selection = smart_selection;
        }
        "terminal.smart_selection.reset" => {
            config.terminal.smart_selection =
                scribe_common::config::SmartSelectionConfig::default();
        }
        _ => return Err(format!("unhandled terminal smart selection key: {key}")),
    }

    Ok(())
}

fn validate_smart_selection_config(
    config: &scribe_common::config::SmartSelectionConfig,
) -> Result<(), String> {
    for (idx, rule) in config.rules.iter().enumerate() {
        if !rule.enabled {
            continue;
        }
        if rule.regex.trim().is_empty() {
            return Err(format!("smart selection rule {} has an empty regex", idx + 1));
        }
        regex::Regex::new(&rule.regex)
            .map_err(|e| format!("smart selection rule {} regex is invalid: {e}", idx + 1))?;
    }
    Ok(())
}

fn apply_keybindings_key(
    kb: &mut scribe_common::config::KeybindingsConfig,
    key: &str,
    value: &serde_json::Value,
) -> Result<(), String> {
    let action =
        key.strip_prefix("keybindings.").ok_or_else(|| format!("invalid keybinding key: {key}"))?;
    let combos = match value {
        serde_json::Value::String(s) => vec![s.clone()],
        serde_json::Value::Array(arr) => {
            arr.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()
        }
        _ => return Err(String::from("keybinding value must be a string or array")),
    };
    apply_keybinding_field(kb, action, combos);
    Ok(())
}

fn apply_workspace_key(
    config: &mut scribe_common::config::ScribeConfig,
    key: &str,
    value: &serde_json::Value,
) -> Result<(), String> {
    match key {
        "workspaces.add_root" => {
            let root = workspace_root_from_value(value)?;
            if !config.workspaces.roots.iter().any(|existing| existing == &root) {
                config.workspaces.roots.push(root);
            }
        }
        "workspaces.remove_root" => {
            let path = value.as_str().ok_or("remove_root value must be a string")?;
            config.workspaces.roots.retain(|r| r != path);
        }
        "workspaces.reset_badge_colors" => {
            config.workspaces.badge_colors =
                scribe_common::config::WorkspacesConfig::default().badge_colors;
        }
        key if key.starts_with("workspaces.badge_colors.") => {
            let index_str =
                key.strip_prefix("workspaces.badge_colors.").ok_or("invalid badge color key")?;
            let index: usize =
                index_str.parse().map_err(|_| String::from("invalid badge color index"))?;
            let color = canonical_color_value(key, value)?;
            let slot = config
                .workspaces
                .badge_colors
                .get_mut(index)
                .ok_or_else(|| format!("badge color index {index} is out of range"))?;
            color.clone_into(slot);
        }
        _ => return Err(format!("unhandled workspace key: {key}")),
    }

    Ok(())
}

pub(crate) fn workspace_root_from_value(value: &serde_json::Value) -> Result<String, String> {
    let root = value.as_str().ok_or("add_root value must be a string")?.trim();
    if root.is_empty() {
        return Err(String::from("Workspace root must not be empty"));
    }
    if !root.starts_with("~/") && !std::path::Path::new(root).is_absolute() {
        return Err(String::from("Workspace root must be absolute or start with ~/"));
    }
    Ok(root.to_owned())
}

/// Apply an `ai_states.<state>.<field>` settings change.
fn apply_ai_state_key(
    states: &mut scribe_common::config::AiStateStylesConfig,
    key: &str,
    value: &serde_json::Value,
) -> Result<(), String> {
    // Key format: "ai_states.<state>.<field>". The legacy
    // "claude_states." prefix remains accepted for old settings surfaces.
    let rest = key
        .strip_prefix("ai_states.")
        .or_else(|| key.strip_prefix("claude_states."))
        .ok_or_else(|| format!("invalid AI state key: {key}"))?;
    let (state_name, field) =
        rest.split_once('.').ok_or_else(|| format!("invalid AI state key: {key}"))?;

    let entry = match state_name {
        "processing" => &mut states.processing,
        "idle_prompt" | "waiting_for_input" => &mut states.waiting_for_input,
        "waiting_for_background" => &mut states.waiting_for_background,
        "permission_prompt" => &mut states.permission_prompt,
        "error" => &mut states.error,
        _ => return Err(format!("unknown AI state: {state_name}")),
    };

    match field {
        "tab_indicator" => {
            entry.tab_indicator = value.as_bool().ok_or("tab_indicator must be a boolean")?;
        }
        "pane_border" => {
            entry.pane_border = value.as_bool().ok_or("pane_border must be a boolean")?;
        }
        "color" => {
            let color = canonical_color_value(key, value)?;
            entry.color = serde_json::from_value(serde_json::Value::String(color))
                .map_err(|e| format!("invalid color: {e}"))?;
        }
        "pulse_ms" => {
            let v: u32 = parse_number(value, "pulse_ms")?;
            entry.pulse_ms = v;
        }
        "timeout_secs" => {
            let v: f32 = parse_number(value, "timeout_secs")?;
            entry.timeout_secs = v.max(0.0);
        }
        _ => return Err(format!("unknown claude state field: {field}")),
    }

    Ok(())
}

/// Route a keybinding action name + combo list to the correct config field.
fn apply_keybinding_field(
    kb: &mut scribe_common::config::KeybindingsConfig,
    action: &str,
    combos: Vec<String>,
) {
    use scribe_common::config::KeyComboList;
    let list = KeyComboList::from_vec(combos);
    if apply_keybinding_split_and_focus_actions(kb, action, &list) {
        return;
    }
    if apply_keybinding_workspace_actions(kb, action, &list) {
        return;
    }
    if apply_keybinding_tab_actions(kb, action, &list) {
        return;
    }
    if apply_keybinding_editing_actions(kb, action, &list) {
        return;
    }
    tracing::warn!(action, "unhandled keybinding action");
}

fn apply_keybinding_split_and_focus_actions(
    kb: &mut scribe_common::config::KeybindingsConfig,
    action: &str,
    list: &scribe_common::config::KeyComboList,
) -> bool {
    match action {
        "split_vertical" => kb.split_vertical = list.clone(),
        "split_horizontal" => kb.split_horizontal = list.clone(),
        "close_pane" => kb.close_pane = list.clone(),
        "cycle_pane" => kb.cycle_pane = list.clone(),
        "focus_left" => kb.focus_left = list.clone(),
        "focus_right" => kb.focus_right = list.clone(),
        "focus_up" => kb.focus_up = list.clone(),
        "focus_down" => kb.focus_down = list.clone(),
        "equalize" => kb.equalize = list.clone(),
        "workspace_split_vertical" => kb.workspace_split_vertical = list.clone(),
        "workspace_split_horizontal" => kb.workspace_split_horizontal = list.clone(),
        _ => return false,
    }
    true
}

fn apply_keybinding_workspace_actions(
    kb: &mut scribe_common::config::KeybindingsConfig,
    action: &str,
    list: &scribe_common::config::KeyComboList,
) -> bool {
    match action {
        "workspace_focus_left" => kb.workspace_focus_left = list.clone(),
        "workspace_focus_right" => kb.workspace_focus_right = list.clone(),
        "workspace_focus_up" => kb.workspace_focus_up = list.clone(),
        "workspace_focus_down" => kb.workspace_focus_down = list.clone(),
        _ => return false,
    }
    true
}

fn apply_keybinding_tab_actions(
    kb: &mut scribe_common::config::KeybindingsConfig,
    action: &str,
    list: &scribe_common::config::KeyComboList,
) -> bool {
    match action {
        "new_tab" => kb.new_tab = list.clone(),
        "new_claude_tab" => kb.new_claude_tab = list.clone(),
        "new_claude_resume_tab" => kb.new_claude_resume_tab = list.clone(),
        "new_codex_tab" => kb.new_codex_tab = list.clone(),
        "new_codex_resume_tab" => kb.new_codex_resume_tab = list.clone(),
        "new_pi_tab" => kb.new_pi_tab = list.clone(),
        "close_tab" => kb.close_tab = list.clone(),
        "next_tab" => kb.next_tab = list.clone(),
        "prev_tab" => kb.prev_tab = list.clone(),
        "select_tab_1" => kb.select_tab_1 = list.clone(),
        "select_tab_2" => kb.select_tab_2 = list.clone(),
        "select_tab_3" => kb.select_tab_3 = list.clone(),
        "select_tab_4" => kb.select_tab_4 = list.clone(),
        "select_tab_5" => kb.select_tab_5 = list.clone(),
        "select_tab_6" => kb.select_tab_6 = list.clone(),
        "select_tab_7" => kb.select_tab_7 = list.clone(),
        "select_tab_8" => kb.select_tab_8 = list.clone(),
        "select_tab_9" => kb.select_tab_9 = list.clone(),
        _ => return false,
    }
    true
}

fn apply_keybinding_editing_actions(
    kb: &mut scribe_common::config::KeybindingsConfig,
    action: &str,
    list: &scribe_common::config::KeyComboList,
) -> bool {
    match action {
        "copy" => kb.copy = list.clone(),
        "paste" => kb.paste = list.clone(),
        "scroll_up" => kb.scroll_up = list.clone(),
        "scroll_down" => kb.scroll_down = list.clone(),
        "scroll_top" => kb.scroll_top = list.clone(),
        "scroll_bottom" => kb.scroll_bottom = list.clone(),
        "find" => kb.find = list.clone(),
        "jump_to_failure" => kb.jump_to_failure = list.clone(),
        "prompt_jump_up" => kb.prompt_jump_up = list.clone(),
        "prompt_jump_down" => kb.prompt_jump_down = list.clone(),
        "zoom_in" => kb.zoom_in = list.clone(),
        "zoom_out" => kb.zoom_out = list.clone(),
        "zoom_reset" => kb.zoom_reset = list.clone(),
        "command_palette" => kb.command_palette = list.clone(),
        "settings" => kb.settings = list.clone(),
        "new_window" => kb.new_window = list.clone(),
        "word_left" => kb.word_left = list.clone(),
        "word_right" => kb.word_right = list.clone(),
        "delete_word_backward" => kb.delete_word_backward = list.clone(),
        "delete_word_backward_ctrl" => kb.delete_word_backward_ctrl = list.clone(),
        "delete_word_forward" => kb.delete_word_forward = list.clone(),
        "line_start" => kb.line_start = list.clone(),
        "line_end" => kb.line_end = list.clone(),
        _ => return false,
    }
    true
}

/// Apply an optional hex color override: empty string clears it to `None`.
pub(super) fn apply_optional_hex_color(
    value: &serde_json::Value,
    field: &mut Option<String>,
    key: &str,
) -> Result<(), String> {
    let color = canonical_color_value(key, value)?;
    if color.is_empty() {
        *field = None;
    } else {
        *field = Some(color);
    }
    Ok(())
}

/// Validate and canonicalize every editable color family before config mutation.
pub(crate) fn canonical_color_value(
    key: &str,
    value: &serde_json::Value,
) -> Result<String, String> {
    let raw = value.as_str().ok_or_else(|| format!("{key} must be a string"))?;
    if key.starts_with("appearance.") && raw.is_empty() {
        return Ok(String::new());
    }
    if (key.starts_with("ai_states.") || key.starts_with("claude_states."))
        && key.strip_suffix(".color").is_some()
    {
        let color: scribe_common::config::AiColor =
            serde_json::from_value(serde_json::Value::String(raw.to_owned()))
                .map_err(|_| format!("{key} must be #rrggbb or ansi:0–15"))?;
        return serde_json::to_value(color)
            .ok()
            .and_then(|stored| stored.as_str().map(str::to_owned))
            .ok_or_else(|| format!("failed to canonicalize {key}"));
    }
    if !key.starts_with("theme.")
        && !key.starts_with("appearance.")
        && !key.starts_with("workspaces.badge_colors.")
    {
        return Err(format!("unsupported color key: {key}"));
    }
    let rgba = scribe_common::theme::hex_to_rgba(raw)
        .map_err(|_| format!("{key} must be six hex digits, with an optional #"))?;
    Ok(scribe_common::theme::rgba_to_hex(rgba))
}

/// Apply a `theme.<field>` color key to the config's inline theme.
fn apply_theme_color_key(
    config: &mut scribe_common::config::ScribeConfig,
    key: &str,
    value: &serde_json::Value,
) -> Result<(), String> {
    let color = canonical_color_value(key, value)?;

    let mut theme =
        config.theme.clone().unwrap_or_else(|| seed_theme_config(&config.appearance.theme));
    let tc = &mut theme;

    match key {
        "theme.foreground" => color.clone_into(&mut tc.foreground),
        "theme.background" => color.clone_into(&mut tc.background),
        "theme.cursor" => color.clone_into(&mut tc.cursor),
        "theme.cursor_text" => color.clone_into(&mut tc.cursor_accent),
        "theme.selection" => color.clone_into(&mut tc.selection),
        "theme.selection_text" => color.clone_into(&mut tc.selection_foreground),
        key if key.starts_with("theme.ansi_normal.") => {
            let idx_str = key.get("theme.ansi_normal.".len()..).ok_or("invalid ansi_normal key")?;
            let idx: usize =
                idx_str.parse().map_err(|_| String::from("invalid ansi_normal index"))?;
            if idx > 7 {
                return Err(format!("ansi_normal index {idx} out of range 0-7"));
            }
            let slot = tc
                .colors
                .get_mut(idx)
                .ok_or_else(|| format!("ansi_normal index {idx} out of range"))?;
            color.clone_into(slot);
        }
        key if key.starts_with("theme.ansi_bright.") => {
            let idx_str = key.get("theme.ansi_bright.".len()..).ok_or("invalid ansi_bright key")?;
            let idx: usize =
                idx_str.parse().map_err(|_| String::from("invalid ansi_bright index"))?;
            if idx > 7 {
                return Err(format!("ansi_bright index {idx} out of range 0-7"));
            }
            let slot = tc
                .colors
                .get_mut(idx + 8)
                .ok_or_else(|| format!("ansi_bright index {idx} out of range"))?;
            color.clone_into(slot);
        }
        _ => return Err(format!("unhandled theme color key: {key}")),
    }

    config.theme = Some(theme);
    config.appearance.theme = String::from("custom");
    Ok(())
}

/// Build a `ThemeConfig` seeded from the named preset, converted to hex strings.
fn seed_theme_config(preset_name: &str) -> scribe_common::config::ThemeConfig {
    use scribe_common::theme::{minimal_dark, resolve_preset, rgba_to_hex};

    let theme = resolve_preset(preset_name).unwrap_or_else(minimal_dark);

    let colors = theme.ansi_colors.iter().map(|c| rgba_to_hex(*c)).collect();

    scribe_common::config::ThemeConfig {
        name: String::from("custom"),
        foreground: rgba_to_hex(theme.foreground),
        background: rgba_to_hex(theme.background),
        cursor: rgba_to_hex(theme.cursor),
        cursor_accent: rgba_to_hex(theme.cursor_accent),
        selection: rgba_to_hex(theme.selection),
        selection_foreground: rgba_to_hex(theme.selection_foreground),
        colors,
    }
}

#[cfg(test)]
mod tests {
    use super::{apply_config_key, canonical_color_value, workspace_root_from_value};

    #[test]
    fn rejects_a_key_no_applier_routes() {
        let mut config = scribe_common::config::ScribeConfig::default();

        let error =
            apply_config_key(&mut config, "nonexistent.key", &serde_json::Value::Bool(true))
                .expect_err("an unrouted key must not report success");
        assert_eq!(error, "unhandled settings key: nonexistent.key");

        // An exact-match route does not cover its siblings.
        assert!(
            apply_config_key(&mut config, "github_ci.unknown", &serde_json::Value::Bool(true))
                .is_err()
        );
    }

    #[test]
    fn applies_codex_integration_toggle() {
        let mut config = scribe_common::config::ScribeConfig::default();

        apply_config_key(
            &mut config,
            "terminal.codex_code_integration",
            &serde_json::Value::Bool(false),
        )
        .expect("codex toggle should apply");

        assert!(!config.terminal.ai_integration.codex_code.enabled());
    }

    #[test]
    fn applies_focus_follows_mouse_toggle() {
        let mut config = scribe_common::config::ScribeConfig::default();

        apply_config_key(
            &mut config,
            "terminal.focus_follows_mouse",
            &serde_json::Value::Bool(true),
        )
        .expect("focus-follows-mouse toggle should apply");

        assert!(config.terminal.focus.focus_follows_mouse);
    }

    #[test]
    fn agent_api_modes_round_trip_through_toml() {
        let mut config = scribe_common::config::ScribeConfig::default();
        for (key, mode) in [
            ("agent_api.read_metadata", "allow"),
            ("agent_api.read_content", "prompt"),
            ("agent_api.dispatch_action", "deny"),
            ("agent_api.dispatch_destructive_action", "allow"),
            ("agent_api.write_input", "prompt"),
        ] {
            apply_config_key(&mut config, key, &serde_json::json!(mode))
                .expect("agent API policy should apply");
        }

        let written = toml::to_string_pretty(&config).expect("agent API config serializes");
        let parsed: scribe_common::config::ScribeConfig =
            toml::from_str(&written).expect("agent API config parses");
        assert_eq!(parsed.agent_api, config.agent_api);
    }

    #[test]
    fn adds_workspace_root_path() {
        let mut config = scribe_common::config::ScribeConfig::default();

        apply_config_key(
            &mut config,
            "workspaces.add_root",
            &serde_json::Value::String(String::from("/home/user/work")),
        )
        .expect("workspace root should apply");

        assert_eq!(config.workspaces.roots, vec![String::from("/home/user/work")]);
    }

    #[test]
    fn validates_workspace_root_paths() {
        assert_eq!(
            workspace_root_from_value(&serde_json::Value::String(String::from("  /srv/work  "))),
            Ok(String::from("/srv/work"))
        );
        assert_eq!(
            workspace_root_from_value(&serde_json::Value::String(String::from("~/work"))),
            Ok(String::from("~/work"))
        );
        assert_eq!(
            workspace_root_from_value(&serde_json::Value::String(String::from("  "))),
            Err(String::from("Workspace root must not be empty"))
        );
        for invalid in ["~", "relative/path"] {
            assert_eq!(
                workspace_root_from_value(&serde_json::Value::String(invalid.to_owned())),
                Err(String::from("Workspace root must be absolute or start with ~/"))
            );
        }
    }

    #[test]
    fn validates_and_canonicalizes_color_families() {
        assert_eq!(
            canonical_color_value("workspaces.badge_colors.0", &serde_json::json!("A1b2C3")),
            Ok("#a1b2c3".to_owned())
        );
        assert_eq!(
            canonical_color_value("appearance.focus_border_color", &serde_json::json!("")),
            Ok(String::new())
        );
        assert_eq!(
            canonical_color_value("ai_states.processing.color", &serde_json::json!("ansi:03")),
            Ok("ansi:3".to_owned())
        );
        assert!(
            canonical_color_value("workspaces.badge_colors.0", &serde_json::json!("#12345"))
                .is_err()
        );
    }

    #[test]
    fn rejects_missing_workspace_color_without_mutating_config() {
        let mut config = scribe_common::config::ScribeConfig::default();
        let before = config.workspaces.badge_colors.clone();

        assert!(
            apply_config_key(
                &mut config,
                "workspaces.badge_colors.999",
                &serde_json::json!("#112233"),
            )
            .is_err()
        );
        assert_eq!(config.workspaces.badge_colors, before);
    }

    #[test]
    fn theme_color_edit_selects_custom_theme() {
        let mut config = scribe_common::config::ScribeConfig::default();

        apply_config_key(&mut config, "theme.foreground", &serde_json::json!("ABCDEF"))
            .expect("theme color should apply");

        assert_eq!(config.appearance.theme, "custom");
        assert_eq!(config.theme.expect("inline theme").foreground, "#abcdef");
    }

    // @lat: [[test#GPUI Settings Window#Prompt bar color overrides#Reset omits optional TOML keys]]
    #[test]
    fn resetting_prompt_bar_colors_omits_their_toml_keys() {
        let mut config = scribe_common::config::ScribeConfig::default();
        let keys = [
            "appearance.prompt_bar_first_row_bg",
            "appearance.prompt_bar_second_row_bg",
            "appearance.prompt_bar_text",
            "appearance.prompt_bar_icon_first",
            "appearance.prompt_bar_icon_latest",
        ];

        for key in keys {
            apply_config_key(&mut config, key, &serde_json::json!("#123456"))
                .expect("override should apply");
            apply_config_key(&mut config, key, &serde_json::json!(""))
                .expect("empty reset should apply");
        }

        let written = toml::to_string_pretty(&config).expect("reset config serializes");
        for key in keys {
            let field = key.strip_prefix("appearance.").expect("appearance key");
            assert!(!written.contains(field), "reset left {field} in TOML: {written}");
        }
    }
}
