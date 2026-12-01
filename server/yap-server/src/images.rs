//! Profile pictures, banners and pictures shared in messages.
//!
//! Clients resize and re-encode to PNG before uploading. The server can't trust that, so it
//! parses the PNG chunk list, keeps only the chunks needed to draw pixels (dropping text,
//! EXIF, timestamps and anything else that could carry metadata), checks the dimensions and
//! stores the result. Profile images are only served to people who can already see the user:
//! the user themself, anyone sharing a space with them, and their friends. Message pictures
//! are served to anyone who can view their channel, including both members of a DM.

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::{AppState, now_ms};
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use yap_proto::v1::{self, frame::Op};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Avatar,
    Banner,
    /// A picture attached to a message. Unlike a profile picture it keeps its aspect ratio.
    Attachment,
}

impl Kind {
    /// Animated GIFs carry every frame, so they get a larger byte budget than a still PNG.
    fn gif_max_bytes(self) -> usize {
        // Reaction GIFs and animated banners are routinely over 1 MB. 3 MB is the ceiling for
        // every kind so a normal GIF is not rejected before the frame/pixel caps get a say.
        3 * 1024 * 1024
    }

    /// GIFs are not resized: animation would need a full re-encode. Keep frames small enough
    /// that the client's decoder stays well inside the memory gate.
    fn gif_dims_ok(self, w: u32, h: u32) -> bool {
        match self {
            Kind::Avatar => w == h && (32..=512).contains(&w),
            Kind::Banner => (300..=960).contains(&w) && (100..=480).contains(&h) && w >= 2 * h,
            Kind::Attachment => (1..=480).contains(&w) && (1..=480).contains(&h),
        }
    }

    fn bad_gif_dims(self) -> &'static str {
        match self {
            Kind::Avatar => "Animated profile pictures must be square GIFs, 32-512 px.",
            Kind::Banner => "Animated banners must be GIFs at least twice as wide as tall, 300-960 x 100-480 px.",
            Kind::Attachment => "Animated pictures must be GIFs up to 480 px a side.",
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Kind::Avatar => "avatar",
            Kind::Banner => "banner",
            Kind::Attachment => "attachment",
        }
    }

    fn max_bytes(self) -> usize {
        match self {
            Kind::Avatar => 96 * 1024,
            Kind::Banner | Kind::Attachment => 384 * 1024,
        }
    }

    /// Avatars are square, 32-512 px. Banners are at least 2:1, 300-1600 x 100-640 px.
    /// Message pictures keep whatever shape the sender picked, up to 2048 px a side.
    fn dims_ok(self, w: u32, h: u32) -> bool {
        match self {
            Kind::Avatar => w == h && (32..=512).contains(&w),
            Kind::Banner => (300..=1600).contains(&w) && (100..=640).contains(&h) && w >= 2 * h,
            Kind::Attachment => (1..=2048).contains(&w) && (1..=2048).contains(&h),
        }
    }

    fn bad_dims(self) -> &'static str {
        match self {
            Kind::Avatar => "Profile pictures must be square PNGs, 32-512 px.",
            Kind::Banner => "Banners must be PNGs at least twice as wide as tall, 300-1600 x 100-640 px.",
            Kind::Attachment => "Pictures must be PNGs up to 2048 px a side.",
        }
    }
}

/// Upload routes need a bigger body than the API-wide 64 KiB, so they get their own limit.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/me/avatar", put(put_avatar).delete(delete_avatar))
        .route("/api/v1/me/banner", put(put_banner).delete(delete_banner))
        .route("/api/v1/bots/{id}/avatar", put(put_bot_avatar).delete(delete_bot_avatar))
        .route("/api/v1/bots/{id}/banner", put(put_bot_banner).delete(delete_bot_banner))
        .route("/api/v1/users/{id}/avatar", get(get_avatar))
        .route("/api/v1/users/{id}/banner", get(get_banner))
        .route("/api/v1/spaces/{id}/icon", get(get_space_icon).put(put_space_icon).delete(delete_space_icon))
        .route("/api/v1/spaces/{id}/banner", get(get_space_banner).put(put_space_banner).delete(delete_space_banner))
        // Pictures shared in a message: uploaded into a channel, then named by the message.
        .route("/api/v1/channels/{id}/attachments", post(post_attachment))
        .route("/api/v1/attachments/{id}", get(get_attachment))
        .layer(tower_http::limit::RequestBodyLimitLayer::new(3 * 1024 * 1024))
}

