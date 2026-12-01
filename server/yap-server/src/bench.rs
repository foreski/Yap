//! Seed a database for the client memory benchmark. Never used in normal serving.

use crate::{AppState, auth, now_ms};

/// `host` must match the host the client will connect to (the login key is scoped to it).
pub async fn seed(st: &AppState, host: &str, user: &str, password: &str, channels: usize, messages: usize) -> anyhow::Result<()> {
    let key = yap_proto::login_key::login_key(host, user, password);
    let hash = auth::hash_password(key).await.map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let uid = st.ids.next();
    let now = now_ms();
    let mut tx = st.db.begin().await?;
    sqlx::query("INSERT INTO users (id, username, password_hash, created_at) VALUES (?, ?, ?, ?)")
        .bind(uid)
        .bind(user)
        .bind(hash)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    let sid = st.ids.next();
    sqlx::query("INSERT INTO spaces (id, name, owner_id, created_at) VALUES (?, 'Bench', ?, ?)")
        .bind(sid)
        .bind(uid)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO members (space_id, user_id, joined_at) VALUES (?, ?, ?)")
        .bind(sid)
        .bind(uid)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    let lorem = "Shipping the thing today, unless the thing ships us first. Check the logs, then the coffee, then the logs again.";
    for c in 0..channels {
        let cid = st.ids.next();
        sqlx::query("INSERT INTO channels (id, space_id, name, position, created_at) VALUES (?, ?, ?, ?, ?)")
            .bind(cid)
            .bind(sid)
            .bind(format!("bench-{c}"))
            .bind(c as i32)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        for m in 0..messages {
            let len = 20 + (m * 37) % (lorem.len() - 20);
            sqlx::query("INSERT INTO messages (id, channel_id, author_id, content, created_at) VALUES (?, ?, ?, ?, ?)")
                .bind(st.ids.next())
                .bind(cid)
                .bind(uid)
                .bind(format!("#{m} {}", &lorem[..len]))
                .bind(now)
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}
