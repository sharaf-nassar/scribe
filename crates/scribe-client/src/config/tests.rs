//! Config load, removed-key tolerance, and live-reload tests.
//!
//! Covers the two acceptance criteria this module owns: a config carrying
//! removed appearance keys loads without error and leaves the GPUI-consumed
//! surface intact (`config-load-with-removed-keys`), and a scripted reload
//! confirms edits to theme, font, and keybindings reapply live without a
//! restart.

use std::path::Path;

use scribe_common::config::ScribeConfig;

use super::{
    ClientConfig, ConfigChangeSignal, ConfigReloadPlan, ConfigRuntime,
    is_relevant_config_event_path,
};

fn parse(toml_src: &str) -> ScribeConfig {
    toml::from_str(toml_src).expect("config TOML parses")
}

/// A config containing every removed appearance key alongside live keys. The
/// removed keys must deserialize harmlessly (serde ignores what it does not
/// model, and the retained-but-inert keys have defaults), while the
/// GPUI-consumed fields still parse.
const REMOVED_KEYS_TOML: &str = r##"
[appearance]
font = "Fira Code"
font_size = 16.0
theme = "dracula"
splash = true
splash_duration_ms = 2500
scrollbar_width = 12.0
scrollbar_color = "#abcdef"
prompt_bar_second_row_bg = "#111111"
prompt_bar_first_row_bg = "#222222"
prompt_bar_text = "#333333"
prompt_bar_icon_first = "#444444"
prompt_bar_icon_latest = "#555555"
"##;

// @lat: [[test#GPUI Client Headless Suites#Config load with removed keys]]
#[gpui::test]
fn config_load_with_removed_keys(_cx: &mut gpui::TestAppContext) {
    // Deserialization must not error despite the removed / inert keys.
    let config = parse(REMOVED_KEYS_TOML);

    // The GPUI-consumed appearance surface parsed correctly and is unaffected
    // by the removed keys.
    assert_eq!(config.appearance.font, "Fira Code");
    assert!((config.appearance.font_size - 16.0).abs() < f32::EPSILON);
    assert_eq!(config.appearance.theme, "dracula");

    // Resolving the full snapshot (theme + chrome + bindings) succeeds; the
    // removed keys are inert and never reach the GPUI paint path.
    let client = ClientConfig::from_config(config);
    assert_eq!(client.theme.name, "dracula");
    assert_eq!(client.chrome, client.theme.chrome);
    assert!(!client.bindings.split_vertical.is_empty());
}

// @lat: [[test#GPUI Client Headless Suites#Config live reload]]
#[gpui::test]
fn reload_reapplies_theme_font_and_keybindings(_cx: &mut gpui::TestAppContext) {
    let initial = parse(
        r#"
[appearance]
font = "JetBrains Mono"
font_size = 14.0
theme = "minimal-dark"

[keybindings]
split_vertical = ["ctrl+shift+d"]
"#,
    );
    let mut client = ClientConfig::from_config(initial);
    let old_theme = client.theme.clone();
    let old_split = client.bindings.split_vertical.clone();

    let edited = parse(
        r#"
[appearance]
font = "Fira Code"
font_size = 18.0
theme = "dracula"

[keybindings]
split_vertical = ["ctrl+shift+e"]
"#,
    );
    let plan = client.reload(edited);

    // Theme reapplied live.
    assert!(plan.theme_changed());
    assert_ne!(client.theme, old_theme);
    assert_eq!(client.theme.name, "dracula");
    assert_eq!(client.chrome, client.theme.chrome);

    // Font metrics reapplied live (drives a layout resize downstream).
    assert!(plan.font_changed());
    assert_eq!(client.config.appearance.font, "Fira Code");
    assert!((client.config.appearance.font_size - 18.0).abs() < f32::EPSILON);

    // Keybindings reapplied live: the old combo no longer matches, the new one
    // does.
    let new_split = &client.bindings.split_vertical;
    assert_ne!(format!("{new_split:?}"), format!("{old_split:?}"));
    let new_binding = new_split.first().expect("has binding");
    assert!(new_binding.modifiers.control && new_binding.modifiers.shift);
    assert_eq!(new_binding.key, crate::keybindings::KeyMatch::Character('e'));

    assert!(plan.any_changed());
}

