//! Pins the settings write path against the read path, key by key.
//!
//! The parity checklist re-applies each control's *current* value and asserts
//! only that the apply path does not refuse it. That cannot see a write that
//! lands in the wrong field, or one that reports success and changes nothing.
//! These tests write a value the control does not already hold, read it back
//! through the same reader the window renders from, and check that no other
//! key moved.

use std::collections::BTreeMap;

use scribe_common::config::{MAX_BINDINGS, ScribeConfig};
use serde_json::{Value, json};

use super::apply::apply_config_key;
use super::model::{
    Control, ControlKind, SettingsPage, keybinding_actions, page_controls,
    workspace_badge_color_controls,
};
use super::values::{current_value, keybinding_combos};

/// Every control that holds a config value, on every page, including the
/// Workspaces page's per-entry badge colors.
fn value_controls() -> Vec<Control> {
    let mut controls: Vec<Control> =
        SettingsPage::all().into_iter().flat_map(page_controls).collect();
    controls.extend(workspace_badge_color_controls(
        ScribeConfig::default().workspaces.badge_colors.len(),
    ));
    controls
        .retain(|control| !matches!(control.kind, ControlKind::Action | ControlKind::Keybinding));
    controls
}

fn snapshot(config: &ScribeConfig, controls: &[Control]) -> BTreeMap<String, Value> {
    controls
        .iter()
        .map(|control| (control.key.clone(), current_value(config, &control.key)))
        .collect()
}

/// The JSON a stepper commits: whole numbers as integers, the rest as floats.
fn number(value: f64) -> Value {
    if value.fract() == 0.0 {
        json!(format!("{value:.0}").parse::<i64>().expect("whole number"))
    } else {
        json!(value)
    }
}

/// A value the control can hold that is not the one it holds now.
fn different_value(control: &Control, current: &Value) -> Value {
    match &control.kind {
        ControlKind::Toggle => json!(!current.as_bool().expect("toggle reads a bool")),
        ControlKind::Choice(options) => {
            let other = options
                .iter()
                .map(|(token, _)| *token)
                .find(|token| Some(*token) != current.as_str())
                .unwrap_or_else(|| panic!("{} offers no second option", control.key));
            json!(other)
        }
        ControlKind::Stepper { min, max, step, .. } => {
            let now = current.as_f64().expect("stepper reads a number");
            let next = if now + step <= *max { now + step } else { now - step };
            assert!(next >= *min, "{} has no room to step", control.key);
            number(next)
        }
        ControlKind::Color => json!("#123456"),
        ControlKind::Text => json!("Pinned Value"),
        ControlKind::Action | ControlKind::Keybinding => {
            panic!("{} holds no value", control.key)
        }
    }
}

fn same_value(left: &Value, right: &Value) -> bool {
    match (left.as_f64(), right.as_f64()) {
        // An f32 field widens on the way back out.
        (Some(left), Some(right)) => (left - right).abs() < 1e-4,
        _ => left == right,
    }
}

/// The two places where one key's write is meant to move another key's read.
fn is_coupled(written: &str, other: &str) -> bool {
    // Unset, the prompt bar follows the terminal font size.
    (written == "appearance.font_size" && other == "terminal.prompt_bar_font_size")
        // Editing any theme color selects the custom theme.
        || (written.starts_with("theme.") && other == "theme.preset")
}

// @lat: [[test#GPUI Settings Window#Writes are observable#Every control]]
#[test]
fn every_control_write_is_read_back_and_moves_nothing_else() {
    let controls = value_controls();
    assert!(controls.len() > 80, "expected the full control inventory, got {}", controls.len());
    let base = ScribeConfig::default();
    let before = snapshot(&base, &controls);

    for control in &controls {
        let current = before.get(&control.key).expect("snapshot covers every control");
        assert!(!current.is_null(), "{} must have a readable value", control.key);
        let wanted = different_value(control, current);
        assert!(!same_value(&wanted, current), "{} would be rewritten unchanged", control.key);

        let mut config = base.clone();
        apply_config_key(&mut config, &control.key, &wanted)
            .unwrap_or_else(|error| panic!("{} refused {wanted}: {error}", control.key));

        for (key, was) in &before {
            let now = current_value(&config, key);
            if key == &control.key {
                assert!(same_value(&now, &wanted), "{key}: wrote {wanted}, read {now}");
            } else if !is_coupled(&control.key, key) {
                assert!(
                    same_value(&now, was),
                    "writing {} moved {key}: {was} -> {now}",
                    control.key
                );
            }
        }
    }
}

