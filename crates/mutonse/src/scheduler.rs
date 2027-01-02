use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread;

use muton_lang::ast::{Expr, ExprKind, Literal, UnaryOp, Visibility};
use muton_lang::ir::{IrBlock, IrProgram, IrVarDecl, LockMode, LockTarget};

use crate::executor::{FuncRegistry, RuntimeError};
use crate::jit::{execute_block_with_mode, ExecutionMode};
use crate::lock::LockManager;
use crate::object_graph::ObjectGraph;
use crate::stdio::StdioContext;
use crate::value::Value;

/// How a block ended, as seen by the blocks that depend on it (ADR-025).
#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockOutcome {
    Committed,
    /// Failed, or never ran because a block it depends on did not commit.
    NotCommitted,
    /// Committed, and then ended the script with `muton.process:exit` (ADR-029).
    Exited,
}

#[derive(Debug, Clone)]
pub struct ScheduleResult {
    pub stdout: String,
    pub stderr: String,
    pub executed_blocks: usize,
    pub anonymous_result: Option<(String, Value)>,
    pub attached_changes: Vec<(String, Value)>,
    pub attached_deletes: Vec<String>,
    pub attached_freezes: Vec<(String, bool)>,
    /// Set when a block called `muton.process:exit` (ADR-029).
    pub exit_code: Option<i64>,
    /// Unrecovered errors in source order. The changes above were committed regardless (ADR-025).
    pub errors: Vec<RuntimeError>,
}

/// Multi-threaded Promise DAG scheduler executing blocks over an ObjectGraph + LockManager.
pub fn run_program(
    ir: &IrProgram,
    graph: &Arc<RwLock<ObjectGraph>>,
    locks: &Arc<LockManager>,
    funcs: &Arc<RwLock<FuncRegistry>>,
    stdio: &Arc<StdioContext>,
    mode: ExecutionMode,
    anon_counter: &Arc<std::sync::atomic::AtomicUsize>,
) -> Result<ScheduleResult, RuntimeError> {
    run_program_with_origin(ir, graph, locks, funcs, stdio, mode, anon_counter, None)
}

/// Value of a member initializer that is known without running anything.
fn static_init_value(v: &IrVarDecl) -> Option<Value> {
    v.init_expr.as_ref().and_then(eval_const_init_expr).or_else(|| {
        v.init_literal.as_ref().map(|lit| match lit {
            Literal::Int(n) => Value::Int(*n),
            Literal::Float(f) => Value::Float(*f),
            Literal::String(s) => Value::str(s.clone()),
            Literal::Bool(b) => Value::Bool(*b),
        })
    })
}

/// A member that exists already keeps its value when its boundary is declared again. Reject the
/// declaration if that value cannot be what it says: a const of another value, or another type
/// (ADR-026 2.5). Checked before anything is registered.
fn check_redeclared_members(ir: &IrProgram, graph: &ObjectGraph) -> Result<(), RuntimeError> {
    for m in &ir.modules {
        let runs_statements = m
            .funcs
            .iter()
            .any(|f| f.name.starts_with(muton_lang::boundary_init::BOUNDARY_INIT_PREFIX));
        for v in &m.vars {
            let Some(held) = graph.read(&v.path) else { continue };
            // Other initializers run and assign; the assignment itself is checked.
            let Some(new) = static_init_value(v) else { continue };
            // Statements of a const boundary may have changed the member before it became const.
            if v.is_const && !(m.is_const && runs_statements) && *held != new {
                return Err(crate::executor::const_redeclared(&v.path, Some((held, &new))));
            }
            if let Some(expected) = &v.explicit_type {
                if !crate::executor::value_matches_type(held, expected) {
                    return Err(RuntimeError::with_code(
                        "type.mismatch",
                        format!(
                            "TypeError: '{}' is declared as '{expected}' but already holds {held:?} (a declared member keeps its value)",
                            v.path
                        ),
                    )
                    .with_hint(format!("convert it first, e.g. 'x = x:{expected};', or start empty with '--no-state'")));
                }
            }
        }
    }
    Ok(())
}