const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
/// Chunks needed to draw the image. Everything else is dropped.
const KEEP: [&[u8; 4]; 7] = [b"IHDR", b"PLTE", b"tRNS", b"IDAT", b"IEND", b"sRGB", b"gAMA"];
/// Animated GIFs: enough frames for a reaction GIF, bounded so one picture cannot exhaust the
/// client's memory when Slint decodes every frame.
const MAX_GIF_FRAMES: u32 = 60;
const MAX_ANIMATED_PIXELS: u64 = 16_000_000;

pub fn is_gif(data: &[u8]) -> bool {
    data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")
}

/// Width and height from the logical screen descriptor, no decoding needed.
pub fn gif_dims(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() < 13 || !is_gif(data) {
        return None;
    }
    Some((u16::from_le_bytes([data[6], data[7]]) as u32, u16::from_le_bytes([data[8], data[9]]) as u32))
}

/// End of a GIF sub-block chain, starting at a length byte and ending after the zero terminator.
fn gif_subblocks_end(data: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        let n = *data.get(pos)? as usize;
        pos = pos.checked_add(1)?;
        if n == 0 {
            return Some(pos);
        }
        pos = pos.checked_add(n)?;
        if pos > data.len() {
            return None;
        }
    }
}

/// Validate a PNG or animated GIF. PNGs are rebuilt from pixel chunks only; GIFs keep their
/// animation but lose comments and non-looping application metadata.
pub fn clean_image(data: &[u8], kind: Kind) -> Result<Vec<u8>, &'static str> {
    if data.starts_with(PNG_SIG) {
        return clean_png(data, kind);
    }
    if is_gif(data) {
        return clean_gif(data, kind);
    }
    Err("That isn't a PNG or GIF.")
}

/// Validate a GIF and copy only the blocks needed to play it. The NETSCAPE looping extension
/// stays; comments, XMP and other application blocks do not.
pub fn clean_gif(data: &[u8], kind: Kind) -> Result<Vec<u8>, &'static str> {
    const NOT_GIF: &str = "That isn't a GIF.";
    let (w, h) = gif_dims(data).ok_or(NOT_GIF)?;
    if !kind.gif_dims_ok(w, h) {
        return Err(kind.bad_gif_dims());
    }
    let packed = data[10];
    let mut pos = 13usize;
    if packed & 0x80 != 0 {
        pos = pos.checked_add(3usize << ((packed & 7) + 1)).ok_or(NOT_GIF)?;
    }
    if pos > data.len() {
        return Err(NOT_GIF);
    }
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&data[..pos]);
    let mut frames = 0u32;
    loop {
        let lead = *data.get(pos).ok_or(NOT_GIF)?;
        match lead {
            0x21 => {
                let label = *data.get(pos + 1).ok_or(NOT_GIF)?;
                let start = pos;
                pos += 2;
                let end = gif_subblocks_end(data, pos).ok_or(NOT_GIF)?;
                // Graphic control (disposal/delay) and the NETSCAPE loop count are part of the
                // animation; every other extension is optional metadata.
                let netscape = label == 0xFF
                    && data.get(pos) == Some(&11)
                    && data.get(pos + 1..pos + 12) == Some(b"NETSCAPE2.0");
                if label == 0xF9 || netscape {
                    out.extend_from_slice(&data[start..end]);
                }
                pos = end;
            }
            0x2C => {
                if pos + 10 > data.len() {
                    return Err(NOT_GIF);
                }
                let start = pos;
                let ipacked = data[pos + 9];
                let fw = u16::from_le_bytes([data[pos + 5], data[pos + 6]]) as u32;
                let fh = u16::from_le_bytes([data[pos + 7], data[pos + 8]]) as u32;
                if fw == 0 || fh == 0 || fw > w || fh > h {
                    return Err(NOT_GIF);
                }
                pos += 10;
                if ipacked & 0x80 != 0 {
                    pos = pos.checked_add(3usize << ((ipacked & 7) + 1)).ok_or(NOT_GIF)?;
                }
                let min_code = *data.get(pos).ok_or(NOT_GIF)?;
                if !(2..=8).contains(&min_code) {
                    return Err(NOT_GIF);
                }
                pos += 1;
                let end = gif_subblocks_end(data, pos).ok_or(NOT_GIF)?;
                frames += 1;
                if frames > MAX_GIF_FRAMES {
                    return Err("That GIF has too many frames (60 max).");
                }
                out.extend_from_slice(&data[start..end]);
                pos = end;
            }
            0x3B => {
                out.push(0x3B);
                break;
            }
            _ => return Err(NOT_GIF),
        }
    }
    if frames == 0 {
        return Err(NOT_GIF);
    }
    if w as u64 * h as u64 * frames as u64 > MAX_ANIMATED_PIXELS {
        return Err("That GIF is too large to animate.");
    }
    if out.len() > kind.gif_max_bytes() {
        return Err(match kind {
            Kind::Avatar => "Animated profile picture is too big (3 MB max).",
            Kind::Banner => "Animated banner is too big (3 MB max).",
            Kind::Attachment => "Animated picture is too big (3 MB max).",
        });
    }
    Ok(out)
}

