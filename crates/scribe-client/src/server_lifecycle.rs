//! Local `scribe-server` lifecycle management for the GPUI client.
//!
//! The client owns starting, refreshing, and cold-restarting the per-user
//! server it talks to over the local IPC socket. Ported from the legacy
//! client's `ipc_client.rs` server-lifecycle helpers:
//!
//! - **Auto-start:** [`connect_or_start_server`] connects to the socket, or
//!   starts the platform service manager and waits for the socket to appear.
//! - **Stale-server refresh:** [`stale_server_reason`] is the pure decision
//!   that flags a connected server whose on-disk binary drifted (different
//!   path, or rebuilt after the running process started) so the caller can
//!   request a refresh.
//! - **Cold-restart recovery:** [`cold_restart`] stops the service, stops
//!   surviving server processes, clears stale socket files only once none is
//!   left, and starts a fresh server when a wedged server holds the lock but
//!   its accept loop is dead. Each platform supplies the steps through a
//!   [`ColdRestartHost`]; the order and the survivor rule exist once.
//!
//! The IPC protocol and server binary are frozen; this module only spawns and
//! signals the existing server.

use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use scribe_common::app::current_identity;
#[cfg(any(target_os = "macos", test))]
use scribe_common::macos_launchd;
use scribe_common::macos_launchd::LaunchdSlot;
use scribe_common::socket::{handoff_socket_path, server_socket_path};

/// Maximum time to wait for a freshly started server to accept connections.
pub const SERVER_STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
/// Detached client mode that completes an approved destructive update fallback.
pub const FINISH_UPDATE_RESTART_ARG: &str = "--finish-update-restart";
/// One-shot relay mode used by the macOS updater after swapping the app bundle.
pub const RELAUNCH_CLIENTS_ARG_PREFIX: &str =
    scribe_common::macos_launchd::RELAUNCH_CLIENTS_ARG_PREFIX;
use scribe_common::macos_launchd::TrackedClient;
/// Maximum time to wait for a hot-reloaded macOS server to take over.
#[cfg(target_os = "macos")]
const SERVER_REFRESH_TIMEOUT: Duration = Duration::from_secs(30);
/// Poll interval while waiting for the server socket to become connectable.
pub const SERVER_RETRY_INTERVAL: Duration = Duration::from_millis(100);
/// How long a client gets to exit after SIGTERM before an update gives up on
/// it. SIGTERM makes every window flush its restore state first, so this is
/// that flush's budget. Debian `postinst` gives a client the same time before
/// it escalates (`CLIENT_STOP_WAIT_ATTEMPTS` polls of 200 ms).
#[cfg(any(target_os = "linux", target_os = "macos"))]
const CLIENT_EXIT_TIMEOUT: Duration = Duration::from_secs(10);

/// Snapshot of a connected server process, used by [`stale_server_reason`].
#[derive(Debug, Clone)]
pub struct ConnectedServerInfo {
    /// Peer PID of the connected server.
    pub pid: i32,
    /// Resolved executable path of the running server, if known.
    pub exe_path: Option<PathBuf>,
    /// Process start time in seconds since the Unix epoch, if known.
    pub start_time_secs: Option<u64>,
    /// launchd slot named by the process command line, when present.
    pub launchd_slot: Option<LaunchdSlot>,
    /// Whether the process command line was available for slot inspection.
    pub command_line_observed: bool,
}

/// A live local connection plus any deferred destructive action it requires.
pub struct ServerConnection {
    pub stream: tokio::net::UnixStream,
    pub cold_restart_required: bool,
}

/// Failure to establish a local server connection.
#[derive(Debug)]
pub struct ServerConnectError {
    pub reason: String,
    pub cold_restart_required: bool,
}

impl std::fmt::Display for ServerConnectError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.reason)
    }
}

impl std::error::Error for ServerConnectError {}

/// Canonicalize both paths (falling back to the literal path) and compare.
fn same_file_path(left: &Path, right: &Path) -> bool {
    let left = left.canonicalize().unwrap_or_else(|_| left.to_path_buf());
    let right = right.canonicalize().unwrap_or_else(|_| right.to_path_buf());
    left == right
}

/// Installed-file freshness time in whole seconds since the Unix epoch.
///
/// macOS installer copies can preserve a release artifact's modification time.
/// Its inode change time still advances on replacement, so macOS takes the
/// later value; other platforms retain the existing modification-time rule.
#[must_use]
pub fn file_change_epoch_secs(path: &Path) -> Option<u64> {
    let metadata = std::fs::metadata(path).ok()?;
    #[cfg(target_os = "macos")]
    let changed = {
        use std::os::unix::fs::MetadataExt as _;

        u64::try_from(metadata.ctime()).ok().map(|seconds| {
            let nanoseconds = u32::try_from(metadata.ctime_nsec()).unwrap_or(0);
            UNIX_EPOCH + Duration::new(seconds, nanoseconds)
        })
    };
    #[cfg(not(target_os = "macos"))]
    let changed = None;
    latest_file_change_epoch_secs(metadata.modified().ok(), changed)
}

fn latest_file_change_epoch_secs(
    modified: Option<std::time::SystemTime>,
    changed: Option<std::time::SystemTime>,
) -> Option<u64> {
    [modified, changed]
        .into_iter()
        .flatten()
        .max()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs())
}

/// Decide whether a connected server is stale relative to the installed binary.
///
/// A server is stale when either its executable path differs from the installed
/// one (a new install landed at a different location), or the installed binary
/// was modified after the running process started (an in-place rebuild). Pure
/// and platform-neutral so the decision is unit-tested without a live socket.
#[must_use]
pub fn stale_server_reason(
    running: &ConnectedServerInfo,
    installed_server_exe: &Path,
    installed_modified_secs: Option<u64>,
) -> Option<String> {
    if let Some(exe_path) =
        running.exe_path.as_deref().filter(|path| !same_file_path(path, installed_server_exe))
    {
        return Some(format!(
            "running server path {} differs from installed {}",
            exe_path.display(),
            installed_server_exe.display()
        ));
    }

    match (running.start_time_secs, installed_modified_secs) {
        (Some(start_time), Some(modified)) if modified > start_time => Some(format!(
            "installed server binary modified at {modified} after running server started at {start_time}"
        )),
        _ => None,
    }
}

/// Explain why connecting to `socket_path` failed, in the terms the user has to
/// act on.
///
/// The distinction that matters is *missing* versus *stale*: no socket file at
/// all means no server has ever run for this user, while a socket file that
/// refuses connections is the leftover of a server that died without unlinking
/// it — the case that used to present as an unexplained "connection refused".
/// Pure so both branches are unit-tested without a live socket.
#[must_use]
pub fn socket_failure_reason(socket_path: &Path, error: &std::io::Error) -> String {
    let path = socket_path.display();
    match error.kind() {
        std::io::ErrorKind::NotFound => {
            format!("no server socket at {path}; no scribe-server is running for this user")
        }
        std::io::ErrorKind::ConnectionRefused => format!(
            "stale server socket at {path}: the file exists but nothing is listening on it \
             (a previous scribe-server exited without removing it)"
        ),
        std::io::ErrorKind::PermissionDenied => {
            format!("no permission to connect to the server socket at {path}")
        }
        _ => format!("cannot connect to the server socket at {path}: {error}"),
    }
}

