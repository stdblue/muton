use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

use muton_lang::ast::*;
use muton_lang::ir::{IrBlock, IrProgram};
use muton_lang::uml::{generate_uml, UmlFormat, UmlKind};

use crate::native::NativeRegistry;
use crate::stdio::StdioContext;
use crate::value::Value;
use crate::wasm_plugin::WasmPlugin;

/// Prevalidated script include entry prepared before execution (ADR-015 section 5, #27).
#[derive(Debug, Clone)]
pub struct PrevalidatedInclude {
    pub canonical_path: String,
    pub base_dir: Option<std::path::PathBuf>,
    pub program: Program,
    pub warding: Option<SpaceKind>,
}

/// Registry of defined `func` functors, `contract` constraints, Rust natives, Wasm & gRPC plugins.
#[derive(Debug, Clone, Default)]
pub struct FuncRegistry {
    /// L1: `(module_path, func_name) -> FuncDecl` (object/module-scoped)
    pub module_funcs: HashMap<(String, String), FuncDecl>,
    /// Defining file boundary for L1 module-scoped funcs: `(module_path, func_name) -> "mutonse.<eng>.<sid>"` (Issue #24)
    pub module_func_origins: HashMap<(String, String), String>,
    /// L3: `func_name -> FuncDecl` (defined in current script/REPL boundary)
    pub script_funcs: HashMap<String, FuncDecl>,
    /// Defining file boundary for L3 script-level funcs: `func_name -> "mutonse.<eng>.<sid>"` (Issue #24)
    pub script_func_origins: HashMap<String, String>,
    /// L4: `func_name -> (origin_module_path -> FuncDecl)` (imported libraries; sibling collisions fail fast)
    pub imported_funcs: HashMap<String, BTreeMap<String, FuncDecl>>,
    /// Declared symbols per file boundary for shared-boundary collision detection (Issue #23):
    /// `boundary_ns -> (symbol_name -> Option<canonical_file_path>)`
    pub script_symbols: HashMap<String, HashMap<String, Option<String>>>,
    /// Persistent script includes already expanded: `target_full_ns -> canonical_file_path` (ADR-015 5.4, #27)
    pub loaded_includes: HashMap<String, String>,
    /// Prevalidated script include ASTs keyed by canonical path (#27)
    pub prevalidated_includes: HashMap<String, PrevalidatedInclude>,
    /// Base directory of the currently executing script (for resolving relative include paths)
    pub active_base_dir: Option<std::path::PathBuf>,
    /// `public` / `protected` boundary roots directly under `mutonse.<engine_id>.`
    pub engine_roots: BTreeSet<String>,
    /// `public shared` boundary roots directly under the cluster root
    pub shared_roots: BTreeSet<String>,
    /// `contract_name -> ContractDecl`
    pub contracts: HashMap<String, ContractDecl>,
    /// L1 (native namespaces): Built-in Rust native functions (`muton.fs`, `muton.json`, etc.)
    pub natives: NativeRegistry,
    /// L1 (Wasm namespaces): Sandboxed Wasm plugins (`wasmi`): `namespace -> WasmPlugin`
    pub wasm_plugins: HashMap<String, WasmPlugin>,
    /// L1 (gRPC namespaces): Mounted gRPC plugins & peers: `namespace -> gRPC endpoint URL`
    pub grpc_plugins: HashMap<String, String>,
    /// Most recently executed IR program on this engine (excluding pure `:ir`/`:uml` queries).
    pub last_ir: Option<IrProgram>,
    /// Latest IR program recorded per boundary path (module full name or script namespace).
    pub boundary_irs: BTreeMap<String, IrProgram>,
    /// Fields protected by contracts attached to object declarations (ADR-016):
    /// `full_field_path -> optional required type name` (cannot be `:delete`d; writes checked against type).
    pub contract_protected_fields: BTreeMap<String, Option<String>>,
}

impl FuncRegistry {
    /// Record an executed `IrProgram` for `:ir` and `:uml` boundary introspection.
    pub fn record_ir(&mut self, ir: IrProgram) {
        if is_introspection_only_ir(&ir) {
            return;
        }
        let script_ns = format!("mutonse.{}.{}", ir.engine_id, ir.script_id);
        self.boundary_irs.insert(script_ns, ir.clone());
        for m in &ir.modules {
            self.boundary_irs.insert(m.full_name(), ir.clone());
        }
        for b in &ir.blocks {
            for path in b
                .inputs
                .iter()
                .chain(b.outputs.iter())
                .chain(b.init_vars.iter().map(|v| &v.path))
            {
                if let Some((parent, _)) = path.rsplit_once('.') {
                    if !parent.is_empty() {
                        self.boundary_irs.insert(parent.to_string(), ir.clone());
                    }
                }
            }
        }
        self.last_ir = Some(ir);
    }

    /// Resolve the IR program associated with a boundary (or the whole engine).
    pub fn ir_for_boundary(&self, target: &str, engine_id: &str) -> Option<IrProgram> {
        if is_engine_target(target, engine_id) {
            return self.last_ir.clone();
        }
        if let Some(ir) = self.boundary_irs.get(target) {
            return Some(ir.clone());
        }
        // Fallback: check if any recorded boundary starts with `target.`
        let target_dot = format!("{target}.");
        for (k, ir) in &self.boundary_irs {
            if k.starts_with(&target_dot) {
                return Some(ir.clone());
            }
        }
        None
    }
    /// Register a standalone `func` under its owning boundary (`script_id`).
    pub fn register_standalone(&mut self, origin: &str, func: FuncDecl) {
        if origin == "repl" || origin.starts_with("script_") {
            self.script_funcs.insert(func.name.clone(), func);
        } else {
            self.imported_funcs
                .entry(func.name.clone())
                .or_default()
                .insert(origin.to_string(), func);
        }
    }

    /// Register a standalone `func` with its defining file boundary path for static free-var resolution (Issue #24).
    pub fn register_standalone_with_origin(
        &mut self,
        engine_id: &str,
        script_id: &str,
        func: FuncDecl,
    ) {
        let origin_ns = format!("mutonse.{engine_id}.{script_id}");
        self.script_func_origins
            .insert(func.name.clone(), origin_ns);
        self.register_standalone(script_id, func);
    }

    pub fn has_any_global(&self, name: &str) -> bool {
        self.script_funcs.contains_key(name)
            || self
                .imported_funcs
                .get(name)
                .is_some_and(|m| !m.is_empty())
    }

    /// Resolve an unqualified standalone `func` following L3 (Script) > L4 (Imported).
    /// Fails fast with `AmbiguousMessage` if multiple sibling imported modules define `name`.
    pub fn resolve_global(&self, name: &str, target_hint: &str) -> Result<Option<FuncDecl>, String> {
        if let Some(f) = self.script_funcs.get(name) {
            return Ok(Some(f.clone()));
        }
        if let Some(origins) = self.imported_funcs.get(name) {
            match origins.len() {
                0 => Ok(None),
                1 => Ok(origins.values().next().cloned()),
                _ => {
                    let choices: Vec<String> = origins
                        .keys()
                        .map(|m| format!("{target_hint}:{m}.{name}"))
                        .collect();
                    Err(format!(
                        "AmbiguousMessage: ':{name}' is defined in multiple imported libraries ({}); specify explicitly (e.g. {})",
                        origins.keys().cloned().collect::<Vec<_>>().join(", "),
                        choices.join(" or ")
                    ))
                }
            }
        } else {
            Ok(None)
        }
    }

    /// Look up an explicitly qualified `func` (`qualifier.selector`).
    pub fn find_qualified(&self, qualifier: &str, selector: &str) -> Option<FuncDecl> {
        if let Some(f) = self
            .module_funcs
            .get(&(qualifier.to_string(), selector.to_string()))
        {
            return Some(f.clone());
        }
        if qualifier == "script" || qualifier == "repl" {
            if let Some(f) = self.script_funcs.get(selector) {
                return Some(f.clone());
            }
        }
        self.imported_funcs
            .get(selector)
            .and_then(|m| m.get(qualifier))
            .cloned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeError {
    pub code: String,
    pub user_code: i64,
    pub message: String,
    pub retryable: bool,
    pub boundary: String,
    pub hint: String,
}

impl RuntimeError {
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = hint.into();
        self
    }

    pub fn new(msg: impl Into<String>) -> Self {
        Self {
            code: "runtime.error".to_string(),
            user_code: -1,
            message: msg.into(),
            retryable: false,
            boundary: String::new(),
            hint: String::new(),
        }
    }

    pub fn with_code(code: impl Into<String>, msg: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            user_code: -1,
            message: msg.into(),
            retryable: false,
            boundary: String::new(),
            hint: String::new(),
        }
    }

    pub fn bailed(user_code: i64, msg: impl Into<String>) -> Self {
        Self {
            code: "user.bailed".to_string(),
            user_code,
            message: msg.into(),
            retryable: false,
            boundary: String::new(),
            hint: String::new(),
        }
    }

    pub fn retryable(code: impl Into<String>, msg: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            user_code: -1,
            message: msg.into(),
            retryable: true,
            boundary: String::new(),
            hint: String::new(),
        }
    }
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RuntimeError: {}", self.message)
    }
}

impl std::error::Error for RuntimeError {}

#[derive(Debug, Clone)]
pub struct BlockExecResult {
    pub changes: BTreeMap<String, Value>,
    pub deleted: BTreeSet<String>,
    pub frozen_paths: BTreeSet<String>,
    pub frozen_changed: bool,
    pub new_consts: BTreeSet<String>,
    pub new_module_funcs: HashMap<(String, String), FuncDecl>,
    pub new_module_func_origins: HashMap<(String, String), String>,
    pub new_loaded_includes: HashMap<String, String>,
    pub stdout: String,
    pub stderr: String,
    pub last_expr_value: Option<Value>,
}

enum ControlFlow {
    Normal,
    Break,
    Continue,
    Eof,
    #[allow(dead_code)]
    Return(Value),
}

/// Build the static short-name map for a file boundary `origin_ns` (`mutonse.<engine_id>.<script_id>`):
/// 2. File boundary: direct children (vars & boundaries) of `origin_ns`.
/// 3. Local boundary: REPL vars (`mutonse.<engine_id>.repl.<var>`) and `public`/`protected` engine roots.
/// Other scripts' private file boundaries are intentionally NOT searched (Issue #23 Option 2).
fn build_static_name_map(
    memory: &BTreeMap<String, Value>,
    engine_id: &str,
    origin_ns: &str,
    engine_roots: &BTreeSet<String>,
) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let engine_prefix = format!("mutonse.{engine_id}.");
    let repl_prefix = format!("{engine_prefix}repl.");
    let origin_dot = format!("{origin_ns}.");

    // Step 3 (lowest priority): engine-level public/protected roots
    for root in engine_roots {
        map.entry(root.clone())
            .or_insert_with(|| format!("{engine_prefix}{root}"));
    }

    // Step 3: REPL variables (`mutonse.<engine_id>.repl.<var>`)
    for path in memory.keys() {
        if let Some(rest) = path.strip_prefix(&repl_prefix) {
            if let Some((first, _)) = rest.split_once('.') {
                map.entry(first.to_string())
                    .or_insert_with(|| format!("{repl_prefix}{first}"));
            } else if !rest.is_empty() {
                map.entry(rest.to_string())
                    .or_insert_with(|| path.clone());
            }
        }
    }

    // Step 2 (higher priority): direct children of the defining file boundary
    for path in memory.keys() {
        if let Some(rest) = path.strip_prefix(&origin_dot) {
            if let Some((first, _)) = rest.split_once('.') {
                map.insert(first.to_string(), format!("{origin_dot}{first}"));
            } else if !rest.is_empty() {
                map.insert(rest.to_string(), path.clone());
            }
        }
    }

    map
}

/// Directly invoke a message (`target_path:selector(args...)`) on this engine (used by gRPC `CallMessage`).
pub fn execute_direct_message(
    target_path: &str,
    selector: &str,
    args: &[Value],
    working_copy: BTreeMap<String, Value>,
    engine_id: &str,
    funcs: &FuncRegistry,
    stdio: &StdioContext,
) -> Result<(Value, BTreeMap<String, Value>), RuntimeError> {
    let origin_ns = funcs
        .module_func_origins
        .get(&(target_path.to_string(), selector.to_string()))
        .cloned()
        .unwrap_or_else(|| format!("mutonse.{engine_id}.repl"));
    let external_name_map =
        build_static_name_map(&working_copy, engine_id, &origin_ns, &funcs.engine_roots);
    let mut ctx = ExecContext {
        memory: working_copy,
        name_map: HashMap::new(),
        external_name_map,
        in_func: false,
        in_nested_block: false,
        origin_boundary: Some(origin_ns),
        include_base_dir: funcs.active_base_dir.clone(),
        local_module_funcs: HashMap::new(),
        local_module_func_origins: HashMap::new(),
        local_loaded_includes: HashMap::new(),
        target_alias: None,
        module_scope: None,
        funcs,
        stdio,
        engine_id: engine_id.to_string(),
        engine_prefix: Some(format!("mutonse.{engine_id}")),
        stdout: String::new(),
        stderr: String::new(),
        last_expr_value: None,
        mutated_paths: BTreeSet::new(),
        deleted_paths: BTreeSet::new(),
        const_paths: BTreeSet::new(),
        pending_consts: BTreeSet::new(),
        type_constraints: HashMap::new(),
        frozen_paths: BTreeSet::new(),
        frozen_changed: false,
        eof_hit: false,
    };
    let val = ctx.dispatch_message(target_path, None, selector, args)?;
    let mut changes = BTreeMap::new();
    for p in ctx.mutated_paths {
        if let Some(v) = ctx.memory.get(&p) {
            changes.insert(p, v.clone());
        }
    }
    Ok((val, changes))
}

