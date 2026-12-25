//! Portable session-access wire data. No PTY, GUI, filesystem or host service.

pub mod bootstrap;
#[cfg(feature = "client")]
pub mod client;
pub mod fingerprint;
pub mod frame;
pub mod framing;
#[cfg(feature = "identity")]
pub mod identity;
pub mod image_geometry;
pub mod image_scene;
pub mod keyboard;
pub mod kitty_placeholder;
pub mod layout;
pub mod palette;
pub mod project;
pub mod session;
pub mod terminal_images;
#[cfg(feature = "tls")]
pub mod tls;
