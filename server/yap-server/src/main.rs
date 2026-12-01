use std::process::ExitCode;
use yap_server::{Config, bench, open_db, serve, state};

const USAGE: &str = "usage:
  yap-server [serve] [--db URL] [--bind ADDR] [--trust-proxy] [--turn-url URL]... [--voice-direct] [--max-accounts-per-ip N]
  yap-server seed-bench [--db URL] --user NAME --password PW [--host H] [--channels N] [--messages N]

  --db      sqlite URL (env YAP_DB, default sqlite://yap.db)
  --bind    listen address (env YAP_BIND, default 127.0.0.1:8080). Put TLS in front (see deploy/).
  --turn-url      TURN relay for voice, repeatable; secret in env YAP_TURN_SECRET (coturn static-auth-secret)
  --voice-direct  allow voice without a relay (participants see each other's IPs; LAN/tests only)
  --max-accounts-per-ip  accounts one IP may create (default 2, 0 = no limit). Addresses are
                         never stored: a keyed hash counts them, key in <db file>.signup-key
                         (env YAP_SIGNUP_KEY_FILE to put it elsewhere)
Operator routes (/api/v1/admin/...) need env YAP_ADMIN_TOKEN, 32+ characters; off without it.";

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_env("YAP_LOG").unwrap_or_else(|_| "info".into()))
        .init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("yap-server: {e:#}");
            ExitCode::from(2)
        }
    }
}

async fn run() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1).peekable();
    let cmd = match args.peek().map(String::as_str) {
        Some("serve") | Some("seed-bench") => args.next().unwrap(),
        _ => "serve".into(),
    };
    let mut db = std::env::var("YAP_DB").unwrap_or_else(|_| "sqlite://yap.db".into());
    let mut bind = std::env::var("YAP_BIND").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let mut cfg = Config::default();
    let (mut user, mut pw, mut channels, mut messages, mut host) = (None, None, 5usize, 300usize, "127.0.0.1".to_string());
    while let Some(a) = args.next() {
        let mut v = || args.next().ok_or_else(|| anyhow::anyhow!("{a} needs a value\n{USAGE}"));
        match a.as_str() {
            "--db" => db = v()?,
            "--bind" => bind = v()?,
            "--trust-proxy" => cfg.trust_proxy = true,
            "--turn-url" => cfg.turn_urls.push(v()?),
            "--voice-direct" => cfg.voice_direct = true,
            "--max-accounts-per-ip" => cfg.max_accounts_per_ip = v()?.parse()?,
            "--user" => user = Some(v()?),
            "--password" => pw = Some(v()?),
            "--host" => host = v()?,
            "--channels" => channels = v()?.parse()?,
            "--messages" => messages = v()?.parse()?,
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            x => anyhow::bail!("unknown arg {x}\n{USAGE}"),
        }
    }
    cfg.turn_secret = std::env::var("YAP_TURN_SECRET").ok().filter(|s| !s.is_empty());
    // Operator-only routes (verifying bots). Short tokens are refused so a weak one can't be guessed.
    cfg.admin_token = std::env::var("YAP_ADMIN_TOKEN").ok().filter(|s| s.len() >= 32);
    let pool = open_db(&db).await?;
    cfg.signup_key = yap_server::signup::SignupKey(yap_server::signup::load_or_create_key(&db)?);
    let moved = yap_server::signup::scrub_signup_ips(&pool, &cfg.signup_key.0).await?;
    if moved > 0 {
        tracing::info!("moved {moved} sign-up addresses to keyed tags and dropped the column");
    }
    let st = state(pool, cfg);
    if cmd == "seed-bench" {
        let (Some(u), Some(p)) = (user, pw) else { anyhow::bail!("seed-bench needs --user and --password") };
        bench::seed(&st, &host, &u, &p, channels, messages).await?;
        println!("seeded {channels} channels x {messages} messages for {u}");
        return Ok(());
    }
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!("yap-server listening on {}", listener.local_addr()?);
    serve(listener, st).await
}
