//! A device's LAN identity as a TLS stack needs it: the pinned Device ID, the
//! certificate it presents and the signing key behind it.
//!
//! Only key and certificate handling lives here. Where the private key is kept
//! (the OS keyring) and when one is minted belong to the desktop server, whose
//! `lan::identity` module loads or generates a [`DeviceIdentity`] and is the
//! only binary that reads the keyring: on macOS the legacy `SecKeychain`
//! per-item ACL trusts only the binary that created the item. A connecting
//! desktop client therefore asks its own co-located server for the DER over the
//! local socket and rebuilds the same value with [`DeviceIdentity::from_der`].
//!
//! The Device ID is `SHA-256`(`SubjectPublicKeyInfo`), the same bytes
//! [`crate::tls::device_id_from_cert`] derives from the presented certificate,
//! so what a machine says it is and what a peer pins are one value.

use std::fmt;

use rcgen::{KeyPair, PKCS_ED25519, PublicKeyData as _};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest as _, Sha256};

/// Device-ID width in bytes: the `SHA-256` output length. Public so the
/// server's trusted-device store can name the same `[u8; 32]` Device-ID shape
/// without re-deriving the width.
pub const DEVICE_ID_LEN: usize = 32;

/// The key bytes handed to [`DeviceIdentity::from_der`] are not a usable
/// `Ed25519` `PKCS#8` keypair.
#[derive(Debug, thiserror::Error)]
#[error("device identity certificate error: {0}")]
pub struct IdentityKeyError(#[from] pub rcgen::Error);

/// A loaded per-install device identity: the pinned Device ID, the public
/// certificate presented on the LAN, the sealed signing key held in memory for
/// building `rustls` configs, and the display fingerprint words.
pub struct DeviceIdentity {
    device_id: [u8; DEVICE_ID_LEN],
    cert_der: CertificateDer<'static>,
    key_der: PrivatePkcs8KeyDer<'static>,
    fingerprint_words: String,
}

impl fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Deliberately never render the private key; show the public identity.
        f.debug_struct("DeviceIdentity")
            .field("device_id", &crate::fingerprint::hex(&self.device_id))
            .field("fingerprint_words", &self.fingerprint_words)
            .field("cert_len", &self.cert_der.as_ref().len())
            .finish_non_exhaustive()
    }
}

impl DeviceIdentity {
    /// Assemble an identity from a keypair plus its sealed key and public cert,
    /// deriving the Device ID and fingerprint from the keypair's SPKI.
    #[must_use]
    pub fn assemble(
        key_pair: &KeyPair,
        key_der: PrivatePkcs8KeyDer<'static>,
        cert_der: CertificateDer<'static>,
    ) -> Self {
        let device_id = derive_device_id(key_pair);
        let fingerprint_words = crate::fingerprint::words(&device_id);
        Self { device_id, cert_der, key_der, fingerprint_words }
    }

    /// Reconstruct an identity from its public certificate DER and sealed `PKCS#8`
    /// private-key DER WITHOUT touching the OS keyring — the shape a co-located
    /// connecting `scribe-client` rebuilds after fetching this machine's OWN
    /// identity from its local server over `GetLanDialIdentity` (the client binary
    /// cannot read the keyring itself; see the module docs). The Device ID and
    /// fingerprint are re-derived from the keypair's SPKI, so the reconstructed
    /// identity pins to the exact same `device_id` the server's keyring-backed
    /// `load_or_generate` yields.
    ///
    /// # Errors
    ///
    /// Returns [`IdentityKeyError`] if the key bytes are not a valid `Ed25519`
    /// `PKCS#8` keypair.
    pub fn from_der(cert_der: Vec<u8>, key_pkcs8_der: Vec<u8>) -> Result<Self, IdentityKeyError> {
        let key_der = PrivatePkcs8KeyDer::from(key_pkcs8_der);
        let key_pair = KeyPair::from_pkcs8_der_and_sign_algo(&key_der, &PKCS_ED25519)?;
        let cert_der = CertificateDer::from(cert_der);
        Ok(Self::assemble(&key_pair, key_der, cert_der))
    }