pub fn execute_block(
    block: &IrBlock,
    mut working_copy: BTreeMap<String, Value>,
    const_paths: BTreeSet<String>,
    frozen_paths: BTreeSet<String>,
    engine_id: &str,
    funcs: &FuncRegistry,
    stdio: &StdioContext,
) -> Result<BlockExecResult, RuntimeError> {
    let mut external_name_map: HashMap<String, String> = HashMap::new();
    let mut name_map: HashMap<String, String> = HashMap::new();
    let mut pending_consts: BTreeSet<String> = BTreeSet::new();

    // Populate Step 3 (REPL vars + public/protected roots) and Step 2 (this file boundary)
    let engine_prefix = format!("mutonse.{engine_id}.");
    let repl_prefix = format!("{engine_prefix}repl.");
    let origin_ns = block
        .inputs
        .iter()
        .chain(block.outputs.iter())
        .chain(block.init_vars.iter().map(|v| &v.path))
        .find_map(|p| {
            let after = p.strip_prefix(&engine_prefix)?;
            let (seg, _) = after.split_once('.')?;
            if funcs.engine_roots.contains(seg) {
                None
            } else {
                Some(format!("{engine_prefix}{seg}"))
            }
        });

    for root in &funcs.engine_roots {
        let full = format!("{engine_prefix}{root}");
        name_map.entry(root.clone()).or_insert_with(|| full.clone());
        external_name_map.entry(root.clone()).or_insert(full);
    }
    for path in working_copy.keys() {
        if let Some(rest) = path.strip_prefix(&repl_prefix) {
            if let Some((first, _)) = rest.split_once('.') {
                let full = format!("{repl_prefix}{first}");
                name_map
                    .entry(first.to_string())
                    .or_insert_with(|| full.clone());
                external_name_map.entry(first.to_string()).or_insert(full);
            } else if !rest.is_empty() {
                name_map
                    .entry(rest.to_string())
                    .or_insert_with(|| path.clone());
                external_name_map
                    .entry(rest.to_string())
                    .or_insert_with(|| path.clone());
            }
        }
    }

    // Map direct children of this script's own [in] / [out] external paths (Step 2).
    // Do NOT overwrite an existing Step 3 (REPL / public / protected) binding when the
    // script-local placeholder path does not exist in `working_copy` (Issue #23).
    for path in block.inputs.iter().chain(block.outputs.iter()) {
        if let Some(orig) = &origin_ns {
            let orig_dot = format!("{orig}.");
            if let Some(rest) = path.strip_prefix(&orig_dot) {
                let (short, full) = if let Some((first, _)) = rest.split_once('.') {
                    (first.to_string(), format!("{orig_dot}{first}"))
                } else if !rest.is_empty() {
                    (rest.to_string(), path.clone())
                } else {
                    continue;
                };
                let full_dot = format!("{full}.");
                let exists_in_mem = working_copy
                    .keys()
                    .any(|k| k == &full || k.starts_with(&full_dot));
                if exists_in_mem || !name_map.contains_key(&short) {
                    name_map.insert(short.clone(), full.clone());
                    external_name_map.insert(short, full);
                }
                continue;
            }
        }
        if let Some((_, short)) = path.rsplit_once('.') {
            name_map
                .entry(short.to_string())
                .or_insert_with(|| path.clone());
        } else {
            name_map.entry(path.clone()).or_insert_with(|| path.clone());
        }
    }

    // Local `init_vars` override external short names
    let mut type_constraints: HashMap<String, String> = HashMap::new();
    for var in &block.init_vars {
        name_map.insert(var.name.clone(), var.path.clone());
        working_copy.entry(var.path.clone()).or_insert(Value::Void);
        if var.is_const {
            pending_consts.insert(var.path.clone());
        }
        if let Some(ty) = &var.explicit_type {
            type_constraints.insert(var.path.clone(), ty.clone());
        }
    }

    let mut ctx = ExecContext {
        memory: working_copy,
        name_map,
        external_name_map,
        in_func: false,
        in_nested_block: false,
        origin_boundary: origin_ns,
        include_base_dir: funcs.active_base_dir.clone(),
        local_module_funcs: HashMap::new(),
        local_module_func_origins: HashMap::new(),
        local_loaded_includes: HashMap::new(),
        target_alias: None,
        module_scope: None,
        funcs,
        stdio,
        engine_id: engine_id.to_string(),
        engine_prefix: Some(format!("mutonse.{engine_id}")),
        stdout: String::new(),
        stderr: String::new(),
        last_expr_value: None,
        mutated_paths: BTreeSet::new(),
        deleted_paths: BTreeSet::new(),
        const_paths,
        pending_consts,
        type_constraints,
        frozen_paths,
        frozen_changed: false,
        eof_hit: false,
    };

    if block.is_loop {
        // ADR-014: Execute `define` one-time boundary initializations before entering the loop.
        for stmt in &block.define_stmts {
            ctx.exec_stmt(stmt)?;
        }

        let loop_body = &block.body;
        const MAX_ITERS: usize = 1_000_000;
        let mut iters = 0;

        loop {
            // ADR-014: Single cooperative safepoint at the loop header (immediately after `define`,
            // before each iteration body). Initial entry, back-edges, and all `continue` paths
            // pass through this point.
            std::thread::yield_now();
            iters += 1;
            if iters > MAX_ITERS {
                return Err(RuntimeError::with_code(
                    "runtime.loop_limit",
                    format!(
                        "loop '{}' exceeded maximum iteration limit ({MAX_ITERS})",
                        block.label
                    ),
                ));
            }

            let mut should_break = false;
            for stmt in loop_body {
                match ctx.exec_stmt(stmt)? {
                    ControlFlow::Normal => {}
                    ControlFlow::Continue => break,
                    ControlFlow::Break | ControlFlow::Eof | ControlFlow::Return(_) => {
                        should_break = true;
                        break;
                    }
                }
            }
            if should_break {
                break;
            }
        }
    } else {
        for stmt in &block.body {
            match ctx.exec_stmt(stmt)? {
                ControlFlow::Normal => {}
                ControlFlow::Break | ControlFlow::Continue | ControlFlow::Eof | ControlFlow::Return(_) => break,
            }
        }
    }

    // Collect `[out]` paths AND any paths mutated inside invoked `func` bodies
    let mut changes = BTreeMap::new();
    for out_path in block.outputs.iter().chain(ctx.mutated_paths.iter()) {
        if let Some(val) = ctx.memory.get(out_path) {
            changes.insert(out_path.clone(), val.clone());
        }
    }

    // Promote any remaining pending consts (e.g. declared without initializer)
    let mut new_consts = ctx.const_paths.clone();
    for p in ctx.pending_consts {
        new_consts.insert(p);
    }

    Ok(BlockExecResult {
        changes,
        deleted: ctx.deleted_paths,
        frozen_paths: ctx.frozen_paths,
        frozen_changed: ctx.frozen_changed,
        new_consts,
        new_module_funcs: ctx.local_module_funcs,
        new_module_func_origins: ctx.local_module_func_origins,
        new_loaded_includes: ctx.local_loaded_includes,
        stdout: ctx.stdout,
        stderr: ctx.stderr,
        last_expr_value: ctx.last_expr_value,
    })
}

struct ExecContext<'f> {
    memory: BTreeMap<String, Value>,
    name_map: HashMap<String, String>,
    /// Script-scope / external short-name mappings inherited by `func` invocations (Issue #28)
    external_name_map: HashMap<String, String>,
    /// True while executing inside a `func` frame so `var` declarations always bind function-locally
    in_func: bool,
    /// True while executing inside a nested control block (`if`/`loop`/`switch`/`block`) for include lifetime (#27)
    in_nested_block: bool,
    /// Defining file boundary path (`mutonse.<eng>.<sid>`) for resolving top-level includes (#27)
    origin_boundary: Option<String>,
    /// Current file base directory for resolving relative include paths (#27)
    include_base_dir: Option<std::path::PathBuf>,
    /// Dynamically registered L1 module funcs produced by `Stmt::Include` in this block (rolled back on error)
    local_module_funcs: HashMap<(String, String), FuncDecl>,
    /// Defining boundary origins for `local_module_funcs`
    local_module_func_origins: HashMap<(String, String), String>,
    /// Persistent includes loaded inside this block (rolled back on error)
    local_loaded_includes: HashMap<String, String>,
    /// Generic `<T>` target binding inside a standalone `func Name<T>` (e.g. `("T", "SampleB")`)
    target_alias: Option<(String, String)>,
    /// Module scope inside a module-scoped `func` (e.g. `Some("SampleA")`)
    module_scope: Option<String>,
    funcs: &'f FuncRegistry,
    stdio: &'f StdioContext,
    engine_id: String,
    engine_prefix: Option<String>,
    stdout: String,
    stderr: String,
    last_expr_value: Option<Value>,
    mutated_paths: BTreeSet<String>,
    deleted_paths: BTreeSet<String>,
    const_paths: BTreeSet<String>,
    pending_consts: BTreeSet<String>,
    type_constraints: HashMap<String, String>,
    frozen_paths: BTreeSet<String>,
    frozen_changed: bool,
    eof_hit: bool,
}

impl<'f> ExecContext<'f> {
    /// Find same-named variables or boundaries in sibling file boundaries to emit helpful `err.hint` suggestions.
    fn suggest_sibling_paths(&self, short_name: &str) -> Vec<String> {
        let engine_prefix = format!("mutonse.{}.", self.engine_id);
        let mut found = BTreeSet::new();
        for k in self.memory.keys() {
            if let Some(after_engine) = k.strip_prefix(&engine_prefix) {
                if let Some((_, rest)) = after_engine.split_once('.') {
                    let first = rest.split('.').next().unwrap_or("");
                    if first == short_name {
                        let ns = after_engine.split('.').next().unwrap_or("");
                        found.insert(format!("{engine_prefix}{ns}.{short_name}"));
                    }
                }
            }
        }
        found.into_iter().collect()
    }

    fn undefined_var_error(&self, name: &str, path: &str) -> RuntimeError {
        let candidates = self.suggest_sibling_paths(name);
        let err =
            RuntimeError::with_code("name.undefined", format!("undefined variable '{name}' ({path})"));
        if candidates.len() == 1 {
            err.with_hint(format!("did you mean '{}'?", candidates[0]))
        } else if candidates.len() > 1 {
            err.with_hint(format!(
                "found in other namespace(s): {} — specify a fully qualified name",
                candidates.join(", ")
            ))
        } else {
            err
        }
    }

    fn check_writable(&self, path: &str) -> Result<(), RuntimeError> {
        if crate::object_graph::path_or_ancestor_in(&self.const_paths, path) {
            return Err(RuntimeError::with_code(
                "access.readonly",
                format!("cannot modify const object '{path}'"),
            ));
        }
        if crate::object_graph::path_or_ancestor_in(&self.frozen_paths, path) {
            return Err(RuntimeError::with_code(
                "access.readonly",
                format!("cannot modify frozen object '{path}'"),
            ));
        }
        Ok(())
    }
    fn resolve_path(&self, expr: &Expr) -> Result<String, RuntimeError> {
        match &expr.kind {
            ExprKind::Ident(name) => {
                if let Some((alias, bound_target)) = &self.target_alias {
                    if name == alias {
                        return Ok(bound_target.clone());
                    }
                }
                if let Some(mapped) = self.name_map.get(name) {
                    if mapped.starts_with("__arg.") {
                        return Ok(mapped.clone());
                    }
                }
                if let Some(mod_ns) = &self.module_scope {
                    let candidate = format!("{mod_ns}.{name}");
                    if self.memory.contains_key(&candidate) {
                        return Ok(candidate);
                    }
                }
                if let Some(mapped) = self.name_map.get(name) {
                    return Ok(mapped.clone());
                }
                Ok(name.clone())
            }
            ExprKind::Member { .. } => {
                let parts = extract_member_chain(expr)
                    .ok_or_else(|| {
                        RuntimeError::with_code("name.undefined", "invalid member access target")
                    })?;
                let raw = parts.join(".");
                if let Some((alias, bound_target)) = &self.target_alias {
                    let alias_dot = format!("{alias}.");
                    if let Some(rest) = raw.strip_prefix(&alias_dot) {
                        return Ok(format!("{bound_target}.{rest}"));
                    }
                }
                if let Some(rest) = raw.strip_prefix("this.") {
                    if let Some(prefix) = &self.engine_prefix {
                        return Ok(format!("{prefix}.{rest}"));
                    }
                }
                if let Some(first) = parts.first() {
                    if let Some(mapped) = self.name_map.get(first) {
                        if parts.len() > 1 {
                            return Ok(format!("{mapped}.{}", parts[1..].join(".")));
                        }
                        return Ok(mapped.clone());
                    }
                }
                Ok(raw)
            }
            _ => Err(RuntimeError::with_code(
                "access.readonly",
                "expression is not assignable",
            )),
        }
    }