// @lat: [[test#GPUI Settings Window#Writes are observable#Every keybinding action]]
#[test]
fn every_keybinding_action_round_trips_and_moves_no_other_action() {
    let base = ScribeConfig::default();
    let actions = keybinding_actions();
    assert_eq!(actions.len(), 56, "the keybinding action inventory changed");

    for action in &actions {
        let key = format!("keybindings.{action}");
        let combos = vec!["ctrl+alt+shift+f1".to_owned(), "ctrl+alt+shift+f2".to_owned()];

        let mut config = base.clone();
        apply_config_key(&mut config, &key, &json!(combos)).expect("combo list applies");
        assert_eq!(keybinding_combos(&config, action), combos, "{action}");
        for other in actions.iter().filter(|other| *other != action) {
            assert_eq!(
                keybinding_combos(&config, other),
                keybinding_combos(&base, other),
                "writing {action} moved {other}"
            );
        }

        // The bare-string form is one combo, and an empty list unbinds.
        apply_config_key(&mut config, &key, &json!("ctrl+alt+shift+f3")).expect("string applies");
        assert_eq!(keybinding_combos(&config, action), ["ctrl+alt+shift+f3"], "{action}");
        apply_config_key(&mut config, &key, &json!([])).expect("empty list applies");
        assert!(keybinding_combos(&config, action).is_empty(), "{action}");
    }

    // A list longer than the per-action limit is cut to it.
    let mut config = base.clone();
    let many: Vec<String> =
        (0..MAX_BINDINGS + 3).map(|index| format!("ctrl+alt+{index}")).collect();
    apply_config_key(&mut config, "keybindings.copy", &json!(many)).expect("long list applies");
    assert_eq!(keybinding_combos(&config, "copy"), many.get(..MAX_BINDINGS).expect("prefix"));
    assert!(apply_config_key(&mut config, "keybindings.copy", &json!(7)).is_err());
}

