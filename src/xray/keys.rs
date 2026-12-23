//! REALITY key pairs and short ids.

use anyhow::{Context, Result};
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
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

#[cfg(test)]
mod tests {
    use super::*;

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
