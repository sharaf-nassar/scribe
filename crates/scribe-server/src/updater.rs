#[cfg(target_os = "macos")]
use std::collections::HashMap;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use scribe_common::app::current_identity;
use serde::Deserialize;
use tokio::sync::RwLock;
use tracing::{error, info, warn};

use scribe_common::config::{UPDATE_CHECK_INTERVAL_MIN_SECS, UpdateChannel, UpdateConfig};
use scribe_common::error::ScribeError;
use scribe_common::protocol::{ServerMessage, UpdateCheckResultState, UpdateProgressState};

use crate::ipc_server::WindowShares;

#[cfg(any(target_os = "macos", test))]
pub mod macos_install;
#[cfg(any(target_os = "macos", test))]
pub mod macos_restart;
pub mod post_upgrade;

const INITIAL_DELAY: Duration = Duration::from_secs(30);
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_UPDATE_DOWNLOAD_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_SIGNATURE_BYTES: u64 = 1024 * 1024;
#[cfg(target_os = "macos")]
const HOT_RELOAD_HANDOFF_TIMEOUT: Duration = Duration::from_secs(30);
const GITHUB_API_URL: &str = "https://api.github.com/repos/sharaf-nassar/scribe/releases/latest";
/// Minisign public key for verifying release signatures.
const MINISIGN_PUBLIC_KEY: &str = "RWSEN3ob4jI+FaJ5K+IIhUKdE6GZ9PvrCilK9ra2n/ajSZO6u6uRuILJ";

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const STABLE_ASSET_SUFFIX: &str = "linux-x86_64.deb";

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const STABLE_ASSET_SUFFIX: &str = "linux-arm64.deb";

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const STABLE_ASSET_SUFFIX: &str = "macos-arm64.dmg";

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
const STABLE_ASSET_SUFFIX: &str = "macos-x86_64.dmg";

#[cfg(target_os = "linux")]
const DEFER_COLD_RESTART_FLAG: &str = "update-defer-cold-restart";

#[cfg(target_os = "linux")]
const RESTART_REQUIRED_FLAG: &str = "update-restart-required";

/// Left by postinst when the new server began to take over and neither
/// finished nor died, so this one still runs. Servers that predate it
/// ignore it.
#[cfg(target_os = "linux")]
const TAKEOVER_UNCONFIRMED_FLAG: &str = "update-takeover-unconfirmed";

// ── GitHub API types ──────────────────────────────────────────────

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: String,
    assets: Vec<GhAsset>,
    draft: bool,
    prerelease: bool,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

struct UpdateDownloadStage {
    path: PathBuf,
}

impl Drop for UpdateDownloadStage {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            warn!(path = %self.path.display(), "failed to remove update staging dir: {e}");
        }
    }
}

struct VerifiedAsset {
    #[cfg(not(target_os = "linux"))]
    path: PathBuf,
    #[cfg(target_os = "linux")]
    fd: std::fs::File,
}

// ── Public API ────────────────────────────────────────────────────

/// Reply channel carried alongside a manual-check request so the requester
/// receives the outcome over its own connection rather than via broadcast.
type CheckReplyTx = tokio::sync::oneshot::Sender<UpdateCheckResultState>;

/// Upper bound on how long [`UpdaterHandle::request_check`] waits for the
/// updater task to deliver a result. Capped well below the settings binary's
/// 30s transport timeout so a multi-minute install (which hogs the select
/// loop) surfaces a clean "install in progress" message instead of a generic
/// network timeout on the requesting side.
const MANUAL_CHECK_TIMEOUT: Duration = Duration::from_secs(20);

/// Handle for controlling the background updater task.
pub struct UpdaterHandle {
    install: tokio::sync::mpsc::Sender<()>,
    dismiss: tokio::sync::mpsc::Sender<()>,
    check: tokio::sync::mpsc::Sender<CheckReplyTx>,
    /// The `[update]` settings the task runs on, replaced on config reload.
    settings: tokio::sync::watch::Sender<UpdateConfig>,
}

impl UpdaterHandle {
    /// Hand the running task the `[update]` settings of a config reload.
    ///
    /// Settings equal to the ones in force are not a change, so the reload of
    /// an unrelated setting never touches the periodic schedule.
    pub fn reconfigure(&self, config: &UpdateConfig) {
        self.settings.send_if_modified(|current| {
            let changed = current.enabled != config.enabled
                || current.check_interval_secs != config.check_interval_secs
                || current.channel != config.channel;
            if changed {
                *current = config.clone();
            }
            changed
        });
    }

    /// Signal the updater to begin downloading and installing the latest version.
    pub fn trigger(&self) {
        if self.install.try_send(()).is_err() {
            warn!("updater trigger channel full or closed");
        }
    }

    /// Signal the updater to suppress re-notification for the current version.
    pub fn dismiss(&self) {
        if self.dismiss.try_send(()).is_err() {
            warn!("updater dismiss channel full or closed");
        }
    }

    /// Request an immediate update check and return the outcome.
    ///
    /// Bypasses the periodic-check schedule and the dismissed-version filter —
    /// the user explicitly asked, so they get a fresh answer either way. When
    /// the check finds an update, the same `UpdateAvailable` message is also
    /// broadcast to all connected clients so existing UI surfaces stay in sync.
    ///
    /// Fails fast with a `Failed { reason }` outcome when:
    /// - the check channel is full (another check is already queued), or
    /// - the updater task is mid-install and cannot service the request within
    ///   `MANUAL_CHECK_TIMEOUT`.
    pub async fn request_check(&self) -> UpdateCheckResultState {
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();

        // Fast-fail on a full slot rather than blocking on `send().await` for
        // the duration of an in-flight install.
        if self.check.try_send(reply_tx).is_err() {
            warn!("updater check channel full or closed");
            return UpdateCheckResultState::Failed {
                reason: String::from("another update check or install is already in progress"),
            };
        }

        match tokio::time::timeout(MANUAL_CHECK_TIMEOUT, reply_rx).await {
            Ok(Ok(state)) => state,
            Ok(Err(_)) => {
                warn!("updater dropped manual check reply");
                UpdateCheckResultState::Failed {
                    reason: String::from("updater dropped reply channel"),
                }
            }
            Err(_) => UpdateCheckResultState::Failed {
                reason: String::from("update install in progress — try again later"),
            },
        }
    }
}

