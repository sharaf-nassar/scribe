use std::path::PathBuf;
use std::sync::{Arc, PoisonError, RwLock};

use tracing::{info, warn};

use scribe_common::config::{
    AgentApiConfig, ClipboardPolicyConfig, GithubCiConfig, MAX_SCROLLBACK_LINES, RemoteConfig,
    UpdateConfig,
};
use scribe_common::error::ScribeError;

pub struct AiTerminalConfig {
    pub preserve_ai_scrollback: bool,
}

impl Default for AiTerminalConfig {
    fn default() -> Self {
        Self { preserve_ai_scrollback: true }
    }
}

pub struct ScribeConfig {
    pub workspace_roots: Vec<PathBuf>,
    pub scrollback_lines: u32,
    pub shell_integration_enabled: bool,
    pub ai_terminal: AiTerminalConfig,
    pub update: UpdateConfig,
    /// Spec 010 T036: OSC 52 clipboard policy snapshot exposed on the
    /// server-local config so [`crate::ipc_server::handle_config_reloaded`]
    /// can fan it out to every PTY reader's
    /// [`crate::clipboard_state::ClipboardBurstState`] on each reload.
    pub clipboard_policy: ClipboardPolicyConfig,
    /// Features 013/014: opt-in remote-control listener config. Carries both
    /// the Tailscale `[remote]` listener (013) and the nested `[remote.lan]`
    /// sub-config (014, reachable at `remote.lan`). Threaded through here so the
    /// config-reload path can start, stop, or rebind each transport's listener
    /// live — never a server restart.
    pub remote: RemoteConfig,
    /// Spec 020: `terminal.images.enabled`, the default-on terminal-graphics
    /// master switch. Mirrored into the process-wide switch by the startup and
    /// reload paths, which own the transition and the resource release it
    /// implies.
    pub images_enabled: bool,
    /// Whether a qualifying local push may start GitHub CI tracking.
    pub github_ci: GithubCiConfig,
    /// Live policy and bounds for the local agent control surface.
    pub agent_api: AgentApiConfig,
    /// `[terminal.env_persistence]`, carried on the same snapshot as every
    /// other reloaded setting so a reload never re-reads disk for it.
    pub env_persistence: scribe_common::config::TerminalEnvPersistenceConfig,
}

impl Default for ScribeConfig {
    fn default() -> Self {
        Self {
            workspace_roots: Vec::new(),
            scrollback_lines: 10_000,
            shell_integration_enabled: true,
            ai_terminal: AiTerminalConfig::default(),
            update: UpdateConfig::default(),
            clipboard_policy: ClipboardPolicyConfig::default(),
            remote: RemoteConfig::default(),
            images_enabled: true,
            github_ci: GithubCiConfig::default(),
            agent_api: AgentApiConfig::default(),
            env_persistence: scribe_common::config::TerminalEnvPersistenceConfig::default(),
        }
    }
}

/// The config the server is running on, held in one place.
///
/// Startup loads it once and every `ConfigReloaded` replaces it, but only
/// with a file that parsed: a failed reload leaves the last applied config
/// where it was. Server code that needs a setting asks here, so "what is the
/// server running on" has one answer and one failure policy, instead of each
/// reader opening `config.toml` and inventing its own fallback.
///
/// Three readers deliberately stay outside it, each documented where it
/// reads: the `EnvChanged` ingress gate and the spawn-time env-persistence
/// gate, which re-read the file so that turning the feature off stops writes
/// without waiting for a reload, and the dynamic colour queries, which need
/// the resolved theme that this projection does not carry.
// @lat: [[server#Configuration#Current config]]
pub struct CurrentConfig {
    applied: RwLock<Arc<ScribeConfig>>,
}

impl CurrentConfig {
    /// Own an already-built config.
    #[must_use]
    pub fn new(config: ScribeConfig) -> Self {
        Self { applied: RwLock::new(Arc::new(config)) }
    }

    /// Read `config.toml` for a starting server.
    pub fn load() -> Result<Self, ScribeError> {
        Ok(Self::new(project_config(scribe_common::config::load_config()?)))
    }

