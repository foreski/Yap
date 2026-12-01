//! Voice signaling. Audio never passes through the server: clients form a WebRTC full mesh
//! (DTLS-SRTP, end-to-end encrypted), relayed through TURN so peers don't learn each other's
//! IPs. The server tracks who is in which voice channel and relays call setup between them.

use crate::api;
use crate::auth::AuthUser;
use crate::{AppState, now_ms};
use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use std::sync::Arc;
use yap_proto::v1::{self, ErrorCode, frame::Op};

/// Full mesh: every participant uploads one stream per peer, so keep calls small.
pub const MAX_PER_CHANNEL: usize = 8;
pub const MAX_SIGNAL_BYTES: usize = 16 * 1024;
const TURN_TTL_SECS: i64 = 6 * 3600;

#[derive(Clone, Debug)]
pub struct VoiceSess {
    pub user_id: i64,
    pub username: String,
    pub channel_id: i64,
    pub space_id: i64,
    pub muted: bool,
    pub deafened: bool,
    pub speaking: bool,
}

impl VoiceSess {
    fn member(&self) -> v1::VoiceMember {
        v1::VoiceMember {
            user_id: self.user_id as u64,
            username: self.username.clone(),
            muted: self.muted,
            deafened: self.deafened,
            speaking: self.speaking,
        }
    }
}

fn err(code: ErrorCode, message: &str) -> Op {
    Op::Error(v1::Error { code: code as i32, message: message.into(), nonce: String::new() })
}

pub fn configured(st: &AppState) -> bool {
    st.cfg.voice_direct || (!st.cfg.turn_urls.is_empty() && st.cfg.turn_secret.is_some())
}

/// coturn "REST API" credentials: username = "<expiry>:<user id>", password = base64(HMAC-SHA1(secret, username)).
fn ice_servers(st: &AppState, user_id: i64) -> Vec<v1::IceServer> {
    let (Some(secret), false) = (&st.cfg.turn_secret, st.cfg.turn_urls.is_empty()) else { return vec![] };
    let username = format!("{}:{user_id}", now_ms() / 1000 + TURN_TTL_SECS);
    let mut mac = Hmac::<sha1::Sha1>::new_from_slice(secret.as_bytes()).expect("hmac key");
    mac.update(username.as_bytes());
    let credential = base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
    vec![v1::IceServer { urls: st.cfg.turn_urls.clone(), username, credential }]
}

pub fn state_of(st: &AppState, channel_id: i64, space_id: i64) -> v1::VoiceState {
    let v = st.hub.voice.read().unwrap_or_else(|e| e.into_inner());
    let mut members: Vec<_> = v.values().filter(|s| s.channel_id == channel_id).map(VoiceSess::member).collect();
    members.sort_by_key(|m| m.user_id);
    v1::VoiceState { channel_id: channel_id as u64, space_id: space_id as u64, members }
}

/// Current voice states for these spaces (for Ready).
pub fn states_for(st: &AppState, space_ids: &[i64]) -> Vec<v1::VoiceState> {
    let mut chans: Vec<(i64, i64)> = {
        let v = st.hub.voice.read().unwrap_or_else(|e| e.into_inner());
        v.values().filter(|s| space_ids.contains(&s.space_id)).map(|s| (s.channel_id, s.space_id)).collect()
    };
    chans.sort();
    chans.dedup();
    chans.into_iter().map(|(c, s)| state_of(st, c, s)).collect()
}

async fn broadcast(st: &AppState, channel_id: i64, space_id: i64) {
    let Ok(members) = api::member_ids(st, space_id).await else { return };
    st.hub.send_to(&members, Arc::new(Op::VoiceState(state_of(st, channel_id, space_id))), None);
}

/// The channel is gone: end everyone's session in it. There is nothing left to show, so no
/// VoiceState goes out; clients end the call when they see ChannelDelete.
pub fn channel_gone(st: &AppState, channel_id: i64) {
    st.hub.voice.write().unwrap_or_else(|e| e.into_inner()).retain(|_, s| s.channel_id != channel_id);
}

/// Drop this connection's voice session (disconnect or explicit leave).
pub async fn leave(st: &AppState, conn: u64) {
    let gone = st.hub.voice.write().unwrap_or_else(|e| e.into_inner()).remove(&conn);
    if let Some(s) = gone {
        broadcast(st, s.channel_id, s.space_id).await;
    }
}