    /// Execute `warding` / `unwarded <name> "<path>";` (ADR-015 section 5, #27).
    fn exec_include(
        &mut self,
        kind: SpaceKind,
        name: &[String],
        raw_path: &str,
    ) -> Result<(), RuntimeError> {
        let base = self.include_base_dir.clone();
        let resolved_path = match &base {
            Some(dir) => dir.join(raw_path),
            None => std::path::PathBuf::from(raw_path),
        };
        let canonical = std::fs::canonicalize(&resolved_path).map_err(|e| {
            RuntimeError::with_code(
                "io.not_found",
                format!(
                    "script include file '{}' not found ({}): {e}",
                    raw_path,
                    resolved_path.display()
                ),
            )
        })?;
        let canonical_str = canonical.to_string_lossy().to_string();

        let is_short = name.len() == 1;
        let is_auto_var = is_short && (self.in_func || self.in_nested_block);

        let target_full_ns = if is_auto_var {
            format!("__arg.{}", name[0])
        } else if is_short {
            let origin = self
                .origin_boundary
                .clone()
                .unwrap_or_else(|| format!("mutonse.{}.repl", self.engine_id));
            format!("{origin}.{}", name[0])
        } else {
            // Explicit parent boundary must already exist (ADR-015 5.6-7)
            let parent_parts = &name[..name.len() - 1];
            let child = name.last().unwrap();
            let parent_raw = parent_parts.join(".");
            let parent_full = if let Some(first) = parent_parts.first() {
                if let Some(mapped) = self.name_map.get(first) {
                    if parent_parts.len() == 1 {
                        mapped.clone()
                    } else {
                        format!("{mapped}.{}", parent_parts[1..].join("."))
                    }
                } else if parent_parts.first().is_some_and(|s| s == "mutonse") {
                    parent_raw.clone()
                } else {
                    parent_raw.clone()
                }
            } else {
                parent_raw.clone()
            };
            let parent_dot = format!("{parent_full}.");
            let parent_exists = self
                .memory
                .keys()
                .any(|k| k == &parent_full || k.starts_with(&parent_dot))
                || self
                    .funcs
                    .module_funcs
                    .keys()
                    .any(|(m, _)| m == &parent_full)
                || self
                    .local_module_funcs
                    .keys()
                    .any(|(m, _)| m == &parent_full);
            if !parent_exists {
                return Err(RuntimeError::with_code(
                    "name.undefined",
                    format!(
                        "parent boundary '{parent_raw}' ({parent_full}) does not exist for script include '{}'",
                        name.join(".")
                    ),
                ));
            }
            format!("{parent_full}.{child}")
        };

        // Persistent includes skip re-execution for identical (target_ns, canonical_path)
        // and fail fast on different path (ADR-015 5.4 / 5.6-6).
        if !is_auto_var {
            let prev = self
                .local_loaded_includes
                .get(&target_full_ns)
                .or_else(|| self.funcs.loaded_includes.get(&target_full_ns));
            if let Some(prev_path) = prev {
                if prev_path == &canonical_str {
                    return Ok(());
                }
                return Err(RuntimeError::with_code(
                    "name.collision",
                    format!(
                        "name collision: '{target_full_ns}' is already bound to include '{prev_path}', cannot rebind to '{canonical_str}'"
                    ),
                ));
            }
        }

        let (prog, child_base_dir) = if let Some(pre) =
            self.funcs.prevalidated_includes.get(&canonical_str)
        {
            (pre.program.clone(), pre.base_dir.clone())
        } else {
            let bytes = std::fs::read(&canonical).map_err(|e| {
                RuntimeError::with_code(
                    "io.not_found",
                    format!("failed to read include '{}': {e}", canonical.display()),
                )
            })?;
            let (_, source) = muton_lang::header::parse_header_bytes(&bytes)
                .map_err(|e| RuntimeError::new(format!("{}: {e}", canonical.display())))?;
            let parsed = muton_lang::parse(&source)
                .map_err(|e| RuntimeError::new(format!("{}: {e}", canonical.display())))?;
            (parsed, canonical.parent().map(std::path::Path::to_path_buf))
        };

        // Build child script_id relative to `mutonse.<engine_id>.` so private items land under `target_full_ns`
        let engine_prefix = format!("mutonse.{}.", self.engine_id);
        let target_sid = if is_auto_var {
            target_full_ns.clone()
        } else if let Some(rest) = target_full_ns.strip_prefix(&engine_prefix) {
            rest.to_string()
        } else {
            target_full_ns.clone()
        };
        let sub_ir =
            muton_lang::ir::lower_to_ir_with_warding(&prog, &self.engine_id, &target_sid, Some(kind));

        // Rewrite `mutonse.<eng>.<__arg.foo>` -> `__arg.foo` for auto-var includes
        let synthetic_prefix = format!("mutonse.{}.{target_sid}", self.engine_id);
        let rewrite_path = |p: &str| -> String {
            if is_auto_var {
                if p == synthetic_prefix {
                    return target_full_ns.clone();
                }
                if let Some(rest) = p.strip_prefix(&format!("{synthetic_prefix}.")) {
                    return format!("{target_full_ns}.{rest}");
                }
            }
            p.to_string()
        };

        // Initialize child context inheriting current memory
        let mut child_memory = self.memory.clone();
        let mut child_name_map = HashMap::new();
        let mut child_module_funcs = self.local_module_funcs.clone();
        let mut child_module_func_origins = self.local_module_func_origins.clone();
        let mut child_const_paths = self.const_paths.clone();

        for m in &sub_ir.modules {
            let m_ns = rewrite_path(&m.full_name());
            if m.is_const {
                child_const_paths.insert(m_ns.clone());
            }
            for f in &m.funcs {
                child_module_funcs.insert((m_ns.clone(), f.name.clone()), f.clone());
                child_module_func_origins.insert((m_ns.clone(), f.name.clone()), target_full_ns.clone());
            }
            for v in &m.vars {
                let vp = rewrite_path(&v.path);
                let init_val = match &v.init_literal {
                    Some(Literal::Int(i)) => Value::Int(*i),
                    Some(Literal::Float(f)) => Value::Float(*f),
                    Some(Literal::String(s)) => Value::String(s.clone()),
                    Some(Literal::Bool(b)) => Value::Bool(*b),
                    None => Value::Void,
                };
                child_memory.entry(vp.clone()).or_insert(init_val);
                if v.is_const {
                    child_const_paths.insert(vp);
                }
            }
            if let Some(last) = m.path.last() {
                child_name_map.insert(last.clone(), m_ns);
            }
        }
        for f in &sub_ir.funcs {
            // Top-level funcs inside included script become L1 members of `<name>` (not leaked to caller L3)
            child_module_funcs.insert((target_full_ns.clone(), f.name.clone()), f.clone());
            child_module_func_origins
                .insert((target_full_ns.clone(), f.name.clone()), target_full_ns.clone());
        }

        let mut child_ext_map = build_static_name_map(
            &child_memory,
            &self.engine_id,
            &target_full_ns,
            &self.funcs.engine_roots,
        );
        for (k, v) in &child_name_map {
            child_ext_map.insert(k.clone(), v.clone());
        }

        let mut child = ExecContext {
            memory: child_memory,
            name_map: child_ext_map.clone(),
            external_name_map: child_ext_map,
            in_func: false,
            in_nested_block: false,
            origin_boundary: Some(target_full_ns.clone()),
            include_base_dir: child_base_dir,
            local_module_funcs: child_module_funcs,
            local_module_func_origins: child_module_func_origins,
            local_loaded_includes: self.local_loaded_includes.clone(),
            target_alias: None,
            module_scope: None,
            funcs: self.funcs,
            stdio: self.stdio,
            engine_id: self.engine_id.clone(),
            engine_prefix: self.engine_prefix.clone(),
            stdout: String::new(),
            stderr: String::new(),
            last_expr_value: None,
            mutated_paths: BTreeSet::new(),
            deleted_paths: BTreeSet::new(),
            const_paths: child_const_paths,
            pending_consts: BTreeSet::new(),
            type_constraints: HashMap::new(),
            frozen_paths: self.frozen_paths.clone(),
            frozen_changed: false,
            eof_hit: false,
        };

        for b in &sub_ir.blocks {
            for v in &b.init_vars {
                let vp = rewrite_path(&v.path);
                child.name_map.insert(v.name.clone(), vp.clone());
                child.external_name_map.insert(v.name.clone(), vp.clone());
                child.memory.entry(vp.clone()).or_insert(Value::Void);
                if v.is_const {
                    child.pending_consts.insert(vp.clone());
                }
                if let Some(ty) = &v.explicit_type {
                    child.type_constraints.insert(vp, ty.clone());
                }
            }
            for s in &b.body {
                match child.exec_stmt(s)? {
                    ControlFlow::Normal => {}
                    ControlFlow::Return(_) | ControlFlow::Break | ControlFlow::Continue | ControlFlow::Eof => break,
                }
            }
        }

        self.stdout.push_str(&child.stdout);
        self.stderr.push_str(&child.stderr);
        if child.frozen_changed {
            self.frozen_paths = child.frozen_paths;
            self.frozen_changed = true;
        }
        if is_auto_var {
            // Expose short name within this block/func scope only; cleaned up when frame exits
            self.name_map.insert(name[0].clone(), target_full_ns.clone());
            let target_dot = format!("{target_full_ns}.");
            for (k, v) in child.memory {
                if k == target_full_ns || k.starts_with(&target_dot) {
                    self.memory.insert(k, v);
                }
            }
            for (k, f) in child.local_module_funcs {
                if k.0 == target_full_ns || k.0.starts_with(&target_dot) {
                    self.local_module_funcs.insert(k, f);
                }
            }
            for (k, orig) in child.local_module_func_origins {
                if k.0 == target_full_ns || k.0.starts_with(&target_dot) {
                    self.local_module_func_origins.insert(k, orig);
                }
            }
        } else {
            self.name_map.insert(name.join("."), target_full_ns.clone());
            for (k, v) in child.memory {
                if !k.starts_with("__arg.") && self.memory.get(&k) != Some(&v) {
                    self.memory.insert(k.clone(), v);
                    self.deleted_paths.remove(&k);
                    self.mutated_paths.insert(k);
                }
            }
            for (k, f) in child.local_module_funcs {
                if !k.0.starts_with("__arg.") {
                    self.local_module_funcs.insert(k, f);
                }
            }
            for (k, orig) in child.local_module_func_origins {
                if !k.0.starts_with("__arg.") {
                    self.local_module_func_origins.insert(k, orig);
                }
            }
            self.local_loaded_includes
                .insert(target_full_ns, canonical_str);
            for (k, v) in child.local_loaded_includes {
                if !k.starts_with("__arg.") {
                    self.local_loaded_includes.insert(k, v);
                }
            }
        }
        Ok(())
    }

