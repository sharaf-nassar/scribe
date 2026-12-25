//! Per-install device identity for LAN remote control (research D2).
//!
//! Each Scribe install mints ONCE a self-signed `Ed25519` `X.509` certificate
//! (`rcgen`, `PKCS_ED25519`). The stable **Device ID** is
//! `SHA-256`(`SubjectPublicKeyInfo`) — a 32-byte value that is the trust anchor
//! and the `mDNS` TXT `id`. Hashing the SPKI (not the whole cert) lets the
//! certificate be re-minted (validity/subject) without changing identity or
//! forcing peers to re-approve.
//!
//! The private key is sealed in the OS keyring, reusing the feature 006
//! keystore wrapper (its [`KeystoreError`] already classifies a locked
//! Keychain / unavailable Secret Service / denied access). The public
//! certificate DER is cached on disk under the server's per-user state
//! directory; the private key is NEVER written to disk in the clear.
//!
//! First-run generation therefore requires an interactive session with an
//! available, unlocked keyring. If the keyring is unavailable the owning side
//! FAILS CLOSED with [`IdentityError::KeyringUnavailable`] rather than fall
//! back to a plaintext on-disk key (analysis I2; a headless machine cannot be
//! an owning-side LAN host in this first version).
//!
//! For display, [`DeviceIdentity::fingerprint_words`] renders a short,
//! read-aloud-friendly word-list authentication string (`BIP39`/`PGP`-style,
//! research D8) derived from the Device ID; the full 32-byte Device ID stays
//! the only trust anchor. [`DeviceIdentity::cert_chain`] /
//! [`DeviceIdentity::signing_key`] are the handles a `rustls` config builder
//! consumes (`with_single_cert` / `with_client_auth_cert`).

use std::path::{Path, PathBuf};

use rcgen::{CertificateParams, KeyPair, PKCS_ED25519};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};

use scribe_common::app::current_state_dir;
use scribe_remote_core::identity::{IdentityKeyError, derive_device_id};

/// The identity type itself is pure key and certificate handling, shared with
/// the connecting client through `scribe-remote-core`. What stays here is where
/// the key is kept and when one is minted.
pub use scribe_remote_core::identity::{DEVICE_ID_LEN, DeviceIdentity};

use crate::env_store::keystore::{self, KeystoreError};

/// Keyring account holding the sealed `Ed25519` private key (`PKCS#8` DER).
/// Scoped by install flavor through [`keystore::service_identifier`], so stable
/// and dev installs never collide. A singleton per install (unlike the
/// per-envelope DEK accounts), so a fixed account name is correct.
const DEVICE_KEY_ACCOUNT: &str = "lan-device-key";

/// Cached public device certificate (DER), stored flat under the per-user state
/// directory with the shared `lan_` prefix (matching the trusted-networks
/// store). The private key is NEVER written here — only in the keyring.
const DEVICE_CERT_FILE: &str = "lan_device_cert.der";

/// Fixed placeholder subject alternative name on the self-signed cert. Identity
/// is the pinned key, not the name (research D3 connects by IP with a fixed
/// placeholder `ServerName` of "scribe"); this only keeps the cert well-formed.
const CERT_PLACEHOLDER_SAN: &str = "scribe";

