//! Native application shortcuts that sit above terminal key translation.
//!
//! These actions are intentionally separate from [`crate::keybindings`]:
//! `cmd+q` and `cmd+w` belong to the macOS application/window lifecycle, not
//! to a terminal pane, and must remain available while an overlay owns focus.

use gpui::App;

gpui::actions!(scribe, [Quit, CloseWindow, OpenLocalScribe]);

/// Install the standard macOS application shortcuts and native menu entries.
// @lat: [[client#Client#Input#Key Translation Priority]]
#[cfg(target_os = "macos")]
pub fn register(cx: &mut App) {
    use gpui::{KeyBinding, Menu, MenuItem, SystemMenuType};

    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
    ]);
    cx.set_menus([
        Menu::new("Scribe").items([
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Quit Scribe", Quit),
        ]),
        Menu::new("File").items([MenuItem::action("Close Window", CloseWindow)]),
    ]);
}

/// Other platforms retain their existing configurable keybinding defaults.
#[cfg(not(target_os = "macos"))]
pub fn register(_cx: &mut App) {}

/// Give a remote window's process a way back to this machine's own Scribe.
///
/// macOS treats the process as a second Scribe instance and sends it the Dock
/// click, which GPUI reports only while no window is visible. So a click on
/// the icon opens the local client when the remote window is minimized and no
/// local client is running. [`register_remote_window`] adds the icon's menu
/// item, which works at any time.
#[cfg(target_os = "macos")]
pub fn open_local_client_on_reopen(application: &gpui::Application) {
    application.on_reopen(|_| {
        // With a local client running, the click was for this window.
        if !crate::remote_dial::local_client_is_running() {
            crate::remote_dial::open_local_client();
        }
    });
}

/// Elsewhere a launcher starts a new process, which the singleton resolves.
#[cfg(not(target_os = "macos"))]
pub fn open_local_client_on_reopen(_application: &gpui::Application) {}

/// Add "Open Local Scribe" to a remote window's Dock menu. Call after
/// [`register`], which rebuilds the menu action table.
#[cfg(target_os = "macos")]
pub fn register_remote_window(cx: &mut App) {
    cx.set_dock_menu(vec![gpui::MenuItem::action("Open Local Scribe", OpenLocalScribe)]);
    cx.on_action(|_: &OpenLocalScribe, _| crate::remote_dial::open_local_client());
}

/// Only macOS has a Dock menu.
#[cfg(not(target_os = "macos"))]
pub fn register_remote_window(_cx: &mut App) {}
