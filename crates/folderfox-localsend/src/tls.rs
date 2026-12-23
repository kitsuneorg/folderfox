//! Self-signed TLS 1.3/1.2 identity and certificate fingerprint verification
//! for LocalSend Protocol v2.

// rustls 0.23.49 deprecates ring's provider and builder() over missing
// post-quantum support; ring keeps aws-lc-rs out of the build.
#![allow(deprecated)]

use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, Error as TlsError, ServerConfig, SignatureScheme};
use sha2::{Digest as _, Sha256};

#[derive(Clone)]
pub struct Identity {
    pub fingerprint: String,
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub server_config: Arc<ServerConfig>,
}

/// Generates a fresh self-signed certificate and SHA-256 hex fingerprint.
pub fn generate_identity() -> Result<Identity, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into(), "folderfox.local".into()])
        .map_err(|e| format!("TLS cert generation failed: {e}"))?;
    let der = cert.cert.der().to_vec();
    let key_der = cert.signing_key.serialize_der();
    let fingerprint = sha256_hex(&der);

    let server_config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(der.clone())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der.clone())),
        )
        .map_err(|e| format!("TLS server config failed: {e}"))?;

    Ok(Identity {
        fingerprint,
        cert_der: der,
        key_der,
        server_config: Arc::new(server_config),
    })
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let out = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in out {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

/// Builds a rustls `ClientConfig` that presents our self-signed client
/// certificate (required by official LocalSend v2 mTLS servers) and verifies
/// the peer's SHA-256 certificate fingerprint when announced.
pub fn client_config(
    identity: &Identity,
    expected_fingerprint: Option<String>,
) -> Result<Arc<ClientConfig>, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cfg = ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(FingerprintVerifier {
            expected: expected_fingerprint,
        }))
        .with_client_auth_cert(
            vec![CertificateDer::from(identity.cert_der.clone())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_der.clone())),
        )
        .map_err(|e| format!("TLS client auth config failed: {e}"))?;
    Ok(Arc::new(cfg))
}

#[derive(Debug)]
struct FingerprintVerifier {
    expected: Option<String>,
}

/// True for a 64-character hex SHA-256 digest (the only fingerprint format we can verify).
pub fn is_valid_fingerprint(fp: &str) -> bool {
    fp.len() == 64 && fp.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Strict check of a certificate fingerprint against the expected one. A
/// missing, empty or malformed expectation is a failure, never a pass.
pub fn check_fingerprint(expected: Option<&str>, cert_der: &[u8]) -> Result<(), String> {
    let Some(expected) = expected.map(str::trim).filter(|e| !e.is_empty()) else {
        return Err("LocalSend peer has no certificate fingerprint".into());
    };
    if !is_valid_fingerprint(expected) {
        return Err("LocalSend peer announced a malformed certificate fingerprint".into());
    }
    if sha256_hex(cert_der) != expected.to_ascii_lowercase() {
        return Err("LocalSend peer certificate fingerprint mismatch".into());
    }
    Ok(())
}

/// Random numeric PIN of `digits` digits from the OS CSPRNG (via rustls' provider).
pub fn random_pin(digits: u32) -> String {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let modulus = 10u64.pow(digits.clamp(1, 9));
    // Rejection sampling to avoid modulo bias.
    let limit = (u64::from(u32::MAX) + 1) / modulus * modulus;
    loop {
        let mut b = [0u8; 4];
        if rustls::crypto::ring::default_provider().secure_random.fill(&mut b).is_err() {
            continue;
        }
        let v = u64::from(u32::from_le_bytes(b));
        if v < limit {
            return format!("{:0width$}", v % modulus, width = digits.clamp(1, 9) as usize);
        }
    }
}

impl ServerCertVerifier for FingerprintVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        check_fingerprint(self.expected.as_deref(), end_entity.as_ref())
            .map(|()| ServerCertVerified::assertion())
            .map_err(TlsError::General)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verify(expected: Option<&str>, cert: &[u8]) -> Result<ServerCertVerified, TlsError> {
        let v = FingerprintVerifier { expected: expected.map(str::to_string) };
        v.verify_server_cert(
            &CertificateDer::from(cert.to_vec()),
            &[],
            &ServerName::try_from("localhost").unwrap(),
            &[],
            UnixTime::now(),
        )
    }

    #[test]
    fn verifier_rejects_missing_or_malformed_fingerprint() {
        let cert = b"some-der-bytes";
        assert!(verify(None, cert).is_err());
        assert!(verify(Some(""), cert).is_err());
        assert!(verify(Some("not-hex"), cert).is_err());
        assert!(verify(Some(&"a".repeat(63)), cert).is_err());
        assert!(verify(Some(&"z".repeat(64)), cert).is_err());
    }

    #[test]
    fn verifier_rejects_mismatch_and_accepts_match() {
        let cert = b"some-der-bytes";
        assert!(verify(Some(&"0".repeat(64)), cert).is_err());
        let fp = sha256_hex(cert);
        assert!(verify(Some(&fp), cert).is_ok());
        assert!(verify(Some(&fp.to_ascii_uppercase()), cert).is_ok());
    }

    #[test]
    fn random_pin_is_six_digits() {
        for _ in 0..20 {
            let p = random_pin(6);
            assert_eq!(p.len(), 6);
            assert!(p.bytes().all(|b| b.is_ascii_digit()));
        }
    }
}
