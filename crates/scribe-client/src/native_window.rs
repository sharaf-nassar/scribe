//! Choose a backend whose compositor owns the terminal's native window frame.
//!
//! GNOME does not advertise the Wayland decoration protocol. Rather than draw
//! an imitation frame or open a borderless terminal, re-exec on the same
//! desktop's X11 server. Compositors with native Wayland decorations keep the
//! Wayland path; settings retains its deliberately client-decorated design.

use std::{env, ffi::OsString, process::Command, sync::mpsc, time::Duration};

use wayland_client::{Connection, Dispatch, QueueHandle, protocol::wl_registry};
use x11rb::{connection::Connection as _, protocol::xproto::ConnectionExt as _};

use crate::client_mode::ClientMode;

const DECORATION_MANAGER: &str = "zxdg_decoration_manager_v1";
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const DESKTOP_WAYLAND_DISPLAY: &str = "SCRIBE_DESKTOP_WAYLAND_DISPLAY";

/// The desktop environment, before this client's backend-only re-exec.
/// Service startup must not erase Wayland from the user's systemd environment
/// just because this terminal uses X11 for native decorations.
pub fn desktop_env(name: &str) -> Option<OsString> {
    desktop_env_from(name, |key| env::var_os(key))
}

fn desktop_env_from(name: &str, lookup: impl Fn(&str) -> Option<OsString>) -> Option<OsString> {
    lookup(name)
        .or_else(|| (name == "WAYLAND_DISPLAY").then(|| lookup(DESKTOP_WAYLAND_DISPLAY)).flatten())
}

