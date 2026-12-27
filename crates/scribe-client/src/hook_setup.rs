//! macOS AI-hook repair for packaged stable installs, plus the Pi extension
//! setup path shared with the settings window.
//!
//! Fresh DMG installs have no maintainer script equivalent to Debian's
//! `postinst`, so Claude Code and Codex never pick up Scribe's hook adapters
//! unless something explicitly runs `setup-{claude,codex}-hooks.sh`.
//! Stable macOS launches therefore invoke the bundled setup scripts once for
//! each installed version ([`repair_if_due`]), and again whenever the user's
//! AI-tool configs have lost the current app bundle's hook paths or the
//! generated agent skill.
//!
//! [`repair_pi_extension_if_enabled`] runs at packaged startup on every
//! platform and after a settings-window `terminal.pi_integration` enable
//! transition. Both call sites share resource discovery and script execution,
//! so behavior cannot drift between platforms. On Linux this is the only
//! installer of the extension: Debian `postinst` no longer runs the script,
//! because a root-run second reading of `terminal.pi_integration` could only
//! disagree with the config loader's.

use std::path::{Path, PathBuf};

use scribe_common::app::current_identity;
use scribe_common::config::write_atomic;
#[cfg(any(target_os = "macos", test))]
use serde_json::Value;

/// Best-effort startup repair for bundled AI integrations.
///
/// Claude and Codex repair remains macOS-only. Pi repair runs independently on
/// every packaged platform so an unrelated hook failure cannot skip it. Errors
/// are logged and printed as plain text, but never block client startup.
pub fn repair_ai_hooks_on_startup() {
    #[cfg(target_os = "macos")]
    if let Err(error) = repair_ai_hooks_on_startup_inner() {
        tracing::warn!(%error, "AI hook startup repair skipped");
    }

    if let Err(error) = repair_pi_extension_if_enabled() {
        tracing::warn!(%error, "Pi extension startup repair needs attention");
    }
}

#[cfg(target_os = "macos")]
fn repair_ai_hooks_on_startup_inner() -> Result<(), String> {
    if current_identity().is_dev() {
        return Ok(());
    }

    let Some(resources_dir) = bundled_resources_dir() else {
        return Ok(());
    };
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Err("HOME is not set".to_owned());
    };

    repair_bundled_hooks(&home, &resources_dir, scribe_common::app::current_state_dir().as_deref());
    Ok(())
}

#[cfg(any(target_os = "macos", test))]
fn repair_bundled_hooks(home: &Path, resources_dir: &Path, state_dir: Option<&Path>) {
    let stamp = setup_stamp(env!("CARGO_PKG_VERSION"), resources_dir);
    for tool in ["claude", "codex"] {
        let dir = home.join(format!(".{tool}"));
        if !dir.is_dir() {
            continue;
        }
        let missing = if tool == "claude" {
            claude_needs_setup(&dir, resources_dir)
        } else {
            codex_needs_setup(&dir, resources_dir)
        };
        let stamp_path = state_dir.map(|state| state.join(format!("hook-setup-{tool}.stamp")));
        let result = missing.and_then(|missing| {
            repair_if_due(stamp_path.as_deref(), &stamp, missing, || {
                run_setup_script(
                    &resources_dir.join(format!("setup-{tool}-hooks.sh")),
                    resources_dir,
                    "--hook-source",
                )
            })
        });
        if let Err(error) = result {
            tracing::warn!(tool, %error, "AI hook startup repair failed");
        }
    }
}

/// What a build's setup scripts would install, as far as this process can
/// name it: the app version, and the directory the hook adapters are in.
///
/// The scripts own everything they write: the hook table, the status line and
/// the agent skill, which is rendered from the installed CLI's command tree.
/// All of it can change from one release to the next, and none of it can
/// change without one, so the version stands for it. The directory is there
/// because the registrations name absolute paths under it.
#[must_use]
pub fn setup_stamp(version: &str, resources_dir: &Path) -> String {
    format!("{version}\n{}", resources_dir.display())
}

