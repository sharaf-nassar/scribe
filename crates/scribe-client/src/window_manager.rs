//! Window manager rows for the command palette.
//!
//! The server keeps every window that still has sessions, including ones this
//! machine is not showing: a window another device opened from the remote
//! picker, or one whose client went away. Nothing else on the owning machine
//! lists those, so they were unreachable until the next clean start. The
//! manager lists every window with where it is open and what Enter does to it.
//!
//! This module is the pure half: it turns the server's `WindowList` reply into
//! palette rows. The shell supplies the two facts only it knows (which window
//! is asking, and which other windows this process hosts) and performs the
//! chosen row's effect.

use scribe_common::config::SharingMode;
use scribe_common::ids::WindowId;
use scribe_common::protocol::{AutomationAction, WindowInfo};

use crate::command_palette::{CommandPaletteEntry, PaletteAction, PaletteBadge};

/// Where a window is open, seen from the window asking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowPlace {
    /// The window the manager was opened from.
    Current,
    /// Shown on this machine, by this process or another Scribe process.
    Open,
    /// Attached only by other devices. `shared` is whether this machine can
    /// join alongside them; otherwise opening it takes control from them.
    Remote { shared: bool },
    /// Its sessions are running but no client shows it anywhere.
    Background,
}

impl WindowPlace {
    /// The group's position in the list: what is on screen first.
    const fn rank(self) -> u8 {
        match self {
            Self::Current => 0,
            Self::Open => 1,
            Self::Remote { .. } => 2,
            Self::Background => 3,
        }
    }
}

/// The names of the devices attached to `window` from other machines, for
/// display. Two devices can advertise one name, so this is not a count.
fn remote_devices(window: &WindowInfo) -> Vec<&str> {
    let mut devices: Vec<&str> =
        window.participants.iter().map(|device| device.device_name.as_str()).collect();
    // A server that predates sharing names only the one controller.
    if devices.is_empty()
        && let Some(controller) = &window.controller
    {
        devices.push(&controller.device_name);
    }
    devices.dedup();
    devices
}

/// How many participants are attached to `window` from other machines.
fn remote_count(window: &WindowInfo) -> usize {
    window.participants.len().max(usize::from(window.controller.is_some()))
}

/// Classify `window` for the window whose id is `own`, given the windows this
/// process hosts (`here`).
///
/// A window this process hosts counts as open even when the server lists only a
/// remote controller for it: that is a window another device took over, and its
/// local view is still on screen offering to take it back.
#[must_use]
pub fn window_place(window: &WindowInfo, own: Option<WindowId>, here: &[WindowId]) -> WindowPlace {
    if Some(window.window_id) == own {
        return WindowPlace::Current;
    }
    let remote = remote_count(window);
    // `participant_count` is 0 from a server that predates sharing, where a
    // connected window always has exactly one participant.
    let local = window.connected && window.participant_count.max(1) > remote;
    if local || here.contains(&window.window_id) {
        WindowPlace::Open
    } else if window.connected {
        WindowPlace::Remote { shared: window.mode == Some(SharingMode::FreeForAll) }
    } else {
        WindowPlace::Background
    }
}

/// Longest tab title a row shows before it is cut, so one row stays one line.
const TAB_TITLE_CHARS: usize = 60;

/// The windows the owning machine opens on its own: ones only other devices
/// have open, where this machine can join without taking anything from them.
///
/// A window a device controls exclusively is left alone, because showing it
/// here would take it away, and so is a background window: nothing says its own
/// client is not simply reconnecting.
pub fn windows_to_adopt<'a>(
    windows: &'a [WindowInfo],
    own: Option<WindowId>,
    here: &'a [WindowId],
) -> impl Iterator<Item = &'a WindowInfo> {
    windows.iter().filter(move |window| {
        window_place(window, own, here) == (WindowPlace::Remote { shared: true })
    })
}

/// The notice the owning machine shows when it opens a window on its own.
#[must_use]
pub fn adoption_notice(window: &WindowInfo) -> String {
    format!("Opened a window from {}", remote_devices(window).join(", "))
}