/// Startup failures precede windows, hooks, singleton claims and session IPC.
#[derive(Debug, thiserror::Error)]
pub enum NativeWindowError {
    #[error("cannot probe Wayland window decorations: {0}")]
    WaylandConnect(#[from] wayland_client::ConnectError),
    #[error("cannot read Wayland window decorations: {0}")]
    WaylandDispatch(#[source] Box<wayland_client::DispatchError>),
    #[error("native window-decoration probe did not complete: {0}")]
    Probe(#[from] mpsc::RecvTimeoutError),
    #[error("cannot start window-decoration probe: {0}")]
    ProbeStart(std::io::Error),
    #[error("cannot locate Scribe: {0}")]
    Executable(std::io::Error),
    #[error(
        "this Wayland compositor does not provide native window decorations. Enable XWayland with a window manager, or use a compositor supporting zxdg_decoration_manager_v1. Scribe will not open a terminal without native window controls."
    )]
    NoNativeFrame,
}

#[derive(Default)]
struct DecorationGlobals {
    native_frame: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for DecorationGlobals {
    fn event(
        state: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global { interface, .. } = event {
            state.native_frame |= interface == DECORATION_MANAGER;
        }
    }
}

/// One local registry roundtrip, before any application window or IPC exists.
fn wayland_has_native_frame() -> Result<bool, NativeWindowError> {
    let connection = Connection::connect_to_env()?;
    let mut queue = connection.new_event_queue();
    let _registry = connection.display().get_registry(&queue.handle(), ());
    let mut globals = DecorationGlobals::default();
    queue
        .roundtrip(&mut globals)
        .map_err(|error| NativeWindowError::WaylandDispatch(Box::new(error)))?;
    Ok(globals.native_frame)
}

/// An environment variable alone does not prove that `XWayland` is usable.
/// Require a live EWMH window manager before committing to its native frame.
fn x11_has_window_manager() -> bool {
    let Ok((connection, screen)) = x11rb::connect(None) else { return false };
    let Some(screen) = connection.setup().roots.get(screen) else { return false };
    let Ok(atom_cookie) = connection.intern_atom(true, b"_NET_SUPPORTING_WM_CHECK") else {
        return false;
    };
    let Ok(atom) = atom_cookie.reply() else { return false };
    if atom.atom == x11rb::NONE {
        return false;
    }
    let Ok(root_cookie) = connection.get_property(
        false,
        screen.root,
        atom.atom,
        x11rb::protocol::xproto::AtomEnum::WINDOW,
        0,
        1,
    ) else {
        return false;
    };
    let Ok(root_reply) = root_cookie.reply() else { return false };
    let Some(wm) = root_reply.value32().and_then(|mut windows| windows.next()) else {
        return false;
    };
    let Ok(wm_cookie) = connection.get_property(
        false,
        wm,
        atom.atom,
        x11rb::protocol::xproto::AtomEnum::WINDOW,
        0,
        1,
    ) else {
        return false;
    };
    wm_cookie
        .reply()
        .is_ok_and(|reply| reply.value32().and_then(|mut windows| windows.next()) == Some(wm))
}

/// Only a process that goes on to open a terminal window needs an OS-owned
/// frame. Every other mode, the windowless update and launchd helpers
/// included, skips the probe: a probe failure exits the process, and a helper
/// that exits has not done the restart it was spawned for.
fn needs_probe(mode: &ClientMode, compositor: &str) -> bool {
    compositor == "Wayland" && mode.opens_terminal_window()
}

#[derive(Debug, PartialEq, Eq)]
enum NativeBackend {
    Wayland,
    X11,
}

fn select_backend(
    wayland_frame: bool,
    x11_frame: impl FnOnce() -> bool,
) -> Result<NativeBackend, NativeWindowError> {
    if wayland_frame {
        Ok(NativeBackend::Wayland)
    } else if x11_frame() {
        Ok(NativeBackend::X11)
    } else {
        Err(NativeWindowError::NoNativeFrame)
    }
}

fn probe_backend() -> Result<NativeBackend, NativeWindowError> {
    // Both Wayland's registry roundtrip and the X11 WM check can block on a
    // wedged server. Bound their total startup cost. Failure exits the process,
    // so the worker cannot linger behind a functioning client.
    let (sender, receiver) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("native-window-probe".to_owned())
        .spawn(move || {
            let result = wayland_has_native_frame().and_then(|native| {
                select_backend(native, || {
                    env::var_os("DISPLAY").is_some_and(|value| !value.is_empty())
                        && x11_has_window_manager()
                })
            });
            drop(sender.send(result));
        })
        .map_err(NativeWindowError::ProbeStart)?;
    receiver.recv_timeout(PROBE_TIMEOUT)?
}

fn x11_command(executable: OsString, arguments: &[OsString], wayland_display: OsString) -> Command {
    let mut command = Command::new(executable);
    // GPUI chooses Wayland solely from this variable. Leave DISPLAY, XDG
    // session identity, bus/runtime paths and all application arguments intact.
    // Preserve the desktop socket separately for service-environment import;
    // the backend selector's absence makes re-exec idempotent.
    command
        .args(arguments)
        .env_remove("WAYLAND_DISPLAY")
        .env(DESKTOP_WAYLAND_DISPLAY, wayland_display);
    command
}

/// Return the process-local re-exec needed for a native frame, if any.
///
/// Called before GPUI, hook repair, singleton acquisition or session restore.
/// No launcher/config file is written and no server process is restarted.
/// `mode` is what `main` read from the arguments; they are read again here
/// only to hand the same ones to the re-exec.
pub fn relaunch_command(mode: &ClientMode) -> Result<Option<Command>, NativeWindowError> {
    if !needs_probe(mode, gpui::guess_compositor()) || probe_backend()? == NativeBackend::Wayland {
        return Ok(None);
    }
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let executable = env::current_exe().map_err(NativeWindowError::Executable)?;
    Ok(Some(x11_command(
        executable.into_os_string(),
        &args,
        env::var_os("WAYLAND_DISPLAY").unwrap_or_default(),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    // @lat: [[test#GPUI Client Headless Suites#Native window backend selection]]
    #[test]
    fn only_interactive_wayland_terminals_probe_decorations() {
        let mode = |args: &[&str]| ClientMode::from_args(args);
        assert!(needs_probe(&mode(&[]), "Wayland"));
        assert!(needs_probe(&mode(&["--restore-child"]), "Wayland"));
        assert!(!needs_probe(&mode(&[]), "X11"));
        assert!(!needs_probe(&mode(&[]), "Headless"));
        for flag in [
            "--settings",
            "--help",
            "--version",
            "--vulkan-probe",
            "--terminal-image-renderer-probe",
        ] {
            assert!(!needs_probe(&mode(&[flag]), "Wayland"), "{flag}");
        }
    }

    // A windowless helper that probed could be stopped by a probe failure
    // before it did its work: the update-restart helper's parent has already
    // asked every window to quit by then.
    // @lat: [[test#GPUI Client Headless Suites#Native window backend selection]]
    #[test]
    fn windowless_helper_modes_never_probe_decorations() {
        for flag in [
            crate::server_lifecycle::FINISH_UPDATE_RESTART_ARG,
            "--register-launchd-replacement-for=alternate",
            "--unregister-launchd-inactive-for=primary",
            "--relaunch-clients-after-server=unchanged:7@70",
        ] {
            let mode = ClientMode::from_args([flag]);
            assert!(!mode.opens_terminal_window(), "{flag}");
            assert!(!needs_probe(&mode, "Wayland"), "{flag}");
            // Also when the flag rides beside a terminal one, as the re-exec
            // test below passes them.
            let beside = ClientMode::from_args(["--restore-child", flag]);
            assert!(!needs_probe(&beside, "Wayland"), "--restore-child {flag}");
        }
    }

    // @lat: [[test#GPUI Client Headless Suites#Native window backend selection]]
    #[test]
    fn native_wayland_wins_and_missing_x11_fails_instead_of_losing_controls() {
        let consulted_x11 = std::cell::Cell::new(false);
        assert_eq!(
            select_backend(true, || {
                consulted_x11.set(true);
                false
            })
            .unwrap(),
            NativeBackend::Wayland
        );
        assert!(!consulted_x11.get(), "native Wayland must not depend on DISPLAY");
        assert_eq!(select_backend(false, || true).unwrap(), NativeBackend::X11);
        assert!(matches!(select_backend(false, || false), Err(NativeWindowError::NoNativeFrame)));
    }

    // @lat: [[test#GPUI Client Headless Suites#Native window backend selection]]
    #[test]
    fn service_environment_keeps_wayland_after_backend_reexec() {
        let lookup = |key: &str| match key {
            DESKTOP_WAYLAND_DISPLAY => Some(OsString::from("wayland-original")),
            "XDG_SESSION_TYPE" => Some(OsString::from("wayland")),
            _ => None,
        };
        assert_eq!(desktop_env_from("WAYLAND_DISPLAY", lookup), Some("wayland-original".into()));
        assert_eq!(desktop_env_from("XDG_SESSION_TYPE", lookup), Some("wayland".into()));
        assert_eq!(desktop_env_from("DISPLAY", lookup), None);
        assert_eq!(desktop_env_from("WAYLAND_DISPLAY", |_| None), None);
        assert_eq!(
            desktop_env_from("WAYLAND_DISPLAY", |key| match key {
                "WAYLAND_DISPLAY" => Some("wayland-current".into()),
                _ => lookup(key),
            }),
            Some("wayland-current".into()),
            "a current desktop socket outranks an inherited marker"
        );
    }

    // @lat: [[test#GPUI Client Headless Suites#Native window backend selection]]
    #[test]
    fn reexec_preserves_arguments_and_desktop_environment() {
        let args = vec!["--restore-child".into(), "--finish-update-restart".into()];
        let command = x11_command("/opt/Scribe Client".into(), &args, "wayland-original".into());
        assert_eq!(command.get_program(), "/opt/Scribe Client");
        assert_eq!(command.get_args().collect::<Vec<_>>(), args);
        assert_eq!(
            command.get_envs().collect::<Vec<_>>(),
            vec![
                (
                    std::ffi::OsStr::new(DESKTOP_WAYLAND_DISPLAY),
                    Some(std::ffi::OsStr::new("wayland-original"))
                ),
                (std::ffi::OsStr::new("WAYLAND_DISPLAY"), None),
            ]
        );
    }
}
