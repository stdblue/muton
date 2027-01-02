use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::fmt;

use muton_lang::ast::*;
use muton_lang::ir::{IrBlock, IrProgram};
use muton_lang::token::Span;
use muton_lang::uml::{generate_uml, UmlFormat, UmlKind};

use crate::native::NativeRegistry;
use crate::stdio::StdioContext;
use crate::key_path::{decode_key, display_path, resolve_key_cow};
use crate::value::{MAX_VALUE_NESTING, TOO_DEEP, Value, array_nesting, visible_text};
use crate::wasm_plugin::WasmPlugin;
use crate::working_memory::WorkingMemory;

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
    /// Full paths of boundaries declared with `name { ... }` (including empty ones), registered
    /// before execution so `o.b = v` can add a member to an empty boundary (ADR-020 4-3).
    pub declared_boundaries: BTreeSet<String>,
    /// Declared types of boundary members (`var s:string = ...`), checked on every write
    /// including from outside the boundary declaration (KNOWN_ISSUES #35).
    pub member_type_constraints: BTreeMap<String, String>,
    /// Fields protected by contracts attached to object declarations (ADR-016):
    /// `full_field_path -> optional required type name` (cannot be `:delete`d; writes checked against type).
    pub contract_protected_fields: BTreeMap<String, Option<String>>,
    /// ADR-022: `const` paths whose marking is deferred until the boundary's synthesized
    /// initializer func (`__boundary_init_<n>`) returns: `(module_path, init_func) -> paths`.
    pub boundary_init_consts: HashMap<(String, String), Vec<String>>,
    /// ADR-022: declared types of boundary members (`var s:string = ...`), checked while the
    /// boundary initializer runs: `(module_path, init_func) -> [(member_path, type)]`.
    pub boundary_init_types: HashMap<(String, String), Vec<(String, String)>>,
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
    /// Whether funcs of this boundary are L3 (REPL and unnamed scripts) rather than L4.
    pub(crate) fn is_script_scope(script_id: &str) -> bool {
        script_id == "repl" || script_id.starts_with("script_")
    }

    /// Register a standalone `func` under its owning boundary (`script_id`).
    pub fn register_standalone(&mut self, origin: &str, func: FuncDecl) {
        if Self::is_script_scope(origin) {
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

    /// Return true if any `FuncRegistry` metadata or definition is owned by `prefix` or `prefix.*`.
    pub fn has_boundary(&self, prefix: &str) -> bool {
        let matches = |p: &str| p == prefix || p.strip_prefix(prefix).is_some_and(|r| r.starts_with('.'));
        self.declared_boundaries.iter().any(|p| matches(p))
            || self.module_funcs.keys().any(|(m, _)| matches(m))
            || self.script_func_origins.values().any(|o| matches(o))
            || self.member_type_constraints.keys().any(|p| matches(p))
            || self.contract_protected_fields.keys().any(|p| matches(p))
            || self.engine_roots.iter().any(|p| matches(p))
            || self.shared_roots.iter().any(|p| matches(p))
    }

    /// Remove and return all definitions and metadata owned by `prefix` or `prefix.*` (ADR-027).
    pub fn extract_boundary_funcs(
        &mut self,
        prefix: &str,
    ) -> crate::object_graph::DisposedBoundaryFuncs {
        let matches = |p: &str| p == prefix || p.strip_prefix(prefix).is_some_and(|r| r.starts_with('.'));
        let mut out = crate::object_graph::DisposedBoundaryFuncs::default();

        let mod_keys: Vec<(String, String)> = self
            .module_funcs
            .keys()
            .filter(|(m, _)| matches(m))
            .cloned()
            .collect();
        for k in mod_keys {
            if let Some(f) = self.module_funcs.remove(&k) {
                out.module_funcs.insert(k, f);
            }
        }
        let mod_origin_keys: Vec<(String, String)> = self
            .module_func_origins
            .keys()
            .filter(|(m, _)| matches(m))
            .cloned()
            .collect();
        for k in mod_origin_keys {
            if let Some(o) = self.module_func_origins.remove(&k) {
                out.module_func_origins.insert(k, o);
            }
        }
        let script_keys: Vec<String> = self
            .script_func_origins
            .iter()
            .filter(|(_, origin)| matches(origin))
            .map(|(name, _)| name.clone())
            .collect();
        for name in script_keys {
            if let Some(origin) = self.script_func_origins.remove(&name) {
                out.script_func_origins.insert(name.clone(), origin);
            }
            if let Some(func) = self.script_funcs.remove(&name) {
                out.script_funcs.insert(name, func);
            }
        }
        let sym_keys: Vec<String> = self
            .script_symbols
            .keys()
            .filter(|k| matches(k))
            .cloned()
            .collect();
        for k in sym_keys {
            if let Some(v) = self.script_symbols.remove(&k) {
                out.script_symbols.insert(k, v);
            }
        }
        let inc_keys: Vec<String> = self
            .loaded_includes
            .keys()
            .filter(|k| matches(k))
            .cloned()
            .collect();
        for k in inc_keys {
            if let Some(v) = self.loaded_includes.remove(&k) {
                out.loaded_includes.insert(k, v);
            }
        }
        self.declared_boundaries.retain(|p| {
            if matches(p) {
                out.declared_boundaries.insert(p.clone());
                false
            } else {
                true
            }
        });
        let type_keys: Vec<String> = self
            .member_type_constraints
            .keys()
            .filter(|p| matches(p))
            .cloned()
            .collect();
        for k in type_keys {
            if let Some(v) = self.member_type_constraints.remove(&k) {
                out.member_type_constraints.insert(k, v);
            }
        }
        let contract_keys: Vec<String> = self
            .contract_protected_fields
            .keys()
            .filter(|p| matches(p))
            .cloned()
            .collect();
        for k in contract_keys {
            if let Some(v) = self.contract_protected_fields.remove(&k) {
                out.contract_protected_fields.insert(k, v);
            }
        }
        self.engine_roots.retain(|p| {
            if matches(p) {
                out.engine_roots.insert(p.clone());
                false
            } else {
                true
            }
        });
        self.shared_roots.retain(|p| {
            if matches(p) {
                out.shared_roots.insert(p.clone());
                false
            } else {
                true
            }
        });
        let ir_keys: Vec<String> = self
            .boundary_irs
            .keys()
            .filter(|p| matches(p))
            .cloned()
            .collect();
        for k in ir_keys {
            if let Some(v) = self.boundary_irs.remove(&k) {
                out.boundary_irs.insert(k, v);
            }
        }
        self.boundary_init_consts.retain(|(m, _), _| !matches(m));
        self.boundary_init_types.retain(|(m, _), _| !matches(m));
        out
    }

    /// Restore definitions and metadata removed by `extract_boundary_funcs` (used on `:undo`).
    pub fn restore_boundary_funcs(&mut self, funcs: crate::object_graph::DisposedBoundaryFuncs) {
        self.module_funcs.extend(funcs.module_funcs);
        self.module_func_origins.extend(funcs.module_func_origins);
        self.script_funcs.extend(funcs.script_funcs);
        self.script_func_origins.extend(funcs.script_func_origins);
        self.script_symbols.extend(funcs.script_symbols);
        self.loaded_includes.extend(funcs.loaded_includes);
        self.declared_boundaries.extend(funcs.declared_boundaries);
        self.member_type_constraints
            .extend(funcs.member_type_constraints);
        self.contract_protected_fields
            .extend(funcs.contract_protected_fields);
        self.engine_roots.extend(funcs.engine_roots);
        self.shared_roots.extend(funcs.shared_roots);
        self.boundary_irs.extend(funcs.boundary_irs);
    }

    /// Resolve an unqualified standalone `func` following L3 (Script) > L4 (Imported).
    /// Fails fast with `AmbiguousMessage` if multiple sibling imported modules define `name`.
    pub fn resolve_global(&self, name: &str, target_hint: &str) -> Result<Option<FuncDecl>, String> {
        self.resolve_global_ref(name, target_hint).map(|o| o.cloned())
    }

    pub fn resolve_global_ref(
        &self,
        name: &str,
        target_hint: &str,
    ) -> Result<Option<&FuncDecl>, String> {
        if let Some(f) = self.script_funcs.get(name) {
            return Ok(Some(f));
        }
        if let Some(origins) = self.imported_funcs.get(name) {
            match origins.len() {
                0 => Ok(None),
                1 => Ok(origins.values().next()),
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
        self.find_qualified_ref(qualifier, selector).cloned()
    }

    /// Look up an explicitly qualified `func` (`qualifier.selector`) by reference.
    pub fn find_qualified_ref(&self, qualifier: &str, selector: &str) -> Option<&FuncDecl> {
        if let Some(f) = self
            .module_funcs
            .get(&(qualifier.to_string(), selector.to_string()))
        {
            return Some(f);
        }
        if qualifier == "script" || qualifier == "repl" {
            if let Some(f) = self.script_funcs.get(selector) {
                return Some(f);
            }
        }
        self.imported_funcs
            .get(selector)
            .and_then(|m| m.get(qualifier))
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
    pub span: Option<Span>,
}

impl RuntimeError {
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = hint.into();
        self
    }

    pub fn with_span(mut self, span: Span) -> Self {
        self.span = Some(span);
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
            span: None,
        }
    }

    /// Error from a JSON / serialized-text reader, with its own code when the input is nested too deep.
    pub fn from_codec(msg: String) -> Self {
        if msg == TOO_DEEP {
            Self::with_code("value.too_deep", msg)
        } else {
            Self::new(msg)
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
            span: None,
        }
    }

    /// Raised by `muton.process:exit`. It is not a failure and no `recover` catches it (ADR-029).
    pub(crate) fn exit(code: i64) -> Self {
        let mut err = Self::with_code(
            EXIT_CODE,
            format!("muton.process:exit({code}) can only end a running script"),
        );
        err.user_code = code;
        err
    }

    pub(crate) fn is_exit(&self) -> bool {
        self.code == EXIT_CODE
    }

    pub fn bailed(user_code: i64, msg: impl Into<String>) -> Self {
        Self {
            code: "user.bailed".to_string(),
            user_code,
            message: msg.into(),
            retryable: false,
            boundary: String::new(),
            hint: String::new(),
            span: None,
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
            span: None,
        }
    }
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(span) = &self.span {
            if span.line > 0 {
                return write!(
                    f,
                    "RuntimeError at {}:{}: {}",
                    span.line, span.column, self.message
                );
            }
        }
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
    pub new_stricts: BTreeSet<String>,
    /// Declared types of file-level variables (`ANY_TYPE` = declared again without a type).
    pub new_types: HashMap<String, String>,
    pub new_module_funcs: HashMap<(String, String), FuncDecl>,
    pub new_module_func_origins: HashMap<(String, String), String>,
    pub new_loaded_includes: HashMap<String, String>,
    /// Set when the block called `muton.process:exit` (ADR-029).
    pub exit_code: Option<i64>,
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
    memory: &WorkingMemory,
    engine_id: &str,
    origin_ns: &str,
    engine_roots: &BTreeSet<String>,
    declared_boundaries: &BTreeSet<String>,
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

    // Step 3: REPL variables & declared boundaries (`mutonse.<engine_id>.repl.<var>`)
    for path in memory
        .keys_with_prefix(&repl_prefix)
        .into_iter()
        .chain(declared_boundaries.iter().cloned())
    {
        if let Some(rest) = path.strip_prefix(&repl_prefix) {
            if let Some((first, _)) = rest.split_once('.') {
                map.entry(first.to_string())
                    .or_insert_with(|| format!("{repl_prefix}{first}"));
            } else if !rest.is_empty() {
                map.entry(rest.to_string()).or_insert(path);
            }
        }
    }

    // Step 2 (higher priority): direct children of the defining file boundary
    for path in memory
        .keys_with_prefix(&origin_dot)
        .into_iter()
        .chain(declared_boundaries.iter().cloned())
    {
        if let Some(rest) = path.strip_prefix(&origin_dot) {
            if let Some((first, _)) = rest.split_once('.') {
                map.insert(first.to_string(), format!("{origin_dot}{first}"));
            } else if !rest.is_empty() {
                map.insert(rest.to_string(), path);
            }
        }
    }

    map
}

/// Directly invoke a message (`target_path:selector(args...)`) on this engine (used by gRPC `CallMessage`).
/// Cooperative yield interval at loop headers (ADR-014, Issue #15).
/// Yields periodically instead of every iteration so long loops stay fast while
/// preventing a single tight loop from permanently monopolizing a thread.
/// Must be a power of two.
const LOOP_YIELD_INTERVAL: usize = 1_024;

#[inline]
fn cooperative_loop_yield(iters: &mut usize) {
    *iters = iters.wrapping_add(1);
    if (*iters & (LOOP_YIELD_INTERVAL - 1)) == 0 {
        std::thread::yield_now();
    }
}

/// Maximum nested `func` call depth on the explicit heap call stack (Issue #12).
/// Prevents unbounded memory growth on infinite recursion while allowing deep recursion
/// (including `d(1000)` and `d(10000)`) without overflowing the OS thread stack.
pub const MAX_CALL_DEPTH: usize = 16_384;

/// `RuntimeError::code` that carries `muton.process:exit` up to the block that runs it.
const EXIT_CODE: &str = "process.exit";

/// Recorded for a variable declared again without a type: it accepts any value.
pub(crate) const ANY_TYPE: &str = "";

fn is_declared_boundary_member(funcs: &FuncRegistry, path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(parent, _)| funcs.declared_boundaries.contains(parent))
}

const ARG_RANGE_START: &str = "__arg.";
const ARG_RANGE_END: &str = "__arg/";

#[derive(Clone)]
enum FuncRef<'f> {
    Borrowed(&'f FuncDecl),
    Owned(std::rc::Rc<FuncDecl>),
}

impl<'f> FuncRef<'f> {
    fn as_decl(&self) -> &FuncDecl {
        match self {
            FuncRef::Borrowed(f) => f,
            FuncRef::Owned(f) => f.as_ref(),
        }
    }
}

/// Snapshot copy of a memory boundary passed by value as a function argument (ADR-012, #16).
/// Preserves the no-reference axiom: mutations inside the callee affect only `__arg.<param>.*`.
#[derive(Debug, Clone)]
struct BoundarySnapshot {
    entries: Vec<(String, Value)>,
    consts: Vec<String>,
}

/// Snapshot item captured by a lightweight lambda expression (ADR-020).
#[derive(Clone)]
enum CapturedItem {
    Value(Value),
    Boundary(BoundarySnapshot),
    /// A callable received as a parameter of the enclosing frame (ADR-020 4-1, 2026-12-20).
    /// Lives only for the lambda call, like the lambda itself.
    Callable(CallableSpec),
}

/// Callable passed in call/message argument position (ADR-020):
/// either a lightweight lambda with explicit snapshot captures or a named `func`.
#[derive(Clone)]
struct CallableSpec {
    func: std::rc::Rc<FuncDecl>,
    captures: Vec<(String, CapturedItem)>,
    origin_boundary: Option<String>,
    is_lambda: bool,
}

fn is_non_clonable_builtin(path: &str) -> bool {
    matches!(
        path,
        "stdin" | "stdout" | "stderr" | "muton.stdio" | "muton.env" | "muton.fs"
    )
}

struct CallSpec<'f> {
    func: FuncRef<'f>,
    target_binding: Option<(Option<String>, String)>,
    origin_boundary: Option<String>,
    captures: Vec<(String, CapturedItem)>,
    is_lambda: bool,
    args: Vec<Value>,
    arg_boundaries: Vec<Option<BoundarySnapshot>>,
    arg_callables: Vec<Option<CallableSpec>>,
}

enum DispatchOutcome<'f> {
    Value(Value),
    Call(CallSpec<'f>),
}

#[derive(Clone)]
struct SavedCallState {
    prev_args: Vec<(String, Value)>,
    /// Caller-frame auto-variable include namespace (`__arg.<name>`) shared with the callee
    /// when calling a func defined by that include (ADR-015 5.6-4).
    shared_include_ns: Option<String>,
    /// Caller-frame function-local include funcs/origins/loaded entries (`__arg.*`), restored on return.
    prev_arg_local_funcs: Vec<((String, String), FuncDecl)>,
    prev_arg_local_func_origins: Vec<((String, String), String)>,
    prev_arg_local_includes: Vec<(String, String)>,
    prev_has_arg_local_funcs: bool,
    prev_local_callables: HashMap<String, CallableSpec>,
    prev_arg_consts: Vec<String>,
    prev_arg_frozens: Vec<String>,
    prev_arg_mutated: Vec<String>,
    prev_arg_deleted: Vec<String>,
    prev_name_map: HashMap<String, String>,
    prev_external_name_map: Option<std::rc::Rc<HashMap<String, String>>>,
    prev_ext_map_valid: bool,
    prev_type_constraints: HashMap<String, String>,
    prev_in_func: bool,
    prev_in_lambda: bool,
    prev_in_nested_block: bool,
    prev_origin_boundary: Option<String>,
    prev_target_alias: Option<(String, String)>,
    prev_module_scope: Option<String>,
    prev_last_expr_value: Option<Value>,
    prev_eof_hit: bool,
    prev_span: Option<Span>,
    /// ADR-022: const paths promoted when this boundary initializer call returns.
    boundary_init_consts: Vec<String>,
}

#[derive(Clone)]
struct RollbackSnapshot {
    memory: WorkingMemory,
    mutated_paths: BTreeSet<String>,
    deleted_paths: BTreeSet<String>,
    frozen_paths: BTreeSet<String>,
    frozen_changed: bool,
    const_paths: BTreeSet<String>,
    name_map: HashMap<String, String>,
    external_name_map: std::rc::Rc<HashMap<String, String>>,
    ext_map_valid: bool,
    type_constraints: HashMap<String, String>,
    in_func: bool,
    in_lambda: bool,
    in_nested_block: bool,
    origin_boundary: Option<String>,
    target_alias: Option<(String, String)>,
    module_scope: Option<String>,
    call_depth: usize,
    local_module_funcs: HashMap<(String, String), FuncDecl>,
    local_module_func_origins: HashMap<(String, String), String>,
    local_loaded_includes: HashMap<String, String>,
    has_arg_local_funcs: bool,
    local_callables: HashMap<String, CallableSpec>,
    eof_hit: bool,
    current_span: Option<Span>,
}

#[derive(Clone)]
enum StmtRef<'a> {
    Borrowed(&'a Stmt),
    Owned(Stmt),
}

impl<'a> StmtRef<'a> {
    fn as_stmt(&self) -> &Stmt {
        match self {
            StmtRef::Borrowed(s) => s,
            StmtRef::Owned(s) => s,
        }
    }
}

#[derive(Clone)]
enum ExprRef<'a> {
    Borrowed(&'a Expr),
    Owned(Expr),
}

impl<'a> ExprRef<'a> {
    fn as_expr(&self) -> &Expr {
        match self {
            ExprRef::Borrowed(e) => e,
            ExprRef::Owned(e) => e,
        }
    }
}

#[derive(Clone)]
enum StmtList<'a> {
    Borrowed(&'a [Stmt]),
    Owned(std::rc::Rc<Vec<Stmt>>),
}

impl<'a> StmtList<'a> {
    fn get(&self, idx: usize) -> Option<StmtRef<'a>> {
        match self {
            StmtList::Borrowed(slice) => slice.get(idx).map(StmtRef::Borrowed),
            StmtList::Owned(vec) => vec.get(idx).cloned().map(StmtRef::Owned),
        }
    }
}

#[derive(Clone)]
enum ExprList<'a> {
    Borrowed(&'a [Expr]),
    Owned(std::rc::Rc<Vec<Expr>>),
}

impl<'a> ExprList<'a> {
    fn get(&self, idx: usize) -> Option<ExprRef<'a>> {
        match self {
            ExprList::Borrowed(slice) => slice.get(idx).map(ExprRef::Borrowed),
            ExprList::Owned(vec) => vec.get(idx).cloned().map(ExprRef::Owned),
        }
    }

    fn len(&self) -> usize {
        match self {
            ExprList::Borrowed(s) => s.len(),
            ExprList::Owned(v) => v.len(),
        }
    }
}

#[derive(Clone)]
enum StreamKind {
    Stdout,
    Stderr,
    Streamable(String),
}