#[gpui::test]
fn reload_with_only_opacity_change_is_scoped(_cx: &mut gpui::TestAppContext) {
    let base = parse("[appearance]\nopacity = 1.0\n");
    let mut client = ClientConfig::from_config(base);

    let dimmed = parse("[appearance]\nopacity = 0.8\n");
    let plan = client.reload(dimmed);

    assert!(plan.opacity_changed());
    assert!(!plan.theme_changed());
    assert!(!plan.font_changed());
    assert!(!plan.chrome_geometry_changed());
}

#[gpui::test]
fn reload_detects_tab_chrome_geometry_changes(_cx: &mut gpui::TestAppContext) {
    let base = parse("[appearance]\ntab_height = 16.0\ntab_bar_padding = 0.0\n");
    let mut client = ClientConfig::from_config(base);

    let taller = parse("[appearance]\ntab_height = 60.0\ntab_bar_padding = 20.0\n");
    let plan = client.reload(taller);

    assert!(plan.chrome_geometry_changed());
    assert!(!plan.theme_changed());
    assert!(!plan.font_changed());
    assert!(!plan.opacity_changed());
}

#[gpui::test]
fn reload_detects_status_chrome_geometry_changes(_cx: &mut gpui::TestAppContext) {
    let base = parse("[appearance]\nstatus_bar_height = 8.0\n");
    let mut client = ClientConfig::from_config(base);

    let taller = parse("[appearance]\nstatus_bar_height = 48.0\n");
    let plan = client.reload(taller);

    assert!(plan.chrome_geometry_changed());
    assert!(!plan.theme_changed());
    assert!(!plan.font_changed());
    assert!(!plan.opacity_changed());
}

#[gpui::test]
fn reload_with_no_changes_reports_nothing(_cx: &mut gpui::TestAppContext) {
    let cfg = parse("[appearance]\ntheme = \"minimal-dark\"\n");
    let mut client = ClientConfig::from_config(cfg.clone());
    let plan = client.reload(cfg);
    assert!(!plan.any_changed());
}

#[test]
fn a_rejected_file_is_reported_without_counting_as_a_change() {
    let applied = ConfigReloadPlan::default();
    assert!(!applied.file_rejected());

    let rejected = applied.rejected();
    assert!(rejected.file_rejected());
    assert!(!rejected.any_changed(), "keeping the old config changes no surface");
}

#[test]
fn watcher_relevance_matches_config_and_theme_paths() {
    let dir = Path::new("/home/user/.config/scribe");
    assert!(is_relevant_config_event_path(dir, &dir.join("config.toml")));
    assert!(is_relevant_config_event_path(dir, &dir.join("themes/my-theme.toml")));
    assert!(!is_relevant_config_event_path(dir, &dir.join("other.txt")));
}

// @lat: [[test#GPUI Client Headless Suites#Config live reload#Watcher signal collapses a burst]]
#[test]
fn change_signal_collapses_a_save_burst_into_one_reload() {
    let signal = ConfigChangeSignal::new();
    let mut seen = signal.generation();

    // Nothing written yet: no reload is due.
    assert!(!signal.take_change(&mut seen));

    // One editor save fires several notify events (delete, create, modify).
    signal.signal();
    signal.signal();
    signal.signal();

    // They collapse into exactly one reload, and the flag then clears.
    assert!(signal.take_change(&mut seen));
    assert!(!signal.take_change(&mut seen));
}

// @lat: [[test#GPUI Client Headless Suites#Config live reload#Runtime applies a watcher-signalled edit]]
#[test]
fn runtime_reloads_only_after_the_watcher_signals() {
    let initial = parse(
        r#"
[appearance]
font = "JetBrains Mono"
font_size = 14.0
theme = "minimal-dark"
opacity = 1.0

[keybindings]
command_palette = ["ctrl+shift+p"]
"#,
    );
    let mut runtime = ConfigRuntime::detached(ClientConfig::from_config(initial));
    assert_eq!(runtime.config().theme.name, "minimal-dark");

    // No watcher event yet, so the foreground poll must not reload.
    assert!(!runtime.take_pending());

    // The watcher fires; the foreground now has a reload to run.
    let signal = runtime.signal();
    signal.signal();
    assert!(runtime.take_pending());

    // Applying the edited file swaps every live surface in one step.
    let plan = runtime.reload(parse(
        r#"
[appearance]
font = "Fira Code"
font_size = 18.0
theme = "dracula"
opacity = 0.85

[keybindings]
command_palette = ["ctrl+shift+o"]
"#,
    ));

    assert!(plan.theme_changed());
    assert!(plan.font_changed());
    assert!(plan.opacity_changed());
    assert_eq!(runtime.config().theme.name, "dracula");
    assert_eq!(runtime.config().config.appearance.font, "Fira Code");
    assert!((runtime.opacity() - 0.85).abs() < f32::EPSILON);

    // Keybindings are re-parsed unconditionally, so the new palette combo is
    // live without a restart and the old one no longer matches.
    let combo = runtime.bindings().command_palette.first().expect("palette combo parsed");
    assert_eq!(combo.key, crate::keybindings::KeyMatch::Character('o'));

    // The signal was consumed by the earlier poll: no second reload is queued.
    assert!(!runtime.take_pending());
}

