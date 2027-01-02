//! ADR-022: statements and initializer expressions written inside a boundary declaration
//! are executed, exactly like the statements of a script file (the file is itself a boundary).
//!
//! Lowering strategy: every boundary declaration (`name { ... }`, including re-opened and
//! nested declarations) whose body contains a non-constant member initializer or any
//! executable statement gets a synthesized boundary-scoped `func __boundary_init_<n>`.
//! Its body is, in source order:
//!
//! * `member = <initializer>;` for each `var` / `const` member whose initializer is not a
//!   compile-time constant (literals, unary `+`/`-`, array literals of those), and
//! * every other statement of the declaration body (assignments, `if`, loops, `stdout << ...`).
//!
//! A block `{ <boundary>:__boundary_init_<n>; }` is inserted at the declaration's position in
//! the enclosing file, so the declaration runs as one cell in source order. Because the call is an
//! ordinary message to a boundary-scoped `func`, short names resolve to the boundary's own
//! members first (muton-script.md 3 章) and the existing side-effect analysis turns the
//! member writes into `[out]` / warding locks on that boundary: independent declarations run in
//! parallel, conflicting ones in source order.
//!
//! Nested declarations are initialized before the statements of their parent declaration.
//! `use` / script-include statements stay in the declaration (they are static declarations).

use crate::ast::*;
use crate::token::Span;

/// Prefix of synthesized boundary initializer funcs.
pub const BOUNDARY_INIT_PREFIX: &str = "__boundary_init_";

/// True when `expr` is evaluated statically when the boundary is registered (the same
/// set as `mutonse::scheduler::eval_const_init_expr`).
pub fn is_static_init_expr(expr: &Expr) -> bool {
    static_kind(expr).is_some()
}

/// `Some(true)` for a static numeric value, `Some(false)` for another static value.
fn static_kind(expr: &Expr) -> Option<bool> {
    match &expr.kind {
        ExprKind::Literal(Literal::Int(_) | Literal::Float(_)) => Some(true),
        ExprKind::Literal(_) => Some(false),
        ExprKind::Unary {
            op: UnaryOp::Plus,
            expr: inner,
        } => static_kind(inner),
        ExprKind::Unary {
            op: UnaryOp::Minus,
            expr: inner,
        } => static_kind(inner).filter(|numeric| *numeric),
        ExprKind::Array(elems) => elems
            .iter()
            .all(|e| static_kind(e).is_some())
            .then_some(false),
        _ => None,
    }
}

/// Rewrite boundary declarations so that their statements and non-constant initializers run.
pub fn desugar_boundary_bodies(program: &Program) -> Program {
    let mut counter = 0usize;
    let mut items = Vec::with_capacity(program.items.len());
    for item in &program.items {
        if matches!(item, Item::Module { .. }) {
            let mut calls = Vec::new();
            items.push(rewrite_module(item, &[], &mut counter, &mut calls));
            items.extend(calls.into_iter().map(Item::Stmt));
        } else {
            items.push(item.clone());
        }
    }
    Program { items }
}

fn rewrite_module(
    item: &Item,
    parent_rel: &[String],
    counter: &mut usize,
    calls: &mut Vec<Stmt>,
) -> Item {
    let Item::Module {
        visibility,
        is_const,
        is_shared,
        kind,
        path,
        contracts,
        items,
        span,
    } = item
    else {
        return item.clone();
    };
    let mut rel = parent_rel.to_vec();
    rel.extend(path.iter().cloned());

    let mut new_items = Vec::with_capacity(items.len());
    let mut body: Vec<Stmt> = Vec::new();
    let mut nested_calls: Vec<Stmt> = Vec::new();
    for sub in items {
        match sub {
            Item::Module { .. } => {
                new_items.push(rewrite_module(sub, &rel, counter, &mut nested_calls));
            }
            Item::Stmt(Stmt::VarDecl(decl)) | Item::Stmt(Stmt::Define(decl)) => {
                new_items.push(sub.clone());
                for b in &decl.bindings {
                    if let Some(init) = &b.init {
                        if !is_static_init_expr(init) {
                            body.push(assign_stmt(&b.name, init.clone(), b.span));
                        }
                    }
                }
            }
            Item::Stmt(Stmt::Include { .. })
            | Item::Stmt(Stmt::Use { .. })
            | Item::Stmt(Stmt::Empty(_)) => new_items.push(sub.clone()),
            Item::Stmt(stmt) => body.push(stmt.clone()),
            other => new_items.push(other.clone()),
        }
    }

    calls.extend(nested_calls);
    if !body.is_empty() {
        let name = format!("{BOUNDARY_INIT_PREFIX}{counter}");
        *counter += 1;
        new_items.push(Item::Func(FuncDecl {
            visibility: Visibility::Private,
            modifiers: BlockModifiers::default(),
            name: name.clone(),
            target_param: None,
            target_contract: None,
            params: Vec::new(),
            return_type: None,
            body,
            span: *span,
            source: DefSource::default(),
        }));
        // Wrapped in its own `{ }` block so the declaration is one cell that can run in
        // parallel with independent declarations (the scheduler splits standalone blocks).
        calls.push(Stmt::Block {
            modifiers: BlockModifiers::default(),
            stmts: vec![Stmt::Expr {
                expr: Expr {
                    kind: ExprKind::Message {
                        target: Box::new(member_chain(&rel, *span)),
                        qualifier: None,
                        selector: name,
                        args: Vec::new(),
                    },
                    span: *span,
                },
                span: *span,
            }],
            span: *span,
        });
    }

    Item::Module {
        visibility: *visibility,
        is_const: *is_const,
        is_shared: *is_shared,
        kind: *kind,
        path: path.clone(),
        contracts: contracts.clone(),
        items: new_items,
        span: *span,
    }
}

fn assign_stmt(name: &str, value: Expr, span: Span) -> Stmt {
    Stmt::Expr {
        expr: Expr {
            kind: ExprKind::Assign {
                op: AssignOp::Assign,
                target: Box::new(Expr {
                    kind: ExprKind::Ident(name.to_string()),
                    span,
                }),
                value: Box::new(value),
            },
            span,
        },
        span,
    }
}

fn member_chain(parts: &[String], span: Span) -> Expr {
    let mut expr = Expr {
        kind: ExprKind::Ident(parts[0].clone()),
        span,
    };
    for p in &parts[1..] {
        expr = Expr {
            kind: ExprKind::Member {
                target: Box::new(expr),
                field: p.clone(),
            },
            span,
        };
    }
    expr
}