// @lat: [[test#GPUI Settings Window#Writes are observable#Keys without a control]]
#[test]
fn keys_without_a_control_still_write_what_they_name() {
    let mut config = ScribeConfig::default();

    // The update channel has no row but stays writable.
    assert_eq!(current_value(&config, "update.channel"), "stable");
    apply_config_key(&mut config, "update.channel", &json!("beta")).expect("channel applies");
    assert_eq!(current_value(&config, "update.channel"), "beta");

    // Spellings older settings surfaces sent still reach the same fields.
    apply_config_key(&mut config, "appearance.prompt_bar_bg", &json!("#102030"))
        .expect("legacy prompt bar key applies");
    assert_eq!(current_value(&config, "appearance.prompt_bar_second_row_bg"), "#102030");
    apply_config_key(&mut config, "claude_states.processing.tab_indicator", &json!(false))
        .expect("legacy state prefix applies");
    assert_eq!(current_value(&config, "ai_states.processing.tab_indicator"), false);
    assert_eq!(current_value(&config, "claude_states.processing.tab_indicator"), false);
    apply_config_key(&mut config, "ai_states.idle_prompt.pane_border", &json!(false))
        .expect("legacy state name applies");
    assert_eq!(current_value(&config, "ai_states.waiting_for_input.pane_border"), false);

    // Structural workspace commands.
    apply_config_key(&mut config, "workspaces.add_root", &json!("/srv/a")).expect("add");
    apply_config_key(&mut config, "workspaces.add_root", &json!("/srv/a")).expect("add twice");
    apply_config_key(&mut config, "workspaces.add_root", &json!("~/b")).expect("add second");
    assert_eq!(config.workspaces.roots, ["/srv/a", "~/b"]);
    apply_config_key(&mut config, "workspaces.remove_root", &json!("/srv/a")).expect("remove");
    assert_eq!(config.workspaces.roots, ["~/b"]);
    apply_config_key(&mut config, "workspaces.badge_colors.0", &json!("ABCDEF")).expect("badge");
    assert_eq!(current_value(&config, "workspaces.badge_colors.0"), "#abcdef");
    apply_config_key(&mut config, "workspaces.reset_badge_colors", &json!(true)).expect("reset");
    assert_eq!(config.workspaces.badge_colors, ScribeConfig::default().workspaces.badge_colors);

    // Smart Selection is written whole, validated, and resettable.
    let mut rules = config.terminal.smart_selection.clone();
    rules.rules.truncate(1);
    let payload = serde_json::to_value(&rules).expect("smart selection serializes");
    apply_config_key(&mut config, "terminal.smart_selection", &payload).expect("rules apply");
    assert_eq!(config.terminal.smart_selection, rules);
    let mut broken = payload.clone();
    *broken.pointer_mut("/rules/0/regex").expect("first rule has a regex") = json!("(");
    assert!(apply_config_key(&mut config, "terminal.smart_selection", &broken).is_err());
    assert_eq!(config.terminal.smart_selection, rules);
    apply_config_key(&mut config, "terminal.smart_selection.reset", &json!(true)).expect("reset");
    assert_eq!(config.terminal.smart_selection, ScribeConfig::default().terminal.smart_selection);

    // A preset token is stored hyphenated, and leaving `custom` drops the
    // inline theme a color edit created.
    apply_config_key(&mut config, "theme.cursor", &json!("#010203")).expect("theme color");
    assert!(config.theme.is_some());
    apply_config_key(&mut config, "theme.preset", &json!("solarized_dark")).expect("preset");
    assert_eq!(current_value(&config, "theme.preset"), "solarized-dark");
    assert!(config.theme.is_none());
}

// @lat: [[test#GPUI Settings Window#Writes are observable#Out-of-range writes]]
#[test]
fn out_of_range_writes_land_where_this_table_says() {
    let ceiling = scribe_common::config::CLIPBOARD_MAX_WRITE_BYTES_CEILING;
    let cases: [(&str, Value, Value); 25] = [
        ("appearance.scrollbar_width", json!(100), json!(20)),
        ("appearance.scrollbar_width", json!(-4), json!(0)),
        ("appearance.tab_bar_padding", json!(99), json!(20)),
        ("appearance.tab_bar_padding", json!(-3), json!(0)),
        ("appearance.status_bar_height", json!(1), json!(8)),
        ("appearance.status_bar_height", json!(99), json!(48)),
        ("appearance.tab_height", json!(1), json!(16)),
        ("appearance.tab_height", json!(100), json!(60)),
        ("appearance.focus_border_width", json!(0), json!(1)),
        ("appearance.focus_border_width", json!(99), json!(10)),
        ("terminal.prompt_bar_font_size", json!(1), json!(8)),
        ("terminal.prompt_bar_font_size", json!(99), json!(32)),
        ("terminal.indicator_height", json!(0), json!(1)),
        ("terminal.indicator_height", json!(99), json!(10)),
        ("remote.port", json!(80), json!(1024)),
        ("remote.lan.port", json!(80), json!(1024)),
        ("update.check_interval_hours", json!(0), json!(1)),
        ("update.check_interval_hours", json!(1000), json!(168)),
        ("terminal.clipboard.max_write_bytes", json!(ceiling + 1), json!(ceiling)),
        ("ai_states.error.timeout_secs", json!(-5), json!(0)),
        ("appearance.font_size", json!(60), json!(60)),
        ("appearance.font_size", json!(100), json!(72)),
        ("appearance.font_size", json!(2), json!(6)),
        ("appearance.font_weight", json!(5000), json!(900)),
        ("terminal.scrollback_lines", json!(5_000_000), json!(100_000)),
    ];
    for (key, input, expected) in cases {
        let mut config = ScribeConfig::default();
        apply_config_key(&mut config, key, &input)
            .unwrap_or_else(|error| panic!("{key} refused {input}: {error}"));
        let stored = current_value(&config, key);
        assert!(
            same_value(&stored, &expected),
            "{key}: {input} stored as {stored}, not {expected}"
        );
    }
}

