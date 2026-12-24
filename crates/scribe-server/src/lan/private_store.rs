//! The one way a LAN trust store reaches disk: a whole TOML document written
//! to a private temporary file, synced, and renamed over the store, so a
//! reader sees the old document or the new one and never part of either.
//! Shared by the trusted-device and trusted-network stores, which differ in
//! what they hold and not in how it is saved.

use std::io::Write as _;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use serde::Serialize;

#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;

/// Why a store document did not reach disk. Each store folds this into its
/// own error, under the variants it already had.
#[derive(Debug)]
pub(super) enum WriteError {
    Io(std::io::Error),
    Serialize(String),
}

impl From<std::io::Error> for WriteError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// Replace the document at `path` with `value`, owner-private throughout: the
/// parent directory is made `0700`, the temporary file and the result `0600`.
pub(super) fn write_toml_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), WriteError> {
    ensure_private_parent(path)?;
    let content =
        toml::to_string_pretty(value).map_err(|error| WriteError::Serialize(error.to_string()))?;
    let tmp_path = private_temp_path(path);
    {
        let mut file = create_private_file(&tmp_path)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
    }
    if let Err(error) = std::fs::rename(&tmp_path, path) {
        drop(std::fs::remove_file(&tmp_path));
        return Err(error.into());
    }
    set_private_file_permissions(path)?;
    Ok(())
}

fn ensure_private_parent(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        set_private_dir_permissions(parent)?;
    }
    Ok(())
}

fn create_private_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        options.mode(PRIVATE_FILE_MODE);
    }
    let file = options.open(path)?;
    set_private_file_permissions(path)?;
    Ok(file)
}

#[cfg(unix)]
fn set_private_dir_permissions(path: &Path) -> std::io::Result<()> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(PRIVATE_DIR_MODE))
}

#[cfg(not(unix))]
fn set_private_dir_permissions(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn set_private_file_permissions(path: &Path) -> std::io::Result<()> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(PRIVATE_FILE_MODE))
}

#[cfg(not(unix))]
fn set_private_file_permissions(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

fn private_temp_path(path: &Path) -> PathBuf {
    let file_name = path.file_name().and_then(|name| name.to_str()).unwrap_or("lan_store");
    path.with_file_name(format!(".{file_name}.{}.{}.tmp", std::process::id(), unix_time_ms()))
}

/// Now, as Unix epoch milliseconds: the stores' record and document stamps.
pub(super) fn unix_time_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Serialize)]
    struct Document {
        version: u32,
    }

    /// The directory and the file end up owner-only, and nothing but the
    /// store is left in the directory after a replace.
    #[cfg(unix)]
    #[test]
    fn a_store_is_replaced_whole_and_stays_private() {
        let dir = std::env::temp_dir().join(format!(
            "scribe-private-store-{}-{}",
            std::process::id(),
            unix_time_ms()
        ));
        let path = dir.join("nested").join("store.toml");
        for version in [1, 2] {
            write_toml_atomic(&path, &Document { version }).expect("write the store");
            let read = std::fs::read_to_string(&path).expect("read back");
            assert_eq!(read, format!("version = {version}\n"));
        }
        let parent = path.parent().expect("parent");
        let mode = |of: &Path| of.metadata().expect("metadata").permissions().mode() & 0o777;
        assert_eq!((mode(parent), mode(&path)), (PRIVATE_DIR_MODE, PRIVATE_FILE_MODE));
        assert_eq!(std::fs::read_dir(parent).expect("list").count(), 1, "no temporary file left");
        std::fs::remove_dir_all(dir).expect("remove scratch dir");
    }
}
