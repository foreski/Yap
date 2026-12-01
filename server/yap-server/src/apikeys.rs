//! Long-lived API keys for scripts and the account panel.
//!
//! A key is `yap_` followed by 32 random bytes in base64url. Only SHA-256 of the whole string is
//! stored, so a leaked database hands out nothing usable. Keys authenticate REST only — never the
//! gateway — and they cannot log a session out, because they have no session family.
//!
//! Every request made with a key bumps a per-key, per-day counter (UTC). That counter is the only
//! thing "usage" means: no paths, IPs or timings are recorded.

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::{AppState, now_ms};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use rand::Rng;
use serde::Serialize;
use sha2::{Digest, Sha256};

pub const KEY_PREFIX: &str = "yap_";
/// Enough for a laptop, a CI job and a couple of toys; low enough to stay reviewable.
const MAX_ACTIVE_KEYS: i64 = 10;
const USAGE_DAYS: i64 = 30;
const DAY_MS: i64 = 86_400_000;

fn sha(s: &str) -> [u8; 32] {
    Sha256::digest(s.as_bytes()).into()
}

#[derive(Serialize)]
pub struct ApiKeyOut {
    #[serde(with = "crate::api::id_str")]
    pub id: i64,
    pub name: String,
    pub prefix: String,
    pub created_at_ms: i64,
    pub last_used_at_ms: i64,
    pub revoked: bool,
}

#[derive(Serialize)]
pub struct CreatedKey {
    #[serde(with = "crate::api::id_str")]
    pub id: i64,
    pub name: String,
    pub prefix: String,
    pub created_at_ms: i64,
    /// Returned once, at creation. Only the hash is kept.
    pub key: String,
}

#[derive(Serialize)]
pub struct KeyUsage {
    #[serde(with = "crate::api::id_str")]
    pub id: i64,
    pub name: String,
    pub prefix: String,
    pub requests: i64,
    pub last_used_at_ms: i64,
    pub revoked: bool,
}

#[derive(Serialize)]
pub struct DayUsage {
    pub day: String,
    pub requests: i64,
}

#[derive(Serialize)]
pub struct UsageOut {
    pub total: i64,
    pub keys: Vec<KeyUsage>,
    pub days: Vec<DayUsage>,
}

/// Days since the epoch for a timestamp.
fn day_of(ms: i64) -> i64 {
    ms.div_euclid(DAY_MS)
}

/// `YYYY-MM-DD` (UTC) for a day number. Howard Hinnant's civil_from_days; no date crate needed.
fn iso_day(day: i64) -> String {
    let z = day + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as i64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

fn clean_name(raw: &str) -> ApiResult<String> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 32 || name.chars().any(char::is_control) {
        return Err(ApiError::BadRequest("Key name: 1-32 characters."));
    }
    Ok(name.to_string())
}

pub async fn create(st: &AppState, user: &AuthUser, raw_name: &str) -> ApiResult<CreatedKey> {
    let name = clean_name(raw_name)?;
    let active: i64 = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM api_keys WHERE user_id = ? AND revoked_at = 0",
    )
    .bind(user.id)
    .fetch_one(&st.db)
    .await?;
    if active >= MAX_ACTIVE_KEYS {
        return Err(ApiError::Conflict("Ten active keys is the limit."));
    }
    let mut raw = [0u8; 32];
    rand::rng().fill_bytes(&mut raw);
    let key = format!("{KEY_PREFIX}{}", B64.encode(raw));
    // 12 characters: the fixed "yap_" plus eight of entropy, enough to identify one in a list.
    let prefix = key.chars().take(12).collect::<String>();
    let id = st.ids.next();
    let now = now_ms();
    sqlx::query(
        "INSERT INTO api_keys (id, user_id, name, prefix, hash, created_at) VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(user.id)
    .bind(&name)
    .bind(&prefix)
    .bind(&sha(&key)[..])
    .bind(now)
    .execute(&st.db)
    .await?;
    Ok(CreatedKey { id, name, prefix, created_at_ms: now, key })
}

pub async fn list(st: &AppState, user_id: i64) -> ApiResult<Vec<ApiKeyOut>> {
    let rows: Vec<(i64, String, String, i64, i64, i64)> = sqlx::query_as(
        "SELECT id, name, prefix, created_at, last_used_at, revoked_at FROM api_keys
         WHERE user_id = ? ORDER BY created_at DESC, id DESC",
    )
    .bind(user_id)
    .fetch_all(&st.db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name, prefix, created_at_ms, last_used_at_ms, revoked_at)| ApiKeyOut {
            id,
            name,
            prefix,
            created_at_ms,
            last_used_at_ms,
            revoked: revoked_at != 0,
        })
        .collect())
}