    fn exec_stmt(&mut self, stmt: &Stmt) -> Result<ControlFlow, RuntimeError> {
        match stmt {
            Stmt::VarDecl(decl) | Stmt::Define(decl) => {
                for b in &decl.bindings {
                    let val = match &b.init {
                        Some(e) => self.eval_expr(e)?,
                        None => {
                            return Err(RuntimeError::with_code(
                                "type.mismatch",
                                format!("variable '{}' must be initialized (ADR-011)", b.name),
                            ));
                        }
                    };
                    if matches!(val, Value::Void) {
                        return Err(RuntimeError::with_code(
                            "type.mismatch",
                            format!(
                                "cannot initialize variable '{}' with void result of a function with no return value (ADR-011)",
                                b.name
                            ),
                        ));
                    }
                    let path = if self.in_func {
                        let local = format!("__arg.{}", b.name);
                        self.name_map.insert(b.name.clone(), local.clone());
                        local
                    } else {
                        match self.name_map.get(&b.name) {
                            Some(p) => p.clone(),
                            None => {
                                let local = format!("__arg.{}", b.name);
                                self.name_map.insert(b.name.clone(), local.clone());
                                local
                            }
                        }
                    };
                    if let Some(hint) = &b.type_hint {
                        let expected = hint.join(".");
                        if b.init.is_some() && !value_matches_type(&val, &expected) {
                            return Err(RuntimeError::with_code(
                                "type.mismatch",
                                format!(
                                    "TypeError: variable '{}' expects type '{}', got {:?} (implicit conversion is forbidden; use ':{}')",
                                    b.name, expected, val, expected
                                ),
                            ));
                        }
                        self.type_constraints.insert(path.clone(), expected);
                    }
                    self.memory.insert(path.clone(), val);
                    if decl.is_const {
                        self.const_paths.insert(path);
                    }
                }
                Ok(ControlFlow::Normal)
            }
            Stmt::Expr { expr, .. } => {
                let is_side_effect_only = matches!(expr.kind, ExprKind::Assign { .. })
                    || matches!(
                        &expr.kind,
                        ExprKind::Binary {
                            op: BinaryOp::StreamOut,
                            left,
                            ..
                        } if is_stream_chain(left, "stdout") || is_stream_chain(left, "stderr")
                    )
                    || matches!(
                        &expr.kind,
                        ExprKind::Binary {
                            op: BinaryOp::Pipe,
                            right,
                            ..
                        } if matches!(&right.kind, ExprKind::Ident(n) if n == "stdout" || n == "stderr")
                    );
                let val = self.eval_expr(expr)?;
                if self.eof_hit {
                    self.eof_hit = false;
                    return Ok(ControlFlow::Eof);
                }
                if !is_side_effect_only {
                    self.last_expr_value = Some(val);
                }
                Ok(ControlFlow::Normal)
            }
            Stmt::Block { stmts, .. } => {
                for s in stmts {
                    let cf = self.exec_stmt(s)?;
                    if !matches!(cf, ControlFlow::Normal) {
                        return Ok(cf);
                    }
                }
                Ok(ControlFlow::Normal)
            }
            Stmt::If {
                condition,
                then_body,
                else_ifs,
                else_body,
                ..
            } => {
                let cond_val = self.eval_expr(condition)?;
                if expect_bool(&cond_val, "if condition")? {
                    for s in then_body {
                        let cf = self.exec_stmt(s)?;
                        if !matches!(cf, ControlFlow::Normal) {
                            return Ok(cf);
                        }
                    }
                    return Ok(ControlFlow::Normal);
                }
                for (c, b) in else_ifs {
                    let elif_val = self.eval_expr(c)?;
                    if expect_bool(&elif_val, "else if condition")? {
                        for s in b {
                            let cf = self.exec_stmt(s)?;
                            if !matches!(cf, ControlFlow::Normal) {
                                return Ok(cf);
                            }
                        }
                        return Ok(ControlFlow::Normal);
                    }
                }
                if let Some(eb) = else_body {
                    for s in eb {
                        let cf = self.exec_stmt(s)?;
                        if !matches!(cf, ControlFlow::Normal) {
                            return Ok(cf);
                        }
                    }
                }
                Ok(ControlFlow::Normal)
            }
            Stmt::Switch {
                expr,
                cases,
                default,
                ..
            } => {
                let target = self.eval_expr(expr)?;
                let mut seen_labels: Vec<Value> = Vec::new();
                let mut matched_case_idx: Option<usize> = None;

                // ADR-013: Validate all case labels upfront (const-only, strict type match, no duplicates)
                for (idx, case) in cases.iter().enumerate() {
                    for label in &case.labels {
                        let case_val = match label {
                            muton_lang::ast::CaseLabel::Literal(lit) => literal_to_value(lit),
                            muton_lang::ast::CaseLabel::ConstPath(parts) => {
                                let raw = parts.join(".");
                                let path = if parts.len() == 1 {
                                    self.name_map
                                        .get(&parts[0])
                                        .cloned()
                                        .unwrap_or_else(|| raw.clone())
                                } else if let Some(first_mapped) = self.name_map.get(&parts[0]) {
                                    let rest = parts[1..].join(".");
                                    format!("{first_mapped}.{rest}")
                                } else {
                                    raw.clone()
                                };
                                if !crate::object_graph::path_or_ancestor_in(
                                    &self.const_paths,
                                    &path,
                                ) {
                                    return Err(RuntimeError::with_code(
                                        "type.mismatch",
                                        format!(
                                            "switch case label '{raw}' must be a const value (ADR-013)"
                                        ),
                                    ));
                                }
                                self.memory.get(&path).cloned().ok_or_else(|| {
                                    RuntimeError::with_code(
                                        "name.undefined",
                                        format!(
                                            "undefined const switch case label '{raw}' ({path})"
                                        ),
                                    )
                                })?
                            }
                        };

                        if std::mem::discriminant(&target) != std::mem::discriminant(&case_val) {
                            return Err(RuntimeError::with_code(
                                "type.mismatch",
                                format!(
                                    "switch case label type mismatch: target is {:?}, case label is {:?} (implicit conversion is forbidden, ADR-013)",
                                    target, case_val
                                ),
                            ));
                        }

                        if seen_labels.iter().any(|prev| prev == &case_val) {
                            return Err(RuntimeError::with_code(
                                "type.mismatch",
                                format!(
                                    "duplicate switch case label {:?} (ADR-013)",
                                    case_val
                                ),
                            ));
                        }
                        if matched_case_idx.is_none() && target == case_val {
                            matched_case_idx = Some(idx);
                        }
                        seen_labels.push(case_val);
                    }
                }

                if let Some(idx) = matched_case_idx {
                    for s in &cases[idx].body {
                        match self.exec_stmt(s)? {
                            ControlFlow::Normal => {}
                            ControlFlow::Break => return Ok(ControlFlow::Normal),
                            cf => return Ok(cf),
                        }
                    }
                    return Ok(ControlFlow::Normal);
                }
                if let Some(def) = default {
                    for s in def {
                        match self.exec_stmt(s)? {
                            ControlFlow::Normal => {}
                            ControlFlow::Break => return Ok(ControlFlow::Normal),
                            cf => return Ok(cf),
                        }
                    }
                }
                Ok(ControlFlow::Normal)
            }
            Stmt::Break(_) => Ok(ControlFlow::Break),
            Stmt::Continue(_) => Ok(ControlFlow::Continue),
            Stmt::Return { value, .. } => {
                let v = match value {
                    Some(e) => self.eval_expr(e)?,
                    None => Value::Void,
                };
                Ok(ControlFlow::Return(v))
            }
            Stmt::Bail { args, .. } => {
                match args.len() {
                    0 => Err(RuntimeError::bailed(-1, "")),
                    1 => match self.eval_expr(&args[0])? {
                        Value::Int(code) => Err(RuntimeError::bailed(code, "")),
                        Value::String(msg) => Err(RuntimeError::bailed(-1, msg)),
                        other => Err(RuntimeError::with_code(
                            "type.mismatch",
                            format!(
                                "bail argument must be integer or string, got {:?}",
                                other
                            ),
                        )),
                    },
                    2 => {
                        let first = self.eval_expr(&args[0])?;
                        let second = self.eval_expr(&args[1])?;
                        match (first, second) {
                            (Value::Int(code), Value::String(msg)) => {
                                Err(RuntimeError::bailed(code, msg))
                            }
                            (a, b) => Err(RuntimeError::with_code(
                                "type.mismatch",
                                format!(
                                    "bail with 2 arguments requires (integer, string), got ({:?}, {:?})",
                                    a, b
                                ),
                            )),
                        }
                    }
                    n => Err(RuntimeError::with_code(
                        "type.mismatch",
                        format!("bail takes at most 2 arguments, got {n}"),
                    )),
                }
            }
            Stmt::Empty(_) => Ok(ControlFlow::Normal),
            Stmt::Condition { expr, .. } => {
                let val = self.eval_expr(expr)?;
                if !expect_bool(&val, "condition statement")? {
                    Ok(ControlFlow::Break)
                } else {
                    Ok(ControlFlow::Normal)
                }
            }
            Stmt::Loop { body, .. } => {
                // Execute `define` statements once before entering the nested loop.
                for s in body {
                    if let Stmt::Define(_) = s {
                        self.exec_stmt(s)?;
                    }
                }
                const MAX_NESTED: usize = 100_000;
                let mut iters = 0;
                loop {
                    iters += 1;
                    if iters > MAX_NESTED {
                        return Err(RuntimeError::with_code(
                            "runtime.loop_limit",
                            "nested loop exceeded iteration limit",
                        ));
                    }
                    let mut should_break = false;
                    for s in body {
                        if matches!(s, Stmt::Define(_)) {
                            continue;
                        }
                        match self.exec_stmt(s)? {
                            ControlFlow::Normal => {}
                            ControlFlow::Continue => break,
                            ControlFlow::Break | ControlFlow::Eof => {
                                should_break = true;
                                break;
                            }
                            ControlFlow::Return(v) => return Ok(ControlFlow::Return(v)),
                        }
                    }
                    if should_break {
                        break;
                    }
                }
                Ok(ControlFlow::Normal)
            }
            Stmt::While {
                condition, body, ..
            } => {
                const MAX_NESTED: usize = 100_000;
                let mut iters = 0;
                loop {
                    std::thread::yield_now();
                    let cond_val = self.eval_expr(condition)?;
                    if !expect_bool(&cond_val, "while condition")? {
                        break;
                    }
                    iters += 1;
                    if iters > MAX_NESTED {
                        return Err(RuntimeError::with_code(
                            "runtime.loop_limit",
                            "nested while loop exceeded iteration limit",
                        ));
                    }
                    let mut should_break = false;
                    for s in body {
                        match self.exec_stmt(s)? {
                            ControlFlow::Normal => {}
                            ControlFlow::Continue => break,
                            ControlFlow::Break | ControlFlow::Eof => {
                                should_break = true;
                                break;
                            }
                            ControlFlow::Return(v) => return Ok(ControlFlow::Return(v)),
                        }
                    }
                    if should_break {
                        break;
                    }
                }
                Ok(ControlFlow::Normal)
            }
            Stmt::DoWhile {
                body, condition, ..
            } => {
                const MAX_NESTED: usize = 100_000;
                let mut iters = 0;
                loop {
                    std::thread::yield_now();
                    iters += 1;
                    if iters > MAX_NESTED {
                        return Err(RuntimeError::with_code(
                            "runtime.loop_limit",
                            "nested do-while loop exceeded iteration limit",
                        ));
                    }
                    let mut should_break = false;
                    let mut continued = false;
                    for s in body {
                        match self.exec_stmt(s)? {
                            ControlFlow::Normal => {}
                            ControlFlow::Continue => {
                                continued = true;
                                break;
                            }
                            ControlFlow::Break | ControlFlow::Eof => {
                                should_break = true;
                                break;
                            }
                            ControlFlow::Return(v) => return Ok(ControlFlow::Return(v)),
                        }
                    }
                    if should_break {
                        break;
                    }
                    // ADR-014: `do-while` is sugar for `loop { body condition cond; }`,
                    // so `continue` skips trailing condition and jumps to the loop header.
                    if continued {
                        continue;
                    }
                    let cond_val = self.eval_expr(condition)?;
                    if !expect_bool(&cond_val, "do-while condition")? {
                        break;
                    }
                }
                Ok(ControlFlow::Normal)
            }
            Stmt::For {
                init,
                condition,
                post,
                body,
                ..
            } => {
                match init {
                    muton_lang::ast::ForInit::VarDecl(vd) => {
                        self.exec_stmt(&Stmt::VarDecl(vd.clone()))?;
                    }
                    muton_lang::ast::ForInit::Expr(e) => {
                        self.eval_expr(e)?;
                    }
                    muton_lang::ast::ForInit::Empty => {}
                }
                const MAX_NESTED: usize = 100_000;
                let mut iters = 0;
                loop {
                    std::thread::yield_now();
                    if let Some(cond) = condition {
                        let cond_val = self.eval_expr(cond)?;
                        if !expect_bool(&cond_val, "for condition")? {
                            break;
                        }
                    }
                    iters += 1;
                    if iters > MAX_NESTED {
                        return Err(RuntimeError::with_code(
                            "runtime.loop_limit",
                            "nested for loop exceeded iteration limit",
                        ));
                    }
                    let mut should_break = false;
                    for s in body {
                        match self.exec_stmt(s)? {
                            ControlFlow::Normal => {}
                            ControlFlow::Continue => break,
                            ControlFlow::Break | ControlFlow::Eof => {
                                should_break = true;
                                break;
                            }
                            ControlFlow::Return(v) => return Ok(ControlFlow::Return(v)),
                        }
                    }
                    if should_break {
                        break;
                    }
                    if let Some(p) = post {
                        self.eval_expr(p)?;
                    }
                }
                Ok(ControlFlow::Normal)
            }
            Stmt::Use { .. } => Ok(ControlFlow::Normal),
            Stmt::Include {
                kind, name, path, ..
            } => {
                self.exec_include(*kind, name, path)?;
                Ok(ControlFlow::Normal)
            }
            Stmt::ForEach {
                ident,
                iterable,
                body,
                ..
            } => {
                let iter_val = self.eval_expr(iterable)?;
                let elements = match iter_val {
                    Value::Array(elems) => elems,
                    other => {
                        return Err(RuntimeError::with_code(
                            "type.mismatch",
                            format!("foreach expects an array, found {other:?}"),
                        ))
                    }
                };
                let item_key = format!("__arg.{ident}");
                let prev_map = self.name_map.insert(ident.clone(), item_key.clone());
                let mut ret_cf = ControlFlow::Normal;
                for elem in elements {
                    self.memory.insert(item_key.clone(), elem);
                    let mut should_break = false;
                    for s in body {
                        match self.exec_stmt(s)? {
                            ControlFlow::Normal => {}
                            ControlFlow::Continue => break,
                            ControlFlow::Break | ControlFlow::Eof => {
                                should_break = true;
                                break;
                            }
                            ControlFlow::Return(v) => {
                                ret_cf = ControlFlow::Return(v);
                                should_break = true;
                                break;
                            }
                        }
                    }
                    if should_break {
                        break;
                    }
                }
                if let Some(prev) = prev_map {
                    self.name_map.insert(ident.clone(), prev);
                } else {
                    self.name_map.remove(ident);
                }
                Ok(ret_cf)
            }
            Stmt::TryRecover {
                retries,
                body,
                err_var,
                recover_body,
                ..
            } => {
                let max_attempts: i64 = match retries {
                    Some(expr) => match self.eval_expr(expr)? {
                        Value::Int(n) if n >= 1 => n,
                        Value::Int(n) => {
                            return Err(RuntimeError::new(format!(
                                "retry count must be >= 1, got {n}"
                            )))
                        }
                        other => {
                            return Err(RuntimeError::with_code(
                                "type.mismatch",
                                format!("retry count must be an integer, got {other:?}"),
                            ))
                        }
                    },
                    None => 1,
                };

                let mut last_err: Option<RuntimeError> = None;
                let mut attempts_done: i64 = 0;

                for attempt in 1..=max_attempts {
                    attempts_done = attempt;
                    let snap_mem = self.memory.clone();
                    let snap_mut = self.mutated_paths.clone();
                    let snap_del = self.deleted_paths.clone();
                    let snap_frozen = self.frozen_paths.clone();
                    let snap_fchg = self.frozen_changed;
                    let snap_out = self.stdout.clone();
                    let snap_err = self.stderr.clone();

                    let mut body_result: Result<ControlFlow, RuntimeError> =
                        Ok(ControlFlow::Normal);
                    for s in body {
                        match self.exec_stmt(s) {
                            Ok(ControlFlow::Normal) => {}
                            Ok(cf) => {
                                body_result = Ok(cf);
                                break;
                            }
                            Err(e) => {
                                body_result = Err(e);
                                break;
                            }
                        }
                    }

                    match body_result {
                        Ok(cf) => return Ok(cf),
                        Err(err) => {
                            // Transactional rollback to pre-block state
                            self.memory = snap_mem;
                            self.mutated_paths = snap_mut;
                            self.deleted_paths = snap_del;
                            self.frozen_paths = snap_frozen;
                            self.frozen_changed = snap_fchg;
                            let _ = (snap_out, snap_err); // ADR-019: stdout/stderr are NOT rolled back
                            let should_retry = err.retryable;
                            last_err = Some(err);
                            // ADR-010: Non-retryable errors (including `bail`) stop immediately after 1 attempt
                            if !should_retry {
                                break;
                            }
                        }
                    }
                }

                let final_err = last_err.expect("at least one attempt ran");
                match recover_body {
                    Some(rbody) => self.run_recover_body(
                        err_var.as_deref(),
                        &final_err,
                        attempts_done,
                        rbody,
                    ),
                    None => Err(final_err),
                }
            }
        }
    }

