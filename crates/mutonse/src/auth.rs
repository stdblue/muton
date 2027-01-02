//! Runtime user principal, role, local admin token authentication, and
//! per-user runtime/state directory management (ADR-006 Phase 1).

use std::collections::hash_map::RandomState;
use std::env;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Authorization role of a principal acting on a `mutonse` engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// OS user that launched the `muton_se` instance (full administrative rights).
    Owner,
    /// Explicit administrator (e.g. via admin token / elevated privilege).
    Admin,
    /// Regular non-admin user (reserved for Phase 2/3 capability & ACL checks).
    User,
    /// Remote peer `mutonse` node communicating over the object mesh.
    Peer,
}

impl Role {
    pub fn is_admin(self) -> bool {
        matches!(self, Role::Owner | Role::Admin)
    }
}

/// Authenticated identity executing an operation on `mutonse`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    /// Identity string (e.g. `os:miyajima`; Phase 3 extends to `mtls:...`, etc.).
    pub id: String,
    pub role: Role,
}

impl Principal {
    /// Construct the launching OS user principal with `Role::Owner`.
    pub fn current_os_owner() -> Self {
        Self {
            id: format!("os:{}", detect_os_username()),
            role: Role::Owner,
        }
    }

    pub fn is_admin(&self) -> bool {
        self.role.is_admin()
    }
}

/// Detect the current OS username from standard environment variables.
pub fn detect_os_username() -> String {
    for key in ["USERNAME", "USER", "LOGNAME"] {
        if let Ok(val) = env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    "unknown".to_string()
}

/// Base per-user data directory for `muton`:
/// - If `MUTON_DATA_DIR` is set, uses that path (useful for tests/containers).
/// - Windows: `%LOCALAPPDATA%\muton` (fallback: `%USERPROFILE%\.muton`)
/// - Unix: `$HOME/.muton`
pub fn user_data_dir() -> PathBuf {
    if let Ok(override_dir) = env::var("MUTON_DATA_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }

    #[cfg(windows)]
    {
        if let Ok(local_app_data) = env::var("LOCALAPPDATA") {
            let trimmed = local_app_data.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("muton");
            }
        }
        if let Ok(profile) = env::var("USERPROFILE") {
            let trimmed = profile.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join(".muton");
            }
        }
        env::temp_dir().join("muton")
    }

    #[cfg(not(windows))]
    {
        if let Ok(home) = env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join(".muton");
            }
        }
        env::temp_dir().join("muton")
    }
}

/// Default profile name used when `--profile` is omitted.
pub const DEFAULT_PROFILE_NAME: &str = "default";

/// Per-user runtime directory for admin tokens (`<base>/run`).
pub fn run_dir() -> PathBuf {
    user_data_dir().join("run")
}

/// Per-user default state serialization directory (`<base>/state`).
pub fn default_state_dir() -> PathBuf {
    user_data_dir().join("state")
}

/// Per-user engine launch profiles directory (`<base>/profiles`).
pub fn profiles_dir() -> PathBuf {
    user_data_dir().join("profiles")
}

/// Per-user event logs directory (`<base>/logs`).
pub fn logs_dir() -> PathBuf {
    user_data_dir().join("logs")
}

/// Sanitize an engine ID for safe single-segment filename use.
fn safe_filename_segment(engine_id: &str) -> String {
    engine_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Path to the per-engine admin token file (`<base>/run/<engine_id>.token`).
pub fn token_file_path(engine_id: &str) -> PathBuf {
    run_dir().join(format!("{}.token", safe_filename_segment(engine_id)))
}

/// Path to the default state snapshot file for an engine inside `dir` (`<dir>/<engine_id>.bin`).
pub fn state_file_in_dir(dir: &Path, engine_id: &str) -> PathBuf {
    dir.join(format!("{}.bin", safe_filename_segment(engine_id)))
}

/// Path to the per-user default state snapshot file (`<base>/state/<engine_id>.bin`).
pub fn default_state_file_path(engine_id: &str) -> PathBuf {
    state_file_in_dir(&default_state_dir(), engine_id)
}

/// Path to a named launch profile (`<base>/profiles/<name>.conf`).
pub fn profile_file_path(name: &str) -> PathBuf {
    profiles_dir().join(format!("{}.conf", safe_filename_segment(name)))
}

/// Path to the per-engine event log file (`<base>/logs/<engine_id>.log`).
pub fn default_log_file_path(engine_id: &str) -> PathBuf {
    logs_dir().join(format!("{}.log", safe_filename_segment(engine_id)))
}

/// List all saved profile names in `<base>/profiles/` (sorted alphabetically).
pub fn list_profiles() -> Vec<String> {
    let dir = profiles_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("conf") {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                if !stem.is_empty() {
                    names.push(stem.to_string());
                }
            }
        }
    }
    names.sort();
    names
}