// @lat: [[test#GPUI Settings Window#Shared numeric ranges#A stepper and its write path share one range]]
#[test]
fn every_stepper_writes_inside_the_range_it_shows() {
    let steppers: Vec<Control> = value_controls()
        .into_iter()
        .filter(|control| matches!(control.kind, ControlKind::Stepper { .. }))
        .collect();
    assert!(steppers.len() >= 28, "expected every declared stepper, got {}", steppers.len());

    for control in &steppers {
        let ControlKind::Stepper { min, max, step, .. } = control.kind else { continue };
        let key = control.key.as_str();

        // Outside the range a write lands on the nearer end, or is refused
        // outright when the field's type cannot hold the number (a negative
        // count, a port past 65535). It is never stored as given.
        for (outside, end) in [(max + step * 10.0, max), (min - step * 10.0, min)] {
            let mut config = ScribeConfig::default();
            if apply_config_key(&mut config, key, &number(outside)).is_ok() {
                let stored = current_value(&config, key);
                assert!(same_value(&stored, &number(end)), "{key}: {outside} stored as {stored}");
            }
        }
        // And both ends themselves are writable.
        for end in [min, max] {
            let mut config = ScribeConfig::default();
            apply_config_key(&mut config, key, &number(end))
                .unwrap_or_else(|error| panic!("{key} refused its own bound {end}: {error}"));
            let stored = current_value(&config, key);
            assert!(same_value(&stored, &number(end)), "{key}: bound {end} stored as {stored}");
        }
    }
}

// @lat: [[test#GPUI Settings Window#Writes are observable#Refused writes]]
#[test]
fn unknown_and_mistyped_writes_are_refused_and_change_nothing() {
    let untouched = toml::to_string(&ScribeConfig::default()).expect("default serializes");
    let refused: [(&str, Value); 22] = [
        ("appearance.nope", json!(true)),
        ("terminal.nope", json!(true)),
        ("terminal.clipboard.nope", json!(true)),
        ("terminal.status_bar_stats.nope", json!(true)),
        ("agent_api.nope", json!("deny")),
        ("update.nope", json!(true)),
        ("notifications.nope", json!(true)),
        ("remote.nope", json!(true)),
        ("theme.nope", json!("#123456")),
        ("workspaces.nope", json!(true)),
        ("ai_states.nope.color", json!("#123456")),
        ("ai_states.error.nope", json!(true)),
        ("github_ci.nope", json!(true)),
        // The right key with a value of the wrong shape.
        ("appearance.ligatures", json!("yes")),
        ("appearance.font_size", json!("big")),
        ("appearance.cursor_shape", json!("triangle")),
        ("terminal.clipboard.read_mode", json!("sometimes")),
        ("agent_api.write_input", json!("maybe")),
        ("notifications.condition", json!("never")),
        ("update.channel", json!("nightly")),
        ("terminal.prompt_bar_position", json!("left")),
        ("theme.foreground", json!("not a color")),
    ];
    for (key, value) in refused {
        let mut config = ScribeConfig::default();
        assert!(apply_config_key(&mut config, key, &value).is_err(), "{key} accepted {value}");
        assert_eq!(toml::to_string(&config).expect("serializes"), untouched, "{key} wrote anyway");
    }

    // An action the keybindings table does not have is refused by name. It
    // used to be logged and reported as saved.
    let mut config = ScribeConfig::default();
    let error = apply_config_key(&mut config, "keybindings.no_such_action", &json!(["ctrl+alt+x"]))
        .expect_err("an unknown action must not report success");
    assert_eq!(error, "unknown keybinding action: no_such_action");
    assert_eq!(toml::to_string(&config).expect("serializes"), untouched);
}