/// The row title: the window's workspace names. A window with none is titled by
/// the tab it shows when this process hosts it (what its titlebar reads), and
/// by its id otherwise, since the server lists no tab titles.
fn window_label(window: &WindowInfo, shown_tabs: &[(WindowId, String)]) -> String {
    if !window.workspace_names.is_empty() {
        return window.workspace_names.join(", ");
    }
    let Some(tab) = shown_tabs
        .iter()
        .find(|(window_id, _)| *window_id == window.window_id)
        .map(|(_, tab)| tab.trim())
        .filter(|tab| !tab.is_empty())
    else {
        return format!("Untitled window · {}", window.window_id);
    };
    if tab.chars().count() > TAB_TITLE_CHARS {
        format!("{}…", tab.chars().take(TAB_TITLE_CHARS).collect::<String>().trim_end())
    } else {
        tab.to_owned()
    }
}

fn window_detail(window: &WindowInfo, place: WindowPlace) -> String {
    let devices = remote_devices(window).join(", ");
    let state = match place {
        WindowPlace::Remote { shared: true } => Some(format!("open on {devices} only")),
        WindowPlace::Remote { shared: false } => Some(format!("controlled by {devices}")),
        WindowPlace::Background => Some("not open on any device".to_owned()),
        WindowPlace::Current | WindowPlace::Open if devices.is_empty() => None,
        // An exclusive window names its remote controller; a shared one does not.
        WindowPlace::Current | WindowPlace::Open if window.controller.is_some() => {
            Some(format!("controlled by {devices}"))
        }
        WindowPlace::Current | WindowPlace::Open => Some(format!("shared with {devices}")),
    };
    // A window this process just opened is not in the server's list yet.
    let sessions = match window.session_count {
        0 => None,
        1 => Some("1 session".to_owned()),
        count => Some(format!("{count} sessions")),
    };
    sessions.into_iter().chain(state).collect::<Vec<_>>().join(" · ")
}

fn window_entry(label: String, window: &WindowInfo, place: WindowPlace) -> CommandPaletteEntry {
    let (badge, accent, confirm) = match place {
        WindowPlace::Current => ("This window", false, "Stay here"),
        WindowPlace::Open => ("Open", false, "Switch"),
        WindowPlace::Remote { shared: true } => ("Remote", true, "Open here"),
        WindowPlace::Remote { shared: false } => ("Remote", true, "Take control"),
        WindowPlace::Background => ("Background", true, "Open here"),
    };
    let detail = window_detail(window, place);
    let mut entry = CommandPaletteEntry::new(
        label,
        PaletteAction::SwitchToWindow {
            window: window.window_id,
            take_control: place == (WindowPlace::Remote { shared: false }),
        },
    );
    entry.detail = (!detail.is_empty()).then_some(detail);
    entry.badge = Some(PaletteBadge { text: badge.to_owned(), accent });
    entry.confirm = Some(confirm);
    entry
}

/// The window manager's rows: every window in `windows` grouped by
/// [`WindowPlace`], then a row that opens a new one.
///
/// Within a group the order is by title and then id, so a refresh never
/// reshuffles rows under the selection. `shown_tabs` holds the shown tab's
/// title for each window this process hosts, the asking one included.
#[must_use]
pub fn window_entries(
    windows: &[WindowInfo],
    own: Option<WindowId>,
    here: &[WindowId],
    shown_tabs: &[(WindowId, String)],
) -> Vec<CommandPaletteEntry> {
    let mut rows: Vec<(WindowPlace, String, &WindowInfo)> = windows
        .iter()
        .map(|window| (window_place(window, own, here), window_label(window, shown_tabs), window))
        .collect();
    rows.sort_by_cached_key(|(place, label, window)| {
        (place.rank(), label.to_lowercase(), window.window_id.to_full_string())
    });
    let mut entries: Vec<CommandPaletteEntry> =
        rows.into_iter().map(|(place, label, window)| window_entry(label, window, place)).collect();
    let mut new_window = CommandPaletteEntry::automation("New window", AutomationAction::NewWindow);
    new_window.detail = Some("Start an empty window on this machine".to_owned());
    new_window.confirm = Some("Open");
    entries.push(new_window);
    entries
}