/// Ensure a directory exists with owner-only permissions (`0700` on Unix).
pub fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir)
        .map_err(|e| format!("failed to create directory '{}': {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Restrict a file to owner-only read/write permissions (`0600` on Unix).
pub fn restrict_file_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

/// Generate a cryptographically random 256-bit (64 hex char) admin token.
pub fn generate_admin_token() -> String {
    let mut bytes = [0u8; 32];
    if !fill_os_random(&mut bytes) {
        // Fallback mixing multiple entropy sources if OS CSPRNG is unavailable.
        let pid = std::process::id() as u64;
        for chunk in bytes.chunks_mut(8) {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            let mut h = RandomState::new().build_hasher();
            h.write_u64(nanos);
            h.write_u64(pid);
            let v = h.finish().to_le_bytes();
            chunk.copy_from_slice(&v[..chunk.len()]);
        }
    }
    let mut hex = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

#[cfg(windows)]
pub(crate) fn fill_os_random(buf: &mut [u8]) -> bool {
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(
            h_algorithm: *mut std::ffi::c_void,
            pb_buffer: *mut u8,
            cb_buffer: u32,
            dw_flags: u32,
        ) -> i32;
    }
    // SAFETY: `buf` is a valid writable byte slice of length `buf.len()` (32 bytes).
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    status == 0
}

#[cfg(unix)]
pub(crate) fn fill_os_random(buf: &mut [u8]) -> bool {
    use std::io::Read;
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        f.read_exact(buf).is_ok()
    } else {
        false
    }
}

#[cfg(not(any(windows, unix)))]
pub(crate) fn fill_os_random(_buf: &mut [u8]) -> bool {
    false
}

/// Write the admin token for `engine_id` to `<base>/run/<engine_id>.token` (owner-only).
pub fn write_token_file(engine_id: &str, token: &str) -> Result<PathBuf, String> {
    let base = user_data_dir();
    ensure_private_dir(&base)?;
    let dir = run_dir();
    ensure_private_dir(&dir)?;
    let path = token_file_path(engine_id);
    fs::write(&path, format!("{token}\n"))
        .map_err(|e| format!("failed to write token file '{}': {e}", path.display()))?;
    restrict_file_permissions(&path);
    Ok(path)
}

/// Read the local admin token for `engine_id`, if present and readable by the current user.
pub fn read_token_file(engine_id: &str) -> Option<String> {
    let path = token_file_path(engine_id);
    let content = fs::read_to_string(path).ok()?;
    let trimmed = content.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Remove the admin token file for `engine_id` (best-effort cleanup on shutdown).
pub fn remove_token_file(engine_id: &str) {
    let _ = fs::remove_file(token_file_path(engine_id));
}

/// Resolve the admin token a client should send to `engine_id`:
/// 1. Explicit `--token` argument
/// 2. `MUTON_ADMIN_TOKEN` environment variable
/// 3. Local per-user token file (`<base>/run/<engine_id>.token`)
pub fn resolve_client_token(engine_id: &str, explicit: Option<&str>) -> Option<String> {
    if let Some(tok) = explicit {
        let trimmed = tok.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Ok(env_tok) = env::var("MUTON_ADMIN_TOKEN") {
        let trimmed = env_tok.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    read_token_file(engine_id)
}

/// Constant-time string equality check for token verification.
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_tokens_are_64_hex_chars_and_unique() {
        let t1 = generate_admin_token();
        let t2 = generate_admin_token();
        assert_eq!(t1.len(), 64);
        assert_eq!(t2.len(), 64);
        assert!(t1.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(t1, t2);
        assert!(constant_time_eq(&t1, &t1));
        assert!(!constant_time_eq(&t1, &t2));
    }
}
