//! Copy-on-write working memory over a shared immutable `ObjectGraph` snapshot (`Track 3`).
//!
//! Reads consult `overlay` first and fall back to `base`. Writes and deletes touch only
//! `overlay`, so blocks executing over a large `ObjectGraph` never clone the full `BTreeMap`,
//! and `try` / `retry` rollback snapshots only clone the small per-block `overlay`.

use std::collections::BTreeMap;
use std::ops::Bound;
use std::sync::Arc;

use crate::value::Value;

#[derive(Debug, Clone)]
pub struct WorkingMemory {
    base: Arc<BTreeMap<String, Value>>,
    overlay: BTreeMap<String, Option<Value>>,
}

impl WorkingMemory {
    pub fn from_arc(base: Arc<BTreeMap<String, Value>>) -> Self {
        Self {
            base,
            overlay: BTreeMap::new(),
        }
    }

    pub fn from_map(map: BTreeMap<String, Value>) -> Self {
        Self {
            base: Arc::new(map),
            overlay: BTreeMap::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        if self.overlay.is_empty() {
            return self.base.is_empty();
        }
        if self.overlay.values().any(Option::is_some) {
            return false;
        }
        self.base
            .keys()
            .all(|k| matches!(self.overlay.get(k), Some(None)))
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        match self.overlay.get(key) {
            Some(opt) => opt.as_ref(),
            None => self.base.get(key),
        }
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        if !self.overlay.contains_key(key) {
            let val = self.base.get(key)?.clone();
            self.overlay.insert(key.to_string(), Some(val));
        }
        self.overlay.get_mut(key).and_then(Option::as_mut)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    pub fn insert(&mut self, key: String, val: Value) -> Option<Value> {
        let prev_base = if !self.overlay.contains_key(&key) {
            self.base.get(&key).cloned()
        } else {
            None
        };
        match self.overlay.insert(key, Some(val)) {
            Some(opt) => opt,
            None => prev_base,
        }
    }

    pub fn remove(&mut self, key: &str) -> Option<Value> {
        if self.base.contains_key(key) {
            match self.overlay.insert(key.to_string(), None) {
                Some(opt) => opt,
                None => self.base.get(key).cloned(),
            }
        } else {
            self.overlay.remove(key).flatten()
        }
    }

    pub fn entry_or_insert(&mut self, key: String, default: Value) -> &mut Value {
        if !self.overlay.contains_key(&key) {
            let init = self.base.get(&key).cloned().unwrap_or(default);
            self.overlay.insert(key.clone(), Some(init));
            return self
                .overlay
                .get_mut(&key)
                .and_then(Option::as_mut)
                .expect("just inserted Some");
        }
        let slot = self.overlay.get_mut(&key).expect("checked contains_key");
        if slot.is_none() {
            *slot = Some(default);
        }
        slot.as_mut().expect("just set Some")
    }

    pub fn extend<I: IntoIterator<Item = (String, Value)>>(&mut self, iter: I) {
        for (k, v) in iter {
            self.insert(k, v);
        }
    }

    /// True if any live key starts with `prefix` (O(log N) in `BTreeMap`).
    pub fn has_prefix(&self, prefix: &str) -> bool {
        let start = Bound::Included(prefix);
        if self
            .overlay
            .range::<str, _>((start, Bound::Unbounded))
            .take_while(|(k, _)| k.starts_with(prefix))
            .any(|(_, v)| v.is_some())
        {
            return true;
        }
        self.base
            .range::<str, _>((start, Bound::Unbounded))
            .take_while(|(k, _)| k.starts_with(prefix))
            .any(|(k, _)| !matches!(self.overlay.get(k), Some(None)))
    }

    pub fn has_key_or_prefix(&self, key: &str, prefix_dot: &str) -> bool {
        self.contains_key(key) || self.has_prefix(prefix_dot)
    }

    /// Return all live keys starting with `prefix` in sorted order.
    pub fn keys_with_prefix(&self, prefix: &str) -> Vec<String> {
        let start = Bound::Included(prefix);
        if self.overlay.is_empty() {
            return self
                .base
                .range::<str, _>((start, Bound::Unbounded))
                .take_while(|(k, _)| k.starts_with(prefix))
                .map(|(k, _)| k.clone())
                .collect();
        }
        let mut out = Vec::new();
        let mut bi = self
            .base
            .range::<str, _>((start, Bound::Unbounded))
            .take_while(|(k, _)| k.starts_with(prefix))
            .peekable();
        let mut oi = self
            .overlay
            .range::<str, _>((start, Bound::Unbounded))
            .take_while(|(k, _)| k.starts_with(prefix))
            .peekable();
        loop {
            match (bi.peek(), oi.peek()) {
                (Some((bk, _)), Some((ok, ov))) => match bk.cmp(ok) {
                    std::cmp::Ordering::Less => {
                        out.push((*bk).clone());
                        bi.next();
                    }
                    std::cmp::Ordering::Greater => {
                        if ov.is_some() {
                            out.push((*ok).clone());
                        }
                        oi.next();
                    }
                    std::cmp::Ordering::Equal => {
                        if ov.is_some() {
                            out.push((*ok).clone());
                        }
                        bi.next();
                        oi.next();
                    }
                },
                (Some((bk, _)), None) => {
                    out.push((*bk).clone());
                    bi.next();
                }
                (None, Some((ok, ov))) => {
                    if ov.is_some() {
                        out.push((*ok).clone());
                    }
                    oi.next();
                }
                (None, None) => break,
            }
        }
        out
    }

    /// Return all live `(key, Value)` entries in half-open range `[start, end)` in sorted order.
    pub fn entries_in_range(&self, start: &str, end: Option<&str>) -> Vec<(String, Value)> {
        let end_bound = end.map_or(Bound::Unbounded, Bound::Excluded);
        let bounds = (Bound::Included(start), end_bound);
        if self.overlay.is_empty() {
            return self
                .base
                .range::<str, _>(bounds)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
        }
        let mut out = Vec::new();
        let mut bi = self.base.range::<str, _>(bounds).peekable();
        let mut oi = self.overlay.range::<str, _>(bounds).peekable();
        loop {
            match (bi.peek(), oi.peek()) {
                (Some((bk, bv)), Some((ok, ov))) => match bk.cmp(ok) {
                    std::cmp::Ordering::Less => {
                        out.push(((*bk).clone(), (*bv).clone()));
                        bi.next();
                    }
                    std::cmp::Ordering::Greater => {
                        if let Some(v) = ov {
                            out.push(((*ok).clone(), v.clone()));
                        }
                        oi.next();
                    }
                    std::cmp::Ordering::Equal => {
                        if let Some(v) = ov {
                            out.push(((*ok).clone(), v.clone()));
                        }
                        bi.next();
                        oi.next();
                    }
                },
                (Some((bk, bv)), None) => {
                    out.push(((*bk).clone(), (*bv).clone()));
                    bi.next();
                }
                (None, Some((ok, ov))) => {
                    if let Some(v) = ov {
                        out.push(((*ok).clone(), v.clone()));
                    }
                    oi.next();
                }
                (None, None) => break,
            }
        }
        out
    }

    /// Return all live `(key, Value)` entries starting with `prefix` in sorted order.
    pub fn entries_with_prefix(&self, prefix: &str) -> Vec<(String, Value)> {
        let start = Bound::Included(prefix);
        if self.overlay.is_empty() {
            return self
                .base
                .range::<str, _>((start, Bound::Unbounded))
                .take_while(|(k, _)| k.starts_with(prefix))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
        }
        let mut out = Vec::new();
        let mut bi = self
            .base
            .range::<str, _>((start, Bound::Unbounded))
            .take_while(|(k, _)| k.starts_with(prefix))
            .peekable();
        let mut oi = self
            .overlay
            .range::<str, _>((start, Bound::Unbounded))
            .take_while(|(k, _)| k.starts_with(prefix))
            .peekable();
        loop {
            match (bi.peek(), oi.peek()) {
                (Some((bk, bv)), Some((ok, ov))) => match bk.cmp(ok) {
                    std::cmp::Ordering::Less => {
                        out.push(((*bk).clone(), (*bv).clone()));
                        bi.next();
                    }
                    std::cmp::Ordering::Greater => {
                        if let Some(v) = ov {
                            out.push(((*ok).clone(), v.clone()));
                        }
                        oi.next();
                    }
                    std::cmp::Ordering::Equal => {
                        if let Some(v) = ov {
                            out.push(((*ok).clone(), v.clone()));
                        }
                        bi.next();
                        oi.next();
                    }
                },
                (Some((bk, bv)), None) => {
                    out.push(((*bk).clone(), (*bv).clone()));
                    bi.next();
                }
                (None, Some((ok, ov))) => {
                    if let Some(v) = ov {
                        out.push(((*ok).clone(), v.clone()));
                    }
                    oi.next();
                }
                (None, None) => break,
            }
        }
        out
    }

    /// Return all live keys (used only in cold diagnostic paths like error hints).
    pub fn all_keys(&self) -> Vec<String> {
        self.keys_with_prefix("")
    }

    /// Remove `exact` and any keys starting with `prefix_dot`.
    pub fn remove_exact_and_prefix(&mut self, exact: &str, prefix_dot: &str) {
        let mut to_remove = self.keys_with_prefix(prefix_dot);
        if self.contains_key(exact) {
            to_remove.push(exact.to_string());
        }
        for k in to_remove {
            self.remove(&k);
        }
    }

    /// Materialize a full `BTreeMap` snapshot (cold path only: `:serialize`, contract checks).
    pub fn materialize(&self) -> BTreeMap<String, Value> {
        let mut out = (*self.base).clone();
        for (k, v) in &self.overlay {
            match v {
                Some(val) => {
                    out.insert(k.clone(), val.clone());
                }
                None => {
                    out.remove(k);
                }
            }
        }
        out
    }

    /// Number of overlay entries (for tests/diagnostics).
    #[cfg(test)]
    pub fn overlay_len(&self) -> usize {
        self.overlay.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_keeps_base_shared_and_preserves_value_semantics() {
        let mut base = BTreeMap::new();
        for i in 0..100 {
            base.insert(format!("k.{i}"), Value::Int(i));
        }
        let shared = Arc::new(base);
        let mut wm = WorkingMemory::from_arc(Arc::clone(&shared));
        assert_eq!(wm.overlay_len(), 0);
        assert_eq!(Arc::strong_count(&shared), 2);

        // Write & delete touch only the overlay; base snapshot stays untouched.
        assert_eq!(wm.insert("k.0".into(), Value::Int(999)), Some(Value::Int(0)));
        assert_eq!(wm.remove("k.1"), Some(Value::Int(1)));
        assert_eq!(wm.insert("k.200".into(), Value::Int(200)), None);
        assert_eq!(wm.overlay_len(), 3);
        assert_eq!(shared.get("k.0"), Some(&Value::Int(0)));
        assert_eq!(shared.get("k.1"), Some(&Value::Int(1)));
        assert_eq!(shared.get("k.200"), None);

        // Merged reads and prefix queries reflect overlay accurately.
        assert_eq!(wm.get("k.0"), Some(&Value::Int(999)));
        assert_eq!(wm.get("k.1"), None);
        assert_eq!(wm.get("k.200"), Some(&Value::Int(200)));
        assert_eq!(wm.keys_with_prefix("k.").len(), 100); // 100 - 1 deleted + 1 inserted

        // Rollback snapshot shares `base` in O(1) and isolates later writes.
        let snap = wm.clone();
        wm.insert("k.0".into(), Value::Int(1234));
        assert_eq!(snap.get("k.0"), Some(&Value::Int(999)));
        assert_eq!(wm.get("k.0"), Some(&Value::Int(1234)));
        assert_eq!(Arc::strong_count(&shared), 3);
    }
}
