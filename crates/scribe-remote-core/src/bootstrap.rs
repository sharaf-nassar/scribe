//! Additive preamble fields understood independently of desktop protocol versions.

use serde::{Deserialize, Serialize};

pub const SESSION_VERSION: u16 = 1;
pub const PREAMBLE_LIMIT: u32 = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub versions: Vec<u16>,
}

impl Offer {
    #[must_use]
    pub fn v1() -> Self {
        Self { versions: vec![SESSION_VERSION] }
    }

    #[must_use]
    pub fn supported(&self) -> bool {
        self.versions.len() <= 8 && self.versions.contains(&SESSION_VERSION)
    }
}

/// Same discriminator and legacy fields as the existing remote preambles.
/// Old servers ignore the offer and refuse reserved desktop version zero.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Preamble {
    RemoteHandshake {
        remote_protocol_version: u32,
        scribe_version: String,
        device_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_profile: Option<Offer>,
    },
    LanHello {
        device_name: String,
        remote_protocol_version: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_profile: Option<Offer>,
    },
}

/// A decoded preamble, scoped to the transport that admitted it.
#[derive(Debug, Clone)]
pub struct Hello {
    pub device_name: String,
    pub desktop_version: u32,
    pub session_profile: Option<Offer>,
}

impl Hello {
    #[must_use]
    pub fn compatible(&self, desktop_version: u32) -> bool {
        self.device_name.len() <= 128
            && self.session_profile.as_ref().map_or_else(
                || self.desktop_version == desktop_version,
                |offer| self.desktop_version == 0 && offer.supported(),
            )
    }
}