    fn eval_expr(&mut self, expr: &Expr) -> Result<Value, RuntimeError> {
        match &expr.kind {
            ExprKind::Literal(lit) => Ok(literal_to_value(lit)),
            ExprKind::Ident(name) => {
                if name == "endl" {
                    return Ok(Value::String("\n".to_string()));
                }
                if name == "stdout" {
                    return Ok(Value::String("<stdout>".to_string()));
                }
                if name == "stderr" {
                    return Ok(Value::String("<stderr>".to_string()));
                }
                if name == "stdin" {
                    return match self.stdio.read_line()? {
                        Some(line) => Ok(Value::String(line)),
                        None => {
                            self.eof_hit = true;
                            Ok(Value::Void)
                        }
                    };
                }
                let path = self.resolve_path(expr)?;
                self.memory
                    .get(&path)
                    .cloned()
                    .ok_or_else(|| self.undefined_var_error(name, &path))
            }
            ExprKind::Member { .. } => {
                let path = self.resolve_path(expr)?;
                if path == "mutonse.id" {
                    return Ok(Value::String(self.engine_id.clone()));
                }
                if path == "muton.str.EOF" {
                    return Ok(Value::String(String::new()));
                }
                if path == "muton.json.NULL" {
                    return Ok(Value::String(crate::native::JSON_NULL_SENTINEL.to_string()));
                }
                self.memory
                    .get(&path)
                    .cloned()
                    .ok_or_else(|| {
                        RuntimeError::with_code(
                            "name.undefined",
                            format!("undefined object '{path}'"),
                        )
                    })
            }
            ExprKind::Array(elems) => {
                let mut vals = Vec::with_capacity(elems.len());
                for e in elems {
                    vals.push(self.eval_expr(e)?);
                }
                Ok(Value::Array(vals))
            }
            ExprKind::Assign { op, target, value } => {
                let path = match &target.kind {
                    ExprKind::Index {
                        target: obj_expr,
                        index: key_expr,
                    } => {
                        let base = self.resolve_object_base(obj_expr)?;
                        if base == "muton.env" {
                            return Err(RuntimeError::with_code(
                                "access.readonly",
                                "muton.env is a read-only OS environment boundary",
                            ));
                        }
                        let key = match self.eval_expr(key_expr)? {
                            Value::String(s) => s,
                            other => {
                                return Err(RuntimeError::with_code(
                                    "type.mismatch",
                                    format!(
                                        "dynamic object key assignment expects string key, found {other:?}"
                                    ),
                                ))
                            }
                        };
                        format!("{base}.{key}")
                    }
                    _ => self.resolve_path(target)?,
                };
                self.check_writable(&path)?;
                let rhs = self.eval_expr(value)?;
                if matches!(rhs, Value::Void) {
                    return Err(RuntimeError::with_code(
                        "type.mismatch",
                        format!(
                            "cannot assign void result of a function with no return value to '{}' (ADR-011)",
                            path
                        ),
                    ));
                }
                let new_val = match op {
                    AssignOp::Assign => rhs,
                    _ => {
                        let cur = self
                            .memory
                            .get(&path)
                            .cloned()
                            .ok_or_else(|| {
                                RuntimeError::with_code(
                                    "name.undefined",
                                    format!("undefined variable '{path}'"),
                                )
                            })?;
                        let bin_op = match op {
                            AssignOp::AddAssign => BinaryOp::Add,
                            AssignOp::SubAssign => BinaryOp::Sub,
                            AssignOp::MulAssign => BinaryOp::Mul,
                            AssignOp::DivAssign => BinaryOp::Div,
                            AssignOp::ModAssign => BinaryOp::Mod,
                            AssignOp::ShlAssign => BinaryOp::Shl,
                            AssignOp::ShrAssign => BinaryOp::Shr,
                            AssignOp::Assign => unreachable!(),
                        };
                        eval_binary(bin_op, cur, rhs)?
                    }
                };
                if let Some(expected) = self.type_constraints.get(&path) {
                    if !value_matches_type(&new_val, expected) {
                        return Err(RuntimeError::with_code(
                            "type.mismatch",
                            format!(
                                "TypeError: '{}' expects type '{}', got {:?} (implicit conversion is forbidden; use ':{}')",
                                path, expected, new_val, expected
                            ),
                        ));
                    }
                }
                if let Some(Some(expected)) = self.funcs.contract_protected_fields.get(&path) {
                    if !value_matches_type(&new_val, expected) {
                        return Err(RuntimeError::with_code(
                            "contract.violation",
                            format!(
                                "ContractViolation: '{}' expects contract type '{}', got {:?} (ADR-016)",
                                path, expected, new_val
                            ),
                        ));
                    }
                }
                self.memory.insert(path.clone(), new_val.clone());
                self.deleted_paths.remove(&path);
                self.mutated_paths.insert(path.clone());
                if self.pending_consts.remove(&path) {
                    self.const_paths.insert(path);
                }
                Ok(new_val)
            }
            ExprKind::Binary { op, left, right } => {
                // Stream output operator `<<`:
                //   stdout << expr, stderr << expr, streamable << expr
                // Always returns the left-hand stream target itself for chaining.
                if *op == BinaryOp::StreamOut {
                    if is_stream_chain(left, "stdout") {
                        self.eval_expr(left)?;
                        let val = self.eval_expr(right)?;
                        if !self.eof_hit {
                            let s = val.to_string();
                            self.stdio.emit_stdout(&s);
                            self.stdout.push_str(&s);
                        }
                        return Ok(Value::String("<stdout>".to_string()));
                    }
                    if is_stream_chain(left, "stderr") {
                        self.eval_expr(left)?;
                        let val = self.eval_expr(right)?;
                        if !self.eof_hit {
                            let s = val.to_string();
                            self.stdio.emit_stderr(&s);
                            self.stderr.push_str(&s);
                        }
                        return Ok(Value::String("<stderr>".to_string()));
                    }
                    if let Some(target_path) = self.resolve_streamable_chain_target(left) {
                        if matches!(
                            left.kind,
                            ExprKind::Binary {
                                op: BinaryOp::StreamOut,
                                ..
                            }
                        ) {
                            self.eval_expr(left)?;
                        }
                        let val = self.eval_expr(right)?;
                        if !self.eof_hit {
                            self.dispatch_message(&target_path, None, "write", &[val])?;
                        }
                        return Ok(Value::String(format!("<stream:{target_path}>")));
                    }
                    return Err(RuntimeError::with_code(
                        "type.mismatch",
                        "operator '<<' requires a stream target (stdout, stderr, or Streamable object); use '<<<' for integer bit shift",
                    ));
                }
                // Forward pipeline operator `>>`:
                //   val >> stdout / stderr           (writes and tees `val` through)
                //   val >> ns:fn(args...)            (always inserts `val` as 1st arg)
                //   val >> fn / fn(args...)          (standalone func, always inserts `val` as 1st arg)
                //   val >> streamable                (calls `target:write(val)` and tees `val` through)
                if *op == BinaryOp::Pipe {
                    match &right.kind {
                        ExprKind::Ident(name) if name == "stdout" => {
                            let val = self.eval_expr(left)?;
                            if !self.eof_hit {
                                let s = val.to_string();
                                self.stdio.emit_stdout(&s);
                                self.stdout.push_str(&s);
                            }
                            return Ok(val);
                        }
                        ExprKind::Ident(name) if name == "stderr" => {
                            let val = self.eval_expr(left)?;
                            if !self.eof_hit {
                                let s = val.to_string();
                                self.stdio.emit_stderr(&s);
                                self.stderr.push_str(&s);
                            }
                            return Ok(val);
                        }
                        ExprKind::Message {
                            target,
                            qualifier,
                            selector,
                            args,
                        } => {
                            let piped = self.eval_expr(left)?;
                            if self.eof_hit {
                                return Ok(Value::Void);
                            }
                            let target_path =
                                self.resolve_message_target(target, qualifier.as_deref(), selector)?;
                            let eval_args = self.eval_pipe_args(args, piped)?;
                            return self.dispatch_message(
                                &target_path,
                                qualifier.as_deref(),
                                selector,
                                &eval_args,
                            );
                        }
                        ExprKind::Call { callee, args } => {
                            if let ExprKind::Ident(func_name) = &callee.kind {
                                if let Some(func) = self
                                    .funcs
                                    .resolve_global(func_name, "_")
                                    .map_err(|e| RuntimeError::with_code("message.ambiguous", e))?
                                {
                                    let piped = self.eval_expr(left)?;
                                    if self.eof_hit {
                                        return Ok(Value::Void);
                                    }
                                    let eval_args = self.eval_pipe_args(args, piped)?;
                                    let origin = self
                                        .funcs
                                        .script_func_origins
                                        .get(&func.name)
                                        .map(|s| s.as_str());
                                    return self.invoke_func(&func, None, origin, &eval_args);
                                }
                            }
                        }
                        ExprKind::Ident(func_name)
                            if self.funcs.has_any_global(func_name) =>
                        {
                            let piped = self.eval_expr(left)?;
                            if self.eof_hit {
                                return Ok(Value::Void);
                            }
                            let func = self
                                .funcs
                                .resolve_global(func_name, "_")
                                .map_err(|e| RuntimeError::with_code("message.ambiguous", e))?
                                .ok_or_else(|| {
                                    RuntimeError::with_code(
                                        "name.undefined",
                                        format!("undefined function '{func_name}'"),
                                    )
                                })?;
                            let origin = self
                                .funcs
                                .script_func_origins
                                .get(&func.name)
                                .map(|s| s.as_str());
                            return self.invoke_func(&func, None, origin, &[piped]);
                        }
                        // User-defined `Streamable` object sink: `expr >> target` -> `target:write(expr)` and tee `expr`
                        ExprKind::Ident(_) | ExprKind::Member { .. } => {
                            if let Some(target_path) = self.resolve_streamable_target(right) {
                                let piped = self.eval_expr(left)?;
                                if self.eof_hit {
                                    return Ok(Value::Void);
                                }
                                let _ = self.dispatch_message(
                                    &target_path,
                                    None,
                                    "write",
                                    &[piped.clone()],
                                )?;
                                return Ok(piped);
                            }
                        }
                        _ => {}
                    }
                    return Err(RuntimeError::with_code(
                        "type.mismatch",
                        "invalid right-hand side for pipeline operator '>>'; use '>>>' for integer bit shift",
                    ));
                }
                // Short-circuit logical operators `&&` / `||` (strict bool)
                if *op == BinaryOp::And {
                    let l = self.eval_expr(left)?;
                    if !expect_bool(&l, "operator '&&'")? {
                        return Ok(Value::Bool(false));
                    }
                    let r = self.eval_expr(right)?;
                    return Ok(Value::Bool(expect_bool(&r, "operator '&&'")?));
                }
                if *op == BinaryOp::Or {
                    let l = self.eval_expr(left)?;
                    if expect_bool(&l, "operator '||'")? {
                        return Ok(Value::Bool(true));
                    }
                    let r = self.eval_expr(right)?;
                    return Ok(Value::Bool(expect_bool(&r, "operator '||'")?));
                }
                let l = self.eval_expr(left)?;
                let r = self.eval_expr(right)?;
                eval_binary(*op, l, r)
            }
            ExprKind::Unary { op, expr: inner } => match op {
                UnaryOp::Plus => self.eval_expr(inner),
                UnaryOp::Minus => match self.eval_expr(inner)? {
                    Value::Int(n) => n.checked_neg().map(Value::Int).ok_or_else(|| {
                        RuntimeError::with_code(
                            "math.overflow",
                            format!("integer overflow in -{n}"),
                        )
                    }),
                    Value::Float(f) => Ok(Value::Float(-f)),
                    other => Err(RuntimeError::with_code(
                        "type.mismatch",
                        format!("cannot negate {other:?}"),
                    )),
                },
                UnaryOp::Not => {
                    let val = self.eval_expr(inner)?;
                    Ok(Value::Bool(!expect_bool(&val, "unary '!'")?))
                }
            },
            ExprKind::Index { target, index } => {
                let idx = self.eval_expr(index)?;
                if let Value::String(key) = idx {
                    let base = self.resolve_object_base(target)?;
                    if base == "muton.env" {
                        return std::env::var(&key)
                            .map(Value::String)
                            .map_err(|_| {
                                RuntimeError::with_code(
                                    "env.not_found",
                                    format!("environment variable '{key}' is not set"),
                                )
                            });
                    }
                    let full_path = format!("{base}.{key}");
                    return self.memory.get(&full_path).cloned().ok_or_else(|| {
                        RuntimeError::with_code(
                            "name.undefined",
                            format!("undefined object key '{full_path}'"),
                        )
                    });
                }
                let arr = self.eval_expr(target)?;
                match (arr, idx) {
                    (Value::Array(elems), Value::Int(i)) if i >= 0 && (i as usize) < elems.len() => {
                        Ok(elems[i as usize].clone())
                    }
                    _ => Err(RuntimeError::new("invalid array index operation")),
                }
            }
            ExprKind::Call { callee, args } => {
                if let ExprKind::Ident(func_name) = &callee.kind {
                    if let Some(func) = self
                        .funcs
                        .resolve_global(func_name, "_")
                        .map_err(|e| RuntimeError::with_code("message.ambiguous", e))?
                    {
                        let mut eval_args = Vec::with_capacity(args.len());
                        for a in args {
                            eval_args.push(self.eval_expr(a)?);
                        }
                        let origin = self
                            .funcs
                            .script_func_origins
                            .get(&func.name)
                            .map(|s| s.as_str());
                        return self.invoke_func(&func, None, origin, &eval_args);
                    }
                }
                Err(RuntimeError::with_code(
                    "name.undefined",
                    format!("undefined function '{callee:?}'"),
                ))
            }
            ExprKind::Message {
                target,
                qualifier,
                selector,
                args,
            } => {
                // Try object/path message resolution first (L1 -> L3/L4 -> L5) so that
                // objects can override `func string`, `func integer`, etc. at L1.
                if let Ok(target_path) =
                    self.resolve_message_target(target, qualifier.as_deref(), selector)
                {
                    let mut eval_args = Vec::with_capacity(args.len());
                    for a in args {
                        eval_args.push(self.eval_expr(a)?);
                    }
                    return self.dispatch_message(
                        &target_path,
                        qualifier.as_deref(),
                        selector,
                        &eval_args,
                    );
                }
                // Value-receiver messages (e.g. `"123":integer`, `"123" >> :integer`, `"hello" >> :len`)
                let val = self.eval_expr(target)?;
                if qualifier.is_none() && args.is_empty() {
                    if matches!(
                        selector.as_str(),
                        "integer" | "float" | "string" | "bool" | "array" | "accessor"
                    ) {
                        return val
                            .cast_to(selector)
                            .map_err(|e| RuntimeError::with_code("type.mismatch", e));
                    }
                    if selector == "len" {
                        match val {
                            Value::Array(items) => return Ok(Value::Int(items.len() as i64)),
                            Value::String(s) => return Ok(Value::Int(s.chars().count() as i64)),
                            _ => {}
                        }
                    }
                }
                Err(RuntimeError::with_code(
                    "message.unknown",
                    format!("unknown message ':{selector}' for value {val:?}"),
                ))
            }
            ExprKind::PipeRecover {
                expr,
                err_var,
                recover_body,
            } => {
                let snap_mem = self.memory.clone();
                let snap_mut = self.mutated_paths.clone();
                let snap_del = self.deleted_paths.clone();
                let snap_out = self.stdout.clone();
                let snap_err = self.stderr.clone();

                match self.eval_expr(expr) {
                    Ok(val) => Ok(val),
                    Err(err) => {
                        // Transactional rollback to pre-pipeline state
                        self.memory = snap_mem;
                        self.mutated_paths = snap_mut;
                        self.deleted_paths = snap_del;
                        let _ = (snap_out, snap_err); // ADR-019: stdout/stderr are NOT rolled back

                        let prev_last = self.last_expr_value.take();
                        let cf = self.run_recover_body(
                            err_var.as_deref(),
                            &err,
                            1,
                            recover_body,
                        )?;
                        let result = if let ControlFlow::Return(v) = cf {
                            v
                        } else {
                            self.last_expr_value.take().unwrap_or(Value::Void)
                        };
                        self.last_expr_value = prev_last;
                        Ok(result)
                    }
                }
            }
        }
    }

    fn eval_pipe_args(
        &mut self,
        args: &[Expr],
        piped: Value,
    ) -> Result<Vec<Value>, RuntimeError> {
        let mut eval_args = Vec::with_capacity(args.len() + 1);
        eval_args.push(piped);
        for a in args {
            eval_args.push(self.eval_expr(a)?);
        }
        Ok(eval_args)
    }