/// Errors loading or generating the device identity. The owning-side LAN
/// surface fails closed on any of these.
#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    /// The per-user state directory could not be resolved, so the device
    /// certificate cannot be cached.
    #[error("could not determine the state directory for the device identity")]
    StateDirUnavailable,
    /// The OS keyring is unavailable (locked, no Secret Service, or access
    /// denied), so the private key cannot be sealed. LAN remote control needs
    /// an interactive session with an unlocked keyring and never degrades to a
    /// plaintext on-disk key (analysis I2).
    #[error(
        "the OS keyring is unavailable, so the device key cannot be sealed; \
         LAN remote control needs an interactive session with an unlocked \
         keyring and never stores the key in plaintext: {0}"
    )]
    KeyringUnavailable(#[source] KeystoreError),
    /// Generating or parsing the device keypair / certificate failed.
    #[error("device identity certificate error: {0}")]
    Crypto(#[from] rcgen::Error),
    /// Reading or writing the cached device certificate failed.
    #[error("device certificate I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// A co-located connecting client could not obtain this machine's LAN device
    /// identity from its own local `scribe-server` over the Unix socket (server
    /// down, identity unavailable, or a malformed reply). The dialer fails closed
    /// rather than read the keyring from a different binary — on macOS the legacy
    /// `SecKeychain` per-item ACL trusts only the creating binary, so only the
    /// server may read the sealed key (see [`DeviceIdentity::from_der`]).
    #[error("could not obtain the LAN device identity from the local server: {0}")]
    LocalIdentityUnavailable(String),
}

impl From<IdentityKeyError> for IdentityError {
    fn from(error: IdentityKeyError) -> Self {
        Self::Crypto(error.0)
    }
}

/// Load the persisted device identity, generating and sealing a fresh one on
/// first run. Fails closed if the state directory cannot be resolved or the OS
/// keyring is unavailable — the private key is never written to disk in the
/// clear.
pub async fn load_or_generate() -> Result<DeviceIdentity, IdentityError> {
    let cert_path = device_cert_path()?;
    match keyring_get_device_key().await {
        Ok(Some(key_der)) => {
            let key_pair = KeyPair::from_pkcs8_der_and_sign_algo(&key_der, &PKCS_ED25519)?;
            let cert_der = load_or_remint_cert(&key_pair, &cert_path).await?;
            Ok(DeviceIdentity::assemble(&key_pair, key_der, cert_der))
        }
        Ok(None) => generate_and_seal(&cert_path).await,
        Err(err) => {
            tracing::warn!(%err, "LAN device-key keyring lookup failed; failing closed");
            Err(IdentityError::KeyringUnavailable(err))
        }
    }
}

/// Read this machine's OWN identity fingerprint WITHOUT generating one, for the
/// read-only Settings "This device's fingerprint" surface (`GetLanEnv`). Returns
/// `Ok(None)` when the LAN identity has not been generated yet (first LAN enable
/// has not happened), so merely viewing Settings never mints a key or writes to
/// disk — both the Device ID and the fingerprint words are derived directly from
/// the keyring-sealed keypair's SPKI, touching no certificate. Fails closed on a
/// keyring error exactly as [`load_or_generate`], letting the caller fold it into
/// the fail-closed `LanEnv` (identity absent).
pub async fn own_fingerprint() -> Result<Option<OwnFingerprint>, IdentityError> {
    match keyring_get_device_key().await {
        Ok(Some(key_der)) => {
            let key_pair = KeyPair::from_pkcs8_der_and_sign_algo(&key_der, &PKCS_ED25519)?;
            let device_id = derive_device_id(&key_pair);
            Ok(Some(OwnFingerprint {
                device_id_hex: render_hex(&device_id),
                fingerprint_words: fingerprint_words_for(&device_id),
            }))
        }
        Ok(None) => Ok(None),
        Err(err) => {
            tracing::warn!(%err, "LAN device-key keyring lookup failed; failing closed");
            Err(IdentityError::KeyringUnavailable(err))
        }
    }
}

/// This machine's own public LAN identity fingerprint (Device ID hex + read-aloud
/// words), returned by [`own_fingerprint`] for the Settings out-of-band compare
/// (FR-006). Carries no private material.
pub struct OwnFingerprint {
    /// Lowercase hex of the 32-byte `device_id = SHA-256(SPKI)`.
    pub device_id_hex: String,
    /// The read-aloud fingerprint words (research D8).
    pub fingerprint_words: String,
}

/// Path to the cached public device certificate under the per-user state dir.
fn device_cert_path() -> Result<PathBuf, IdentityError> {
    current_state_dir()
        .map(|dir| dir.join(DEVICE_CERT_FILE))
        .ok_or(IdentityError::StateDirUnavailable)
}

/// First-run path: generate a fresh keypair, seal the private key in the OS
/// keyring BEFORE touching disk (fail closed on any keyring error, leaving
/// nothing persisted), then mint and cache the public certificate.
async fn generate_and_seal(cert_path: &Path) -> Result<DeviceIdentity, IdentityError> {
    let key_pair = KeyPair::generate_for(&PKCS_ED25519)?;
    let key_pkcs8 = key_pair.serialize_der();

    keyring_set_device_key(key_pkcs8.clone()).await.map_err(IdentityError::KeyringUnavailable)?;

    let key_der = PrivatePkcs8KeyDer::from(key_pkcs8);
    let cert_der = self_signed_cert(&key_pair)?;
    write_cert(cert_path, &cert_der).await?;

    let identity = DeviceIdentity::assemble(&key_pair, key_der, cert_der);
    tracing::info!(
        device_id = %identity.device_id_hex(),
        fingerprint = %identity.fingerprint_words(),
        "generated new LAN device identity"
    );
    Ok(identity)
}

/// Load the cached certificate, or re-mint it from the (already-sealed) key if
/// the cache is missing. The Device ID (SPKI hash) is unchanged by a re-mint,
/// so peers stay pinned and no re-approval is forced.
async fn load_or_remint_cert(
    key_pair: &KeyPair,
    cert_path: &Path,
) -> Result<CertificateDer<'static>, IdentityError> {
    match tokio::fs::read(cert_path).await {
        Ok(bytes) => Ok(CertificateDer::from(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let cert_der = self_signed_cert(key_pair)?;
            write_cert(cert_path, &cert_der).await?;
            Ok(cert_der)
        }
        Err(e) => Err(IdentityError::Io(e)),
    }
}

/// Mint a self-signed certificate over the keypair and return its DER.
fn self_signed_cert(key_pair: &KeyPair) -> Result<CertificateDer<'static>, IdentityError> {
    let params = CertificateParams::new(vec![CERT_PLACEHOLDER_SAN.to_owned()])?;
    let cert = params.self_signed(key_pair)?;
    Ok(cert.der().clone())
}

