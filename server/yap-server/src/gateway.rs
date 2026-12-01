//! WebSocket gateway. Lifecycle: connect -> Hello (10 s) -> Ready -> events.

use crate::AppState;
use crate::api;
use crate::auth::{self, AuthUser};
use axum::Router;
use axum::extract::State;
use axum::extract::ws::{Message as Ws, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout, timeout_at};
use yap_proto::v1::{self, ErrorCode, frame::Op};
use yap_proto::{MAX_FRAME_BYTES, PROTOCOL_VERSION, decode, encode};

pub fn routes() -> Router<AppState> {
    Router::new().route("/gateway", get(upgrade))
}

async fn upgrade(State(st): State<AppState>, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(MAX_FRAME_BYTES).max_frame_size(MAX_FRAME_BYTES).on_upgrade(move |s| run(st, s))
}

struct Conn {
    sink: futures_util::stream::SplitSink<WebSocket, Ws>,
    seq: u64,
}

impl Conn {
    async fn send(&mut self, op: Op) -> bool {
        self.seq += 1;
        self.sink.send(Ws::Binary(encode(self.seq, op).into())).await.is_ok()
    }

    async fn fail(mut self, code: ErrorCode, msg: &str) {
        self.send(err(code, msg, String::new())).await;
        let _ = self.sink.close().await;
    }
}

fn err(code: ErrorCode, message: &str, nonce: String) -> Op {
    Op::Error(v1::Error { code: code as i32, message: message.into(), nonce })
}

async fn hello(st: &AppState, stream: &mut futures_util::stream::SplitStream<WebSocket>) -> Option<AuthUser> {
    let first = timeout(Duration::from_secs(10), stream.next()).await.ok()??.ok()?;
    let Ws::Binary(b) = first else { return None };
    match decode(&b) {
        Ok((_, Op::Hello(h))) if h.protocol_version == PROTOCOL_VERSION => {
            // A session token, or a bot's own token. API keys stay REST-only, so they are not tried.
            let user = match auth::authenticate(st, &h.access_token).await {
                Ok(user) => user,
                Err(_) => crate::bots::authenticate(st, &h.access_token).await.ok()?,
            };
            // A session must sign its access token with the key it kept for itself, so a leaked
            // token cannot open a socket. A bot token is its own long-lived credential.
            if let Some(key) = user.proof_key {
                if !auth::proof_matches(&key, &h.access_token, &h.proof) {
                    return None;
                }
            }
            Some(user)
        }
        _ => None,
    }
}

async fn session_live(st: &AppState, family: &[u8]) -> bool {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sessions WHERE family = ? AND revoked = 0")
        .bind(family)
        .fetch_one(&st.db)
        .await
        .map(|n| n > 0)
        .unwrap_or(true) // DB hiccup: don't drop everyone
}