/// Whether a tool's setup script should run at this startup: the setup last
/// run was a different build's, or the registration it left is gone.
///
/// `registration_missing` used to decide alone. It is a few substring tests
/// kept by hand in this file (the adapter path, the newest hook event, the
/// skill file existing), which say whether a registration is there, not
/// whether it is the one this build would write. An app updated in place kept
/// its paths, so once those tests passed the scripts never ran again and a
/// changed hook table or a re-rendered skill never reached the user. The
/// stamp makes every new version run them once; the tests are left to notice
/// a registration that was removed in between.
#[must_use]
pub fn setup_is_due(recorded: Option<&str>, current: &str, registration_missing: bool) -> bool {
    registration_missing || recorded != Some(current)
}

/// Run one tool's setup if it is due, and record `current` once it succeeded.
///
/// `stamp_path` is where the stamp of the last successful run is kept; with
/// none (no state directory) only a missing registration runs the setup, as
/// before, since nothing could stop it running at every launch. A setup that
/// fails records nothing, so the next launch tries again. Returns whether the
/// setup ran.
///
/// # Errors
/// Returns `run`'s error, or a description of why the stamp could not be
/// written after a successful run.
pub fn repair_if_due(
    stamp_path: Option<&Path>,
    current: &str,
    registration_missing: bool,
    run: impl FnOnce() -> Result<(), String>,
) -> Result<bool, String> {
    let Some(stamp_path) = stamp_path else {
        if registration_missing {
            run()?;
        }
        return Ok(registration_missing);
    };
    let recorded = std::fs::read_to_string(stamp_path).ok();
    if !setup_is_due(recorded.as_deref(), current, registration_missing) {
        return Ok(false);
    }
    run()?;
    let written = stamp_path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .map_err(|error| error.to_string())
        .and_then(|()| write_atomic(stamp_path, current.as_bytes()).map_err(|e| e.to_string()));
    written.map_err(|error| format!("failed to record {}: {error}", stamp_path.display()))?;
    Ok(true)
}

#[cfg(target_os = "macos")]
fn bundled_resources_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?;
    let resources = exe_dir.parent()?.join("Resources");
    resources.is_dir().then_some(resources)
}

#[cfg(any(target_os = "macos", test))]
fn claude_needs_setup(claude_dir: &Path, resources_dir: &Path) -> Result<bool, String> {
    // The setup scripts also install the generated agent skill; a missing
    // target means a fresh or pre-skill install that needs one run. A foreign
    // (unmarked) file counts as present so the scripts are not rerun forever
    // over a target they refuse to touch.
    if !claude_dir.join("skills/scribe-terminal/SKILL.md").is_file() {
        return Ok(true);
    }
    let settings_path = claude_dir.join("settings.json");
    let expected_hook = resources_dir.join("ai-hook-claude.sh").to_string_lossy().into_owned();
    let expected_statusline =
        resources_dir.join("ai-hook-statusline.sh").to_string_lossy().into_owned();
    let contents = match std::fs::read_to_string(&settings_path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(error) => {
            return Err(format!("failed to read {}: {error}", settings_path.display()));
        }
    };

    Ok(needs_claude_setup(&contents, &expected_hook, &expected_statusline))
}

#[cfg(any(target_os = "macos", test))]
fn codex_needs_setup(codex_dir: &Path, resources_dir: &Path) -> Result<bool, String> {
    if !codex_dir.join("skills/scribe-terminal/SKILL.md").is_file() {
        return Ok(true);
    }
    let expected_hook = resources_dir.join("ai-hook-codex.sh").to_string_lossy().into_owned();
    let config_path = codex_dir.join("config.toml");
    let hooks_path = codex_dir.join("hooks.json");

    let config_contents = match std::fs::read_to_string(&config_path) {
        Ok(contents) => Some(contents),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(format!("failed to read {}: {error}", config_path.display()));
        }
    };
    let hooks_contents = match std::fs::read_to_string(&hooks_path) {
        Ok(contents) => Some(contents),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(format!("failed to read {}: {error}", hooks_path.display()));
        }
    };

    Ok(needs_codex_setup(config_contents.as_deref(), hooks_contents.as_deref(), &expected_hook))
}

