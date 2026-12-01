//! Client-side password prehash ("server relief").
//!
//! The client runs argon2id and sends only the derived key, so the expensive,
//! memory-hard step happens on the user's machine. Servers then hash the key again
//! (argon2id on the self-hosted server, HMAC-SHA256 with a secret pepper on the
//! Cloudflare Worker). A leaked database still costs an attacker one argon2id per guess.
//!
//! Salt = SHA-256("yap/v1/login" | host | lowercase(username))[..16], so the same
//! password gives unrelated keys on different servers and for different users.

use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use sha2::{Digest, Sha256};

/// argon2id, m = 19 MiB, t = 2, p = 1 (OWASP baseline). Changing these changes every key.
pub fn params() -> Params {
    Params::new(19 * 1024, 2, 1, Some(32)).expect("valid argon2 params")
}

/// Derive the key sent as `password` to /auth/register and /auth/login.
/// `host` is the server's host name without scheme or port, e.g. "api.foreskin.dev".
pub fn login_key(host: &str, username: &str, password: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"yap/v1/login\0");
    h.update(host.to_ascii_lowercase().as_bytes());
    h.update(b"\0");
    h.update(username.to_ascii_lowercase().as_bytes());
    let salt = h.finalize();
    let mut out = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params())
        .hash_password_into(password.as_bytes(), &salt[..16], &mut out)
        .expect("argon2id");
    B64.encode(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_and_scoped() {
        let a = login_key("api.foreskin.dev", "Pat", "correct horse battery");
        assert_eq!(a, login_key("API.foreskin.dev", "pat", "correct horse battery"), "case-insensitive host/user");
        assert_eq!(a.len(), 43);
        assert_ne!(a, login_key("other.example", "pat", "correct horse battery"));
        assert_ne!(a, login_key("api.foreskin.dev", "sam", "correct horse battery"));
        assert_ne!(a, login_key("api.foreskin.dev", "pat", "correct horse battery!"));
    }

    /// Fixed vector: other ports (the Roblox overlay's Luau argon2id) must produce this exact key.
    #[test]
    fn known_vector() {
        assert_eq!(login_key("api.foreskin.dev", "Pat", "correct horse battery"), "XQ63HASdY2YkqQUugBV2iLw-GJef0GPd3qQjWemedDo");
    }

    /// Small-memory vector the Luau port also checks (client/roblox/tests/crypto.spec.luau).
    #[test]
    fn small_vector() {
        let mut out = [0u8; 32];
        Argon2::new(Algorithm::Argon2id, Version::V0x13, Params::new(32, 2, 1, Some(32)).unwrap())
            .hash_password_into(b"password", b"somesaltsomesalt", &mut out)
            .unwrap();
        assert_eq!(B64.encode(out), "ITDMf-Cxrrd-u-cP8pBM2glqcsgXIEideffDr-9hn98");
    }
}
