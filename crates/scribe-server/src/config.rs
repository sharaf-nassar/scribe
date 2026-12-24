use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use tracing::{error, info, warn};

use scribe_common::agent::AgentPolicyMode;
use scribe_common::config::{
    AgentApiConfig, ClipboardMode, ClipboardPolicyConfig, ControlAcquisition, GithubCiConfig,
    LanRemoteConfig, MAX_SCROLLBACK_LINES, ProgramResumeConfig, RemoteConfig, SharingMode,
    TerminalEnvPersistenceConfig, UpdateConfig,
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
    /// `[terminal.program_resume]`: whether panes are handed a Program Resume
    /// token, and which reported commands a cold-restart replay may run.
    pub program_resume: ProgramResumeConfig,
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
            program_resume: ProgramResumeConfig::default(),
        }
    }
}

impl ScribeConfig {
    /// What the server runs on when `config.toml` is there but cannot be
    /// applied at startup.
    ///
    /// Not [`Default`], which is the config of a user who wrote nothing and is
    /// permissive in places (OSC 52 writes allowed, images on, update checks
    /// on). An unreadable file may have tightened any of those, and the server
    /// cannot tell, so every setting that lets a PTY program, a remote peer, a
    /// local agent or the network reach something is set to its most
    /// restrictive value, spelled out here rather than inherited so that a
    /// later change of a default cannot loosen it. Everything else keeps its
    /// default. The limits beside a denied policy are left alone: nothing
    /// reaches them while the policy denies.
    // @lat: [[server#Configuration#Startup fallback]]
    #[must_use]
    pub fn fail_closed() -> Self {
        Self {
            // A PTY program may neither read nor set the host clipboard.
            clipboard_policy: ClipboardPolicyConfig {
                read_mode: ClipboardMode::Deny,
                write_mode: ClipboardMode::Deny,
                focus_gate_writes: true,
                ..ClipboardPolicyConfig::default()
            },
            // No image data from a PTY program is parsed, decoded or kept.
            images_enabled: false,
            // No listener on the tailnet or the LAN. The sharing options only
            // matter to a remote peer, and are the strict ones regardless.
            remote: RemoteConfig {
                enabled: false,
                lan: LanRemoteConfig { enabled: false, ..LanRemoteConfig::default() },
                sharing_mode: SharingMode::SingleController,
                control_acquisition: ControlAcquisition::RequestAndGrant,
                participant_limit: Some(0),
                ..RemoteConfig::default()
            },
            // The local agent surface reads nothing, runs nothing, types nothing.
            agent_api: AgentApiConfig {
                read_metadata: AgentPolicyMode::Deny,
                read_content: AgentPolicyMode::Deny,
                dispatch_action: AgentPolicyMode::Deny,
                dispatch_destructive_action: AgentPolicyMode::Deny,
                write_input: AgentPolicyMode::Deny,
                ..AgentApiConfig::default()
            },
            // Shell environments are not captured or written to disk.
            env_persistence: TerminalEnvPersistenceConfig { enabled: false },
            // No pane is handed a resume token, and no command a program
            // asked to be brought back with is run.
            program_resume: ProgramResumeConfig {
                enabled: false,
                trust: Vec::new(),
                allow_root: false,
            },
            // Nothing is sent to GitHub unasked: no CI polling, and no
            // background release checks. A check the user clicks still runs.
            github_ci: GithubCiConfig { enabled: false },
            update: UpdateConfig { enabled: false, ..UpdateConfig::default() },
            // Already the protective value: an AI tool cannot erase history.
            ai_terminal: AiTerminalConfig { preserve_ai_scrollback: true },
            // Not trust boundaries: workspace roots, scrollback depth and
            // shell integration keep their defaults.
            ..Self::default()
        }
    }
}

/// The applied config, and why it is not the file when it is not.
struct Applied {
    config: Arc<ScribeConfig>,
    /// `Some` while the server runs on [`ScribeConfig::fail_closed`] because
    /// the file could not be applied at startup: the load error, kept current
    /// by each reload that fails the same way. Cleared by the first reload
    /// that succeeds.
    fallback_error: Option<String>,
}