fn run_setup_script(
    script_path: &std::path::Path,
    resources_dir: &std::path::Path,
    source_flag: &str,
) -> Result<(), String> {
    if !script_path.is_file() {
        return Err(format!("setup script {} is missing", script_path.display()));
    }

    let output = std::process::Command::new("/bin/bash")
        .arg(script_path)
        .arg(source_flag)
        .arg(resources_dir)
        .output()
        .map_err(|error| format!("failed to launch {}: {error}", script_path.display()))?;

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if !output.status.success() {
        return Err(format!(
            "{} exited with {} (stdout: {}; stderr: {})",
            script_path.display(),
            output.status.code().map_or_else(|| "signal".to_owned(), |code| format!("code {code}")),
            if stdout.is_empty() { "<empty>" } else { stdout.as_str() },
            if stderr.is_empty() { "<empty>" } else { stderr.as_str() },
        ));
    }

    tracing::info!(
        script = %script_path.display(),
        output = %stdout,
        "repaired bundled AI hook registration"
    );
    if !stderr.is_empty() {
        tracing::warn!(
            script = %script_path.display(),
            stderr = %stderr,
            "AI hook setup script wrote to stderr"
        );
    }
    Ok(())
}

/// Validate one packaged Pi asset directory. Existing package directories are
/// errors when either required asset is absent; only a genuinely unpackaged
/// build may no-op.
fn validate_pi_extension_resource_dir(dir: PathBuf) -> Result<PathBuf, String> {
    for asset in ["pi-extension.ts", "setup-pi-extension.sh"] {
        let path = dir.join(asset);
        if !path.is_file() {
            return Err(format!("packaged Pi integration asset is missing: {}", path.display()));
        }
    }
    Ok(dir)
}

/// Directory containing the packaged Pi extension assets: an explicit
/// override, the macOS app bundle's `Resources` directory, or the Linux share
/// directory for the active flavor. `None` means this is an unpackaged build.
fn pi_extension_resource_dir() -> Result<Option<PathBuf>, String> {
    if let Some(dir) = std::env::var_os("SCRIBE_INSTALL_PREFIX").map(PathBuf::from) {
        return validate_pi_extension_resource_dir(dir).map(Some);
    }

    #[cfg(target_os = "macos")]
    if let Some(dir) = bundled_resources_dir() {
        return validate_pi_extension_resource_dir(dir).map(Some);
    }

    let share_dir = PathBuf::from("/usr/share").join(current_identity().slug());
    if share_dir.is_dir() {
        return validate_pi_extension_resource_dir(share_dir).map(Some);
    }

    Ok(None)
}

fn pi_integration_enabled(config: &scribe_common::config::ScribeConfig) -> bool {
    config.terminal.ai_integration.pi.enabled()
}

/// Best-effort install/repair of the packaged Pi extension.
///
/// Shared by the macOS startup repair path above and the settings window's
/// `terminal.pi_integration` enable-transition trigger. No-ops when Pi
/// integration is disabled or no packaged extension source can be found.
/// Never panics or blocks longer than the setup script itself; a failure is
/// returned as a plain string for the caller to log or surface as a
/// non-blocking notice — setup must never block Scribe or Pi.
pub fn repair_pi_extension_if_enabled() -> Result<(), String> {
    let config = scribe_common::config::load_config().map_err(|error| error.to_string())?;
    if !pi_integration_enabled(&config) {
        return Ok(());
    }
    let Some(resources_dir) = pi_extension_resource_dir()? else {
        return Ok(());
    };
    run_setup_script(
        &resources_dir.join("setup-pi-extension.sh"),
        &resources_dir,
        "--extension-source",
    )
}

#[cfg(any(target_os = "macos", test))]
fn needs_claude_setup(contents: &str, expected_hook: &str, expected_statusline: &str) -> bool {
    let Ok(settings) = serde_json::from_str::<Value>(contents) else {
        return true;
    };
    if !has_session_end_hook(contents, expected_hook) {
        return true;
    }

    let has_current_statusline = contents.contains(expected_statusline);
    let has_scribe_statusline = contents.contains("ai-hook-statusline.sh");
    let has_statusline = settings.as_object().is_some_and(|root| root.get("statusLine").is_some());
    !has_current_statusline && (!has_statusline || has_scribe_statusline)
}

#[cfg(any(target_os = "macos", test))]
fn needs_codex_setup(
    config_contents: Option<&str>,
    hooks_contents: Option<&str>,
    expected_hook: &str,
) -> bool {
    !config_contents.is_some_and(|contents| has_session_end_hook(contents, expected_hook))
        && !hooks_contents.is_some_and(|contents| has_session_end_hook(contents, expected_hook))
}

