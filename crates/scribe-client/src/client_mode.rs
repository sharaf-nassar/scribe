//! What one `scribe-client` process was started to do.
//!
//! The argument list is read once, at the top of `main`, into a
//! [`ClientMode`]. Everything that used to scan the arguments for itself (the
//! early help and usage exit, the Linux native-frame probe, the one-shot
//! helper modes, the settings window, the restore fan-out) asks the mode
//! instead, so a new mode is one variant here and cannot be left out of one of
//! several lists.

use scribe_common::macos_launchd::{LaunchdSlot, TrackedClient};

use crate::{restore_replay, server_lifecycle};

/// Opens the settings window instead of a terminal.
const SETTINGS_ARG: &str = "--settings";
/// Checks that a Vulkan device is usable, then exits.
const VULKAN_PROBE_ARG: &str = "--vulkan-probe";
/// Renders the terminal-image probe scene, then exits.
const TERMINAL_IMAGE_RENDERER_PROBE_ARG: &str = "--terminal-image-renderer-probe";

/// The one thing this process does, in the order `main` decides it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientMode {
    /// Print the usage line and exit.
    Help,
    /// Print the version and exit.
    Version,
    /// An argument this build does not know: print it with the usage line.
    Unknown(String),
    /// macOS one-shot: make the job opposite `0` the registered launchd job.
    RegisterLaunchdReplacement(LaunchdSlot),
    /// macOS one-shot: remove the launchd job opposite the active slot `0`.
    UnregisterInactiveLaunchdSlot(LaunchdSlot),
    /// Windowless helper a client spawns to finish an approved update restart.
    FinishUpdateRestart,
    /// macOS one-shot relay that relaunches the pre-update clients.
    RelaunchClients { old_server_pid: Option<u32>, clients: Vec<TrackedClient> },
    /// Check that a Vulkan device is usable, then exit.
    VulkanProbe,
    /// Render the terminal-image probe scene, then exit.
    TerminalImageRendererProbe,
    /// The settings window.
    Settings,
    /// The terminal. A restore child claims one saved window and never fans
    /// out further ones.
    Terminal { restore_child: bool },
}

impl ClientMode {
    /// Read the mode from the process arguments, program name excluded.
    ///
    /// Help and version win over everything, then the first unknown argument;
    /// after that the modes are tried in the order `main` has always run them,
    /// so a process given two mode flags does what it did before.
    #[must_use]
    pub fn from_args<S: AsRef<str>>(args: impl IntoIterator<Item = S>) -> Self {
        let args: Vec<S> = args.into_iter().collect();
        let has = |flag: &str| args.iter().any(|arg| arg.as_ref() == flag);
        if has("--help") {
            return Self::Help;
        }
        if has("--version") {
            return Self::Version;
        }
        if let Some(unknown) = args.iter().find(|arg| !is_known_argument(arg.as_ref())) {
            return Self::Unknown(unknown.as_ref().to_owned());
        }
        if let Some(mode) = helper_mode(&args) {
            return mode;
        }
        if has(VULKAN_PROBE_ARG) {
            Self::VulkanProbe
        } else if has(TERMINAL_IMAGE_RENDERER_PROBE_ARG) {
            Self::TerminalImageRendererProbe
        } else if has(SETTINGS_ARG) {
            Self::Settings
        } else {
            Self::Terminal { restore_child: restore_replay::is_restore_child(&args) }
        }
    }

    /// Whether this process goes on to open a terminal window. Only that mode
    /// needs an OS-owned window frame, a terminal singleton or a session.
    #[must_use]
    pub const fn opens_terminal_window(&self) -> bool {
        matches!(self, Self::Terminal { .. })
    }
}

/// The windowless one-shot modes, which run and exit before any probe that
/// only a window needs.
fn helper_mode<S: AsRef<str>>(args: &[S]) -> Option<ClientMode> {
    if let Some(active_slot) = LaunchdSlot::registration_from_args(args) {
        return Some(ClientMode::RegisterLaunchdReplacement(active_slot));
    }
    if let Some(active_slot) = LaunchdSlot::inactive_unregistration_from_args(args) {
        return Some(ClientMode::UnregisterInactiveLaunchdSlot(active_slot));
    }
    if server_lifecycle::is_finish_update_restart(args) {
        return Some(ClientMode::FinishUpdateRestart);
    }
    server_lifecycle::client_relaunch_request(args)
        .map(|(old_server_pid, clients)| ClientMode::RelaunchClients { old_server_pid, clients })
}