/// Connect to the local server socket, starting the server if it is not yet
/// running and waiting up to [`SERVER_STARTUP_TIMEOUT`] for it to accept.
///
/// A failed first connect is diagnosed through [`socket_failure_reason`] before
/// the autostart is attempted, and that diagnosis is carried into the returned
/// error when the autostart itself fails — so a wedged socket is named in the
/// window-status log rather than surfacing as a bare `systemctl` exit code.
///
/// # Errors
/// Returns an error when the server cannot be started or does not become
/// connectable before the timeout.
pub async fn connect_or_start_server(
    socket_path: &Path,
) -> Result<ServerConnection, ServerConnectError> {
    let refusal = match tokio::net::UnixStream::connect(socket_path).await {
        Ok(stream) => {
            #[cfg(target_os = "macos")]
            match refresh_stale_connected_server(&stream) {
                Ok(Some(refresh)) => {
                    if !refresh.started {
                        tracing::warn!(reason = %refresh.reason, "warm refresh could not start");
                        return Ok(ServerConnection { stream, cold_restart_required: false });
                    }
                    drop(stream);
                    tracing::info!(
                        old_pid = refresh.old_pid,
                        reason = %refresh.reason,
                        "waiting for refreshed scribe-server"
                    );
                    return wait_for_refreshed_server(
                        socket_path,
                        refresh.old_pid,
                        SERVER_REFRESH_TIMEOUT,
                    )
                    .await;
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(
                        %error,
                        "failed to verify running server freshness; using existing connection"
                    );
                }
            }
            return Ok(ServerConnection { stream, cold_restart_required: false });
        }
        Err(error) => socket_failure_reason(socket_path, &error),
    };

    tracing::info!(%refusal, "server not running, starting scribe-server");
    platform_start_server().map_err(|error| ServerConnectError {
        cold_restart_required: error.cold_restart_required,
        reason: format!("{refusal}; autostart failed: {}", error.reason),
    })?;

    wait_for_server_connection(socket_path, SERVER_STARTUP_TIMEOUT).await.map_err(|error| {
        ServerConnectError {
            cold_restart_required: error.cold_restart_required,
            reason: format!("{refusal}; after autostart: {}", error.reason),
        }
    })
}

/// Snapshot the server process on the far end of a connected socket.
///
/// The peer PID comes from the kernel (`SO_PEERCRED` on Linux, `getpeereid`'s
/// PID equivalent elsewhere via `sysinfo`), so it names the process actually
/// serving this connection rather than whatever the pid file claims.
///
/// # Errors
/// Returns an error when the peer credentials cannot be read.
pub fn connected_server_info(
    stream: &tokio::net::UnixStream,
) -> Result<ConnectedServerInfo, String> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    #[cfg(target_os = "macos")]
    let pid = peer_pid_of(stream)?;
    #[cfg(not(target_os = "macos"))]
    let pid = {
        let cred =
            stream.peer_cred().map_err(|e| format!("failed to read server peer cred: {e}"))?;
        cred.pid().ok_or_else(|| String::from("server peer cred carried no pid"))?
    };

    let sys_pid = Pid::from(usize::try_from(pid).unwrap_or(0));
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[sys_pid]),
        true,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::Always).with_cmd(UpdateKind::Always),
    );
    let process = system.process(sys_pid);
    let command_line_observed = process.is_some_and(|process| !process.cmd().is_empty());
    Ok(ConnectedServerInfo {
        pid,
        exe_path: process.and_then(|proc| proc.exe()).map(Path::to_path_buf),
        start_time_secs: process.map(sysinfo::Process::start_time),
        launchd_slot: process.and_then(|process| {
            LaunchdSlot::from_args(process.cmd().iter().map(|arg| arg.to_string_lossy()))
        }),
        command_line_observed,
    })
}

/// The `scribe-server` binary installed next to this client executable.
///
/// The client and the server ship in the same package, so the sibling path is
/// the installed server by construction — that is what a running server is held
/// up against by [`stale_server_reason`].
///
/// # Errors
/// Returns an error when this process's own executable path is unknown.
pub fn installed_server_exe() -> Result<PathBuf, String> {
    let client_exe =
        std::env::current_exe().map_err(|e| format!("cannot resolve client exe: {e}"))?;
    Ok(installed_bundle_executable(&client_exe, current_identity().server_binary_name()))
}

/// Resolve a shipped executable from the installed app rather than a renamed
/// `.app.prev` bundle that may still own the running process image.
fn installed_bundle_executable(current_exe: &Path, binary_name: &str) -> PathBuf {
    if let Some(previous_bundle) = current_exe.ancestors().find(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".app.prev"))
    }) {
        return previous_bundle.with_extension("").join("Contents/MacOS").join(binary_name);
    }

    current_exe.with_file_name(binary_name)
}

fn installed_client_exe() -> Result<PathBuf, String> {
    let current_exe = std::env::current_exe()
        .map_err(|error| format!("cannot resolve client executable: {error}"))?;
    Ok(installed_bundle_executable(&current_exe, current_identity().client_binary_name()))
}

/// Diagnose the server on the far end of a live connection.
///
/// Returns the human-readable staleness reason when the connected server no
/// longer matches the installed binary, and `None` when it is current or the
/// comparison cannot be made. Never fails the caller: a client that cannot read
/// `/proc` still works, it just cannot warn.
#[must_use]
pub fn connected_server_staleness(stream: &tokio::net::UnixStream) -> Option<String> {
    let installed = installed_server_exe()
        .inspect_err(|error| tracing::debug!(%error, "cannot locate the installed server binary"))
        .ok()?;
    let running = connected_server_info(stream)
        .inspect_err(|error| tracing::debug!(%error, "cannot inspect the connected server"))
        .ok()?;
    let installed_modified = file_change_epoch_secs(&installed);
    let reason = stale_server_reason(&running, &installed, installed_modified)?;
    tracing::warn!(pid = running.pid, %reason, "connected scribe-server is stale");
    Some(reason)
}

/// Poll the socket until it accepts a connection or `timeout` elapses.
///
/// # Errors
/// Returns an error if the server does not accept within `timeout`.
pub async fn wait_for_server_connection(
    socket_path: &Path,
    timeout: Duration,
) -> Result<ServerConnection, ServerConnectError> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        tokio::time::sleep(SERVER_RETRY_INTERVAL).await;

        if let Ok(stream) = tokio::net::UnixStream::connect(socket_path).await {
            #[cfg(target_os = "macos")]
            match refresh_stale_connected_server(&stream) {
                Ok(Some(refresh)) if !refresh.started => {
                    tracing::warn!(reason = %refresh.reason, "warm refresh could not start");
                    return Ok(ServerConnection { stream, cold_restart_required: false });
                }
                Ok(Some(refresh)) => {
                    tracing::info!(
                        old_pid = refresh.old_pid,
                        reason = %refresh.reason,
                        "stale server reconnected during wait; switching to refresh-wait"
                    );
                    drop(stream);
                    return Box::pin(wait_for_refreshed_server(
                        socket_path,
                        refresh.old_pid,
                        SERVER_REFRESH_TIMEOUT,
                    ))
                    .await;
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(
                        %error,
                        "failed to verify running server freshness while waiting; using existing connection"
                    );
                }
            }
            tracing::info!("connected to scribe-server");
            return Ok(ServerConnection { stream, cold_restart_required: false });
        }

        if tokio::time::Instant::now() >= deadline {
            return Err(ServerConnectError {
                reason: format!("scribe-server did not become ready within {}s", timeout.as_secs()),
                cold_restart_required: false,
            });
        }
    }
}

/// Block (synchronously) until the server socket is connectable or `timeout`
/// elapses. Used after a cold restart, before the async connect flow resumes.
///
/// # Errors
/// Returns an error if the socket is not connectable within `timeout`.
pub fn wait_for_server_ready(timeout: Duration) -> Result<(), String> {
    let socket_path = server_socket_path();
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if std::os::unix::net::UnixStream::connect(&socket_path).is_ok() {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err(format!(
                "scribe-server did not become ready within {}s after restart",
                timeout.as_secs()
            ));
        }
        std::thread::sleep(SERVER_RETRY_INTERVAL);
    }
}

/// Start the local server through systemd on Linux or launchd on macOS.
///
/// # Errors
/// Returns an error when the service cannot be started.
pub fn platform_start_server() -> Result<(), ServerConnectError> {
    #[cfg(target_os = "linux")]
    {
        linux_start_server()
    }
    #[cfg(target_os = "macos")]
    {
        macos_start_server()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Err(ServerConnectError {
            reason: String::from("server auto-start is not supported on this platform"),
            cold_restart_required: false,
        })
    }
}

