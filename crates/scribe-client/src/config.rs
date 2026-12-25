//! Config loading, live-reload, and theme consumption for the GPUI client.
//!
//! This ports the config watcher and runtime-reload semantics from
//! `crates/scribe-client/src/config.rs` and the reload bookkeeping in the
//! legacy client's `main.rs`, retargeted at the GPUI paint path. It reuses the
//! frozen `scribe-common` config surface end to end — [`ScribeConfig`],
//! [`load_config`], [`resolve_theme`], and [`ChromeColors`] — so the TOML
//! format, flavor-specific config directories, inline `[theme]` handling, and
//! removed-key tolerance all stay byte-for-byte identical to the old client.
//!
//! The [`ClientConfig`] snapshot bundles the parsed config, resolved
//! [`Theme`]/[`ChromeColors`], and parsed [`Bindings`]. [`ClientConfig::reload`]
//! swaps in a freshly loaded config and returns a [`ConfigReloadPlan`] naming
//! which live surfaces (theme, font metrics, opacity, chrome geometry)
//! must be reapplied — so a saved edit takes effect without a restart.
//!
//! [`ConfigRuntime`] is the piece the terminal window actually owns: it holds
//! the snapshot, keeps the `notify` watcher alive, and hands the foreground a
//! [`ConfigChangeSignal`] it can poll from a GPUI task. The watcher callback
//! runs on notify's own thread and must never touch GPUI state, so it only
//! bumps an atomic generation; the UI thread drains it with
//! [`ConfigRuntime::poll_reload`] and reapplies the returned plan.

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use scribe_common::app::current_config_dir;
use scribe_common::config::{ScribeConfig, load_config, resolve_theme};
use scribe_common::theme::{ChromeColors, Theme};

use crate::keybindings::Bindings;

pub use notify::RecommendedWatcher;
use notify::{RecursiveMode, Watcher};

/// Return whether a notify path should trigger a config reload.
///
/// We normally care only about `config.toml` or files inside `themes/`. On
/// macOS, `notify` uses `FSEvents`, which can report only the watched directory
/// and expects clients to rescan it, so the root config dir itself must also
/// count as relevant there.
#[must_use]
pub fn is_relevant_config_event_path(config_dir: &Path, path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == "config.toml")
        || path.components().any(|component| component.as_os_str() == "themes")
        || (cfg!(target_os = "macos") && path == config_dir)
}

/// Start a file watcher on the active (flavor-specific) scribe config directory.
///
/// Watches the whole config directory (not just the file) because editors often
/// delete + recreate files on save. `on_change` is invoked once per relevant
/// modify/create event — the GPUI caller forwards it to the UI thread to run
/// [`ClientConfig::reload`]. The relevance filter matches the legacy client via
/// [`is_relevant_config_event_path`].
///
/// Returns the watcher handle. **The caller must store this** — dropping it
/// stops the watcher.
#[must_use]
pub fn start_config_watcher<F>(on_change: F) -> Option<RecommendedWatcher>
where
    F: Fn() + Send + 'static,
{
    let config_path = current_config_dir()?;
    let watched_config_dir = config_path.clone();

    let mut watcher = notify::recommended_watcher(move |res: Result<notify::Event, _>| {
        let Ok(event) = res else { return };
        if !event.kind.is_modify() && !event.kind.is_create() {
            return;
        }
        let relevant =
            event.paths.iter().any(|path| is_relevant_config_event_path(&watched_config_dir, path));
        if relevant {
            on_change();
        }
    })
    .ok()?;

    watcher.watch(&config_path, RecursiveMode::NonRecursive).ok()?;

    tracing::info!(?config_path, "config file watcher started");
    Some(watcher)
}

/// The live surfaces that a config reload must reapply.
///
/// Mirrors the legacy `ConfigReloadPlan`, narrowed to the surfaces the GPUI
/// spike consumes directly: the resolved terminal/chrome theme, the font
/// metrics that drive cell-grid layout, the root-background opacity, and the
/// chrome geometry. Any keybinding edit is always reapplied
/// (the [`Bindings`] are re-parsed unconditionally), so it needs no flag here.
///
/// The flags are stored as a small bitfield rather than separate `bool`
/// fields to satisfy the workspace `clippy::struct_excessive_bools` gate
/// (`max-struct-bools = 2`), mirroring [`crate::input::KittyFlags`]; the public
/// surface is the accessor methods below.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConfigReloadPlan {
    bits: u8,
}

