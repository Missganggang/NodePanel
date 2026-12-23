//! TLS for connections the panel and agents make.

use anyhow::{Context, Result, ensure};
use base64::{Engine, prelude::BASE64_STANDARD};
use rustls::{
    ClientConfig, DigitallySignedStruct, Error, RootCertStore, SignatureScheme,
    client::{
        WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// `ring` rather than rustls' default library: it cross-compiles to a static Linux binary without
/// extra build tools. The deprecation only points out that it has no post-quantum key exchange.
#[allow(deprecated)]
pub fn crypto_provider() -> rustls::crypto::CryptoProvider {
    use rustls::crypto::ring::kx_group::{SECP256R1, SECP384R1, X25519};
    rustls::crypto::CryptoProvider {
        // The library leads with P-384, which costs every browser an extra round trip.
        kx_groups: vec![X25519, SECP256R1, SECP384R1],
        ..rustls::crypto::ring::default_provider()
    }
}

pub fn install_crypto_provider() {
    let _ = crypto_provider().install_default();
}

/// Accepts what browsers accept.
pub fn public_verifier() -> Arc<WebPkiServerVerifier> {
    let roots = Arc::new(RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() });
    WebPkiServerVerifier::builder_with_provider(roots, Arc::new(crypto_provider()))
        .build()
        .expect("the bundled root certificates are valid")
}

/// SHA-256 of a certificate's public key in base64, the format `curl --pinnedpubkey` uses.
pub fn public_key_pin(cert: &[u8]) -> Result<String> {
    let (_, cert) = x509_parser::parse_x509_certificate(cert).context("unreadable certificate")?;
    Ok(key_pin(cert.public_key().raw))
}

/// The same for the public key alone.
pub fn key_pin(public_key_info: &[u8]) -> String {
    BASE64_STANDARD.encode(Sha256::digest(public_key_info))
}

/// Accepts a server that proves it holds a pinned key, or one with a publicly trusted
/// certificate. The first covers a panel on a bare IP address with its own certificate; the
/// second keeps agents connected after the panel moves to a domain with a different key.
#[derive(Debug)]
struct PinnedOrPublic {
    pins: Vec<String>,
    public: Arc<WebPkiServerVerifier>,
}

impl ServerCertVerifier for PinnedOrPublic {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        if !self.pins.is_empty() && public_key_pin(cert).is_ok_and(|p| self.pins.contains(&p)) {
            return Ok(ServerCertVerified::assertion());
        }
        self.public.verify_server_cert(cert, intermediates, name, ocsp, now)
    }

    // The signature checks prove the server owns the key in its certificate, pinned or not.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.public.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.public.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.public.supported_verify_schemes()
    }
}

pub fn client_config(pins: &[String]) -> Result<ClientConfig> {
    for pin in pins {
        let bytes = BASE64_STANDARD.decode(pin).context("the certificate pin is not base64")?;
        ensure!(bytes.len() == 32, "the certificate pin has the wrong length");
    }
    Ok(ClientConfig::builder_with_provider(Arc::new(crypto_provider()))
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedOrPublic {
            pins: pins.to_vec(),
            public: public_verifier(),
        }))
        .with_no_client_auth())
}

/// HTTP client that trusts public certificates and the given pinned keys. Bundled roots mean
/// it also works on minimal servers without a certificate store.
pub fn http_client(pins: &[String]) -> Result<reqwest::ClientBuilder> {
    Ok(reqwest::Client::builder()
        .tls_backend_preconfigured(client_config(pins)?)
        .user_agent("nodepanel")
        .connect_timeout(std::time::Duration::from_secs(10)))
}
