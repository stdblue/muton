//! Time limit shared by the network calls made while a `muton.net:within` callback runs (ADR-024).
//!
//! A callback runs entirely on the thread of its cell, so the limit is kept per thread and does not
//! reach cells running in parallel.

use std::cell::Cell;
use std::time::{Duration, Instant};

thread_local! {
    static LIMIT: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// When network calls of the running callback have to end; `None` outside `muton.net:within`.
pub(crate) fn current() -> Option<Instant> {
    LIMIT.get()
}

/// Restores the enclosing limit when dropped.
pub(crate) struct Guard(Option<Instant>);

/// Limits network calls on this thread to `ms` from now. An enclosing earlier limit stays in force.
pub(crate) fn enter(ms: u64) -> Guard {
    let outer = LIMIT.get();
    let own = Instant::now().checked_add(Duration::from_millis(ms));
    LIMIT.set(earliest(outer, own));
    Guard(outer)
}

impl Drop for Guard {
    fn drop(&mut self) {
        LIMIT.set(self.0);
    }
}

pub(crate) fn earliest(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}