impl ConfigReloadPlan {
    /// The resolved terminal/chrome theme changed.
    const THEME_CHANGED: u8 = 1 << 0;
    /// A font metric that drives the cell grid changed.
    const FONT_CHANGED: u8 = 1 << 1;
    /// The root-background opacity changed.
    const OPACITY_CHANGED: u8 = 1 << 2;
    /// A tab-row or status-band height input changed.
    const CHROME_GEOMETRY_CHANGED: u8 = 1 << 3;
    /// The file could not be read, so the config in force was kept. Not a
    /// change: it says the other bits compare the old config with itself.
    const FILE_REJECTED: u8 = 1 << 4;

    fn analyze(old: &ScribeConfig, new: &ScribeConfig) -> Self {
        let mut bits = 0;
        if theme_reload_needed(old, new) {
            bits |= Self::THEME_CHANGED;
        }
        if font_params_changed(old, new) {
            bits |= Self::FONT_CHANGED;
        }
        if (old.appearance.opacity - new.appearance.opacity).abs() > f32::EPSILON {
            bits |= Self::OPACITY_CHANGED;
        }
        if (old.appearance.tab_height - new.appearance.tab_height).abs() > f32::EPSILON
            || (old.appearance.tab_bar_padding - new.appearance.tab_bar_padding).abs()
                > f32::EPSILON
            || (old.appearance.status_bar_height - new.appearance.status_bar_height).abs()
                > f32::EPSILON
        {
            bits |= Self::CHROME_GEOMETRY_CHANGED;
        }
        Self { bits }
    }

    /// `true` when the resolved theme (preset name, inline `[theme]`, or
    /// external file selection) changed and must be reapplied.
    #[must_use]
    pub const fn theme_changed(self) -> bool {
        self.bits & Self::THEME_CHANGED != 0
    }

    /// `true` when a font metric that drives the cell grid changed and a
    /// layout resize must follow.
    #[must_use]
    pub const fn font_changed(self) -> bool {
        self.bits & Self::FONT_CHANGED != 0
    }

    /// `true` when the root-background opacity changed.
    #[must_use]
    pub const fn opacity_changed(self) -> bool {
        self.bits & Self::OPACITY_CHANGED != 0
    }

    /// `true` when a tab-row or status-band height input changed.
    #[must_use]
    pub const fn chrome_geometry_changed(self) -> bool {
        self.bits & Self::CHROME_GEOMETRY_CHANGED != 0
    }

    /// This plan, marked as the outcome of a reload that could not read
    /// `config.toml`.
    #[must_use]
    pub const fn rejected(self) -> Self {
        Self { bits: self.bits | Self::FILE_REJECTED }
    }

    /// `true` when the reload could not read `config.toml` and kept the
    /// config already in force, as [`ClientConfig::reload_from_disk`] does for
    /// a file caught half-written or left broken.
    #[must_use]
    pub const fn file_rejected(self) -> bool {
        self.bits & Self::FILE_REJECTED != 0
    }

    /// `true` when this machine's server should be told to read the file too.
    ///
    /// Not after a rejected reload. This window kept its settings because it
    /// could not use the file, and the server reads the same file: announcing
    /// would have it re-read a file caught half-written, which the server
    /// still takes as an empty one, and so as defaults.
    #[must_use]
    pub const fn announces_to_server(self) -> bool {
        !self.file_rejected()
    }

    /// `true` when any live surface changed and a repaint is warranted.
    #[must_use]
    pub const fn any_changed(self) -> bool {
        self.bits & !Self::FILE_REJECTED != 0
    }
}