/// Multi-threaded Promise DAG scheduler with optional canonical `source_file` path for
/// shared-boundary (`//! muton:boundary`) collision detection (Issue #23).
#[allow(clippy::too_many_arguments)]
pub fn run_program_with_origin(
    ir: &IrProgram,
    graph: &Arc<RwLock<ObjectGraph>>,
    locks: &Arc<LockManager>,
    funcs: &Arc<RwLock<FuncRegistry>>,
    stdio: &Arc<StdioContext>,
    mode: ExecutionMode,
    anon_counter: &Arc<std::sync::atomic::AtomicUsize>,
    source_file: Option<&str>,
) -> Result<ScheduleResult, RuntimeError> {
    let mut all_attached: Vec<(String, Value)> = Vec::new();
    let boundary_ns = format!("mutonse.{}.{}", ir.engine_id, ir.script_id);
    let boundary_dot = format!("{boundary_ns}.");
    let engine_prefix = format!("mutonse.{}.", ir.engine_id);
    let is_repl = ir.script_id == "repl";
    let started_at = graph
        .read()
        .expect("object graph poisoned")
        .disposal_epoch();

    // ADR-022 2.6: a boundary declared in this program must not be used by a block that comes
    // before its declaration in source order. Checked before anything runs.
    check_use_before_declaration(ir, funcs)?;
    check_redeclared_members(ir, &graph.read().expect("object graph poisoned"))?;

    // Pre-execution validation (Issue #23): shared-boundary name collision check.
    // Fails fast before registering any symbols or executing any block.
    let mut declared_syms: Vec<String> = Vec::new();
    if !is_repl {
        for b in &ir.blocks {
            for v in &b.init_vars {
                if let Some(rest) = v.path.strip_prefix(&boundary_dot) {
                    if !rest.contains('.') && !rest.is_empty() {
                        declared_syms.push(rest.to_string());
                    }
                }
            }
        }
        for m in &ir.modules {
            let full = m.full_name();
            if let Some(rest) = full.strip_prefix(&boundary_dot) {
                if !rest.is_empty() && !rest.contains('.') {
                    declared_syms.push(rest.to_string());
                }
            }
        }
        for f in &ir.funcs {
            declared_syms.push(f.name.clone());
        }
        for c in &ir.contracts {
            declared_syms.push(c.name.clone());
        }
        if !declared_syms.is_empty() {
            let reg = funcs.read().expect("func registry poisoned");
            if let Some(existing_map) = reg.script_symbols.get(&boundary_ns) {
                for sym in &declared_syms {
                    if let Some(prev_origin) = existing_map.get(sym) {
                        let same_file = matches!(
                            (prev_origin.as_deref(), source_file),
                            (Some(a), Some(b)) if a == b
                        );
                        if !same_file {
                            return Err(RuntimeError::with_code(
                                "name.collision",
                                format!(
                                    "name collision: '{boundary_ns}.{sym}' is already defined in shared boundary '{boundary_ns}'"
                                ),
                            ));
                        }
                    }
                }
            }
        }
    }

    // Register declared symbols, module-scoped and standalone `func` / `contract` definitions into FuncRegistry
    {
        let mut reg = funcs.write().expect("func registry poisoned");
        if !is_repl && !declared_syms.is_empty() {
            let entry = reg.script_symbols.entry(boundary_ns.clone()).or_default();
            for sym in declared_syms {
                entry.insert(sym, source_file.map(|s| s.to_string()));
            }
        }
        for c in &ir.contracts {
            reg.contracts.insert(c.name.clone(), c.clone());
        }
        for f in &ir.funcs {
            reg.register_standalone_with_origin(&ir.engine_id, &ir.script_id, f.clone());
        }
        for m in &ir.modules {
            let ns = m.full_name();
            reg.declared_boundaries.insert(ns.clone());
            if m.is_shared {
                if let Some(root) = m.path.first() {
                    reg.shared_roots.insert(root.clone());
                }
            } else if matches!(m.visibility, Visibility::Public | Visibility::Protected) {
                if let Some(rest) = ns.strip_prefix(&engine_prefix) {
                    if let Some(root) = rest.split('.').next() {
                        if !root.is_empty() {
                            reg.engine_roots.insert(root.to_string());
                        }
                    }
                }
            }
                for v in &m.vars {
                    if let Some(t) = &v.explicit_type {
                        reg.member_type_constraints.insert(v.path.clone(), t.clone());
                    }
                }
            for f in &m.funcs {
                reg.module_funcs
                    .insert((ns.clone(), f.name.clone()), f.clone());
                reg.module_func_origins
                    .insert((ns.clone(), f.name.clone()), boundary_ns.clone());
            }
        }
    }

    // Initialize declared module variables into the Object Graph & record visibility
    if !ir.modules.is_empty() {
        let mut init_changes = BTreeMap::new();
        let mut vis_to_mark: Vec<(String, Visibility)> = Vec::new();
        let mut public_ns_to_mark = Vec::new();
        let mut shared_ns_to_mark = Vec::new();
        let mut const_to_mark = Vec::new();
        let mut strict_to_mark = Vec::new();
        let mut deferred_init: BTreeSet<String> = BTreeSet::new();
        let mut init_consts: Vec<((String, String), Vec<String>)> = Vec::new();
        let mut init_types: Vec<((String, String), Vec<(String, String)>)> = Vec::new();
        {
            let g = graph.read().expect("object graph poisoned");
            for m in &ir.modules {
                // Only `public` modules allow remote object extension; `protected` does not.
                if m.visibility == Visibility::Public {
                    public_ns_to_mark.push(m.full_name());
                }
                if m.is_shared {
                    shared_ns_to_mark.push(m.full_name());
                }
                // ADR-022: a declaration with a synthesized initializer func writes its members
                // when that func runs; `const` marking for those members (and for the whole
                // boundary of a `const` declaration) is deferred until the initializer returns.
                let init_func = m
                    .funcs
                    .iter()
                    .find(|f| {
                        f.name
                            .starts_with(muton_lang::boundary_init::BOUNDARY_INIT_PREFIX)
                    })
                    .map(|f| f.name.clone());
                let init_key = init_func.as_ref().map(|f| (m.full_name(), f.clone()));
                let mut deferred_consts: Vec<String> = Vec::new();
                let mut deferred_types: Vec<(String, String)> = Vec::new();
                if m.is_const {
                    if init_key.is_some() {
                        deferred_consts.push(m.full_name());
                    } else {
                        const_to_mark.push(m.full_name());
                    }
                }
                for v in &m.vars {
                    let static_init = v
                        .init_expr
                        .as_ref()
                        .is_none_or(muton_lang::boundary_init::is_static_init_expr);
                    if !static_init {
                        deferred_init.insert(v.path.clone());
                    }
                    if let (Some(_), Some(t)) = (&init_key, &v.explicit_type) {
                        deferred_types.push((v.path.clone(), t.clone()));
                    }
                    if v.is_const || m.is_const {
                        if init_key.is_some() && (m.is_const || !static_init) {
                            deferred_consts.push(v.path.clone());
                        } else if v.is_const {
                            const_to_mark.push(v.path.clone());
                        }
                    }
                    if v.is_strict {
                        strict_to_mark.push(v.path.clone());
                    }
                    let effective = match (m.visibility, v.visibility) {
                        (Visibility::Public, _) | (_, Visibility::Public) => Visibility::Public,
                        (Visibility::Protected, _) | (_, Visibility::Protected) => {
                            Visibility::Protected
                        }
                        _ => Visibility::Private,
                    };
                    if effective != Visibility::Private {
                        vis_to_mark.push((v.path.clone(), effective));
                    }
                    if g.read(&v.path).is_none() {
                        let resolved = static_init_value(v);
                        let has_static_init = resolved.is_some();
                        // ADR-022: members initialized by the boundary initializer start from
                        // the zero value of their declared (or inferred) type.
                        let init_val = resolved.unwrap_or_else(|| {
                            placeholder_for(v.explicit_type.as_deref(), &v.inferred_type)
                        });
                        if let Some(expected) = &v.explicit_type {
                            if has_static_init
                                && !crate::executor::value_matches_type(&init_val, expected)
                            {
                                return Err(RuntimeError::with_code(
                                    "type.mismatch",
                                    format!(
                                        "TypeError: '{}' expects type '{}', got {:?} (implicit conversion is forbidden; use ':{}')",
                                        v.path, expected, init_val, expected
                                    ),
                                ));
                            }
                        }
                        init_changes.insert(v.path.clone(), init_val);
                    }
                }
                if let Some(key) = init_key {
                    init_consts.push((key.clone(), deferred_consts));
                    init_types.push((key, deferred_types));
                }
            }

            // ADR-016: Immediately verify contracts attached to object declarations (L1 + L5 only)
            // before attaching anything to the ObjectGraph.
            if ir.modules.iter().any(|m| !m.contracts.is_empty()) {
                let mut check_mem = g.snapshot();
                for (k, v) in &init_changes {
                    check_mem.insert(k.clone(), v.clone());
                }
                let mut check_consts = g.const_paths().clone();
                for cp in &const_to_mark {
                    check_consts.insert(cp.clone());
                }
                for (_, paths) in &init_consts {
                    for cp in paths {
                        check_consts.insert(cp.clone());
                    }
                }
                let reg = funcs.read().expect("func registry poisoned");
                for m in &ir.modules {
                    if m.contracts.is_empty() {
                        continue;
                    }
                    let ns = m.full_name();
                    for contract_path in &m.contracts {
                        crate::executor::verify_contract_against_deferred(
                            &reg,
                            &check_mem,
                            &check_consts,
                            &deferred_init,
                            &ns,
                            contract_path,
                            false,
                        )?;
                    }
                }
            }
        }
        {
            let mut reg = funcs.write().expect("func registry poisoned");
            for (key, paths) in init_consts {
                reg.boundary_init_consts.insert(key, paths);
            }
            for (key, types) in init_types {
                reg.boundary_init_types.insert(key, types);
            }
        }
        // Record contract-protected required fields into FuncRegistry for runtime protection (ADR-016)
        if ir.modules.iter().any(|m| !m.contracts.is_empty()) {
            let mut reg = funcs.write().expect("func registry poisoned");
            for m in &ir.modules {
                let ns = m.full_name();
                for contract_path in &m.contracts {
                    let cname = contract_path.join(".");
                    if let Some(c) = reg.contracts.get(&cname).cloned() {
                        for member in &c.members {
                            if let muton_lang::ast::ContractMember::Var { name, type_hint, .. } =
                                member
                            {
                                let full_field = format!("{ns}.{name}");
                                let expected = type_hint.as_ref().map(|t| t.join("."));
                                reg.contract_protected_fields.insert(full_field, expected);
                            }
                        }
                    }
                }
            }
        }
        if !init_changes.is_empty()
            || !vis_to_mark.is_empty()
            || !public_ns_to_mark.is_empty()
            || !shared_ns_to_mark.is_empty()
            || !const_to_mark.is_empty()
            || !strict_to_mark.is_empty()
        {
            let mut g = graph.write().expect("object graph poisoned");
            for ns in public_ns_to_mark {
                g.mark_public_namespace(ns);
            }
            for ns in shared_ns_to_mark {
                g.mark_shared_namespace(ns);
            }
            for cp in const_to_mark {
                g.mark_const(cp);
            }
            for sp in strict_to_mark {
                g.mark_strict(sp);
            }
            for (p, vis) in vis_to_mark {
                g.set_visibility(p, vis);
            }
            if !init_changes.is_empty() {
                for (k, v) in &init_changes {
                    all_attached.push((k.clone(), v.clone()));
                }
                let frozen = g.frozen_paths();
                g.attach_full_with_history(
                    "init_modules",
                    init_changes,
                    BTreeSet::new(),
                    frozen,
                    is_repl,
                );
            }
        }
    }

    // Also mark any top-level `public` / `protected` / `strict` var declarations in blocks
    {
        let mut g = graph.write().expect("object graph poisoned");
        // Declaring a disposed boundary again starts a new generation even if it holds no value yet
        // (ADR-027). Boundaries with values were revived when the values were attached.
        for m in &ir.modules {
            g.revive_boundary(&m.full_name(), is_repl);
        }
        for block in &ir.blocks {
            for v in &block.init_vars {
                if v.visibility != Visibility::Private {
                    g.set_visibility(v.path.clone(), v.visibility);
                }
                if v.is_strict {
                    g.mark_strict(v.path.clone());
                }
            }
        }
    }

    let n = ir.blocks.len();
    if n == 0 {
        funcs
            .write()
            .expect("func registry poisoned")
            .record_ir(ir.clone());
        return Ok(ScheduleResult {
            stdout: String::new(),
            stderr: String::new(),
            executed_blocks: 0,
            anonymous_result: None,
            attached_changes: all_attached,
            attached_deletes: Vec::new(),
            attached_freezes: Vec::new(),
            exit_code: None,
            errors: Vec::new(),
        });
    }

    // ADR-025: a failure reaches the block itself and the blocks waiting for it, nothing else.
    let outcomes = Arc::new((Mutex::new(vec![None::<BlockOutcome>; n]), Condvar::new()));
    let block_errors: Arc<Mutex<Vec<Option<RuntimeError>>>> = Arc::new(Mutex::new(vec![None; n]));
    let block_exits: Mutex<Vec<Option<i64>>> = Mutex::new(vec![None; n]);
    let block_stdouts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec![String::new(); n]));
    let block_stderrs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec![String::new(); n]));
    let block_anons: Arc<Mutex<Vec<Option<(String, Value)>>>> =
        Arc::new(Mutex::new(vec![None; n]));
    let block_changes: Arc<Mutex<Vec<Vec<(String, Value)>>>> =
        Arc::new(Mutex::new(vec![Vec::new(); n]));
    let block_deletes: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(vec![Vec::new(); n]));
    let block_freezes: Arc<Mutex<Vec<Vec<(String, bool)>>>> =
        Arc::new(Mutex::new(vec![Vec::new(); n]));
    // Track 3: share a single `Arc<FuncRegistry>` snapshot across blocks and refresh only
    // when a block actually registers new funcs or includes (eliminates O(blocks * registry) clones).
    let cached_funcs: Arc<RwLock<Arc<FuncRegistry>>> = Arc::new(RwLock::new(Arc::new(
        funcs.read().expect("func registry poisoned").clone(),
    )));
    // Cache `engine_roots` per script run (updated only if `funcs` changes).
    let cached_engine_roots: Arc<RwLock<Arc<BTreeSet<String>>>> = Arc::new(RwLock::new(Arc::new(
        cached_funcs
            .read()
            .expect("cached_funcs poisoned")
            .engine_roots
            .clone(),
    )));

    thread::scope(|scope| {
        for block in &ir.blocks {
            let outcomes = Arc::clone(&outcomes);
            let block_errors = Arc::clone(&block_errors);
            let block_exits = &block_exits;
            let block_stdouts = Arc::clone(&block_stdouts);
            let block_stderrs = Arc::clone(&block_stderrs);
            let block_anons = Arc::clone(&block_anons);
            let block_changes = Arc::clone(&block_changes);
            let block_deletes = Arc::clone(&block_deletes);
            let block_freezes = Arc::clone(&block_freezes);
            let graph = Arc::clone(graph);
            let locks = Arc::clone(locks);
            let funcs = Arc::clone(funcs);
            let cached_funcs = Arc::clone(&cached_funcs);
            let cached_engine_roots = Arc::clone(&cached_engine_roots);
            let stdio = Arc::clone(stdio);
            let anon_counter = Arc::clone(anon_counter);

            scope.spawn(move || {
                // 1. Wait for Promise dependencies (DAG)
                {
                    let (lock, cvar) = &*outcomes;
                    let mut seen = lock.lock().expect("outcomes mutex poisoned");
                    while block.depends_on.iter().any(|&d| seen[d].is_none()) {
                        seen = cvar.wait(seen).expect("outcomes mutex poisoned");
                    }
                    if block
                        .depends_on
                        .iter()
                        .any(|&d| matches!(seen[d], Some(BlockOutcome::NotCommitted | BlockOutcome::Exited)))
                    {
                        seen[block.id] = Some(BlockOutcome::NotCommitted);
                        cvar.notify_all();
                        return;
                    }
                }

                // 2. Acquire hierarchical locks (`warding` / `unwarded` + ADR-018 `strict var`)
                let (effective_locks, wait_reads) = {
                    let strict_paths = graph
                        .read()
                        .expect("object graph poisoned")
                        .strict_paths_arc();
                    let engine_roots = Arc::clone(
                        &cached_engine_roots
                            .read()
                            .expect("cached_engine_roots poisoned"),
                    );
                    build_effective_locks(block, &strict_paths, &ir.engine_id, &engine_roots)
                };
                let _guard = locks.acquire(&effective_locks);
                if !wait_reads.is_empty() {
                    locks.wait_if_strict_locked(&wait_reads);
                }

                // 3. Acquire O(1) CoW snapshots (Step 4)
                let (working_copy, const_paths, frozen_paths) = {
                    let g = graph.read().expect("object graph poisoned");
                    (g.snapshot_arc(), g.const_paths(), g.frozen_paths())
                };
                let funcs_snapshot =
                    Arc::clone(&cached_funcs.read().expect("cached_funcs poisoned"));

                // 4. Execute block (Step 5) via selected backend (Interpreter or LLVM JIT)
                let outcome = 'commit: { match execute_block_with_mode(
                    block,
                    working_copy,
                    const_paths,
                    frozen_paths,
                    mode,
                    &ir.engine_id,
                    &funcs_snapshot,
                    &stdio,
                ) {
                    Ok(mut res) => {
                        // If a bare expression produced a value without explicit outputs/stdout,
                        // store it as an anonymous object in the Object Graph.
                        if res.changes.is_empty() && res.stdout.is_empty() && res.stderr.is_empty() {
                            if let Some(val) = res.last_expr_value.take() {
                                let seq = anon_counter.fetch_add(1, Ordering::Relaxed);
                                let anon_path = format!(
                                    "mutonse.{}.{}.anonymous_{seq}",
                                    ir.engine_id, ir.script_id
                                );
                                res.changes.insert(anon_path.clone(), val.clone());
                                let mut anons = block_anons.lock().expect("anons mutex poisoned");
                                anons[block.id] = Some((anon_path, val));
                            }
                        }

                        // 5. Attach outputs, deletions, const, strict & freeze state to Object Graph (Step 6)
                        if !res.changes.is_empty()
                            || !res.deleted.is_empty()
                            || res.frozen_changed
                            || !res.new_consts.is_empty()
                            || !res.new_stricts.is_empty()
                        {
                            let pairs: Vec<(String, Value)> = res
                                .changes
                                .iter()
                                .map(|(k, v)| (k.clone(), v.clone()))
                                .collect();
                            let deleted_list: Vec<String> = res.deleted.iter().cloned().collect();
                            let mut freeze_diffs: Vec<(String, bool)> = Vec::new();
                            {
                                let mut g = graph.write().expect("object graph poisoned");
                                // A boundary disposed while this program was running must not come
                                // back, and the block must not commit half of its changes (ADR-027).
                                if let Some(path) = res
                                    .changes
                                    .keys()
                                    .chain(res.deleted.iter())
                                    .find(|p| g.disposed_after(p, started_at))
                                {
                                    let err = RuntimeError::with_code(
                                        "lifetime.disposed",
                                        format!(
                                            "cannot write to '{path}': its boundary was disposed while this script was running"
                                        ),
                                    );
                                    drop(g);
                                    block_stdouts.lock().expect("stdout mutex poisoned")
                                        [block.id] = res.stdout;
                                    block_stderrs.lock().expect("stderr mutex poisoned")
                                        [block.id] = res.stderr;
                                    block_errors.lock().expect("errors mutex poisoned")
                                        [block.id] = Some(err);
                                    break 'commit BlockOutcome::NotCommitted;
                                }
                                if res.frozen_changed {
                                    let prev_frozen = g.frozen_paths();
                                    for p in res.frozen_paths.difference(&prev_frozen) {
                                        freeze_diffs.push((p.clone(), true));
                                    }
                                    for p in prev_frozen.difference(&res.frozen_paths) {
                                        freeze_diffs.push((p.clone(), false));
                                    }
                                }
                                for cp in res.new_consts {
                                    g.mark_const(cp);
                                }
                                for sp in res.new_stricts {
                                    g.mark_strict(sp);
                                }
                                if !res.changes.is_empty()
                                    || !res.deleted.is_empty()
                                    || res.frozen_changed
                                {
                                    g.attach_full_with_history(
                                        &block.label,
                                        res.changes,
                                        res.deleted,
                                        res.frozen_paths,
                                        is_repl,
                                    );
                                }
                            }
                            let mut ch = block_changes.lock().expect("changes mutex poisoned");
                            ch[block.id] = pairs;
                            let mut dl = block_deletes.lock().expect("deletes mutex poisoned");
                            dl[block.id] = deleted_list;
                            let mut fr = block_freezes.lock().expect("freezes mutex poisoned");
                            fr[block.id] = freeze_diffs;
                        }
                        let types_changed = {
                            let known = cached_funcs.read().expect("cached_funcs poisoned");
                            res.new_types.iter().any(|(p, t)| {
                                let old = known.member_type_constraints.get(p);
                                if t == crate::executor::ANY_TYPE {
                                    old.is_some()
                                } else {
                                    old != Some(t)
                                }
                            })
                        };
                        if types_changed
                            || !res.new_module_funcs.is_empty()
                            || !res.new_module_func_origins.is_empty()
                            || !res.new_loaded_includes.is_empty()
                        {
                            let mut reg = funcs.write().expect("func registry poisoned");
                            reg.module_funcs.extend(res.new_module_funcs);
                            reg.module_func_origins.extend(res.new_module_func_origins);
                            reg.loaded_includes.extend(res.new_loaded_includes);
                            for (p, t) in res.new_types {
                                if t == crate::executor::ANY_TYPE {
                                    reg.member_type_constraints.remove(&p);
                                } else {
                                    reg.member_type_constraints.insert(p, t);
                                }
                            }
                            let refreshed = Arc::new(reg.clone());
                            let roots = Arc::new(reg.engine_roots.clone());
                            drop(reg);
                            *cached_funcs.write().expect("cached_funcs poisoned") = refreshed;
                            *cached_engine_roots
                                .write()
                                .expect("cached_engine_roots poisoned") = roots;
                        }
                        if !res.stdout.is_empty() {
                            let mut outs = block_stdouts.lock().expect("stdout mutex poisoned");
                            outs[block.id] = res.stdout;
                        }
                        if !res.stderr.is_empty() {
                            let mut errs = block_stderrs.lock().expect("stderr mutex poisoned");
                            errs[block.id] = res.stderr;
                        }
                        if res.exit_code.is_some() {
                            block_exits.lock().expect("exits mutex poisoned")[block.id] = res.exit_code;
                            BlockOutcome::Exited
                        } else {
                            BlockOutcome::Committed
                        }
                    }
                    Err(err) => {
                        // Fail-fast: discard clone without attaching ("よく止まる、すぐ直る")
                        let mut errors = block_errors.lock().expect("errors mutex poisoned");
                        errors[block.id] = Some(err);
                        BlockOutcome::NotCommitted
                    }
                }};

                // 6. Release LockGuard (via Drop) & signal Promise completion
                drop(_guard);
                let (lock, cvar) = &*outcomes;
                let mut seen = lock.lock().expect("outcomes mutex poisoned");
                seen[block.id] = Some(outcome);
                cvar.notify_all();
            });
        }
    });

    let errors: Vec<RuntimeError> = block_errors
        .lock()
        .expect("errors mutex poisoned")
        .iter_mut()
        .filter_map(Option::take)
        .collect();

    let exit_code = block_exits
        .lock()
        .expect("exits mutex poisoned")
        .iter()
        .find_map(|c| *c);

    let combined_stdout = block_stdouts
        .lock()
        .expect("stdout mutex poisoned")
        .join("");

    let combined_stderr = block_stderrs
        .lock()
        .expect("stderr mutex poisoned")
        .join("");

    let anonymous_result = block_anons
        .lock()
        .expect("anons mutex poisoned")
        .iter()
        .rev()
        .find_map(|x| x.clone());

    for batch in block_changes.lock().expect("changes mutex poisoned").iter() {
        all_attached.extend(batch.iter().cloned());
    }
    let mut all_deleted = Vec::new();
    for batch in block_deletes.lock().expect("deletes mutex poisoned").iter() {
        all_deleted.extend(batch.iter().cloned());
    }
    let mut all_freezes = Vec::new();
    for batch in block_freezes.lock().expect("freezes mutex poisoned").iter() {
        all_freezes.extend(batch.iter().cloned());
    }

    funcs
        .write()
        .expect("func registry poisoned")
        .record_ir(ir.clone());

    Ok(ScheduleResult {
        stdout: combined_stdout,
        stderr: combined_stderr,
        executed_blocks: n,
        anonymous_result,
        attached_changes: all_attached,
        attached_deletes: all_deleted,
        attached_freezes: all_freezes,
        exit_code,
        errors,
    })
}