pub async fn revoke(st: &AppState, user_id: i64, key_id: i64) -> ApiResult<()> {
    let changed = sqlx::query(
        "UPDATE api_keys SET revoked_at = ? WHERE id = ? AND user_id = ? AND revoked_at = 0",
    )
    .bind(now_ms())
    .bind(key_id)
    .bind(user_id)
    .execute(&st.db)
    .await?
    .rows_affected();
    if changed == 1 {
        return Ok(());
    }
    // Revoking twice is harmless; revoking someone else's key must not be possible.
    let owned: Option<i64> =
        sqlx::query_scalar("SELECT id FROM api_keys WHERE id = ? AND user_id = ?")
            .bind(key_id)
            .bind(user_id)
            .fetch_optional(&st.db)
            .await?;
    if owned.is_some() { Ok(()) } else { Err(ApiError::NotFound) }
}

pub async fn usage(st: &AppState, user_id: i64) -> ApiResult<UsageOut> {
    let keys: Vec<(i64, String, String, i64, i64)> = sqlx::query_as(
        "SELECT k.id, k.name, k.prefix, k.revoked_at, k.last_used_at,
                COALESCE((SELECT SUM(u.requests) FROM api_key_usage u WHERE u.key_id = k.id), 0)
         FROM api_keys k WHERE k.user_id = ? ORDER BY k.created_at DESC, k.id DESC",
    )
    .bind(user_id)
    .fetch_all(&st.db)
    .await?;

    let today = day_of(now_ms());
    let from = today - (USAGE_DAYS - 1);
    let daily: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT u.day, SUM(u.requests) FROM api_key_usage u JOIN api_keys k ON k.id = u.key_id
         WHERE k.user_id = ? AND u.day >= ? GROUP BY u.day ORDER BY u.day",
    )
    .bind(user_id)
    .bind(from)
    .fetch_all(&st.db)
    .await?;

    let keys: Vec<KeyUsage> = keys
        .into_iter()
        .map(|(id, name, prefix, revoked_at, last_used_at_ms)| KeyUsage {
            id,
            name,
            prefix,
            requests: 0,
            last_used_at_ms,
            revoked: revoked_at != 0,
        })
        .collect();

    // Re-query totals separately so the tuple shape stays readable above.
    let totals: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT k.id, COALESCE(SUM(u.requests), 0) FROM api_keys k
         LEFT JOIN api_key_usage u ON u.key_id = k.id WHERE k.user_id = ? GROUP BY k.id",
    )
    .bind(user_id)
    .fetch_all(&st.db)
    .await?;
    let mut keys = keys;
    for k in &mut keys {
        if let Some((_, n)) = totals.iter().find(|(id, _)| *id == k.id) {
            k.requests = *n;
        }
    }

    let total = daily.iter().map(|(_, n)| n).sum::<i64>();
    let days = (0..USAGE_DAYS)
        .map(|i| {
            let d = from + i;
            DayUsage { day: iso_day(d), requests: daily.iter().find(|(x, _)| *x == d).map(|(_, n)| *n).unwrap_or(0) }
        })
        .collect();

    Ok(UsageOut { total, keys, days })
}

/// Resolve a `yap_` key to its owner, and count the request.
pub async fn authenticate(st: &AppState, key: &str) -> ApiResult<AuthUser> {
    if key.len() > 64 {
        return Err(ApiError::Unauthorized);
    }
    let row: Option<(i64, i64, String, i64)> = sqlx::query_as(
        "SELECT k.id, u.id, u.username, k.revoked_at FROM api_keys k
         JOIN users u ON u.id = k.user_id WHERE k.hash = ?",
    )
    .bind(&sha(key)[..])
    .fetch_optional(&st.db)
    .await?;
    let Some((key_id, user_id, username, revoked_at)) = row else {
        return Err(ApiError::Unauthorized);
    };
    if revoked_at != 0 {
        return Err(ApiError::Unauthorized);
    }
    let now = now_ms();
    sqlx::query("UPDATE api_keys SET last_used_at = ? WHERE id = ?")
        .bind(now)
        .bind(key_id)
        .execute(&st.db)
        .await?;
    sqlx::query(
        "INSERT INTO api_key_usage (key_id, day, requests) VALUES (?, ?, 1)
         ON CONFLICT (key_id, day) DO UPDATE SET requests = requests + 1",
    )
    .bind(key_id)
    .bind(day_of(now))
    .execute(&st.db)
    .await?;
    // No session family: a key is not a login, so refresh/logout/revocation-of-sessions don't apply.
    Ok(AuthUser { id: user_id, username, family: Vec::new(), credential: crate::auth::Credential::Key, proof_key: None })
}
