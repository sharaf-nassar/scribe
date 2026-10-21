//! Shared terminal-image types plus desktop configuration-based advertisement.

pub use scribe_remote_core::terminal_images::*;

/// The desktop viewer's complete v1 capability when the master switch is on.
/// Mobile clients advertise their actually implemented renderer independently.
// @lat: [[terminal-images#Terminal Images#Image Master Switch]]
#[must_use]
pub fn advertised_capabilities() -> TerminalImageCapabilities {
    if crate::config::load_config().unwrap_or_default().terminal.images.enabled {
        TerminalImageCapabilities::V1
    } else {
        TerminalImageCapabilities::default()
    }
}