fn unreadable() -> Result<ScribeConfig, scribe_common::error::ScribeError> {
    Err(scribe_common::error::ScribeError::ConfigError {
        reason: "config parse error: TOML parse error at line 3, column 22\n  |\n3 | \
                 paste_confirmation = tru\u{1b}[31m\n"
            .to_owned(),
    })
}

// @lat: [[test#GPUI Client Headless Suites#A config that cannot be read fails closed]]
#[test]
fn a_config_that_cannot_be_read_starts_the_client_fail_closed() {
    use scribe_common::config::ClipboardMode;

    let client = ClientConfig::from_load(unreadable());
    let terminal = &client.config.terminal;

    // Every boundary the client itself guards is at its strictest.
    assert!(terminal.paste_confirmation);
    assert!(terminal.clipboard_policy.focus_gate_writes);
    assert_eq!(terminal.clipboard_policy.read_mode, ClipboardMode::Deny);
    assert_eq!(terminal.clipboard_policy.write_mode, ClipboardMode::Deny);
    assert!(!terminal.smart_selection.rules.is_empty(), "selection itself still works");
    assert!(terminal.smart_selection.rules.iter().all(|rule| rule.actions.is_empty()));
    assert!(!client.config.remote.enabled);
    assert!(!client.config.remote.lan.enabled);

    // Nothing else moved: appearance and keybindings are the defaults.
    let defaults = ClientConfig::from_config(ScribeConfig::default());
    assert_eq!(client.config.appearance.font, defaults.config.appearance.font);
    assert_eq!(client.theme.name, defaults.theme.name);
    assert_eq!(
        format!("{:?}", client.config.keybindings),
        format!("{:?}", defaults.config.keybindings)
    );

    // The reason is the error's first line, with nothing the file quoted.
    assert_eq!(
        client.load_failure.as_deref(),
        Some("config parse error: TOML parse error at line 3, column 22")
    );
}

// @lat: [[test#GPUI Client Headless Suites#A config that cannot be read fails closed]]
#[test]
fn a_missing_config_is_not_a_failure_and_keeps_the_defaults() {
    // `load_config` answers a missing file with `Ok(defaults)`.
    let client = ClientConfig::from_load(Ok(ScribeConfig::default()));

    assert!(client.load_failure.is_none());
    assert!(!client.config.terminal.paste_confirmation);
    assert!(!client.config.terminal.clipboard_policy.focus_gate_writes);
    assert!(
        client.config.terminal.smart_selection.rules.iter().any(|rule| !rule.actions.is_empty())
    );
}

// @lat: [[test#GPUI Client Headless Suites#A config that cannot be read fails closed]]
#[test]
fn the_fail_closed_start_is_announced_once_and_ends_at_the_first_good_load() {
    let mut runtime = ConfigRuntime::detached(ClientConfig::from_load(unreadable()));

    let notice = runtime.take_notice().expect("a fail-closed start has something to say");
    assert!(notice.contains("TOML parse error at line 3, column 22"), "{notice}");
    assert!(notice.contains("Safe settings"), "{notice}");
    assert!(runtime.take_notice().is_none(), "the notice is delivered once");

    // Saving the file while it is still broken changes no setting, but the
    // user is told the save did not take, with what is wrong with it now. The
    // reason the status bar holds moves to the new error as well.
    let still_broken = Err(scribe_common::error::ScribeError::ConfigError {
        reason: "config parse error: TOML parse error at line 9, column 1\n  |\n".to_owned(),
    });
    let plan = runtime.reload_from(still_broken);
    assert!(plan.file_rejected());
    assert!(!plan.any_changed());
    assert!(runtime.config().config.terminal.paste_confirmation);
    assert_eq!(
        runtime.config().load_failure.as_deref(),
        Some("config parse error: TOML parse error at line 9, column 1")
    );
    assert_eq!(
        runtime.take_notice().as_deref(),
        Some(
            "config.toml still cannot be loaded (config parse error: TOML parse error at line 9, \
             column 1). Safe settings stay in use."
        )
    );

    // The first load that succeeds replaces the fallback entirely.
    let repaired = parse("[terminal]\npaste_confirmation = false\n");
    assert!(!runtime.reload_from(Ok(repaired)).font_changed());
    assert!(!runtime.config().config.terminal.paste_confirmation);
    assert!(!runtime.config().config.terminal.clipboard_policy.focus_gate_writes);
    assert!(runtime.config().load_failure.is_none());
    assert_eq!(
        runtime.take_notice().as_deref(),
        Some("config.toml loaded. Your settings are in use again.")
    );
}

