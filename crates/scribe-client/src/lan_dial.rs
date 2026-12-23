//! The remote dial: mutual TLS and device approval, on either route.
//!
//! Built as feature 014's LAN dial and named for it; a peer reached over
//! Tailscale is dialed the same way. A client reaches a peer over TCP → pinned
//! mutual TLS →
//! [`LanHello`](scribe_common::protocol::ClientMessage::LanHello) preamble → the
//! owning side's device-approval gate, and only then sends the ordinary
//! `Hello`. Past that gate the link behaves byte-identically to the local Unix
//! socket, which is why the shell can hand the encrypted stream straight to the
//! same reader / writer pair.
//!
//! Two things shape it:
//!
//! * **Identity comes from the local server, not the keyring.** The dialer must
//!   present this machine's persistent device certificate so an approval can be
//!   remembered (US2), but the sealed private key is granted only to the binary
//!   that created it — on macOS by a legacy `SecKeychain` per-item ACL that
//!   denies any other binary with no usable prompt. So the client asks its OWN
//!   co-located `scribe-server` over the local socket
//!   ([`ClientMessage::GetLanDialIdentity`]) and rebuilds a [`DeviceIdentity`]
//!   from the returned DER. Used on every platform for uniformity, and it fails
//!   closed: no identity means no dial.
//! * **The preamble can block on a human.** An unknown device is answered with
//!   [`LanApprovalPending`](ServerMessage::LanApprovalPending) and then held —
//!   no window or session data crosses — until the owning user decides or the
//!   peer's hold times out. [`handshake`] reports that interim state through a
//!   callback so the window can say so, and keeps reading for the terminal
//!   [`LanApprovalResult`](ServerMessage::LanApprovalResult).
//!
//! The security-critical verifier is NOT duplicated here: this reuses the
//! server-owned `scribe_server::lan::{identity, tls}` exactly as the winit
//! client does, so the SPKI pinning and the delegated handshake-signature check
//! live in one place.

use std::sync::Arc;
use std::time::Duration;

use scribe_common::framing::{read_message, write_message};
use scribe_common::protocol::{ClientMessage, REMOTE_PROTOCOL_VERSION, ServerMessage};
use scribe_server::lan::identity::DeviceIdentity;
use scribe_server::lan::tls::{DevicePins, LanTls};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

pub use scribe_server::lan::tls::DeviceId;

use crate::remote::LanConnectOutcome;

/// How long a TCP connect to a peer may take before it is abandoned. A peer on
/// the same subnet, or a `MagicDNS` name, either answers promptly or is not
/// reachable; anything slower is indistinguishable from unreachable to a user
/// waiting on a window.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// The dialer-side encrypted stream once the mutual-TLS handshake completes.
pub type LanStream = tokio_rustls::client::TlsStream<TcpStream>;

/// Whose failure a [`LanDialError`] is. The three call for different answers:
/// one is this machine's to fix, one is the peer's, and one must never be
/// retried into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LanDialErrorKind {
    /// This machine's own server did not answer, or gave no usable device
    /// identity. Nothing was sent to the peer, so the peer is not at fault.
    Local,
    /// The peer could not be reached, or the TLS handshake with it failed.
    Unreachable,
    /// The address answered with a different device identity than expected.
    PeerChanged,
}

/// Why a dial could not be started or completed, in the shape the shell
/// logs as window status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanDialError {
    message: String,
    kind: LanDialErrorKind,
}

impl LanDialError {
    #[must_use]
    pub fn new(kind: LanDialErrorKind, message: String) -> Self {
        Self { message, kind }
    }

    fn local(message: String) -> Self {
        Self::new(LanDialErrorKind::Local, message)
    }

    fn unreachable(message: String) -> Self {
        Self::new(LanDialErrorKind::Unreachable, message)
    }

    /// Whose failure this is.
    #[must_use]
    pub fn kind(&self) -> LanDialErrorKind {
        self.kind
    }
}

impl std::fmt::Display for LanDialError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// This machine's advertised display name in the `LanHello` preamble.
///
/// Display only — never a trust key. Identity is the pinned TLS client
/// certificate; this is what the owning user sees on the approval prompt.
#[must_use]
pub fn local_device_name() -> String {
    nix::unistd::gethostname()
        .map_or_else(|_| String::from("localhost"), |name| name.to_string_lossy().into_owned())
}

/// The connecting side keeps no trusted-*server* pin store: device approval is
/// owning-side (the listener gates the dialer, not the reverse), so the
/// reused verifier encrypts the link and proves the peer holds its key. The
/// dialer can compare the observed identity to a window's expected peer without
/// using the verifier's known/pending classification.
struct NoServerPins;