    fn run_recover_body(
        &mut self,
        err_var: Option<&str>,
        err: &RuntimeError,
        attempts: i64,
        recover_body: &[Stmt],
    ) -> Result<ControlFlow, RuntimeError> {
        let prev_binding = if let Some(ev) = err_var {
            let base = format!("__arg.{ev}");
            // Clear any stale diagnostic fields from an earlier recover with the same variable name
            let prefix_dot = format!("{base}.");
            self.memory
                .retain(|k, _| k != &base && !k.starts_with(&prefix_dot));
            self.memory
                .insert(base.clone(), Value::String(err.message.clone()));
            self.memory
                .insert(format!("{base}.code"), Value::String(err.code.clone()));
            self.memory
                .insert(format!("{base}.user_code"), Value::Int(err.user_code));
            self.memory
                .insert(format!("{base}.message"), Value::String(err.message.clone()));
            self.memory
                .insert(format!("{base}.retryable"), Value::Bool(err.retryable));
            self.memory
                .insert(format!("{base}.attempts"), Value::Int(attempts));
            self.memory
                .insert(format!("{base}.boundary"), Value::String(err.boundary.clone()));
            self.memory
                .insert(format!("{base}.hint"), Value::String(err.hint.clone()));
            // ADR-010: err is an immutable read-only boundary (cannot be modified or unfrozen)
            let was_const = self.const_paths.contains(&base);
            self.const_paths.insert(base.clone());
            Some((
                ev.to_string(),
                base.clone(),
                was_const,
                self.name_map.insert(ev.to_string(), base),
            ))
        } else {
            None
        };

        let mut res = Ok(ControlFlow::Normal);
        for s in recover_body {
            match self.exec_stmt(s) {
                Ok(ControlFlow::Normal) => {}
                Ok(cf) => {
                    res = Ok(cf);
                    break;
                }
                Err(e) => {
                    res = Err(e);
                    break;
                }
            }
        }

        if let Some((ev, base, was_const, prev)) = prev_binding {
            if !was_const {
                self.const_paths.remove(&base);
            }
            if let Some(p) = prev {
                self.name_map.insert(ev, p);
            } else {
                self.name_map.remove(&ev);
            }
        }
        res
    }

    fn has_stream_write(&self, target_path: &str) -> bool {
        self.funcs
            .module_funcs
            .contains_key(&(target_path.to_string(), "write".to_string()))
            || self.funcs.natives.get(target_path, "write").is_some()
    }

    fn resolve_streamable_target(&self, expr: &Expr) -> Option<String> {
        if !matches!(expr.kind, ExprKind::Ident(_) | ExprKind::Member { .. }) {
            return None;
        }
        let target_path = self.resolve_message_target(expr, None, "write").ok()?;
        if self.has_stream_write(&target_path) {
            Some(target_path)
        } else {
            None
        }
    }

    fn resolve_streamable_chain_target(&self, expr: &Expr) -> Option<String> {
        let mut cur = expr;
        while let ExprKind::Binary {
            op: BinaryOp::StreamOut,
            left,
            ..
        } = &cur.kind
        {
            cur = left;
        }
        self.resolve_streamable_target(cur)
    }

    fn resolve_object_base(&self, target: &Expr) -> Result<String, RuntimeError> {
        if let Some(parts) = extract_member_chain(target) {
            let raw = parts.join(".");
            // Resolve generic `<T>` alias first
            if let Some((alias, bound_target)) = &self.target_alias {
                if raw == *alias {
                    return Ok(bound_target.clone());
                }
                let alias_dot = format!("{alias}.");
                if let Some(rest) = raw.strip_prefix(&alias_dot) {
                    return Ok(format!("{bound_target}.{rest}"));
                }
            }
            if matches!(raw.as_str(), "stdin" | "stdout" | "stderr") {
                return Ok(raw);
            }
            let raw_dot = format!("{raw}.");
            if self
                .memory
                .keys()
                .any(|k| k == &raw || k.starts_with(&raw_dot))
            {
                return Ok(raw);
            }
            // If not a local variable in memory, treat raw namespace as the object base
            let resolved = self.resolve_path(target)?;
            let resolved_dot = format!("{resolved}.");
            if !self
                .memory
                .keys()
                .any(|k| k == &resolved || k.starts_with(&resolved_dot))
            {
                return Ok(raw);
            }
            return Ok(resolved);
        }
        self.resolve_path(target)
    }

    fn resolve_message_target(
        &self,
        target: &Expr,
        qualifier: Option<&[String]>,
        selector: &str,
    ) -> Result<String, RuntimeError> {
        let raw_path = extract_member_chain(target).map(|p| p.join("."));
        let resolved_path = self.resolve_path(target)?;
        if let Some(raw) = raw_path {
            if let Some((alias, bound_target)) = &self.target_alias {
                if raw == *alias {
                    return Ok(bound_target.clone());
                }
                let alias_dot = format!("{alias}.");
                if let Some(rest) = raw.strip_prefix(&alias_dot) {
                    return Ok(format!("{bound_target}.{rest}"));
                }
            }
            if matches!(raw.as_str(), "stdin" | "stdout" | "stderr") {
                return Ok(raw);
            }
            let raw_dot = format!("{raw}.");
            if raw == self.engine_id && !self.memory.contains_key(&resolved_path) {
                return Ok(format!("mutonse.{}", self.engine_id));
            }
        let resolved_dot = format!("{resolved_path}.");
        let is_file_boundary_target = resolved_path != raw
            && self
                .engine_prefix
                .as_ref()
                .is_some_and(|p| resolved_path.starts_with(&format!("{p}.")));
        let resolved_exists = resolved_path != raw
            && (self
                .memory
                .keys()
                .any(|k| k == &resolved_path || k.starts_with(&resolved_dot))
                || self
                    .funcs
                    .module_funcs
                    .keys()
                    .any(|(m, _)| m == &resolved_path)
                || self
                    .local_module_funcs
                    .keys()
                    .any(|(m, _)| m == &resolved_path));
        if resolved_exists
            || (is_file_boundary_target
                && (selector == "restore" || self.funcs.has_any_global(selector)))
        {
            return Ok(resolved_path);
        }
            if raw == "mutonse"
                || raw == "this"
                || self.engine_prefix.as_deref() == Some(raw.as_str())
                || self.funcs.natives.get(&raw, selector).is_some()
                || self.funcs.wasm_plugins.contains_key(&raw)
                || self.find_grpc_plugin(&raw).is_some()
                || ((selector == "restore"
                    || qualifier.is_some()
                    || self.funcs.has_any_global(selector))
                    && !self.memory.contains_key(&resolved_path))
                || self
                    .memory
                    .keys()
                    .any(|k| k == &raw || k.starts_with(&raw_dot))
            {
                return Ok(raw);
            }
        }
        Ok(resolved_path)
    }

    fn dispatch_message(
        &mut self,
        target_path: &str,
        qualifier: Option<&[String]>,
        selector: &str,
        args: &[Value],
    ) -> Result<Value, RuntimeError> {
        let prefix = if target_path == "this" {
            self.engine_prefix
                .clone()
                .unwrap_or_else(|| "mutonse".to_string())
        } else {
            target_path.to_string()
        };

        // Explicit qualified call (`target:ns.path.selector(args...)`):
        // Directly invokes the specified boundary without implicit search or network broadcast.
        if let Some(q_parts) = qualifier {
            let qual_ns = q_parts.join(".");
            if let Some(func) = self.funcs.find_qualified(&qual_ns, selector) {
                if let Some(contract_path) = &func.target_contract {
                    self.verify_contract(&prefix, contract_path)?;
                }
                let alias = func.target_param.clone();
                let origin = self
                    .funcs
                    .module_func_origins
                    .get(&(qual_ns.clone(), selector.to_string()))
                    .or_else(|| self.funcs.script_func_origins.get(selector))
                    .map(|s| s.as_str());
                return self.invoke_func(&func, Some((alias, prefix)), origin, args);
            }
            if let Some(native_fn) = self.funcs.natives.get(&qual_ns, selector) {
                return native_fn(args);
            }
            if let Some(wasm_plugin) = self.funcs.wasm_plugins.get(&qual_ns) {
                return wasm_plugin.call(&self.engine_id, &prefix, selector, args);
            }
            if let Some((endpoint, _)) = self.find_grpc_plugin(&qual_ns) {
                return crate::mesh::call_remote_message_blocking(
                    endpoint,
                    self.engine_id.clone(),
                    prefix,
                    selector.to_string(),
                    args.to_vec(),
                )
                .map_err(RuntimeError::new);
            }
            return Err(RuntimeError::with_code(
                "message.unknown",
                format!("qualified message ':{qual_ns}.{selector}' not found"),
            ));
        }

        // L1: Target-owned members (local dynamic include shadows static registry)
        let l1_key = (prefix.clone(), selector.to_string());
        if let Some(func) = self
            .local_module_funcs
            .get(&l1_key)
            .or_else(|| self.funcs.module_funcs.get(&l1_key))
            .cloned()
        {
            let origin = self
                .local_module_func_origins
                .get(&l1_key)
                .or_else(|| self.funcs.module_func_origins.get(&l1_key))
                .cloned();
            return self.invoke_func(&func, Some((None, prefix)), origin.as_deref(), args);
        }
        if let Some(native_fn) = self.funcs.natives.get(&prefix, selector) {
            return native_fn(args);
        }
        if let Some(wasm_plugin) = self.funcs.wasm_plugins.get(&prefix) {
            return wasm_plugin.call(&self.engine_id, &prefix, selector, args);
        }
        if let Some((endpoint, remote_target)) = self.find_grpc_plugin(&prefix) {
            return crate::mesh::call_remote_message_blocking(
                endpoint,
                self.engine_id.clone(),
                remote_target,
                selector.to_string(),
                args.to_vec(),
            )
            .map_err(RuntimeError::new);
        }

        // L3 (Script-local `func<T>`) > L4 (Imported library `func<T>`, fail-fast on sibling ambiguity)
        if let Some(func) = self
            .funcs
            .resolve_global(selector, &prefix)
            .map_err(|e| RuntimeError::with_code("message.ambiguous", e))?
        {
            if let Some(contract_path) = &func.target_contract {
                self.verify_contract(&prefix, contract_path)?;
            }
            let alias = func.target_param.clone();
            let origin = self
                .funcs
                .script_func_origins
                .get(selector)
                .map(|s| s.as_str());
            return self.invoke_func(&func, Some((alias, prefix)), origin, args);
        }

        // L5: Universal built-in object primitives & stdio messages
        let prefix_dot = format!("{prefix}.");
        match selector {
            "read_line" if target_path == "stdin" || target_path == "muton.stdio" => {
                match self.stdio.read_line()? {
                    Some(line) => Ok(Value::String(line)),
                    None => Ok(Value::String(String::new())),
                }
            }
            "is_eof" if target_path == "stdin" || target_path == "muton.stdio" => {
                Ok(Value::Bool(self.stdio.is_eof()?))
            }
            "lines" if target_path == "stdin" || target_path == "muton.stdio" => {
                let lines = self.stdio.read_all_lines()?;
                Ok(Value::Array(lines.into_iter().map(Value::String).collect()))
            }
            "ls" | "objects" => {
                let keys: Vec<Value> = self
                    .memory
                    .keys()
                    .filter(|k| *k == &prefix || k.starts_with(&prefix_dot))
                    .cloned()
                    .map(Value::String)
                    .collect();
                Ok(Value::Array(keys))
            }
            "count" => {
                let count = self
                    .memory
                    .keys()
                    .filter(|k| *k == &prefix || k.starts_with(&prefix_dot))
                    .count() as i64;
                Ok(Value::Int(count))
            }
            "keys" => {
                let keys: Vec<Value> = self
                    .memory
                    .keys()
                    .filter_map(|k| k.strip_prefix(&prefix_dot))
                    .map(|rel| Value::String(rel.to_string()))
                    .collect();
                Ok(Value::Array(keys))
            }
            "delete" => {
                if prefix == "muton.env" {
                    return Err(RuntimeError::with_code(
                        "access.readonly",
                        "muton.env is a read-only OS environment boundary",
                    ));
                }
                let key = match args.first() {
                    Some(Value::String(s)) => s.as_str(),
                    _ => {
                        return Err(RuntimeError::with_code(
                            "type.mismatch",
                            ":delete expects a string key argument",
                        ))
                    }
                };
                let full_key = format!("{prefix}.{key}");
                self.check_writable(&full_key)?;
                if self.funcs.contract_protected_fields.contains_key(&full_key) {
                    return Err(RuntimeError::with_code(
                        "contract.violation",
                        format!(
                            "ContractViolation: cannot delete required contract field '{full_key}' (ADR-016)"
                        ),
                    ));
                }
                let removed = self.memory.remove(&full_key).is_some();
                if removed {
                    self.mutated_paths.remove(&full_key);
                    self.deleted_paths.insert(full_key);
                }
                Ok(Value::Bool(removed))
            }
            "len" => match self.memory.get(&prefix) {
                Some(Value::Array(items)) => Ok(Value::Int(items.len() as i64)),
                Some(Value::String(s)) => Ok(Value::Int(s.chars().count() as i64)),
                _ => {
                    let count = self
                        .memory
                        .keys()
                        .filter(|k| k.starts_with(&prefix_dot))
                        .count() as i64;
                    Ok(Value::Int(count))
                }
            },
            "push" => {
                let item = args
                    .first()
                    .cloned()
                    .ok_or_else(|| {
                        RuntimeError::with_code("call.arity_mismatch", ":push expects 1 argument")
                    })?;
                match self.memory.get_mut(&prefix) {
                    Some(Value::Array(items)) => {
                        items.push(item);
                        let new_len = items.len() as i64;
                        self.mutated_paths.insert(prefix);
                        Ok(Value::Int(new_len))
                    }
                    _ => Err(RuntimeError::with_code(
                        "type.mismatch",
                        format!("':push' target '{prefix}' is not an array"),
                    )),
                }
            }
            "serialize" => crate::serializer::serialize_object(&self.memory, &prefix, args)
                .map_err(RuntimeError::new),
            "restore" => {
                self.check_writable(&prefix)?;
                let restored = crate::serializer::restore_object(&prefix, args)
                    .map_err(RuntimeError::new)?;
                let count = restored.len() as i64;
                for (full_path, val) in restored {
                    self.check_writable(&full_path)?;
                    self.memory.insert(full_path.clone(), val);
                    self.mutated_paths.insert(full_path);
                }
                Ok(Value::Int(count))
            }
            "freeze" => {
                self.frozen_paths.insert(prefix);
                self.frozen_changed = true;
                Ok(Value::Bool(true))
            }
            "unfreeze" => {
                if crate::object_graph::path_or_ancestor_in(&self.const_paths, &prefix) {
                    return Err(RuntimeError::with_code(
                        "access.readonly",
                        format!("cannot unfreeze const object '{prefix}'"),
                    ));
                }
                self.frozen_paths.remove(&prefix);
                self.frozen_changed = true;
                Ok(Value::Bool(true))
            }
            "is_frozen" => Ok(Value::Bool(crate::object_graph::path_or_ancestor_in(
                &self.frozen_paths,
                &prefix,
            ))),
            "ir" => match self.funcs.ir_for_boundary(&prefix, &self.engine_id) {
                Some(ir) => Ok(Value::String(format!("{ir}"))),
                None => {
                    if is_engine_target(&prefix, &self.engine_id) {
                        Ok(Value::String("(no IR yet)".to_string()))
                    } else {
                        Ok(Value::String(format!("(no IR for boundary '{prefix}')")))
                    }
                }
            },
            "uml" => {
                let (kind, format) = parse_uml_args(args)?;
                match kind {
                    UmlKind::Object => {
                        if let Some(diagram) = render_runtime_object_uml(
                            &self.memory,
                            self.funcs,
                            &prefix,
                            &self.engine_id,
                            format,
                        ) {
                            Ok(Value::String(diagram))
                        } else if let Some(ir) = self.funcs.ir_for_boundary(&prefix, &self.engine_id) {
                            Ok(Value::String(generate_uml(&ir, kind, format)))
                        } else if is_engine_target(&prefix, &self.engine_id) {
                            Ok(Value::String("(no objects or IR yet)".to_string()))
                        } else {
                            Ok(Value::String(format!(
                                "(no objects or IR for boundary '{prefix}')"
                            )))
                        }
                    }
                    UmlKind::Sequence | UmlKind::Dag => {
                        match self.funcs.ir_for_boundary(&prefix, &self.engine_id) {
                            Some(ir) => Ok(Value::String(generate_uml(&ir, kind, format))),
                            None => {
                                if is_engine_target(&prefix, &self.engine_id) {
                                    Ok(Value::String("(no IR yet)".to_string()))
                                } else {
                                    Ok(Value::String(format!("(no IR for boundary '{prefix}')")))
                                }
                            }
                        }
                    }
                }
            }
            "id" if is_engine_target(&prefix, &self.engine_id) => {
                Ok(Value::String(self.engine_id.clone()))
            }
            "integer" | "float" | "string" | "bool" | "array" | "accessor"
                if args.is_empty() =>
            {
                if let Some(val) = self.memory.get(&prefix) {
                    val.cast_to(selector)
                        .map_err(|e| RuntimeError::with_code("type.mismatch", e))
                } else {
                    Err(RuntimeError::with_code(
                        "type.mismatch",
                        format!(
                            "cannot convert memory space '{target_path}' to '{selector}' (no scalar value and no L1 'func {selector}' override)"
                        ),
                    ))
                }
            }
            other => {
                let short = target_path.rsplit('.').next().unwrap_or(target_path);
                let candidates = self.suggest_sibling_paths(short);
                let err = RuntimeError::with_code(
                    "message.unknown",
                    format!("unknown message ':{other}' for memory space '{target_path}'"),
                );
                if candidates.len() == 1 {
                    Err(err.with_hint(format!(
                        "did you mean '{}:{other}'?",
                        candidates[0]
                    )))
                } else if candidates.len() > 1 {
                    Err(err.with_hint(format!(
                        "found in other namespace(s): {} — specify a fully qualified name",
                        candidates.join(", ")
                    )))
                } else {
                    Err(err)
                }
            }
        }
    }