/// Validate a PNG and rebuild it from pixel chunks only. Returns the cleaned bytes.
pub fn clean_png(data: &[u8], kind: Kind) -> Result<Vec<u8>, &'static str> {
    const NOT_PNG: &str = "That isn't a PNG.";
    if data.len() < 8 + 25 || &data[..8] != PNG_SIG {
        return Err(NOT_PNG);
    }
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(PNG_SIG);
    let mut pos = 8;
    let (mut first, mut saw_idat, mut saw_end) = (true, false, false);
    while pos + 12 <= data.len() {
        let len = u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
        let ty: [u8; 4] = data[pos + 4..pos + 8].try_into().unwrap();
        let end = pos.checked_add(12).and_then(|e| e.checked_add(len)).ok_or(NOT_PNG)?;
        if end > data.len() {
            return Err(NOT_PNG);
        }
        if first {
            if &ty != b"IHDR" || len != 13 {
                return Err(NOT_PNG);
            }
            let w = u32::from_be_bytes(data[pos + 8..pos + 12].try_into().unwrap());
            let h = u32::from_be_bytes(data[pos + 12..pos + 16].try_into().unwrap());
            if !kind.dims_ok(w, h) {
                return Err(kind.bad_dims());
            }
            first = false;
        }
        if KEEP.contains(&&ty) {
            out.extend_from_slice(&data[pos..end]);
        }
        saw_idat |= &ty == b"IDAT";
        pos = end;
        if &ty == b"IEND" {
            saw_end = true;
            break;
        }
    }
    if !saw_idat || !saw_end {
        return Err(NOT_PNG);
    }
    if out.len() > kind.max_bytes() {
        return Err(match kind {
            Kind::Avatar => "Profile picture is too big (96 KB max).",
            Kind::Banner => "Banner is too big (384 KB max).",
            Kind::Attachment => "Picture is too big (384 KB max).",
        });
    }
    Ok(out)
}