fn api_url() -> String {
    std::env::var("SCRIBE_UPDATE_API_URL").unwrap_or_else(|_| GITHUB_API_URL.to_owned())
}

fn asset_suffix() -> Option<&'static str> {
    (!current_identity().is_dev()).then_some(STABLE_ASSET_SUFFIX)
}

/// Bundle of receivers driving the updater task. Grouped so [`run_updater_loop`]
/// and its helpers stay within the workspace's argument-count budget.
struct UpdaterReceivers {
    install: tokio::sync::mpsc::Receiver<()>,
    dismiss: tokio::sync::mpsc::Receiver<()>,
    check: tokio::sync::mpsc::Receiver<CheckReplyTx>,
    settings: tokio::sync::watch::Receiver<UpdateConfig>,
}

/// Spawn the background updater task and return a handle for IPC control.
pub fn spawn_updater(window_shares: WindowShares, config: UpdateConfig) -> UpdaterHandle {
    let (install_tx, install_rx) = tokio::sync::mpsc::channel(1);
    let (dismiss_tx, dismiss_rx) = tokio::sync::mpsc::channel(1);
    let (check_tx, check_rx) = tokio::sync::mpsc::channel(1);
    let (settings_tx, settings_rx) = tokio::sync::watch::channel(config);

    let receivers = UpdaterReceivers {
        install: install_rx,
        dismiss: dismiss_rx,
        check: check_rx,
        settings: settings_rx,
    };
    tokio::spawn(run_updater_loop(window_shares, receivers));

    UpdaterHandle {
        install: install_tx,
        dismiss: dismiss_tx,
        check: check_tx,
        settings: settings_tx,
    }
}

// ── Background loop ───────────────────────────────────────────────

async fn run_updater_loop(window_shares: WindowShares, receivers: UpdaterReceivers) {
    if !receivers.settings.borrow().enabled {
        info!("auto-update polling disabled by config — manual checks still allowed");
    }

    let http = http_client().clone();

    run_updater_select_loop(window_shares, receivers, http).await;
}

/// Returns the process-wide configured `reqwest::Client` used for all
/// scribe-server outbound HTTP traffic (updater + releases catalog).
///
/// The User-Agent and connect/read timeouts match what the original
/// `build_updater_http_client` constructed; sharing a single client lets
/// connection pools, DNS resolution, and TLS sessions be reused across
/// the GitHub `releases/latest` poll and the new `releases?per_page=30`
/// fetch in `releases.rs`.
///
/// Falls back to `reqwest::Client::new()` if the builder ever fails — in
/// practice this only occurs when the TLS backend cannot initialise, in
/// which case the fallback client behaves identically (rustls is the
/// only enabled backend) but logs the original error for diagnostics.
pub fn http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(format!("scribe/{}", env!("CARGO_PKG_VERSION")))
            .connect_timeout(HTTP_CONNECT_TIMEOUT)
            .read_timeout(HTTP_READ_TIMEOUT)
            .build()
            .unwrap_or_else(|e| {
                error!("failed to build shared HTTP client; falling back to defaults: {e}");
                reqwest::Client::new()
            })
    })
}

/// The periodic check schedule for `config`: a first tick `INITIAL_DELAY` from
/// now, so the loop starts immediately and manual checks are responsive even
/// within the startup grace period, then one per configured interval.
fn periodic_schedule(config: &UpdateConfig) -> tokio::time::Interval {
    let check_interval =
        Duration::from_secs(config.check_interval_secs.max(UPDATE_CHECK_INTERVAL_MIN_SECS));
    let first_tick = tokio::time::Instant::now() + INITIAL_DELAY;
    tokio::time::interval_at(first_tick, check_interval)
}

/// Whether moving from `old` to `new` settings starts the periodic schedule
/// over, as a fresh server would.
///
/// Turning polling on does, because the ticks that elapsed while it was off
/// were never consumed and would otherwise all fire at once. A new interval
/// does. A new channel alone does not: the next check simply uses it.
fn restarts_schedule(old: &UpdateConfig, new: &UpdateConfig) -> bool {
    (new.enabled && !old.enabled) || new.check_interval_secs != old.check_interval_secs
}

async fn run_updater_select_loop(
    window_shares: WindowShares,
    mut receivers: UpdaterReceivers,
    http: reqwest::Client,
) {
    // Track which version we last notified about so dismiss works correctly.
    let dismissed: Arc<RwLock<Option<String>>> = Arc::new(RwLock::new(None));

    let mut config = receivers.settings.borrow_and_update().clone();
    let mut interval = periodic_schedule(&config);

    loop {
        tokio::select! {
            _ = interval.tick(), if config.enabled => {
                run_check(&http, &window_shares, &dismissed, config.channel).await;
            }
            Some(reply_tx) = receivers.check.recv() => {
                let state = run_check_now(&http, &window_shares, &dismissed, config.channel).await;
                drop(reply_tx.send(state));
            }
            Some(()) = receivers.install.recv() => {
                run_install(&http, &window_shares).await;
            }
            Some(()) = receivers.dismiss.recv() => {
                info!("update notification dismissed by user");
            }
            Ok(()) = receivers.settings.changed() => {
                let reloaded = receivers.settings.borrow_and_update().clone();
                if restarts_schedule(&config, &reloaded) {
                    interval = periodic_schedule(&reloaded);
                }
                info!(
                    enabled = reloaded.enabled,
                    channel = ?reloaded.channel,
                    check_interval_secs = reloaded.check_interval_secs,
                    "update settings reloaded"
                );
                config = reloaded;
            }
            // Every branch above is off once the handle is gone and polling
            // is disabled: nothing can ever arrive again, so the task ends
            // here instead of panicking in a `select!` with nothing to poll.
            else => break,
        }
    }
}