/// Push the desktop GUI environment into the systemd user manager so a server
/// it starts inherits `DISPLAY`/`WAYLAND_DISPLAY`/etc., and clears any that are
/// absent so a stale value from a previous session is not reused. Recover the
/// original Wayland socket after the terminal's native-frame X11 re-exec; the
/// client's backend choice must not remove Wayland from future server shells.
#[cfg(target_os = "linux")]
pub fn sync_linux_service_environment() {
    const GUI_ENV_VARS: &[&str] = &[
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_SESSION_TYPE",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
        "XAUTHORITY",
    ];

    let present: Vec<(&str, std::ffi::OsString)> = GUI_ENV_VARS
        .iter()
        .copied()
        .filter_map(|name| crate::native_window::desktop_env(name).map(|value| (name, value)))
        .collect();
    if !present.is_empty() {
        match std::process::Command::new("systemctl")
            .arg("--user")
            .arg("import-environment")
            .args(present.iter().map(|(name, _)| name))
            .envs(present.iter().map(|(name, value)| (name, value)))
            .status()
        {
            Ok(status) if status.success() => {
                tracing::debug!(vars = ?present.iter().map(|(name, _)| name).collect::<Vec<_>>(), "refreshed user systemd GUI environment");
            }
            Ok(status) => {
                tracing::warn!(%status, "systemctl import-environment failed");
            }
            Err(e) => {
                tracing::warn!("failed to run systemctl import-environment: {e}");
            }
        }
    }

    let missing: Vec<&str> = GUI_ENV_VARS
        .iter()
        .copied()
        .filter(|name| !present.iter().any(|(available, _)| available == name))
        .collect();
    if !missing.is_empty() {
        match std::process::Command::new("systemctl")
            .arg("--user")
            .arg("unset-environment")
            .args(&missing)
            .status()
        {
            Ok(status) if status.success() => {
                tracing::debug!(vars = ?missing, "cleared absent GUI vars from user systemd env");
            }
            Ok(status) => {
                tracing::warn!(vars = ?missing, %status, "systemctl unset-environment failed");
            }
            Err(e) => {
                tracing::warn!(vars = ?missing, "failed to run systemctl unset-environment: {e}");
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn linux_start_server() -> Result<(), ServerConnectError> {
    sync_linux_service_environment();
    let identity = current_identity();
    let status = std::process::Command::new("systemctl")
        .args(["--user", "start", identity.systemd_service_name()])
        .status()
        .map_err(|error| ServerConnectError {
            reason: format!("failed to run systemctl: {error}"),
            cold_restart_required: false,
        })?;
    if status.success() {
        tracing::info!(service = identity.systemd_service_name(), "server service started");
        Ok(())
    } else {
        Err(ServerConnectError {
            reason: format!("systemctl start exited with {status}"),
            cold_restart_required: false,
        })
    }
}

#[cfg(target_os = "macos")]
fn macos_start_server() -> Result<(), ServerConnectError> {
    let identity = current_identity();
    let stale = listed_process_pids(identity.server_binary_name())
        .map_err(|reason| ServerConnectError { reason, cold_restart_required: false })?;
    if !stale.is_empty() {
        return Err(ServerConnectError {
            reason: format!(
                "scribe-server processes {stale:?} are alive without a reachable socket; cold restart required"
            ),
            cold_restart_required: true,
        });
    }
    let server_exe = installed_server_exe()
        .map_err(|reason| ServerConnectError { reason, cold_restart_required: false })?;
    if !server_exe.is_file() {
        return Err(ServerConnectError {
            reason: format!("server binary not found at {}", server_exe.display()),
            cold_restart_required: false,
        });
    }
    macos_launchd::activate_initial_slot(identity, LaunchdSlot::Primary)
        .map_err(|reason| ServerConnectError { reason, cold_restart_required: false })
}

#[cfg(target_os = "macos")]
fn restart_server(active_slot: LaunchdSlot) -> Result<(), String> {
    let identity = current_identity();
    let server_exe = installed_server_exe()?;
    if !server_exe.is_file() {
        return Err(format!("server binary not found at {}", server_exe.display()));
    }
    macos_launchd::activate_replacement(identity, active_slot)
}

/// Resolve the active slot without treating unreadable process metadata as a
/// legacy primary server.
#[cfg(any(target_os = "macos", test))]
fn refresh_active_slot(
    command_line_slot: Option<LaunchdSlot>,
    marker_slot: Option<LaunchdSlot>,
    command_line_observed: bool,
) -> Option<LaunchdSlot> {
    command_line_slot
        .or(marker_slot)
        .or_else(|| command_line_observed.then_some(LaunchdSlot::Primary))
}

#[cfg(any(target_os = "macos", test))]
fn marker_binary_drift(
    marker_binary: Option<macos_launchd::BinaryIdentity>,
    installed_binary: Option<macos_launchd::BinaryIdentity>,
) -> bool {
    matches!((marker_binary, installed_binary), (Some(running), Some(installed)) if running != installed)
}

#[cfg(target_os = "macos")]
fn peer_pid_of(stream: &tokio::net::UnixStream) -> Result<i32, String> {
    use nix::sys::socket::{getsockopt, sockopt};

    getsockopt(stream, sockopt::LocalPeerPid)
        .map_err(|error| format!("failed to query server peer pid: {error}"))
}

/// Parse the updater relay's old-server and exact client PID payload.
#[must_use]
pub fn client_relaunch_request<I, S>(args: I) -> Option<(Option<u32>, Vec<TrackedClient>)>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let payload = args.into_iter().find_map(|argument| {
        argument.as_ref().strip_prefix(RELAUNCH_CLIENTS_ARG_PREFIX).map(str::to_owned)
    })?;
    let (server, clients) = payload.split_once(':')?;
    let old_server = if server == "unchanged" { None } else { Some(server.parse().ok()?) };
    let clients = if clients.is_empty() {
        Vec::new()
    } else {
        clients
            .split(',')
            .map(|client| {
                let (pid, start_time) = client.split_once('@')?;
                Some(TrackedClient {
                    pid: pid.parse().ok()?,
                    start_time_secs: start_time.parse().ok()?,
                })
            })
            .collect::<Option<Vec<_>>>()?
    };
    Some((old_server, clients))
}

#[cfg(target_os = "macos")]
fn socket_peer_pid() -> Option<u32> {
    use nix::sys::socket::{getsockopt, sockopt};

    let stream = std::os::unix::net::UnixStream::connect(server_socket_path()).ok()?;
    u32::try_from(getsockopt(&stream, sockopt::LocalPeerPid).ok()?).ok()
}

#[cfg(target_os = "macos")]
fn wait_for_replacement_server(
    old_server_pid: Option<u32>,
    timeout: Duration,
) -> Result<(), String> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let ready = socket_peer_pid().is_some_and(|pid| {
            old_server_pid != Some(pid)
                && (old_server_pid.is_none()
                    || macos_launchd::active_slot_for_pid(current_identity(), pid).is_some())
        });
        if ready {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err(String::from(
                "replacement server did not become ready for client relaunch",
            ));
        }
        std::thread::sleep(SERVER_RETRY_INTERVAL);
    }
}

/// Relaunch changed clients only after the replacement server is accepting.
#[cfg(target_os = "macos")]
pub fn finish_client_relaunch(
    old_server_pid: Option<u32>,
    tracked_clients: &[TrackedClient],
) -> Result<(), String> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

    if tracked_clients.is_empty() {
        return Ok(());
    }
    // launchd kills what is left of a job's process group when the job dies.
    // This relay is a child of the predecessor server, whose job dies within
    // seconds of the handoff, so it leaves that group before waiting.
    if let Err(error) = nix::unistd::setsid() {
        tracing::warn!(%error, "relay could not leave the predecessor's process group");
    }
    wait_for_replacement_server(old_server_pid, SERVER_REFRESH_TIMEOUT)?;

    let sys_pids =
        tracked_clients.iter().map(|client| Pid::from_u32(client.pid)).collect::<Vec<_>>();
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&sys_pids),
        true,
        ProcessRefreshKind::nothing(),
    );
    // A PID whose start time changed belongs to an unrelated newer process.
    let targets = tracked_clients
        .iter()
        .filter(|client| {
            system
                .process(Pid::from_u32(client.pid))
                .is_some_and(|process| process.start_time() == client.start_time_secs)
        })
        .map(|client| client.pid)
        .collect::<Vec<_>>();
    stop_tracked_clients(current_identity().client_binary_name(), &targets)?;

    spawn_replacement_client(&installed_client_exe()?)
}

#[cfg(target_os = "macos")]
#[derive(Debug)]
struct StaleRefresh {
    old_pid: i32,
    reason: String,
    started: bool,
}

