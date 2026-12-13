//! Lightweight, zero-dependency structured event logger for `mutonse` (Issue #5).
//!
//! Records engine lifecycle, authentication, mesh/peer, and execution events into:
//! 1. An in-memory ring buffer (default 512 entries) queryable via `:logs [N]`.
//! 2. An optional per-engine log file (`<user_data_dir>/logs/<engine_id>.log`).
//! 3. Optional `stderr` echoing when `--verbose` is enabled.

use std::collections::VecDeque;
use std::fmt;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::auth;

const DEFAULT_RING_CAPACITY: usize = 512;

/// Ordered verbosity level for `mutonse` event logging.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Off = 0,
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
    Trace = 5,
}

impl LogLevel {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "quiet" => Ok(LogLevel::Off),
            "error" | "err" => Ok(LogLevel::Error),
            "warn" | "warning" => Ok(LogLevel::Warn),
            "info" => Ok(LogLevel::Info),
            "debug" | "verbose" => Ok(LogLevel::Debug),
            "trace" => Ok(LogLevel::Trace),
            other => Err(format!(
                "unknown log level '{other}' (expected off|error|warn|info|debug|trace)"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LogLevel::Off => "off",
            LogLevel::Error => "error",
            LogLevel::Warn => "warn",
            LogLevel::Info => "info",
            LogLevel::Debug => "debug",
            LogLevel::Trace => "trace",
        }
    }

    fn tag(self) -> &'static str {
        match self {
            LogLevel::Off => "OFF",
            LogLevel::Error => "ERROR",
            LogLevel::Warn => "WARN",
            LogLevel::Info => "INFO",
            LogLevel::Debug => "DEBUG",
            LogLevel::Trace => "TRACE",
        }
    }
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

struct LoggerInner {
    level: LogLevel,
    echo_stderr: bool,
    log_file: Option<PathBuf>,
    ring: VecDeque<String>,
    capacity: usize,
}

/// Thread-safe event logger embedded in each `Engine`.
pub struct EventLogger {
    inner: Mutex<LoggerInner>,
}

impl EventLogger {
    pub fn new(level: LogLevel) -> Self {
        Self {
            inner: Mutex::new(LoggerInner {
                level,
                echo_stderr: false,
                log_file: None,
                ring: VecDeque::with_capacity(64),
                capacity: DEFAULT_RING_CAPACITY,
            }),
        }
    }

    pub fn set_level(&self, level: LogLevel) {
        self.inner.lock().expect("event_log poisoned").level = level;
    }

    pub fn level(&self) -> LogLevel {
        self.inner.lock().expect("event_log poisoned").level
    }

    pub fn set_echo_stderr(&self, echo: bool) {
        self.inner.lock().expect("event_log poisoned").echo_stderr = echo;
    }

    pub fn set_log_file(&self, path: Option<PathBuf>) -> Result<(), String> {
        if let Some(ref p) = path {
            if let Some(parent) = p.parent() {
                if !parent.as_os_str().is_empty() {
                    auth::ensure_private_dir(parent)?;
                }
            }
        }
        self.inner.lock().expect("event_log poisoned").log_file = path;
        Ok(())
    }

    pub fn log_file(&self) -> Option<PathBuf> {
        self.inner
            .lock()
            .expect("event_log poisoned")
            .log_file
            .clone()
    }

    /// Record an event if `level <= configured_level`.
    pub fn log(&self, level: LogLevel, category: &str, message: impl AsRef<str>) {
        if level == LogLevel::Off {
            return;
        }
        let mut guard = self.inner.lock().expect("event_log poisoned");
        if level > guard.level {
            return;
        }
        let ts = format_utc_timestamp();
        let line = format!("{ts} [{}] [{category}] {}", level.tag(), message.as_ref());

        if guard.ring.len() >= guard.capacity {
            guard.ring.pop_front();
        }
        guard.ring.push_back(line.clone());

        if guard.echo_stderr {
            eprintln!("{line}");
        }
        if let Some(ref path) = guard.log_file {
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(f, "{line}");
                auth::restrict_file_permissions(path);
            }
        }
    }

    /// Return up to the latest `limit` formatted event lines from the in-memory ring buffer.
    pub fn recent(&self, limit: usize) -> Vec<String> {
        let guard = self.inner.lock().expect("event_log poisoned");
        let len = guard.ring.len();
        let skip = len.saturating_sub(limit);
        guard.ring.iter().skip(skip).cloned().collect()
    }
}

/// Format current system time as `YYYY-MM-DDTHH:MM:SS.mmmZ` (UTC) without external dependencies.
fn format_utc_timestamp() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs();
    let millis = dur.subsec_millis();

    let days = (total_secs / 86_400) as i64;
    let rem = total_secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;

    // Howard Hinnant's civil-from-days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}.{millis:03}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_logger_filters_by_level_and_writes_ring_and_file() {
        let logger = EventLogger::new(LogLevel::Info);
        let log_path = std::env::temp_dir().join(format!(
            "muton_event_log_test_{}.log",
            crate::Engine::generate_id()
        ));
        let _ = std::fs::remove_file(&log_path);
        logger.set_log_file(Some(log_path.clone())).unwrap();

        logger.log(LogLevel::Debug, "exec", "should_be_filtered");
        logger.log(LogLevel::Info, "lifecycle", "engine started");
        logger.log(LogLevel::Warn, "auth", "invalid token");

        let lines = logger.recent(10);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("[INFO] [lifecycle] engine started"));
        assert!(lines[1].contains("[WARN] [auth] invalid token"));

        let file_content = std::fs::read_to_string(&log_path).unwrap();
        assert!(file_content.contains("[INFO] [lifecycle] engine started"));
        assert!(!file_content.contains("should_be_filtered"));

        let _ = std::fs::remove_file(&log_path);
    }
}