/// ADR-022 2.6: reject blocks that touch a boundary declared later in the same program.
fn check_use_before_declaration(
    ir: &IrProgram,
    funcs: &Arc<RwLock<FuncRegistry>>,
) -> Result<(), RuntimeError> {
    if ir.modules.is_empty() {
        return Ok(());
    }
    let reg = funcs.read().expect("func registry poisoned");
    // First declaration per boundary path; boundaries declared by an earlier run (REPL,
    // another script) already exist and are not subject to this check.
    let mut first_decl: BTreeMap<String, usize> = BTreeMap::new();
    for m in &ir.modules {
        let ns = m.full_name();
        if reg.declared_boundaries.contains(&ns) {
            continue;
        }
        let e = first_decl.entry(ns).or_insert(m.declared_at_block);
        *e = (*e).min(m.declared_at_block);
    }
    drop(reg);
    for (ns, decl_at) in &first_decl {
        let ns_dot = format!("{ns}.");
        for b in ir.blocks.iter().take(*decl_at) {
            let touches = b
                .inputs
                .iter()
                .chain(b.outputs.iter())
                .chain(b.dynamic_bases.iter())
                .any(|p| p == ns || p.starts_with(&ns_dot));
            if touches {
                let span = b.body.first().map(crate::executor::stmt_span_of);
                let short = ns
                    .strip_prefix(&format!("mutonse.{}.{}.", ir.engine_id, ir.script_id))
                    .unwrap_or(ns);
                let mut err = RuntimeError::with_code(
                    "name.undefined",
                    format!("boundary '{short}' is used before its declaration (ADR-022)"),
                )
                .with_hint(format!(
                    "move the use of '{short}' after its declaration '{short} {{ ... }}', or move the declaration earlier"
                ));
                if let Some(sp) = span {
                    err = err.with_span(sp);
                }
                return Err(err);
            }
        }
    }
    Ok(())
}

