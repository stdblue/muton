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
    pub explicit_type: Option<String>,
    pub inferred_type: InferredType,
    pub init_literal: Option<Literal>,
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
    pub lock_targets: Vec<LockTarget>,
    pub body: Vec<Stmt>,
    pub depends_on: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrProgram {
    pub engine_id: String,
    pub script_id: String,
    pub imports: Vec<Vec<String>>,
    pub modules: Vec<IrModule>,
    pub contracts: Vec<ContractDecl>,
    pub funcs: Vec<FuncDecl>,
    pub blocks: Vec<IrBlock>,
    /// Compile-time diagnostic warnings (e.g., `continue` inside `do-while`, ADR-014).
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
            if b.modifiers.strict {
                prefix.push_str("strict ");
            }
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
    let mut builder = IrBuilder::new(engine_id.to_string(), script_id.to_string());
    builder.lower_program(program);
    builder.finish()
}

struct IrBuilder {
    engine_id: String,
    script_id: String,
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
    /// Last block ID that produced/wrote a given object path (for Promise DAG)
    last_writer: BTreeMap<String, usize>,
    /// Last block ID that strict-locked a given target path
    last_strict: BTreeMap<String, usize>,
}

impl IrBuilder {
    fn new(engine_id: String, script_id: String) -> Self {
        Self {
            engine_id,
            script_id,
            imports: Vec::new(),
            modules: Vec::new(),
            contracts: Vec::new(),
            funcs: Vec::new(),
            blocks: Vec::new(),
            warnings: Vec::new(),
            script_vars: BTreeMap::new(),
            per_var_spaces: BTreeSet::new(),
            last_writer: BTreeMap::new(),
            last_strict: BTreeMap::new(),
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
        let mut full_path = parent_path.to_vec();
        full_path.extend_from_slice(path);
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
                        vars.push(IrVarDecl {
                            path: format!("{full_prefix}.{}", b.name),
                            name: b.name.clone(),
                            visibility: effective_vis,
                            is_const: is_const || decl.is_const,
                            explicit_type: b.type_hint.as_ref().map(|t| t.join(".")),
                            inferred_type: infer_binding_type(b),
                            init_literal,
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
                        init_vars.push(IrVarDecl {
                            path: full.clone(),
                            name: binding.name.clone(),
                            visibility: decl.visibility,
                            is_const: decl.is_const,
                            explicit_type: binding.type_hint.as_ref().map(|t| t.join(".")),
                            inferred_type: ty,
                            init_literal: None,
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
                            explicit_type: binding.type_hint.as_ref().map(|t| t.join(".")),
                            inferred_type: infer_binding_type(binding),
                            init_literal: None,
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
                        init_vars.push(IrVarDecl {
                            path: format!("{block_prefix}.{}", binding.name),
                            name: binding.name.clone(),
                            visibility: decl.visibility,
                            is_const: decl.is_const,
                            explicit_type: binding.type_hint.as_ref().map(|t| t.join(".")),
                            inferred_type: infer_binding_type(binding),
                            init_literal: None,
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
        &self,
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
                        init_vars.push(IrVarDecl {
                            path: format!("{block_prefix}.{}", binding.name),
                            name: binding.name.clone(),
                            visibility: decl.visibility,
                            is_const: decl.is_const,
                            explicit_type: binding.type_hint.as_ref().map(|t| t.join(".")),
                            inferred_type: infer_binding_type(binding),
                            init_literal: None,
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
        match stmt {
            Stmt::Expr { expr, .. } | Stmt::Condition { expr, .. } => {
                self.collect_expr_io(expr, local_names, reads, writes);
            }
            Stmt::Return {
                value: Some(expr), ..
            } => {
                self.collect_expr_io(expr, local_names, reads, writes);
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
                    for s in &case.body {
                        self.collect_stmt_io(s, local_names, reads, writes);
                    }
                }
                if let Some(def) = default {
                    for s in def {
                        self.collect_stmt_io(s, local_names, reads, writes);
                    }
                }
            }
            Stmt::Block { stmts, .. } | Stmt::Loop { body: stmts, .. } => {
                for s in stmts {
                    self.collect_stmt_io(s, local_names, reads, writes);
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
                    self.collect_expr_io(r, local_names, reads, writes);
                }
                for s in body {
                    self.collect_stmt_io(s, local_names, reads, writes);
                }
                if let Some(rbody) = recover_body {
                    let mut r_locals = local_names.clone();
                    if let Some(ev) = err_var {
                        r_locals.insert(ev.clone());
                    }
                    for s in rbody {
                        self.collect_stmt_io(s, &r_locals, reads, writes);
                    }
                }
            }
            Stmt::While {
                condition, body, ..
            }
            | Stmt::DoWhile {
                condition, body, ..
            } => {
                self.collect_expr_io(condition, local_names, reads, writes);
                for s in body {
                    self.collect_stmt_io(s, local_names, reads, writes);
                }
            }
            Stmt::If {
                condition,
                then_body,
                else_ifs,
                else_body,
                ..
            } => {
                self.collect_expr_io(condition, local_names, reads, writes);
                for s in then_body {
                    self.collect_stmt_io(s, local_names, reads, writes);
                }
                for (c, b) in else_ifs {
                    self.collect_expr_io(c, local_names, reads, writes);
                    for s in b {
                        self.collect_stmt_io(s, local_names, reads, writes);
                    }
                }
                if let Some(eb) = else_body {
                    for s in eb {
                        self.collect_stmt_io(s, local_names, reads, writes);
                    }
                }
            }
            _ => {}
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
                        reads.insert(self.expand_this_path(&parts.join(".")));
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
                }
            }
            ExprKind::Message { target, args, .. } => {
                self.collect_expr_io(target, local_names, reads, writes);
                for arg in args {
                    self.collect_expr_io(arg, local_names, reads, writes);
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
        // If there is an import, associate unqualified external symbols with the most recent import namespace
        if let Some(imp) = self.imports.last() {
            return format!("{}.{}", imp.join("."), name);
        }
        format!("{}.{name}", self.script_prefix())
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

        if modifiers.strict {
            for p in reads.iter().chain(writes.iter()) {
                let (target, warding) = resolve_target(p, modifiers.warding);
                lock_map.insert(target, (warding, LockMode::Strict));
            }
        } else {
            for p in &writes {
                let (target, warding) = resolve_target(p, modifiers.warding);
                lock_map.insert(target, (warding, LockMode::Write));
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

        // Build Promise DAG dependencies from prior writers / strict locks
        let mut deps = BTreeSet::new();
        for p in reads.iter().chain(writes.iter()) {
            if let Some(&prev) = self.last_writer.get(p) {
                if prev != id {
                    deps.insert(prev);
                }
            }
            let boundary = parent_boundary(p);
            if let Some(&prev) = self.last_strict.get(&boundary) {
                if prev != id {
                    deps.insert(prev);
                }
            }
            if let Some(&prev) = self.last_strict.get(p) {
                if prev != id {
                    deps.insert(prev);
                }
            }
        }

        for p in &writes {
            self.last_writer.insert(p.clone(), id);
        }
        if modifiers.strict {
            for lock in &lock_targets {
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
            lock_targets,
            body,
            depends_on: deps.into_iter().collect(),
        });
    }

    fn finish(self) -> IrProgram {
        IrProgram {
            engine_id: self.engine_id,
            script_id: self.script_id,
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
    }
}