/// The config the server is running on, held in one place.
///
/// Startup loads it once and every `ConfigReloaded` replaces it, but only
/// with a file that parsed: a failed reload leaves the last applied config
/// where it was. Server code that needs a setting asks here, so "what is the
/// server running on" has one answer and one failure policy, instead of each
/// reader opening `config.toml` and inventing its own fallback.
///
/// Startup never fails on the file. A server that exits over a typo cannot
/// take a handoff, so the next package upgrade would end every running
/// session, and under `Restart=on-failure` it would not come back either. A
/// file that cannot be applied starts the server on
/// [`ScribeConfig::fail_closed`] instead, with the error kept here until a
/// reload succeeds.
///
/// Three readers deliberately stay outside it, each documented where it
/// reads: the `EnvChanged` ingress gate and the spawn-time env-persistence
/// gate, which re-read the file so that turning the feature off stops writes
/// without waiting for a reload, and the dynamic colour queries, which need
/// the resolved theme that this projection does not carry.
// @lat: [[server#Configuration#Current config]]
pub struct CurrentConfig {
    applied: RwLock<Applied>,
    /// How many reloads have been attempted. A reload that finds the file
    /// empty hands its number out, and [`Self::settle`] acts on it only
    /// while it is still the latest.
    attempts: std::sync::atomic::AtomicU64,
    /// Whether the last read that was applied, or that put the server on the
    /// fallback, found a file. A reload that finds none then has not found a
    /// fresh install: the file has just gone, which is how some editors save
    /// (move the original away, then create the new one).
    file_seen: std::sync::atomic::AtomicBool,
    /// Held by [`Self::reload`] and [`Self::settle`] from the attempt number
    /// to the replacement, so the two cannot interleave: without it a second
    /// look could pass its "still the latest" check, a reload could then
    /// read and apply the repaired file, and the second look's defaults
    /// would land on top of it.
    reading: std::sync::Mutex<()>,
    /// Held across applying a config to the running server, one apply at a
    /// time ([`Self::applying`]).
    applying: tokio::sync::Mutex<()>,
    /// The file this config is loaded from and reloaded from. `None` for a
    /// config that was handed over already built, and when the platform has
    /// no config directory: there is then nothing to re-read.
    source: Option<PathBuf>,
}

/// Read one config file for the server.
///
/// The shared loader answers a missing file with the defaults, which is right
/// for a file that was never written. A symlink whose target is gone reads as
/// missing too, but there the user does have a config, somewhere this process
/// cannot reach, and it may say deny where the defaults say allow. That case
/// is an unusable file, not an absent one.
fn read_config_file(path: &Path) -> Result<scribe_common::config::ScribeConfig, ScribeError> {
    match read_config_text(path)? {
        ConfigText::Written(text) => scribe_common::config::parse_config(&text, path),
        ConfigText::Blank | ConfigText::Absent => {
            Ok(scribe_common::config::ScribeConfig::default())
        }
    }
}

/// What one read of the config file found.
enum ConfigText {
    /// Something to parse.
    Written(String),
    /// The file is there and holds nothing but whitespace.
    Blank,
    /// There is no file.
    Absent,
}

/// Read the config file once and say what was there.
///
/// Whether the file is empty is decided from the text that will be parsed,
/// not from a `stat` beforehand: between the two an editor could truncate the
/// file, and the read would then parse an empty one after all.
fn read_config_text(path: &Path) -> Result<ConfigText, ScribeError> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(ConfigText::Blank),
        Ok(text) => Ok(ConfigText::Written(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if std::fs::symlink_metadata(path).is_ok() {
                return Err(ScribeError::ConfigError {
                    reason: format!(
                        "{} is a symlink to a file that does not exist",
                        path.display()
                    ),
                });
            }
            Ok(ConfigText::Absent)
        }
        Err(error) => Err(ScribeError::ConfigError {
            reason: format!("failed to read {}: {error}", path.display()),
        }),
    }
}

/// What [`CurrentConfig::reload`] did.
pub enum Reload {
    /// The file was read and is now the applied config.
    Applied(Arc<ScribeConfig>),
    /// This server has no file to re-read, so nothing changed.
    NoFile,
    /// The file holds nothing, or has gone where there was one. Nothing
    /// changed: the caller waits a moment and asks [`CurrentConfig::settle`]
    /// with this.
    Unsettled(ReloadAttempt),
}

/// One reload attempt that found the file empty, for [`CurrentConfig::settle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReloadAttempt(u64);

impl CurrentConfig {
    /// Own an already-built config. There is no file behind it, so
    /// [`Self::reload`] has nothing to re-read.
    #[must_use]
    pub fn new(config: ScribeConfig) -> Self {
        Self {
            applied: RwLock::new(Applied { config: Arc::new(config), fallback_error: None }),
            attempts: std::sync::atomic::AtomicU64::new(0),
            file_seen: std::sync::atomic::AtomicBool::new(false),
            reading: std::sync::Mutex::new(()),
            applying: tokio::sync::Mutex::new(()),
            source: None,
        }
    }

    /// Read `config.toml` for a starting server. Never fails: see the type's
    /// own documentation for why a bad file must not stop the server.
    #[must_use]
    pub fn load_at_startup() -> Self {
        Self::load_from(scribe_common::app::current_config_dir().map(|dir| dir.join("config.toml")))
    }

    /// [`Self::load_at_startup`] for an explicit file, which every later
    /// [`Self::reload`] reads again. With no file there is nothing to fail on
    /// and the defaults apply.
    pub(crate) fn load_from(source: Option<PathBuf>) -> Self {
        let loaded = source.as_deref().map_or_else(
            || {
                info!("no config directory found, using defaults");
                Ok(scribe_common::config::ScribeConfig::default())
            },
            read_config_file,
        );
        // Anything but a plain absent file counts as a file having been
        // there, an unreadable or unparsable one included.
        let absent = source.as_deref().is_none_or(|path| {
            matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        });
        let started = Self { source, ..Self::at_startup(loaded) };
        started.file_seen.store(!absent, std::sync::atomic::Ordering::SeqCst);
        started
    }