#[cfg(target_os = "macos")]
fn refresh_stale_connected_server(
    stream: &tokio::net::UnixStream,
) -> Result<Option<StaleRefresh>, String> {
    let installed = installed_server_exe()?;
    let running = connected_server_info(stream)?;
    let installed_modified = file_change_epoch_secs(&installed);
    let marker_record = u32::try_from(running.pid)
        .ok()
        .and_then(|pid| macos_launchd::active_slot_record_for_pid(current_identity(), pid));
    let reason = stale_server_reason(&running, &installed, installed_modified).or_else(|| {
        marker_binary_drift(
            marker_record.and_then(|(_, binary)| binary),
            macos_launchd::binary_identity(&installed),
        )
        .then(|| String::from("running server executable identity differs from installed bundle"))
    });
    let Some(reason) = reason else {
        return Ok(None);
    };

    tracing::info!(
        pid = running.pid,
        %reason,
        "connected scribe-server is stale; requesting refresh"
    );
    let marker_slot = marker_record.map(|(slot, _)| slot);
    let Some(active_slot) =
        refresh_active_slot(running.launchd_slot, marker_slot, running.command_line_observed)
    else {
        return Ok(Some(StaleRefresh {
            old_pid: running.pid,
            reason: format!(
                "{reason}; warm refresh refused because the active launchd slot could not be proven"
            ),
            started: false,
        }));
    };
    match restart_server(active_slot) {
        Ok(()) => Ok(Some(StaleRefresh { old_pid: running.pid, reason, started: true })),
        Err(error) => Ok(Some(StaleRefresh {
            old_pid: running.pid,
            reason: format!("{reason}; warm launchd activation failed: {error}"),
            started: false,
        })),
    }
}

/// Wait until a hot-upgrade replaces `old_pid`, then return its connection.
#[cfg(target_os = "macos")]
async fn wait_for_refreshed_server(
    socket_path: &Path,
    old_pid: i32,
    timeout: Duration,
) -> Result<ServerConnection, ServerConnectError> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        tokio::time::sleep(SERVER_RETRY_INTERVAL).await;

        if let Ok(stream) = tokio::net::UnixStream::connect(socket_path).await {
            match peer_pid_of(&stream) {
                Ok(pid) if pid != old_pid => {
                    tracing::info!(new_pid = pid, "connected to refreshed scribe-server");
                    return Ok(ServerConnection { stream, cold_restart_required: false });
                }
                Ok(_) => drop(stream),
                Err(error) => {
                    tracing::warn!(
                        %error,
                        "could not query peer pid after refresh; accepting connection"
                    );
                    return Ok(ServerConnection { stream, cold_restart_required: false });
                }
            }
        }

        if tokio::time::Instant::now() >= deadline {
            tracing::warn!(
                old_pid,
                "handoff did not take over; user-approved cold restart required"
            );
            let stream = tokio::net::UnixStream::connect(socket_path).await.map_err(|error| {
                ServerConnectError {
                    reason: format!("handoff failed and the old server is unreachable: {error}"),
                    cold_restart_required: true,
                }
            })?;
            return Ok(ServerConnection { stream, cold_restart_required: true });
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn listed_process_pids(process_name: &str) -> Result<Vec<u32>, String> {
    let mut command = std::process::Command::new("pgrep");
    #[cfg(target_os = "linux")]
    command.args(["-x", process_name]);
    #[cfg(target_os = "macos")]
    {
        let uid = scribe_common::socket::current_uid().to_string();
        command.args(["-U", uid.as_str(), "-x", process_name]);
    }
    let output = command
        .output()
        .map_err(|error| format!("failed to run pgrep for {process_name}: {error}"))?;

    if !output.status.success() {
        return if output.status.code() == Some(1) {
            Ok(Vec::new())
        } else {
            Err(format!("pgrep for {process_name} exited with {}", output.status))
        };
    }

    Ok(output
        .stdout
        .split(|byte| *byte == b'\n')
        .filter_map(|line| std::str::from_utf8(line).ok()?.trim().parse::<u32>().ok())
        .collect())
}

/// Send `signal` to `pid`, or only probe it when `signal` is `None`.
///
/// PID 0 addresses the caller's whole process group, so it is refused: every
/// caller here means exactly one process.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn signal_process(
    pid: u32,
    signal: Option<nix::sys::signal::Signal>,
) -> Result<(), nix::errno::Errno> {
    let raw = i32::try_from(pid).ok().filter(|raw| *raw > 0).ok_or(nix::errno::Errno::ESRCH)?;
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), signal)
}

/// Whether `pid` is a live process this user may signal. A process owned by
/// someone else reads as not alive, exactly as `kill -0` reported it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn process_is_alive(pid: u32) -> bool {
    signal_process(pid, None).is_ok() && !process_is_zombie(pid)
}

fn process_state_is_zombie(state: &str) -> bool {
    state.trim_start().starts_with('Z')
}

#[cfg(target_os = "linux")]
fn process_is_zombie(pid: u32) -> bool {
    let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) else {
        return false;
    };
    status.lines().find_map(|line| line.strip_prefix("State:")).is_some_and(process_state_is_zombie)
}

#[cfg(target_os = "macos")]
fn process_is_zombie(pid: u32) -> bool {
    std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .is_some_and(|state| process_state_is_zombie(&state))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn wait_for_process_exit(pid: u32, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if !process_is_alive(pid) {
            return true;
        }
        std::thread::sleep(SERVER_RETRY_INTERVAL);
    }
    !process_is_alive(pid)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn surviving_process_pids(pids: &[u32], mut is_alive: impl FnMut(u32) -> bool) -> Vec<u32> {
    pids.iter().copied().filter(|pid| is_alive(*pid)).collect()
}

/// Return whether this invocation is the detached deferred-restart helper.
#[must_use]
pub fn is_finish_update_restart<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter().any(|arg| arg.as_ref() == FINISH_UPDATE_RESTART_ARG)
}

/// Spawn the installed client in detached deferred-restart mode.
///
/// # Errors
/// Returns an error when this executable cannot be resolved or the helper
/// process cannot be started.
pub fn spawn_update_restart_helper() -> Result<(), String> {
    use std::process::Stdio;

    let client_exe = installed_client_exe()?;
    let child = std::process::Command::new(&client_exe)
        .arg(FINISH_UPDATE_RESTART_ARG)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| {
            format!("failed to spawn deferred update helper {}: {error}", client_exe.display())
        })?;

    tracing::info!(pid = child.id(), exe = %client_exe.display(), "spawned deferred update helper");
    Ok(())
}

fn other_process_pids(current_pid: u32, pids: impl IntoIterator<Item = u32>) -> Vec<u32> {
    pids.into_iter().filter(|pid| *pid != current_pid).collect()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn acquire_restart_helper_guard(
    identity: scribe_common::app::AppIdentity,
) -> Result<Option<nix::fcntl::Flock<std::fs::File>>, String> {
    let directory =
        identity.state_dir().ok_or_else(|| String::from("state directory unavailable"))?;
    std::fs::create_dir_all(&directory)
        .map_err(|error| format!("failed to create restart-helper lock directory: {error}"))?;
    let path = directory.join("update-restart-helper.lock");
    let file =
        std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(&path).map_err(
            |error| format!("failed to open restart-helper lock {}: {error}", path.display()),
        )?;
    match nix::fcntl::Flock::lock(file, nix::fcntl::FlockArg::LockExclusiveNonblock) {
        Ok(guard) => Ok(Some(guard)),
        Err((_, error)) if error == nix::errno::Errno::EWOULDBLOCK => Ok(None),
        Err((_, error)) => {
            Err(format!("failed to acquire restart-helper lock {}: {error}", path.display()))
        }
    }
}

/// Dial environment of every remote window among `pids`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn remote_window_envs(pids: &[u32]) -> Vec<crate::remote_dial::ReopenEnv> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    let sys_pids = pids.iter().map(|pid| Pid::from_u32(*pid)).collect::<Vec<_>>();
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&sys_pids),
        true,
        ProcessRefreshKind::nothing().with_environ(UpdateKind::Always),
    );
    system
        .processes()
        .values()
        .filter_map(|process| {
            crate::remote_dial::reopen_env(
                process.environ().iter().filter_map(|entry| entry.to_str()),
            )
        })
        .collect()
}