/// Whether the resolved theme must be recomputed.
///
/// Matches the legacy heuristic: a changed preset name, a changed inline
/// `[theme]` section, or an external theme file selection (which may have
/// changed on disk) all force a re-resolve.
fn theme_reload_needed(old: &ScribeConfig, new: &ScribeConfig) -> bool {
    let theme_name_changed = old.appearance.theme != new.appearance.theme;
    let inline_theme_changed = old.theme != new.theme;
    let external_theme_selected = new.appearance.theme != "custom"
        && scribe_common::theme::resolve_preset(&new.appearance.theme).is_none();
    theme_name_changed || inline_theme_changed || external_theme_selected
}

/// Whether any font metric that affects the cell grid changed.
fn font_params_changed(old: &ScribeConfig, new: &ScribeConfig) -> bool {
    old.appearance.font != new.appearance.font
        || (old.appearance.font_size - new.appearance.font_size).abs() > f32::EPSILON
        || old.appearance.font_weight != new.appearance.font_weight
        || old.appearance.font_weight_bold != new.appearance.font_weight_bold
        || old.appearance.ligatures != new.appearance.ligatures
        || old.appearance.line_padding != new.appearance.line_padding
}

/// A resolved snapshot of everything the client derives from config.
///
/// Bundles the raw [`ScribeConfig`], the resolved terminal [`Theme`] and its
/// derived [`ChromeColors`], and the parsed [`Bindings`]. Constructing or
/// reloading it runs the same `scribe-common` resolution the legacy client
/// used, so removed appearance keys deserialize inertly and inline `[theme]`
/// sections resolve identically.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// The raw parsed config.
    pub config: ScribeConfig,
    /// The resolved terminal + chrome theme.
    pub theme: Theme,
    /// Chrome colors derived from the theme (a copy of `theme.chrome`).
    pub chrome: ChromeColors,
    /// Parsed keybindings.
    pub bindings: Bindings,
    /// Expanded once, never during tab strip layout.
    pub workspace_roots: Vec<std::path::PathBuf>,
    /// Why this snapshot is [`fail_closed_config`] rather than the user's
    /// file: the first line of the load error. `None` for a config that
    /// loaded, and for one that was never there.
    pub load_failure: Option<String>,
}

/// The config the client runs on when `config.toml` exists but cannot be read
/// or parsed.
///
/// It is not `Default`. The defaults are permissive in places, and the file
/// that failed to load may have tightened exactly those, so falling back to
/// them would silently switch a protection off. Every setting through which
/// the client itself guards a trust boundary takes its most restrictive value
/// here, written out so a later change of a default cannot loosen it:
///
/// - a risky paste always asks first (`terminal.paste_confirmation`, default
///   off);
/// - an OSC 52 clipboard write from a pane is dropped while the window is not
///   focused (`terminal.clipboard.focus_gate_writes`, default off), and both
///   clipboard modes read `deny` wherever the client consults them, matching
///   what the server falls back to for the same file;
/// - Smart Selection still selects text but offers no action. The default
///   rules open files, URLs and mail links, and the user's own rules, which
///   may have removed those or added commands, are not known;
/// - the remote surfaces stay off, as they are by default.
///
/// Link opening has no setting to tighten. Appearance, keybindings and
/// everything else keep their defaults: a wrong font is not a hazard.
#[must_use]
pub fn fail_closed_config() -> ScribeConfig {
    use scribe_common::config::ClipboardMode;

    let mut config = ScribeConfig::default();
    config.terminal.paste_confirmation = true;
    config.terminal.clipboard_policy.read_mode = ClipboardMode::Deny;
    config.terminal.clipboard_policy.write_mode = ClipboardMode::Deny;
    config.terminal.clipboard_policy.focus_gate_writes = true;
    for rule in &mut config.terminal.smart_selection.rules {
        rule.actions.clear();
    }
    config.remote.enabled = false;
    config.remote.lan.enabled = false;
    config
}

/// The one line of a load error fit to show: a TOML error quotes the file, so
/// only its first line is kept, without control characters, and not at length.
///
/// Every place that puts a load error in front of the user goes through this:
/// the terminal window's toast and status-bar notice, and the settings
/// window's status line.
#[must_use]
pub fn failure_summary(error: &scribe_common::error::ScribeError) -> String {
    const MAX_CHARS: usize = 120;
    let text = match error {
        scribe_common::error::ScribeError::ConfigError { reason } => reason.clone(),
        other => other.to_string(),
    };
    let line = text.lines().next().unwrap_or_default();
    line.chars().filter(|c| !c.is_control()).take(MAX_CHARS).collect()
}

