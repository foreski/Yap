//! Custom invite names and the public invite preview behind yap.foreskin.dev/invite/<code>.
//!
//! A custom name is an ordinary invite row with `vanity = 1` that never expires or runs out,
//! so joining by name is the same `POST /invites/{code}` as any other invite. The preview is
//! the only unauthenticated read in the API: it says what an invite leads to (space name,
//! member and online counts), the same things whoever shares the link already chose to show.

use crate::api::{client_ip, space_by_id};
use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::limit::Rule;
use crate::{AppState, now_ms, perms};
use axum::Json;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

/// Previews per address: enough to click around, too few to enumerate random codes.
const PREVIEW: Rule = Rule { burst: 30.0, per_sec: 1.0 };

/// Names nobody gets, so a link can't pass itself off as Yap or its staff.
const RESERVED: &[&str] = &[
    "yap", "yapchat", "official", "admin", "administrator", "staff", "mod", "mods", "moderator", "support",
    "help", "security", "abuse", "safety", "trust", "root", "system", "api", "www", "app", "invite", "invites",
    "account", "accounts", "login", "signup", "register", "settings", "status", "billing", "foreskin",
];

/// Lower-case, 3-32 of a-z 0-9 and `-`, not starting or ending with `-`.
pub fn clean_name(raw: &str) -> ApiResult<String> {
    let n = raw.trim().to_ascii_lowercase();
    let ok = (3..=32).contains(&n.len())
        && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !n.starts_with('-')
        && !n.ends_with('-');
    if !ok {
        return Err(ApiError::BadRequest("Invite names are 3-32 characters: a-z, 0-9 and -."));
    }
    if RESERVED.contains(&n.as_str()) {
        return Err(ApiError::BadRequest("That name is reserved."));
    }
    Ok(n)
}

/// Live invite for `code`: exact match first, then a custom name typed in another case.
pub async fn lookup(st: &AppState, code: &str) -> ApiResult<Option<(String, i64, bool)>> {
    if code.is_empty() || code.len() > 32 {
        return Ok(None);
    }
    let row: Option<(String, i64, i64, Option<i64>, Option<i64>, i64)> = sqlx::query_as(
        "SELECT code, space_id, uses, max_uses, expires_at, vanity FROM invites
         WHERE code = ? OR (vanity = 1 AND code = lower(?)) ORDER BY code = ? DESC LIMIT 1",
    )
    .bind(code)
    .bind(code)
    .bind(code)
    .fetch_optional(&st.db)
    .await?;
    Ok(row.and_then(|(code, space, uses, max, exp, vanity)| {
        let dead = exp.is_some_and(|e| e < now_ms()) || max.is_some_and(|m| uses >= m);
        (!dead).then_some((code, space, vanity == 1))
    }))
}

#[derive(Serialize)]
struct PreviewSpace {
    name: String,
    encrypted: bool,
}

#[derive(Serialize)]
struct Preview {
    code: String,
    vanity: bool,
    space: PreviewSpace,
    members: i64,
    online: i64,
}

/// `GET /invites/{code}`, no auth. Open to any origin (read-only, no credentials) so the
/// invite page on the website can show it; errors carry the same header so it can say why.
pub async fn preview(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(code): Path<String>,
) -> Response {
    let mut res = preview_inner(&st, &client_ip(&st, peer, &headers), &code).await.into_response();
    res.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

async fn preview_inner(st: &AppState, ip: &str, code: &str) -> ApiResult<Json<Preview>> {
    if !st.limits.check(&format!("invite-preview:{ip}"), PREVIEW) {
        return Err(ApiError::RateLimited);
    }
    let Some((code, space_id, vanity)) = lookup(st, code).await? else { return Err(ApiError::NotFound) };
    let (name, encrypted): (String, bool) =
        sqlx::query_as("SELECT name, encrypted FROM spaces WHERE id = ?").bind(space_id).fetch_one(&st.db).await?;
    let ids: Vec<i64> =
        sqlx::query_scalar("SELECT user_id FROM members WHERE space_id = ?").bind(space_id).fetch_all(&st.db).await?;
    let online = ids.iter().filter(|&&u| st.hub.is_online(u)).count() as i64;
    Ok(Json(Preview { code, vanity, space: PreviewSpace { name, encrypted }, members: ids.len() as i64, online }))
}

#[derive(Serialize)]
pub struct VanityOut {
    /// Empty when the space has no custom name.
    code: String,
}

#[derive(Deserialize)]
pub struct VanityReq {
    code: String,
}

/// Members may read the name (it's a public link anyway); only `MANAGE_SPACE` may change it.
async fn check(st: &AppState, user: &AuthUser, space_id: i64, manage: bool) -> ApiResult<()> {
    if space_by_id(st, user.id, space_id).await?.kind == "dm" {
        return Err(ApiError::BadRequest("Direct messages don't use invites."));
    }
    let Some(member) = perms::member(st, space_id, user.id).await? else { return Err(ApiError::NotFound) };
    if manage && member.space_perms() & perms::MANAGE_SPACE == 0 {
        return Err(ApiError::Forbidden);
    }
    Ok(())
}

pub async fn get_vanity(State(st): State<AppState>, user: AuthUser, Path(space_id): Path<i64>) -> ApiResult<Json<VanityOut>> {
    check(&st, &user, space_id, false).await?;
    let code: Option<String> = sqlx::query_scalar("SELECT code FROM invites WHERE space_id = ? AND vanity = 1")
        .bind(space_id)
        .fetch_optional(&st.db)
        .await?;
    Ok(Json(VanityOut { code: code.unwrap_or_default() }))
}

/// Claims `code` for this space, replacing its previous name. First come, first served.
pub async fn put_vanity(
    State(st): State<AppState>,
    user: AuthUser,
    Path(space_id): Path<i64>,
    Json(req): Json<VanityReq>,
) -> ApiResult<Json<VanityOut>> {
    check(&st, &user, space_id, true).await?;
    let code = clean_name(&req.code)?;
    let mut tx = st.db.begin().await?;
    let owner: Option<i64> =
        sqlx::query_scalar("SELECT space_id FROM invites WHERE code = ?").bind(&code).fetch_optional(&mut *tx).await?;
    match owner {
        Some(s) if s == space_id => return Ok(Json(VanityOut { code })),
        Some(_) => return Err(ApiError::Conflict("That name is taken.")),
        None => {}
    }
    sqlx::query("DELETE FROM invites WHERE space_id = ? AND vanity = 1").bind(space_id).execute(&mut *tx).await?;
    let res = sqlx::query(
        "INSERT INTO invites (code, space_id, creator_id, max_uses, expires_at, created_at, vanity)
         VALUES (?, ?, ?, NULL, NULL, ?, 1)",
    )
    .bind(&code)
    .bind(space_id)
    .bind(user.id)
    .bind(now_ms())
    .execute(&mut *tx)
    .await;
    match res {
        Ok(_) => tx.commit().await?,
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => return Err(ApiError::Conflict("That name is taken.")),
        Err(e) => return Err(e.into()),
    }
    Ok(Json(VanityOut { code }))
}

pub async fn delete_vanity(State(st): State<AppState>, user: AuthUser, Path(space_id): Path<i64>) -> ApiResult<StatusCode> {
    check(&st, &user, space_id, true).await?;
    sqlx::query("DELETE FROM invites WHERE space_id = ? AND vanity = 1").bind(space_id).execute(&st.db).await?;
    Ok(StatusCode::NO_CONTENT)
}
