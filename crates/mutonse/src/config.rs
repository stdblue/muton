//! Runtime configuration for the standalone `muton_se` execution server.
//!
//! Supports simple `key = value` configuration files (ignoring blank lines,
//! `#` comments, `//` comments, and optional `[section]` headers) with zero
//! external dependencies.
//!
//! Example `muton_se.conf`:
//! ```ini
//! engine_id = main_server
//! permanent = true
//! listen = 127.0.0.1:50051
//! mode = interpreter
//! state_file = .mutonse_state.bin
//! search_path = ./std, ./lib
//! peer = http://127.0.0.1:50052
//! load = ./init.mtn
//! ```

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::auth;
use crate::jit::ExecutionMode;

pub const DEFAULT_LISTEN_ADDR: &str = "127.0.0.1:50051";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeConfig {
    pub engine_id: Option<String>,
    pub permanent: bool,
    /// Optional explicit listen endpoint (`pipe://...`, `\\.\pipe\...`, `unix://...`, or `host:port`).
    /// When `None`, `--permanent` defaults to `pipe://muton_se_<engine_id>`.
    pub listen: Option<String>,
    pub mode: ExecutionMode,
    /// Explicit single state snapshot file (`--state <file>` / `state_file = <file>`).
    pub state_file: Option<String>,
    /// Explicit directory for per-engine state snapshots (`--state-dir <dir>` / `state_dir = <dir>`).
    pub state_dir: Option<String>,
    /// Disable startup state restore and shutdown auto-save (`--no-state` / `state_file = none`).
    pub no_state: bool,
    pub search_paths: Vec<String>,
    pub peers: Vec<String>,
    pub load_scripts: Vec<String>,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            engine_id: None,
            permanent: false,
            listen: None,
            mode: ExecutionMode::Interpreter,
            state_file: None,
            state_dir: None,
            no_state: false,
            search_paths: Vec::new(),
            peers: Vec::new(),
            load_scripts: Vec::new(),
        }
    }
}

impl RuntimeConfig {
    /// Load a `RuntimeConfig` from a `key = value` file.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref();
        let content = fs::read_to_string(path)
            .map_err(|e| format!("failed to read config '{}': {e}", path.display()))?;
        Self::parse_str(&content)
    }

    /// Parse a `RuntimeConfig` from a `key = value` string.
    pub fn parse_str(input: &str) -> Result<Self, String> {
        let mut cfg = Self::default();
        for (idx, raw) in input.lines().enumerate() {
            let line_no = idx + 1;
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.starts_with('#')
                || trimmed.starts_with("//")
                || (trimmed.starts_with('[') && trimmed.ends_with(']'))
            {
                continue;
            }
            let Some((k, v)) = trimmed.split_once('=') else {
                return Err(format!(
                    "config syntax error at line {line_no}: expected 'key = value'"
                ));
            };
            let key = k.trim().to_ascii_lowercase();
            let val = strip_quotes(v.trim());
            match key.as_str() {
                "engine_id" | "id" => {
                    if !val.is_empty() {
                        cfg.engine_id = Some(val.to_string());
                    }
                }
                "permanent" => match val.to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" => cfg.permanent = true,
                    "false" | "0" | "no" => cfg.permanent = false,
                    other => {
                        return Err(format!(
                            "config line {line_no}: invalid boolean '{other}' for 'permanent'"
                        ));
                    }
                },
                "listen" | "bind" => {
                    if val.is_empty() || val.eq_ignore_ascii_case("auto") {
                        cfg.listen = None;
                    } else {
                        cfg.listen = Some(val.to_string());
                    }
                }
                "mode" => match val.to_ascii_lowercase().as_str() {
                    "interpreter" | "interp" => cfg.mode = ExecutionMode::Interpreter,
                    "jit" | "llvm" | "llvm-jit" => cfg.mode = ExecutionMode::LlvmJit,
                    other => {
                        return Err(format!(
                            "config line {line_no}: unknown mode '{other}' (expected 'interpreter' or 'jit')"
                        ));
                    }
                },
                "state_file" | "state" => {
                    if val.is_empty()
                        || val.eq_ignore_ascii_case("none")
                        || val.eq_ignore_ascii_case("false")
                    {
                        cfg.no_state = true;
                        cfg.state_file = None;
                    } else {
                        cfg.no_state = false;
                        cfg.state_file = Some(val.to_string());
                    }
                }
                "state_dir" | "state_directory" => {
                    if val.is_empty() || val.eq_ignore_ascii_case("none") {
                        cfg.state_dir = None;
                    } else {
                        cfg.no_state = false;
                        cfg.state_dir = Some(val.to_string());
                    }
                }
                "search_path" | "search_paths" => {
                    for part in val.split(',') {
                        let p = strip_quotes(part.trim());
                        if !p.is_empty() {
                            cfg.search_paths.push(p.to_string());
                        }
                    }
                }
                "peer" | "peers" => {
                    for part in val.split(',') {
                        let p = strip_quotes(part.trim());
                        if !p.is_empty() {
                            cfg.peers.push(p.to_string());
                        }
                    }
                }
                "load" | "init" | "init_script" => {
                    if !val.is_empty() {
                        cfg.load_scripts.push(val.to_string());
                    }
                }
                other => {
                    return Err(format!(
                        "config line {line_no}: unknown setting '{other}'"
                    ));
                }
            }
        }
        Ok(cfg)
    }

    /// Resolve the effective state snapshot path for `engine_id` (ADR-006):
    /// 1. `--no-state` / `state_file = none` -> `None`
    /// 2. `--state <file>` / `state_file = <file>` -> exact path
    /// 3. `--state-dir <dir>` / `state_dir = <dir>` / `MUTON_STATE_DIR` -> `<dir>/<engine_id>.bin`
    /// 4. Default -> per-user state dir `<user_data_dir>/state/<engine_id>.bin`
    pub fn resolve_state_file(&self, engine_id: &str) -> Option<PathBuf> {
        if self.no_state {
            return None;
        }
        if let Some(ref explicit) = self.state_file {
            return Some(PathBuf::from(explicit));
        }
        if let Some(ref dir) = self.state_dir {
            return Some(auth::state_file_in_dir(Path::new(dir), engine_id));
        }
        if let Ok(env_dir) = env::var("MUTON_STATE_DIR") {
            let trimmed = env_dir.trim();
            if !trimmed.is_empty() {
                return Some(auth::state_file_in_dir(Path::new(trimmed), engine_id));
            }
        }
        Some(auth::default_state_file_path(engine_id))
    }
}