/// Calls `check_for_update` up to two times, waiting 5 s between attempts.
async fn check_for_update_with_retry(
    client: &reqwest::Client,
    channel: UpdateChannel,
) -> Result<Option<(String, String)>, ScribeError> {
    const RETRY_DELAY: Duration = Duration::from_secs(5);
    match check_for_update(client, channel).await {
        Ok(v) => Ok(v),
        Err(e) => {
            warn!("update check attempt 1 failed: {e}; retrying in {RETRY_DELAY:?}");
            tokio::time::sleep(RETRY_DELAY).await;
            check_for_update(client, channel).await
        }
    }
}

async fn run_check(
    client: &reqwest::Client,
    window_shares: &WindowShares,
    dismissed: &Arc<RwLock<Option<String>>>,
    channel: UpdateChannel,
) {
    match check_for_update_with_retry(client, channel).await {
        Ok(Some((version, release_url))) => {
            let already_dismissed = dismissed.read().await.as_deref() == Some(version.as_str());
            if already_dismissed {
                info!(%version, "update available but dismissed by user");
                return;
            }
            info!(%version, "update available — notifying clients");
            *dismissed.write().await = Some(version.clone());
            let msg = ServerMessage::UpdateAvailable { version: version.clone(), release_url };
            broadcast(&msg, window_shares).await;
        }
        Ok(None) => {
            info!("no update available");
            *dismissed.write().await = None;
        }
        Err(e) => {
            warn!("update check failed: {e}");
        }
    }
}

/// Manual check requested by the user.
///
/// Differs from [`run_check`] in two ways: it returns the result so the caller
/// can deliver inline feedback to the requester, and it ignores the dismissed
/// guard so an explicit click always re-broadcasts a still-relevant update.
async fn run_check_now(
    client: &reqwest::Client,
    window_shares: &WindowShares,
    dismissed: &Arc<RwLock<Option<String>>>,
    channel: UpdateChannel,
) -> UpdateCheckResultState {
    info!("manual update check requested");
    match check_for_update_with_retry(client, channel).await {
        Ok(Some((version, release_url))) => {
            // Manual checks always re-broadcast: the user explicitly asked, so
            // we surface the available version even if it was previously
            // dismissed. Update the tracker afterwards so subsequent periodic
            // ticks do not re-broadcast the same version.
            *dismissed.write().await = Some(version.clone());
            broadcast(
                &ServerMessage::UpdateAvailable {
                    version: version.clone(),
                    release_url: release_url.clone(),
                },
                window_shares,
            )
            .await;
            UpdateCheckResultState::UpdateAvailable { version, release_url }
        }
        Ok(None) => {
            *dismissed.write().await = None;
            UpdateCheckResultState::NoUpdate
        }
        Err(e) => {
            warn!("manual update check failed: {e}");
            UpdateCheckResultState::Failed { reason: format!("{e}") }
        }
    }
}

async fn run_install(client: &reqwest::Client, window_shares: &WindowShares) {
    info!("user triggered update — starting download");
    match try_install(client, window_shares).await {
        Ok((version, hot_reload_succeeded)) => {
            info!(%version, "update installed successfully");
            let state = if hot_reload_succeeded {
                UpdateProgressState::Completed { version }
            } else {
                UpdateProgressState::CompletedRestartRequired { version }
            };
            let msg = ServerMessage::UpdateProgress { state };
            broadcast(&msg, window_shares).await;
        }
        Err(e) => {
            error!("update install failed: {e}");
            let msg = ServerMessage::UpdateProgress {
                state: UpdateProgressState::Failed { reason: format!("{e}") },
            };
            broadcast(&msg, window_shares).await;
        }
    }
}

/// Runs all download/verify/install steps and returns the installed version string
/// and whether hot-reload succeeded. Broadcasts progress messages along the way
/// but returns errors to the caller.
async fn try_install(
    client: &reqwest::Client,
    window_shares: &WindowShares,
) -> Result<(String, bool), ScribeError> {
    let (asset_url, sig_url, version) = fetch_asset_urls(client).await?;

    broadcast(
        &ServerMessage::UpdateProgress { state: UpdateProgressState::Downloading },
        window_shares,
    )
    .await;

    let (asset_path, sig_path, stage) = download_both(client, &asset_url, &sig_url).await?;

    broadcast(
        &ServerMessage::UpdateProgress { state: UpdateProgressState::Verifying },
        window_shares,
    )
    .await;

    let verified_asset =
        run_blocking_install_step(move || verify_signature(&asset_path, &sig_path)).await?;

    broadcast(
        &ServerMessage::UpdateProgress { state: UpdateProgressState::Installing },
        window_shares,
    )
    .await;

    // The staging directory moves into the step with the asset: it must
    // outlive the install even if this task is dropped while the install is
    // still running, and it is removed when the install returns, as before.
    let hot_reload_succeeded = run_blocking_install_step(move || {
        let _stage = stage;
        install_update(&verified_asset)
    })
    .await?;

    Ok((version, hot_reload_succeeded))
}

/// Run one synchronous install stage on the blocking pool.
///
/// Verification reads the whole package into memory. The install then waits on
/// the polkit prompt and all of `dpkg` (Linux), or on the bundle swap and the
/// handoff poll (macOS). That is minutes, and it spans the hot handoff this
/// same process has to serve, so it must not park a Tokio worker. The updater
/// task still awaits the stage, which keeps installs one at a time.
async fn run_blocking_install_step<T, F>(step: F) -> Result<T, ScribeError>
where
    F: FnOnce() -> Result<T, ScribeError> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(step).await.map_err(|e| ScribeError::UpdateInstallFailed {
        reason: format!("install step did not run to completion: {e}"),
    })?
}