    /// The 32-byte pinned Device ID (`SHA-256`(`SubjectPublicKeyInfo`)) — the
    /// LAN trust anchor and `mDNS` TXT `id`.
    #[must_use]
    pub fn device_id(&self) -> [u8; DEVICE_ID_LEN] {
        self.device_id
    }

    /// The Device ID as lowercase hex, e.g. for the `mDNS` TXT `id` value and
    /// exact copy/compare display.
    #[must_use]
    pub fn device_id_hex(&self) -> String {
        crate::fingerprint::hex(&self.device_id)
    }

    /// The self-signed certificate presented on the LAN link (public material).
    #[must_use]
    pub fn cert_der(&self) -> &CertificateDer<'static> {
        &self.cert_der
    }

    /// A fresh single-element certificate chain for a `rustls` config builder.
    #[must_use]
    pub fn cert_chain(&self) -> Vec<CertificateDer<'static>> {
        vec![self.cert_der.clone()]
    }

    /// The `rustls` signing handle: a `'static` clone of the private key, ready
    /// for `with_single_cert` / `with_client_auth_cert`.
    #[must_use]
    pub fn signing_key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::from(self.key_der.clone_key())
    }

    /// The sealed signing key as raw `PKCS#8` DER bytes, for handing this machine's
    /// OWN identity to a co-located connecting `scribe-client` over the local socket
    /// (`GetLanDialIdentity`), which reconstructs it with [`DeviceIdentity::from_der`].
    /// PRIVATE material — never logged and never sent over a remote transport.
    #[must_use]
    pub fn private_key_pkcs8_der(&self) -> Vec<u8> {
        self.key_der.secret_pkcs8_der().to_vec()
    }

    /// The read-aloud fingerprint words shown on the approval prompt and in the
    /// trusted-devices list (research D8).
    #[must_use]
    pub fn fingerprint_words(&self) -> &str {
        &self.fingerprint_words
    }
}

/// Device ID = `SHA-256` of the keypair's `SubjectPublicKeyInfo` DER. Derived
/// from the key (not the cert), so it is stable across certificate re-mints.
#[must_use]
pub fn derive_device_id(key_pair: &KeyPair) -> [u8; DEVICE_ID_LEN] {
    Sha256::digest(key_pair.subject_public_key_info()).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::CertificateParams;

    fn minted() -> (KeyPair, Vec<u8>) {
        let key_pair = KeyPair::generate_for(&PKCS_ED25519).expect("generate a keypair");
        let cert = CertificateParams::new(vec!["scribe".to_owned()])
            .expect("certificate params")
            .self_signed(&key_pair)
            .expect("self-signed certificate");
        (key_pair, cert.der().to_vec())
    }

    #[test]
    fn an_identity_rebuilt_from_der_is_the_one_its_certificate_pins() {
        let (key_pair, cert_der) = minted();
        let identity = DeviceIdentity::from_der(cert_der.clone(), key_pair.serialize_der())
            .expect("rebuild the identity");

        // The id a peer derives from the presented certificate is the id this
        // machine derives from its own key.
        let pinned = crate::tls::device_id_from_cert(&CertificateDer::from(cert_der.clone()))
            .expect("parse the certificate");
        assert_eq!(identity.device_id(), pinned);
        assert_eq!(identity.device_id(), derive_device_id(&key_pair));
        assert_eq!(identity.device_id_hex(), crate::fingerprint::hex(&pinned));
        assert_eq!(identity.fingerprint_words(), crate::fingerprint::words(&pinned));

        // What it hands a TLS config is what it was built from.
        assert_eq!(identity.cert_der().as_ref(), cert_der.as_slice());
        assert_eq!(identity.cert_chain().len(), 1);
        assert_eq!(identity.private_key_pkcs8_der(), key_pair.serialize_der());
        assert!(!format!("{identity:?}").contains("key_der"), "Debug must not show the key");
    }

    #[test]
    fn bytes_that_are_not_a_keypair_are_refused_when_the_identity_is_built() {
        let (_, cert_der) = minted();
        let error = DeviceIdentity::from_der(cert_der, b"not a key".to_vec())
            .expect_err("garbage key bytes");
        assert!(error.to_string().starts_with("device identity certificate error: "));
    }
}