    fn find_grpc_plugin(&self, target_path: &str) -> Option<(String, String)> {
        if let Some(ep) = self.funcs.grpc_plugins.get(target_path) {
            return Some((ep.clone(), target_path.to_string()));
        }
        // Check mounted peer or plugin prefix (e.g. `mutonse.<peer_id>.SampleA` -> `SampleA`)
        for (ns, ep) in &self.funcs.grpc_plugins {
            let ns_dot = format!("{ns}.");
            if let Some(rest) = target_path.strip_prefix(&ns_dot) {
                return Some((ep.clone(), rest.to_string()));
            }
        }
        None
    }

    fn verify_contract(
        &self,
        target_path: &str,
        contract_path: &[String],
    ) -> Result<(), RuntimeError> {
        verify_contract_against(
            self.funcs,
            &self.memory,
            &self.const_paths,
            target_path,
            contract_path,
            true,
        )
    }

    fn invoke_func(
        &mut self,
        func: &FuncDecl,
        target_binding: Option<(Option<String>, String)>,
        origin_boundary: Option<&str>,
        args: &[Value],
    ) -> Result<Value, RuntimeError> {
        if args.len() != func.params.len() {
            return Err(RuntimeError::with_code(
                "call.arity_mismatch",
                format!(
                    "func '{}' expected {} argument(s), got {}",
                    func.name,
                    func.params.len(),
                args.len()
            )));
        }

        let mut child_memory = self.memory.clone();
        let child_external_name_map = if let Some(origin) = origin_boundary {
            build_static_name_map(
                &self.memory,
                &self.engine_id,
                origin,
                &self.funcs.engine_roots,
            )
        } else {
            self.external_name_map.clone()
        };
        let mut child_name_map = child_external_name_map.clone();
        let mut child_type_constraints = HashMap::new();
        for (param, val) in func.params.iter().zip(args.iter()) {
            let local_key = format!("__arg.{}", param.name);
            if let Some(hint) = &param.type_hint {
                let expected = hint.join(".");
                if !value_matches_type(val, &expected) {
                    return Err(RuntimeError::with_code(
                        "type.mismatch",
                        format!(
                            "TypeError: parameter '{}' of func '{}' expects type '{}', got {:?} (implicit conversion is forbidden; use ':{}')",
                            param.name, func.name, expected, val, expected
                        ),
                    ));
                }
                child_type_constraints.insert(local_key.clone(), expected);
            }
            child_name_map.insert(param.name.clone(), local_key.clone());
            child_memory.insert(local_key, val.clone());
        }

        let (target_alias, module_scope) = match target_binding {
            Some((Some(alias), path)) => (Some((alias, path)), None),
            Some((None, path)) => (None, Some(path)),
            None => (None, None),
        };

        let mut child = ExecContext {
            memory: child_memory,
            name_map: child_name_map,
            external_name_map: child_external_name_map,
            in_func: true,
            in_nested_block: false,
            origin_boundary: origin_boundary
                .map(|s| s.to_string())
                .or_else(|| self.origin_boundary.clone()),
            include_base_dir: self.include_base_dir.clone(),
            local_module_funcs: self.local_module_funcs.clone(),
            local_module_func_origins: self.local_module_func_origins.clone(),
            local_loaded_includes: self.local_loaded_includes.clone(),
            target_alias,
            module_scope,
            funcs: self.funcs,
            stdio: self.stdio,
            engine_id: self.engine_id.clone(),
            engine_prefix: self.engine_prefix.clone(),
            stdout: String::new(),
            stderr: String::new(),
            last_expr_value: None,
            mutated_paths: BTreeSet::new(),
            deleted_paths: BTreeSet::new(),
            const_paths: self.const_paths.clone(),
            pending_consts: BTreeSet::new(),
            type_constraints: child_type_constraints,
            frozen_paths: self.frozen_paths.clone(),
            frozen_changed: false,
            eof_hit: false,
        };

        let mut ret_val: Option<Value> = None;
        for stmt in &func.body {
            match child.exec_stmt(stmt)? {
                ControlFlow::Normal => {}
                ControlFlow::Return(v) => {
                    ret_val = Some(v);
                    break;
                }
                ControlFlow::Break | ControlFlow::Continue | ControlFlow::Eof => break,
            }
        }

        // Propagate stdout/stderr and non-argument mutations/deletions/freeze state back to caller context
        self.stdout.push_str(&child.stdout);
        self.stderr.push_str(&child.stderr);
        if child.frozen_changed {
            self.frozen_paths = child.frozen_paths;
            self.frozen_changed = true;
        }
        for mutated in child.mutated_paths {
            if !mutated.starts_with("__arg.") {
                if let Some(val) = child.memory.get(&mutated) {
                    self.memory.insert(mutated.clone(), val.clone());
                    self.deleted_paths.remove(&mutated);
                    self.mutated_paths.insert(mutated);
                }
            }
        }
        for deleted in child.deleted_paths {
            if !deleted.starts_with("__arg.") {
                self.memory.remove(&deleted);
                self.mutated_paths.remove(&deleted);
                self.deleted_paths.insert(deleted);
            }
        }
        for (k, f) in child.local_module_funcs {
            if !k.0.starts_with("__arg.") {
                self.local_module_funcs.insert(k, f);
            }
        }
        for (k, orig) in child.local_module_func_origins {
            if !k.0.starts_with("__arg.") {
                self.local_module_func_origins.insert(k, orig);
            }
        }
        for (k, v) in child.local_loaded_includes {
            if !k.starts_with("__arg.") {
                self.local_loaded_includes.insert(k, v);
            }
        }

        let result = ret_val.unwrap_or(Value::Void);
        if let Some(ret_ty) = &func.return_type {
            let expected = ret_ty.join(".");
            if !value_matches_type(&result, &expected) {
                return Err(RuntimeError::with_code(
                    "type.mismatch",
                    format!(
                        "TypeError: func '{}' return value expects type '{}', got {:?} (ADR-016)",
                        func.name, expected, result
                    ),
                ));
            }
        }
        Ok(result)
    }
}

fn func_matches_contract(
    f: &FuncDecl,
    param_count: usize,
    param_types: &[Option<Vec<String>>],
    return_type: &Option<Vec<String>>,
) -> bool {
    if f.params.len() != param_count {
        return false;
    }
    for (expected_opt, actual_param) in param_types.iter().zip(f.params.iter()) {
        if let Some(expected) = expected_opt {
            if actual_param.type_hint.as_ref() != Some(expected) {
                return false;
            }
        }
    }
    if let Some(expected_ret) = return_type {
        if f.return_type.as_ref() != Some(expected_ret) {
            return false;
        }
    }
    true
}