impl DevicePins for NoServerPins {
    fn is_pinned(&self, _device_id: &DeviceId) -> bool {
        false
    }
}

/// A ready-to-use dialer: this machine's mutual-TLS identity plus the peer's
/// address. Built for one attempt and dropped with it: the identity is fetched
/// from the local server each time and never kept, so every dial and redial
/// depends on that server answering.
pub struct LanDialer {
    tls: LanTls,
    host: String,
    port: u16,
}

impl LanDialer {
    /// Fetch this machine's device identity from its co-located server and build
    /// the pinned mutual-TLS dialer for `host:port`.
    ///
    /// # Errors
    /// Returns [`LanDialError`] when the local server is unreachable, reports no
    /// identity, or returns DER the identity layer rejects — each of which must
    /// stop the dial rather than fall back to an anonymous connection.
    pub async fn build(host: String, port: u16) -> Result<Self, LanDialError> {
        let (cert_der, key_der) = fetch_dial_identity().await?;
        let identity = DeviceIdentity::from_der(cert_der, key_der).map_err(|error| {
            LanDialError::local(format!("device identity is unusable: {error}"))
        })?;
        tracing::info!(
            device_id = %identity.device_id_hex(),
            "built the dial identity from the local server"
        );
        Ok(Self {
            tls: LanTls::new(identity.cert_chain(), identity.signing_key(), Arc::new(NoServerPins)),
            host,
            port,
        })
    }

    /// Dial the peer over TCP and mutual TLS without an expected device identity.
    ///
    /// # Errors
    /// Returns [`LanDialError`] on a TCP or TLS failure, including timeout.
    pub async fn connect(&self) -> Result<LanStream, LanDialError> {
        self.connect_to_peer(None).await.map(|(stream, _)| stream)
    }

    /// Dial over TCP and mutual TLS, returning the server's authenticated identity.
    /// If `expected` is set, only return the stream when the identity matches, so
    /// the caller cannot send `LanHello` to a different peer.
    ///
    /// # Errors
    /// Returns [`LanDialError`] on a TCP or TLS failure, including timeout, or
    /// when the peer's device identity differs from `expected`.
    pub async fn connect_to_peer(
        &self,
        expected: Option<DeviceId>,
    ) -> Result<(LanStream, DeviceId), LanDialError> {
        let address = format!("{}:{}", self.host, self.port);
        let tcp = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(&address))
            .await
            .map_err(|_| LanDialError::unreachable(format!("dial to {address} timed out")))?
            .map_err(|error| {
                LanDialError::unreachable(format!("dial to {address} failed: {error}"))
            })?;
        // Nagle would coalesce keystroke frames into the previous packet, which
        // is exactly the latency the local socket never has.
        if let Err(error) = tcp.set_nodelay(true) {
            tracing::debug!(%error, "failed to set TCP_NODELAY on the remote connection");
        }
        let (stream, peer) = tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, self.tls.connect(tcp))
            .await
            .map_err(|_| {
                LanDialError::unreachable(format!("mutual TLS handshake with {address} timed out"))
            })?
            .map_err(|error| {
                LanDialError::unreachable(format!(
                    "mutual TLS handshake with {address} failed: {error}"
                ))
            })?;
        check_peer_identity(&address, expected, peer.device_id)?;
        tracing::info!(host = %self.host, port = self.port, "mutual TLS established");
        Ok((stream, peer.device_id))
    }
}

fn check_peer_identity(
    address: &str,
    expected: Option<DeviceId>,
    observed: DeviceId,
) -> Result<(), LanDialError> {
    if expected.is_some_and(|expected| expected != observed) {
        return Err(LanDialError::new(
            LanDialErrorKind::PeerChanged,
            format!("remote peer identity changed at {address}"),
        ));
    }
    Ok(())
}

