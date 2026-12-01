//! Permission bits, plus the role and overwrite evaluation both the REST API and the gateway
//! use. The space owner and DM members bypass every check; otherwise the result is the union of
//! the member's role permissions, with category overwrites applied before channel overwrites
//! (deny first, then allow) for @everyone, each of the member's roles, then the member.

use crate::AppState;
use crate::error::ApiResult;

pub const VIEW_CHANNEL: i64 = 1;
pub const SEND_MESSAGES: i64 = 1 << 1;
pub const CREATE_INVITE: i64 = 1 << 2;
pub const MANAGE_CHANNELS: i64 = 1 << 3;
pub const MANAGE_ROLES: i64 = 1 << 4;
pub const MANAGE_SPACE: i64 = 1 << 5;
pub const CONNECT: i64 = 1 << 6;
pub const SPEAK: i64 = 1 << 7;
pub const MANAGE_MESSAGES: i64 = 1 << 8;
pub const KICK: i64 = 1 << 9;
pub const ALL: i64 = (1 << 10) - 1;
/// What @everyone grants in a fresh space: read, post, invite, and join voice.
pub const DEFAULT_EVERYONE: i64 = VIEW_CHANNEL | SEND_MESSAGES | CREATE_INVITE | CONNECT | SPEAK;

struct Overwrite {
    scope: String,
    scope_id: String,
    target_kind: String,
    target_id: i64,
    allow: i64,
    deny: i64,
}

pub struct Member {
    pub user_id: i64,
    base: i64,
    role_ids: Vec<i64>,
    everyone_id: i64,
    overwrites: Vec<Overwrite>,
    owner: bool,
    dm: bool,
}

impl Member {
    fn apply(&self, perms: &mut i64, scope: &str, scope_id: &str) {
        let hit = |kind: &str, target: i64| {
            self.overwrites
                .iter()
                .find(|o| o.scope == scope && o.scope_id == scope_id && o.target_kind == kind && o.target_id == target)
        };
        if let Some(o) = hit("role", self.everyone_id) {
            *perms = (*perms & !o.deny) | o.allow;
        }
        for role in &self.role_ids {
            if let Some(o) = hit("role", *role) {
                *perms = (*perms & !o.deny) | o.allow;
            }
        }
        if let Some(o) = hit("member", self.user_id) {
            *perms = (*perms & !o.deny) | o.allow;
        }
    }

    /// Permissions that do not depend on a channel: invites, managing the space, roles.
    pub fn space_perms(&self) -> i64 {
        if self.owner || self.dm { ALL } else { self.base }
    }

    pub fn channel_perms(&self, category: &str, channel_id: i64) -> i64 {
        if self.owner || self.dm {
            return ALL;
        }
        let mut perms = self.base;
        if !category.is_empty() {
            self.apply(&mut perms, "category", category);
        }
        self.apply(&mut perms, "channel", &channel_id.to_string());
        perms
    }
}

/// The member's roles and overwrites in a space, or `None` when they are not a member.
pub async fn member(st: &AppState, space_id: i64, user_id: i64) -> ApiResult<Option<Member>> {
    let space: Option<(i64, String)> =
        sqlx::query_as("SELECT owner_id, kind FROM spaces WHERE id = ?").bind(space_id).fetch_optional(&st.db).await?;
    let Some((owner_id, kind)) = space else { return Ok(None) };
    let joined: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM members WHERE space_id = ? AND user_id = ?")
        .bind(space_id)
        .bind(user_id)
        .fetch_one(&st.db)
        .await?;
    if joined == 0 {
        return Ok(None);
    }
    let everyone: Option<(i64, i64)> =
        sqlx::query_as("SELECT id, permissions FROM roles WHERE space_id = ? AND everyone = 1")
            .bind(space_id)
            .fetch_optional(&st.db)
            .await?;
    let (everyone_id, everyone_perms) = everyone.unwrap_or((space_id, DEFAULT_EVERYONE));
    let mine: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT r.id, r.permissions FROM member_roles mr JOIN roles r ON r.id = mr.role_id
         WHERE mr.space_id = ? AND mr.user_id = ? ORDER BY r.position, r.id",
    )
    .bind(space_id)
    .bind(user_id)
    .fetch_all(&st.db)
    .await?;
    let mut base = everyone_perms;
    for (_, p) in &mine {
        base |= *p;
    }
    let rows: Vec<(String, String, String, i64, i64, i64)> = sqlx::query_as(
        "SELECT scope, scope_id, target_kind, target_id, allow, deny FROM overwrites WHERE space_id = ?",
    )
    .bind(space_id)
    .fetch_all(&st.db)
    .await?;
    Ok(Some(Member {
        user_id,
        base,
        role_ids: mine.into_iter().map(|(id, _)| id).collect(),
        everyone_id,
        overwrites: rows
            .into_iter()
            .map(|(scope, scope_id, target_kind, target_id, allow, deny)| Overwrite {
                scope,
                scope_id,
                target_kind,
                target_id,
                allow,
                deny,
            })
            .collect(),
        owner: owner_id == user_id,
        dm: kind == "dm",
    }))
}

/// (space id, channel kind, permissions) for a channel the user is a member of.
pub async fn channel(st: &AppState, user_id: i64, channel_id: i64) -> ApiResult<Option<(i64, i64, i64)>> {
    let row: Option<(i64, String, i64)> =
        sqlx::query_as("SELECT space_id, category, kind FROM channels WHERE id = ?")
            .bind(channel_id)
            .fetch_optional(&st.db)
            .await?;
    let Some((space_id, category, kind)) = row else { return Ok(None) };
    let Some(m) = member(st, space_id, user_id).await? else { return Ok(None) };
    Ok(Some((space_id, kind, m.channel_perms(&category, channel_id))))
}
