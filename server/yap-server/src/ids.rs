//! Time-ordered 63-bit IDs: 41 bits ms since 2026-01-01, 22 bits sequence.

use std::sync::Mutex;

const EPOCH_MS: i64 = 1_767_225_600_000; // 2026-01-01T00:00:00Z
const SEQ_BITS: u32 = 22;

#[derive(Default)]
pub struct IdGen {
    last: Mutex<i64>,
}

impl IdGen {
    pub fn next(&self) -> i64 {
        let base = (crate::now_ms() - EPOCH_MS).max(0) << SEQ_BITS;
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        // Monotonic even if the clock steps back or >4M ids/ms are requested.
        let id = if base > *last { base } else { *last + 1 };
        *last = id;
        id
    }
}

pub fn created_ms(id: i64) -> i64 {
    (id >> SEQ_BITS) + EPOCH_MS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotonic_and_positive() {
        let g = IdGen::default();
        let mut prev = 0;
        for _ in 0..10_000 {
            let id = g.next();
            assert!(id > prev && id > 0);
            prev = id;
        }
        assert!((created_ms(prev) - crate::now_ms()).abs() < 5_000);
    }
}
