//! Bot accounts: a person's own automated client, with its own identity.
//!
//! A bot is a `users` row (`is_bot = 1`, `owner_id` set) so it can author messages, be a member of
//! spaces and show up in member lists exactly like anyone else. What makes it a bot is that it has
//! no password — an empty hash never verifies, so `/auth/login` cannot enter it — and one
//! long-lived token (`yapbot_` + 32 random bytes), of which only the SHA-256 is stored.
//!
//! A bot token authenticates REST and the gateway, which is what a bot needs to react to messages.
//! It cannot manage API keys, bots, friends, DMs, its own profile or E2EE keys: those are account
//! actions, and a bot has no account of its own to act on.

use crate::auth::{AuthUser, Credential, require_human};
use crate::error::{ApiError, ApiResult};
use crate::{AppState, now_ms};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use rand::Rng;
use serde::Serialize;
use sha2::{Digest, Sha256};

pub const TOKEN_PREFIX: &str = "yapbot_";
/// Ten is enough for a hobby server and keeps the list reviewable.
const MAX_BOTS: i64 = 10;
/// `last_used_at` is touched at most this often: a gateway ping every 15-30 s would otherwise
/// rewrite the row constantly.
const TOUCH_MS: i64 = 60_000;

fn sha(s: &str) -> [u8; 32] {
    Sha256::digest(s.as_bytes()).into()
}

fn new_token() -> String {
    let mut raw = [0u8; 32];
    rand::rng().fill_bytes(&mut raw);
    format!("{TOKEN_PREFIX}{}", B64.encode(raw))
}

fn prefix_of(token: &str) -> String {
    token.chars().take(12).collect()
}

#[derive(Serialize)]
pub struct BotOut {
    #[serde(with = "crate::api::id_str")]
    pub id: i64,
    pub username: String,
    pub prefix: String,
    pub bio: String,
    /// Content hash of the stored avatar PNG, "" when unset.
    pub avatar: String,
    pub created_at_ms: i64,
    pub last_used_at_ms: i64,
    pub revoked: bool,
}

/// A bot's public profile: what the portal shows and an install link needs. No token, no owner.
#[derive(Serialize)]
pub struct BotProfile {
    #[serde(with = "crate::api::id_str")]
    pub id: i64,
    pub username: String,
    pub bio: String,
    /// Content hashes of the stored PNGs, "" when unset.
    pub avatar: String,
    pub banner: String,
    pub created_at_ms: i64,
}

/// Bio: 0-256 characters, trimmed, no control characters. An empty string clears it.
fn clean_bio(raw: &str) -> ApiResult<String> {
    let bio = raw.trim();
    if bio.chars().count() > 256 {
        return Err(ApiError::BadRequest("Bio: 256 characters max.".into()));
    }
    if bio.chars().any(char::is_control) {
        return Err(ApiError::BadRequest("Bio has control characters.".into()));
    }
    Ok(bio.to_owned())
}

/// True only for the bot's own owner: every profile write goes through here, so nobody else can
/// touch a bot and a revoked bot's profile is frozen with the rest of it.
pub async fn owned(st: &AppState, owner: &AuthUser, bot_id: i64) -> ApiResult<()> {
    require_human(owner)?;
    let row: Option<i64> =
        sqlx::query_scalar("SELECT user_id FROM bots WHERE user_id = ? AND owner_id = ?")
            .bind(bot_id)
            .bind(owner.id)
            .fetch_optional(&st.db)
            .await?;
    row.map(|_| ()).ok_or(ApiError::NotFound)
}

/// Live bot lookup, for routes that only need to know it still exists.
pub async fn profile(st: &AppState, bot_id: i64) -> ApiResult<BotProfile> {
    let row: Option<(String, String, i64, String, String)> = sqlx::query_as(
        "SELECT u.username, u.bio, b.created_at,
                COALESCE((SELECT hash FROM user_images WHERE user_id = u.id AND kind = 'avatar'), ''),
                COALESCE((SELECT hash FROM user_images WHERE user_id = u.id AND kind = 'banner'), '')
         FROM bots b JOIN users u ON u.id = b.user_id
         WHERE b.user_id = ? AND b.revoked_at = 0",
    )
    .bind(bot_id)
    .fetch_optional(&st.db)
    .await?;
    let Some((username, bio, created_at_ms, avatar, banner)) = row else { return Err(ApiError::NotFound) };
    Ok(BotProfile { id: bot_id, username, bio, avatar, banner, created_at_ms })
}

/// Change a bot's bio. Only the owner can, and only for a live bot.
pub async fn set_bio(st: &AppState, owner: &AuthUser, bot_id: i64, raw: &str) -> ApiResult<()> {
    owned(st, owner, bot_id).await?;
    let bio = clean_bio(raw)?;
    sqlx::query("UPDATE users SET bio = ? WHERE id = ?")
        .bind(&bio)
        .bind(bot_id)
        .execute(&st.db)
        .await?;
    Ok(())
}

#[derive(Serialize)]
pub struct CreatedBot {
    #[serde(with = "crate::api::id_str")]
    pub id: i64,
    pub username: String,
    pub prefix: String,
    pub created_at_ms: i64,
    /// Returned once, at creation. Only the hash is kept.
    pub token: String,
}

#[derive(Serialize)]
pub struct RotatedToken {
    pub prefix: String,
    /// Returned once. The previous token stops working immediately.
    pub token: String,
}

