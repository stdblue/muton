//! Hybrid Logical Clock (HLC, packed into a single `u64`) and deterministic 64-bit ETag.
//!
//! Layout of `u64` HLC:
//!   `[ upper 48 bits: Unix timestamp in milliseconds ][ lower 16 bits: logical counter ]`
//!
//! - Never overflows in practice (48-bit ms lasts until year 10,889 CE; 65,536 ticks/ms).
//! - Survives restarts without persisting sequence counters (anchored to physical wall clock).
//! - Total order across distributed nodes via `(hlc, origin_engine_id)`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::value::Value;

const LOGICAL_MASK: u64 = 0xFFFF;

fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
        & 0x0000_FFFF_FFFF_FFFF
}

#[derive(Debug)]
pub struct HlcClock {
    last: AtomicU64,
}

impl Default for HlcClock {
    fn default() -> Self {
        Self::new()
    }
}

impl HlcClock {
    pub fn new() -> Self {
        Self {
            last: AtomicU64::new(wall_ms() << 16),
        }
    }

    /// Generate a strictly monotonically increasing HLC timestamp for a local write event.
    pub fn tick(&self) -> u64 {
        let now_phys = wall_ms();
        loop {
            let prev = self.last.load(Ordering::Acquire);
            let prev_phys = prev >> 16;
            let prev_cnt = prev & LOGICAL_MASK;
            let next = if now_phys > prev_phys {
                now_phys << 16
            } else {
                let next_cnt = prev_cnt.saturating_add(1);
                if next_cnt > LOGICAL_MASK {
                    (prev_phys + 1) << 16
                } else {
                    (prev_phys << 16) | next_cnt
                }
            };
            if self
                .last
                .compare_exchange_weak(prev, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return next;
            }
        }
    }

    /// Advance the local clock upon observing a remote event timestamp.
    pub fn observe(&self, remote_hlc: u64) -> u64 {
        let now_phys = wall_ms();
        let rem_phys = remote_hlc >> 16;
        let rem_cnt = remote_hlc & LOGICAL_MASK;
        loop {
            let prev = self.last.load(Ordering::Acquire);
            let prev_phys = prev >> 16;
            let prev_cnt = prev & LOGICAL_MASK;
            let max_phys = now_phys.max(prev_phys).max(rem_phys);
            let next = if max_phys == prev_phys && max_phys == rem_phys {
                (max_phys << 16) | (prev_cnt.max(rem_cnt).saturating_add(1) & LOGICAL_MASK)
            } else if max_phys == prev_phys {
                (max_phys << 16) | (prev_cnt.saturating_add(1) & LOGICAL_MASK)
            } else if max_phys == rem_phys {
                (max_phys << 16) | (rem_cnt.saturating_add(1) & LOGICAL_MASK)
            } else {
                max_phys << 16
            };
            if self
                .last
                .compare_exchange_weak(prev, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return next;
            }
        }
    }
}

/// Deterministic LWW total-order comparison: returns `true` iff `(cand_hlc, cand_origin)`
/// is strictly newer than `(cur_hlc, cur_origin)`.
pub fn is_newer(cand_hlc: u64, cand_origin: &str, cur_hlc: u64, cur_origin: &str) -> bool {
    (cand_hlc, cand_origin) > (cur_hlc, cur_origin)
}

/// Deterministic 64-bit FNV-1a content hash (ETag) for a value and its frozen flag.
/// Returns a non-zero u64 (0 is reserved to mean "no CAS check").
pub fn compute_etag(value: Option<&Value>, is_frozen: bool) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    fn feed(h: &mut u64, bytes: &[u8]) {
        for &b in bytes {
            *h ^= b as u64;
            *h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    fn feed_val(h: &mut u64, v: &Value) {
        match v {
            Value::Void => feed(h, &[0]),
            Value::Bool(b) => feed(h, &[1, u8::from(*b)]),
            Value::Int(n) => {
                feed(h, &[2]);
                feed(h, &n.to_le_bytes());
            }
            Value::Float(f) => {
                feed(h, &[3]);
                feed(h, &f.to_bits().to_le_bytes());
            }
            Value::String(s) => {
                feed(h, &[4]);
                feed(h, &(s.len() as u64).to_le_bytes());
                feed(h, s.as_bytes());
            }
            Value::Array(items) => {
                feed(h, &[5]);
                feed(h, &(items.len() as u64).to_le_bytes());
                for item in items.iter() {
                    feed_val(h, item);
                }
            }
            Value::Byte(b) => feed(h, &[6, *b]),
            Value::Bytes(items) => {
                feed(h, &[7]);
                feed(h, &(items.len() as u64).to_le_bytes());
                feed(h, items);
            }
        }
    }

    feed(&mut h, &[u8::from(is_frozen)]);
    match value {
        Some(v) => {
            feed(&mut h, &[1]);
            feed_val(&mut h, v);
        }
        None => feed(&mut h, &[0]),
    }
    if h == 0 {
        1
    } else {
        h
    }
}
