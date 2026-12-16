use std::fmt;

/// Source byte span and 1-based line/column position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub column: usize,
}

impl Span {
    pub fn new(start: usize, end: usize, line: usize, column: usize) -> Self {
        Self {
            start,
            end,
            line,
            column,
        }
    }

    pub fn merge(self, other: Span) -> Span {
        Span {
            start: self.start.min(other.start),
            end: self.end.max(other.end),
            line: self.line,
            column: self.column,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

impl Token {
    pub fn new(kind: TokenKind, span: Span) -> Self {
        Self { kind, span }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    // Literals
    Int(i64),
    Float(f64),
    String(String),
    Bool(bool),
    Null,

    // Identifier
    Ident(String),

    // Type keywords
    KwInteger,
    KwFloat,
    KwString,
    KwBool,
    KwArray,
    KwAccessor,

    // Control keywords
    KwLoop,
    KwDefine,
    KwCondition,
    KwIf,
    KwElse,
    KwSwitch,
    KwCase,
    KwDefault,
    KwFor,
    KwForeach,
    KwIn,
    KwWhile,
    KwDo,
    KwContinue,
    KwBreak,
    KwReturn,
    KwBail,
    KwTry,
    KwRetry,
    KwRecover,

    // Boundary / declaration / modifier keywords
    KwWarding,
    KwShared,
    KwImport,
    KwVar,
    KwConst,
    KwFunc,
    KwContract,
    KwPublic,
    KwProtected,
    KwPrivate,
    KwStrict,
    KwUnwarded,

    // Assignment operators
    Eq,        // =
    PlusEq,    // +=
    MinusEq,   // -=
    StarEq,    // *=
    SlashEq,   // /=
    PercentEq, // %=
    ShlEq,     // <<<=
    ShrEq,     // >>>=

    // Logical / comparison / stream / pipe / shift / arithmetic operators
    OrOr,      // ||
    AndAnd,    // &&
    EqEq,      // ==
    BangEq,    // !=
    Lt,        // <
    LtEq,      // <=
    Gt,        // >
    GtEq,      // >=
    StreamOut, // <<
    Pipe,      // >>
    BitShl,    // <<<
    BitShr,    // >>>
    PlusPlus,  // ++
    MinusMinus,// --
    Plus,      // +
    Minus,     // -
    Star,      // *
    Slash,     // /
    Percent,   // %
    Bang,      // !
    Tilde,     // ~

    // Delimiters & punctuation
    LParen,    // (
    RParen,    // )
    LBrace,    // {
    RBrace,    // }
    LBracket,  // [
    RBracket,  // ]
    Semi,      // ;
    Comma,     // ,
    Dot,       // .
    Colon,     // :

    Eof,
}

impl TokenKind {
    pub fn is_type_keyword(&self) -> bool {
        matches!(
            self,
            TokenKind::KwInteger
                | TokenKind::KwFloat
                | TokenKind::KwString
                | TokenKind::KwBool
                | TokenKind::KwArray
                | TokenKind::KwAccessor
        )
    }

    pub fn type_keyword_name(&self) -> Option<&'static str> {
        match self {
            TokenKind::KwInteger => Some("integer"),
            TokenKind::KwFloat => Some("float"),
            TokenKind::KwString => Some("string"),
            TokenKind::KwBool => Some("bool"),
            TokenKind::KwArray => Some("array"),
            TokenKind::KwAccessor => Some("accessor"),
            _ => None,
        }
    }
}

impl fmt::Display for TokenKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TokenKind::Int(v) => write!(f, "{v}"),
            TokenKind::Float(v) => write!(f, "{v}"),
            TokenKind::String(s) => write!(f, "\"{s}\""),
            TokenKind::Bool(b) => write!(f, "{b}"),
            TokenKind::Null => write!(f, "null"),
            TokenKind::Ident(s) => write!(f, "{s}"),
            TokenKind::KwInteger => write!(f, "integer"),
            TokenKind::KwFloat => write!(f, "float"),
            TokenKind::KwString => write!(f, "string"),
            TokenKind::KwBool => write!(f, "bool"),
            TokenKind::KwArray => write!(f, "array"),
            TokenKind::KwAccessor => write!(f, "accessor"),
            TokenKind::KwLoop => write!(f, "loop"),
            TokenKind::KwDefine => write!(f, "define"),
            TokenKind::KwCondition => write!(f, "condition"),
            TokenKind::KwIf => write!(f, "if"),
            TokenKind::KwElse => write!(f, "else"),
            TokenKind::KwSwitch => write!(f, "switch"),
            TokenKind::KwCase => write!(f, "case"),
            TokenKind::KwDefault => write!(f, "default"),
            TokenKind::KwFor => write!(f, "for"),
            TokenKind::KwForeach => write!(f, "foreach"),
            TokenKind::KwIn => write!(f, "in"),
            TokenKind::KwWhile => write!(f, "while"),
            TokenKind::KwDo => write!(f, "do"),
            TokenKind::KwContinue => write!(f, "continue"),
            TokenKind::KwBreak => write!(f, "break"),
            TokenKind::KwReturn => write!(f, "return"),
            TokenKind::KwBail => write!(f, "bail"),
            TokenKind::KwTry => write!(f, "try"),
            TokenKind::KwRetry => write!(f, "retry"),
            TokenKind::KwRecover => write!(f, "recover"),
            TokenKind::KwWarding => write!(f, "warding"),
            TokenKind::KwShared => write!(f, "shared"),
            TokenKind::KwImport => write!(f, "import"),
            TokenKind::KwVar => write!(f, "var"),
            TokenKind::KwConst => write!(f, "const"),
            TokenKind::KwFunc => write!(f, "func"),
            TokenKind::KwContract => write!(f, "contract"),
            TokenKind::KwPublic => write!(f, "public"),
            TokenKind::KwProtected => write!(f, "protected"),
            TokenKind::KwPrivate => write!(f, "private"),
            TokenKind::KwStrict => write!(f, "strict"),
            TokenKind::KwUnwarded => write!(f, "unwarded"),
            TokenKind::Eq => write!(f, "="),
            TokenKind::PlusEq => write!(f, "+="),
            TokenKind::MinusEq => write!(f, "-="),
            TokenKind::StarEq => write!(f, "*="),
            TokenKind::SlashEq => write!(f, "/="),
            TokenKind::PercentEq => write!(f, "%="),
            TokenKind::ShlEq => write!(f, "<<<="),
            TokenKind::ShrEq => write!(f, ">>>="),
            TokenKind::OrOr => write!(f, "||"),
            TokenKind::AndAnd => write!(f, "&&"),
            TokenKind::EqEq => write!(f, "=="),
            TokenKind::BangEq => write!(f, "!="),
            TokenKind::Lt => write!(f, "<"),
            TokenKind::LtEq => write!(f, "<="),
            TokenKind::Gt => write!(f, ">"),
            TokenKind::GtEq => write!(f, ">="),
            TokenKind::StreamOut => write!(f, "<<"),
            TokenKind::Pipe => write!(f, ">>"),
            TokenKind::BitShl => write!(f, "<<<"),
            TokenKind::BitShr => write!(f, ">>>"),
            TokenKind::PlusPlus => write!(f, "++"),
            TokenKind::MinusMinus => write!(f, "--"),
            TokenKind::Plus => write!(f, "+"),
            TokenKind::Minus => write!(f, "-"),
            TokenKind::Star => write!(f, "*"),
            TokenKind::Slash => write!(f, "/"),
            TokenKind::Percent => write!(f, "%"),
            TokenKind::Bang => write!(f, "!"),
            TokenKind::Tilde => write!(f, "~"),
            TokenKind::LParen => write!(f, "("),
            TokenKind::RParen => write!(f, ")"),
            TokenKind::LBrace => write!(f, "{{"),
            TokenKind::RBrace => write!(f, "}}"),
            TokenKind::LBracket => write!(f, "["),
            TokenKind::RBracket => write!(f, "]"),
            TokenKind::Semi => write!(f, ";"),
            TokenKind::Comma => write!(f, ","),
            TokenKind::Dot => write!(f, "."),
            TokenKind::Colon => write!(f, ":"),
            TokenKind::Eof => write!(f, "EOF"),
        }
    }
}