pub async fn create(st: &AppState, owner: &AuthUser, raw_username: &str) -> ApiResult<CreatedBot> {
    require_human(owner)?;
    let username = raw_username.trim();
    crate::auth::validate_username(username)?;
    let live: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM bots WHERE owner_id = ? AND revoked_at = 0",
    )
    .bind(owner.id)
    .fetch_one(&st.db)
    .await?;
    if live >= MAX_BOTS {
        return Err(ApiError::Conflict("Ten bots is the limit."));
    }
    let token = new_token();
    let prefix = prefix_of(&token);
    let id = st.ids.next();
    let now = now_ms();
    let mut tx = st.db.begin().await?;
    // Empty password hash: `PasswordHash::new("")` fails, so no login can ever verify against it.
    let res = sqlx::query(
        "INSERT INTO users (id, username, password_hash, created_at, is_bot, owner_id)
         VALUES (?, ?, '', ?, 1, ?)",
    )
    .bind(id)
    .bind(username)
    .bind(now)
    .bind(owner.id)
    .execute(&mut *tx)
    .await;
    match res {
        Ok(_) => {}
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            return Err(ApiError::Conflict("That username is taken."));
        }
        Err(e) => return Err(e.into()),
    }
    sqlx::query(
        "INSERT INTO bots (user_id, owner_id, prefix, hash, created_at) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(owner.id)
    .bind(&prefix)
    .bind(&sha(&token)[..])
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(CreatedBot { id, username: username.to_string(), prefix, created_at_ms: now, token })
}

pub async fn list(st: &AppState, owner: &AuthUser) -> ApiResult<Vec<BotOut>> {
    require_human(owner)?;
    let rows: Vec<(i64, String, String, String, String, i64, i64, i64)> = sqlx::query_as(
        "SELECT b.user_id, u.username, b.prefix, u.bio,
                COALESCE((SELECT hash FROM user_images WHERE user_id = b.user_id AND kind = 'avatar'), ''),
                b.created_at, b.last_used_at, b.revoked_at
         FROM bots b JOIN users u ON u.id = b.user_id
         WHERE b.owner_id = ? ORDER BY b.created_at DESC, b.user_id DESC",
    )
    .bind(owner.id)
    .fetch_all(&st.db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, username, prefix, bio, avatar, created_at_ms, last_used_at_ms, revoked_at)| BotOut {
            id,
            username,
            prefix,
            bio,
            avatar,
            created_at_ms,
            last_used_at_ms,
            revoked: revoked_at != 0,
        })
        .collect())
}

/// Issue a new token for a live bot. The old one dies with the update.
pub async fn rotate(st: &AppState, owner: &AuthUser, bot_id: i64) -> ApiResult<RotatedToken> {
    require_human(owner)?;
    let row: Option<i64> =
        sqlx::query_scalar("SELECT revoked_at FROM bots WHERE user_id = ? AND owner_id = ?")
            .bind(bot_id)
            .bind(owner.id)
            .fetch_optional(&st.db)
            .await?;
    let Some(revoked_at) = row else { return Err(ApiError::NotFound) };
    if revoked_at != 0 {
        return Err(ApiError::Conflict("That bot is revoked."));
    }
    let token = new_token();
    let prefix = prefix_of(&token);
    sqlx::query("UPDATE bots SET prefix = ?, hash = ? WHERE user_id = ?")
        .bind(&prefix)
        .bind(&sha(&token)[..])
        .bind(bot_id)
        .execute(&st.db)
        .await?;
    Ok(RotatedToken { prefix, token })
}

pub async fn revoke(st: &AppState, owner: &AuthUser, bot_id: i64) -> ApiResult<()> {
    require_human(owner)?;
    let changed = sqlx::query(
        "UPDATE bots SET revoked_at = ? WHERE user_id = ? AND owner_id = ? AND revoked_at = 0",
    )
    .bind(now_ms())
    .bind(bot_id)
    .bind(owner.id)
    .execute(&st.db)
    .await?
    .rows_affected();
    if changed == 1 {
        return Ok(());
    }
    // Revoking twice is harmless; revoking someone else's bot must not be possible.
    let owned: Option<i64> =
        sqlx::query_scalar("SELECT user_id FROM bots WHERE user_id = ? AND owner_id = ?")
            .bind(bot_id)
            .bind(owner.id)
            .fetch_optional(&st.db)
            .await?;
    if owned.is_some() { Ok(()) } else { Err(ApiError::NotFound) }
}

/// Resolve a `yapbot_` token to its bot account.
pub async fn authenticate(st: &AppState, token: &str) -> ApiResult<AuthUser> {
    if token.len() > 64 {
        return Err(ApiError::Unauthorized);
    }
    let row: Option<(i64, String, i64)> = sqlx::query_as(
        "SELECT u.id, u.username, b.revoked_at FROM bots b JOIN users u ON u.id = b.user_id
         WHERE b.hash = ?",
    )
    .bind(&sha(token)[..])
    .fetch_optional(&st.db)
    .await?;
    let Some((id, username, revoked_at)) = row else { return Err(ApiError::Unauthorized) };
    if revoked_at != 0 {
        return Err(ApiError::Unauthorized);
    }
    let now = now_ms();
    sqlx::query("UPDATE bots SET last_used_at = ? WHERE user_id = ? AND last_used_at < ?")
        .bind(now)
        .bind(id)
        .bind(now - TOUCH_MS)
        .execute(&st.db)
        .await?;
    // No session family: a bot token is not a login, so refresh and logout do not apply to it.
    Ok(AuthUser { id, username, family: Vec::new(), credential: Credential::Bot, proof_key: None })
}

/// Is this bot's token still valid? Checked on every gateway ping, so revocation is prompt.
pub async fn live(st: &AppState, bot_id: i64) -> bool {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM bots WHERE user_id = ? AND revoked_at = 0")
        .bind(bot_id)
        .fetch_one(&st.db)
        .await
        .map(|n| n > 0)
        .unwrap_or(true) // DB hiccup: don't drop the bot mid-conversation
}
