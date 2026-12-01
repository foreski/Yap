//! Passwords (argon2id) and opaque session tokens with refresh rotation.

use crate::error::{ApiError, ApiResult};
use crate::{AppState, now_ms};
use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash};
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use hmac::{Hmac, KeyInit, Mac};
use rand::Rng;
use subtle::ConstantTimeEq;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

/// Argon2id, m=19 MiB, t=2, p=1 (OWASP baseline; the crate default).
fn argon() -> Argon2<'static> {
    Argon2::default()
}

pub async fn hash_password(pw: String) -> ApiResult<String> {
    tokio::task::spawn_blocking(move || {
        argon()
            .hash_password(pw.as_bytes())
            .map(|h| h.to_string())
            .map_err(|e| ApiError::Internal(anyhow::anyhow!("hash: {e}")))
    })
    .await
    .map_err(|e| ApiError::Internal(e.into()))?
}

/// Hash of a random password, verified against when the username doesn't exist,
/// so response time doesn't reveal which usernames are registered.
static DUMMY_HASH: LazyLock<String> = LazyLock::new(|| {
    argon().hash_password(b"yap-dummy-password").expect("dummy hash").to_string()
});

pub async fn verify_password(pw: String, stored: Option<String>) -> bool {
    tokio::task::spawn_blocking(move || {
        let real = stored.is_some();
        let s = stored.unwrap_or_else(|| DUMMY_HASH.clone());
        let ok = PasswordHash::new(&s)
            .map(|h| argon().verify_password(pw.as_bytes(), &h).is_ok())
            .unwrap_or(false);
        ok && real
    })
    .await
    .unwrap_or(false)
}

pub fn validate_username(u: &str) -> ApiResult<()> {
    let ok = (2..=32).contains(&u.len())
        && u.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-')
        && u.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric());
    if ok { Ok(()) } else { Err(ApiError::BadRequest("Username: 2-32 chars, letters, digits, . _ -")) }
}

pub fn validate_password(p: &str) -> ApiResult<()> {
    // Length only (NIST 800-63B). Upper bound stops hash-DoS via huge inputs.
    if (10..=256).contains(&p.chars().count()) { Ok(()) } else { Err(ApiError::BadRequest("Password: 10-256 characters.")) }
}

fn random_token() -> (String, [u8; 32]) {
    let mut raw = [0u8; 32];
    rand::rng().fill_bytes(&mut raw);
    let tok = B64.encode(raw);
    (tok.clone(), sha(&tok))
}

fn sha(tok: &str) -> [u8; 32] {
    Sha256::digest(tok.as_bytes()).into()
}

/// Mixed into every proof, so a signature over one kind of value can't stand in for another.
const PROOF_LABEL: &[u8] = b"yap/v1/proof\0";

/// The client's signature over a bearer token: `base64url(HMAC-SHA256(key, label || token))`.
/// A stolen access or refresh token carries no key, so it cannot produce this.
pub fn proof(key: &[u8; 32], token: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("hmac accepts any key length");
    mac.update(PROOF_LABEL);
    mac.update(token.as_bytes());
    B64.encode(mac.finalize().into_bytes())
}

pub fn proof_matches(key: &[u8; 32], token: &str, got: &str) -> bool {
    bool::from(proof(key, token).as_bytes().ct_eq(got.as_bytes()))
}

/// A sign-in's 32-byte client key. Every new session must carry one: a session without it
/// would accept a bare token, which is exactly what proof keys exist to prevent.
pub fn parse_proof_key(raw: &str) -> ApiResult<[u8; 32]> {
    let bad = || ApiError::BadRequest("proof_key: 32 bytes, base64url.");
    let bytes = B64.decode(raw.trim()).map_err(|_| bad())?;
    bytes.try_into().map_err(|_| bad())
}

#[derive(Serialize, serde::Deserialize, Debug, Clone)]
pub struct TokenPair {
    pub access_token: String,
    pub refresh_token: String,
    /// Seconds until the access token expires.
    pub expires_in: u64,
    #[serde(with = "crate::api::id_str")]
    pub user_id: i64,
    pub username: String,
}