// ── Core update logic ─────────────────────────────────────────────

/// Fetches and deserialises the latest GitHub release.
async fn fetch_latest_release(client: &reqwest::Client) -> Result<GhRelease, ScribeError> {
    client
        .get(api_url())
        .send()
        .await
        .map_err(|e| ScribeError::UpdateCheckFailed { reason: format!("{e}") })?
        .error_for_status()
        .map_err(|e| ScribeError::UpdateCheckFailed { reason: format!("{e}") })?
        .json()
        .await
        .map_err(|e| ScribeError::UpdateCheckFailed { reason: format!("{e}") })
}

/// Checks GitHub releases API. Returns `Some((version, release_url))` if
/// a release newer than the running binary is available.
async fn check_for_update(
    client: &reqwest::Client,
    channel: UpdateChannel,
) -> Result<Option<(String, String)>, ScribeError> {
    if current_identity().is_dev() {
        return Ok(None);
    }

    let release = fetch_latest_release(client).await?;

    if release.draft || (release.prerelease && channel == UpdateChannel::Stable) {
        return Ok(None);
    }

    let remote_ver = parse_version(&release.tag_name)?;
    let local_ver = current_version()?;

    if remote_ver > local_ver {
        Ok(Some((release.tag_name.trim_start_matches('v').to_owned(), release.html_url)))
    } else {
        Ok(None)
    }
}

/// Fetches the latest release and returns `(asset_url, sig_url, version)`.
async fn fetch_asset_urls(
    client: &reqwest::Client,
) -> Result<(String, String, String), ScribeError> {
    let Some(asset_suffix) = asset_suffix() else {
        return Err(ScribeError::UpdateInstallFailed {
            reason: String::from("auto-update is disabled for scribe-dev installs"),
        });
    };

    let release = fetch_latest_release(client).await?;

    let asset = find_asset(&release.assets, asset_suffix).ok_or_else(|| {
        ScribeError::UpdateInstallFailed {
            reason: format!("no asset matching '{asset_suffix}' in release"),
        }
    })?;

    let sig = find_signature(&release.assets, &asset.name).ok_or_else(|| {
        ScribeError::UpdateInstallFailed {
            reason: format!("no .minisig for asset '{}'", asset.name),
        }
    })?;

    let version = release.tag_name.trim_start_matches('v').to_owned();
    Ok((asset.browser_download_url.clone(), sig.browser_download_url.clone(), version))
}

fn find_asset<'a>(assets: &'a [GhAsset], asset_suffix: &str) -> Option<&'a GhAsset> {
    assets.iter().find(|a| a.name.ends_with(asset_suffix))
}

fn find_signature<'a>(assets: &'a [GhAsset], asset_name: &str) -> Option<&'a GhAsset> {
    let sig_name = format!("{asset_name}.minisig");
    assets.iter().find(|a| a.name == sig_name)
}

fn create_update_stage() -> Result<UpdateDownloadStage, ScribeError> {
    let runtime_dir = scribe_common::socket::server_socket_path()
        .parent()
        .map_or_else(std::env::temp_dir, Path::to_path_buf);
    std::fs::create_dir_all(&runtime_dir).map_err(|e| ScribeError::Io { source: e })?;
    std::fs::set_permissions(&runtime_dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| ScribeError::Io { source: e })?;

    for _ in 0..16 {
        let stage_path = runtime_dir.join(format!("update-{}", uuid::Uuid::new_v4()));
        match std::fs::create_dir(&stage_path) {
            Ok(()) => {
                std::fs::set_permissions(&stage_path, std::fs::Permissions::from_mode(0o700))
                    .map_err(|e| ScribeError::Io { source: e })?;
                return Ok(UpdateDownloadStage { path: stage_path });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(ScribeError::Io { source: e }),
        }
    }

    Err(ScribeError::UpdateInstallFailed {
        reason: "could not create a unique update staging directory".to_owned(),
    })
}

fn asset_filename_from_url(url: &str) -> Result<String, ScribeError> {
    let raw = url
        .rsplit('/')
        .next()
        .and_then(|name| name.split(['?', '#']).next())
        .ok_or_else(|| ScribeError::UpdateInstallFailed { reason: "empty asset URL".into() })?;
    let filename = Path::new(raw)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty() && *name != "." && *name != "..")
        .ok_or_else(|| ScribeError::UpdateInstallFailed {
            reason: format!("invalid asset filename in URL: {url}"),
        })?;
    Ok(filename.to_owned())
}

/// Downloads a URL to a private staging directory and returns the path.
async fn download_asset(
    client: &reqwest::Client,
    url: &str,
    stage: &UpdateDownloadStage,
    max_bytes: u64,
) -> Result<PathBuf, ScribeError> {
    use futures_util::StreamExt as _;
    use tokio::io::AsyncWriteExt as _;

    let dest = stage.path.join(asset_filename_from_url(url)?);

    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| ScribeError::UpdateInstallFailed { reason: format!("{e}") })?
        .error_for_status()
        .map_err(|e| ScribeError::UpdateInstallFailed { reason: format!("{e}") })?;

    if let Some(len) = response.content_length()
        && len > max_bytes
    {
        return Err(ScribeError::UpdateInstallFailed {
            reason: format!("update asset too large: {len} bytes (max {max_bytes})"),
        });
    }

    let std_file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&dest)
        .map_err(|e| ScribeError::Io { source: e })?;
    let mut file = tokio::fs::File::from_std(std_file);

    let mut stream = response.bytes_stream();
    let mut downloaded = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk =
            chunk.map_err(|e| ScribeError::UpdateInstallFailed { reason: format!("{e}") })?;
        downloaded = downloaded
            .checked_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX))
            .ok_or_else(|| ScribeError::UpdateInstallFailed {
                reason: "update asset size overflowed".to_owned(),
            })?;
        if downloaded > max_bytes {
            return Err(ScribeError::UpdateInstallFailed {
                reason: format!("update asset too large: {downloaded} bytes (max {max_bytes})"),
            });
        }
        file.write_all(&chunk).await.map_err(|e| ScribeError::Io { source: e })?;
    }

    file.flush().await.map_err(|e| ScribeError::Io { source: e })?;

    Ok(dest)
}