pub fn hash(data: &[u8]) -> String {
    let d = Sha256::digest(data);
    d[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// (avatar hash, banner hash), "" when unset.
pub async fn hashes(st: &AppState, user_id: i64) -> (String, String) {
    let rows: Vec<(String, String)> = sqlx::query_as("SELECT kind, hash FROM user_images WHERE user_id = ?")
        .bind(user_id)
        .fetch_all(&st.db)
        .await
        .unwrap_or_default();
    let find = |k: Kind| rows.iter().find(|r| r.0 == k.as_str()).map(|r| r.1.clone()).unwrap_or_default();
    (find(Kind::Avatar), find(Kind::Banner))
}

/// Everyone who should hear about this user's profile: self, space co-members, friends, and the
/// owner of a bot (who sees its picture before it has joined anything).
async fn audience(st: &AppState, user_id: i64) -> Vec<i64> {
    let mut ids: Vec<i64> = sqlx::query_scalar(
        "SELECT b.user_id FROM members a JOIN members b ON b.space_id = a.space_id WHERE a.user_id = ?1
         UNION SELECT friend_id FROM friends WHERE user_id = ?1
         UNION SELECT user_id FROM friends WHERE friend_id = ?1
         UNION SELECT owner_id FROM bots WHERE user_id = ?1
         UNION SELECT ?1",
    )
    .bind(user_id)
    .fetch_all(&st.db)
    .await
    .unwrap_or_else(|_| vec![user_id]);
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Can `viewer` see `target`'s images? Same audience rule, checked from the viewer's side. A bot's
/// owner counts: the portal has to draw a bot that is not in any space yet.
async fn can_see(st: &AppState, viewer: i64, target: i64) -> ApiResult<bool> {
    if viewer == target {
        return Ok(true);
    }
    let n: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM members a JOIN members b ON b.space_id = a.space_id WHERE a.user_id = ?1 AND b.user_id = ?2)
              + (SELECT COUNT(*) FROM friends WHERE (user_id = ?1 AND friend_id = ?2) OR (user_id = ?2 AND friend_id = ?1))
              + (SELECT COUNT(*) FROM bots WHERE user_id = ?2 AND owner_id = ?1)",
    )
    .bind(viewer)
    .bind(target)
    .fetch_one(&st.db)
    .await?;
    Ok(n > 0)
}

/// The full public profile as the gateway sends it.
pub async fn profile_proto(st: &AppState, user_id: i64) -> Option<v1::User> {
    let row: Option<(String, String, String, i64, i64, i64)> =
        sqlx::query_as("SELECT username, display_name, status, profile_color, is_bot, bot_verified FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(&st.db)
            .await
            .ok()?;
    let (username, display_name, status, color, bot, verified) = row?;
    let (avatar, banner) = hashes(st, user_id).await;
    Some(v1::User {
        id: user_id as u64,
        username,
        display_name,
        status,
        color: color as i32,
        bot: bot != 0,
        verified: bot != 0 && verified != 0,
        avatar,
        banner,
    })
}

/// Push a ProfileUpdate for `user_id` to everyone who can see them.
pub async fn broadcast_profile(st: &AppState, user_id: i64) {
    let Some(user) = profile_proto(st, user_id).await else { return };
    let to = audience(st, user_id).await;
    st.hub.send_to(&to, Arc::new(Op::ProfileUpdate(v1::ProfileUpdate { user: Some(user) })), None);
}

/// Store a PNG for `target`. `actor` is who is asking: the owner themself, or a bot's owner, whose
/// own budget the upload spends.
async fn store(st: AppState, actor: AuthUser, target: i64, kind: Kind, body: Bytes) -> ApiResult<impl IntoResponse> {
    if !st.limits.check(&format!("img:{}", actor.id), crate::limit::IMAGE) {
        return Err(ApiError::RateLimited);
    }
    let clean = clean_image(&body, kind).map_err(ApiError::BadRequest)?;
    let h = hash(&clean);
    sqlx::query(
        "INSERT INTO user_images (user_id, kind, hash, data, updated_at) VALUES (?, ?, ?, ?, ?)
         ON CONFLICT(user_id, kind) DO UPDATE SET hash = excluded.hash, data = excluded.data, updated_at = excluded.updated_at",
    )
    .bind(target)
    .bind(kind.as_str())
    .bind(&h)
    .bind(&clean)
    .bind(now_ms())
    .execute(&st.db)
    .await?;
    broadcast_profile(&st, target).await;
    Ok(axum::Json(serde_json::json!({ "hash": h })))
}

async fn remove(st: AppState, target: i64, kind: Kind) -> ApiResult<StatusCode> {
    sqlx::query("DELETE FROM user_images WHERE user_id = ? AND kind = ?").bind(target).bind(kind.as_str()).execute(&st.db).await?;
    broadcast_profile(&st, target).await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Ver {
    v: Option<String>,
}

async fn fetch(st: AppState, viewer: AuthUser, target: i64, kind: Kind, v: Option<String>) -> ApiResult<Response> {
    if !can_see(&st, viewer.id, target).await? {
        return Err(ApiError::NotFound);
    }
    let row: Option<(String, Vec<u8>)> = sqlx::query_as("SELECT hash, data FROM user_images WHERE user_id = ? AND kind = ?")
        .bind(target)
        .bind(kind.as_str())
        .fetch_optional(&st.db)
        .await?;
    let Some((h, data)) = row else { return Err(ApiError::NotFound) };
    // A request naming the current hash can be cached forever; anything else must revalidate.
    let cache = if v.as_deref() == Some(h.as_str()) { "private, max-age=31536000, immutable" } else { "private, no-cache" };
    let gif = is_gif(&data);
    let mut res = (StatusCode::OK, data).into_response();
    let hd = res.headers_mut();
    hd.insert(header::CONTENT_TYPE, HeaderValue::from_static(if gif { "image/gif" } else { "image/png" }));
    hd.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    hd.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    if let Ok(etag) = HeaderValue::from_str(&format!("\"{h}\"")) {
        hd.insert(header::ETAG, etag);
    }
    Ok(res)
}

async fn put_avatar(State(st): State<AppState>, user: AuthUser, body: Bytes) -> ApiResult<impl IntoResponse> {
    let id = user.id;
    store(st, user, id, Kind::Avatar, body).await
}

async fn put_banner(State(st): State<AppState>, user: AuthUser, body: Bytes) -> ApiResult<impl IntoResponse> {
    let id = user.id;
    store(st, user, id, Kind::Banner, body).await
}

async fn delete_avatar(State(st): State<AppState>, user: AuthUser) -> ApiResult<StatusCode> {
    remove(st, user.id, Kind::Avatar).await
}

async fn delete_banner(State(st): State<AppState>, user: AuthUser) -> ApiResult<StatusCode> {
    remove(st, user.id, Kind::Banner).await
}

// ---- a bot's pictures: uploaded by its owner, never by the bot itself ----

async fn put_bot_avatar(State(st): State<AppState>, user: AuthUser, Path(id): Path<i64>, body: Bytes) -> ApiResult<impl IntoResponse> {
    crate::bots::owned(&st, &user, id).await?;
    store(st, user, id, Kind::Avatar, body).await
}

async fn put_bot_banner(State(st): State<AppState>, user: AuthUser, Path(id): Path<i64>, body: Bytes) -> ApiResult<impl IntoResponse> {
    crate::bots::owned(&st, &user, id).await?;
    store(st, user, id, Kind::Banner, body).await
}

async fn delete_bot_avatar(State(st): State<AppState>, user: AuthUser, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    crate::bots::owned(&st, &user, id).await?;
    remove(st, id, Kind::Avatar).await
}

async fn delete_bot_banner(State(st): State<AppState>, user: AuthUser, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    crate::bots::owned(&st, &user, id).await?;
    remove(st, id, Kind::Banner).await
}

async fn get_avatar(State(st): State<AppState>, user: AuthUser, Path(id): Path<i64>, Query(q): Query<Ver>) -> ApiResult<Response> {
    fetch(st, user, id, Kind::Avatar, q.v).await
}

async fn get_banner(State(st): State<AppState>, user: AuthUser, Path(id): Path<i64>, Query(q): Query<Ver>) -> ApiResult<Response> {
    fetch(st, user, id, Kind::Banner, q.v).await
}

// ---- space profile pictures: visible to members, changed with MANAGE_SPACE ----

/// (icon hash, banner hash) for a space, "" when unset. Icon uses the square Avatar rules and
/// banner the wide Banner rules, so uploads are validated exactly like a person's pictures.
pub async fn space_hashes(st: &AppState, space_id: i64) -> (String, String) {
    let rows: Vec<(String, String)> = sqlx::query_as("SELECT kind, hash FROM space_images WHERE space_id = ?")
        .bind(space_id)
        .fetch_all(&st.db)
        .await
        .unwrap_or_default();
    let find = |k: Kind| rows.iter().find(|r| r.0 == k.as_str()).map(|r| r.1.clone()).unwrap_or_default();
    (find(Kind::Avatar), find(Kind::Banner))
}

async fn store_space(st: AppState, user: AuthUser, space_id: i64, kind: Kind, body: Bytes) -> ApiResult<impl IntoResponse> {
    let Some(member) = crate::perms::member(&st, space_id, user.id).await? else { return Err(ApiError::NotFound) };
    if member.space_perms() & crate::perms::MANAGE_SPACE == 0 {
        return Err(ApiError::Forbidden);
    }
    if !st.limits.check(&format!("img:{}", user.id), crate::limit::IMAGE) {
        return Err(ApiError::RateLimited);
    }
    let clean = clean_image(&body, kind).map_err(ApiError::BadRequest)?;
    let h = hash(&clean);
    sqlx::query(
        "INSERT INTO space_images (space_id, kind, hash, data, updated_at) VALUES (?, ?, ?, ?, ?)
         ON CONFLICT(space_id, kind) DO UPDATE SET hash = excluded.hash, data = excluded.data, updated_at = excluded.updated_at",
    )
    .bind(space_id)
    .bind(kind.as_str())
    .bind(&h)
    .bind(&clean)
    .bind(now_ms())
    .execute(&st.db)
    .await?;
    crate::api::broadcast_space(&st, space_id).await?;
    Ok(axum::Json(serde_json::json!({ "hash": h })))
}

async fn remove_space(st: AppState, user: AuthUser, space_id: i64, kind: Kind) -> ApiResult<StatusCode> {
    let Some(member) = crate::perms::member(&st, space_id, user.id).await? else { return Err(ApiError::NotFound) };
    if member.space_perms() & crate::perms::MANAGE_SPACE == 0 {
        return Err(ApiError::Forbidden);
    }
    sqlx::query("DELETE FROM space_images WHERE space_id = ? AND kind = ?")
        .bind(space_id)
        .bind(kind.as_str())
        .execute(&st.db)
        .await?;
    crate::api::broadcast_space(&st, space_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn fetch_space(st: AppState, user: AuthUser, space_id: i64, kind: Kind, v: Option<String>) -> ApiResult<Response> {
    if crate::perms::member(&st, space_id, user.id).await?.is_none() {
        return Err(ApiError::NotFound);
    }
    let row: Option<(String, Vec<u8>)> = sqlx::query_as("SELECT hash, data FROM space_images WHERE space_id = ? AND kind = ?")
        .bind(space_id)
        .bind(kind.as_str())
        .fetch_optional(&st.db)
        .await?;
    let Some((h, data)) = row else { return Err(ApiError::NotFound) };
    let cache = if v.as_deref() == Some(h.as_str()) { "private, max-age=31536000, immutable" } else { "private, no-cache" };
    let gif = is_gif(&data);
    let mut res = (StatusCode::OK, data).into_response();
    let hd = res.headers_mut();
    hd.insert(header::CONTENT_TYPE, HeaderValue::from_static(if gif { "image/gif" } else { "image/png" }));
    hd.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    hd.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    if let Ok(etag) = HeaderValue::from_str(&format!("\"{h}\"")) {
        hd.insert(header::ETAG, etag);
    }
    Ok(res)
}

async fn put_space_icon(State(st): State<AppState>, user: AuthUser, Path(id): Path<i64>, body: Bytes) -> ApiResult<impl IntoResponse> {
    store_space(st, user, id, Kind::Avatar, body).await
}

async fn put_space_banner(State(st): State<AppState>, user: AuthUser, Path(id): Path<i64>, body: Bytes) -> ApiResult<impl IntoResponse> {
    store_space(st, user, id, Kind::Banner, body).await
}

async fn delete_space_icon(State(st): State<AppState>, user: AuthUser, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    remove_space(st, user, id, Kind::Avatar).await
}

async fn delete_space_banner(State(st): State<AppState>, user: AuthUser, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    remove_space(st, user, id, Kind::Banner).await
}

async fn get_space_icon(State(st): State<AppState>, user: AuthUser, Path(id): Path<i64>, Query(q): Query<Ver>) -> ApiResult<Response> {
    fetch_space(st, user, id, Kind::Avatar, q.v).await
}

async fn get_space_banner(State(st): State<AppState>, user: AuthUser, Path(id): Path<i64>, Query(q): Query<Ver>) -> ApiResult<Response> {
    fetch_space(st, user, id, Kind::Banner, q.v).await
}

// ---- pictures shared in messages ----

/// Width and height from the IHDR chunk of an already-validated PNG.
fn png_dims(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() < 24 || &data[..8] != PNG_SIG {
        return None;
    }
    let w = u32::from_be_bytes(data[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(data[20..24].try_into().ok()?);
    Some((w, h))
}

fn image_dims(data: &[u8]) -> Option<(u32, u32)> {
    if is_gif(data) { gif_dims(data) } else { png_dims(data) }
}

/// Upload a picture into a text channel. The message that names it must be sent by the same
/// person; a picture never crosses channels or spaces. Encrypted spaces refuse pictures because
/// the server would be storing plaintext pixels next to ciphertext.
async fn post_attachment(
    State(st): State<AppState>,
    user: AuthUser,
    Path(channel_id): Path<i64>,
    body: Bytes,
) -> ApiResult<(StatusCode, axum::Json<serde_json::Value>)> {
    let Some((space_id, kind, bits)) = crate::perms::channel(&st, user.id, channel_id).await? else {
        return Err(ApiError::NotFound);
    };
    let needed = crate::perms::VIEW_CHANNEL | crate::perms::SEND_MESSAGES;
    if kind != 0 || bits & needed != needed {
        return Err(ApiError::NotFound);
    }
    let encrypted: i64 = sqlx::query_scalar("SELECT encrypted FROM spaces WHERE id = ?")
        .bind(space_id)
        .fetch_one(&st.db)
        .await?;
    if encrypted != 0 {
        return Err(ApiError::BadRequest("Encrypted spaces don't support pictures."));
    }
    if !st.limits.check(&format!("attachment:{}", user.id), crate::limit::ATTACHMENT) {
        return Err(ApiError::RateLimited);
    }
    let clean = clean_image(&body, Kind::Attachment).map_err(ApiError::BadRequest)?;
    let (width, height) = image_dims(&clean).ok_or(ApiError::BadRequest("That isn't a PNG or GIF."))?;
    let id = st.ids.next();
    let mut tx = st.db.begin().await?;
    // A picture whose send failed would otherwise sit here forever. Only this channel's
    // unreferenced uploads are pruned, and only after a day.
    sqlx::query(
        "DELETE FROM attachments WHERE channel_id = ? AND created_at < ?
         AND NOT EXISTS (SELECT 1 FROM messages WHERE messages.attachment_id = attachments.id)",
    )
    .bind(channel_id)
    .bind(now_ms() - 24 * 60 * 60 * 1000)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO attachments (id, channel_id, uploader_id, width, height, data, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(channel_id)
    .bind(user.id)
    .bind(width as i64)
    .bind(height as i64)
    .bind(&clean)
    .bind(now_ms())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        axum::Json(serde_json::json!({ "id": id.to_string(), "width": width, "height": height })),
    ))
}

/// Serve a message picture to anyone who can view its channel. The id is immutable, so the
/// response can be cached for good.
async fn get_attachment(State(st): State<AppState>, user: AuthUser, Path(id): Path<i64>) -> ApiResult<Response> {
    let row: Option<(i64, Vec<u8>)> = sqlx::query_as("SELECT channel_id, data FROM attachments WHERE id = ?")
        .bind(id)
        .fetch_optional(&st.db)
        .await?;
    let Some((channel_id, data)) = row else { return Err(ApiError::NotFound) };
    let Some((_, kind, bits)) = crate::perms::channel(&st, user.id, channel_id).await? else {
        return Err(ApiError::NotFound);
    };
    if kind != 0 || bits & crate::perms::VIEW_CHANNEL == 0 {
        return Err(ApiError::NotFound);
    }
    let gif = is_gif(&data);
    let mut res = (StatusCode::OK, data).into_response();
    let hd = res.headers_mut();
    hd.insert(header::CONTENT_TYPE, HeaderValue::from_static(if gif { "image/gif" } else { "image/png" }));
    hd.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=31536000, immutable"));
    hd.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal valid PNG of the given size (pixel data needn't decode for these checks).
    fn png(w: u32, h: u32, extra: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let chunk = |ty: &[u8; 4], body: &[u8]| {
            let mut c = (body.len() as u32).to_be_bytes().to_vec();
            c.extend_from_slice(ty);
            c.extend_from_slice(body);
            c.extend_from_slice(&[0, 0, 0, 0]);
            c
        };
        let mut ihdr = w.to_be_bytes().to_vec();
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        let mut out = PNG_SIG.to_vec();
        out.extend(chunk(b"IHDR", &ihdr));
        for (ty, body) in extra {
            out.extend(chunk(ty, body));
        }
        out.extend(chunk(b"IDAT", &[1, 2, 3]));
        out.extend(chunk(b"IEND", &[]));
        out
    }

    #[test]
    fn strips_metadata_chunks() {
        let dirty = png(256, 256, &[(b"tEXt", b"Author\0me"), (b"eXIf", b"GPS..."), (b"tIME", &[0; 7])]);
        let clean = clean_png(&dirty, Kind::Avatar).unwrap();
        assert!(clean.len() < dirty.len());
        let s = String::from_utf8_lossy(&clean);
        assert!(!s.contains("tEXt") && !s.contains("eXIf") && !s.contains("tIME") && !s.contains("GPS"));
        assert!(s.contains("IHDR") && s.contains("IDAT") && s.contains("IEND"));
    }

    #[test]
    fn checks_shape_and_format() {
        assert!(clean_png(&png(256, 256, &[]), Kind::Avatar).is_ok());
        assert!(clean_png(&png(256, 200, &[]), Kind::Avatar).is_err(), "avatars are square");
        assert!(clean_png(&png(1024, 1024, &[]), Kind::Avatar).is_err(), "too large");
        assert!(clean_png(&png(960, 320, &[]), Kind::Banner).is_ok());
        assert!(clean_png(&png(400, 300, &[]), Kind::Banner).is_err(), "banners are wide");
        assert!(clean_png(&png(400, 300, &[]), Kind::Attachment).is_ok(), "attachments keep their shape");
        assert!(clean_png(&png(2049, 10, &[]), Kind::Attachment).is_err(), "attachments cap a side");
        assert_eq!(png_dims(&png(400, 300, &[])), Some((400, 300)));
        assert!(clean_png(b"GIF89a....................................", Kind::Avatar).is_err());
        let mut truncated = png(64, 64, &[]);
        truncated.truncate(truncated.len() - 6);
        assert!(clean_png(&truncated, Kind::Avatar).is_err());
    }

    /// Build a small but structurally valid animated GIF. Pixel data needn't decode: the cleaner
    /// only walks blocks and validates their framing.
    fn gif(w: u16, h: u16, frames: u32, comment: bool) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"GIF89a");
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&h.to_le_bytes());
        out.extend_from_slice(&[0x80, 0, 0]);
        out.extend_from_slice(&[0, 0, 0, 255, 255, 255]);
        out.extend_from_slice(&[0x21, 0xFF, 11]);
        out.extend_from_slice(b"NETSCAPE2.0");
        out.extend_from_slice(&[3, 1, 0, 0, 0]);
        if comment {
            out.extend_from_slice(&[0x21, 0xFE, 4]);
            out.extend_from_slice(b"nope");
            out.push(0);
        }
        for _ in 0..frames {
            out.extend_from_slice(&[0x21, 0xF9, 4, 0, 10, 0, 0, 0]);
            out.push(0x2C);
            out.extend_from_slice(&[0, 0, 0, 0]);
            out.extend_from_slice(&w.to_le_bytes());
            out.extend_from_slice(&h.to_le_bytes());
            out.push(0);
            out.push(2);
            out.extend_from_slice(&[2, 0x4C, 0x01, 0]);
        }
        out.push(0x3B);
        out
    }

    #[test]
    fn gifs_keep_animation_and_drop_metadata() {
        let dirty = gif(256, 256, 2, true);
        let clean = clean_gif(&dirty, Kind::Avatar).unwrap();
        assert!(is_gif(&clean));
        assert_eq!(gif_dims(&clean), Some((256, 256)));
        assert_eq!(clean.iter().filter(|b| **b == 0x2C).count(), 2, "both frames survive");
        assert!(!clean.windows(4).any(|w| w == b"nope"), "comment dropped");
        assert!(clean.windows(11).any(|w| w == b"NETSCAPE2.0"), "loop count kept");
        assert_eq!(clean.last(), Some(&0x3B));
        assert!(clean_image(&dirty, Kind::Avatar).is_ok());
        assert!(clean_png(&dirty, Kind::Avatar).is_err(), "PNG path stays PNG-only");
    }

    #[test]
    fn gif_shape_frame_and_byte_caps() {
        assert!(clean_gif(&gif(256, 200, 1, false), Kind::Avatar).is_err(), "avatars are square");
        assert!(clean_gif(&gif(640, 200, 1, false), Kind::Banner).is_ok());
        assert!(clean_gif(&gif(320, 240, 1, false), Kind::Banner).is_err(), "banners are wide");
        assert!(clean_gif(&gif(480, 270, 1, false), Kind::Attachment).is_ok());
        assert!(clean_gif(&gif(500, 200, 1, false), Kind::Attachment).is_err(), "attachment side cap");
        assert!(clean_gif(&gif(100, 100, MAX_GIF_FRAMES + 1, false), Kind::Avatar).is_err(), "frame cap");
        assert!(clean_gif(b"GIF89a", Kind::Avatar).is_err(), "truncated header");
        let mut no_trailer = gif(64, 64, 1, false);
        no_trailer.pop();
        assert!(clean_gif(&no_trailer, Kind::Avatar).is_err(), "missing trailer");
        let mut bad_pixels = gif(512, 512, 1, false);
        bad_pixels.truncate(13 + 6 + 8);
        assert!(clean_gif(&bad_pixels, Kind::Avatar).is_err(), "truncated blocks");
    }
}