/// Run the LAN preamble on a freshly established mutual-TLS stream: send
/// [`ClientMessage::LanHello`], then read the owning side's approval-gate frames
/// until a terminal [`ServerMessage::LanApprovalResult`].
///
/// An unknown device is first told it is waiting, which is reported through
/// `on_pending` so the window can show it; the read then blocks with no timeout
/// of our own, because the owning user's decision legitimately takes as long as
/// it takes and the peer already bounds the hold. An already-trusted device is
/// admitted straight to `approved = true` with no pending frame.
///
/// Every terminal condition maps to a [`LanConnectOutcome`]: accepted, a typed
/// refusal, or — for an EOF, an I/O error, an unexpected frame, or a reason-less
/// refusal — the merged [`LanConnectOutcome::ConnectionFailure`].
pub async fn handshake<S>(
    stream: &mut S,
    device_name: String,
    mut on_pending: impl FnMut(),
) -> LanConnectOutcome
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let preamble =
        ClientMessage::LanHello { device_name, remote_protocol_version: REMOTE_PROTOCOL_VERSION };
    if let Err(error) = write_message(stream, &preamble).await {
        tracing::warn!(%error, "failed to send the LAN hello preamble");
        return LanConnectOutcome::ConnectionFailure;
    }

    loop {
        match read_message::<ServerMessage, _>(stream).await {
            Ok(ServerMessage::LanApprovalPending) => {
                tracing::info!("LAN connection held pending device approval on the peer");
                on_pending();
                // Keep reading: the terminal result follows the owning user's
                // decision or the peer's approval timeout.
            }
            Ok(ServerMessage::LanApprovalResult { approved: true, .. }) => {
                tracing::info!("LAN device approval accepted");
                return LanConnectOutcome::Accepted;
            }
            Ok(ServerMessage::LanApprovalResult {
                approved: false,
                refusal: Some(reason),
                version_mismatch,
            }) => {
                tracing::info!(?reason, ?version_mismatch, "device approval refused");
                return LanConnectOutcome::Refused(reason);
            }
            Ok(ServerMessage::LanApprovalResult { approved: false, refusal: None, .. }) => {
                // A refusal with no reason is a protocol violation; report a
                // generic failure rather than inventing a cause.
                tracing::warn!("LAN approval refused without a reason");
                return LanConnectOutcome::ConnectionFailure;
            }
            Ok(other) => {
                tracing::warn!(
                    variant = ?std::mem::discriminant(&other),
                    "unexpected frame during LAN approval; expected LanApprovalResult"
                );
                return LanConnectOutcome::ConnectionFailure;
            }
            Err(error) => {
                tracing::warn!(%error, "LAN peer closed before an approval result");
                return LanConnectOutcome::ConnectionFailure;
            }
        }
    }
}

/// Ask this machine's own server, on a transient local socket, for its LAN
/// environment ([`ClientMessage::GetLanEnv`]) and return the raw reply.
///
/// The raw [`ServerMessage`] is returned rather than a parsed summary so the
/// caller folds it through the SAME handler the live reader uses — the reply is
/// a `LanEnv` either way, and there is exactly one place that knows what to do
/// with one.
///
/// # Errors
/// Returns [`LanDialError`] when the local server is unreachable, silent, or
/// answers something other than a single frame.
pub async fn probe_lan_env() -> Result<ServerMessage, LanDialError> {
    transient_local_request(ClientMessage::GetLanEnv).await
}

/// Fetch this machine's OWN device identity (public certificate DER + sealed
/// `PKCS#8` private-key DER) from its co-located server.
///
/// Fails closed on any transport error or an `available = false` reply, so a
/// dial never proceeds without a valid identity. The returned key material is
/// handed straight to [`DeviceIdentity::from_der`] and is never logged, stored,
/// or placed in shared state.
async fn fetch_dial_identity() -> Result<(Vec<u8>, Vec<u8>), LanDialError> {
    match transient_local_request(ClientMessage::GetLanDialIdentity).await? {
        ServerMessage::LanDialIdentity { available, cert_der, private_key_pkcs8_der } => {
            if !available || cert_der.is_empty() || private_key_pkcs8_der.is_empty() {
                return Err(LanDialError::local(String::from(
                    "the local server reports no LAN device identity available",
                )));
            }
            Ok((cert_der, private_key_pkcs8_der))
        }
        other => Err(LanDialError::local(format!(
            "expected LanDialIdentity from the local server, got {}",
            server_message_name(&other)
        ))),
    }
}

/// Send one local-only first frame on a fresh Unix socket and read its single
/// reply, then drop the connection.
///
/// The server serves `GetLanEnv` / `GetLanDialIdentity` as pre-`Hello` first
/// frames and closes afterwards, so a fresh socket per call is the protocol, not
/// a convenience — and it keeps these off the session connection whose ordering
/// keystrokes depend on. The transport itself lives in
/// [`crate::remote_dial::transient_local_request`], shared with feature
/// 013's `GetRemoteEnv` probe so both open their sockets identically; only the
/// error shape is this module's.
async fn transient_local_request(request: ClientMessage) -> Result<ServerMessage, LanDialError> {
    crate::remote_dial::transient_local_request(request).await.map_err(LanDialError::local)
}

/// Name a [`ServerMessage`] for an error string without formatting its payload
/// — a `LanDialIdentity` carries private key material and must never be
/// `Debug`-printed into a log line.
fn server_message_name(message: &ServerMessage) -> &'static str {
    match message {
        ServerMessage::LanEnv { .. } => "LanEnv",
        ServerMessage::LanDialIdentity { .. } => "LanDialIdentity",
        ServerMessage::Error { .. } => "Error",
        _ => "another message",
    }
}

#[cfg(test)]
mod tests;
