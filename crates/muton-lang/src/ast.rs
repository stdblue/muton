use std::fmt;
use std::sync::Arc;

use crate::token::Span;

/// Source text of a `func` / `contract`, kept so that the definition can be written to a
/// state file and parsed again after a restart (ADR-026).
#[derive(Debug)]
pub struct DefText {
    /// File the definition came from (for messages only).
    pub path: Option<String>,
    /// Aliases visible at the definition (`use` / `import ... as`), as `(alias, full path)`.
    pub aliases: Vec<(String, Vec<String>)>,
    pub text: String,
    pub line: usize,
    pub column: usize,
}

/// Empty for definitions that are not saved (libraries and generated functions).
/// It does not take part in comparison.
#[derive(Clone, Default)]
pub struct DefSource(pub Option<Arc<DefText>>);

impl PartialEq for DefSource {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl fmt::Debug for DefSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.0.is_some() { "DefSource(..)" } else { "DefSource(-)" })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ContractMember {
    Var {
        is_const: bool,
        name: String,
        type_hint: Option<Vec<String>>,
        span: Span,
    },
    Func {
        name: String,
        param_count: usize,
        param_types: Vec<Option<Vec<String>>>,
        return_type: Option<Vec<String>>,
        span: Span,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ContractDecl {
    pub visibility: Visibility,
    pub name: String,
    pub members: Vec<ContractMember>,
    pub span: Span,
    pub source: DefSource,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FuncParam {
    pub name: String,
    pub type_hint: Option<Vec<String>>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FuncDecl {
    pub visibility: Visibility,
    pub modifiers: BlockModifiers,
    pub name: String,
    pub target_param: Option<String>,
    pub target_contract: Option<Vec<String>>,
    pub params: Vec<FuncParam>,
    pub return_type: Option<Vec<String>>,
    pub body: Vec<Stmt>,
    pub span: Span,
    pub source: DefSource,
}

/// Lock semantics of a memory boundary declaration or block modifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpaceKind {
    /// Default (`warding` or omitted): boundary-level `warding` lock.
    #[default]
    Warding,
    /// `unwarded`: per-variable individual lock.
    Unwarded,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Import {
        path: Vec<String>,
        alias: Option<String>,
        span: Span,
    },
    Module {
        visibility: Visibility,
        is_const: bool,
        is_shared: bool,
        kind: SpaceKind,
        path: Vec<String>,
        contracts: Vec<Vec<String>>,
        items: Vec<Item>,
        span: Span,
    },
    Contract(ContractDecl),
    Func(FuncDecl),
    Stmt(Stmt),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Visibility {
    #[default]
    Private,
    Protected,
    Public,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BlockModifiers {
    /// Explicit lock granularity modifier (`warding` / `unwarded`), or `None` to inherit from the target boundary.
    pub warding: Option<SpaceKind>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VarBinding {
    pub name: String,
    pub type_hint: Option<Vec<String>>,
    pub init: Option<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VarDecl {
    pub visibility: Visibility,
    pub is_const: bool,
    /// True for `strict var` declarations (ADR-018: exclusive lock on both reads and writes).
    pub is_strict: bool,
    pub bindings: Vec<VarBinding>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ForInit {
    VarDecl(VarDecl),
    Expr(Expr),
    Empty,
}

/// Case label in a `switch` statement (ADR-013): literal or `const` qualified path.
#[derive(Debug, Clone, PartialEq)]
pub enum CaseLabel {
    Literal(Literal),
    ConstPath(Vec<String>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct SwitchCase {
    pub labels: Vec<CaseLabel>,
    pub body: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    VarDecl(VarDecl),
    Define(VarDecl),
    Condition {
        expr: Expr,
        span: Span,
    },
    Loop {
        modifiers: BlockModifiers,
        body: Vec<Stmt>,
        span: Span,
    },
    While {
        modifiers: BlockModifiers,
        condition: Expr,
        body: Vec<Stmt>,
        span: Span,
    },
    DoWhile {
        modifiers: BlockModifiers,
        body: Vec<Stmt>,
        condition: Expr,
        span: Span,
    },
    For {
        modifiers: BlockModifiers,
        init: ForInit,
        condition: Option<Expr>,
        post: Option<Expr>,
        body: Vec<Stmt>,
        span: Span,
    },
    ForEach {
        modifiers: BlockModifiers,
        is_var: bool,
        ident: String,
        iterable: Expr,
        body: Vec<Stmt>,
        span: Span,
    },
    /// Static path alias (`use <qualified_path> as <alias>;`, ADR-003, #18).
    Use {
        path: Vec<String>,
        alias: String,
        span: Span,
    },
    /// Script include statement (ADR-015 section 5, #27):
    /// `warding <name> "<path>";` or `unwarded <name> "<path>";`
    Include {
        kind: SpaceKind,
        name: Vec<String>,
        path: String,
        span: Span,
    },
    If {
        modifiers: BlockModifiers,
        condition: Expr,
        then_body: Vec<Stmt>,
        else_ifs: Vec<(Expr, Vec<Stmt>)>,
        else_body: Option<Vec<Stmt>>,
        span: Span,
    },
    Switch {
        modifiers: BlockModifiers,
        expr: Expr,
        cases: Vec<SwitchCase>,
        default: Option<Vec<Stmt>>,
        span: Span,
    },
    Break(Span),
    Continue(Span),
    Return {
        value: Option<Expr>,
        span: Span,
    },
    /// Emergency rollback exit statement (ADR-010):
    /// `bail;`, `bail "reason";`, `bail code;`, or `bail code, "reason";`
    Bail {
        args: Vec<Expr>,
        span: Span,
    },
    /// Transactional recovery block:
    /// `try { ... } recover (err) { ... }` or `retry(N) { ... } [recover (err) { ... }]`
    TryRecover {
        modifiers: BlockModifiers,
        retries: Option<Expr>,
        body: Vec<Stmt>,
        err_var: Option<String>,
        recover_body: Option<Vec<Stmt>>,
        span: Span,
    },
    Block {
        modifiers: BlockModifiers,
        stmts: Vec<Stmt>,
        span: Span,
    },
    Expr {
        expr: Expr,
        span: Span,
    },
    Empty(Span),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    Int(i64),
    Float(f64),
    String(String),
    Bool(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    ModAssign,
    ShlAssign,
    ShrAssign,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    StreamOut,
    Pipe,
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Shl,
    Shr,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Plus,
    Minus,
    Not,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    Literal(Literal),
    Ident(String),
    Array(Vec<Expr>),
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Assign {
        op: AssignOp,
        target: Box<Expr>,
        value: Box<Expr>,
    },
    Index {
        target: Box<Expr>,
        index: Box<Expr>,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<Expr>,
    },
    Member {
        target: Box<Expr>,
        field: String,
    },
    /// Object / memory-space messaging: `target:selector`, `target:selector(args...)`,
    /// or explicitly qualified `target:ns.path.selector(args...)`.
    Message {
        target: Box<Expr>,
        qualifier: Option<Vec<String>>,
        selector: String,
        args: Vec<Expr>,
    },
    /// Pipeline inline recovery: `expr >> recover [(err)] { ... }`
    PipeRecover {
        expr: Box<Expr>,
        err_var: Option<String>,
        recover_body: Vec<Stmt>,
    },
    /// Lightweight lambda expression with explicit snapshot captures (ADR-020).
    /// Allowed only in call argument positions.
    Lambda {
        captures: Vec<Vec<String>>,
        params: Vec<FuncParam>,
        return_type: Option<Vec<String>>,
        body: Vec<Stmt>,
    },
}