impl ClientConfig {
    /// Build a snapshot from an already-parsed [`ScribeConfig`].
    #[must_use]
    pub fn from_config(config: ScribeConfig) -> Self {
        let theme = resolve_theme(&config);
        let chrome = theme.chrome;
        let bindings = Bindings::parse(&config.keybindings);
        let workspace_roots = config.workspaces.expanded_roots();
        Self { config, theme, chrome, bindings, workspace_roots, load_failure: None }
    }

    /// Load the active config from disk and resolve it into a snapshot.
    ///
    /// A broken config never blocks the client, but it does not get the
    /// defaults either: see [`Self::from_load`].
    #[must_use]
    pub fn load() -> Self {
        Self::from_load(load_config())
    }

    /// Resolve the result of a config load.
    ///
    /// [`load_config`] answers `Ok` with the defaults when there is no file,
    /// so an `Err` means a file is there and could not be read or parsed. That
    /// case starts on [`fail_closed_config`] and remembers why, so the window
    /// can tell the user.
    #[must_use]
    pub fn from_load(loaded: Result<ScribeConfig, scribe_common::error::ScribeError>) -> Self {
        match loaded {
            Ok(config) => Self::from_config(config),
            Err(error) => {
                tracing::error!(
                    %error,
                    "config.toml could not be loaded; starting on fail-closed settings"
                );
                let mut snapshot = Self::from_config(fail_closed_config());
                snapshot.load_failure = Some(failure_summary(&error));
                snapshot
            }
        }
    }

    /// Replace this snapshot with a freshly parsed config, returning the plan of
    /// live surfaces that changed.
    ///
    /// The theme, chrome colors, and keybindings are always recomputed so a
    /// saved edit reapplies without a restart; the returned [`ConfigReloadPlan`]
    /// tells the caller which surfaces (theme, font, opacity, chrome geometry)
    /// actually differ so it can skip redundant reapply work.
    pub fn reload(&mut self, new_config: ScribeConfig) -> ConfigReloadPlan {
        let plan = ConfigReloadPlan::analyze(&self.config, &new_config);
        *self = Self::from_config(new_config);
        plan
    }

    /// Reload from disk, returning the change plan.
    #[must_use]
    pub fn reload_from_disk(&mut self) -> ConfigReloadPlan {
        self.reload_from(load_for_reload())
    }

    /// Apply the result of a reload. A failed one keeps the config in force,
    /// whichever it is: the user's last good one, or the fail-closed one this
    /// snapshot started on, whose reason is kept with it. The first load that
    /// succeeds replaces it entirely.
    pub fn reload_from(
        &mut self,
        loaded: Result<ScribeConfig, scribe_common::error::ScribeError>,
    ) -> ConfigReloadPlan {
        match loaded {
            Ok(new_config) => self.reload(new_config),
            Err(error) => {
                tracing::warn!("config reload failed, keeping current config: {error}");
                // Still on the fallback: keep that, and say what is wrong with
                // the file now rather than what was wrong when the window
                // started.
                let still_failing = self.load_failure.take().map(|_| failure_summary(&error));
                let plan = self.reload(self.config.clone());
                self.load_failure = still_failing;
                plan.rejected()
            }
        }
    }
}

/// Load `config.toml` for a live reload.
///
/// This differs from the load at startup in one case. A file that is there and
/// holds nothing parses as the defaults, which is right for a window starting
/// on a fresh install, but in a running window it is almost always an editor
/// that truncates in place and has not written yet. Applying the defaults for
/// that instant would switch off whatever the user's file tightens (and repaint
/// the window in the default theme) until the next watcher event. A reload
/// therefore treats an empty file as one it could not read: the config in
/// force stays, and the write that follows the truncation loads normally.
fn load_for_reload() -> Result<ScribeConfig, scribe_common::error::ScribeError> {
    let path = current_config_dir().map(|dir| dir.join("config.toml"));
    if path.as_deref().is_some_and(is_empty_file) {
        return Err(scribe_common::error::ScribeError::ConfigError {
            reason: EMPTY_FILE_REASON.to_owned(),
        });
    }
    load_config()
}