/// Stop every client in `client_pids` so one replacement can restore them.
///
/// SIGTERM is the client's graceful-shutdown signal: every hosted window
/// flushes its restore state before the process exits, and a settings window
/// has none to flush. It is sent by PID because that is the one channel that
/// reaches every process an update tracks. The server's `QuitRequested`
/// broadcast only reaches windows registered with the local server at that
/// instant, which leaves out a remote window, a settings window, and a client
/// that is still reconnecting after a handoff.
///
/// A remote window leaves no restore state, so its dial environment is read
/// while it runs and saved once everything has exited. The replacement
/// client reopens it from that record.
///
/// # Errors
/// Returns an error when a client survives. It is neither killed nor joined
/// by a second copy.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn stop_tracked_clients(process_name: &str, client_pids: &[u32]) -> Result<(), String> {
    let still_named = listed_process_pids(process_name)?;
    let mut survivors = surviving_process_pids(client_pids, process_is_alive);
    survivors.retain(|pid| still_named.contains(pid));
    let remote_windows = remote_window_envs(&survivors);

    for pid in &survivors {
        if let Err(error) = signal_process(*pid, Some(nix::sys::signal::Signal::SIGTERM))
            && process_is_alive(*pid)
        {
            return Err(format!("SIGTERM to client pid {pid} failed: {error}"));
        }
    }

    for pid in survivors {
        if !wait_for_process_exit(pid, CLIENT_EXIT_TIMEOUT) {
            return Err(format!(
                "client pid {pid} did not exit after SIGTERM; refusing to kill it or relaunch beside it"
            ));
        }
    }

    if let Some(dir) = crate::remote_dial::reopen_dir()
        && let Err(error) = crate::remote_dial::save_reopen_records(&dir, &remote_windows)
    {
        tracing::warn!(%error, "could not save remote windows for the relaunch to reopen");
    }

    // Let the server consume every connection EOF before a client reconnects.
    std::thread::sleep(Duration::from_millis(500));
    Ok(())
}

/// App bundle whose `Contents/MacOS` directory holds `client_exe`.
#[cfg(any(target_os = "macos", test))]
fn app_bundle_of(client_exe: &Path) -> Option<&Path> {
    let macos_dir = client_exe.parent()?;
    let bundle = macos_dir.parent()?.parent()?;
    (macos_dir.ends_with("Contents/MacOS") && bundle.extension()? == "app").then_some(bundle)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn spawn_replacement_client(client_exe: &Path) -> Result<(), String> {
    use std::process::Stdio;

    // A spawned child inherits this process's launchd type, and the update
    // relay descends from the server job, so LaunchServices starts the app.
    #[cfg(target_os = "macos")]
    if let Some(bundle) = app_bundle_of(client_exe) {
        match std::process::Command::new("/usr/bin/open").args(["-n", "-a"]).arg(bundle).status() {
            Ok(status) if status.success() => {
                tracing::info!(bundle = %bundle.display(), "relaunched client through LaunchServices");
                return Ok(());
            }
            result => {
                tracing::warn!(
                    ?result,
                    "LaunchServices relaunch failed; spawning the client directly"
                );
            }
        }
    }

    let child = std::process::Command::new(client_exe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("failed to relaunch client {}: {error}", client_exe.display()))?;
    tracing::info!(pid = child.id(), exe = %client_exe.display(), "relaunched client after update restart");
    Ok(())
}

fn restart_then_relaunch(
    restart: impl FnOnce() -> Result<(), String>,
    relaunch: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let restart_result = restart();
    let relaunch_result = relaunch();
    match (restart_result, relaunch_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(restart_error), Ok(())) => Err(format!(
            "server restart failed, but the client was relaunched for recovery: {restart_error}"
        )),
        (Ok(()), Err(relaunch_error)) => Err(relaunch_error),
        (Err(restart_error), Err(relaunch_error)) => Err(format!(
            "server restart failed: {restart_error}; client relaunch also failed: {relaunch_error}"
        )),
    }
}

/// Complete an update whose warm server handoff failed.
///
/// The UI starts this helper before asking every client window to save and
/// exit. The helper stops every client, cold-restarts the server, then
/// launches one fresh client so the normal restore fan-out recreates the rest.
///
/// # Errors
/// Returns an error if clients do not exit, the server restart fails, or the
/// replacement client cannot be launched.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn finish_update_restart() -> Result<(), String> {
    let identity = current_identity();
    let Some(_restart_guard) = acquire_restart_helper_guard(identity)? else {
        tracing::info!("another deferred update helper already owns the restart");
        return Ok(());
    };
    let client_exe = installed_client_exe()?;
    let clients = listed_process_pids(identity.client_binary_name())?;
    let client_pids = other_process_pids(std::process::id(), clients);

    stop_tracked_clients(identity.client_binary_name(), &client_pids)?;

    #[cfg(target_os = "linux")]
    let restart = || perform_linux_cold_restart(&client_exe);

    #[cfg(target_os = "macos")]
    let restart = perform_macos_cold_restart;

    restart_then_relaunch(restart, || spawn_replacement_client(&client_exe))
}

/// Reject deferred update mode on unsupported platforms.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn finish_update_restart() -> Result<(), String> {
    Err(String::from("deferred update restart is only supported on macOS and Linux"))
}

/// Stop one process: SIGTERM, five seconds to exit, then SIGKILL and one more.
///
/// # Errors
/// Returns an error when a signal cannot be delivered to a process that is
/// still alive, or when the process outlives SIGKILL.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn terminate_pid(pid: u32, label: &str) -> Result<(), String> {
    use nix::sys::signal::Signal;

    if let Err(error) = signal_process(pid, Some(Signal::SIGTERM)) {
        if !process_is_alive(pid) {
            return Ok(());
        }
        return Err(format!("SIGTERM to {label} pid {pid} failed: {error}"));
    }
    if wait_for_process_exit(pid, Duration::from_secs(5)) {
        return Ok(());
    }

    if let Err(error) = signal_process(pid, Some(Signal::SIGKILL))
        && process_is_alive(pid)
    {
        return Err(format!("SIGKILL to {label} pid {pid} failed: {error}"));
    }
    if wait_for_process_exit(pid, Duration::from_secs(1)) {
        Ok(())
    } else {
        Err(format!("timed out waiting for {label} pid {pid} to exit"))
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn remove_file_if_present(path: &Path, description: &str) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("failed to remove {description} {}: {error}", path.display())),
    }
}

/// What a cold restart asks of the platform's service manager.
///
/// macOS and Linux each carried a hand-written sequence, and the two had
/// drifted apart on the rule that matters: whether the sockets may be removed
/// while a server process is still alive. [`cold_restart`] owns the order and
/// that rule; a host only says how each step is done on its platform.
trait ColdRestartHost {
    /// Stop the service manager's server job, so that it does not restart
    /// what the following steps stop.
    fn stop_service(&mut self) -> Result<(), String>;
    /// Server processes that are alive right now.
    fn server_pids(&mut self) -> Result<Vec<u32>, String>;
    /// Stop one server process, escalating to SIGKILL.
    fn terminate(&mut self, pid: u32) -> Result<(), String>;
    /// Remove the sockets and markers a dead server left behind.
    fn clear_runtime_files(&mut self) -> Result<(), String>;
    /// Start a fresh server through the service manager.
    fn start_service(&mut self) -> Result<(), String>;
    /// Wait until the fresh server accepts connections.
    fn wait_ready(&mut self) -> Result<(), String>;
}

/// Replace whatever server is running with a fresh one.
///
/// The sockets are removed only once no server process is left. A survivor
/// still holds the singleton lock and its sessions, so clearing its socket
/// would strand them behind a path no second server can serve either.
///
/// # Errors
/// Returns the first failing step's error; nothing after that step runs.
fn cold_restart(host: &mut impl ColdRestartHost) -> Result<(), String> {
    host.stop_service()?;
    for pid in host.server_pids()? {
        host.terminate(pid)?;
    }

    let survivors = host.server_pids()?;
    if !survivors.is_empty() {
        return Err(format!(
            "refusing to clear server sockets while scribe-server processes {survivors:?} remain alive"
        ));
    }

    host.clear_runtime_files()?;
    host.start_service()?;
    host.wait_ready()
}

