//! The accounts-per-address cap without storing addresses.
//!
//! Each sign-up bumps a counter in `signup_tags`, keyed by a keyed hash of the client's
//! address. The table holds no user id, no timestamp and (WITHOUT ROWID) no insertion
//! order, so a row can't be tied back to an account. The key lives in a file beside the
//! database, not in it: a leaked database alone can't be brute-forced back into addresses
//! (IPv4 is only 2^32 guesses, so a hash without a secret would not be enough).

use hmac::{Hmac, KeyInit, Mac};
use rand::Rng;
use sha2::Sha256;
use sqlx::SqlitePool;
use std::net::IpAddr;
use std::path::PathBuf;

pub type Key = [u8; 32];

/// The key, wrapped so `Config`'s Debug can't print it.
#[derive(Clone)]
pub struct SignupKey(pub Key);

impl Default for SignupKey {
    fn default() -> Self {
        Self(ephemeral_key())
    }
}

impl std::fmt::Debug for SignupKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SignupKey(..)")
    }
}

/// A fresh random key: tests and in-memory databases, where nothing persists anyway.
pub fn ephemeral_key() -> Key {
    let mut k = [0u8; 32];
    rand::rng().fill_bytes(&mut k);
    k
}

/// The address as the cap sees it. IPv6 users usually get a whole /64 and can rotate
/// inside it freely, so that prefix counts as one address; IPv4-mapped IPv6 is plain IPv4.
pub fn normalize(ip: &str) -> String {
    match ip.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.to_string(),
        Ok(IpAddr::V6(v6)) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => {
                let o = v6.octets();
                let hex: String = o[..8].iter().map(|b| format!("{b:02x}")).collect();
                format!("{hex}/64")
            }
        },
        Err(_) => ip.to_owned(),
    }
}

/// 128-bit hex tag for an address. Same construction as the Worker (docs/protocol.md).
pub fn tag(key: &Key, ip: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("hmac key");
    mac.update(b"yap/v1/signup\0");
    mac.update(normalize(ip).as_bytes());
    mac.finalize().into_bytes()[..16].iter().map(|b| format!("{b:02x}")).collect()
}

/// Loads the key from `YAP_SIGNUP_KEY_FILE`, or `<database file>.signup-key`, creating it
/// (owner-only on Unix) on first run. Losing it only resets the cap, nothing else.
pub fn load_or_create_key(db_url: &str) -> anyhow::Result<Key> {
    let path = match std::env::var("YAP_SIGNUP_KEY_FILE").ok().filter(|s| !s.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => {
            let file = db_url.trim_start_matches("sqlite://").trim_start_matches("sqlite:");
            let file = file.split('?').next().unwrap_or("");
            if file.is_empty() || file.contains(":memory:") {
                return Ok(ephemeral_key());
            }
            PathBuf::from(format!("{file}.signup-key"))
        }
    };
    match std::fs::read(&path) {
        Ok(b) => b.try_into().map_err(|_| anyhow::anyhow!("{} is not a 32-byte key", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let k = ephemeral_key();
            let mut o = std::fs::OpenOptions::new();
            o.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
            std::io::Write::write_all(&mut o.open(&path)?, &k)?;
            Ok(k)
        }
        Err(e) => Err(anyhow::anyhow!("reading {}: {e}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Same vectors the Worker's normalizeAddr was checked against; keep them in step.
    #[test]
    fn normalize_matches_worker() {
        for (i, o) in [
            ("1.2.3.4", "1.2.3.4"),
            ("::ffff:1.2.3.4", "1.2.3.4"),
            ("2001:db8:1:2::a", "20010db800010002/64"),
            ("2001:DB8:1:2:ffff::1", "20010db800010002/64"),
            ("2001:db8::", "20010db800000000/64"),
            ("::1", "0000000000000000/64"),
            ("local", "local"),
            ("::ffff:0102:0304", "1.2.3.4"),
        ] {
            assert_eq!(normalize(i), o, "{i}");
        }
    }

    #[test]
    fn tag_is_keyed_and_short() {
        let (a, b) = (ephemeral_key(), ephemeral_key());
        assert_eq!(tag(&a, "1.2.3.4").len(), 32);
        assert_eq!(tag(&a, "1.2.3.4"), tag(&a, "::ffff:1.2.3.4"));
        assert_ne!(tag(&a, "1.2.3.4"), tag(&b, "1.2.3.4"));
    }
}

/// One-time upgrade from the old `users.signup_ip` column: carry each address's count
/// over as a tag, drop the column, and VACUUM so the old values don't linger in free pages.
/// Returns how many accounts had an address on file.
pub async fn scrub_signup_ips(db: &SqlitePool, key: &Key) -> anyhow::Result<i64> {
    let has: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pragma_table_info('users') WHERE name = 'signup_ip'")
        .fetch_one(db)
        .await?;
    if has == 0 {
        return Ok(0);
    }
    let mut tx = db.begin().await?;
    let rows: Vec<(String, i64)> =
        sqlx::query_as("SELECT signup_ip, COUNT(*) FROM users WHERE signup_ip IS NOT NULL GROUP BY signup_ip")
            .fetch_all(&mut *tx)
            .await?;
    let mut total = 0;
    for (ip, n) in rows {
        total += n;
        sqlx::query("INSERT INTO signup_tags (tag, n) VALUES (?, ?) ON CONFLICT(tag) DO UPDATE SET n = n + excluded.n")
            .bind(tag(key, &ip))
            .bind(n)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("DROP INDEX IF EXISTS users_signup_ip").execute(&mut *tx).await?;
    sqlx::query("ALTER TABLE users DROP COLUMN signup_ip").execute(&mut *tx).await?;
    tx.commit().await?;
    sqlx::query("VACUUM").execute(db).await?;
    Ok(total)
}