    /// [`Self::load_at_startup`] over an already-attempted load.
    ///
    /// A missing file is not a failure (the loader answers it with the
    /// defaults); only a file that is there and cannot be read or parsed
    /// lands on the fallback.
    pub(crate) fn at_startup(
        loaded: Result<scribe_common::config::ScribeConfig, ScribeError>,
    ) -> Self {
        match loaded {
            Ok(full) => Self::new(project_config(full)),
            Err(load_error) => {
                error!(
                    error = %load_error,
                    "config.toml could not be applied; starting on the fail-closed fallback \
                     (OSC 52 clipboard, terminal images, remote and LAN access, the agent \
                     API, GitHub CI tracking, env persistence and background update checks \
                     are off) until a reload succeeds"
                );
                Self {
                    applied: RwLock::new(Applied {
                        config: Arc::new(ScribeConfig::fail_closed()),
                        fallback_error: Some(load_error.to_string()),
                    }),
                    attempts: std::sync::atomic::AtomicU64::new(0),
                    file_seen: std::sync::atomic::AtomicBool::new(false),
                    reading: std::sync::Mutex::new(()),
                    applying: tokio::sync::Mutex::new(()),
                    source: None,
                }
            }
        }
    }

    /// The config last applied.
    #[must_use]
    pub fn get(&self) -> Arc<ScribeConfig> {
        Arc::clone(&self.applied.read().unwrap_or_else(PoisonError::into_inner).config)
    }

    /// Why the server is running on the fail-closed fallback, if it is.
    #[must_use]
    pub fn fallback_error(&self) -> Option<String> {
        self.applied.read().unwrap_or_else(PoisonError::into_inner).fallback_error.clone()
    }

    /// The history depth sessions taken over in a handoff are restored at.
    ///
    /// Normally the applied depth. On the fallback the user's real depth is
    /// unknown and a restore truncates for good, so it is the documented
    /// maximum: whatever the file says once it loads can only trim down to
    /// what the user asked for.
    #[must_use]
    pub fn restore_scrollback_lines(&self) -> u32 {
        let applied = self.applied.read().unwrap_or_else(PoisonError::into_inner);
        if applied.fallback_error.is_some() {
            MAX_SCROLLBACK_LINES
        } else {
            applied.config.scrollback_lines
        }
    }

    /// Re-read `config.toml` and make it the applied config, returning it.
    ///
    /// On failure the applied config does not change and the error is returned
    /// for the caller to log: the server keeps running on what it last
    /// applied, which after a failed startup is still the fallback.
    ///
    /// A file that holds nothing but whitespace is not applied yet either
    /// ([`Reload::Unsettled`]), and neither is a file that has gone where
    /// the applied config was read from one. Both parse as the defaults,
    /// which is right at startup, but under a running server they are
    /// usually an editor in the middle of a save: one that truncates in
    /// place and has not written yet, or one that moves the original away
    /// and has not created the new file yet. Applying the
    /// defaults for that instant would switch remote access off under live
    /// remote connections when the user's file turns it on, loosen a
    /// clipboard policy the file tightens, and put every other setting back
    /// to its default until the next reload. The caller looks again shortly
    /// through [`Self::settle`]. The client's live reload treats the same
    /// file the same way. Where no config of the user's is in force there is
    /// nothing to wait for ([`Self::waits_for_a_second_look`]).
    pub fn reload(&self) -> Result<Reload, ScribeError> {
        use std::sync::atomic::Ordering;

        let Some(path) = self.source.as_deref() else { return Ok(Reload::NoFile) };
        let _reading = self.reading.lock().unwrap_or_else(PoisonError::into_inner);
        let attempt = ReloadAttempt(self.attempts.fetch_add(1, Ordering::SeqCst) + 1);
        let loaded = match read_config_text(path) {
            Ok(ConfigText::Written(text)) => {
                self.file_seen.store(true, Ordering::SeqCst);
                scribe_common::config::parse_config(&text, path)
            }
            Ok(found @ (ConfigText::Blank | ConfigText::Absent)) => {
                let gone = matches!(found, ConfigText::Absent);
                if self.waits_for_a_second_look(gone) {
                    return Ok(Reload::Unsettled(attempt));
                }
                self.file_seen.store(!gone, Ordering::SeqCst);
                Ok(scribe_common::config::ScribeConfig::default())
            }
            Err(error) => Err(error),
        };
        self.replace_with(loaded).map(Reload::Applied)
    }