/// The reason a live reload gives for refusing an empty file.
const EMPTY_FILE_REASON: &str = "config.toml is empty";

/// Whether `path` is a file with nothing in it. A missing file is not one.
fn is_empty_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.len() == 0)
}

/// A cross-thread "the config file changed" flag.
///
/// The `notify` watcher callback runs on its own thread and must not touch GPUI
/// state, so it only calls [`ConfigChangeSignal::signal`], which bumps an atomic
/// generation. The GPUI foreground polls with [`ConfigChangeSignal::take_change`],
/// which collapses any number of events fired since the last poll into a single
/// reload — editors that save by delete-and-recreate emit several events per
/// save, and the reload is idempotent, so collapsing them is both correct and
/// cheaper than reloading once per event.
#[derive(Clone, Debug, Default)]
pub struct ConfigChangeSignal {
    generation: Arc<AtomicU64>,
}

impl ConfigChangeSignal {
    /// A fresh signal with no pending change.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that the on-disk config changed. Callable from any thread.
    pub fn signal(&self) {
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// The current change generation.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Consume any change recorded since `seen`, advancing `seen` to the
    /// current generation. Returns `true` when a reload is due.
    pub fn take_change(&self, seen: &mut u64) -> bool {
        let current = self.generation();
        if current == *seen {
            return false;
        }
        *seen = current;
        true
    }
}

/// The terminal window's live config: the resolved snapshot, the file watcher
/// keeping it fresh, and the change signal the GPUI foreground polls.
///
/// Dropping this stops the watcher, so the window must hold it for its whole
/// lifetime. [`ConfigRuntime::poll_reload`] is the single entry point the UI
/// thread calls: it returns `None` when nothing changed and otherwise reloads
/// from disk and hands back the [`ConfigReloadPlan`] to reapply.
pub struct ConfigRuntime {
    config: ClientConfig,
    signal: ConfigChangeSignal,
    /// Kept alive for its side effect: dropping it stops the file watcher.
    _watcher: Option<RecommendedWatcher>,
    seen: u64,
    /// Something the user should be told, once: that the window started on
    /// fail-closed settings, that a reload was refused, or that their own
    /// settings are back.
    notice: Option<String>,
}

/// What the window says when it starts on [`fail_closed_config`].
fn fail_closed_notice(reason: &str) -> String {
    format!("config.toml was not loaded ({reason}). Safe settings are in use until it is fixed.")
}

/// What the window says when a reload could not read the file. The config in
/// force did not change, which is the user's own unless the window is still
/// on the fail-closed one it started with.
fn reload_refused_notice(reason: &str, fail_closed: bool) -> String {
    if fail_closed {
        format!("config.toml still cannot be loaded ({reason}). Safe settings stay in use.")
    } else {
        format!("config.toml was not reloaded ({reason}). Your previous settings stay in use.")
    }
}

/// What the window says when a reload ends the fail-closed state.
const RESTORED_NOTICE: &str = "config.toml loaded. Your settings are in use again.";

impl ConfigRuntime {
    /// Load the active config and start watching its directory for edits.
    ///
    /// A watcher that fails to start (missing config dir, inotify exhaustion)
    /// is logged and left as `None`: the window still runs, it just will not
    /// live-reload, exactly as the legacy client behaves.
    #[must_use]
    pub fn start() -> Self {
        let signal = ConfigChangeSignal::new();
        let watcher_signal = signal.clone();
        let watcher = start_config_watcher(move || watcher_signal.signal());
        if watcher.is_none() {
            tracing::warn!("config file watcher unavailable; live reload disabled");
        }
        Self::around(ClientConfig::load(), signal, watcher)
    }

    fn around(
        config: ClientConfig,
        signal: ConfigChangeSignal,
        watcher: Option<RecommendedWatcher>,
    ) -> Self {
        let notice = config.load_failure.as_deref().map(fail_closed_notice);
        Self { config, signal, _watcher: watcher, seen: 0, notice }
    }