/// Download the asset and its signature file concurrently.
async fn download_both(
    client: &reqwest::Client,
    asset_url: &str,
    sig_url: &str,
) -> Result<(PathBuf, PathBuf, UpdateDownloadStage), ScribeError> {
    let stage = create_update_stage()?;
    let (asset_res, sig_res) = tokio::join!(
        download_asset(client, asset_url, &stage, MAX_UPDATE_DOWNLOAD_BYTES),
        download_asset(client, sig_url, &stage, MAX_SIGNATURE_BYTES)
    );
    Ok((asset_res?, sig_res?, stage))
}

fn verify_signature(asset_path: &Path, sig_path: &Path) -> Result<VerifiedAsset, ScribeError> {
    let pk = minisign_verify::PublicKey::from_base64(MINISIGN_PUBLIC_KEY)
        .map_err(|e| ScribeError::UpdateInstallFailed { reason: format!("bad public key: {e}") })?;

    let sig_bytes = read_staged_file(sig_path, MAX_SIGNATURE_BYTES)?;
    let sig =
        minisign_verify::Signature::decode(&String::from_utf8_lossy(&sig_bytes)).map_err(|e| {
            ScribeError::UpdateInstallFailed { reason: format!("bad signature file: {e}") }
        })?;

    let mut asset_file = open_staged_file(asset_path)?;
    let asset_bytes = read_open_file(&mut asset_file, MAX_UPDATE_DOWNLOAD_BYTES)?;
    pk.verify(&asset_bytes, &sig, false).map_err(|e| ScribeError::UpdateInstallFailed {
        reason: format!("signature mismatch: {e}"),
    })?;

    #[cfg(target_os = "linux")]
    {
        use std::io::{Seek as _, SeekFrom};

        asset_file.seek(SeekFrom::Start(0)).map_err(|e| ScribeError::Io { source: e })?;
        drop(std::fs::remove_file(asset_path));
        drop(std::fs::remove_file(sig_path));
        Ok(VerifiedAsset { fd: asset_file })
    }

    #[cfg(not(target_os = "linux"))]
    {
        Ok(VerifiedAsset { path: asset_path.to_path_buf() })
    }
}

fn open_staged_file(path: &Path) -> Result<std::fs::File, ScribeError> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| ScribeError::Io { source: e })?;
    let metadata = file.metadata().map_err(|e| ScribeError::Io { source: e })?;
    if !metadata.is_file() {
        return Err(ScribeError::UpdateInstallFailed {
            reason: format!("update path is not a regular file: {}", path.display()),
        });
    }
    Ok(file)
}

fn read_staged_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>, ScribeError> {
    let mut file = open_staged_file(path)?;
    read_open_file(&mut file, max_bytes)
}

fn read_open_file(file: &mut std::fs::File, max_bytes: u64) -> Result<Vec<u8>, ScribeError> {
    use std::io::Read as _;

    let len = file.metadata().map_err(|e| ScribeError::Io { source: e })?.len();
    if len > max_bytes {
        return Err(ScribeError::UpdateInstallFailed {
            reason: format!("update file too large: {len} bytes (max {max_bytes})"),
        });
    }

    let capacity = usize::try_from(len).unwrap_or(usize::MAX);
    let mut bytes = Vec::with_capacity(capacity);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| ScribeError::Io { source: e })?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(ScribeError::UpdateInstallFailed {
            reason: format!("update file exceeded max size {max_bytes}"),
        });
    }
    Ok(bytes)
}

#[cfg(target_os = "linux")]
fn install_update(asset: &VerifiedAsset) -> Result<bool, ScribeError> {
    use std::os::fd::AsRawFd as _;

    let runtime_dir = scribe_common::socket::server_socket_path()
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| ScribeError::UpdateInstallFailed {
        reason: String::from("server socket path has no runtime directory"),
    })?;
    std::fs::create_dir_all(&runtime_dir).map_err(|e| ScribeError::Io { source: e })?;

    let defer_flag = runtime_dir.join(DEFER_COLD_RESTART_FLAG);
    for stale in [RESTART_REQUIRED_FLAG, TAKEOVER_UNCONFIRMED_FLAG] {
        drop(std::fs::remove_file(runtime_dir.join(stale)));
    }
    std::fs::write(&defer_flag, b"").map_err(|e| ScribeError::Io { source: e })?;

    let verified_fd_path = format!("/proc/{}/fd/{}", std::process::id(), asset.fd.as_raw_fd());
    let status =
        match std::process::Command::new("pkexec").args(["dpkg", "-i", &verified_fd_path]).status()
        {
            Ok(status) => status,
            Err(e) => {
                drop(std::fs::remove_file(&defer_flag));
                return Err(ScribeError::UpdateInstallFailed {
                    reason: format!("failed to launch pkexec dpkg: {e}"),
                });
            }
        };
    drop(std::fs::remove_file(&defer_flag));

    if status.success() {
        installed_outcome(&runtime_dir)
    } else {
        Err(ScribeError::UpdateInstallFailed {
            reason: format!(
                "pkexec dpkg -i exited with {status}; \
                 ensure policykit is installed and the user is authorized"
            ),
        })
    }
}

/// What a package install that succeeded did to this server, from the flags
/// postinst leaves: whether it needs no cold restart, or an error when the new
/// server has not confirmed its takeover. No flag is a success, a server that
/// was left running because nothing in it changed included.
#[cfg(target_os = "linux")]
fn installed_outcome(runtime_dir: &Path) -> Result<bool, ScribeError> {
    let take_flag = |name| std::fs::remove_file(runtime_dir.join(name)).is_ok();
    if take_flag(TAKEOVER_UNCONFIRMED_FLAG) {
        return Err(ScribeError::UpdateInstallFailed {
            reason: String::from(
                "the package is installed, but the new server has not finished taking over. \
                 The previous one is still running. Do not restart Scribe: that could close \
                 every session",
            ),
        });
    }
    Ok(!take_flag(RESTART_REQUIRED_FLAG))
}