async fn run(st: AppState, socket: WebSocket) {
    let (sink, mut stream) = socket.split();
    let mut conn = Conn { sink, seq: 0 };
    let Some(user) = hello(&st, &mut stream).await else {
        return conn.fail(ErrorCode::Unauthorized, "Log in again.").await;
    };
    let spaces = match api::spaces_for(&st, user.id).await {
        Ok(s) => s,
        Err(_) => return conn.fail(ErrorCode::Internal, "Try again shortly.").await,
    };

    let (tx, mut rx) = mpsc::channel::<Arc<Op>>(crate::hub::QUEUE);
    let id = st.hub.register(user.id, tx);
    tracing::debug!(user = user.id, conn = id, "gateway connected");

    let profile = match api::profile_for(&st, user.id).await {
        Ok(p) => p,
        Err(_) => return conn.fail(ErrorCode::Internal, "Try again shortly.").await,
    };
    let (avatar, banner) = crate::images::hashes(&st, user.id).await;
    let ready = Op::Ready(v1::Ready {
        user: Some(v1::User {
            id: user.id as u64,
            username: user.username.clone(),
            display_name: profile.display_name,
            status: profile.status,
            color: profile.color as i32,
            bot: user.is_bot(),
            verified: user.is_bot() && api::is_verified_bot(&st, user.id).await,
            avatar,
            banner,
        }),
        spaces: spaces.iter().map(Into::into).collect(),
        heartbeat_ms: st.cfg.heartbeat.as_millis() as u32,
        voice: crate::voice::states_for(&st, &spaces.iter().map(|s| s.id).collect::<Vec<_>>()),
    });
    let grace = st.cfg.heartbeat.mul_f32(2.5);
    let mut deadline = Instant::now() + grace;

    if conn.send(ready).await {
        loop {
            tokio::select! {
                out = rx.recv() => match out {
                    Some(op) => if !conn.send((*op).clone()).await { break },
                    None => break, // hub dropped us (slow consumer)
                },
                inbound = timeout_at(deadline, stream.next()) => {
                    let Ok(Some(Ok(msg))) = inbound else { break };
                    let b = match msg {
                        Ws::Binary(b) => b,
                        Ws::Close(_) => break,
                        Ws::Ping(_) | Ws::Pong(_) => continue,
                        Ws::Text(_) => {
                            conn.send(err(ErrorCode::BadFrame, "Binary frames only.", String::new())).await;
                            break;
                        }
                    };
                    deadline = Instant::now() + grace;
                    match decode(&b) {
                        Ok((_, Op::Ping(p))) => {
                            let live = if user.is_bot() {
                                crate::bots::live(&st, user.id).await
                            } else {
                                session_live(&st, &user.family).await
                            };
                            if !live {
                                conn.send(err(ErrorCode::Unauthorized, "Session ended.", String::new())).await;
                                break;
                            }
                            if !conn.send(Op::Pong(v1::Pong { client_time_ms: p.client_time_ms })).await { break }
                        }
                        Ok((_, Op::SendMessage(m))) => {
                            let attachment = (m.attachment_id != 0).then_some(m.attachment_id as i64);
                            match api::post_message(&st, &user, m.channel_id as i64, &m.content, attachment).await {
                                Ok((msg, members)) => {
                                    let mut mine = v1::MessageCreate { message: Some((&msg).into()), nonce: m.nonce };
                                    let others = Arc::new(Op::MessageCreate(v1::MessageCreate { message: mine.message.clone(), nonce: String::new() }));
                                    st.hub.send_to(&members, others, Some(id));
                                    mine.nonce.truncate(64);
                                    if !conn.send(Op::MessageCreate(mine)).await { break }
                                }
                                Err((code, text)) => {
                                    let mut nonce = m.nonce;
                                    nonce.truncate(64);
                                    if !conn.send(err(code, text, nonce)).await { break }
                                }
                            }
                        }
                        Ok((_, Op::Typing(t))) => {
                            if !st.limits.check(&format!("typing:{}", user.id), crate::limit::TYPING) {
                                continue;
                            }
                            let cid = t.channel_id as i64;
                            match api::channel_access(&st, user.id, cid).await {
                                Ok(Some(space_id)) => {
                                    let op = Arc::new(Op::Typing(v1::Typing {
                                        channel_id: cid as u64,
                                        space_id: space_id as u64,
                                        user_id: user.id as u64,
                                        username: user.username.clone(),
                                    }));
                                    if let Ok(members) = api::member_ids(&st, space_id).await {
                                        st.hub.send_to(&members, op, Some(id));
                                    }
                                }
                                _ => continue,
                            }
                        }
                        Ok((_, Op::SetActivity(a))) => {
                            if !st.limits.check(&format!("activity:{}", user.id), crate::limit::ACTIVITY) {
                                continue;
                            }
                            let text: String = a.activity.chars().filter(|c| !c.is_control()).take(80).collect();
                            st.hub.set_activity(user.id, id, text.trim().to_owned());
                        }
                        Ok((_, op @ (Op::VoiceJoin(_) | Op::VoiceLeave(_) | Op::VoiceUpdate(_) | Op::VoiceSignal(_)))) => {
                            for out in crate::voice::handle(&st, id, &user, op).await {
                                if !conn.send(out).await { break }
                            }
                        }
                        Ok(_) => {
                            conn.send(err(ErrorCode::BadFrame, "Unexpected op.", String::new())).await;
                            break;
                        }
                        Err(e) => {
                            conn.send(err(ErrorCode::BadFrame, &e.to_string(), String::new())).await;
                            break;
                        }
                    }
                }
            }
        }
    }
    st.hub.unregister(user.id, id);
    crate::voice::leave(&st, id).await;
    let _ = conn.sink.close().await;
    tracing::debug!(user = user.id, conn = id, "gateway disconnected");
}