fn strip_quotes(s: &str) -> &str {
    let bytes = s.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_runtime_config_file_format() {
        let raw = r#"
            # muton_se runtime config
            [server]
            engine_id = "prod_node_1"
            permanent = true
            listen = 0.0.0.0:50051
            mode = jit
            state_file = none
            search_path = ./std, ./custom_libs
            peer = http://127.0.0.1:50052
            load = ./boot.mtn
        "#;
        let cfg = RuntimeConfig::parse_str(raw).unwrap();
        assert_eq!(cfg.engine_id.as_deref(), Some("prod_node_1"));
        assert!(cfg.permanent);
        assert_eq!(cfg.listen.as_deref(), Some("0.0.0.0:50051"));
        assert_eq!(cfg.mode, ExecutionMode::LlvmJit);
        assert_eq!(cfg.state_file, None);
        assert!(cfg.no_state);
        assert_eq!(cfg.resolve_state_file("prod_node_1"), None);
        assert_eq!(cfg.search_paths, vec!["./std", "./custom_libs"]);
        assert_eq!(cfg.peers, vec!["http://127.0.0.1:50052"]);
        assert_eq!(cfg.load_scripts, vec!["./boot.mtn"]);
    }

    #[test]
    fn resolve_state_file_precedence_and_isolation() {
        let mut cfg = RuntimeConfig::default();
        let p_a = cfg.resolve_state_file("e_alpha").unwrap();
        let p_b = cfg.resolve_state_file("e_beta").unwrap();
        assert_ne!(p_a, p_b);
        assert!(p_a.ends_with("e_alpha.bin"));
        assert!(p_b.ends_with("e_beta.bin"));

        cfg.state_dir = Some("custom_states".to_string());
        let p_dir = cfg.resolve_state_file("e_alpha").unwrap();
        assert_eq!(p_dir, PathBuf::from("custom_states").join("e_alpha.bin"));

        cfg.state_file = Some("explicit.bin".to_string());
        assert_eq!(
            cfg.resolve_state_file("e_alpha").unwrap(),
            PathBuf::from("explicit.bin")
        );

        cfg.no_state = true;
        assert_eq!(cfg.resolve_state_file("e_alpha"), None);
    }
}
