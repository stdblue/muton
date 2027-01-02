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
use crate::event_log::LogLevel;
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
    /// Undo history limit (`--history-limit <n>` / `history_limit = <n>`). `0` means no limit,
    /// `None` the default of `object_graph::DEFAULT_MAX_HISTORY` (ADR-027).
    pub history_limit: Option<usize>,
    /// Disable startup state restore and shutdown auto-save (`--no-state` / `state_file = none`).
    pub no_state: bool,
    /// Optional explicit log level (`off|error|warn|info|debug|trace`).
    pub log_level: Option<LogLevel>,
    /// Verbose mode shorthand (raises default log level to `debug` and echoes to stderr).
    pub verbose: bool,
    /// Explicit event log file path (`--log-file <path>` / `log_file = <path>`).
    pub log_file: Option<String>,
    /// Disable log file writing (`log_file = none`).
    pub no_log_file: bool,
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
            history_limit: None,
            no_state: false,
            log_level: None,
            verbose: false,
            log_file: None,
            no_log_file: false,
            search_paths: Vec::new(),
            peers: Vec::new(),
            load_scripts: Vec::new(),
        }
    }
}

impl RuntimeConfig {
    /// Apply `history_limit` to `engine`, if it is set.
    pub fn apply_history_limit(&self, engine: &crate::Engine) {
        if let Some(n) = self.history_limit {
            engine.set_max_history((n > 0).then_some(n));
        }
    }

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
                "history_limit" => {
                    if !val.is_empty() {
                        cfg.history_limit = Some(
                            parse_history_limit(val)
                                .map_err(|e| format!("config line {line_no}: {e}"))?,
                        );
                    }
                }
                "log_level" | "loglevel" => {
                    if !val.is_empty() {
                        cfg.log_level = Some(
                            LogLevel::parse(val)
                                .map_err(|e| format!("config line {line_no}: {e}"))?,
                        );
                    }
                }
                "verbose" => match val.to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" => cfg.verbose = true,
                    "false" | "0" | "no" => cfg.verbose = false,
                    other => {
                        return Err(format!(
                            "config line {line_no}: invalid boolean '{other}' for 'verbose'"
                        ));
                    }
                },
                "log_file" | "logfile" => {
                    if val.is_empty()
                        || val.eq_ignore_ascii_case("none")
                        || val.eq_ignore_ascii_case("false")
                    {
                        cfg.no_log_file = true;
                        cfg.log_file = None;
                    } else {
                        cfg.no_log_file = false;
                        cfg.log_file = Some(val.to_string());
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

    /// Resolve effective `LogLevel`:
    /// explicit `log_level` > `verbose` (`debug`) > `MUTON_LOG_LEVEL` env > `info`.
    pub fn resolve_log_level(&self) -> LogLevel {
        if let Some(lv) = self.log_level {
            return lv;
        }
        if self.verbose {
            return LogLevel::Debug;
        }
        if let Ok(env_lv) = env::var("MUTON_LOG_LEVEL") {
            if let Ok(parsed) = LogLevel::parse(&env_lv) {
                return parsed;
            }
        }
        LogLevel::Info
    }

    /// Resolve effective event log file path (`None` if disabled or one-shot without explicit `--log-file`).
    pub fn resolve_log_file(&self, engine_id: &str, is_permanent: bool) -> Option<PathBuf> {
        if self.no_log_file {
            return None;
        }
        if let Some(ref explicit) = self.log_file {
            return Some(PathBuf::from(explicit));
        }
        if is_permanent {
            return Some(auth::default_log_file_path(engine_id));
        }
        None
    }

    /// Load an existing named profile from `<user_data_dir>/profiles/<name>.conf`.
    pub fn from_profile(name: &str) -> Result<Self, String> {
        let path = auth::profile_file_path(name);
        Self::from_file(&path)
    }

    /// Load `<user_data_dir>/profiles/<name>.conf`, or create it with a newly generated
    /// unique `engine_id` and `permanent = false` if it does not yet exist.
    /// Returns `(config, created)`.
    pub fn load_or_create_profile(name: &str) -> Result<(Self, bool), String> {
        let path = auth::profile_file_path(name);
        if path.is_file() {
            let mut cfg = Self::from_file(&path)?;
            if cfg.engine_id.is_none() {
                cfg.engine_id = Some(crate::Engine::generate_id());
                cfg.save_profile(name)?;
            }
            return Ok((cfg, false));
        }
        let cfg = Self {
            engine_id: Some(crate::Engine::generate_id()),
            permanent: false,
            ..Self::default()
        };
        cfg.save_profile(name)?;
        Ok((cfg, true))
    }

    /// Persist this `RuntimeConfig` to `<user_data_dir>/profiles/<name>.conf`.
    pub fn save_profile(&self, name: &str) -> Result<PathBuf, String> {
        let base = auth::user_data_dir();
        auth::ensure_private_dir(&base)?;
        let dir = auth::profiles_dir();
        auth::ensure_private_dir(&dir)?;
        let path = auth::profile_file_path(name);
        fs::write(&path, self.to_conf_string())
            .map_err(|e| format!("failed to write profile '{}': {e}", path.display()))?;
        auth::restrict_file_permissions(&path);
        Ok(path)
    }

    /// Serialize this `RuntimeConfig` into `key = value` profile format.
    pub fn to_conf_string(&self) -> String {
        use std::fmt::Write;
        let mut out = String::new();
        writeln!(out, "# muton engine launch profile").unwrap();
        if let Some(ref id) = self.engine_id {
            writeln!(out, "engine_id = {id}").unwrap();
        }
        writeln!(out, "permanent = {}", self.permanent).unwrap();
        if let Some(ref listen) = self.listen {
            writeln!(out, "listen = {listen}").unwrap();
        }
        let mode_str = match self.mode {
            ExecutionMode::Interpreter => "interpreter",
            ExecutionMode::LlvmJit => "jit",
        };
        writeln!(out, "mode = {mode_str}").unwrap();
        if self.no_state {
            writeln!(out, "state_file = none").unwrap();
        } else if let Some(ref sf) = self.state_file {
            writeln!(out, "state_file = {sf}").unwrap();
        }
        if let Some(ref sd) = self.state_dir {
            writeln!(out, "state_dir = {sd}").unwrap();
        }
        if let Some(n) = self.history_limit {
            writeln!(out, "history_limit = {n}").unwrap();
        }
        if let Some(lv) = self.log_level {
            writeln!(out, "log_level = {}", lv.as_str()).unwrap();
        }
        if self.verbose {
            writeln!(out, "verbose = true").unwrap();
        }
        if self.no_log_file {
            writeln!(out, "log_file = none").unwrap();
        } else if let Some(ref lf) = self.log_file {
            writeln!(out, "log_file = {lf}").unwrap();
        }
        if !self.search_paths.is_empty() {
            writeln!(out, "search_path = {}", self.search_paths.join(", ")).unwrap();
        }
        if !self.peers.is_empty() {
            writeln!(out, "peer = {}", self.peers.join(", ")).unwrap();
        }
        for script in &self.load_scripts {
            writeln!(out, "load = {script}").unwrap();
        }
        out
    }
}

/// Value of `--history-limit` / `history_limit`: a number of history entries, `0` for no limit.
pub fn parse_history_limit(val: &str) -> Result<usize, String> {
    val.parse().map_err(|_| {
        format!("invalid history limit '{val}' (expected a number of entries, or 0 for no limit)")
    })
}

/// Find the profile name associated with `engine_id`, if any.
pub fn find_profile_by_engine_id(engine_id: &str) -> Option<String> {
    for name in auth::list_profiles() {
        if let Ok(cfg) = RuntimeConfig::from_profile(&name) {
            if cfg.engine_id.as_deref() == Some(engine_id) {
                return Some(name);
            }
        }
    }
    None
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

    #[test]
    fn profile_to_conf_string_roundtrip() {
        let orig = RuntimeConfig {
            engine_id: Some("e_1234567890abcdef".to_string()),
            permanent: true,
            listen: Some("127.0.0.1:50051".to_string()),
            mode: ExecutionMode::LlvmJit,
            state_file: None,
            state_dir: Some("./states".to_string()),
            no_state: false,
            log_level: Some(LogLevel::Debug),
            verbose: true,
            log_file: Some("./muton.log".to_string()),
            no_log_file: false,
            search_paths: vec!["./std".to_string(), "./lib".to_string()],
            peers: vec!["http://127.0.0.1:50052".to_string()],
            load_scripts: vec!["./boot.mtn".to_string()],
            history_limit: Some(250),
        };
        let serialized = orig.to_conf_string();
        let parsed = RuntimeConfig::parse_str(&serialized).unwrap();
        assert_eq!(parsed, orig);
    }

    #[test]
    fn load_or_create_profile_and_reverse_lookup() {
        let unique = format!("test_prof_{}", crate::Engine::generate_id());
        let path = auth::profile_file_path(&unique);
        let _ = fs::remove_file(&path);

        let (cfg1, created1) = RuntimeConfig::load_or_create_profile(&unique).unwrap();
        assert!(created1);
        assert!(!cfg1.permanent);
        let id = cfg1.engine_id.clone().expect("auto-generated engine_id");

        let (cfg2, created2) = RuntimeConfig::load_or_create_profile(&unique).unwrap();
        assert!(!created2);
        assert_eq!(cfg2.engine_id.as_deref(), Some(id.as_str()));

        assert!(auth::list_profiles().contains(&unique));
        assert_eq!(find_profile_by_engine_id(&id).as_deref(), Some(unique.as_str()));

        let _ = fs::remove_file(&path);
    }
}
