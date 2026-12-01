//! In-memory token-bucket rate limiting, keyed per bucket kind + subject.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

#[derive(Clone, Copy, Debug)]
pub struct Rule {
    /// Max burst.
    pub burst: f64,
    /// Tokens refilled per second.
    pub per_sec: f64,
}

/// Login/register attempts per IP: burst 10, then 1 per 6 s.
pub const AUTH: Rule = Rule { burst: 10.0, per_sec: 1.0 / 6.0 };
/// Messages per user: burst 10, then 5/s.
pub const MESSAGE: Rule = Rule { burst: 10.0, per_sec: 5.0 };
/// Voice join/state updates per user: burst 20, then 8/s (speaking toggles).
pub const VOICE: Rule = Rule { burst: 20.0, per_sec: 8.0 };
/// WebRTC signaling per user: burst 100 (ICE candidates come in bursts), then 30/s.
pub const SIGNAL: Rule = Rule { burst: 100.0, per_sec: 30.0 };
/// Typing notices per user: at most one every few seconds; clients also throttle locally.
pub const TYPING: Rule = Rule { burst: 3.0, per_sec: 0.35 };
/// Activity updates per user: clients send on change and refresh about once a minute.
pub const ACTIVITY: Rule = Rule { burst: 6.0, per_sec: 0.5 };
/// Script runs handed to the Roblox overlay per user: burst 5, then one every 2 s.
pub const SCRIPT: Rule = Rule { burst: 5.0, per_sec: 0.5 };
/// Profile picture / banner uploads per user: burst 5, then one a minute.
pub const IMAGE: Rule = Rule { burst: 5.0, per_sec: 1.0 / 60.0 };
/// Pictures shared in messages: burst 10, then one every 2 s. Sharing is a chat action, not
/// a profile change, so it gets its own, looser bucket.
pub const ATTACHMENT: Rule = Rule { burst: 10.0, per_sec: 0.5 };
/// Other REST calls per user: burst 60, then 20/s.
pub const API: Rule = Rule { burst: 60.0, per_sec: 20.0 };

#[derive(Default)]
pub struct Limits {
    buckets: Mutex<HashMap<String, (f64, Instant)>>,
}

impl Limits {
    /// Returns true if allowed (and consumes one token).
    pub fn check(&self, key: &str, rule: Rule) -> bool {
        let now = Instant::now();
        let mut m = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        if m.len() > 100_000 {
            // Drop full buckets so memory stays bounded under key churn.
            m.retain(|_, (t, at)| *t + now.duration_since(*at).as_secs_f64() * rule.per_sec < rule.burst);
        }
        let (tokens, at) = m.entry(key.to_owned()).or_insert((rule.burst, now));
        *tokens = (*tokens + now.duration_since(*at).as_secs_f64() * rule.per_sec).min(rule.burst);
        *at = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn burst_then_block() {
        let l = Limits::default();
        let r = Rule { burst: 3.0, per_sec: 0.0 };
        assert!(l.check("a", r) && l.check("a", r) && l.check("a", r));
        assert!(!l.check("a", r));
        assert!(l.check("b", r), "keys are independent");
    }
}