/// Verify structural contract satisfaction against a memory + const snapshot (ADR-016).
/// - `allow_extensions = false`: L1 + L5 only (used for `obj : Contract { ... }` declarations).
/// - `allow_extensions = true`: L1..L5 (used for `func f<T : Contract>` generic constraints).
pub(crate) fn verify_contract_against(
    funcs: &FuncRegistry,
    memory: &BTreeMap<String, Value>,
    const_paths: &BTreeSet<String>,
    target_path: &str,
    contract_path: &[String],
    allow_extensions: bool,
) -> Result<(), RuntimeError> {
    let contract_name = contract_path.join(".");
    let contract = funcs.contracts.get(&contract_name).ok_or_else(|| {
        RuntimeError::with_code(
            "contract.violation",
            format!("ContractViolation: unknown contract '{contract_name}'"),
        )
    })?;

    for member in &contract.members {
        match member {
            ContractMember::Var {
                is_const,
                name,
                type_hint,
                ..
            } => {
                let full_field = format!("{target_path}.{name}");
                let val = memory.get(&full_field).ok_or_else(|| {
                    RuntimeError::with_code(
                        "contract.violation",
                        format!(
                            "ContractViolation: '{target_path}' does not satisfy contract '{contract_name}' (missing {} '{name}')",
                            if *is_const { "const" } else { "var" }
                        ),
                    )
                })?;
                let field_is_const =
                    crate::object_graph::path_or_ancestor_in(const_paths, &full_field);
                if *is_const && !field_is_const {
                    return Err(RuntimeError::with_code(
                        "contract.violation",
                        format!(
                            "ContractViolation: '{full_field}' must be 'const' to satisfy contract '{contract_name}' (ADR-016)"
                        ),
                    ));
                }
                if !*is_const && field_is_const {
                    return Err(RuntimeError::with_code(
                        "contract.violation",
                        format!(
                            "ContractViolation: '{full_field}' is 'const', but contract '{contract_name}' requires mutable 'var' (ADR-016)"
                        ),
                    ));
                }
                if let Some(hint) = type_hint {
                    let expected = hint.join(".");
                    if !value_matches_type(val, &expected) {
                        return Err(RuntimeError::with_code(
                            "contract.violation",
                            format!(
                                "ContractViolation: '{full_field}' does not match contract '{contract_name}' (expected type '{expected}', found {val:?})"
                            ),
                        ));
                    }
                }
            }
            ContractMember::Func {
                name,
                param_count,
                param_types,
                return_type,
                ..
            } => {
                let has_mod = funcs
                    .module_funcs
                    .get(&(target_path.to_string(), name.clone()))
                    .is_some_and(|f| {
                        func_matches_contract(f, *param_count, param_types, return_type)
                    });
                let has_global = allow_extensions
                    && (funcs.script_funcs.get(name).is_some_and(|f| {
                        f.target_param.is_some()
                            && func_matches_contract(f, *param_count, param_types, return_type)
                    }) || funcs.imported_funcs.get(name).is_some_and(|origins| {
                        origins.values().any(|f| {
                            f.target_param.is_some()
                                && func_matches_contract(f, *param_count, param_types, return_type)
                        })
                    }));
                let has_builtin = matches!(
                    (name.as_str(), *param_count),
                    (
                        "ls" | "objects"
                            | "count"
                            | "keys"
                            | "len"
                            | "serialize"
                            | "freeze"
                            | "unfreeze"
                            | "is_frozen",
                        0
                    ) | ("delete" | "push" | "restore", 1)
                );
                if !has_mod && !has_global && !has_builtin {
                    return Err(RuntimeError::with_code(
                        "contract.violation",
                        format!(
                            "ContractViolation: '{target_path}' does not satisfy contract '{contract_name}' (missing or incompatible func ':{name}' with {param_count} arg(s))"
                        ),
                    ));
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn value_matches_type(val: &Value, expected: &str) -> bool {
    if matches!(val, Value::Void) {
        return false;
    }
    match expected {
        "integer" => matches!(val, Value::Int(_)),
        "float" => matches!(val, Value::Float(_)),
        "string" => matches!(val, Value::String(s) if s != crate::native::JSON_NULL_SENTINEL),
        "bool" => matches!(val, Value::Bool(_)),
        "array" => matches!(val, Value::Array(_)),
        _ => true,
    }
}

fn is_stream_chain(expr: &Expr, stream_name: &str) -> bool {
    match &expr.kind {
        ExprKind::Ident(n) => n == stream_name,
        ExprKind::Binary {
            op: BinaryOp::StreamOut,
            left,
            ..
        } => is_stream_chain(left, stream_name),
        _ => false,
    }
}

fn literal_to_value(lit: &Literal) -> Value {
    match lit {
        Literal::Int(v) => Value::Int(*v),
        Literal::Float(v) => Value::Float(*v),
        Literal::String(s) => Value::String(s.clone()),
        Literal::Bool(b) => Value::Bool(*b),
    }
}

fn extract_member_chain(expr: &Expr) -> Option<Vec<String>> {
    match &expr.kind {
        ExprKind::Ident(name) => Some(vec![name.clone()]),
        ExprKind::Member { target, field } => {
            let mut chain = extract_member_chain(target)?;
            chain.push(field.clone());
            Some(chain)
        }
        _ => None,
    }
}

fn eval_binary(op: BinaryOp, left: Value, right: Value) -> Result<Value, RuntimeError> {
    match op {
        BinaryOp::Add => match (left, right) {
            (Value::Int(a), Value::Int(b)) => a.checked_add(b).map(Value::Int).ok_or_else(|| {
                RuntimeError::with_code(
                    "math.overflow",
                    format!("integer overflow in {a} + {b}"),
                )
            }),
            (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a + b)),
            (Value::Int(a), Value::Float(b)) => Ok(Value::Float(a as f64 + b)),
            (Value::Float(a), Value::Int(b)) => Ok(Value::Float(a + b as f64)),
            (Value::String(a), Value::String(b)) => Ok(Value::String(a + &b)),
            (l, r) => Err(RuntimeError::with_code(
                "type.mismatch",
                format!("cannot add {l:?} and {r:?}"),
            )),
        },
        BinaryOp::Sub => match (left, right) {
            (Value::Int(a), Value::Int(b)) => a.checked_sub(b).map(Value::Int).ok_or_else(|| {
                RuntimeError::with_code(
                    "math.overflow",
                    format!("integer overflow in {a} - {b}"),
                )
            }),
            (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a - b)),
            (Value::Int(a), Value::Float(b)) => Ok(Value::Float(a as f64 - b)),
            (Value::Float(a), Value::Int(b)) => Ok(Value::Float(a - b as f64)),
            (l, r) => Err(RuntimeError::with_code(
                "type.mismatch",
                format!("cannot subtract {l:?} and {r:?}"),
            )),
        },
        BinaryOp::Mul => match (left, right) {
            (Value::Int(a), Value::Int(b)) => a.checked_mul(b).map(Value::Int).ok_or_else(|| {
                RuntimeError::with_code(
                    "math.overflow",
                    format!("integer overflow in {a} * {b}"),
                )
            }),
            (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a * b)),
            (Value::Int(a), Value::Float(b)) => Ok(Value::Float(a as f64 * b)),
            (Value::Float(a), Value::Int(b)) => Ok(Value::Float(a * b as f64)),
            (l, r) => Err(RuntimeError::with_code(
                "type.mismatch",
                format!("cannot multiply {l:?} and {r:?}"),
            )),
        },
        BinaryOp::Div => match (left, right) {
            (Value::Int(_), Value::Int(0)) => {
                Err(RuntimeError::with_code("math.division_by_zero", "division by zero"))
            }
            (Value::Int(a), Value::Int(b)) => a.checked_div(b).map(Value::Int).ok_or_else(|| {
                RuntimeError::with_code(
                    "math.overflow",
                    format!("integer overflow in {a} / {b}"),
                )
            }),
            (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a / b)),
            (Value::Int(a), Value::Float(b)) => Ok(Value::Float(a as f64 / b)),
            (Value::Float(a), Value::Int(b)) => Ok(Value::Float(a / b as f64)),
            (l, r) => Err(RuntimeError::with_code(
                "type.mismatch",
                format!("cannot divide {l:?} and {r:?}"),
            )),
        },
        BinaryOp::Mod => match (left, right) {
            (Value::Int(_), Value::Int(0)) => {
                Err(RuntimeError::with_code("math.division_by_zero", "modulo by zero"))
            }
            (Value::Int(a), Value::Int(b)) => a.checked_rem(b).map(Value::Int).ok_or_else(|| {
                RuntimeError::with_code(
                    "math.overflow",
                    format!("integer overflow in {a} % {b}"),
                )
            }),
            (l, r) => Err(RuntimeError::with_code(
                "type.mismatch",
                format!("cannot mod {l:?} and {r:?}"),
            )),
        },
        BinaryOp::Shl => match (left, right) {
            (Value::Int(a), Value::Int(b)) => {
                if !(0..64).contains(&b) {
                    Err(RuntimeError::with_code(
                        "math.overflow",
                        format!("integer shift overflow in {a} <<< {b} (shift count must be in 0..64)"),
                    ))
                } else {
                    Ok(Value::Int(a << (b as u32)))
                }
            }
            (l, r) => Err(RuntimeError::with_code(
                "type.mismatch",
                format!("cannot shift-left {l:?} and {r:?}"),
            )),
        },
        BinaryOp::Shr => match (left, right) {
            (Value::Int(a), Value::Int(b)) => {
                if !(0..64).contains(&b) {
                    Err(RuntimeError::with_code(
                        "math.overflow",
                        format!("integer shift overflow in {a} >>> {b} (shift count must be in 0..64)"),
                    ))
                } else {
                    Ok(Value::Int(a >> (b as u32)))
                }
            }
            (l, r) => Err(RuntimeError::with_code(
                "type.mismatch",
                format!("cannot shift-right {l:?} and {r:?}"),
            )),
        },
        BinaryOp::Eq => Ok(Value::Bool(values_equal(&left, &right))),
        BinaryOp::Ne => Ok(Value::Bool(!values_equal(&left, &right))),
        BinaryOp::Lt => compare_ord(left, right, |o| o.is_lt()),
        BinaryOp::Le => compare_ord(left, right, |o| o.is_le()),
        BinaryOp::Gt => compare_ord(left, right, |o| o.is_gt()),
        BinaryOp::Ge => compare_ord(left, right, |o| o.is_ge()),
        BinaryOp::And => {
            let l = expect_bool(&left, "operator '&&'")?;
            let r = expect_bool(&right, "operator '&&'")?;
            Ok(Value::Bool(l && r))
        }
        BinaryOp::Or => {
            let l = expect_bool(&left, "operator '||'")?;
            let r = expect_bool(&right, "operator '||'")?;
            Ok(Value::Bool(l || r))
        }
        BinaryOp::StreamOut | BinaryOp::Pipe => {
            Err(RuntimeError::new("stream/pipeline operator must be evaluated directly"))
        }
    }
}

fn expect_bool(val: &Value, context: &str) -> Result<bool, RuntimeError> {
    match val {
        Value::Bool(b) => Ok(*b),
        other => Err(RuntimeError::with_code(
            "type.mismatch",
            format!(
                "TypeError: {context} expects bool, got {other:?} (implicit truthy conversion is forbidden)"
            ),
        )),
    }
}

fn values_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Int(a), Value::Float(b)) => (*a as f64) == *b,
        (Value::Float(a), Value::Int(b)) => *a == (*b as f64),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| values_equal(x, y))
        }
        _ => left == right,
    }
}

fn compare_ord<F: FnOnce(std::cmp::Ordering) -> bool>(
    left: Value,
    right: Value,
    pred: F,
) -> Result<Value, RuntimeError> {
    let ord = match (left, right) {
        (Value::Int(a), Value::Int(b)) => a.cmp(&b),
        (Value::Float(a), Value::Float(b)) => a
            .partial_cmp(&b)
            .ok_or_else(|| {
                RuntimeError::with_code("math.invalid_comparison", "cannot compare NaN")
            })?,
        (Value::Int(a), Value::Float(b)) => (a as f64)
            .partial_cmp(&b)
            .ok_or_else(|| {
                RuntimeError::with_code("math.invalid_comparison", "cannot compare NaN")
            })?,
        (Value::Float(a), Value::Int(b)) => a
            .partial_cmp(&(b as f64))
            .ok_or_else(|| {
                RuntimeError::with_code("math.invalid_comparison", "cannot compare NaN")
            })?,
        (Value::String(a), Value::String(b)) => a.cmp(&b),
        (l, r) => {
            return Err(RuntimeError::with_code(
                "type.mismatch",
                format!("cannot compare {l:?} and {r:?}"),
            ))
        }
    };
    Ok(Value::Bool(pred(ord)))
}

fn is_engine_target(target: &str, engine_id: &str) -> bool {
    target == "mutonse"
        || target.is_empty()
        || target == engine_id
        || target == format!("mutonse.{engine_id}")
}

fn is_introspection_only_ir(ir: &IrProgram) -> bool {
    if !ir.modules.is_empty()
        || !ir.funcs.is_empty()
        || !ir.contracts.is_empty()
        || !ir.imports.is_empty()
        || ir.blocks.len() != 1
    {
        return false;
    }
    let body = &ir.blocks[0].body;
    if body.len() != 1 {
        return false;
    }
    matches!(
        &body[0],
        Stmt::Expr {
            expr: Expr {
                kind: ExprKind::Message { selector, .. },
                ..
            },
            ..
        } if selector == "ir" || selector == "uml"
    )
}

fn parse_uml_args(args: &[Value]) -> Result<(UmlKind, UmlFormat), RuntimeError> {
    let kind = match args.first() {
        None => UmlKind::Object,
        Some(Value::String(s)) => match s.as_str() {
            "object" => UmlKind::Object,
            "sequence" => UmlKind::Sequence,
            "dag" => UmlKind::Dag,
            other => {
                return Err(RuntimeError::new(format!(
                    "unknown UML kind '{other}' (expected object|sequence|dag)"
                )))
            }
        },
        Some(other) => {
            return Err(RuntimeError::with_code(
                "type.mismatch",
                format!(":uml kind argument must be a string, got {other}"),
            ))
        }
    };
    let format = match args.get(1) {
        None => UmlFormat::Mermaid,
        Some(Value::String(s)) => match s.as_str() {
            "mermaid" => UmlFormat::Mermaid,
            "plantuml" => UmlFormat::PlantUml,
            other => {
                return Err(RuntimeError::new(format!(
                    "unknown UML format '{other}' (expected mermaid|plantuml)"
                )))
            }
        },
        Some(other) => {
            return Err(RuntimeError::with_code(
                "type.mismatch",
                format!(":uml format argument must be a string, got {other}"),
            ))
        }
    };
    Ok((kind, format))
}

fn sanitize_uml_id(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn value_type_name(val: &Value) -> &'static str {
    match val {
        Value::Int(_) => "Int",
        Value::Float(_) => "Float",
        Value::String(_) => "String",
        Value::Bool(_) => "Bool",
        Value::Array(_) => "Array",
        Value::Void => "Void",
    }
}

fn render_runtime_object_uml(
    memory: &BTreeMap<String, Value>,
    funcs: &FuncRegistry,
    target: &str,
    engine_id: &str,
    format: UmlFormat,
) -> Option<String> {
    use std::fmt::Write;

    let whole_engine = is_engine_target(target, engine_id);
    let target_dot = format!("{target}.");

    // boundary_name -> Vec<(field_name, type_name)>
    let mut fields_by_boundary: BTreeMap<String, Vec<(String, &'static str)>> = BTreeMap::new();
    // boundary_name -> Vec<func_name>
    let mut funcs_by_boundary: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for (path, val) in memory {
        if !whole_engine && path != target && !path.starts_with(&target_dot) {
            continue;
        }
        if let Some((parent, leaf)) = path.rsplit_once('.') {
            fields_by_boundary
                .entry(parent.to_string())
                .or_default()
                .push((leaf.to_string(), value_type_name(val)));
        } else {
            fields_by_boundary
                .entry(path.clone())
                .or_default()
                .push(("value".to_string(), value_type_name(val)));
        }
    }

    for (ns, fname) in funcs.module_funcs.keys() {
        if !whole_engine && ns != target && !ns.starts_with(&target_dot) {
            continue;
        }
        funcs_by_boundary
            .entry(ns.clone())
            .or_default()
            .insert(fname.clone());
    }

    let mut boundaries: BTreeSet<String> = BTreeSet::new();
    boundaries.extend(fields_by_boundary.keys().cloned());
    boundaries.extend(funcs_by_boundary.keys().cloned());

    if boundaries.is_empty() {
        return None;
    }

    let mut out = String::new();
    match format {
        UmlFormat::Mermaid => {
            writeln!(out, "classDiagram").unwrap();
            for b in &boundaries {
                let bid = sanitize_uml_id(b);
                writeln!(out, "    class {bid}[\"{b}\"] {{").unwrap();
                writeln!(out, "        <<boundary>>").unwrap();
                if let Some(fields) = fields_by_boundary.get(b) {
                    for (name, ty) in fields {
                        writeln!(out, "        +{name} : {ty}").unwrap();
                    }
                }
                if let Some(fnames) = funcs_by_boundary.get(b) {
                    for fname in fnames {
                        writeln!(out, "        +:{fname}()").unwrap();
                    }
                }
                writeln!(out, "    }}").unwrap();
            }
            for b in &boundaries {
                if let Some((parent, _)) = b.rsplit_once('.') {
                    if boundaries.contains(parent) {
                        writeln!(
                            out,
                            "    {} *-- {}",
                            sanitize_uml_id(parent),
                            sanitize_uml_id(b)
                        )
                        .unwrap();
                    }
                }
            }
        }
        UmlFormat::PlantUml => {
            writeln!(out, "@startuml").unwrap();
            let title = if whole_engine {
                format!("mutonse.{engine_id}")
            } else {
                target.to_string()
            };
            writeln!(out, "title muton Object Diagram ({title})").unwrap();
            for b in &boundaries {
                let bid = sanitize_uml_id(b);
                writeln!(out, "object \"{b}\" as {bid} <<boundary>> {{").unwrap();
                if let Some(fields) = fields_by_boundary.get(b) {
                    for (name, ty) in fields {
                        writeln!(out, "    {name} : {ty}").unwrap();
                    }
                }
                if let Some(fnames) = funcs_by_boundary.get(b) {
                    for fname in fnames {
                        writeln!(out, "    :{fname}()").unwrap();
                    }
                }
                writeln!(out, "}}").unwrap();
            }
            for b in &boundaries {
                if let Some((parent, _)) = b.rsplit_once('.') {
                    if boundaries.contains(parent) {
                        writeln!(
                            out,
                            "{} *-- {}",
                            sanitize_uml_id(parent),
                            sanitize_uml_id(b)
                        )
                        .unwrap();
                    }
                }
            }
            writeln!(out, "@enduml").unwrap();
        }
    }
    Some(out)
}
