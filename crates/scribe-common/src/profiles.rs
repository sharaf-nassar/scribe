use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::app::current_config_dir;
use crate::config::{ScribeConfig, load_config, save_config, write_atomic};
use crate::error::ScribeError;

const DEFAULT_PROFILE_NAME: &str = "default";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileStore {
    #[serde(default = "default_profile_name")]
    pub active_profile: String,
    #[serde(default)]
    pub profiles: BTreeMap<String, ScribeConfig>,
}

impl Default for ProfileStore {
    fn default() -> Self {
        Self { active_profile: default_profile_name(), profiles: BTreeMap::new() }
    }
}

fn default_profile_name() -> String {
    DEFAULT_PROFILE_NAME.to_owned()
}

fn validate_profile_name(name: &str) -> Result<String, ScribeError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(ScribeError::ConfigError {
            reason: String::from("profile name must not be empty"),
        });
    }

    if trimmed.chars().any(char::is_control) {
        return Err(ScribeError::ConfigError {
            reason: String::from("profile name must not contain control characters"),
        });
    }

    Ok(trimmed.to_owned())
}

fn ensure_profiles_dir() -> Result<PathBuf, ScribeError> {
    let Some(config_dir) = current_config_dir() else {
        return Err(ScribeError::ConfigError {
            reason: String::from("could not determine config directory"),
        });
    };

    std::fs::create_dir_all(&config_dir).map_err(|e| ScribeError::ConfigError {
        reason: format!("failed to create config directory {}: {e}", config_dir.display()),
    })?;
    Ok(config_dir)
}

#[must_use]
pub fn profile_store_path() -> Option<PathBuf> {
    current_config_dir().map(|dir| dir.join("profiles.toml"))
}

fn bootstrap_store_from_current_config() -> Result<ProfileStore, ScribeError> {
    let mut store = ProfileStore::default();
    store.profiles.insert(default_profile_name(), load_config()?);
    Ok(store)
}

fn normalize_store(store: &mut ProfileStore) -> Result<(), ScribeError> {
    if store.profiles.is_empty() {
        *store = bootstrap_store_from_current_config()?;
        return Ok(());
    }

    if store.active_profile.trim().is_empty() {
        store.active_profile = default_profile_name();
    }

    if !store.profiles.contains_key(&store.active_profile)
        && let Some(first) = store.profiles.keys().next().cloned()
    {
        store.active_profile = first;
    }

    Ok(())
}

pub fn load_profile_store() -> Result<ProfileStore, ScribeError> {
    let Some(path) = profile_store_path() else {
        return Err(ScribeError::ConfigError {
            reason: String::from("could not determine config directory"),
        });
    };

    let content = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return bootstrap_store_from_current_config();
        }
        Err(e) => {
            return Err(ScribeError::ConfigError {
                reason: format!("failed to read {}: {e}", path.display()),
            });
        }
    };

    let mut store: ProfileStore = toml::from_str(&content).map_err(|e| {
        ScribeError::ConfigError { reason: format!("profile store parse error: {e}") }
    })?;
    normalize_store(&mut store)?;
    Ok(store)
}

pub fn save_profile_store(store: &ProfileStore) -> Result<(), ScribeError> {
    let mut normalized = store.clone();
    normalize_store(&mut normalized)?;

    let scribe_dir = ensure_profiles_dir()?;
    let path = scribe_dir.join("profiles.toml");
    let content = toml::to_string_pretty(&normalized).map_err(|e| ScribeError::ConfigError {
        reason: format!("profile store serialize error: {e}"),
    })?;
    write_atomic(&path, content.as_bytes())?;
    Ok(())
}

pub fn list_profiles() -> Result<Vec<String>, ScribeError> {
    let store = load_profile_store()?;
    Ok(store.profiles.into_keys().collect())
}

pub fn active_profile_name() -> Result<String, ScribeError> {
    Ok(load_profile_store()?.active_profile)
}

pub fn save_current_as_profile(name: &str) -> Result<String, ScribeError> {
    let profile_name = validate_profile_name(name)?;
    let mut store = load_profile_store()?;
    store.profiles.insert(profile_name.clone(), load_config()?);
    save_profile_store(&store)?;
    Ok(profile_name)
}