    /// The config last applied.
    #[must_use]
    pub fn get(&self) -> Arc<ScribeConfig> {
        Arc::clone(&self.applied.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Re-read `config.toml` and make it the applied config.
    ///
    /// On failure nothing changes and the error is returned for the caller to
    /// log: the server keeps running on what it last applied.
    pub fn reload(&self) -> Result<Arc<ScribeConfig>, ScribeError> {
        self.replace_with(scribe_common::config::load_config())
    }

    /// [`Self::reload`] over an already-attempted load, so the keep-on-failure
    /// rule can be exercised without a file.
    fn replace_with(
        &self,
        loaded: Result<scribe_common::config::ScribeConfig, ScribeError>,
    ) -> Result<Arc<ScribeConfig>, ScribeError> {
        let config = Arc::new(project_config(loaded?));
        *self.applied.write().unwrap_or_else(PoisonError::into_inner) = Arc::clone(&config);
        Ok(config)
    }
}

/// Project the shared config into the server-owned snapshot.
///
/// [`CurrentConfig`] runs this at startup and on every `ConfigReloaded`, so
/// the projection keeps the agent policy and limits live without a restart.
pub(crate) fn project_config(full: scribe_common::config::ScribeConfig) -> ScribeConfig {
    let workspace_roots = full.workspaces.expanded_roots();

    let raw_scrollback = full.terminal.scrollback_lines;
    if raw_scrollback > MAX_SCROLLBACK_LINES {
        warn!(
            requested = raw_scrollback,
            max = MAX_SCROLLBACK_LINES,
            "scrollback_lines clamped to maximum"
        );
    }
    let scrollback_lines = raw_scrollback.min(MAX_SCROLLBACK_LINES);

    let shell_integration_enabled = full.terminal.ai_session.shell_integration.enabled;
    let ai_terminal = AiTerminalConfig {
        preserve_ai_scrollback: full.terminal.ai_session.preserve_ai_scrollback,
    };
    let update = full.update;
    let clipboard_policy = full.terminal.clipboard_policy;
    let remote = full.remote;
    let images_enabled = full.terminal.images.enabled;
    let github_ci = full.github_ci;
    let agent_api = full.agent_api;
    let env_persistence = full.terminal.env_persistence;

    let config = ScribeConfig {
        workspace_roots,
        scrollback_lines,
        shell_integration_enabled,
        ai_terminal,
        update,
        clipboard_policy,
        remote,
        images_enabled,
        github_ci,
        agent_api,
        env_persistence,
    };

    info!(
        roots = config.workspace_roots.len(),
        scrollback_lines = config.scrollback_lines,
        preserve_ai_scrollback = config.ai_terminal.preserve_ai_scrollback,
        clipboard_read_mode = ?config.clipboard_policy.read_mode,
        clipboard_write_mode = ?config.clipboard_policy.write_mode,
        images_enabled = config.images_enabled,
        github_ci_enabled = config.github_ci.enabled,
        agent_read_metadata = ?config.agent_api.read_metadata,
        agent_read_content = ?config.agent_api.read_content,
        "server config loaded"
    );

    config
}

#[cfg(test)]
mod tests {
    use super::{CurrentConfig, ScribeConfig, project_config};
    use scribe_common::agent::AgentPolicyMode;
    use scribe_common::error::ScribeError;

    fn parsed(toml_text: &str) -> Result<scribe_common::config::ScribeConfig, ScribeError> {
        toml::from_str(toml_text)
            .map_err(|e| ScribeError::ConfigError { reason: format!("config parse error: {e}") })
    }

    /// A reload replaces the applied config only when the file parses. A file
    /// that does not parse leaves every reader on the last applied values.
    #[test]
    fn a_failed_reload_keeps_the_last_applied_config() {
        let current = CurrentConfig::new(ScribeConfig::default());
        let applied = current
            .replace_with(parsed("[terminal]\nscrollback_lines = 4242\n"))
            .expect("a parsable file is applied");
        assert_eq!(applied.scrollback_lines, 4242);
        assert_eq!(current.get().scrollback_lines, 4242);

        let refused = current.replace_with(parsed("[terminal]\nscrollback_lines = \"many\"\n"));
        assert!(matches!(refused, Err(ScribeError::ConfigError { .. })));
        assert_eq!(current.get().scrollback_lines, 4242, "the last applied config stays");

        current
            .replace_with(parsed("[terminal]\nscrollback_lines = 17\n"))
            .expect("the repaired file is applied");
        assert_eq!(current.get().scrollback_lines, 17);
    }

    #[test]
    fn projects_agent_api_config_for_each_reload() {
        let first: scribe_common::config::ScribeConfig =
            toml::from_str("[agent_api]\nread_metadata = \"allow\"\n")
                .expect("first config should parse");
        let second: scribe_common::config::ScribeConfig =
            toml::from_str("[agent_api]\nread_metadata = \"prompt\"\n")
                .expect("second config should parse");

        assert_eq!(project_config(first).agent_api.read_metadata, AgentPolicyMode::Allow);
        assert_eq!(project_config(second).agent_api.read_metadata, AgentPolicyMode::Prompt);
    }
}