/// launchd's two server slots as a [`ColdRestartHost`].
#[cfg(target_os = "macos")]
struct LaunchdHost {
    identity: scribe_common::app::AppIdentity,
}

#[cfg(target_os = "macos")]
impl ColdRestartHost for LaunchdHost {
    fn stop_service(&mut self) -> Result<(), String> {
        macos_launchd::unregister_all_slots(self.identity)
    }

    fn server_pids(&mut self) -> Result<Vec<u32>, String> {
        let current_pid = std::process::id();
        Ok(listed_process_pids(self.identity.server_binary_name())?
            .into_iter()
            .filter(|pid| *pid != current_pid)
            .collect())
    }

    fn terminate(&mut self, pid: u32) -> Result<(), String> {
        terminate_pid(pid, "scribe-server")
    }

    fn clear_runtime_files(&mut self) -> Result<(), String> {
        remove_file_if_present(&server_socket_path(), "server socket")?;
        remove_file_if_present(&handoff_socket_path(), "handoff socket")?;
        if let Some(path) = macos_launchd::active_slot_path(self.identity) {
            remove_file_if_present(&path, "active-slot marker")?;
        }
        Ok(())
    }

    fn start_service(&mut self) -> Result<(), String> {
        let server_exe = installed_server_exe()?;
        if !server_exe.is_file() {
            return Err(format!("server binary not found at {}", server_exe.display()));
        }
        macos_launchd::activate_initial_slot(self.identity, LaunchdSlot::Primary)
    }

    fn wait_ready(&mut self) -> Result<(), String> {
        wait_for_server_ready(SERVER_STARTUP_TIMEOUT)
    }
}

/// Last-resort macOS recovery after a handoff or accept-loop failure.
#[cfg(target_os = "macos")]
fn perform_macos_cold_restart() -> Result<(), String> {
    cold_restart(&mut LaunchdHost { identity: current_identity() })
}

/// Whether `link`, read from `/proc/<pid>/exe`, names `exe`. The kernel
/// appends ` (deleted)` once a package upgrade has replaced the file a
/// running process was started from.
#[cfg(any(target_os = "linux", test))]
fn exe_link_names(link: &Path, exe: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;

    let link = link.as_os_str().as_bytes();
    let exe = exe.as_os_str().as_bytes();
    link == exe || link.strip_suffix(b" (deleted)") == Some(exe)
}

/// This user's processes that are running `server_exe`.
///
/// Read from `/proc/<pid>/exe` rather than matched on the command line: the
/// cold restart signals these PIDs and refuses to go on while one survives,
/// and a command-line match also names an editor or a debugger that merely
/// has the server binary as an argument.
///
/// # Errors
/// Returns an error when `/proc` cannot be listed.
#[cfg(target_os = "linux")]
fn linux_server_pids(server_exe: &Path) -> Result<Vec<u32>, String> {
    use std::os::unix::fs::MetadataExt as _;

    let uid = scribe_common::socket::current_uid();
    let entries =
        std::fs::read_dir("/proc").map_err(|error| format!("cannot list /proc: {error}"))?;
    Ok(entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse::<u32>().ok()?;
            (entry.metadata().ok()?.uid() == uid).then_some(pid)
        })
        .filter(|pid| {
            std::fs::read_link(format!("/proc/{pid}/exe"))
                .is_ok_and(|link| exe_link_names(&link, server_exe))
        })
        .collect())
}

/// The systemd user unit as a [`ColdRestartHost`].
#[cfg(target_os = "linux")]
struct SystemdHost {
    service_name: &'static str,
    server_exe: PathBuf,
}

#[cfg(target_os = "linux")]
impl ColdRestartHost for SystemdHost {
    fn stop_service(&mut self) -> Result<(), String> {
        sync_linux_service_environment();
        // Best-effort: a unit that is missing or already stopped is no reason
        // to leave a wedged server running. Whatever survives is found below.
        drop(std::process::Command::new("systemctl").args(["--user", "daemon-reload"]).status());
        drop(
            std::process::Command::new("systemctl")
                .args(["--user", "stop", self.service_name])
                .status(),
        );
        Ok(())
    }

    fn server_pids(&mut self) -> Result<Vec<u32>, String> {
        linux_server_pids(&self.server_exe)
    }

    fn terminate(&mut self, pid: u32) -> Result<(), String> {
        terminate_pid(pid, "scribe-server")
    }

    fn clear_runtime_files(&mut self) -> Result<(), String> {
        remove_file_if_present(&server_socket_path(), "server socket")?;
        remove_file_if_present(&handoff_socket_path(), "handoff socket")
    }

    fn start_service(&mut self) -> Result<(), String> {
        drop(
            std::process::Command::new("systemctl")
                .args(["--user", "reset-failed", self.service_name])
                .status(),
        );
        platform_start_server().map_err(|error| error.reason)
    }

    fn wait_ready(&mut self) -> Result<(), String> {
        wait_for_server_ready(SERVER_STARTUP_TIMEOUT)
    }
}