/// Zero value used for a boundary member until its initializer runs (ADR-022).
fn placeholder_for(explicit: Option<&str>, inferred: &muton_lang::ir::InferredType) -> Value {
    use muton_lang::ir::InferredType;
    let by_name = |t: &str| match t {
        "float" => Some(Value::Float(0.0)),
        "string" => Some(Value::str(String::new())),
        "bool" => Some(Value::Bool(false)),
        "array" => Some(Value::array(Vec::new())),
        "integer" => Some(Value::Int(0)),
        "byte" => Some(Value::Byte(0)),
        "byte[]" => Some(Value::bytes(Vec::new())),
        _ => None,
    };
    if let Some(v) = explicit.and_then(by_name) {
        return v;
    }
    match inferred {
        InferredType::Float => Value::Float(0.0),
        InferredType::String => Value::str(String::new()),
        InferredType::Bool => Value::Bool(false),
        InferredType::Array => Value::array(Vec::new()),
        InferredType::Byte => Value::Byte(0),
        InferredType::Bytes => Value::bytes(Vec::new()),
        _ => Value::Int(0),
    }
}

fn eval_const_init_expr(expr: &Expr) -> Option<Value> {
    match &expr.kind {
        ExprKind::Literal(Literal::Int(n)) => Some(Value::Int(*n)),
        ExprKind::Literal(Literal::Float(f)) => Some(Value::Float(*f)),
        ExprKind::Literal(Literal::String(s)) => Some(Value::str(s.clone())),
        ExprKind::Literal(Literal::Bool(b)) => Some(Value::Bool(*b)),
        ExprKind::Unary {
            op: UnaryOp::Plus,
            expr: inner,
        } => eval_const_init_expr(inner),
        ExprKind::Unary {
            op: UnaryOp::Minus,
            expr: inner,
        } => match eval_const_init_expr(inner)? {
            Value::Int(n) => n.checked_neg().map(Value::Int),
            Value::Float(f) => Some(Value::Float(-f)),
            _ => None,
        },
        ExprKind::Array(elems) => {
            let mut vals = Vec::with_capacity(elems.len());
            for e in elems {
                vals.push(eval_const_init_expr(e)?);
            }
            Some(Value::array(vals))
        }
        _ => None,
    }
}

