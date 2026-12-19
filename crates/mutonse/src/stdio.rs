//! Standard I/O (`stdin`, `stdout`, `stderr`) runtime support for `muton.stdio`.

use std::io::{self, BufRead, Cursor, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use crate::executor::RuntimeError;

/// Shared standard I/O context for a `mutonse` engine instance.
/// Uses OS `std::io::stdin()` by default, or an injected reader for deterministic testing.
pub struct StdioContext {
    custom_stdin: Mutex<Option<Box<dyn BufRead + Send>>>,
    /// When true (e.g. `muton_cli run`), writes to `stdout`/`stderr` are flushed immediately (#13).
    live_stream: AtomicBool,
    stdout_lock: Mutex<()>,
    stderr_lock: Mutex<()>,
}

impl Default for StdioContext {
    fn default() -> Self {
        Self::new()
    }
}

impl StdioContext {
    pub fn new() -> Self {
        Self {
            custom_stdin: Mutex::new(None),
            live_stream: AtomicBool::new(false),
            stdout_lock: Mutex::new(()),
            stderr_lock: Mutex::new(()),
        }
    }

    /// Enable immediate unbuffered writing and flushing to process `stdout` / `stderr` (#13).
    pub fn enable_live_stream(&self) {
        self.live_stream.store(true, Ordering::Release);
    }

    /// Returns whether immediate process `stdout` / `stderr` streaming is enabled.
    pub fn is_live_stream(&self) -> bool {
        self.live_stream.load(Ordering::Acquire)
    }

    /// Emit text to process `stdout` immediately (mutex-serialized per write) if live mode is enabled.
    pub fn emit_stdout(&self, s: &str) {
        if s.is_empty() || !self.live_stream.load(Ordering::Acquire) {
            return;
        }
        let _guard = self.stdout_lock.lock().expect("stdout lock poisoned");
        let mut out = io::stdout().lock();
        let _ = out.write_all(s.as_bytes());
        let _ = out.flush();
    }

    /// Emit text to process `stderr` immediately (mutex-serialized per write) if live mode is enabled.
    pub fn emit_stderr(&self, s: &str) {
        if s.is_empty() || !self.live_stream.load(Ordering::Acquire) {
            return;
        }
        let _guard = self.stderr_lock.lock().expect("stderr lock poisoned");
        let mut err = io::stderr().lock();
        let _ = err.write_all(s.as_bytes());
        let _ = err.flush();
    }

    /// Inject an in-memory `stdin` buffer (useful for tests or embedded engines).
    pub fn set_stdin_str(&self, input: impl Into<String>) {
        let cursor = Cursor::new(input.into().into_bytes());
        *self.custom_stdin.lock().expect("stdin mutex poisoned") = Some(Box::new(cursor));
    }

    /// Read a single line from `stdin` (including trailing newline).
    /// Returns `Ok(None)` on EOF.
    pub fn read_line(&self) -> Result<Option<String>, RuntimeError> {
        let mut guard = self.custom_stdin.lock().expect("stdin mutex poisoned");
        let mut buf = String::new();
        let n = if let Some(reader) = guard.as_mut() {
            reader
                .read_line(&mut buf)
                .map_err(|e| RuntimeError::new(format!("stdin read failed: {e}")))?
        } else {
            io::stdin()
                .read_line(&mut buf)
                .map_err(|e| RuntimeError::new(format!("stdin read failed: {e}")))?
        };
        if n == 0 {
            Ok(None)
        } else {
            Ok(Some(buf))
        }
    }

    /// Check whether `stdin` has reached EOF without consuming buffered bytes (ADR-011).
    pub fn is_eof(&self) -> Result<bool, RuntimeError> {
        let mut guard = self.custom_stdin.lock().expect("stdin mutex poisoned");
        if let Some(reader) = guard.as_mut() {
            let buf = reader
                .fill_buf()
                .map_err(|e| RuntimeError::new(format!("stdin eof check failed: {e}")))?;
            Ok(buf.is_empty())
        } else {
            let stdin = io::stdin();
            let mut lock = stdin.lock();
            let buf = lock
                .fill_buf()
                .map_err(|e| RuntimeError::new(format!("stdin eof check failed: {e}")))?;
            Ok(buf.is_empty())
        }
    }

    /// Read all remaining lines from `stdin` into a `Vec<String>` (preserving trailing newlines, ADR-011).
    pub fn read_all_lines(&self) -> Result<Vec<String>, RuntimeError> {
        let mut lines = Vec::new();
        while let Some(line) = self.read_line()? {
            lines.push(line);
        }
        Ok(lines)
    }
}