async fn insert_session(st: &AppState, user_id: i64, username: String, family: &[u8], proof_key: &[u8; 32]) -> ApiResult<TokenPair> {
    let (access, access_h) = random_token();
    let (refresh, refresh_h) = random_token();
    let now = now_ms();
    sqlx::query(
        "INSERT INTO sessions (id, user_id, family, access_hash, refresh_hash, access_expires, refresh_expires, created_at, proof_key)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(st.ids.next())
    .bind(user_id)
    .bind(family)
    .bind(&access_h[..])
    .bind(&refresh_h[..])
    .bind(now + st.cfg.access_ttl.as_millis() as i64)
    .bind(now + st.cfg.refresh_ttl.as_millis() as i64)
    .bind(now)
    .bind(&proof_key[..])
    .execute(&st.db)
    .await?;
    Ok(TokenPair {
        access_token: access,
        refresh_token: refresh,
        expires_in: st.cfg.access_ttl.as_secs(),
        user_id,
        username,
    })
}

pub async fn new_session(st: &AppState, user_id: i64, username: String, proof_key: [u8; 32]) -> ApiResult<TokenPair> {
    let mut family = [0u8; 16];
    rand::rng().fill_bytes(&mut family);
    insert_session(st, user_id, username, &family, &proof_key).await
}

/// Rotate a refresh token. Reusing an already-rotated token revokes the whole
/// family: either the client or an attacker holds a stolen copy. A live token is still not
/// enough on its own — the request must also carry the client's proof over it.
pub async fn refresh(st: &AppState, refresh_token: &str, proof_value: &str) -> ApiResult<TokenPair> {
    let h = sha(refresh_token);
    let row: Option<(i64, i64, Vec<u8>, i64, i64, i64, String, Option<Vec<u8>>)> = sqlx::query_as(
        "SELECT s.id, s.user_id, s.family, s.refresh_expires, s.rotated, s.revoked, u.username, s.proof_key
         FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.refresh_hash = ?",
    )
    .bind(&h[..])
    .fetch_optional(&st.db)
    .await?;
    let Some((id, user_id, family, exp, rotated, revoked, username, key)) = row else {
        return Err(ApiError::Unauthorized);
    };
    let proof_key: [u8; 32] = key
        .and_then(|k| k.try_into().ok())
        .filter(|k: &[u8; 32]| proof_matches(k, refresh_token, proof_value))
        .ok_or(ApiError::Unauthorized)?;
    if rotated != 0 {
        tracing::warn!(user_id, "refresh token reuse detected; revoking session family");
        revoke_family(st, &family).await?;
        return Err(ApiError::Unauthorized);
    }
    if revoked != 0 || exp < now_ms() {
        return Err(ApiError::Unauthorized);
    }
    // Conditional update makes concurrent refreshes race-safe: only one wins.
    let n = sqlx::query("UPDATE sessions SET rotated = 1 WHERE id = ? AND rotated = 0")
        .bind(id)
        .execute(&st.db)
        .await?
        .rows_affected();
    if n != 1 {
        revoke_family(st, &family).await?;
        return Err(ApiError::Unauthorized);
    }
    // The client keeps its key across rotations; only the tokens change.
    insert_session(st, user_id, username, &family, &proof_key).await
}

pub async fn revoke_family(st: &AppState, family: &[u8]) -> ApiResult<()> {
    sqlx::query("UPDATE sessions SET revoked = 1 WHERE family = ?").bind(family).execute(&st.db).await?;
    Ok(())
}

/// What the caller presented. A key or a bot token is not a login: neither has a session family,
/// so refresh, logout and session revocation do not apply to them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Credential {
    Session,
    Key,
    Bot,
}

#[derive(Clone, Debug)]
pub struct AuthUser {
    pub id: i64,
    pub username: String,
    pub family: Vec<u8>,
    pub credential: Credential,
    /// The client's proof key. `None` for bot tokens and API keys, which are their own
    /// long-lived credentials and never go through a sign-in.
    pub proof_key: Option<[u8; 32]>,
}

impl AuthUser {
    pub fn is_bot(&self) -> bool {
        self.credential == Credential::Bot
    }

    pub fn is_session(&self) -> bool {
        self.credential == Credential::Session
    }
}

/// Account-level endpoints belong to people. A bot acts only inside spaces it was invited to and
/// has no account of its own to change, so it cannot own spaces, open DMs, manage friends or keys.
pub fn require_human(user: &AuthUser) -> ApiResult<()> {
    if user.is_bot() {
        return Err(ApiError::ForbiddenMsg("Bots have their own account; this is for people."));
    }
    Ok(())
}

/// Look up a live access token.
pub async fn authenticate(st: &AppState, access_token: &str) -> ApiResult<AuthUser> {
    if access_token.len() > 128 {
        return Err(ApiError::Unauthorized);
    }
    let h = sha(access_token);
    let row: Option<(i64, String, Vec<u8>, i64, i64, Option<Vec<u8>>)> = sqlx::query_as(
        "SELECT u.id, u.username, s.family, s.access_expires, s.revoked, s.proof_key
         FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.access_hash = ?",
    )
    .bind(&h[..])
    .fetch_optional(&st.db)
    .await?;
    match row {
        Some((id, username, family, exp, 0, key)) if exp > now_ms() => {
            let proof_key = match key {
                Some(k) => Some(k.try_into().map_err(|_| ApiError::Unauthorized)?),
                None => None,
            };
            Ok(AuthUser { id, username, family, credential: Credential::Session, proof_key })
        }
        _ => Err(ApiError::Unauthorized),
    }
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &AppState) -> Result<Self, Self::Rejection> {
        let tok = parts
            .headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .ok_or(ApiError::Unauthorized)?;
        let user = if tok.starts_with(crate::apikeys::KEY_PREFIX) {
            crate::apikeys::authenticate(st, tok).await?
        } else if tok.starts_with(crate::bots::TOKEN_PREFIX) {
            crate::bots::authenticate(st, tok).await?
        } else {
            authenticate(st, tok).await?
        };
        // A session signs every call with the key it kept for itself, so a copied token is not
        // enough to act as the account. Bots and API keys carry no proof key.
        if let Some(key) = user.proof_key {
            let got = parts.headers.get("x-yap-proof").and_then(|v| v.to_str().ok()).unwrap_or("");
            if !proof_matches(&key, tok, got) {
                return Err(ApiError::Unauthorized);
            }
        }
        if !st.limits.check(&format!("api:{}", user.id), crate::limit::API) {
            return Err(ApiError::RateLimited);
        }
        Ok(user)
    }
}
