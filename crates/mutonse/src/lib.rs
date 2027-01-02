//! muton script engine (`mutonse`)
//!
//! Runtime environment for muton : The Multi-Threaded Object Notation.

mod admin_ls;
pub mod auth;
pub(crate) mod codec;
pub mod config;
pub mod event_log;
pub mod executor;
pub mod hlc;
pub mod http_client;
pub mod jit;
mod key_path;
pub mod lock;
pub mod mesh;
pub mod native;
mod net_limit;
pub mod object_graph;
pub mod pb;
mod remote_access;
pub mod scheduler;
pub mod serializer;
mod state_file;
pub mod stdio;
pub mod value;
pub mod wasm_plugin;
pub mod working_memory;
#[cfg(test)]
mod name_resolution_tests;

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use muton_lang::ir::IrProgram;
use muton_lang::CompileError;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;

use crate::executor::{FuncRegistry, RuntimeError};
use crate::hlc::HlcClock;
use crate::jit::ExecutionMode;
use crate::lock::LockManager;
use crate::mesh::{MeshUpdate, PeerInfo, ServiceInfo};
use crate::object_graph::ObjectGraph;
use crate::stdio::StdioContext;
use crate::value::Value;

pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_STATE_FILE: &str = ".mutonse_state.bin";

#[derive(Debug)]
pub enum EngineError {
    Compile(CompileError),
    Runtime(RuntimeError),
    /// Several independent blocks failed; in source order (ADR-025).
    Blocks(Vec<RuntimeError>),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::Compile(e) => write!(f, "{e}"),
            EngineError::Runtime(e) => write!(f, "{e}"),
            EngineError::Blocks(errors) => {
                for (i, e) in errors.iter().enumerate() {
                    if i > 0 {
                        writeln!(f)?;
                    }
                    write!(f, "{e}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for EngineError {}

impl From<CompileError> for EngineError {
    fn from(e: CompileError) -> Self {
        EngineError::Compile(e)
    }
}

impl From<RuntimeError> for EngineError {
    fn from(e: RuntimeError) -> Self {
        EngineError::Runtime(e)
    }
}

#[derive(Debug, Clone)]
pub struct RunOutput {
    pub stdout: String,
    pub stderr: String,
    pub warnings: Vec<String>,
    pub executed_blocks: usize,
    pub ir: IrProgram,
    pub anonymous_result: Option<(String, Value)>,
    /// Set when the script ended itself with `muton.script:exit(code)` (ADR-029).
    pub exit_code: Option<i64>,
}

/// Core muton script engine instance holding an Object Graph, Lock Manager, and Mesh peers.
pub struct Engine {
    pub id: String,
    owner: auth::Principal,
    admin_token: String,
    is_public_engine: AtomicBool,
    graph: Arc<RwLock<ObjectGraph>>,
    locks: Arc<LockManager>,
    funcs: Arc<RwLock<FuncRegistry>>,
    stdio: Arc<StdioContext>,
    script_counter: AtomicUsize,
    anon_counter: Arc<AtomicUsize>,
    mode: ExecutionMode,
    mesh_tx: broadcast::Sender<MeshUpdate>,
    hlc: HlcClock,
    peers: RwLock<BTreeMap<String, String>>,
    service_catalog: RwLock<BTreeMap<String, ServiceInfo>>,
    search_paths: RwLock<Vec<PathBuf>>,
    loaded_imports: Mutex<BTreeMap<String, ImportOrigin>>,
    state_file: RwLock<Option<PathBuf>>,
    shutdown_tx: watch::Sender<bool>,
    shutdown_done: AtomicBool,
    logger: Arc<event_log::EventLogger>,
}

impl Engine {
    /// Generate a unique, muton-identifier-safe script engine ID (e.g. `e_9f3a2c81b4d07e12`).
    pub fn generate_id() -> String {
        static ENGINE_SEQ: AtomicU64 = AtomicU64::new(1);
        let seq = ENGINE_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id() as u64;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(nanos);
        hasher.write_u64(pid);
        hasher.write_u64(seq);
        let hash = hasher.finish();
        format!("e_{hash:016x}")
    }

    /// Spawn a new engine with an automatically issued unique engine ID.
    pub fn spawn() -> Self {
        Self::with_mode(Self::generate_id(), ExecutionMode::Interpreter)
    }

    /// Spawn a new engine with an automatically issued unique engine ID and execution mode.
    pub fn spawn_with_mode(mode: ExecutionMode) -> Self {
        Self::with_mode(Self::generate_id(), mode)
    }

    pub fn new(id: impl Into<String>) -> Self {
        Self::with_mode(id, ExecutionMode::Interpreter)
    }

    pub fn with_mode(id: impl Into<String>, mode: ExecutionMode) -> Self {
        let id = id.into();
        let mut default_paths = vec![PathBuf::from("."), PathBuf::from("std"), PathBuf::from("lib")];
        if let Ok(exe) = std::env::current_exe() {
            if let Some(exe_dir) = exe.parent() {
                for rel in ["std", "lib"] {
                    let direct = exe_dir.join(rel);
                    if direct.is_dir() && !default_paths.contains(&direct) {
                        default_paths.push(direct);
                    }
                    if let Some(parent_dir) = exe_dir.parent() {
                        let up = parent_dir.join(rel);
                        if up.is_dir() && !default_paths.contains(&up) {
                            default_paths.push(up);
                        }
                    }
                }
            }
        }
        if let Ok(env_paths) = std::env::var("MUTON_PATH") {
            for p in std::env::split_paths(&env_paths) {
                if !p.as_os_str().is_empty() {
                    default_paths.push(p);
                }
            }
        }
        let mut default_funcs = FuncRegistry::default();
        default_funcs.natives = native::NativeRegistry::with_builtins();
        Self {
            id,
            owner: auth::Principal::current_os_owner(),
            admin_token: auth::generate_admin_token(),
            is_public_engine: AtomicBool::new(false),
            graph: Arc::new(RwLock::new(ObjectGraph::new())),
            locks: LockManager::new(),
            funcs: Arc::new(RwLock::new(default_funcs)),
            stdio: Arc::new(StdioContext::new()),
            script_counter: AtomicUsize::new(1),
            anon_counter: Arc::new(AtomicUsize::new(1)),
            mode,
            mesh_tx: mesh::new_mesh_channel(),
            hlc: HlcClock::new(),
            peers: RwLock::new(BTreeMap::new()),
            service_catalog: RwLock::new(BTreeMap::new()),
            search_paths: RwLock::new(default_paths),
            loaded_imports: Mutex::new(BTreeMap::new()),
            state_file: RwLock::new(None),
            shutdown_tx: watch::channel(false).0,
            shutdown_done: AtomicBool::new(false),
            logger: Arc::new(event_log::EventLogger::new(event_log::LogLevel::Info)),
        }
    }

    /// Return the launching OS owner principal of this engine.
    pub fn owner(&self) -> &auth::Principal {
        &self.owner
    }

    /// Return this engine's 256-bit admin bearer token (ADR-006 Phase 1).
    pub fn admin_token(&self) -> &str {
        &self.admin_token
    }

    /// Verify a presented bearer token in constant time, returning the authenticated `Principal`.
    pub fn verify_admin_token(&self, presented: &str) -> Option<auth::Principal> {
        if auth::constant_time_eq(&self.admin_token, presented.trim()) {
            Some(self.owner.clone())
        } else {
            None
        }
    }

    /// Signal this engine (and any attached gRPC listeners) to begin graceful shutdown.
    pub fn request_shutdown(&self) {
        if !*self.shutdown_tx.borrow() {
            self.log_event(
                event_log::LogLevel::Info,
                "lifecycle",
                format!("shutdown requested for mutonse.{}", self.id),
            );
        }
        let _ = self.shutdown_tx.send(true);
    }

    pub fn set_log_level(&self, level: event_log::LogLevel) {
        self.logger.set_level(level);
    }

    pub fn log_level(&self) -> event_log::LogLevel {
        self.logger.level()
    }

    pub fn set_log_echo_stderr(&self, echo: bool) {
        self.logger.set_echo_stderr(echo);
    }

    pub fn set_log_file(&self, path: Option<PathBuf>) -> Result<(), String> {
        self.logger.set_log_file(path)
    }

    pub fn log_event(&self, level: event_log::LogLevel, category: &str, msg: impl AsRef<str>) {
        self.logger.log(level, category, msg);
    }

    pub fn recent_logs(&self, limit: usize) -> Vec<String> {
        self.logger.recent(limit)
    }

    /// Returns `true` once a graceful shutdown has been requested.
    pub fn is_shutdown_requested(&self) -> bool {
        *self.shutdown_tx.borrow()
    }

    /// Subscribe to shutdown notifications (used by gRPC server listeners).
    pub fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    /// Await until `request_shutdown()` is called on this engine.
    pub async fn wait_for_shutdown(&self) {
        let mut rx = self.shutdown_tx.subscribe();
        if *rx.borrow() {
            return;
        }
        while rx.changed().await.is_ok() {
            if *rx.borrow() {
                return;
            }
        }
    }

    /// Execute the full graceful shutdown sequence (Issue #2):
    /// 1. Flush latest `public shared` object states (value + HLC + freeze state) to connected peers.
    /// 2. Unregister all mesh services owned by this engine and notify connected peers of departure.
    /// 3. Persist local root state snapshot (if a state file is configured).
    /// 4. Clean up local endpoint discovery entry and admin token file.
    ///
    /// Returns the error if the configured state file could not be written.
    pub async fn graceful_shutdown(&self) -> Result<(), String> {
        self.request_shutdown();
        if self.shutdown_done.swap(true, Ordering::SeqCst) {
            return Ok(());
        }

        let peers_snapshot = self.peers.read().expect("peers lock poisoned").clone();
        if !peers_snapshot.is_empty() {
            // 1. Collect all local `public shared` objects to flush to peers
            let shared_items: Vec<(String, Value, u64, bool)> = {
                let g = self.graph.read().expect("object graph poisoned");
                g.snapshot()
                    .into_iter()
                    .filter(|(p, _)| g.is_shared(p))
                    .map(|(p, v)| {
                        let hlc = g.hlc_of(&p);
                        let frozen = g.is_frozen(&p);
                        (p, v, hlc, frozen)
                    })
                    .collect()
            };

            // 2. Collect services owned by this engine for departure gossip
            let owned_services: Vec<ServiceInfo> = {
                let mut cat = self
                    .service_catalog
                    .write()
                    .expect("service_catalog poisoned");
                let mut owned = Vec::new();
                let mut to_remove = Vec::new();
                for (name, svc) in cat.iter() {
                    if svc.owner_engine_id == self.id {
                        owned.push(ServiceInfo {
                            service_name: svc.service_name.clone(),
                            endpoint: svc.endpoint.clone(),
                            owner_engine_id: self.id.clone(),
                            unregister: true,
                        });
                        to_remove.push(name.clone());
                    }
                }
                for name in to_remove {
                    cat.remove(&name);
                    mesh::unregister_service(&name);
                }
                owned
            };

            let flush_timeout = std::time::Duration::from_secs(2);
            for (_peer_id, peer_ep) in &peers_snapshot {
                for (path, val, hlc, frozen) in &shared_items {
                    let _ = tokio::time::timeout(
                        flush_timeout,
                        mesh::push_remote_put(
                            peer_ep.clone(),
                            self.id.clone(),
                            path.clone(),
                            Some(val.clone()),
                            *hlc,
                            0,
                            false,
                            if *frozen { 1 } else { 0 },
                        ),
                    )
                    .await;
                }
                for svc in &owned_services {
                    let _ = tokio::time::timeout(
                        flush_timeout,
                        mesh::push_service_announcement(peer_ep.clone(), svc.clone()),
                    )
                    .await;
                }
                let _ = tokio::time::timeout(
                    flush_timeout,
                    mesh::push_peer_leave(peer_ep.clone(), self.id.clone()),
                )
                .await;
            }
        }

        // 3. Persist state snapshot if configured
        let mut saved = Ok(());
        if let Some(sf) = self.state_file_path() {
            match self.save_state(&sf) {
                Ok(n) => self.log_event(
                    event_log::LogLevel::Info,
                    "lifecycle",
                    format!("saved {n} root object(s) to {}", sf.display()),
                ),
                Err(err) => {
                    let msg = format!("failed to save state to '{}': {err}", sf.display());
                    self.log_event(event_log::LogLevel::Warn, "lifecycle", msg.clone());
                    saved = Err(msg);
                }
            }
        }

        // 4. Clean up local discovery & admin token
        mesh::unregister_local_endpoint(&self.id);
        auth::remove_token_file(&self.id);
        self.log_event(
            event_log::LogLevel::Info,
            "lifecycle",
            format!("graceful shutdown complete for mutonse.{}", self.id),
        );
        saved
    }

    /// Inject an in-memory string as `stdin` for this engine (useful for tests/embedding).
    pub fn set_stdin(&self, input: impl Into<String>) {
        self.stdio.set_stdin_str(input);
    }

    /// Enable immediate flushing of `stdout` / `stderr` directly to process streams (#13).
    pub fn enable_live_stdio(&self) {
        self.stdio.enable_live_stream();
    }

    /// Add a directory to the `.mtn` module import search path.
    pub fn add_search_path(&self, path: impl Into<PathBuf>) {
        self.search_paths
            .write()
            .expect("search_paths lock poisoned")
            .push(path.into());
    }

    pub fn is_engine_public(&self) -> bool {
        self.is_public_engine.load(Ordering::Acquire)
    }

    pub fn mode(&self) -> ExecutionMode {
        self.mode
    }

    /// Read and execute a `.mtn` file, automatically decoding per `//! muton:encoding`,
    /// checking `//! muton:version`, applying `//! muton:boundary`, and resolving `import`s
    /// relative to its directory.
    pub fn run_file(&self, path: impl AsRef<Path>) -> Result<RunOutput, EngineError> {
        self.run_file_inner(path.as_ref(), false)
    }

    /// Execute a `.mtn` file in `--oneshot` mode (ADR-027): runs in an anonymous `script_<n>`
    /// file boundary and always reclaims file-owned temporary state & definitions on exit,
    /// keeping `protected`/`public` FQON and `public shared` boundaries.
    pub fn run_file_oneshot(&self, path: impl AsRef<Path>) -> Result<RunOutput, EngineError> {
        self.run_file_inner(path.as_ref(), true)
    }

    fn run_file_inner(&self, path: &Path, oneshot: bool) -> Result<RunOutput, EngineError> {
        let bytes = fs::read(path).map_err(|e| {
            EngineError::Runtime(RuntimeError::new(format!(
                "failed to read '{}': {e}",
                path.display()
            )))
        })?;
        let (header, source) = muton_lang::header::parse_header_bytes(&bytes).map_err(|e| {
            EngineError::Runtime(RuntimeError::new(format!(
                "{}: {e}",
                path.display()
            )))
        })?;
        if let Some(ref req_ver) = header.version {
            muton_lang::header::check_version_compatibility(req_ver, ENGINE_VERSION).map_err(
                |e| EngineError::Runtime(RuntimeError::new(format!("{}: {e}", path.display()))),
            )?;
        }
        let base_dir = path.parent().map(Path::to_path_buf);
        let canonical = fs::canonicalize(path)
            .unwrap_or_else(|_| path.to_path_buf())
            .to_string_lossy()
            .to_string();
        let default_sid = if oneshot {
            None
        } else {
            path.file_stem()
                .and_then(|s| s.to_str())
                .map(|stem| {
                    let cleaned: String = stem
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    cleaned
                })
                .filter(|s| !s.is_empty())
        };
        self.run_source_with_header_and_origin(
            &source,
            base_dir.as_deref(),
            header,
            Some(&canonical),
            default_sid,
            oneshot,
        )
    }

    /// Parse, lower to Block IR, and execute a muton script across the multi-threaded scheduler.
    pub fn run_source(&self, source: &str) -> Result<RunOutput, EngineError> {
        self.run_source_with_base(source, None, false)
    }

    /// Parse and execute source in `--oneshot` mode (ADR-027).
    pub fn run_source_oneshot(&self, source: &str) -> Result<RunOutput, EngineError> {
        self.run_source_with_base(source, None, true)
    }

    fn run_source_with_base(
        &self,
        source: &str,
        base_dir: Option<&Path>,
        oneshot: bool,
    ) -> Result<RunOutput, EngineError> {
        let header = muton_lang::header::parse_header_str(source)
            .map_err(|e| EngineError::Runtime(RuntimeError::new(e.to_string())))?;
        if let Some(ref req_ver) = header.version {
            muton_lang::header::check_version_compatibility(req_ver, ENGINE_VERSION)
                .map_err(|e| EngineError::Runtime(RuntimeError::new(e.to_string())))?;
        }
        self.run_source_with_header_and_origin(source, base_dir, header, None, None, oneshot)
    }

    fn run_source_with_header_and_origin(
        &self,
        source: &str,
        base_dir: Option<&Path>,
        header: muton_lang::header::FileHeader,
        source_file: Option<&str>,
        default_sid: Option<String>,
        oneshot: bool,
    ) -> Result<RunOutput, EngineError> {
        let mut program = muton_lang::parse(source)?;
        muton_lang::alias::resolve_aliases_keeping_source(&mut program, source, source_file)
            .map_err(|e| EngineError::Runtime(RuntimeError::with_code(e.code, e.to_string())))?;
        let sid = if oneshot {
            format!("script_{}", self.script_counter.fetch_add(1, Ordering::Relaxed))
        } else {
            header
                .boundary
                .or(default_sid)
                .unwrap_or_else(|| format!("script_{}", self.script_counter.fetch_add(1, Ordering::Relaxed)))
        };
        let mut warnings = Vec::new();
        let mut include_stack = Vec::new();
        if let Some(sf) = source_file {
            include_stack.push(sf.to_string());
        }
        let mut prevalidated = std::collections::HashMap::new();
        self.prevalidate_includes_program(
            &program,
            base_dir,
            &mut include_stack,
            &mut prevalidated,
            &mut warnings,
        )?;
        let ir = muton_lang::ir::lower_to_ir_with_includes(
            &program,
            &self.id,
            &sid,
            header.warding,
            include_may_exit(&prevalidated, base_dir),
        );
        warnings.splice(0..0, ir.warnings.iter().cloned());
        let file_ns = format!("mutonse.{}.{}", self.id, sid);
        if oneshot {
            check_oneshot_dangling_refs(&ir, &file_ns)?;
        }
        struct OneshotGuard<'a> {
            engine: &'a Engine,
            file_ns: Option<String>,
        }
        impl Drop for OneshotGuard<'_> {
            fn drop(&mut self) {
                if let Some(ns) = self.file_ns.take() {
                    self.engine.purge_oneshot_boundary(&ns);
                }
            }
        }
        let _oneshot_guard = OneshotGuard {
            engine: self,
            file_ns: oneshot.then_some(file_ns),
        };

        {
            let mut reg = self.funcs.write().expect("func registry poisoned");
            reg.prevalidated_includes.extend(prevalidated);
            reg.active_base_dir = base_dir.map(Path::to_path_buf);
        }
        let mut loading = BTreeSet::new();
        self.resolve_imports(&ir.imports, base_dir, &mut loading)?;
        let mut res = scheduler::run_program_with_origin(
            &ir,
            &self.graph,
            &self.locks,
            &self.funcs,
            &self.stdio,
            self.mode,
            &self.anon_counter,
            source_file,
        )?;
        self.drain_history_warnings(&mut warnings);
        self.finish_run(&mut res)?;
        let mut stderr = res.stderr;
        for w in &warnings {
            if !stderr.is_empty() && !stderr.ends_with('\n') {
                stderr.push('\n');
            }
            stderr.push_str(w);
            stderr.push('\n');
        }
        Ok(RunOutput {
            stdout: res.stdout,
            stderr,
            warnings,
            executed_blocks: res.executed_blocks,
            ir,
            anonymous_result: res.anonymous_result,
            exit_code: res.exit_code,
        })
    }

    fn drain_history_warnings(&self, warnings: &mut Vec<String>) {
        let hist_warnings = self
            .graph
            .write()
            .expect("object graph poisoned")
            .take_history_warnings();
        for w in hist_warnings {
            self.log_event(event_log::LogLevel::Warn, "history", w.clone());
            warnings.push(w);
        }
    }

    fn purge_oneshot_boundary(&self, file_ns: &str) {
        let mut g = self.graph.write().expect("object graph poisoned");
        let mut reg = self.funcs.write().expect("func registry poisoned");
        g.purge_prefix_everywhere(file_ns);
        let _ = reg.extract_boundary_funcs(file_ns);
    }

    /// Share what the blocks committed, then report the ones that failed (ADR-025).
    fn finish_run(&self, res: &mut scheduler::ScheduleResult) -> Result<(), EngineError> {
        self.propagate_changes(
            &res.attached_changes,
            &res.attached_deletes,
            &res.attached_freezes,
        );
        let mut errors = std::mem::take(&mut res.errors);
        match errors.len() {
            0 => Ok(()),
            1 => Err(EngineError::Runtime(errors.remove(0))),
            _ => Err(EngineError::Blocks(errors)),
        }
    }

    /// Execute a snippet in a persistent interactive (`repl`) namespace so variables
    /// defined in earlier REPL lines remain accessible in subsequent lines.
    pub fn run_interactive(&self, source: &str) -> Result<RunOutput, EngineError> {
        let header = muton_lang::header::parse_header_str(source)
            .map_err(|e| EngineError::Runtime(RuntimeError::new(e.to_string())))?;
        if let Some(ref req_ver) = header.version {
            muton_lang::header::check_version_compatibility(req_ver, ENGINE_VERSION)
                .map_err(|e| EngineError::Runtime(RuntimeError::new(e.to_string())))?;
        }
        let mut program = muton_lang::parse(source)?;
        muton_lang::alias::resolve_aliases_keeping_source(&mut program, source, None)
            .map_err(|e| EngineError::Runtime(RuntimeError::with_code(e.code, e.to_string())))?;
        let boundary = header.boundary.as_deref().unwrap_or("repl");
        let mut warnings = Vec::new();
        let mut include_stack = Vec::new();
        let mut prevalidated = std::collections::HashMap::new();
        self.prevalidate_includes_program(
            &program,
            None,
            &mut include_stack,
            &mut prevalidated,
            &mut warnings,
        )?;
        let ir = muton_lang::ir::lower_to_ir_with_includes(
            &program,
            &self.id,
            boundary,
            header.warding,
            include_may_exit(&prevalidated, None),
        );
        warnings.splice(0..0, ir.warnings.iter().cloned());
        {
            let mut reg = self.funcs.write().expect("func registry poisoned");
            reg.prevalidated_includes.extend(prevalidated);
            reg.active_base_dir = None;
        }
        let mut loading = BTreeSet::new();
        self.resolve_imports(&ir.imports, None, &mut loading)?;
        let mut res = scheduler::run_program(
            &ir,
            &self.graph,
            &self.locks,
            &self.funcs,
            &self.stdio,
            self.mode,
            &self.anon_counter,
        )?;
        self.drain_history_warnings(&mut warnings);
        self.finish_run(&mut res)?;
        let mut stderr = res.stderr;
        for w in &warnings {
            if !stderr.is_empty() && !stderr.ends_with('\n') {
                stderr.push('\n');
            }
            stderr.push_str(w);
            stderr.push('\n');
        }
        Ok(RunOutput {
            stdout: res.stdout,
            stderr,
            warnings,
            executed_blocks: res.executed_blocks,
            ir,
            anonymous_result: res.anonymous_result,
            exit_code: res.exit_code,
        })
    }

    /// Pre-validate all `warding` / `unwarded <name> "<path>";` includes recursively before
    /// executing a single statement (ADR-004 / ADR-015 5.4, 5.6).
    fn prevalidate_includes_program(
        &self,
        program: &muton_lang::ast::Program,
        base_dir: Option<&Path>,
        stack: &mut Vec<String>,
        cache: &mut std::collections::HashMap<String, executor::PrevalidatedInclude>,
        warnings: &mut Vec<String>,
    ) -> Result<(), EngineError> {
        let mut seen = std::collections::HashMap::new();
        for item in &program.items {
            self.prevalidate_includes_item(item, base_dir, stack, cache, warnings, &mut seen)?;
        }
        Ok(())
    }

    fn prevalidate_includes_item(
        &self,
        item: &muton_lang::ast::Item,
        base_dir: Option<&Path>,
        stack: &mut Vec<String>,
        cache: &mut std::collections::HashMap<String, executor::PrevalidatedInclude>,
        warnings: &mut Vec<String>,
        block_seen: &mut std::collections::HashMap<String, String>,
    ) -> Result<(), EngineError> {
        use muton_lang::ast::Item;
        match item {
            Item::Module { items, .. } => {
                let mut m_seen = std::collections::HashMap::new();
                for sub in items {
                    self.prevalidate_includes_item(sub, base_dir, stack, cache, warnings, &mut m_seen)?;
                }
            }
            Item::Func(f) => {
                let mut f_seen = std::collections::HashMap::new();
                for s in &f.body {
                    self.prevalidate_includes_stmt(s, base_dir, stack, cache, warnings, &mut f_seen)?;
                }
            }
            Item::Stmt(s) => {
                self.prevalidate_includes_stmt(s, base_dir, stack, cache, warnings, block_seen)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn prevalidate_includes_stmt(
        &self,
        stmt: &muton_lang::ast::Stmt,
        base_dir: Option<&Path>,
        stack: &mut Vec<String>,
        cache: &mut std::collections::HashMap<String, executor::PrevalidatedInclude>,
        warnings: &mut Vec<String>,
        block_seen: &mut std::collections::HashMap<String, String>,
    ) -> Result<(), EngineError> {
        use muton_lang::ast::{SpaceKind, Stmt};
        match stmt {
            Stmt::Include {
                kind, name, path, ..
            } => {
                let resolved = match base_dir {
                    Some(dir) => dir.join(path),
                    None => PathBuf::from(path),
                };
                let canonical = fs::canonicalize(&resolved).map_err(|e| {
                    EngineError::Runtime(RuntimeError::with_code(
                        "io.not_found",
                        format!(
                            "script include file '{path}' not found ({}): {e}",
                            resolved.display()
                        ),
                    ))
                })?;
                let canonical_str = canonical.to_string_lossy().to_string();

                let name_key = name.join(".");
                if let Some(prev_path) = block_seen.get(&name_key) {
                    if prev_path != &canonical_str {
                        return Err(EngineError::Runtime(RuntimeError::with_code(
                            "name.collision",
                            format!(
                                "name collision: '{name_key}' included with conflicting paths '{prev_path}' and '{canonical_str}'"
                            ),
                        )));
                    }
                } else {
                    block_seen.insert(name_key.clone(), canonical_str.clone());
                }

                if stack.contains(&canonical_str) {
                    return Err(EngineError::Runtime(RuntimeError::with_code(
                        "include.circular",
                        format!(
                            "circular script include detected: {} -> {}",
                            stack.join(" -> "),
                            canonical.display()
                        ),
                    )));
                }

                let (sub_prog, sub_warding, sub_base) = if let Some(existing) =
                    cache.get(&canonical_str)
                {
                    (
                        existing.program.clone(),
                        existing.warding,
                        existing.base_dir.clone(),
                    )
                } else {
                    let bytes = fs::read(&canonical).map_err(|e| {
                        EngineError::Runtime(RuntimeError::with_code(
                            "io.not_found",
                            format!(
                                "failed to read script include '{}': {e}",
                                canonical.display()
                            ),
                        ))
                    })?;
                    let (hdr, src) =
                        muton_lang::header::parse_header_bytes(&bytes).map_err(|e| {
                            EngineError::Runtime(RuntimeError::new(format!(
                                "{}: {e}",
                                canonical.display()
                            )))
                        })?;
                    if let Some(ref req_ver) = hdr.version {
                        muton_lang::header::check_version_compatibility(req_ver, ENGINE_VERSION)
                            .map_err(|e| {
                                EngineError::Runtime(RuntimeError::new(format!(
                                    "{}: {e}",
                                    canonical.display()
                                )))
                            })?;
                    }
                    let mut parsed = muton_lang::parse(&src)?;
                    muton_lang::alias::resolve_aliases_keeping_source(
                        &mut parsed,
                        &src,
                        Some(&canonical_str),
                    )
                    .map_err(
                        |e| EngineError::Runtime(RuntimeError::with_code(e.code, e.to_string())),
                    )?;
                    let child_base = canonical.parent().map(Path::to_path_buf);
                    cache.insert(
                        canonical_str.clone(),
                        executor::PrevalidatedInclude {
                            canonical_path: canonical_str.clone(),
                            base_dir: child_base.clone(),
                            program: parsed.clone(),
                            warding: hdr.warding,
                        },
                    );
                    (parsed, hdr.warding, child_base)
                };

                // Emit warning when caller's include granularity disagrees with target file header (#25 / #27)
                if let Some(hdr_kind) = sub_warding {
                    if hdr_kind != *kind {
                        let caller_s = if *kind == SpaceKind::Warding {
                            "warding"
                        } else {
                            "unwarded"
                        };
                        let hdr_s = if hdr_kind == SpaceKind::Warding {
                            "warding"
                        } else {
                            "unwarded"
                        };
                        warnings.push(format!(
                            "warning: include '{name_key}' specifies '{caller_s}', overriding header '//! muton:{hdr_s}' in '{path}'"
                        ));
                    }
                }

                stack.push(canonical_str);
                self.prevalidate_includes_program(
                    &sub_prog,
                    sub_base.as_deref(),
                    stack,
                    cache,
                    warnings,
                )?;
                stack.pop();
            }
            Stmt::If {
                then_body,
                else_ifs,
                else_body,
                ..
            } => {
                // Exclusive branches may bind the same `<name>` to different paths (ADR-015 5.6)
                let mut then_seen = block_seen.clone();
                for s in then_body {
                    self.prevalidate_includes_stmt(s, base_dir, stack, cache, warnings, &mut then_seen)?;
                }
                for (_, body) in else_ifs {
                    let mut ei_seen = block_seen.clone();
                    for s in body {
                        self.prevalidate_includes_stmt(s, base_dir, stack, cache, warnings, &mut ei_seen)?;
                    }
                }
                if let Some(eb) = else_body {
                    let mut el_seen = block_seen.clone();
                    for s in eb {
                        self.prevalidate_includes_stmt(s, base_dir, stack, cache, warnings, &mut el_seen)?;
                    }
                }
            }
            Stmt::Switch { cases, default, .. } => {
                for c in cases {
                    let mut c_seen = block_seen.clone();
                    for s in &c.body {
                        self.prevalidate_includes_stmt(s, base_dir, stack, cache, warnings, &mut c_seen)?;
                    }
                }
                if let Some(db) = default {
                    let mut d_seen = block_seen.clone();
                    for s in db {
                        self.prevalidate_includes_stmt(s, base_dir, stack, cache, warnings, &mut d_seen)?;
                    }
                }
            }
            Stmt::Block { stmts, .. }
            | Stmt::Loop { body: stmts, .. }
            | Stmt::While { body: stmts, .. }
            | Stmt::DoWhile { body: stmts, .. }
            | Stmt::For { body: stmts, .. }
            | Stmt::ForEach { body: stmts, .. } => {
                let mut inner_seen = block_seen.clone();
                for s in stmts {
                    self.prevalidate_includes_stmt(s, base_dir, stack, cache, warnings, &mut inner_seen)?;
                }
            }
            Stmt::TryRecover {
                body,
                recover_body,
                ..
            } => {
                let mut b_seen = block_seen.clone();
                for s in body {
                    self.prevalidate_includes_stmt(s, base_dir, stack, cache, warnings, &mut b_seen)?;
                }
                if let Some(rb) = recover_body {
                    let mut r_seen = block_seen.clone();
                    for s in rb {
                        self.prevalidate_includes_stmt(s, base_dir, stack, cache, warnings, &mut r_seen)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn resolve_imports(
        &self,
        imports: &[Vec<String>],
        base_dir: Option<&Path>,
        loading: &mut BTreeSet<String>,
    ) -> Result<(), EngineError> {
        for imp in imports {
            let mod_name = imp.join(".");
            if self
                .loaded_imports
                .lock()
                .expect("loaded_imports poisoned")
                .contains_key(&mod_name)
            {
                continue;
            }
            if !loading.insert(mod_name.clone()) {
                return Err(EngineError::Runtime(RuntimeError::new(format!(
                    "circular import detected: '{mod_name}'"
                ))));
            }

            match self.find_module_source(imp, base_dir) {
                Some(ImportSource::MutonFile(file_path)) => {
                    let bytes = fs::read(&file_path).map_err(|e| {
                        EngineError::Runtime(RuntimeError::new(format!(
                            "failed to read imported module '{mod_name}' ({}): {e}",
                            file_path.display()
                        )))
                    })?;
                    let (header, src) =
                        muton_lang::header::parse_header_bytes(&bytes).map_err(|e| {
                            EngineError::Runtime(RuntimeError::new(format!(
                                "failed to parse header of imported module '{mod_name}' ({}): {e}",
                                file_path.display()
                            )))
                        })?;
                    if let Some(ref req_ver) = header.version {
                        muton_lang::header::check_version_compatibility(req_ver, ENGINE_VERSION)
                            .map_err(|e| {
                                EngineError::Runtime(RuntimeError::new(format!(
                                    "imported module '{mod_name}' ({}): {e}",
                                    file_path.display()
                                )))
                            })?;
                    }
                    let mut prog = muton_lang::parse(&src)?;
                    muton_lang::alias::resolve_aliases_and_check_imports(&mut prog).map_err(
                        |e| EngineError::Runtime(RuntimeError::with_code(e.code, e.to_string())),
                    )?;
                    let boundary = header.boundary.as_deref().unwrap_or(&mod_name);
                    let ir = muton_lang::ir::lower_to_ir(&prog, &self.id, boundary);
                    let child_base = file_path.parent();
                    self.resolve_imports(&ir.imports, child_base, loading)?;
                    let mut res = scheduler::run_program(
                        &ir,
                        &self.graph,
                        &self.locks,
                        &self.funcs,
                        &self.stdio,
                        self.mode,
                        &self.anon_counter,
                    )?;
                    self.finish_run(&mut res)?;
                    self.loaded_imports
                        .lock()
                        .expect("loaded_imports poisoned")
                        .insert(mod_name.clone(), ImportOrigin::Library(library_root(&file_path, imp)));
                }
                Some(ImportSource::WasmFile(wasm_path)) => {
                    self.load_wasm_file(&mod_name, &wasm_path)
                        .map_err(|e| EngineError::Runtime(RuntimeError::new(e)))?;
                    self.loaded_imports
                        .lock()
                        .expect("loaded_imports poisoned")
                        .insert(mod_name.clone(), ImportOrigin::Plugin);
                }
                Some(ImportSource::GrpcService(endpoint)) => {
                    self.mount_plugin(&mod_name, endpoint);
                    self.loaded_imports
                        .lock()
                        .expect("loaded_imports poisoned")
                        .insert(mod_name.clone(), ImportOrigin::Plugin);
                }
                None if is_builtin_virtual_import(&mod_name) => {
                    self.loaded_imports
                        .lock()
                        .expect("loaded_imports poisoned")
                        .insert(mod_name.clone(), ImportOrigin::Builtin);
                }
                None => {
                    loading.remove(&mod_name);
                    return Err(EngineError::Runtime(RuntimeError::new(format!(
                        "module/plugin '{mod_name}' not found in search paths or Service Mesh"
                    ))));
                }
            }
            loading.remove(&mod_name);
        }
        Ok(())
    }

    fn find_module_source(
        &self,
        path_parts: &[String],
        base_dir: Option<&Path>,
    ) -> Option<ImportSource> {
        let mut rel = PathBuf::new();
        for p in path_parts {
            rel.push(p);
        }
        let mut candidates_roots: Vec<PathBuf> = Vec::new();
        if let Some(dir) = base_dir {
            candidates_roots.push(dir.to_path_buf());
        }
        candidates_roots.extend(
            self.search_paths
                .read()
                .expect("search_paths poisoned")
                .iter()
                .cloned(),
        );

        // 1. `.mtn` library files
        for root in &candidates_roots {
            let direct = root.join(&rel).with_extension("mtn");
            if direct.is_file() {
                return Some(ImportSource::MutonFile(direct));
            }
            let mod_file = root.join(&rel).join("mod.mtn");
            if mod_file.is_file() {
                return Some(ImportSource::MutonFile(mod_file));
            }
        }

        // 2. `.wasm` plugin files
        for root in &candidates_roots {
            let wasm_file = root.join(&rel).with_extension("wasm");
            if wasm_file.is_file() {
                return Some(ImportSource::WasmFile(wasm_file));
            }
        }

        // 3. Distributed Service Mesh catalog (network-synced + local OS registry)
        let mod_name = path_parts.join(".");
        if let Some(endpoint) = self.resolve_service(&mod_name) {
            return Some(ImportSource::GrpcService(endpoint));
        }

        None
    }

    /// Start a gRPC server exposing this engine's `public` objects and Object Mesh.
    pub async fn serve_grpc(
        self: &Arc<Self>,
        addr: SocketAddr,
    ) -> Result<(SocketAddr, JoinHandle<()>), String> {
        let res = mesh::serve_engine(Arc::clone(self), addr).await?;
        self.is_public_engine.store(true, Ordering::Release);
        Ok(res)
    }

    /// Start a gRPC server on either a local Pipe (`pipe://...`, `\\.\pipe\...`, `unix://...`)
    /// or a TCP socket address (`host:port`).
    pub async fn serve_grpc_endpoint(
        self: &Arc<Self>,
        listen: &str,
    ) -> Result<(String, JoinHandle<()>), String> {
        let res = mesh::serve_engine_endpoint(Arc::clone(self), listen).await?;
        self.is_public_engine.store(true, Ordering::Release);
        Ok(res)
    }

    /// Connect to another `mutonse` gRPC server, mounting its `public` objects under
    /// `mutonse.<remote_engine_id>.*` and subscribing to live mesh updates.
    pub async fn connect_peer(self: &Arc<Self>, endpoint: impl Into<String>) -> Result<PeerInfo, String> {
        mesh::connect_peer(Arc::clone(self), endpoint.into()).await
    }

    /// Load a sandboxed WebAssembly (`.wasm`) plugin from bytes under `namespace`.
    pub fn load_wasm_bytes(
        &self,
        namespace: impl Into<String>,
        bytes: &[u8],
    ) -> Result<(), String> {
        let plugin = wasm_plugin::WasmPlugin::from_bytes(bytes)?;
        self.funcs
            .write()
            .expect("func registry poisoned")
            .wasm_plugins
            .insert(namespace.into(), plugin);
        Ok(())
    }

    /// Load a sandboxed WebAssembly (`.wasm`) plugin from a file path under `namespace`.
    pub fn load_wasm_file(
        &self,
        namespace: impl Into<String>,
        path: impl AsRef<Path>,
    ) -> Result<(), String> {
        let plugin = wasm_plugin::WasmPlugin::from_file(path)?;
        self.funcs
            .write()
            .expect("func registry poisoned")
            .wasm_plugins
            .insert(namespace.into(), plugin);
        Ok(())
    }

    /// Mount a third-party gRPC plugin locally under a namespace (e.g. `myplugin` -> `http://127.0.0.1:50052`).
    pub fn mount_plugin(&self, namespace: impl Into<String>, endpoint: impl Into<String>) {
        self.funcs
            .write()
            .expect("func registry poisoned")
            .grpc_plugins
            .insert(namespace.into(), endpoint.into());
    }

    /// Register a gRPC service into this engine's distributed Service Mesh and gossip it
    /// to all connected peers (both `JoinMesh` subscribers and outbound peers).
    pub fn register_mesh_service(
        &self,
        service_name: impl Into<String>,
        endpoint: impl Into<String>,
    ) {
        let info = ServiceInfo {
            service_name: service_name.into(),
            endpoint: endpoint.into(),
            owner_engine_id: self.id.clone(),
            unregister: false,
        };
        self.mount_plugin(info.service_name.clone(), info.endpoint.clone());
        self.service_catalog
            .write()
            .expect("service_catalog poisoned")
            .insert(info.service_name.clone(), info.clone());
        let _ = self.mesh_tx.send(MeshUpdate::Service(info.clone()));
        self.gossip_service_to_peers(info);
    }

    /// Unregister a gRPC service from this engine's distributed Service Mesh and gossip
    /// its departure to all connected peers.
    pub fn unregister_mesh_service(&self, service_name: &str) -> bool {
        let removed = self
            .service_catalog
            .write()
            .expect("service_catalog poisoned")
            .remove(service_name);
        self.funcs
            .write()
            .expect("func registry poisoned")
            .grpc_plugins
            .remove(service_name);
        mesh::unregister_service(service_name);

        if let Some(prev) = removed {
            let unreg = ServiceInfo {
                service_name: prev.service_name,
                endpoint: prev.endpoint,
                owner_engine_id: self.id.clone(),
                unregister: true,
            };
            let _ = self.mesh_tx.send(MeshUpdate::Service(unreg.clone()));
            self.gossip_service_to_peers(unreg);
            true
        } else {
            false
        }
    }

    fn gossip_service_to_peers(&self, info: ServiceInfo) {
        let peers_snapshot = self.peers.read().expect("peers lock poisoned").clone();
        if !peers_snapshot.is_empty() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                for (_peer_id, peer_ep) in peers_snapshot {
                    let info_clone = info.clone();
                    handle.spawn(async move {
                        let _ = mesh::push_service_announcement(peer_ep, info_clone).await;
                    });
                }
            }
        }
    }

    /// Learn a service announcement (or unregistration) from a remote peer and re-broadcast if state changed.
    pub(crate) fn learn_remote_service(&self, info: ServiceInfo) {
        if info.unregister {
            let was_present = self
                .service_catalog
                .write()
                .expect("service_catalog poisoned")
                .remove(&info.service_name)
                .is_some();
            if was_present {
                self.funcs
                    .write()
                    .expect("func registry poisoned")
                    .grpc_plugins
                    .remove(&info.service_name);
                let _ = self.mesh_tx.send(MeshUpdate::Service(info));
            }
            return;
        }
        let is_new = {
            let mut cat = self
                .service_catalog
                .write()
                .expect("service_catalog poisoned");
            match cat.get(&info.service_name) {
                Some(existing) if existing == &info => false,
                _ => {
                    cat.insert(info.service_name.clone(), info.clone());
                    true
                }
            }
        };
        if is_new {
            let _ = self.mesh_tx.send(MeshUpdate::Service(info));
        }
    }

    /// Disconnect from a connected peer (`mutonse.<id>` or `<id>`) and clean up its mount & owned services.
    pub fn disconnect_peer(&self, target: &str) -> bool {
        let peer_id = target.strip_prefix("mutonse.").unwrap_or(target);
        self.on_peer_disconnected(peer_id)
    }

    pub(crate) fn on_peer_disconnected(&self, peer_id: &str) -> bool {
        let existed = self
            .peers
            .write()
            .expect("peers lock poisoned")
            .remove(peer_id)
            .is_some();
        let mount_ns = format!("mutonse.{peer_id}");
        let mut stale_services = Vec::new();
        {
            let mut cat = self
                .service_catalog
                .write()
                .expect("service_catalog poisoned");
            cat.retain(|name, svc| {
                if svc.owner_engine_id == peer_id {
                    stale_services.push(name.clone());
                    false
                } else {
                    true
                }
            });
        }
        {
            let mut funcs = self.funcs.write().expect("func registry poisoned");
            funcs.grpc_plugins.remove(&mount_ns);
            for svc_name in stale_services {
                funcs.grpc_plugins.remove(&svc_name);
            }
        }
        let removed_objs = self
            .graph
            .write()
            .expect("object graph poisoned")
            .remove_prefix(&mount_ns);
        if existed || removed_objs > 0 {
            self.log_event(
                event_log::LogLevel::Info,
                "mesh",
                format!(
                    "peer disconnected: mutonse.{peer_id} (removed {removed_objs} mounted object(s))"
                ),
            );
        }
        existed || removed_objs > 0
    }

    /// Resolve a service endpoint from the distributed Service Mesh catalog (falling back to local OS registry).
    pub fn resolve_service(&self, service_name: &str) -> Option<String> {
        if let Some(info) = self
            .service_catalog
            .read()
            .expect("service_catalog poisoned")
            .get(service_name)
        {
            return Some(info.endpoint.clone());
        }
        mesh::resolve_service(service_name)
    }

    /// Return all known services (combining distributed Service Mesh catalog and local OS registry).
    pub fn known_services(&self) -> Vec<ServiceInfo> {
        let mut merged = self
            .service_catalog
            .read()
            .expect("service_catalog poisoned")
            .clone();
        for (name, ep) in mesh::list_services() {
            merged.entry(name.clone()).or_insert_with(|| ServiceInfo {
                service_name: name,
                endpoint: ep,
                owner_engine_id: self.id.clone(),
                unregister: false,
            });
        }
        merged.into_values().collect()
    }

    /// Return all connected peers as `(remote_engine_id, endpoint)`.
    pub fn peers(&self) -> Vec<PeerInfo> {
        self.peers
            .read()
            .expect("peers lock poisoned")
            .iter()
            .map(|(engine_id, endpoint)| PeerInfo {
                engine_id: engine_id.clone(),
                endpoint: endpoint.clone(),
            })
            .collect()
    }

    /// Return all `public` objects currently visible in this engine.
    pub fn public_snapshot(&self, prefix: &str) -> BTreeMap<String, Value> {
        self.graph
            .read()
            .expect("object graph poisoned")
            .public_snapshot(prefix)
    }

    pub(crate) fn subscribe_mesh(&self) -> broadcast::Receiver<MeshUpdate> {
        self.mesh_tx.subscribe()
    }

    pub(crate) fn mount_peer_objects(
        &self,
        remote_id: &str,
        endpoint: &str,
        mounted: BTreeMap<String, Value>,
    ) {
        self.peers
            .write()
            .expect("peers lock poisoned")
            .insert(remote_id.to_string(), endpoint.to_string());
        self.log_event(
            event_log::LogLevel::Info,
            "mesh",
            format!("connected to peer mutonse.{remote_id} ({endpoint})"),
        );
        self.funcs
            .write()
            .expect("func registry poisoned")
            .grpc_plugins
            .insert(format!("mutonse.{remote_id}"), endpoint.to_string());
        if !mounted.is_empty() {
            let mut g = self.graph.write().expect("object graph poisoned");
            g.attach(format!("mount:{remote_id}"), mounted);
        }
    }

    /// Execute a `mutonse:<cmd>` administrative command (used by both local REPL and remote `muton_cli`).
    pub async fn execute_admin_command(self: &Arc<Self>, cmd_line: &str) -> Result<String, String> {
        let trimmed = cmd_line
            .trim()
            .strip_suffix(';')
            .unwrap_or(cmd_line.trim())
            .trim();
        let body = trimmed
            .strip_prefix("mutonse:")
            .or_else(|| trimmed.strip_prefix(':'))
            .unwrap_or(trimmed)
            .trim();
        let parts: Vec<&str> = body.split_whitespace().collect();
        if parts.is_empty() {
            return Ok(String::new());
        }
        self.log_event(
            event_log::LogLevel::Debug,
            "exec",
            format!("admin command: :{body}"),
        );

        let mut out = String::new();
        match parts[0] {
            "id" => out.push_str(&format!("{}\n", self.id)),
            "objects" | "ls" => {
                let opts = admin_ls::parse_ls_args(&parts[1..])?;
                let snap = self.snapshot();
                out.push_str(&admin_ls::render_ls(&snap, &opts, |p| self.visibility(p)));
            }
            "count" => {
                let base = admin_ls::parse_count_args(&parts[1..])?;
                let snap = self.snapshot();
                out.push_str(&format!("{}\n", admin_ls::count_under(&snap, &base)));
            }
            "graph" | "history" => {
                for (id, label, is_cur) in self.history_summary() {
                    let marker = if is_cur { "*" } else { " " };
                    out.push_str(&format!(" {marker} #{id} {label}\n"));
                }
            }
            "undo" => {
                if self.undo() {
                    out.push_str(&format!("undone (history nodes: {})\n", self.history_len()));
                } else {
                    out.push_str("nothing to undo\n");
                }
            }
            "redo" => {
                if self.redo() {
                    out.push_str(&format!("redone (history nodes: {})\n", self.history_len()));
                } else {
                    out.push_str("nothing to redo\n");
                }
            }
            "commit" => {
                self.commit();
                out.push_str("committed current state (undo buffer cleared)\n");
            }
            "transact" => {
                let depth = self.begin_transaction();
                out.push_str(&format!("transaction started (depth: {depth})\n"));
            }
            "rollback" => {
                if self.rollback_transaction() {
                    out.push_str("rolled back to transaction savepoint\n");
                } else {
                    out.push_str("no active transaction\n");
                }
            }
            "dispose" => {
                let Some(target) = parts.get(1) else {
                    return Err("usage: :dispose <boundary_path>".to_string());
                };
                let (resolved, count) = self.dispose_boundary(target)?;
                out.push_str(&format!(
                    "disposed boundary '{resolved}' (removed {count} object(s))\n"
                ));
            }
            "save" => {
                let target = parts
                    .get(1)
                    .map(|s| PathBuf::from(*s))
                    .or_else(|| self.state_file_path())
                    .unwrap_or_else(|| auth::default_state_file_path(&self.id));
                let n = self.save_state(&target)?;
                out.push_str(&format!("saved {n} root object(s) to {}\n", target.display()));
            }
            "load" => {
                let target = parts
                    .get(1)
                    .map(|s| PathBuf::from(*s))
                    .or_else(|| self.state_file_path())
                    .unwrap_or_else(|| auth::default_state_file_path(&self.id));
                let n = self.load_state(&target)?;
                out.push_str(&format!("loaded {n} root object(s) from {}\n", target.display()));
            }
            "peers" => {
                let peers = self.peers();
                if peers.is_empty() {
                    out.push_str("(no connected peers)\n");
                } else {
                    for p in peers {
                        out.push_str(&format!("  mutonse.{} -> {}\n", p.engine_id, p.endpoint));
                    }
                }
            }
            "services" => {
                let services = self.known_services();
                if services.is_empty() {
                    out.push_str("(no services registered in Service Mesh)\n");
                } else {
                    for svc in services {
                        if svc.owner_engine_id.is_empty() {
                            out.push_str(&format!("  {} -> {}\n", svc.service_name, svc.endpoint));
                        } else {
                            out.push_str(&format!(
                                "  {} -> {} (owner: mutonse.{})\n",
                                svc.service_name, svc.endpoint, svc.owner_engine_id
                            ));
                        }
                    }
                }
            }
            "connect" => {
                let Some(endpoint) = parts.get(1) else {
                    return Err("usage: :connect <mutonse.id | http://host:port>".to_string());
                };
                let peer = self.connect_peer(*endpoint).await?;
                out.push_str(&format!(
                    "connected to mutonse.{} ({})\n",
                    peer.engine_id, peer.endpoint
                ));
            }
            "disconnect" => {
                let Some(target) = parts.get(1) else {
                    return Err("usage: :disconnect <mutonse.id>".to_string());
                };
                if self.disconnect_peer(target) {
                    out.push_str(&format!("disconnected from {target}\n"));
                } else {
                    return Err(format!("peer '{target}' is not connected"));
                }
            }
            "plugin" => {
                let (Some(ns), Some(endpoint)) = (parts.get(1), parts.get(2)) else {
                    return Err("usage: :plugin <namespace> <http://host:port>".to_string());
                };
                self.mount_plugin(*ns, *endpoint);
                out.push_str(&format!("mounted gRPC plugin '{ns}' -> {endpoint}\n"));
            }
            "register" => {
                let (Some(name), Some(endpoint)) = (parts.get(1), parts.get(2)) else {
                    return Err("usage: :register <service_name> <http://host:port>".to_string());
                };
                self.register_mesh_service(*name, *endpoint);
                out.push_str(&format!(
                    "registered mesh service '{name}' -> {endpoint} (broadcasted to connected peers)\n"
                ));
            }
            "unregister" => {
                let Some(name) = parts.get(1) else {
                    return Err("usage: :unregister <service_name>".to_string());
                };
                if self.unregister_mesh_service(name) {
                    out.push_str(&format!(
                        "unregistered mesh service '{name}' (broadcasted to connected peers)\n"
                    ));
                } else {
                    return Err(format!("service '{name}' was not found in Service Mesh"));
                }
            }
            "wasm" => {
                let (Some(ns), Some(path)) = (parts.get(1), parts.get(2)) else {
                    return Err("usage: :wasm <namespace> <path/to/plugin.wasm>".to_string());
                };
                self.load_wasm_file(*ns, path)?;
                out.push_str(&format!("loaded Wasm plugin '{ns}' from {path}\n"));
            }
            "shutdown" => {
                self.request_shutdown();
                out.push_str(&format!("shutting down mutonse.{}...\n", self.id));
            }
            "logs" => {
                let limit = parts
                    .get(1)
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(50);
                let lines = self.recent_logs(limit);
                if lines.is_empty() {
                    out.push_str("(no events logged)\n");
                } else {
                    for line in lines {
                        out.push_str(&line);
                        out.push('\n');
                    }
                }
            }
            _ => {
                let (selector, msg_args) = parse_admin_message_call(body);
                let working_copy = self
                    .graph
                    .read()
                    .expect("object graph poisoned")
                    .clone_working_copy();
                let funcs_snapshot = self.funcs.read().expect("func registry poisoned").clone();
                let (val, changes) = executor::execute_direct_message(
                    "mutonse",
                    &selector,
                    &msg_args,
                    working_copy,
                    &self.id,
                    &funcs_snapshot,
                    &self.stdio,
                )
                .map_err(|e| e.to_string())?;
                if !changes.is_empty() {
                    let attached: Vec<(String, Value)> =
                        changes.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                    self.graph
                        .write()
                        .expect("object graph poisoned")
                        .attach(format!("mutonse:{selector}"), changes);
                    self.propagate_changes(&attached, &[], &[]);
                }
                match val {
                    Value::String(s) => {
                        out.push_str(&s);
                        if !s.is_empty() && !s.ends_with('\n') {
                            out.push('\n');
                        }
                    }
                    Value::Void => {}
                    other_val => out.push_str(&format!("{other_val}\n")),
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn handle_remote_call(
        &self,
        caller: mesh::RemoteCaller,
        target_path: &str,
        selector: &str,
        args: &[Value],
    ) -> Result<Value, String> {
        let is_admin = caller == mesh::RemoteCaller::Admin;
        let denied = |what: &str| {
            self.log_event(
                event_log::LogLevel::Warn,
                "auth",
                format!("rejected '{target_path}:{selector}' without an admin token: {what}"),
            );
            format!("unauthorized: '{target_path}:{selector}' {what}")
        };

        // Engine-level control messages (`mutonse:eval`, `mutonse:undo`, `mutonse:redo`, `mutonse:commit`, `mutonse:uml`)
        if target_path == "mutonse" || target_path.is_empty() {
            if !is_admin && matches!(selector, "eval" | "undo" | "redo" | "commit" | "uml") {
                return Err(denied(remote_access::NEEDS_TOKEN));
            }
            match selector {
                "eval" => {
                    let source = match args.first() {
                        Some(Value::String(s)) => s.as_str(),
                        _ => return Err("mutonse:eval expects a string source argument".to_string()),
                    };
                    let out = self.run_interactive(source).map_err(|e| e.to_string())?;
                    if !out.stdout.is_empty() {
                        return Ok(Value::str(out.stdout));
                    }
                    if let Some((_, val)) = out.anonymous_result {
                        return Ok(val);
                    }
                    return Ok(Value::Void);
                }
                "undo" => return Ok(Value::Bool(self.undo())),
                "redo" => return Ok(Value::Bool(self.redo())),
                "commit" => {
                    self.commit();
                    return Ok(Value::Bool(true));
                }
                "uml" => {
                    let source = match args.first() {
                        Some(Value::String(s)) => s.as_str(),
                        _ => return Err("mutonse:uml expects a string source argument".to_string()),
                    };
                    let kind = match args.get(1) {
                        Some(Value::String(k)) => match k.as_str() {
                            "sequence" => muton_lang::uml::UmlKind::Sequence,
                            "dag" => muton_lang::uml::UmlKind::Dag,
                            _ => muton_lang::uml::UmlKind::Object,
                        },
                        _ => muton_lang::uml::UmlKind::Object,
                    };
                    let ast = muton_lang::parse(source).map_err(|e| e.to_string())?;
                    let ir = muton_lang::ir::lower_to_ir(&ast, &self.id, "mcp");
                    let diagram = muton_lang::uml::generate_uml(
                        &ir,
                        kind,
                        muton_lang::uml::UmlFormat::Mermaid,
                    );
                    return Ok(Value::str(diagram));
                }
                _ => {}
            }
        }

        let (mut working_copy, started_at) = {
            let g = self.graph.read().expect("object graph poisoned");
            (g.clone_working_copy(), g.disposal_epoch())
        };
        let funcs_snapshot = self.funcs.read().expect("func registry poisoned").clone();
        let resolved_target = if !target_path.starts_with("mutonse.")
            && !funcs_snapshot.shared_roots.contains(target_path.split('.').next().unwrap_or(""))
        {
            let engine_target = format!("mutonse.{}.{target_path}", self.id);
            let engine_dot = format!("{engine_target}.");
            let exists_under_engine = working_copy
                .keys()
                .any(|k| k == &engine_target || k.starts_with(&engine_dot))
                || funcs_snapshot
                    .module_funcs
                    .keys()
                    .any(|(m, _)| m == &engine_target);
            if exists_under_engine {
                engine_target
            } else {
                target_path.to_string()
            }
        } else {
            target_path.to_string()
        };
        // What the engine itself provides sees only public data and never touches files.
        let mut public_only = false;
        if !is_admin {
            let g = self.graph.read().expect("object graph poisoned");
            let access = remote_access::peer_access(
                &funcs_snapshot,
                &g,
                &working_copy,
                &self.id,
                &resolved_target,
                selector,
                args,
            )
            .map_err(denied)?;
            if access == remote_access::PeerAccess::PublicData {
                public_only = true;
                working_copy.retain(|path, _| g.is_remotely_accessible(path));
            }
        }
        let (val, changes) = executor::execute_direct_message(
            &resolved_target,
            selector,
            args,
            working_copy,
            &self.id,
            &funcs_snapshot,
            &self.stdio,
        )
        .map_err(|e| e.message)?;

        if !changes.is_empty() {
            let pairs: Vec<(String, Value)> = changes
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            {
                let mut g = self.graph.write().expect("object graph poisoned");
                if let Some(path) = changes.keys().find(|p| g.disposed_after(p, started_at)) {
                    return Err(format!("object '{path}' belongs to a disposed boundary"));
                }
                if public_only {
                    if let Some(path) = changes.keys().find(|p| !g.can_remote_put(p)) {
                        return Err(format!(
                            "object '{path}' is not writable or its namespace forbids extension"
                        ));
                    }
                }
                g.attach(format!("remote_call:{target_path}:{selector}"), changes);
            }
            self.propagate_changes(&pairs, &[], &[]);
        }
        Ok(val)
    }

    /// Return the 64-bit content hash (ETag) for `path`.
    pub fn etag(&self, path: &str) -> u64 {
        self.graph
            .read()
            .expect("object graph poisoned")
            .etag(path)
    }

    /// Return the latest HLC timestamp recorded for `path`, or 0.
    pub fn hlc_of(&self, path: &str) -> u64 {
        self.graph
            .read()
            .expect("object graph poisoned")
            .hlc_of(path)
    }

    /// Generate a new HLC timestamp from this engine's clock.
    pub fn tick_hlc(&self) -> u64 {
        self.hlc.tick()
    }

    /// Return whether an object path belongs to a unified `public shared` namespace.
    pub fn is_shared(&self, path: &str) -> bool {
        self.graph
            .read()
            .expect("object graph poisoned")
            .is_shared(path)
    }

    pub(crate) fn join_shared_objects(&self, remote_id: &str, shared: BTreeMap<String, Value>) {
        if shared.is_empty() {
            return;
        }
        let mut g = self.graph.write().expect("object graph poisoned");
        for path in shared.keys() {
            g.mark_public(path.clone());
            if let Some((parent, _)) = path.rsplit_once('.') {
                if !parent.is_empty() {
                    g.mark_shared_namespace(parent.to_string());
                }
            }
        }
        let frozen = g.frozen_paths();
        g.attach_full_with_history(
            format!("share:{remote_id}"),
            shared,
            BTreeSet::new(),
            frozen,
            false,
        );
    }

    pub(crate) fn apply_mesh_replica_event(
        &self,
        origin_id: &str,
        target_path: String,
        value: Option<Value>,
        remote_hlc: u64,
        is_shared: bool,
        is_delete: bool,
        freeze_op: u32,
    ) {
        if remote_hlc > 0 {
            self.hlc.observe(remote_hlc);
        }
        let mut g = self.graph.write().expect("object graph poisoned");
        if g.is_disposed(&target_path) {
            return;
        }
        if !g.should_accept_remote(&target_path, remote_hlc, origin_id) {
            return;
        }
        if is_shared {
            g.mark_public(target_path.clone());
            if let Some((parent, _)) = target_path.rsplit_once('.') {
                if !parent.is_empty() {
                    g.mark_shared_namespace(parent.to_string());
                }
            }
        }
        g.record_hlc(target_path.clone(), remote_hlc, origin_id);
        let mut frozen = g.frozen_paths();
        match freeze_op {
            1 => {
                frozen.insert(target_path.clone());
            }
            2 => {
                frozen.remove(&target_path);
            }
            _ => {}
        }
        if is_delete {
            let mut del = BTreeSet::new();
            del.insert(target_path);
            g.attach_full_with_history(format!("mesh_del:{origin_id}"), BTreeMap::new(), del, frozen, false);
        } else if let Some(v) = value {
            let mut changes = BTreeMap::new();
            changes.insert(target_path, v);
            g.attach_full_with_history(format!("mesh:{origin_id}"), changes, BTreeSet::new(), frozen, false);
        } else if freeze_op != 0 {
            g.attach_full_with_history(
                format!("mesh_freeze:{origin_id}"),
                BTreeMap::new(),
                BTreeSet::new(),
                frozen,
                false,
            );
        }
    }

    pub(crate) fn apply_remote_put(
        &self,
        sender_id: &str,
        path: &str,
        value: Option<Value>,
        remote_hlc: u64,
        expected_etag: u64,
        is_delete: bool,
        freeze_op: u32,
    ) -> Result<(), String> {
        if remote_hlc > 0 {
            self.hlc.observe(remote_hlc);
        }
        let effective_hlc = if remote_hlc > 0 {
            remote_hlc
        } else {
            self.hlc.tick()
        };

        let resolved_remote_path;
        let path = if !path.starts_with("mutonse.") {
            let root_seg = path.split('.').next().unwrap_or("");
            let is_shared_root = self
                .funcs
                .read()
                .expect("func registry poisoned")
                .shared_roots
                .contains(root_seg);
            if !is_shared_root {
                let candidate = format!("mutonse.{}.{path}", self.id);
                let g = self.graph.read().expect("object graph poisoned");
                let snap = g.snapshot();
                let parent_exists = snap.contains_key(&candidate)
                    || candidate
                        .rsplit_once('.')
                        .is_some_and(|(parent, _)| {
                            let pd = format!("{parent}.");
                            snap.keys().any(|k| k == parent || k.starts_with(&pd))
                        });
                if parent_exists {
                    resolved_remote_path = candidate;
                    resolved_remote_path.as_str()
                } else {
                    path
                }
            } else {
                path
            }
        } else {
            path
        };

        let (applied, is_shared) = {
            let mut g = self.graph.write().expect("object graph poisoned");
            // Allow `unfreeze` (`freeze_op == 2`) on a frozen shared/public namespace unless `const`
            if freeze_op == 2 {
                if g.is_const(path) {
                    return Err(format!("cannot unfreeze const object '{path}'"));
                }
            } else if !g.can_remote_put(path) && !(freeze_op == 1 && g.is_shared(path)) {
                return Err(format!(
                    "object '{path}' is not writable or its namespace forbids extension"
                ));
            }
            if expected_etag != 0 {
                let cur_etag = g.etag(path);
                if cur_etag != expected_etag {
                    return Err(format!(
                        "CAS conflict on '{path}': expected etag {expected_etag:#x}, found {cur_etag:#x}"
                    ));
                }
            }
            if g.is_disposed(path) {
                return Err(format!("object '{path}' belongs to a disposed boundary"));
            }
            if !g.should_accept_remote(path, remote_hlc, sender_id) {
                return Ok(());
            }
            if !g.is_remotely_accessible(path) {
                g.mark_public(path);
            }
            let shared = g.is_shared(path);
            g.record_hlc(path, effective_hlc, sender_id);
            let mut frozen = g.frozen_paths();
            match freeze_op {
                1 => {
                    frozen.insert(path.to_string());
                }
                2 => {
                    frozen.remove(path);
                }
                _ => {}
            }
            if is_delete {
                let mut del = BTreeSet::new();
                del.insert(path.to_string());
                g.attach_full(format!("remote_del:{sender_id}"), BTreeMap::new(), del, frozen);
            } else if let Some(v) = value.clone() {
                let mut changes = BTreeMap::new();
                changes.insert(path.to_string(), v);
                g.attach_full(
                    format!("remote_put:{sender_id}"),
                    changes,
                    BTreeSet::new(),
                    frozen,
                );
            } else if freeze_op != 0 {
                g.attach_full(
                    format!("remote_freeze:{sender_id}"),
                    BTreeMap::new(),
                    BTreeSet::new(),
                    frozen,
                );
            }
            (true, shared)
        };

        if applied {
            let _ = self.mesh_tx.send(MeshUpdate::Object {
                origin_engine_id: sender_id.to_string(),
                path: path.to_string(),
                value,
                is_shared,
                is_delete,
                hlc: effective_hlc,
                freeze_op,
            });
        }
        Ok(())
    }

    fn propagate_changes(
        &self,
        changes: &[(String, Value)],
        deletes: &[String],
        freezes: &[(String, bool)],
    ) {
        if changes.is_empty() && deletes.is_empty() && freezes.is_empty() {
            return;
        }
        let peers_snapshot = self.peers.read().expect("peers lock poisoned").clone();
        let mut remote_pushes: Vec<(String, String, Option<Value>, u64, bool, u32)> = Vec::new();

        {
            let mut g = self.graph.write().expect("object graph poisoned");
            for (path, val) in changes {
                let hlc = self.hlc.tick();
                g.record_hlc(path.clone(), hlc, self.id.clone());
                let is_shared = g.is_shared(path);
                if g.is_remotely_accessible(path) || is_shared {
                    let _ = self.mesh_tx.send(MeshUpdate::Object {
                        origin_engine_id: self.id.clone(),
                        path: path.clone(),
                        value: Some(val.clone()),
                        is_shared,
                        is_delete: false,
                        hlc,
                        freeze_op: 0,
                    });
                }

                if is_shared {
                    for (_peer_id, endpoint) in &peers_snapshot {
                        remote_pushes.push((
                            endpoint.clone(),
                            path.clone(),
                            Some(val.clone()),
                            hlc,
                            false,
                            0,
                        ));
                    }
                } else if let Some(after_root) = path.strip_prefix("mutonse.") {
                    if let Some((peer_id, remote_path)) = after_root.split_once('.') {
                        if let Some(endpoint) = peers_snapshot.get(peer_id) {
                            remote_pushes.push((
                                endpoint.clone(),
                                remote_path.to_string(),
                                Some(val.clone()),
                                hlc,
                                false,
                                0,
                            ));
                        }
                    }
                }
            }

            for path in deletes {
                let hlc = self.hlc.tick();
                g.record_hlc(path.clone(), hlc, self.id.clone());
                let is_shared = g.is_shared(path);
                if g.is_remotely_accessible(path) || is_shared {
                    let _ = self.mesh_tx.send(MeshUpdate::Object {
                        origin_engine_id: self.id.clone(),
                        path: path.clone(),
                        value: None,
                        is_shared,
                        is_delete: true,
                        hlc,
                        freeze_op: 0,
                    });
                }
                if is_shared {
                    for (_peer_id, endpoint) in &peers_snapshot {
                        remote_pushes.push((endpoint.clone(), path.clone(), None, hlc, true, 0));
                    }
                }
            }

            for (path, is_frozen) in freezes {
                let hlc = self.hlc.tick();
                g.record_hlc(path.clone(), hlc, self.id.clone());
                let is_shared = g.is_shared(path);
                let freeze_op = if *is_frozen { 1 } else { 2 };
                if g.is_remotely_accessible(path) || is_shared {
                    let _ = self.mesh_tx.send(MeshUpdate::Object {
                        origin_engine_id: self.id.clone(),
                        path: path.clone(),
                        value: None,
                        is_shared,
                        is_delete: false,
                        hlc,
                        freeze_op,
                    });
                }
                if is_shared {
                    for (_peer_id, endpoint) in &peers_snapshot {
                        remote_pushes.push((
                            endpoint.clone(),
                            path.clone(),
                            None,
                            hlc,
                            false,
                            freeze_op,
                        ));
                    }
                }
            }
        }

        if !remote_pushes.is_empty() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                for (endpoint, remote_path, val, hlc, is_delete, freeze_op) in remote_pushes {
                    let sender = self.id.clone();
                    let has_bytes = val.as_ref().is_some_and(Value::has_bytes);
                    let (log, described) = (Arc::clone(&self.logger), remote_path.clone());
                    handle.spawn(async move {
                        let pushed = mesh::push_remote_put(
                            endpoint,
                            sender,
                            remote_path,
                            val,
                            hlc,
                            0,
                            is_delete,
                            freeze_op,
                        )
                        .await;
                        // An older peer never gets bytes, however often they are sent (ADR-028).
                        if let (Err(e), true) = (pushed, has_bytes) {
                            log.log(event_log::LogLevel::Warn, "mesh", format!("'{described}' was not sent: {e}"));
                        }
                    });
                }
            }
        }
    }

    /// Non-blocking snapshot read of an object path in the Object Graph.
    pub fn read(&self, path: &str) -> Option<Value> {
        self.graph
            .read()
            .expect("object graph poisoned")
            .read(path)
            .cloned()
    }

    /// Return all objects currently visible in the Object Graph.
    pub fn snapshot(&self) -> BTreeMap<String, Value> {
        self.graph
            .read()
            .expect("object graph poisoned")
            .snapshot()
    }

    /// Check whether an object path is marked `public`.
    pub fn is_public(&self, path: &str) -> bool {
        self.graph
            .read()
            .expect("object graph poisoned")
            .is_public(path)
    }

    /// Return the visibility of an object path (`Private`, `Protected`, or `Public`).
    pub fn visibility(&self, path: &str) -> muton_lang::ast::Visibility {
        self.graph
            .read()
            .expect("object graph poisoned")
            .visibility(path)
    }

    /// Return `(node_id, label, is_current)` for all nodes in the Object Graph.
    pub fn history_summary(&self) -> Vec<(usize, String, bool)> {
        self.graph
            .read()
            .expect("object graph poisoned")
            .history_summary()
    }

    /// Begin an interactive transaction savepoint.
    pub fn begin_transaction(&self) -> usize {
        self.graph
            .write()
            .expect("object graph poisoned")
            .begin_transaction()
    }

    /// Roll back to the most recent transaction savepoint.
    pub fn rollback_transaction(&self) -> bool {
        let (rolled, disposals) = self
            .graph
            .write()
            .expect("object graph poisoned")
            .rollback_transaction_with_disposals();
        if !disposals.is_empty() {
            let mut reg = self.funcs.write().expect("func registry poisoned");
            for d in disposals {
                reg.restore_boundary_funcs(*d.funcs);
            }
        }
        rolled
    }

    /// Undo one version in the Object Graph (interactive mode), restoring disposed boundary
    /// metadata & `FuncRegistry` entries when stepping back over a disposal node (ADR-027).
    pub fn undo(&self) -> bool {
        let (ok, disposed) = self
            .graph
            .write()
            .expect("object graph poisoned")
            .undo_with_disposal();
        if let Some(d) = disposed {
            self.funcs
                .write()
                .expect("func registry poisoned")
                .restore_boundary_funcs(*d.funcs);
        }
        ok
    }

    /// Redo one version in the Object Graph (interactive mode), re-disposing boundary
    /// definitions when stepping forward over a disposal node (ADR-027).
    pub fn redo(&self) -> bool {
        let (ok, prefix) = self
            .graph
            .write()
            .expect("object graph poisoned")
            .redo_with_disposal();
        if let Some(p) = prefix {
            let _ = self
                .funcs
                .write()
                .expect("func registry poisoned")
                .extract_boundary_funcs(&p);
        }
        ok
    }

    /// Finalize current Object Graph state and discard Undo buffers (and clear transaction stack).
    pub fn commit(&self) {
        self.graph.write().expect("object graph poisoned").commit();
    }

    /// Configure the Undo history retention limit (`None` = unlimited, ADR-027).
    pub fn set_max_history(&self, max_history: Option<usize>) {
        self.graph
            .write()
            .expect("object graph poisoned")
            .set_max_history(max_history);
    }

    /// Whether there is any state worth saving (values, or a history of changes).
    pub fn has_state(&self) -> bool {
        !self.graph.read().expect("object graph poisoned").is_pristine()
    }

    /// Number of distinct paths currently holding a lock (for leak diagnostics).
    pub fn active_lock_count(&self) -> usize {
        self.locks.active_lock_count()
    }

    /// Dispose an entire named boundary (values, attributes, and `FuncRegistry` definitions),
    /// ordering strictly via an exclusive `warding` lock and recording a tombstone generation
    /// so delayed writes cannot resurrect it (ADR-027).
    /// Returns `(resolved_path, removed_object_count)`.
    pub fn dispose_boundary(&self, target: &str) -> Result<(String, usize), String> {
        let target = target.trim();
        let engine_root = format!("mutonse.{}", self.id);
        if target.is_empty() || target == engine_root || target == "mutonse" {
            return Err(format!("cannot dispose root boundary '{target}'"));
        }

        let candidates = if target.starts_with("mutonse.") {
            vec![target.to_string()]
        } else {
            vec![
                format!("mutonse.{}.repl.{target}", self.id),
                format!("mutonse.{}.{target}", self.id),
                target.to_string(),
            ]
        };

        let resolved = {
            let g = self.graph.read().expect("object graph poisoned");
            let reg = self.funcs.read().expect("func registry poisoned");
            candidates
                .into_iter()
                .find(|cand| {
                    let prefix_dot = format!("{cand}.");
                    g.current_node()
                        .snapshot
                        .keys()
                        .any(|k| k == cand || k.starts_with(&prefix_dot))
                        || reg.has_boundary(cand)
                })
                .ok_or_else(|| format!("boundary '{target}' not found"))?
        };

        // Serialize disposal against any in-flight block touching this boundary.
        let _guard = self.locks.acquire(&[muton_lang::ir::LockTarget {
            target_path: resolved.clone(),
            mode: muton_lang::ir::LockMode::Write,
            warding: true,
        }]);

        let mut g = self.graph.write().expect("object graph poisoned");
        let mut reg = self.funcs.write().expect("func registry poisoned");
        let funcs = reg.extract_boundary_funcs(&resolved);
        let count = g.record_disposal(&resolved, funcs);
        let hist_warnings = g.take_history_warnings();
        drop(reg);
        drop(g);
        for w in hist_warnings {
            self.log_event(event_log::LogLevel::Warn, "history", w);
        }
        Ok((resolved, count))
    }

    /// Current number of version nodes held in the Object Graph.
    pub fn history_len(&self) -> usize {
        self.graph
            .read()
            .expect("object graph poisoned")
            .history_len()
    }

    /// Configure a persistence file path: immediately restores root objects if the file exists,
    /// and automatically saves root objects to this path when `Engine` is dropped.
    pub fn enable_state_file(&self, path: impl Into<PathBuf>) -> Result<usize, String> {
        let path = path.into();
        let restored = self.load_state(&path)?;
        state_file::remove_stale_temp_files(&path);
        *self.state_file.write().expect("state_file lock poisoned") = Some(path);
        Ok(restored)
    }

    /// Return the currently configured auto-save state file path, if any.
    pub fn state_file_path(&self) -> Option<PathBuf> {
        self.state_file
            .read()
            .expect("state_file lock poisoned")
            .clone()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if self.is_public_engine.load(Ordering::Acquire) {
            mesh::unregister_local_endpoint(&self.id);
        }
        if let Ok(guard) = self.state_file.read() {
            if let Some(path) = guard.as_ref() {
                let _ = self.save_state(path);
            }
        }
    }
}

/// Where a loaded import came from, so that it can be loaded again after a restart (ADR-026).
enum ImportOrigin {
    /// `.mtn` library, with the directory the module path is relative to.
    Library(PathBuf),
    /// Wasm or gRPC plugin. It may be unavailable when the state is restored.
    Plugin,
    Builtin,
}

/// Directory `module` was found in: `<root>/a/b.mtn` or `<root>/a/b/mod.mtn` for `a.b`.
fn library_root(file: &Path, module: &[String]) -> PathBuf {
    let file = fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    let is_mod_file = file.file_stem().is_some_and(|s| s == "mod")
        && module.last().is_some_and(|m| m != "mod");
    let up = module.len() + usize::from(is_mod_file);
    file.ancestors().nth(up).unwrap_or(Path::new("")).to_path_buf()
}

enum ImportSource {
    MutonFile(PathBuf),
    WasmFile(PathBuf),
    GrpcService(String),
}

fn is_builtin_virtual_import(mod_name: &str) -> bool {
    matches!(
        mod_name,
        "muton.io.console"
            | "muton.stdio"
            | "muton.fs"
            | "muton.path"
            | "muton.str"
            | "muton.array"
            | "muton.math"
            | "muton.time"
            | "muton.env"
            | "muton.http"
            | "muton.net"
            | "muton.script"
            | "muton.random"
            | "muton.csv"
            | "muton.bytes"
            | "muton.compress"
    )
}

/// Tells whether the script file at an include path, resolved from `base_dir`, may call
/// `muton.script:exit` itself or through a file it includes (ADR-029).
///
/// Any use of the name `exit` counts. A false hit only makes later blocks wait.
fn include_may_exit(
    prevalidated: &std::collections::HashMap<String, executor::PrevalidatedInclude>,
    base_dir: Option<&Path>,
) -> impl Fn(&str) -> bool + 'static {
    let exiting: std::collections::HashSet<String> = prevalidated
        .iter()
        .map(|(path, file)| (path, format!("{:?}", file.program)))
        .filter(|(_, ast)| ast.contains("\"exit\""))
        .map(|(path, _)| path.clone())
        .collect();
    // A file that includes others is counted as soon as any included file may exit.
    let including: std::collections::HashSet<String> = prevalidated
        .iter()
        .filter(|(_, file)| !exiting.is_empty() && format!("{:?}", file.program).contains("Include {"))
        .map(|(path, _)| path.clone())
        .collect();
    let base_dir = base_dir.map(Path::to_path_buf);
    move |path| {
        let resolved = base_dir.as_ref().map_or_else(|| PathBuf::from(path), |dir| dir.join(path));
        fs::canonicalize(resolved).is_ok_and(|p| {
            let p = p.to_string_lossy();
            exiting.contains(p.as_ref()) || including.contains(p.as_ref())
        })
    }
}

/// Parse a `mutonse:<selector> [args...]` or `mutonse:<selector>(arg1, arg2)` command body
/// into a message selector and argument list for boundary message dispatch.
fn parse_admin_message_call(body: &str) -> (String, Vec<Value>) {
    let trimmed = body.trim();
    if let Some(open) = trimmed.find('(') {
        if let Some(close) = trimmed.rfind(')') {
            if close > open {
                let selector = trimmed[..open].trim().to_string();
                let inner = trimmed[open + 1..close].trim();
                let args = if inner.is_empty() {
                    Vec::new()
                } else {
                    inner
                        .split(',')
                        .map(|tok| {
                            let t = tok.trim();
                            let unquoted = t
                                .strip_prefix('"')
                                .and_then(|s| s.strip_suffix('"'))
                                .or_else(|| t.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                                .unwrap_or(t);
                            Value::str(unquoted.to_string())
                        })
                        .collect()
                };
                return (selector, args);
            }
        }
    }
    let mut parts = trimmed.split_whitespace();
    let selector = parts.next().unwrap_or("").to_string();
    let args = parts
        .map(|p| {
            let unquoted = p
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| p.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                .unwrap_or(p);
            Value::str(unquoted.to_string())
        })
        .collect();
    (selector, args)
}

/// Reject `--oneshot` scripts whose surviving boundaries (`protected`/`public` + FQON or
/// `public shared`) reference variables, funcs or modules owned by the temporary file boundary (ADR-027).
fn check_oneshot_dangling_refs(ir: &IrProgram, file_ns: &str) -> Result<(), EngineError> {
    use muton_lang::ast::{Expr, ExprKind, ForInit, Stmt};

    let file_ns_dot = format!("{file_ns}.");
    let mut local_vars: BTreeSet<String> = BTreeSet::new();
    for b in &ir.blocks {
        for v in &b.init_vars {
            if let Some(rest) = v.path.strip_prefix(&file_ns_dot) {
                if !rest.is_empty() && !rest.contains('.') {
                    local_vars.insert(rest.to_string());
                }
            }
        }
    }
    let mut local_mods: BTreeSet<String> = BTreeSet::new();
    for m in &ir.modules {
        let full = m.full_name();
        if let Some(rest) = full.strip_prefix(&file_ns_dot) {
            if let Some(first) = rest.split('.').next() {
                if !first.is_empty() {
                    local_mods.insert(first.to_string());
                }
            }
        }
    }
    // Scripts taken in with `warding name "path";` live in the file boundary too.
    for b in &ir.blocks {
        for s in &b.body {
            if let Stmt::Include { name, .. } = s {
                let full = name.join(".");
                let local = full.strip_prefix(&file_ns_dot).unwrap_or(&full);
                if let [single] = local.split('.').collect::<Vec<_>>().as_slice() {
                    local_mods.insert(single.to_string());
                }
            }
        }
    }
    // File-level funcs are reclaimed as well, whether they are called or passed by name.
    local_vars.extend(ir.funcs.iter().map(|f| f.name.clone()));
    if local_vars.is_empty() && local_mods.is_empty() {
        return Ok(());
    }

    struct DangleChecker<'a> {
        local_vars: &'a BTreeSet<String>,
        local_mods: &'a BTreeSet<String>,
        file_ns_dot: &'a str,
        owner: &'a str,
        func_name: &'a str,
    }

    impl<'a> DangleChecker<'a> {
        fn err(&self, sym: &str) -> EngineError {
            EngineError::Runtime(RuntimeError::with_code(
                "lifetime.dangling_reference",
                format!(
                    "oneshot boundary '{}:{}' references file-local symbol '{sym}' which would be reclaimed on exit",
                    self.owner, self.func_name
                ),
            ))
        }

        fn member_chain(expr: &Expr, out: &mut Vec<String>) -> bool {
            match &expr.kind {
                ExprKind::Ident(name) => {
                    out.push(name.clone());
                    true
                }
                ExprKind::Member { target, field } => {
                    if Self::member_chain(target, out) {
                        out.push(field.clone());
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            }
        }

        fn walk_expr(&self, expr: &Expr, shadowed: &BTreeSet<String>) -> Result<(), EngineError> {
            match &expr.kind {
                ExprKind::Literal(_) => Ok(()),
                ExprKind::Ident(name) => {
                    if !shadowed.contains(name)
                        && (self.local_vars.contains(name) || self.local_mods.contains(name))
                    {
                        return Err(self.err(name));
                    }
                    Ok(())
                }
                ExprKind::Member { target, .. } => {
                    let mut chain = Vec::new();
                    if Self::member_chain(expr, &mut chain) {
                        let full = chain.join(".");
                        if full.starts_with(self.file_ns_dot) {
                            return Err(self.err(&full));
                        }
                        if let Some(root) = chain.first() {
                            if !shadowed.contains(root)
                                && (self.local_mods.contains(root) || self.local_vars.contains(root))
                            {
                                return Err(self.err(root));
                            }
                        }
                        Ok(())
                    } else {
                        self.walk_expr(target, shadowed)
                    }
                }
                ExprKind::Array(elems) => {
                    for e in elems {
                        self.walk_expr(e, shadowed)?;
                    }
                    Ok(())
                }
                ExprKind::Unary { expr: inner, .. } => self.walk_expr(inner, shadowed),
                ExprKind::Binary { left, right, .. } => {
                    self.walk_expr(left, shadowed)?;
                    self.walk_expr(right, shadowed)
                }
                ExprKind::Assign { target, value, .. } => {
                    self.walk_expr(target, shadowed)?;
                    self.walk_expr(value, shadowed)
                }
                ExprKind::Index { target, index } => {
                    self.walk_expr(target, shadowed)?;
                    self.walk_expr(index, shadowed)
                }
                ExprKind::Call { callee, args } => {
                    self.walk_expr(callee, shadowed)?;
                    for a in args {
                        self.walk_expr(a, shadowed)?;
                    }
                    Ok(())
                }
                ExprKind::Message { target, args, .. } => {
                    self.walk_expr(target, shadowed)?;
                    for a in args {
                        self.walk_expr(a, shadowed)?;
                    }
                    Ok(())
                }
                ExprKind::PipeRecover {
                    expr: inner,
                    err_var,
                    recover_body,
                } => {
                    self.walk_expr(inner, shadowed)?;
                    let mut inner_shadow = shadowed.clone();
                    if let Some(ev) = err_var {
                        inner_shadow.insert(ev.clone());
                    }
                    self.walk_stmts(recover_body, &mut inner_shadow)
                }
                ExprKind::Lambda {
                    captures,
                    params,
                    body,
                    ..
                } => {
                    for cap in captures {
                        let full = cap.join(".");
                        if full.starts_with(self.file_ns_dot) {
                            return Err(self.err(&full));
                        }
                        if let Some(root) = cap.first() {
                            if !shadowed.contains(root)
                                && (self.local_vars.contains(root) || self.local_mods.contains(root))
                            {
                                return Err(self.err(root));
                            }
                        }
                    }
                    let mut inner_shadow = shadowed.clone();
                    for p in params {
                        inner_shadow.insert(p.name.clone());
                    }
                    self.walk_stmts(body, &mut inner_shadow)
                }
            }
        }

        fn walk_vardecl(
            &self,
            decl: &muton_lang::ast::VarDecl,
            shadowed: &mut BTreeSet<String>,
        ) -> Result<(), EngineError> {
            for b in &decl.bindings {
                if let Some(ref init) = b.init {
                    self.walk_expr(init, shadowed)?;
                }
                shadowed.insert(b.name.clone());
            }
            Ok(())
        }

        fn walk_stmts(
            &self,
            stmts: &[Stmt],
            shadowed: &mut BTreeSet<String>,
        ) -> Result<(), EngineError> {
            for s in stmts {
                self.walk_stmt(s, shadowed)?;
            }
            Ok(())
        }

        fn walk_stmt(
            &self,
            stmt: &Stmt,
            shadowed: &mut BTreeSet<String>,
        ) -> Result<(), EngineError> {
            match stmt {
                Stmt::VarDecl(v) | Stmt::Define(v) => self.walk_vardecl(v, shadowed),
                Stmt::Condition { expr, .. } | Stmt::Expr { expr, .. } => {
                    self.walk_expr(expr, shadowed)
                }
                Stmt::Loop { body, .. } | Stmt::Block { stmts: body, .. } => {
                    let mut inner = shadowed.clone();
                    self.walk_stmts(body, &mut inner)
                }
                Stmt::While { condition, body, .. } | Stmt::DoWhile { body, condition, .. } => {
                    self.walk_expr(condition, shadowed)?;
                    let mut inner = shadowed.clone();
                    self.walk_stmts(body, &mut inner)
                }
                Stmt::For {
                    init,
                    condition,
                    post,
                    body,
                    ..
                } => {
                    let mut inner = shadowed.clone();
                    match init {
                        ForInit::VarDecl(v) => self.walk_vardecl(v, &mut inner)?,
                        ForInit::Expr(e) => self.walk_expr(e, &inner)?,
                        ForInit::Empty => {}
                    }
                    if let Some(c) = condition {
                        self.walk_expr(c, &inner)?;
                    }
                    if let Some(p) = post {
                        self.walk_expr(p, &inner)?;
                    }
                    self.walk_stmts(body, &mut inner)
                }
                Stmt::ForEach {
                    ident,
                    iterable,
                    body,
                    ..
                } => {
                    self.walk_expr(iterable, shadowed)?;
                    let mut inner = shadowed.clone();
                    inner.insert(ident.clone());
                    self.walk_stmts(body, &mut inner)
                }
                Stmt::If {
                    condition,
                    then_body,
                    else_ifs,
                    else_body,
                    ..
                } => {
                    self.walk_expr(condition, shadowed)?;
                    self.walk_stmts(then_body, &mut shadowed.clone())?;
                    for (cond, eb) in else_ifs {
                        self.walk_expr(cond, shadowed)?;
                        self.walk_stmts(eb, &mut shadowed.clone())?;
                    }
                    if let Some(eb) = else_body {
                        self.walk_stmts(eb, &mut shadowed.clone())?;
                    }
                    Ok(())
                }
                Stmt::Switch {
                    expr,
                    cases,
                    default,
                    ..
                } => {
                    self.walk_expr(expr, shadowed)?;
                    for c in cases {
                        self.walk_stmts(&c.body, &mut shadowed.clone())?;
                    }
                    if let Some(def) = default {
                        self.walk_stmts(def, &mut shadowed.clone())?;
                    }
                    Ok(())
                }
                Stmt::Return { value: Some(e), .. } => self.walk_expr(e, shadowed),
                Stmt::Bail { args, .. } => {
                    for a in args {
                        self.walk_expr(a, shadowed)?;
                    }
                    Ok(())
                }
                Stmt::TryRecover {
                    retries,
                    body,
                    err_var,
                    recover_body,
                    ..
                } => {
                    if let Some(r) = retries {
                        self.walk_expr(r, shadowed)?;
                    }
                    self.walk_stmts(body, &mut shadowed.clone())?;
                    if let Some(rb) = recover_body {
                        let mut inner = shadowed.clone();
                        if let Some(ev) = err_var {
                            inner.insert(ev.clone());
                        }
                        self.walk_stmts(rb, &mut inner)?;
                    }
                    Ok(())
                }
                Stmt::Return { value: None, .. }
                | Stmt::Break(_)
                | Stmt::Continue(_)
                | Stmt::Use { .. }
                | Stmt::Include { .. }
                | Stmt::Empty(_) => Ok(()),
            }
        }
    }

    for m in &ir.modules {
        let full = m.full_name();
        if full == file_ns || full.starts_with(&file_ns_dot) {
            continue;
        }
        let own_vars: BTreeSet<String> = m
            .vars
            .iter()
            .filter_map(|v| v.path.rsplit('.').next().map(str::to_string))
            .chain(m.funcs.iter().map(|f| f.name.clone()))
            .collect();
        for f in &m.funcs {
            // Runs once at the declaration, before the file boundary is reclaimed (ADR-022).
            if f.name.starts_with(muton_lang::boundary_init::BOUNDARY_INIT_PREFIX) {
                continue;
            }
            let mut shadowed = own_vars.clone();
            for p in &f.params {
                shadowed.insert(p.name.clone());
            }
            let checker = DangleChecker {
                local_vars: &local_vars,
                local_mods: &local_mods,
                file_ns_dot: &file_ns_dot,
                owner: &full,
                func_name: &f.name,
            };
            checker.walk_stmts(&f.body, &mut shadowed)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_hello_world() {
        let engine = Engine::new("local");
        let out = engine
            .run_source(
                r#"
                import muton.io.console;
                stdout << "Hello, World!" << endl;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "Hello, World!\n");
    }

    #[test]
    fn run_while_loop_promise_dag_and_undo_commit() {
        let engine = Engine::new("local");
        let out = engine
            .run_interactive(
                r#"
                var i = 0;
                i = i + 5;
                while (i < 10) {
                    i = i + 1;
                }
                "#,
            )
            .unwrap();
        assert_eq!(out.executed_blocks, 2);
        assert_eq!(
            engine.read("mutonse.local.repl.i"),
            Some(Value::Int(10))
        );

        // Undo back to Block 0's output (`i = 5`)
        assert!(engine.undo());
        assert_eq!(engine.read("mutonse.local.repl.i"), Some(Value::Int(5)));

        // Redo forward to Block 1's output (`i = 10`)
        assert!(engine.redo());
        assert_eq!(
            engine.read("mutonse.local.repl.i"),
            Some(Value::Int(10))
        );

        // Commit discards Undo buffers
        assert!(engine.history_len() > 1);
        engine.commit();
        assert_eq!(engine.history_len(), 1);
        assert_eq!(
            engine.read("mutonse.local.repl.i"),
            Some(Value::Int(10))
        );
    }

    #[test]
    fn run_parallel_blocks_on_distinct_boundaries() {
        let engine = Engine::new("local");
        let out = engine
            .run_source(
                r#"
                warding space.a { var x = 0; }
                unwarded space.b { var y = 0; }
                warding {
                    space.a.x = 42;
                }
                unwarded {
                    space.b.y = 99;
                }
                "#,
            )
            .unwrap();
        assert_eq!(out.executed_blocks, 2);
        assert_eq!(
            engine.read("mutonse.local.script_1.space.a.x"),
            Some(Value::Int(42))
        );
        assert_eq!(
            engine.read("mutonse.local.script_1.space.b.y"),
            Some(Value::Int(99))
        );
    }

    #[test]
    fn fail_fast_does_not_attach_on_division_by_zero() {
        let engine = Engine::new("local");
        engine
            .run_interactive("safe.box { var v = 0; } { safe.box.v = 7; }")
            .unwrap();
        assert_eq!(
            engine.read("mutonse.local.repl.safe.box.v"),
            Some(Value::Int(7))
        );

        let err = engine.run_interactive("{ safe.box.v = 100; safe.box.v = 1 / 0; }");
        assert!(err.is_err());
        // Working copy was discarded without attaching -> original value 7 preserved!
        assert_eq!(
            engine.read("mutonse.local.repl.safe.box.v"),
            Some(Value::Int(7))
        );
    }

    #[test]
    fn interactive_repl_persistence_and_transaction_rollback() {
        let engine = Engine::new("local");
        engine.run_interactive("var x = 10;").unwrap();
        engine.run_interactive("x = x + 5;").unwrap();
        assert_eq!(engine.read("mutonse.local.repl.x"), Some(Value::Int(15)));

        assert_eq!(engine.begin_transaction(), 1);
        engine.run_interactive("x = 999;").unwrap();
        assert_eq!(engine.read("mutonse.local.repl.x"), Some(Value::Int(999)));

        assert!(engine.rollback_transaction());
        assert_eq!(engine.read("mutonse.local.repl.x"), Some(Value::Int(15)));
    }

    #[test]
    fn bare_expression_creates_anonymous_object_in_graph() {
        let engine = Engine::new("local");
        let out = engine.run_interactive("1 + 1;").unwrap();
        assert_eq!(
            out.anonymous_result,
            Some(("mutonse.local.repl.anonymous_1".to_string(), Value::Int(2)))
        );
        assert_eq!(
            engine.read("mutonse.local.repl.anonymous_1"),
            Some(Value::Int(2))
        );
        assert!(engine.undo());
        assert_eq!(engine.read("mutonse.local.repl.anonymous_1"), None);
    }

    #[test]
    fn spawn_issues_unique_identifier_safe_engine_ids() {
        let e1 = Engine::spawn();
        let e2 = Engine::spawn();
        assert_ne!(e1.id, e2.id);
        assert!(e1.id.starts_with("e_"));
        assert!(e1.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        // Engine properties are separate from the root Object Graph memory space
        assert!(e1.snapshot().is_empty());
        let out = e1.run_source("stdout << mutonse.id;").unwrap();
        assert_eq!(out.stdout, e1.id);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn grpc_two_node_mesh_sync_and_remote_put() {
        let engine_a = Arc::new(Engine::spawn());
        let engine_b = Arc::new(Engine::spawn());

        // Engine A declares a `public` module, a `protected` module, and a `private` module
        engine_a
            .run_source(
                r#"
                public shared.space {
                    public var count = 10;
                }
                protected guarded.box {
                    var value = 50;
                }
                internal.vault {
                    var secret = 99;
                }
                "#,
            )
            .unwrap();

        // Start Engine A's gRPC server on an ephemeral loopback port
        assert!(!engine_a.is_engine_public());
        let (addr_a, _srv) = engine_a
            .serve_grpc("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        assert!(engine_a.is_engine_public());

        // Engine B connects to Engine A by `mutonse.<engine_a.id>` via local registry!
        let peer = engine_b
            .connect_peer(format!("mutonse.{}", engine_a.id))
            .await
            .unwrap();
        assert_eq!(peer.engine_id, engine_a.id);
        assert_eq!(peer.endpoint, format!("http://{addr_a}"));

        let mounted_count = format!("mutonse.{}.shared.space.count", engine_a.id);
        let mounted_secret = format!("mutonse.{}.internal.vault.secret", engine_a.id);

        assert_eq!(engine_b.read(&mounted_count), Some(Value::Int(10)));
        // Non-public objects are NOT exposed over gRPC
        assert_eq!(engine_b.read(&mounted_secret), None);

        // 1. Update on Engine A propagates live to Engine B via JoinMesh stream
        engine_a.run_source("{ shared.space.count = 42; }").unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert_eq!(engine_b.read(&mounted_count), Some(Value::Int(42)));

        // 2. Update mounted remote object on Engine B propagates back to Engine A via PutObject
        engine_b
            .run_source(&format!("{{ {mounted_count} = 100; }}"))
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert_eq!(
            engine_a.read(&format!("mutonse.{}.shared.space.count", engine_a.id)),
            Some(Value::Int(100))
        );

        // 3. Declaring a brand-new qualified `var` inside Engine A's `public` module from Engine B
        let new_remote_var = format!("mutonse.{}.shared.space.added", engine_a.id);
        engine_b
            .run_source(&format!("var {new_remote_var} = 777;"))
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert_eq!(engine_a.read(&new_remote_var), Some(Value::Int(777)));
        assert!(engine_a.is_public(&new_remote_var));

        // 4. `protected` module allows reading/writing existing variable, but FORBIDS adding a new variable
        let guarded_val = format!("mutonse.{}.guarded.box.value", engine_a.id);
        assert_eq!(engine_b.read(&guarded_val), Some(Value::Int(50)));
        engine_b
            .run_source(&format!("{{ {guarded_val} = 55; }}"))
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert_eq!(engine_a.read(&guarded_val), Some(Value::Int(55)));

        let forbidden_ext = format!("mutonse.{}.guarded.box.injected", engine_a.id);
        engine_b
            .run_source(&format!("var {forbidden_ext} = 999;"))
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert_eq!(engine_a.read(&forbidden_ext), None);
    }

    #[test]
    fn memory_space_messaging_with_colon_functor() {
        let engine = Engine::new("local");
        engine
            .run_interactive(
                r#"
                SampleA {
                    var x = 1;
                    var y = 2;
                }
                "#,
            )
            .unwrap();

        let count_out = engine.run_interactive("SampleA:count;").unwrap();
        assert_eq!(
            count_out.anonymous_result.map(|(_, v)| v),
            Some(Value::Int(2))
        );

        let ls_out = engine.run_interactive("SampleA:ls;").unwrap();
        assert_eq!(
            ls_out.anonymous_result.map(|(_, v)| v),
            Some(Value::array(vec![
                Value::str("mutonse.local.repl.SampleA.x".to_string()),
                Value::str("mutonse.local.repl.SampleA.y".to_string()),
            ]))
        );
    }

    #[test]
    fn func_module_scoped_and_generic_two_stage_resolution() {
        let engine = Engine::new("local");
        let out = engine
            .run_source(
                r#"
                SampleA {
                    var num = 42;
                    func Count {
                        return num;
                    }
                }
                public SampleB {
                    var count = 7;
                }
                func Count<T> {
                    return T.count;
                }
                func Add<T>(n) {
                    T.count += n;
                    return T.count;
                }
                stdout << SampleA:Count << "," << SampleB:Count << "," << SampleB:Add(5);
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "42,7,12");
        assert_eq!(
            engine.read("mutonse.local.SampleB.count"),
            Some(Value::Int(12))
        );
        assert!(engine.is_public("mutonse.local.SampleB.count"));
    }

    #[test]
    fn contract_enforces_structural_typing_and_fails_fast() {
        let engine = Engine::new("local");
        engine
            .run_interactive(
                r#"
                contract Countable {
                    var count : integer;
                }
                GoodObj {
                    var count = 99;
                }
                WrongTypeObj {
                    var count = "not_a_number";
                }
                MissingFieldObj {
                    var num = 1;
                }
                func ReadCount<T : Countable> {
                    return T.count;
                }
                "#,
            )
            .unwrap();

        // Satisfies contract
        let ok = engine.run_interactive("stdout << GoodObj:ReadCount;").unwrap();
        assert_eq!(ok.stdout, "99");

        // Wrong field type -> ContractViolation
        let err_type = engine.run_interactive("WrongTypeObj:ReadCount;");
        assert!(err_type.is_err());
        assert!(err_type.unwrap_err().to_string().contains("ContractViolation"));

        // Missing field -> ContractViolation
        let err_missing = engine.run_interactive("MissingFieldObj:ReadCount;");
        assert!(err_missing.is_err());
        assert!(err_missing.unwrap_err().to_string().contains("ContractViolation"));
    }

    #[test]
    fn import_resolves_muton_library_files_and_detects_missing_or_circular() {
        let tmp = std::env::temp_dir().join(format!("muton_import_test_{}", Engine::generate_id()));
        let pkg_dir = tmp.join("mylib");
        fs::create_dir_all(&pkg_dir).unwrap();

        fs::write(
            pkg_dir.join("math.mtn"),
            r#"
            contract HasVal { var val : integer; }
            func Double<T : HasVal> {
                T.val = T.val * 2;
                return T.val;
            }
            "#,
        )
        .unwrap();

        fs::write(pkg_dir.join("cyc_a.mtn"), "import mylib.cyc_b;").unwrap();
        fs::write(pkg_dir.join("cyc_b.mtn"), "import mylib.cyc_a;").unwrap();
        fs::write(pkg_dir.join("legacy.muton"), "var ignored = 1;").unwrap();

        let engine = Engine::new("local");
        engine.add_search_path(&tmp);

        let out = engine
            .run_source(
                r#"
                import mylib.math;
                Box { var val = 21; }
                stdout << Box:Double;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "42");

        // Missing module -> clear error
        let missing = engine.run_source("import mylib.nonexistent;");
        assert!(missing.is_err());
        assert!(missing.unwrap_err().to_string().contains("not found"));

        // Circular import -> clear error
        let cyc = engine.run_source("import mylib.cyc_a;");
        assert!(cyc.is_err());
        assert!(cyc.unwrap_err().to_string().contains("circular import"));

        // Legacy `.muton` extension is no longer resolved by `import`
        let legacy = engine.run_source("import mylib.legacy;");
        assert!(legacy.is_err());
        assert!(legacy.unwrap_err().to_string().contains("not found"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn builtin_native_muton_fs_read_write_exists() {
        let tmp_file = std::env::temp_dir().join(format!("muton_fs_{}.txt", Engine::generate_id()));
        let path_str = tmp_file.to_string_lossy().replace('\\', "/");

        let engine = Engine::new("local");
        let out = engine
            .run_source(&format!(
                r#"
                import muton.fs;
                muton.fs:write("{path_str}", "hello from muton.fs");
                stdout << muton.fs:exists("{path_str}") << ":" << muton.fs:read("{path_str}");
                "#
            ))
            .unwrap();
        assert_eq!(out.stdout, "true:hello from muton.fs");
        let _ = fs::remove_file(&tmp_file);
    }

    #[test]
    fn stdio_echo_loop_terminates_cleanly_on_eof_and_supports_stderr() {
        let engine = Engine::new("local");
        engine.set_stdin("line1\nline2\n");
        let out = engine
            .run_source(
                r#"
                import muton.stdio;
                loop { stdout << stdin; }
                stderr << "done!" << endl;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "line1\nline2\n");
        assert_eq!(out.stderr, "done!\n");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn grpc_plugin_remote_call_message() {
        let plugin_engine = Arc::new(Engine::spawn());
        plugin_engine
            .run_source(
                r#"
                public greeter {
                    var prefix = "Hello, ";
                    func Greet(name) {
                        return prefix + name + "!";
                    }
                }
                func Multiply(a, b) {
                    return a * b;
                }
                "#,
            )
            .unwrap();

        let (addr, _srv) = plugin_engine
            .serve_grpc("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();

        let client_engine = Arc::new(Engine::spawn());

        // 1. Mount as a third-party gRPC plugin under custom namespace `ext`
        client_engine.mount_plugin("ext", format!("http://{addr}"));
        let out = client_engine
            .run_source(
                r#"
                stdout << ext.greeter:Greet("muton") << " / " << ext:Multiply(6, 7);
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "Hello, muton! / 42");

        // 2. Also callable via `connect_peer` (`mutonse.<plugin_id>.greeter:Greet(...)`)
        client_engine
            .connect_peer(format!("mutonse.{}", plugin_engine.id))
            .await
            .unwrap();
        let out2 = client_engine
            .run_source(&format!(
                "stdout << mutonse.{}.greeter:Greet(\"mesh\");",
                plugin_engine.id
            ))
            .unwrap();
        assert_eq!(out2.stdout, "Hello, mesh!");

        // 3. Forward pipeline `>>` (thread-first: `"Hello, mutons!"` is inserted as 1st arg `body`)
        plugin_engine
            .run_source(
                r#"
                public curl {
                    func Post(body, url) {
                        return "POST " + url + " [" + body + "]";
                    }
                }
                "#,
            )
            .unwrap();
        let out3 = client_engine
            .run_source(
                r#"
                "Hello, mutons!" >> ext.curl:Post("https://example.com") >> stdout;
                "#,
            )
            .unwrap();
        assert_eq!(out3.stdout, "POST https://example.com [Hello, mutons!]");
    }

    #[test]
    fn wasm_plugin_execution_pipeline_and_trap_safety() {
        let wasm_bytes = wat::parse_str(
            r#"
            (module
                (func (export "add") (param i64 i64) (result i64)
                    local.get 0
                    local.get 1
                    i64.add)
                (func (export "div") (param i32 i32) (result i32)
                    local.get 0
                    local.get 1
                    i32.div_s)
            )
            "#,
        )
        .unwrap();

        let engine = Engine::new("local");
        engine.load_wasm_bytes("wasm.math", &wasm_bytes).unwrap();

        let out = engine
            .run_source(
                r#"
                stdout << wasm.math:add(10, 32) << " / ";
                100 >> wasm.math:div(4) >> stdout;
                "#,
            )
            .unwrap();
        // `100 >> wasm.math:div(4)` inserts 100 as 1st arg -> 100/4=25
        assert_eq!(out.stdout, "42 / 25");

        let out2 = engine
            .run_source(r#"stdout << wasm.math:div(100, 4);"#)
            .unwrap();
        assert_eq!(out2.stdout, "25");

        // Wasm division-by-zero traps cleanly without crashing mutonse!
        let err = engine.run_source(r#"wasm.math:div(10, 0);"#);
        assert!(err.is_err());
        assert!(err.unwrap_err().to_string().contains("Wasm trap"));
    }

    #[test]
    fn wasm_protobuf_abi_and_unified_wasm_import() {
        use prost::Message;

        // Pre-encode a real Protobuf CallMessageResponse returning a String value
        let resp = pb::CallMessageResponse {
            ok: true,
            result: Some(mesh::value_to_proto(&Value::str(
                "Hello from Wasm Protobuf!".to_string(),
            ))),
            error: String::new(),
        };
        let resp_bytes = resp.encode_to_vec();
        let resp_hex: String = resp_bytes.iter().map(|b| format!("\\{b:02x}")).collect();
        let resp_len = resp_bytes.len();
        // Pack (ptr=256, len=resp_len) into i64: (256 << 32) | resp_len
        let packed: i64 = ((256u64 << 32) | (resp_len as u64)) as i64;

        let wat_src = format!(
            r#"
            (module
                (memory (export "memory") 1)
                (data (i32.const 256) "{resp_hex}")
                (func (export "muton_alloc") (param i32) (result i32)
                    i32.const 1024)
                (func (export "muton_call") (param i32 i32) (result i64)
                    i64.const {packed})
            )
            "#
        );
        let wasm_bytes = wat::parse_str(&wat_src).unwrap();

        let tmp = std::env::temp_dir().join(format!("muton_wasm_imp_{}", Engine::generate_id()));
        let pkg_dir = tmp.join("wpkg");
        fs::create_dir_all(&pkg_dir).unwrap();
        fs::write(pkg_dir.join("greet.wasm"), &wasm_bytes).unwrap();

        let engine = Engine::new("local");
        engine.add_search_path(&tmp);

        // Unified `import wpkg.greet;` discovers `wpkg/greet.wasm` automatically!
        let out = engine
            .run_source(
                r#"
                import wpkg.greet;
                stdout << wpkg.greet:Hello("muton");
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "Hello from Wasm Protobuf!");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unified_import_discovers_grpc_service_mesh_plugin() {
        let svc_engine = Arc::new(Engine::spawn());
        svc_engine
            .run_source(
                r#"
                func Ping {
                    return "pong from service mesh";
                }
                "#,
            )
            .unwrap();

        let (addr, _srv) = svc_engine
            .serve_grpc("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();

        let svc_name = format!("mesh.svc_{}", svc_engine.id);
        mesh::register_service(&svc_name, &format!("http://{addr}"));

        let client = Engine::spawn();
        let out = client
            .run_source(&format!(
                r#"
                import {svc_name};
                stdout << {svc_name}:Ping;
                "#
            ))
            .unwrap();
        assert_eq!(out.stdout, "pong from service mesh");

        mesh::unregister_service(&svc_name);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn network_service_mesh_propagates_services_across_mutonse_nodes() {
        // 1. Standalone plugin node (not registered in local OS file registry!)
        let plugin_node = Arc::new(Engine::spawn());
        plugin_node
            .run_source(
                r#"
                func Ping {
                    return "pong over network";
                }
                "#,
            )
            .unwrap();
        let (plugin_addr, _plugin_srv) = plugin_node
            .serve_grpc("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let plugin_url = format!("http://{plugin_addr}");

        // 2. Hub node A registers `net.ping` in its in-memory Service Mesh catalog
        //    (without writing to local OS file registry, proving pure gRPC network sync).
        let hub_a = Arc::new(Engine::spawn());
        hub_a.register_mesh_service("net.ping", &plugin_url);
        let (hub_a_addr, _hub_a_srv) = hub_a
            .serve_grpc("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();

        // 3. Remote node B connects to Hub A over gRPC
        let remote_b = Arc::new(Engine::spawn());
        remote_b
            .connect_peer(&format!("http://{hub_a_addr}"))
            .await
            .unwrap();

        // Initial Handshake sync: remote_b already knows `net.ping`!
        let out_initial = remote_b
            .run_source(
                r#"
                import net.ping;
                stdout << net.ping:Ping;
                "#,
            )
            .unwrap();
        assert_eq!(out_initial.stdout, "pong over network");

        // 4. Live forward gossip (Hub A -> Remote B via JoinMesh stream):
        //    Register a new service AFTER Remote B is connected.
        hub_a.register_mesh_service("net.live", &plugin_url);
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        let out_live = remote_b
            .run_source(
                r#"
                import net.live;
                stdout << net.live:Ping;
                "#,
            )
            .unwrap();
        assert_eq!(out_live.stdout, "pong over network");

        // 5. Reverse gossip (Remote B -> Hub A via AnnounceService RPC):
        remote_b.register_mesh_service("net.from_b", &plugin_url);
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        let out_reverse = hub_a
            .run_source(
                r#"
                import net.from_b;
                stdout << net.from_b:Ping;
                "#,
            )
            .unwrap();
        assert_eq!(out_reverse.stdout, "pong over network");
    }

    #[test]
    fn root_state_serialization_persists_on_drop_and_restores_on_startup() {
        let state_path = std::env::temp_dir()
            .join(format!("muton_state_test_{}.bin", Engine::generate_id()));
        let _ = fs::remove_file(&state_path);

        // Session 1: starts with non-existent state file -> creates objects -> drops (auto-saves)
        {
            let engine1 = Engine::spawn();
            let restored = engine1.enable_state_file(&state_path).unwrap();
            assert_eq!(restored, 0);

            engine1
                .run_interactive(
                    r#"
                    var local_x = 123;
                    public App {
                        var count = 42;
                        var title = "hello muton";
                    }
                    protected Vault {
                        var secret = 999;
                    }
                    "#,
                )
                .unwrap();
        } // `engine1` dropped here -> automatically serialized to `state_path`!

        assert!(state_path.exists());

        // Session 2: brand new engine with a different ID restores everything on startup!
        let engine2 = Engine::spawn();
        let restored = engine2.enable_state_file(&state_path).unwrap();
        assert_eq!(restored, 4);

        // Module objects and their visibility / public namespaces are preserved
        let app_prefix = format!("mutonse.{}.App", engine2.id);
        let vault_prefix = format!("mutonse.{}.Vault", engine2.id);
        let snap = engine2.snapshot();
        let app_count_key = snap
            .keys()
            .find(|k| k.ends_with(".App.count"))
            .unwrap()
            .clone();
        let app_title_key = snap
            .keys()
            .find(|k| k.ends_with(".App.title"))
            .unwrap()
            .clone();
        let vault_secret_key = snap
            .keys()
            .find(|k| k.ends_with(".Vault.secret"))
            .unwrap()
            .clone();
        let _ = (app_prefix, vault_prefix);
        assert_eq!(engine2.read(&app_count_key), Some(Value::Int(42)));
        assert_eq!(
            engine2.read(&app_title_key),
            Some(Value::str("hello muton".to_string()))
        );
        assert_eq!(engine2.read(&vault_secret_key), Some(Value::Int(999)));
        assert_eq!(
            engine2.visibility(&app_count_key),
            muton_lang::ast::Visibility::Public
        );
        assert_eq!(
            engine2.visibility(&vault_secret_key),
            muton_lang::ast::Visibility::Protected
        );

        // REPL-scoped variable is remapped to the new engine's ID
        let out = engine2
            .run_interactive(r#"stdout << local_x << "," << App.count;"#)
            .unwrap();
        assert_eq!(out.stdout, "123,42");

        // Disable auto-save before deleting temp file so Drop won't recreate it
        drop(engine2);
        let _ = fs::remove_file(&state_path);
    }

    #[test]
    fn object_builtin_serialize_and_restore_text_binary_file_and_pipeline() {
        let engine = Engine::new("local");
        let tmp_dir =
            std::env::temp_dir().join(format!("muton_obj_ser_{}", Engine::generate_id()));
        fs::create_dir_all(&tmp_dir).unwrap();
        let txt_file = tmp_dir.join("sample.txt");
        let bin_file = tmp_dir.join("sample.bin");
        let txt_path = txt_file.to_string_lossy().replace('\\', "/");
        let bin_path = bin_file.to_string_lossy().replace('\\', "/");

        let script = format!(
            r#"
            SampleA {{
                var count = 42;
                var name = "Hello\nmuton";
                var ratio = 3.5;
                var active = true;
            }}

            // 1. In-memory text serialize & restore into SampleB
            var txt = SampleA:serialize;
            SampleB:restore(txt);

            // 2. Pipeline shorthand: SampleA -> SampleC
            SampleA:serialize >> SampleC:restore;

            // 3. In-memory binary serialize & restore into SampleD
            var bin = SampleA:serialize("binary");
            SampleD:restore(bin);

            // 4. File-based text & binary serialize + auto-detected restore
            SampleA:serialize("text", "{txt_path}");
            FromTxt:restore("{txt_path}");

            SampleA:serialize("{bin_path}");
            FromBin:restore("{bin_path}");

            stdout << SampleB.count << "," << SampleC.active << "," << SampleD.ratio
                   << "," << FromTxt.count << "," << FromBin.count;
            "#
        );

        let out = engine.run_source(&script).unwrap();
        assert_eq!(out.stdout, "42,true,3.5,42,42");
        assert_eq!(
            engine.read("mutonse.local.script_1.FromTxt.name"),
            Some(Value::str("Hello\nmuton".to_string()))
        );
        assert_eq!(
            engine.read("mutonse.local.script_1.FromBin.name"),
            Some(Value::str("Hello\nmuton".to_string()))
        );

        // Verify the binary file actually starts with the MTNB\x01 binary magic
        let raw_bin = fs::read(&bin_file).unwrap();
        assert!(raw_bin.starts_with(serializer::BINARY_MAGIC));

        // Verify the text file actually starts with MUTON_TEXT_V1
        let raw_txt = fs::read_to_string(&txt_file).unwrap();
        assert!(raw_txt.starts_with(serializer::TEXT_HEADER));

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn collection_contract_library_operates_on_objects_as_dictionaries_with_undo() {
        let engine = Engine::new("local");
        let std_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../std");
        engine.add_search_path(&std_dir);

        let out = engine
            .run_interactive(
                r#"
                import muton.collection;

                User {
                    var name = "Alice";
                    var age = 30;
                }

                // Dynamic bracket assignment & contract-backed Dictionary operations
                User["role"] = "admin";
                User:set("team", "core");

                stdout << User:size << "|"
                       << User:has("role") << "|"
                       << User:has("missing") << "|"
                       << User:get("team") << "|"
                       << User:get_or("missing", "fallback") << "|"
                       << User["name"];
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "4|true|false|core|fallback|Alice");

        // values returns all values ordered by key (age, name, role, team)
        let vals_out = engine.run_interactive("stdout << User:values;").unwrap();
        assert_eq!(vals_out.stdout, "[30, Alice, admin, core]");

        // remove deletes a key and is Undo-able in the Object Graph!
        let rem_out = engine
            .run_interactive(r#"stdout << User:remove("role") << "," << User:has("role");"#)
            .unwrap();
        assert_eq!(rem_out.stdout, "true,false");
        assert_eq!(engine.read("mutonse.local.repl.User.role"), None);

        // Undo restores the deleted key!
        assert!(engine.undo());
        assert_eq!(
            engine.read("mutonse.local.repl.User.role"),
            Some(Value::str("admin".to_string()))
        );

        // clear removes all keys and is_empty becomes true
        let clear_out = engine
            .run_interactive(r#"stdout << User:clear << "," << User:is_empty;"#)
            .unwrap();
        assert_eq!(clear_out.stdout, "4,true");
    }

    #[test]
    fn serializable_contract_supports_default_objects_and_custom_overrides() {
        let engine = Engine::new("local");
        let std_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../std");
        engine.add_search_path(&std_dir);

        let tmp_dir =
            std::env::temp_dir().join(format!("muton_ser_contract_{}", Engine::generate_id()));
        fs::create_dir_all(&tmp_dir).unwrap();
        let bin_path = tmp_dir
            .join("item.bin")
            .to_string_lossy()
            .replace('\\', "/");

        let out = engine
            .run_source(&format!(
                r#"
                import muton.serializable;

                Item {{
                    var id = 7;
                    var label = "sword";
                }}

                // Custom override of `func serialize` inside a module still satisfies `Serializable`!
                MaskedUser {{
                    var name = "Alice";
                    var secret = "top_secret";
                    func serialize {{
                        return "MUTON_TEXT_V1\nname=s:\"Alice\"\n";
                    }}
                }}

                Item:save_binary("{bin_path}");
                CopyItem:load("{bin_path}");

                var masked = MaskedUser:to_text;
                PublicUser:load(masked);

                stdout << CopyItem.id << "," << CopyItem.label << "," << PublicUser.name;
                "#
            ))
            .unwrap();
        assert_eq!(out.stdout, "7,sword,Alice");
        assert_eq!(engine.read("PublicUser.secret"), None);

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn json_library_to_json_and_load_json_with_nested_objects_and_pipeline() {
        let engine = Engine::new("local");
        let std_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../std");
        engine.add_search_path(&std_dir);

        let out = engine
            .run_interactive(
                r#"
                import muton.collection;
                import muton.json;

                User {
                    var name = "Alice";
                    var age = 30;
                    profile {
                        var email = "alice@example.com";
                    }
                }

                // to_json serializes nested muton objects into nested JSON
                var json_str = User:to_json;
                stdout << json_str;

                // Pipeline round-trip: User -> JSON -> CloneUser
                User:to_json >> CloneUser:load_json;
                "#,
            )
            .unwrap();

        assert_eq!(
            out.stdout,
            r#"{"age":30,"name":"Alice","profile":{"email":"alice@example.com"}}"#
        );
        assert_eq!(
            engine.read("mutonse.local.repl.CloneUser.name"),
            Some(Value::str("Alice".to_string()))
        );
        assert_eq!(
            engine.read("mutonse.local.repl.CloneUser.age"),
            Some(Value::Int(30))
        );
        assert_eq!(
            engine.read("mutonse.local.repl.CloneUser.profile.email"),
            Some(Value::str("alice@example.com".to_string()))
        );

        // External JSON string -> LoadJson -> Collection access
        let ext_out = engine
            .run_interactive(
                r#"
                Config:load_json("{\"host\":\"localhost\",\"port\":8080,\"tags\":[\"a\",\"b\"]}");
                stdout << Config["host"] << ":" << Config.port << ":" << Config:has("tags");
                "#,
            )
            .unwrap();
        assert_eq!(ext_out.stdout, "localhost:8080:true");
    }

    #[test]
    fn muton_str_native_library_pipeline_and_cached_regex() {
        let engine = Engine::new("local");
        let out = engine
            .run_source(
                r#"
                import muton.str;

                // Perl-style chained text processing pipeline (`>>` thread-last)
                "  user_001: alice , user_002: bob  "
                    >> muton.str:trim
                    >> muton.str:replace_re("user_\\d+:\\s*", "")
                    >> muton.str:split_re("\\s*,\\s*")
                    >> muton.str:join(" & ")
                    >> muton.str:upper
                    >> stdout;

                var caps = "id=42,name=muton" >> muton.str:captures("id=(\\d+),name=(\\w+)");
                var matched = "2026-12-12" >> muton.str:match("^\\d{4}-\\d{2}-\\d{2}$");
                stdout << "|" << caps[1] << ":" << caps[2] << "|" << matched;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "ALICE & BOB|42:muton|true");
    }

    #[test]
    fn transactional_try_retry_and_pipeline_recover_rollback_cleanly() {
        let engine = Engine::new("local");
        let std_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../std");
        engine.add_search_path(&std_dir);

        // 1. `try { ... } recover (err) { ... }` rolls back partial mutations & stdout
        let out1 = engine
            .run_interactive(
                r#"
                import muton.collection;
                import muton.json;

                Account {
                    var balance = 100;
                    var status = "ok";
                }

                try {
                    Account.balance = 9999;
                    stdout << "BEFORE_ERR|";
                    var boom = 10 / 0;
                } recover (err) {
                    Account.status = "recovered";
                    stdout << Account.balance << "|" << Account.status << "|" << err.attempts;
                }
                "#,
            )
            .unwrap();
        // ADR-019: engine state rolls back, stdout is NOT rolled back
        assert_eq!(out1.stdout, "BEFORE_ERR|100|recovered|1");
        assert_eq!(
            engine.read("mutonse.local.repl.Account.balance"),
            Some(Value::Int(100))
        );
        assert_eq!(
            engine.read("mutonse.local.repl.Account.status"),
            Some(Value::str("recovered".to_string()))
        );

        // 2. `retry(3) { ... } recover (err) { ... }` stops after 1 attempt on non-retryable errors (ADR-010)
        let out2 = engine
            .run_interactive(
                r#"
                retry(3) {
                    Account.balance = -1;
                    var fail = 1 / 0;
                } recover (err) {
                    stdout << Account.balance << "|" << err.attempts << "|" << err.retryable << "|" << err.user_code;
                }
                "#,
            )
            .unwrap();
        assert_eq!(out2.stdout, "100|1|false|-1");
        assert_eq!(
            engine.read("mutonse.local.repl.Account.balance"),
            Some(Value::Int(100))
        );

        // `retry(2)` without `recover` fails fast after 1 attempt for non-retryable error
        let err_no_recover = engine.run_interactive("retry(2) { var x = 1 / 0; }");
        assert!(err_no_recover.is_err());

        // 3. Pipeline `>> recover (err) { ... }` rolls back and yields fallback value
        let out3 = engine
            .run_interactive(
                r#"
                Config {
                    var host = "initial";
                }

                var res = "__missing_config_999__.json"
                    >> muton.fs:read
                    >> Config:load_json
                    >> recover (err) {
                        Config:set("host", "localhost");
                        return "fallback_used";
                    };

                stdout << res << "|" << Config.host;
                "#,
            )
            .unwrap();
        assert_eq!(out3.stdout, "fallback_used|localhost");
    }

    #[test]
    fn bail_and_structured_err_model_adr010() {
        let engine = Engine::new("local");

        // 1. All 4 bail forms: `bail;`, `bail "msg";`, `bail code;`, `bail code, "msg";`
        let out1 = engine
            .run_interactive(
                r#"
                try { bail; } recover (err) {
                    stdout << err.code << "|" << err.user_code << "|" << err.message << "|" << err.retryable << ";";
                }
                try { bail "oops"; } recover (err) {
                    stdout << err.code << "|" << err.user_code << "|" << err.message << ";";
                }
                try { bail 42; } recover (err) {
                    stdout << err.code << "|" << err.user_code << "|" << err.message << ";";
                }
                try { bail 42, "invalid port"; } recover (err) {
                    stdout << err.code << "|" << err.user_code << "|" << err.message;
                }
                "#,
            )
            .unwrap();
        assert_eq!(
            out1.stdout,
            "user.bailed|-1||false;user.bailed|-1|oops;user.bailed|42|;user.bailed|42|invalid port"
        );

        // 2. `bail` inside `retry(5)` aborts immediately after 1 attempt with full rollback
        let out2 = engine
            .run_interactive(
                r#"
                State { var n = 10; }
                retry(5) {
                    State.n = 999;
                    stdout << "BEFORE_BAIL|";
                    bail 7, "give up";
                } recover (err) {
                    stdout << State.n << "|" << err.attempts << "|" << err.code << "|" << err.user_code << "|" << err.message;
                }
                "#,
            )
            .unwrap();
        // ADR-019: engine state rolls back, stdout is NOT rolled back
        assert_eq!(out2.stdout, "BEFORE_BAIL|10|1|user.bailed|7|give up");
        assert_eq!(
            engine.read("mutonse.local.repl.State.n"),
            Some(Value::Int(10))
        );

        // 3. `bail` propagates across `func` boundaries to the enclosing `try` / `recover`
        let out3 = engine
            .run_interactive(
                r#"
                Validator {
                    var count = 0;
                    func check_port(p) {
                        count = count + 1;
                        if (p <= 0) {
                            bail 2, "port must be positive";
                        }
                        return p;
                    }
                }
                try {
                    var ok = Validator:check_port(-1);
                    stdout << "UNREACHABLE";
                } recover (err) {
                    stdout << Validator.count << "|" << err.code << "|" << err.user_code << "|" << err.message;
                }
                "#,
            )
            .unwrap();
        assert_eq!(out3.stdout, "0|user.bailed|2|port must be positive");

        // 4. Uncaught `bail` fails fast at top-level
        let uncaught = engine.run_interactive("bail 9, \"fatal\";");
        assert!(uncaught.is_err());

        // 5. `err` boundary is strictly read-only (cannot tamper with `err.code`)
        let tamper = engine.run_interactive(
            r#"
            try {
                bail 1, "x";
            } recover (err) {
                err.code = "tampered";
            }
            "#,
        );
        assert!(tamper.is_err());

        // 6. Invalid argument types to `bail` fail fast with type.mismatch
        let out_bad_type = engine
            .run_interactive(
                r#"
                try { bail true; } recover (err) {
                    stdout << err.code << "|" << err.user_code << ";";
                }
                try { bail "msg", 1; } recover (err) {
                    stdout << err.code << "|" << err.user_code;
                }
                "#,
            )
            .unwrap();
        assert_eq!(out_bad_type.stdout, "type.mismatch|-1;type.mismatch|-1");
    }

    #[test]
    fn core_null_removed_stdin_eof_void_and_json_null_adr011() {
        let engine = Engine::new("local");
        let std_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../std");
        engine.add_search_path(&std_dir);

        // 1-A. `stdin:read_line` returns trailing-newline string, distinguishes blank line "\n" from EOF "" (`muton.str.EOF`)
        engine.set_stdin("hello\n\nworld\n");
        let out_readline = engine
            .run_interactive(
                r##"
                import muton.str;
                var count = 0;
                loop {
                    var line: string = stdin:read_line;
                    condition line != muton.str.EOF;
                    count = count + 1;
                    stdout << "[" << (line >> muton.str:trim) << "]";
                }
                stdout << "#" << count;
                "##,
            )
            .unwrap();
        assert_eq!(out_readline.stdout, "[hello][][world]#3");

        // 1-B. `stdin:is_eof` pre-check loop
        engine.set_stdin("a\nb\n");
        let out_eof = engine
            .run_interactive(
                r#"
                import muton.str;
                while (!stdin:is_eof) {
                    var line: string = stdin:read_line >> muton.str:trim;
                    stdout << line << ",";
                }
                "#,
            )
            .unwrap();
        assert_eq!(out_eof.stdout, "a,b,");

        // 1-C. `stdin:lines` eager full-read array with `foreach`
        engine.set_stdin("x\ny\nz\n");
        let out_lines = engine
            .run_interactive(
                r#"
                import muton.str;
                foreach (var line in stdin:lines) {
                    stdout << (line >> muton.str:trim) << ";";
                }
                "#,
            )
            .unwrap();
        assert_eq!(out_lines.stdout, "x;y;z;");

        // 2. Assigning result of a void (no-return) function fails fast (ADR-011)
        let out_void = engine
            .run_interactive(
                r#"
                Worker {
                    var ran = 0;
                    func do_nothing() {
                        ran = ran + 1;
                    }
                }
                Worker:do_nothing();
                try {
                    var bad = Worker:do_nothing();
                } recover (err) {
                    stdout << err.code << "|";
                }
                var target = 1;
                try {
                    target = Worker:do_nothing();
                } recover (err) {
                    stdout << err.code;
                }
                "#,
            )
            .unwrap();
        assert_eq!(out_void.stdout, "type.mismatch|type.mismatch");

        // 3. `muton.json.NULL` isolation: strict `:string` rejects JSON null, `or_else` converts, `to_json` round-trips
        let out_json = engine
            .run_interactive(
                r#"
                import muton.json;
                User {
                    var name = "";
                    var nick_name = "";
                }
                "{\"name\":\"Alice\",\"nick_name\":null}" >> User:load_json;

                var strict_rejected = false;
                try {
                    var bad_nick: string = User.nick_name;
                } recover (err) {
                    strict_rejected = true;
                }

                var is_null = User.nick_name >> muton.json:is_null;
                var nick: string = User.nick_name >> muton.json:or_else("guest");
                var keep: string = User.name >> muton.json:or_else("fallback");

                User.nick_name = muton.json.NULL;
                var serialized = User:to_json;
                stdout << strict_rejected << "|" << is_null << "|" << nick << "|" << keep << "|" << serialized;
                "#,
            )
            .unwrap();
        assert_eq!(
            out_json.stdout,
            "true|true|guest|Alice|{\"name\":\"Alice\",\"nick_name\":null}"
        );
    }

    #[test]
    fn switch_const_multi_case_and_bitwise_math_adr013() {
        let engine = Engine::new("local");

        // 1. `muton.math:bit_not`, `bit_and`, `bit_or`, `bit_xor` replace core `~`
        let out_bit = engine
            .run_interactive(
                r#"
                import muton.math;
                var a = 0b1010 >> muton.math:bit_and(0b1100);
                var o = 0b1010 >> muton.math:bit_or(0b0101);
                var x = 0b1010 >> muton.math:bit_xor(0b1100);
                var n = 0 >> muton.math:bit_not;
                stdout << a << "|" << o << "|" << x << "|" << n;
                "#,
            )
            .unwrap();
        assert_eq!(out_bit.stdout, "8|15|6|-1");

        // 2. `switch` with `const` boundary paths and comma-separated multiple labels
        let out_sw = engine
            .run_interactive(
                r#"
                const STATUS {
                    const OK = 200;
                    const CREATED = 201;
                    const BAD_REQUEST = 400;
                }
                const EXTRA = 422;

                var res = "";
                for (var idx = 0; idx < 4; idx += 1) {
                    var code = 200;
                    if (idx == 1) { code = 201; }
                    else if (idx == 2) { code = 422; }
                    else if (idx == 3) { code = 500; }

                    switch (code) {
                        case STATUS.OK, STATUS.CREATED: {
                            res = res + "ok;";
                        }
                        case STATUS.BAD_REQUEST, EXTRA: {
                            res = res + "client;";
                        }
                        default: {
                            res = res + "other;";
                        }
                    }
                }
                stdout << res;
                "#,
            )
            .unwrap();
        assert_eq!(out_sw.stdout, "ok;ok;client;other;");

        // 3. Mutable `var` as switch case label fails fast
        let err_var = engine.run_interactive(
            r#"
            var MUT_VAL = 1;
            switch (1) {
                case MUT_VAL: { stdout << "no"; }
            }
            "#,
        );
        assert!(err_var.is_err());

        // 4. Type mismatch in switch case label (even integer vs float) fails fast
        let err_ty = engine.run_interactive(
            r#"
            switch (1) {
                case 1: { stdout << "ok"; }
                case 2.0: { stdout << "bad"; }
            }
            "#,
        );
        assert!(err_ty.is_err());

        // 5. Duplicate switch case labels fail fast (including const alias collision)
        let err_dup = engine.run_interactive(
            r#"
            const TWO = 2;
            switch (1) {
                case 1, 2: { stdout << "a"; }
                case TWO: { stdout << "b"; }
            }
            "#,
        );
        assert!(err_dup.is_err());
    }

    #[test]
    fn loop_semantics_for_continue_switch_break_and_rollback_adr014() {
        let engine = Engine::new("local");

        // 1. `for` with `continue` still executes the step expression (ADR-014)
        let out_for = engine
            .run_interactive(
                r#"
                var sum = 0;
                for (var i = 0; i < 6; i += 1) {
                    if (i == 2 || i == 4) {
                        continue;
                    }
                    sum += i;
                }
                stdout << sum;
                "#,
            )
            .unwrap();
        // 0 + 1 + 3 + 5 = 9
        assert_eq!(out_for.stdout, "9");

        // 2. C-style `break` inside `switch` exits only `switch`, while `continue` advances outer `loop`
        let out_sw = engine
            .run_interactive(
                r#"
                var trace = "";
                loop {
                    define var i = 0;
                    condition i < 4;
                    i += 1;
                    switch (i) {
                        case 1: {
                            trace = trace + "1b;";
                            break;
                            trace = trace + "UNREACHABLE";
                        }
                        case 2: {
                            trace = trace + "2c;";
                            continue;
                        }
                        default: {
                            trace = trace + i:string + ";";
                        }
                    }
                    trace = trace + "after" + i:string + ";";
                }
                stdout << trace;
                "#,
            )
            .unwrap();
        assert_eq!(out_sw.stdout, "1b;after1;2c;3;after3;4;after4;");

        // 3. Whole-loop transaction rollback on `bail`, vs per-iteration isolation via inner `try`
        let out_tx = engine
            .run_interactive(
                r#"
                Acc { var total = 100; }
                try {
                    for (var k = 1; k <= 3; k += 1) {
                        Acc.total += 10;
                        if (k == 2) {
                            bail 5, "abort loop";
                        }
                    }
                } recover (err) {
                    stdout << Acc.total << "|" << err.user_code << "|";
                }

                // Per-iteration rollback via inner `try` preserves other iterations
                for (var k = 1; k <= 3; k += 1) {
                    try {
                        Acc.total += 10;
                        if (k == 2) {
                            bail 6, "skip iter 2";
                        }
                    } recover (err) {
                        // iteration 2 rolled back cleanly
                    }
                }
                stdout << Acc.total;
                "#,
            )
            .unwrap();
        assert_eq!(out_tx.stdout, "100|5|120");
    }

    #[test]
    fn contract_extensions_module_decl_const_return_and_protection_adr016() {
        let engine = Engine::new("local");
        let std_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../std");
        engine.add_search_path(&std_dir);

        // 1. Valid object declaration with multiple contracts (`UserSchema`, `Freezable` L5),
        //    `const` field requirement, param name ignored, return type checked, and `accessor` as ordinary ident.
        let out_ok = engine
            .run_interactive(
                r#"
                import muton.freezable;

                var accessor = "ok_ident";

                contract UserSchema {
                    const id : string;
                    var age : integer;
                    func label(prefix : string) : string;
                }

                public user : UserSchema, Freezable {
                    const id = "u001";
                    var age = 25;
                    func label(p : string) : string {
                        return p + id;
                    }
                }

                // Runtime protection: deleting or mistyping a required contract field fails with `contract.violation`
                var del_code = "";
                try {
                    user:delete("age");
                } recover (err) {
                    del_code = err.code;
                }

                var assign_code = "";
                try {
                    user.age = "not_an_int";
                } recover (err) {
                    assign_code = err.code;
                }

                // Valid mutable update succeeds
                user.age = 26;
                stdout << accessor << "|" << user:label("ID:") << "|" << del_code << "|" << assign_code << "|" << user.age;
                "#,
            )
            .unwrap();
        assert_eq!(
            out_ok.stdout,
            "ok_ident|ID:u001|contract.violation|contract.violation|26"
        );

        // 2. Contract requires `const`, object provides `var` -> Fail-Fast (`contract.violation`)
        let bad_const = engine.run_interactive(
            r#"
            bad_user1 : UserSchema {
                var id = "u002";
                var age = 20;
                func label(p : string) : string { return p + id; }
            }
            "#,
        );
        assert!(bad_const.is_err());

        // 3. Contract requires mutable `var`, object provides `const` -> Fail-Fast (`contract.violation`, C.1)
        let bad_var = engine.run_interactive(
            r#"
            bad_user2 : UserSchema {
                const id = "u003";
                const age = 20;
                func label(p : string) : string { return p + id; }
            }
            "#,
        );
        assert!(bad_var.is_err());

        // 4. Contract requires return type `: string`, impl omits or mismatches `: integer` -> Fail-Fast
        let bad_ret_sig = engine.run_interactive(
            r#"
            bad_user3 : UserSchema {
                const id = "u004";
                var age = 20;
                func label(p : string) : integer { return 1; }
            }
            "#,
        );
        assert!(bad_ret_sig.is_err());

        // 5. Function runtime return type mismatch fails fast with `type.mismatch` (C.2)
        let out_ret_runtime = engine
            .run_interactive(
                r#"
                func bad_ret() : integer {
                    return "oops";
                }
                try {
                    var x = bad_ret();
                } recover (err) {
                    stdout << err.code;
                }
                "#,
            )
            .unwrap();
        assert_eq!(out_ret_runtime.stdout, "type.mismatch");

        // 6. L1/L5 vs L1..L5 lookup scope:
        //    object declaration rejects external standalone `func<T>`, while generic `func<T: C>` accepts it.
        let out_scope = engine
            .run_interactive(
                r#"
                contract Taggable {
                    func tag() : string;
                }
                func tag<T>() : string {
                    return "ext_tag";
                }
                func show_tag<T : Taggable>() : string {
                    return T:tag();
                }
                plain_obj {
                    var v = 1;
                }
                stdout << plain_obj:show_tag();
                "#,
            )
            .unwrap();
        assert_eq!(out_scope.stdout, "ext_tag");

        let obj_decl_ext = engine.run_interactive(
            r#"
            decl_obj : Taggable {
                var v = 1;
            }
            "#,
        );
        assert!(obj_decl_ext.is_err());
    }

    #[test]
    fn sequential_equivalence_func_message_effects_no_lost_update_issue24() {
        let src = r#"
bank {
    var balance = 0;
    func deposit(n) { balance = balance + n; }
}
{ bank:deposit(1); }
{ bank:deposit(1); }
{ bank:deposit(1); }
{ bank:deposit(1); }
{ bank:deposit(1); }
{ bank:deposit(1); }
{ bank:deposit(1); }
{ bank:deposit(1); }
{ bank:deposit(1); }
{ bank:deposit(1); }
{ bank:deposit(1); }
{ bank:deposit(1); }
{ bank:deposit(1); }
{ bank:deposit(1); }
{ bank:deposit(1); }
{ bank:deposit(1); }
{ bank:deposit(1); }
{ bank:deposit(1); }
{ bank:deposit(1); }
{ bank:deposit(1); }
stdout << bank.balance << endl;
"#;
        for _ in 0..5 {
            let engine = Engine::new("local");
            let out = engine.run_source(src).unwrap();
            assert_eq!(out.stdout.trim(), "20");
        }
    }

    #[test]
    fn nested_for_foreach_dowhile_and_var_outer_io_issue26() {
        let engine = Engine::new("local");
        let out = engine
            .run_source(
                r#"
var c = 0;
var d = 0;
var e = 0;
var arr = [1, 2, 3];
{ for (var i = 0; i < 3; i += 1) { c += 1; } }
{ foreach (var x in arr) { var tmp = d; d = tmp + x; } }
{ do { e += 1; } while (e < 4); }
stdout << c << "|" << d << "|" << e << endl;
"#,
            )
            .unwrap();
        assert_eq!(out.stdout.trim(), "3|6|4");
    }

    #[test]
    fn muton_math_native_library_scalar_stats_and_pipeline_recover() {
        let engine = Engine::new("local");
        let out = engine
            .run_source(
                r#"
                import muton.math;

                var nums = [2, 4, 4, 4, 5, 5, 7, 9];
                var avg = nums >> muton.math:mean;
                var sd = nums >> muton.math:stddev;
                var p = muton.math:pow(2, 10);
                var g = muton.math:gcd(48, 18);
                var d = muton.math:dot([1, 2, 3], [4, 5, 6]);
                var safe_sq = -9 >> muton.math:sqrt >> recover (err) { return 0; };
                var pi_ok = muton.math:PI > 3.14;

                stdout << avg << "|" << sd << "|" << p << "|" << g << "|" << d << "|" << safe_sq << "|" << pi_ok;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "5|2|1024|6|32|0|true");
    }

    #[test]
    fn const_is_permanent_and_freezable_contract_controls_dynamic_immutability() {
        let engine = Engine::new("local");
        let std_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../std");
        engine.add_search_path(&std_dir);

        // 1. `const` var and `const` module cannot be modified or unfrozen
        engine
            .run_interactive(
                r#"
                import muton.freezable;

                const LIMIT = 100;
                const Defaults {
                    var port = 8080;
                }
                Config {
                    var host = "localhost";
                }
                "#,
            )
            .unwrap();

        assert!(engine.run_interactive("LIMIT = 200;").is_err());
        assert!(engine.run_interactive("Defaults.port = 9090;").is_err());
        assert!(engine.run_interactive("Defaults:unfreeze;").is_err());

        // 2. Dynamic `Freezable` contract: freeze -> write fails -> unfreeze -> write succeeds
        let out = engine
            .run_interactive(
                r#"
                var before = Config:is_frozen;
                Config:toggle_freeze;
                var during = Config:is_frozen;
                var blocked = false;
                try {
                    Config.host = "evil";
                } recover (err) {
                    blocked = true;
                }
                stdout << before << "|" << during << "|" << blocked << "|" << Config.host;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "false|true|true|localhost");

        // unfreeze allows mutation again
        let out2 = engine
            .run_interactive(
                r#"
                Config:unfreeze;
                Config.host = "prod.local";
                stdout << Config:is_frozen << "|" << Config.host;
                "#,
            )
            .unwrap();
        assert_eq!(out2.stdout, "false|prod.local");

        // Undo rolls back both the mutation and the unfreeze back to frozen state!
        assert!(engine.undo());
        let out3 = engine
            .run_interactive("stdout << Config:is_frozen << \"|\" << Config.host;")
            .unwrap();
        assert_eq!(out3.stdout, "true|localhost");

        // Old misspelled `:is_freezed` is removed and must fail fast
        assert!(engine.run_interactive("Config:is_freezed;").is_err());
    }

    #[test]
    fn muton_time_and_env_builtins_calendar_pipeline_and_recover() {
        let engine = Engine::new("local");
        let std_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../std");
        engine.add_search_path(&std_dir);
        let out = engine
            .run_source(
                r#"
                import muton.collection;
                import muton.time;
                import muton.env;

                // 2024-02-28 (leap year!) + 1 day -> 2024-02-29 (Thu)
                var leap_next = "2024-02-28T12:30:00Z"
                    >> muton.time:parse_iso
                    >> muton.time:add_days(1);

                var iso = leap_next >> muton.time:iso;
                var wday = leap_next >> muton.time:weekday_name;
                var made = muton.time:make(2024, 2, 29, 12, 30, 0);
                var made_date = muton.time:make_date(2024, 2, 29) >> muton.time:iso;
                var now_iso_ok = (muton.time:now >> muton.time:iso) != "";
                // ADR-012: omitting required args fails fast
                var iso_arity_err = muton.time:iso >> recover (err) { return err.code; };
                var make_arity_err = muton.time:make(2024, 2, 29) >> recover (err) { return err.code; };

                // env:get and bracket indexing `muton.env[key]` both integrate with `>> recover`
                var missing = "__MUTON_DEFINITELY_UNSET_VAR__"
                    >> muton.env:get
                    >> recover (err) { return "fallback_env"; };
                var key_var = "__MUTON_DEFINITELY_UNSET_VAR__";
                var missing_idx = muton.env[key_var]
                    >> recover (err) { return "fallback_idx"; };
                var path_val = muton.env["PATH"];
                // `muton.env` also satisfies `contract Dictionary` from `muton.collection`!
                var has_path = muton.env:has("PATH");
                var dict_or = muton.env:get_or("__MUTON_DEFINITELY_UNSET_VAR__", "from_dict");
                var os_name = muton.env:os;
                var fallback2 = muton.env:get_or("__MUTON_DEFINITELY_UNSET_VAR__", "ok");

                stdout << iso << "|" << wday << "|" << (made == leap_next)
                       << "|" << made_date << "|" << now_iso_ok
                       << "|" << iso_arity_err << "|" << make_arity_err
                       << "|" << missing << "|" << missing_idx << "|" << (path_val != "")
                       << "|" << has_path << "|" << dict_or
                       << "|" << fallback2 << "|" << (muton.env:pid > 0)
                       << "|" << (os_name != "");
                "#,
            )
            .unwrap();
        assert_eq!(
            out.stdout,
            "2024-02-29T12:30:00Z|Thu|true|2024-02-29T00:00:00Z|true|type.mismatch|type.mismatch|fallback_env|fallback_idx|true|true|from_dict|ok|true|true"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn public_share_unified_namespace_syncs_bidirectionally_across_nodes() {
        let node_a = Arc::new(Engine::spawn());
        node_a
            .run_interactive(
                r#"
                public shared SharedRoom {
                    var count = 10;
                    var topic = "init";
                }
                "#,
            )
            .unwrap();
        let (addr_a, _srv_a) = node_a
            .serve_grpc("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();

        let node_b = Arc::new(Engine::spawn());
        node_b
            .connect_peer(&format!("http://{addr_a}"))
            .await
            .unwrap();

        // Initial join: Node B sees `SharedRoom.*` directly without `mutonse.<id>.` prefix!
        assert_eq!(node_b.read("SharedRoom.count"), Some(Value::Int(10)));
        assert_eq!(
            node_b.read("SharedRoom.topic"),
            Some(Value::str("init".to_string()))
        );

        // Node A -> Node B live propagation
        node_a.run_interactive("SharedRoom.count = 42;").unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert_eq!(node_b.read("SharedRoom.count"), Some(Value::Int(42)));

        // Node B -> Node A bidirectional propagation
        node_b
            .run_interactive(r#"SharedRoom.topic = "updated_by_b";"#)
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert_eq!(
            node_a.read("SharedRoom.topic"),
            Some(Value::str("updated_by_b".to_string()))
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn hlc_lww_etag_cas_and_remote_delete_sync() {
        let node_a = Arc::new(Engine::spawn());
        node_a
            .run_interactive(
                r#"
                public shared SharedState {
                    var versioned = "v1";
                    var temp = "ephemeral";
                }
                "#,
            )
            .unwrap();
        let (addr_a, _srv_a) = node_a
            .serve_grpc("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let ep_a = format!("http://{addr_a}");

        let node_b = Arc::new(Engine::spawn());
        node_b.connect_peer(&ep_a).await.unwrap();
        assert_eq!(
            node_b.read("SharedState.temp"),
            Some(Value::str("ephemeral".to_string()))
        );

        // 1. ETag CAS: stale expected_etag fails fast with CAS conflict
        let current_etag = node_a.etag("SharedState.versioned");
        let stale_res = mesh::push_remote_put(
            ep_a.clone(),
            node_b.id.clone(),
            "SharedState.versioned".to_string(),
            Some(Value::str("should_fail".to_string())),
            node_b.tick_hlc(),
            current_etag ^ 0xDEAD,
            false,
            0,
        )
        .await;
        assert!(stale_res.is_err());
        assert!(stale_res.unwrap_err().contains("CAS conflict"));

        // Matching expected_etag succeeds!
        let fresh_hlc = node_b.tick_hlc();
        mesh::push_remote_put(
            ep_a.clone(),
            node_b.id.clone(),
            "SharedState.versioned".to_string(),
            Some(Value::str("v2".to_string())),
            fresh_hlc,
            current_etag,
            false,
            0,
        )
        .await
        .unwrap();
        assert_eq!(
            node_a.read("SharedState.versioned"),
            Some(Value::str("v2".to_string()))
        );

        // 2. HLC LWW: an older HLC update arriving late is safely ignored
        mesh::push_remote_put(
            ep_a.clone(),
            "stale_peer".to_string(),
            "SharedState.versioned".to_string(),
            Some(Value::str("ancient_value".to_string())),
            fresh_hlc.saturating_sub(1000),
            0,
            false,
            0,
        )
        .await
        .unwrap();
        assert_eq!(
            node_a.read("SharedState.versioned"),
            Some(Value::str("v2".to_string()))
        );

        // 3. Delete propagation across `public shared`
        node_a
            .run_interactive(r#"SharedState:delete("temp");"#)
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert_eq!(node_a.read("SharedState.temp"), None);
        assert_eq!(node_b.read("SharedState.temp"), None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn service_unregister_gossip_freeze_sync_and_peer_disconnect_cleanup() {
        let node_a = Arc::new(Engine::spawn());
        node_a
            .run_interactive(
                r#"
                public shared SharedCfg {
                    var host = "localhost";
                }
                "#,
            )
            .unwrap();
        node_a.register_mesh_service("ext.temp_svc", "http://127.0.0.1:59998");
        let (addr_a, _srv_a) = node_a
            .serve_grpc("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();

        let node_b = Arc::new(Engine::spawn());
        node_b
            .connect_peer(&format!("http://{addr_a}"))
            .await
            .unwrap();

        // Node B initially discovered `ext.temp_svc`
        assert!(node_b.resolve_service("ext.temp_svc").is_some());

        // 1. Freeze / Unfreeze propagates across `public shared`
        node_a.run_interactive("SharedCfg:freeze;").unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let frozen_on_b = node_b
            .run_interactive("stdout << SharedCfg:is_frozen;")
            .unwrap();
        assert_eq!(frozen_on_b.stdout, "true");
        assert!(node_b.run_interactive(r#"SharedCfg.host = "blocked";"#).is_err());

        node_a.run_interactive("SharedCfg:unfreeze;").unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        node_b
            .run_interactive(r#"SharedCfg.host = "unlocked";"#)
            .unwrap();
        assert_eq!(
            node_b.read("SharedCfg.host"),
            Some(Value::str("unlocked".to_string()))
        );

        // 2. Service unregistration gossips to Node B
        assert!(node_a.unregister_mesh_service("ext.temp_svc"));
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert!(node_b.resolve_service("ext.temp_svc").is_none());

        // 3. Explicit peer disconnect cleans up peer list and owned services
        node_a.register_mesh_service("ext.owned_by_a", "http://127.0.0.1:59997");
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert!(node_b.resolve_service("ext.owned_by_a").is_some());

        assert!(node_b.disconnect_peer(&node_a.id));
        assert!(node_b.peers().is_empty());
        assert!(node_b.resolve_service("ext.owned_by_a").is_none());
    }

    #[test]
    fn message_resolution_enforces_ambiguity_shadowing_and_explicit_qualification() {
        let tmp = std::env::temp_dir().join(format!("muton_res_test_{}", Engine::generate_id()));
        let pkg = tmp.join("pkg");
        fs::create_dir_all(&pkg).unwrap();

        fs::write(
            pkg.join("alpha.mtn"),
            r#"
            public func tag<T> {
                return "alpha:" + T.val:string;
            }
            "#,
        )
        .unwrap();
        fs::write(
            pkg.join("beta.mtn"),
            r#"
            public func tag<T> {
                return "beta:" + T.val:string;
            }
            "#,
        )
        .unwrap();

        let engine = Engine::new("local");
        engine.add_search_path(&tmp);

        engine
            .run_interactive(
                r#"
                import pkg.alpha;
                import pkg.beta;

                Item {
                    var val = 42;
                }
                OwnedItem {
                    var val = 7;
                    func tag {
                        return "owned:" + val:string;
                    }
                }
                "#,
            )
            .unwrap();

        // 1. Sibling imports with same func name -> Fail-Fast AmbiguousMessage!
        let amb = engine.run_interactive("Item:tag;");
        assert!(amb.is_err());
        assert!(amb.unwrap_err().to_string().contains("AmbiguousMessage"));

        // 2. Explicit qualified calls disambiguate cleanly (and bypass L1 when desired)
        let qual_out = engine
            .run_interactive(
                r#"
                stdout << Item:pkg.alpha.tag << "|"
                       << Item:pkg.beta.tag << "|"
                       << OwnedItem:tag << "|"
                       << OwnedItem:pkg.beta.tag;
                "#,
            )
            .unwrap();
        assert_eq!(qual_out.stdout, "alpha:42|beta:42|owned:7|beta:7");

        // 3. L3 (script-local func) shadows L4 (imports) cleanly, while explicit still reaches L4
        let shadow_out = engine
            .run_interactive(
                r#"
                func tag<T> {
                    return "local:" + T.val:string;
                }
                stdout << Item:tag << "|" << Item:pkg.alpha.tag;
                "#,
            )
            .unwrap();
        assert_eq!(shadow_out.stdout, "local:42|alpha:42");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn file_header_directives_version_encoding_and_boundary() {
        let engine = Engine::new("local");

        // 1. Valid header sets explicit file memory boundary (`my.app.name`)
        let out = engine
            .run_source(
                r#"
                //! muton:version 0.1.0
                //! muton:encoding utf-8
                //! muton:boundary my.app.name

                var greeting = "hello";
                stdout << greeting;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "hello");
        assert_eq!(
            engine.read("mutonse.local.my.app.name.greeting"),
            Some(Value::str("hello".to_string()))
        );

        // 2. Version mismatch fails fast before execution
        let err = engine
            .run_source(
                r#"
                //! muton:version 9.0.0
                stdout << "should not run";
                "#,
            )
            .unwrap_err();
        assert!(
            err.to_string().contains("VersionMismatch"),
            "unexpected error: {err}"
        );

        // 3. `//! muton:...` after code body starts is ignored as a regular comment
        let out2 = engine
            .run_source(
                r#"
                var ok = 1;
                //! muton:version 9.9.9
                //! muton:unknown ignored
                stdout << ok;
                "#,
            )
            .unwrap();
        assert_eq!(out2.stdout, "1");

        // 4. `run_file` decodes raw bytes according to `//! muton:encoding` (latin1 & UTF-8 BOM)
        let tmp = std::env::temp_dir().join(format!(
            "muton_header_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let latin1_file = tmp.join("cafe.mtn");
        let mut raw = b"//! muton:version 0.1.0\n//! muton:encoding latin1\n//! muton:boundary cafe.app\nvar label = \"caf".to_vec();
        raw.push(0xE9); // 'é' in ISO-8859-1
        raw.extend_from_slice(b"\";\nstdout << label;\n");
        fs::write(&latin1_file, &raw).unwrap();

        let file_out = engine.run_file(&latin1_file).unwrap();
        assert_eq!(file_out.stdout, "café");
        assert_eq!(
            engine.read("mutonse.local.cafe.app.label"),
            Some(Value::str("café".to_string()))
        );

        // 5. Unsupported encoding fails fast
        let bad_enc_file = tmp.join("bad_enc.mtn");
        fs::write(&bad_enc_file, b"//! muton:encoding ebcdic\nvar x = 1;\n").unwrap();
        let bad_err = engine.run_file(&bad_enc_file).unwrap_err();
        assert!(
            bad_err.to_string().contains("unsupported encoding"),
            "unexpected error: {bad_err}"
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn remote_cli_attach_exec_snippet_and_admin_commands() {
        let server = Arc::new(Engine::new("srv_attach"));
        let (addr, _handle) = server
            .serve_grpc("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let ep = format!("http://{addr}");

        let mut client = mesh::RemoteClient::connect(&ep).await.unwrap();
        assert_eq!(client.engine_id, "srv_attach");

        // 1. Interactive snippet execution creates state on the remote muton_se
        let out = client
            .exec_snippet(
                r#"
                public app {
                    var count = 10;
                }
                stdout << app.count;
                "#,
                true,
            )
            .await
            .unwrap();
        assert_eq!(out.stdout, "10");

        // 2. Subsequent interactive snippet sees persisted state & mutates it
        let out2 = client
            .exec_snippet("app.count = 42; stdout << app.count;", true)
            .await
            .unwrap();
        assert_eq!(out2.stdout, "42");

        // 3. `:ls` and `:id` over gRPC inspect the remote Object Graph
        let id_out = client.exec_command("id").await.unwrap();
        assert_eq!(id_out.trim(), "srv_attach");

        let ls_out = client.exec_command("ls mutonse.srv_attach.app").await.unwrap();
        assert!(
            ls_out.contains("[public] mutonse.srv_attach.app.count = 42"),
            "ls_out={ls_out}"
        );

        // 4. `:undo` over gRPC rolls back the remote Object Graph cleanly
        let undo_out = client.exec_command("undo").await.unwrap();
        assert!(undo_out.contains("undone"));
        let ls_after_undo = client.exec_command("ls mutonse.srv_attach.app").await.unwrap();
        assert!(
            ls_after_undo.contains("[public] mutonse.srv_attach.app.count = 10"),
            "ls_after_undo={ls_after_undo}"
        );

        // 5. Re-attaching by local registry ID (`mutonse.srv_attach`) also succeeds
        let mut client_by_id = mesh::RemoteClient::connect("mutonse.srv_attach")
            .await
            .unwrap();
        assert_eq!(client_by_id.engine_id, "srv_attach");
        let check = client_by_id
            .exec_snippet("stdout << app.count;", true)
            .await
            .unwrap();
        assert_eq!(check.stdout, "10");
    }

    #[tokio::test]
    async fn local_pipe_grpc_default_discovery_and_id_attach() {
        let pipe_id = format!("pipe_test_{}", std::process::id());
        let server = Arc::new(Engine::new(pipe_id.clone()));
        let default_ep = mesh::default_pipe_endpoint(&pipe_id);
        assert_eq!(default_ep, format!("pipe://muton_se_{pipe_id}"));

        let (bound_ep, server_handle) = server.serve_grpc_endpoint(&default_ep).await.unwrap();
        assert_eq!(bound_ep, default_ep);

        // 1. `muton_cli ps` backend (`list_local_pipe_ids`) lists the active engine ID
        let listed = mesh::list_local_pipe_ids();
        assert!(
            listed.iter().any(|id| id == &pipe_id),
            "expected '{pipe_id}' in local pipe list, got: {listed:?}"
        );

        // 2. `muton_cli attach <ID>` resolves directly to `pipe://muton_se_<ID>` over gRPC
        let mut client = mesh::RemoteClient::connect(&pipe_id).await.unwrap();
        assert_eq!(client.engine_id, pipe_id);
        assert_eq!(client.endpoint, default_ep);

        let out = client
            .exec_snippet("public pipe_obj { var msg = \"via-pipe\"; } stdout << pipe_obj.msg;", true)
            .await
            .unwrap();
        assert_eq!(out.stdout, "via-pipe");

        let ls = client
            .exec_command(&format!("ls mutonse.{pipe_id}.pipe_obj"))
            .await
            .unwrap();
        assert!(
            ls.contains(&format!("[public] mutonse.{pipe_id}.pipe_obj.msg = via-pipe")),
            "ls={ls}"
        );

        server_handle.abort();
    }

    #[test]
    fn loop_define_once_and_multiple_positional_conditions() {
        let engine = Engine::new("local");

        // 1. Multiple `condition` statements at top & middle (loop-and-a-half),
        //    with `define` at the beginning of the `loop` block (ADR-014).
        let out = engine
            .run_source(
                r#"
                var log = "";
                loop {
                    define var i = 0;
                    condition i < 10;
                    i += 1;
                    condition i != 4;
                    var step = i * 10;
                    log = log + step:string + ",";
                }
                stdout << log;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "10,20,30,");

        // ADR-014: `define` placed after other statements inside `loop` is a syntax error
        let trailing_define = engine.run_source(
            r#"
            loop {
                var a = 1;
                define var i = 0;
            }
            "#,
        );
        assert!(trailing_define.is_err());

        // 2. Trailing `condition` behaves like post-test (`do-while`)
        let out2 = engine
            .run_source(
                r#"
                var ran = 0;
                loop {
                    define var n = 0;
                    ran += 1;
                    n += 1;
                    condition n < 0;
                }
                stdout << ran;
                "#,
            )
            .unwrap();
        assert_eq!(out2.stdout, "1");
    }

    #[test]
    fn streamable_contract_dispatches_shl_and_shr_without_breaking_bitshift() {
        let engine = Engine::new("local");
        let std_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../std");
        engine.add_search_path(std_dir);

        let out = engine
            .run_source(
                r#"
                import muton.streamable;

                logger {
                    var buf = "";
                    func write(v) {
                        buf = buf + v:string;
                    }
                }

                func emit_twice<T : Streamable>(msg) {
                    T << msg << msg;
                }

                // 1. Chained `<<` on a Streamable object
                logger << "hello" << " " << "world";

                // 2. Forward pipeline `>>` through a Streamable sink into stdout
                var relayed = "!" >> logger;

                // 3. Contract-constrained generic functor using `T << ...`
                logger:emit_twice("*");

                // 4. Integer bit-shifts use dedicated 3-char operators `<<<` / `>>>`
                var shifted = 1 <<< 4;

                stdout << logger.buf << "|" << relayed << "|" << shifted;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "hello world!**|!|16");

        // 5. Non-Streamable object fails fast on `<T : Streamable>` contract
        let err = engine
            .run_source(
                r#"
                import muton.streamable;
                plain_obj { var x = 1; }
                plain_obj:write_to("nope");
                "#,
            )
            .unwrap_err();
        assert!(
            err.to_string().contains("Streamable") || err.to_string().contains("write"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn boundary_uml_and_ir_messages() {
        let engine = Arc::new(Engine::new("e_test123"));
        engine
            .run_interactive("public app { var count = 1; func inc() { count = count + 1; } }")
            .unwrap();
        engine.run_interactive("app.count += 1;").unwrap();

        // 1. Boundary-scoped `:uml` (default object/mermaid)
        let out = engine.run_interactive("app:uml;").unwrap();
        let (_, val) = out.anonymous_result.expect("expected uml result");
        let uml_str = match val {
            Value::String(s) => s,
            other => panic!("expected string, got {other:?}"),
        };
        assert!(uml_str.contains("classDiagram"), "got:\n{uml_str}");
        assert!(uml_str.contains("class mutonse_e_test123_app"), "got:\n{uml_str}");
        assert!(uml_str.contains("+count : Int"), "got:\n{uml_str}");
        assert!(uml_str.contains("+:inc()"), "got:\n{uml_str}");

        // 2. Boundary-scoped `:uml("object", "plantuml")`
        let out = engine
            .run_interactive("app:uml(\"object\", \"plantuml\");")
            .unwrap();
        let (_, val) = out.anonymous_result.expect("expected plantuml result");
        let puml = match val {
            Value::String(s) => s,
            other => panic!("expected string, got {other:?}"),
        };
        assert!(puml.contains("@startuml"), "got:\n{puml}");
        assert!(puml.contains("object \"mutonse.e_test123.app\""), "got:\n{puml}");

        // 3. Boundary-scoped `:ir` and engine-id shorthand `e_test123:ir;`
        let out = engine.run_interactive("app:ir;").unwrap();
        let (_, val) = out.anonymous_result.expect("expected ir result");
        let ir_str = match val {
            Value::String(s) => s,
            other => panic!("expected string, got {other:?}"),
        };
        assert!(ir_str.contains("// muton Block IR"), "got:\n{ir_str}");

        let out = engine.run_interactive("e_test123:ir;").unwrap();
        let (_, val) = out.anonymous_result.expect("expected engine ir result");
        let engine_ir = match val {
            Value::String(s) => s,
            other => panic!("expected string, got {other:?}"),
        };
        assert!(engine_ir.contains("// muton Block IR"), "got:\n{engine_ir}");

        // 4. `:uml` / `:ir` routed through `execute_admin_command` (used by local & remote REPL)
        let rt = tokio::runtime::Runtime::new().unwrap();
        let cmd_uml = rt.block_on(engine.execute_admin_command(":uml")).unwrap();
        assert!(cmd_uml.contains("classDiagram"), "got:\n{cmd_uml}");
        assert!(cmd_uml.contains("+count : Int"), "got:\n{cmd_uml}");

        let cmd_seq = rt
            .block_on(engine.execute_admin_command(":uml(\"sequence\", \"mermaid\")"))
            .unwrap();
        assert!(cmd_seq.contains("sequenceDiagram"), "got:\n{cmd_seq}");

        let cmd_ir = rt.block_on(engine.execute_admin_command(":ir")).unwrap();
        assert!(cmd_ir.contains("// muton Block IR"), "got:\n{cmd_ir}");
    }

    #[test]
    fn admin_ls_path_depth_long_and_count() {
        let engine = Arc::new(Engine::new("ls_args"));
        engine
            .run_interactive(
                r#"
                warding bank { var alice = 10; var bob = 20; }
                warding bank.vault { var gold = 5; var silver = 7; }
                var note = "0123456789012345678901234567890123456789012345678901234567890123456789";
                "#,
            )
            .unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let run = |cmd: &str| rt.block_on(engine.execute_admin_command(cmd));

        // 既定: 1 階層だけ。すべて mutonse.ls_args 配下に置かれる
        let top = run(":ls").unwrap();
        assert!(top.contains("mutonse/ (1)"), "top={top}");
        let script = run(":ls mutonse.ls_args.repl").unwrap();
        assert!(script.contains("mutonse.ls_args.repl.note = 0123"), "script={script}");
        assert!(script.contains("... (+10 chars)"), "script={script}");
        assert!(script.contains("mutonse.ls_args.repl.bank/ (3)"), "script={script}");

        // パス指定（mutonse:ls 形式・末尾 ; も可）
        let bank = run("mutonse:ls mutonse.ls_args.repl.bank;").unwrap();
        assert!(bank.contains("mutonse.ls_args.repl.bank.alice = 10"), "bank={bank}");
        assert!(bank.contains("mutonse.ls_args.repl.bank.vault/ (2)"), "bank={bank}");

        // -R で全展開、-l で値を切り詰めない
        let all = run(":ls -R -l").unwrap();
        assert!(all.contains("mutonse.ls_args.repl.bank.vault.gold = 5"), "all={all}");
        assert!(all.contains("0123456789012345678901234567890123456789012345678901234567890123456789"));
        let d2 = run(":objects --depth 5").unwrap();
        assert!(d2.contains("bank.vault/ (2)") && d2.contains("bank.bob = 20"), "d2={d2}");

        // :count は配下の値の数（スクリプト側 bank:count と同じ）
        assert_eq!(run(":count mutonse.ls_args.repl.bank").unwrap().trim(), "4");
        assert_eq!(run(":count mutonse.ls_args.repl.bank.vault").unwrap().trim(), "2");
        assert_eq!(run(":count nope").unwrap().trim(), "0");
        let script_count = engine.run_interactive("stdout << bank:count;").unwrap();
        assert_eq!(script_count.stdout, "4");

        // 不正な引数は使い方を返す
        assert!(run(":ls --limit 10").unwrap_err().contains("usage: :ls"));
        assert!(run(":count a b").unwrap_err().contains("usage: :count"));
    }

    /// `CallMessage` without the admin token reaches public objects only (ADR-006).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn call_message_without_token_is_limited_to_public_objects() {
        let dir = std::env::temp_dir().join(format!("muton_peer_access_{}", Engine::generate_id()));
        fs::create_dir_all(&dir).unwrap();
        let file = |name: &str| dir.join(name).to_string_lossy().into_owned();
        fs::write(dir.join("in.txt"), "kept").unwrap();

        let engine = Arc::new(Engine::spawn());
        engine.add_search_path(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../std"));
        engine
            .run_source(
                r#"
                import muton.serializable;
                import muton.collection;
                var pin = 1234;
                public board {
                    var items = [1];
                    func check(n) { return n == pin; }
                }
                protected fixed { var n = 1; }
                vault { var secret = 42; func open { return secret; } }
                func twice(n) { return n * 2; }
                func put<T>(path, text) { return T:write(path, text); }
                "#,
            )
            .unwrap();
        engine.mount_plugin("ext.demo", "http://127.0.0.1:1");
        let secret = engine.snapshot().keys().find(|k| k.ends_with("vault.secret")).unwrap().clone();
        let vault = secret.strip_suffix(".secret").unwrap();
        let (addr, _srv) = engine.serve_grpc("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let channel = mesh::connect_channel(&format!("http://{addr}")).await.unwrap();

        let call = |token: Option<&str>, target: &str, selector: &str, args: &[Value]| {
            let req = mesh::attach_admin_token(
                mesh::request(pb::CallMessageRequest {
                    sender_engine_id: "peer".to_string(),
                    target_path: target.to_string(),
                    selector: selector.to_string(),
                    args: args.iter().map(mesh::value_to_proto).collect(),
                }),
                token,
            )
            .unwrap();
            // Both services of the engine answer `CallMessage`.
            let (mut plugin, mut mesh_client) = (
                pb::muton_plugin_client::MutonPluginClient::new(channel.clone()),
                pb::mutonse_mesh_client::MutonseMeshClient::new(channel.clone()),
            );
            let via_plugin = selector.len() % 2 == 0;
            async move {
                let resp = if via_plugin {
                    plugin.call_message(req).await
                } else {
                    mesh_client.call_message(req).await
                };
                let resp = resp.map_err(|s| format!("{:?}", s.code()))?.into_inner();
                if resp.ok {
                    mesh::proto_to_value(&resp.result.unwrap())
                } else {
                    Err(resp.error)
                }
            }
        };
        let s = |text: &str| Value::str(text.to_string());

        let full = format!("mutonse.{}", engine.id);
        let denied: Vec<(&str, &str, Vec<Value>)> = vec![
            ("mutonse", "eval", vec![s("vault { secret = 0; }")]),
            ("", "eval", vec![s("1;")]),
            ("mutonse", "undo", vec![]),
            ("mutonse", "redo", vec![]),
            ("mutonse", "commit", vec![]),
            ("mutonse", "ir", vec![]),
            (&full, "uml", vec![]),
            ("muton.fs", "write", vec![s(&file("a")), s("x")]),
            ("muton.fs", "read", vec![s(&file("in.txt"))]),
            ("muton.fs", "put", vec![s(&file("b")), s("x")]),
            ("muton.env", "ls", vec![]),
            ("stdin", "read_line", vec![]),
            ("ext.demo", "get", vec![]),
            ("board", "serialize", vec![s("text"), s(&file("c"))]),
            ("board", "serialize", vec![s(&file("d"))]),
            ("board", "save_text", vec![s(&file("e"))]),
            ("board", "restore", vec![s(&file("in.txt"))]),
            ("board", "load", vec![s(&file("in.txt"))]),
            (vault, "open", vec![]),
            (vault, "to_text", vec![]),
            (&secret, "integer", vec![]),
        ];
        let history = engine.history_len();
        for (target, selector, args) in denied {
            let err = call(None, target, selector, &args).await.unwrap_err();
            assert!(err.starts_with("unauthorized: "), "{target}:{selector}: {err}");
        }
        assert_eq!(engine.history_len(), history);
        assert_eq!(engine.read(&secret), Some(Value::Int(42)));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        // A wrong token is an error, even where no token is needed.
        assert_eq!(call(Some("wrong"), "ext", "twice", &[Value::Int(2)]).await.unwrap_err(), "PermissionDenied");

        // Peers still use public objects and the funcs of scripts.
        assert_eq!(call(None, "ext", "twice", &[Value::Int(2)]).await, Ok(Value::Int(4)));
        assert_eq!(call(None, "board", "check", &[Value::Int(1234)]).await, Ok(Value::Bool(true)));
        assert_eq!(call(None, "board.items", "push", &[Value::Int(2)]).await, Ok(Value::Int(2)));
        assert_eq!(call(None, "board", "keys", &[]).await, Ok(Value::array(vec![s("items")])));
        assert_eq!(call(None, "board", "size", &[]).await, Ok(Value::Int(1)));
        let text = call(None, "board", "serialize", &[]).await.unwrap();
        assert!(call(None, "board", "restore", &[text]).await.is_ok());
        let listed = call(None, "mutonse", "ls", &[]).await.unwrap().to_string();
        assert!(listed.contains("board.items") && !listed.contains("secret"), "{listed}");
        // `protected` allows changing existing members, not adding new ones.
        let extra = s(&serializer::encode_text(&[
            ("n".to_string(), Value::Int(5)),
            ("extra".to_string(), Value::Int(1)),
        ]));
        assert!(call(None, "fixed", "restore", &[extra]).await.is_err());
        assert_eq!(call(None, "fixed.n", "integer", &[]).await, Ok(Value::Int(1)));

        // The admin token allows everything, as before.
        let token = Some(engine.admin_token());
        assert_eq!(call(token, "mutonse", "eval", &[s("stdout << 1 + 1;")]).await, Ok(s("2")));
        assert_eq!(call(token, vault, "open", &[]).await, Ok(Value::Int(42)));
        assert!(call(token, "muton.fs", "write", &[s(&file("f")), s("x")]).await.is_ok());
        assert!(dir.join("f").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn admin_token_authentication_and_per_engine_state_isolation() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let engine = Arc::new(Engine::spawn());
            assert_eq!(engine.owner().role, auth::Role::Owner);
            assert_eq!(engine.admin_token().len(), 64);

            let (addr, handle) = engine
                .serve_grpc("127.0.0.1:0".parse().unwrap())
                .await
                .unwrap();
            let url = format!("http://{addr}");

            // 1. Default RemoteClient::connect auto-loads the local per-user token file
            let mut client = mesh::RemoteClient::connect(&url).await.unwrap();
            let id_out = client.exec_command(":id").await.unwrap();
            assert_eq!(id_out.trim(), engine.id);
            client.exec_snippet("var x = 42;", true).await.unwrap();
            let snip = client.exec_snippet("x;", true).await.unwrap();
            assert_eq!(snip.anonymous_result.unwrap().1, Value::Int(42));

            // 2. Missing or wrong token is rejected on both exec_command and exec_snippet
            client.set_token(None);
            let err_cmd = client.exec_command(":id").await.unwrap_err();
            assert!(
                err_cmd.contains("unauthorized") || err_cmd.contains("PermissionDenied"),
                "unexpected error: {err_cmd}"
            );
            let err_snip = client.exec_snippet("1 + 1;", true).await.unwrap_err();
            assert!(
                err_snip.contains("unauthorized") || err_snip.contains("PermissionDenied"),
                "unexpected error: {err_snip}"
            );

            client.set_token(Some("0000_invalid_token".to_string()));
            let err_bad = client.exec_command(":ls").await.unwrap_err();
            assert!(
                err_bad.contains("unauthorized") || err_bad.contains("PermissionDenied"),
                "unexpected error: {err_bad}"
            );

            // 3. Explicit valid token succeeds
            let mut explicit =
                mesh::RemoteClient::connect_with_token(&url, Some(engine.admin_token()))
                    .await
                    .unwrap();
            let ok_id = explicit.exec_command(":id").await.unwrap();
            assert_eq!(ok_id.trim(), engine.id);

            handle.abort();
            auth::remove_token_file(&engine.id);
        });
    }

    #[test]
    fn graceful_shutdown_flushes_shared_state_leaves_peer_and_saves_snapshot() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let node_a = Arc::new(Engine::spawn());
            let node_b = Arc::new(Engine::spawn());

            let state_path = std::env::temp_dir().join(format!("muton_shutdown_{}.bin", node_a.id));
            let _ = fs::remove_file(&state_path);
            node_a.enable_state_file(&state_path).unwrap();

            node_a
                .run_source(
                    r#"
                    public shared cluster { var val = 10; }
                    public solo { var x = 1; }
                    "#,
                )
                .unwrap();
            node_a.register_mesh_service("svc_a", "http://127.0.0.1:59999");

            node_b
                .run_source("public shared cluster { var val = 0; }")
                .unwrap();

            let (addr_a, handle_a) = node_a
                .serve_grpc("127.0.0.1:0".parse().unwrap())
                .await
                .unwrap();
            let (addr_b, handle_b) = node_b
                .serve_grpc("127.0.0.1:0".parse().unwrap())
                .await
                .unwrap();
            let url_a = format!("http://{addr_a}");
            let url_b = format!("http://{addr_b}");

            node_b.connect_peer(&url_a).await.unwrap();
            node_a.connect_peer(&url_b).await.unwrap();

            let mounted_key = format!("mutonse.{}.solo.x", node_a.id);
            assert_eq!(node_b.read(&mounted_key), Some(Value::Int(1)));
            assert!(node_b.resolve_service("svc_a").is_some());

            // Mutate shared state on node_a right before shutdown
            node_a.run_source("cluster.val = 99;").unwrap();

            // Unauthenticated :shutdown must be rejected
            let mut client = mesh::RemoteClient::connect(&url_a).await.unwrap();
            client.set_token(None);
            assert!(client.exec_command("shutdown").await.is_err());
            assert!(!node_a.is_shutdown_requested());

            // Authenticated :shutdown succeeds and signals shutdown
            client.set_token(Some(node_a.admin_token().to_string()));
            let resp = client.exec_command("shutdown").await.unwrap();
            assert!(resp.contains("shutting down"), "got: {resp}");
            assert!(node_a.is_shutdown_requested());

            // Drain gRPC server and run graceful_shutdown sequence
            let _ = tokio::time::timeout(std::time::Duration::from_secs(3), handle_a).await;
            node_a.graceful_shutdown().await.unwrap();

            // Verify node_b received latest shared value and cleaned up node_a's mounts & services
            assert_eq!(node_b.read("cluster.val"), Some(Value::Int(99)));
            assert_eq!(node_b.read(&mounted_key), None);
            assert!(node_b.resolve_service("svc_a").is_none());

            // Verify state snapshot was saved and token file was removed
            assert!(state_path.is_file());
            assert!(auth::read_token_file(&node_a.id).is_none());
            let restored = Engine::new("restored_check");
            let loaded = restored.load_state(&state_path).unwrap();
            assert!(loaded >= 2);
            assert_eq!(restored.read("cluster.val"), Some(Value::Int(99)));

            let _ = fs::remove_file(&state_path);
            node_b.request_shutdown();
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), handle_b).await;
            auth::remove_token_file(&node_b.id);
        });
    }

    #[test]
    fn event_logs_capture_auth_failures_and_are_queryable_via_logs_command() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let engine = Arc::new(Engine::spawn());
            engine.set_log_level(event_log::LogLevel::Debug);

            let (addr, handle) = engine
                .serve_grpc("127.0.0.1:0".parse().unwrap())
                .await
                .unwrap();
            let url = format!("http://{addr}");

            // Trigger an unauthenticated RPC failure (should emit WARN [auth])
            let mut client = mesh::RemoteClient::connect(&url).await.unwrap();
            client.set_token(None);
            assert!(client.exec_command("id").await.is_err());

            // Query `:logs 20` with valid token
            client.set_token(Some(engine.admin_token().to_string()));
            let logs_out = client.exec_command("logs 20").await.unwrap();
            assert!(
                logs_out.contains("[WARN] [auth]"),
                "expected auth warning in logs, got:\n{logs_out}"
            );
            assert!(
                logs_out.contains("[DEBUG] [auth] authenticated"),
                "expected debug auth entry in logs, got:\n{logs_out}"
            );

            engine.request_shutdown();
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), handle).await;
            auth::remove_token_file(&engine.id);
        });
    }

    #[test]
    fn integer_and_float_casts_and_contract_type_checks() {
        let engine = Engine::new("local");
        let out = engine
            .run_source(
                r#"
                contract Metric {
                    var rank : integer;
                    var score : float;
                }
                func show<T : Metric> {
                    return T.rank:string + ":" + T.score:string;
                }
                item {
                    var rank : integer = 0;
                    var score : float = 0.0;
                }
                item.rank = "7":integer;
                item.score = "3.5":float;
                stdout << item:show;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "7:3.5");

        // Contract violation when `: float` receives a string
        let bad = engine.run_interactive(
            r#"
            bad_item {
                var rank = 1;
                var score = "not_a_float";
            }
            bad_item:show;
            "#,
        );
        assert!(bad.is_err());

        // Legacy `real` cast is no longer supported; lossy float->integer conversion fails fast
        assert!(Value::Int(1).cast_to("real").is_err());
        assert_eq!(Value::Int(1).cast_to("float").unwrap(), Value::Float(1.0));
        assert_eq!(Value::Float(3.0).cast_to("integer").unwrap(), Value::Int(3));
        assert!(Value::Float(2.9).cast_to("integer").is_err());
    }

    #[test]
    fn stream_pipe_bitshift_return_and_placeholder_semantics() {
        let engine = Engine::new("local");
        let std_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("std");
        engine.add_search_path(std_dir);

        let out = engine
            .run_source(
                r#"
                import muton.str;
                import muton.streamable;

                func sub(a, b) {
                    return a - b;
                }

                logger {
                    var buf = "";
                    func write(v) {
                        buf = buf + v:string;
                        return "ignored_return_value";
                    }
                }

                // 1. 3-char bit shifts & compound assignments + precedence with `<<` and `==`
                var mask = 1 <<< 4;
                mask >>>= 1;
                mask <<<= 1;
                stdout << "mask=" << mask << "|eq=" << (1 <<< 4 == 16) << "|noparen=" << 1 <<< 4 == 16;

                // 2. Receiverless `:integer` message & thread-first pipeline inside `<<`
                stdout << "|port=" << "  8080  " >> muton.str:trim >> :integer;

                // 3. Thread-first `muton.str:replace` and standalone `func`
                var replaced = "a-b-a" >> muton.str:replace("a", "x");
                var sub_first = 10 >> sub(3);
                stdout << "|" << replaced << "|" << sub_first;

                // 4. Streamable tee/tap: `val >> logger >> stdout` passes `val` through even if `write` returns non-null
                stdout << "|tee=";
                "hello" >> logger >> stdout;
                stdout << "|log=" << logger.buf;

                // 5. `recover (err) { return ...; }` and `a >> b == c` without parentheses
                var fallback = "not_a_number" >> :integer >> recover (err) { return 9090; };
                stdout << "|fb=" << fallback << "|cmp=" << "  ok  " >> muton.str:trim == "ok";
                "#,
            )
            .unwrap();
        assert_eq!(
            out.stdout,
            "mask=16|eq=true|noparen=true|port=8080|x-b-x|7|tee=hello|log=hello|fb=9090|cmp=true"
        );

        // 6. Integer `<<` and `>>` must fail fast (must use `<<<` / `>>>`)
        assert!(engine.run_source("var x = 1 << 4;").is_err());
        assert!(engine.run_source("var x = 16 >> 2;").is_err());

        // 7. `out <<` is removed and must fail fast
        assert!(engine
            .run_source(
                r#"
                func legacy {
                    out << 42;
                }
                legacy();
                "#
            )
            .is_err());
    }

    #[test]
    fn explicit_type_messages_no_implicit_conversion_and_l1_override() {
        let engine = Engine::new("local");

        // 1. Implicit conversion at declaration / parameter / reassignment must Fail-Fast
        assert!(engine.run_source(r#"var a:integer = "123";"#).is_err());
        assert!(engine.run_source(r#"var f:float = 1;"#).is_err());
        assert!(engine
            .run_source(r#"var a:integer = 10; a = "20";"#)
            .is_err());
        assert!(engine
            .run_source(
                r#"
                func take_int(x:integer) { return x; }
                take_int("42");
                "#
            )
            .is_err());
        assert!(engine
            .run_source(r#"box { var count:integer = "nope"; }"#)
            .is_err());

        // 2. C-style prefix cast is removed
        assert!(engine.run_source(r#"var x = (integer)"123";"#).is_err());

        // 3. No implicit trimming, strict string->bool parsing, and no lossy float->integer conversion
        assert!(engine.run_source(r#"var x = " 123 ":integer;"#).is_err());
        assert!(engine.run_source(r#"var x = " 1.5 ":float;"#).is_err());
        assert!(engine.run_source(r#"var x = "abc":integer;"#).is_err());
        assert!(engine.run_source(r#"var x = 3.9:integer;"#).is_err());
        assert!(engine.run_source(r#"var x = " true ":bool;"#).is_err());
        assert!(engine.run_source(r#"var x = "True":bool;"#).is_err());
        assert!(engine.run_source(r#"var x = "0":bool;"#).is_err());
        assert!(engine.run_source(r#"var x = "":bool;"#).is_err());

        // 4. Explicit `:type` messages, `muton.str:trim >> :integer`, `muton.math:floor >> :integer`, `recover`, and L1 `func string` override
        let out = engine
            .run_source(
                r#"
                import muton.str;
                import muton.math;

                user {
                    var name = "Alice";
                    func string {
                        return "User(" + name + ")";
                    }
                }

                var a = "123":integer;
                var b = "  456  " >> muton.str:trim >> :integer;
                var c = "abc":integer >> recover (err) { return -1; };
                var d = 3.9 >> muton.math:floor >> :integer;
                var e = 3.0:integer;
                var bt = "true":bool;
                var bf = "false":bool;
                stdout << a << "|" << b << "|" << c << "|" << d << "|" << e << "|" << bt << "|" << bf << "|" << user:string << "|" << user >> :string;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "123|456|-1|3|3|true|false|User(Alice)|User(Alice)");

        // 5. Numeric promotion in arithmetic & comparison (`1 == 1.0` and `1 < 1.5` are true)
        let num_out = engine
            .run_source(
                r#"
                stdout << (1 + 1.5 == 2.5) << "|" << (1 == 1.0) << "|" << (1 != 1.0)
                       << "|" << (1 < 1.5) << "|" << ([1] == [1.0]);
                "#,
            )
            .unwrap();
        assert_eq!(num_out.stdout, "true|true|false|true|true");

        // 6. Strict `bool`-only conditions & logical operators (no implicit truthy conversion)
        assert!(engine.run_source("if (1) {}").is_err());
        assert!(engine.run_source(r#"if ("abc") {}"#).is_err());
        assert!(engine.run_source("while (1) { break; }").is_err());
        assert!(engine.run_source("loop { condition 1; break; }").is_err());
        assert!(engine.run_source("var x = !1;").is_err());
        assert!(engine.run_source("var x = 1 && true;").is_err());
        assert!(engine.run_source("var x = false || 0;").is_err());

        // 7. Short-circuit evaluation for `&&` / `||`
        let sc_out = engine
            .run_source(
                r#"
                var a = false && (1 / 0 == 0);
                var b = true || (1 / 0 == 0);
                stdout << a << "|" << b;
                "#,
            )
            .unwrap();
        assert_eq!(sc_out.stdout, "false|true");
    }

    #[test]
    fn issue_28_func_free_var_resolution_shadowing_and_isolation() {
        // 1. Free variable read inside a `{ ... }` block (tests/functional/concurrency/func_free_var.mtn)
        let engine = Engine::new("local");
        let out = engine
            .run_source(
                r#"
                var c = 5;
                func f(n) { return n + c; }
                { stdout << f(1); }
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "6");

        // 2. Free variable mutation across blocks, parameter shadowing, and func-local var shadowing
        let engine2 = Engine::new("local");
        let out2 = engine2
            .run_source(
                r#"
                var c = 10;
                func bump(d) { c += d; return c; }
                func shadow_param(c) { return c * 2; }
                func shadow_local() { var c = 99; return c; }
                { bump(5); }
                { bump(3); }
                { stdout << c << "|" << shadow_param(4) << "|" << shadow_local() << "|" << c; }
                "#,
            )
            .unwrap();
        assert_eq!(out2.stdout, "18|8|99|18");

        // 3. Module method prefers its own member over same-named script var, and falls back to script free var
        let engine3 = Engine::new("local");
        let out3 = engine3
            .run_source(
                r#"
                var balance = 100;
                var bonus = 7;
                bank {
                    var balance = 10;
                    func deposit(n) {
                        balance += n + bonus;
                    }
                }
                { bank:deposit(3); }
                { stdout << bank.balance << "|" << balance; }
                "#,
            )
            .unwrap();
        assert_eq!(out3.stdout, "20|100");

        // 4. Caller-block local variable must not leak into `func` body
        let engine4 = Engine::new("local");
        let leak_res = engine4.run_source(
            r#"
            func read_secret() { return secret; }
            {
                var secret = 42;
                stdout << read_secret();
            }
            "#,
        );
        assert!(leak_res.is_err());
        assert!(leak_res.unwrap_err().to_string().contains("undefined variable 'secret'"));
    }

    #[test]
    fn issue_29_serialize_file_roundtrip_respects_fs_dependency_order() {
        let tmp = std::env::temp_dir().join(format!(
            "muton_issue29_roundtrip_{}.bin",
            Engine::generate_id()
        ));
        let path_str = tmp.to_string_lossy().replace('\\', "/");

        let std_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../std");
        // Run multiple times from a clean non-existent file to verify zero race condition
        for _ in 0..5 {
            let _ = fs::remove_file(&tmp);
            let engine = Engine::new("local");
            engine.add_search_path(&std_dir);
            let out = engine
                .run_source(&format!(
                    r#"
                    import muton.serializable;
                    o {{ var n = 5; var s = "a"; }}
                    o:serialize("binary", "{path_str}");
                    p {{ var n = 0; var s = ""; }}
                    p:restore("{path_str}");
                    stdout << p.n << p.s;
                    "#
                ))
                .unwrap();
            assert_eq!(out.stdout, "5a");
        }
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn issue_27_and_25_script_include_prevalidation_warning_nesting_and_lifetime() {
        let dir = std::env::temp_dir().join(format!("muton_inc_{}", Engine::generate_id()));
        let sub = dir.join("sub");
        fs::create_dir_all(&sub).unwrap();

        // Nested include: `sub/nested.mtn` included by `sub/entry.mtn` relative to `sub/`
        fs::write(
            sub.join("nested.mtn"),
            "var base = 40;\nfunc get_base() { return base; }\n",
        )
        .unwrap();
        fs::write(
            sub.join("entry.mtn"),
            "//! muton:unwarded\nwarding inner \"./nested.mtn\";\nvar offset = 2;\nfunc total() { return inner.base + offset; }\n",
        )
        .unwrap();

        // Main file overrides `//! muton:unwarded` with `warding` -> warning in both `warnings` and `stderr`
        let main_path = dir.join("main.mtn");
        fs::write(
            &main_path,
            "warding util \"./sub/entry.mtn\";\nstdout << util.offset << \",\" << util:total();\n",
        )
        .unwrap();

        let engine = Engine::new("local");
        let out = engine.run_file(&main_path).unwrap();
        assert_eq!(out.stdout, "2,42");
        assert!(
            out.warnings.iter().any(|w| w.contains("overriding header")),
            "expected warning in RunOutput.warnings, got: {:?}",
            out.warnings
        );
        assert!(
            out.stderr.contains("overriding header"),
            "expected warning in stderr, got: {}",
            out.stderr
        );

        // Missing file fails fast before execution (`io.not_found`)
        let missing_res = engine.run_source("warding missing \"./does_not_exist.mtn\";");
        assert!(missing_res.is_err());

        // Circular include fails fast before execution (`include.circular`)
        fs::write(dir.join("cyc_a.mtn"), "warding b \"./cyc_b.mtn\";\n").unwrap();
        fs::write(dir.join("cyc_b.mtn"), "warding a \"./cyc_a.mtn\";\n").unwrap();
        let cyc_res = engine.run_file(dir.join("cyc_a.mtn"));
        assert!(
            cyc_res.is_err(),
            "circular include must fail fast"
        );
        let cyc_err = format!("{:?}", cyc_res.unwrap_err());
        assert!(
            cyc_err.contains("include.circular"),
            "expected include.circular, got: {cyc_err}"
        );

        // Duplicate same-name conflicting paths in same block fails fast (`name.collision`)
        fs::write(dir.join("alt.mtn"), "var x = 1;\n").unwrap();
        let dup_path = dir.join("dup.mtn");
        fs::write(
            &dup_path,
            "warding same \"./sub/nested.mtn\";\nwarding same \"./alt.mtn\";\n",
        )
        .unwrap();
        let dup_res = engine.run_file(&dup_path);
        assert!(dup_res.is_err());
        let dup_err = format!("{:?}", dup_res.unwrap_err());
        assert!(
            dup_err.contains("name.collision"),
            "expected name.collision, got: {dup_err}"
        );

        // Exclusive if/else branches with same `<name>` and different paths are allowed
        let branch_path = dir.join("branch.mtn");
        fs::write(
            &branch_path,
            r#"
            var use_fast = true;
            if (use_fast) {
                warding impl "./sub/nested.mtn";
            } else {
                warding impl "./alt.mtn";
            }
            "#,
        )
        .unwrap();
        assert!(engine.run_file(&branch_path).is_ok());

        // Explicit parent boundary must exist (`name.undefined`)
        let bad_parent = dir.join("bad_parent.mtn");
        fs::write(&bad_parent, "warding nope.child \"./alt.mtn\";\n").unwrap();
        let bp_res = engine.run_file(&bad_parent);
        assert!(bp_res.is_err());
        assert!(format!("{:?}", bp_res.unwrap_err()).contains("name.undefined"));

        // Func with explicit parent boundary persists across calls; short name is auto-var
        let func_inc = dir.join("func_inc.mtn");
        fs::write(
            &func_inc,
            r#"
            app { var ready = true; }
            func run_it() {
                warding app.cache "./alt.mtn";
                warding tmp "./sub/nested.mtn";
                stdout << app.cache.x << "," << tmp.base;
            }
            run_it();
            "#,
        )
        .unwrap();
        let fi_out = engine.run_file(&func_inc).unwrap();
        assert_eq!(fi_out.stdout, "1,40");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn issue_14_integer_overflow_fails_fast() {
        let engine = Engine::new("local");
        let out = engine
            .run_source(
                r#"
                var max_i = 9223372036854775807;
                var min_i = -max_i - 1;
                try { var x = max_i + 1; } recover (err) { stdout << err.code << "|" << err.retryable << "|"; }
                try { var x = min_i - 1; } recover (err) { stdout << err.code << "|"; }
                try { var x = max_i * 2; } recover (err) { stdout << err.code << "|"; }
                try { var x = min_i / -1; } recover (err) { stdout << err.code << "|"; }
                try { var x = min_i % -1; } recover (err) { stdout << err.code << "|"; }
                try { var x = -min_i; } recover (err) { stdout << err.code << "|"; }
                try { var x = 1 <<< 64; } recover (err) { stdout << err.code << "|"; }
                try { var x = 1 >>> -1; } recover (err) { stdout << err.code; }
                "#,
            )
            .unwrap();
        assert_eq!(
            out.stdout,
            "math.overflow|false|math.overflow|math.overflow|math.overflow|math.overflow|math.overflow|math.overflow|math.overflow"
        );
    }

    #[test]
    fn issue_18_import_alias_use_alias_shadowing_and_chaining() {
        let engine = Engine::new("local");
        let out = engine
            .run_source(
                r#"
                import muton.str as s;
                import muton.str as s_dup;
                import muton.math as m;
                use m as m2;

                deep {
                    inner {
                        var v = 42;
                    }
                }
                use deep.inner as d;

                // Original name `muton.str` and alias `s` / `s_dup` both work, plus pipeline & chained alias
                var up = "muton" >> s:upper;
                stdout << up << "|" << s_dup:lower("OK") << "|" << muton.str:upper("hi") << "|" << m2:abs(-7) << "|" << d.v << "|";

                // Block-scoped shadowing does not leak out
                {
                    use muton.math as d;
                    stdout << d:abs(-9) << "|";
                }
                stdout << d.v;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "MUTON|ok|HI|7|42|9|42");

        // Using a library before its `import` fails fast with `import.order`
        let err = engine
            .run_source(
                r#"
                stdout << s:upper("x");
                import muton.str as s;
                "#,
            )
            .unwrap_err();
        assert!(format!("{err:?}").contains("import.order"), "got: {err:?}");

        // `import` inside a boundary declaration is rejected at parse time
        assert!(engine.run_source("tools { import muton.str; }").is_err());
    }

    #[test]
    fn issue_9_structured_err_codes() {
        let engine = Engine::new("local");
        let out = engine
            .run_source(
                r#"
                import muton.fs;
                import muton.env;
                import muton.str;

                // Arithmetic & NaN comparison
                try { var x = 1 / 0; } recover (e) { stdout << e.code << "|"; }
                try { var x = 1 % 0; } recover (e) { stdout << e.code << "|"; }
                var nan = 0.0 / 0.0;
                try { var x = nan < 1.0; } recover (e) { stdout << e.code << "|"; }

                // Type mismatch & cast failure
                try { var y = "a":integer; } recover (e) { stdout << e.code << "|"; }
                try { var z = 1 + "a"; } recover (e) { stdout << e.code << "|"; }
                try { var s = muton.str:upper(123); } recover (e) { stdout << e.code << "|"; }

                // Name, message & arity
                try { var u = no_such_var; } recover (e) { stdout << e.code << "|"; }
                try { var m = "abc":no_such_msg; } recover (e) { stdout << e.code << "|"; }
                func pair(a, b) { return a + b; }
                try { var p = pair(1); } recover (e) { stdout << e.code << "|"; }
                try { var s2 = muton.str:upper(); } recover (e) { stdout << e.code << "|"; }

                // Readonly access
                const C { var v = 1; }
                try { C.v = 2; } recover (e) { stdout << e.code << "|"; }
                var f = 1;
                f:freeze;
                try { f = 2; } recover (e) { stdout << e.code << "|"; }
                try { muton.env["__MUTON_RO_TEST__"] = "1"; } recover (e) { stdout << e.code << "|"; }

                // IO & env
                try { var txt = muton.fs:read("__definitely_missing_muton_file_9__.txt"); } recover (e) { stdout << e.code << "|"; }
                try { var ev = muton.env:get("__DEFINITELY_MISSING_MUTON_ENV_9__"); } recover (e) { stdout << e.code; }
                "#,
            )
            .unwrap();
        assert_eq!(
            out.stdout,
            [
                "math.division_by_zero",
                "math.division_by_zero",
                "math.invalid_comparison",
                "type.mismatch",
                "type.mismatch",
                "type.mismatch",
                "name.undefined",
                "message.unknown",
                "call.arity_mismatch",
                "call.arity_mismatch",
                "access.readonly",
                "access.readonly",
                "access.readonly",
                "io.not_found",
                "env.not_found",
            ]
            .join("|")
        );
    }

    #[test]
    fn issue_12_explicit_heap_stack_deep_recursion_and_overflow() {
        let engine = Engine::new("local");
        let out = engine
            .run_source(
                r#"
                func d(n) {
                    if (n == 0) {
                        return 0;
                    }
                    return d(n - 1) + 1;
                }

                // 1. Deep non-tail recursion completes without OS stack overflow
                stdout << d(1000) << "|" << d(10000) << "|";

                // 2. Excessively deep recursion raises catchable `runtime.stack_overflow` (non-retryable)
                try {
                    var _x = d(100000000);
                } recover (err) {
                    stdout << err.code << "|" << err.retryable << "|";
                }

                retry(3) {
                    var _y = d(100000000);
                } recover (err) {
                    stdout << err.attempts << "|";
                }

                // 3. Pipeline `>> recover` also catches stack overflow cleanly
                var fb = d(100000000) >> recover (err) { return -1; };
                stdout << fb << "|";

                // 4. Local variables remain isolated across deep frames
                var outer = 7;
                func iso(n) {
                    var local = n;
                    if (n == 0) {
                        return outer;
                    }
                    return iso(n - 1) + local - local;
                }
                stdout << iso(500);
                "#,
            )
            .unwrap();
        assert_eq!(
            out.stdout,
            "1000|10000|runtime.stack_overflow|false|1|-1|7"
        );
    }

    #[test]
    fn issue_15_loops_have_no_fixed_iteration_limit() {
        let engine = Engine::new("local");
        let out = engine
            .run_source(
                r#"
                var s1 = 0;
                for (var i = 0; i < 1200000; i += 1) { s1 += 1; }

                var s2 = 0;
                { for (var j = 0; j < 200000; j += 1) { s2 += 1; } }

                var s3 = 0;
                {
                    loop {
                        condition s3 < 150000;
                        s3 += 1;
                    }
                }

                stdout << s1 << "|" << s2 << "|" << s3;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "1200000|200000|150000");
    }

    #[test]
    fn issue_26_strict_var_prevents_write_skew_across_scripts_adr018() {
        let engine = Engine::new("local");

        // 1. Basic `strict var` declaration, update, read, and `ObjectGraph.strict_paths` tracking
        let out = engine
            .run_source(
                r#"
                public inventory {
                    strict var stock = 10;
                    var note = "ok";
                }
                { inventory.stock -= 1; }
                { stdout << inventory.stock; }
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "9");

        // 2. Verify cross-script read of `inventory.stock` acquires a variable-level `Strict` lock
        //    (preventing write skew even when writing to disjoint boundaries `order_1` / `order_2`)
        let strict_paths = engine.graph.read().unwrap().strict_paths();
        let engine_roots = engine.funcs.read().unwrap().engine_roots.clone();
        let stock_path = "mutonse.local.inventory.stock".to_string();
        assert!(strict_paths.contains(&stock_path), "strict_paths={strict_paths:?}");

        let prog_a = muton_lang::parse(
            "public order_1 { var qty = 0; } { order_1.qty = inventory.stock; }",
        )
        .unwrap();
        let ir_a = muton_lang::ir::lower_to_ir(&prog_a, "local", "s_reader_a");
        let (locks_a, wait_a) = crate::scheduler::build_effective_locks(
            &ir_a.blocks[0],
            &strict_paths,
            "local",
            &engine_roots,
        );
        assert!(
            locks_a.iter().any(|t| t.target_path == stock_path
                && !t.warding
                && t.mode == muton_lang::ir::LockMode::Strict),
            "locks_a={locks_a:?}"
        );
        assert!(
            !wait_a.contains(&stock_path),
            "block must not wait on its own strict lock: {wait_a:?}"
        );

        let prog_b = muton_lang::parse(
            "public order_2 { var qty = 0; } { order_2.qty = inventory.stock; }",
        )
        .unwrap();
        let ir_b = muton_lang::ir::lower_to_ir(&prog_b, "local", "s_reader_b");
        let (locks_b, _) = crate::scheduler::build_effective_locks(
            &ir_b.blocks[0],
            &strict_paths,
            "local",
            &engine_roots,
        );

        // 3. Deterministic serialization check via LockManager:
        //    While script A holds `Strict(inventory.stock)`, script B cannot enter even though
        //    it writes to a different boundary (`order_2`), whereas reading non-strict `note` proceeds.
        let lock_mgr = crate::lock::LockManager::new();
        let guard_a = lock_mgr.acquire(&locks_a);

        let entered_b = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let entered_b_c = std::sync::Arc::clone(&entered_b);
        let lock_mgr_b = std::sync::Arc::clone(&lock_mgr);
        let handle_b = std::thread::spawn(move || {
            let _gb = lock_mgr_b.acquire(&locks_b);
            entered_b_c.store(true, std::sync::atomic::Ordering::Release);
        });

        // Non-strict read of sibling `inventory.note` is NOT blocked by `Strict(inventory.stock)`
        lock_mgr.wait_if_strict_locked(&["mutonse.local.inventory.note".to_string()]);
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert!(
            !entered_b.load(std::sync::atomic::Ordering::Acquire),
            "write-skew reader B must wait until A releases strict lock on inventory.stock"
        );

        drop(guard_a);
        handle_b.join().unwrap();
        assert!(entered_b.load(std::sync::atomic::Ordering::Acquire));
    }

    #[test]
    fn issue_16_boundary_as_func_arg_and_contract_adr012() {
        let engine = Engine::new("local");
        let out = engine
            .run_source(
                r#"
                contract ServerOption {
                    var host : string;
                    var port : integer;
                }

                func describe(opt : ServerOption) : string {
                    return opt.host + ":" + opt.port:string;
                }

                func port_of(o) {
                    return o.port;
                }

                func wrap_port(o) {
                    return port_of(o);
                }

                func mutate_copy(o) {
                    o.port = 1234;
                    return o.port;
                }

                server_opt {
                    var host = "127.0.0.1";
                    var port = 9000;
                }
                bad_opt {
                    var host = "127.0.0.1";
                }

                stdout << describe(server_opt) << "|";
                stdout << wrap_port(server_opt) << "|";
                // Passing a boundary copies by value: caller boundary is unchanged
                stdout << mutate_copy(server_opt) << "|" << server_opt.port << "|";

                // Missing required contract field fails fast with contract.violation
                try {
                    var s = describe(bad_opt);
                } recover (err) {
                    stdout << err.code << "|";
                }

                // Scalar passed where contract boundary is expected fails fast
                try {
                    var s = describe(42);
                } recover (err) {
                    stdout << err.code;
                }
                "#,
            )
            .unwrap();
        assert_eq!(
            out.stdout,
            "127.0.0.1:9000|9000|1234|9000|contract.violation|contract.violation"
        );
    }

    #[test]
    fn issue_17_boundary_array_init_and_push() {
        let engine = Engine::new("local");
        let out = engine
            .run_source(
                r#"
                o {
                    var xs = [];
                    var ys : array = [1, -2, "a"];
                    var nested = [[10], [20]];
                }
                o.xs:push(1);
                o.xs:push(2);
                o.ys:push(true);
                stdout << o.xs:len << "|" << o.xs[1] << "|" << o.ys:len << "|" << o.ys[1] << "|" << o.nested:len;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "2|2|4|-2|2");

        // Explicit `:array` check rejects non-array initializers inside a boundary
        let err = engine
            .run_source("bad { var xs : array = 123; }")
            .unwrap_err();
        assert!(
            format!("{err:?}").contains("type.mismatch"),
            "expected type.mismatch, got {err:?}"
        );
    }

    #[test]
    fn issue_11_and_22_runtime_error_line_and_clean_undefined_func() {
        let engine = Engine::new("local");

        // 1. Runtime error Display includes `line:col`, and `recover` exposes `err.span.line` / `err.span.col`
        let err = engine
            .run_source("var a = 1;\nvar b = 0;\nvar c = a / b;\n")
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("3:") && msg.contains("division by zero"),
            "unexpected error display: {msg}"
        );

        let out = engine
            .run_source(
                r#"var a = 1;
var b = 0;
try {
    var c = a / b;
} recover (e) {
    stdout << e.span.line << "|" << (e.span.col > 0);
}
"#,
            )
            .unwrap();
        assert_eq!(out.stdout, "4|true");

        // 2. Undefined function error prints clean function name + line without AST Debug (`Expr {`)
        let err2 = engine
            .run_source("stdout << \"a\" << endl;\nvar q = nosuch(1);\n")
            .unwrap_err();
        let msg2 = err2.to_string();
        assert!(
            msg2.contains("2:") && msg2.contains("nosuch") && !msg2.contains("Expr {"),
            "unexpected undefined func error display: {msg2}"
        );
    }

    #[test]
    fn v021_lambda_capture_and_clonable_adr020() {
        let engine = Engine::new("local");
        let std_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../std");
        engine.add_search_path(&std_dir);

        // 1. Explicit value capture + local reassignment does not propagate back to outer var
        let out = engine
            .run_source(
                r#"
                func apply(f, x) { return f(x); }
                var a = 10;
                var r = apply(func [a](x) {
                    a = a + 100;
                    return x + a;
                }, 5);
                stdout << r << "|" << a;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "115|10");

        // 2. Uncaptured outer variable fails fast with name.undefined
        let err = engine
            .run_source(
                r#"
                func apply(f, x) { return f(x); }
                var secret = 42;
                try {
                    var r = apply(func (x) { return x + secret; }, 1);
                } recover (e) {
                    stdout << e.code;
                }
                "#,
            )
            .unwrap();
        assert_eq!(err.stdout, "name.undefined");

        // 3. Boundary capture [opt] and member path capture [opt.port] + duplicate local name rejection
        let out = engine
            .run_source(
                r#"
                func apply(f, x) { return f(x); }
                opt { var port = 8080; }
                var r1 = apply(func [opt](x) {
                    opt.port = 9999;
                    return x + opt.port;
                }, 1);
                var r2 = apply(func [opt.port](x) {
                    return x + port;
                }, 2);
                stdout << r1 << "|" << r2 << "|" << opt.port;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "10000|8082|8080");

        let dup = engine
            .run_source(
                r#"
                func apply(f, x) { return f(x); }
                var port = 1;
                opt { var port = 2; }
                try {
                    var r = apply(func [port, opt.port](x) { return x + port; }, 0);
                } recover (e) {
                    stdout << e.code;
                }
                "#,
            )
            .unwrap();
        assert_eq!(dup.stdout, "name.collision");

        // 4. Named `func` passing & callable relay (and lambda `return` does not return from caller)
        let out = engine
            .run_source(
                r#"
                func double(n) { return n * 2; }
                func apply(f, x) { return f(x); }
                func wrap(f, x) {
                    var y = apply(f, x);
                    return y + 1;
                }
                var r1 = apply(double, 10);
                var r2 = wrap(double, 10);
                var r3 = wrap(func (n) { return n + 5; }, 10);
                stdout << r1 << "|" << r2 << "|" << r3;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "20|21|16");

        // 5. Snapshot ordering: lambda captures value before subsequent block writes
        let out = engine
            .run_source(
                r#"
                func apply(f, x) { return f(x); }
                var base = 1;
                { var r = apply(func [base](x) { return x + base; }, 10); stdout << r; }
                { base = 50; }
                stdout << "|" << base;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "11|50");

        // 6. `muton.clonable`: `:clone` on primitives & boundaries (mutable copy from const/frozen)
        let out = engine
            .run_source(
                r#"
                import muton.clonable;
                const DEFAULT_OPT {
                    var port = 8080;
                    var host = "localhost";
                }
                var opt = DEFAULT_OPT:clone;
                opt.port = 9000;
                opt:freeze;
                var opt2 = opt:clone;
                opt2.port = 7000;
                var n = 42;
                var n2 = n:clone;
                n2 = 99;
                stdout << DEFAULT_OPT.port << "|" << opt.port << "|" << opt2.port << "|" << n << "|" << n2;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "8080|9000|7000|42|99");

        // 7. Direct boundary assignment without `:clone` fails fast with contract.violation
        let out = engine
            .run_source(
                r#"
                opt { var port = 8080; }
                try {
                    var copy = opt;
                } recover (e) {
                    stdout << e.code;
                }
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "contract.violation");

        // 8. Non-Clonable built-ins fail fast with contract.violation
        for expr in ["stdin:clone", "stdout:clone", "stderr:clone", "muton.env:clone", "muton.fs:clone"] {
            let src = format!(
                "try {{ var x = {expr}; }} recover (e) {{ stdout << e.code; }}"
            );
            let out = engine.run_source(&src).unwrap();
            assert_eq!(out.stdout, "contract.violation", "expr={expr}");
        }

        // 9. `Clonable` contract satisfaction via L5 `:clone`
        let out = engine
            .run_source(
                r#"
                import muton.clonable;
                func check_clonable<T : Clonable>() { return true; }
                cfg { var v = 1; }
                stdout << cfg:check_clonable();
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "true");

        // 10. Direct scalar `:clone` on a boundary expression (not assignment) is rejected cleanly
        let out = engine
            .run_source(
                r#"
                import muton.clonable;
                cfg { var v = 1; }
                try {
                    stdout << cfg:clone;
                } recover (e) {
                    stdout << e.code;
                }
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "contract.violation");

        // 11. Writes / message targets on uncaptured outer variables fail fast instead of
        //     being silently dropped (ADR-020 2.3)
        let out = engine
            .run_source(
                r#"
                func apply(f, x) { return f(x); }
                var top = 5;
                box { var n = 0; var xs = [1]; }
                try { apply(func [](x) { top = 9; return 0; }, 1); } recover (e) { stdout << e.code << ","; }
                try { apply(func [](x) { box.n = x; return 0; }, 1); } recover (e) { stdout << e.code << ","; }
                try { apply(func [](x) { box["n"] = x; return 0; }, 1); } recover (e) { stdout << e.code << ","; }
                try { apply(func [](x) { box.xs:push(x); return 0; }, 1); } recover (e) { stdout << e.code << ","; }
                try { apply(func [](x) { return box.xs:len; }, 1); } recover (e) { stdout << e.code << ","; }
                var ok = apply(func [box](x) { var z = x; z = z + 1; box.n = z; box.xs:push(z); return box.n + box.xs:len; }, 1);
                stdout << top << "|" << box.n << "|" << box.xs:len << "|" << ok;
                "#,
            )
            .unwrap();
        assert_eq!(
            out.stdout,
            "name.undefined,name.undefined,name.undefined,name.undefined,name.undefined,5|0|1|4"
        );

        // 12. A callable parameter can be captured by name (ADR-020 4-1)
        let out = engine
            .run_source(
                r#"
                func apply(f, x) { return f(x); }
                func outer(f) { return apply(func [f](x) { return f(x) + 1; }, 10); }
                stdout << outer(func (v) { return v * 2; });
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "21");

        // 13. Assignment never declares a variable (ADR-011, ADR-020 4-3)
        let out = engine
            .run_source(
                r#"
                var y = 1;
                func set_y(v) { y = v; }
                func make_local() { t = 3; return t; }
                set_y(5);
                try { make_local(); } recover (e) { stdout << e.code << ","; }
                try { w = 5; } recover (e) { stdout << e.code << ","; }
                stdout << y;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "name.undefined,name.undefined,5");
    }

    #[test]
    fn v022_muton_array_pipeline_indexed_and_str_format_adr021() {
        let engine = Engine::new("local");

        // 1. Pipeline parity with foreach: filter -> map -> sort_by -> reverse -> reduce (plus alias)
        let out = engine
            .run_source(
                r#"
                import muton.array as arr;
                import muton.str;
                var rows = [["alice", 30], ["bob", 10], ["carol", 50], ["dave", 30]];
                var min_score = 20;

                // Pipeline version
                var filtered = rows
                    >> arr:filter(func [min_score](r) { return r[1] >= min_score; })
                    >> arr:sort_by(func (r) { return r[1]; })
                    >> arr:reverse;
                var names = filtered >> arr:map(func (r) { return r[0]; });
                var total = filtered >> arr:reduce(0, func (acc, r) { return acc + r[1]; });
                var formatted = [names >> muton.str:join(","), total]
                    >> muton.str:format("{0}={1:04d}");

                // Equivalent foreach version
                var fe_rows = [];
                foreach (var r in rows) {
                    if (r[1] >= min_score) {
                        fe_rows:push(r);
                    }
                }
                var fe_total = 0;
                foreach (var r in fe_rows) {
                    fe_total += r[1];
                }
                stdout << formatted << "|" << fe_total << "|" << (total == fe_total);
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "carol,dave,alice=0110|110|true");

        // 2. sort / any / all / find (hit & array.not_found with >> recover) / each
        let out = engine
            .run_source(
                r#"
                import muton.array;
                var xs = [3, 1, 4, 1, 5];
                var sorted = xs >> muton.array:sort;
                var has_five = xs >> muton.array:any(func (x) { return x == 5; });
                var all_pos = xs >> muton.array:all(func (x) { return x > 0; });
                var found = xs >> muton.array:find(func (x) { return x > 3; });
                var missing = xs
                    >> muton.array:find(func (x) { return x > 99; })
                    >> recover (e) { return e.code; };
                var seen = [];
                var echoed = [10, 20] >> muton.array:each(func (x) { return x; });
                stdout << sorted[0] << "," << sorted[4] << "|" << has_five << "|" << all_pos << "|" << found << "|" << missing << "|" << echoed:len;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "1,5|true|true|4|array.not_found|2");

        // 3. Indexed ops: map_indexed / filter_indexed / each_indexed / enumerate
        let out = engine
            .run_source(
                r#"
                import muton.array;
                import muton.str;
                acc { var sum = 0; }
                func add_sum(n) { acc.sum += n; }
                var labels = ["a", "b", "c", "d"]
                    >> muton.array:filter_indexed(func (i, v) { return i % 2 == 0; })
                    >> muton.array:map_indexed(func (i, v) { return [i, v] >> muton.str:format("{}:{}"); });
                var pairs = ["x", "y"] >> muton.array:enumerate;
                [10, 20, 30] >> muton.array:each_indexed(func (i, v) {
                    add_sum(i * v);
                });
                stdout << (labels >> muton.str:join(",")) << "|" << pairs[1][0] << ":" << pairs[1][1] << "|" << acc.sum;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "0:a,1:c|1:y|80");

        // 4. Side-effecting named `func` and lambda inside blocks stay sequentially equivalent
        let out = engine
            .run_source(
                r#"
                import muton.array;
                bank { var balance = 0; }
                func deposit(n) { bank.balance += n; return n; }
                { [1, 2, 3, 4] >> muton.array:map(deposit); }
                { [5, 5] >> muton.array:each(func (x) { deposit(x); }); }
                { var snap = bank.balance; stdout << snap; }
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "20");

        // 5. bail inside callback rolls back state and propagates to try/recover & >> recover
        let out = engine
            .run_source(
                r#"
                import muton.array;
                state { var count = 0; }
                func bump_state() { state.count += 1; }
                try {
                    [1, 2, 3] >> muton.array:map(func (x) {
                        bump_state();
                        if (x == 2) { bail 7, "stop"; }
                        return x;
                    });
                } recover (e) {
                    stdout << state.count << "|" << e.code << "|" << e.user_code;
                }
                var fb = [1, 2, 3]
                    >> muton.array:map(func (x) {
                        if (x == 2) { bail "boom"; }
                        return x;
                    })
                    >> recover (e) { return 999; };
                stdout << "|" << fb;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "0|user.bailed|7|999");

        // 6. Strict type checks (ADR-011): non-bool predicate, void map callback, mixed sort keys
        for src in [
            r#"import muton.array; try { [1,2] >> muton.array:filter(func (x) { return x; }); } recover (e) { stdout << e.code; }"#,
            r#"import muton.array; try { [1,2] >> muton.array:map(func (x) { var y = x; }); } recover (e) { stdout << e.code; }"#,
            r#"import muton.array; try { [1, "a"] >> muton.array:sort; } recover (e) { stdout << e.code; }"#,
        ] {
            let out = engine.run_source(src).unwrap();
            assert_eq!(out.stdout, "type.mismatch", "src={src}");
        }

        // 7. muton.str formatting: positional, sequential, escapes, format_num, pad_left, pad_right
        let out = engine
            .run_source(
                r#"
                import muton.str;
                var a = ["muton", 3.14159] >> muton.str:format("{{ {0}: {1:.2f} }}");
                var b = [7, "ok"] >> muton.str:format("{:03d}-{}");
                var c = 255 >> muton.str:format_num("X");
                var d = "42" >> muton.str:pad_left(5, "0");
                var e = "hi" >> muton.str:pad_right(4, "_");
                stdout << a << "|" << b << "|" << c << "|" << d << "|" << e;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "{ muton: 3.14 }|007-ok|FF|00042|hi__");

        // Format errors fail fast
        for src in [
            r#"import muton.str; try { [1, 2] >> muton.str:format("{} {1}"); } recover (e) { stdout << e.code; }"#,
            r#"import muton.str; try { [1] >> muton.str:format("{2}"); } recover (e) { stdout << e.code; }"#,
        ] {
            let out = engine.run_source(src).unwrap();
            assert_eq!(out.stdout, "type.mismatch", "src={src}");
        }
    }

    #[test]
    fn v025_stabilization_issues_30_32_33_35() {
        let engine = Engine::new("local");
        let std_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../std");
        engine.add_search_path(&std_dir);

        // #30: empty boundary index write and write inside func
        let out = engine
            .run_source(
                r#"
                o { }
                p { }
                func set_p() { p.b = 5; }
                o["b"] = 3;
                set_p();
                stdout << o.b << " " << p.b;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "3 5");

        // #32: array :count and muton.collection:size return element count (and literal array)
        let out = engine
            .run_source(
                r#"
                import muton.collection;
                var xs = [1, 2, 3];
                stdout << xs:count << " " << xs:len << " " << xs:size << " " << [10, 20]:count;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "3 3 3 2");

        // #33: boundary func calls sibling func by short name (0-arg & with args)
        let out = engine
            .run_source(
                r#"
                c {
                    var n = 0;
                    func inc { n += 1; }
                    func add(k) { n += k; }
                    func inc_all { inc(); inc(); add(10); }
                }
                c:inc_all;
                stdout << c.n;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "12");

        // #35: typed boundary member rejects wrong-type write from outside and inside func
        let out = engine
            .run_source(
                r#"
                a { var s:string = ""; func set_num { s = 1; } }
                try { a.s = 1; } recover (e) { stdout << e.code << "|"; }
                try { a:set_num; } recover (e) { stdout << e.code << "|"; }
                a.s = "ok";
                stdout << a.s:len;
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "type.mismatch|type.mismatch|2");
    }

    #[test]
    fn v030_http_and_grpc_outcome_classification_adr023() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        fn spawn_http(response_fn: impl Fn(&mut std::net::TcpStream) + Send + 'static) -> String {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            std::thread::spawn(move || {
                while let Ok((mut stream, _)) = listener.accept() {
                    let mut req_buf = [0u8; 2048];
                    let _ = stream.read(&mut req_buf);
                    response_fn(&mut stream);
                }
            });
            format!("http://127.0.0.1:{}", addr.port())
        }

        let engine = Engine::new("local");

        // 1. 200 OK (Content-Length & chunked)
        let ok_url = spawn_http(|s| {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello");
        });
        let chunk_url = spawn_http(|s| {
            let _ = s.write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n2\r\nhi\r\n1\r\n!\r\n0\r\n\r\n",
            );
        });
        let out = engine
            .run_source(&format!(
                r#"
                import muton.http;
                stdout << muton.http:get("{ok_url}/a", 2000) << "|" << muton.http:get("{chunk_url}/b", 2000);
                "#
            ))
            .unwrap();
        assert_eq!(out.stdout, "hello|hi!");

        // 2. Definite remote failure: HTTP 404 / 500 -> http.status (retried as written, NOT unknown outcome)
        let url_404 = spawn_http(|s| {
            let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 7\r\nConnection: close\r\n\r\nmissing");
        });
        let url_500 = spawn_http(|s| {
            let _ = s.write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nfail");
        });
        let out = engine
            .run_source(&format!(
                r#"
                import muton.http;
                retry(3) {{
                    muton.http:get("{url_404}/x", 2000);
                }} recover (e) {{
                    stdout << e.code << "|" << e.retryable << "|" << e.attempts << "|" << muton.http:is_unknown_outcome(e.code);
                }}
                stdout << ";";
                stdout << muton.http:status("{url_500}/y", 2000);
                "#
            ))
            .unwrap();
        assert_eq!(out.stdout, "http.status|true|3|false;500");

        // 3. Unknown outcome: timeout after request sent -> net.timeout, retry(3) sends 3 times
        let slow_url = spawn_http(|s| {
            std::thread::sleep(std::time::Duration::from_millis(350));
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        });
        let out = engine
            .run_source(&format!(
                r#"
                import muton.http;
                retry(3) {{
                    muton.http:post("{slow_url}/pay", "100", 80);
                }} recover (e) {{
                    stdout << e.code << "|" << e.retryable << "|" << e.attempts << "|" << muton.http:is_unknown_outcome(e.code);
                }}
                "#
            ))
            .unwrap();
        assert_eq!(out.stdout, "net.timeout|true|3|true");

        // 4. Unknown outcome: response dropped / truncated after request sent -> net.response_lost, retry(3) sends 3 times
        let drop_url = spawn_http(|s| {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\npart");
        });
        let out = engine
            .run_source(&format!(
                r#"
                import muton.http;
                retry(3) {{
                    muton.http:post("{drop_url}/pay", "100", 2000);
                }} recover (e) {{
                    stdout << e.code << "|" << e.retryable << "|" << e.attempts << "|" << muton.http:is_unknown_outcome(e.code);
                }}
                "#
            ))
            .unwrap();
        assert_eq!(out.stdout, "net.response_lost|true|3|true");

        // 5. Definite non-execution: closed port -> net.unreachable or net.connect_timeout,
        //    retryable=true, is_unknown_outcome=false, retry(3) runs all 3 attempts.
        //    (Windows loopback SYN retry can trigger connect timeout before RST.)
        let closed_port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let out = engine
            .run_source(&format!(
                r#"
                import muton.http;
                retry(3) {{
                    muton.http:get("http://127.0.0.1:{closed_port}/ping", 200);
                }} recover (e) {{
                    stdout << (e.code == "net.unreachable" || e.code == "net.connect_timeout")
                        << "|" << e.retryable << "|" << e.attempts << "|" << muton.http:is_unknown_outcome(e.code);
                }}
                "#
            ))
            .unwrap();
        assert_eq!(out.stdout, "true|true|3|false");

        // 6. https:// rejected cleanly as net.protocol_error
        let out = engine
            .run_source(
                r#"
                import muton.http;
                try {
                    muton.http:get("https://example.com/", 1000);
                } recover (e) {
                    stdout << e.code << "|" << e.retryable;
                }
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "net.protocol_error|false");

        // 7. Cooperative cancellation flag while waiting -> net.cancelled (retryable=false, unknown outcome)
        let cancel_url = spawn_http(|s| {
            std::thread::sleep(std::time::Duration::from_millis(500));
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        });
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let flag_clone = Arc::clone(&cancel_flag);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            flag_clone.store(true, Ordering::Release);
        });
        let err = http_client::send_request("GET", &cancel_url, "", 2000, Some(&cancel_flag))
            .unwrap_err();
        assert_eq!(err.code, "net.cancelled");
        assert!(!err.retryable);
        assert!(http_client::is_unknown_outcome_code(&err.code));

        // 8. gRPC call_remote_message outcome classification via mock MutonPlugin server
        struct MockErrPlugin;
        #[tonic::async_trait]
        impl pb::muton_plugin_server::MutonPlugin for MockErrPlugin {
            async fn call_message(
                &self,
                request: tonic::Request<pb::CallMessageRequest>,
            ) -> Result<tonic::Response<pb::CallMessageResponse>, tonic::Status> {
                match request.into_inner().selector.as_str() {
                    "fail_app" => Ok(tonic::Response::new(pb::CallMessageResponse {
                        ok: false,
                        result: None,
                        error: "business rule rejected".to_string(),
                    })),
                    "timeout" => Err(tonic::Status::deadline_exceeded("downstream timed out")),
                    "cancel" => Err(tonic::Status::cancelled("caller cancelled")),
                    "drop" => Err(tonic::Status::unavailable("transport broken")),
                    _ => Ok(tonic::Response::new(pb::CallMessageResponse {
                        ok: true,
                        result: Some(mesh::value_to_proto(&Value::Int(42))),
                        error: String::new(),
                    })),
                }
            }
        }

        let rt = tokio::runtime::Runtime::new().unwrap();
        let (grpc_addr, grpc_handle) = rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let incoming = tokio_stream::wrappers::TcpListenerStream::new(listener);
            let h = tokio::spawn(async move {
                let _ = tonic::transport::Server::builder()
                    .add_service(pb::muton_plugin_server::MutonPluginServer::new(MockErrPlugin))
                    .serve_with_incoming(incoming)
                    .await;
            });
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            (addr, h)
        });
        let ep = format!("http://{grpc_addr}");

        let call = |sel: &str| {
            mesh::call_remote_message_blocking(
                ep.clone(),
                "eng_test".to_string(),
                "mock".to_string(),
                sel.to_string(),
                vec![],
            )
        };
        assert_eq!(call("ok").unwrap(), Value::Int(42));
        let e_app = call("fail_app").unwrap_err();
        assert_eq!(e_app.code, "remote.error");
        assert!(e_app.retryable);
        let e_to = call("timeout").unwrap_err();
        assert_eq!(e_to.code, "net.timeout");
        assert!(e_to.retryable);
        let e_ca = call("cancel").unwrap_err();
        assert_eq!(e_ca.code, "net.cancelled");
        assert!(!e_ca.retryable);
        let e_dr = call("drop").unwrap_err();
        assert_eq!(e_dr.code, "net.response_lost");
        assert!(e_dr.retryable);

        let e_unreach = mesh::call_remote_message_blocking(
            format!("http://127.0.0.1:{closed_port}"),
            "eng_test".to_string(),
            "mock".to_string(),
            "ok".to_string(),
            vec![],
        )
        .unwrap_err();
        assert_eq!(e_unreach.code, "net.unreachable");
        assert!(e_unreach.retryable);

        grpc_handle.abort();
    }

    #[test]
    fn v031_failed_block_leaves_committed_blocks_in_place_adr025() {
        let engine = Engine::new("local");
        let err = engine
            .run_interactive(
                r#"
                import muton.time;
                a { var x = 0; }
                b { var x = 0; }
                c { var x = 0; }
                { a.x = 1; muton.time:sleep_ms(50); bail 1, "one"; }
                { b.x = 1; }
                { c.x = 1; bail 2, "two"; }
                "#,
            )
            .unwrap_err();
        let EngineError::Blocks(errors) = &err else {
            panic!("expected both failures, got {err}");
        };
        assert_eq!(errors.iter().map(|e| e.user_code).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(err.to_string().lines().count(), 2);
        let out = engine
            .run_interactive(r#"stdout << a.x << b.x << c.x;"#)
            .unwrap();
        assert_eq!(out.stdout, "010");
    }

    #[test]
    fn fs_expansion_and_path_library() {
        let base = std::env::temp_dir().join(format!(
            "muton_fs_path_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let base_str = base.to_string_lossy().into_owned();
        let base_lit = esc(&base_str);

        let engine = Engine::new("local");
        let script = format!(
            r#"
            import muton.fs;
            import muton.path;
            import muton.str;

            var joined = muton.path:join("a", "b.txt");
            var piped = ["a", "b", "c.mtn"] >> muton.path:join_all();
            var par = muton.path:parent(piped);
            var fname = muton.path:file_name(piped);
            var st = muton.path:stem(piped);
            var ext = muton.path:extension(piped);
            var no_ext = muton.path:extension("Makefile");
            var rel_abs = muton.path:is_abs("foo/bar");
            var base_abs = muton.path:is_abs("{base_lit}");
            var norm = muton.path:normalize("a/./b/../c");

            stdout << "joined=" << joined << endl;
            stdout << "piped=" << piped << endl;
            stdout << "par=" << par << endl;
            stdout << "fname=" << fname << endl;
            stdout << "st=" << st << endl;
            stdout << "ext=" << ext << endl;
            stdout << "no_ext=" << no_ext << endl;
            stdout << "rel_abs=" << rel_abs << endl;
            stdout << "base_abs=" << base_abs << endl;
            stdout << "norm=" << norm << endl;

            var sub = muton.path:join("{base_lit}", "nested/sub");
            muton.fs:mkdir_all(sub);
            stdout << "dir_exists=" << muton.fs:exists(sub) << endl;
            stdout << "is_dir=" << muton.fs:is_dir(sub) << endl;
            stdout << "is_file_dir=" << muton.fs:is_file(sub) << endl;

            var f1 = muton.path:join(sub, "b.txt");
            var f2 = muton.path:join(sub, "a.txt");
            var f3 = muton.path:join(sub, "c.txt");
            muton.fs:write_atomic(f1, "v1");
            muton.fs:write_atomic(f1, "v2");
            muton.fs:write(f2, "alpha");
            stdout << "f1_is_file=" << muton.fs:is_file(f1) << endl;
            stdout << "f1_read=" << muton.fs:read(f1) << endl;

            var entries = muton.fs:list_dir(sub);
            stdout << "entries=" << muton.str:join(entries, ",") << endl;

            muton.fs:rename(f2, f3);
            stdout << "f2_exists=" << muton.fs:exists(f2) << endl;
            stdout << "f3_read=" << muton.fs:read(f3) << endl;

            muton.fs:remove(f3);
            stdout << "f3_exists=" << muton.fs:exists(f3) << endl;

            muton.fs:remove_dir_all("{base_lit}");
            stdout << "base_exists=" << muton.fs:exists("{base_lit}") << endl;

            var missing_code = "";
            try {{
                muton.fs:read(f3);
            }} recover (err) {{
                missing_code = err.code;
            }}
            stdout << "missing_code=" << missing_code << endl;

            var arity_code = "";
            try {{
                muton.fs:write_atomic(f1);
            }} recover (err) {{
                arity_code = err.code;
            }}
            stdout << "arity_code=" << arity_code << endl;
            "#
        );

        let out = engine.run_interactive(&script).unwrap();
        let _ = std::fs::remove_dir_all(&base);

        let exp_joined = std::path::Path::new("a").join("b.txt");
        let exp_piped = std::path::Path::new("a").join("b").join("c.mtn");
        let exp_par = exp_piped.parent().unwrap().to_string_lossy().into_owned();
        let exp_norm = std::path::Path::new("a").join("c");

        let lines: std::collections::HashMap<&str, &str> = out
            .stdout
            .lines()
            .filter_map(|l| l.split_once('='))
            .collect();

        assert_eq!(lines["joined"], exp_joined.to_string_lossy());
        assert_eq!(lines["piped"], exp_piped.to_string_lossy());
        assert_eq!(lines["par"], exp_par);
        assert_eq!(lines["fname"], "c.mtn");
        assert_eq!(lines["st"], "c");
        assert_eq!(lines["ext"], "mtn");
        assert_eq!(lines["no_ext"], "");
        assert_eq!(lines["rel_abs"], "false");
        assert_eq!(lines["base_abs"], "true");
        assert_eq!(lines["norm"], exp_norm.to_string_lossy());

        assert_eq!(lines["dir_exists"], "true");
        assert_eq!(lines["is_dir"], "true");
        assert_eq!(lines["is_file_dir"], "false");
        assert_eq!(lines["f1_is_file"], "true");
        assert_eq!(lines["f1_read"], "v2");
        assert_eq!(lines["entries"], "a.txt,b.txt");
        assert_eq!(lines["f2_exists"], "false");
        assert_eq!(lines["f3_read"], "alpha");
        assert_eq!(lines["f3_exists"], "false");
        assert_eq!(lines["base_exists"], "false");
        assert_eq!(lines["missing_code"], "io.not_found");
        assert_eq!(lines["arity_code"], "call.arity_mismatch");
    }

    #[test]
    fn json_array_of_objects_and_empty_objects() {
        let engine = Engine::new("local");
        let std_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../std");
        engine.add_search_path(&std_dir);

        let out = engine
            .run_interactive(
                r#"
                import muton.json;

                // 1. Array of objects round-trip + element load_json (KNOWN_ISSUES #29)
                o { }
                "{\"meta\":{\"n\":2},\"rows\":[{\"age\":30,\"name\":\"a\"},{\"age\":17,\"name\":\"b\"}]}" >> o:load_json;
                stdout << "rows=" << o:to_json << endl;
                r { }
                o.rows[0] >> r:load_json;
                stdout << "r0=" << r.name << " " << r.age << endl;

                // 2. Top-level array of objects (including empty object)
                top { }
                "[{\"k\":\"v\"},{}]" >> top:load_json;
                stdout << "top=" << top:to_json << endl;
                top0 { }
                top[0] >> top0:load_json;
                stdout << "top0=" << top0.k << endl;

                // 3. Nested arrays of objects
                mat { }
                "{\"m\":[[{\"x\":1}],[]]}" >> mat:load_json;
                stdout << "mat=" << mat:to_json << endl;

                // 4. Empty objects: top-level, member, and later field assignment
                empty_root { }
                "{}" >> empty_root:load_json;
                stdout << "empty_root=" << empty_root:to_json << endl;
                empty_root.a = 7;
                stdout << "empty_root_after=" << empty_root:to_json << endl;

                empty_member { }
                "{\"empty\":{},\"n\":1}" >> empty_member:load_json;
                stdout << "empty_member=" << empty_member:to_json << endl;
                empty_member.empty.k = 2;
                stdout << "empty_member_after=" << empty_member:to_json << endl;

                // 5. Array-element object with null, nested object, and escaped chars
                rich { }
                "{\"rows\":[{\"meta\":{\"ok\":true},\"note\":\"a\\\"b\\nc\",\"z\":null}]}" >> rich:load_json;
                stdout << "rich=" << rich:to_json << endl;
                rich0 { }
                rich.rows[0] >> rich0:load_json;
                stdout << "rich0_null=" << muton.json:is_null(rich0.z) << endl;

                // 6. Plain JSON-looking string inside an array stays a JSON string
                strs { }
                "{\"items\":[\"hello\",\"{\\\"not\\\":\\\"obj\\\"}\"]}" >> strs:load_json;
                stdout << "strs=" << strs:to_json << endl;
                "#,
            )
            .unwrap();

        let lines: std::collections::HashMap<&str, &str> = out
            .stdout
            .lines()
            .filter_map(|l| l.split_once('='))
            .collect();

        assert_eq!(
            lines["rows"],
            r#"{"meta":{"n":2},"rows":[{"age":30,"name":"a"},{"age":17,"name":"b"}]}"#
        );
        assert_eq!(lines["r0"], "a 30");
        assert_eq!(lines["top"], r#"[{"k":"v"},{}]"#);
        assert_eq!(lines["top0"], "v");
        assert_eq!(lines["mat"], r#"{"m":[[{"x":1}],[]]}"#);
        assert_eq!(lines["empty_root"], "{}");
        assert_eq!(lines["empty_root_after"], r#"{"a":7}"#);
        assert_eq!(lines["empty_member"], r#"{"empty":{},"n":1}"#);
        assert_eq!(lines["empty_member_after"], r#"{"empty":{"k":2},"n":1}"#);
        assert_eq!(
            lines["rich"],
            r#"{"rows":[{"meta":{"ok":true},"note":"a\"b\nc","z":null}]}"#
        );
        assert_eq!(lines["rich0_null"], "true");
        assert_eq!(
            lines["strs"],
            r#"{"items":["hello","{\"not\":\"obj\"}"]}"#
        );
    }

    #[test]
    fn track2_history_limit_90_percent_warning_and_non_repl_no_history() {
        let engine = Engine::new("local");

        // Non-REPL execution does not accumulate Undo history nodes.
        engine.run_source("var a = 1;\na = 2;\na = 3;").unwrap();
        engine.run_source("var b = 10;\nb = 20;").unwrap();
        assert_eq!(engine.history_len(), 1);
        assert_eq!(engine.active_lock_count(), 0);

        // REPL execution accumulates history, warns once at 90%, trims at 100%, resets on commit.
        engine.run_interactive("var c = 0;").unwrap();
        assert_eq!(engine.history_len(), 2);

        let mut warned_90 = 0;
        let mut warned_trim = 0;
        for step in 1..=110 {
            let out = engine
                .run_interactive(&format!("c = {step};"))
                .unwrap();
            for w in &out.warnings {
                if w.contains("90%") || w.contains("90/100") {
                    warned_90 += 1;
                }
                if w.contains("trimmed") {
                    warned_trim += 1;
                }
            }
        }
        assert_eq!(warned_90, 1, "90% warning must fire once per episode");
        assert_eq!(warned_trim, 1, "trim warning must fire once per cap episode");
        assert_eq!(engine.history_len(), object_graph::DEFAULT_MAX_HISTORY);
        assert_eq!(engine.read("mutonse.local.repl.c"), Some(Value::Int(110)));
        assert_eq!(engine.active_lock_count(), 0);

        // Commit clears history and resets warning state so hitting 90% again warns once.
        engine.commit();
        assert_eq!(engine.history_len(), 1);
        let mut second_warn = 0;
        for step in 111..=205 {
            let out = engine
                .run_interactive(&format!("c = {step};"))
                .unwrap();
            for w in &out.warnings {
                if w.contains("90%") || w.contains("90/100") {
                    second_warn += 1;
                }
            }
        }
        assert_eq!(second_warn, 1);

        // Active transaction savepoint stays intact across history trim.
        engine.commit();
        assert_eq!(engine.begin_transaction(), 1);
        engine.run_interactive("c = 500;").unwrap();
        for step in 501..=610 {
            engine.run_interactive(&format!("c = {step};")).unwrap();
        }
        assert!(engine.rollback_transaction());
        assert_eq!(engine.read("mutonse.local.repl.c"), Some(Value::Int(205)));
        assert_eq!(engine.active_lock_count(), 0);
    }

    #[test]
    fn track2_oneshot_reclaims_file_boundary_and_rejects_dangling_refs() {
        let engine = Engine::new("local");

        // Normal oneshot: file-local state/func reclaimed; public FQON and public shared kept.
        let out = engine
            .run_source_oneshot(
                r#"
                var tmp = 42;
                func helper() { return 1; }
                public app.store {
                    var value = 100;
                }
                public shared cluster_cfg {
                    var mode = "prod";
                }
                stdout << tmp << ":" << helper();
                "#,
            )
            .unwrap();
        assert_eq!(out.stdout, "42:1");
        assert_eq!(engine.read("mutonse.local.script_1.tmp"), None);
        assert!(!engine.funcs.read().unwrap().script_funcs.contains_key("helper"));
        assert_eq!(
            engine.read("mutonse.local.app.store.value"),
            Some(Value::Int(100))
        );
        assert_eq!(
            engine.read("cluster_cfg.mode"),
            Some(Value::str("prod".to_string()))
        );
        assert_eq!(engine.active_lock_count(), 0);

        // Failing oneshot still reclaims temporary file boundary.
        let err = engine
            .run_source_oneshot(
                r#"
                var temp_fail = 7;
                bail 1, "boom";
                "#,
            )
            .unwrap_err();
        assert!(err.to_string().contains("boom"));
        assert_eq!(engine.read("mutonse.local.script_2.temp_fail"), None);
        assert_eq!(engine.active_lock_count(), 0);

        // Surviving boundary func referencing file-local var is rejected before execution.
        let dangle = engine
            .run_source_oneshot(
                r#"
                var secret = 99;
                public app.bad {
                    func leak() { return secret; }
                }
                "#,
            )
            .unwrap_err();
        match dangle {
            EngineError::Runtime(e) => assert_eq!(e.code, "lifetime.dangling_reference"),
            other => panic!("expected dangling reference error, got {other:?}"),
        }
        assert_eq!(engine.read("mutonse.local.app.bad.leak"), None);
        assert_eq!(engine.active_lock_count(), 0);
    }

    #[test]
    fn track2_dispose_boundary_undo_redo_commit_and_no_resurrection() {
        let engine = Arc::new(Engine::new("local"));
        engine
            .run_interactive(
                r#"
                public bank {
                    var balance = 10;
                    const tag = "main";
                    func deposit(n) { balance += n; return balance; }
                }
                "#,
            )
            .unwrap();
        assert_eq!(
            engine.read("mutonse.local.bank.balance"),
            Some(Value::Int(10))
        );

        let (resolved, count) = engine.dispose_boundary("bank").unwrap();
        assert_eq!(resolved, "mutonse.local.bank");
        assert_eq!(count, 2);
        assert_eq!(engine.read("mutonse.local.bank.balance"), None);
        assert!(engine.run_interactive("stdout << bank:deposit(5);").is_err());

        // Delayed remote write must not resurrect the disposed boundary.
        let res = engine.apply_remote_put(
            "peer1",
            "mutonse.local.bank.balance",
            Some(Value::Int(999)),
            0,
            10,
            false,
            0,
        );
        assert!(res.is_err());
        assert_eq!(engine.read("mutonse.local.bank.balance"), None);

        // Undo fully restores values, const attribute, AND func definitions.
        assert!(engine.undo());
        assert_eq!(
            engine.read("mutonse.local.bank.balance"),
            Some(Value::Int(10))
        );
        let out = engine
            .run_interactive("stdout << bank:deposit(5);")
            .unwrap();
        assert_eq!(out.stdout, "15");
        assert!(engine.run_interactive("bank.tag = \"bad\";").is_err());

        // Dispose via admin command `:dispose`, then commit trims history.
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let msg = rt
            .block_on(engine.execute_admin_command(":dispose bank"))
            .unwrap();
        assert!(msg.contains("disposed boundary 'mutonse.local.bank'"), "{msg}");
        assert_eq!(engine.read("mutonse.local.bank.balance"), None);

        // Undo -> Redo toggles disposal cleanly.
        assert!(engine.undo());
        assert_eq!(
            engine.read("mutonse.local.bank.balance"),
            Some(Value::Int(15))
        );
        assert!(engine.redo());
        assert_eq!(engine.read("mutonse.local.bank.balance"), None);
        assert!(engine.run_interactive("stdout << bank:deposit(1);").is_err());

        engine.commit();
        assert_eq!(engine.history_len(), 1);
        assert_eq!(engine.read("mutonse.local.bank.balance"), None);
        assert_eq!(engine.active_lock_count(), 0);
    }

    #[test]
    fn v041_bytes_keep_every_value_in_serialized_data_and_state_files() {
        let all: Vec<u8> = (0..=255).collect();
        let vals = [
            ("a".to_string(), Value::bytes(all.clone())),
            ("b".to_string(), Value::Byte(255)),
            ("c".to_string(), Value::array(vec![Value::bytes(vec![]), Value::Byte(0), Value::Int(1)])),
        ];
        let text = serializer::encode_text(&vals);
        assert_eq!(serializer::decode_text(&text).unwrap(), vals);
        let binary = serializer::encode_binary("x", &vals);
        assert!(binary.starts_with(serializer::BINARY_MAGIC_BYTES));
        assert_eq!(serializer::decode_binary(&binary).unwrap(), vals);
        let hex = serializer::encode_binary_hex("x", &vals);
        assert_eq!(serializer::decode_binary_hex(&hex).unwrap(), vals);
        // Data without bytes stays readable by older versions.
        let plain = serializer::encode_binary("x", &[("n".to_string(), Value::Int(1))]);
        assert!(plain.starts_with(serializer::BINARY_MAGIC));
        for bad in ["x=x:\"0\"", "x=x:\"0g\"", "x=x:\"00", "x=y:256", "x=y:-1"] {
            let text = format!("{}\n{bad}\n", serializer::TEXT_HEADER);
            assert!(serializer::decode_text(&text).is_err(), "{bad}");
        }

        let path = std::env::temp_dir().join(format!("muton-bytes-{}.bin", Engine::generate_id()));
        let engine = Engine::spawn();
        engine
            .run_source("warding box { public var data:byte[] = [0, 127, 255]:byte[]; public var one:byte = 9:byte; }")
            .unwrap();
        engine.save_state(&path).unwrap();
        let again = Engine::spawn();
        again.load_state(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let find = |leaf: &str| {
            again
                .public_snapshot("")
                .into_iter()
                .find(|(p, _)| p.ends_with(leaf))
                .map(|(_, v)| v)
        };
        assert_eq!(find("box.data"), Some(Value::bytes(vec![0, 127, 255])));
        assert_eq!(find("box.one"), Some(Value::Byte(9)));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v041_bytes_cross_the_mesh_and_are_withheld_from_older_versions() {
        let a = Arc::new(Engine::spawn());
        let b = Arc::new(Engine::spawn());
        a.run_source(
            r#"
            public shared.space {
                public var data = [1, 255]:byte[];
                public var count = 1;
                public func last(x) { return x[x:len - 1]; }
            }
            "#,
        )
        .unwrap();
        let (addr, _srv) = a.serve_grpc("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let endpoint = format!("http://{addr}");
        b.connect_peer(&endpoint).await.unwrap();
        let mounted = format!("mutonse.{}.shared.space.data", a.id);
        assert_eq!(b.read(&mounted), Some(Value::bytes(vec![1, 255])));

        // Writing to the mounted object reaches the owner.
        let b2 = Arc::clone(&b);
        let src = format!("{{ {mounted} = [0, 7]:byte[]; }}");
        tokio::task::spawn_blocking(move || b2.run_source(&src).unwrap()).await.unwrap();
        for _ in 0..100 {
            if a.read(&mounted) == Some(Value::bytes(vec![0, 7])) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(a.read(&mounted), Some(Value::bytes(vec![0, 7])));

        let called = mesh::call_remote_message(
            endpoint.clone(),
            b.id.clone(),
            "shared.space".to_string(),
            "last".to_string(),
            vec![Value::bytes(vec![3, 4])],
        )
        .await
        .unwrap();
        assert_eq!(called, Value::Byte(4));

        // Versions before 0.4.1 do not send the metadata that says they read bytes.
        let mut old = pb::mutonse_mesh_client::MutonseMeshClient::connect(endpoint).await.unwrap();
        let snap = old
            .get_public_objects(pb::GetPublicRequest { namespace_prefix: String::new() })
            .await
            .unwrap()
            .into_inner();
        let paths: Vec<&str> = snap.entries.iter().map(|e| e.path.as_str()).collect();
        assert!(paths.iter().any(|p| p.ends_with("space.count")), "{paths:?}");
        assert!(!paths.iter().any(|p| p.ends_with("space.data")), "{paths:?}");
        let answer = old
            .call_message(pb::CallMessageRequest {
                sender_engine_id: "old".to_string(),
                target_path: "shared.space".to_string(),
                selector: "last".to_string(),
                args: vec![mesh::value_to_proto(&Value::bytes(vec![3, 4]))],
            })
            .await
            .unwrap()
            .into_inner();
        assert!(!answer.ok);
        assert!(answer.error.contains("v0.4.1"), "{}", answer.error);
        // A kind of value from a later version is an error, not an empty value.
        assert!(mesh::proto_to_value(&pb::ValueProto { kind: None }).is_err());
    }
}
