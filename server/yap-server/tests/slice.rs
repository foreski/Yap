//! End-to-end conformance tests. By default they run against an in-process server on a random port.
//! Set YAP_TEST_BASE=http://127.0.0.1:8787 to run the same suite against another backend
//! (e.g. `wrangler dev` for the Cloudflare Worker). Usernames get a random prefix so runs don't collide.

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use rand::Rng as _;
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message as Ws;
use yap_proto::v1::{self, frame::Op};
use yap_proto::{decode, encode};
use yap_server::api::{MessageOut, ScriptRequestOut, SpaceOut};
use yap_server::auth::TokenPair;

struct Srv {
    base: String,
    ws: String,
    http: reqwest::Client,
    prefix: String,
    remote: bool,
    _dir: Option<tempfile::TempDir>,
    /// Access token -> the client key that signs it, so requests can carry their proof.
    keys: std::sync::Mutex<std::collections::HashMap<String, [u8; 32]>>,
}

/// A sign-in's client key: 32 random bytes, base64url, as a real client makes one.
fn fresh_key() -> ([u8; 32], String) {
    let mut k = [0u8; 32];
    rand::rng().fill_bytes(&mut k);
    (k, base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(k))
}

/// Attach the session's proof to a request, the way a real client does on every call.
trait Signed {
    fn sign(self, s: &Srv, tok: &str) -> Self;
}

impl Signed for reqwest::RequestBuilder {
    fn sign(self, s: &Srv, tok: &str) -> Self {
        match s.key_of(tok) {
            Some(key) => self.header("x-yap-proof", yap_server::auth::proof(&key, tok)),
            None => self,
        }
    }
}

async fn start() -> Srv {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos();
    let prefix = format!("t{:06x}", (nanos ^ (std::process::id() << 8)) & 0xff_ffff);
    if let Ok(base) = std::env::var("YAP_TEST_BASE") {
        let base = base.trim_end_matches('/').to_string();
        let ws = format!("{}/gateway", base.replacen("http", "ws", 1));
        return Srv {
            base: format!("{base}/api/v1"),
            ws,
            http: reqwest::Client::new(),
            prefix,
            remote: true,
            _dir: None,
            keys: Default::default(),
        };
    }
    // The suite registers many users from 127.0.0.1, so it lifts the per-IP account cap;
    // `two_accounts_per_ip` covers the cap itself on its own server.
    start_with(yap_server::Config { voice_direct: true, max_accounts_per_ip: 0, ..Default::default() }, prefix).await
}

async fn start_with(cfg: yap_server::Config, prefix: String) -> Srv {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("t.db").display());
    let pool = yap_server::open_db(&url).await.unwrap();
    let st = yap_server::state(pool, cfg);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(yap_server::serve(l, st));
    Srv {
        base: format!("http://{addr}/api/v1"),
        ws: format!("ws://{addr}/gateway"),
        http: reqwest::Client::new(),
        prefix,
        remote: false,
        _dir: Some(dir),
        keys: Default::default(),
    }
}

impl Srv {
    fn u(&self, name: &str) -> String {
        format!("{}{name}", self.prefix)
    }

    /// Every authenticated call carries the session's proof, exactly as a client does.
    async fn post(&self, path: &str, tok: Option<&str>, body: Value) -> reqwest::Response {
        let mut r = self.http.post(format!("{}{path}", self.base)).json(&body);
        if let Some(t) = tok {
            r = r.bearer_auth(t);
            if let Some(key) = self.key_of(t) {
                r = r.header("x-yap-proof", yap_server::auth::proof(&key, t));
            }
        }
        r.send().await.unwrap()
    }

    fn remember(&self, pair: &TokenPair, key: [u8; 32]) {
        self.keys.lock().unwrap().insert(pair.access_token.clone(), key);
    }

    fn key_of(&self, tok: &str) -> Option<[u8; 32]> {
        self.keys.lock().unwrap().get(tok).copied()
    }

    /// The proof over an access token, looked up by the token itself.
    fn proof_over_by_token(&self, tok: &str) -> String {
        match self.key_of(tok) {
            Some(k) => yap_server::auth::proof(&k, tok),
            None => String::new(),
        }
    }

    /// The proof over any token the session holds: the access token on REST, the refresh token
    /// on rotation.
    fn proof_over(&self, pair: &TokenPair, token: &str) -> String {
        let key = self.key_of(&pair.access_token).expect("test session has a proof key");
        yap_server::auth::proof(&key, token)
    }

    async fn register(&self, user: &str) -> TokenPair {
        let (key, key_b64) = fresh_key();
        let r = self.post(
            "/auth/register",
            None,
            json!({"username": self.u(user), "password": "correct horse battery", "proof_key": key_b64}),
        )
        .await;
        assert_eq!(r.status(), StatusCode::CREATED);
        let pair: TokenPair = r.json().await.unwrap();
        self.remember(&pair, key);
        pair
    }

    /// Register as if the request arrived from `ip` (the test server trusts X-Forwarded-For).
    async fn register_from(&self, ip: &str, user: &str) -> reqwest::Response {
        let (_, key_b64) = fresh_key();
        self.http
            .post(format!("{}/auth/register", self.base))
            .header("x-forwarded-for", ip)
            .json(&json!({"username": self.u(user), "password": "correct horse battery", "proof_key": key_b64}))
            .send()
            .await
            .unwrap()
    }
}

type Sock = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(s: &Srv, tok: &str) -> (Sock, v1::Ready) {
    let (mut ws, _) = tokio_tungstenite::connect_async(&s.ws).await.unwrap();
    let hello = Op::Hello(v1::Hello {
        access_token: tok.into(),
        protocol_version: 1,
        proof: s.proof_over_by_token(tok),
    });
    ws.send(Ws::Binary(encode(0, hello).into())).await.unwrap();
    match next(&mut ws).await {
        (1, Op::Ready(r)) => (ws, r),
        other => panic!("expected Ready seq 1, got {other:?}"),
    }
}

async fn next(ws: &mut Sock) -> (u64, Op) {
    loop {
        let m = tokio::time::timeout(Duration::from_secs(5), ws.next()).await.expect("timeout").unwrap().unwrap();
        if let Ws::Binary(b) = m {
            return decode(&b).unwrap();
        }
    }
}