    /// Build a runtime around an already-resolved snapshot with no watcher.
    ///
    /// Used by headless tests (and any caller driving reloads itself) so the
    /// full poll/reload/apply path can run without touching the real config
    /// directory.
    #[must_use]
    pub fn detached(config: ClientConfig) -> Self {
        Self::around(config, ConfigChangeSignal::new(), None)
    }

    /// Take the pending notice for the user, if there is one. The window shows
    /// it as a toast.
    pub const fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    /// The signal the watcher bumps; clone it to drive reloads by hand.
    #[must_use]
    pub fn signal(&self) -> ConfigChangeSignal {
        self.signal.clone()
    }

    /// The current resolved snapshot (config, theme, chrome, bindings).
    #[must_use]
    pub const fn config(&self) -> &ClientConfig {
        &self.config
    }

    /// The parsed keybindings currently in force.
    ///
    /// [`ClientConfig::reload`] re-parses these on every reload, so a saved
    /// keybinding edit is live the moment the caller reads them again.
    #[must_use]
    pub const fn bindings(&self) -> &Bindings {
        &self.config.bindings
    }

    /// The root-background opacity from the live config, exactly as written.
    ///
    /// This is the delivery point for the reload plan's `opacity_changed()`
    /// signal: the window's opacity hook reads it whenever the plan flags a
    /// change. The value is returned unclamped — the config file is not
    /// validated on load — so every consumer runs it through
    /// [`clamp_opacity`](crate::opacity::clamp_opacity) before painting with it.
    #[must_use]
    pub const fn opacity(&self) -> f32 {
        self.config.config.appearance.opacity
    }

    /// Consume a pending change without reloading. Returns `true` when the
    /// watcher signalled since the last poll.
    pub fn take_pending(&mut self) -> bool {
        self.signal.take_change(&mut self.seen)
    }

    /// Poll the watcher and, when a change is pending, reload from disk.
    ///
    /// Returns the [`ConfigReloadPlan`] for the reload, or `None` when nothing
    /// changed. A failed parse keeps the current config (see
    /// [`ClientConfig::reload_from_disk`]) and reports an empty plan, so a
    /// half-written file mid-save never blanks the window.
    pub fn poll_reload(&mut self) -> Option<ConfigReloadPlan> {
        self.take_pending().then(|| self.reload_from(load_for_reload()))
    }

    /// Whether a refused reload is worth a toast. One that found the file
    /// empty is not: that is a save caught between its truncation and its
    /// write (`cat > config.toml`, an editor that truncates in place), the
    /// content follows in the next watcher event, and announcing it would put
    /// a warning on screen for every such save.
    fn announces(error: &scribe_common::error::ScribeError) -> bool {
        !matches!(
            error,
            scribe_common::error::ScribeError::ConfigError { reason } if reason == EMPTY_FILE_REASON
        )
    }

    /// Apply the result of a reload, noting for the user when the file was
    /// refused and when a good load ends a fail-closed start. The seam behind
    /// [`Self::poll_reload`].
    pub fn reload_from(
        &mut self,
        loaded: Result<ScribeConfig, scribe_common::error::ScribeError>,
    ) -> ConfigReloadPlan {
        let was_fail_closed = self.config.load_failure.is_some();
        let refused =
            loaded.as_ref().err().filter(|error| Self::announces(error)).map(failure_summary);
        let rejected = loaded.is_err();
        let plan = self.config.reload_from(loaded);
        if let Some(reason) = refused {
            // A toast per refused save: the file on disk is not what is
            // running, and without this an edit with a typo looks like an
            // edit that did nothing.
            self.notice = Some(reload_refused_notice(&reason, was_fail_closed));
        } else if was_fail_closed && !rejected {
            self.notice = Some(RESTORED_NOTICE.to_owned());
        }
        plan
    }

    /// Apply an explicit config as if it had just been read from disk.
    ///
    /// The test seam behind [`Self::poll_reload`]: it runs the same
    /// [`ClientConfig::reload`] bookkeeping without any filesystem access.
    pub fn reload(&mut self, new_config: ScribeConfig) -> ConfigReloadPlan {
        self.config.reload(new_config)
    }
}

#[cfg(test)]
mod tests;