fn is_known_argument(flag: &str) -> bool {
    matches!(
        flag,
        SETTINGS_ARG
            | VULKAN_PROBE_ARG
            | TERMINAL_IMAGE_RENDERER_PROBE_ARG
            | restore_replay::RESTORE_CHILD_ARG
            | server_lifecycle::FINISH_UPDATE_RESTART_ARG
    ) || LaunchdSlot::registration_from_args([flag]).is_some()
        || LaunchdSlot::inactive_unregistration_from_args([flag]).is_some()
        || server_lifecycle::client_relaunch_request([flag]).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(args: &[&str]) -> ClientMode {
        ClientMode::from_args(args)
    }

    // @lat: [[test#GPUI Client Headless Suites#Client process modes]]
    #[test]
    fn each_argument_selects_its_own_mode() {
        assert_eq!(mode(&[]), ClientMode::Terminal { restore_child: false });
        assert_eq!(
            mode(&[restore_replay::RESTORE_CHILD_ARG]),
            ClientMode::Terminal { restore_child: true }
        );
        assert_eq!(mode(&["--settings"]), ClientMode::Settings);
        assert_eq!(mode(&["--vulkan-probe"]), ClientMode::VulkanProbe);
        assert_eq!(
            mode(&["--terminal-image-renderer-probe"]),
            ClientMode::TerminalImageRendererProbe
        );
        assert_eq!(
            mode(&[server_lifecycle::FINISH_UPDATE_RESTART_ARG]),
            ClientMode::FinishUpdateRestart
        );
        assert_eq!(
            mode(&["--register-launchd-replacement-for=alternate"]),
            ClientMode::RegisterLaunchdReplacement(LaunchdSlot::Alternate)
        );
        assert_eq!(
            mode(&["--unregister-launchd-inactive-for=primary"]),
            ClientMode::UnregisterInactiveLaunchdSlot(LaunchdSlot::Primary)
        );
        assert_eq!(
            mode(&["--relaunch-clients-after-server=unchanged:7@70"]),
            ClientMode::RelaunchClients {
                old_server_pid: None,
                clients: vec![TrackedClient { pid: 7, start_time_secs: 70 }],
            }
        );
        assert_eq!(mode(&["--help"]), ClientMode::Help);
        assert_eq!(mode(&["--version"]), ClientMode::Version);
    }

    // @lat: [[test#GPUI Client Headless Suites#Client process modes]]
    #[test]
    fn help_version_and_unknown_arguments_win_over_every_mode() {
        assert_eq!(mode(&["--settings", "--help"]), ClientMode::Help);
        assert_eq!(mode(&["--version", "--setings"]), ClientMode::Version);
        assert_eq!(mode(&["--settings", "--setings"]), ClientMode::Unknown("--setings".to_owned()));
        // A mode argument whose payload does not parse is not a mode.
        assert_eq!(
            mode(&["--register-launchd-replacement-for=nowhere"]),
            ClientMode::Unknown("--register-launchd-replacement-for=nowhere".to_owned())
        );
        assert_eq!(
            mode(&["--relaunch-clients-after-server=garbage"]),
            ClientMode::Unknown("--relaunch-clients-after-server=garbage".to_owned())
        );
    }

    // @lat: [[test#GPUI Client Headless Suites#Client process modes]]
    #[test]
    fn a_helper_or_special_mode_outranks_the_terminal_flags_beside_it() {
        // The order `main` ran its checks in: helpers, probes, settings, then
        // the terminal.
        let restore = restore_replay::RESTORE_CHILD_ARG;
        let finish = server_lifecycle::FINISH_UPDATE_RESTART_ARG;
        assert_eq!(mode(&[restore, finish]), ClientMode::FinishUpdateRestart);
        assert_eq!(mode(&["--settings", finish]), ClientMode::FinishUpdateRestart);
        assert_eq!(mode(&["--settings", "--vulkan-probe"]), ClientMode::VulkanProbe);
        assert_eq!(mode(&[restore, "--settings"]), ClientMode::Settings);
    }

    // @lat: [[test#GPUI Client Headless Suites#Client process modes]]
    #[test]
    fn only_the_terminal_mode_opens_a_terminal_window() {
        assert!(mode(&[]).opens_terminal_window());
        assert!(mode(&[restore_replay::RESTORE_CHILD_ARG]).opens_terminal_window());
        for windowless in [
            "--settings",
            "--vulkan-probe",
            "--terminal-image-renderer-probe",
            "--help",
            "--version",
            "--setings",
            server_lifecycle::FINISH_UPDATE_RESTART_ARG,
            "--register-launchd-replacement-for=alternate",
            "--unregister-launchd-inactive-for=primary",
            "--relaunch-clients-after-server=unchanged:7@70",
        ] {
            assert!(!mode(&[windowless]).opens_terminal_window(), "{windowless}");
        }
    }
}
