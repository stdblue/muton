//! Static alias expansion (`import ... as` / `use ... as`) and import-order
//! verification (ADR-003, #18).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use crate::ast::*;
use crate::token::Span;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AliasError {
    pub code: &'static str,
    pub message: String,
    pub span: Span,
}

impl fmt::Display for AliasError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "AliasError [{}] at {}:{}: {}",
            self.code, self.span.line, self.span.column, self.message
        )
    }
}

impl std::error::Error for AliasError {}

struct Scope {
    /// Active aliases in this scope (inherited from parent; shadowed on write in child scopes).
    aliases: BTreeMap<String, Vec<String>>,
    /// Aliases explicitly declared in *this* scope (for same-scope collision detection).
    local_declared: BTreeMap<String, Vec<String>>,
}

impl Scope {
    fn root() -> Self {
        Self {
            aliases: BTreeMap::new(),
            local_declared: BTreeMap::new(),
        }
    }

    fn child(&self) -> Self {
        Self {
            aliases: self.aliases.clone(),
            local_declared: BTreeMap::new(),
        }
    }

    fn define(
        &mut self,
        alias: &str,
        target: Vec<String>,
        span: Span,
    ) -> Result<(), AliasError> {
        if let Some(prev) = self.local_declared.get(alias) {
            if prev != &target {
                return Err(AliasError {
                    code: "name.collision",
                    message: format!(
                        "alias '{alias}' is already bound to '{}' in this scope (cannot rebind to '{}')",
                        prev.join("."),
                        target.join(".")
                    ),
                    span,
                });
            }
            return Ok(());
        }
        self.local_declared
            .insert(alias.to_string(), target.clone());
        self.aliases.insert(alias.to_string(), target);
        Ok(())
    }

    fn expand_chain(&self, chain: &[String]) -> Vec<String> {
        if let Some(first) = chain.first() {
            if let Some(base) = self.aliases.get(first) {
                let mut out = base.clone();
                out.extend_from_slice(&chain[1..]);
                return out;
            }
        }
        chain.to_vec()
    }
}

struct Resolver<'a> {
    /// Program text and its file name, when definitions should remember their source (ADR-026).
    source: Option<(&'a str, Option<&'a str>)>,
    /// All module paths declared by top-level `import` in this file.
    all_imports: BTreeSet<Vec<String>>,
    /// All aliases declared by top-level `import ... as <alias>` in this file.
    all_import_aliases: BTreeMap<String, Vec<String>>,
    /// Imports already encountered in source order.
    seen_imports: BTreeSet<Vec<String>>,
    /// Import aliases already encountered in source order.
    seen_import_aliases: BTreeSet<String>,
}

impl<'a> Resolver<'a> {
    fn def_source(&self, span: Span, scope: &Scope) -> DefSource {
        let Some((text, path)) = self.source else {
            return DefSource::default();
        };
        DefSource(text.get(span.start..span.end).map(|text| {
            Arc::new(DefText {
                path: path.map(str::to_string),
                aliases: scope
                    .aliases
                    .iter()
                    .map(|(a, p)| (a.clone(), p.clone()))
                    .collect(),
                text: text.to_string(),
                line: span.line,
                column: span.column,
            })
        }))
    }

    fn new(program: &Program, source: Option<(&'a str, Option<&'a str>)>) -> Self {
        let mut all_imports = BTreeSet::new();
        let mut all_import_aliases = BTreeMap::new();
        for item in &program.items {
            if let Item::Import { path, alias, .. } = item {
                all_imports.insert(path.clone());
                if let Some(a) = alias {
                    all_import_aliases.insert(a.clone(), path.clone());
                }
            }
        }
        Self {
            source,
            all_imports,
            all_import_aliases,
            seen_imports: BTreeSet::new(),
            seen_import_aliases: BTreeSet::new(),
        }
    }

