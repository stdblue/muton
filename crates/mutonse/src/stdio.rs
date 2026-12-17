//! Standard I/O (`stdin`, `stdout`, `stderr`) runtime support for `muton.stdio`.

use std::io::{self, BufRead, Cursor};
use std::sync::Mutex;

use crate::executor::RuntimeError;

/// Shared standard I/O context for a `mutonse` engine instance.
/// Uses OS `std::io::stdin()` by default, or an injected reader for deterministic testing.
pub struct StdioContext {
    custom_stdin: Mutex<Option<Box<dyn BufRead + Send>>>,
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
        }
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