#[cfg(any(target_os = "macos", test))]
fn has_session_end_hook(contents: &str, expected_hook: &str) -> bool {
    contents.lines().any(|line| line.contains(expected_hook) && line.contains("session_end"))
}

#[cfg(test)]
mod tests {
    use super::{needs_claude_setup, needs_codex_setup};

    // @lat: [[test#GPUI Client Headless Suites#AI hook setup runs once per installed version]]
    #[test]
    fn claude_setup_and_stamp_failures_do_not_skip_codex_repair() {
        let home = std::env::temp_dir().join(format!("scribe-hook-repair-{}", std::process::id()));
        std::fs::create_dir(&home).expect("create fixture home");
        for tool in ["claude", "codex"] {
            std::fs::create_dir(home.join(format!(".{tool}"))).expect("create tool directory");
        }
        let claude = home.join("setup-claude-hooks.sh");
        let codex_stamp = home.join("hook-setup-codex.stamp");
        std::fs::write(home.join("setup-codex-hooks.sh"), "exit 0").expect("stub Codex setup");
        std::fs::write(&claude, "exit 1").expect("stub failed Claude setup");
        super::repair_bundled_hooks(&home, &home, Some(&home));
        std::fs::remove_file(&codex_stamp).expect("Codex ran after failed Claude setup");

        std::fs::write(&claude, "exit 0").expect("stub successful Claude setup");
        std::fs::create_dir(home.join("hook-setup-claude.stamp")).expect("block Claude stamp");
        super::repair_bundled_hooks(&home, &home, Some(&home));
        assert!(codex_stamp.is_file(), "Codex ran after failed Claude stamp");
        std::fs::remove_dir_all(home).expect("remove fixture home");
    }

    #[test]
    fn claude_repairs_missing_hooks_and_stale_managed_statuslines() {
        let hook = "/Applications/Scribe.app/Contents/Resources/ai-hook-claude.sh";
        let statusline = "/Applications/Scribe.app/Contents/Resources/ai-hook-statusline.sh";
        let current = format!("{hook} session_end");
        let stop = format!("{hook} stop");
        let custom = Some("node /tmp/custom.js");
        for (event, command, line, repair) in [
            ("SessionEnd", "node /tmp/quill.js session_end", custom, true),
            ("Stop", stop.as_str(), custom, true),
            ("SessionEnd", &current, custom, false),
            ("SessionEnd", &current, None, true),
            ("SessionEnd", &current, Some("/old/ai-hook-statusline.sh"), true),
            ("SessionEnd", &current, Some(statusline), false),
        ] {
            let mut settings = serde_json::json!({
                "hooks": { (event): [{"hooks": [{"command": command}]}] }
            });
            if let Some(line) = line {
                settings["statusLine"] = serde_json::json!({"type": "command", "command": line});
            }
            assert_eq!(
                needs_claude_setup(&settings.to_string(), hook, statusline),
                repair,
                "{settings}"
            );
        }
    }

    #[test]
    fn codex_requires_the_scribe_session_end_command() {
        let hook = "/Applications/Scribe.app/Contents/Resources/ai-hook-codex.sh";
        for (command, repair) in [
            ("node /tmp/quill.js session_end".to_owned(), true),
            (format!("{hook} stop"), true),
            (format!("{hook} session_end"), false),
        ] {
            let config = format!(r#"command = "{command}""#);
            assert_eq!(needs_codex_setup(Some(&config), None, hook), repair, "{config}");
        }
    }
}

#[cfg(test)]
mod setup_stamp_tests {
    use std::cell::Cell;
    use std::path::Path;

    use super::{repair_if_due, setup_is_due, setup_stamp};

    const RESOURCES: &str = "/Applications/Scribe.app/Contents/Resources";

