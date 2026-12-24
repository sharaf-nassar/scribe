//! Peer, refusal and trust payloads of the Tailscale and LAN remote surfaces.
//!
//! Carried by the remote variants of [`super::ClientMessage`] and
//! [`super::ServerMessage`]. Re-exported from [`crate::protocol`], so every
//! path through that module keeps working.

use serde::{Deserialize, Serialize};

#[cfg(doc)]
use super::{ClientMessage, REMOTE_PROTOCOL_VERSION, ServerMessage};

/// Feature 013: one machine on this one's tailnet for the connect picker,
/// resolved from THIS machine's own `LocalAPI` status and carried in
/// [`ServerMessage::RemotePeerList`]. Being listed admits nothing: the machine
/// dialed still has to approve this device.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemotePeerInfo {
    /// `MagicDNS` short name; shown in the picker and usable as a dial target.
    pub name: String,
    /// Tailnet address to dial (literal IP or MagicDNS-resolvable host).
    pub addr: String,
    /// Whether the peer is currently reachable; offline peers are greyed/omitted.
    pub online: bool,
}

/// The canonical remote-refusal taxonomy, for both remote transports. Carried
/// in [`ServerMessage::LanApprovalResult`] `refusal`, in
/// [`ServerMessage::RemoteDisconnect`] `reason`, and in the server audit log, so
/// refusal reasons never drift between the wire and the log. Each variant maps
/// 1:1 to the distinct failure copy (contracts/settings-and-config.md). There is
/// deliberately NO `IdentityChanged` variant: trust is keyed by
/// `device_id = SHA-256(SPKI)`, so a reinstalled/rekeyed peer presents a new,
/// unpinned `device_id` and is simply an unknown device requiring fresh approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LanRefusal {
    /// The owning user declined the approval prompt (or it timed out).
    Declined,
    /// The owning machine raced leaving a trusted network (now dormant).
    NotTrustedNetwork,
    /// Access on the transport dialed was turned off, mid-handshake or under a
    /// live connection.
    Disabled,
    /// Exact [`REMOTE_PROTOCOL_VERSION`] match failed (both versions named).
    IncompatibleVersion,
    /// The connection cap of the transport dialed was reached.
    Busy,
}

/// Feature 014: one LAN peer discovered via mDNS on the current network,
/// resolved from THIS machine's own discovery view and carried in
/// [`ServerMessage::LanPeerList`] for the connect picker.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LanPeerInfo {
    /// mDNS instance / display name shown in the picker.
    pub name: String,
    /// Peer machine hostname (mDNS TXT `host`); the name-match key for
    /// LAN↔tailnet dedup against the tailnet `MagicDNS` name.
    pub host: String,
    /// Resolved LAN address to dial (filtered to the current subnet).
    pub addr: String,
    /// Control port from the SRV record.
    pub port: u16,
    /// [`REMOTE_PROTOCOL_VERSION`] from TXT `protovers`; the picker keeps an
    /// incompatible peer visible with update guidance but prevents connecting.
    pub protovers: u32,
    /// Whether the peer is currently advertised; evicted peers are greyed/omitted.
    pub online: bool,
}

/// Feature 014: one approved LAN device for the Settings "Local network"
/// trusted-devices list, carried in [`ServerMessage::TrustedDeviceList`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustedDeviceInfo {
    /// Lowercase hex of the 32-byte `device_id = SHA-256(SPKI)`; the revoke key
    /// echoed back in [`ClientMessage::RevokeTrustedDevice`].
    pub device_id_hex: String,
    /// Human label (the peer's advertised name at approval time).
    pub label: String,
    /// Word-list fingerprint for the list display (research D8).
    pub fingerprint_words: String,
    /// Approval time, Unix epoch milliseconds.
    pub approved_at: u64,
}

/// Feature 014: one trusted network for the Settings "Local network"
/// trusted-networks list, carried in [`ServerMessage::TrustedNetworkList`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustedNetworkInfo {
    /// Record id; the removal key echoed back in
    /// [`ClientMessage::RemoveTrustedNetwork`].
    pub id: String,
    /// User-facing label (SSID when known, else a gateway-derived default).
    pub label: String,
    /// Normalized lowercase default-gateway MAC (the primary match anchor).
    pub gateway_mac: String,
    /// Local subnet in CIDR form (e.g. `192.168.1.0/24`; secondary corroborator).
    pub subnet_cidr: String,
    /// SSID display hint; `None` on wired links or where the OS withholds it.
    #[serde(default)]
    pub ssid: Option<String>,
    /// When the network was trusted, Unix epoch milliseconds.
    pub added_at: u64,
}
