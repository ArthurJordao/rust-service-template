use crate::auth::password::{hash_password, verify_password};
use totp_rs::Secret;

/// A random single-use token: ~160 bits of entropy, URL-safe (lowercased base32
/// alphanumerics). Short enough to bcrypt-hash (< 72 bytes) like a recovery code.
pub fn generate_token() -> String {
    let raw = Secret::generate_secret()
        .to_encoded()
        .to_string()
        .to_lowercase();
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(32)
        .collect()
}

/// Bcrypt-hash a token for storage at rest.
pub fn hash_token(token: &str) -> anyhow::Result<String> {
    hash_password(token)
}

/// Constant-time-ish bcrypt compare of a plaintext token against a stored hash.
pub fn verify_token(hash: &str, token: &str) -> bool {
    verify_password(hash, token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_unique_urlsafe_tokens() {
        let a = generate_token();
        let b = generate_token();
        assert_ne!(a, b);
        assert!(a.len() >= 24);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric()));
    }

    #[test]
    fn hash_then_verify() {
        let token = generate_token();
        let hash = hash_token(&token).unwrap();
        assert!(verify_token(&hash, &token));
        assert!(!verify_token(&hash, "not-the-token"));
    }
}