    // @lat: [[test#GPUI Client Headless Suites#AI hook setup runs once per installed version]]
    #[test]
    fn a_new_version_or_a_moved_bundle_makes_setup_due_with_the_registration_intact() {
        let installed = setup_stamp("0.9.0", Path::new(RESOURCES));

        // The case the hand-kept check could not see: the registration it
        // looks for is all there, and the app was updated in place.
        let updated = setup_stamp("0.9.1", Path::new(RESOURCES));
        assert!(setup_is_due(Some(&installed), &updated, false));
        let moved = setup_stamp("0.9.0", Path::new("/Users/me/Applications/Scribe.app/R"));
        assert!(setup_is_due(Some(&installed), &moved, false));
        // Never run by this mechanism at all, as on the first launch with it.
        assert!(setup_is_due(None, &installed, false));

        // Same build, registration intact: nothing to do.
        assert!(!setup_is_due(Some(&installed), &installed, false));
        // Same build, registration gone: repaired as before.
        assert!(setup_is_due(Some(&installed), &installed, true));
    }

    // @lat: [[test#GPUI Client Headless Suites#AI hook setup runs once per installed version]]
    #[test]
    fn setup_runs_once_for_a_version_and_again_only_after_it_failed() {
        let dir = std::env::temp_dir().join(format!("scribe-hook-stamp-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        let stamp_path = dir.join("state").join("hook-setup-claude.stamp");
        let stamp = setup_stamp("0.9.1", Path::new(RESOURCES));
        let runs = Cell::new(0_u32);
        let succeed = || {
            runs.set(runs.get() + 1);
            Ok(())
        };

        // A setup that fails is not recorded, so the next launch tries again.
        let failed = repair_if_due(Some(&stamp_path), &stamp, false, || Err("no python".into()));
        assert_eq!(failed, Err("no python".to_owned()));
        assert!(!stamp_path.exists());

        assert_eq!(repair_if_due(Some(&stamp_path), &stamp, false, succeed), Ok(true));
        assert_eq!(repair_if_due(Some(&stamp_path), &stamp, false, succeed), Ok(false));
        assert_eq!(runs.get(), 1, "one run for one installed version");

        // A registration that went missing is repaired without a new version.
        assert_eq!(repair_if_due(Some(&stamp_path), &stamp, true, succeed), Ok(true));
        // And the next version runs it again.
        let next = setup_stamp("0.9.2", Path::new(RESOURCES));
        assert_eq!(repair_if_due(Some(&stamp_path), &next, false, succeed), Ok(true));
        assert_eq!(runs.get(), 3);
        assert_eq!(std::fs::read_to_string(&stamp_path).ok().as_deref(), Some(next.as_str()));

        // With nowhere to keep a stamp, only a missing registration runs it:
        // otherwise it would run at every launch.
        assert_eq!(repair_if_due(None, &next, false, succeed), Ok(false));
        assert_eq!(repair_if_due(None, &next, true, succeed), Ok(true));
        assert_eq!(runs.get(), 4);
        drop(std::fs::remove_dir_all(&dir));
    }
}

#[cfg(test)]
mod pi_extension_tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{pi_integration_enabled, validate_pi_extension_resource_dir};

    #[test]
    fn pi_integration_defaults_enabled_and_respects_toggle() {
        let mut config = scribe_common::config::ScribeConfig::default();
        assert!(pi_integration_enabled(&config));

        config.terminal.ai_integration.pi = scribe_common::config::AiIntegrationToggle::new(false);
        assert!(!pi_integration_enabled(&config));
    }

    #[test]
    fn packaged_pi_assets_must_both_exist() {
        let nonce =
            SystemTime::now().duration_since(UNIX_EPOCH).expect("clock after epoch").as_nanos();
        let dir =
            std::env::temp_dir().join(format!("scribe-pi-assets-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create fixture directory");

        let source_error =
            validate_pi_extension_resource_dir(dir.clone()).expect_err("source is missing");
        assert!(source_error.contains("pi-extension.ts"));
        std::fs::write(dir.join("pi-extension.ts"), "// SCRIBE-MANAGED-PI-EXTENSION\n")
            .expect("write extension fixture");

        let setup_error =
            validate_pi_extension_resource_dir(dir.clone()).expect_err("setup is missing");
        assert!(setup_error.contains("setup-pi-extension.sh"));
        std::fs::write(dir.join("setup-pi-extension.sh"), "#!/bin/bash\n")
            .expect("write setup fixture");

        assert_eq!(validate_pi_extension_resource_dir(dir.clone()).expect("assets valid"), dir);
        std::fs::remove_dir_all(&dir).expect("remove fixture directory");
    }
}
