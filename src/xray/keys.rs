//! Key pairs and short ids for REALITY, certificates for Hysteria2.

use anyhow::{Context, Result};
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use chrono::{Datelike, Days, NaiveDate, Utc};
use rcgen::{CertificateParams, DistinguishedName, DnType};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use sha2::{Digest, Sha256};
use x509_parser::extensions::GeneralName;
use x25519_dalek::{PublicKey, StaticSecret};

#[derive(Debug, Clone)]
pub struct KeyPair {
    pub private: String,
    pub public: String,
}

pub fn generate() -> KeyPair {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes[..]);
    from_secret(StaticSecret::from(bytes))
}

/// Rebuilds the pair from an existing private key, as when moving a server from another panel.
pub fn from_private(private: &str) -> Result<KeyPair> {
    let bytes: [u8; 32] = BASE64_URL_SAFE_NO_PAD
        .decode(private.trim().trim_end_matches('='))
        .ok()
        .and_then(|b| b.try_into().ok())
        .context("a REALITY private key is 32 bytes in URL-safe base64")?;
    Ok(from_secret(StaticSecret::from(bytes)))
}

fn from_secret(secret: StaticSecret) -> KeyPair {
    KeyPair {
        private: BASE64_URL_SAFE_NO_PAD.encode(secret.to_bytes()),
        public: BASE64_URL_SAFE_NO_PAD.encode(PublicKey::from(&secret).to_bytes()),
    }
}

pub fn short_id() -> String {
    let mut bytes = [0u8; 8];
    rand::fill(&mut bytes[..]);
    hex::encode(bytes)
}

/// Xray takes up to 16 hex digits, and only whole bytes.
pub fn valid_short_id(id: &str) -> bool {
    id.len() <= 16 && id.len().is_multiple_of(2) && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A certificate for a site and its key, both as PEM text. Nobody vouches for it: apps know it by
/// its fingerprint. So it has to last as long as the links that carry this.
pub fn certificate(site: &str) -> Result<(String, String)> {
    let key = rcgen::KeyPair::generate()?;
    let mut params = CertificateParams::new(vec![site.to_string()])?;
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, site);
    // Not the same day on every server: that would tell them all apart from the rest of the world.
    let first = Utc::now().date_naive() - Days::new(rand::random_range(20..300));
    let date = |d: NaiveDate| rcgen::date_time_ymd(d.year(), d.month() as u8, d.day() as u8);
    params.not_before = date(first);
    params.not_after = date(first + Days::new(20 * 365));
    Ok((params.self_signed(&key)?.pem(), key.serialize_pem()))
}

/// SHA-256 of a certificate, in hexadecimal.
pub fn fingerprint(certificate: &str) -> Result<String> {
    let der = CertificateDer::from_pem_slice(certificate.as_bytes())
        .ok()
        .context("unreadable certificate")?;
    Ok(hex::encode(Sha256::digest(&der)))
}

/// Whether a certificate carries this name.
pub fn is_for(certificate: &str, name: &str) -> bool {
    let Ok(der) = CertificateDer::from_pem_slice(certificate.as_bytes()) else { return false };
    let Ok((_, parsed)) = x509_parser::parse_x509_certificate(&der) else { return false };
    let Ok(Some(names)) = parsed.subject_alternative_name() else { return false };
    names.value.general_names.iter().any(|n| matches!(n, GeneralName::DNSName(n) if *n == name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certificates_name_the_site_and_last() {
        let (certificate, key) = certificate("www.example.com").unwrap();
        assert!(key.contains("PRIVATE KEY") && fingerprint(&certificate).unwrap().len() == 64);
        let der = CertificateDer::from_pem_slice(certificate.as_bytes()).unwrap();
        let (_, parsed) = x509_parser::parse_x509_certificate(&der).unwrap();
        assert_eq!(parsed.subject().to_string(), "CN=www.example.com");
        assert!(is_for(&certificate, "www.example.com") && !is_for(&certificate, "example.com"));
        let days =
            |t: x509_parser::time::ASN1Time| (t.timestamp() - Utc::now().timestamp()) / 86400;
        assert!(
            days(parsed.validity().not_before) < -10 && days(parsed.validity().not_after) > 6900
        );
        assert!(fingerprint("no certificate").is_err());
    }

    #[test]
    fn matches_the_public_key_xray_derives() {
        // Printed by `xray x25519`.
        let pair = from_private("UEYvuZTfad-Jq4O7OM-SQk0Blr64Xi5JNm2azTi9CU8").unwrap();
        assert_eq!(pair.public, "a6NBB9NeeX6V94JIAUuVWwql_SqZlqGWw-QwlP37Dwg");
        assert!(from_private("too-short").is_err());
        assert_ne!(generate().private, generate().private);
    }

    #[test]
    fn short_ids_are_what_xray_accepts() {
        assert!(valid_short_id(&short_id()) && valid_short_id("") && valid_short_id("ab"));
        for bad in ["abc", "zz", "0123456789abcdef01"] {
            assert!(!valid_short_id(bad), "{bad}");
        }
    }
}