    fn check_import_order(&self, chain: &[String], span: Span) -> Result<(), AliasError> {
        // Check direct module path reference before its `import`
        if self.all_imports.contains(chain) && !self.seen_imports.contains(chain) {
            return Err(AliasError {
                code: "import.order",
                message: format!(
                    "library '{}' is used before its 'import' statement (ADR-003)",
                    chain.join(".")
                ),
                span,
            });
        }
        // Check `import ... as <alias>` used before its `import`
        if let Some(first) = chain.first() {
            if let Some(path) = self.all_import_aliases.get(first) {
                if !self.seen_import_aliases.contains(first) {
                    return Err(AliasError {
                        code: "import.order",
                        message: format!(
                            "alias '{first}' for library '{}' is used before its 'import' statement (ADR-003)",
                            path.join(".")
                        ),
                        span,
                    });
                }
            }
        }
        Ok(())
    }

    fn resolve_program(&mut self, program: &mut Program) -> Result<(), AliasError> {
        let mut scope = Scope::root();
        for item in &mut program.items {
            self.resolve_item(item, &mut scope)?;
        }
        Ok(())
    }

    fn resolve_item(&mut self, item: &mut Item, scope: &mut Scope) -> Result<(), AliasError> {
        match item {
            Item::Import { path, alias, span } => {
                self.seen_imports.insert(path.clone());
                if let Some(a) = alias {
                    self.seen_import_aliases.insert(a.clone());
                    scope.define(a, path.clone(), *span)?;
                }
            }
            Item::Module {
                contracts, items, ..
            } => {
                for c in contracts.iter_mut() {
                    *c = scope.expand_chain(c);
                }
                let mut child = scope.child();
                for sub in items.iter_mut() {
                    self.resolve_item(sub, &mut child)?;
                }
            }
            Item::Contract(decl) => {
                decl.source = self.def_source(decl.span, scope);
                for m in &mut decl.members {
                    match m {
                        ContractMember::Var { type_hint, .. } => {
                            if let Some(th) = type_hint {
                                *th = scope.expand_chain(th);
                            }
                        }
                        ContractMember::Func {
                            param_types,
                            return_type,
                            ..
                        } => {
                            for pt in param_types.iter_mut().flatten() {
                                *pt = scope.expand_chain(pt);
                            }
                            if let Some(rt) = return_type {
                                *rt = scope.expand_chain(rt);
                            }
                        }
                    }
                }
            }
            Item::Func(func) => {
                func.source = self.def_source(func.span, scope);
                if let Some(tc) = &mut func.target_contract {
                    *tc = scope.expand_chain(tc);
                }
                for p in &mut func.params {
                    if let Some(th) = &mut p.type_hint {
                        *th = scope.expand_chain(th);
                    }
                }
                if let Some(rt) = &mut func.return_type {
                    *rt = scope.expand_chain(rt);
                }
                let mut child = scope.child();
                for s in &mut func.body {
                    self.resolve_stmt(s, &mut child)?;
                }
            }
            Item::Stmt(stmt) => {
                self.resolve_stmt(stmt, scope)?;
            }
        }
        Ok(())
    }

