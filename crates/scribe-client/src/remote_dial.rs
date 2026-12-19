//! Where a remote-control client is told to dial, and the local-socket probes
//! made before any dial.
//!
//! The connect picker ([`crate::remote`]) spawns a fresh client process per
//! remote-control window and names its target in the environment. Two
//! variables name the two routes to a machine, `SCRIBE_REMOTE_DIAL` for its
//! Tailscale address and `SCRIBE_LAN_DIAL` for its local-network one. They
//! differ in the default port and in what the window calls the connection, and
//! in nothing else: either way the dial is [`crate::lan_dial`]'s mutual TLS
//! and device approval. Tailscale once had a plaintext handshake of its own
//! here, gated on the peer's Tailscale account; it went when that rule turned
//! out to admit nobody on a tagged machine.
//!
//! A process launched by the raw plumbing hook keeps its own `--window-id` and
//! never takes over.

use std::time::Duration;

use scribe_common::framing::{read_message, write_message};
use scribe_common::ids::WindowId;
use scribe_common::protocol::{ClientMessage, ServerMessage};
use scribe_common::socket::server_socket_path;
use tokio::net::UnixStream;

use crate::remote::PeerTransport;

/// How long a transient local-socket probe (`GetRemoteEnv`) waits for its single
/// reply. The server answers from its own `LocalAPI` view with its own fail-closed
/// timeout, so anything slower is a wedged server rather than a slow tailnet.
const LOCAL_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// The Tailscale-route dial hook env var: `host` or `host:port`, a `MagicDNS`
/// name or IP.
pub const REMOTE_DIAL_ENV: &str = "SCRIBE_REMOTE_DIAL";
/// The local-network-route dial hook env var: `host` or `host:port` (resolved
/// subnet address).
pub const LAN_DIAL_ENV: &str = "SCRIBE_LAN_DIAL";
/// The claim-target env var set by the picker when spawning a remote-control
/// process: names an existing window to claim (absent ⇒ a fresh window).
pub const REMOTE_WINDOW_ENV: &str = "SCRIBE_REMOTE_WINDOW";
/// The explicit-attach marker env var: marks the explicit-attach path that may
/// displace a connected controller.
pub const REMOTE_TAKEOVER_ENV: &str = "SCRIBE_REMOTE_TAKEOVER";

/// Parse a `host` / `host:port` dial-target string shared by the plumbing hooks
/// (`SCRIBE_REMOTE_DIAL`, feature 013; `SCRIBE_LAN_DIAL`, feature 014). Returns
/// `None` when empty so the caller keeps the default local Unix-socket path.
/// Splits on the FINAL colon only when the host carries no colon of its own, so a
/// bare IPv6 literal falls through to `default_port` and is dialed verbatim.
#[must_use]
pub fn parse_dial_target(raw: &str, default_port: u16) -> Option<(String, u16)> {
    let target = raw.trim();
    if target.is_empty() {
        return None;
    }
    let (host, port) = match target.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && !host.contains(':') => {
            (host, port.parse::<u16>().unwrap_or(default_port))
        }
        _ => (target, default_port),
    };
    Some((host.to_owned(), port))
}

/// The peer this process was launched to control, and the route to it, from
/// the dial hooks. `None` — the normal case — keeps the client on its local
/// Unix socket.
///
/// The local network wins a double-set: it is the preferred route to the same
/// machine (research C3).
#[must_use]
pub fn target_from_env() -> Option<(PeerTransport, String, u16)> {
    [(PeerTransport::Lan, LAN_DIAL_ENV), (PeerTransport::Tailnet, REMOTE_DIAL_ENV)]
        .into_iter()
        .find_map(|(route, name)| {
            let raw = std::env::var(name).ok()?;
            let (host, port) = parse_dial_target(&raw, route.default_port())?;
            Some((route, host, port))
        })
}