/// The config a stored profile applies as: the stored table held to every
/// bound a config read from `config.toml` is held to.
///
/// `profiles.toml` is as hand-editable as `config.toml`, and a profile saved
/// by an older build predates the bounds. A switch writes this over
/// `config.toml` and hands it to the running window directly, so it is the one
/// place a stored profile reaches the program without passing the loader.
fn stored_profile(store: &ProfileStore, profile_name: &str) -> Result<ScribeConfig, ScribeError> {
    let stored = store.profiles.get(profile_name).cloned().ok_or_else(|| {
        ScribeError::ConfigError { reason: format!("profile not found: {profile_name}") }
    })?;
    Ok(stored.clamped())
}

pub fn switch_profile(name: &str) -> Result<ScribeConfig, ScribeError> {
    let profile_name = validate_profile_name(name)?;
    let mut store = load_profile_store()?;
    let config = stored_profile(&store, &profile_name)?;
    save_config(&config)?;
    store.active_profile = profile_name;
    save_profile_store(&store)?;
    Ok(config)
}

pub fn export_profile(name: &str, path: &Path) -> Result<PathBuf, ScribeError> {
    let profile_name = validate_profile_name(name)?;
    let store = load_profile_store()?;
    let config = store.profiles.get(&profile_name).ok_or_else(|| ScribeError::ConfigError {
        reason: format!("profile not found: {profile_name}"),
    })?;
    let content = toml::to_string_pretty(config).map_err(|e| ScribeError::ConfigError {
        reason: format!("profile serialize error: {e}"),
    })?;
    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| ScribeError::ConfigError {
            reason: format!("failed to create export directory {}: {e}", parent.display()),
        })?;
    }
    write_atomic(path, content.as_bytes())?;
    Ok(path.to_path_buf())
}

pub fn import_profile(name: &str, path: &Path, activate: bool) -> Result<String, ScribeError> {
    let profile_name = validate_profile_name(name)?;
    let content = std::fs::read_to_string(path).map_err(|e| ScribeError::ConfigError {
        reason: format!("failed to read {}: {e}", path.display()),
    })?;
    let parsed: ScribeConfig = toml::from_str(&content)
        .map_err(|e| ScribeError::ConfigError { reason: format!("profile parse error: {e}") })?;
    let config = parsed.clamped();

    let mut store = load_profile_store()?;
    store.profiles.insert(profile_name.clone(), config.clone());
    if activate {
        save_config(&config)?;
        store.active_profile.clone_from(&profile_name);
    }
    save_profile_store(&store)?;
    Ok(profile_name)
}

#[cfg(test)]
mod tests {
    use super::{ProfileStore, stored_profile};
    use crate::config::{FONT_SIZE_BOUND, STATUS_BAR_HEIGHT_BOUND};

    // @lat: [[test#Test Harness#Config bounds#A stored profile is clamped when it is applied]]
    #[test]
    fn a_stored_profile_is_held_to_the_bounds_when_it_is_applied() {
        let store: ProfileStore = toml::from_str(
            r#"
active_profile = "default"

[profiles.default]

[profiles.huge.appearance]
font_size = 500.0
status_bar_height = 500.0

[profiles.huge.remote]
port = 443
"#,
        )
        .expect("profile store parses");

        // The store itself keeps what the file said.
        let raw = store.profiles.get("huge").expect("stored profile");
        assert!(raw.appearance.font_size > FONT_SIZE_BOUND.max);

        let applied = stored_profile(&store, "huge").expect("profile exists");
        assert!((applied.appearance.font_size - FONT_SIZE_BOUND.max).abs() < f32::EPSILON);
        assert!(
            (applied.appearance.status_bar_height - STATUS_BAR_HEIGHT_BOUND.max).abs()
                < f32::EPSILON
        );
        // What the runtime honours as given is not narrowed, as on any load.
        assert_eq!(applied.remote.port, 443);

        assert!(stored_profile(&store, "absent").is_err());
    }
}
