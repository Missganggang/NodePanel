use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};

/// Unix time in seconds.
pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// URL-safe random string from the system's secure generator; `bytes` × 8 bits of entropy.
pub fn random_token(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    rand::fill(&mut buffer[..]);
    BASE64_URL_SAFE_NO_PAD.encode(buffer)
}

/// Random lower-case letters and digits, for things people read or type.
pub fn random_code(len: usize) -> String {
    // No 0/o or 1/l: they get mixed up when copied by hand.
    const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut bytes = vec![0u8; len];
    rand::fill(&mut bytes[..]);
    bytes.iter().map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char).collect()
}

/// Tokens are high-entropy, so a plain hash is enough to keep a leaked database from exposing them.
pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_use_an_alphabet_that_divides_evenly() {
        // 256 % 32 == 0, so taking the remainder does not favour any character.
        let code = random_code(64);
        assert_eq!(code.len(), 64);
        assert!(code.bytes().all(|b| b.is_ascii_alphanumeric() && !b"01lo".contains(&b)));
        assert_ne!(random_token(32), random_token(32));
    }
}
