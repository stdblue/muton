use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};

use muton_lang::ir::{LockMode, LockTarget};

#[derive(Debug, Default)]
struct LockEntry {
    /// Exclusive write lock count (0 or 1)
    exclusive_write: usize,
    /// Strict (Read/Write/Ref) lock count (0 or 1)
    strict: usize,
    /// Intention lock count from `unwarded` child variable locks
    intention: usize,
}

impl LockEntry {
    fn is_empty(&self) -> bool {
        self.exclusive_write == 0 && self.strict == 0 && self.intention == 0
    }
}

#[derive(Debug, Clone)]
enum AcquiredKind {
    ExclusiveWrite(String),
    Strict(String),
    Intention(String),
}

/// Deadlock-free hierarchical lock manager supporting `warding`, `unwarded`, and `strict`.
#[derive(Debug, Default)]
pub struct LockManager {
    table: Mutex<HashMap<String, LockEntry>>,
    cvar: Condvar,
}

impl LockManager {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Number of distinct paths currently holding any lock (for diagnostics/leak tests).
    pub fn active_lock_count(&self) -> usize {
        self.table.lock().expect("lock table poisoned").len()
    }

    /// Atomically acquire all lock targets for a block (blocking via Condvar until all are available).
    pub fn acquire(self: &Arc<Self>, targets: &[LockTarget]) -> LockGuard {
        let mut requested = Vec::new();
        for t in targets {
            if !t.warding {
                let parent = parent_boundary(&t.target_path);
                if parent != t.target_path {
                    requested.push(AcquiredKind::Intention(parent));
                }
            }
            match t.mode {
                LockMode::Write => requested.push(AcquiredKind::ExclusiveWrite(t.target_path.clone())),
                LockMode::Strict => requested.push(AcquiredKind::Strict(t.target_path.clone())),
            }
        }

        let mut table = self.table.lock().expect("lock table poisoned");
        while !can_acquire_all(&table, &requested) {
            table = self.cvar.wait(table).expect("lock table poisoned");
        }

        for req in &requested {
            match req {
                AcquiredKind::ExclusiveWrite(p) => {
                    table.entry(p.clone()).or_default().exclusive_write += 1;
                }
                AcquiredKind::Strict(p) => {
                    table.entry(p.clone()).or_default().strict += 1;
                }
                AcquiredKind::Intention(p) => {
                    table.entry(p.clone()).or_default().intention += 1;
                }
            }
        }

        LockGuard {
            manager: Arc::clone(self),
            acquired: requested,
        }
    }

    /// Non-strict Read path: returns immediately unless any target path or its parent boundary
    /// is currently held under a `strict` lock.
    pub fn wait_if_strict_locked(&self, read_paths: &[String]) {
        if read_paths.is_empty() {
            return;
        }
        let mut table = self.table.lock().expect("lock table poisoned");
        while read_paths.iter().any(|p| is_strict_locked(&table, p)) {
            table = self.cvar.wait(table).expect("lock table poisoned");
        }
    }

    fn release(&self, acquired: &[AcquiredKind]) {
        let mut table = self.table.lock().expect("lock table poisoned");
        for req in acquired {
            let path = match req {
                AcquiredKind::ExclusiveWrite(p) => {
                    if let Some(e) = table.get_mut(p) {
                        e.exclusive_write = e.exclusive_write.saturating_sub(1);
                    }
                    p
                }
                AcquiredKind::Strict(p) => {
                    if let Some(e) = table.get_mut(p) {
                        e.strict = e.strict.saturating_sub(1);
                    }
                    p
                }
                AcquiredKind::Intention(p) => {
                    if let Some(e) = table.get_mut(p) {
                        e.intention = e.intention.saturating_sub(1);
                    }
                    p
                }
            };
            if table.get(path).is_some_and(LockEntry::is_empty) {
                table.remove(path);
            }
        }
        self.cvar.notify_all();
    }
}

pub struct LockGuard {
    manager: Arc<LockManager>,
    acquired: Vec<AcquiredKind>,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        if !self.acquired.is_empty() {
            self.manager.release(&self.acquired);
        }
    }
}

fn can_acquire_all(table: &HashMap<String, LockEntry>, requested: &[AcquiredKind]) -> bool {
    for req in requested {
        match req {
            AcquiredKind::ExclusiveWrite(p) | AcquiredKind::Strict(p) => {
                if let Some(e) = table.get(p) {
                    if e.exclusive_write > 0 || e.strict > 0 || e.intention > 0 {
                        return false;
                    }
                }
            }
            AcquiredKind::Intention(p) => {
                if let Some(e) = table.get(p) {
                    if e.exclusive_write > 0 || e.strict > 0 {
                        return false;
                    }
                }
            }
        }
    }
    true
}

fn is_strict_locked(table: &HashMap<String, LockEntry>, path: &str) -> bool {
    if table.get(path).is_some_and(|e| e.strict > 0) {
        return true;
    }
    let parent = parent_boundary(path);
    if parent != path && table.get(&parent).is_some_and(|e| e.strict > 0) {
        return true;
    }
    false
}

fn parent_boundary(path: &str) -> String {
    match path.rsplit_once('.') {
        Some((p, _)) if !p.is_empty() => p.to_string(),
        _ => path.to_string(),
    }
}