    /// Whether a reload that found the file empty, or `gone`, leaves the
    /// config in force and looks again, or takes it as the defaults now.
    ///
    /// It waits when there is a config of the user's in force to protect
    /// from a save caught half way. There is none in two cases, and those
    /// are the defaults at once, as at startup: a server that never had a
    /// file and still finds none, and a server on the fail-closed fallback.
    /// On the fallback the user's way out of a file that would not parse may
    /// well be to empty or delete it, and the connection that makes the
    /// server look again is waiting for its answer: told to wait, it would
    /// be welcomed with the fallback's notice and capabilities, and the
    /// defaults would follow a moment later with the old reason still
    /// stored.
    fn waits_for_a_second_look(&self, gone: bool) -> bool {
        if self.fallback_error().is_some() {
            return false;
        }
        !gone || self.file_seen.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Wait for the right to apply the config to the running server.
    ///
    /// A reload replaces the applied config at once, and then has a good
    /// deal to tell: every session, the workspace manager, the Git watcher,
    /// the env store. Two of those passes running at once could finish in
    /// either order, and the older config's last steps could land after the
    /// newer one's. Whoever applies holds this for the whole pass and
    /// applies [`Self::get`] as it is once it holds it, so the pass that
    /// runs last always applies the config that was applied last.
    pub async fn applying(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.applying.lock().await
    }

    /// Finish a reload that found the file empty, a moment later.
    ///
    /// If any reload has been attempted since `attempt`, that one has the
    /// file now and this does nothing (`Ok(None)`): the write that followed a
    /// truncation is the usual case. Otherwise the file is read as startup
    /// reads it. Still empty or still gone, it means what that means at
    /// startup, the defaults: someone emptied or removed it on purpose, and
    /// keeping their old settings in force until a restart would be wrong in
    /// the other direction, with remote access left on after they removed
    /// it.
    pub fn settle(&self, attempt: ReloadAttempt) -> Result<Option<Arc<ScribeConfig>>, ScribeError> {
        use std::sync::atomic::Ordering;

        let Some(path) = self.source.as_deref() else { return Ok(None) };
        let _reading = self.reading.lock().unwrap_or_else(PoisonError::into_inner);
        if self.attempts.load(Ordering::SeqCst) != attempt.0 {
            return Ok(None);
        }
        let found = read_config_text(path);
        if let Ok(text) = &found {
            self.file_seen.store(!matches!(text, ConfigText::Absent), Ordering::SeqCst);
        }
        let loaded = found.and_then(|text| match text {
            ConfigText::Written(text) => scribe_common::config::parse_config(&text, path),
            ConfigText::Blank | ConfigText::Absent => {
                Ok(scribe_common::config::ScribeConfig::default())
            }
        });
        self.replace_with(loaded).map(Some)
    }

    /// [`Self::reload`] over an already-attempted load, so the keep-on-failure
    /// rule can be exercised without a file.
    fn replace_with(
        &self,
        loaded: Result<scribe_common::config::ScribeConfig, ScribeError>,
    ) -> Result<Arc<ScribeConfig>, ScribeError> {
        match loaded {
            Ok(full) => {
                let config = Arc::new(project_config(full));
                *self.applied.write().unwrap_or_else(PoisonError::into_inner) =
                    Applied { config: Arc::clone(&config), fallback_error: None };
                Ok(config)
            }
            Err(load_error) => {
                let mut applied = self.applied.write().unwrap_or_else(PoisonError::into_inner);
                if let Some(reason) = applied.fallback_error.as_mut() {
                    // Still on the fallback: say what is wrong with the file now.
                    *reason = load_error.to_string();
                }
                Err(load_error)
            }
        }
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
    let program_resume = full.terminal.program_resume;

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
        program_resume,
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
    use super::{CurrentConfig, Reload, ReloadAttempt, ScribeConfig, project_config};
    use scribe_common::agent::AgentPolicyMode;
    use scribe_common::config::{ClipboardMode, ClipboardPolicyConfig};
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

    /// Every setting through which a PTY program, a remote peer, a local agent
    /// or the network reaches something, at its most restrictive value.
    fn assert_fail_closed(cfg: &ScribeConfig) {
        use scribe_common::config::{ClipboardMode, ControlAcquisition, SharingMode};

        assert_eq!(cfg.clipboard_policy.read_mode, ClipboardMode::Deny);
        assert_eq!(cfg.clipboard_policy.write_mode, ClipboardMode::Deny);
        assert!(cfg.clipboard_policy.focus_gate_writes);
        assert!(!cfg.images_enabled);
        assert!(!cfg.remote.enabled);
        assert!(!cfg.remote.lan.enabled);
        assert_eq!(cfg.remote.sharing_mode, SharingMode::SingleController);
        assert_eq!(cfg.remote.control_acquisition, ControlAcquisition::RequestAndGrant);
        assert_eq!(cfg.remote.participant_limit, Some(0));
        assert_eq!(cfg.agent_api.read_metadata, AgentPolicyMode::Deny);
        assert_eq!(cfg.agent_api.read_content, AgentPolicyMode::Deny);
        assert_eq!(cfg.agent_api.dispatch_action, AgentPolicyMode::Deny);
        assert_eq!(cfg.agent_api.dispatch_destructive_action, AgentPolicyMode::Deny);
        assert_eq!(cfg.agent_api.write_input, AgentPolicyMode::Deny);
        assert!(!cfg.env_persistence.enabled);
        assert!(!cfg.program_resume.enabled);
        assert!(cfg.program_resume.trust.is_empty());
        assert!(!cfg.program_resume.allow_root);
        assert!(!cfg.github_ci.enabled);
        assert!(!cfg.update.enabled);
        assert!(cfg.ai_terminal.preserve_ai_scrollback);
    }

    /// Everything that is on, allowed or open in some valid file. The fallback
    /// has to differ from each of these, and a reload of this file has to
    /// bring each of them back.
    const PERMISSIVE: &str = r#"
[terminal]
scrollback_lines = 50000
preserve_ai_scrollback = false

[terminal.shell_integration]
enabled = false

[terminal.clipboard]
read_mode = "allow"
write_mode = "allow"

[terminal.images]
enabled = true

[terminal.env_persistence]
enabled = true

[github_ci]
enabled = true

[agent_api]
read_metadata = "allow"
read_content = "prompt"
dispatch_action = "allow"
dispatch_destructive_action = "prompt"
write_input = "allow"

[update]
enabled = true
channel = "beta"

[remote]
enabled = true
sharing_mode = "free_for_all"
control_acquisition = "free_claim"
participant_limit = 4

[remote.lan]
enabled = true
"#;

    /// A file that is there and cannot be applied does not stop the server.
    /// It starts on the fail-closed fallback, with the reason kept, whether
    /// the file is broken TOML, holds a value this build does not know, or
    /// cannot be read at all.
    #[test]
    fn an_unusable_file_starts_the_server_on_the_fail_closed_fallback() {
        let unusable = [
            parsed("[terminal\nscrollback_lines = 5\n"),
            parsed("[remote]\nsharing_mode = \"a_mode_from_another_build\"\n"),
            parsed("[terminal.clipboard]\nwrite_mode = \"denny\"\n"),
            Err(ScribeError::ConfigError {
                reason: String::from("failed to read config.toml: Permission denied"),
            }),
        ];
        for loaded in unusable {
            let expected_reason = loaded.as_ref().err().map(ToString::to_string);
            let current = CurrentConfig::at_startup(loaded);

            assert_fail_closed(&current.get());
            assert_eq!(current.fallback_error(), expected_reason);
            assert!(current.fallback_error().is_some());
        }
    }

    /// The settings that are not trust boundaries keep their defaults on the
    /// fallback, except that sessions taken over in a handoff are restored at
    /// the deepest history any file could have asked for.
    #[test]
    fn the_fallback_leaves_non_boundary_settings_at_their_defaults() {
        let current = CurrentConfig::at_startup(parsed("not toml at all ="));
        let fallback = current.get();
        let default = ScribeConfig::default();

        assert_eq!(fallback.scrollback_lines, default.scrollback_lines);
        assert_eq!(fallback.workspace_roots, default.workspace_roots);
        assert_eq!(fallback.shell_integration_enabled, default.shell_integration_enabled);
        assert_eq!(current.restore_scrollback_lines(), scribe_common::config::MAX_SCROLLBACK_LINES);
    }

    /// A missing or empty file is the defaults, not the fallback: nothing
    /// failed, so nothing is tightened and no reason is recorded.
    #[test]
    fn a_file_that_loads_is_applied_as_written() {
        let current = CurrentConfig::at_startup(parsed(""));
        assert!(current.fallback_error().is_none());
        assert_eq!(
            current.get().clipboard_policy,
            scribe_common::config::ClipboardPolicyConfig::default()
        );
        assert!(current.get().images_enabled);

        let written = CurrentConfig::at_startup(parsed(PERMISSIVE));
        assert!(written.fallback_error().is_none());
        assert_eq!(written.restore_scrollback_lines(), 50_000);
    }

    /// The fallback is not sticky. A reload that still fails keeps it and
    /// reports the file's current problem; the first reload that parses
    /// replaces every fallback value with what the file says.
    #[test]
    fn a_valid_file_after_a_fallback_replaces_it_with_the_real_config() {
        use scribe_common::config::{
            ClipboardMode, ControlAcquisition, SharingMode, UpdateChannel,
        };

        let current = CurrentConfig::at_startup(parsed("[terminal\n"));
        let first_reason = current.fallback_error().expect("on the fallback");

        let still_broken = current.replace_with(parsed("[update]\nchannel = \"nightly\"\n"));
        assert!(still_broken.is_err());
        assert_fail_closed(&current.get());
        let second_reason = current.fallback_error().expect("still on the fallback");
        assert_ne!(second_reason, first_reason, "the reason follows the file");

        let applied = current.replace_with(parsed(PERMISSIVE)).expect("the repaired file loads");
        assert!(current.fallback_error().is_none());
        assert_eq!(current.restore_scrollback_lines(), 50_000);
        for cfg in [applied, current.get()] {
            assert_eq!(cfg.scrollback_lines, 50_000);
            assert!(!cfg.shell_integration_enabled);
            assert!(!cfg.ai_terminal.preserve_ai_scrollback);
            assert_eq!(cfg.clipboard_policy.read_mode, ClipboardMode::Allow);
            assert_eq!(cfg.clipboard_policy.write_mode, ClipboardMode::Allow);
            assert!(!cfg.clipboard_policy.focus_gate_writes);
            assert!(cfg.images_enabled);
            assert!(cfg.env_persistence.enabled);
            assert!(cfg.github_ci.enabled);
            assert_eq!(cfg.agent_api.read_metadata, AgentPolicyMode::Allow);
            assert_eq!(cfg.agent_api.read_content, AgentPolicyMode::Prompt);
            assert_eq!(cfg.agent_api.dispatch_action, AgentPolicyMode::Allow);
            assert_eq!(cfg.agent_api.dispatch_destructive_action, AgentPolicyMode::Prompt);
            assert_eq!(cfg.agent_api.write_input, AgentPolicyMode::Allow);
            assert!(cfg.update.enabled);
            assert_eq!(cfg.update.channel, UpdateChannel::Beta);
            assert!(cfg.remote.enabled);
            assert!(cfg.remote.lan.enabled);
            assert_eq!(cfg.remote.sharing_mode, SharingMode::FreeForAll);
            assert_eq!(cfg.remote.control_acquisition, ControlAcquisition::FreeClaim);
            assert_eq!(cfg.remote.participant_limit, Some(4));
        }
    }

    /// A reload that fails while a real config is applied records no fallback
    /// reason: the server is still running what the user last gave it.
    #[test]
    fn a_failed_reload_of_a_real_config_is_not_a_fallback() {
        let current = CurrentConfig::at_startup(parsed(PERMISSIVE));
        assert!(current.replace_with(parsed("[terminal\n")).is_err());
        assert!(current.fallback_error().is_none());
        assert!(current.get().images_enabled, "the last applied config stays");
    }

    /// A scratch directory under the system temp dir, removed on drop.
    struct ScratchDir(std::path::PathBuf);

    impl ScratchDir {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("scribe-server-config-test-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("create scratch dir");
            Self(dir)
        }

        fn config_path(&self) -> std::path::PathBuf {
            self.0.join("config.toml")
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            drop(std::fs::remove_dir_all(&self.0));
        }
    }

    /// Startup against real files. A file that is absent is the defaults; a
    /// file that is there and loads is applied; and every way a file can be
    /// there without being usable lands on the fallback instead of failing or
    /// quietly meaning the defaults.
    #[test]
    fn startup_reads_the_real_file_and_never_fails_on_it() {
        use std::os::unix::fs::PermissionsExt as _;

        let missing = ScratchDir::new();
        let absent = CurrentConfig::load_from(Some(missing.config_path()));
        assert!(absent.fallback_error().is_none(), "an absent file is not a failure");
        assert_eq!(absent.get().scrollback_lines, ScribeConfig::default().scrollback_lines);

        let valid = ScratchDir::new();
        std::fs::write(valid.config_path(), "[terminal]\nscrollback_lines = 4242\n").unwrap();
        let written = CurrentConfig::load_from(Some(valid.config_path()));
        assert!(written.fallback_error().is_none());
        assert_eq!(written.get().scrollback_lines, 4242);

        let unparsable = ScratchDir::new();
        std::fs::write(unparsable.config_path(), "[terminal\nscrollback_lines = \n").unwrap();
        let broken = CurrentConfig::load_from(Some(unparsable.config_path()));
        assert_fail_closed(&broken.get());
        assert!(broken.fallback_error().expect("on the fallback").contains("parse error"));

        let directory = ScratchDir::new();
        std::fs::create_dir(directory.config_path()).unwrap();
        let misplaced = CurrentConfig::load_from(Some(directory.config_path()));
        assert_fail_closed(&misplaced.get());
        assert!(misplaced.fallback_error().expect("on the fallback").contains("failed to read"));

        let unreadable = ScratchDir::new();
        std::fs::write(unreadable.config_path(), "[terminal]\nscrollback_lines = 7\n").unwrap();
        std::fs::set_permissions(unreadable.config_path(), std::fs::Permissions::from_mode(0o000))
            .unwrap();
        // Root reads through the mode bits, so there the case cannot be made.
        if std::fs::read_to_string(unreadable.config_path()).is_err() {
            let locked = CurrentConfig::load_from(Some(unreadable.config_path()));
            assert_fail_closed(&locked.get());
            assert!(locked.fallback_error().is_some());
        }

        let none = CurrentConfig::load_from(None);
        assert!(none.fallback_error().is_none(), "no config directory means the defaults");
        assert!(matches!(none.reload(), Ok(Reload::NoFile)), "and nothing to re-read");
    }

    /// A strict file loaded from a scratch directory: a depth of 4242 and
    /// clipboard writes denied, where the defaults allow them.
    fn strict_config() -> (ScratchDir, CurrentConfig) {
        let dir = ScratchDir::new();
        let strict =
            "[terminal]\nscrollback_lines = 4242\n\n[terminal.clipboard]\nwrite_mode = \"deny\"\n";
        std::fs::write(dir.config_path(), strict).unwrap();
        let current = CurrentConfig::load_from(Some(dir.config_path()));
        assert_eq!(current.get().clipboard_policy.write_mode, ClipboardMode::Deny);
        (dir, current)
    }

    fn unsettled(current: &CurrentConfig) -> ReloadAttempt {
        match current.reload() {
            Ok(Reload::Unsettled(attempt)) => attempt,
            Ok(_) => panic!("an empty file was applied or ignored"),
            Err(error) => panic!("an empty file was reported as a failure: {error}"),
        }
    }

    /// An editor that saves by truncating in place leaves `config.toml` empty
    /// for a moment, and an empty file parses as the defaults. A reload that
    /// lands in that moment must not apply them. The config in force stays,
    /// no fallback is entered, the write that follows loads, and the second
    /// look the first reload asked for then finds it has been overtaken and
    /// does nothing: the defaults are never applied.
    #[test]
    fn a_save_caught_between_its_truncation_and_its_write_never_applies_the_defaults() {
        let (dir, current) = strict_config();

        std::fs::write(dir.config_path(), "").unwrap();
        let caught = unsettled(&current);
        assert!(current.fallback_error().is_none(), "an unsettled reload is not the fallback");
        assert_eq!(current.get().scrollback_lines, 4242);
        assert_eq!(current.get().clipboard_policy.write_mode, ClipboardMode::Deny);

        std::fs::write(dir.config_path(), "[terminal]\nscrollback_lines = 77\n").unwrap();
        assert!(matches!(current.reload(), Ok(Reload::Applied(_))), "the write that follows loads");
        assert!(matches!(current.settle(caught), Ok(None)), "the overtaken look applied something");
        assert_eq!(current.get().scrollback_lines, 77);
    }

    /// The second look and a reload each go from "which attempt is this" to
    /// "replace the config" under one lock, so neither can get in between the
    /// other's steps. Otherwise the look could find itself still the latest
    /// and read the empty file, a reload could then read and apply the
    /// repaired one, and the look's defaults would land on top of it and
    /// stay. With the lock held here, neither moves; released, each acts.
    #[test]
    fn the_second_look_and_a_reload_take_turns_at_the_file() {
        let (dir, current) = strict_config();
        let a_moment = std::time::Duration::from_millis(40);
        let default_depth = ScribeConfig::default().scrollback_lines;
        std::fs::write(dir.config_path(), "").unwrap();
        let caught = unsettled(&current);

        std::thread::scope(|scope| {
            let turn = current.reading.lock().unwrap();
            let look = scope.spawn(|| drop(current.settle(caught)));
            std::thread::sleep(a_moment);
            assert_eq!(current.get().scrollback_lines, 4242, "the look did not wait its turn");
            drop(turn);
            look.join().unwrap();
        });
        assert_eq!(current.get().scrollback_lines, default_depth);

        std::fs::write(dir.config_path(), "[terminal]\nscrollback_lines = 77\n").unwrap();
        std::thread::scope(|scope| {
            let turn = current.reading.lock().unwrap();
            let reload = scope.spawn(|| drop(current.reload()));
            std::thread::sleep(a_moment);
            assert_eq!(current.get().scrollback_lines, default_depth, "the reload did not wait");
            drop(turn);
            reload.join().unwrap();
        });
        assert_eq!(current.get().scrollback_lines, 77);
    }

    /// On the fail-closed fallback an emptied or deleted file is the defaults
    /// at once, with no second look: there is no config of the user's in
    /// force to protect, and whoever made the server look again is waiting
    /// to be told what it runs on.
    #[test]
    fn on_the_fallback_an_emptied_or_deleted_file_is_the_defaults_at_once() {
        for emptied in [true, false] {
            let dir = ScratchDir::new();
            std::fs::write(dir.config_path(), "[terminal\nscrollback_lines = \n").unwrap();
            let current = CurrentConfig::load_from(Some(dir.config_path()));
            assert!(current.fallback_error().is_some(), "a broken file is the fallback");

            if emptied {
                std::fs::write(dir.config_path(), "").unwrap();
            } else {
                std::fs::remove_file(dir.config_path()).unwrap();
            }
            assert!(matches!(current.reload(), Ok(Reload::Applied(_))), "emptied={emptied}");
            assert!(current.fallback_error().is_none(), "emptied={emptied}");
            assert_eq!(current.get().scrollback_lines, ScribeConfig::default().scrollback_lines);
        }
    }

    /// The emptiness that matters is of the text that would be parsed, so a
    /// file of nothing but whitespace is as empty as one of no bytes.
    #[test]
    fn a_file_of_only_whitespace_is_as_unsettled_as_an_empty_one() {
        let (dir, current) = strict_config();
        std::fs::write(dir.config_path(), " \n\t\n").unwrap();
        let caught = unsettled(&current);
        assert_eq!(current.get().scrollback_lines, 4242);
        assert!(matches!(current.settle(caught), Ok(Some(_))));
        assert_eq!(current.get().scrollback_lines, ScribeConfig::default().scrollback_lines);
    }

    /// Some editors save by moving the original away and then creating the
    /// new file. A reload that lands in between finds no file, which for a
    /// server that was running on one is not a fresh install: applying the
    /// defaults there would switch remote access off under live connections.
    /// It is unsettled like an empty file, and the write that follows
    /// overtakes the second look.
    #[test]
    fn a_reload_while_the_file_is_briefly_gone_keeps_the_config_in_force() {
        let (dir, current) = strict_config();

        std::fs::remove_file(dir.config_path()).unwrap();
        let caught = unsettled(&current);
        assert_eq!(current.get().clipboard_policy.write_mode, ClipboardMode::Deny);

        std::fs::write(dir.config_path(), "[terminal]\nscrollback_lines = 77\n").unwrap();
        assert!(matches!(current.reload(), Ok(Reload::Applied(_))));
        assert!(matches!(current.settle(caught), Ok(None)));
        assert_eq!(current.get().scrollback_lines, 77);
    }

    /// A file that stays gone was removed on purpose and means the defaults
    /// at the second look. From then on there is no file behind the config,
    /// so a later reload that still finds none is the fresh-install case and
    /// answers at once; and a server that never had a file is in that case
    /// from the start.
    #[test]
    fn a_file_that_stays_gone_is_the_defaults_at_the_second_look() {
        let (dir, current) = strict_config();
        std::fs::remove_file(dir.config_path()).unwrap();
        let caught = unsettled(&current);
        assert!(matches!(current.settle(caught), Ok(Some(_))));
        assert_eq!(current.get().clipboard_policy, ClipboardPolicyConfig::default());
        assert!(matches!(current.reload(), Ok(Reload::Applied(_))), "no file was ever there now");

        let never = CurrentConfig::load_from(Some(ScratchDir::new().config_path()));
        assert!(matches!(never.reload(), Ok(Reload::Applied(_))), "an absent file was unsettled");
    }

    /// A file that is still empty when the second look comes was emptied on
    /// purpose, and means what an empty file means: the defaults. Keeping the
    /// old settings in force until a restart would leave, say, remote access
    /// on after the user removed it. Of several looks only the latest acts.
    #[test]
    fn a_file_left_empty_is_applied_as_the_defaults_at_the_second_look() {
        let (dir, current) = strict_config();

        std::fs::write(dir.config_path(), "").unwrap();
        let first = unsettled(&current);
        let second = unsettled(&current);
        assert!(matches!(current.settle(first), Ok(None)), "an overtaken look acted");
        assert_eq!(current.get().scrollback_lines, 4242);

        assert!(matches!(current.settle(second), Ok(Some(_))));
        assert!(current.fallback_error().is_none());
        assert_eq!(current.get().scrollback_lines, ScribeConfig::default().scrollback_lines);
        assert_eq!(current.get().clipboard_policy, ClipboardPolicyConfig::default());

        // At startup an empty file is the defaults at once.
        let started = CurrentConfig::load_from(Some(dir.config_path()));
        assert!(started.fallback_error().is_none(), "an empty file at startup is the defaults");
        assert_eq!(started.get().scrollback_lines, ScribeConfig::default().scrollback_lines);
    }

    /// A symlink whose target is gone reads as "not found", which for a plain
    /// path means the permissive defaults. The user does have a config there,
    /// just not one this process can reach, so it is an unusable file: the
    /// fallback at startup, and the last applied config on a reload.
    #[test]
    fn a_dangling_symlink_is_an_unusable_file_not_an_absent_one() {
        let scratch = ScratchDir::new();
        let target = scratch.0.join("dotfiles-config.toml");
        std::os::unix::fs::symlink(&target, scratch.config_path()).unwrap();

        let started = CurrentConfig::load_from(Some(scratch.config_path()));
        assert_fail_closed(&started.get());
        assert!(started.fallback_error().expect("on the fallback").contains("symlink"));

        // The target appears: the same path now loads, and the fallback ends.
        std::fs::write(&target, "[terminal]\nscrollback_lines = 321\n").unwrap();
        assert!(matches!(started.reload(), Ok(Reload::Applied(_))), "the link resolves");
        assert_eq!(started.get().scrollback_lines, 321);
        assert!(started.fallback_error().is_none());

        // The target goes away again: the reload fails and nothing is loosened.
        std::fs::remove_file(&target).unwrap();
        assert!(started.reload().is_err());
        assert_eq!(started.get().scrollback_lines, 321, "the last applied config stays");
        assert!(started.fallback_error().is_none(), "a failed reload is not a fallback");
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