    fn resolve_stmt(&mut self, stmt: &mut Stmt, scope: &mut Scope) -> Result<(), AliasError> {
        match stmt {
            Stmt::Use { path, alias, span } => {
                let expanded = scope.expand_chain(path);
                scope.define(alias, expanded, *span)?;
            }
            Stmt::VarDecl(decl) | Stmt::Define(decl) => {
                for b in &mut decl.bindings {
                    if let Some(th) = &mut b.type_hint {
                        *th = scope.expand_chain(th);
                    }
                    if let Some(init) = &mut b.init {
                        self.resolve_expr(init, scope)?;
                    }
                }
            }
            Stmt::Expr { expr, .. } | Stmt::Condition { expr, .. } => {
                self.resolve_expr(expr, scope)?;
            }
            Stmt::Return { value, .. } => {
                if let Some(v) = value {
                    self.resolve_expr(v, scope)?;
                }
            }
            Stmt::Bail { args, .. } => {
                for a in args.iter_mut() {
                    self.resolve_expr(a, scope)?;
                }
            }
            Stmt::Block { stmts, .. }
            | Stmt::Loop { body: stmts, .. } => {
                let mut child = scope.child();
                for s in stmts.iter_mut() {
                    self.resolve_stmt(s, &mut child)?;
                }
            }
            Stmt::While {
                condition, body, ..
            }
            | Stmt::DoWhile {
                body, condition, ..
            } => {
                self.resolve_expr(condition, scope)?;
                let mut child = scope.child();
                for s in body.iter_mut() {
                    self.resolve_stmt(s, &mut child)?;
                }
            }
            Stmt::For {
                init,
                condition,
                post,
                body,
                ..
            } => {
                let mut child = scope.child();
                match init {
                    ForInit::VarDecl(decl) => {
                        for b in &mut decl.bindings {
                            if let Some(th) = &mut b.type_hint {
                                *th = child.expand_chain(th);
                            }
                            if let Some(e) = &mut b.init {
                                self.resolve_expr(e, &child)?;
                            }
                        }
                    }
                    ForInit::Expr(e) => self.resolve_expr(e, &child)?,
                    ForInit::Empty => {}
                }
                if let Some(c) = condition {
                    self.resolve_expr(c, &child)?;
                }
                if let Some(p) = post {
                    self.resolve_expr(p, &child)?;
                }
                for s in body.iter_mut() {
                    self.resolve_stmt(s, &mut child)?;
                }
            }
            Stmt::ForEach { iterable, body, .. } => {
                self.resolve_expr(iterable, scope)?;
                let mut child = scope.child();
                for s in body.iter_mut() {
                    self.resolve_stmt(s, &mut child)?;
                }
            }
            Stmt::If {
                condition,
                then_body,
                else_ifs,
                else_body,
                ..
            } => {
                self.resolve_expr(condition, scope)?;
                let mut then_scope = scope.child();
                for s in then_body.iter_mut() {
                    self.resolve_stmt(s, &mut then_scope)?;
                }
                for (c, b) in else_ifs.iter_mut() {
                    self.resolve_expr(c, scope)?;
                    let mut ei_scope = scope.child();
                    for s in b.iter_mut() {
                        self.resolve_stmt(s, &mut ei_scope)?;
                    }
                }
                if let Some(eb) = else_body {
                    let mut el_scope = scope.child();
                    for s in eb.iter_mut() {
                        self.resolve_stmt(s, &mut el_scope)?;
                    }
                }
            }
            Stmt::Switch {
                expr,
                cases,
                default,
                ..
            } => {
                self.resolve_expr(expr, scope)?;
                for case in cases.iter_mut() {
                    for label in &mut case.labels {
                        if let CaseLabel::ConstPath(cp) = label {
                            *cp = scope.expand_chain(cp);
                        }
                    }
                    let mut c_scope = scope.child();
                    for s in &mut case.body {
                        self.resolve_stmt(s, &mut c_scope)?;
                    }
                }
                if let Some(db) = default {
                    let mut d_scope = scope.child();
                    for s in db.iter_mut() {
                        self.resolve_stmt(s, &mut d_scope)?;
                    }
                }
            }
            Stmt::TryRecover {
                retries,
                body,
                recover_body,
                ..
            } => {
                if let Some(a) = retries {
                    self.resolve_expr(a, scope)?;
                }
                let mut b_scope = scope.child();
                for s in body.iter_mut() {
                    self.resolve_stmt(s, &mut b_scope)?;
                }
                if let Some(rb) = recover_body {
                    let mut r_scope = scope.child();
                    for s in rb.iter_mut() {
                        self.resolve_stmt(s, &mut r_scope)?;
                    }
                }
            }
            Stmt::Include { .. } | Stmt::Break(_) | Stmt::Continue(_) | Stmt::Empty(_) => {}
        }
        Ok(())
    }