#[derive(Clone)]
enum LoopKind<'a> {
    Loop,
    While { cond: ExprRef<'a> },
    DoWhile { cond: ExprRef<'a> },
    For { cond: Option<ExprRef<'a>>, post: Option<ExprRef<'a>> },
}

fn drain_arg_map(map: &mut WorkingMemory) -> Vec<(String, Value)> {
    if map.is_empty() {
        return Vec::new();
    }
    let entries = map.entries_in_range(ARG_RANGE_START, Some(ARG_RANGE_END));
    if entries.is_empty() {
        return Vec::new();
    }
    for (k, _) in &entries {
        map.remove(k);
    }
    entries
}

fn drain_arg_set(set: &mut BTreeSet<String>) -> Vec<String> {
    if set.is_empty() {
        return Vec::new();
    }
    let keys: Vec<String> = set
        .range::<str, _>((
            std::ops::Bound::Included(ARG_RANGE_START),
            std::ops::Bound::Excluded(ARG_RANGE_END),
        ))
        .cloned()
        .collect();
    for k in &keys {
        set.remove(k);
    }
    keys
}

/// True if `path` is the namespace `ns` itself or lies under it.
fn in_ns(path: &str, ns: &str) -> bool {
    path == ns || (path.len() > ns.len() && path.starts_with(ns) && path.as_bytes()[ns.len()] == b'.')
}

/// Move the entries under `ns` from `drained` back into `map` (they stay visible to the callee).
fn keep_ns_entries(map: &mut WorkingMemory, drained: &mut Vec<(String, Value)>, ns: &str) {
    drained.retain(|(k, v)| {
        if in_ns(k, ns) {
            map.insert(k.clone(), v.clone());
            false
        } else {
            true
        }
    });
}

fn keep_ns_set(set: &mut BTreeSet<String>, drained: &mut Vec<String>, ns: &str) {
    drained.retain(|k| {
        if in_ns(k, ns) {
            set.insert(k.clone());
            false
        } else {
            true
        }
    });
}

fn take_ns_entries(map: &WorkingMemory, ns: &str) -> Vec<(String, Value)> {
    if map.is_empty() {
        return Vec::new();
    }
    map.entries_with_prefix(ns)
        .into_iter()
        .filter(|(k, _)| in_ns(k, ns))
        .collect()
}

fn take_ns_set(set: &BTreeSet<String>, ns: &str) -> Vec<String> {
    if set.is_empty() {
        return Vec::new();
    }
    set.range::<str, _>((std::ops::Bound::Included(ns), std::ops::Bound::Unbounded))
        .take_while(|k| k.starts_with(ns))
        .filter(|k| in_ns(k, ns))
        .cloned()
        .collect()
}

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
    let working_memory = WorkingMemory::from_map(working_copy);
    let external_name_map = std::rc::Rc::new(build_static_name_map(
        &working_memory,
        engine_id,
        &origin_ns,
        &funcs.engine_roots,
        &funcs.declared_boundaries,
    ));
    let mut ctx = ExecContext {
        memory: working_memory,
        name_map: HashMap::new(),
        external_name_map,
        ext_map_valid: true,
        call_depth: 0,
        in_func: false,
        in_lambda: false,
        in_nested_block: false,
        origin_boundary: Some(origin_ns),
        include_base_dir: funcs.active_base_dir.clone(),
        local_module_funcs: HashMap::new(),
        local_module_func_origins: HashMap::new(),
        local_loaded_includes: HashMap::new(),
        has_arg_local_funcs: false,
        local_callables: HashMap::new(),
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
        strict_paths: BTreeSet::new(),
        pending_consts: BTreeSet::new(),
        type_constraints: HashMap::new(),
        frozen_paths: BTreeSet::new(),
        frozen_changed: false,
        eof_hit: false,
        current_span: None,
    };
    let val = match ctx.dispatch_message(target_path, None, selector, args)? {
        DispatchOutcome::Value(v) => v,
        DispatchOutcome::Call(spec) => ctx.run_call_spec(spec)?,
    };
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
    working_copy: Arc<BTreeMap<String, Value>>,
    const_paths: BTreeSet<String>,
    frozen_paths: BTreeSet<String>,
    engine_id: &str,
    funcs: &FuncRegistry,
    stdio: &StdioContext,
) -> Result<BlockExecResult, RuntimeError> {
    let mut working_copy = WorkingMemory::from_arc(working_copy);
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
    for path in working_copy
        .keys_with_prefix(&repl_prefix)
        .into_iter()
        .chain(funcs.declared_boundaries.iter().cloned())
    {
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
                    .or_insert(path);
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
                let exists_in_mem = funcs.declared_boundaries.contains(&full)
                    || working_copy.has_key_or_prefix(&full, &full_dot);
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
        working_copy.entry_or_insert(var.path.clone(), Value::Void);
        if var.is_const {
            pending_consts.insert(var.path.clone());
        }
        if let Some(ty) = &var.explicit_type {
            type_constraints.insert(var.path.clone(), ty.clone());
        } else if funcs.member_type_constraints.contains_key(&var.path)
            && !is_declared_boundary_member(funcs, &var.path)
        {
            // `var t = ...;` declares a file-level variable again, without its old type.
            type_constraints.insert(var.path.clone(), ANY_TYPE.to_string());
        }
    }

    let mut ctx = ExecContext {
        memory: working_copy,
        name_map,
        external_name_map: std::rc::Rc::new(external_name_map),
        ext_map_valid: false,
        call_depth: 0,
        in_func: false,
        in_lambda: false,
        in_nested_block: false,
        origin_boundary: origin_ns,
        include_base_dir: funcs.active_base_dir.clone(),
        local_module_funcs: HashMap::new(),
        local_module_func_origins: HashMap::new(),
        local_loaded_includes: HashMap::new(),
        has_arg_local_funcs: false,
        local_callables: HashMap::new(),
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
        strict_paths: BTreeSet::new(),
        pending_consts,
        type_constraints,
        frozen_paths,
        frozen_changed: false,
        eof_hit: false,
        current_span: None,
    };

    let mut exit_code: Option<i64> = None;
    if block.is_loop {
        // ADR-014: Execute `define` one-time boundary initializations before entering the loop.
        for stmt in &block.define_stmts {
            ctx.exec_block_stmt(stmt, &mut exit_code)?;
        }

        let loop_body = &block.body;
        let mut iters: usize = 0;
        // `const` in the loop body (not in `define`) is a new constant in every iteration.
        let body_consts = ctx.pending_consts.clone();

        while exit_code.is_none() {
            // ADR-014: Single cooperative safepoint at the loop header (immediately after `define`,
            // before each iteration body). Initial entry, back-edges, and all `continue` paths
            // pass through this point. No fixed iteration limit (Issue #15).
            cooperative_loop_yield(&mut iters);
            for p in &body_consts {
                ctx.const_paths.remove(p);
                ctx.pending_consts.insert(p.clone());
            }

            let mut should_break = false;
            for stmt in loop_body {
                match ctx.exec_block_stmt(stmt, &mut exit_code)? {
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
            match ctx.exec_block_stmt(stmt, &mut exit_code)? {
                ControlFlow::Normal => {}
                ControlFlow::Break | ControlFlow::Continue | ControlFlow::Eof | ControlFlow::Return(_) => break,
            }
        }
    }

    // Collect `[out]` paths AND any paths mutated inside invoked `func` bodies
    let mut changes = BTreeMap::new();
    for out_path in block.outputs.iter().chain(ctx.mutated_paths.iter()) {
        if let Some(val) = ctx.memory.get(out_path) {
            // `exit` can end the block before a variable it declares gets its value.
            if exit_code.is_some() && matches!(val, Value::Void) {
                continue;
            }
            changes.insert(out_path.clone(), val.clone());
        }
    }

    // Promote any remaining pending consts (e.g. declared without initializer)
    let mut new_consts = ctx.const_paths.clone();
    if exit_code.is_none() {
        new_consts.extend(ctx.pending_consts);
    }
    // Names local to this block or to a func are free again once it ends.
    let block_dot = format!(".block_{}.", block.id);
    let local: BTreeSet<&String> = block
        .init_vars
        .iter()
        .map(|v| &v.path)
        .filter(|p| p.contains(&block_dot))
        .collect();
    new_consts.retain(|p| !p.starts_with(ARG_RANGE_START) && !local.contains(p));
    ctx.strict_paths.retain(|p| !local.contains(p));
    ctx.type_constraints
        .retain(|p, _| !p.starts_with(ARG_RANGE_START) && !local.contains(p));

    Ok(BlockExecResult {
        changes,
        deleted: ctx.deleted_paths,
        frozen_paths: ctx.frozen_paths,
        frozen_changed: ctx.frozen_changed,
        new_consts,
        new_stricts: ctx.strict_paths,
        new_types: ctx.type_constraints,
        new_module_funcs: ctx.local_module_funcs,
        new_module_func_origins: ctx.local_module_func_origins,
        new_loaded_includes: ctx.local_loaded_includes,
        exit_code,
        stdout: ctx.stdout,
        stderr: ctx.stderr,
        last_expr_value: ctx.last_expr_value,
    })
}


#[derive(Clone)]
enum VarDeclRef<'a> {
    Borrowed(&'a VarDecl),
    Owned(VarDecl),
}

impl<'a> VarDeclRef<'a> {
    fn as_decl(&self) -> &VarDecl {
        match self {
            VarDeclRef::Borrowed(d) => d,
            VarDeclRef::Owned(d) => d,
        }
    }
}

#[derive(Clone)]
enum ElseIfList<'a> {
    Borrowed(&'a [(Expr, Vec<Stmt>)]),
    Owned(std::rc::Rc<Vec<(Expr, Vec<Stmt>)>>),
}

impl<'a> ElseIfList<'a> {
    fn get(&self, idx: usize) -> Option<(ExprRef<'a>, StmtList<'a>)> {
        match self {
            ElseIfList::Borrowed(slice) => slice
                .get(idx)
                .map(|(c, b)| (ExprRef::Borrowed(c), StmtList::Borrowed(b))),
            ElseIfList::Owned(vec) => vec.get(idx).map(|(c, b)| {
                (
                    ExprRef::Owned(c.clone()),
                    StmtList::Owned(std::rc::Rc::new(b.clone())),
                )
            }),
        }
    }
}

#[derive(Clone)]
enum SwitchCaseList<'a> {
    Borrowed(&'a [muton_lang::ast::SwitchCase]),
    Owned(std::rc::Rc<Vec<muton_lang::ast::SwitchCase>>),
}

impl<'a> SwitchCaseList<'a> {
    fn as_slice(&self) -> &[muton_lang::ast::SwitchCase] {
        match self {
            SwitchCaseList::Borrowed(s) => s,
            SwitchCaseList::Owned(v) => v.as_slice(),
        }
    }

    fn body_at(&self, idx: usize) -> StmtList<'a> {
        match self {
            SwitchCaseList::Borrowed(s) => StmtList::Borrowed(&s[idx].body),
            SwitchCaseList::Owned(v) => StmtList::Owned(std::rc::Rc::new(v[idx].body.clone())),
        }
    }
}

#[derive(Clone, Copy)]
enum LoopPhase {
    Cond,
    AfterCond,
    Body,
    DoWhileCond,
    ForPost,
}

enum Frame<'a, 'f> {
    ExecStmts {
        stmts: StmtList<'a>,
        idx: usize,
        skip_define: bool,
    },
    ExecStmt(StmtRef<'a>),
    EvalExpr(ExprRef<'a>),
    CallReturn {
        func_name: String,
        return_type: Option<Vec<String>>,
        saved: Box<SavedCallState>,
    },
    VarDeclNext {
        decl: VarDeclRef<'a>,
        idx: usize,
    },
    VarDeclStore {
        decl: VarDeclRef<'a>,
        idx: usize,
    },
    ExprStmtFinish {
        is_side_effect_only: bool,
    },
    DiscardValue,
    ReplaceTopValue(Value),
    IfBranch {
        cond_label: &'static str,
        then_body: StmtList<'a>,
        else_ifs: ElseIfList<'a>,
        else_body: Option<StmtList<'a>>,
        elif_idx: usize,
    },
    SwitchMatch {
        cases: SwitchCaseList<'a>,
        default: Option<StmtList<'a>>,
    },
    SwitchBody,
    ReturnFinish,
    BailEval {
        second_arg: Option<ExprRef<'a>>,
        first_val: Option<Value>,
    },
    ConditionCheck,
    LoopStep {
        body: StmtList<'a>,
        iters: usize,
        kind: LoopKind<'a>,
        phase: LoopPhase,
    },
    ForEachIter {
        ident: String,
        body: StmtList<'a>,
    },
    ForEachStep {
        ident: String,
        elements: Value,
        idx: usize,
        body: StmtList<'a>,
        prev_map: Option<String>,
    },
    TryStart {
        body: StmtList<'a>,
        err_var: Option<String>,
        recover_body: Option<StmtList<'a>>,
    },
    TryAttempt {
        body: StmtList<'a>,
        err_var: Option<String>,
        recover_body: Option<StmtList<'a>>,
        attempt: i64,
        max_attempts: i64,
        snapshot: Box<RollbackSnapshot>,
    },
    RecoverScope {
        prev_binding: Option<(String, String, bool, Option<String>)>,
    },
    PipeRecover {
        err_var: Option<String>,
        recover_body: StmtList<'a>,
        snapshot: Box<RollbackSnapshot>,
    },
    PipeRecoverFinish {
        prev_last: Option<Value>,
    },
    ArrayElem {
        elems: ExprList<'a>,
        idx: usize,
        values: Vec<Value>,
    },
    AssignKey {
        op: AssignOp,
        base: String,
        value: ExprRef<'a>,
    },
    AssignRhs {
        op: AssignOp,
        path: String,
    },
    StreamOutLeft {
        kind: StreamKind,
        right: ExprRef<'a>,
    },
    StreamOutRight {
        kind: StreamKind,
    },
    PipeStdout {
        is_stderr: bool,
    },
    PipeMsg {
        target: ExprRef<'a>,
        qualifier: Option<Vec<String>>,
        selector: String,
        args: ExprList<'a>,
    },
    PipeCall {
        func: &'f FuncDecl,
        origin: Option<String>,
        args: ExprList<'a>,
    },
    PipeFuncSingle {
        func_name: String,
    },
    PipeStreamable {
        target_path: String,
    },
    BinaryAndRight {
        right: ExprRef<'a>,
    },
    BinaryAndFinish,
    BinaryOrRight {
        right: ExprRef<'a>,
    },
    BinaryOrFinish,
    BinaryRight {
        op: BinaryOp,
        right: ExprRef<'a>,
    },
    BinaryFinish {
        op: BinaryOp,
    },
    UnaryFinish {
        op: UnaryOp,
    },
    IndexAfterKey {
        target: ExprRef<'a>,
    },
    IndexAfterArr {
        idx_val: Value,
    },
    CallArgs {
        func: FuncRef<'f>,
        target_binding: Option<(Option<String>, String)>,
        origin: Option<String>,
        captures: Vec<(String, CapturedItem)>,
        is_lambda: bool,
        args: ExprList<'a>,
        idx: usize,
        values: Vec<Value>,
        boundaries: Vec<Option<BoundarySnapshot>>,
        callables: Vec<Option<CallableSpec>>,
    },
    MsgArgs {
        target_path: String,
        qualifier: Option<Vec<String>>,
        selector: String,
        args: ExprList<'a>,
        idx: usize,
        values: Vec<Value>,
        boundaries: Vec<Option<BoundarySnapshot>>,
        callables: Vec<Option<CallableSpec>>,
    },
    MsgValueFallback {
        selector: String,
        qualifier_none: bool,
        args_empty: bool,
    },
}

/// Built-in namespaces whose functions take callables and therefore run on the VM itself.
fn is_callback_namespace(target_path: &str) -> bool {
    matches!(target_path, "muton.array" | "muton.net")
}

struct ExecContext<'f> {
    memory: WorkingMemory,
    name_map: HashMap<String, String>,
    /// Script-scope / external short-name mappings inherited by `func` invocations (Issue #28).
    /// Wrapped in `Rc` so non-lambda calls share it in O(1) without cloning the map.
    external_name_map: std::rc::Rc<HashMap<String, String>>,
    /// True when `external_name_map` accurately reflects `origin_boundary` + non-local `memory`
    ext_map_valid: bool,
    /// Current call depth on the explicit heap call stack (Issue #12)
    call_depth: usize,
    /// True while executing inside a `func` frame so `var` declarations always bind function-locally
    in_func: bool,
    /// True while executing the body of a lambda expression (ADR-020): assignments may only
    /// target the lambda's own frame (`__arg.*`); uncaptured outer variables fail fast.
    in_lambda: bool,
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
    /// True if any function-local `__arg.*` entry was inserted into `local_module_funcs`/`local_loaded_includes`
    has_arg_local_funcs: bool,
    /// Callable arguments bound in the current function frame (ADR-020; never stored in `ObjectGraph`)
    local_callables: HashMap<String, CallableSpec>,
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
    strict_paths: BTreeSet<String>,
    pending_consts: BTreeSet<String>,
    type_constraints: HashMap<String, String>,
    frozen_paths: BTreeSet<String>,
    frozen_changed: bool,
    eof_hit: bool,
    /// Last entered statement/expression source span for runtime diagnostics (#11).
    current_span: Option<Span>,
}

impl<'f> ExecContext<'f> {
    /// Look up a short name in frame-local bindings first, then shared external mappings.
    #[inline]
    fn lookup_name(&self, name: &str) -> Option<&str> {
        self.name_map
            .get(name)
            .or_else(|| self.external_name_map.get(name))
            .map(String::as_str)
    }

    /// Find same-named variables or boundaries in sibling file boundaries to emit helpful `err.hint` suggestions.
    fn suggest_sibling_paths(&self, short_name: &str) -> Vec<String> {
        let engine_prefix = format!("mutonse.{}.", self.engine_id);
        let mut found = BTreeSet::new();
        for k in self.memory.all_keys() {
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

    /// ADR-020 2.3: inside a lambda body, only the lambda's own frame (captures, parameters,
    /// local `var`s, all bound under `__arg.*`) is writable. Writing an uncaptured outer
    /// variable would otherwise create a stray key and be silently lost.
    fn check_lambda_assign_target(&self, path: &str, target: &Expr) -> Result<(), RuntimeError> {
        if !self.in_lambda || path.starts_with(ARG_RANGE_START) {
            return Ok(());
        }
        let name = match &target.kind {
            ExprKind::Ident(n) => n.clone(),
            _ => extract_member_chain(target)
                .map(|p| p.join("."))
                .unwrap_or_else(|| path.to_string()),
        };
        Err(self.lambda_uncaptured_write_error(&name))
    }

    /// True when `path` is a value or a boundary (has members) in the working memory.
    fn path_defined(&self, path: &str) -> bool {
        if self.memory.contains_key(path) || self.funcs.declared_boundaries.contains(path) {
            return true;
        }
        let dot = format!("{path}.");
        self.memory.has_prefix(&dot)
    }

    /// ADR-011 / ADR-020 4-3 (うぇね決定 2026-12-20): assignment never declares a variable.
    /// `x = v` needs `x` declared with `var` / `const` / `define` (or a parameter / capture);
    /// `a.b = v` needs the boundary `a` to exist. Otherwise the write fails fast with
    /// `name.undefined` instead of creating a stray short-name key outside the script namespace.
    fn check_assign_target_declared(&self, path: &str, target: &Expr) -> Result<(), RuntimeError> {
        if self.path_defined(path) {
            return Ok(());
        }
        match &target.kind {
            ExprKind::Ident(name) => Err(RuntimeError::with_code(
                "name.undefined",
                format!("cannot assign to undeclared variable '{name}' (declare it with 'var')"),
            )
            .with_hint(format!("write 'var {name} = ...;' to declare it (ADR-011)"))),
            _ => {
                let parent = match path.rfind('.') {
                    Some(i) => &path[..i],
                    None => path,
                };
                if parent != path && self.path_defined(parent) {
                    return Ok(());
                }
                let raw = extract_member_chain(target)
                    .map(|p| p.join("."))
                    .unwrap_or_else(|| path.to_string());
                Err(self.undefined_var_error(&raw, path))
            }
        }
    }

    fn lambda_uncaptured_write_error(&self, name: &str) -> RuntimeError {
        RuntimeError::with_code(
            "name.undefined",
            format!(
                "cannot assign to uncaptured outer variable '{name}' in lambda expression (ADR-020)"
            ),
        )
        .with_hint(
            "captured values are local snapshots; declare a local with 'var', or write back via a named func or the caller's return value",
        )
    }

    /// Reject a value that does not fit the type declared for `path`
    /// (variable, boundary member, or contract field).
    fn check_declared_type(&self, path: &str, val: &Value) -> Result<(), RuntimeError> {
        // The declaration in this block replaces the one confirmed earlier.
        if let Some(expected) = self
            .type_constraints
            .get(path)
            .or_else(|| self.funcs.member_type_constraints.get(path))
        {
            if !value_matches_type(val, expected) {
                return Err(RuntimeError::with_code(
                    "type.mismatch",
                    format!(
                        "TypeError: '{path}' expects type '{expected}', got {val:?} (implicit conversion is forbidden; use ':{expected}')"
                    ),
                ));
            }
        }
        if let Some(Some(expected)) = self.funcs.contract_protected_fields.get(path) {
            if !value_matches_type(val, expected) {
                return Err(RuntimeError::with_code(
                    "contract.violation",
                    format!(
                        "ContractViolation: '{path}' expects contract type '{expected}', got {val:?} (ADR-016)"
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Whether `path` is declared as `float` (by its own type or its contract).
    fn declares_float(&self, path: &str) -> bool {
        let is_float = |t: &String| t == "float";
        self.type_constraints.get(path).is_some_and(is_float)
            || self.funcs.member_type_constraints.get(path).is_some_and(is_float)
            || matches!(self.funcs.contract_protected_fields.get(path), Some(Some(t)) if t == "float")
    }

    /// True when the running block declares `const <path>` and it is const already: the same
    /// file run again, possibly after its state was restored. An equal value passes (ADR-026 2.5).
    fn redeclares_const(&self, path: &str) -> bool {
        !self.pending_consts.is_empty()
            && self.pending_consts.contains(path)
            && crate::object_graph::path_or_ancestor_in(&self.const_paths, path)
    }

    /// Current value of a redeclared const; `None` if it has none (e.g. after `:undo`).
    fn held_const(&self, path: &str) -> Option<&Value> {
        self.memory.get(path).filter(|v| !matches!(v, Value::Void))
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
                if let Some(mapped) = self.lookup_name(name) {
                    if mapped.starts_with("__arg.") {
                        return Ok(mapped.to_string());
                    }
                }
                if let Some(mod_ns) = &self.module_scope {
                    let candidate = format!("{mod_ns}.{name}");
                    if self.memory.contains_key(&candidate) {
                        return Ok(candidate);
                    }
                }
                if let Some(mapped) = self.lookup_name(name) {
                    return Ok(mapped.to_string());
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
                    if let Some(mapped) = self.lookup_name(first) {
                        if parts.len() > 1 {
                            return Ok(format!("{mapped}.{}", parts[1..].join(".")));
                        }
                        return Ok(mapped.to_string());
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
                if let Some(mapped) = self.lookup_name(first) {
                    if parent_parts.len() == 1 {
                        mapped.to_string()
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
            let parent_exists = self.memory.has_key_or_prefix(&parent_full, &parent_dot)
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
            let mut parsed = muton_lang::parse(&source)
                .map_err(|e| RuntimeError::new(format!("{}: {e}", canonical.display())))?;
            muton_lang::alias::resolve_aliases_keeping_source(
                &mut parsed,
                &source,
                Some(&canonical_str),
            )
            .map_err(|e| RuntimeError::with_code(e.code, format!("{}: {e}", canonical.display())))?;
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
                    Some(Literal::String(s)) => Value::str(s.clone()),
                    Some(Literal::Bool(b)) => Value::Bool(*b),
                    None => Value::Void,
                };
                child_memory.entry_or_insert(vp.clone(), init_val);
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
            &self.funcs.declared_boundaries,
        );
        for (k, v) in &child_name_map {
            child_ext_map.insert(k.clone(), v.clone());
        }

        let mut child = ExecContext {
            memory: child_memory,
            name_map: child_ext_map.clone(),
            external_name_map: std::rc::Rc::new(child_ext_map),
            ext_map_valid: false,
            call_depth: self.call_depth + 1,
            in_func: false,
            in_lambda: false,
            in_nested_block: false,
            origin_boundary: Some(target_full_ns.clone()),
            include_base_dir: child_base_dir,
            local_module_funcs: child_module_funcs,
            local_module_func_origins: child_module_func_origins,
            local_loaded_includes: self.local_loaded_includes.clone(),
            has_arg_local_funcs: self.has_arg_local_funcs,
            local_callables: HashMap::new(),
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
            strict_paths: BTreeSet::new(),
            pending_consts: BTreeSet::new(),
            type_constraints: HashMap::new(),
            frozen_paths: self.frozen_paths.clone(),
            frozen_changed: false,
            eof_hit: false,
            current_span: None,
        };

        for b in &sub_ir.blocks {
            for v in &b.init_vars {
                let vp = rewrite_path(&v.path);
                child.name_map.insert(v.name.clone(), vp.clone());
                std::rc::Rc::make_mut(&mut child.external_name_map)
                    .insert(v.name.clone(), vp.clone());
                child.memory.entry_or_insert(vp.clone(), Value::Void);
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
            for (k, v) in child.memory.entries_with_prefix(&target_full_ns) {
                if k == target_full_ns || k.starts_with(&target_dot) {
                    self.memory.insert(k, v);
                }
            }
            for (k, f) in child.local_module_funcs {
                if k.0 == target_full_ns || k.0.starts_with(&target_dot) {
                    if k.0.starts_with(ARG_RANGE_START) {
                        self.has_arg_local_funcs = true;
                    }
                    self.local_module_funcs.insert(k, f);
                }
            }
            self.ext_map_valid = false;
            for (k, orig) in child.local_module_func_origins {
                if k.0 == target_full_ns || k.0.starts_with(&target_dot) {
                    self.local_module_func_origins.insert(k, orig);
                }
            }
        } else {
            self.name_map.insert(name.join("."), target_full_ns.clone());
            for (k, v) in child.memory.entries_with_prefix("") {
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
            self.const_paths.extend(
                child
                    .const_paths
                    .into_iter()
                    .chain(child.pending_consts)
                    .filter(|p| !p.starts_with(ARG_RANGE_START)),
            );
            for sp in child.strict_paths {
                if !sp.starts_with(ARG_RANGE_START) {
                    self.strict_paths.insert(sp);
                }
            }
            self.type_constraints.extend(child.type_constraints);
            self.ext_map_valid = false;
        }
        Ok(())
    }

    /// Run a statement of the block itself. `muton.process:exit` ends the block like `break`.
    fn exec_block_stmt(
        &mut self,
        stmt: &Stmt,
        exit_code: &mut Option<i64>,
    ) -> Result<ControlFlow, RuntimeError> {
        match self.exec_stmt(stmt) {
            Err(err) if err.is_exit() => {
                *exit_code = Some(err.user_code);
                self.last_expr_value = None;
                Ok(ControlFlow::Break)
            }
            res => res,
        }
    }

    fn exec_stmt(&mut self, stmt: &Stmt) -> Result<ControlFlow, RuntimeError> {
        let mut frames = vec![Frame::ExecStmt(StmtRef::Borrowed(stmt))];
        let mut val_stack = Vec::new();
        self.drive(&mut frames, &mut val_stack)
    }

    fn run_call_spec(&mut self, spec: CallSpec<'f>) -> Result<Value, RuntimeError> {
        let mut frames = Vec::new();
        let mut val_stack = Vec::new();
        self.push_call_frame(&mut frames, spec)?;
        match self.drive(&mut frames, &mut val_stack)? {
            ControlFlow::Normal => Ok(val_stack.pop().unwrap_or(Value::Void)),
            ControlFlow::Return(v) => Ok(v),
            _ => Ok(val_stack.pop().unwrap_or(Value::Void)),
        }
    }

    fn take_snapshot(&self) -> Box<RollbackSnapshot> {
        Box::new(RollbackSnapshot {
            memory: self.memory.clone(),
            mutated_paths: self.mutated_paths.clone(),
            deleted_paths: self.deleted_paths.clone(),
            frozen_paths: self.frozen_paths.clone(),
            frozen_changed: self.frozen_changed,
            const_paths: self.const_paths.clone(),
            name_map: self.name_map.clone(),
            external_name_map: self.external_name_map.clone(),
            ext_map_valid: self.ext_map_valid,
            type_constraints: self.type_constraints.clone(),
            in_func: self.in_func,
            in_lambda: self.in_lambda,
            in_nested_block: self.in_nested_block,
            origin_boundary: self.origin_boundary.clone(),
            target_alias: self.target_alias.clone(),
            module_scope: self.module_scope.clone(),
            call_depth: self.call_depth,
            local_module_funcs: self.local_module_funcs.clone(),
            local_module_func_origins: self.local_module_func_origins.clone(),
            local_loaded_includes: self.local_loaded_includes.clone(),
            has_arg_local_funcs: self.has_arg_local_funcs,
            local_callables: self.local_callables.clone(),
            eof_hit: self.eof_hit,
            current_span: self.current_span,
        })
    }

    fn restore_snapshot(&mut self, snap: RollbackSnapshot) {
        // ADR-019: stdout/stderr are NOT rolled back
        self.memory = snap.memory;
        self.mutated_paths = snap.mutated_paths;
        self.deleted_paths = snap.deleted_paths;
        self.frozen_paths = snap.frozen_paths;
        self.frozen_changed = snap.frozen_changed;
        self.const_paths = snap.const_paths;
        self.name_map = snap.name_map;
        self.external_name_map = snap.external_name_map;
        self.ext_map_valid = snap.ext_map_valid;
        self.type_constraints = snap.type_constraints;
        self.in_func = snap.in_func;
        self.in_lambda = snap.in_lambda;
        self.in_nested_block = snap.in_nested_block;
        self.origin_boundary = snap.origin_boundary;
        self.target_alias = snap.target_alias;
        self.module_scope = snap.module_scope;
        self.call_depth = snap.call_depth;
        self.local_module_funcs = snap.local_module_funcs;
        self.local_module_func_origins = snap.local_module_func_origins;
        self.local_loaded_includes = snap.local_loaded_includes;
        self.has_arg_local_funcs = snap.has_arg_local_funcs;
        self.local_callables = snap.local_callables;
        self.eof_hit = snap.eof_hit;
        self.current_span = snap.current_span;
    }

    /// Resolve a dot-separated identifier chain using the same rules as `resolve_path`.
    fn resolve_parts_path(&self, parts: &[String]) -> String {
        let raw = parts.join(".");
        if let Some((alias, bound_target)) = &self.target_alias {
            if raw == *alias {
                return bound_target.clone();
            }
            let alias_dot = format!("{alias}.");
            if let Some(rest) = raw.strip_prefix(&alias_dot) {
                return format!("{bound_target}.{rest}");
            }
        }
        if parts.len() == 1 {
            let name = &parts[0];
            if let Some(mapped) = self.lookup_name(name) {
                if mapped.starts_with(ARG_RANGE_START) {
                    return mapped.to_string();
                }
            }
            if let Some(mod_ns) = &self.module_scope {
                let candidate = format!("{mod_ns}.{name}");
                if self.memory.contains_key(&candidate) {
                    return candidate;
                }
            }
            if let Some(mapped) = self.lookup_name(name) {
                return mapped.to_string();
            }
            return name.clone();
        }
        if let Some(rest) = raw.strip_prefix("this.") {
            if let Some(prefix) = &self.engine_prefix {
                return format!("{prefix}.{rest}");
            }
        }
        if let Some(first) = parts.first() {
            if let Some(mapped) = self.lookup_name(first) {
                return format!("{mapped}.{}", parts[1..].join("."));
            }
        }
        raw
    }

    /// Capture a boundary snapshot at `path` (if it has no scalar entry, only child keys).
    fn capture_boundary_at(&self, path: &str, preserve_consts: bool) -> Option<BoundarySnapshot> {
        if self.memory.contains_key(path) {
            return None;
        }
        let start = format!("{path}.");
        let end = format!("{path}/");
        let mut entries = Vec::new();
        let mut consts = Vec::new();
        for (k, v) in self.memory.entries_in_range(&start, Some(&end)) {
            if let Some(rel) = k.strip_prefix(&format!("{path}.")) {
                entries.push((rel.to_string(), v.clone()));
                if preserve_consts && crate::object_graph::path_or_ancestor_in(&self.const_paths, &k)
                {
                    consts.push(rel.to_string());
                }
            }
        }
        if entries.is_empty() {
            None
        } else {
            Some(BoundarySnapshot { entries, consts })
        }
    }

    /// If `expr` refers to a memory boundary (no scalar entry at `path`, but has child keys
    /// under `{path}.`), capture a value-copied `BoundarySnapshot` (ADR-012, #16).
    fn try_capture_boundary(&self, expr: &Expr) -> Option<BoundarySnapshot> {
        if !matches!(expr.kind, ExprKind::Ident(_) | ExprKind::Member { .. }) {
            return None;
        }
        let path = self.resolve_path(expr).ok()?;
        self.capture_boundary_at(&path, true)
    }

    /// Capture a boundary passed directly or via explicit `:clone` (mutable copy per ADR-012/ADR-020).
    fn try_capture_boundary_or_clone(&self, expr: &Expr) -> Result<Option<BoundarySnapshot>, RuntimeError> {
        if let ExprKind::Message {
            target,
            qualifier: None,
            selector,
            args,
        } = &expr.kind
        {
            if selector == "clone" && args.is_empty() {
                if let Some(parts) = extract_member_chain(target) {
                    let raw = parts.join(".");
                    if is_non_clonable_builtin(&raw) {
                        return Err(RuntimeError::with_code(
                            "contract.violation",
                            format!("ContractViolation: '{raw}' is not Clonable (ADR-020)"),
                        ));
                    }
                    let path = self.resolve_parts_path(&parts);
                    if is_non_clonable_builtin(&path) {
                        return Err(RuntimeError::with_code(
                            "contract.violation",
                            format!("ContractViolation: '{path}' is not Clonable (ADR-020)"),
                        ));
                    }
                    if let Some(snap) = self.capture_boundary_at(&path, false) {
                        return Ok(Some(snap));
                    }
                }
                return Ok(None);
            }
        }
        Ok(self.try_capture_boundary(expr))
    }

    /// Handle assignment / variable initialization RHS for `Clonable` (`:clone`) and
    /// reject direct boundary assignment without `:clone` (ADR-012, ADR-020).
    fn try_eval_clone_or_reject_boundary(
        &self,
        expr: &Expr,
    ) -> Result<Option<BoundarySnapshot>, RuntimeError> {
        if let ExprKind::Message {
            target,
            qualifier: None,
            selector,
            args,
        } = &expr.kind
        {
            if selector == "clone" && args.is_empty() {
                if let Some(parts) = extract_member_chain(target) {
                    let raw = parts.join(".");
                    if is_non_clonable_builtin(&raw) {
                        return Err(RuntimeError::with_code(
                            "contract.violation",
                            format!("ContractViolation: '{raw}' is not Clonable (ADR-020)"),
                        ));
                    }
                    let path = self.resolve_parts_path(&parts);
                    if is_non_clonable_builtin(&path) {
                        return Err(RuntimeError::with_code(
                            "contract.violation",
                            format!("ContractViolation: '{path}' is not Clonable (ADR-020)"),
                        ));
                    }
                    if let Some(snap) = self.capture_boundary_at(&path, false) {
                        return Ok(Some(snap));
                    }
                }
                return Ok(None);
            }
        }
        if matches!(expr.kind, ExprKind::Ident(_) | ExprKind::Member { .. }) {
            if let Ok(path) = self.resolve_path(expr) {
                if self.capture_boundary_at(&path, true).is_some() {
                    return Err(RuntimeError::with_code(
                        "contract.violation",
                        format!(
                            "ContractViolation: boundary '{path}' cannot be assigned directly; use ':clone' (ADR-012, ADR-020)"
                        ),
                    ));
                }
            }
        }
        Ok(None)
    }

    /// Store a cloned `BoundarySnapshot` into `dest`, clearing any stale keys/frozen state.
    fn store_cloned_boundary(
        &mut self,
        dest: &str,
        snap: BoundarySnapshot,
        is_const: bool,
        is_strict: bool,
        hint: Option<&[String]>,
    ) -> Result<(), RuntimeError> {
        let is_local = dest.starts_with(ARG_RANGE_START);
        let dest_dot = format!("{dest}.");
        let mut stale_keys = self.memory.keys_with_prefix(&dest_dot);
        if self.memory.contains_key(dest) {
            stale_keys.push(dest.to_string());
        }
        for k in stale_keys {
            self.memory.remove(&k);
            if !is_local {
                self.mutated_paths.remove(&k);
                self.deleted_paths.insert(k);
            }
        }
        self.frozen_paths
            .retain(|k| k != dest && !k.starts_with(&dest_dot));
        self.const_paths
            .retain(|k| k != dest && !k.starts_with(&dest_dot));

        for (rel, v) in snap.entries {
            let full = format!("{dest}.{rel}");
            self.memory.insert(full.clone(), v);
            if !is_local {
                self.deleted_paths.remove(&full);
                self.mutated_paths.insert(full);
            }
        }
        if is_const {
            self.const_paths.insert(dest.to_string());
        }
        if let Some(hint_parts) = hint {
            let expected = hint_parts.join(".");
            if self.funcs.contracts.contains_key(&expected) {
                verify_contract_against(
                    self.funcs,
                    &self.memory.materialize(),
                    &self.const_paths,
                    dest,
                    hint_parts,
                    true,
                )?;
            } else {
                return Err(RuntimeError::with_code(
                    "type.mismatch",
                    format!(
                        "TypeError: '{dest}' expects type '{expected}', got cloned boundary object"
                    ),
                ));
            }
        }
        if is_strict && !is_local {
            self.strict_paths.insert(dest.to_string());
        }
        if !is_local {
            self.ext_map_valid = false;
        }
        Ok(())
    }

    /// Capture a callable argument (lambda expression or named `func` identifier) (ADR-020).
    fn try_capture_callable(&self, expr: &Expr) -> Result<Option<CallableSpec>, RuntimeError> {
        match &expr.kind {
            ExprKind::Lambda {
                captures,
                params,
                return_type,
                body,
            } => {
                let mut seen: BTreeSet<String> = BTreeSet::new();
                let mut captured_items: Vec<(String, CapturedItem)> =
                    Vec::with_capacity(captures.len());
                for cap_path in captures {
                    let local_name = cap_path
                        .last()
                        .ok_or_else(|| {
                            RuntimeError::with_code("name.undefined", "empty capture path")
                        })?
                        .clone();
                    if !seen.insert(local_name.clone()) {
                        return Err(RuntimeError::with_code(
                            "name.collision",
                            format!(
                                "duplicate capture local name '{local_name}' in lambda expression (ADR-020)"
                            ),
                        ));
                    }
                    if params.iter().any(|p| p.name == local_name) {
                        return Err(RuntimeError::with_code(
                            "name.collision",
                            format!(
                                "lambda parameter '{local_name}' collides with captured name '{local_name}' (ADR-020)"
                            ),
                        ));
                    }
                    // ADR-020 4-1 (うぇね決定 2026-12-20): a callable parameter of the enclosing
                    // frame may be captured by name; it stays a callable (never a `Value`).
                    if cap_path.len() == 1 {
                        if let Some(callable) = self.local_callables.get(&cap_path[0]) {
                            captured_items.push((local_name, CapturedItem::Callable(callable.clone())));
                            continue;
                        }
                    }
                    let raw = cap_path.join(".");
                    if is_non_clonable_builtin(&raw) {
                        return Err(RuntimeError::with_code(
                            "contract.violation",
                            format!("ContractViolation: '{raw}' is not Clonable and cannot be captured (ADR-020)"),
                        ));
                    }
                    let full_path = self.resolve_parts_path(cap_path);
                    if is_non_clonable_builtin(&full_path) {
                        return Err(RuntimeError::with_code(
                            "contract.violation",
                            format!("ContractViolation: '{full_path}' is not Clonable and cannot be captured (ADR-020)"),
                        ));
                    }
                    if let Some(val) = self.memory.get(&full_path) {
                        if matches!(val, Value::Void) {
                            if let Some(snap) = self.capture_boundary_at(&full_path, true) {
                                captured_items.push((local_name, CapturedItem::Boundary(snap)));
                            } else {
                                return Err(RuntimeError::with_code(
                                    "contract.violation",
                                    format!(
                                        "ContractViolation: void value '{raw}' is not Clonable and cannot be captured (ADR-020)"
                                    ),
                                ));
                            }
                        } else {
                            captured_items.push((local_name, CapturedItem::Value(val.clone())));
                        }
                    } else if let Some(snap) = self.capture_boundary_at(&full_path, true) {
                        captured_items.push((local_name, CapturedItem::Boundary(snap)));
                    } else {
                        return Err(self.undefined_var_error(&local_name, &full_path));
                    }
                }
                let decl = FuncDecl {
                    visibility: Visibility::Private,
                    modifiers: BlockModifiers::default(),
                    name: "<lambda>".to_string(),
                    target_param: None,
                    target_contract: None,
                    params: params.clone(),
                    return_type: return_type.clone(),
                    body: body.clone(),
                    span: expr.span,
                    source: Default::default(),
                };
                Ok(Some(CallableSpec {
                    func: std::rc::Rc::new(decl),
                    captures: captured_items,
                    origin_boundary: None,
                    is_lambda: true,
                }))
            }
            ExprKind::Ident(name) => {
                if let Some(spec) = self.local_callables.get(name) {
                    return Ok(Some(spec.clone()));
                }
                if matches!(name.as_str(), "endl" | "stdout" | "stderr" | "stdin") {
                    return Ok(None);
                }
                if self.target_alias.as_ref().is_some_and(|(a, _)| a == name) {
                    return Ok(None);
                }
                if let Ok(resolved) = self.resolve_path(expr) {
                    let resolved_dot = format!("{resolved}.");
                    if self.memory.has_key_or_prefix(&resolved, &resolved_dot)
                    {
                        return Ok(None);
                    }
                }
                if let Some(func) = self
                    .funcs
                    .resolve_global_ref(name, "_")
                    .map_err(|e| RuntimeError::with_code("message.ambiguous", e))?
                {
                    let origin = self.funcs.script_func_origins.get(&func.name).cloned();
                    return Ok(Some(CallableSpec {
                        func: std::rc::Rc::new(func.clone()),
                        captures: Vec::new(),
                        origin_boundary: origin,
                        is_lambda: false,
                    }));
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    fn push_call_frame<'a>(
        &mut self,
        frames: &mut Vec<Frame<'a, 'f>>,
        spec: CallSpec<'f>,
    ) -> Result<(), RuntimeError>
    where
        'f: 'a,
    {
        let decl = spec.func.as_decl();
        if spec.args.len() != decl.params.len() {
            return Err(RuntimeError::with_code(
                "call.arity_mismatch",
                format!(
                    "func '{}' expected {} argument(s), got {}",
                    decl.name,
                    decl.params.len(),
                    spec.args.len()
                ),
            ));
        }
        if self.call_depth >= MAX_CALL_DEPTH {
            return Err(RuntimeError::with_code(
                "runtime.stack_overflow",
                format!(
                    "maximum call depth ({MAX_CALL_DEPTH}) exceeded while calling '{}'",
                    decl.name
                ),
            ));
        }

        // A parameter must not shadow the shared include namespace (ADR-015 5.6-4)
        if let Some(ns) = spec
            .origin_boundary
            .as_deref()
            .filter(|o| o.starts_with(ARG_RANGE_START))
        {
            for param in &decl.params {
                let local_key = format!("__arg.{}", param.name);
                if in_ns(&local_key, ns) || in_ns(ns, &local_key) {
                    return Err(RuntimeError::with_code(
                        "name.collision",
                        format!(
                            "parameter '{}' of func '{}' collides with the function-local script include '{}' (ADR-015 5.6-4)",
                            param.name,
                            decl.name,
                            ns.trim_start_matches(ARG_RANGE_START)
                        ),
                    ));
                }
            }
        }

        // Validate parameter types before mutating caller state
        let mut child_type_constraints = HashMap::new();
        let mut contract_checks: Vec<(String, Vec<String>)> = Vec::new();
        for (i, (param, val)) in decl.params.iter().zip(spec.args.iter()).enumerate() {
            if let Some(hint) = &param.type_hint {
                let is_callable = spec
                    .arg_callables
                    .get(i)
                    .is_some_and(Option::is_some);
                let is_boundary = spec
                    .arg_boundaries
                    .get(i)
                    .is_some_and(Option::is_some);
                let expected = hint.join(".");
                if is_callable {
                    return Err(RuntimeError::with_code(
                        "type.mismatch",
                        format!(
                            "TypeError: parameter '{}' of func '{}' expects type '{}', got callable",
                            param.name, decl.name, expected
                        ),
                    ));
                }
                let local_key = format!("__arg.{}", param.name);
                if self.funcs.contracts.contains_key(&expected) {
                    if !is_boundary {
                        return Err(RuntimeError::with_code(
                            "contract.violation",
                            format!(
                                "ContractViolation: parameter '{}' of func '{}' expects boundary satisfying contract '{}', got {val:?} (ADR-012)",
                                param.name, decl.name, expected
                            ),
                        ));
                    }
                    contract_checks.push((local_key, hint.clone()));
                } else if is_boundary {
                    return Err(RuntimeError::with_code(
                        "type.mismatch",
                        format!(
                            "TypeError: parameter '{}' of func '{}' expects type '{}', got boundary object",
                            param.name, decl.name, expected
                        ),
                    ));
                } else if !value_matches_type(val, &expected) {
                    return Err(RuntimeError::with_code(
                        "type.mismatch",
                        format!(
                            "TypeError: parameter '{}' of func '{}' expects type '{}', got {:?} (implicit conversion is forbidden; use ':{}')",
                            param.name, decl.name, expected, val, expected
                        ),
                    ));
                } else {
                    child_type_constraints.insert(local_key, expected);
                }
            }
        }

        let origin_ref = spec.origin_boundary.as_deref();
        let child_cap = spec.captures.len() + decl.params.len();
        let (prev_external_name_map, prev_ext_map_valid, child_name_map) = if spec.is_lambda {
            // ADR-020: Lambdas start with an isolated empty name map so uncaptured
            // outer variables fail fast with `name.undefined`.
            let prev_ext =
                std::mem::replace(&mut self.external_name_map, std::rc::Rc::new(HashMap::new()));
            let prev_valid = self.ext_map_valid;
            self.ext_map_valid = false;
            (Some(prev_ext), prev_valid, HashMap::with_capacity(child_cap))
        } else {
            let reuse_ext_map = match origin_ref {
                None => true,
                Some(orig) => self.origin_boundary.as_deref() == Some(orig) && self.ext_map_valid,
            };
            if reuse_ext_map {
                (None, self.ext_map_valid, HashMap::with_capacity(child_cap))
            } else {
                let orig = origin_ref.expect("Some checked above");
                let new_ext = std::rc::Rc::new(build_static_name_map(
                    &self.memory,
                    &self.engine_id,
                    orig,
                    &self.funcs.engine_roots,
                    &self.funcs.declared_boundaries,
                ));
                let prev_ext = std::mem::replace(&mut self.external_name_map, new_ext);
                let prev_valid = self.ext_map_valid;
                self.ext_map_valid = true;
                (Some(prev_ext), prev_valid, HashMap::with_capacity(child_cap))
            }
        };

        // A func defined by an auto-variable include (`__arg.<name>`, ADR-015 5.6-4) operates on
        // the caller frame's include namespace, so that namespace stays visible to the callee.
        let shared_include_ns = spec
            .origin_boundary
            .as_deref()
            .filter(|o| o.starts_with(ARG_RANGE_START))
            .map(str::to_string);

        let mut prev_args = drain_arg_map(&mut self.memory);
        let mut prev_arg_consts = drain_arg_set(&mut self.const_paths);
        let mut prev_arg_frozens = drain_arg_set(&mut self.frozen_paths);
        let mut prev_arg_mutated = drain_arg_set(&mut self.mutated_paths);
        let mut prev_arg_deleted = drain_arg_set(&mut self.deleted_paths);
        if let Some(ns) = &shared_include_ns {
            keep_ns_entries(&mut self.memory, &mut prev_args, ns);
            keep_ns_set(&mut self.const_paths, &mut prev_arg_consts, ns);
            keep_ns_set(&mut self.frozen_paths, &mut prev_arg_frozens, ns);
            keep_ns_set(&mut self.mutated_paths, &mut prev_arg_mutated, ns);
            keep_ns_set(&mut self.deleted_paths, &mut prev_arg_deleted, ns);
        }

        // Function-local include funcs belong to the caller frame: hide them from the callee
        // (except the shared namespace) and restore them on return.
        let prev_has_arg_local_funcs = self.has_arg_local_funcs;
        let mut prev_arg_local_funcs = Vec::new();
        let mut prev_arg_local_func_origins = Vec::new();
        let mut prev_arg_local_includes = Vec::new();
        if self.has_arg_local_funcs {
            let keys: Vec<(String, String)> = self
                .local_module_funcs
                .keys()
                .filter(|k| k.0.starts_with(ARG_RANGE_START))
                .cloned()
                .collect();
            for k in keys {
                let shared = shared_include_ns.as_deref().is_some_and(|ns| in_ns(&k.0, ns));
                let f = if shared {
                    self.local_module_funcs.get(&k).cloned()
                } else {
                    self.local_module_funcs.remove(&k)
                };
                if let Some(f) = f {
                    prev_arg_local_funcs.push((k, f));
                }
            }
            let keys: Vec<(String, String)> = self
                .local_module_func_origins
                .keys()
                .filter(|k| k.0.starts_with(ARG_RANGE_START))
                .cloned()
                .collect();
            for k in keys {
                let shared = shared_include_ns.as_deref().is_some_and(|ns| in_ns(&k.0, ns));
                let o = if shared {
                    self.local_module_func_origins.get(&k).cloned()
                } else {
                    self.local_module_func_origins.remove(&k)
                };
                if let Some(o) = o {
                    prev_arg_local_func_origins.push((k, o));
                }
            }
            let keys: Vec<String> = self
                .local_loaded_includes
                .keys()
                .filter(|k| k.starts_with(ARG_RANGE_START))
                .cloned()
                .collect();
            for k in keys {
                if let Some(v) = self.local_loaded_includes.remove(&k) {
                    prev_arg_local_includes.push((k, v));
                }
            }
            self.has_arg_local_funcs = shared_include_ns.is_some()
                && self
                    .local_module_funcs
                    .keys()
                    .any(|k| k.0.starts_with(ARG_RANGE_START));
        }

        let prev_local_callables = std::mem::take(&mut self.local_callables);
        let mut new_name_map = child_name_map;
        // ADR-020: Bind explicit lambda snapshot captures into `__arg.<local_name>`
        for (cap_name, item) in spec.captures {
            if let CapturedItem::Callable(callable) = item {
                self.local_callables.insert(cap_name, callable);
                continue;
            }
            let local_key = format!("__arg.{cap_name}");
            new_name_map.insert(cap_name, local_key.clone());
            match item {
                CapturedItem::Value(v) => {
                    self.memory.insert(local_key, v);
                }
                CapturedItem::Callable(_) => unreachable!("callable captures are bound above"),
                CapturedItem::Boundary(snap) => {
                    for (rel, v) in snap.entries {
                        self.memory.insert(format!("{local_key}.{rel}"), v);
                    }
                    for rel in snap.consts {
                        self.const_paths.insert(format!("{local_key}.{rel}"));
                    }
                }
            }
        }
        let mut arg_boundaries = spec.arg_boundaries;
        let mut arg_callables = spec.arg_callables;
        for (i, (param, val)) in decl.params.iter().zip(spec.args.into_iter()).enumerate() {
            if let Some(callable) = arg_callables.get_mut(i).and_then(Option::take) {
                self.local_callables.insert(param.name.clone(), callable);
                continue;
            }
            let local_key = format!("__arg.{}", param.name);
            new_name_map.insert(param.name.clone(), local_key.clone());
            let b_snap = arg_boundaries.get_mut(i).and_then(Option::take);
            if let Some(snap) = b_snap {
                for (rel, v) in snap.entries {
                    self.memory.insert(format!("{local_key}.{rel}"), v);
                }
                for rel in snap.consts {
                    self.const_paths.insert(format!("{local_key}.{rel}"));
                }
            } else {
                self.memory.insert(local_key, val);
            }
        }

        let (target_alias, module_scope) = match spec.target_binding {
            Some((Some(alias), path)) => (Some((alias, path)), None),
            Some((None, path)) => (None, Some(path)),
            None => (None, None),
        };

        // ADR-022: a synthesized boundary initializer may write the boundary's deferred
        // `const` members once, and must respect the members' declared types.
        let mut boundary_init_consts = Vec::new();
        if let Some(scope) = module_scope.as_ref() {
            let fname = &spec.func.as_decl().name;
            if fname.starts_with(muton_lang::boundary_init::BOUNDARY_INIT_PREFIX) {
                boundary_init_consts =
                    self.enter_boundary_init(scope, fname, &mut child_type_constraints);
            }
        }

        let saved = Box::new(SavedCallState {
            prev_args,
            shared_include_ns,
            prev_arg_local_funcs,
            prev_arg_local_func_origins,
            prev_arg_local_includes,
            prev_has_arg_local_funcs,
            prev_local_callables,
            prev_arg_consts,
            prev_arg_frozens,
            prev_arg_mutated,
            prev_arg_deleted,
            prev_name_map: std::mem::replace(&mut self.name_map, new_name_map),
            prev_external_name_map,
            prev_ext_map_valid,
            prev_type_constraints: std::mem::replace(
                &mut self.type_constraints,
                child_type_constraints,
            ),
            prev_in_func: self.in_func,
            prev_in_lambda: self.in_lambda,
            prev_in_nested_block: self.in_nested_block,
            prev_origin_boundary: {
                let new_origin = if spec.is_lambda {
                    None
                } else {
                    spec.origin_boundary
                        .or_else(|| self.origin_boundary.clone())
                };
                std::mem::replace(&mut self.origin_boundary, new_origin)
            },
            prev_target_alias: std::mem::replace(&mut self.target_alias, target_alias),
            prev_module_scope: std::mem::replace(&mut self.module_scope, module_scope),
            prev_last_expr_value: self.last_expr_value.take(),
            prev_eof_hit: self.eof_hit,
            prev_span: self.current_span,
            boundary_init_consts,
        });

        self.in_func = true;
        self.in_lambda = spec.is_lambda;
        self.in_nested_block = false;
        self.eof_hit = false;
        self.call_depth += 1;

        // Verify structural contracts on boundary parameters (ADR-012 / ADR-016)
        for (local_key, contract_path) in &contract_checks {
            if let Err(err) = verify_contract_against(
                self.funcs,
                &self.memory.materialize(),
                &self.const_paths,
                local_key,
                contract_path,
                true,
            ) {
                self.pop_call_frame(*saved);
                return Err(err);
            }
        }

        let (func_name, ret_type, body_list) = match spec.func {
            FuncRef::Borrowed(f) => (
                f.name.clone(),
                f.return_type.clone(),
                StmtList::Borrowed(&f.body),
            ),
            FuncRef::Owned(f) => (
                f.name.clone(),
                f.return_type.clone(),
                StmtList::Owned(std::rc::Rc::new(f.body.clone())),
            ),
        };

        frames.push(Frame::CallReturn {
            func_name,
            return_type: ret_type,
            saved,
        });
        frames.push(Frame::ExecStmts {
            stmts: body_list,
            idx: 0,
            skip_define: false,
        });
        Ok(())
    }

    fn pop_call_frame(&mut self, saved: SavedCallState) {
        // Carry the callee's updates to the caller's shared include namespace back (ADR-015 5.6-4)
        let shared_back = saved.shared_include_ns.as_deref().map(|ns| {
            (
                take_ns_entries(&self.memory, ns),
                take_ns_set(&self.const_paths, ns),
                take_ns_set(&self.frozen_paths, ns),
                take_ns_set(&self.mutated_paths, ns),
                take_ns_set(&self.deleted_paths, ns),
            )
        });
        let _ = drain_arg_map(&mut self.memory);
        let _ = drain_arg_set(&mut self.const_paths);
        let _ = drain_arg_set(&mut self.frozen_paths);
        let _ = drain_arg_set(&mut self.mutated_paths);
        let _ = drain_arg_set(&mut self.deleted_paths);
        if let Some((mem, consts, frozens, mutated, deleted)) = shared_back {
            self.memory.extend(mem);
            self.const_paths.extend(consts);
            self.frozen_paths.extend(frozens);
            self.mutated_paths.extend(mutated);
            self.deleted_paths.extend(deleted);
        }

        if self.has_arg_local_funcs {
            self.local_module_funcs
                .retain(|k, _| !k.0.starts_with(ARG_RANGE_START));
            self.local_module_func_origins
                .retain(|k, _| !k.0.starts_with(ARG_RANGE_START));
            self.local_loaded_includes
                .retain(|k, _| !k.starts_with(ARG_RANGE_START));
            self.has_arg_local_funcs = false;
        }
        for (k, f) in saved.prev_arg_local_funcs {
            self.local_module_funcs.insert(k, f);
        }
        for (k, o) in saved.prev_arg_local_func_origins {
            self.local_module_func_origins.insert(k, o);
        }
        for (k, v) in saved.prev_arg_local_includes {
            self.local_loaded_includes.insert(k, v);
        }
        self.has_arg_local_funcs = saved.prev_has_arg_local_funcs;
        self.local_callables = saved.prev_local_callables;

        for (k, v) in saved.prev_args {
            self.memory.insert(k, v);
        }
        for k in saved.prev_arg_consts {
            self.const_paths.insert(k);
        }
        for k in saved.prev_arg_frozens {
            self.frozen_paths.insert(k);
        }
        for k in saved.prev_arg_mutated {
            self.mutated_paths.insert(k);
        }
        for k in saved.prev_arg_deleted {
            self.deleted_paths.insert(k);
        }

        self.name_map = saved.prev_name_map;
        if let Some(prev_ext) = saved.prev_external_name_map {
            self.external_name_map = prev_ext;
        }
        self.ext_map_valid = saved.prev_ext_map_valid;
        self.type_constraints = saved.prev_type_constraints;
        self.in_func = saved.prev_in_func;
        self.in_lambda = saved.prev_in_lambda;
        self.in_nested_block = saved.prev_in_nested_block;
        self.origin_boundary = saved.prev_origin_boundary;
        self.target_alias = saved.prev_target_alias;
        self.module_scope = saved.prev_module_scope;
        self.last_expr_value = saved.prev_last_expr_value;
        self.eof_hit = saved.prev_eof_hit;
        self.current_span = saved.prev_span;
        self.call_depth = self.call_depth.saturating_sub(1);
        if !saved.boundary_init_consts.is_empty() {
            self.leave_boundary_init(saved.boundary_init_consts);
        }
    }

    /// ADR-022: deferred `const` paths and declared member types for a boundary initializer.
    #[cold]
    #[inline(never)]
    fn enter_boundary_init(
        &mut self,
        scope: &str,
        fname: &str,
        child_type_constraints: &mut HashMap<String, String>,
    ) -> Vec<String> {
        let key = (scope.to_string(), fname.to_string());
        if let Some(types) = self.funcs.boundary_init_types.get(&key) {
            for (p, t) in types {
                child_type_constraints.insert(p.clone(), t.clone());
            }
        }
        let consts = self
            .funcs
            .boundary_init_consts
            .get(&key)
            .cloned()
            .unwrap_or_default();
        // On a second run these are const already; the initializer may assign equal values.
        for p in &consts {
            if crate::object_graph::path_or_ancestor_in(&self.const_paths, p) {
                self.pending_consts.insert(p.clone());
            }
        }
        consts
    }

    /// ADR-022: promote the boundary's deferred `const` paths once its initializer returns.
    #[cold]
    #[inline(never)]
    fn leave_boundary_init(&mut self, paths: Vec<String>) {
        for p in paths {
            self.const_paths.insert(p);
        }
    }

    fn bind_recover_scope<'a>(
        &mut self,
        frames: &mut Vec<Frame<'a, 'f>>,
        err_var: Option<&str>,
        err: &RuntimeError,
        attempts: i64,
        recover_body: StmtList<'a>,
    ) {
        let prev_binding = if let Some(ev) = err_var {
            let base = format!("__arg.{ev}");
            // Clear any stale diagnostic fields from an earlier recover with the same variable name
            let prefix_dot = format!("{base}.");
            self.memory.remove_exact_and_prefix(&base, &prefix_dot);
            self.memory
                .insert(base.clone(), Value::str(err.message.clone()));
            self.memory
                .insert(format!("{base}.code"), Value::str(err.code.clone()));
            self.memory
                .insert(format!("{base}.user_code"), Value::Int(err.user_code));
            self.memory
                .insert(format!("{base}.message"), Value::str(err.message.clone()));
            self.memory
                .insert(format!("{base}.retryable"), Value::Bool(err.retryable));
            self.memory
                .insert(format!("{base}.attempts"), Value::Int(attempts));
            self.memory
                .insert(format!("{base}.boundary"), Value::str(err.boundary.clone()));
            self.memory
                .insert(format!("{base}.hint"), Value::str(err.hint.clone()));
            let (line, col) = err
                .span
                .map(|s| (s.line as i64, s.column as i64))
                .unwrap_or((0, 0));
            self.memory
                .insert(format!("{base}.span.line"), Value::Int(line));
            self.memory
                .insert(format!("{base}.span.col"), Value::Int(col));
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
        frames.push(Frame::RecoverScope { prev_binding });
        frames.push(Frame::ExecStmts {
            stmts: recover_body,
            idx: 0,
            skip_define: false,
        });
    }

    fn restore_recover_binding(
        &mut self,
        prev_binding: Option<(String, String, bool, Option<String>)>,
    ) {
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
    }


    #[allow(clippy::too_many_arguments)]
    fn step_exec_stmt<'a, 'b>(
        &mut self,
        stmt: &'b Stmt,
        frames: &mut Vec<Frame<'a, 'f>>,
        mk_expr: impl Fn(&'b Expr) -> ExprRef<'a>,
        mk_stmts: impl Fn(&'b [Stmt]) -> StmtList<'a>,
        mk_decl: impl Fn(&'b VarDecl) -> VarDeclRef<'a>,
        mk_elifs: impl Fn(&'b [(Expr, Vec<Stmt>)]) -> ElseIfList<'a>,
        mk_cases: impl Fn(&'b [muton_lang::ast::SwitchCase]) -> SwitchCaseList<'a>,
    ) -> Result<Option<ControlFlow>, RuntimeError>
    where
        'f: 'a,
    {
        self.current_span = Some(stmt_span(stmt));
        let mut pending_cf: Option<ControlFlow> = None;
        match stmt {
                        Stmt::VarDecl(decl) | Stmt::Define(decl) => {
                            let decl_ref = mk_decl(decl);
                            frames.push(Frame::VarDeclNext {
                                decl: decl_ref,
                                idx: 0,
                            });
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
                            frames.push(Frame::ExprStmtFinish {
                                is_side_effect_only,
                            });
                            frames.push(Frame::EvalExpr(mk_expr(expr)));
                        }
                        Stmt::Block { stmts, .. } => {
                            frames.push(Frame::ExecStmts {
                                stmts: mk_stmts(stmts),
                                idx: 0,
                                skip_define: false,
                            });
                        }
                        Stmt::If {
                            condition,
                            then_body,
                            else_ifs,
                            else_body,
                            ..
                        } => {
                            let elifs = mk_elifs(else_ifs);
                            let eb = else_body
                                .as_ref()
                                .map(|b| mk_stmts(b));
                            frames.push(Frame::IfBranch {
                                cond_label: "if condition",
                                then_body: mk_stmts(then_body),
                                else_ifs: elifs,
                                else_body: eb,
                                elif_idx: 0,
                            });
                            frames.push(Frame::EvalExpr(mk_expr(condition)));
                        }
                        Stmt::Switch {
                            expr,
                            cases,
                            default,
                            ..
                        } => {
                            let cl = mk_cases(cases);
                            let def = default
                                .as_ref()
                                .map(|d| mk_stmts(d));
                            frames.push(Frame::SwitchMatch {
                                cases: cl,
                                default: def,
                            });
                            frames.push(Frame::EvalExpr(mk_expr(expr)));
                        }
                        Stmt::Break(_) => {
                            pending_cf = Some(ControlFlow::Break);
                        }
                        Stmt::Continue(_) => {
                            pending_cf = Some(ControlFlow::Continue);
                        }
                        Stmt::Return { value, .. } => match value {
                            Some(e) => {
                                frames.push(Frame::ReturnFinish);
                                frames.push(Frame::EvalExpr(mk_expr(e)));
                            }
                            None => {
                                pending_cf = Some(ControlFlow::Return(Value::Void));
                            }
                        },
                        Stmt::Bail { args, .. } => match args.len() {
                            0 => return Err(RuntimeError::bailed(-1, "")),
                            1 => {
                                frames.push(Frame::BailEval {
                                    second_arg: None,
                                    first_val: None,
                                });
                                frames.push(Frame::EvalExpr(mk_expr(&args[0])));
                            }
                            2 => {
                                frames.push(Frame::BailEval {
                                    second_arg: Some(mk_expr(&args[1])),
                                    first_val: None,
                                });
                                frames.push(Frame::EvalExpr(mk_expr(&args[0])));
                            }
                            n => {
                                return Err(RuntimeError::with_code(
                                    "type.mismatch",
                                    format!("bail takes at most 2 arguments, got {n}"),
                                ));
                            }
                        },
                        Stmt::Empty(_) => {}
                        Stmt::Condition { expr, .. } => {
                            frames.push(Frame::ConditionCheck);
                            frames.push(Frame::EvalExpr(mk_expr(expr)));
                        }
                        Stmt::Loop { body, .. } => {
                            let body_list = mk_stmts(body);
                            let mut defines = Vec::new();
                            for s in body {
                                if matches!(s, Stmt::Define(_)) {
                                    defines.push(s.clone());
                                }
                            }
                            frames.push(Frame::LoopStep {
                                body: body_list,
                                iters: 0,
                                kind: LoopKind::Loop,
                                phase: LoopPhase::Body,
                            });
                            if !defines.is_empty() {
                                frames.push(Frame::ExecStmts {
                                    stmts: StmtList::Owned(std::rc::Rc::new(defines)),
                                    idx: 0,
                                    skip_define: false,
                                });
                            }
                        }
                        Stmt::While {
                            condition, body, ..
                        } => {
                            frames.push(Frame::LoopStep {
                                body: mk_stmts(body),
                                iters: 0,
                                kind: LoopKind::While {
                                    cond: mk_expr(condition),
                                },
                                phase: LoopPhase::Cond,
                            });
                        }
                        Stmt::DoWhile {
                            body, condition, ..
                        } => {
                            frames.push(Frame::LoopStep {
                                body: mk_stmts(body),
                                iters: 0,
                                kind: LoopKind::DoWhile {
                                    cond: mk_expr(condition),
                                },
                                phase: LoopPhase::Body,
                            });
                        }
                        Stmt::For {
                            init,
                            condition,
                            post,
                            body,
                            ..
                        } => {
                            frames.push(Frame::LoopStep {
                                body: mk_stmts(body),
                                iters: 0,
                                kind: LoopKind::For {
                                    cond: condition
                                        .as_ref()
                                        .map(|c| mk_expr(c)),
                                    post: post.as_ref().map(|p| mk_expr(p)),
                                },
                                phase: LoopPhase::Cond,
                            });
                            match init {
                                muton_lang::ast::ForInit::VarDecl(vd) => {
                                    frames.push(Frame::ExecStmt(StmtRef::Owned(Stmt::VarDecl(
                                        vd.clone(),
                                    ))));
                                }
                                muton_lang::ast::ForInit::Expr(e) => {
                                    frames.push(Frame::DiscardValue);
                                    frames.push(Frame::EvalExpr(mk_expr(e)));
                                }
                                muton_lang::ast::ForInit::Empty => {}
                            }
                        }
                        Stmt::Use { .. } => {}
                        Stmt::Include {
                            kind, name, path, ..
                        } => {
                            self.exec_include(*kind, name, path)?;
                        }
                        Stmt::ForEach {
                            ident,
                            iterable,
                            body,
                            ..
                        } => {
                            frames.push(Frame::ForEachIter {
                                ident: ident.clone(),
                                body: mk_stmts(body),
                            });
                            frames.push(Frame::EvalExpr(mk_expr(iterable)));
                        }
                        Stmt::TryRecover {
                            retries,
                            body,
                            err_var,
                            recover_body,
                            ..
                        } => {
                            let body_list = mk_stmts(body);
                            let rbody = recover_body
                                .as_ref()
                                .map(|b| mk_stmts(b));
                            if let Some(expr) = retries {
                                frames.push(Frame::TryStart {
                                    body: body_list,
                                    err_var: err_var.clone(),
                                    recover_body: rbody,
                                });
                                frames.push(Frame::EvalExpr(mk_expr(expr)));
                            } else {
                                let snapshot = self.take_snapshot();
                                frames.push(Frame::TryAttempt {
                                    body: body_list.clone(),
                                    err_var: err_var.clone(),
                                    recover_body: rbody,
                                    attempt: 1,
                                    max_attempts: 1,
                                    snapshot,
                                });
                                frames.push(Frame::ExecStmts {
                                    stmts: body_list,
                                    idx: 0,
                                    skip_define: false,
                                });
                            }
                        }
                    }

        Ok(pending_cf)
    }

    fn step_eval_expr<'a, 'b>(
        &mut self,
        expr: &'b Expr,
        frames: &mut Vec<Frame<'a, 'f>>,
        val_stack: &mut Vec<Value>,
        mk_expr: impl Fn(&'b Expr) -> ExprRef<'a>,
        mk_exprs: impl Fn(&'b [Expr]) -> ExprList<'a>,
        mk_stmts: impl Fn(&'b [Stmt]) -> StmtList<'a>,
    ) -> Result<(), RuntimeError>
    where
        'f: 'a,
    {
        self.current_span = Some(expr.span);
        match &expr.kind {
                        ExprKind::Literal(lit) => {
                            val_stack.push(literal_to_value(lit));
                        }
                        ExprKind::Ident(name) => {
                            if name == "endl" {
                                val_stack.push(Value::str("\n".to_string()));
                            } else if name == "stdout" {
                                val_stack.push(Value::str("<stdout>".to_string()));
                            } else if name == "stderr" {
                                val_stack.push(Value::str("<stderr>".to_string()));
                            } else if name == "stdin" {
                                match self.stdio.read_line()? {
                                    Some(line) => val_stack.push(Value::str(line)),
                                    None => {
                                        self.eof_hit = true;
                                        val_stack.push(Value::Void);
                                    }
                                }
                            } else {
                                let path = self.resolve_path(expr)?;
                                let val = self
                                    .memory
                                    .get(&path)
                                    .cloned()
                                    .ok_or_else(|| self.undefined_var_error(name, &path))?;
                                val_stack.push(val);
                            }
                        }
                        ExprKind::Member { .. } => {
                            let path = self.resolve_path(expr)?;
                            if path == "mutonse.id" {
                                val_stack.push(Value::str(self.engine_id.clone()));
                            } else if path == "muton.str.EOF" {
                                val_stack.push(Value::str(String::new()));
                            } else if path == "muton.json.NULL" {
                                val_stack.push(Value::str(
                                    crate::native::JSON_NULL_SENTINEL.to_string(),
                                ));
                            } else {
                                let val = self.memory.get(&path).cloned().ok_or_else(|| {
                                    if let Some((owner, fname)) = path.rsplit_once('.') {
                                        if self
                                            .funcs
                                            .module_funcs
                                            .contains_key(&(owner.to_string(), fname.to_string()))
                                        {
                                            // ADR-021 2.5: a boundary's own func is not a callable value.
                                            let raw = extract_member_chain(expr)
                                                .map(|p| p.join("."))
                                                .unwrap_or_else(|| path.clone());
                                            let owner = raw
                                                .rsplit_once('.')
                                                .map(|(o, _)| o.to_string())
                                                .unwrap_or_else(|| owner.to_string());
                                            return RuntimeError::with_code(
                                                "name.undefined",
                                                format!(
                                                    "'{raw}' is a func of a boundary and cannot be used as a value or passed as a callable"
                                                ),
                                            )
                                            .with_hint(format!(
                                                "send it as a message (`{owner}:{fname}(...)`), or wrap it in a top-level func such as `func {fname}_of(x) {{ return {owner}:{fname}(x); }}` and pass that (ADR-021)"
                                            ));
                                        }
                                    }
                                    RuntimeError::with_code(
                                        "name.undefined",
                                        format!("undefined object '{path}'"),
                                    )
                                })?;
                                val_stack.push(val);
                            }
                        }
                        ExprKind::Array(elems) => {
                            if elems.is_empty() {
                                val_stack.push(Value::array(Vec::new()));
                            } else {
                                let first = mk_expr(&elems[0]);
                                frames.push(Frame::ArrayElem {
                                    elems: mk_exprs(elems),
                                    idx: 1,
                                    values: Vec::with_capacity(elems.len()),
                                });
                                frames.push(Frame::EvalExpr(first));
                            }
                        }
                        ExprKind::Assign { op, target, value } => {
                            if let ExprKind::Index {
                                target: obj_expr,
                                index: key_expr,
                            } = &target.kind
                            {
                                let base = self.resolve_object_base(obj_expr)?;
                                if base == "muton.env" {
                                    return Err(RuntimeError::with_code(
                                        "access.readonly",
                                        "muton.env is a read-only OS environment boundary",
                                    ));
                                }
                                frames.push(Frame::AssignKey {
                                    op: *op,
                                    base,
                                    value: mk_expr(value),
                                });
                                frames.push(Frame::EvalExpr(mk_expr(key_expr)));
                            } else {
                                let path = self.resolve_path(target)?;
                                self.check_lambda_assign_target(&path, target)?;
                                self.check_assign_target_declared(&path, target)?;
                                let redeclared =
                                    *op == AssignOp::Assign && self.redeclares_const(&path);
                                if !redeclared {
                                    self.check_writable(&path)?;
                                }
                                if *op == AssignOp::Assign {
                                    if let Some(snap) = self.try_eval_clone_or_reject_boundary(value)? {
                                        if redeclared {
                                            let held = capture_entries(&self.memory, &path);
                                            if held == snap.entries && self.held_const(&path).is_none() {
                                                val_stack.push(Value::Void);
                                                return Ok(());
                                            }
                                            if !held.is_empty() || self.held_const(&path).is_some() {
                                                return Err(const_redeclared(&path, None));
                                            }
                                        }
                                        self.store_cloned_boundary(&path, snap, false, false, None)?;
                                        val_stack.push(Value::Void);
                                        return Ok(());
                                    }
                                }
                                // v0.2.3: `x = x + e` runs as `x += e` so that a string held
                                // only by `x` is appended in place (O(len(e)) instead of
                                // copying `x`). Only when `e` cannot change `x` (no call,
                                // message, assignment or pipeline), so the different read
                                // order of `x` is not observable.
                                let append_rhs = match (op, &value.kind) {
                                    (
                                        AssignOp::Assign,
                                        ExprKind::Binary {
                                            op: BinaryOp::Add,
                                            left,
                                            right,
                                        },
                                    ) if matches!(
                                        left.kind,
                                        ExprKind::Ident(_) | ExprKind::Member { .. }
                                    ) && is_effect_free_operand(right)
                                        && self.resolve_path(left).ok().as_deref()
                                            == Some(path.as_str()) =>
                                    {
                                        Some(right)
                                    }
                                    _ => None,
                                };
                                if let Some(right) = append_rhs {
                                    frames.push(Frame::AssignRhs {
                                        op: AssignOp::AddAssign,
                                        path,
                                    });
                                    frames.push(Frame::EvalExpr(mk_expr(right)));
                                } else {
                                    frames.push(Frame::AssignRhs { op: *op, path });
                                    frames.push(Frame::EvalExpr(mk_expr(value)));
                                }
                            }
                        }
                        ExprKind::Binary { op, left, right } => {
                            if *op == BinaryOp::StreamOut {
                                if is_stream_chain(left, "stdout") {
                                    frames.push(Frame::StreamOutLeft {
                                        kind: StreamKind::Stdout,
                                        right: mk_expr(right),
                                    });
                                    frames.push(Frame::EvalExpr(mk_expr(left)));
                                } else if is_stream_chain(left, "stderr") {
                                    frames.push(Frame::StreamOutLeft {
                                        kind: StreamKind::Stderr,
                                        right: mk_expr(right),
                                    });
                                    frames.push(Frame::EvalExpr(mk_expr(left)));
                                } else if let Some(target_path) =
                                    self.resolve_streamable_chain_target(left)
                                {
                                    let kind = StreamKind::Streamable(target_path);
                                    if matches!(
                                        left.kind,
                                        ExprKind::Binary {
                                            op: BinaryOp::StreamOut,
                                            ..
                                        }
                                    ) {
                                        frames.push(Frame::StreamOutLeft {
                                            kind,
                                            right: mk_expr(right),
                                        });
                                        frames
                                            .push(Frame::EvalExpr(mk_expr(left)));
                                    } else {
                                        frames.push(Frame::StreamOutRight { kind });
                                        frames
                                            .push(Frame::EvalExpr(mk_expr(right)));
                                    }
                                } else {
                                    return Err(RuntimeError::with_code(
                                        "type.mismatch",
                                        "operator '<<' requires a stream target (stdout, stderr, or Streamable object); use '<<<' for integer bit shift",
                                    ));
                                }
                            } else if *op == BinaryOp::Pipe {
                                match &right.kind {
                                    ExprKind::Ident(name) if name == "stdout" => {
                                        frames.push(Frame::PipeStdout { is_stderr: false });
                                        frames
                                            .push(Frame::EvalExpr(mk_expr(left)));
                                    }
                                    ExprKind::Ident(name) if name == "stderr" => {
                                        frames.push(Frame::PipeStdout { is_stderr: true });
                                        frames
                                            .push(Frame::EvalExpr(mk_expr(left)));
                                    }
                                    ExprKind::Message {
                                        target,
                                        qualifier,
                                        selector,
                                        args,
                                    } => {
                                        let target_ref = mk_expr(target);
                                        let qual = qualifier.clone();
                                        let sel = selector.clone();
                                        let arg_list = mk_exprs(args);
                                        frames.push(Frame::PipeMsg {
                                            target: target_ref,
                                            qualifier: qual,
                                            selector: sel,
                                            args: arg_list,
                                        });
                                        frames
                                            .push(Frame::EvalExpr(mk_expr(left)));
                                    }
                                    ExprKind::Call { callee, args } => {
                                        let mut matched = None;
                                        if let ExprKind::Ident(func_name) = &callee.kind {
                                            if let Some(func) = self
                                                .funcs
                                                .resolve_global_ref(func_name, "_")
                                                .map_err(|e| {
                                                    RuntimeError::with_code("message.ambiguous", e)
                                                })?
                                            {
                                                let origin = self
                                                    .funcs
                                                    .script_func_origins
                                                    .get(&func.name)
                                                    .cloned();
                                                matched = Some((func, origin));
                                            }
                                        }
                                        if let Some((func, origin)) = matched {
                                            frames.push(Frame::PipeCall {
                                                func,
                                                origin,
                                                args: mk_exprs(args),
                                            });
                                            frames.push(Frame::EvalExpr(mk_expr(left)));
                                        } else {
                                            return Err(RuntimeError::with_code(
                                                "type.mismatch",
                                                "invalid right-hand side for pipeline operator '>>'; use '>>>' for integer bit shift",
                                            ));
                                        }
                                    }
                                    ExprKind::Ident(func_name)
                                        if self.funcs.has_any_global(func_name) =>
                                    {
                                        frames.push(Frame::PipeFuncSingle {
                                            func_name: func_name.clone(),
                                        });
                                        frames
                                            .push(Frame::EvalExpr(mk_expr(left)));
                                    }
                                    ExprKind::Ident(_) | ExprKind::Member { .. } => {
                                        if let Some(target_path) =
                                            self.resolve_streamable_target(right)
                                        {
                                            frames.push(Frame::PipeStreamable { target_path });
                                            frames.push(Frame::EvalExpr(mk_expr(left)));
                                        } else {
                                            return Err(RuntimeError::with_code(
                                                "type.mismatch",
                                                "invalid right-hand side for pipeline operator '>>'; use '>>>' for integer bit shift",
                                            ));
                                        }
                                    }
                                    _ => {
                                        return Err(RuntimeError::with_code(
                                            "type.mismatch",
                                            "invalid right-hand side for pipeline operator '>>'; use '>>>' for integer bit shift",
                                        ));
                                    }
                                }
                            } else if *op == BinaryOp::And {
                                frames.push(Frame::BinaryAndRight {
                                    right: mk_expr(right),
                                });
                                frames.push(Frame::EvalExpr(mk_expr(left)));
                            } else if *op == BinaryOp::Or {
                                frames.push(Frame::BinaryOrRight {
                                    right: mk_expr(right),
                                });
                                frames.push(Frame::EvalExpr(mk_expr(left)));
                            } else {
                                frames.push(Frame::BinaryRight {
                                    op: *op,
                                    right: mk_expr(right),
                                });
                                frames.push(Frame::EvalExpr(mk_expr(left)));
                            }
                        }
                        ExprKind::Unary { op, expr: inner } => {
                            if *op == UnaryOp::Plus {
                                frames.push(Frame::EvalExpr(mk_expr(inner)));
                            } else {
                                frames.push(Frame::UnaryFinish { op: *op });
                                frames.push(Frame::EvalExpr(mk_expr(inner)));
                            }
                        }
                        ExprKind::Index { target, index } => {
                            frames.push(Frame::IndexAfterKey {
                                target: mk_expr(target),
                            });
                            frames.push(Frame::EvalExpr(mk_expr(index)));
                        }
                        ExprKind::Lambda { .. } => {
                            return Err(RuntimeError::with_code(
                                "syntax.invalid_lambda",
                                "lambda expressions are only allowed in call argument positions (ADR-020)",
                            ));
                        }
                        ExprKind::Call { callee, args } => {
                            let mut matched: Option<(
                                FuncRef<'f>,
                                Option<(Option<String>, String)>,
                                Option<String>,
                                Vec<(String, CapturedItem)>,
                                bool,
                            )> = None;
                            if let ExprKind::Ident(func_name) = &callee.kind {
                                if let Some(callable) = self.local_callables.get(func_name).cloned()
                                {
                                    matched = Some((
                                        FuncRef::Owned(callable.func),
                                        None,
                                        callable.origin_boundary,
                                        callable.captures,
                                        callable.is_lambda,
                                    ));
                                } else if let Some(mod_ns) = self.module_scope.clone() {
                                    let l1_key = (mod_ns.clone(), func_name.clone());
                                    if let Some(func) = self.local_module_funcs.get(&l1_key).cloned()
                                    {
                                        let origin = self
                                            .local_module_func_origins
                                            .get(&l1_key)
                                            .or_else(|| self.funcs.module_func_origins.get(&l1_key))
                                            .cloned();
                                        matched = Some((
                                            FuncRef::Owned(std::rc::Rc::new(func)),
                                            Some((None, mod_ns)),
                                            origin,
                                            Vec::new(),
                                            false,
                                        ));
                                    } else if let Some(func) = self.funcs.module_funcs.get(&l1_key)
                                    {
                                        let origin = self
                                            .local_module_func_origins
                                            .get(&l1_key)
                                            .or_else(|| self.funcs.module_func_origins.get(&l1_key))
                                            .cloned();
                                        matched = Some((
                                            FuncRef::Borrowed(func),
                                            Some((None, mod_ns)),
                                            origin,
                                            Vec::new(),
                                            false,
                                        ));
                                    }
                                }
                                if matched.is_none() {
                                    if let Some(func) = self
                                        .funcs
                                        .resolve_global_ref(func_name, "_")
                                        .map_err(|e| {
                                            RuntimeError::with_code("message.ambiguous", e)
                                        })?
                                    {
                                        let origin = self
                                            .funcs
                                            .script_func_origins
                                            .get(&func.name)
                                            .cloned();
                                        matched = Some((
                                            FuncRef::Borrowed(func),
                                            None,
                                            origin,
                                            Vec::new(),
                                            false,
                                        ));
                                    }
                                }
                            }
                            if let Some((func, target_binding, origin, captures, is_lambda)) =
                                matched
                            {
                                if args.is_empty() {
                                    self.push_call_frame(
                                        frames,
                                        CallSpec {
                                            func,
                                            target_binding,
                                            origin_boundary: origin,
                                            captures,
                                            is_lambda,
                                            args: Vec::new(),
                                            arg_boundaries: Vec::new(),
                                            arg_callables: Vec::new(),
                                        },
                                    )?;
                                } else {
                                    let first = mk_expr(&args[0]);
                                    frames.push(Frame::CallArgs {
                                        func,
                                        target_binding,
                                        origin,
                                        captures,
                                        is_lambda,
                                        args: mk_exprs(args),
                                        idx: 1,
                                        values: Vec::with_capacity(args.len()),
                                        boundaries: Vec::with_capacity(args.len()),
                                        callables: Vec::with_capacity(args.len()),
                                    });
                                    if let Some(callable) =
                                        self.try_capture_callable(first.as_expr())?
                                    {
                                        val_stack.push(Value::Void);
                                        if let Some(Frame::CallArgs {
                                            boundaries,
                                            callables,
                                            ..
                                        }) = frames.last_mut()
                                        {
                                            boundaries.push(None);
                                            callables.push(Some(callable));
                                        }
                                    } else if let Some(snap) =
                                        self.try_capture_boundary_or_clone(first.as_expr())?
                                    {
                                        val_stack.push(Value::Void);
                                        if let Some(Frame::CallArgs {
                                            boundaries,
                                            callables,
                                            ..
                                        }) = frames.last_mut()
                                        {
                                            boundaries.push(Some(snap));
                                            callables.push(None);
                                        }
                                    } else {
                                        if let Some(Frame::CallArgs {
                                            boundaries,
                                            callables,
                                            ..
                                        }) = frames.last_mut()
                                        {
                                            boundaries.push(None);
                                            callables.push(None);
                                        }
                                        frames.push(Frame::EvalExpr(first));
                                    }
                                }
                            } else {
                                return Err(RuntimeError::with_code(
                                    "name.undefined",
                                    format!("undefined function '{}'", format_callee_name(callee)),
                                ));
                            }
                        }
                        ExprKind::Message {
                            target,
                            qualifier,
                            selector,
                            args,
                        } => {
                            if let Ok(target_path) =
                                self.resolve_message_target(target, qualifier.as_deref(), selector)
                            {
                                if args.is_empty() {
                                    if is_callback_namespace(&target_path) && qualifier.is_none() {
                                        let val =
                                            self.dispatch_callback_message(&target_path, selector, &[], &[])?;
                                        val_stack.push(val);
                                    } else {
                                        match self.dispatch_message(
                                            &target_path,
                                            qualifier.as_deref(),
                                            selector,
                                            &[],
                                        )? {
                                            DispatchOutcome::Value(v) => val_stack.push(v),
                                            DispatchOutcome::Call(spec) => {
                                                self.push_call_frame(frames, spec)?;
                                            }
                                        }
                                    }
                                } else {
                                    let first = mk_expr(&args[0]);
                                    frames.push(Frame::MsgArgs {
                                        target_path,
                                        qualifier: qualifier.clone(),
                                        selector: selector.clone(),
                                        args: mk_exprs(args),
                                        idx: 1,
                                        values: Vec::with_capacity(args.len()),
                                        boundaries: Vec::with_capacity(args.len()),
                                        callables: Vec::with_capacity(args.len()),
                                    });
                                    if let Some(callable) =
                                        self.try_capture_callable(first.as_expr())?
                                    {
                                        val_stack.push(Value::Void);
                                        if let Some(Frame::MsgArgs {
                                            boundaries,
                                            callables,
                                            ..
                                        }) = frames.last_mut()
                                        {
                                            boundaries.push(None);
                                            callables.push(Some(callable));
                                        }
                                    } else if let Some(snap) =
                                        self.try_capture_boundary_or_clone(first.as_expr())?
                                    {
                                        val_stack.push(Value::Void);
                                        if let Some(Frame::MsgArgs {
                                            boundaries,
                                            callables,
                                            ..
                                        }) = frames.last_mut()
                                        {
                                            boundaries.push(Some(snap));
                                            callables.push(None);
                                        }
                                    } else {
                                        if let Some(Frame::MsgArgs {
                                            boundaries,
                                            callables,
                                            ..
                                        }) = frames.last_mut()
                                        {
                                            boundaries.push(None);
                                            callables.push(None);
                                        }
                                        frames.push(Frame::EvalExpr(first));
                                    }
                                }
                            } else {
                                frames.push(Frame::MsgValueFallback {
                                    selector: selector.clone(),
                                    qualifier_none: qualifier.is_none(),
                                    args_empty: args.is_empty(),
                                });
                                frames.push(Frame::EvalExpr(mk_expr(target)));
                            }
                        }
                        ExprKind::PipeRecover {
                            expr: inner,
                            err_var,
                            recover_body,
                        } => {
                            let snapshot = self.take_snapshot();
                            frames.push(Frame::PipeRecover {
                                err_var: err_var.clone(),
                                recover_body: mk_stmts(recover_body),
                                snapshot,
                            });
                            frames.push(Frame::EvalExpr(mk_expr(inner)));
                        }
                    }

        Ok(())
    }

    fn drive<'a>(
        &mut self,
        frames: &mut Vec<Frame<'a, 'f>>,
        val_stack: &mut Vec<Value>,
    ) -> Result<ControlFlow, RuntimeError>
    where
        'f: 'a,
    {
        let mut pending_cf: Option<ControlFlow> = None;
        let mut pending_err: Option<RuntimeError> = None;

        while let Some(frame) = frames.pop() {
            // Unwind on runtime error until a `TryAttempt` or `PipeRecover` handler catches it
            if let Some(err) = pending_err.take() {
                if err.is_exit() {
                    // Nothing is rolled back or caught: the block ends here with what it has done.
                    if let Frame::CallReturn { saved, .. } = frame {
                        self.pop_call_frame(*saved);
                    }
                    pending_err = Some(err);
                    continue;
                }
                match frame {
                    Frame::TryAttempt {
                        body,
                        err_var,
                        recover_body,
                        attempt,
                        max_attempts,
                        snapshot,
                    } => {
                        self.restore_snapshot(*snapshot);
                        // ADR-010: Non-retryable errors (including `bail` and stack overflow)
                        // stop immediately after 1 attempt
                        if err.retryable && attempt < max_attempts {
                            let next_snap = self.take_snapshot();
                            frames.push(Frame::TryAttempt {
                                body: body.clone(),
                                err_var,
                                recover_body,
                                attempt: attempt + 1,
                                max_attempts,
                                snapshot: next_snap,
                            });
                            frames.push(Frame::ExecStmts {
                                stmts: body,
                                idx: 0,
                                skip_define: false,
                            });
                        } else if let Some(rbody) = recover_body {
                            self.bind_recover_scope(
                                frames,
                                err_var.as_deref(),
                                &err,
                                attempt,
                                rbody,
                            );
                        } else {
                            pending_err = Some(err);
                        }
                    }
                    Frame::PipeRecover {
                        err_var,
                        recover_body,
                        snapshot,
                    } => {
                        self.restore_snapshot(*snapshot);
                        let prev_last = self.last_expr_value.take();
                        frames.push(Frame::PipeRecoverFinish { prev_last });
                        self.bind_recover_scope(
                            frames,
                            err_var.as_deref(),
                            &err,
                            1,
                            recover_body,
                        );
                    }
                    _ => {
                        // Discard intermediate frames; enclosing handler restores full snapshot
                        pending_err = Some(err);
                    }
                }
                continue;
            }

            // Unwind on `return` / `break` / `continue` / `eof`
            if let Some(cf) = pending_cf.take() {
                match (&cf, frame) {
                    (
                        ControlFlow::Return(v),
                        Frame::CallReturn {
                            func_name,
                            return_type,
                            saved,
                        },
                    ) => {
                        let ret_val = v.clone();
                        self.pop_call_frame(*saved);
                        if let Some(ret_ty) = &return_type {
                            let expected = ret_ty.join(".");
                            if !value_matches_type(&ret_val, &expected) {
                                pending_err = Some(RuntimeError::with_code(
                                    "type.mismatch",
                                    format!(
                                        "TypeError: func '{}' return value expects type '{}', got {:?} (ADR-016)",
                                        func_name, expected, ret_val
                                    ),
                                ));
                                continue;
                            }
                        }
                        val_stack.push(ret_val);
                    }
                    (ControlFlow::Break, Frame::SwitchBody) => {
                        // ADR-014: C-style `break` exits only the innermost `switch`
                    }
                    (
                        ControlFlow::Break | ControlFlow::Eof,
                        Frame::LoopStep { .. },
                    ) => {
                        // Exit innermost loop
                    }
                    (
                        ControlFlow::Continue,
                        Frame::LoopStep {
                            body,
                            iters,
                            kind,
                            ..
                        },
                    ) => {
                        let next_phase = match &kind {
                            LoopKind::Loop => LoopPhase::Body,
                            LoopKind::While { .. } => LoopPhase::Cond,
                            // ADR-014: `do-while` continue skips trailing condition -> loop header
                            LoopKind::DoWhile { .. } => LoopPhase::Body,
                            LoopKind::For { .. } => LoopPhase::ForPost,
                        };
                        frames.push(Frame::LoopStep {
                            body,
                            iters,
                            kind,
                            phase: next_phase,
                        });
                    }
                    (
                        ControlFlow::Break | ControlFlow::Eof,
                        Frame::ForEachStep {
                            ident, prev_map, ..
                        },
                    ) => {
                        if let Some(prev) = prev_map {
                            self.name_map.insert(ident, prev);
                        } else {
                            self.name_map.remove(&ident);
                        }
                    }
                    (
                        ControlFlow::Continue,
                        Frame::ForEachStep {
                            ident,
                            elements,
                            idx,
                            body,
                            prev_map,
                        },
                    ) => {
                        frames.push(Frame::ForEachStep {
                            ident,
                            elements,
                            idx,
                            body,
                            prev_map,
                        });
                    }
                    (ControlFlow::Return(_), Frame::ForEachStep { ident, prev_map, .. }) => {
                        if let Some(prev) = prev_map {
                            self.name_map.insert(ident, prev);
                        } else {
                            self.name_map.remove(&ident);
                        }
                        pending_cf = Some(cf);
                    }
                    (_, Frame::RecoverScope { prev_binding }) => {
                        self.restore_recover_binding(prev_binding);
                        pending_cf = Some(cf);
                    }
                    (
                        ControlFlow::Return(v),
                        Frame::PipeRecoverFinish { prev_last },
                    ) => {
                        self.last_expr_value = prev_last;
                        val_stack.push(v.clone());
                    }
                    (_, Frame::PipeRecoverFinish { prev_last }) => {
                        self.last_expr_value = prev_last;
                        pending_cf = Some(cf);
                    }
                    _ => {
                        pending_cf = Some(cf);
                    }
                }
                continue;
            }

            // Normal execution step
            let step_res: Result<(), RuntimeError> = (|| match frame {
                Frame::ExecStmts {
                    stmts,
                    idx,
                    skip_define,
                } => {
                    let mut cur = idx;
                    while let Some(s) = stmts.get(cur) {
                        cur += 1;
                        if skip_define && matches!(s.as_stmt(), Stmt::Define(_)) {
                            continue;
                        }
                        frames.push(Frame::ExecStmts {
                            stmts,
                            idx: cur,
                            skip_define,
                        });
                        frames.push(Frame::ExecStmt(s));
                        break;
                    }
                    Ok(())
                }
                Frame::ExecStmt(stmt_ref) => {
                    match stmt_ref {
                        StmtRef::Borrowed(stmt) => pending_cf = self.step_exec_stmt(
                            stmt,
                            frames,
                            ExprRef::Borrowed,
                            StmtList::Borrowed,
                            |d| VarDeclRef::Borrowed(d),
                            |el| ElseIfList::Borrowed(el),
                            |cs| SwitchCaseList::Borrowed(cs),
                        )?,
                        StmtRef::Owned(ref stmt) => pending_cf = self.step_exec_stmt(
                            stmt,
                            frames,
                            |e| ExprRef::Owned(e.clone()),
                            |ss| StmtList::Owned(std::rc::Rc::new(ss.to_vec())),
                            |d| VarDeclRef::Owned(d.clone()),
                            |el| ElseIfList::Owned(std::rc::Rc::new(el.to_vec())),
                            |cs| SwitchCaseList::Owned(std::rc::Rc::new(cs.to_vec())),
                        )?,
                    }
                    Ok(())
                }
                Frame::VarDeclNext { decl, idx } => {
                    let init_ref = match &decl {
                        VarDeclRef::Borrowed(d) => match &d.bindings.get(idx) {
                            Some(b) => match &b.init {
                                Some(e) => Ok(Some(ExprRef::Borrowed(e))),
                                None => Err(RuntimeError::with_code(
                                    "type.mismatch",
                                    format!("variable '{}' must be initialized (ADR-011)", b.name),
                                )),
                            },
                            None => Ok(None),
                        },
                        VarDeclRef::Owned(d) => match &d.bindings.get(idx) {
                            Some(b) => match &b.init {
                                Some(e) => Ok(Some(ExprRef::Owned(e.clone()))),
                                None => Err(RuntimeError::with_code(
                                    "type.mismatch",
                                    format!("variable '{}' must be initialized (ADR-011)", b.name),
                                )),
                            },
                            None => Ok(None),
                        },
                    }?;
                    if let Some(expr_ref) = init_ref {
                        if let Some(snap) =
                            self.try_eval_clone_or_reject_boundary(expr_ref.as_expr())?
                        {
                            let (b_name, b_hint, is_const, is_strict) = {
                                let d = decl.as_decl();
                                let b = &d.bindings[idx];
                                (b.name.clone(), b.type_hint.clone(), d.is_const, d.is_strict)
                            };
                            let path = if self.in_func {
                                let local = format!("__arg.{b_name}");
                                self.name_map.insert(b_name.clone(), local.clone());
                                local
                            } else {
                                match self.name_map.get(&b_name) {
                                    Some(p) => p.clone(),
                                    None => {
                                        let local = format!("__arg.{b_name}");
                                        self.name_map.insert(b_name.clone(), local.clone());
                                        local
                                    }
                                }
                            };
                            self.store_cloned_boundary(
                                &path,
                                snap,
                                is_const,
                                is_strict,
                                b_hint.as_deref(),
                            )?;
                            frames.push(Frame::VarDeclNext {
                                decl,
                                idx: idx + 1,
                            });
                        } else {
                            frames.push(Frame::VarDeclStore { decl, idx });
                            frames.push(Frame::EvalExpr(expr_ref));
                        }
                    }
                    Ok(())
                }
                Frame::VarDeclStore { decl, idx } => {
                    let val = val_stack.pop().unwrap_or(Value::Void);
                    let (b_name, b_hint, is_const, is_strict) = {
                        let d = decl.as_decl();
                        let b = &d.bindings[idx];
                        (b.name.clone(), b.type_hint.clone(), d.is_const, d.is_strict)
                    };
                    if matches!(val, Value::Void) {
                        return Err(RuntimeError::with_code(
                            "type.mismatch",
                            format!(
                                "cannot initialize variable '{}' with void result of a function with no return value (ADR-011)",
                                b_name
                            ),
                        ));
                    }
                    let path = if self.in_func {
                        let local = format!("__arg.{b_name}");
                        self.name_map.insert(b_name.clone(), local.clone());
                        local
                    } else {
                        match self.name_map.get(&b_name) {
                            Some(p) => p.clone(),
                            None => {
                                let local = format!("__arg.{b_name}");
                                self.name_map.insert(b_name.clone(), local.clone());
                                local
                            }
                        }
                    };
                    if let Some(hint) = &b_hint {
                        let expected = hint.join(".");
                        if !value_matches_type(&val, &expected) {
                            return Err(RuntimeError::with_code(
                                "type.mismatch",
                                format!(
                                    "TypeError: variable '{}' expects type '{}', got {:?} (implicit conversion is forbidden; use ':{}')",
                                    b_name, expected, val, expected
                                ),
                            ));
                        }
                        self.type_constraints.insert(path.clone(), expected);
                    }
                    if !path.starts_with(ARG_RANGE_START) && !self.memory.contains_key(&path) {
                        self.ext_map_valid = false;
                    }
                    self.memory.insert(path.clone(), val);
                    if is_const {
                        self.const_paths.insert(path.clone());
                    }
                    if is_strict && !path.starts_with(ARG_RANGE_START) {
                        self.strict_paths.insert(path);
                    }
                    frames.push(Frame::VarDeclNext {
                        decl,
                        idx: idx + 1,
                    });
                    Ok(())
                }
                Frame::ExprStmtFinish {
                    is_side_effect_only,
                } => {
                    let val = val_stack.pop().unwrap_or(Value::Void);
                    if self.eof_hit {
                        self.eof_hit = false;
                        pending_cf = Some(ControlFlow::Eof);
                    } else if !is_side_effect_only {
                        self.last_expr_value = Some(val);
                    }
                    Ok(())
                }
                Frame::DiscardValue => {
                    let _ = val_stack.pop();
                    Ok(())
                }
                Frame::ReplaceTopValue(val) => {
                    let _ = val_stack.pop();
                    val_stack.push(val);
                    Ok(())
                }
                Frame::IfBranch {
                    cond_label,
                    then_body,
                    else_ifs,
                    else_body,
                    elif_idx,
                } => {
                    let cond_val = val_stack.pop().unwrap_or(Value::Void);
                    if expect_bool(&cond_val, cond_label)? {
                        frames.push(Frame::ExecStmts {
                            stmts: then_body,
                            idx: 0,
                            skip_define: false,
                        });
                    } else if let Some((next_cond, next_body)) = else_ifs.get(elif_idx) {
                        frames.push(Frame::IfBranch {
                            cond_label: "else if condition",
                            then_body: next_body,
                            else_ifs,
                            else_body,
                            elif_idx: elif_idx + 1,
                        });
                        frames.push(Frame::EvalExpr(next_cond));
                    } else if let Some(eb) = else_body {
                        frames.push(Frame::ExecStmts {
                            stmts: eb,
                            idx: 0,
                            skip_define: false,
                        });
                    }
                    Ok(())
                }
                Frame::SwitchMatch { cases, default } => {
                    let target = val_stack.pop().unwrap_or(Value::Void);
                    let mut seen_labels: Vec<Value> = Vec::new();
                    let mut matched_case_idx: Option<usize> = None;

                    // ADR-013: Validate all case labels upfront (const-only, strict type match, no duplicates)
                    for (idx, case) in cases.as_slice().iter().enumerate() {
                        for label in &case.labels {
                            let case_val = match label {
                                muton_lang::ast::CaseLabel::Literal(lit) => literal_to_value(lit),
                                muton_lang::ast::CaseLabel::ConstPath(parts) => {
                                    let raw = parts.join(".");
                                    let path = if parts.len() == 1 {
                                        self.lookup_name(&parts[0])
                                            .map(str::to_string)
                                            .unwrap_or_else(|| raw.clone())
                                    } else if let Some(first_mapped) = self.lookup_name(&parts[0]) {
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
                            // A label is a literal, and a byte has no literal of its own. It is
                            // compared as a number, like `==` does (ADR-028).
                            let case_val = match (&target, &case_val) {
                                (Value::Byte(_), Value::Int(_)) => case_val
                                    .cast_to("byte")
                                    .map_err(|e| RuntimeError::with_code(e.code, e.message))?,
                                _ => case_val,
                            };
                            if std::mem::discriminant(&target) != std::mem::discriminant(&case_val)
                            {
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
                            if matched_case_idx.is_none() && values_equal(&target, &case_val) {
                                matched_case_idx = Some(idx);
                            }
                            seen_labels.push(case_val);
                        }
                    }

                    if let Some(idx) = matched_case_idx {
                        let body = cases.body_at(idx);
                        frames.push(Frame::SwitchBody);
                        frames.push(Frame::ExecStmts {
                            stmts: body,
                            idx: 0,
                            skip_define: false,
                        });
                    } else if let Some(def) = default {
                        frames.push(Frame::SwitchBody);
                        frames.push(Frame::ExecStmts {
                            stmts: def,
                            idx: 0,
                            skip_define: false,
                        });
                    }
                    Ok(())
                }
                Frame::SwitchBody => Ok(()),
                Frame::ReturnFinish => {
                    let v = val_stack.pop().unwrap_or(Value::Void);
                    pending_cf = Some(ControlFlow::Return(v));
                    Ok(())
                }
                Frame::BailEval {
                    second_arg,
                    first_val,
                } => {
                    let v = val_stack.pop().unwrap_or(Value::Void);
                    match (first_val, second_arg) {
                        (None, None) => match v {
                            Value::Int(code) => return Err(RuntimeError::bailed(code, "")),
                            Value::String(msg) => return Err(RuntimeError::bailed(-1, visible_text(&msg))),
                            other => {
                                return Err(RuntimeError::with_code(
                                    "type.mismatch",
                                    format!(
                                        "bail argument must be integer or string, got {:?}",
                                        other
                                    ),
                                ));
                            }
                        },
                        (None, Some(arg2)) => {
                            frames.push(Frame::BailEval {
                                second_arg: None,
                                first_val: Some(v),
                            });
                            frames.push(Frame::EvalExpr(arg2));
                        }
                        (Some(first), None) => match (first, v) {
                            (Value::Int(code), Value::String(msg)) => {
                                return Err(RuntimeError::bailed(code, visible_text(&msg)));
                            }
                            (a, b) => {
                                return Err(RuntimeError::with_code(
                                    "type.mismatch",
                                    format!(
                                        "bail with 2 arguments requires (integer, string), got ({:?}, {:?})",
                                        a, b
                                    ),
                                ));
                            }
                        },
                        (Some(_), Some(_)) => unreachable!(),
                    }
                    Ok(())
                }
                Frame::ConditionCheck => {
                    let val = val_stack.pop().unwrap_or(Value::Void);
                    if !expect_bool(&val, "condition statement")? {
                        pending_cf = Some(ControlFlow::Break);
                    }
                    Ok(())
                }
                Frame::LoopStep {
                    body,
                    mut iters,
                    kind,
                    phase,
                } => {
                    match phase {
                        LoopPhase::Cond => match &kind {
                            LoopKind::While { cond } => {
                                cooperative_loop_yield(&mut iters);
                                let c = cond.clone();
                                frames.push(Frame::LoopStep {
                                    body,
                                    iters,
                                    kind,
                                    phase: LoopPhase::AfterCond,
                                });
                                frames.push(Frame::EvalExpr(c));
                            }
                            LoopKind::For { cond, .. } => {
                                cooperative_loop_yield(&mut iters);
                                if let Some(c) = cond.clone() {
                                    frames.push(Frame::LoopStep {
                                        body,
                                        iters,
                                        kind,
                                        phase: LoopPhase::AfterCond,
                                    });
                                    frames.push(Frame::EvalExpr(c));
                                } else {
                                    frames.push(Frame::LoopStep {
                                        body,
                                        iters,
                                        kind,
                                        phase: LoopPhase::Body,
                                    });
                                }
                            }
                            _ => {
                                frames.push(Frame::LoopStep {
                                    body,
                                    iters,
                                    kind,
                                    phase: LoopPhase::Body,
                                });
                            }
                        },
                        LoopPhase::AfterCond => {
                            let cond_val = val_stack.pop().unwrap_or(Value::Void);
                            let label = match &kind {
                                LoopKind::While { .. } => "while condition",
                                LoopKind::DoWhile { .. } => "do-while condition",
                                LoopKind::For { .. } => "for condition",
                                LoopKind::Loop => "condition",
                            };
                            if expect_bool(&cond_val, label)? {
                                frames.push(Frame::LoopStep {
                                    body,
                                    iters,
                                    kind,
                                    phase: LoopPhase::Body,
                                });
                            }
                        }
                        LoopPhase::Body => {
                            if matches!(kind, LoopKind::Loop | LoopKind::DoWhile { .. }) {
                                cooperative_loop_yield(&mut iters);
                            }
                            let skip_define = matches!(kind, LoopKind::Loop);
                            let next_phase = match &kind {
                                LoopKind::Loop => LoopPhase::Body,
                                LoopKind::While { .. } => LoopPhase::Cond,
                                LoopKind::DoWhile { .. } => LoopPhase::DoWhileCond,
                                LoopKind::For { .. } => LoopPhase::ForPost,
                            };
                            let run_body = body.clone();
                            frames.push(Frame::LoopStep {
                                body,
                                iters,
                                kind,
                                phase: next_phase,
                            });
                            frames.push(Frame::ExecStmts {
                                stmts: run_body,
                                idx: 0,
                                skip_define,
                            });
                        }
                        LoopPhase::DoWhileCond => {
                            if let LoopKind::DoWhile { cond } = &kind {
                                let c = cond.clone();
                                frames.push(Frame::LoopStep {
                                    body,
                                    iters,
                                    kind,
                                    phase: LoopPhase::AfterCond,
                                });
                                frames.push(Frame::EvalExpr(c));
                            }
                        }
                        LoopPhase::ForPost => {
                            if let LoopKind::For { post: Some(p), .. } = &kind {
                                let p = p.clone();
                                frames.push(Frame::LoopStep {
                                    body,
                                    iters,
                                    kind,
                                    phase: LoopPhase::Cond,
                                });
                                frames.push(Frame::DiscardValue);
                                frames.push(Frame::EvalExpr(p));
                            } else {
                                frames.push(Frame::LoopStep {
                                    body,
                                    iters,
                                    kind,
                                    phase: LoopPhase::Cond,
                                });
                            }
                        }
                    }
                    Ok(())
                }
                Frame::ForEachIter { ident, body } => {
                    let iter_val = val_stack.pop().unwrap_or(Value::Void);
                    if iter_val.element_count().is_none() {
                        return Err(RuntimeError::with_code(
                            "type.mismatch",
                            format!("foreach expects an array, found {iter_val:?}"),
                        ));
                    }
                    let item_key = format!("__arg.{ident}");
                    let prev_map = self.name_map.insert(ident.clone(), item_key);
                    frames.push(Frame::ForEachStep {
                        ident,
                        elements: iter_val,
                        idx: 0,
                        body,
                        prev_map,
                    });
                    Ok(())
                }
                Frame::ForEachStep {
                    ident,
                    elements,
                    idx,
                    body,
                    prev_map,
                } => {
                    if let Some(elem) = elements.element(idx) {
                        let item_key = format!("__arg.{ident}");
                        self.memory.insert(item_key, elem);
                        let run_body = body.clone();
                        frames.push(Frame::ForEachStep {
                            ident,
                            elements,
                            idx: idx + 1,
                            body,
                            prev_map,
                        });
                        frames.push(Frame::ExecStmts {
                            stmts: run_body,
                            idx: 0,
                            skip_define: false,
                        });
                    } else if let Some(prev) = prev_map {
                        self.name_map.insert(ident, prev);
                    } else {
                        self.name_map.remove(&ident);
                    }
                    Ok(())
                }
                Frame::TryStart {
                    body,
                    err_var,
                    recover_body,
                } => {
                    let max_attempts = match val_stack.pop().unwrap_or(Value::Void) {
                        Value::Int(n) if n >= 1 => n,
                        Value::Int(n) => {
                            return Err(RuntimeError::new(format!(
                                "retry count must be >= 1, got {n}"
                            )));
                        }
                        other => {
                            return Err(RuntimeError::with_code(
                                "type.mismatch",
                                format!("retry count must be an integer, got {other:?}"),
                            ));
                        }
                    };
                    let snapshot = self.take_snapshot();
                    frames.push(Frame::TryAttempt {
                        body: body.clone(),
                        err_var,
                        recover_body,
                        attempt: 1,
                        max_attempts,
                        snapshot,
                    });
                    frames.push(Frame::ExecStmts {
                        stmts: body,
                        idx: 0,
                        skip_define: false,
                    });
                    Ok(())
                }
                Frame::TryAttempt { .. } => Ok(()),
                Frame::RecoverScope { prev_binding } => {
                    self.restore_recover_binding(prev_binding);
                    Ok(())
                }
                Frame::PipeRecover { .. } => Ok(()),
                Frame::PipeRecoverFinish { prev_last } => {
                    let result = self.last_expr_value.take().unwrap_or(Value::Void);
                    self.last_expr_value = prev_last;
                    val_stack.push(result);
                    Ok(())
                }
                Frame::CallReturn {
                    func_name,
                    return_type,
                    saved,
                } => {
                    self.pop_call_frame(*saved);
                    let result = Value::Void;
                    if let Some(ret_ty) = &return_type {
                        let expected = ret_ty.join(".");
                        if !value_matches_type(&result, &expected) {
                            return Err(RuntimeError::with_code(
                                "type.mismatch",
                                format!(
                                    "TypeError: func '{}' return value expects type '{}', got {:?} (ADR-016)",
                                    func_name, expected, result
                                ),
                            ));
                        }
                    }
                    val_stack.push(result);
                    Ok(())
                }
                Frame::EvalExpr(expr_ref) => {
                    match expr_ref {
                        ExprRef::Borrowed(expr) => self.step_eval_expr(
                            expr,
                            frames,
                            val_stack,
                            ExprRef::Borrowed,
                            ExprList::Borrowed,
                            StmtList::Borrowed,
                        )?,
                        ExprRef::Owned(ref expr) => self.step_eval_expr(
                            expr,
                            frames,
                            val_stack,
                            |e| ExprRef::Owned(e.clone()),
                            |es| ExprList::Owned(std::rc::Rc::new(es.to_vec())),
                            |ss| StmtList::Owned(std::rc::Rc::new(ss.to_vec())),
                        )?,
                    }
                    Ok(())
                }
                Frame::ArrayElem {
                    elems,
                    idx,
                    mut values,
                } => {
                    values.push(val_stack.pop().unwrap_or(Value::Void));
                    if let Some(next) = elems.get(idx) {
                        frames.push(Frame::ArrayElem {
                            elems,
                            idx: idx + 1,
                            values,
                        });
                        frames.push(Frame::EvalExpr(next));
                    } else {
                        val_stack.push(nested_array(values)?);
                    }
                    Ok(())
                }
                Frame::AssignKey { op, base, value } => {
                    let key = match val_stack.pop().unwrap_or(Value::Void) {
                        Value::String(s) => s,
                        other => {
                            return Err(RuntimeError::with_code(
                                "type.mismatch",
                                format!(
                                    "dynamic object key assignment expects string key, found {other:?}"
                                ),
                            ));
                        }
                    };
                    let path = resolve_key_cow(&self.memory, &base, visible_text(&key));
                    if self.in_lambda && !path.starts_with(ARG_RANGE_START) {
                        return Err(self.lambda_uncaptured_write_error(&base));
                    }
                    self.check_writable(&path)?;
                    frames.push(Frame::AssignRhs { op, path });
                    frames.push(Frame::EvalExpr(value));
                    Ok(())
                }
                Frame::AssignRhs { op, path } => {
                    let rhs = val_stack.pop().unwrap_or(Value::Void);
                    if matches!(rhs, Value::Void) {
                        return Err(RuntimeError::with_code(
                            "type.mismatch",
                            format!(
                                "cannot assign void result of a function with no return value to '{}' (ADR-011)",
                                path
                            ),
                        ));
                    }
                    if self.redeclares_const(&path) {
                        if let Some(held) = self.held_const(&path) {
                            if op != AssignOp::Assign || *held != rhs {
                                return Err(const_redeclared(&path, Some((held, &rhs))));
                            }
                        } else if !capture_entries(&self.memory, &path).is_empty() {
                            return Err(const_redeclared(&path, None));
                        }
                    }
                    let new_val = match op {
                        AssignOp::Assign => rhs,
                        // v0.2.3: append a string in place. `Arc::make_mut` copies the
                        // current string first only when something else (another
                        // variable, a block or try snapshot, history) still shares it,
                        // so value semantics and rollback are unchanged.
                        AssignOp::AddAssign
                            if matches!(
                                (&rhs, self.memory.get(&path)),
                                (Value::String(_), Some(Value::String(_)))
                            ) =>
                        {
                            let Some(slot) = self.memory.get_mut(&path) else {
                                unreachable!()
                            };
                            if let (Value::String(cur), Value::String(r)) = (&mut *slot, &rhs) {
                                if visible_text(cur).len() != cur.len() {
                                    *cur = Arc::new(visible_text(cur).to_string());
                                }
                                Arc::make_mut(cur).push_str(visible_text(r));
                            }
                            slot.clone()
                        }
                        _ => {
                            let cur = self.memory.get(&path).cloned().ok_or_else(|| {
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
                    self.check_declared_type(&path, &new_val)?;
                    if !path.starts_with(ARG_RANGE_START) && !self.memory.contains_key(&path) {
                        self.ext_map_valid = false;
                    }
                    self.memory.insert(path.clone(), new_val.clone());
                    self.deleted_paths.remove(&path);
                    self.mutated_paths.insert(path.clone());
                    if self.pending_consts.remove(&path) {
                        self.const_paths.insert(path);
                    }
                    val_stack.push(new_val);
                    Ok(())
                }
                Frame::StreamOutLeft { kind, right } => {
                    let _ = val_stack.pop();
                    frames.push(Frame::StreamOutRight { kind });
                    frames.push(Frame::EvalExpr(right));
                    Ok(())
                }
                Frame::StreamOutRight { kind } => {
                    let val = val_stack.pop().unwrap_or(Value::Void);
                    match kind {
                        StreamKind::Stdout => {
                            if !self.eof_hit {
                                let s = val.to_string();
                                self.stdio.emit_stdout(&s);
                                self.stdout.push_str(&s);
                            }
                            val_stack.push(Value::str("<stdout>".to_string()));
                        }
                        StreamKind::Stderr => {
                            if !self.eof_hit {
                                let s = val.to_string();
                                self.stdio.emit_stderr(&s);
                                self.stderr.push_str(&s);
                            }
                            val_stack.push(Value::str("<stderr>".to_string()));
                        }
                        StreamKind::Streamable(target_path) => {
                            let stream_tag = Value::str(format!("<stream:{target_path}>"));
                            if !self.eof_hit {
                                match self.dispatch_message(&target_path, None, "write", &[val])? {
                                    DispatchOutcome::Value(_) => val_stack.push(stream_tag),
                                    DispatchOutcome::Call(spec) => {
                                        frames.push(Frame::ReplaceTopValue(stream_tag));
                                        self.push_call_frame(frames, spec)?;
                                    }
                                }
                            } else {
                                val_stack.push(stream_tag);
                            }
                        }
                    }
                    Ok(())
                }
                Frame::PipeStdout { is_stderr } => {
                    let val = val_stack.pop().unwrap_or(Value::Void);
                    if !self.eof_hit {
                        let s = val.to_string();
                        if is_stderr {
                            self.stdio.emit_stderr(&s);
                            self.stderr.push_str(&s);
                        } else {
                            self.stdio.emit_stdout(&s);
                            self.stdout.push_str(&s);
                        }
                    }
                    val_stack.push(val);
                    Ok(())
                }
                Frame::PipeMsg {
                    target,
                    qualifier,
                    selector,
                    args,
                } => {
                    let piped = val_stack.pop().unwrap_or(Value::Void);
                    if self.eof_hit {
                        val_stack.push(Value::Void);
                    } else {
                        let target_path = self.resolve_message_target(
                            target.as_expr(),
                            qualifier.as_deref(),
                            &selector,
                        )?;
                        let mut values = Vec::with_capacity(args.len() + 1);
                        values.push(piped);
                        if let Some(first) = args.get(0) {
                            frames.push(Frame::MsgArgs {
                                target_path,
                                qualifier,
                                selector,
                                args,
                                idx: 1,
                                values,
                                boundaries: vec![None],
                                callables: vec![None],
                            });
                            if let Some(callable) = self.try_capture_callable(first.as_expr())? {
                                val_stack.push(Value::Void);
                                if let Some(Frame::MsgArgs {
                                    boundaries,
                                    callables,
                                    ..
                                }) = frames.last_mut()
                                {
                                    boundaries.push(None);
                                    callables.push(Some(callable));
                                }
                            } else if let Some(snap) =
                                self.try_capture_boundary_or_clone(first.as_expr())?
                            {
                                val_stack.push(Value::Void);
                                if let Some(Frame::MsgArgs {
                                    boundaries,
                                    callables,
                                    ..
                                }) = frames.last_mut()
                                {
                                    boundaries.push(Some(snap));
                                    callables.push(None);
                                }
                            } else {
                                if let Some(Frame::MsgArgs {
                                    boundaries,
                                    callables,
                                    ..
                                }) = frames.last_mut()
                                {
                                    boundaries.push(None);
                                    callables.push(None);
                                }
                                frames.push(Frame::EvalExpr(first));
                            }
                        } else if is_callback_namespace(&target_path) && qualifier.is_none() {
                            let val = self.dispatch_callback_message(&target_path, &selector, &values, &[None])?;
                            val_stack.push(val);
                        } else {
                            match self.dispatch_message(
                                &target_path,
                                qualifier.as_deref(),
                                &selector,
                                &values,
                            )? {
                                DispatchOutcome::Value(v) => val_stack.push(v),
                                DispatchOutcome::Call(spec) => {
                                    self.push_call_frame(frames, spec)?;
                                }
                            }
                        }
                    }
                    Ok(())
                }
                Frame::PipeCall { func, origin, args } => {
                    let piped = val_stack.pop().unwrap_or(Value::Void);
                    if self.eof_hit {
                        val_stack.push(Value::Void);
                    } else {
                        let mut values = Vec::with_capacity(args.len() + 1);
                        values.push(piped);
                        if let Some(first) = args.get(0) {
                            frames.push(Frame::CallArgs {
                                func: FuncRef::Borrowed(func),
                                target_binding: None,
                                origin,
                                captures: Vec::new(),
                                is_lambda: false,
                                args,
                                idx: 1,
                                values,
                                boundaries: vec![None],
                                callables: vec![None],
                            });
                            frames.push(Frame::EvalExpr(first));
                        } else {
                            self.push_call_frame(
                                frames,
                                CallSpec {
                                    func: FuncRef::Borrowed(func),
                                    target_binding: None,
                                    origin_boundary: origin,
                                    captures: Vec::new(),
                                    is_lambda: false,
                                    args: values,
                                    arg_boundaries: Vec::new(),
                                    arg_callables: Vec::new(),
                                },
                            )?;
                        }
                    }
                    Ok(())
                }
                Frame::PipeFuncSingle { func_name } => {
                    let piped = val_stack.pop().unwrap_or(Value::Void);
                    if self.eof_hit {
                        val_stack.push(Value::Void);
                    } else {
                        let func = self
                            .funcs
                            .resolve_global_ref(&func_name, "_")
                            .map_err(|e| RuntimeError::with_code("message.ambiguous", e))?
                            .ok_or_else(|| {
                                RuntimeError::with_code(
                                    "name.undefined",
                                    format!("undefined function '{func_name}'"),
                                )
                            })?;
                        let origin = self.funcs.script_func_origins.get(&func.name).cloned();
                        self.push_call_frame(
                            frames,
                            CallSpec {
                                func: FuncRef::Borrowed(func),
                                target_binding: None,
                                origin_boundary: origin,
                                captures: Vec::new(),
                                is_lambda: false,
                                args: vec![piped],
                                arg_boundaries: Vec::new(),
                                arg_callables: Vec::new(),
                            },
                        )?;
                    }
                    Ok(())
                }
                Frame::PipeStreamable { target_path } => {
                    let piped = val_stack.pop().unwrap_or(Value::Void);
                    if self.eof_hit {
                        val_stack.push(Value::Void);
                    } else {
                        match self.dispatch_message(
                            &target_path,
                            None,
                            "write",
                            std::slice::from_ref(&piped),
                        )? {
                            DispatchOutcome::Value(_) => val_stack.push(piped),
                            DispatchOutcome::Call(spec) => {
                                frames.push(Frame::ReplaceTopValue(piped));
                                self.push_call_frame(frames, spec)?;
                            }
                        }
                    }
                    Ok(())
                }
                Frame::BinaryAndRight { right } => {
                    let l = val_stack.pop().unwrap_or(Value::Void);
                    if !expect_bool(&l, "operator '&&'")? {
                        val_stack.push(Value::Bool(false));
                    } else {
                        frames.push(Frame::BinaryAndFinish);
                        frames.push(Frame::EvalExpr(right));
                    }
                    Ok(())
                }
                Frame::BinaryAndFinish => {
                    let r = val_stack.pop().unwrap_or(Value::Void);
                    val_stack.push(Value::Bool(expect_bool(&r, "operator '&&'")?));
                    Ok(())
                }
                Frame::BinaryOrRight { right } => {
                    let l = val_stack.pop().unwrap_or(Value::Void);
                    if expect_bool(&l, "operator '||'")? {
                        val_stack.push(Value::Bool(true));
                    } else {
                        frames.push(Frame::BinaryOrFinish);
                        frames.push(Frame::EvalExpr(right));
                    }
                    Ok(())
                }
                Frame::BinaryOrFinish => {
                    let r = val_stack.pop().unwrap_or(Value::Void);
                    val_stack.push(Value::Bool(expect_bool(&r, "operator '||'")?));
                    Ok(())
                }
                Frame::BinaryRight { op, right } => {
                    frames.push(Frame::BinaryFinish { op });
                    frames.push(Frame::EvalExpr(right));
                    Ok(())
                }
                Frame::BinaryFinish { op } => {
                    let r = val_stack.pop().unwrap_or(Value::Void);
                    let l = val_stack.pop().unwrap_or(Value::Void);
                    val_stack.push(eval_binary(op, l, r)?);
                    Ok(())
                }
                Frame::UnaryFinish { op } => {
                    let v = val_stack.pop().unwrap_or(Value::Void);
                    match op {
                        UnaryOp::Plus => val_stack.push(v),
                        UnaryOp::Minus => match v {
                            Value::Int(n) => {
                                let res = n.checked_neg().ok_or_else(|| {
                                    RuntimeError::with_code(
                                        "math.overflow",
                                        format!("integer overflow in -{n}"),
                                    )
                                })?;
                                val_stack.push(Value::Int(res));
                            }
                            Value::Float(f) => val_stack.push(Value::Float(-f)),
                            Value::Byte(0) => val_stack.push(v),
                            Value::Byte(b) => {
                                return Err(byte_overflow(format!("-{b}")));
                            }
                            other => {
                                return Err(RuntimeError::with_code(
                                    "type.mismatch",
                                    format!("cannot negate {other:?}"),
                                ));
                            }
                        },
                        UnaryOp::Not => {
                            val_stack.push(Value::Bool(!expect_bool(&v, "unary '!'")?));
                        }
                    }
                    Ok(())
                }
                Frame::IndexAfterKey { target } => {
                    let idx_val = val_stack.pop().unwrap_or(Value::Void);
                    if let Value::String(key) = idx_val {
                        let base = self.resolve_object_base(target.as_expr())?;
                        if base == "muton.env" {
                            let val = std::env::var(key.as_str()).map(Value::str).map_err(|_| {
                                RuntimeError::with_code(
                                    "env.not_found",
                                    format!("environment variable '{key}' is not set"),
                                )
                            })?;
                            val_stack.push(val);
                        } else {
                            let full_path = resolve_key_cow(&self.memory, &base, visible_text(&key));
                            let val = self.memory.get(&full_path).cloned().ok_or_else(|| {
                                RuntimeError::with_code(
                                    "name.undefined",
                                    format!("undefined object key '{}'", display_path(&full_path)),
                                )
                            })?;
                            val_stack.push(val);
                        }
                    } else {
                        frames.push(Frame::IndexAfterArr { idx_val });
                        frames.push(Frame::EvalExpr(target));
                    }
                    Ok(())
                }
                Frame::IndexAfterArr { idx_val } => {
                    let arr = val_stack.pop().unwrap_or(Value::Void);
                    let index = match idx_val {
                        Value::Int(i) => usize::try_from(i).ok(),
                        Value::Byte(b) => Some(usize::from(b)),
                        _ => None,
                    };
                    let Some(elem) = index.and_then(|i| arr.element(i)) else {
                        return Err(RuntimeError::new("invalid array index operation"));
                    };
                    val_stack.push(elem);
                    Ok(())
                }
                Frame::CallArgs {
                    func,
                    target_binding,
                    origin,
                    captures,
                    is_lambda,
                    args,
                    idx,
                    mut values,
                    mut boundaries,
                    mut callables,
                } => {
                    values.push(val_stack.pop().unwrap_or(Value::Void));
                    if let Some(next) = args.get(idx) {
                        if let Some(callable) = self.try_capture_callable(next.as_expr())? {
                            boundaries.push(None);
                            callables.push(Some(callable));
                            val_stack.push(Value::Void);
                            frames.push(Frame::CallArgs {
                                func,
                                target_binding,
                                origin,
                                captures,
                                is_lambda,
                                args,
                                idx: idx + 1,
                                values,
                                boundaries,
                                callables,
                            });
                        } else if let Some(snap) =
                            self.try_capture_boundary_or_clone(next.as_expr())?
                        {
                            boundaries.push(Some(snap));
                            callables.push(None);
                            val_stack.push(Value::Void);
                            frames.push(Frame::CallArgs {
                                func,
                                target_binding,
                                origin,
                                captures,
                                is_lambda,
                                args,
                                idx: idx + 1,
                                values,
                                boundaries,
                                callables,
                            });
                        } else {
                            boundaries.push(None);
                            callables.push(None);
                            frames.push(Frame::CallArgs {
                                func,
                                target_binding,
                                origin,
                                captures,
                                is_lambda,
                                args,
                                idx: idx + 1,
                                values,
                                boundaries,
                                callables,
                            });
                            frames.push(Frame::EvalExpr(next));
                        }
                    } else {
                        self.push_call_frame(
                            frames,
                            CallSpec {
                                func,
                                target_binding,
                                origin_boundary: origin,
                                captures,
                                is_lambda,
                                args: values,
                                arg_boundaries: boundaries,
                                arg_callables: callables,
                            },
                        )?;
                    }
                    Ok(())
                }
                Frame::MsgArgs {
                    target_path,
                    qualifier,
                    selector,
                    args,
                    idx,
                    mut values,
                    mut boundaries,
                    mut callables,
                } => {
                    values.push(val_stack.pop().unwrap_or(Value::Void));
                    if let Some(next) = args.get(idx) {
                        if let Some(callable) = self.try_capture_callable(next.as_expr())? {
                            boundaries.push(None);
                            callables.push(Some(callable));
                            val_stack.push(Value::Void);
                            frames.push(Frame::MsgArgs {
                                target_path,
                                qualifier,
                                selector,
                                args,
                                idx: idx + 1,
                                values,
                                boundaries,
                                callables,
                            });
                        } else if let Some(snap) =
                            self.try_capture_boundary_or_clone(next.as_expr())?
                        {
                            boundaries.push(Some(snap));
                            callables.push(None);
                            val_stack.push(Value::Void);
                            frames.push(Frame::MsgArgs {
                                target_path,
                                qualifier,
                                selector,
                                args,
                                idx: idx + 1,
                                values,
                                boundaries,
                                callables,
                            });
                        } else {
                            boundaries.push(None);
                            callables.push(None);
                            frames.push(Frame::MsgArgs {
                                target_path,
                                qualifier,
                                selector,
                                args,
                                idx: idx + 1,
                                values,
                                boundaries,
                                callables,
                            });
                            frames.push(Frame::EvalExpr(next));
                        }
                    } else if is_callback_namespace(&target_path) && qualifier.is_none() {
                        let val = self.dispatch_callback_message(
                            &target_path,
                            &selector,
                            &values,
                            &callables,
                        )?;
                        val_stack.push(val);
                    } else {
                        match self.dispatch_message(
                            &target_path,
                            qualifier.as_deref(),
                            &selector,
                            &values,
                        )? {
                            DispatchOutcome::Value(v) => val_stack.push(v),
                            DispatchOutcome::Call(mut spec) => {
                                spec.arg_boundaries = boundaries;
                                spec.arg_callables = callables;
                                self.push_call_frame(frames, spec)?;
                            }
                        }
                    }
                    Ok(())
                }
                Frame::MsgValueFallback {
                    selector,
                    qualifier_none,
                    args_empty,
                } => {
                    let val = val_stack.pop().unwrap_or(Value::Void);
                    if qualifier_none && args_empty {
                        if selector == "clone" {
                            if matches!(val, Value::Void) {
                                return Err(RuntimeError::with_code(
                                    "contract.violation",
                                    "ContractViolation: void value is not Clonable (ADR-020)",
                                ));
                            }
                            val_stack.push(val);
                            return Ok(());
                        }
                        if matches!(
                            selector.as_str(),
                            "integer" | "float" | "string" | "bool" | "array" | "byte" | "byte[]"
                                | "bytes" | "accessor"
                        ) {
                            let cast = val
                                .cast_to(&selector)
                                .map_err(|e| RuntimeError::with_code(e.code, e.message))?;
                            val_stack.push(cast);
                            return Ok(());
                        }
                        if selector == "len" || selector == "count" {
                            match val {
                                Value::Array(_) | Value::Bytes(_) => {
                                    let n = val.element_count().unwrap_or(0);
                                    val_stack.push(Value::Int(n as i64));
                                    return Ok(());
                                }
                                Value::String(ref s) if selector == "len" => {
                                    val_stack.push(Value::Int(visible_text(s).chars().count() as i64));
                                    return Ok(());
                                }
                                _ => {}
                            }
                        }
                    }
                    Err(RuntimeError::with_code(
                        "message.unknown",
                        format!("unknown message ':{selector}' for value {val:?}"),
                    ))
                }
            })();

            if let Err(mut err) = step_res {
                if err.span.is_none() {
                    err.span = self.current_span;
                }
                pending_err = Some(err);
            }
        }

        if let Some(err) = pending_err {
            return Err(err);
        }
        Ok(pending_cf.unwrap_or(ControlFlow::Normal))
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
            if self.funcs.declared_boundaries.contains(&raw)
                || self.memory.has_key_or_prefix(&raw, &raw_dot)
            {
                return Ok(raw);
            }
            // If not a local variable in memory, treat raw namespace as the object base
            let resolved = self.resolve_path(target)?;
            let resolved_dot = format!("{resolved}.");
            if !self.funcs.declared_boundaries.contains(&resolved)
                && !self.memory.has_key_or_prefix(&resolved, &resolved_dot)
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
            && (self.memory.has_key_or_prefix(&resolved_path, &resolved_dot)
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
                || self.memory.has_key_or_prefix(&raw, &raw_dot)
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
    ) -> Result<DispatchOutcome<'f>, RuntimeError> {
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
            if let Some(func) = self.funcs.find_qualified_ref(&qual_ns, selector) {
                if let Some(contract_path) = &func.target_contract {
                    self.verify_contract(&prefix, contract_path)?;
                }
                let alias = func.target_param.clone();
                let origin = self
                    .funcs
                    .module_func_origins
                    .get(&(qual_ns.clone(), selector.to_string()))
                    .or_else(|| self.funcs.script_func_origins.get(selector))
                    .cloned();
                return Ok(DispatchOutcome::Call(CallSpec {
                    func: FuncRef::Borrowed(func),
                    target_binding: Some((alias, prefix)),
                    origin_boundary: origin,
                    captures: Vec::new(),
                    is_lambda: false,
                    args: args.to_vec(),
                    arg_boundaries: Vec::new(),
                    arg_callables: Vec::new(),
                }));
            }
            if let Some(native_fn) = self.funcs.natives.get(&qual_ns, selector) {
                return native_fn(args).map(DispatchOutcome::Value);
            }
            if let Some(wasm_plugin) = self.funcs.wasm_plugins.get(&qual_ns) {
                return wasm_plugin
                    .call(&self.engine_id, &prefix, selector, args)
                    .map(DispatchOutcome::Value);
            }
            if let Some((endpoint, _)) = self.find_grpc_plugin(&qual_ns) {
                return crate::mesh::call_remote_message_blocking(
                    endpoint,
                    self.engine_id.clone(),
                    prefix,
                    selector.to_string(),
                    args.to_vec(),
                )
                .map(DispatchOutcome::Value);
            }
            return Err(RuntimeError::with_code(
                "message.unknown",
                format!("qualified message ':{qual_ns}.{selector}' not found"),
            ));
        }

        // L1: Target-owned members (local dynamic include shadows static registry)
        let l1_key = (prefix.clone(), selector.to_string());
        if let Some(func) = self.local_module_funcs.get(&l1_key).cloned() {
            let origin = self
                .local_module_func_origins
                .get(&l1_key)
                .or_else(|| self.funcs.module_func_origins.get(&l1_key))
                .cloned();
            return Ok(DispatchOutcome::Call(CallSpec {
                func: FuncRef::Owned(std::rc::Rc::new(func)),
                target_binding: Some((None, prefix)),
                origin_boundary: origin,
                captures: Vec::new(),
                is_lambda: false,
                args: args.to_vec(),
                arg_boundaries: Vec::new(),
                arg_callables: Vec::new(),
            }));
        }
        if let Some(func) = self.funcs.module_funcs.get(&l1_key) {
            let origin = self
                .local_module_func_origins
                .get(&l1_key)
                .or_else(|| self.funcs.module_func_origins.get(&l1_key))
                .cloned();
            return Ok(DispatchOutcome::Call(CallSpec {
                func: FuncRef::Borrowed(func),
                target_binding: Some((None, prefix)),
                origin_boundary: origin,
                captures: Vec::new(),
                is_lambda: false,
                args: args.to_vec(),
                arg_boundaries: Vec::new(),
                arg_callables: Vec::new(),
            }));
        }
        if let Some(native_fn) = self.funcs.natives.get(&prefix, selector) {
            return native_fn(args).map(DispatchOutcome::Value);
        }
        if let Some(wasm_plugin) = self.funcs.wasm_plugins.get(&prefix) {
            return wasm_plugin
                .call(&self.engine_id, &prefix, selector, args)
                .map(DispatchOutcome::Value);
        }
        if let Some((endpoint, remote_target)) = self.find_grpc_plugin(&prefix) {
            return crate::mesh::call_remote_message_blocking(
                endpoint,
                self.engine_id.clone(),
                remote_target,
                selector.to_string(),
                args.to_vec(),
            )
            .map(DispatchOutcome::Value);
        }

        // ADR-020 2.3: inside a lambda body, a message target that is neither in the lambda's
        // own frame nor an existing built-in resource is an uncaptured outer variable. Without
        // this check `:len` would silently answer 0 and `:push` would report a type error.
        if self.in_lambda
            && !prefix.starts_with(ARG_RANGE_START)
            && !matches!(prefix.as_str(), "stdin" | "stdout" | "stderr" | "this")
            && !prefix.starts_with("muton")
            && !self.memory.has_key_or_prefix(&prefix, &format!("{prefix}."))
        {
            return Err(RuntimeError::with_code(
                "name.undefined",
                format!(
                    "undefined variable '{prefix}': uncaptured outer variable used as message target in lambda expression (ADR-020)"
                ),
            )
            .with_hint(format!("add it to the capture list, e.g. 'func [{prefix}](...)'")));
        }

        // L3 (Script-local `func<T>`) > L4 (Imported library `func<T>`, fail-fast on sibling ambiguity)
        if let Some(func) = self
            .funcs
            .resolve_global_ref(selector, &prefix)
            .map_err(|e| RuntimeError::with_code("message.ambiguous", e))?
        {
            if let Some(contract_path) = &func.target_contract {
                self.verify_contract(&prefix, contract_path)?;
            }
            let alias = func.target_param.clone();
            let origin = self.funcs.script_func_origins.get(selector).cloned();
            return Ok(DispatchOutcome::Call(CallSpec {
                func: FuncRef::Borrowed(func),
                target_binding: Some((alias, prefix)),
                origin_boundary: origin,
                captures: Vec::new(),
                is_lambda: false,
                args: args.to_vec(),
                arg_boundaries: Vec::new(),
                arg_callables: Vec::new(),
            }));
        }

        // L5: Universal built-in object primitives & stdio messages
        let prefix_dot = format!("{prefix}.");
        let val = match selector {
            "read_line" if target_path == "stdin" || target_path == "muton.stdio" => {
                match self.stdio.read_line()? {
                    Some(line) => Value::str(line),
                    None => Value::str(String::new()),
                }
            }
            "is_eof" if target_path == "stdin" || target_path == "muton.stdio" => {
                Value::Bool(self.stdio.is_eof()?)
            }
            "lines" if target_path == "stdin" || target_path == "muton.stdio" => {
                let lines = self.stdio.read_all_lines()?;
                Value::array(lines.into_iter().map(Value::str).collect())
            }
            "ls" | "objects" => {
                let mut keys: Vec<Value> = Vec::new();
                if self.memory.contains_key(&prefix) {
                    keys.push(Value::str(display_path(&prefix)));
                }
                for k in self.memory.keys_with_prefix(&prefix_dot) {
                    keys.push(Value::str(display_path(&k)));
                }
                Value::array(keys)
            }
            "count" => match self.memory.get(&prefix) {
                Some(v @ (Value::Array(_) | Value::Bytes(_))) => {
                    Value::Int(v.element_count().unwrap_or(0) as i64)
                }
                _ => {
                    let count = usize::from(self.memory.contains_key(&prefix))
                        + self.memory.keys_with_prefix(&prefix_dot).len();
                    Value::Int(count as i64)
                }
            },
            "keys" => {
                let keys: Vec<Value> = self
                    .memory
                    .keys_with_prefix(&prefix_dot)
                    .into_iter()
                    .filter_map(|k| k.strip_prefix(&prefix_dot).map(|rel| Value::str(decode_key(rel))))
                    .collect();
                Value::array(keys)
            }
            "delete" => {
                if prefix == "muton.env" {
                    return Err(RuntimeError::with_code(
                        "access.readonly",
                        "muton.env is a read-only OS environment boundary",
                    ));
                }
                let key = match args.first() {
                    Some(Value::String(s)) => visible_text(s),
                    _ => {
                        return Err(RuntimeError::with_code(
                            "type.mismatch",
                            ":delete expects a string key argument",
                        ))
                    }
                };
                let full_key = resolve_key_cow(&self.memory, &prefix, key);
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
                Value::Bool(removed)
            }
            "len" => match self.memory.get(&prefix) {
                Some(v @ (Value::Array(_) | Value::Bytes(_))) => {
                    Value::Int(v.element_count().unwrap_or(0) as i64)
                }
                Some(Value::String(s)) => Value::Int(visible_text(s).chars().count() as i64),
                _ => Value::Int(self.memory.keys_with_prefix(&prefix_dot).len() as i64),
            },
            "push" => {
                let item = args.first().cloned().ok_or_else(|| {
                    RuntimeError::with_code("call.arity_mismatch", ":push expects 1 argument")
                })?;
                match self.memory.get_mut(&prefix) {
                    Some(Value::Array(items)) => {
                        if let Value::Array(inner) = &item {
                            if array_nesting(inner).is_none_or(|d| d >= MAX_VALUE_NESTING) {
                                return Err(RuntimeError::with_code("value.too_deep", TOO_DEEP));
                            }
                        }
                        Arc::make_mut(items).push(item);
                        let new_len = items.len() as i64;
                        self.mutated_paths.insert(prefix);
                        Value::Int(new_len)
                    }
                    Some(Value::Bytes(items)) => {
                        let Value::Byte(b) = item else {
                            return Err(RuntimeError::with_code(
                                "type.mismatch",
                                format!("':push' to byte[] '{prefix}' expects a byte, got {item:?} (use ':byte')"),
                            ));
                        };
                        Arc::make_mut(items).push(b);
                        let new_len = items.len() as i64;
                        self.mutated_paths.insert(prefix);
                        Value::Int(new_len)
                    }
                    _ => {
                        return Err(RuntimeError::with_code(
                            "type.mismatch",
                            format!("':push' target '{prefix}' is not an array"),
                        ));
                    }
                }
            }
            "serialize" => crate::serializer::serialize_object(&self.memory.materialize(), &prefix, args)
                .map_err(RuntimeError::new)?,
            "restore" => {
                self.check_writable(&prefix)?;
                let (mut restored, from_json) =
                    crate::serializer::restore_object(&prefix, args).map_err(RuntimeError::from_codec)?;
                let count = restored.len() as i64;
                // Check everything first, so that a rejected entry leaves nothing half restored.
                for (full_path, val) in &mut restored {
                    self.check_writable(full_path)?;
                    if let (true, Value::Int(n)) = (from_json, &*val) {
                        if self.declares_float(full_path) {
                            *val = Value::Float(*n as f64);
                        }
                    }
                    self.check_declared_type(full_path, val)?;
                }
                for (full_path, val) in restored {
                    if !full_path.starts_with(ARG_RANGE_START)
                        && !self.memory.contains_key(&full_path)
                    {
                        self.ext_map_valid = false;
                    }
                    self.memory.insert(full_path.clone(), val);
                    self.mutated_paths.insert(full_path);
                }
                Value::Int(count)
            }
            "freeze" => {
                self.frozen_paths.insert(prefix);
                self.frozen_changed = true;
                Value::Bool(true)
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
                Value::Bool(true)
            }
            "is_frozen" => Value::Bool(crate::object_graph::path_or_ancestor_in(
                &self.frozen_paths,
                &prefix,
            )),
            "clone" if args.is_empty() => {
                if is_non_clonable_builtin(&prefix) {
                    return Err(RuntimeError::with_code(
                        "contract.violation",
                        format!("ContractViolation: '{prefix}' is not Clonable (ADR-020)"),
                    ));
                }
                match self.memory.get(&prefix) {
                    Some(Value::Void) => {
                        return Err(RuntimeError::with_code(
                            "contract.violation",
                            format!("ContractViolation: void value at '{prefix}' is not Clonable (ADR-020)"),
                        ));
                    }
                    Some(v) => v.clone(),
                    None => {
                        return Err(RuntimeError::with_code(
                            "contract.violation",
                            format!(
                                "ContractViolation: boundary '{prefix}' cannot be cloned as a scalar expression; assign it with 'var copy = {prefix}:clone;' (ADR-012, ADR-020)"
                            ),
                        ));
                    }
                }
            }
            "ir" => match self.funcs.ir_for_boundary(&prefix, &self.engine_id) {
                Some(ir) => Value::str(format!("{ir}")),
                None => {
                    if is_engine_target(&prefix, &self.engine_id) {
                        Value::str("(no IR yet)".to_string())
                    } else {
                        Value::str(format!("(no IR for boundary '{prefix}')"))
                    }
                }
            },
            "uml" => {
                let (kind, format) = parse_uml_args(args)?;
                match kind {
                    UmlKind::Object => {
                        if let Some(diagram) = render_runtime_object_uml(
                            &self.memory.materialize(),
                            self.funcs,
                            &prefix,
                            &self.engine_id,
                            format,
                        ) {
                            Value::str(diagram)
                        } else if let Some(ir) =
                            self.funcs.ir_for_boundary(&prefix, &self.engine_id)
                        {
                            Value::str(generate_uml(&ir, kind, format))
                        } else if is_engine_target(&prefix, &self.engine_id) {
                            Value::str("(no objects or IR yet)".to_string())
                        } else {
                            Value::str(format!("(no objects or IR for boundary '{prefix}')"))
                        }
                    }
                    UmlKind::Sequence | UmlKind::Dag => {
                        match self.funcs.ir_for_boundary(&prefix, &self.engine_id) {
                            Some(ir) => Value::str(generate_uml(&ir, kind, format)),
                            None => {
                                if is_engine_target(&prefix, &self.engine_id) {
                                    Value::str("(no IR yet)".to_string())
                                } else {
                                    Value::str(format!("(no IR for boundary '{prefix}')"))
                                }
                            }
                        }
                    }
                }
            }
            "id" if is_engine_target(&prefix, &self.engine_id) => {
                Value::str(self.engine_id.clone())
            }
            "integer" | "float" | "string" | "bool" | "array" | "byte" | "byte[]" | "bytes" | "accessor"
                if args.is_empty() =>
            {
                if let Some(val) = self.memory.get(&prefix) {
                    val.cast_to(selector)
                        .map_err(|e| RuntimeError::with_code(e.code, e.message))?
                } else {
                    return Err(RuntimeError::with_code(
                        "type.mismatch",
                        format!(
                            "cannot convert memory space '{target_path}' to '{selector}' (no scalar value and no L1 'func {selector}' override)"
                        ),
                    ));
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
                    return Err(err.with_hint(format!(
                        "did you mean '{}:{other}'?",
                        candidates[0]
                    )));
                } else if candidates.len() > 1 {
                    return Err(err.with_hint(format!(
                        "found in other namespace(s): {} — specify a fully qualified name",
                        candidates.join(", ")
                    )));
                } else {
                    return Err(err);
                }
            }
        };
        Ok(DispatchOutcome::Value(val))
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

    fn invoke_callable(
        &mut self,
        spec: &CallableSpec,
        args: Vec<Value>,
    ) -> Result<Value, RuntimeError> {
        let len = args.len();
        let call = CallSpec {
            func: FuncRef::Owned(spec.func.clone()),
            target_binding: None,
            origin_boundary: spec.origin_boundary.clone(),
            captures: spec.captures.clone(),
            is_lambda: spec.is_lambda,
            args,
            arg_boundaries: vec![None; len],
            arg_callables: vec![None; len],
        };
        self.run_call_spec(call)
    }

    /// Execute a message of a namespace whose functions receive callables.
    fn dispatch_callback_message(
        &mut self,
        target_path: &str,
        selector: &str,
        values: &[Value],
        callables: &[Option<CallableSpec>],
    ) -> Result<Value, RuntimeError> {
        if target_path == "muton.net" {
            self.dispatch_muton_net(selector, values, callables)
        } else {
            self.dispatch_muton_array(selector, values, callables)
        }
    }

    /// Execute `muton.net:within(ms, f)` (ADR-024): runs `f` with a shared time limit on the
    /// network calls it makes, directly or through `func`s, and returns its value.
    fn dispatch_muton_net(
        &mut self,
        selector: &str,
        values: &[Value],
        callables: &[Option<CallableSpec>],
    ) -> Result<Value, RuntimeError> {
        if selector != "within" {
            return Err(RuntimeError::with_code(
                "message.unknown",
                format!("unknown message ':{selector}' for memory space 'muton.net'"),
            ));
        }
        if values.len() != 2 {
            return Err(RuntimeError::with_code(
                "call.arity_mismatch",
                format!(
                    "muton.net:within expects 2 arguments (ms, func), got {}",
                    values.len()
                ),
            ));
        }
        let ms = match &values[0] {
            Value::Int(ms) if *ms > 0 => *ms as u64,
            other => {
                return Err(RuntimeError::with_code(
                    "type.mismatch",
                    format!("muton.net:within: argument 1 (ms) must be an integer > 0, got {other:?}"),
                ));
            }
        };
        let callback = callables.get(1).cloned().flatten().ok_or_else(|| {
            RuntimeError::with_code(
                "type.mismatch",
                "muton.net:within: argument 2 must be a callable (func expression or named func)",
            )
        })?;
        let _limit = crate::net_limit::enter(ms);
        self.invoke_callable(&callback, Vec::new())
    }

    /// Execute `muton.array` higher-order and indexed array operations (ADR-021).
    /// Runs elements sequentially on the VM so side effects match `foreach` and
    /// `bail` / `recover` / `>> recover` propagate directly.
    fn dispatch_muton_array(
        &mut self,
        selector: &str,
        values: &[Value],
        callables: &[Option<CallableSpec>],
    ) -> Result<Value, RuntimeError> {
        let check_arity = |expected: usize| -> Result<(), RuntimeError> {
            if values.len() != expected {
                Err(RuntimeError::with_code(
                    "call.arity_mismatch",
                    format!(
                        "muton.array:{selector} expects {expected} argument(s), got {}",
                        values.len()
                    ),
                ))
            } else {
                Ok(())
            }
        };
        let get_array = |idx: usize| -> Result<Arc<Vec<Value>>, RuntimeError> {
            values.get(idx).and_then(Value::elements).ok_or_else(|| {
                RuntimeError::with_code(
                    "type.mismatch",
                    format!(
                        "muton.array:{selector}: argument {} must be array, got {:?}",
                        idx + 1,
                        values.get(idx)
                    ),
                )
            })
        };
        let get_callable = |idx: usize| -> Result<&CallableSpec, RuntimeError> {
            callables
                .get(idx)
                .and_then(|c| c.as_ref())
                .ok_or_else(|| {
                    RuntimeError::with_code(
                        "type.mismatch",
                        format!(
                            "muton.array:{selector}: argument {} must be a callable (func expression or named func)",
                            idx + 1
                        ),
                    )
                })
        };
        let expect_bool_cb = |v: &Value| -> Result<bool, RuntimeError> {
            match v {
                Value::Bool(b) => Ok(*b),
                other => Err(RuntimeError::with_code(
                    "type.mismatch",
                    format!(
                        "muton.array:{selector}: predicate must return bool, got {other:?} (implicit conversion is forbidden)"
                    ),
                )),
            }
        };

        // Functions that only pick or reorder elements keep a `byte[]` a `byte[]` (ADR-028 2.5).
        let same_kind = |items: Vec<Value>| match values.first() {
            Some(Value::Bytes(_)) => Value::bytes(
                items
                    .into_iter()
                    .filter_map(|v| if let Value::Byte(b) = v { Some(b) } else { None })
                    .collect(),
            ),
            _ => Value::array(items),
        };

        match selector {
            "map" => {
                check_arity(2)?;
                let arr = get_array(0)?;
                let cb = get_callable(1)?.clone();
                let mut out = Vec::with_capacity(arr.len());
                for item in arr.iter() {
                    let v = self.invoke_callable(&cb, vec![item.clone()])?;
                    if matches!(v, Value::Void) {
                        return Err(RuntimeError::with_code(
                            "type.mismatch",
                            "muton.array:map: callback returned void (use muton.array:each for side effects)",
                        ));
                    }
                    out.push(v);
                }
                nested_array(out)
            }
            "map_indexed" => {
                check_arity(2)?;
                let arr = get_array(0)?;
                let cb = get_callable(1)?.clone();
                let mut out = Vec::with_capacity(arr.len());
                for (i, item) in arr.iter().enumerate() {
                    let v = self.invoke_callable(&cb, vec![Value::Int(i as i64), item.clone()])?;
                    if matches!(v, Value::Void) {
                        return Err(RuntimeError::with_code(
                            "type.mismatch",
                            "muton.array:map_indexed: callback returned void (use muton.array:each_indexed for side effects)",
                        ));
                    }
                    out.push(v);
                }
                nested_array(out)
            }
            "filter" => {
                check_arity(2)?;
                let arr = get_array(0)?;
                let cb = get_callable(1)?.clone();
                let mut out = Vec::new();
                for item in arr.iter() {
                    let keep = self.invoke_callable(&cb, vec![item.clone()])?;
                    if expect_bool_cb(&keep)? {
                        out.push(item.clone());
                    }
                }
                Ok(same_kind(out))
            }
            "filter_indexed" => {
                check_arity(2)?;
                let arr = get_array(0)?;
                let cb = get_callable(1)?.clone();
                let mut out = Vec::new();
                for (i, item) in arr.iter().enumerate() {
                    let keep =
                        self.invoke_callable(&cb, vec![Value::Int(i as i64), item.clone()])?;
                    if expect_bool_cb(&keep)? {
                        out.push(item.clone());
                    }
                }
                Ok(same_kind(out))
            }
            "reduce" => {
                check_arity(3)?;
                let arr = get_array(0)?;
                let mut acc = values[1].clone();
                let cb = get_callable(2)?.clone();
                for item in arr.iter() {
                    let next = self.invoke_callable(&cb, vec![acc, item.clone()])?;
                    if matches!(next, Value::Void) {
                        return Err(RuntimeError::with_code(
                            "type.mismatch",
                            "muton.array:reduce: callback returned void",
                        ));
                    }
                    acc = next;
                }
                Ok(acc)
            }
            "each" => {
                check_arity(2)?;
                let arr = get_array(0)?;
                let cb = get_callable(1)?.clone();
                for item in arr.iter() {
                    let _ = self.invoke_callable(&cb, vec![item.clone()])?;
                }
                Ok(values[0].clone())
            }
            "each_indexed" => {
                check_arity(2)?;
                let arr = get_array(0)?;
                let cb = get_callable(1)?.clone();
                for (i, item) in arr.iter().enumerate() {
                    let _ = self.invoke_callable(&cb, vec![Value::Int(i as i64), item.clone()])?;
                }
                Ok(values[0].clone())
            }
            "any" => {
                check_arity(2)?;
                let arr = get_array(0)?;
                let cb = get_callable(1)?.clone();
                for item in arr.iter() {
                    let res = self.invoke_callable(&cb, vec![item.clone()])?;
                    if expect_bool_cb(&res)? {
                        return Ok(Value::Bool(true));
                    }
                }
                Ok(Value::Bool(false))
            }
            "all" => {
                check_arity(2)?;
                let arr = get_array(0)?;
                let cb = get_callable(1)?.clone();
                for item in arr.iter() {
                    let res = self.invoke_callable(&cb, vec![item.clone()])?;
                    if !expect_bool_cb(&res)? {
                        return Ok(Value::Bool(false));
                    }
                }
                Ok(Value::Bool(true))
            }
            "find" => {
                check_arity(2)?;
                let arr = get_array(0)?;
                let cb = get_callable(1)?.clone();
                for item in arr.iter() {
                    let res = self.invoke_callable(&cb, vec![item.clone()])?;
                    if expect_bool_cb(&res)? {
                        return Ok(item.clone());
                    }
                }
                Err(RuntimeError::with_code(
                    "array.not_found",
                    "muton.array:find: no element matched predicate",
                ))
            }
            "reverse" => {
                check_arity(1)?;
                let arr = get_array(0)?;
                let mut out: Vec<Value> = arr.iter().cloned().collect();
                out.reverse();
                Ok(same_kind(out))
            }
            "enumerate" => {
                check_arity(1)?;
                let arr = get_array(0)?;
                let out: Vec<Value> = arr
                    .iter()
                    .enumerate()
                    .map(|(i, v)| Value::array(vec![Value::Int(i as i64), v.clone()]))
                    .collect();
                nested_array(out)
            }
            "sort" | "sort_desc" => {
                check_arity(1)?;
                let arr = get_array(0)?;
                let mut keyed: Vec<(Value, Value)> = arr
                    .iter()
                    .map(|v| (v.clone(), v.clone()))
                    .collect();
                validate_sort_keys(&keyed)?;
                // Stable in both directions: equal keys keep their original order (ADR-021 2.2).
                if selector == "sort_desc" {
                    keyed.sort_by(|(a, _), (b, _)| cmp_validated_keys(b, a));
                } else {
                    keyed.sort_by(|(a, _), (b, _)| cmp_validated_keys(a, b));
                }
                Ok(same_kind(keyed.into_iter().map(|(_, v)| v).collect()))
            }
            "sort_by" | "sort_by_desc" => {
                check_arity(2)?;
                let arr = get_array(0)?;
                let cb = get_callable(1)?.clone();
                let mut keyed: Vec<(Value, Value)> = Vec::with_capacity(arr.len());
                for item in arr.iter() {
                    let key = self.invoke_callable(&cb, vec![item.clone()])?;
                    if matches!(key, Value::Void) {
                        return Err(RuntimeError::with_code(
                            "type.mismatch",
                            format!("muton.array:{selector}: key function returned void"),
                        ));
                    }
                    keyed.push((key, item.clone()));
                }
                validate_sort_keys(&keyed)?;
                if selector == "sort_by_desc" {
                    keyed.sort_by(|(a, _), (b, _)| cmp_validated_keys(b, a));
                } else {
                    keyed.sort_by(|(a, _), (b, _)| cmp_validated_keys(a, b));
                }
                Ok(same_kind(keyed.into_iter().map(|(_, v)| v).collect()))
            }
            other => Err(RuntimeError::with_code(
                "message.unknown",
                format!("unknown message ':{other}' for 'muton.array'"),
            )),
        }
    }

    fn verify_contract(
        &self,
        target_path: &str,
        contract_path: &[String],
    ) -> Result<(), RuntimeError> {
        verify_contract_against(
            self.funcs,
            &self.memory.materialize(),
            &self.const_paths,
            target_path,
            contract_path,
            true,
        )
    }
}

fn validate_sort_keys(keyed: &[(Value, Value)]) -> Result<(), RuntimeError> {
    let Some((first, _)) = keyed.first() else {
        return Ok(());
    };
    enum KeyKind {
        Num,
        Str,
        Bool,
    }
    let kind = match first {
        Value::Int(_) | Value::Byte(_) => KeyKind::Num,
        Value::Float(f) if !f.is_nan() => KeyKind::Num,
        Value::Float(_) => {
            return Err(RuntimeError::with_code(
                "math.nan",
                "muton.array sort cannot compare NaN keys",
            ));
        }
        Value::String(_) => KeyKind::Str,
        Value::Bool(_) => KeyKind::Bool,
        other => {
            return Err(RuntimeError::with_code(
                "type.mismatch",
                format!("muton.array sort key must be number, string, or bool, got {other:?}"),
            ));
        }
    };
    for (k, _) in keyed.iter().skip(1) {
        match (&kind, k) {
            (KeyKind::Num, Value::Int(_) | Value::Byte(_)) => {}
            (KeyKind::Num, Value::Float(f)) if !f.is_nan() => {}
            (KeyKind::Num, Value::Float(_)) => {
                return Err(RuntimeError::with_code(
                    "math.nan",
                    "muton.array sort cannot compare NaN keys",
                ));
            }
            (KeyKind::Str, Value::String(_)) => {}
            (KeyKind::Bool, Value::Bool(_)) => {}
            _ => {
                return Err(RuntimeError::with_code(
                    "type.mismatch",
                    format!("muton.array sort keys have incompatible types: {first:?} vs {k:?}"),
                ));
            }
        }
    }
    Ok(())
}

/// Build an array whose elements may be arrays, keeping the nesting within the limit.
fn nested_array(items: Vec<Value>) -> Result<Value, RuntimeError> {
    if array_nesting(&items).is_none() {
        return Err(RuntimeError::with_code("value.too_deep", TOO_DEEP));
    }
    Ok(Value::array(items))
}

fn cmp_validated_keys(a: &Value, b: &Value) -> std::cmp::Ordering {
    match (a, b) {
        (Value::Byte(x), _) => cmp_validated_keys(&Value::Int(i64::from(*x)), b),
        (_, Value::Byte(y)) => cmp_validated_keys(a, &Value::Int(i64::from(*y))),
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Float(x), Value::Float(y)) => x.total_cmp(y),
        (Value::Int(x), Value::Float(y)) => (*x as f64).total_cmp(y),
        (Value::Float(x), Value::Int(y)) => x.total_cmp(&(*y as f64)),
        (Value::String(x), Value::String(y)) => visible_text(x).cmp(visible_text(y)),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        _ => std::cmp::Ordering::Equal,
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
    verify_contract_against_deferred(
        funcs,
        memory,
        const_paths,
        &BTreeSet::new(),
        target_path,
        contract_path,
        allow_extensions,
    )
}

/// Same as [`verify_contract_against`], but fields in `deferred_init` (members whose
/// initializer runs later in the boundary initializer, ADR-022) are not type-checked and are
/// treated as `const` when listed in `const_paths` or deferred as const by the caller.
pub(crate) fn verify_contract_against_deferred(
    funcs: &FuncRegistry,
    memory: &BTreeMap<String, Value>,
    const_paths: &BTreeSet<String>,
    deferred_init: &BTreeSet<String>,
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
                    if !deferred_init.contains(&full_field) && !value_matches_type(val, &expected) {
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
                            | "is_frozen"
                            | "clone",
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

/// Members below `path`, by relative path.
fn capture_entries(memory: &WorkingMemory, path: &str) -> Vec<(String, Value)> {
    let dot = format!("{path}.");
    memory
        .entries_with_prefix(&dot)
        .into_iter()
        .map(|(k, v)| (k[dot.len()..].to_string(), v))
        .collect()
}

/// A const was declared again with another value (ADR-026 2.5).
pub(crate) fn const_redeclared(path: &str, values: Option<(&Value, &Value)>) -> RuntimeError {
    let detail = match values {
        Some((held, new)) => format!(": it holds {held:?}, the declaration says {new:?}"),
        None => " with another value".to_string(),
    };
    RuntimeError::with_code(
        "access.readonly",
        format!("cannot redeclare const object '{path}'{detail}"),
    )
    .with_hint("a const keeps its value, also in a restored state; use 'var' if it changes between runs, or start empty with '--no-state'")
}

pub(crate) fn value_matches_type(val: &Value, expected: &str) -> bool {
    if matches!(val, Value::Void) {
        return false;
    }
    match expected {
        "integer" => matches!(val, Value::Int(_)),
        "float" => matches!(val, Value::Float(_)),
        "string" => matches!(val, Value::String(s) if s.as_str() != crate::native::JSON_NULL_SENTINEL),
        "bool" => matches!(val, Value::Bool(_)),
        "array" => matches!(val, Value::Array(_) | Value::Bytes(_)),
        "byte" => matches!(val, Value::Byte(_)),
        "byte[]" => matches!(val, Value::Bytes(_)),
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

/// Source span of a statement (for pre-execution diagnostics).
pub(crate) fn stmt_span_of(stmt: &Stmt) -> Span {
    stmt_span(stmt)
}

fn stmt_span(stmt: &Stmt) -> Span {
    match stmt {
        Stmt::VarDecl(d) | Stmt::Define(d) => d.span,
        Stmt::Condition { span, .. }
        | Stmt::Loop { span, .. }
        | Stmt::While { span, .. }
        | Stmt::DoWhile { span, .. }
        | Stmt::For { span, .. }
        | Stmt::ForEach { span, .. }
        | Stmt::Use { span, .. }
        | Stmt::Include { span, .. }
        | Stmt::If { span, .. }
        | Stmt::Switch { span, .. }
        | Stmt::Break(span)
        | Stmt::Continue(span)
        | Stmt::Return { span, .. }
        | Stmt::Bail { span, .. }
        | Stmt::TryRecover { span, .. }
        | Stmt::Block { span, .. }
        | Stmt::Expr { span, .. }
        | Stmt::Empty(span) => *span,
    }
}

fn format_callee_name(expr: &Expr) -> String {
    match &expr.kind {
        ExprKind::Ident(name) => name.clone(),
        ExprKind::Member { target, field } => format!("{}.{field}", format_callee_name(target)),
        _ => "<expr>".to_string(),
    }
}

fn literal_to_value(lit: &Literal) -> Value {
    match lit {
        Literal::Int(v) => Value::Int(*v),
        Literal::Float(v) => Value::Float(*v),
        Literal::String(s) => Value::str(s.clone()),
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

fn op_symbol(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::Add => "+",
        BinaryOp::Sub => "-",
        BinaryOp::Mul => "*",
        BinaryOp::Div => "/",
        BinaryOp::Mod => "%",
        BinaryOp::Shl => "<<<",
        BinaryOp::Shr => ">>>",
        _ => "?",
    }
}

fn byte_overflow(operation: String) -> RuntimeError {
    RuntimeError::with_code("math.overflow", format!("byte overflow in {operation}"))
        .with_hint("a byte holds 0 to 255; convert with ':integer' before the calculation")
}

/// A calculation between two bytes stays a byte and stops outside 0 to 255. Next to an integer or
/// a float, and in comparisons, a byte counts as an integer (ADR-028 2.3).
fn eval_binary(op: BinaryOp, left: Value, right: Value) -> Result<Value, RuntimeError> {
    let widen = |v: Value| match v {
        Value::Byte(b) => Value::Int(i64::from(b)),
        other => other,
    };
    match (&left, &right) {
        (Value::Byte(a), Value::Byte(b)) => {
            let (a, b) = (*a, *b);
            let result = eval_binary(op, widen(left), widen(right))?;
            return match result {
                Value::Int(n) => u8::try_from(n)
                    .map(Value::Byte)
                    .map_err(|_| byte_overflow(format!("{a} {} {b}", op_symbol(op)))),
                other => Ok(other),
            };
        }
        (Value::Byte(_), Value::Int(_) | Value::Float(_))
        | (Value::Int(_) | Value::Float(_), Value::Byte(_)) => {
            return eval_binary(op, widen(left), widen(right));
        }
        _ => {}
    }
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
            (Value::String(a), Value::String(b)) => {
                let a = if visible_text(&a).len() == a.len() {
                    Arc::unwrap_or_clone(a)
                } else {
                    visible_text(&a).to_string()
                };
                Ok(Value::str(a + visible_text(&b)))
            }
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
        (Value::Byte(a), Value::Int(_) | Value::Float(_)) => {
            values_equal(&Value::Int(i64::from(*a)), right)
        }
        (Value::Int(_) | Value::Float(_), Value::Byte(b)) => {
            values_equal(left, &Value::Int(i64::from(*b)))
        }
        (Value::Bytes(a), Value::Array(b)) | (Value::Array(b), Value::Bytes(a)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| values_equal(&Value::Byte(*x), y))
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| values_equal(x, y))
        }
        (Value::String(a), Value::String(b)) => visible_text(a) == visible_text(b),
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
        (Value::String(a), Value::String(b)) => visible_text(&a).cmp(visible_text(&b)),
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
        Value::Byte(_) => "Byte",
        Value::Bytes(_) => "Bytes",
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

/// True when evaluating `e` cannot write any variable: no call, message,
/// assignment or pipeline (v0.2.3, used to run `x = x + e` as `x += e`).
fn is_effect_free_operand(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Literal(_) => true,
        ExprKind::Ident(name) => name != "stdin",
        ExprKind::Member { target, .. } => is_effect_free_operand(target),
        ExprKind::Index { target, index } => {
            is_effect_free_operand(target) && is_effect_free_operand(index)
        }
        ExprKind::Unary { expr, .. } => is_effect_free_operand(expr),
        ExprKind::Binary { op, left, right } => {
            !matches!(op, BinaryOp::Pipe | BinaryOp::StreamOut)
                && is_effect_free_operand(left)
                && is_effect_free_operand(right)
        }
        ExprKind::Array(items) => items.iter().all(is_effect_free_operand),
        _ => false,
    }
}