/// Parse the optional `SCRIBE_REMOTE_WINDOW` claim target set by the connect
/// picker. `None` (unset, empty, or unparsable) creates a fresh window on the
/// peer; `Some` claims that existing window.
#[must_use]
pub fn remote_dial_window_from_env() -> Option<WindowId> {
    let raw = std::env::var(REMOTE_WINDOW_ENV).ok()?;
    parse_window_target(&raw)
}

/// Parse a `SCRIBE_REMOTE_WINDOW` value into a [`WindowId`]. Split out from the
/// env read so it is testable without mutating process env (which the workspace
/// lints ban). `None` for an empty or unparsable value.
#[must_use]
pub fn parse_window_target(raw: &str) -> Option<WindowId> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.parse::<WindowId>() {
        Ok(window_id) => Some(window_id),
        Err(error) => {
            tracing::warn!(%error, value = %trimmed, "invalid SCRIBE_REMOTE_WINDOW; ignoring");
            None
        }
    }
}

/// Whether `SCRIBE_REMOTE_TAKEOVER` marks this as the explicit-attach path that
/// may displace a connected controller. Only ever set by the picker's attach
/// action, never on the auto-reconnect path (FR-011).
#[must_use]
pub fn remote_dial_takeover_from_env() -> bool {
    std::env::var(REMOTE_TAKEOVER_ENV).is_ok_and(|value| flag_is_set(&value))
}

/// Parse a boolean env flag with the `1` / `true` spelling shared by the
/// feature-013 spawn markers. Split from the env read to stay testable.
#[must_use]
pub fn flag_is_set(value: &str) -> bool {
    let value = value.trim();
    value == "1" || value.eq_ignore_ascii_case("true")
}

/// Why a local probe could not be completed, in the shape the shell surfaces on
/// the status bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteDialError(String);

impl std::fmt::Display for RemoteDialError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Ask this machine's own server, on a transient local socket, for its tailnet
/// environment ([`ClientMessage::GetRemoteEnv`]) and return the raw reply.
///
/// The raw [`ServerMessage`] is returned rather than a parsed summary so the
/// caller folds it through the SAME handler the live reader uses — the reply is
/// a `RemoteEnv` either way, and there is exactly one place that knows what to
/// do with one.
///
/// # Errors
/// Returns [`RemoteDialError`] when the local server is unreachable, silent, or
/// closes before answering.
pub async fn probe_remote_env() -> Result<ServerMessage, RemoteDialError> {
    transient_local_request(ClientMessage::GetRemoteEnv).await.map_err(RemoteDialError)
}

/// Send one local-only first frame on a fresh Unix socket and read its single
/// reply, then drop the connection.
///
/// The server serves the local-only helper queries (`GetRemoteEnv`, and
/// feature 014's `GetLanEnv` / `GetLanDialIdentity`) as pre-`Hello` first frames
/// and closes afterwards, so a fresh socket per call is the protocol, not a
/// convenience — and it keeps these off the session connection whose ordering
/// keystrokes depend on. Shared with [`crate::lan_dial`] so both features open
/// their transient sockets exactly the same way.
///
/// # Errors
/// Returns the human-readable reason the round trip failed: the connect timed
/// out or was refused, the write failed, or the server did not answer in time.
pub async fn transient_local_request(request: ClientMessage) -> Result<ServerMessage, String> {
    let path = server_socket_path();
    let mut stream = tokio::time::timeout(LOCAL_PROBE_TIMEOUT, UnixStream::connect(&path))
        .await
        .map_err(|_| format!("connecting to {} timed out", path.display()))?
        .map_err(|error| format!("connecting to {} failed: {error}", path.display()))?;
    write_message(&mut stream, &request)
        .await
        .map_err(|error| format!("sending the local request failed: {error}"))?;
    tokio::time::timeout(LOCAL_PROBE_TIMEOUT, read_message::<ServerMessage, _>(&mut stream))
        .await
        .map_err(|_| String::from("the local server did not answer in time"))?
        .map_err(|error| format!("the local server closed before answering: {error}"))
}

#[cfg(test)]
mod tests;