    fn resolve_expr(&mut self, expr: &mut Expr, scope: &Scope) -> Result<(), AliasError> {
        // Check member-chain expressions for import-order violation and alias expansion
        if matches!(expr.kind, ExprKind::Ident(_) | ExprKind::Member { .. }) {
            if let Some(chain) = extract_chain(expr) {
                self.check_import_order(&chain, expr.span)?;
                if let Some(first) = chain.first() {
                    if let Some(base) = scope.aliases.get(first) {
                        let mut expanded = base.clone();
                        expanded.extend_from_slice(&chain[1..]);
                        *expr = chain_to_expr(&expanded, expr.span);
                        return Ok(());
                    }
                }
            }
        }

        match &mut expr.kind {
            ExprKind::Ident(_) | ExprKind::Literal(_) => {}
            ExprKind::Member { target, .. } => {
                self.resolve_expr(target, scope)?;
            }
            ExprKind::Assign { target, value, .. } => {
                self.resolve_expr(target, scope)?;
                self.resolve_expr(value, scope)?;
            }
            ExprKind::Binary { left, right, .. } => {
                self.resolve_expr(left, scope)?;
                self.resolve_expr(right, scope)?;
            }
            ExprKind::Unary { expr: inner, .. } => {
                self.resolve_expr(inner, scope)?;
            }
            ExprKind::Index { target, index } => {
                self.resolve_expr(target, scope)?;
                self.resolve_expr(index, scope)?;
            }
            ExprKind::Call { callee, args } => {
                self.resolve_expr(callee, scope)?;
                for a in args.iter_mut() {
                    self.resolve_expr(a, scope)?;
                }
            }
            ExprKind::Message {
                target,
                qualifier,
                args,
                ..
            } => {
                self.resolve_expr(target, scope)?;
                if let Some(q) = qualifier {
                    self.check_import_order(q, expr.span)?;
                    *q = scope.expand_chain(q);
                }
                for a in args.iter_mut() {
                    self.resolve_expr(a, scope)?;
                }
            }
            ExprKind::Array(elems) => {
                for e in elems.iter_mut() {
                    self.resolve_expr(e, scope)?;
                }
            }
            ExprKind::PipeRecover {
                expr: inner,
                recover_body,
                ..
            } => {
                self.resolve_expr(inner, scope)?;
                let mut r_scope = scope.child();
                for s in recover_body.iter_mut() {
                    self.resolve_stmt(s, &mut r_scope)?;
                }
            }
            ExprKind::Lambda {
                captures,
                params,
                body,
                ..
            } => {
                for cap in captures.iter_mut() {
                    *cap = scope.expand_chain(cap);
                }
                let mut l_scope = scope.child();
                for cap in captures.iter() {
                    if let Some(last) = cap.last() {
                        l_scope.aliases.remove(last);
                    }
                }
                for p in params.iter() {
                    l_scope.aliases.remove(&p.name);
                }
                for s in body.iter_mut() {
                    self.resolve_stmt(s, &mut l_scope)?;
                }
            }
        }
        Ok(())
    }
}

fn extract_chain(expr: &Expr) -> Option<Vec<String>> {
    match &expr.kind {
        ExprKind::Ident(n) => Some(vec![n.clone()]),
        ExprKind::Member { target, field } => {
            let mut c = extract_chain(target)?;
            c.push(field.clone());
            Some(c)
        }
        _ => None,
    }
}

fn chain_to_expr(chain: &[String], span: Span) -> Expr {
    let mut iter = chain.iter();
    let first = iter.next().expect("non-empty chain");
    let mut expr = Expr {
        kind: ExprKind::Ident(first.clone()),
        span,
    };
    for seg in iter {
        expr = Expr {
            kind: ExprKind::Member {
                target: Box::new(expr),
                field: seg.clone(),
            },
            span,
        };
    }
    expr
}

/// Statically expand `import ... as` / `use ... as` aliases and verify that top-level
/// imported libraries are not referenced before their `import` statement (ADR-003, #18).
pub fn resolve_aliases_and_check_imports(program: &mut Program) -> Result<(), AliasError> {
    Resolver::new(program, None).resolve_program(program)
}

/// Same as `resolve_aliases_and_check_imports`, and keeps the source text of every `func` and
/// `contract` so that it can be saved (ADR-026). `source` must be the text `program` was parsed from.
pub fn resolve_aliases_keeping_source(
    program: &mut Program,
    source: &str,
    path: Option<&str>,
) -> Result<(), AliasError> {
    Resolver::new(program, Some((source, path))).resolve_program(program)
}

/// Same as `resolve_aliases_keeping_source` for a definition read back from a state file:
/// `aliases` are the (already expanded) aliases that were visible where it was written.
pub fn resolve_saved_definition(
    program: &mut Program,
    aliases: &[(String, Vec<String>)],
    source: &str,
    path: Option<&str>,
) -> Result<(), AliasError> {
    let mut resolver = Resolver::new(program, Some((source, path)));
    let mut scope = Scope::root();
    scope.aliases.extend(aliases.iter().cloned());
    for item in &mut program.items {
        resolver.resolve_item(item, &mut scope)?;
    }
    Ok(())
}