/// Persist the (public) certificate DER, creating the state dir if needed.
async fn write_cert(
    cert_path: &Path,
    cert_der: &CertificateDer<'static>,
) -> Result<(), IdentityError> {
    if let Some(parent) = cert_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(cert_path, cert_der.as_ref()).await?;
    Ok(())
}

/// Fetch the sealed private key from the OS keyring. A missing entry is
/// `Ok(None)` (first run); any other keyring condition is a real error the
/// caller maps to a fail-closed [`IdentityError::KeyringUnavailable`].
async fn keyring_get_device_key() -> Result<Option<PrivatePkcs8KeyDer<'static>>, KeystoreError> {
    let stored = tokio::task::spawn_blocking(|| -> Result<Option<Vec<u8>>, KeystoreError> {
        let entry = keyring::Entry::new(keystore::service_identifier(), DEVICE_KEY_ACCOUNT)?;
        match entry.get_secret() {
            Ok(bytes) => Ok(Some(bytes)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(other) => Err(KeystoreError::from(other)),
        }
    })
    .await
    .map_err(|e| KeystoreError::Other(format!("blocking task panicked: {e}")))?;
    stored.map(|opt| opt.map(PrivatePkcs8KeyDer::from))
}

/// Seal the private key (`PKCS#8` DER) in the OS keyring, overwriting any prior
/// value at the same identifier.
async fn keyring_set_device_key(bytes: Vec<u8>) -> Result<(), KeystoreError> {
    tokio::task::spawn_blocking(move || -> Result<(), KeystoreError> {
        let entry = keyring::Entry::new(keystore::service_identifier(), DEVICE_KEY_ACCOUNT)?;
        entry.set_secret(&bytes)?;
        Ok(())
    })
    .await
    .map_err(|e| KeystoreError::Other(format!("blocking task panicked: {e}")))?
}

/// Lowercase hex of the Device ID, no separators.
fn render_hex(bytes: &[u8; DEVICE_ID_LEN]) -> String {
    scribe_remote_core::fingerprint::hex(bytes)
}

/// The read-aloud fingerprint of a Device ID. One table, in the crate the
/// phone app shares, so the trusted-device store ([`crate::lan::trust`]), the
/// owning machine and a phone confirming a computer all show the same words.
pub use scribe_remote_core::fingerprint::words as fingerprint_words_for;
