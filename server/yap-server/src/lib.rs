//! Yap server: REST (JSON) + WebSocket gateway (protobuf), SQLite storage.

pub mod api;
pub mod apikeys;
pub mod auth;
pub mod bench;
pub mod bots;
pub mod error;
pub mod gateway;
pub mod hub;
pub mod ids;
pub mod images;
pub mod limit;
pub mod perms;
pub mod signup;
pub mod vanity;
pub mod voice;

use axum::Router;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::SqlitePool;
use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Config {
    /// Honour X-Forwarded-For (only when behind a reverse proxy you control).
    pub trust_proxy: bool,
    pub access_ttl: Duration,
    pub refresh_ttl: Duration,
    pub heartbeat: Duration,
    /// TURN relay URLs (e.g. "turn:turn.example.com:3478?transport=udp") for voice.
    pub turn_urls: Vec<String>,
    /// coturn `static-auth-secret`, used to mint short-lived TURN credentials.
    pub turn_secret: Option<String>,
    /// Allow voice without a relay. Participants then see each other's IP addresses.
    /// Only for LAN setups and tests.
    pub voice_direct: bool,
    /// Accounts one address may create. 0 lifts the cap (tests, trusted LANs).
    pub max_accounts_per_ip: usize,
    /// Keys the address hashes behind that cap (see `signup`). Random unless loaded from disk.
    pub signup_key: signup::SignupKey,
    /// Operator token for /admin routes (marking bots verified). None disables them.
    pub admin_token: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            trust_proxy: false,
            access_ttl: Duration::from_secs(10 * 60),
            refresh_ttl: Duration::from_secs(30 * 24 * 3600),
            heartbeat: Duration::from_secs(30),
            turn_urls: vec![],
            turn_secret: None,
            voice_direct: false,
            max_accounts_per_ip: 2,
            signup_key: signup::SignupKey::default(),
            admin_token: None,
        }
    }
}

pub struct Inner {
    pub db: SqlitePool,
    pub cfg: Config,
    pub hub: hub::Hub,
    pub ids: ids::IdGen,
    pub limits: limit::Limits,
}

pub type AppState = Arc<Inner>;

pub async fn open_db(url: &str) -> anyhow::Result<SqlitePool> {
    let opts = SqliteConnectOptions::from_str(url)?
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new().max_connections(8).connect_with(opts).await?;
    sqlx::migrate!("./migrations").run(&pool).await?;
    Ok(pool)
}

pub fn state(db: SqlitePool, cfg: Config) -> AppState {
    Arc::new(Inner { db, cfg, hub: hub::Hub::default(), ids: ids::IdGen::default(), limits: limit::Limits::default() })
}

pub fn router(state: AppState) -> Router {
    api::routes()
        .merge(gateway::routes())
        .layer(tower_http::limit::RequestBodyLimitLayer::new(64 * 1024))
        // Image uploads carry their own, larger body limit, so they're merged after the 64 KiB layer.
        .merge(images::routes())
        .with_state(state)
}

pub async fn serve(listener: tokio::net::TcpListener, state: AppState) -> anyhow::Result<()> {
    let app = router(state).into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