/// The row a freshly opened manager highlights: the first window that is not
/// the one asking, so Enter switches away like a window switcher does.
#[must_use]
pub fn initial_selection(entries: &[CommandPaletteEntry], own: Option<WindowId>) -> usize {
    entries
        .iter()
        .position(|entry| {
            matches!(entry.action, PaletteAction::SwitchToWindow { window, .. } if Some(window) != own)
        })
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use scribe_common::protocol::ControllerInfo;

    use super::*;

    fn device(name: &str) -> ControllerInfo {
        ControllerInfo { device_name: name.to_owned() }
    }

    fn window(names: &[&str], sessions: usize) -> WindowInfo {
        WindowInfo {
            window_id: WindowId::new(),
            session_count: sessions,
            connected: true,
            workspace_names: names.iter().map(|&name| name.to_owned()).collect(),
            controller: None,
            participants: Vec::new(),
            mode: Some(SharingMode::SingleController),
            participant_count: 1,
        }
    }

    /// A window only `devices` are attached to, in the given sharing mode.
    fn remote_only(names: &[&str], devices: &[&str], mode: SharingMode) -> WindowInfo {
        WindowInfo {
            controller: (mode == SharingMode::SingleController)
                .then(|| devices.first().map(|name| device(name)))
                .flatten(),
            participants: devices.iter().map(|name| device(name)).collect(),
            mode: Some(mode),
            participant_count: devices.len(),
            ..window(names, 1)
        }
    }

    fn background(names: &[&str], sessions: usize) -> WindowInfo {
        WindowInfo { connected: false, mode: None, participant_count: 0, ..window(names, sessions) }
    }

    // @lat: [[client#GPUI Overlays#Window Manager#Window places follow who is attached]]
    #[test]
    fn window_places_follow_who_is_attached() {
        let own = window(&["scribe"], 3);
        let sibling = window(&["musee"], 2);
        let shared_remote = remote_only(&["landing"], &["laptop-2"], SharingMode::FreeForAll);
        let exclusive_remote =
            remote_only(&["route"], &["laptop-2"], SharingMode::SingleController);
        let detached = background(&["scratch"], 1);
        let me = Some(own.window_id);

        assert_eq!(window_place(&own, me, &[]), WindowPlace::Current);
        assert_eq!(window_place(&sibling, me, &[]), WindowPlace::Open);
        assert_eq!(window_place(&shared_remote, me, &[]), WindowPlace::Remote { shared: true });
        assert_eq!(window_place(&exclusive_remote, me, &[]), WindowPlace::Remote { shared: false });
        assert_eq!(window_place(&detached, me, &[]), WindowPlace::Background);

        // A shared window this machine also shows is open here, not remote.
        let shared_here = WindowInfo { participant_count: 2, ..shared_remote.clone() };
        assert_eq!(window_place(&shared_here, me, &[]), WindowPlace::Open);
        // A window a device took over is still on screen in this process.
        assert_eq!(
            window_place(&exclusive_remote, me, &[exclusive_remote.window_id]),
            WindowPlace::Open
        );
        // Two devices advertising one name are still two remote participants.
        let twins = remote_only(&["twins"], &["laptop", "laptop"], SharingMode::FreeForAll);
        assert_eq!(window_place(&twins, me, &[]), WindowPlace::Remote { shared: true });
        // A server that predates sharing reports no participants at all.
        let legacy_local = WindowInfo { mode: None, participant_count: 0, ..window(&["old"], 1) };
        let legacy_remote = WindowInfo { controller: Some(device("desk")), ..legacy_local.clone() };
        assert_eq!(window_place(&legacy_local, me, &[]), WindowPlace::Open);
        assert_eq!(window_place(&legacy_remote, me, &[]), WindowPlace::Remote { shared: false });
    }

    // @lat: [[client#GPUI Overlays#Window Manager#Rows say where a window is and what Enter does]]
    #[test]
    fn rows_say_where_a_window_is_and_what_enter_does() {
        let own = window(&["scribe", "quill"], 3);
        let sibling = window(&["musee"], 1);
        let shared_remote = remote_only(&["landing"], &["laptop-2"], SharingMode::FreeForAll);
        let exclusive_remote =
            remote_only(&["route"], &["desk", "phone"], SharingMode::SingleController);
        let detached = background(&[], 2);
        // Deliberately out of display order.
        let windows = [
            detached.clone(),
            exclusive_remote.clone(),
            sibling.clone(),
            shared_remote.clone(),
            own.clone(),
        ];
        let rows = window_entries(&windows, Some(own.window_id), &[], &[]);
        let seen: Vec<_> = rows
            .iter()
            .map(|row| {
                (
                    row.label.clone(),
                    row.detail.clone().unwrap_or_default(),
                    row.badge.as_ref().map(|badge| (badge.text.as_str(), badge.accent)),
                    row.confirm,
                )
            })
            .collect();
        assert_eq!(
            seen,
            vec![
                (
                    "scribe, quill".to_owned(),
                    "3 sessions".to_owned(),
                    Some(("This window", false)),
                    Some("Stay here")
                ),
                ("musee".to_owned(), "1 session".to_owned(), Some(("Open", false)), Some("Switch")),
                (
                    "landing".to_owned(),
                    "1 session · open on laptop-2 only".to_owned(),
                    Some(("Remote", true)),
                    Some("Open here"),
                ),
                (
                    "route".to_owned(),
                    "1 session · controlled by desk, phone".to_owned(),
                    Some(("Remote", true)),
                    Some("Take control"),
                ),
                (
                    format!("Untitled window · {}", detached.window_id),
                    "2 sessions · not open on any device".to_owned(),
                    Some(("Background", true)),
                    Some("Open here"),
                ),
                (
                    "New window".to_owned(),
                    "Start an empty window on this machine".to_owned(),
                    None,
                    Some("Open"),
                ),
            ]
        );
        // Only the row that says it takes control is allowed to.
        assert_eq!(
            rows[2].action,
            PaletteAction::SwitchToWindow { window: shared_remote.window_id, take_control: false }
        );
        assert_eq!(
            rows[3].action,
            PaletteAction::SwitchToWindow {
                window: exclusive_remote.window_id,
                take_control: true
            }
        );

        // Enter on a fresh manager switches away from the window asking.
        assert_eq!(initial_selection(&rows, Some(own.window_id)), 1);
        let alone = window_entries(std::slice::from_ref(&own), Some(own.window_id), &[], &[]);
        assert_eq!(initial_selection(&alone, Some(own.window_id)), 0);

        // A window this machine shows alongside a device says who shares it.
        let shared_here = WindowInfo { participant_count: 2, ..shared_remote };
        let shared_rows = window_entries(&[shared_here], Some(own.window_id), &[], &[]);
        assert_eq!(shared_rows[0].detail.as_deref(), Some("1 session · shared with laptop-2"));
        // A window this process just opened has no server row yet.
        let pending = WindowInfo { session_count: 0, ..sibling };
        assert_eq!(window_entries(&[pending], None, &[], &[])[0].detail, None);
    }

    // @lat: [[client#GPUI Overlays#Window Manager#Only shared remote windows are adopted]]
    #[test]
    fn only_shared_remote_windows_are_adopted() {
        let own = window(&["scribe"], 3);
        let sibling = window(&["musee"], 2);
        let shared_remote = remote_only(&["landing"], &["laptop-2"], SharingMode::FreeForAll);
        let exclusive_remote =
            remote_only(&["route"], &["laptop-2"], SharingMode::SingleController);
        let detached = background(&["scratch"], 1);
        let windows = [own.clone(), sibling, shared_remote.clone(), exclusive_remote, detached];
        let adopt = |here: &[WindowId]| -> Vec<WindowId> {
            windows_to_adopt(&windows, Some(own.window_id), here)
                .map(|window| window.window_id)
                .collect()
        };
        // Joining an exclusive window would take it; a background one may have
        // a client of its own on the way back.
        assert_eq!(adopt(&[]), [shared_remote.window_id]);
        // Once this process hosts it, it is not opened again.
        assert_eq!(adopt(&[shared_remote.window_id]), []);
        assert_eq!(adoption_notice(&shared_remote), "Opened a window from laptop-2");
    }

    // @lat: [[client#GPUI Overlays#Window Manager#Unnamed windows take their shown tab's title]]
    #[test]
    fn unnamed_windows_take_their_shown_tab_title() {
        let hosted = window(&[], 1);
        let long = window(&[], 1);
        let detached = background(&[], 2);
        let named = window(&["scribe"], 1);
        // A blank title is no title, and a named window keeps its names.
        let shown_tabs = [
            (hosted.window_id, " bash ".to_owned()),
            (long.window_id, "x".repeat(80)),
            (detached.window_id, "   ".to_owned()),
            (named.window_id, "vim".to_owned()),
        ];
        let rows = window_entries(&[hosted, long, detached.clone(), named], None, &[], &shown_tabs);
        let labels: Vec<&str> = rows.iter().map(|row| row.label.as_str()).collect();
        let cut = format!("{}…", "x".repeat(60));
        let untitled = format!("Untitled window · {}", detached.window_id);
        assert_eq!(labels, ["bash", "scribe", cut.as_str(), untitled.as_str(), "New window"]);
    }
}