/// Force a cold restart of the local server.
///
/// Stops the systemd unit, stops every surviving server process (SIGTERM,
/// then SIGKILL), removes the stale IPC and handoff sockets once none is left,
/// then starts a fresh server and waits for it to accept. This is the recovery
/// path for a wedged server that still holds the lock but whose accept loop
/// has died. `client_exe` locates the sibling server binary.
///
/// # Errors
/// Returns an error if a server process survives, a socket cannot be removed,
/// or the fresh server cannot be started or does not become ready within
/// [`SERVER_STARTUP_TIMEOUT`].
#[cfg(target_os = "linux")]
pub fn perform_linux_cold_restart(client_exe: &Path) -> Result<(), String> {
    let identity = current_identity();
    cold_restart(&mut SystemdHost {
        service_name: identity.systemd_service_name(),
        server_exe: client_exe.with_file_name(identity.server_binary_name()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running(exe: &str, start: Option<u64>) -> ConnectedServerInfo {
        ConnectedServerInfo {
            pid: 42,
            exe_path: Some(PathBuf::from(exe)),
            start_time_secs: start,
            launchd_slot: None,
            command_line_observed: true,
        }
    }

    // @lat: [[test#Test Harness#Server lifecycle#Unknown launchd slot fails closed]]
    #[test]
    fn unknown_launchd_slot_fails_closed() {
        assert_eq!(
            refresh_active_slot(Some(LaunchdSlot::Alternate), None, true),
            Some(LaunchdSlot::Alternate)
        );
        assert_eq!(
            refresh_active_slot(None, Some(LaunchdSlot::Alternate), false),
            Some(LaunchdSlot::Alternate)
        );
        assert_eq!(refresh_active_slot(None, None, true), Some(LaunchdSlot::Primary));
        assert_eq!(refresh_active_slot(None, None, false), None);
    }

    // @lat: [[test#Test Harness#Server lifecycle#Cold restart requirement is typed]]
    #[test]
    fn cold_restart_requirement_is_typed() {
        let error = ServerConnectError {
            reason: String::from("server is wedged"),
            cold_restart_required: true,
        };

        assert!(error.cold_restart_required);
        assert_eq!(error.to_string(), "server is wedged");
    }

    // @lat: [[test#Test Harness#Server lifecycle#Deferred restart uses the installed bundle]]
    #[test]
    fn deferred_restart_uses_the_installed_bundle() {
        let running = Path::new("/Applications/Scribe.app.prev/Contents/MacOS/scribe-client");
        let installed = installed_bundle_executable(running, "scribe-client");

        assert_eq!(
            installed,
            PathBuf::from("/Applications/Scribe.app/Contents/MacOS/scribe-client")
        );
    }

    // @lat: [[test#Test Harness#Server lifecycle#Relaunch finds the app bundle]]
    #[test]
    fn relaunch_finds_the_app_bundle() {
        assert_eq!(
            app_bundle_of(Path::new("/Applications/Scribe Dev.app/Contents/MacOS/scribe-dev")),
            Some(Path::new("/Applications/Scribe Dev.app"))
        );
        assert_eq!(app_bundle_of(Path::new("/repo/target/debug/scribe-client")), None);
        assert_eq!(app_bundle_of(Path::new("/opt/scribe/Contents/MacOS/scribe-client")), None);
    }

    // @lat: [[test#Server lifecycle#Launchd plist pins a baseline PATH]]
    #[test]
    fn launchd_plist_sets_baseline_path_environment() {
        let plist = macos_launchd::plist_contents(
            scribe_common::app::AppIdentity::stable(),
            LaunchdSlot::Primary,
        );
        assert!(plist.contains("<key>EnvironmentVariables</key>"));
        assert!(plist.contains(
            "<key>PATH</key>\n\t\t<string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>"
        ));
    }

    // @lat: [[test#Server lifecycle#Dist plist matches the generated plist]]
    #[test]
    fn dist_plist_matches_generated_launchd_plist() {
        let generated = macos_launchd::plist_contents(
            scribe_common::app::AppIdentity::stable(),
            LaunchdSlot::Primary,
        );
        assert_eq!(generated, include_str!("../../../dist/macos/com.scribe.server.plist"));

        let alternate = macos_launchd::plist_contents(
            scribe_common::app::AppIdentity::stable(),
            LaunchdSlot::Alternate,
        );
        assert_eq!(
            alternate,
            include_str!("../../../dist/macos/com.scribe.server.alternate.plist")
        );
    }

    // @lat: [[test#Server lifecycle#Path drift marks server stale]]
    #[test]
    fn stale_reason_detects_path_drift() {
        let info = running("/opt/old/scribe-server", Some(100));
        let reason = stale_server_reason(&info, Path::new("/usr/bin/scribe-server"), Some(100));
        assert!(reason.is_some());
    }

    // @lat: [[test#Server lifecycle#Newer installed binary marks server stale]]
    #[test]
    fn stale_reason_detects_newer_installed_binary() {
        let info = running("/usr/bin/scribe-server", Some(100));
        let reason = stale_server_reason(&info, Path::new("/usr/bin/scribe-server"), Some(101));
        assert!(reason.is_some());
    }

    // @lat: [[test#Test Harness#Server lifecycle#Manual DMG inode change marks server stale]]
    #[test]
    fn later_inode_change_time_wins_over_preserved_mtime() {
        let modified = UNIX_EPOCH + Duration::from_secs(50);
        let changed = UNIX_EPOCH + Duration::from_mins(2);

        assert_eq!(latest_file_change_epoch_secs(Some(modified), Some(changed)), Some(120));
    }

    // @lat: [[test#Test Harness#Server lifecycle#Launchd marker detects bundle replacement]]
    #[test]
    fn launchd_marker_detects_bundle_replacement() {
        let running = macos_launchd::BinaryIdentity { device: 1, inode: 20 };
        let installed = macos_launchd::BinaryIdentity { device: 1, inode: 21 };

        assert!(marker_binary_drift(Some(running), Some(installed)));
        assert!(!marker_binary_drift(Some(running), Some(running)));
        assert!(!marker_binary_drift(None, Some(installed)));
    }

    // @lat: [[test#Server lifecycle#Matching fresh server is not stale]]
    #[test]
    fn stale_reason_ignores_matching_fresh_server() {
        let info = running("/usr/bin/scribe-server", Some(101));
        let reason = stale_server_reason(&info, Path::new("/usr/bin/scribe-server"), Some(100));
        assert!(reason.is_none());
    }

    // @lat: [[test#Server lifecycle#Unknown timestamps are not stale]]
    #[test]
    fn stale_reason_without_timestamps_is_fresh() {
        let info = running("/usr/bin/scribe-server", None);
        let reason = stale_server_reason(&info, Path::new("/usr/bin/scribe-server"), None);
        assert!(reason.is_none());
    }

    // @lat: [[test#Server lifecycle#macOS peer PID drives stale refresh]]
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_connected_server_info_reads_peer_pid() {
        let socket_path = std::env::temp_dir().join(format!(
            "scribe-peer-pid-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock should be after the Unix epoch")
                .as_nanos()
        ));
        let runtime = tokio::runtime::Runtime::new().expect("Tokio runtime should start");
        runtime.block_on(async {
            let listener =
                tokio::net::UnixListener::bind(&socket_path).expect("test socket should bind");
            let client = tokio::net::UnixStream::connect(&socket_path)
                .await
                .expect("test client should connect");
            let (_server, _) = listener.accept().await.expect("test server should accept");

            let info = connected_server_info(&client).expect("macOS should expose LOCAL_PEERPID");
            assert_eq!(info.pid, i32::try_from(std::process::id()).unwrap());
        });
        drop(std::fs::remove_file(socket_path));
    }

    // @lat: [[test#Server lifecycle#Missing socket is named as no server]]
    #[test]
    fn missing_socket_is_reported_as_no_server() {
        let error = std::io::Error::from(std::io::ErrorKind::NotFound);
        let reason = socket_failure_reason(Path::new("/run/user/1000/scribe/server.sock"), &error);
        assert!(reason.contains("no server socket at /run/user/1000/scribe/server.sock"));
        assert!(!reason.contains("stale"));
    }

    // @lat: [[test#Server lifecycle#Refused socket is named as stale]]
    #[test]
    fn refused_socket_is_reported_as_stale() {
        let error = std::io::Error::from(std::io::ErrorKind::ConnectionRefused);
        let reason = socket_failure_reason(Path::new("/run/user/1000/scribe/server.sock"), &error);
        assert!(reason.contains("stale server socket"));
        assert!(reason.contains("nothing is listening"));
    }

    // @lat: [[test#Server lifecycle#Other connect failures keep the OS error]]
    #[test]
    fn other_connect_failures_keep_the_os_error() {
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let denied_reason = socket_failure_reason(Path::new("/tmp/s.sock"), &denied);
        assert!(denied_reason.contains("no permission"));

        let other = std::io::Error::other("boom");
        let other_reason = socket_failure_reason(Path::new("/tmp/s.sock"), &other);
        assert!(other_reason.contains("boom"));
    }

    // @lat: [[test#Test Harness#Server lifecycle#Deferred restart mode bypasses the UI]]
    #[test]
    fn deferred_restart_mode_bypasses_the_ui() {
        assert!(is_finish_update_restart(["scribe-client", FINISH_UPDATE_RESTART_ARG]));
        assert!(!is_finish_update_restart(["scribe-client", "--restore-child"]));
    }

    // @lat: [[test#Test Harness#Server lifecycle#Client relaunch relay payload is typed]]
    #[test]
    fn client_relaunch_relay_payload_is_typed() {
        assert_eq!(
            client_relaunch_request([
                "scribe-client",
                "--relaunch-clients-after-server=41:7@70,9@90",
            ]),
            Some((
                Some(41),
                vec![
                    TrackedClient { pid: 7, start_time_secs: 70 },
                    TrackedClient { pid: 9, start_time_secs: 90 },
                ],
            ))
        );
        assert_eq!(
            client_relaunch_request(["--relaunch-clients-after-server=unchanged:7@70"]),
            Some((None, vec![TrackedClient { pid: 7, start_time_secs: 70 }]))
        );
        assert_eq!(client_relaunch_request(["--relaunch-clients-after-server=bad:7@70"]), None);
    }

    // @lat: [[test#Test Harness#Server lifecycle#Deferred restart helper excludes itself]]
    #[test]
    fn deferred_restart_helper_excludes_itself() {
        assert_eq!(other_process_pids(42, [11, 42, 73]), vec![11, 73]);
    }

    // @lat: [[test#Test Harness#Server lifecycle#Deferred restart signals only surviving clients]]
    #[test]
    fn deferred_restart_signals_only_surviving_clients() {
        assert_eq!(surviving_process_pids(&[11, 42, 73], |pid| pid != 42), vec![11, 73]);
    }

    // @lat: [[test#Test Harness#Server lifecycle#Zombie clients do not block relaunch]]
    #[test]
    fn zombie_clients_do_not_block_relaunch() {
        assert!(process_state_is_zombie(" Z (zombie)"));
        assert!(process_state_is_zombie("Z+"));
        assert!(!process_state_is_zombie("S (sleeping)"));
    }

    /// Stand-in client for the test below. It is this test binary because
    /// macOS hides the environment of Apple's own binaries such as `sleep`.
    #[test]
    #[ignore = "spawned by stopping_clients_finds_remote_windows_by_environment"]
    fn remote_window_stand_in() {
        std::thread::sleep(Duration::from_secs(30));
    }

    // @lat: [[test#Test Harness#Server lifecycle#Stopping clients finds remote windows by environment]]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn stopping_clients_finds_remote_windows_by_environment() {
        let spawn = |dial: Option<&str>| {
            let mut command =
                std::process::Command::new(std::env::current_exe().expect("test binary path"));
            command
                .args(["--ignored", "--exact", "server_lifecycle::tests::remote_window_stand_in"])
                .stdout(std::process::Stdio::null())
                .env_remove(crate::remote_dial::LAN_DIAL_ENV)
                .env_remove(crate::remote_dial::REMOTE_DIAL_ENV);
            if let Some(dial) = dial {
                command.env(crate::remote_dial::LAN_DIAL_ENV, dial);
            }
            command.spawn().expect("stand-in starts")
        };
        let mut remote = spawn(Some("peer:46062"));
        let mut local = spawn(None);

        let found = remote_window_envs(&[remote.id(), local.id()]);

        for child in [&mut remote, &mut local] {
            drop(child.kill());
            drop(child.wait());
        }
        assert_eq!(
            found
                .iter()
                .map(|env| env.iter().find(|(key, _)| key == crate::remote_dial::LAN_DIAL_ENV))
                .collect::<Vec<_>>(),
            vec![Some(&(crate::remote_dial::LAN_DIAL_ENV.to_owned(), "peer:46062".to_owned()))]
        );
    }

    /// Records each step and plays back a scripted process table.
    #[derive(Default)]
    struct FakeHost {
        steps: Vec<String>,
        /// What `server_pids` answers on each successive call.
        pids: std::collections::VecDeque<Vec<u32>>,
        fail_at: Option<&'static str>,
    }

    impl FakeHost {
        fn with_pids(pids: &[&[u32]]) -> Self {
            Self { pids: pids.iter().map(|call| call.to_vec()).collect(), ..Self::default() }
        }

        fn step(&mut self, name: &str) -> Result<(), String> {
            self.steps.push(name.to_owned());
            if self.fail_at == Some(name) { Err(format!("{name} failed")) } else { Ok(()) }
        }
    }

    impl ColdRestartHost for FakeHost {
        fn stop_service(&mut self) -> Result<(), String> {
            self.step("stop_service")
        }

        fn server_pids(&mut self) -> Result<Vec<u32>, String> {
            self.step("server_pids")?;
            Ok(self.pids.pop_front().unwrap_or_default())
        }

        fn terminate(&mut self, pid: u32) -> Result<(), String> {
            self.step(&format!("terminate {pid}"))
        }

        fn clear_runtime_files(&mut self) -> Result<(), String> {
            self.step("clear_runtime_files")
        }

        fn start_service(&mut self) -> Result<(), String> {
            self.step("start_service")
        }

        fn wait_ready(&mut self) -> Result<(), String> {
            self.step("wait_ready")
        }
    }

    // @lat: [[test#Test Harness#Server lifecycle#Cold restart runs its steps in one order]]
    #[test]
    fn cold_restart_runs_its_steps_in_one_order() {
        let mut host = FakeHost::with_pids(&[&[7, 9], &[]]);

        assert_eq!(cold_restart(&mut host), Ok(()));
        assert_eq!(
            host.steps,
            [
                "stop_service",
                "server_pids",
                "terminate 7",
                "terminate 9",
                "server_pids",
                "clear_runtime_files",
                "start_service",
                "wait_ready",
            ]
        );
    }

    // @lat: [[test#Test Harness#Server lifecycle#Cold restart keeps the sockets of a surviving server]]
    #[test]
    fn cold_restart_keeps_the_sockets_of_a_surviving_server() {
        let mut host = FakeHost::with_pids(&[&[7], &[7]]);

        let error = cold_restart(&mut host).expect_err("a survivor stops the restart");

        assert!(error.contains("[7]"), "the survivor is named: {error}");
        assert_eq!(
            host.steps,
            ["stop_service", "server_pids", "terminate 7", "server_pids"],
            "neither the sockets nor the service are touched while a server is alive"
        );
    }

    // @lat: [[test#Test Harness#Server lifecycle#Cold restart stops at the first failed step]]
    #[test]
    fn cold_restart_stops_at_the_first_failed_step() {
        for (fail_at, last_step) in [
            ("stop_service", "stop_service"),
            ("terminate 7", "terminate 7"),
            ("clear_runtime_files", "clear_runtime_files"),
            ("start_service", "start_service"),
        ] {
            let mut host = FakeHost::with_pids(&[&[7], &[]]);
            host.fail_at = Some(fail_at);

            assert_eq!(cold_restart(&mut host), Err(format!("{fail_at} failed")));
            assert_eq!(host.steps.last().map(String::as_str), Some(last_step));
        }
    }

    // @lat: [[test#Test Harness#Server lifecycle#A signal names exactly one process]]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_signal_names_exactly_one_process() {
        assert_eq!(
            signal_process(0, None),
            Err(nix::errno::Errno::ESRCH),
            "PID 0 would address this whole process group"
        );
        assert!(process_is_alive(std::process::id()));
    }

    // @lat: [[test#Test Harness#Server lifecycle#Terminating a process ends it with SIGTERM]]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn terminating_a_process_ends_it_with_sigterm() {
        use std::os::unix::process::ExitStatusExt as _;

        let mut child =
            std::process::Command::new("sleep").arg("30").spawn().expect("stand-in starts");

        let result = terminate_pid(child.id(), "stand-in");
        let status = child.wait().expect("stand-in is reaped");

        assert_eq!(result, Ok(()));
        assert_eq!(status.signal(), Some(nix::sys::signal::Signal::SIGTERM as i32));
        assert_eq!(terminate_pid(child.id(), "stand-in"), Ok(()), "a process that is gone is done");
    }

    // @lat: [[test#Test Harness#Server lifecycle#Servers are found by their executable]]
    #[test]
    fn servers_are_found_by_their_executable() {
        let server = Path::new("/usr/bin/scribe-dev-server");

        assert!(exe_link_names(Path::new("/usr/bin/scribe-dev-server"), server));
        assert!(
            exe_link_names(Path::new("/usr/bin/scribe-dev-server (deleted)"), server),
            "an upgraded package's old server is still a server"
        );
        assert!(!exe_link_names(Path::new("/usr/bin/scribe-dev"), server));
        assert!(!exe_link_names(Path::new("/usr/bin/scribe-dev-server-old"), server));
    }

    // @lat: [[test#Test Harness#Server lifecycle#Servers are found by their executable]]
    #[cfg(target_os = "linux")]
    #[test]
    fn a_running_process_is_found_by_its_executable_only() {
        let mut child =
            std::process::Command::new("sleep").arg("30").spawn().expect("stand-in starts");
        let exe = std::fs::read_link(format!("/proc/{}/exe", child.id())).expect("stand-in exe");

        let found = linux_server_pids(&exe);
        let elsewhere = linux_server_pids(Path::new("/nonexistent/scribe-server"));

        drop(child.kill());
        drop(child.wait());
        assert!(found.is_ok_and(|pids| pids.contains(&child.id())));
        assert_eq!(elsewhere, Ok(Vec::new()));
    }

    // @lat: [[test#Test Harness#Server lifecycle#Postinst gives a client the same time to exit]]
    #[test]
    fn postinst_gives_a_client_the_same_time_to_exit() {
        let postinst = include_str!("../../../dist/debian/postinst");
        let attempts: u32 = postinst
            .lines()
            .find_map(|line| line.strip_prefix("CLIENT_STOP_WAIT_ATTEMPTS="))
            .expect("postinst names its client stop window")
            .parse()
            .expect("the window is a number of polls");

        assert_eq!(
            Duration::from_millis(200) * attempts,
            CLIENT_EXIT_TIMEOUT,
            "postinst polls every 0.2 s; both stoppers must give the restore-state flush the same time"
        );
    }

    // @lat: [[test#Test Harness#Server lifecycle#Restart failure still relaunches the client]]
    #[test]
    fn restart_failure_still_relaunches_the_client() {
        let relaunched = std::cell::Cell::new(false);
        let result = restart_then_relaunch(
            || Err(String::from("restart failed")),
            || {
                relaunched.set(true);
                Ok(())
            },
        );

        assert!(relaunched.get());
        assert!(result.is_err_and(|error| error.contains("relaunched for recovery")));
    }
}
