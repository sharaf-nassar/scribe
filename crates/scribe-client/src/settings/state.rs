//! Settings window state persistence.
//!
//! Reads/writes `$XDG_STATE_HOME/scribe/settings_state.toml` containing the
//! window geometry. Ported from the deleted settings crate; the GTK-specific
//! `SettingsWindowGeometry` type is replaced by the local
//! [`SettingsWindowGeometry`] so this module has no GTK/wry dependency.
//!
//! The window saves its geometry when it closes (see
//! [`crate::settings::window`]), and the next open reads it back for its size
//! and, when no launcher anchor owns the position, for where it sits.

use std::path::{Path, PathBuf};

use scribe_common::app::current_state_dir;

/// Persisted settings window geometry (screen position + size), in the same
/// integer-pixel shape the old GTK settings process wrote so on-disk state
/// round-trips across the cutover.
///
/// The position is absent where the platform does not report one: Wayland
/// answers `(0, 0)` for every window, and persisting that would put the window
/// in the corner of a later X11 session. A file the old app wrote always has
/// both coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SettingsWindowGeometry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    pub width: i32,
    pub height: i32,
}

impl SettingsWindowGeometry {
    /// The saved top-left corner, when both coordinates were recorded.
    #[must_use]
    pub fn origin(self) -> Option<(i32, i32)> {
        self.x.zip(self.y)
    }
}

/// Persisted settings window state.
///
/// The old app also wrote an `open` flag here. Nothing reads it any more, so it
/// is no longer written; a file that still carries it parses unchanged.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct SettingsState {
    /// Saved window geometry (position + size).
    pub geometry: Option<SettingsWindowGeometry>,
}

/// Resolve the state file path: `$XDG_STATE_HOME/scribe/settings_state.toml`.
fn state_path() -> Option<PathBuf> {
    current_state_dir().map(|dir| dir.join("settings_state.toml"))
}

/// Load settings state from disk. Returns defaults if absent or unparseable.
#[must_use]
pub fn load() -> SettingsState {
    state_path().map_or_else(SettingsState::default, |path| load_from(&path))
}

fn load_from(path: &Path) -> SettingsState {
    match std::fs::read_to_string(path) {
        Ok(content) => toml::from_str(&content).unwrap_or_else(|e| {
            tracing::warn!(path = %path.display(), error = %e, "settings state parse error, using defaults");
            SettingsState::default()
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SettingsState::default(),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "failed to read settings state");
            SettingsState::default()
        }
    }
}

/// Save settings state to disk. Creates parent directories if needed.
pub fn save(state: &SettingsState) {
    let Some(path) = state_path() else {
        tracing::warn!("no XDG state directory, cannot save settings state");
        return;
    };
    save_to(&path, state);
}

fn save_to(path: &Path, state: &SettingsState) {
    if let Some(parent) = path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        tracing::warn!(path = %parent.display(), "failed to create state dir: {e}");
        return;
    }
    match toml::to_string_pretty(state) {
        Ok(content) => {
            if let Err(e) = std::fs::write(path, content) {
                tracing::warn!(path = %path.display(), "failed to write settings state: {e}");
            }
        }
        Err(e) => tracing::warn!("failed to serialize settings state: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{SettingsState, SettingsWindowGeometry, load_from, save_to};

    fn scratch_file(label: &str) -> std::path::PathBuf {
        std::env::temp_dir()
            .join(format!("scribe-settings-state-{label}-{}", std::process::id()))
            .join("settings_state.toml")
    }

    // @lat: [[test#GPUI Settings Window#Saved geometry round trips]]
    #[test]
    fn saved_geometry_reads_back_with_and_without_a_position() {
        let path = scratch_file("round-trip");
        for geometry in [
            SettingsWindowGeometry { x: Some(-40), y: Some(72), width: 1200, height: 800 },
            SettingsWindowGeometry { x: None, y: None, width: 1040, height: 720 },
        ] {
            save_to(&path, &SettingsState { geometry: Some(geometry) });
            assert_eq!(load_from(&path).geometry, Some(geometry));
        }
        assert_eq!(
            SettingsWindowGeometry { x: None, y: Some(3), width: 1, height: 1 }.origin(),
            None
        );
        drop(std::fs::remove_dir_all(path.parent().expect("scratch dir")));
    }

    // @lat: [[test#GPUI Settings Window#Saved geometry round trips]]
    #[test]
    fn a_state_file_from_the_retired_app_still_loads() {
        let path = scratch_file("legacy");
        std::fs::create_dir_all(path.parent().expect("scratch dir")).expect("scratch dir");
        std::fs::write(
            &path,
            "open = true\n\n[geometry]\nx = 10\ny = 20\nwidth = 1100\nheight = 760\n",
        )
        .expect("legacy state file");

        let geometry = load_from(&path).geometry.expect("legacy geometry");
        assert_eq!(geometry.origin(), Some((10, 20)));
        assert_eq!((geometry.width, geometry.height), (1100, 760));
        drop(std::fs::remove_dir_all(path.parent().expect("scratch dir")));
    }
}
