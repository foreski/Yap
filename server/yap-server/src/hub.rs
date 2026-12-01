//! Live gateway connections, indexed by user.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use tokio::sync::mpsc;
use yap_proto::v1::frame::Op;

/// Per-connection outbound queue depth. A client that falls this far behind is dropped.
pub const QUEUE: usize = 256;
/// REST-only clients (the Roblox overlay) heartbeat this often; presence expires shortly after.
const PRESENCE_TTL_MS: i64 = 90_000;

pub type Tx = mpsc::Sender<Arc<Op>>;

/// A REST heartbeat from a client that cannot hold the gateway (the Roblox overlay).
/// `place_id` is Roblox's place id as a decimal string, empty when unknown.
struct Presence {
    at: i64,
    activity: String,
    place_id: String,
}

#[derive(Default)]
pub struct Hub {
    next: AtomicU64,
    conns: RwLock<HashMap<i64, Vec<(u64, Tx)>>>,
    /// Voice sessions, keyed by connection id. See `crate::voice`.
    pub voice: RwLock<HashMap<u64, crate::voice::VoiceSess>>,
    /// user -> heartbeat. Ephemeral and in memory; never persisted.
    presence: RwLock<HashMap<i64, Presence>>,
    /// Activity published over the gateway, keyed by connection so one window closing does not
    /// clear what another set. Ephemeral, like presence.
    gw_activity: RwLock<HashMap<(i64, u64), String>>,
}

impl Hub {
    pub fn register(&self, user_id: i64, tx: Tx) -> u64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.conns.write().unwrap_or_else(|e| e.into_inner()).entry(user_id).or_default().push((id, tx));
        id
    }

    pub fn unregister(&self, user_id: i64, conn: u64) {
        let mut m = self.conns.write().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = m.get_mut(&user_id) {
            v.retain(|(c, _)| *c != conn);
            if v.is_empty() {
                m.remove(&user_id);
            }
        }
        drop(m);
        self.gw_activity.write().unwrap_or_else(|e| e.into_inner()).remove(&(user_id, conn));
    }

    /// What one gateway connection reports it is doing. Empty means nothing.
    pub fn set_activity(&self, user_id: i64, conn: u64, activity: String) {
        let mut m = self.gw_activity.write().unwrap_or_else(|e| e.into_inner());
        if activity.is_empty() {
            m.remove(&(user_id, conn));
        } else {
            m.insert((user_id, conn), activity);
        }
    }

    /// Deliver to every connection of these users. `except` gets nothing (it was sent a
    /// personalised copy). Full queues are closed so slow clients reconnect and refetch.
    pub fn send_to(&self, users: &[i64], op: Arc<Op>, except: Option<u64>) {
        let mut slow = vec![];
        {
            let m = self.conns.read().unwrap_or_else(|e| e.into_inner());
            for u in users {
                for (c, tx) in m.get(u).into_iter().flatten() {
                    if Some(*c) != except && tx.try_send(op.clone()).is_err() {
                        slow.push((*u, *c));
                    }
                }
            }
        }
        // Dropping the sender ends that connection's loop; the client reconnects and refetches.
        for (u, c) in slow {
            tracing::debug!(user = u, conn = c, "dropping slow gateway client");
            self.unregister(u, c);
        }
    }

    /// Deliver to one specific connection.
    pub fn send_conn(&self, user_id: i64, conn: u64, op: Arc<Op>) {
        let full = {
            let m = self.conns.read().unwrap_or_else(|e| e.into_inner());
            m.get(&user_id).into_iter().flatten().find(|(c, _)| *c == conn).is_some_and(|(_, tx)| tx.try_send(op).is_err())
        };
        if full {
            self.unregister(user_id, conn);
        }
    }

    /// True while this user has a gateway connection or a fresh REST heartbeat.
    pub fn is_online(&self, user_id: i64) -> bool {
        self.activity(user_id).is_some()
    }

    /// A live gateway socket specifically. A REST presence heartbeat (the Roblox overlay)
    /// does not count: it cannot carry a voice call or receive a desktop request.
    pub fn gateway_online(&self, user_id: i64) -> bool {
        self.conns.read().map(|m| m.get(&user_id).is_some_and(|v| !v.is_empty())).unwrap_or(false)
    }

    /// A fresh REST heartbeat specifically: the Roblox overlay, which polls for script runs.
    /// A gateway-only desktop does not count, because it cannot execute Lua.
    pub fn rest_online(&self, user_id: i64) -> bool {
        self.presence
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&user_id)
            .is_some_and(|p| crate::now_ms() - p.at < PRESENCE_TTL_MS)
    }

    /// Record a REST heartbeat for clients that cannot hold the gateway (Roblox executors).
    pub fn heartbeat(&self, user_id: i64, activity: String, place_id: String) {
        let now = crate::now_ms();
        let mut m = self.presence.write().unwrap_or_else(|e| e.into_inner());
        m.retain(|_, p| now - p.at < PRESENCE_TTL_MS * 4);
        m.insert(user_id, Presence { at: now, activity, place_id });
    }

    /// Sign-out/close: stop advertising this REST presence immediately.
    pub fn clear_presence(&self, user_id: i64) {
        self.presence.write().unwrap_or_else(|e| e.into_inner()).remove(&user_id);
    }

    /// This user's activity line while they are online: a fresh Roblox REST heartbeat first
    /// (it carries the place id), then whatever their newest gateway connection publishes.
    /// Empty means online with no activity (a normal gateway client).
    pub fn activity(&self, user_id: i64) -> Option<String> {
        let rest = self
            .presence
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&user_id)
            .filter(|p| crate::now_ms() - p.at < PRESENCE_TTL_MS)
            .map(|p| p.activity.clone())
            .filter(|a| !a.is_empty());
        if !self.gateway_online(user_id) {
            return rest;
        }
        let gw = self
            .gw_activity
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|((u, _), a)| *u == user_id && !a.is_empty())
            .max_by_key(|((_, c), _)| *c)
            .map(|(_, a)| a.clone());
        rest.or(gw).or(Some(String::new()))
    }

    /// The experience a REST client is in, while that heartbeat is fresh. `None` when the
    /// user is offline or did not send one; gateway clients never have a place id.
    pub fn place_id(&self, user_id: i64) -> Option<String> {
        let rest = self
            .presence
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&user_id)
            .filter(|p| crate::now_ms() - p.at < PRESENCE_TTL_MS)
            .map(|p| p.place_id.clone());
        if self.gateway_online(user_id) {
            Some(rest.unwrap_or_default())
        } else {
            rest
        }
    }

    pub fn online(&self) -> usize {
        self.conns.read().map(|m| m.values().map(Vec::len).sum()).unwrap_or(0)
    }
}