#[cfg(target_os = "macos")]
fn install_update(asset: &VerifiedAsset) -> Result<bool, ScribeError> {
    use macos_install::{SwapPaths, SystemHost, swap_bundle_from_dmg};

    let app_bundle_path = current_app_bundle_path()?;
    let prev_path = app_bundle_path.with_extension("app.prev");
    let mount_point = update_mount_point(&asset.path)?;

    // Capture exact pre-install client PIDs. A new-bundle relay receives this
    // set before the server handoff and never targets helpers started later.
    let clients = tracked_client_processes(current_identity().client_binary_name())
        .map_err(|reason| ScribeError::UpdateInstallFailed { reason })?;

    // Mount, replace the bundle, roll back on failure, and always detach.
    let backup_existed = swap_bundle_from_dmg(
        &mut SystemHost,
        &SwapPaths {
            dmg: &asset.path,
            mount_point: &mount_point,
            bundle_name: current_identity().app_bundle_name(),
            app_bundle: &app_bundle_path,
            prev_bundle: &prev_path,
        },
    )
    .map_err(|reason| ScribeError::UpdateInstallFailed { reason })?
    .backup_existed;

    let changed = changed_binaries(backup_existed, &prev_path, &app_bundle_path);
    let launch_agents_changed = !backup_existed
        || macos_restart::launch_agent_paths(&prev_path, current_identity())
            .into_iter()
            .zip(macos_restart::launch_agent_paths(&app_bundle_path, current_identity()))
            .any(|(old, new)| file_hash_differs(&old, &new));

    // Remove the backup now that hash comparison is complete (best-effort).
    if backup_existed && let Err(e) = std::fs::remove_dir_all(&prev_path) {
        warn!("failed to remove .app.prev backup: {e}");
    }

    let server_launch_changed =
        *changed.get("scribe-server").unwrap_or(&true) || launch_agents_changed;
    if *changed.get("scribe-client").unwrap_or(&true) && !clients.is_empty() {
        let relay_exe = macos_restart::client_executable(
            &app_bundle_path,
            current_identity().client_binary_name(),
        );
        spawn_client_relaunch_relay(
            &relay_exe,
            server_launch_changed.then_some(std::process::id()),
            &clients,
        )?;
    }
    let hot_reload_succeeded = if server_launch_changed {
        let registration_exe = macos_restart::client_executable(
            &app_bundle_path,
            current_identity().client_binary_name(),
        );
        restart_server_in_place(&registration_exe)?
    } else {
        info!("server binary and LaunchAgent definitions unchanged — skipping server restart");
        true
    };

    if !hot_reload_succeeded {
        info!("macOS update requires a deferred cold restart; skipping client relaunch");
        return Ok(false);
    }

    Ok(hot_reload_succeeded)
}

/// PIDs owned by this user whose process name exactly matches `name`.
#[cfg(target_os = "macos")]
fn named_process_pids(name: &str) -> Result<Vec<u32>, String> {
    let uid = scribe_common::socket::current_uid().to_string();
    let output = std::process::Command::new("pgrep")
        .args(["-U", uid.as_str(), "-x", name])
        .output()
        .map_err(|error| format!("failed to list {name} processes: {error}"))?;
    if !output.status.success() {
        return if output.status.code() == Some(1) {
            Ok(Vec::new())
        } else {
            Err(format!("pgrep for {name} exited with {}", output.status))
        };
    }
    Ok(output
        .stdout
        .split(|byte| *byte == b'\n')
        .filter_map(|line| std::str::from_utf8(line).ok()?.trim().parse::<u32>().ok())
        .collect())
}

#[cfg(target_os = "macos")]
fn tracked_client_processes(
    name: &str,
) -> Result<Vec<scribe_common::macos_launchd::TrackedClient>, String> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

    let pids = named_process_pids(name)?;
    let sys_pids = pids.iter().map(|pid| Pid::from_u32(*pid)).collect::<Vec<_>>();
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&sys_pids),
        true,
        ProcessRefreshKind::nothing(),
    );
    Ok(pids
        .into_iter()
        .filter_map(|pid| {
            system.process(Pid::from_u32(pid)).map(|process| {
                scribe_common::macos_launchd::TrackedClient {
                    pid,
                    start_time_secs: process.start_time(),
                }
            })
        })
        .collect())
}

/// Which shipped binaries differ from the pre-update backup.
///
/// A fresh install has no backup to compare against, so every binary counts as
/// changed and nothing is skipped.
#[cfg(target_os = "macos")]
fn changed_binaries(
    backup_existed: bool,
    prev_path: &Path,
    app_bundle_path: &Path,
) -> HashMap<&'static str, bool> {
    let mut changed = HashMap::new();
    for name in ["scribe-server", "scribe-client"] {
        let differs = if backup_existed {
            file_hash_differs(
                &prev_path.join("Contents/MacOS").join(name),
                &app_bundle_path.join("Contents/MacOS").join(name),
            )
        } else {
            true
        };
        changed.insert(name, differs);
    }
    changed
}