// @lat: [[test#GPUI Client Headless Suites#A config that cannot be read fails closed]]
#[test]
fn a_failed_reload_of_a_good_config_keeps_it_and_is_not_a_fallback() {
    let good = parse("[terminal]\npaste_confirmation = false\n[appearance]\nfont_size = 17.0\n");
    let mut runtime = ConfigRuntime::detached(ClientConfig::from_config(good));
    assert!(runtime.take_notice().is_none());

    assert!(!runtime.reload_from(unreadable()).any_changed());

    // The user's last good settings stay and nothing was tightened: this is
    // not a fallback, so the status bar has nothing to hold.
    assert!(!runtime.config().config.terminal.paste_confirmation);
    assert!((runtime.config().config.appearance.font_size - 17.0).abs() < f32::EPSILON);
    assert!(runtime.config().load_failure.is_none());
    // But the save that did not take is announced, every time it happens.
    let refused = "config.toml was not reloaded (config parse error: TOML parse error at line 3, \
                   column 22). Your previous settings stay in use.";
    assert_eq!(runtime.take_notice().as_deref(), Some(refused));
    assert!(runtime.reload_from(unreadable()).file_rejected());
    assert_eq!(runtime.take_notice().as_deref(), Some(refused));

    // A good load after that has nothing to announce: there was no fallback.
    let good_again = parse("[appearance]\nfont_size = 18.0\n");
    assert!(runtime.reload_from(Ok(good_again)).font_changed());
    assert!(runtime.take_notice().is_none());
}

// @lat: [[test#GPUI Client Headless Suites#A config that cannot be read fails closed]]
#[test]
fn a_reload_reads_a_truncated_file_as_one_it_could_not_read() {
    let dir = std::env::temp_dir().join(format!("scribe-config-truncated-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let file = dir.join("config.toml");

    // No file at all is the fresh-install case, not a truncation.
    assert!(!super::is_empty_file(&file));
    std::fs::write(&file, "").expect("truncate");
    assert!(super::is_empty_file(&file));
    std::fs::write(&file, "[terminal]\npaste_confirmation = true\n").expect("write");
    assert!(!super::is_empty_file(&file));
    // A directory is not a file with nothing in it.
    assert!(!super::is_empty_file(&dir));
    drop(std::fs::remove_dir_all(&dir));

    // What the reload then does with it: the config in force stays, strict
    // setting included, and the plan says the file was not read.
    let strict = parse("[terminal]\npaste_confirmation = true\n");
    let mut runtime = ConfigRuntime::detached(ClientConfig::from_config(strict));
    let truncated = Err(scribe_common::error::ScribeError::ConfigError {
        reason: super::EMPTY_FILE_REASON.to_owned(),
    });
    let plan = runtime.reload_from(truncated);
    assert!(plan.file_rejected());
    assert!(!plan.any_changed());
    assert!(runtime.config().config.terminal.paste_confirmation);
    assert!(runtime.config().load_failure.is_none());
    // It is the one refused reload that is not announced: the content is on
    // its way, and a toast for every truncating save would be noise.
    assert!(runtime.take_notice().is_none());
    // Nor is the server told to read it: it would take the empty file as
    // defaults. The save's second half is a reload that is announced.
    assert!(!plan.announces_to_server());
    let written = runtime.reload_from(Ok(ScribeConfig::default()));
    assert!(written.announces_to_server());
}