/// Handle a voice op from `conn`. Returns frames for this connection only;
/// everything else goes out through the hub.
pub async fn handle(st: &AppState, conn: u64, user: &AuthUser, op: Op) -> Vec<Op> {
    match op {
        Op::VoiceJoin(j) => join(st, conn, user, j.channel_id as i64).await,
        Op::VoiceLeave(_) => {
            leave(st, conn).await;
            vec![]
        }
        Op::VoiceUpdate(u) => {
            if !st.limits.check(&format!("voice:{}", user.id), crate::limit::VOICE) {
                return vec![err(ErrorCode::RateLimited, "Slow down a bit.")];
            }
            let changed = {
                let mut v = st.hub.voice.write().unwrap_or_else(|e| e.into_inner());
                v.get_mut(&conn).map(|s| {
                    s.muted = u.muted;
                    s.deafened = u.deafened;
                    s.speaking = u.speaking && !u.muted;
                    (s.channel_id, s.space_id)
                })
            };
            if let Some((c, s)) = changed {
                broadcast(st, c, s).await;
            }
            vec![]
        }
        Op::VoiceSignal(sig) => signal(st, conn, user, sig),
        _ => vec![err(ErrorCode::BadFrame, "Unexpected op.")],
    }
}

async fn join(st: &AppState, conn: u64, user: &AuthUser, channel_id: i64) -> Vec<Op> {
    if !configured(st) {
        return vec![err(ErrorCode::Forbidden, "Voice isn't set up on this server yet.")];
    }
    if !st.limits.check(&format!("voice:{}", user.id), crate::limit::VOICE) {
        return vec![err(ErrorCode::RateLimited, "Slow down a bit.")];
    }
    let space_id = match api::voice_channel_access(st, user.id, channel_id).await {
        Ok(Some(s)) => s,
        Ok(None) => return vec![err(ErrorCode::NotFound, "No such voice channel.")],
        Err(_) => return vec![err(ErrorCode::Internal, "Try again shortly.")],
    };
    // One voice session per user: joining here ends any other (other channel or other device).
    let (old, members) = {
        let mut v = st.hub.voice.write().unwrap_or_else(|e| e.into_inner());
        let others = v.values().filter(|s| s.channel_id == channel_id && s.user_id != user.id).count();
        if others >= MAX_PER_CHANNEL {
            return vec![err(ErrorCode::Forbidden, "That voice channel is full (8 max).")];
        }
        let old: Vec<(u64, VoiceSess)> = v.iter().filter(|(_, s)| s.user_id == user.id).map(|(c, s)| (*c, s.clone())).collect();
        for (c, _) in &old {
            v.remove(c);
        }
        let members: Vec<v1::VoiceMember> = v.values().filter(|s| s.channel_id == channel_id).map(VoiceSess::member).collect();
        v.insert(
            conn,
            VoiceSess { user_id: user.id, username: user.username.clone(), channel_id, space_id, muted: false, deafened: false, speaking: false },
        );
        (old, members)
    };
    for (_, s) in &old {
        if s.channel_id != channel_id {
            broadcast(st, s.channel_id, s.space_id).await;
        }
    }
    broadcast(st, channel_id, space_id).await;
    let ice_servers = ice_servers(st, user.id);
    let relay_only = !ice_servers.is_empty();
    vec![Op::VoiceJoined(v1::VoiceJoined { channel_id: channel_id as u64, ice_servers, relay_only, members })]
}

fn signal(st: &AppState, conn: u64, user: &AuthUser, sig: v1::VoiceSignal) -> Vec<Op> {
    if !matches!(sig.kind.as_str(), "offer" | "answer" | "candidate") || sig.payload.len() > MAX_SIGNAL_BYTES {
        return vec![err(ErrorCode::Invalid, "Bad voice signal.")];
    }
    if !st.limits.check(&format!("signal:{}", user.id), crate::limit::SIGNAL) {
        return vec![err(ErrorCode::RateLimited, "Slow down a bit.")];
    }
    // Only between two members of the same voice channel.
    let target = {
        let v = st.hub.voice.read().unwrap_or_else(|e| e.into_inner());
        let Some(me) = v.get(&conn) else { return vec![err(ErrorCode::Forbidden, "Join the voice channel first.")] };
        v.iter()
            .find(|(_, s)| s.user_id == sig.to_user_id as i64 && s.channel_id == me.channel_id)
            .map(|(c, s)| (*c, s.user_id))
    };
    let Some((tconn, tuser)) = target else { return vec![err(ErrorCode::NotFound, "They're not in this call.")] };
    let out = v1::VoiceSignal { to_user_id: tuser as u64, kind: sig.kind, payload: sig.payload, from_user_id: user.id as u64 };
    st.hub.send_conn(tuser, tconn, Arc::new(Op::VoiceSignal(out)));
    vec![]
}