/// Wait until ACK completed and the replacement reached serving readiness.
#[cfg(target_os = "macos")]
fn wait_for_handoff(
    replacement: scribe_common::macos_launchd::LaunchdSlot,
    previous_replacement_owner: Option<u32>,
) -> bool {
    let handoff_path = scribe_common::socket::handoff_socket_path();
    let deadline = std::time::Instant::now() + HOT_RELOAD_HANDOFF_TIMEOUT;
    while std::time::Instant::now() < deadline {
        let replacement_ready =
            scribe_common::macos_launchd::active_slot_owner(current_identity(), replacement)
                .is_some_and(|pid| Some(pid) != previous_replacement_owner);
        if !handoff_path.exists() && replacement_ready {
            return true;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    warn!(timeout_secs = HOT_RELOAD_HANDOFF_TIMEOUT.as_secs(), "hot-reload handoff timed out");
    false
}

/// Starts the replacement server in upgrade mode and reports whether its
/// zero-downtime handoff completed.
#[cfg(target_os = "macos")]
fn restart_server_in_place(registration_exe: &Path) -> Result<bool, ScribeError> {
    let current = macos_restart::current_slot(std::env::args());
    let replacement = macos_restart::replacement_slot(current);
    let previous_replacement_owner =
        scribe_common::macos_launchd::active_slot_owner(current_identity(), replacement);
    info!(
        exe = %registration_exe.display(),
        current_slot = current.name(),
        replacement_slot = replacement.name(),
        "activating replacement launchd slot"
    );
    let registration_arg = macos_restart::registration_argument(current);
    let output = std::process::Command::new(registration_exe)
        .arg(&registration_arg)
        .output()
        .map_err(|error| ScribeError::UpdateInstallFailed {
            reason: format!(
                "could not start replacement launchd registration helper {}: {error}",
                registration_exe.display()
            ),
        })?;
    if output.status.success() {
        return Ok(wait_for_handoff(replacement, previous_replacement_owner));
    }

    Err(ScribeError::UpdateInstallFailed {
        reason: format!(
            "replacement launchd registration helper {} exited with {}; stdout: {}; stderr: {}",
            registration_exe.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    })
}

/// Start a new-bundle relay that survives the old server's handoff exit.
#[cfg(target_os = "macos")]
fn spawn_client_relaunch_relay(
    relay_exe: &Path,
    old_server_pid: Option<u32>,
    clients: &[scribe_common::macos_launchd::TrackedClient],
) -> Result<(), ScribeError> {
    use std::process::Stdio;

    let argument = macos_restart::client_relaunch_argument(old_server_pid, clients);
    std::process::Command::new(relay_exe)
        .arg(&argument)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
        .map_err(|error| ScribeError::UpdateInstallFailed {
            reason: format!(
                "could not start client relaunch relay {}: {error}",
                relay_exe.display()
            ),
        })
}

/// Returns `true` if the two files have different content (or if either cannot be read).
/// Safety-first: any failure to compare is treated as "changed".
#[cfg(target_os = "macos")]
fn file_hash_differs(old_path: &Path, new_path: &Path) -> bool {
    use sha2::{Digest, Sha256};
    let hash_file = |path: &Path| -> Option<[u8; 32]> {
        let data = std::fs::read(path).ok()?;
        Some(Sha256::digest(&data).into())
    };
    match (hash_file(old_path), hash_file(new_path)) {
        (Some(old), Some(new)) => old != new,
        _ => true,
    }
}

#[cfg(target_os = "macos")]
fn current_app_bundle_path() -> Result<PathBuf, ScribeError> {
    let exe = std::env::current_exe().map_err(|e| ScribeError::UpdateInstallFailed {
        reason: format!("failed to resolve current executable path: {e}"),
    })?;
    exe.ancestors()
        .find(|path| path.extension().is_some_and(|ext| ext == "app"))
        .map(Path::to_path_buf)
        .ok_or_else(|| ScribeError::UpdateInstallFailed {
            reason: format!("current executable is not inside an app bundle: {}", exe.display()),
        })
}

/// Creates the directory the update DMG mounts on.
///
/// It lives inside the private staging directory that already holds the
/// verified asset, so the volume never enters the shared `/Volumes` namespace
/// (where a second mount of the same volume name would land at
/// `/Volumes/<name> 1`) and the mount point is removed with the stage.
#[cfg(target_os = "macos")]
fn update_mount_point(asset_path: &Path) -> Result<PathBuf, ScribeError> {
    let stage_dir = asset_path.parent().ok_or_else(|| ScribeError::UpdateInstallFailed {
        reason: format!("verified asset has no staging directory: {}", asset_path.display()),
    })?;
    let mount_point = stage_dir.join("mnt");
    std::fs::create_dir_all(&mount_point).map_err(|e| ScribeError::Io { source: e })?;
    Ok(mount_point)
}

fn parse_version(tag: &str) -> Result<semver::Version, ScribeError> {
    let stripped = tag.trim_start_matches('v');
    semver::Version::parse(stripped)
        .map_err(|e| ScribeError::UpdateCheckFailed { reason: format!("bad version '{tag}': {e}") })
}

fn current_version() -> Result<semver::Version, ScribeError> {
    semver::Version::parse(env!("CARGO_PKG_VERSION")).map_err(|error| {
        ScribeError::UpdateCheckFailed {
            reason: format!("invalid CARGO_PKG_VERSION '{}': {error}", env!("CARGO_PKG_VERSION")),
        }
    })
}

/// Tell reconnecting clients that the upgrade finished.
///
/// The predecessor could not: on a successful hot reload it exits inside
/// `install_update` while the handoff completes, so its terminal
/// `UpdateProgress` broadcast is never sent and the client sits on a stale
/// progress label. Ownership of the report belongs to the survivor — the same
/// rule nginx follows when the new master takes over, and Sparkle when the
/// relaunched app reports for the installer that replaced it.
///
/// A no-op on a normal (non-upgrade) startup.
pub async fn announce_upgrade_completion(window_shares: WindowShares) {
    let Some(version) = post_upgrade::pending_version() else {
        return;
    };

    // Clients reconnect a moment after the handoff, so wait for one rather
    // than announcing into an empty room. Bounded: a client that never comes
    // back must not hold this task open.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline
        && crate::ipc_server::connected_local_window_writers(&window_shares).await.is_empty()
    {
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    info!(%version, "announcing completed upgrade to reconnected clients");
    broadcast(
        &ServerMessage::UpdateProgress { state: UpdateProgressState::Completed { version } },
        &window_shares,
    )
    .await;
}

// ── Broadcast helper ──────────────────────────────────────────────

async fn broadcast(msg: &ServerMessage, window_shares: &WindowShares) {
    // Update state describes this machine's install, so only this machine's
    // own windows hear it. A peer shown the notice would offer to update, or
    // cold-restart, the machine it sits at instead.
    for writer in crate::ipc_server::connected_local_window_writers(window_shares).await {
        crate::ipc_server::send_message(&writer, msg).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An install stage blocks for minutes and spans the hot handoff this
    /// process serves, so the runtime must keep running tasks meanwhile. On
    /// this single-threaded test runtime a stage run inline would never see
    /// the signal that only another task can send.
    #[tokio::test]
    async fn an_install_stage_leaves_the_runtime_free_to_run_other_tasks() {
        let (served, waiting) = std::sync::mpsc::channel::<()>();
        tokio::spawn(async move { served.send(()).is_ok() });

        let stage = run_blocking_install_step(move || {
            waiting
                .recv_timeout(Duration::from_secs(5))
                .map_err(|e| ScribeError::UpdateInstallFailed { reason: e.to_string() })
        });

        assert!(stage.await.is_ok(), "the runtime stalled behind the install stage");
    }

    /// The server that runs the install survives it in three cases, and only
    /// postinst can tell them apart. A takeover that is not confirmed is
    /// neither "Updated!" nor an offer to restart.
    // @lat: [[server#Server#Updater#Install Flow]]
    #[cfg(target_os = "linux")]
    #[test]
    fn an_unconfirmed_takeover_is_not_a_completed_update() {
        let dir = std::env::temp_dir().join(format!("scribe-outcome-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let after = |flag: Option<&str>| {
            if let Some(flag) = flag {
                std::fs::write(dir.join(flag), b"").unwrap();
            }
            let outcome = installed_outcome(&dir);
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "{flag:?} was left behind");
            outcome.ok()
        };

        assert_eq!(after(None), Some(true), "an unchanged server is a success");
        assert_eq!(after(Some(RESTART_REQUIRED_FLAG)), Some(false));
        assert_eq!(after(Some(TAKEOVER_UNCONFIRMED_FLAG)), None);
        std::fs::remove_dir(&dir).unwrap();
    }

    fn update_settings(enabled: bool, check_interval_secs: u64) -> UpdateConfig {
        UpdateConfig { enabled, check_interval_secs, channel: UpdateChannel::Stable }
    }

    /// A reload hands the running task new `[update]` settings, and settings
    /// equal to the ones in force are not a change, so reloading some other
    /// setting never disturbs the schedule.
    #[tokio::test]
    async fn a_reload_reaches_the_updater_only_when_its_settings_changed() {
        let (install, _install_rx) = tokio::sync::mpsc::channel(1);
        let (dismiss, _dismiss_rx) = tokio::sync::mpsc::channel(1);
        let (check, _check_rx) = tokio::sync::mpsc::channel(1);
        let (settings, mut seen) = tokio::sync::watch::channel(update_settings(false, 86_400));
        let handle = UpdaterHandle { install, dismiss, check, settings };

        handle.reconfigure(&update_settings(false, 86_400));
        assert!(!seen.has_changed().expect("sender alive"), "same settings are not a change");

        handle.reconfigure(&update_settings(true, 86_400));
        assert!(seen.has_changed().expect("sender alive"));
        assert!(seen.borrow_and_update().enabled, "polling is back on without a restart");

        let beta = UpdateConfig { channel: UpdateChannel::Beta, ..update_settings(true, 86_400) };
        handle.reconfigure(&beta);
        assert_eq!(seen.borrow_and_update().channel, UpdateChannel::Beta);
    }

    /// With polling off and the handle dropped, every branch of the loop's
    /// `select!` is disabled. The task has to end there; it used to panic.
    #[tokio::test]
    async fn the_updater_task_ends_once_its_handle_is_gone_and_polling_is_off() {
        let (install, install_rx) = tokio::sync::mpsc::channel(1);
        let (dismiss, dismiss_rx) = tokio::sync::mpsc::channel(1);
        let (check, check_rx) = tokio::sync::mpsc::channel(1);
        let (settings, settings_rx) = tokio::sync::watch::channel(update_settings(false, 86_400));
        let receivers = UpdaterReceivers {
            install: install_rx,
            dismiss: dismiss_rx,
            check: check_rx,
            settings: settings_rx,
        };
        drop(UpdaterHandle { install, dismiss, check, settings });

        let task = tokio::spawn(run_updater_select_loop(
            crate::ipc_server::new_window_shares(),
            receivers,
            http_client().clone(),
        ));
        let ended = tokio::time::timeout(Duration::from_secs(5), task).await;
        assert!(matches!(ended, Ok(Ok(()))), "the task must end cleanly: {ended:?}");
    }

    /// Turning polling on, or changing its interval, starts the schedule over;
    /// turning it off or switching channel leaves the schedule alone.
    #[test]
    fn only_enabling_or_a_new_interval_restarts_the_schedule() {
        let off = update_settings(false, 86_400);
        let on = update_settings(true, 86_400);
        assert!(restarts_schedule(&off, &on));
        assert!(restarts_schedule(&on, &update_settings(true, 3_600)));
        assert!(!restarts_schedule(&on, &off));
        assert!(!restarts_schedule(&on, &on));
        let beta = UpdateConfig { channel: UpdateChannel::Beta, ..on.clone() };
        assert!(!restarts_schedule(&on, &beta));
    }

    /// A stage that dies must surface as a failed install, not take the
    /// updater task down with it.
    #[tokio::test]
    async fn an_install_stage_that_panics_is_reported_as_a_failed_install() {
        let outcome = run_blocking_install_step::<(), _>(|| panic!("stage died")).await;

        assert!(matches!(outcome, Err(ScribeError::UpdateInstallFailed { .. })));
    }
}