#[tokio::test]
async fn auth_validation_and_login() {
    let s = start().await;
    let bad = s.post("/auth/register", None, json!({"username": "x", "password": "correct horse battery"})).await;
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    let short = s.post("/auth/register", None, json!({"username": s.u("pat"), "password": "short"})).await;
    assert_eq!(short.status(), StatusCode::BAD_REQUEST);

    s.register("pat").await;
    let dup = s.post("/auth/register", None, json!({"username": s.u("PAT"), "password": "correct horse battery", "proof_key": fresh_key().1})).await;
    assert_eq!(dup.status(), StatusCode::CONFLICT, "usernames are case-insensitive");

    let login_key = fresh_key().1;
    let wrong = s.post("/auth/login", None, json!({"username": s.u("pat"), "password": "wrong password!!", "proof_key": &login_key})).await;
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
    let nouser = s.post("/auth/login", None, json!({"username": s.u("nobody"), "password": "wrong password!!", "proof_key": &login_key})).await;
    assert_eq!(nouser.status(), StatusCode::UNAUTHORIZED);
    let ok = s.post("/auth/login", None, json!({"username": s.u("pat"), "password": "correct horse battery", "proof_key": &login_key})).await;
    assert_eq!(ok.status(), StatusCode::OK);
    let body: Value = ok.json().await.unwrap();
    assert!(body["user_id"].is_string(), "ids are strings in JSON (exceed 2^53): {body}");

    let r = s.http.get(format!("{}/spaces", s.base)).bearer_auth("garbage").sign(&s, "garbage").send().await.unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn refresh_rotation_and_reuse_detection() {
    let s = start().await;
    let t1 = s.register("pat").await;
    let key = s.key_of(&t1.access_token).unwrap();
    let r = s.post("/auth/refresh", None, json!({"refresh_token": t1.refresh_token, "proof": s.proof_over(&t1, &t1.refresh_token)})).await;
    assert_eq!(r.status(), StatusCode::OK);
    let t2: TokenPair = r.json().await.unwrap();
    assert_ne!(t1.access_token, t2.access_token);
    // The tokens rotate; the client's key does not.
    s.remember(&t2, key);

    // Replaying the rotated token revokes the whole family, including t2.
    let replay = s.post("/auth/refresh", None, json!({"refresh_token": t1.refresh_token, "proof": s.proof_over(&t1, &t1.refresh_token)})).await;
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);
    let r = s.http.get(format!("{}/spaces", s.base)).bearer_auth(&t2.access_token).sign(&s, &t2.access_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let r = s.post("/auth/refresh", None, json!({"refresh_token": t2.refresh_token, "proof": s.proof_over(&t2, &t2.refresh_token)})).await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn login_is_rate_limited() {
    let s = start().await;
    if s.remote {
        return; // remote dev servers run with a raised auth limit so the rest of the suite fits
    }
    let mut codes = vec![];
    for _ in 0..12 {
        codes.push(s.post("/auth/login", None, json!({"username": s.u("nobody"), "password": "whatever1234"})).await.status());
    }
    assert!(codes.contains(&StatusCode::TOO_MANY_REQUESTS));
}

#[tokio::test]
async fn space_invite_join_and_chat() {
    let s = start().await;
    let a = s.register("alice").await;
    let b = s.register("bob").await;
    let c = s.register("carol").await;

    let space: SpaceOut = s.post("/spaces", Some(&a.access_token), json!({"name": "Yap HQ"})).await.json().await.unwrap();
    assert_eq!(space.channels.len(), 1);
    let general = space.channels[0].id;

    let code: Value = s.post(&format!("/spaces/{}/invites", space.id), Some(&a.access_token), json!({})).await.json().await.unwrap();
    let code = code["code"].as_str().unwrap();
    let joined = s.post(&format!("/invites/{code}"), Some(&b.access_token), json!({})).await;
    assert_eq!(joined.status(), StatusCode::OK);
    let bad = s.post("/invites/nope", Some(&b.access_token), json!({})).await;
    assert_eq!(bad.status(), StatusCode::NOT_FOUND);

    // Managers can see and revoke live invites; an ordinary member can only see them.
    let invites: Vec<Value> = s
        .http
        .get(format!("{}/spaces/{}/invites", s.base, space.id))
        .bearer_auth(&a.access_token)
        .sign(&s, &a.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(invites.len(), 1);
    assert_eq!(invites[0]["code"], code);
    assert_eq!(invites[0]["creator_name"], s.u("alice"));
    let denied = s
        .http
        .delete(format!("{}/spaces/{}/invites/{code}", s.base, space.id))
        .bearer_auth(&b.access_token)
        .sign(&s, &b.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let revoked = s
        .http
        .delete(format!("{}/spaces/{}/invites/{code}", s.base, space.id))
        .bearer_auth(&a.access_token)
        .sign(&s, &a.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    let reuse = s.post(&format!("/invites/{code}"), Some(&c.access_token), json!({})).await;
    assert_eq!(reuse.status(), StatusCode::NOT_FOUND);

    // Non-owner can't create channels yet.
    let r = s.post(&format!("/spaces/{}/channels", space.id), Some(&b.access_token), json!({"name": "x"})).await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    let (mut wa, ra) = connect(&s, &a.access_token).await;
    let (mut wb, rb) = connect(&s, &b.access_token).await;
    let (mut wc, rc) = connect(&s, &c.access_token).await;
    assert_eq!(ra.spaces.len(), 1);
    assert_eq!(rb.spaces.len(), 1);
    assert!(rc.spaces.is_empty());

    let send = Op::SendMessage(v1::SendMessage { channel_id: general as u64, nonce: "n-1".into(), content: "yo".into(), attachment_id: 0 });
    wa.send(Ws::Binary(encode(0, send).into())).await.unwrap();
    let (seq, op) = next(&mut wa).await;
    assert_eq!(seq, 2);
    let Op::MessageCreate(mine) = op else { panic!("{op:?}") };
    assert_eq!(mine.nonce, "n-1");
    let (_, op) = next(&mut wb).await;
    let Op::MessageCreate(theirs) = op else { panic!("{op:?}") };
    assert_eq!(theirs.nonce, "", "nonce only goes to the sender");
    assert_eq!(theirs.message.as_ref().unwrap().content, "yo");
    assert_eq!(theirs.message.unwrap().author_name, s.u("alice"));

    // Outsider can't post or read.
    let send = Op::SendMessage(v1::SendMessage { channel_id: general as u64, nonce: "n-2".into(), content: "hi".into(), attachment_id: 0 });
    wc.send(Ws::Binary(encode(0, send).into())).await.unwrap();
    let (_, op) = next(&mut wc).await;
    let Op::Error(e) = op else { panic!("{op:?}") };
    assert_eq!((e.code, e.nonce.as_str()), (v1::ErrorCode::NotFound as i32, "n-2"));
    let r = s.http.get(format!("{}/channels/{general}/messages", s.base)).bearer_auth(&c.access_token).sign(&s, &c.access_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);

    // Empty and oversize messages are rejected.
    for content in ["   ".to_string(), "x".repeat(4001)] {
        let send = Op::SendMessage(v1::SendMessage { channel_id: general as u64, nonce: "n".into(), content, attachment_id: 0 });
        wa.send(Ws::Binary(encode(0, send).into())).await.unwrap();
        let (_, op) = next(&mut wa).await;
        assert!(matches!(op, Op::Error(ref e) if e.code == v1::ErrorCode::Invalid as i32), "{op:?}");
    }

    // History pages, oldest first.
    for i in 0..5 {
        let send = Op::SendMessage(v1::SendMessage { channel_id: general as u64, nonce: format!("{i}"), content: format!("m{i}"), attachment_id: 0 });
        wb.send(Ws::Binary(encode(0, send).into())).await.unwrap();
        next(&mut wb).await;
    }
    let page: Vec<MessageOut> = s
        .http
        .get(format!("{}/channels/{general}/messages?limit=3", s.base))
        .bearer_auth(&b.access_token).sign(&s, &b.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(), ["m2", "m3", "m4"]);
    let older: Vec<MessageOut> = s
        .http
        .get(format!("{}/channels/{general}/messages?limit=10&before={}", s.base, page[0].id))
        .bearer_auth(&b.access_token).sign(&s, &b.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(older.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(), ["yo", "m0", "m1"]);

    // REST send (Roblox overlay path) fans out to the gateway and shows up in `after` polls.
    let r = s.post(&format!("/channels/{general}/messages"), Some(&a.access_token), json!({"content": "from roblox"})).await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let (_, op) = next(&mut wb).await;
    let Op::MessageCreate(mc) = op else { panic!("{op:?}") };
    assert_eq!(mc.message.unwrap().content, "from roblox");
    let newer: Vec<MessageOut> = s
        .http
        .get(format!("{}/channels/{general}/messages?after={}", s.base, page[2].id))
        .bearer_auth(&b.access_token).sign(&s, &b.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(newer.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(), ["from roblox"]);
    let r = s.post(&format!("/channels/{general}/messages"), Some(&c.access_token), json!({"content": "hi"})).await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    let r = s.post(&format!("/channels/{general}/messages"), Some(&a.access_token), json!({"content": " "})).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn gateway_rejects_bad_hello_and_text_frames() {
    let s = start().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(&s.ws).await.unwrap();
    let hello = Op::Hello(v1::Hello { access_token: "nope".into(), protocol_version: 1, proof: String::new() });
    ws.send(Ws::Binary(encode(0, hello).into())).await.unwrap();
    let (_, op) = next(&mut ws).await;
    assert!(matches!(op, Op::Error(ref e) if e.code == v1::ErrorCode::Unauthorized as i32));

    let t = s.register("pat").await;
    let (mut ws, _) = connect(&s, &t.access_token).await;
    ws.send(Ws::Text("hi".into())).await.unwrap();
    let (_, op) = next(&mut ws).await;
    assert!(matches!(op, Op::Error(ref e) if e.code == v1::ErrorCode::BadFrame as i32));
}

#[tokio::test]
async fn gateway_activity_is_ephemeral_presence() {
    let s = start().await;
    let a = s.register("gamer").await;
    let b = s.register("watcher").await;
    s.post(&format!("/friends/{}", s.u("gamer")), Some(&b.access_token), json!({})).await;

    let friends = |s: &Srv| {
        let url = format!("{}/friends", s.base);
        let tok = b.access_token.clone();
        let proof = s.key_of(&tok).map(|k| yap_server::auth::proof(&k, &tok));
        let mut req = s.http.get(url).bearer_auth(&tok);
        if let Some(p) = proof {
            req = req.header("x-yap-proof", p);
        }
        async move { req.send().await.unwrap().json::<Vec<Value>>().await.unwrap() }
    };

    let (mut wa, _) = connect(&s, &a.access_token).await;
    let set = Op::SetActivity(v1::SetActivity { activity: "Playing Minecraft".into() });
    wa.send(Ws::Binary(encode(0, set).into())).await.unwrap();
    // Inbound frames are handled in order, so a Pong proves the activity landed.
    wa.send(Ws::Binary(encode(0, Op::Ping(v1::Ping { client_time_ms: 1 })).into())).await.unwrap();
    let (_, op) = next(&mut wa).await;
    assert!(matches!(op, Op::Pong(_)), "{op:?}");

    let list = friends(&s).await;
    assert_eq!(list[0]["online"], true);
    assert_eq!(list[0]["activity"], "Playing Minecraft");

    // A fresh Roblox REST heartbeat wins: it also carries the place id.
    s.post("/presence", Some(&a.access_token), json!({"activity": "In Roblox Studio"})).await;
    assert_eq!(friends(&s).await[0]["activity"], "In Roblox Studio");
    let r = s.http.delete(format!("{}/presence", s.base)).bearer_auth(&a.access_token).sign(&s, &a.access_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    assert_eq!(friends(&s).await[0]["activity"], "Playing Minecraft", "the gateway line is still there");

    // Clearing and closing the socket drops both the activity and the online flag.
    let clear = Op::SetActivity(v1::SetActivity { activity: String::new() });
    wa.send(Ws::Binary(encode(0, clear).into())).await.unwrap();
    wa.send(Ws::Binary(encode(0, Op::Ping(v1::Ping { client_time_ms: 2 })).into())).await.unwrap();
    let (_, op) = next(&mut wa).await;
    assert!(matches!(op, Op::Pong(_)));
    let list = friends(&s).await;
    assert_eq!((list[0]["online"].clone(), list[0]["activity"].clone()), (json!(true), json!("")));

    drop(wa);
    let mut offline = false;
    for _ in 0..40 {
        if friends(&s).await[0]["online"] == false {
            offline = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(offline, "closing the socket ends gateway presence");
}

#[tokio::test]
async fn logout_ends_gateway_session_on_next_ping() {
    let s = start().await;
    let t = s.register("pat").await;
    let (mut ws, _) = connect(&s, &t.access_token).await;
    let r = s.post("/auth/logout", Some(&t.access_token), json!({})).await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    ws.send(Ws::Binary(encode(0, Op::Ping(v1::Ping { client_time_ms: 1 })).into())).await.unwrap();
    let (_, op) = next(&mut ws).await;
    assert!(matches!(op, Op::Error(ref e) if e.code == v1::ErrorCode::Unauthorized as i32));
}

/// Read frames until one matches; other frames (e.g. repeated VoiceState) are skipped.
async fn next_until(ws: &mut Sock, what: &str, pred: impl Fn(&Op) -> bool) -> Op {
    for _ in 0..20 {
        let (_, op) = next(ws).await;
        if pred(&op) {
            return op;
        }
    }
    panic!("never got {what}");
}

fn ids(st: &v1::VoiceState) -> Vec<u64> {
    st.members.iter().map(|m| m.user_id).collect()
}

#[tokio::test]
async fn space_delete_notifies_members() {
    let s = start().await;
    let a = s.register("alice").await;
    let b = s.register("bob").await;
    let space: SpaceOut =
        s.post("/spaces", Some(&a.access_token), json!({"name": "Kill Me"})).await.json().await.unwrap();
    let code: Value =
        s.post(&format!("/spaces/{}/invites", space.id), Some(&a.access_token), json!({})).await.json().await.unwrap();
    let code = code["code"].as_str().unwrap();
    let joined = s.post(&format!("/invites/{code}"), Some(&b.access_token), json!({})).await;
    assert_eq!(joined.status(), StatusCode::OK);

    let (mut wa, ra) = connect(&s, &a.access_token).await;
    let (mut wb, rb) = connect(&s, &b.access_token).await;
    assert_eq!((ra.spaces.len(), rb.spaces.len()), (1, 1));

    // Only the owner may delete it.
    let url = format!("{}/spaces/{}", s.base, space.id);
    let denied = s.http.delete(&url).bearer_auth(&b.access_token).sign(&s, &b.access_token).send().await.unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let gone = s.http.delete(&url).bearer_auth(&a.access_token).sign(&s, &a.access_token).send().await.unwrap();
    assert_eq!(gone.status(), StatusCode::NO_CONTENT);

    // Every connected member is told, not just the one that asked.
    for ws in [&mut wa, &mut wb] {
        let op = next_until(ws, "SpaceDelete", |o| matches!(o, Op::SpaceDelete(_))).await;
        let Op::SpaceDelete(sd) = op else { unreachable!() };
        assert_eq!(sd.space_id, space.id as u64);
    }
    let left: Vec<SpaceOut> = s
        .http
        .get(format!("{}/spaces", s.base))
        .bearer_auth(&b.access_token).sign(&s, &b.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(left.is_empty(), "space is gone for the other member");
    let post = s.post(&format!("/channels/{}/messages", space.channels[0].id), Some(&b.access_token), json!({"content": "hi"})).await;
    assert_eq!(post.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn voice_channels_and_signaling() {
    let s = start().await;
    let a = s.register("alice").await;
    let b = s.register("bob").await;
    let c = s.register("carol").await;
    let (aid, bid): (u64, u64) = (a.user_id as u64, b.user_id as u64);

    let space: SpaceOut = s.post("/spaces", Some(&a.access_token), json!({"name": "Voice HQ"})).await.json().await.unwrap();
    let r = s.post(&format!("/spaces/{}/channels", space.id), Some(&a.access_token), json!({"name": "hangout", "kind": "voice"})).await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let vc: Value = r.json().await.unwrap();
    assert_eq!(vc["kind"], "voice");
    let vcid: u64 = vc["id"].as_str().unwrap().parse().unwrap();
    let bad = s.post(&format!("/spaces/{}/channels", space.id), Some(&a.access_token), json!({"name": "x", "kind": "video"})).await;
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    let empty: Vec<Value> = s
        .http
        .get(format!("{}/spaces/{}/voice", s.base, space.id))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(empty.is_empty(), "no one is in voice yet");
    let outsider = s
        .http
        .get(format!("{}/spaces/{}/voice", s.base, space.id))
        .bearer_auth(&c.access_token).sign(&s, &c.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(outsider.status(), StatusCode::NOT_FOUND);
    let code: Value = s.post(&format!("/spaces/{}/invites", space.id), Some(&a.access_token), json!({})).await.json().await.unwrap();
    s.post(&format!("/invites/{}", code["code"].as_str().unwrap()), Some(&b.access_token), json!({})).await;

    // Voice channels carry no text.
    let r = s.post(&format!("/channels/{vcid}/messages"), Some(&a.access_token), json!({"content": "hi"})).await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);

    let (mut wa, ra) = connect(&s, &a.access_token).await;
    let (mut wb, _) = connect(&s, &b.access_token).await;
    let (mut wc, _) = connect(&s, &c.access_token).await;
    let ch = ra.spaces[0].channels.iter().find(|ch| ch.id == vcid).expect("voice channel in Ready");
    assert_eq!(ch.kind, v1::ChannelKind::Voice as i32);

    // Outsiders can't join.
    wc.send(Ws::Binary(encode(0, Op::VoiceJoin(v1::VoiceJoin { channel_id: vcid })).into())).await.unwrap();
    let op = next_until(&mut wc, "error", |o| matches!(o, Op::Error(_))).await;
    assert!(matches!(op, Op::Error(ref e) if e.code == v1::ErrorCode::NotFound as i32));

    // Alice joins an empty channel.
    wa.send(Ws::Binary(encode(0, Op::VoiceJoin(v1::VoiceJoin { channel_id: vcid })).into())).await.unwrap();
    let Op::VoiceJoined(j) = next_until(&mut wa, "VoiceJoined", |o| matches!(o, Op::VoiceJoined(_))).await else { unreachable!() };
    assert_eq!(j.channel_id, vcid);
    assert!(j.members.is_empty());
    let Op::VoiceState(vs) = next_until(&mut wb, "state with alice", |o| matches!(o, Op::VoiceState(v) if ids(v) == [aid])).await else { unreachable!() };
    assert_eq!(vs.channel_id, vcid);

    // Bob joins: told about alice; alice sees both.
    wb.send(Ws::Binary(encode(0, Op::VoiceJoin(v1::VoiceJoin { channel_id: vcid })).into())).await.unwrap();
    let Op::VoiceJoined(j) = next_until(&mut wb, "VoiceJoined", |o| matches!(o, Op::VoiceJoined(_))).await else { unreachable!() };
    assert_eq!(j.members.iter().map(|m| m.user_id).collect::<Vec<_>>(), [aid]);
    next_until(&mut wa, "state with both", |o| matches!(o, Op::VoiceState(v) if v.members.len() == 2)).await;
    let roster: Vec<Value> = s
        .http
        .get(format!("{}/spaces/{}/voice", s.base, space.id))
        .bearer_auth(&b.access_token).sign(&s, &b.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(roster.len(), 1, "one active call");
    assert_eq!(roster[0]["channel_id"], json!(vcid.to_string()));
    assert_eq!(roster[0]["space_id"], json!(space.id.to_string()));
    assert_eq!(roster[0]["members"].as_array().unwrap().len(), 2);

    // A REST-only client can toggle the desktop's mute/deafen; the desktop gets the hand-off.
    let r = s
        .post(
            &format!("/spaces/{}/voice/state", space.id),
            Some(&a.access_token),
            json!({"channel_id": vcid.to_string(), "muted": true, "deafened": false}),
        )
        .await;
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    let Op::VoiceControl(ctl) = next_until(&mut wa, "VoiceControl", |o| matches!(o, Op::VoiceControl(_))).await else { unreachable!() };
    assert_eq!((ctl.channel_id, ctl.muted, ctl.deafened), (vcid, true, false));

    // Signaling is relayed with the sender filled in.
    let sig = v1::VoiceSignal { to_user_id: aid, kind: "offer".into(), payload: "v=0 fake sdp".into(), from_user_id: 0 };
    wb.send(Ws::Binary(encode(0, Op::VoiceSignal(sig)).into())).await.unwrap();
    let Op::VoiceSignal(got) = next_until(&mut wa, "signal", |o| matches!(o, Op::VoiceSignal(_))).await else { unreachable!() };
    assert_eq!((got.from_user_id, got.kind.as_str(), got.payload.as_str()), (bid, "offer", "v=0 fake sdp"));

    // Bad kind, and signals to someone outside the call, are refused.
    let sig = v1::VoiceSignal { to_user_id: aid, kind: "bogus".into(), payload: "x".into(), from_user_id: 0 };
    wb.send(Ws::Binary(encode(0, Op::VoiceSignal(sig)).into())).await.unwrap();
    let op = next_until(&mut wb, "error", |o| matches!(o, Op::Error(_))).await;
    assert!(matches!(op, Op::Error(ref e) if e.code == v1::ErrorCode::Invalid as i32));
    let sig = v1::VoiceSignal { to_user_id: c.user_id as u64, kind: "offer".into(), payload: "x".into(), from_user_id: 0 };
    wb.send(Ws::Binary(encode(0, Op::VoiceSignal(sig)).into())).await.unwrap();
    let op = next_until(&mut wb, "error", |o| matches!(o, Op::Error(_))).await;
    assert!(matches!(op, Op::Error(ref e) if e.code == v1::ErrorCode::NotFound as i32));

    // Muted users never show as speaking.
    let upd = v1::VoiceUpdate { muted: true, deafened: false, speaking: true };
    wb.send(Ws::Binary(encode(0, Op::VoiceUpdate(upd)).into())).await.unwrap();
    let Op::VoiceState(vs) = next_until(&mut wa, "bob muted", |o| matches!(o, Op::VoiceState(v) if v.members.iter().any(|m| m.user_id == bid && m.muted))).await else { unreachable!() };
    assert!(!vs.members.iter().find(|m| m.user_id == bid).unwrap().speaking);
    let roster: Vec<Value> = s
        .http
        .get(format!("{}/spaces/{}/voice", s.base, space.id))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob = roster[0]["members"].as_array().unwrap().iter().find(|m| m["user_id"] == json!(bid.to_string())).unwrap();
    assert_eq!(bob["muted"], true);
    assert_eq!(bob["speaking"], false);

    // A fresh connection sees the call in Ready.
    let (_wc2, rb2) = connect(&s, &b.access_token).await;
    assert!(rb2.voice.iter().any(|v| v.channel_id == vcid && v.members.len() == 2));

    // Bob's socket goes away: he leaves the call.
    drop(wb);
    drop(_wc2);
    next_until(&mut wa, "bob gone", |o| matches!(o, Op::VoiceState(v) if ids(v) == [aid])).await;

    // A member who is not in the call is refused: this is not a remote mute for anyone.
    let r = s
        .post(
            &format!("/spaces/{}/voice/state", space.id),
            Some(&b.access_token),
            json!({"channel_id": vcid.to_string(), "muted": true, "deafened": false}),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CONFLICT);

    // Explicit leave empties the channel.
    wa.send(Ws::Binary(encode(0, Op::VoiceLeave(v1::VoiceLeave {})).into())).await.unwrap();
    next_until(&mut wa, "empty", |o| matches!(o, Op::VoiceState(v) if v.members.is_empty())).await;
    let empty: Vec<Value> = s
        .http
        .get(format!("{}/spaces/{}/voice", s.base, space.id))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(empty.is_empty(), "the call ended");

    // A channel the caller cannot see is omitted even while someone is in it.
    let hidden: Value = s
        .post(
            &format!("/spaces/{}/channels", space.id),
            Some(&a.access_token),
            json!({"name": "secret", "kind": "voice"}),
        )
        .await
        .json()
        .await
        .unwrap();
    let hidden_id = hidden["id"].as_str().unwrap().to_string();
    let deny = put_overwrite_req(
        &s,
        &a.access_token,
        &space.id.to_string(),
        "channel",
        &hidden_id,
        "member",
        &bid.to_string(),
        0,
        1, // VIEW_CHANNEL
    )
    .await;
    assert_eq!(deny.status(), StatusCode::NO_CONTENT);
    let join = Op::VoiceJoin(v1::VoiceJoin {
        channel_id: hidden_id.parse().unwrap(),
    });
    wa.send(Ws::Binary(encode(0, join).into())).await.unwrap();
    next_until(&mut wa, "hidden call joined", |o| {
        matches!(o, Op::VoiceJoined(_))
    })
    .await;
    let outsider_view: Vec<Value> = s
        .http
        .get(format!("{}/spaces/{}/voice", s.base, space.id))
        .bearer_auth(&b.access_token).sign(&s, &b.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        outsider_view.is_empty(),
        "hidden voice channels are omitted"
    );
    let owner_view: Vec<Value> = s
        .http
        .get(format!("{}/spaces/{}/voice", s.base, space.id))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(owner_view.len(), 1);
    assert_eq!(owner_view[0]["channel_id"], json!(hidden_id));
}

#[tokio::test]
async fn voice_request_needs_a_live_desktop() {
    let s = start().await;
    let a = s.register("alice").await;
    let space: SpaceOut = s.post("/spaces", Some(&a.access_token), json!({"name": "Request HQ"})).await.json().await.unwrap();
    let vc: Value = s
        .post(&format!("/spaces/{}/channels", space.id), Some(&a.access_token), json!({"name": "hangout", "kind": "voice"}))
        .await
        .json()
        .await
        .unwrap();
    let channel: u64 = vc["id"].as_str().unwrap().parse().unwrap();

    // Roblox's REST heartbeat makes the account online, but it cannot carry audio or receive
    // a desktop request. Without a gateway socket the request must fail and join nothing.
    let hb = s.post("/presence", Some(&a.access_token), json!({"activity": "Playing a game"})).await;
    assert_eq!(hb.status(), StatusCode::NO_CONTENT);
    let r = s
        .post(&format!("/spaces/{}/voice", space.id), Some(&a.access_token), json!({"channel_id": channel.to_string()}))
        .await;
    assert_eq!(r.status(), StatusCode::CONFLICT);
    let body: Value = r.json().await.unwrap();
    assert!(body["message"].as_str().unwrap().contains("desktop"), "{body}");
    let roster: Vec<Value> = s
        .http
        .get(format!("{}/spaces/{}/voice", s.base, space.id))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(roster.is_empty(), "offline desktop must not join the call");

    // A live gateway is the desktop. The REST call hands off; the desktop then decides to join.
    let (mut wa, _) = connect(&s, &a.access_token).await;
    let r = s
        .post(&format!("/spaces/{}/voice", space.id), Some(&a.access_token), json!({"channel_id": channel.to_string()}))
        .await;
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    let (_, op) = next(&mut wa).await;
    match op {
        Op::VoiceJoinRequest(req) => assert_eq!(req.channel_id, channel),
        other => panic!("expected VoiceJoinRequest, got {other:?}"),
    }
}

#[tokio::test]
async fn script_run_needs_the_roblox_overlay_and_is_consumed_once() {
    let s = start().await;
    let a = s.register("alice").await;
    let space: SpaceOut = s.post("/spaces", Some(&a.access_token), json!({"name": "Script HQ"})).await.json().await.unwrap();
    let channel = space.channels[0].id;
    let msg: MessageOut = s
        .post(&format!("/channels/{channel}/messages"), Some(&a.access_token), json!({"content": "print(\"hi\")"}))
        .await
        .json()
        .await
        .unwrap();
    let body = json!({"channel_id": channel.to_string(), "message_id": msg.id.to_string()});
    let path = format!("/spaces/{}/scripts", space.id);

    // A gateway-only desktop cannot run Lua; without the overlay's REST heartbeat the desktop
    // gets a specific conflict instead of a request that would expire unseen.
    let r = s.post(&path, Some(&a.access_token), body.clone()).await;
    assert_eq!(r.status(), StatusCode::CONFLICT);
    let err: Value = r.json().await.unwrap();
    assert!(err["message"].as_str().unwrap().contains("Roblox"), "{err}");

    let hb = s.post("/presence", Some(&a.access_token), json!({"activity": "Playing a game"})).await;
    assert_eq!(hb.status(), StatusCode::NO_CONTENT);
    let r = s.post(&path, Some(&a.access_token), body.clone()).await;
    assert_eq!(r.status(), StatusCode::ACCEPTED);

    let pending: Vec<ScriptRequestOut> = s
        .http
        .get(format!("{}/scripts/pending", s.base))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].content, "print(\"hi\")");
    assert_eq!(pending[0].message_id, msg.id);
    assert_eq!(pending[0].author, a.username);

    // The overlay drains the queue; a second poll (or another client) must not run it again.
    let again: Vec<ScriptRequestOut> = s
        .http
        .get(format!("{}/scripts/pending", s.base))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(again.is_empty());

    // Queues are per account: another member of the same space sees none of it.
    let b = s.register("bob").await;
    let other: Vec<ScriptRequestOut> = s
        .http
        .get(format!("{}/scripts/pending", s.base))
        .bearer_auth(&b.access_token).sign(&s, &b.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(other.is_empty());
}

#[tokio::test]
async fn roblox_client_needs_a_session_and_is_packed() {
    let s = start().await;
    let a = s.register("alice").await;
    let url = format!("{}/roblox/client", s.base);

    let anon = s.http.get(&url).send().await.unwrap();
    assert_eq!(anon.status(), StatusCode::UNAUTHORIZED);

    let r = s.http.get(&url).bearer_auth(&a.access_token).sign(&s, &a.access_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers().get("content-type").and_then(|v| v.to_str().ok()), Some("text/plain; charset=utf-8"));
    assert_eq!(r.headers().get("cache-control").and_then(|v| v.to_str().ok()), Some("no-store"));
    let body = r.text().await.unwrap();
    assert!(body.starts_with("-- Yap client. Generated by client/roblox/pack.mjs"), "{}", &body[..40.min(body.len())]);
    // The API must never hand out the readable source, only the packed decoder.
    assert!(!body.contains("local CONFIG"), "readable source leaked");
    assert!(body.contains("loadstring or load"));

    // The build id is public so a signed-out overlay can poll it for updates.
    let b = s.http.get(format!("{}/roblox/build", s.base)).send().await.unwrap();
    assert_eq!(b.status(), StatusCode::OK);
    assert_eq!(b.headers().get("cache-control").and_then(|v| v.to_str().ok()), Some("no-store"));
    let text = b.text().await.unwrap();
    assert!(text.contains("\"build\"") && !text.contains("\"build\":\"\""), "{text}");
}

#[tokio::test]
async fn voice_is_off_without_a_relay() {
    if std::env::var("YAP_TEST_BASE").is_ok() {
        return; // remote config is not under our control here
    }
    let dir = tempfile::tempdir().unwrap();
    let pool = yap_server::open_db(&format!("sqlite://{}", dir.path().join("t.db").display())).await.unwrap();
    let st = yap_server::state(pool, yap_server::Config::default());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(yap_server::serve(l, st));
    let s = Srv {
        base: format!("http://{addr}/api/v1"),
        ws: format!("ws://{addr}/gateway"),
        http: reqwest::Client::new(),
        prefix: "q".into(),
        remote: false,
        _dir: Some(dir),
        keys: Default::default(),
    };
    let a = s.register("alice").await;
    let space: SpaceOut = s.post("/spaces", Some(&a.access_token), json!({"name": "Q"})).await.json().await.unwrap();
    let vc: Value = s.post(&format!("/spaces/{}/channels", space.id), Some(&a.access_token), json!({"name": "v", "kind": "voice"})).await.json().await.unwrap();
    let (mut wa, _) = connect(&s, &a.access_token).await;
    let id: u64 = vc["id"].as_str().unwrap().parse().unwrap();
    wa.send(Ws::Binary(encode(0, Op::VoiceJoin(v1::VoiceJoin { channel_id: id })).into())).await.unwrap();
    let op = next_until(&mut wa, "error", |o| matches!(o, Op::Error(_))).await;
    assert!(matches!(op, Op::Error(ref e) if e.code == v1::ErrorCode::Forbidden as i32), "{op:?}");
}

#[tokio::test]
async fn two_accounts_per_ip() {
    if std::env::var("YAP_TEST_BASE").is_ok() {
        return; // the remote server's limits are not under our control here
    }
    let cfg = yap_server::Config { trust_proxy: true, ..Default::default() };
    let s = start_with(cfg, "ip".into()).await;

    // Two fit; the first and second both land.
    for name in ["alice", "bob"] {
        let r = s.register_from("1.2.3.4", name).await;
        assert_eq!(r.status(), StatusCode::CREATED, "{name} is under the cap");
    }
    let third = s.register_from("1.2.3.4", "carol").await;
    assert_eq!(third.status(), StatusCode::CONFLICT, "third account from one address");
    let body: Value = third.json().await.unwrap();
    assert!(body["message"].as_str().unwrap().contains("Two accounts"), "{body}");

    // The cap is per address: a different one still gets in.
    assert_eq!(s.register_from("5.6.7.8", "dave").await.status(), StatusCode::CREATED);
    // And it never locks out the accounts that already exist there.
    let login = s.post("/auth/login", None, json!({"username": s.u("alice"), "password": "correct horse battery", "proof_key": fresh_key().1})).await;
    assert_eq!(login.status(), StatusCode::OK);

    // An IPv6 /64 is one address: hopping hosts inside it doesn't reset the count.
    assert_eq!(s.register_from("2001:db8:1:2::a", "erin").await.status(), StatusCode::CREATED);
    assert_eq!(s.register_from("2001:db8:1:2::b", "frank").await.status(), StatusCode::CREATED);
    assert_eq!(s.register_from("2001:db8:1:2:ffff::1", "gina").await.status(), StatusCode::CONFLICT);
    assert_eq!(s.register_from("2001:db8:1:3::a", "hank").await.status(), StatusCode::CREATED);
}

/// The cap survives without the address: nothing in the database holds an IP, and an
/// upgrade from the old `users.signup_ip` column carries the counts over before dropping it.
#[tokio::test]
async fn signup_cap_stores_no_addresses() {
    if std::env::var("YAP_TEST_BASE").is_ok() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("t.db").display());
    let pool = yap_server::open_db(&url).await.unwrap();
    // An old database: two accounts already on file from 9.9.9.9.
    for (id, name) in [(1i64, "old1"), (2, "old2")] {
        sqlx::query("INSERT INTO users (id, username, password_hash, created_at, signup_ip) VALUES (?, ?, 'x', 0, '9.9.9.9')")
            .bind(id)
            .bind(name)
            .execute(&pool)
            .await
            .unwrap();
    }
    let key = yap_server::signup::SignupKey::default();
    assert_eq!(yap_server::signup::scrub_signup_ips(&pool, &key.0).await.unwrap(), 2);
    assert_eq!(yap_server::signup::scrub_signup_ips(&pool, &key.0).await.unwrap(), 0, "idempotent");
    let cols: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pragma_table_info('users') WHERE name = 'signup_ip'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(cols, 0, "column dropped");

    let st = yap_server::state(pool.clone(), yap_server::Config { trust_proxy: true, signup_key: key, ..Default::default() });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(yap_server::serve(l, st));
    let s = Srv {
        base: format!("http://{addr}/api/v1"),
        ws: format!("ws://{addr}/gateway"),
        http: reqwest::Client::new(),
        prefix: "m".into(),
        remote: false,
        _dir: Some(dir),
        keys: Default::default(),
    };
    assert_eq!(s.register_from("9.9.9.9", "new").await.status(), StatusCode::CONFLICT, "migrated count still caps");
    assert_eq!(s.register_from("8.8.8.8", "fresh").await.status(), StatusCode::CREATED);

    // No table or column anywhere holds an address in any form we sent.
    let tables: Vec<String> = sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table'").fetch_all(&pool).await.unwrap();
    for t in tables {
        let cols: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info(?)").bind(&t).fetch_all(&pool).await.unwrap();
        for c in cols {
            let vals: Vec<Option<Vec<u8>>> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT CAST(\"{c}\" AS BLOB) FROM \"{t}\""))) // names from sqlite_master
                .fetch_all(&pool)
                .await
                .unwrap();
            for v in vals.into_iter().flatten() {
                let v = String::from_utf8_lossy(&v);
                assert!(!v.contains("9.9.9.9") && !v.contains("8.8.8.8"), "{t}.{c} holds an address: {v}");
            }
        }
    }
}

#[tokio::test]
async fn channel_delete_drops_channel_history_and_call() {
    let s = start().await;
    let a = s.register("alice").await;
    let b = s.register("bob").await;
    let space: SpaceOut = s.post("/spaces", Some(&a.access_token), json!({"name": "Prune"})).await.json().await.unwrap();
    let general = space.channels[0].id;
    let text: Value = s.post(&format!("/spaces/{}/channels", space.id), Some(&a.access_token), json!({"name": "temp"})).await.json().await.unwrap();
    let tid: u64 = text["id"].as_str().unwrap().parse().unwrap();
    let voice: Value = s.post(&format!("/spaces/{}/channels", space.id), Some(&a.access_token), json!({"name": "call", "kind": "voice"})).await.json().await.unwrap();
    let vid: u64 = voice["id"].as_str().unwrap().parse().unwrap();
    let code: Value = s.post(&format!("/spaces/{}/invites", space.id), Some(&a.access_token), json!({})).await.json().await.unwrap();
    s.post(&format!("/invites/{}", code["code"].as_str().unwrap()), Some(&b.access_token), json!({})).await;

    let (mut wa, _) = connect(&s, &a.access_token).await;
    let (mut wb, _) = connect(&s, &b.access_token).await;

    // Deletion is owner-only, and only for channels that exist.
    let denied = s.http.delete(format!("{}/channels/{tid}", s.base)).bearer_auth(&b.access_token).sign(&s, &b.access_token).send().await.unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let nowhere = s.http.delete(format!("{}/channels/999999999", s.base)).bearer_auth(&a.access_token).sign(&s, &a.access_token).send().await.unwrap();
    assert_eq!(nowhere.status(), StatusCode::NOT_FOUND);

    // A text channel goes away with its history, and everyone is told.
    let gone = s.http.delete(format!("{}/channels/{tid}", s.base)).bearer_auth(&a.access_token).sign(&s, &a.access_token).send().await.unwrap();
    assert_eq!(gone.status(), StatusCode::NO_CONTENT);
    for ws in [&mut wa, &mut wb] {
        let op = next_until(ws, "ChannelDelete", |o| matches!(o, Op::ChannelDelete(_))).await;
        let Op::ChannelDelete(cd) = op else { unreachable!() };
        assert_eq!((cd.channel_id, cd.space_id), (tid, space.id as u64));
    }
    let h = s.http.get(format!("{}/channels/{tid}/messages", s.base)).bearer_auth(&a.access_token).sign(&s, &a.access_token).send().await.unwrap();
    assert_eq!(h.status(), StatusCode::NOT_FOUND);
    let post = s.post(&format!("/channels/{tid}/messages"), Some(&a.access_token), json!({"content": "hi"})).await;
    assert_eq!(post.status(), StatusCode::NOT_FOUND);

    // Deleting a voice channel ends the call in it.
    wb.send(Ws::Binary(encode(0, Op::VoiceJoin(v1::VoiceJoin { channel_id: vid })).into())).await.unwrap();
    next_until(&mut wb, "VoiceJoined", |o| matches!(o, Op::VoiceJoined(_))).await;
    let gone = s.http.delete(format!("{}/channels/{vid}", s.base)).bearer_auth(&a.access_token).sign(&s, &a.access_token).send().await.unwrap();
    assert_eq!(gone.status(), StatusCode::NO_CONTENT);
    for ws in [&mut wa, &mut wb] {
        next_until(ws, "voice ChannelDelete", |o| matches!(o, Op::ChannelDelete(c) if c.channel_id == vid)).await;
    }
    // Bob is out of the call and can't join a channel that no longer exists.
    wb.send(Ws::Binary(encode(0, Op::VoiceJoin(v1::VoiceJoin { channel_id: vid })).into())).await.unwrap();
    let op = next_until(&mut wb, "error", |o| matches!(o, Op::Error(_))).await;
    assert!(matches!(op, Op::Error(ref e) if e.code == v1::ErrorCode::NotFound as i32));

    // The space keeps the rest.
    let left: Vec<SpaceOut> = s.http.get(format!("{}/spaces", s.base)).bearer_auth(&a.access_token).sign(&s, &a.access_token).send().await.unwrap().json().await.unwrap();
    let names: Vec<&str> = left[0].channels.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["general"]);
    assert_eq!(left[0].channels[0].id, general);
}

#[tokio::test]
async fn rename_space_and_channel_broadcasts_to_members() {
    let s = start().await;
    let a = s.register("alice").await;
    let b = s.register("bob").await;
    let space: SpaceOut = s.post("/spaces", Some(&a.access_token), json!({"name": "Before"})).await.json().await.unwrap();
    let code: Value = s.post(&format!("/spaces/{}/invites", space.id), Some(&a.access_token), json!({})).await.json().await.unwrap();
    s.post(&format!("/invites/{}", code["code"].as_str().unwrap()), Some(&b.access_token), json!({})).await;
    let general = space.channels[0].id;
    let voice: Value =
        s.post(&format!("/spaces/{}/channels", space.id), Some(&a.access_token), json!({"name": "Lounge", "kind": "voice"})).await.json().await.unwrap();
    let vid: u64 = voice["id"].as_str().unwrap().parse().unwrap();

    let (mut wa, _) = connect(&s, &a.access_token).await;
    let (mut wb, _) = connect(&s, &b.access_token).await;

    // Renaming is owner-only, and only for things that exist.
    let denied = s.http.patch(format!("{}/spaces/{}", s.base, space.id)).bearer_auth(&b.access_token).sign(&s, &b.access_token).json(&json!({"name": "Mine"})).send().await.unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let denied = s.http.patch(format!("{}/channels/{general}", s.base)).bearer_auth(&b.access_token).sign(&s, &b.access_token).json(&json!({"name": "mine"})).send().await.unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let nowhere = s.http.patch(format!("{}/channels/999999999", s.base)).bearer_auth(&a.access_token).sign(&s, &a.access_token).json(&json!({"name": "x"})).send().await.unwrap();
    assert_eq!(nowhere.status(), StatusCode::NOT_FOUND);
    let empty = s.http.patch(format!("{}/spaces/{}", s.base, space.id)).bearer_auth(&a.access_token).sign(&s, &a.access_token).json(&json!({"name": "   "})).send().await.unwrap();
    assert_eq!(empty.status(), StatusCode::BAD_REQUEST);

    // The space rename comes back and is pushed to every member.
    let renamed: SpaceOut = s.http.patch(format!("{}/spaces/{}", s.base, space.id)).bearer_auth(&a.access_token).sign(&s, &a.access_token).json(&json!({"name": "After"})).send().await.unwrap().json().await.unwrap();
    assert_eq!(renamed.name, "After");
    for ws in [&mut wa, &mut wb] {
        let op = next_until(ws, "SpaceUpdate", |o| matches!(o, Op::SpaceUpdate(_))).await;
        let Op::SpaceUpdate(su) = op else { unreachable!() };
        assert_eq!((su.space_id, su.name.as_str()), (space.id as u64, "After"));
    }

    // A channel keeps its id, kind and position; space runs are normalized like creation.
    let ch: Value = s.http.patch(format!("{}/channels/{vid}", s.base)).bearer_auth(&a.access_token).sign(&s, &a.access_token).json(&json!({"name": "Late Night"})).send().await.unwrap().json().await.unwrap();
    assert_eq!(ch["name"], "late-night");
    assert_eq!(ch["kind"], "voice");
    assert_eq!(ch["id"].as_str().unwrap().parse::<u64>().unwrap(), vid);
    for ws in [&mut wa, &mut wb] {
        let op = next_until(ws, "ChannelUpdate", |o| matches!(o, Op::ChannelUpdate(_))).await;
        let Op::ChannelUpdate(cu) = op else { unreachable!() };
        assert_eq!((cu.channel_id, cu.space_id, cu.name.as_str()), (vid, space.id as u64, "late-night"));
        assert_eq!(cu.category, None, "a rename doesn't move the channel");
    }

    // Moving it keeps the name and pushes the new category to both members.
    let moved: Value = s
        .http
        .patch(format!("{}/channels/{vid}", s.base))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .json(&json!({"category": "Hangout"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!((moved["name"].as_str(), moved["category"].as_str()), (Some("late-night"), Some("Hangout")));
    for ws in [&mut wa, &mut wb] {
        let op = next_until(ws, "ChannelUpdate", |o| matches!(o, Op::ChannelUpdate(_))).await;
        let Op::ChannelUpdate(cu) = op else { unreachable!() };
        assert_eq!((cu.channel_id, cu.name.as_str(), cu.category.as_deref()), (vid, "late-night", Some("Hangout")));
    }

    // Both listings carry the new names.
    let all: Vec<SpaceOut> = s.http.get(format!("{}/spaces", s.base)).bearer_auth(&b.access_token).sign(&s, &b.access_token).send().await.unwrap().json().await.unwrap();
    assert_eq!(all[0].name, "After");
    assert!(all[0].channels.iter().any(|c| c.id == vid as i64 && c.name == "late-night"), "{:?}", all[0].channels.iter().map(|c| &c.name).collect::<Vec<_>>());
}

#[tokio::test]
async fn friends_are_symmetric_and_show_presence() {
    async fn friends_of(s: &Srv, tok: &str) -> Vec<Value> {
        s.http.get(format!("{}/friends", s.base)).bearer_auth(tok).sign(&s, tok).send().await.unwrap().json().await.unwrap()
    }

    let s = start().await;
    let a = s.register("alice").await;
    let b = s.register("bob").await;

    // Add by username: the response carries the id the client removes with.
    let added: Value =
        s.post(&format!("/friends/{}", s.u("alice")), Some(&b.access_token), json!({})).await.json().await.unwrap();
    assert_eq!(added["username"], s.u("alice"));
    assert_eq!(added["online"], false, "no gateway socket yet: {added}");
    let alice_id = added["id"].as_str().unwrap().to_string();

    // Unknown names, yourself, and duplicates are refused.
    assert_eq!(s.post("/friends/nobody", Some(&b.access_token), json!({})).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        s.post(&format!("/friends/{}", s.u("bob")), Some(&b.access_token), json!({})).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        s.post(&format!("/friends/{}", s.u("alice")), Some(&b.access_token), json!({})).await.status(),
        StatusCode::CONFLICT
    );

    // Friendship is symmetric, and presence follows Alice's live socket.
    let mine = friends_of(&s, &a.access_token).await;
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0]["online"], false);
    let (wa, _) = connect(&s, &a.access_token).await;
    let theirs = friends_of(&s, &b.access_token).await;
    assert_eq!(theirs.len(), 1);
    assert_eq!(theirs[0]["online"], true, "alice has a live socket: {theirs:?}");
    drop(wa);
    // The disconnect unregisters from another task, so give it a moment to land.
    let mut online = true;
    for _ in 0..100 {
        online = friends_of(&s, &b.access_token).await[0]["online"].as_bool().unwrap();
        if !online {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!online, "presence clears when the socket goes away");

    // A REST heartbeat can carry the Roblox place id; friends get it for a join link.
    let hb = s
        .post(
            "/presence",
            Some(&a.access_token),
            json!({"activity": "Playing Test Place", "place_id": "42"}),
        )
        .await;
    assert_eq!(hb.status(), StatusCode::NO_CONTENT);
    let listed = friends_of(&s, &b.access_token).await;
    assert_eq!(listed[0]["place_id"], "42");
    assert_eq!(listed[0]["activity"], "Playing Test Place");

    // Removing drops both directions.
    let del = s.http.delete(format!("{}/friends/{alice_id}", s.base)).bearer_auth(&b.access_token).sign(&s, &b.access_token).send().await.unwrap();
    assert_eq!(del.status(), StatusCode::NO_CONTENT);
    assert!(friends_of(&s, &b.access_token).await.is_empty());
    assert!(friends_of(&s, &a.access_token).await.is_empty(), "the other side is gone too");
}
#[tokio::test]
async fn dms_are_reused_closable_and_channels_carry_categories() {
    async fn spaces(s: &Srv, tok: &str) -> Vec<Value> {
        s.http.get(format!("{}/spaces", s.base)).bearer_auth(tok).sign(&s, tok).send().await.unwrap().json().await.unwrap()
    }

    let s = start().await;
    let a = s.register("alice").await;
    let b = s.register("bob").await;
    let c = s.register("carol").await;

    // Opening a DM twice reuses it, and each member sees the other as the peer.
    let first: Value =
        s.post("/dms", Some(&a.access_token), json!({"username": s.u("bob")})).await.json().await.unwrap();
    assert_eq!(first["kind"], "dm");
    assert_eq!(first["dm_peer"], s.u("bob"));
    assert_eq!(first["encrypted"], true, "a DM between people is sealed from creation");
    assert_eq!(first["channels"][0]["name"], "general");
    let dm_invite = s.post(&format!("/spaces/{}/invites", first["id"].as_str().unwrap()), Some(&a.access_token), json!({})).await;
    assert_eq!(dm_invite.status(), StatusCode::BAD_REQUEST, "a DM stays two-person");
    let again: Value =
        s.post("/dms", Some(&a.access_token), json!({"username": s.u("bob")})).await.json().await.unwrap();
    assert_eq!(first["id"], again["id"], "the same pair gets the same DM");
    let dm = spaces(&s, &b.access_token).await.into_iter().find(|sp| sp["kind"] == "dm").expect("bob has it too");
    assert_eq!(dm["dm_peer"], s.u("alice"), "the peer is per member, not stored");
    assert_eq!(
        s.post("/dms", Some(&a.access_token), json!({"username": s.u("alice")})).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(s.post("/dms", Some(&a.access_token), json!({"username": "nobody"})).await.status(), StatusCode::NOT_FOUND);

    // DMs use the ordinary channel routes for messages, carrying the same envelope an
    // encrypted space does (plaintext there is refused; the E2EE test below covers it).
    let ch = first["channels"][0]["id"].as_str().unwrap();
    let sealed = format!("yap1:{}", "A".repeat(240));
    let sent = s.post(&format!("/channels/{ch}/messages"), Some(&a.access_token), json!({"content": sealed})).await;
    assert_eq!(sent.status(), StatusCode::CREATED);

    // In a server the owner cannot leave, a member can, and leaving twice is a 404.
    let space: Value = s.post("/spaces", Some(&a.access_token), json!({"name": "keep"})).await.json().await.unwrap();
    let sid = space["id"].as_str().unwrap().to_string();
    assert_eq!(
        s.post(&format!("/spaces/{sid}/leave"), Some(&a.access_token), json!({})).await.status(),
        StatusCode::BAD_REQUEST
    );
    let code: Value =
        s.post(&format!("/spaces/{sid}/invites"), Some(&a.access_token), json!({})).await.json().await.unwrap();
    s.post(&format!("/invites/{}", code["code"].as_str().unwrap()), Some(&c.access_token), json!({})).await;
    assert_eq!(
        s.post(&format!("/spaces/{sid}/leave"), Some(&c.access_token), json!({})).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        s.post(&format!("/spaces/{sid}/leave"), Some(&c.access_token), json!({})).await.status(),
        StatusCode::NOT_FOUND
    );
    assert!(spaces(&s, &c.access_token).await.iter().all(|sp| sp["id"] != json!(sid)));
    assert!(spaces(&s, &a.access_token).await.iter().any(|sp| sp["id"] == json!(sid)), "owner stays");

    // A DM can be closed from either side, and closing it drops it for that member only.
    assert_eq!(
        s.post(&format!("/spaces/{}/leave", first["id"].as_str().unwrap()), Some(&b.access_token), json!({}))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert!(spaces(&s, &b.access_token).await.iter().all(|sp| sp["kind"] != "dm"));
    assert!(spaces(&s, &a.access_token).await.iter().any(|sp| sp["kind"] == "dm"));

    // Categories are stored on the channel and come back with the space.
    let created: Value = s
        .post(
            &format!("/spaces/{sid}/channels"),
            Some(&a.access_token),
            json!({"name": "Vibes", "kind": "voice", "category": "Hangout"}),
        )
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(created["name"], "vibes");
    assert_eq!(created["category"], "Hangout");
    let mine = spaces(&s, &a.access_token).await;
    let shown = &mine.iter().find(|sp| sp["id"] == json!(sid)).unwrap()["channels"];
    assert!(shown.as_array().unwrap().iter().any(|c| c["category"] == "Hangout" && c["kind"] == "voice"));
    assert_eq!(
        s.post(
            &format!("/spaces/{sid}/channels"),
            Some(&a.access_token),
            json!({"name": "long", "category": "x".repeat(25)}),
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );

    // Moving a channel changes only its sidebar label; its id and kind stay. An empty category
    // moves it back out of every group.
    let channel = created["id"].as_str().unwrap();
    let r = s
        .http
        .patch(format!("{}/channels/{channel}", s.base))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .json(&json!({"category": "Elsewhere"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let moved: Value = r.json().await.unwrap();
    assert_eq!(moved["category"], "Elsewhere");
    assert_eq!(moved["kind"], "voice");
    let mine = spaces(&s, &a.access_token).await;
    let shown = &mine.iter().find(|sp| sp["id"] == json!(sid)).unwrap()["channels"];
    assert!(shown.as_array().unwrap().iter().any(|c| c["id"] == json!(channel) && c["category"] == "Elsewhere"));

    let r = s
        .http
        .patch(format!("{}/channels/{channel}", s.base))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .json(&json!({"category": ""}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.json::<Value>().await.unwrap()["category"], "");
    assert_eq!(
        s.http
            .patch(format!("{}/channels/{channel}", s.base))
            .bearer_auth(&a.access_token).sign(&s, &a.access_token)
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn categories_reorder_by_drag() {
    async fn spaces(s: &Srv, tok: &str) -> Vec<Value> {
        s.http.get(format!("{}/spaces", s.base)).bearer_auth(tok).sign(&s, tok).send().await.unwrap().json().await.unwrap()
    }
    async fn move_to(s: &Srv, tok: &str, sid: &str, name: &str, before: &str) -> StatusCode {
        s.http
            .patch(format!("{}/spaces/{sid}/categories", s.base))
            .bearer_auth(tok).sign(&s, tok)
            .json(&json!({ "name": name, "before": before }))
            .send()
            .await
            .unwrap()
            .status()
    }

    let s = start().await;
    let a = s.register("alice").await;
    let space: Value = s.post("/spaces", Some(&a.access_token), json!({"name": "Sidebar"})).await.json().await.unwrap();
    let sid = space["id"].as_str().unwrap().to_string();
    for name in ["Alpha", "Beta", "Gamma"] {
        let r = s.post(&format!("/spaces/{sid}/categories"), Some(&a.access_token), json!({"name": name})).await;
        assert_eq!(r.status(), StatusCode::CREATED);
    }
    let order = |list: &[Value]| -> Vec<String> {
        let sp = list.iter().find(|sp| sp["id"] == json!(sid)).unwrap();
        sp["categories"].as_array().unwrap().iter().map(|c| c.as_str().unwrap().to_string()).collect()
    };
    assert_eq!(order(&spaces(&s, &a.access_token).await), ["Alpha", "Beta", "Gamma"]);

    // Dropping Gamma on Alpha puts it before Alpha; an empty `before` moves it to the end.
    assert_eq!(move_to(&s, &a.access_token, &sid, "Gamma", "Alpha").await, StatusCode::NO_CONTENT);
    assert_eq!(order(&spaces(&s, &a.access_token).await), ["Gamma", "Alpha", "Beta"]);
    assert_eq!(move_to(&s, &a.access_token, &sid, "Alpha", "").await, StatusCode::NO_CONTENT);
    assert_eq!(order(&spaces(&s, &a.access_token).await), ["Gamma", "Beta", "Alpha"]);

    // Unknown targets and unknown categories are 404; a non-member cannot touch the sidebar.
    assert_eq!(move_to(&s, &a.access_token, &sid, "Beta", "nope").await, StatusCode::NOT_FOUND);
    assert_eq!(move_to(&s, &a.access_token, &sid, "Nobody", "Alpha").await, StatusCode::NOT_FOUND);
    let b = s.register("bob").await;
    assert_eq!(move_to(&s, &b.access_token, &sid, "Beta", "Gamma").await, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn category_delete_ungroups_its_channels() {
    let s = start().await;
    let a = s.register("alice").await;
    let space: Value = s.post("/spaces", Some(&a.access_token), json!({"name": "Sidebar"})).await.json().await.unwrap();
    let sid = space["id"].as_str().unwrap().to_string();
    for name in ["Keep", "Doomed"] {
        let r = s.post(&format!("/spaces/{sid}/categories"), Some(&a.access_token), json!({"name": name})).await;
        assert_eq!(r.status(), StatusCode::CREATED);
    }
    let ch: Value = s
        .post(&format!("/spaces/{sid}/channels"), Some(&a.access_token), json!({"name": "talk", "category": "Doomed"}))
        .await
        .json()
        .await
        .unwrap();
    let cid = ch["id"].as_str().unwrap().to_string();

    let delete = |tok: &str, name: &str| {
        s.http
            .delete(format!("{}/spaces/{sid}/categories", s.base))
            .bearer_auth(tok).sign(&s, tok)
            .json(&json!({ "name": name }))
            .send()
    };
    let r = delete(&a.access_token, "Doomed").await.unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);

    // The label and its order are gone, but the channel (and its messages) stayed, ungrouped.
    let list: Value = s.http.get(format!("{}/spaces", s.base)).bearer_auth(&a.access_token).sign(&s, &a.access_token).send().await.unwrap().json().await.unwrap();
    let sp = list.as_array().unwrap().iter().find(|sp| sp["id"] == json!(sid)).unwrap();
    assert_eq!(sp["categories"], json!(["Keep"]));
    let channel = sp["channels"].as_array().unwrap().iter().find(|c| c["id"] == json!(cid)).unwrap();
    assert_eq!(channel["category"], json!(""));

    // A second delete is 404, as is any unknown label, and non-members cannot touch the sidebar.
    assert_eq!(delete(&a.access_token, "Doomed").await.unwrap().status(), StatusCode::NOT_FOUND);
    assert_eq!(delete(&a.access_token, "Nope").await.unwrap().status(), StatusCode::NOT_FOUND);
    let b = s.register("bob").await;
    assert_eq!(delete(&b.access_token, "Keep").await.unwrap().status(), StatusCode::NOT_FOUND);

    // A label typed on a channel is a real sidebar category: it shows up in the list and can be
    // deleted without a separate POST /categories first.
    let ch2: Value = s
        .post(&format!("/spaces/{sid}/channels"), Some(&a.access_token), json!({"name": "talk2", "category": "Typed"}))
        .await
        .json()
        .await
        .unwrap();
    let cid2 = ch2["id"].as_str().unwrap().to_string();
    let list: Value = s.http.get(format!("{}/spaces", s.base)).bearer_auth(&a.access_token).sign(&s, &a.access_token).send().await.unwrap().json().await.unwrap();
    let sp = list.as_array().unwrap().iter().find(|sp| sp["id"] == json!(sid)).unwrap();
    assert!(sp["categories"].as_array().unwrap().iter().any(|c| c == "Typed"));
    assert_eq!(delete(&a.access_token, "Typed").await.unwrap().status(), StatusCode::NO_CONTENT);
    let list: Value = s.http.get(format!("{}/spaces", s.base)).bearer_auth(&a.access_token).sign(&s, &a.access_token).send().await.unwrap().json().await.unwrap();
    let sp = list.as_array().unwrap().iter().find(|sp| sp["id"] == json!(sid)).unwrap();
    let channel = sp["channels"].as_array().unwrap().iter().find(|c| c["id"] == json!(cid2)).unwrap();
    assert_eq!(channel["category"], json!(""));
}

#[tokio::test]
async fn space_profile_description_icon_and_banner() {
    let s = start().await;
    let a = s.register("alice").await;
    let b = s.register("bob").await;
    let space: Value = s.post("/spaces", Some(&a.access_token), json!({"name": "Profile"})).await.json().await.unwrap();
    let sid = space["id"].as_str().unwrap().to_string();

    let patch = |body: Value| {
        let mut r = s.http.patch(format!("{}/spaces/{sid}", s.base)).bearer_auth(&a.access_token);
        if let Some(key) = s.key_of(&a.access_token) {
            r = r.header("x-yap-proof", yap_server::auth::proof(&key, &a.access_token));
        }
        r.json(&body).send()
    };
    let r = patch(json!({"description": "  A place for maps.\nNo leaks.  "})).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.json::<Value>().await.unwrap()["description"], json!("A place for maps.\nNo leaks."));
    assert_eq!(patch(json!({})).await.unwrap().status(), StatusCode::BAD_REQUEST);
    assert_eq!(patch(json!({"description": "x".repeat(191)})).await.unwrap().status(), StatusCode::BAD_REQUEST);

    let put = |kind: &str, body: Vec<u8>| {
        let mut r = s
            .http
            .put(format!("{}/spaces/{sid}/{kind}", s.base))
            .bearer_auth(&a.access_token)
            .header("content-type", "image/png");
        if let Some(key) = s.key_of(&a.access_token) {
            r = r.header("x-yap-proof", yap_server::auth::proof(&key, &a.access_token));
        }
        r.body(body).send()
    };
    let r = put("icon", test_png(256, 256)).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let icon = r.json::<Value>().await.unwrap()["hash"].as_str().unwrap().to_owned();
    assert_eq!(icon.len(), 16);
    let r = put("banner", test_png(960, 320)).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let banner = r.json::<Value>().await.unwrap()["hash"].as_str().unwrap().to_owned();
    assert_eq!(put("icon", test_png(256, 200)).await.unwrap().status(), StatusCode::BAD_REQUEST);

    // Members see the pictures; outsiders cannot even learn the space exists.
    let r = s
        .http
        .get(format!("{}/spaces/{sid}/icon?v={icon}", s.base))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["content-type"], "image/png");
    assert!(r.headers()["cache-control"].to_str().unwrap().contains("immutable"));
    let r = s.http.get(format!("{}/spaces/{sid}/icon", s.base)).bearer_auth(&b.access_token).sign(&s, &b.access_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);

    let list: Value = s.http.get(format!("{}/spaces", s.base)).bearer_auth(&a.access_token).sign(&s, &a.access_token).send().await.unwrap().json().await.unwrap();
    let sp = list.as_array().unwrap().iter().find(|sp| sp["id"] == json!(sid)).unwrap();
    assert_eq!(sp["description"], json!("A place for maps.\nNo leaks."));
    assert_eq!(sp["icon"], json!(icon));
    assert_eq!(sp["banner"], json!(banner));

    let delete = |kind: &str| {
        let mut r = s.http.delete(format!("{}/spaces/{sid}/{kind}", s.base)).bearer_auth(&a.access_token);
        if let Some(key) = s.key_of(&a.access_token) {
            r = r.header("x-yap-proof", yap_server::auth::proof(&key, &a.access_token));
        }
        r.send()
    };
    assert_eq!(delete("icon").await.unwrap().status(), StatusCode::NO_CONTENT);
    let r = s.http.get(format!("{}/spaces/{sid}/icon", s.base)).bearer_auth(&a.access_token).sign(&s, &a.access_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    let list: Value = s.http.get(format!("{}/spaces", s.base)).bearer_auth(&a.access_token).sign(&s, &a.access_token).send().await.unwrap().json().await.unwrap();
    let sp = list.as_array().unwrap().iter().find(|sp| sp["id"] == json!(sid)).unwrap();
    assert_eq!(sp["icon"], json!(""));
}

#[tokio::test]
async fn encrypted_spaces_publish_keys_and_carry_sealed_bodies() {
    let s = start().await;
    let a = s.register("alice").await;
    let b = s.register("bob").await;
    let c = s.register("carol").await;
    let ka = "A".repeat(43); // 32 zero bytes
    let kb = "A".repeat(42) + "Q"; // canonical base64url, one bit different
    let key = |k: &str| json!({ "public_key": k });

    // The flag is chosen at creation and shows up in REST and in Ready.
    let space: SpaceOut =
        s.post("/spaces", Some(&a.access_token), json!({"name": "Sealed", "encrypted": true})).await.json().await.unwrap();
    assert!(space.encrypted);
    let open: SpaceOut = s.post("/spaces", Some(&a.access_token), json!({"name": "Open"})).await.json().await.unwrap();
    assert!(!open.encrypted, "spaces are plaintext unless asked");
    let code: Value =
        s.post(&format!("/spaces/{}/invites", space.id), Some(&a.access_token), json!({})).await.json().await.unwrap();
    s.post(&format!("/invites/{}", code["code"].as_str().unwrap()), Some(&b.access_token), json!({})).await;

    let (mut wa, ra) = connect(&s, &a.access_token).await;
    let (mut wb, rb) = connect(&s, &b.access_token).await;
    assert!(ra.spaces.iter().find(|sp| sp.id == space.id as u64).unwrap().encrypted, "Ready carries the flag");
    assert!(rb.spaces.iter().any(|sp| sp.id == space.id as u64 && sp.encrypted));

    // Keys are validated, members see each other's, and unset keys come back empty.
    let put_key = |tok: &str, k: &str| s.http.put(format!("{}/keys", s.base)).bearer_auth(tok).sign(&s, tok).json(&key(k)).send();
    assert_eq!(put_key(&a.access_token, "tooshort").await.unwrap().status(), StatusCode::BAD_REQUEST);
    assert_eq!(put_key(&a.access_token, &ka).await.unwrap().status(), StatusCode::NO_CONTENT);
    let before: Vec<Value> = s
        .http
        .get(format!("{}/spaces/{}/keys", s.base, space.id))
        .bearer_auth(&b.access_token).sign(&s, &b.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(before.iter().any(|m| m["user_id"] == json!(a.user_id.to_string()) && m["public_key"] == json!(ka)));
    assert!(before.iter().any(|m| m["user_id"] == json!(b.user_id.to_string()) && m["public_key"] == json!("")));
    assert_eq!(put_key(&b.access_token, &kb).await.unwrap().status(), StatusCode::NO_CONTENT);
    let r = s.http.get(format!("{}/spaces/{}/keys", s.base, space.id)).bearer_auth(&c.access_token).sign(&s, &c.access_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND, "only members can read the key list");

    // Plaintext is refused in an encrypted space, sealed bodies are relayed byte for byte.
    let general = space.channels[0].id as u64;
    for plain in ["hello", "yap1: too short to be an envelope but long enough"] {
        let send = Op::SendMessage(v1::SendMessage { channel_id: general, nonce: "p".into(), content: plain.into(), attachment_id: 0 });
        wa.send(Ws::Binary(encode(0, send).into())).await.unwrap();
        let (_, op) = next(&mut wa).await;
        assert!(matches!(op, Op::Error(ref e) if e.code == v1::ErrorCode::Invalid as i32), "{op:?}");
    }
    let sealed = format!("yap1:{}", "A".repeat(240)); // long enough to be a real envelope
    let send = Op::SendMessage(v1::SendMessage { channel_id: general, nonce: "e1".into(), content: sealed.clone(), attachment_id: 0 });
    wa.send(Ws::Binary(encode(0, send).into())).await.unwrap();
    let (_, op) = next(&mut wa).await;
    assert!(matches!(op, Op::MessageCreate(ref mc) if mc.nonce == "e1"), "{op:?}");
    let (_, op) = next(&mut wb).await;
    let Op::MessageCreate(mc) = op else { panic!("{op:?}") };
    assert_eq!(mc.message.unwrap().content, sealed, "the server does not touch the envelope");

    // The same rules hold on the REST send path the Roblox overlay uses.
    let url = format!("{}/channels/{general}/messages", s.base);
    let r = s.http.post(&url).bearer_auth(&a.access_token).sign(&s, &a.access_token).json(&json!({"content": "plain"})).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let r = s.http.post(&url).bearer_auth(&a.access_token).sign(&s, &a.access_token).json(&json!({"content": sealed})).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let big = format!("yap1:{}", "A".repeat(20_000));
    let r = s.http.post(&url).bearer_auth(&a.access_token).sign(&s, &a.access_token).json(&json!({"content": big})).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST, "sealed bodies have their own 16 KiB cap");
    let history: Vec<MessageOut> = s
        .http
        .get(format!("{}/channels/{general}/messages", s.base))
        .bearer_auth(&b.access_token).sign(&s, &b.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(history.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(), [sealed.as_str(), sealed.as_str()]);

    // A plaintext space still takes plaintext.
    let r = s.post(&format!("/channels/{}/messages", open.channels[0].id), Some(&a.access_token), json!({"content": "hi"})).await;
    assert_eq!(r.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn new_direct_messages_are_end_to_end_encrypted() {
    let s = start().await;
    let a = s.register("alice").await;
    let b = s.register("bob").await;

    // A DM between people is sealed from creation, and both sides see it in /spaces.
    let dm: SpaceOut =
        s.post("/dms", Some(&a.access_token), json!({"username": s.u("bob")})).await.json().await.unwrap();
    assert!(dm.encrypted, "a DM between people is sealed from the first message");
    let bob_spaces: Vec<SpaceOut> = s
        .http
        .get(format!("{}/spaces", s.base))
        .bearer_auth(&b.access_token).sign(&s, &b.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(bob_spaces.iter().find(|sp| sp.id == dm.id).unwrap().encrypted);

    // Both publish a key, and the member list marks people rather than bots.
    let keys_url = format!("{}/keys", s.base);
    let ka = "A".repeat(43); // 32 zero bytes
    let kb = "B".repeat(42) + "A"; // canonical base64url, a different key
    for (tok, k) in [(&a.access_token, &ka), (&b.access_token, &kb)] {
        let r = s.http.put(&keys_url).bearer_auth(tok).sign(&s, tok).json(&json!({"public_key": k})).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::NO_CONTENT);
    }
    let keys: Vec<Value> = s
        .http
        .get(format!("{}/spaces/{}/keys", s.base, dm.id))
        .bearer_auth(&b.access_token).sign(&s, &b.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(keys.len(), 2);
    assert!(keys.iter().all(|m| m["bot"] == json!(false) && m["public_key"] != json!("")));

    // Plaintext never lands in the DM: refused on the gateway and over REST.
    let ch = dm.channels[0].id as u64;
    let (mut wa, _) = connect(&s, &a.access_token).await;
    let send = Op::SendMessage(v1::SendMessage { channel_id: ch, nonce: "p".into(), content: "hi bob".into(), attachment_id: 0 });
    wa.send(Ws::Binary(encode(0, send).into())).await.unwrap();
    let (_, op) = next(&mut wa).await;
    assert!(matches!(op, Op::Error(ref e) if e.code == v1::ErrorCode::Invalid as i32), "{op:?}");

    let url = format!("{}/channels/{ch}/messages", s.base);
    let r = s.http.post(&url).bearer_auth(&a.access_token).sign(&s, &a.access_token).json(&json!({"content": "hi bob"})).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let sealed = format!("yap1:{}", "A".repeat(240));
    let r = s.http.post(&url).bearer_auth(&a.access_token).sign(&s, &a.access_token).json(&json!({"content": sealed})).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let history: Vec<Value> = s
        .http
        .get(&url)
        .bearer_auth(&b.access_token).sign(&s, &b.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(history[0]["content"], json!(sealed), "the peer gets the envelope untouched");

    // A bot has no key it could ever open a DM with, so that DM stays plaintext and works.
    s.post("/bots", Some(&a.access_token), json!({"username": s.u("helper")})).await;
    let bot_dm: SpaceOut = s
        .post("/dms", Some(&a.access_token), json!({"username": s.u("helper")}))
        .await
        .json()
        .await
        .unwrap();
    assert!(!bot_dm.encrypted, "a bot could never open a sealed DM");
    let r = s
        .post(
            &format!("/channels/{}/messages", bot_dm.channels[0].id),
            Some(&a.access_token),
            json!({"content": "ping"}),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);
}
async fn put_overwrite_req(
    s: &Srv,
    tok: &str,
    sid: &str,
    scope: &str,
    scope_id: &str,
    kind: &str,
    target: &str,
    allow: i64,
    deny: i64,
) -> reqwest::Response {
    s.http
        .put(format!("{}/spaces/{sid}/overwrites", s.base))
        .bearer_auth(tok).sign(&s, tok)
        .json(&json!({
            "scope": scope, "scope_id": scope_id, "target_kind": kind,
            "target_id": target, "allow": allow, "deny": deny,
        }))
        .send()
        .await
        .unwrap()
}

async fn spaces_of(s: &Srv, tok: &str) -> Vec<Value> {
    s.http.get(format!("{}/spaces", s.base)).bearer_auth(tok).sign(&s, tok).send().await.unwrap().json().await.unwrap()
}

#[tokio::test]
async fn roles_overwrites_and_permission_enforcement() {
    const VIEW: i64 = 1;
    const SEND: i64 = 2;
    const MANAGE_ROLES: i64 = 16;

    let s = start().await;
    let a = s.register("alice").await;
    let b = s.register("bob").await;
    let c = s.register("carol").await;

    let space: Value = s.post("/spaces", Some(&a.access_token), json!({"name": "guild"})).await.json().await.unwrap();
    let sid = space["id"].as_str().unwrap().to_string();
    let code: Value =
        s.post(&format!("/spaces/{sid}/invites"), Some(&a.access_token), json!({})).await.json().await.unwrap();
    let joined =
        s.post(&format!("/invites/{}", code["code"].as_str().unwrap()), Some(&b.access_token), json!({})).await;
    assert_eq!(joined.status(), StatusCode::OK);

    let roles_url = format!("{}/spaces/{sid}/roles", s.base);
    // Non-members cannot see the role list.
    let outsider = s.http.get(&roles_url).bearer_auth(&c.access_token).sign(&s, &c.access_token).send().await.unwrap();
    assert_eq!(outsider.status(), StatusCode::NOT_FOUND);

    // A fresh space has exactly @everyone with the default bits.
    let roles: Vec<Value> = s.http.get(&roles_url).bearer_auth(&a.access_token).sign(&s, &a.access_token).send().await.unwrap().json().await.unwrap();
    assert_eq!(roles.len(), 1);
    assert_eq!(roles[0]["name"], "@everyone");
    assert_eq!(roles[0]["permissions"], 199);
    assert_eq!(roles[0]["everyone"], true);
    let everyone_id = roles[0]["id"].as_str().unwrap().to_string();

    // Members cannot manage roles; the owner can.
    let denied = s
        .http
        .post(&roles_url)
        .bearer_auth(&b.access_token).sign(&s, &b.access_token)
        .json(&json!({"name": "mods", "permissions": VIEW | SEND}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let role: Value = s
        .http
        .post(&roles_url)
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .json(&json!({"name": "mods", "color": 0x33ccff, "permissions": VIEW | SEND}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rid = role["id"].as_str().unwrap().to_string();
    assert_eq!(role["everyone"], false);
    assert_eq!(role["permissions"], VIEW | SEND);

    // Assign it to bob; a role id from outside this space is rejected.
    let member_roles = format!("{}/spaces/{sid}/members/{}/roles", s.base, b.user_id);
    let assigned = s
        .http
        .put(&member_roles)
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .json(&json!({"role_ids": [rid.clone()]}))
        .send()
        .await
        .unwrap();
    assert_eq!(assigned.status(), StatusCode::NO_CONTENT);
    let members: Vec<Value> = s
        .http
        .get(format!("{}/spaces/{sid}/members", s.base))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob = members.iter().find(|m| m["username"] == json!(s.u("bob"))).unwrap();
    assert_eq!(bob["role_ids"], json!([rid.clone()]));
    let bad_role = s
        .http
        .put(&member_roles)
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .json(&json!({"role_ids": ["1"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_role.status(), StatusCode::BAD_REQUEST);

    // Bob cannot manage roles (his role has no MANAGE_ROLES), but can read the list.
    assert!(s.http.get(&roles_url).bearer_auth(&b.access_token).sign(&s, &b.access_token).send().await.unwrap().status().is_success());
    let cannot = s
        .http
        .post(&roles_url)
        .bearer_auth(&b.access_token).sign(&s, &b.access_token)
        .json(&json!({"name": "theirs", "permissions": 1}))
        .send()
        .await
        .unwrap();
    assert_eq!(cannot.status(), StatusCode::FORBIDDEN);

    // A channel under a category, visible to bob until the category denies VIEW for his role.
    let private: Value = s
        .post(&format!("/spaces/{sid}/channels"), Some(&a.access_token), json!({"name": "mods", "category": "Private"}))
        .await
        .json()
        .await
        .unwrap();
    let private_id = private["id"].as_str().unwrap().to_string();

    let r = put_overwrite_req(&s, &a.access_token, &sid, "category", "Private", "role", &rid, 0, VIEW).await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let bob_spaces = spaces_of(&s, &b.access_token).await;
    let bob_guild = bob_spaces.iter().find(|x| x["id"] == json!(sid)).unwrap();
    assert!(
        bob_guild["channels"].as_array().unwrap().iter().all(|ch| ch["id"] != json!(private_id)),
        "category deny hides the channel: {bob_guild}"
    );
    assert_eq!(
        s.http
            .get(format!("{}/channels/{private_id}/messages", s.base))
            .bearer_auth(&b.access_token).sign(&s, &b.access_token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        s.post(&format!("/channels/{private_id}/messages"), Some(&b.access_token), json!({"content": "let me in"})).await.status(),
        StatusCode::NOT_FOUND
    );
    // The owner sees it regardless of overwrites.
    let owner_spaces = spaces_of(&s, &a.access_token).await;
    let owner_guild = owner_spaces.iter().find(|x| x["id"] == json!(sid)).unwrap();
    assert!(owner_guild["channels"].as_array().unwrap().iter().any(|ch| ch["id"] == json!(private_id)));

    // A channel overwrite is applied after the category: allow VIEW again.
    let r = put_overwrite_req(&s, &a.access_token, &sid, "channel", &private_id, "role", &rid, VIEW, 0).await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let bob_spaces = spaces_of(&s, &b.access_token).await;
    let bob_guild = bob_spaces.iter().find(|x| x["id"] == json!(sid)).unwrap();
    assert!(bob_guild["channels"].as_array().unwrap().iter().any(|ch| ch["id"] == json!(private_id)));
    assert_eq!(
        s.post(&format!("/channels/{private_id}/messages"), Some(&b.access_token), json!({"content": "in"})).await.status(),
        StatusCode::CREATED
    );

    // Deny SEND for the role; bob can read but not post. A member overwrite outranks the role.
    let r = put_overwrite_req(&s, &a.access_token, &sid, "channel", &private_id, "role", &rid, VIEW, SEND).await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        s.post(&format!("/channels/{private_id}/messages"), Some(&b.access_token), json!({"content": "nope"})).await.status(),
        StatusCode::NOT_FOUND
    );
    let bob_target = b.user_id.to_string();
    let r = put_overwrite_req(&s, &a.access_token, &sid, "channel", &private_id, "member", &bob_target, SEND, 0).await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        s.post(&format!("/channels/{private_id}/messages"), Some(&b.access_token), json!({"content": "member wins"})).await.status(),
        StatusCode::CREATED
    );

    // Overwrites require MANAGE_ROLES.
    let no = s
        .http
        .put(format!("{}/spaces/{sid}/overwrites", s.base))
        .bearer_auth(&b.access_token).sign(&s, &b.access_token)
        .json(&json!({"scope": "channel", "scope_id": private_id, "target_kind": "role", "target_id": everyone_id, "allow": 0, "deny": VIEW}))
        .send()
        .await
        .unwrap();
    assert_eq!(no.status(), StatusCode::FORBIDDEN);

    // Deleting bob's role drops the category deny with it; his member overwrite still applies.
    assert_eq!(
        s.http.delete(format!("{}/roles/{rid}", s.base)).bearer_auth(&a.access_token).sign(&s, &a.access_token).send().await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    let bob_spaces = spaces_of(&s, &b.access_token).await;
    let bob_guild = bob_spaces.iter().find(|x| x["id"] == json!(sid)).unwrap();
    assert!(bob_guild["channels"].as_array().unwrap().iter().any(|ch| ch["id"] == json!(private_id)));
    assert_eq!(
        s.post(&format!("/channels/{private_id}/messages"), Some(&b.access_token), json!({"content": "still here"})).await.status(),
        StatusCode::CREATED
    );
    assert_eq!(
        s.http.delete(format!("{}/roles/{everyone_id}", s.base)).bearer_auth(&a.access_token).sign(&s, &a.access_token).send().await.unwrap().status(),
        StatusCode::BAD_REQUEST,
        "@everyone cannot be deleted"
    );

    // @everyone bits gate everyone without a role; the owner still sees everything.
    let everyone: Value = s
        .http
        .patch(format!("{}/roles/{everyone_id}", s.base))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .json(&json!({"permissions": 199 & !VIEW}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(everyone["permissions"], 199 & !VIEW);
    let bob_spaces = spaces_of(&s, &b.access_token).await;
    let bob_guild = bob_spaces.iter().find(|x| x["id"] == json!(sid)).unwrap();
    assert!(bob_guild["channels"].as_array().unwrap().is_empty(), "no VIEW, no channels: {bob_guild}");
    let owner_spaces = spaces_of(&s, &a.access_token).await;
    let owner_guild = owner_spaces.iter().find(|x| x["id"] == json!(sid)).unwrap();
    assert!(!owner_guild["channels"].as_array().unwrap().is_empty());

    // Grant MANAGE_ROLES to bob through a new role; the role list becomes manageable for him.
    let admin: Value = s
        .http
        .post(&roles_url)
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .json(&json!({"name": "admin", "permissions": MANAGE_ROLES | VIEW}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let admin_id = admin["id"].as_str().unwrap().to_string();
    assert_eq!(
        s.http
            .put(&member_roles)
            .bearer_auth(&a.access_token).sign(&s, &a.access_token)
            .json(&json!({"role_ids": [admin_id]}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        s.http
            .post(&roles_url)
            .bearer_auth(&b.access_token).sign(&s, &b.access_token)
            .json(&json!({"name": "by bob", "permissions": 1}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CREATED
    );
}

/// API keys: created once with a session, used for REST, counted, and dead the moment they are
/// revoked. The account panel depends on every one of those properties.
#[tokio::test]
async fn api_keys() {
    let s = start().await;
    let me = s.register("keys").await;
    let tok = me.access_token.as_str();
    let keys_url = format!("{}/api-keys", s.base);

    let r = s.http.get(&keys_url).bearer_auth(tok).sign(&s, tok).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.json::<Vec<Value>>().await.unwrap().len(), 0);

    let r = s.post("/api-keys", Some(tok), json!({"name": "laptop"})).await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let created: Value = r.json().await.unwrap();
    let key = created["key"].as_str().unwrap().to_string();
    assert!(key.starts_with("yap_") && key.len() == 47, "key: {key}");
    assert_eq!(created["prefix"], &key[..12]);

    // The key works where an access token works...
    let r = s.http.get(format!("{}/spaces", s.base)).bearer_auth(&key).sign(&s, &key).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // ...and the usage counter sees exactly that one request.
    let r = s.http.get(format!("{keys_url}/usage")).bearer_auth(tok).sign(&s, tok).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let usage: Value = r.json().await.unwrap();
    assert_eq!(usage["total"], 1);
    assert_eq!(usage["keys"][0]["requests"], 1);
    assert_eq!(usage["days"].as_array().unwrap().len(), 30);

    // A key is not a login: it cannot end sessions.
    let r = s.post("/auth/logout", Some(&key), json!({})).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // Revocation is immediate.
    let id = created["id"].as_str().unwrap().to_string();
    let r = s
        .http
        .delete(format!("{keys_url}/{id}"))
        .bearer_auth(tok).sign(&s, tok)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let r = s.http.get(format!("{}/spaces", s.base)).bearer_auth(&key).sign(&s, &key).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    // And a revoked key cannot be used to mint another one.
    let r = s.post("/api-keys", Some(&key), json!({"name": "nope"})).await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn bot_accounts() {
    let s = start().await;
    let owner = s.register("botowner").await;
    let tok = owner.access_token.as_str();

    // A person creates a bot and gets its token exactly once.
    let r = s.post("/bots", Some(tok), json!({"username": s.u("helper")})).await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let created: Value = r.json().await.unwrap();
    let bot_id = created["id"].as_str().unwrap().to_string();
    let bot_token = created["token"].as_str().unwrap().to_string();
    assert!(bot_token.starts_with("yapbot_"), "token: {bot_token}");
    assert_eq!(created["prefix"], &bot_token[..12]);

    // The bot's own token reaches REST...
    let r = s.http.get(format!("{}/spaces", s.base)).bearer_auth(&bot_token).sign(&s, &bot_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // ...but account-level actions belong to people.
    let r = s.post("/spaces", Some(&bot_token), json!({"name": "not mine"})).await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let r = s.post("/dms", Some(&bot_token), json!({"username": s.u("nobody")})).await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let r = s.http.get(format!("{}/api-keys", s.base)).bearer_auth(&bot_token).sign(&s, &bot_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let r = s.post("/auth/logout", Some(&bot_token), json!({})).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // A bot is not a login: the account has no password to present.
    let r = s
        .post("/auth/login", None, json!({"username": s.u("helper"), "password": "correct horse battery", "proof_key": fresh_key().1}))
        .await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    // It joins like anyone else, then answers in a channel.
    let r = s.post("/spaces", Some(tok), json!({"name": "bots"})).await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let space: SpaceOut = r.json().await.unwrap();
    let r = s.post(&format!("/spaces/{}/invites", space.id), Some(tok), json!({})).await;
    let invite: Value = r.json().await.unwrap();
    let code = invite["code"].as_str().unwrap().to_string();
    let r = s.post(&format!("/invites/{code}"), Some(&bot_token), json!({})).await;
    assert_eq!(r.status(), StatusCode::OK);

    let (mut bot_ws, ready) = connect(&s, &bot_token).await;
    let me = ready.user.as_ref().unwrap();
    assert_eq!(me.username, s.u("helper"));
    assert!(me.bot, "Ready must mark the account as a bot");

    let general = space.channels[0].id.clone();
    let r = s.post(&format!("/channels/{general}/messages"), Some(tok), json!({"content": "!ping"})).await;
    assert_eq!(r.status(), StatusCode::CREATED);

    let Op::MessageCreate(seen) = next_until(&mut bot_ws, "owner's message", |op| matches!(op, Op::MessageCreate(_))).await
    else {
        unreachable!()
    };
    assert_eq!(seen.message.as_ref().unwrap().content, "!ping");

    let reply = Op::SendMessage(v1::SendMessage {
        channel_id: general as u64,
        nonce: "n1".into(),
        content: "pong".into(),
        attachment_id: 0,
    });
    bot_ws.send(Ws::Binary(encode(0, reply).into())).await.unwrap();
    let Op::MessageCreate(echo) = next_until(&mut bot_ws, "echo of the reply", |op| matches!(op, Op::MessageCreate(_))).await
    else {
        unreachable!()
    };
    assert_eq!(echo.message.as_ref().unwrap().content, "pong");
    assert_eq!(echo.nonce, "n1");

    // The reply is in history, authored by the bot account.
    let r = s
        .http
        .get(format!("{}/channels/{general}/messages", s.base))
        .bearer_auth(tok).sign(&s, tok)
        .send()
        .await
        .unwrap();
    let history: Vec<MessageOut> = r.json().await.unwrap();
    assert!(history.iter().any(|m| m.content == "pong" && m.author_name == s.u("helper")));

    // Rotation kills the old token; revocation kills the new one.
    let r = s.post(&format!("/bots/{bot_id}/token"), Some(tok), json!({})).await;
    assert_eq!(r.status(), StatusCode::OK);
    let rotated: Value = r.json().await.unwrap();
    let new_token = rotated["token"].as_str().unwrap().to_string();
    assert_ne!(new_token, bot_token);
    let r = s.http.get(format!("{}/spaces", s.base)).bearer_auth(&bot_token).sign(&s, &bot_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let r = s.http.get(format!("{}/spaces", s.base)).bearer_auth(&new_token).sign(&s, &new_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    let r = s.http.delete(format!("{}/bots/{bot_id}", s.base)).bearer_auth(tok).sign(&s, tok).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let r = s.http.get(format!("{}/spaces", s.base)).bearer_auth(&new_token).sign(&s, &new_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    // Someone else's bot is not theirs to manage.
    let other = s.register("otherbot").await;
    let r = s
        .post(&format!("/bots/{bot_id}/token"), Some(&other.access_token), json!({}))
        .await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn bot_install_link() {
    let s = start().await;
    let owner = s.register("installer").await;
    let tok = owner.access_token.as_str();
    let member = s.register("installee").await;

    let space: SpaceOut = s.post("/spaces", Some(tok), json!({"name": "install"})).await.json().await.unwrap();
    let invite: Value = s
        .post(&format!("/spaces/{}/invites", space.id), Some(tok), json!({}))
        .await
        .json()
        .await
        .unwrap();
    let r = s
        .post(&format!("/invites/{}", invite["code"].as_str().unwrap()), Some(&member.access_token), json!({}))
        .await;
    assert_eq!(r.status(), StatusCode::OK);

    let bot: Value = s.post("/bots", Some(tok), json!({"username": s.u("helper")})).await.json().await.unwrap();
    let bot_id = bot["id"].as_str().unwrap().to_string();
    let bot_name = bot["username"].as_str().unwrap().to_string();
    let bot_token = bot["token"].as_str().unwrap().to_string();

    // The link resolves to a name for anyone signed in, even people who do not own the bot.
    let r = s
        .http
        .get(format!("{}/bots/{bot_id}", s.base))
        .bearer_auth(&member.access_token).sign(&s, &member.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.json::<Value>().await.unwrap()["username"], json!(bot_name));

    // Installing needs MANAGE_SPACE; a plain member cannot do it.
    let r = s
        .post(&format!("/spaces/{}/members", space.id), Some(&member.access_token), json!({"username": bot_name}))
        .await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    let r = s
        .post(&format!("/spaces/{}/members", space.id), Some(tok), json!({"username": bot_name}))
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);
    assert_eq!(r.json::<Value>().await.unwrap()["bot"], json!(true));

    // It is a real member now: in the list, and in the bot's own /spaces.
    let members: Value = s
        .http
        .get(format!("{}/spaces/{}/members", s.base, space.id))
        .bearer_auth(tok).sign(&s, tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(members.as_array().unwrap().iter().any(|m| m["username"] == json!(bot_name) && m["bot"] == json!(true)));
    let bot_spaces: Value = s
        .http
        .get(format!("{}/spaces", s.base))
        .bearer_auth(&bot_token).sign(&s, &bot_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bot_spaces.as_array().unwrap().len(), 1);

    // Twice is a conflict, and this path never adds people.
    let r = s
        .post(&format!("/spaces/{}/members", space.id), Some(tok), json!({"username": bot_name}))
        .await;
    assert_eq!(r.status(), StatusCode::CONFLICT);
    let r = s
        .post(&format!("/spaces/{}/members", space.id), Some(tok), json!({"username": s.u("installee")}))
        .await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);

    // DMs take no bots.
    let dm: SpaceOut = s
        .post("/dms", Some(tok), json!({"username": s.u("installee")}))
        .await
        .json()
        .await
        .unwrap();
    let r = s
        .post(&format!("/spaces/{}/members", dm.id), Some(tok), json!({"username": bot_name}))
        .await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // A revoked bot has no install page.
    let r = s.http.delete(format!("{}/bots/{bot_id}", s.base)).bearer_auth(tok).sign(&s, tok).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let r = s
        .http
        .get(format!("{}/bots/{bot_id}", s.base))
        .bearer_auth(tok).sign(&s, tok)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}

/// Minimal square PNG. The API checks the chunk list and the dimensions, not the pixels.
fn png(w: u32, h: u32) -> Vec<u8> {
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
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    out.extend(chunk(b"IHDR", &ihdr));
    out.extend(chunk(b"IDAT", &[1, 2, 3]));
    out.extend(chunk(b"IEND", &[]));
    out
}

#[tokio::test]
async fn bot_profile_belongs_to_its_owner() {
    let s = start().await;
    let owner = s.register("botowner").await;
    let tok = owner.access_token.as_str();
    let stranger = s.register("botstranger").await;

    let bot: Value = s.post("/bots", Some(tok), json!({"username": s.u("painter")})).await.json().await.unwrap();
    let bot_id = bot["id"].as_str().unwrap().to_string();
    let bot_token = bot["token"].as_str().unwrap().to_string();

    // A new bot has an empty profile, and the list carries the same fields the portal draws.
    let list: Value = s.http.get(format!("{}/bots", s.base)).bearer_auth(tok).sign(&s, tok).send().await.unwrap().json().await.unwrap();
    assert_eq!((list[0]["bio"].as_str(), list[0]["avatar"].as_str()), (Some(""), Some("")));
    let profile: Value = s
        .http
        .get(format!("{}/bots/{bot_id}", s.base))
        .bearer_auth(&stranger.access_token).sign(&s, &stranger.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(profile["bio"], json!(""));

    // The bio is the owner's to write, and it comes back trimmed.
    let r = s
        .http
        .patch(format!("{}/bots/{bot_id}", s.base))
        .bearer_auth(tok).sign(&s, tok)
        .json(&json!({"bio": "  replies to !ping  "}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.json::<Value>().await.unwrap()["bio"], json!("replies to !ping"));

    // Nobody else can repaint it, and a bot cannot edit its own profile.
    let r = s
        .http
        .patch(format!("{}/bots/{bot_id}", s.base))
        .bearer_auth(&stranger.access_token).sign(&s, &stranger.access_token)
        .json(&json!({"bio": "mine now"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    let r = s
        .http
        .patch(format!("{}/bots/{bot_id}", s.base))
        .bearer_auth(&bot_token).sign(&s, &bot_token)
        .json(&json!({"bio": "mine now"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    // Control characters and a bio over the limit are refused.
    for bad in [json!({"bio": "a\u{7}b"}), json!({"bio": "x".repeat(257)})] {
        let r = s
            .http
            .patch(format!("{}/bots/{bot_id}", s.base))
            .bearer_auth(tok).sign(&s, tok)
            .json(&bad)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }

    // The owner uploads the icon; the hash in the profile is what clients cache by.
    let icon = png(64, 64);
    let r = s
        .http
        .put(format!("{}/bots/{bot_id}/avatar", s.base))
        .bearer_auth(tok).sign(&s, tok)
        .header("content-type", "image/png")
        .body(icon.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let hash = r.json::<Value>().await.unwrap()["hash"].as_str().unwrap().to_string();
    let profile: Value = s
        .http
        .get(format!("{}/bots/{bot_id}", s.base))
        .bearer_auth(tok).sign(&s, tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(profile["avatar"], json!(hash));

    // The owner sees its bot's picture before the bot has joined anything; a stranger does not.
    let r = s
        .http
        .get(format!("{}/users/{bot_id}/avatar", s.base))
        .bearer_auth(tok).sign(&s, tok)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["content-type"], "image/png");
    let r = s
        .http
        .get(format!("{}/users/{bot_id}/avatar", s.base))
        .bearer_auth(&stranger.access_token).sign(&s, &stranger.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    let r = s
        .http
        .put(format!("{}/bots/{bot_id}/avatar", s.base))
        .bearer_auth(&stranger.access_token).sign(&s, &stranger.access_token)
        .header("content-type", "image/png")
        .body(icon)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);

    // Banners are wider than they are tall; a square one is refused.
    let r = s
        .http
        .put(format!("{}/bots/{bot_id}/banner", s.base))
        .bearer_auth(tok).sign(&s, tok)
        .header("content-type", "image/png")
        .body(png(64, 64))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // Removing the picture clears the hash.
    let r = s
        .http
        .delete(format!("{}/bots/{bot_id}/avatar", s.base))
        .bearer_auth(tok).sign(&s, tok)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let profile: Value = s
        .http
        .get(format!("{}/bots/{bot_id}", s.base))
        .bearer_auth(tok).sign(&s, tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(profile["avatar"], json!(""));
}

#[tokio::test]
async fn profiles_edits_reactions_search_and_typing() {
    let s = start().await;
    let a = s.register("ada").await;
    let b = s.register("ben").await;
    let c = s.register("cy").await;

    // Profile fields are shared: PATCH /me then see them on members and messages.
    let r = s
        .http
        .patch(format!("{}/me", s.base))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .json(&json!({"display_name": "Ada L", "status": "building Yap", "color": 0x336699}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let prof: Value = r.json().await.unwrap();
    assert_eq!((prof["display_name"].as_str(), prof["status"].as_str()), (Some("Ada L"), Some("building Yap")));
    let r = s.http.get(format!("{}/me", s.base)).bearer_auth(&b.access_token).sign(&s, &b.access_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    let space: SpaceOut = s.post("/spaces", Some(&a.access_token), json!({"name": "Profile HQ"})).await.json().await.unwrap();
    let general = space.channels[0].id.clone();
    let code: Value = s
        .post(&format!("/spaces/{}/invites", space.id), Some(&a.access_token), json!({}))
        .await
        .json()
        .await
        .unwrap();
    let joined = s
        .post(&format!("/invites/{}", code["code"].as_str().unwrap()), Some(&b.access_token), json!({}))
        .await;
    assert_eq!(joined.status(), StatusCode::OK);
    let outsiders = s
        .post("/spaces", Some(&c.access_token), json!({"name": "Elsewhere"}))
        .await
        .json::<SpaceOut>()
        .await
        .unwrap();
    assert_ne!(outsiders.id, space.id);

    let members: Value = s
        .http
        .get(format!("{}/spaces/{}/members", s.base, space.id))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ada = members.as_array().unwrap().iter().find(|m| m["username"] == json!(s.u("ada"))).unwrap();
    assert_eq!((ada["display_name"].as_str(), ada["color"].as_i64()), (Some("Ada L"), Some(0x336699)));

    // B owns this message: edit it, react to it, then delete it.
    let msg: MessageOut = s
        .post(&format!("/channels/{general}/messages"), Some(&b.access_token), json!({"content": "hello there"}))
        .await
        .json()
        .await
        .unwrap();
    let r = s
        .http
        .patch(format!("{}/messages/{}", s.base, msg.id))
        .bearer_auth(&b.access_token).sign(&s, &b.access_token)
        .json(&json!({"content": "hello there (edited)"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let edited: MessageOut = r.json().await.unwrap();
    assert!(edited.edited_at_ms > 0);
    assert_eq!(edited.content, "hello there (edited)");
    let r = s
        .http
        .patch(format!("{}/messages/{}", s.base, msg.id))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .json(&json!({"content": "not mine"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    let r = s
        .http
        .put(format!("{}/messages/{}/reactions/{}", s.base, msg.id, "ok"))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let reaction: Value = r.json().await.unwrap();
    assert_eq!((reaction["count"].as_i64(), reaction["me"].as_bool()), (Some(1), Some(true)));
    let history: Vec<MessageOut> = s
        .http
        .get(format!("{}/channels/{general}/messages", s.base))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(history.last().unwrap().reactions[0].emoji, "ok");
    assert!(history.last().unwrap().reactions[0].me);
    // The count is shared, but `me` is per viewer.
    let history_b: Vec<MessageOut> = s
        .http
        .get(format!("{}/channels/{general}/messages", s.base))
        .bearer_auth(&b.access_token).sign(&s, &b.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(history_b.last().unwrap().reactions[0].count, 1);
    assert!(!history_b.last().unwrap().reactions[0].me);

    let hits: Vec<MessageOut> = s
        .http
        .get(format!("{}/channels/{general}/messages/search?q=edited", s.base))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, msg.id);

    // Presence without a gateway: the Roblox overlay heartbeats over REST and friends see
    // both the online flag and what the player is doing.
    let r = s
        .post(&format!("/friends/{}", s.u("ben")), Some(&a.access_token), json!({}))
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let r = s
        .http
        .post(format!("{}/presence", s.base))
        .bearer_auth(&b.access_token).sign(&s, &b.access_token)
        .json(&json!({"activity": "Playing Test Place", "place_id": "123456"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let friends: Vec<Value> = s
        .http
        .get(format!("{}/friends", s.base))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ben = friends.iter().find(|f| f["username"] == json!(s.u("ben"))).unwrap();
    assert_eq!(ben["online"], json!(true));
    assert_eq!(ben["activity"], json!("Playing Test Place"));
    assert_eq!(ben["place_id"], json!("123456"));
    let r = s
        .http
        .delete(format!("{}/presence", s.base))
        .bearer_auth(&b.access_token).sign(&s, &b.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let friends: Vec<Value> = s
        .http
        .get(format!("{}/friends", s.base))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ben = friends.iter().find(|f| f["username"] == json!(s.u("ben"))).unwrap();
    assert_eq!(ben["online"], json!(false));

    // Typing is ephemeral and goes to the other member's socket, never back to the sender.
    let (mut wa, _) = connect(&s, &a.access_token).await;
    let (mut wb, _) = connect(&s, &b.access_token).await;
    wa.send(Ws::Binary(encode(
        0,
        Op::Typing(v1::Typing { channel_id: general as u64, ..Default::default() }),
    )
    .into()))
    .await
    .unwrap();
    let (_, op) = next(&mut wb).await;
    assert!(matches!(op, Op::Typing(ref t) if t.username == s.u("ada")), "{op:?}");

    let r = s
        .http
        .delete(format!("{}/messages/{}", s.base, msg.id))
        .bearer_auth(&b.access_token).sign(&s, &b.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let r = s
        .http
        .delete(format!("{}/messages/{}", s.base, msg.id))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}

/// A DM that is not sealed (a bot peer has no key) supports reactions and pictures like any
/// other channel. A DM between people is E2EE from the start, so the server refuses both there
/// instead of storing plaintext pixels or emoji metadata next to ciphertext.
#[tokio::test]
async fn dm_reactions_and_message_pictures() {
    // The server only keeps PNG chunks and checks the declared size, so a minimal file is enough.
    fn tiny_png(w: u32, h: u32) -> Vec<u8> {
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
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        out.extend(chunk(b"IHDR", &ihdr));
        out.extend(chunk(b"IDAT", &[1, 2, 3]));
        out.extend(chunk(b"IEND", &[]));
        out
    }

    let s = start().await;
    let a = s.register("pica").await;
    let human = s.register("picb").await;
    let outsider = s.register("picc").await;
    let bot: Value = s
        .post("/bots", Some(&a.access_token), json!({"username": s.u("picbot")}))
        .await
        .json()
        .await
        .unwrap();
    let bot_token = bot["token"].as_str().unwrap().to_string();
    let dm: SpaceOut = s
        .post("/dms", Some(&a.access_token), json!({"username": s.u("picbot")}))
        .await
        .json()
        .await
        .unwrap();
    assert!(!dm.encrypted, "a bot has no key, so its DM stays plaintext");
    let ch = dm.channels[0].id.clone();

    let msg: MessageOut = s
        .post(&format!("/channels/{ch}/messages"), Some(&a.access_token), json!({"content": "hi"}))
        .await
        .json()
        .await
        .unwrap();
    // The other member reacts; the DM grants its members every permission.
    let r = s
        .http
        .put(format!("{}/messages/{}/reactions/ok", s.base, msg.id))
        .bearer_auth(&bot_token).sign(&s, &bot_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let reaction: Value = r.json().await.unwrap();
    assert_eq!((reaction["count"].as_i64(), reaction["me"].as_bool()), (Some(1), Some(true)));
    let mine: Vec<MessageOut> = s
        .http
        .get(format!("{}/channels/{ch}/messages", s.base))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mine.last().unwrap().reactions[0].count, 1);
    assert!(!mine.last().unwrap().reactions[0].me);

    // Upload a picture into the DM, then send it as a caption-less message.
    let r = s
        .http
        .post(format!("{}/channels/{ch}/attachments", s.base))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .header(reqwest::header::CONTENT_TYPE, "image/png")
        .body(tiny_png(4, 3))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let att: Value = r.json().await.unwrap();
    assert_eq!((att["width"].as_u64(), att["height"].as_u64()), (Some(4), Some(3)));
    let resp = s
        .post(
            &format!("/channels/{ch}/messages"),
            Some(&a.access_token),
            json!({"content": "", "attachment": att["id"]}),
        )
        .await;
    let status = resp.status();
    let body = resp.text().await.unwrap();
    assert_eq!(status, StatusCode::CREATED, "picture message: {body}");
    let picture: MessageOut = serde_json::from_str(&body).unwrap();
    let got = picture.attachment.as_ref().expect("the message names its picture");
    assert_eq!((got.width, got.height), (4, 3));

    // The other member can fetch the bytes; someone outside the DM cannot.
    let url = format!("{}/attachments/{}", s.base, att["id"].as_str().unwrap());
    let r = s.http.get(&url).bearer_auth(&bot_token).sign(&s, &bot_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.bytes().await.unwrap().as_ref(), tiny_png(4, 3).as_slice());
    let r = s.http.get(&url).bearer_auth(&outsider.access_token).sign(&s, &outsider.access_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);

    // The upload belongs to one sender in one channel; neither can be swapped.
    let r = s
        .post(
            &format!("/channels/{ch}/messages"),
            Some(&bot_token),
            json!({"content": "", "attachment": att["id"]}),
        )
        .await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let elsewhere: SpaceOut = s
        .post("/spaces", Some(&a.access_token), json!({"name": "Pictures elsewhere"}))
        .await
        .json()
        .await
        .unwrap();
    let r = s
        .post(
            &format!("/channels/{}/messages", elsewhere.channels[0].id),
            Some(&a.access_token),
            json!({"content": "", "attachment": att["id"]}),
        )
        .await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // Deleting the message takes its picture with it.
    let r = s
        .http
        .delete(format!("{}/messages/{}", s.base, picture.id))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let r = s.http.get(&url).bearer_auth(&bot_token).sign(&s, &bot_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);

    // A DM between two people is sealed, so pictures and reactions are refused instead of
    // storing plaintext beside ciphertext.
    let sealed_dm: SpaceOut = s
        .post("/dms", Some(&a.access_token), json!({"username": s.u("picb")}))
        .await
        .json()
        .await
        .unwrap();
    assert!(sealed_dm.encrypted);
    let sealed_ch = sealed_dm.channels[0].id.clone();
    let r = s
        .post(&format!("/channels/{sealed_ch}/messages"), Some(&a.access_token), json!({"content": "hello"}))
        .await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let sealed_msg: MessageOut = s
        .post(
            &format!("/channels/{sealed_ch}/messages"),
            Some(&a.access_token),
            json!({"content": format!("yap1:{}", "A".repeat(240))}),
        )
        .await
        .json()
        .await
        .unwrap();
    let r = s
        .http
        .put(format!("{}/messages/{}/reactions/ok", s.base, sealed_msg.id))
        .bearer_auth(&human.access_token).sign(&s, &human.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let r = s
        .http
        .post(format!("{}/channels/{sealed_ch}/attachments", s.base))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .header(reqwest::header::CONTENT_TYPE, "image/png")
        .body(tiny_png(4, 3))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
}

/// Joining a space is announced on the gateway (`MemberJoin`), which is what lets a bot greet on
/// join instead of polling the member list.
#[tokio::test]
async fn member_join_is_pushed_to_the_space() {
    let s = start().await;
    let host = s.register("host").await;
    let space: SpaceOut = s
        .post("/spaces", Some(&host.access_token), json!({"name": "greetings"}))
        .await
        .json()
        .await
        .unwrap();
    let (mut ws, _) = connect(&s, &host.access_token).await;

    // Accepting an invite announces the newcomer to everyone already in the space.
    let guest = s.register("guest").await;
    let invite: Value = s
        .post(&format!("/spaces/{}/invites", space.id), Some(&host.access_token), json!({}))
        .await
        .json()
        .await
        .unwrap();
    let code = invite["code"].as_str().unwrap().to_string();
    let r = s
        .post(&format!("/invites/{code}"), Some(&guest.access_token), json!({}))
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    match next(&mut ws).await {
        (seq, Op::MemberJoin(m)) => {
            assert_eq!(seq, 2, "the join follows Ready on the same connection");
            assert_eq!(m.space_id, space.id as u64);
            let member = m.member.expect("member is set");
            assert_eq!(member.username, s.u("guest"));
            assert!(!member.bot);
        }
        other => panic!("expected MemberJoin for the guest, got {other:?}"),
    }

    // Installing a bot announces it too, and the bot hears its own join so it can start talking.
    let bot: Value = s
        .post("/bots", Some(&host.access_token), json!({"username": s.u("greeter")}))
        .await
        .json()
        .await
        .unwrap();
    let bot_name = bot["username"].as_str().unwrap().to_string();
    let bot_id: u64 = bot["id"].as_str().unwrap().parse().unwrap();
    let (mut bot_ws, _) = connect(&s, bot["token"].as_str().unwrap()).await;
    let r = s
        .post(&format!("/spaces/{}/members", space.id), Some(&host.access_token), json!({"username": bot_name}))
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);
    match next(&mut bot_ws).await {
        (_, Op::MemberJoin(m)) => {
            assert_eq!(m.space_id, space.id as u64);
            let member = m.member.expect("member is set");
            assert_eq!(member.id, bot_id);
            assert!(member.bot);
        }
        other => panic!("expected MemberJoin for the bot, got {other:?}"),
    }
    assert!(matches!(next(&mut ws).await, (_, Op::MemberJoin(_))), "the host sees the bot arrive too");

    // Re-using the code for someone already in the space announces nothing: the next frame the
    // host sees is that member's message.
    let r = s
        .post(&format!("/invites/{code}"), Some(&guest.access_token), json!({}))
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let r = s
        .post(
            &format!("/channels/{}/messages", space.channels[0].id),
            Some(&guest.access_token),
            json!({"content": "still here"}),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);
    match next(&mut ws).await {
        (_, Op::MessageCreate(_)) => {}
        other => panic!("a re-join must not announce again: {other:?}"),
    }
}

/// Worker-only: once the month's estimated TURN relay use reaches TURN_BUDGET_GB, new voice
/// joins are refused before any relay credentials are minted. Run against a Worker started with
///   --var TURN_KEY_ID:test --var TURN_KEY_API_TOKEN:test --var TURN_BUDGET_GB:0
/// and YAP_TEST_VOICE_CAP=1. (The fake key is never used: the cap trips first.)
#[tokio::test]
async fn voice_relay_budget_blocks_new_joins() {
    if std::env::var("YAP_TEST_VOICE_CAP").is_err() {
        return;
    }
    let s = start().await;
    let a = s.register("alice").await;
    let space: SpaceOut = s.post("/spaces", Some(&a.access_token), json!({"name": "Cap"})).await.json().await.unwrap();
    let vc: Value = s.post(&format!("/spaces/{}/channels", space.id), Some(&a.access_token), json!({"name": "v", "kind": "voice"})).await.json().await.unwrap();
    let id: u64 = vc["id"].as_str().unwrap().parse().unwrap();
    let (mut wa, _) = connect(&s, &a.access_token).await;
    wa.send(Ws::Binary(encode(0, Op::VoiceJoin(v1::VoiceJoin { channel_id: id })).into())).await.unwrap();
    let op = next_until(&mut wa, "error", |o| matches!(o, Op::Error(_))).await;
    let Op::Error(e) = op else { unreachable!() };
    assert_eq!(e.code, v1::ErrorCode::Forbidden as i32);
    assert!(e.message.contains("relay"), "{}", e.message);
}

/// Member list presence and the BOT / verified-BOT flags on members and messages.
#[tokio::test]
async fn member_presence_and_bot_tags() {
    const ADMIN: &str = "slice-admin-token-0123456789abcdef0123";
    let remote_admin = std::env::var("YAP_TEST_ADMIN_TOKEN").ok();
    let s = if std::env::var("YAP_TEST_BASE").is_ok() {
        start().await
    } else {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos();
        let cfg = yap_server::Config {
            max_accounts_per_ip: 0,
            admin_token: Some(ADMIN.into()),
            ..Default::default()
        };
        start_with(cfg, format!("m{:06x}", nanos & 0xff_ffff)).await
    };
    let admin = if s.remote { remote_admin } else { Some(ADMIN.to_string()) };
    let owner = s.register("listowner").await;
    let tok = owner.access_token.as_str();
    let space: SpaceOut = s.post("/spaces", Some(tok), json!({"name": "list"})).await.json().await.unwrap();
    let r = s.post("/bots", Some(tok), json!({"username": s.u("lister")})).await;
    let bot: Value = r.json().await.unwrap();
    let bot_token = bot["token"].as_str().unwrap().to_string();
    let r = s.post(&format!("/spaces/{}/members", space.id), Some(tok), json!({"username": s.u("lister")})).await;
    assert_eq!(r.status(), StatusCode::CREATED);

    let members = |s: &Srv| {
        let url = format!("{}/spaces/{}/members", s.base, space.id);
        let proof = s.key_of(tok).map(|k| yap_server::auth::proof(&k, tok));
        let mut req = s.http.get(url).bearer_auth(tok);
        if let Some(p) = proof {
            req = req.header("x-yap-proof", p);
        }
        async move { req.send().await.unwrap().json::<Vec<Value>>().await.unwrap() }
    };
    let find = |list: &[Value], name: &str| list.iter().find(|m| m["username"] == name).cloned().unwrap();

    // Nobody is connected yet: everyone offline, and only the bot is a bot.
    let list = members(&s).await;
    let b = find(&list, &s.u("lister"));
    assert_eq!((b["bot"].as_bool(), b["verified"].as_bool(), b["online"].as_bool()), (Some(true), Some(false), Some(false)));
    let o = find(&list, &s.u("listowner"));
    assert_eq!((o["bot"].as_bool(), o["verified"].as_bool(), o["online"].as_bool()), (Some(false), Some(false), Some(false)));

    // A REST heartbeat puts the owner online with an activity line.
    let r = s.post("/presence", Some(tok), json!({"activity": "In Roblox Studio"})).await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let o = find(&members(&s).await, &s.u("listowner"));
    assert_eq!(o["online"], true);
    assert_eq!(o["activity"], "In Roblox Studio");

    // Messages say who is a bot.
    let general = space.channels[0].id.clone();
    let r = s.post(&format!("/channels/{general}/messages"), Some(&bot_token), json!({"content": "beep"})).await;
    let m: MessageOut = r.json().await.unwrap();
    assert!(m.author_bot && !m.author_verified);
    let r = s.post(&format!("/channels/{general}/messages"), Some(tok), json!({"content": "hi"})).await;
    let m: MessageOut = r.json().await.unwrap();
    assert!(!m.author_bot && !m.author_verified);

    // Only the operator token can verify a bot, and only a bot.
    let url = |name: &str| format!("{}/admin/bots/{name}/verified", s.base);
    let r = s.http.put(url(&s.u("lister"))).bearer_auth(tok).sign(&s, tok).json(&json!({"verified": true})).send().await.unwrap();
    assert!(matches!(r.status(), StatusCode::UNAUTHORIZED | StatusCode::NOT_FOUND), "a session token must not verify: {}", r.status());
    let Some(admin) = admin else { return };
    let r = s.http.put(url(&s.u("lister"))).bearer_auth("wrong").sign(&s, "wrong").json(&json!({"verified": true})).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let r = s.http.put(url(&s.u("listowner"))).bearer_auth(&admin).sign(&s, &admin).json(&json!({"verified": true})).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND, "people can't be verified bots");
    let r = s.http.put(url(&s.u("lister"))).bearer_auth(&admin).sign(&s, &admin).json(&json!({"verified": true})).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);

    assert_eq!(find(&members(&s).await, &s.u("lister"))["verified"], true);
    let hist: Vec<MessageOut> = s
        .http
        .get(format!("{}/channels/{general}/messages", s.base))
        .bearer_auth(tok).sign(&s, tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let beep = hist.iter().find(|m| m.content == "beep").unwrap();
    assert!(beep.author_bot && beep.author_verified, "history reflects verification");

    let (_ws, ready) = connect(&s, &bot_token).await;
    assert!(ready.user.unwrap().verified, "Ready marks a verified bot");
}

/// Custom invite names: claim, public preview (no auth, any origin), join in any case,
/// first come first served, rename, release. Runs against both backends.
#[tokio::test]
async fn vanity_invites() {
    let s = start().await;
    let a = s.register("vanowner").await;
    let b = s.register("vanguest").await;
    let c = s.register("vanrival").await;
    let space: SpaceOut = s.post("/spaces", Some(&a.access_token), json!({"name": "Block Party"})).await.json().await.unwrap();
    let other: SpaceOut = s.post("/spaces", Some(&c.access_token), json!({"name": "Rival"})).await.json().await.unwrap();
    let name = format!("{}-hq", s.prefix.to_lowercase());
    let put = |tok: String, sid: String, code: String| {
        let http = s.http.clone();
        let url = format!("{}/spaces/{sid}/vanity", s.base);
        let proof = s.key_of(&tok).map(|k| yap_server::auth::proof(&k, &tok));
        async move {
            let mut r = http.put(url).bearer_auth(&tok);
            if let Some(p) = proof {
                r = r.header("x-yap-proof", p);
            }
            r.json(&json!({"code": code})).send().await.unwrap()
        }
    };

    // Validation and permissions.
    assert_eq!(put(a.access_token.clone(), space.id.to_string(), "no".into()).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(put(a.access_token.clone(), space.id.to_string(), "Bad_Name!".into()).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(put(a.access_token.clone(), space.id.to_string(), "official".into()).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(put(b.access_token.clone(), space.id.to_string(), name.clone()).await.status(), StatusCode::NOT_FOUND, "non-member");

    // Claim it (input is lower-cased).
    let r = put(a.access_token.clone(), space.id.to_string(), name.to_uppercase()).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.json::<Value>().await.unwrap()["code"], json!(name));
    // Someone else can't take it.
    assert_eq!(put(c.access_token.clone(), other.id.to_string(), name.clone()).await.status(), StatusCode::CONFLICT);

    // Public preview: no token, CORS open, counts.
    let pv = s.http.get(format!("{}/invites/{}", s.base, name.to_uppercase())).send().await.unwrap();
    assert_eq!(pv.status(), StatusCode::OK);
    assert_eq!(pv.headers().get("access-control-allow-origin").map(|v| v.to_str().unwrap()), Some("*"));
    let v: Value = pv.json().await.unwrap();
    assert_eq!(v["code"], json!(name));
    assert_eq!(v["vanity"], json!(true));
    assert_eq!(v["space"]["name"], json!("Block Party"));
    assert_eq!(v["members"], json!(1));
    let dead = s.http.get(format!("{}/invites/{}-nope", s.base, name)).send().await.unwrap();
    assert_eq!(dead.status(), StatusCode::NOT_FOUND);
    assert_eq!(dead.headers().get("access-control-allow-origin").map(|v| v.to_str().unwrap()), Some("*"));

    // Join by name in another case; members can read the name; members count goes up.
    let joined = s.post(&format!("/invites/{}", name.to_uppercase()), Some(&b.access_token), json!({})).await;
    assert_eq!(joined.status(), StatusCode::OK);
    let got: Value = s.http.get(format!("{}/spaces/{}/vanity", s.base, space.id)).bearer_auth(&b.access_token).sign(&s, &b.access_token).send().await.unwrap().json().await.unwrap();
    assert_eq!(got["code"], json!(name));
    assert_eq!(put(b.access_token.clone(), space.id.to_string(), format!("{name}x")).await.status(), StatusCode::FORBIDDEN);
    let v: Value = s.http.get(format!("{}/invites/{name}", s.base)).send().await.unwrap().json().await.unwrap();
    assert_eq!(v["members"], json!(2));

    // Rename frees the old name; release frees the new one.
    let renamed = format!("{name}2");
    assert_eq!(put(a.access_token.clone(), space.id.to_string(), renamed.clone()).await.status(), StatusCode::OK);
    assert_eq!(s.http.get(format!("{}/invites/{name}", s.base)).send().await.unwrap().status(), StatusCode::NOT_FOUND);
    assert_eq!(put(c.access_token.clone(), other.id.to_string(), name.clone()).await.status(), StatusCode::OK, "old name is free");
    let del = s.http.delete(format!("{}/spaces/{}/vanity", s.base, space.id)).bearer_auth(&a.access_token).sign(&s, &a.access_token).send().await.unwrap();
    assert_eq!(del.status(), StatusCode::NO_CONTENT);
    assert_eq!(s.http.get(format!("{}/invites/{renamed}", s.base)).send().await.unwrap().status(), StatusCode::NOT_FOUND);
}
/// A small PNG: correct structure, junk pixel data (the server never decodes pixels),
/// plus a metadata chunk the server must strip.
fn test_png(w: u32, h: u32) -> Vec<u8> {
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
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    out.extend(chunk(b"IHDR", &ihdr));
    out.extend(chunk(b"tEXt", b"Location\0secret-gps"));
    out.extend(chunk(b"IDAT", &[1, 2, 3, 4]));
    out.extend(chunk(b"IEND", &[]));
    out
}

#[tokio::test]
async fn profile_pictures_sync_and_stay_private() {
    let s = start().await;
    let a = s.register("alice").await;
    let b = s.register("bob").await;
    let c = s.register("carol").await;
    let (aid, bid) = (a.user_id as u64, b.user_id as u64);
    let space: SpaceOut = s.post("/spaces", Some(&a.access_token), json!({"name": "Pics"})).await.json().await.unwrap();
    let code: Value = s.post(&format!("/spaces/{}/invites", space.id), Some(&a.access_token), json!({})).await.json().await.unwrap();
    s.post(&format!("/invites/{}", code["code"].as_str().unwrap()), Some(&b.access_token), json!({})).await;
    let (mut wb, _) = connect(&s, &b.access_token).await;

    // Wrong shape and non-PNGs are refused.
    let put = |tok: &str, kind: &str, body: Vec<u8>| {
        let mut r = s
            .http
            .put(format!("{}/me/{kind}", s.base))
            .bearer_auth(tok)
            .header("content-type", "image/png");
        if let Some(key) = s.key_of(tok) {
            r = r.header("x-yap-proof", yap_server::auth::proof(&key, tok));
        }
        r.body(body).send()
    };
    assert_eq!(put(&a.access_token, "avatar", test_png(256, 200)).await.unwrap().status(), StatusCode::BAD_REQUEST);
    assert_eq!(put(&a.access_token, "avatar", b"GIF89a not a png at all, sorry".to_vec()).await.unwrap().status(), StatusCode::BAD_REQUEST);
    assert_eq!(put(&a.access_token, "banner", test_png(400, 300)).await.unwrap().status(), StatusCode::BAD_REQUEST);

    // Upload: bob, who shares a space, is told live and can fetch it.
    let r = put(&a.access_token, "avatar", test_png(256, 256)).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let hash = r.json::<Value>().await.unwrap()["hash"].as_str().unwrap().to_owned();
    assert_eq!(hash.len(), 16);
    let Op::ProfileUpdate(pu) = next_until(&mut wb, "ProfileUpdate", |o| matches!(o, Op::ProfileUpdate(p) if p.user.as_ref().is_some_and(|u| u.id == aid))).await else { unreachable!() };
    assert_eq!(pu.user.unwrap().avatar, hash);

    let img = s.http.get(format!("{}/users/{aid}/avatar?v={hash}", s.base)).bearer_auth(&b.access_token).sign(&s, &b.access_token).send().await.unwrap();
    assert_eq!(img.status(), StatusCode::OK);
    assert_eq!(img.headers()["content-type"], "image/png");
    assert!(img.headers()["cache-control"].to_str().unwrap().contains("immutable"));
    let bytes = img.bytes().await.unwrap();
    assert!(bytes.starts_with(b"\x89PNG"));
    let text = String::from_utf8_lossy(&bytes);
    assert!(!text.contains("tEXt") && !text.contains("secret-gps"), "metadata must be stripped");

    // Outsiders can't see it; a user without a picture is 404 too.
    let r = s.http.get(format!("{}/users/{aid}/avatar", s.base)).bearer_auth(&c.access_token).sign(&s, &c.access_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    let r = s.http.get(format!("{}/users/{bid}/avatar", s.base)).bearer_auth(&a.access_token).sign(&s, &a.access_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);

    // Banners work the same way.
    assert_eq!(put(&a.access_token, "banner", test_png(960, 320)).await.unwrap().status(), StatusCode::OK);
    next_until(&mut wb, "banner update", |o| matches!(o, Op::ProfileUpdate(p) if p.user.as_ref().is_some_and(|u| !u.banner.is_empty()))).await;

    // A fresh connection carries the hashes in Ready.
    let (_wa, ra) = connect(&s, &a.access_token).await;
    assert_eq!(ra.user.unwrap().avatar, hash);

    // Display-name changes are pushed live as well.
    let r = s.http.patch(format!("{}/me", s.base)).bearer_auth(&a.access_token).sign(&s, &a.access_token).json(&json!({"display_name": "Ally"})).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    next_until(&mut wb, "name update", |o| matches!(o, Op::ProfileUpdate(p) if p.user.as_ref().is_some_and(|u| u.display_name == "Ally"))).await;

    // Removing it tells everyone and the image is gone.
    let r = s.http.delete(format!("{}/me/avatar", s.base)).bearer_auth(&a.access_token).sign(&s, &a.access_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    next_until(&mut wb, "removed", |o| matches!(o, Op::ProfileUpdate(p) if p.user.as_ref().is_some_and(|u| u.id == aid && u.avatar.is_empty()))).await;
    let r = s.http.get(format!("{}/users/{aid}/avatar", s.base)).bearer_auth(&b.access_token).sign(&s, &b.access_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}

/// A small animated GIF: two frames, a comment the server must drop and a NETSCAPE loop block
/// it must keep. Pixel data isn't decoded by the server, only the block structure is walked.
fn test_gif(w: u16, h: u16) -> Vec<u8> {
    let mut out = b"GIF89a".to_vec();
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    out.extend_from_slice(&[0x80, 0, 0]);
    out.extend_from_slice(&[0, 0, 0, 255, 255, 255]);
    out.extend_from_slice(&[0x21, 0xFF, 11]);
    out.extend_from_slice(b"NETSCAPE2.0");
    out.extend_from_slice(&[3, 1, 0, 0, 0]);
    out.extend_from_slice(&[0x21, 0xFE, 10]);
    out.extend_from_slice(b"secret-gps");
    out.push(0);
    for _ in 0..2 {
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

#[tokio::test]
async fn animated_gifs_keep_playing_through_both_upload_paths() {
    let s = start().await;
    let a = s.register("alice").await;
    let b = s.register("bob").await;
    let aid = a.user_id as u64;
    let space: SpaceOut = s.post("/spaces", Some(&a.access_token), json!({"name": "GIFs"})).await.json().await.unwrap();
    let code: Value = s.post(&format!("/spaces/{}/invites", space.id), Some(&a.access_token), json!({})).await.json().await.unwrap();
    s.post(&format!("/invites/{}", code["code"].as_str().unwrap()), Some(&b.access_token), json!({})).await;

    let put = |kind: &str, body: Vec<u8>| {
        let mut r = s
            .http
            .put(format!("{}/me/{kind}", s.base))
            .bearer_auth(&a.access_token)
            .header("content-type", "image/gif");
        if let Some(key) = s.key_of(&a.access_token) {
            r = r.header("x-yap-proof", yap_server::auth::proof(&key, &a.access_token));
        }
        r.body(body).send()
    };

    // Shape still applies, but a valid animated GIF is accepted as an avatar and a banner.
    let gif = test_gif(256, 256);
    assert_eq!(put("avatar", test_gif(256, 200)).await.unwrap().status(), StatusCode::BAD_REQUEST);
    let r = put("avatar", gif.clone()).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let hash = r.json::<Value>().await.unwrap()["hash"].as_str().unwrap().to_owned();
    let img = s.http.get(format!("{}/users/{aid}/avatar?v={hash}", s.base))
        .bearer_auth(&b.access_token).sign(&s, &b.access_token).send().await.unwrap();
    assert_eq!(img.status(), StatusCode::OK);
    assert_eq!(img.headers()["content-type"], "image/gif");
    let bytes = img.bytes().await.unwrap();
    assert!(bytes.starts_with(b"GIF89a"));
    assert_eq!(bytes.iter().filter(|b| **b == 0x2C).count(), 2, "both frames survive");
    assert!(!String::from_utf8_lossy(&bytes).contains("secret-gps"), "comments stripped");
    assert!(bytes.windows(11).any(|w| w == b"NETSCAPE2.0"), "loop kept");

    assert_eq!(put("banner", test_gif(960, 320)).await.unwrap().status(), StatusCode::OK);

    // Server icons and banners take the same animated path (MANAGE_SPACE belongs to alice).
    for (kind, gif) in [("icon", test_gif(256, 256)), ("banner", test_gif(960, 320))] {
        let r = s
            .http
            .put(format!("{}/spaces/{}/{kind}", s.base, space.id))
            .bearer_auth(&a.access_token)
            .sign(&s, &a.access_token)
            .header("content-type", "image/gif")
            .body(gif)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK, "space {kind}");
        let hash = r.json::<Value>().await.unwrap()["hash"].as_str().unwrap().to_owned();
        let img = s
            .http
            .get(format!("{}/spaces/{}/{kind}?v={hash}", s.base, space.id))
            .bearer_auth(&b.access_token)
            .sign(&s, &b.access_token)
            .send()
            .await
            .unwrap();
        assert_eq!(img.status(), StatusCode::OK, "space {kind}");
        assert_eq!(img.headers()["content-type"], "image/gif");
        let bytes = img.bytes().await.unwrap();
        assert!(bytes.starts_with(b"GIF89a"));
        assert_eq!(bytes.iter().filter(|x| **x == 0x2C).count(), 2, "space {kind} frames");
    }

    // A GIF message picture keeps its animation too: the server metadata and stored bytes agree.
    let ch = space.channels[0].id;
    let r = s.http
        .post(format!("{}/channels/{ch}/attachments", s.base))
        .bearer_auth(&a.access_token).sign(&s, &a.access_token)
        .header("content-type", "image/gif")
        .body(test_gif(320, 180))
        .send().await.unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let att: Value = r.json().await.unwrap();
    assert_eq!((att["width"].as_u64(), att["height"].as_u64()), (Some(320), Some(180)));
    let img = s.http.get(format!("{}/attachments/{}", s.base, att["id"].as_str().unwrap()))
        .bearer_auth(&b.access_token).sign(&s, &b.access_token).send().await.unwrap();
    assert_eq!(img.headers()["content-type"], "image/gif");
    assert!(img.bytes().await.unwrap().starts_with(b"GIF89a"));
}

/// A token on its own is inert: a session's tokens only work with the client key that signed
/// them, so copying an access or refresh token out of a client buys the holder nothing.
#[tokio::test]
async fn a_stolen_token_is_inert_without_its_proof() {
    let s = start().await;
    let pair = s.register("pat").await;
    let (other, _) = fresh_key();

    // REST: the bearer alone is refused, and so is a proof made with another key.
    let bare = s.http.get(format!("{}/spaces", s.base)).bearer_auth(&pair.access_token).send().await.unwrap();
    assert_eq!(bare.status(), StatusCode::UNAUTHORIZED, "no proof");
    let wrong = s
        .http
        .get(format!("{}/spaces", s.base))
        .bearer_auth(&pair.access_token)
        .header("x-yap-proof", yap_server::auth::proof(&other, &pair.access_token))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED, "wrong key");

    // Refresh: the token without its proof is refused, and the real holder still works.
    let missing = s.post("/auth/refresh", None, json!({"refresh_token": pair.refresh_token})).await;
    assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);
    let wrong = s.post("/auth/refresh", None, json!({
        "refresh_token": pair.refresh_token,
        "proof": yap_server::auth::proof(&other, &pair.refresh_token),
    })).await;
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
    let r = s.post("/auth/refresh", None, json!({
        "refresh_token": pair.refresh_token,
        "proof": s.proof_over(&pair, &pair.refresh_token),
    })).await;
    assert_eq!(r.status(), StatusCode::OK);
    let t2: TokenPair = r.json().await.unwrap();
    s.remember(&t2, s.key_of(&pair.access_token).unwrap());

    // Gateway: the new access token without its proof never reaches Ready.
    let (mut ws, _) = tokio_tungstenite::connect_async(&s.ws).await.unwrap();
    let hello = Op::Hello(v1::Hello {
        access_token: t2.access_token.clone(),
        protocol_version: 1,
        proof: String::new(),
    });
    ws.send(Ws::Binary(encode(0, hello).into())).await.unwrap();
    match next(&mut ws).await {
        (_, Op::Error(e)) => assert_eq!(e.code, v1::ErrorCode::Unauthorized as i32),
        other => panic!("expected Unauthorized, got {other:?}"),
    }
}

/// Slash commands: a bot publishes its own list, a space lists its members' bots, and nobody can
/// edit another bot's menu. Invoking one is an ordinary message, so there is nothing else to test.
#[tokio::test]
async fn bots_publish_slash_commands_for_their_space() {
    let s = start().await;
    let owner = s.register("cmdowner").await;
    let guest = s.register("cmdguest").await;
    let outsider = s.register("cmdout").await;
    let space: SpaceOut = s.post("/spaces", Some(&owner.access_token), json!({"name": "Commands"})).await.json().await.unwrap();
    let bot: Value = s.post("/bots", Some(&owner.access_token), json!({"username": s.u("helper")})).await.json().await.unwrap();
    let bot_id = bot["id"].as_str().unwrap().to_string();
    let bot_token = bot["token"].as_str().unwrap().to_string();
    let list_url = format!("{}/spaces/{}/commands", s.base, space.id);

    // A person cannot publish for a bot, even the bot's owner.
    let r = s
        .http
        .put(format!("{}/bots/{bot_id}/commands", s.base))
        .bearer_auth(&owner.access_token)
        .sign(&s, &owner.access_token)
        .json(&json!({"commands": [{"name": "kiss", "description": "kiss someone"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    // The bot publishes its own list; names are normalised, order is kept.
    let publish = |commands: Value| {
        s.http
            .put(format!("{}/bots/{bot_id}/commands", s.base))
            .bearer_auth(&bot_token)
            .json(&commands)
            .send()
    };
    let r = publish(json!({"commands": [
        {"name": "Kiss", "description": "kiss someone"},
        {"name": "grant-staff-role", "description": "give yourself the staff role"}
    ]}))
    .await
    .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    // Names are constrained, and a bad one is a 400 rather than a silent drop.
    let r = publish(json!({"commands": [{"name": "Not Allowed"}]})).await.unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // The bot is not in the space yet, so its commands are not advertised there.
    let invite: Value = s.post(&format!("/spaces/{}/invites", space.id), Some(&owner.access_token), json!({})).await.json().await.unwrap();
    s.post(&format!("/invites/{}", invite["code"].as_str().unwrap()), Some(&guest.access_token), json!({})).await;
    let before: Vec<Value> = s.http.get(&list_url).bearer_auth(&guest.access_token).sign(&s, &guest.access_token).send().await.unwrap().json().await.unwrap();
    assert!(before.is_empty(), "{before:?}");

    // Install it, and the menu is the bot's list with the bot's name on every row.
    let r = s.post(&format!("/spaces/{}/members", space.id), Some(&owner.access_token), json!({"username": s.u("helper")})).await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let after: Vec<Value> = s.http.get(&list_url).bearer_auth(&guest.access_token).sign(&s, &guest.access_token).send().await.unwrap().json().await.unwrap();
    assert_eq!(after.len(), 2, "{after:?}");
    assert_eq!(after[0]["name"], "kiss");
    assert_eq!(after[0]["description"], "kiss someone");
    assert_eq!(after[1]["name"], "grant-staff-role");
    assert_eq!(after[0]["bot_username"], s.u("helper"));
    assert_eq!(after[0]["bot_id"], json!(bot_id));

    // Membership is the gate: someone outside the space gets 404, not the list.
    let r = s.http.get(&list_url).bearer_auth(&outsider.access_token).sign(&s, &outsider.access_token).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}

/// Installing a bot stamps a role for it, as Discord does: named after the bot, holding exactly the
/// permissions the installer accepted, and locked so it can't be worn by a person, taken off the
/// bot, or deleted while the bot is here. `commands: false` keeps its slash menu out of that space.
#[tokio::test]
async fn bot_install_creates_a_locked_role() {
    let s = start().await;
    let owner = s.register("roledowner").await;
    let guest = s.register("roledguest").await;
    let space: SpaceOut = s.post("/spaces", Some(&owner.access_token), json!({"name": "Roles"})).await.json().await.unwrap();
    let invite: Value = s.post(&format!("/spaces/{}/invites", space.id), Some(&owner.access_token), json!({})).await.json().await.unwrap();
    s.post(&format!("/invites/{}", invite["code"].as_str().unwrap()), Some(&guest.access_token), json!({})).await;

    let bot: Value = s.post("/bots", Some(&owner.access_token), json!({"username": s.u("roley")})).await.json().await.unwrap();
    let bot_id = bot["id"].as_str().unwrap().to_string();
    let bot_token = bot["token"].as_str().unwrap().to_string();
    let bot_username = bot["username"].as_str().unwrap().to_string();

    // The bot has a slash menu before it is installed anywhere.
    let r = s
        .http
        .put(format!("{}/bots/{bot_id}/commands", s.base))
        .bearer_auth(&bot_token)
        .json(&json!({"commands": [{"name": "wave", "description": "say hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);

    // Install with two bits and the commands scope off.
    let r = s
        .post(
            &format!("/spaces/{}/members", space.id),
            Some(&owner.access_token),
            json!({"username": bot_username, "permissions": 1 | 256, "commands": false}),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let added: Value = r.json().await.unwrap();
    let role_id = added["role_id"].as_str().unwrap().to_string();
    assert_eq!(added["permissions"], json!(257));
    assert_eq!(added["commands"], json!(false));

    // The role is named after the bot and holds exactly what the installer accepted.
    let roles: Vec<Value> = s
        .http
        .get(format!("{}/spaces/{}/roles", s.base, space.id))
        .bearer_auth(&owner.access_token)
        .sign(&s, &owner.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_role = roles.iter().find(|r| r["id"] == json!(role_id)).expect("the bot's role");
    assert_eq!(bot_role["name"], json!(bot_username));
    assert_eq!(bot_role["permissions"], json!(257));

    // It is on the bot and nowhere else.
    let members: Vec<Value> = s
        .http
        .get(format!("{}/spaces/{}/members", s.base, space.id))
        .bearer_auth(&owner.access_token)
        .sign(&s, &owner.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_member = members.iter().find(|m| m["id"] == json!(bot_id)).expect("the bot is a member");
    assert_eq!(bot_member["role_ids"], json!([role_id]));

    // The install scope keeps its slash commands out of this space.
    let menu: Vec<Value> = s
        .http
        .get(format!("{}/spaces/{}/commands", s.base, space.id))
        .bearer_auth(&guest.access_token)
        .sign(&s, &guest.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(menu.is_empty(), "{menu:?}");

    // ...but the role cannot be laundered onto a person, taken off the bot, or deleted.
    let roles_url = |who: &str| format!("{}/spaces/{}/members/{}/roles", s.base, space.id, who);
    let r = s
        .http
        .put(roles_url(&guest.user_id.to_string()))
        .bearer_auth(&owner.access_token)
        .sign(&s, &owner.access_token)
        .json(&json!({"role_ids": [role_id]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let r = s
        .http
        .put(roles_url(&bot_id))
        .bearer_auth(&owner.access_token)
        .sign(&s, &owner.access_token)
        .json(&json!({"role_ids": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let r = s
        .http
        .delete(format!("{}/roles/{role_id}", s.base))
        .bearer_auth(&owner.access_token)
        .sign(&s, &owner.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // An installer can't grant what they don't hold: the guest only manages the space.
    let staff: Value = s
        .post(
            &format!("/spaces/{}/roles", space.id),
            Some(&owner.access_token),
            json!({"name": "installer", "permissions": 32}),
        )
        .await
        .json()
        .await
        .unwrap();
    let staff_id = staff["id"].as_str().unwrap().to_string();
    let r = s
        .http
        .put(roles_url(&guest.user_id.to_string()))
        .bearer_auth(&owner.access_token)
        .sign(&s, &owner.access_token)
        .json(&json!({"role_ids": [staff_id]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let other: Value = s.post("/bots", Some(&owner.access_token), json!({"username": s.u("kicky")})).await.json().await.unwrap();
    let r = s
        .post(
            &format!("/spaces/{}/members", space.id),
            Some(&guest.access_token),
            json!({"username": other["username"], "permissions": 512}),
        )
        .await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    // What they do hold is fine, and the default scope publishes the menu.
    let r = s
        .post(
            &format!("/spaces/{}/members", space.id),
            Some(&guest.access_token),
            json!({"username": other["username"], "permissions": 2}),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);

    // A bot that leaves takes its role with it; the space's own roles stay.
    let r = s
        .http
        .post(format!("{}/spaces/{}/leave", s.base, space.id))
        .bearer_auth(&bot_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let roles: Vec<Value> = s
        .http
        .get(format!("{}/spaces/{}/roles", s.base, space.id))
        .bearer_auth(&owner.access_token)
        .sign(&s, &owner.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!roles.iter().any(|r| r["id"] == json!(role_id)), "the bot's role is gone with it");
    assert!(roles.iter().any(|r| r["id"] == json!(staff_id)));
}