fn parent_boundary_of(path: &str) -> &str {
    match path.rsplit_once('.') {
        Some((parent, _)) => parent,
        None => path,
    }
}

fn resolve_strict_candidate(
    raw: &str,
    engine_id: &str,
    engine_roots: &BTreeSet<String>,
) -> String {
    let eng_prefix = format!("mutonse.{engine_id}.");
    if let Some(after_eng) = raw.strip_prefix(&eng_prefix) {
        if let Some((_sid, rest)) = after_eng.split_once('.') {
            let root = rest.split('.').next().unwrap_or("");
            if engine_roots.contains(root) {
                return format!("{eng_prefix}{rest}");
            }
        }
        return raw.to_string();
    }
    let root = raw.split('.').next().unwrap_or("");
    if engine_roots.contains(root) {
        return format!("{eng_prefix}{raw}");
    }
    raw.to_string()
}

/// Merge static `block.lock_targets` with runtime `strict_paths` (ADR-018, #26).
/// Returns `(effective_locks, remaining_non_strict_read_paths)`.
///
/// - Any read/write to a known `strict var` gets a variable-level `LockMode::Strict` lock
///   (with parent intention lock), unless its parent boundary is already exclusively write-locked
///   by this same block (preventing self-deadlock between parent exclusive write and intention).
/// - Short references to `public` / `protected` engine-root boundaries are normalized using
///   `engine_roots` so cross-script reads always lock the owning strict variable.
/// - Dynamic accesses (`obj[key]`) conservatively lock every known `strict var` under that base.
/// - Paths already covered by this block's own `Strict` or warded `Write` lock are excluded from
///   `wait_if_strict_locked` so a block never waits on its own lock.
pub(crate) fn build_effective_locks(
    block: &IrBlock,
    strict_paths: &BTreeSet<String>,
    engine_id: &str,
    engine_roots: &BTreeSet<String>,
) -> (Vec<LockTarget>, Vec<String>) {
    let mut lock_map: BTreeMap<String, (bool, LockMode)> = BTreeMap::new();
    let mut warded_write_parents: BTreeSet<String> = BTreeSet::new();

    for t in &block.lock_targets {
        if t.warding && t.mode == LockMode::Write {
            warded_write_parents.insert(t.target_path.clone());
        }
        lock_map.insert(t.target_path.clone(), (t.warding, t.mode));
    }

    let mut strict_to_add: BTreeSet<String> = BTreeSet::new();
    if !strict_paths.is_empty() {
        for p in block.inputs.iter().chain(block.outputs.iter()) {
            if strict_paths.contains(p) {
                strict_to_add.insert(p.clone());
            } else {
                let norm = resolve_strict_candidate(p, engine_id, engine_roots);
                if strict_paths.contains(&norm) {
                    strict_to_add.insert(norm);
                }
            }
        }
        for base in &block.dynamic_bases {
            let norm_base = resolve_strict_candidate(base, engine_id, engine_roots);
            for b in [base.as_str(), norm_base.as_str()] {
                let base_dot = format!("{b}.");
                for sp in strict_paths {
                    if sp == b || sp.starts_with(&base_dot) {
                        strict_to_add.insert(sp.clone());
                    }
                }
            }
        }
    }

    let mut own_strict_paths: BTreeSet<String> = BTreeSet::new();
    for sp in strict_to_add {
        let parent = parent_boundary_of(&sp);
        if warded_write_parents.contains(parent) {
            // Parent boundary is already exclusively write-locked by this block
            own_strict_paths.insert(sp);
            continue;
        }
        lock_map.insert(sp.clone(), (false, LockMode::Strict));
        own_strict_paths.insert(sp);
    }

    let effective_locks: Vec<LockTarget> = lock_map
        .into_iter()
        .map(|(target_path, (warding, mode))| LockTarget {
            target_path,
            warding,
            mode,
        })
        .collect();

    let wait_reads: Vec<String> = block
        .inputs
        .iter()
        .filter(|p| {
            let parent = parent_boundary_of(p);
            !own_strict_paths.contains(*p)
                && !warded_write_parents.contains(parent)
                && !matches!(lock_map_mode(&effective_locks, p), Some(LockMode::Strict))
        })
        .cloned()
        .collect();

    (effective_locks, wait_reads)
}

fn lock_map_mode(locks: &[LockTarget], path: &str) -> Option<LockMode> {
    locks
        .iter()
        .find(|t| t.target_path == path)
        .map(|t| t.mode)
}
