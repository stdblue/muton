use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::ast::*;
use crate::token::Span;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InferredType {
    Integer,
    Float,
    String,
    Bool,
    Array,
    Byte,
    Bytes,
    Named(String),
    Dynamic,
}

impl fmt::Display for InferredType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InferredType::Integer => write!(f, "integer"),
            InferredType::Float => write!(f, "float"),
            InferredType::String => write!(f, "string"),
            InferredType::Bool => write!(f, "bool"),
            InferredType::Array => write!(f, "array"),
            InferredType::Byte => write!(f, "byte"),
            InferredType::Bytes => write!(f, "byte[]"),
            InferredType::Named(n) => write!(f, "{n}"),
            InferredType::Dynamic => write!(f, "dynamic"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrVarDecl {
    pub path: String,
    pub name: String,
    pub visibility: Visibility,
    pub is_const: bool,
    pub is_strict: bool,
    pub explicit_type: Option<String>,
    pub inferred_type: InferredType,
    pub init_literal: Option<Literal>,
    /// Full initializer expression for boundary-level vars (supports array literals, #17).
    pub init_expr: Option<Expr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrModule {
    pub path: Vec<String>,
    pub visibility: Visibility,
    pub is_const: bool,
    pub is_shared: bool,
    pub kind: SpaceKind,
    pub contracts: Vec<Vec<String>>,
    pub vars: Vec<IrVarDecl>,
    pub funcs: Vec<FuncDecl>,
    /// Number of blocks lowered before this declaration (ADR-022 2.6): blocks with a smaller
    /// id come earlier in source order and must not touch this boundary.
    pub declared_at_block: usize,
}

impl IrModule {
    pub fn full_name(&self) -> String {
        self.path.join(".")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockMode {
    /// Default non-strict write lock (reads are non-blocking via object graph snapshot)
    Write,
    /// `strict` modifier: locks Read / Write / Ref until block completes
    Strict,
}

impl fmt::Display for LockMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LockMode::Write => write!(f, "write"),
            LockMode::Strict => write!(f, "strict"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockTarget {
    /// Boundary path (when warding is active) or variable path (when unwarded)
    pub target_path: String,
    pub warding: bool,
    pub mode: LockMode,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrBlock {
    pub id: usize,
    pub label: String,
    pub modifiers: BlockModifiers,
    pub is_loop: bool,
    pub init_vars: Vec<IrVarDecl>,
    /// One-time initialization assignments emitted by `define var ...` inside a `loop` block.
    pub define_stmts: Vec<Stmt>,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    /// Base object paths accessed dynamically (e.g. `obj[key]`) for conservative `strict` locking (ADR-018).
    pub dynamic_bases: Vec<String>,
    pub lock_targets: Vec<LockTarget>,
    pub body: Vec<Stmt>,
    pub depends_on: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrProgram {
    pub engine_id: String,
    pub script_id: String,
    /// File-level lock granularity from `//! muton:warding` / `//! muton:unwarded` (#25).
    pub warding: Option<SpaceKind>,
    pub imports: Vec<Vec<String>>,
    pub modules: Vec<IrModule>,
    pub contracts: Vec<ContractDecl>,
    pub funcs: Vec<FuncDecl>,
    pub blocks: Vec<IrBlock>,
    /// Compile-time diagnostic warnings (e.g., `continue` inside `do-while`, ADR-014; include granularity mismatch, #27).
    pub warnings: Vec<String>,
}

impl fmt::Display for IrProgram {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "// muton Block IR (engine={}, script={})",
            self.engine_id, self.script_id
        )?;
        for imp in &self.imports {
            writeln!(f, "import {};", imp.join("."))?;
        }
        for m in &self.modules {
            let vis = match m.visibility {
                Visibility::Public => "public ",
                Visibility::Protected => "protected ",
                Visibility::Private => "",
            };
            let kind_kw = match m.kind {
                SpaceKind::Warding => "warding",
                SpaceKind::Unwarded => "unwarded",
            };
            writeln!(f, "{vis}{kind_kw} {} {{", m.full_name())?;
            for v in &m.vars {
                let v_vis = match v.visibility {
                    Visibility::Public => "public ",
                    Visibility::Protected => "protected ",
                    Visibility::Private => "",
                };
                writeln!(f, "    {v_vis}var {} : {};", v.name, v.inferred_type)?;
            }
            writeln!(f, "}}")?;
        }
        for b in &self.blocks {
            writeln!(f, "// Block {} ({})", b.id, b.label)?;
            if !b.depends_on.is_empty() {
                let deps: Vec<String> = b.depends_on.iter().map(|d| format!("block_{d}")).collect();
                writeln!(f, "// depends_on: [{}]", deps.join(", "))?;
            }
            let mut prefix = String::new();
            match b.modifiers.warding {
                Some(SpaceKind::Warding) => prefix.push_str("warding "),
                Some(SpaceKind::Unwarded) => prefix.push_str("unwarded "),
                None => {}
            }
            writeln!(f, "{prefix}{{")?;
            writeln!(f, "    init {{")?;
            for v in &b.init_vars {
                writeln!(f, "        var {} : {};", v.path, v.inferred_type)?;
            }
            for inp in &b.inputs {
                writeln!(f, "        [in] {inp};")?;
            }
            for lock in &b.lock_targets {
                let kind = if lock.warding { "warding" } else { "unwarded" };
                writeln!(
                    f,
                    "        [lock:{}:{}] {};",
                    lock.mode, kind, lock.target_path
                )?;
            }
            writeln!(f, "    }}")?;
            writeln!(f, "    body {{ /* {} stmt(s) */ }}", b.body.len())?;
            writeln!(f, "    finish {{")?;
            for out in &b.outputs {
                writeln!(f, "        [out] {out};")?;
            }
            writeln!(f, "    }}")?;
            writeln!(f, "}}")?;
        }
        Ok(())
    }
}

pub fn lower_to_ir(program: &Program, engine_id: &str, script_id: &str) -> IrProgram {
    lower_to_ir_with_warding(program, engine_id, script_id, None)
}

pub fn lower_to_ir_with_warding(
    program: &Program,
    engine_id: &str,
    script_id: &str,
    file_warding: Option<SpaceKind>,
) -> IrProgram {
    lower_to_ir_with_includes(program, engine_id, script_id, file_warding, |_| false)
}

/// `include_may_exit` tells whether the script file at an include path may call
/// `muton.script:exit`. The blocks that reach such a file are barriers, like direct calls (ADR-029).
pub fn lower_to_ir_with_includes(
    program: &Program,
    engine_id: &str,
    script_id: &str,
    file_warding: Option<SpaceKind>,
    include_may_exit: impl Fn(&str) -> bool + 'static,
) -> IrProgram {
    // ADR-022: statements and non-constant initializers inside boundary declarations run.
    let program = crate::boundary_init::desugar_boundary_bodies(program);
    let mut builder = IrBuilder::new(engine_id.to_string(), script_id.to_string(), file_warding);
    builder.include_may_exit = Box::new(include_may_exit);
    builder.lower_program(&program);
    builder.finish()
}

struct IrBuilder {
    engine_id: String,
    script_id: String,
    file_warding: Option<SpaceKind>,
    imports: Vec<Vec<String>>,
    modules: Vec<IrModule>,
    contracts: Vec<ContractDecl>,
    funcs: Vec<FuncDecl>,
    blocks: Vec<IrBlock>,
    warnings: Vec<String>,
    /// Variables declared at script scope: short name -> full path
    script_vars: BTreeMap<String, String>,
    /// Namespaces declared with `unwarded` (per-variable locking instead of boundary `warding`)
    per_var_spaces: BTreeSet<String>,
    /// Declared boundary short names -> canonical full paths (Issue #23).
    /// e.g. `"bank"` -> `"mutonse.local.script_1.bank"` (private),
    /// `"api"` -> `"mutonse.local.api"` (public/protected),
    /// `"SharedRoom"` -> `"SharedRoom"` (public shared).
    declared_boundaries: BTreeMap<String, String>,
    /// Declared member paths inside modules (e.g. `"bank.balance"`) so module-scoped `func`s
    /// distinguish own members from script-scope free variables (Issue #28).
    module_members: BTreeSet<String>,
    /// L1 module-scoped `func` definitions in this script: `(module_path, func_name) -> FuncDecl`
    module_funcs: BTreeMap<(String, String), FuncDecl>,
    /// L2/L3 standalone `func` definitions in this script: `func_name -> FuncDecl`
    script_funcs: BTreeMap<String, FuncDecl>,
    /// Last block ID that produced/wrote a given object path (for Promise DAG RAW/WAW)
    last_writer: BTreeMap<String, usize>,
    /// Block IDs that read a given object path since its last write (for Promise DAG WAR)
    last_reader: BTreeMap<String, BTreeSet<usize>>,
    /// Last block ID that strict-locked a given target path
    last_strict: BTreeMap<String, usize>,
    /// Last block that may call `muton.script:exit`; every later block waits for it (ADR-029).
    last_exit: Option<usize>,
    include_may_exit: Box<dyn Fn(&str) -> bool>,
    /// Targets of includes whose file may call `muton.script:exit`.
    exiting_includes: RefCell<BTreeSet<String>>,
    /// Full paths declared with `strict var` in this script (ADR-018)
    strict_vars: BTreeSet<String>,
}

impl IrBuilder {
    fn new(engine_id: String, script_id: String, file_warding: Option<SpaceKind>) -> Self {
        let mut per_var_spaces = BTreeSet::new();
        if file_warding == Some(SpaceKind::Unwarded) {
            per_var_spaces.insert(format!("mutonse.{engine_id}.{script_id}"));
        }
        Self {
            engine_id,
            script_id,
            file_warding,
            imports: Vec::new(),
            modules: Vec::new(),
            contracts: Vec::new(),
            funcs: Vec::new(),
            blocks: Vec::new(),
            warnings: Vec::new(),
            script_vars: BTreeMap::new(),
            per_var_spaces,
            declared_boundaries: BTreeMap::new(),
            module_members: BTreeSet::new(),
            module_funcs: BTreeMap::new(),
            script_funcs: BTreeMap::new(),
            last_writer: BTreeMap::new(),
            last_reader: BTreeMap::new(),
            last_strict: BTreeMap::new(),
            last_exit: None,
            include_may_exit: Box::new(|_| false),
            exiting_includes: RefCell::default(),
            strict_vars: BTreeSet::new(),
        }
    }

    fn engine_prefix(&self) -> String {
        format!("mutonse.{}", self.engine_id)
    }

    fn script_prefix(&self) -> String {
        format!("mutonse.{}.{}", self.engine_id, self.script_id)
    }

    fn expand_this_path(&self, path: &str) -> String {
        if path == "this" {
            self.engine_prefix()
        } else if let Some(rest) = path.strip_prefix("this.") {
            format!("{}.{rest}", self.engine_prefix())
        } else {
            path.to_string()
        }
    }

    fn lower_program(&mut self, program: &Program) {
        // Pre-pass: register declared boundaries and func definitions so canonical path
        // resolution and static side-effect analysis work regardless of declaration order.
        self.precollect_items(&[], &program.items);

        let mut pending_stmts: Vec<Stmt> = Vec::new();

        for item in &program.items {
            match item {
                Item::Import { path, .. } => {
                    self.imports.push(path.clone());
                }
                Item::Module {
                    visibility,
                    is_const,
                    is_shared,
                    kind,
                    path,
                    contracts,
                    items,
                    ..
                } => {
                    self.flush_pending(&mut pending_stmts);
                    self.collect_module(
                        *visibility,
                        *is_const,
                        *is_shared,
                        *kind,
                        &[],
                        path,
                        contracts,
                        items,
                    );
                }
                Item::Contract(contract) => {
                    self.flush_pending(&mut pending_stmts);
                    self.contracts.push(contract.clone());
                }
                Item::Func(func) => {
                    self.flush_pending(&mut pending_stmts);
                    self.funcs.push(func.clone());
                }
                Item::Stmt(stmt) => {
                    if is_standalone_block_stmt(stmt) {
                        self.flush_pending(&mut pending_stmts);
                        self.lower_standalone_stmt(stmt);
                    } else {
                        pending_stmts.push(stmt.clone());
                    }
                }
            }
        }

        self.flush_pending(&mut pending_stmts);
    }

    fn compute_module_full_path(
        &self,
        visibility: Visibility,
        is_shared: bool,
        parent_path: &[String],
        path: &[String],
    ) -> Vec<String> {
        if !parent_path.is_empty() {
            let mut full = parent_path.to_vec();
            full.extend_from_slice(path);
            return full;
        }
        // Already fully qualified with `mutonse.`
        if path.first().is_some_and(|s| s == "mutonse") {
            return path.to_vec();
        }
        // `public shared` lives directly under the cluster root (no `mutonse.<engine_id>.` prefix)
        if is_shared {
            return path.to_vec();
        }
        match visibility {
            // `public` / `protected` live under `mutonse.<engine_id>.<name>`
            Visibility::Public | Visibility::Protected => {
                let mut full = vec!["mutonse".to_string(), self.engine_id.clone()];
                full.extend_from_slice(path);
                full
            }
            // `private` lives under the file boundary `mutonse.<engine_id>.<script_id>.<name>`
            Visibility::Private => {
                let mut full = vec!["mutonse".to_string(), self.engine_id.clone()];
                full.extend(self.script_id.split('.').map(|s| s.to_string()));
                full.extend_from_slice(path);
                full
            }
        }
    }

    fn expand_declared_boundary_chain(&self, parts: &[String]) -> Option<String> {
        let raw = parts.join(".");
        if let Some(full) = self.declared_boundaries.get(&raw) {
            return Some(full.clone());
        }
        if let Some(first) = parts.first() {
            if let Some(base) = self.declared_boundaries.get(first) {
                if parts.len() == 1 {
                    return Some(base.clone());
                }
                return Some(format!("{base}.{}", parts[1..].join(".")));
            }
        }
        None
    }

    fn precollect_items(&mut self, parent_path: &[String], items: &[Item]) {
        for item in items {
            match item {
                Item::Module {
                    visibility,
                    is_shared,
                    path,
                    items: nested,
                    ..
                } => {
                    let full_path =
                        self.compute_module_full_path(*visibility, *is_shared, parent_path, path);
                    let full_name = full_path.join(".");
                    let rel_name = path.join(".");
                    self.declared_boundaries
                        .insert(full_name.clone(), full_name.clone());
                    if parent_path.is_empty() {
                        self.declared_boundaries
                            .insert(rel_name, full_name.clone());
                        if let Some(first) = path.first() {
                            if path.len() > 1 {
                                let base_prefix = full_path
                                    [..full_path.len() - (path.len() - 1)]
                                    .join(".");
                                self.declared_boundaries
                                    .entry(first.clone())
                                    .or_insert(base_prefix);
                            }
                        }
                    }
                    for sub in nested {
                        match sub {
                            Item::Func(f) => {
                                self.module_funcs
                                    .insert((full_name.clone(), f.name.clone()), f.clone());
                            }
                            Item::Stmt(Stmt::VarDecl(decl)) | Item::Stmt(Stmt::Define(decl)) => {
                                for b in &decl.bindings {
                                    self.module_members.insert(format!("{full_name}.{}", b.name));
                                }
                            }
                            _ => {}
                        }
                    }
                    self.precollect_items(&full_path, nested);
                }
                Item::Func(f) if parent_path.is_empty() => {
                    self.script_funcs.insert(f.name.clone(), f.clone());
                }
                Item::Stmt(Stmt::Include { kind, name, .. }) if parent_path.is_empty() => {
                    let full_name = self.resolve_include_target_path(name);
                    if *kind == SpaceKind::Unwarded {
                        self.per_var_spaces.insert(full_name.clone());
                    }
                    self.declared_boundaries
                        .insert(full_name.clone(), full_name.clone());
                    self.declared_boundaries
                        .insert(name.join("."), full_name);
                }
                _ => {}
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_module(
        &mut self,
        visibility: Visibility,
        is_const: bool,
        is_shared: bool,
        kind: SpaceKind,
        parent_path: &[String],
        path: &[String],
        contracts: &[Vec<String>],
        items: &[Item],
    ) {
        let full_path =
            self.compute_module_full_path(visibility, is_shared, parent_path, path);
        let full_prefix = full_path.join(".");
        if kind == SpaceKind::Unwarded {
            self.per_var_spaces.insert(full_prefix.clone());
        }

        let mut vars = Vec::new();
        let mut funcs = Vec::new();
        let mut nested_modules = Vec::new();

        for item in items {
            match item {
                Item::Import { path, .. } => {
                    self.imports.push(path.clone());
                }
                Item::Module {
                    visibility: nested_vis,
                    is_const: nested_const,
                    is_shared: nested_shared,
                    kind: nested_kind,
                    path: nested_path,
                    contracts: nested_contracts,
                    items: nested_items,
                    ..
                } => {
                    nested_modules.push((
                        *nested_vis,
                        is_const || *nested_const,
                        is_shared || *nested_shared,
                        *nested_kind,
                        nested_path.clone(),
                        nested_contracts.clone(),
                        nested_items.clone(),
                    ));
                }
                Item::Contract(contract) => {
                    self.contracts.push(contract.clone());
                }
                Item::Func(func) => {
                    funcs.push(func.clone());
                }
                Item::Stmt(Stmt::VarDecl(decl)) | Item::Stmt(Stmt::Define(decl)) => {
                    for b in &decl.bindings {
                        let effective_vis = match (visibility, decl.visibility) {
                            (Visibility::Public, _) | (_, Visibility::Public) => Visibility::Public,
                            (Visibility::Protected, _) | (_, Visibility::Protected) => {
                                Visibility::Protected
                            }
                            _ => Visibility::Private,
                        };
                        let init_literal = b.init.as_ref().and_then(|e| match &e.kind {
                            ExprKind::Literal(lit) => Some(lit.clone()),
                            _ => None,
                        });
                        let full_var_path = format!("{full_prefix}.{}", b.name);
                        if decl.is_strict {
                            self.strict_vars.insert(full_var_path.clone());
                        }
                        vars.push(IrVarDecl {
                            path: full_var_path,
                            name: b.name.clone(),
                            visibility: effective_vis,
                            is_const: is_const || decl.is_const,
                            is_strict: decl.is_strict,
                            explicit_type: b.type_hint.as_ref().map(|t| t.join(".")),
                            inferred_type: infer_binding_type(b),
                            init_literal,
                            init_expr: b.init.clone(),
                        });
                    }
                }
                Item::Stmt(_) => {}
            }
        }

        self.modules.push(IrModule {
            path: full_path.clone(),
            visibility,
            is_const,
            is_shared,
            kind,
            contracts: contracts.to_vec(),
            vars,
            funcs,
            declared_at_block: self.blocks.len(),
        });

        for (n_vis, n_const, n_shared, n_kind, n_path, n_contracts, n_items) in nested_modules {
            self.collect_module(
                n_vis,
                n_const,
                n_shared,
                n_kind,
                &full_path,
                &n_path,
                &n_contracts,
                &n_items,
            );
        }
    }

    fn flush_pending(&mut self, pending: &mut Vec<Stmt>) {
        if pending.is_empty() {
            return;
        }
        let stmts = std::mem::take(pending);
        let id = self.blocks.len();
        let label = format!("block_{id}");
        let mut init_vars = Vec::new();
        let mut body = Vec::new();
        let mut local_names = BTreeSet::new();
        let mut reads = BTreeSet::new();
        let mut writes = BTreeSet::new();

        for stmt in stmts {
            match stmt {
                Stmt::VarDecl(decl) | Stmt::Define(decl) => {
                    for binding in &decl.bindings {
                        let is_qualified = binding.name.contains('.');
                        let full = if is_qualified {
                            self.expand_this_path(&binding.name)
                        } else {
                            format!("{}.{}", self.script_prefix(), binding.name)
                        };
                        let ty = infer_binding_type(binding);
                        if !is_qualified {
                            self.script_vars.insert(binding.name.clone(), full.clone());
                            local_names.insert(binding.name.clone());
                        }
                        if decl.is_strict {
                            self.strict_vars.insert(full.clone());
                        }
                        init_vars.push(IrVarDecl {
                            path: full.clone(),
                            name: binding.name.clone(),
                            visibility: decl.visibility,
                            is_const: decl.is_const,
                            is_strict: decl.is_strict,
                            explicit_type: binding.type_hint.as_ref().map(|t| t.join(".")),
                            inferred_type: ty,
                            init_literal: None,
                            init_expr: None,
                        });
                        if let Some(init_expr) = &binding.init {
                            self.collect_expr_io(init_expr, &local_names, &mut reads, &mut writes);
                            let target_expr = if is_qualified {
                                path_to_expr(&full, binding.span)
                            } else {
                                path_to_expr(&binding.name, binding.span)
                            };
                            body.push(Stmt::Expr {
                                expr: Expr {
                                    kind: ExprKind::Assign {
                                        op: AssignOp::Assign,
                                        target: Box::new(target_expr),
                                        value: Box::new(init_expr.clone()),
                                    },
                                    span: binding.span,
                                },
                                span: binding.span,
                            });
                        }
                        writes.insert(full);
                    }
                }
                other => {
                    self.collect_stmt_io(&other, &local_names, &mut reads, &mut writes);
                    body.push(other);
                }
            }
        }

        // Script-level declarations created in this block are outputs, not inputs
        for v in &init_vars {
            reads.remove(&v.path);
        }

        self.push_block(
            id,
            label,
            BlockModifiers::default(),
            false,
            init_vars,
            reads,
            writes,
            body,
        );
    }

    fn note_include(&self, path: &str, full_target: &str) {
        if (self.include_may_exit)(path) {
            self.exiting_includes.borrow_mut().insert(full_target.to_string());
        }
    }

    fn resolve_include_target_path(&self, name: &[String]) -> String {
        if name.first().is_some_and(|s| s == "mutonse") {
            return name.join(".");
        }
        if name.len() == 1 {
            return format!("{}.{}", self.script_prefix(), name[0]);
        }
        if let Some(first) = name.first() {
            if let Some(base) = self.declared_boundaries.get(first) {
                return format!("{base}.{}", name[1..].join("."));
            }
        }
        format!("{}.{}", self.script_prefix(), name.join("."))
    }

    fn lower_standalone_stmt(&mut self, stmt: &Stmt) {
        let id = self.blocks.len();
        let block_prefix = format!("{}.block_{id}", self.script_prefix());

        match stmt {
            Stmt::Loop {
                modifiers, body, ..
            } => {
                self.lower_loop_block(
                    id,
                    format!("loop_{id}"),
                    *modifiers,
                    &block_prefix,
                    body,
                    Vec::new(),
                );
            }
            Stmt::While {
                modifiers,
                condition,
                body,
                ..
            } => {
                // ADR-014: Desugar `while (cond) { body }` -> `loop { condition cond; body }`
                let mut combined_body = Vec::with_capacity(body.len() + 1);
                combined_body.push(Stmt::Condition {
                    expr: condition.clone(),
                    span: condition.span,
                });
                combined_body.extend(body.iter().cloned());
                self.lower_loop_block(
                    id,
                    format!("while_{id}"),
                    *modifiers,
                    &block_prefix,
                    &combined_body,
                    Vec::new(),
                );
            }
            Stmt::DoWhile {
                modifiers,
                body,
                condition,
                ..
            } => {
                // ADR-014: Desugar `do { body } while (cond);` -> `loop { body condition cond; }`
                // Warn if `continue` targets this `do-while` (skips trailing condition).
                if stmts_have_direct_continue(body) {
                    self.warnings.push(
                        "warning: 'continue' inside 'do-while' skips the trailing condition and may cause an infinite loop (ADR-014)".to_string(),
                    );
                }
                let mut combined_body = body.clone();
                combined_body.push(Stmt::Condition {
                    expr: condition.clone(),
                    span: condition.span,
                });
                self.lower_loop_block(
                    id,
                    format!("do_while_{id}"),
                    *modifiers,
                    &block_prefix,
                    &combined_body,
                    Vec::new(),
                );
            }
            Stmt::For {
                modifiers,
                init,
                condition,
                post,
                body,
                ..
            } => {
                // ADR-014: Desugar `for (init; cond; step) { body }` -> `loop` block
                // with `step` injected before every `continue` targeting this loop and at tail.
                let mut combined_body = Vec::new();
                let mut extra_define_stmts = Vec::new();
                match init {
                    ForInit::VarDecl(decl) => combined_body.push(Stmt::Define(decl.clone())),
                    ForInit::Expr(expr) => extra_define_stmts.push(Stmt::Expr {
                        expr: expr.clone(),
                        span: expr.span,
                    }),
                    ForInit::Empty => {}
                }
                if let Some(cond) = condition {
                    combined_body.push(Stmt::Condition {
                        expr: cond.clone(),
                        span: cond.span,
                    });
                }
                if let Some(post_expr) = post {
                    let post_stmt = Stmt::Expr {
                        expr: post_expr.clone(),
                        span: post_expr.span,
                    };
                    combined_body.extend(inject_step_before_continue(body, &post_stmt));
                    combined_body.push(post_stmt);
                } else {
                    combined_body.extend(body.iter().cloned());
                }
                self.lower_loop_block(
                    id,
                    format!("for_{id}"),
                    *modifiers,
                    &block_prefix,
                    &combined_body,
                    extra_define_stmts,
                );
            }
            Stmt::Include {
                kind, name, path, span,
            } => {
                let mut reads = BTreeSet::new();
                let mut writes = BTreeSet::new();
                let full_target = self.resolve_include_target_path(name);
                if name.len() > 1 {
                    let parent = name[..name.len() - 1].join(".");
                    let parent_full = self
                        .declared_boundaries
                        .get(&parent)
                        .cloned()
                        .unwrap_or_else(|| {
                            self.resolve_include_target_path(&name[..name.len() - 1])
                        });
                    reads.insert(parent_full.clone());
                    writes.insert(parent_full);
                }
                self.note_include(path, &full_target);
                writes.insert(full_target);
                let _ = span;
                let mods = BlockModifiers {
                    warding: Some(*kind),
                };
                self.push_block(
                    id,
                    format!("include_{id}"),
                    mods,
                    false,
                    Vec::new(),
                    reads,
                    writes,
                    vec![stmt.clone()],
                );
            }
            Stmt::ForEach {
                modifiers,
                ident,
                iterable,
                body,
                ..
            } => {
                let mut local_names = BTreeSet::new();
                let mut init_vars = Vec::new();
                let mut reads = BTreeSet::new();
                let mut writes = BTreeSet::new();

                self.collect_expr_io(iterable, &local_names, &mut reads, &mut writes);
                local_names.insert(ident.clone());
                self.collect_block_stmts(
                    body,
                    &block_prefix,
                    &mut local_names,
                    &mut init_vars,
                    &mut reads,
                    &mut writes,
                );

                self.push_block(
                    id,
                    format!("foreach_{id}"),
                    *modifiers,
                    false,
                    init_vars,
                    reads,
                    writes,
                    vec![stmt.clone()],
                );
            }
            Stmt::If {
                modifiers,
                condition,
                then_body,
                else_ifs,
                else_body,
                ..
            } => {
                let mut local_names = BTreeSet::new();
                let mut init_vars = Vec::new();
                let mut reads = BTreeSet::new();
                let mut writes = BTreeSet::new();

                self.collect_expr_io(condition, &local_names, &mut reads, &mut writes);
                self.collect_block_stmts(
                    then_body,
                    &block_prefix,
                    &mut local_names,
                    &mut init_vars,
                    &mut reads,
                    &mut writes,
                );
                for (c, b) in else_ifs {
                    self.collect_expr_io(c, &local_names, &mut reads, &mut writes);
                    self.collect_block_stmts(
                        b,
                        &block_prefix,
                        &mut local_names,
                        &mut init_vars,
                        &mut reads,
                        &mut writes,
                    );
                }
                if let Some(eb) = else_body {
                    self.collect_block_stmts(
                        eb,
                        &block_prefix,
                        &mut local_names,
                        &mut init_vars,
                        &mut reads,
                        &mut writes,
                    );
                }

                self.push_block(
                    id,
                    format!("if_{id}"),
                    *modifiers,
                    false,
                    init_vars,
                    reads,
                    writes,
                    vec![stmt.clone()],
                );
            }
            Stmt::Switch {
                modifiers,
                expr,
                cases,
                default,
                ..
            } => {
                let mut local_names = BTreeSet::new();
                let mut init_vars = Vec::new();
                let mut reads = BTreeSet::new();
                let mut writes = BTreeSet::new();

                self.collect_expr_io(expr, &local_names, &mut reads, &mut writes);
                for case in cases {
                    for label in &case.labels {
                        if let CaseLabel::ConstPath(parts) = label {
                            if let Some(path) = self.resolve_ident_chain(parts, &local_names) {
                                reads.insert(path);
                            }
                        }
                    }
                    self.collect_block_stmts(
                        &case.body,
                        &block_prefix,
                        &mut local_names,
                        &mut init_vars,
                        &mut reads,
                        &mut writes,
                    );
                }
                if let Some(def) = default {
                    self.collect_block_stmts(
                        def,
                        &block_prefix,
                        &mut local_names,
                        &mut init_vars,
                        &mut reads,
                        &mut writes,
                    );
                }

                self.push_block(
                    id,
                    format!("switch_{id}"),
                    *modifiers,
                    false,
                    init_vars,
                    reads,
                    writes,
                    vec![stmt.clone()],
                );
            }
            Stmt::TryRecover {
                modifiers,
                retries,
                body,
                err_var,
                recover_body,
                ..
            } => {
                let mut local_names = BTreeSet::new();
                let mut init_vars = Vec::new();
                let mut reads = BTreeSet::new();
                let mut writes = BTreeSet::new();

                if let Some(r) = retries {
                    self.collect_expr_io(r, &local_names, &mut reads, &mut writes);
                }
                self.collect_block_stmts(
                    body,
                    &block_prefix,
                    &mut local_names,
                    &mut init_vars,
                    &mut reads,
                    &mut writes,
                );
                if let Some(rbody) = recover_body {
                    let mut r_locals = local_names.clone();
                    if let Some(ev) = err_var {
                        r_locals.insert(ev.clone());
                    }
                    self.collect_block_stmts(
                        rbody,
                        &block_prefix,
                        &mut r_locals,
                        &mut init_vars,
                        &mut reads,
                        &mut writes,
                    );
                }

                let label = if retries.is_some() {
                    format!("retry_{id}")
                } else {
                    format!("try_{id}")
                };
                self.push_block(
                    id,
                    label,
                    *modifiers,
                    false,
                    init_vars,
                    reads,
                    writes,
                    vec![stmt.clone()],
                );
            }
            Stmt::Block {
                modifiers, stmts, ..
            } => {
                let mut local_names = BTreeSet::new();
                let mut init_vars = Vec::new();
                let mut reads = BTreeSet::new();
                let mut writes = BTreeSet::new();
                let exec_body = self.collect_block_stmts(
                    stmts,
                    &block_prefix,
                    &mut local_names,
                    &mut init_vars,
                    &mut reads,
                    &mut writes,
                );
                self.push_block(
                    id,
                    format!("block_{id}"),
                    *modifiers,
                    false,
                    init_vars,
                    reads,
                    writes,
                    exec_body,
                );
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_loop_block(
        &mut self,
        id: usize,
        label: String,
        modifiers: BlockModifiers,
        block_prefix: &str,
        stmts: &[Stmt],
        mut extra_define_stmts: Vec<Stmt>,
    ) {
        let mut local_names = BTreeSet::new();
        let mut init_vars = Vec::new();
        let mut reads = BTreeSet::new();
        let mut writes = BTreeSet::new();
        let mut define_stmts = Vec::new();
        let mut exec_body = Vec::new();

        for s in &extra_define_stmts {
            self.collect_stmt_io(s, &local_names, &mut reads, &mut writes);
        }
        define_stmts.append(&mut extra_define_stmts);

        for s in stmts {
            match s {
                Stmt::Define(decl) => {
                    for binding in &decl.bindings {
                        local_names.insert(binding.name.clone());
                        init_vars.push(IrVarDecl {
                            path: format!("{block_prefix}.{}", binding.name),
                            name: binding.name.clone(),
                            visibility: decl.visibility,
                            is_const: decl.is_const,
                            is_strict: false,
                            explicit_type: binding.type_hint.as_ref().map(|t| t.join(".")),
                            inferred_type: infer_binding_type(binding),
                            init_literal: None,
                            init_expr: None,
                        });
                        if let Some(init_expr) = &binding.init {
                            self.collect_expr_io(init_expr, &local_names, &mut reads, &mut writes);
                            define_stmts.push(Stmt::Expr {
                                expr: Expr {
                                    kind: ExprKind::Assign {
                                        op: AssignOp::Assign,
                                        target: Box::new(Expr {
                                            kind: ExprKind::Ident(binding.name.clone()),
                                            span: binding.span,
                                        }),
                                        value: Box::new(init_expr.clone()),
                                    },
                                    span: binding.span,
                                },
                                span: binding.span,
                            });
                        }
                    }
                }
                Stmt::VarDecl(decl) => {
                    for binding in &decl.bindings {
                        local_names.insert(binding.name.clone());
                        let var_path = format!("{block_prefix}.{}", binding.name);
                        if decl.is_strict {
                            self.strict_vars.insert(var_path.clone());
                        }
                        init_vars.push(IrVarDecl {
                            path: var_path,
                            name: binding.name.clone(),
                            visibility: decl.visibility,
                            is_const: decl.is_const,
                            is_strict: decl.is_strict,
                            explicit_type: binding.type_hint.as_ref().map(|t| t.join(".")),
                            inferred_type: infer_binding_type(binding),
                            init_literal: None,
                            init_expr: None,
                        });
                        if let Some(init_expr) = &binding.init {
                            self.collect_expr_io(init_expr, &local_names, &mut reads, &mut writes);
                            exec_body.push(Stmt::Expr {
                                expr: Expr {
                                    kind: ExprKind::Assign {
                                        op: AssignOp::Assign,
                                        target: Box::new(Expr {
                                            kind: ExprKind::Ident(binding.name.clone()),
                                            span: binding.span,
                                        }),
                                        value: Box::new(init_expr.clone()),
                                    },
                                    span: binding.span,
                                },
                                span: binding.span,
                            });
                        }
                    }
                }
                Stmt::Condition { expr, span } => {
                    // Keep `condition` in its exact position so multiple conditions at any
                    // point in the loop body are evaluated in order (false => break).
                    self.collect_expr_io(expr, &local_names, &mut reads, &mut writes);
                    exec_body.push(Stmt::Condition {
                        expr: expr.clone(),
                        span: *span,
                    });
                }
                other => {
                    exec_body.push(other.clone());
                }
            }
        }

        for s in &exec_body {
            self.collect_stmt_io(s, &local_names, &mut reads, &mut writes);
        }

        self.push_block(
            id,
            label,
            modifiers,
            true,
            init_vars,
            reads,
            writes,
            exec_body,
        );
        if let Some(block) = self.blocks.last_mut() {
            block.define_stmts = define_stmts;
        }
    }

    fn collect_block_stmts(
        &mut self,
        stmts: &[Stmt],
        block_prefix: &str,
        local_names: &mut BTreeSet<String>,
        init_vars: &mut Vec<IrVarDecl>,
        reads: &mut BTreeSet<String>,
        writes: &mut BTreeSet<String>,
    ) -> Vec<Stmt> {
        let mut exec = Vec::new();
        for s in stmts {
            match s {
                Stmt::VarDecl(decl) | Stmt::Define(decl) => {
                    for binding in &decl.bindings {
                        local_names.insert(binding.name.clone());
                        let var_path = format!("{block_prefix}.{}", binding.name);
                        if decl.is_strict {
                            self.strict_vars.insert(var_path.clone());
                        }
                        init_vars.push(IrVarDecl {
                            path: var_path,
                            name: binding.name.clone(),
                            visibility: decl.visibility,
                            is_const: decl.is_const,
                            is_strict: decl.is_strict,
                            explicit_type: binding.type_hint.as_ref().map(|t| t.join(".")),
                            inferred_type: infer_binding_type(binding),
                            init_literal: None,
                            init_expr: None,
                        });
                        if let Some(init_expr) = &binding.init {
                            self.collect_expr_io(init_expr, local_names, reads, writes);
                        }
                    }
                    exec.push(s.clone());
                }
                other => {
                    self.collect_stmt_io(other, local_names, reads, writes);
                    exec.push(other.clone());
                }
            }
        }
        exec
    }

    fn collect_stmt_io(
        &self,
        stmt: &Stmt,
        local_names: &BTreeSet<String>,
        reads: &mut BTreeSet<String>,
        writes: &mut BTreeSet<String>,
    ) {
        let mut scoped_locals = local_names.clone();
        self.collect_stmt_io_scoped(stmt, &mut scoped_locals, reads, writes);
    }

    fn collect_stmt_list_io(
        &self,
        stmts: &[Stmt],
        parent_locals: &BTreeSet<String>,
        reads: &mut BTreeSet<String>,
        writes: &mut BTreeSet<String>,
    ) {
        let mut scoped_locals = parent_locals.clone();
        for s in stmts {
            self.collect_stmt_io_scoped(s, &mut scoped_locals, reads, writes);
        }
    }

    /// Exhaustively collects external `[in]` / `[out]` paths for any nested statement,
    /// maintaining child-scope `local_names` so inner `var` / `define` / `for` / `foreach`
    /// bindings are tracked accurately (Issue #26).
    fn collect_stmt_io_scoped(
        &self,
        stmt: &Stmt,
        local_names: &mut BTreeSet<String>,
        reads: &mut BTreeSet<String>,
        writes: &mut BTreeSet<String>,
    ) {
        match stmt {
            Stmt::VarDecl(decl) | Stmt::Define(decl) => {
                for b in &decl.bindings {
                    if let Some(init_expr) = &b.init {
                        self.collect_expr_io(init_expr, local_names, reads, writes);
                    }
                    if !b.name.contains('.') {
                        local_names.insert(b.name.clone());
                    }
                }
            }
            Stmt::Expr { expr, .. } | Stmt::Condition { expr, .. } => {
                self.collect_expr_io(expr, local_names, reads, writes);
            }
            Stmt::Return { value, .. } => {
                if let Some(expr) = value {
                    self.collect_expr_io(expr, local_names, reads, writes);
                }
            }
            Stmt::Bail { args, .. } => {
                for expr in args {
                    self.collect_expr_io(expr, local_names, reads, writes);
                }
            }
            Stmt::Switch {
                expr,
                cases,
                default,
                ..
            } => {
                self.collect_expr_io(expr, local_names, reads, writes);
                for case in cases {
                    for label in &case.labels {
                        if let CaseLabel::ConstPath(parts) = label {
                            if let Some(path) = self.resolve_ident_chain(parts, local_names) {
                                reads.insert(path);
                            }
                        }
                    }
                    self.collect_stmt_list_io(&case.body, local_names, reads, writes);
                }
                if let Some(def) = default {
                    self.collect_stmt_list_io(def, local_names, reads, writes);
                }
            }
            Stmt::Block { stmts, .. } | Stmt::Loop { body: stmts, .. } => {
                self.collect_stmt_list_io(stmts, local_names, reads, writes);
            }
            Stmt::TryRecover {
                retries,
                body,
                err_var,
                recover_body,
                ..
            } => {
                if let Some(r) = retries {
                    self.collect_expr_io(r, local_names, reads, writes);
                }
                self.collect_stmt_list_io(body, local_names, reads, writes);
                if let Some(rbody) = recover_body {
                    let mut r_locals = local_names.clone();
                    if let Some(ev) = err_var {
                        r_locals.insert(ev.clone());
                    }
                    self.collect_stmt_list_io(rbody, &r_locals, reads, writes);
                }
            }
            Stmt::While {
                condition, body, ..
            }
            | Stmt::DoWhile {
                condition, body, ..
            } => {
                self.collect_expr_io(condition, local_names, reads, writes);
                self.collect_stmt_list_io(body, local_names, reads, writes);
            }
            Stmt::For {
                init,
                condition,
                post,
                body,
                ..
            } => {
                let mut for_locals = local_names.clone();
                match init {
                    ForInit::VarDecl(decl) => {
                        for b in &decl.bindings {
                            if let Some(init_expr) = &b.init {
                                self.collect_expr_io(init_expr, &for_locals, reads, writes);
                            }
                            if !b.name.contains('.') {
                                for_locals.insert(b.name.clone());
                            }
                        }
                    }
                    ForInit::Expr(expr) => {
                        self.collect_expr_io(expr, &for_locals, reads, writes);
                    }
                    ForInit::Empty => {}
                }
                if let Some(cond) = condition {
                    self.collect_expr_io(cond, &for_locals, reads, writes);
                }
                if let Some(p) = post {
                    self.collect_expr_io(p, &for_locals, reads, writes);
                }
                self.collect_stmt_list_io(body, &for_locals, reads, writes);
            }
            Stmt::Include { name, path, .. } => {
                let full_target = self.resolve_include_target_path(name);
                self.note_include(path, &full_target);
                if name.len() > 1 {
                    let parent = name[..name.len() - 1].join(".");
                    let parent_full = self
                        .declared_boundaries
                        .get(&parent)
                        .cloned()
                        .unwrap_or_else(|| {
                            self.resolve_include_target_path(&name[..name.len() - 1])
                        });
                    reads.insert(parent_full.clone());
                    writes.insert(parent_full);
                }
                writes.insert(full_target);
            }
            Stmt::ForEach {
                ident,
                iterable,
                body,
                ..
            } => {
                self.collect_expr_io(iterable, local_names, reads, writes);
                let mut fe_locals = local_names.clone();
                fe_locals.insert(ident.clone());
                self.collect_stmt_list_io(body, &fe_locals, reads, writes);
            }
            Stmt::If {
                condition,
                then_body,
                else_ifs,
                else_body,
                ..
            } => {
                self.collect_expr_io(condition, local_names, reads, writes);
                self.collect_stmt_list_io(then_body, local_names, reads, writes);
                for (c, b) in else_ifs {
                    self.collect_expr_io(c, local_names, reads, writes);
                    self.collect_stmt_list_io(b, local_names, reads, writes);
                }
                if let Some(eb) = else_body {
                    self.collect_stmt_list_io(eb, local_names, reads, writes);
                }
            }
            Stmt::Use { .. } | Stmt::Break(_) | Stmt::Continue(_) | Stmt::Empty(_) => {}
        }
    }

    fn collect_expr_io(
        &self,
        expr: &Expr,
        local_names: &BTreeSet<String>,
        reads: &mut BTreeSet<String>,
        writes: &mut BTreeSet<String>,
    ) {
        match &expr.kind {
            ExprKind::Literal(_) => {}
            ExprKind::Ident(name) => {
                if !local_names.contains(name) {
                    reads.insert(self.resolve_symbol(name));
                }
            }
            ExprKind::Member { .. } => {
                if let Some(parts) = extract_member_chain(expr) {
                    if !local_names.contains(&parts[0]) {
                        if let Some(expanded) = self.expand_declared_boundary_chain(&parts) {
                            reads.insert(expanded);
                        } else {
                            reads.insert(self.expand_this_path(&parts.join(".")));
                        }
                    }
                }
            }
            ExprKind::Assign { op, target, value } => {
                if let Some(path) = self.resolve_lvalue(target, local_names) {
                    writes.insert(path.clone());
                    if *op != AssignOp::Assign {
                        reads.insert(path);
                    }
                }
                self.collect_expr_io(value, local_names, reads, writes);
            }
            ExprKind::Binary { op, left, right } => {
                // Stream operator `<<` mutates its left-most stream target (e.g. `stdout << ...`)
                if *op == BinaryOp::StreamOut {
                    if let Some(stream_target) = self.resolve_stream_root(left, local_names) {
                        writes.insert(stream_target);
                    }
                }
                // Pipeline `val >> stream` mutates a streamable target (e.g. `stdout`, `stderr`, or a boundary)
                if *op == BinaryOp::Pipe {
                    if let ExprKind::Ident(name) = &right.kind {
                        if matches!(name.as_str(), "stdout" | "stderr")
                            || self.declared_boundaries.contains_key(name)
                        {
                            if let Some(p) = self.resolve_lvalue(right, local_names) {
                                writes.insert(p);
                            }
                        }
                    }
                }
                self.collect_expr_io(left, local_names, reads, writes);
                self.collect_expr_io(right, local_names, reads, writes);
            }
            ExprKind::Unary { expr: inner, .. } => {
                self.collect_expr_io(inner, local_names, reads, writes);
            }
            ExprKind::Index { target, index } => {
                self.collect_expr_io(target, local_names, reads, writes);
                self.collect_expr_io(index, local_names, reads, writes);
            }
            ExprKind::Call { callee, args } => {
                self.collect_expr_io(callee, local_names, reads, writes);
                for arg in args {
                    self.collect_expr_io(arg, local_names, reads, writes);
                    if let ExprKind::Ident(fn_name) = &arg.kind {
                        if !local_names.contains(fn_name) && !self.script_vars.contains_key(fn_name)
                        {
                            if let Some(func) = self.script_funcs.get(fn_name).cloned() {
                                let mut visited = BTreeSet::new();
                                visited.insert(format!("fn:{fn_name}"));
                                self.collect_func_body_io(
                                    &func,
                                    None,
                                    None,
                                    reads,
                                    writes,
                                    &mut visited,
                                );
                            }
                        }
                    }
                }
                if let ExprKind::Ident(fn_name) = &callee.kind {
                    if !local_names.contains(fn_name) {
                        if let Some(func) = self.script_funcs.get(fn_name).cloned() {
                            let mut visited = BTreeSet::new();
                            visited.insert(format!("fn:{fn_name}"));
                            self.collect_func_body_io(&func, None, None, reads, writes, &mut visited);
                        }
                    }
                }
            }
            ExprKind::Message {
                target,
                qualifier,
                selector,
                args,
            } => {
                self.collect_expr_io(target, local_names, reads, writes);
                for arg in args {
                    self.collect_expr_io(arg, local_names, reads, writes);
                    if let ExprKind::Ident(fn_name) = &arg.kind {
                        if !local_names.contains(fn_name) && !self.script_vars.contains_key(fn_name)
                        {
                            if let Some(func) = self.script_funcs.get(fn_name).cloned() {
                                let mut visited = BTreeSet::new();
                                visited.insert(format!("fn:{fn_name}"));
                                self.collect_func_body_io(
                                    &func,
                                    None,
                                    None,
                                    reads,
                                    writes,
                                    &mut visited,
                                );
                            }
                        }
                    }
                }
                if let Some(target_path) = self.resolve_lvalue(target, local_names) {
                    self.collect_message_effect(
                        &target_path,
                        qualifier.as_deref(),
                        selector,
                        args,
                        reads,
                        writes,
                        &mut BTreeSet::new(),
                    );
                }
            }
            ExprKind::Array(elems) => {
                for e in elems {
                    self.collect_expr_io(e, local_names, reads, writes);
                }
            }
            ExprKind::PipeRecover {
                expr,
                err_var,
                recover_body,
            } => {
                self.collect_expr_io(expr, local_names, reads, writes);
                let mut r_locals = local_names.clone();
                if let Some(ev) = err_var {
                    r_locals.insert(ev.clone());
                }
                for s in recover_body {
                    self.collect_stmt_io(s, &r_locals, reads, writes);
                }
            }
            ExprKind::Lambda {
                captures,
                params,
                body,
                ..
            } => {
                // Explicit captures are snapshot inputs to the enclosing block (ADR-020).
                let mut l_locals = local_names.clone();
                for cap in captures {
                    if let Some(p) = self.resolve_ident_chain(cap, local_names) {
                        reads.insert(p);
                    }
                    if let Some(last) = cap.last() {
                        l_locals.insert(last.clone());
                    }
                }
                for p in params {
                    l_locals.insert(p.name.clone());
                }
                for s in body {
                    self.collect_stmt_io(s, &l_locals, reads, writes);
                }
            }
        }
    }

    fn resolve_ident_chain(
        &self,
        parts: &[String],
        local_names: &BTreeSet<String>,
    ) -> Option<String> {
        let first = parts.first()?;
        if local_names.contains(first) {
            return None;
        }
        if parts.len() == 1 {
            Some(self.resolve_symbol(first))
        } else {
            let full = parts.join(".");
            if let Some(p) = self.script_vars.get(&full) {
                Some(p.clone())
            } else if let Some(expanded) = self.expand_declared_boundary_chain(parts) {
                Some(expanded)
            } else {
                Some(full)
            }
        }
    }

    fn resolve_lvalue(&self, expr: &Expr, local_names: &BTreeSet<String>) -> Option<String> {
        match &expr.kind {
            ExprKind::Ident(name) => {
                if local_names.contains(name) {
                    None
                } else {
                    Some(self.resolve_symbol(name))
                }
            }
            ExprKind::Member { .. } => {
                let parts = extract_member_chain(expr)?;
                if local_names.contains(&parts[0]) {
                    None
                } else if let Some(expanded) = self.expand_declared_boundary_chain(&parts) {
                    Some(expanded)
                } else {
                    Some(self.expand_this_path(&parts.join(".")))
                }
            }
            ExprKind::Index { target, .. } => self.resolve_lvalue(target, local_names),
            _ => None,
        }
    }

    fn resolve_stream_root(&self, expr: &Expr, local_names: &BTreeSet<String>) -> Option<String> {
        match &expr.kind {
            ExprKind::Binary {
                op: BinaryOp::StreamOut,
                left,
                ..
            } => self.resolve_stream_root(left, local_names),
            _ => self.resolve_lvalue(expr, local_names),
        }
    }

    fn resolve_symbol(&self, name: &str) -> String {
        if let Some(path) = self.script_vars.get(name) {
            return path.clone();
        }
        if let Some(full) = self.declared_boundaries.get(name) {
            return full.clone();
        }
        format!("{}.{name}", self.script_prefix())
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_message_effect(
        &self,
        target_path: &str,
        qualifier: Option<&[String]>,
        selector: &str,
        args: &[Expr],
        reads: &mut BTreeSet<String>,
        writes: &mut BTreeSet<String>,
        visited: &mut BTreeSet<String>,
    ) {
        // Layer B: Static body analysis for L1 module-scoped funcs defined in this script
        if qualifier.is_none() {
            if let Some(func) = self
                .module_funcs
                .get(&(target_path.to_string(), selector.to_string()))
                .cloned()
            {
                let key = format!("L1:{target_path}:{selector}");
                if visited.insert(key) {
                    self.collect_func_body_io(
                        &func,
                        Some(target_path),
                        None,
                        reads,
                        writes,
                        visited,
                    );
                }
                return;
            }
            // Layer B: Static body analysis for L2/L3 standalone generic `func<T>` in this script
            if let Some(func) = self.script_funcs.get(selector).cloned() {
                if let Some(alias) = func.target_param.clone() {
                    let key = format!("L3:{target_path}:{selector}");
                    if visited.insert(key) {
                        self.collect_func_body_io(
                            &func,
                            None,
                            Some((&alias, target_path)),
                            reads,
                            writes,
                            visited,
                        );
                    }
                    return;
                }
            }
        }

        // Issue #29: Model filesystem side effects of `:serialize` (file output) and `:restore` (file input)
        // on the shared `muton.fs` virtual boundary so Promise DAG tracks RAW/WAW/WAR dependencies.
        let is_serializable_ns = qualifier.is_none()
            || qualifier
                .map(|q| q.len() == 2 && q[0] == "muton" && q[1] == "serializable")
                .unwrap_or(false);
        if is_serializable_ns {
            if selector == "serialize" && serialize_may_write_file(args) {
                reads.insert(target_path.to_string());
                writes.insert("muton.fs".to_string());
                return;
            }
            if selector == "restore" {
                reads.insert(target_path.to_string());
                writes.insert(target_path.to_string());
                reads.insert("muton.fs".to_string());
                return;
            }
        }

        // Layer A: Conservative default for external / imported / L5 / plugin messages.
        // Known pure read-only L5 primitives and pure native namespaces stay read-only to preserve parallelism.
        if is_pure_readonly_message(target_path, qualifier, selector) {
            reads.insert(target_path.to_string());
        } else {
            reads.insert(target_path.to_string());
            writes.insert(target_path.to_string());
        }
    }

    fn collect_func_body_io(
        &self,
        func: &FuncDecl,
        module_scope: Option<&str>,
        target_alias: Option<(&str, &str)>,
        reads: &mut BTreeSet<String>,
        writes: &mut BTreeSet<String>,
        visited: &mut BTreeSet<String>,
    ) {
        let mut local_names: BTreeSet<String> =
            func.params.iter().map(|p| p.name.clone()).collect();
        for stmt in &func.body {
            self.collect_func_stmt_io(
                stmt,
                module_scope,
                target_alias,
                &mut local_names,
                reads,
                writes,
                visited,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_func_stmt_io(
        &self,
        stmt: &Stmt,
        module_scope: Option<&str>,
        target_alias: Option<(&str, &str)>,
        local_names: &mut BTreeSet<String>,
        reads: &mut BTreeSet<String>,
        writes: &mut BTreeSet<String>,
        visited: &mut BTreeSet<String>,
    ) {
        match stmt {
            // The namespace is local to the func, so only the exit matters to other blocks.
            Stmt::Include { path, .. } if (self.include_may_exit)(path) => {
                writes.insert(EXIT_BOUNDARY.to_string());
            }
            Stmt::VarDecl(decl) | Stmt::Define(decl) => {
                for b in &decl.bindings {
                    if let Some(init) = &b.init {
                        self.collect_func_expr_io(
                            init,
                            module_scope,
                            target_alias,
                            local_names,
                            reads,
                            writes,
                            visited,
                        );
                    }
                    if !b.name.contains('.') {
                        local_names.insert(b.name.clone());
                    }
                }
            }
            Stmt::Expr { expr, .. } | Stmt::Condition { expr, .. } => {
                self.collect_func_expr_io(
                    expr,
                    module_scope,
                    target_alias,
                    local_names,
                    reads,
                    writes,
                    visited,
                );
            }
            Stmt::Return {
                value: Some(expr), ..
            } => {
                self.collect_func_expr_io(
                    expr,
                    module_scope,
                    target_alias,
                    local_names,
                    reads,
                    writes,
                    visited,
                );
            }
            Stmt::Bail { args, .. } => {
                for e in args {
                    self.collect_func_expr_io(
                        e,
                        module_scope,
                        target_alias,
                        local_names,
                        reads,
                        writes,
                        visited,
                    );
                }
            }
            Stmt::Block { stmts, .. } | Stmt::Loop { body: stmts, .. } => {
                let mut inner_locals = local_names.clone();
                for s in stmts {
                    self.collect_func_stmt_io(
                        s,
                        module_scope,
                        target_alias,
                        &mut inner_locals,
                        reads,
                        writes,
                        visited,
                    );
                }
            }
            Stmt::If {
                condition,
                then_body,
                else_ifs,
                else_body,
                ..
            } => {
                self.collect_func_expr_io(
                    condition,
                    module_scope,
                    target_alias,
                    local_names,
                    reads,
                    writes,
                    visited,
                );
                let mut tl = local_names.clone();
                for s in then_body {
                    self.collect_func_stmt_io(
                        s,
                        module_scope,
                        target_alias,
                        &mut tl,
                        reads,
                        writes,
                        visited,
                    );
                }
                for (c, b) in else_ifs {
                    self.collect_func_expr_io(
                        c,
                        module_scope,
                        target_alias,
                        local_names,
                        reads,
                        writes,
                        visited,
                    );
                    let mut el = local_names.clone();
                    for s in b {
                        self.collect_func_stmt_io(
                            s,
                            module_scope,
                            target_alias,
                            &mut el,
                            reads,
                            writes,
                            visited,
                        );
                    }
                }
                if let Some(eb) = else_body {
                    let mut el = local_names.clone();
                    for s in eb {
                        self.collect_func_stmt_io(
                            s,
                            module_scope,
                            target_alias,
                            &mut el,
                            reads,
                            writes,
                            visited,
                        );
                    }
                }
            }
            Stmt::While {
                condition, body, ..
            }
            | Stmt::DoWhile {
                condition, body, ..
            } => {
                self.collect_func_expr_io(
                    condition,
                    module_scope,
                    target_alias,
                    local_names,
                    reads,
                    writes,
                    visited,
                );
                let mut il = local_names.clone();
                for s in body {
                    self.collect_func_stmt_io(
                        s,
                        module_scope,
                        target_alias,
                        &mut il,
                        reads,
                        writes,
                        visited,
                    );
                }
            }
            Stmt::For {
                init,
                condition,
                post,
                body,
                ..
            } => {
                let mut il = local_names.clone();
                match init {
                    ForInit::VarDecl(vd) => {
                        self.collect_func_stmt_io(
                            &Stmt::VarDecl(vd.clone()),
                            module_scope,
                            target_alias,
                            &mut il,
                            reads,
                            writes,
                            visited,
                        );
                    }
                    ForInit::Expr(e) => {
                        self.collect_func_expr_io(
                            e,
                            module_scope,
                            target_alias,
                            &il,
                            reads,
                            writes,
                            visited,
                        );
                    }
                    ForInit::Empty => {}
                }
                if let Some(c) = condition {
                    self.collect_func_expr_io(
                        c,
                        module_scope,
                        target_alias,
                        &il,
                        reads,
                        writes,
                        visited,
                    );
                }
                if let Some(p) = post {
                    self.collect_func_expr_io(
                        p,
                        module_scope,
                        target_alias,
                        &il,
                        reads,
                        writes,
                        visited,
                    );
                }
                for s in body {
                    self.collect_func_stmt_io(
                        s,
                        module_scope,
                        target_alias,
                        &mut il,
                        reads,
                        writes,
                        visited,
                    );
                }
            }
            Stmt::ForEach {
                ident,
                iterable,
                body,
                ..
            } => {
                self.collect_func_expr_io(
                    iterable,
                    module_scope,
                    target_alias,
                    local_names,
                    reads,
                    writes,
                    visited,
                );
                let mut il = local_names.clone();
                il.insert(ident.clone());
                for s in body {
                    self.collect_func_stmt_io(
                        s,
                        module_scope,
                        target_alias,
                        &mut il,
                        reads,
                        writes,
                        visited,
                    );
                }
            }
            Stmt::Switch {
                expr,
                cases,
                default,
                ..
            } => {
                self.collect_func_expr_io(
                    expr,
                    module_scope,
                    target_alias,
                    local_names,
                    reads,
                    writes,
                    visited,
                );
                for case in cases {
                    let mut il = local_names.clone();
                    for s in &case.body {
                        self.collect_func_stmt_io(
                            s,
                            module_scope,
                            target_alias,
                            &mut il,
                            reads,
                            writes,
                            visited,
                        );
                    }
                }
                if let Some(def) = default {
                    let mut il = local_names.clone();
                    for s in def {
                        self.collect_func_stmt_io(
                            s,
                            module_scope,
                            target_alias,
                            &mut il,
                            reads,
                            writes,
                            visited,
                        );
                    }
                }
            }
            Stmt::TryRecover {
                retries,
                body,
                err_var,
                recover_body,
                ..
            } => {
                if let Some(r) = retries {
                    self.collect_func_expr_io(
                        r,
                        module_scope,
                        target_alias,
                        local_names,
                        reads,
                        writes,
                        visited,
                    );
                }
                let mut bl = local_names.clone();
                for s in body {
                    self.collect_func_stmt_io(
                        s,
                        module_scope,
                        target_alias,
                        &mut bl,
                        reads,
                        writes,
                        visited,
                    );
                }
                if let Some(rb) = recover_body {
                    let mut rl = local_names.clone();
                    if let Some(ev) = err_var {
                        rl.insert(ev.clone());
                    }
                    for s in rb {
                        self.collect_func_stmt_io(
                            s,
                            module_scope,
                            target_alias,
                            &mut rl,
                            reads,
                            writes,
                            visited,
                        );
                    }
                }
            }
            _ => {}
        }
    }

    fn resolve_func_lvalue(
        &self,
        expr: &Expr,
        module_scope: Option<&str>,
        target_alias: Option<(&str, &str)>,
        local_names: &BTreeSet<String>,
    ) -> Option<String> {
        match &expr.kind {
            ExprKind::Ident(name) => {
                if local_names.contains(name) {
                    return None;
                }
                if let Some((alias, bound)) = target_alias {
                    if name == alias {
                        return Some(bound.to_string());
                    }
                }
                if let Some(full) = self.declared_boundaries.get(name) {
                    return Some(full.clone());
                }
                if let Some(scope) = module_scope {
                    let member_path = format!("{scope}.{name}");
                    if self.module_members.contains(&member_path)
                        || !self.script_vars.contains_key(name)
                    {
                        return Some(member_path);
                    }
                }
                Some(self.resolve_symbol(name))
            }
            ExprKind::Member { .. } => {
                let parts = extract_member_chain(expr)?;
                if local_names.contains(&parts[0]) {
                    return None;
                }
                if let Some((alias, bound)) = target_alias {
                    if parts[0] == alias {
                        return if parts.len() == 1 {
                            Some(bound.to_string())
                        } else {
                            Some(format!("{bound}.{}", parts[1..].join(".")))
                        };
                    }
                }
                if let Some(expanded) = self.expand_declared_boundary_chain(&parts) {
                    return Some(expanded);
                }
                if let Some(scope) = module_scope {
                    return Some(format!("{scope}.{}", parts.join(".")));
                }
                Some(self.expand_this_path(&parts.join(".")))
            }
            ExprKind::Index { target, .. } => {
                self.resolve_func_lvalue(target, module_scope, target_alias, local_names)
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_func_expr_io(
        &self,
        expr: &Expr,
        module_scope: Option<&str>,
        target_alias: Option<(&str, &str)>,
        local_names: &BTreeSet<String>,
        reads: &mut BTreeSet<String>,
        writes: &mut BTreeSet<String>,
        visited: &mut BTreeSet<String>,
    ) {
        match &expr.kind {
            ExprKind::Literal(_) => {}
            ExprKind::Ident(_) | ExprKind::Member { .. } => {
                if let Some(p) =
                    self.resolve_func_lvalue(expr, module_scope, target_alias, local_names)
                {
                    reads.insert(p);
                }
            }
            ExprKind::Assign { op, target, value } => {
                if let Some(p) =
                    self.resolve_func_lvalue(target, module_scope, target_alias, local_names)
                {
                    writes.insert(p.clone());
                    if *op != AssignOp::Assign {
                        reads.insert(p);
                    }
                }
                self.collect_func_expr_io(
                    value,
                    module_scope,
                    target_alias,
                    local_names,
                    reads,
                    writes,
                    visited,
                );
            }
            ExprKind::Binary { op, left, right } => {
                if *op == BinaryOp::StreamOut {
                    if let Some(p) =
                        self.resolve_func_lvalue(left, module_scope, target_alias, local_names)
                    {
                        writes.insert(p);
                    }
                }
                self.collect_func_expr_io(
                    left,
                    module_scope,
                    target_alias,
                    local_names,
                    reads,
                    writes,
                    visited,
                );
                self.collect_func_expr_io(
                    right,
                    module_scope,
                    target_alias,
                    local_names,
                    reads,
                    writes,
                    visited,
                );
            }
            ExprKind::Unary { expr: inner, .. } => {
                self.collect_func_expr_io(
                    inner,
                    module_scope,
                    target_alias,
                    local_names,
                    reads,
                    writes,
                    visited,
                );
            }
            ExprKind::Index { target, index } => {
                self.collect_func_expr_io(
                    target,
                    module_scope,
                    target_alias,
                    local_names,
                    reads,
                    writes,
                    visited,
                );
                self.collect_func_expr_io(
                    index,
                    module_scope,
                    target_alias,
                    local_names,
                    reads,
                    writes,
                    visited,
                );
            }
            ExprKind::Call { callee, args } => {
                for a in args {
                    self.collect_func_expr_io(
                        a,
                        module_scope,
                        target_alias,
                        local_names,
                        reads,
                        writes,
                        visited,
                    );
                    if let ExprKind::Ident(fn_name) = &a.kind {
                        if !local_names.contains(fn_name) && !self.script_vars.contains_key(fn_name)
                        {
                            if let Some(f) = self.script_funcs.get(fn_name).cloned() {
                                let key = format!("fn:{fn_name}");
                                if visited.insert(key) {
                                    self.collect_func_body_io(&f, None, None, reads, writes, visited);
                                }
                            }
                        }
                    }
                }
                if let ExprKind::Ident(fn_name) = &callee.kind {
                    if !local_names.contains(fn_name) {
                        if let Some(scope) = module_scope {
                            if let Some(f) = self
                                .module_funcs
                                .get(&(scope.to_string(), fn_name.clone()))
                                .cloned()
                            {
                                let key = format!("L1:{scope}:{fn_name}");
                                if visited.insert(key) {
                                    self.collect_func_body_io(
                                        &f,
                                        Some(scope),
                                        None,
                                        reads,
                                        writes,
                                        visited,
                                    );
                                }
                                return;
                            }
                        }
                        if let Some(f) = self.script_funcs.get(fn_name).cloned() {
                            let key = format!("fn:{fn_name}");
                            if visited.insert(key) {
                                self.collect_func_body_io(&f, None, None, reads, writes, visited);
                            }
                        }
                    }
                }
            }
            ExprKind::Message {
                target,
                qualifier,
                selector,
                args,
            } => {
                for a in args {
                    self.collect_func_expr_io(
                        a,
                        module_scope,
                        target_alias,
                        local_names,
                        reads,
                        writes,
                        visited,
                    );
                    if let ExprKind::Ident(fn_name) = &a.kind {
                        if !local_names.contains(fn_name) && !self.script_vars.contains_key(fn_name)
                        {
                            if let Some(f) = self.script_funcs.get(fn_name).cloned() {
                                let key = format!("fn:{fn_name}");
                                if visited.insert(key) {
                                    self.collect_func_body_io(&f, None, None, reads, writes, visited);
                                }
                            }
                        }
                    }
                }
                if let Some(tp) =
                    self.resolve_func_lvalue(target, module_scope, target_alias, local_names)
                {
                    self.collect_message_effect(
                        &tp,
                        qualifier.as_deref(),
                        selector,
                        args,
                        reads,
                        writes,
                        visited,
                    );
                }
            }
            ExprKind::Array(elems) => {
                for e in elems {
                    self.collect_func_expr_io(
                        e,
                        module_scope,
                        target_alias,
                        local_names,
                        reads,
                        writes,
                        visited,
                    );
                }
            }
            ExprKind::PipeRecover {
                expr,
                err_var,
                recover_body,
            } => {
                self.collect_func_expr_io(
                    expr,
                    module_scope,
                    target_alias,
                    local_names,
                    reads,
                    writes,
                    visited,
                );
                let mut rl = local_names.clone();
                if let Some(ev) = err_var {
                    rl.insert(ev.clone());
                }
                for s in recover_body {
                    self.collect_func_stmt_io(
                        s,
                        module_scope,
                        target_alias,
                        &mut rl,
                        reads,
                        writes,
                        visited,
                    );
                }
            }
            ExprKind::Lambda {
                captures,
                params,
                body,
                ..
            } => {
                let mut ll = local_names.clone();
                for cap in captures {
                    let cap_expr = path_to_expr(&cap.join("."), Span::new(0, 0, 0, 0));
                    self.collect_func_expr_io(
                        &cap_expr,
                        module_scope,
                        target_alias,
                        local_names,
                        reads,
                        writes,
                        visited,
                    );
                    if let Some(last) = cap.last() {
                        ll.insert(last.clone());
                    }
                }
                for p in params {
                    ll.insert(p.name.clone());
                }
                for s in body {
                    self.collect_func_stmt_io(
                        s,
                        module_scope,
                        target_alias,
                        &mut ll,
                        reads,
                        writes,
                        visited,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_block(
        &mut self,
        id: usize,
        label: String,
        modifiers: BlockModifiers,
        is_loop: bool,
        init_vars: Vec<IrVarDecl>,
        reads: BTreeSet<String>,
        writes: BTreeSet<String>,
        body: Vec<Stmt>,
    ) {
        let mut lock_map: BTreeMap<String, (bool, LockMode)> = BTreeMap::new();

        let resolve_target = |p: &String, block_warding: Option<SpaceKind>| -> (String, bool) {
            let parent = parent_boundary(p);
            let use_warding = match block_warding {
                Some(SpaceKind::Warding) => true,
                Some(SpaceKind::Unwarded) => false,
                None => !self.per_var_spaces.contains(&parent),
            };
            if use_warding {
                (parent, true)
            } else {
                (p.clone(), false)
            }
        };

        let mut warded_write_parents = BTreeSet::new();
        for p in &writes {
            let (target, warding) = resolve_target(p, modifiers.warding);
            if warding {
                warded_write_parents.insert(target.clone());
            }
            lock_map.insert(target, (warding, LockMode::Write));
        }
        // ADR-018: Any read or write to a known `strict var` requires an exclusive lock on that
        // variable (with parent intention lock), unless its parent boundary is already exclusively
        // write-locked by this same block (avoids self-deadlock between intention and exclusive write).
        for p in reads.iter().chain(writes.iter()) {
            if self.strict_vars.contains(p) {
                let parent = parent_boundary(p);
                if !warded_write_parents.contains(&parent) {
                    lock_map.insert(p.clone(), (false, LockMode::Strict));
                }
            }
        }

        let lock_targets: Vec<LockTarget> = lock_map
            .into_iter()
            .map(|(target_path, (warding, mode))| LockTarget {
                target_path,
                warding,
                mode,
            })
            .collect();

        let mut dynamic_bases = BTreeSet::new();
        self.collect_dynamic_bases_stmts(&body, &mut dynamic_bases);

        // Build Promise DAG dependencies from prior writers (RAW/WAW), prior readers (WAR),
        // and strict locks, accounting for parent/child boundary containment (`paths_overlap`).
        let mut deps = BTreeSet::new();
        for p in reads.iter().chain(writes.iter()) {
            for (writer_path, &prev) in &self.last_writer {
                if prev != id && paths_overlap(p, writer_path) {
                    deps.insert(prev);
                }
            }
            let boundary = parent_boundary(p);
            for (strict_path, &prev) in &self.last_strict {
                if prev != id
                    && (paths_overlap(p, strict_path) || paths_overlap(&boundary, strict_path))
                {
                    deps.insert(prev);
                }
            }
        }
        // WAR (Write-After-Read): writers must wait for all overlapping prior readers to complete
        for p in &writes {
            for (reader_path, reader_ids) in &self.last_reader {
                if paths_overlap(p, reader_path) {
                    for &prev in reader_ids {
                        if prev != id {
                            deps.insert(prev);
                        }
                    }
                }
            }
        }

        if let Some(prev) = self.last_exit {
            if prev != id {
                deps.insert(prev);
            }
        }
        let may_exit = writes.contains(EXIT_BOUNDARY)
            || self
                .exiting_includes
                .borrow()
                .iter()
                .any(|t| reads.iter().chain(&writes).any(|p| paths_overlap(p, t)));
        if may_exit {
            self.last_exit = Some(id);
        }

        for p in &writes {
            // Clear reader sets subsumed by this new write
            let overlapped_readers: Vec<String> = self
                .last_reader
                .keys()
                .filter(|rp| paths_overlap(p, rp))
                .cloned()
                .collect();
            for rp in overlapped_readers {
                self.last_reader.remove(&rp);
            }
            self.last_writer.insert(p.clone(), id);
        }
        for p in &reads {
            if !writes.contains(p) {
                self.last_reader.entry(p.clone()).or_default().insert(id);
            }
        }
        for lock in &lock_targets {
            if lock.mode == LockMode::Strict {
                self.last_strict.insert(lock.target_path.clone(), id);
            }
        }

        self.blocks.push(IrBlock {
            id,
            label,
            modifiers,
            is_loop,
            init_vars,
            define_stmts: Vec::new(),
            inputs: reads.into_iter().collect(),
            outputs: writes.into_iter().collect(),
            dynamic_bases: dynamic_bases.into_iter().collect(),
            lock_targets,
            body,
            depends_on: deps.into_iter().collect(),
        });
    }

    fn collect_dynamic_bases_stmts(&self, stmts: &[Stmt], out: &mut BTreeSet<String>) {
        let local_names = BTreeSet::new();
        for s in stmts {
            self.collect_dynamic_bases_stmt(s, &local_names, out);
        }
    }

    fn collect_dynamic_bases_stmt(
        &self,
        stmt: &Stmt,
        local_names: &BTreeSet<String>,
        out: &mut BTreeSet<String>,
    ) {
        match stmt {
            Stmt::VarDecl(d) | Stmt::Define(d) => {
                for b in &d.bindings {
                    if let Some(e) = &b.init {
                        self.collect_dynamic_bases_expr(e, local_names, out);
                    }
                }
            }
            Stmt::Expr { expr, .. } | Stmt::Condition { expr, .. } => {
                self.collect_dynamic_bases_expr(expr, local_names, out);
            }
            Stmt::Block { stmts, .. } | Stmt::Loop { body: stmts, .. } => {
                for s in stmts {
                    self.collect_dynamic_bases_stmt(s, local_names, out);
                }
            }
            Stmt::While { condition, body, .. } | Stmt::DoWhile { body, condition, .. } => {
                self.collect_dynamic_bases_expr(condition, local_names, out);
                for s in body {
                    self.collect_dynamic_bases_stmt(s, local_names, out);
                }
            }
            Stmt::For {
                init,
                condition,
                post,
                body,
                ..
            } => {
                match init {
                    ForInit::VarDecl(d) => {
                        for b in &d.bindings {
                            if let Some(e) = &b.init {
                                self.collect_dynamic_bases_expr(e, local_names, out);
                            }
                        }
                    }
                    ForInit::Expr(e) => self.collect_dynamic_bases_expr(e, local_names, out),
                    ForInit::Empty => {}
                }
                if let Some(c) = condition {
                    self.collect_dynamic_bases_expr(c, local_names, out);
                }
                if let Some(p) = post {
                    self.collect_dynamic_bases_expr(p, local_names, out);
                }
                for s in body {
                    self.collect_dynamic_bases_stmt(s, local_names, out);
                }
            }
            Stmt::ForEach { iterable, body, .. } => {
                self.collect_dynamic_bases_expr(iterable, local_names, out);
                for s in body {
                    self.collect_dynamic_bases_stmt(s, local_names, out);
                }
            }
            Stmt::If {
                condition,
                then_body,
                else_ifs,
                else_body,
                ..
            } => {
                self.collect_dynamic_bases_expr(condition, local_names, out);
                for s in then_body {
                    self.collect_dynamic_bases_stmt(s, local_names, out);
                }
                for (c, b) in else_ifs {
                    self.collect_dynamic_bases_expr(c, local_names, out);
                    for s in b {
                        self.collect_dynamic_bases_stmt(s, local_names, out);
                    }
                }
                if let Some(eb) = else_body {
                    for s in eb {
                        self.collect_dynamic_bases_stmt(s, local_names, out);
                    }
                }
            }
            Stmt::Switch {
                expr,
                cases,
                default,
                ..
            } => {
                self.collect_dynamic_bases_expr(expr, local_names, out);
                for c in cases {
                    for s in &c.body {
                        self.collect_dynamic_bases_stmt(s, local_names, out);
                    }
                }
                if let Some(d) = default {
                    for s in d {
                        self.collect_dynamic_bases_stmt(s, local_names, out);
                    }
                }
            }
            Stmt::Return { value: Some(e), .. } => {
                self.collect_dynamic_bases_expr(e, local_names, out);
            }
            Stmt::Bail { args, .. } => {
                for a in args {
                    self.collect_dynamic_bases_expr(a, local_names, out);
                }
            }
            Stmt::TryRecover {
                retries,
                body,
                recover_body,
                ..
            } => {
                if let Some(r) = retries {
                    self.collect_dynamic_bases_expr(r, local_names, out);
                }
                for s in body {
                    self.collect_dynamic_bases_stmt(s, local_names, out);
                }
                if let Some(rb) = recover_body {
                    for s in rb {
                        self.collect_dynamic_bases_stmt(s, local_names, out);
                    }
                }
            }
            Stmt::Break(_)
            | Stmt::Continue(_)
            | Stmt::Return { value: None, .. }
            | Stmt::Use { .. }
            | Stmt::Include { .. }
            | Stmt::Empty(_) => {}
        }
    }

    fn collect_dynamic_bases_expr(
        &self,
        expr: &Expr,
        local_names: &BTreeSet<String>,
        out: &mut BTreeSet<String>,
    ) {
        match &expr.kind {
            ExprKind::Index { target, index } => {
                if !matches!(index.kind, ExprKind::Literal(Literal::Int(_))) {
                    if let Some(base) = self.resolve_lvalue(target, local_names) {
                        out.insert(base);
                    }
                }
                self.collect_dynamic_bases_expr(target, local_names, out);
                self.collect_dynamic_bases_expr(index, local_names, out);
            }
            ExprKind::Array(elems) => {
                for e in elems {
                    self.collect_dynamic_bases_expr(e, local_names, out);
                }
            }
            ExprKind::Unary { expr: inner, .. } => {
                self.collect_dynamic_bases_expr(inner, local_names, out);
            }
            ExprKind::Binary { left, right, .. } => {
                self.collect_dynamic_bases_expr(left, local_names, out);
                self.collect_dynamic_bases_expr(right, local_names, out);
            }
            ExprKind::Assign { target, value, .. } => {
                self.collect_dynamic_bases_expr(target, local_names, out);
                self.collect_dynamic_bases_expr(value, local_names, out);
            }
            ExprKind::Call { callee, args } => {
                self.collect_dynamic_bases_expr(callee, local_names, out);
                for a in args {
                    self.collect_dynamic_bases_expr(a, local_names, out);
                }
            }
            ExprKind::Member { target, .. } => {
                self.collect_dynamic_bases_expr(target, local_names, out);
            }
            ExprKind::Message { target, args, .. } => {
                self.collect_dynamic_bases_expr(target, local_names, out);
                for a in args {
                    self.collect_dynamic_bases_expr(a, local_names, out);
                }
            }
            ExprKind::PipeRecover {
                expr: inner,
                recover_body,
                ..
            } => {
                self.collect_dynamic_bases_expr(inner, local_names, out);
                for s in recover_body {
                    self.collect_dynamic_bases_stmt(s, local_names, out);
                }
            }
            ExprKind::Lambda { body, .. } => {
                for s in body {
                    self.collect_dynamic_bases_stmt(s, local_names, out);
                }
            }
            ExprKind::Literal(_) | ExprKind::Ident(_) => {}
        }
    }

    fn finish(self) -> IrProgram {
        IrProgram {
            engine_id: self.engine_id,
            script_id: self.script_id,
            warding: self.file_warding,
            imports: self.imports,
            modules: self.modules,
            contracts: self.contracts,
            funcs: self.funcs,
            blocks: self.blocks,
            warnings: self.warnings,
        }
    }
}

/// Returns true if any `continue;` statement inside `stmts` directly targets the enclosing loop
/// (stopping recursion at nested loops, while descending into `if`/`switch`/`try`/`block`).
fn stmts_have_direct_continue(stmts: &[Stmt]) -> bool {
    for s in stmts {
        match s {
            Stmt::Continue(_) => return true,
            Stmt::Block { stmts: inner, .. } => {
                if stmts_have_direct_continue(inner) {
                    return true;
                }
            }
            Stmt::If {
                then_body,
                else_ifs,
                else_body,
                ..
            } => {
                if stmts_have_direct_continue(then_body) {
                    return true;
                }
                for (_, eb) in else_ifs {
                    if stmts_have_direct_continue(eb) {
                        return true;
                    }
                }
                if let Some(eb) = else_body {
                    if stmts_have_direct_continue(eb) {
                        return true;
                    }
                }
            }
            Stmt::Switch { cases, default, .. } => {
                for c in cases {
                    if stmts_have_direct_continue(&c.body) {
                        return true;
                    }
                }
                if let Some(d) = default {
                    if stmts_have_direct_continue(d) {
                        return true;
                    }
                }
            }
            Stmt::TryRecover {
                body, recover_body, ..
            } => {
                if stmts_have_direct_continue(body) {
                    return true;
                }
                if let Some(rb) = recover_body {
                    if stmts_have_direct_continue(rb) {
                        return true;
                    }
                }
            }
            // Nested loops own their own `continue;`
            Stmt::Loop { .. }
            | Stmt::While { .. }
            | Stmt::DoWhile { .. }
            | Stmt::For { .. }
            | Stmt::ForEach { .. } => {}
            _ => {}
        }
    }
    false
}

/// Rewrites every `continue;` directly targeting the enclosing `for` loop into `{ step; continue; }`
/// so that `for` update steps always execute before jumping back to the loop header safepoint (ADR-014).
fn inject_step_before_continue(stmts: &[Stmt], step: &Stmt) -> Vec<Stmt> {
    stmts
        .iter()
        .map(|s| match s {
            Stmt::Continue(sp) => Stmt::Block {
                modifiers: BlockModifiers::default(),
                stmts: vec![step.clone(), Stmt::Continue(*sp)],
                span: *sp,
            },
            Stmt::Block {
                modifiers,
                stmts: inner,
                span,
            } => Stmt::Block {
                modifiers: *modifiers,
                stmts: inject_step_before_continue(inner, step),
                span: *span,
            },
            Stmt::If {
                modifiers,
                condition,
                then_body,
                else_ifs,
                else_body,
                span,
            } => Stmt::If {
                modifiers: *modifiers,
                condition: condition.clone(),
                then_body: inject_step_before_continue(then_body, step),
                else_ifs: else_ifs
                    .iter()
                    .map(|(c, b)| (c.clone(), inject_step_before_continue(b, step)))
                    .collect(),
                else_body: else_body
                    .as_ref()
                    .map(|b| inject_step_before_continue(b, step)),
                span: *span,
            },
            Stmt::Switch {
                modifiers,
                expr,
                cases,
                default,
                span,
            } => Stmt::Switch {
                modifiers: *modifiers,
                expr: expr.clone(),
                cases: cases
                    .iter()
                    .map(|c| SwitchCase {
                        labels: c.labels.clone(),
                        body: inject_step_before_continue(&c.body, step),
                        span: c.span,
                    })
                    .collect(),
                default: default
                    .as_ref()
                    .map(|d| inject_step_before_continue(d, step)),
                span: *span,
            },
            Stmt::TryRecover {
                modifiers,
                retries,
                body,
                err_var,
                recover_body,
                span,
            } => Stmt::TryRecover {
                modifiers: *modifiers,
                retries: retries.clone(),
                body: inject_step_before_continue(body, step),
                err_var: err_var.clone(),
                recover_body: recover_body
                    .as_ref()
                    .map(|rb| inject_step_before_continue(rb, step)),
                span: *span,
            },
            // Nested loops own their own `continue;`
            other => other.clone(),
        })
        .collect()
}

fn is_standalone_block_stmt(stmt: &Stmt) -> bool {
    matches!(
        stmt,
        Stmt::Loop { .. }
            | Stmt::While { .. }
            | Stmt::DoWhile { .. }
            | Stmt::For { .. }
            | Stmt::ForEach { .. }
            | Stmt::Include { .. }
            | Stmt::If { .. }
            | Stmt::Switch { .. }
            | Stmt::TryRecover { .. }
            | Stmt::Block { .. }
    )
}

fn parent_boundary(path: &str) -> String {
    match path.rsplit_once('.') {
        Some((parent, _)) if !parent.is_empty() => parent.to_string(),
        _ => path.to_string(),
    }
}

/// Returns true if two canonical boundary/variable paths are identical or one is an ancestor of the other.
fn paths_overlap(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    a.strip_prefix(b).is_some_and(|rest| rest.starts_with('.'))
        || b.strip_prefix(a).is_some_and(|rest| rest.starts_with('.'))
}

/// Virtual boundary written by `muton.script:exit`, which ends the whole script (ADR-029).
const EXIT_BOUNDARY: &str = "muton.script";

/// Known pure read-only L5 built-ins and pure native namespaces that do not mutate `target_path`.
///
/// `muton.array` and `muton.net` only run their callback, whose effects are collected separately.
fn is_pure_readonly_message(
    target_path: &str,
    qualifier: Option<&[String]>,
    selector: &str,
) -> bool {
    if matches!(
        target_path,
        "muton.math" | "muton.str" | "muton.array" | "muton.time" | "muton.env" | "muton.net" | "muton.path"
            | "muton.random" | "muton.csv" | "muton.bytes" | "muton.compress"
    ) {
        return true;
    }
    if matches!(target_path, "muton.json" | "muton.toml" | "muton.yaml")
        && matches!(selector, "from_text" | "to_text" | "is_null" | "or_else" | "NULL")
    {
        return true;
    }
    if qualifier.is_none()
        && matches!(
            selector,
            "ls" | "objects"
                | "count"
                | "keys"
                | "len"
                | "is_frozen"
                | "serialize"
                | "uml"
                | "ir"
                | "integer"
                | "float"
                | "string"
                | "bool"
                | "array"
                | "byte"
                | "byte[]"
                | "bytes"
        )
    {
        return true;
    }
    false
}

/// Returns true if `<target>:serialize(args...)` may write to a file on disk
/// (matching `serializer::parse_serialize_args`: 0 args or 1 format keyword literal are in-memory only).
fn serialize_may_write_file(args: &[Expr]) -> bool {
    match args {
        [] => false,
        [arg] => !matches!(
            &arg.kind,
            ExprKind::Literal(Literal::String(s))
                if matches!(s.as_str(), "text" | "txt" | "binary" | "bin")
        ),
        _ => true,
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

fn infer_binding_type(binding: &VarBinding) -> InferredType {
    if let Some(hint) = &binding.type_hint {
        let joined = hint.join(".");
        return match joined.as_str() {
            "integer" => InferredType::Integer,
            "float" => InferredType::Float,
            "string" => InferredType::String,
            "bool" => InferredType::Bool,
            "array" => InferredType::Array,
            "byte" => InferredType::Byte,
            "byte[]" | "bytes" => InferredType::Bytes,
            _ => InferredType::Named(joined),
        };
    }
    if let Some(init) = &binding.init {
        return infer_expr_type(init);
    }
    InferredType::Dynamic
}

fn infer_expr_type(expr: &Expr) -> InferredType {
    match &expr.kind {
        ExprKind::Literal(Literal::Int(_)) => InferredType::Integer,
        ExprKind::Literal(Literal::Float(_)) => InferredType::Float,
        ExprKind::Literal(Literal::String(_)) => InferredType::String,
        ExprKind::Literal(Literal::Bool(_)) => InferredType::Bool,
        ExprKind::Array(_) => InferredType::Array,
        ExprKind::Message {
            qualifier: None,
            selector,
            args,
            ..
        } if args.is_empty() => match selector.as_str() {
            "integer" => InferredType::Integer,
            "float" => InferredType::Float,
            "string" => InferredType::String,
            "bool" => InferredType::Bool,
            "array" => InferredType::Array,
            "byte" => InferredType::Byte,
            "byte[]" | "bytes" => InferredType::Bytes,
            _ => InferredType::Dynamic,
        },
        _ => InferredType::Dynamic,
    }
}

fn path_to_expr(path: &str, span: Span) -> Expr {
    let mut parts = path.split('.');
    let first = parts.next().unwrap_or(path);
    let mut expr = Expr {
        kind: ExprKind::Ident(first.to_string()),
        span,
    };
    for seg in parts {
        expr = Expr {
            kind: ExprKind::Member {
                target: Box::new(expr),
                field: seg.to_string(),
            },
            span,
        };
    }
    expr
}

pub fn format_expr(expr: &Expr) -> String {
    match &expr.kind {
        ExprKind::Literal(Literal::Int(v)) => v.to_string(),
        ExprKind::Literal(Literal::Float(v)) => v.to_string(),
        ExprKind::Literal(Literal::String(s)) => format!("\"{s}\""),
        ExprKind::Literal(Literal::Bool(b)) => b.to_string(),
        ExprKind::Ident(s) => s.clone(),
        ExprKind::Array(elems) => {
            let inner: Vec<String> = elems.iter().map(format_expr).collect();
            format!("[{}]", inner.join(", "))
        }
        ExprKind::Unary { op, expr } => {
            let sym = match op {
                UnaryOp::Plus => "+",
                UnaryOp::Minus => "-",
                UnaryOp::Not => "!",
            };
            format!("{sym}{}", format_expr(expr))
        }
        ExprKind::Binary { op, left, right } => {
            let sym = match op {
                BinaryOp::StreamOut => "<<",
                BinaryOp::Pipe => ">>",
                BinaryOp::Or => "||",
                BinaryOp::And => "&&",
                BinaryOp::Eq => "==",
                BinaryOp::Ne => "!=",
                BinaryOp::Lt => "<",
                BinaryOp::Le => "<=",
                BinaryOp::Gt => ">",
                BinaryOp::Ge => ">=",
                BinaryOp::Shl => "<<<",
                BinaryOp::Shr => ">>>",
                BinaryOp::Add => "+",
                BinaryOp::Sub => "-",
                BinaryOp::Mul => "*",
                BinaryOp::Div => "/",
                BinaryOp::Mod => "%",
            };
            format!("{} {sym} {}", format_expr(left), format_expr(right))
        }
        ExprKind::Assign { op, target, value } => {
            let sym = match op {
                AssignOp::Assign => "=",
                AssignOp::AddAssign => "+=",
                AssignOp::SubAssign => "-=",
                AssignOp::MulAssign => "*=",
                AssignOp::DivAssign => "/=",
                AssignOp::ModAssign => "%=",
                AssignOp::ShlAssign => "<<<=",
                AssignOp::ShrAssign => ">>>=",
            };
            format!("{} {sym} {}", format_expr(target), format_expr(value))
        }
        ExprKind::Index { target, index } => {
            format!("{}[{}]", format_expr(target), format_expr(index))
        }
        ExprKind::Call { callee, args } => {
            let a: Vec<String> = args.iter().map(format_expr).collect();
            format!("{}({})", format_expr(callee), a.join(", "))
        }
        ExprKind::Member { target, field } => format!("{}.{field}", format_expr(target)),
        ExprKind::Message {
            target,
            qualifier,
            selector,
            args,
        } => {
            let full_sel = match qualifier {
                Some(q) => format!("{}.{selector}", q.join(".")),
                None => selector.clone(),
            };
            if args.is_empty() {
                format!("{}:{full_sel}", format_expr(target))
            } else {
                let a: Vec<String> = args.iter().map(format_expr).collect();
                format!("{}:{full_sel}({})", format_expr(target), a.join(", "))
            }
        }
        ExprKind::PipeRecover { expr, err_var, .. } => match err_var {
            Some(ev) => format!("{} >> recover ({ev}) {{ ... }}", format_expr(expr)),
            None => format!("{} >> recover {{ ... }}", format_expr(expr)),
        },
        ExprKind::Lambda {
            captures, params, ..
        } => {
            let c: Vec<String> = captures.iter().map(|p| p.join(".")).collect();
            let p: Vec<String> = params.iter().map(|fp| fp.name.clone()).collect();
            if c.is_empty() {
                format!("func ({}) {{ ... }}", p.join(", "))
            } else {
                format!("func [{}]({}) {{ ... }}", c.join(", "), p.join(", "))
            }
        }
    }
}
