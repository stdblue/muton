use std::fmt;

use crate::token::{Span, Token, TokenKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LexError {
    pub message: String,
    pub span: Span,
}

impl fmt::Display for LexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "LexError at {}:{}: {}",
            self.span.line, self.span.column, self.message
        )
    }
}

impl std::error::Error for LexError {}

pub struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    line: usize,
    column: usize,
}

impl<'a> Lexer<'a> {
    pub fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            line: 1,
            column: 1,
        }
    }

    pub fn tokenize(mut self) -> Result<Vec<Token>, LexError> {
        let mut tokens = Vec::new();
        loop {
            self.skip_whitespace_and_comments()?;
            let start = self.pos;
            let line = self.line;
            let col = self.column;

            let Some(ch) = self.peek() else {
                tokens.push(Token::new(TokenKind::Eof, Span::new(start, start, line, col)));
                break;
            };

            let kind = match ch {
                '"' => self.lex_string(start, line, col)?,
                '0'..='9' => self.lex_number(start, line, col)?,
                '.' => {
                    if self.peek_nth(1).is_some_and(|c| c.is_ascii_digit() || c == '_')
                        && self.has_digit_after_dot_and_underscores()
                    {
                        self.lex_float_leading_dot(start, line, col)?
                    } else {
                        self.bump();
                        TokenKind::Dot
                    }
                }
                c if is_ident_start(c) => self.lex_ident_or_keyword(),
                '(' => {
                    self.bump();
                    TokenKind::LParen
                }
                ')' => {
                    self.bump();
                    TokenKind::RParen
                }
                '{' => {
                    self.bump();
                    TokenKind::LBrace
                }
                '}' => {
                    self.bump();
                    TokenKind::RBrace
                }
                '[' => {
                    self.bump();
                    TokenKind::LBracket
                }
                ']' => {
                    self.bump();
                    TokenKind::RBracket
                }
                ';' => {
                    self.bump();
                    TokenKind::Semi
                }
                ',' => {
                    self.bump();
                    TokenKind::Comma
                }
                ':' => {
                    self.bump();
                    TokenKind::Colon
                }
                '~' => {
                    self.bump();
                    return Err(LexError {
                        message: "unary '~' operator is removed (ADR-013); use 'muton.math:bit_not' instead".to_string(),
                        span: Span::new(start, self.pos, line, col),
                    });
                }
                '+' => {
                    self.bump();
                    match self.peek() {
                        Some('+') => {
                            self.bump();
                            return Err(LexError {
                                message: "'++' operator is removed (ADR-013); use '+= 1' instead".to_string(),
                                span: Span::new(start, self.pos, line, col),
                            });
                        }
                        Some('=') => {
                            self.bump();
                            TokenKind::PlusEq
                        }
                        _ => TokenKind::Plus,
                    }
                }
                '-' => {
                    self.bump();
                    match self.peek() {
                        Some('-') => {
                            self.bump();
                            return Err(LexError {
                                message: "'--' operator is removed (ADR-013); use '-= 1' instead".to_string(),
                                span: Span::new(start, self.pos, line, col),
                            });
                        }
                        Some('=') => {
                            self.bump();
                            TokenKind::MinusEq
                        }
                        _ => TokenKind::Minus,
                    }
                }
                '*' => {
                    self.bump();
                    if self.peek() == Some('=') {
                        self.bump();
                        TokenKind::StarEq
                    } else {
                        TokenKind::Star
                    }
                }
                '/' => {
                    self.bump();
                    if self.peek() == Some('=') {
                        self.bump();
                        TokenKind::SlashEq
                    } else {
                        TokenKind::Slash
                    }
                }
                '%' => {
                    self.bump();
                    if self.peek() == Some('=') {
                        self.bump();
                        TokenKind::PercentEq
                    } else {
                        TokenKind::Percent
                    }
                }
                '=' => {
                    self.bump();
                    if self.peek() == Some('=') {
                        self.bump();
                        TokenKind::EqEq
                    } else {
                        TokenKind::Eq
                    }
                }
                '!' => {
                    self.bump();
                    if self.peek() == Some('=') {
                        self.bump();
                        TokenKind::BangEq
                    } else {
                        TokenKind::Bang
                    }
                }
                '<' => {
                    self.bump();
                    match self.peek() {
                        Some('<') => {
                            self.bump();
                            if self.peek() == Some('<') {
                                self.bump();
                                if self.peek() == Some('=') {
                                    self.bump();
                                    TokenKind::ShlEq
                                } else {
                                    TokenKind::BitShl
                                }
                            } else {
                                TokenKind::StreamOut
                            }
                        }
                        Some('=') => {
                            self.bump();
                            TokenKind::LtEq
                        }
                        _ => TokenKind::Lt,
                    }
                }
                '>' => {
                    self.bump();
                    match self.peek() {
                        Some('>') => {
                            self.bump();
                            if self.peek() == Some('>') {
                                self.bump();
                                if self.peek() == Some('=') {
                                    self.bump();
                                    TokenKind::ShrEq
                                } else {
                                    TokenKind::BitShr
                                }
                            } else {
                                TokenKind::Pipe
                            }
                        }
                        Some('=') => {
                            self.bump();
                            TokenKind::GtEq
                        }
                        _ => TokenKind::Gt,
                    }
                }
                '|' => {
                    self.bump();
                    if self.peek() == Some('|') {
                        self.bump();
                        TokenKind::OrOr
                    } else {
                        return Err(LexError {
                            message: "unexpected character '|' (did you mean '||'?)".into(),
                            span: Span::new(start, self.pos, line, col),
                        });
                    }
                }
                '&' => {
                    self.bump();
                    if self.peek() == Some('&') {
                        self.bump();
                        TokenKind::AndAnd
                    } else {
                        return Err(LexError {
                            message: "unexpected character '&' (did you mean '&&'?)".into(),
                            span: Span::new(start, self.pos, line, col),
                        });
                    }
                }
                other => {
                    self.bump();
                    return Err(LexError {
                        message: format!("unexpected character '{other}'"),
                        span: Span::new(start, self.pos, line, col),
                    });
                }
            };

            tokens.push(Token::new(kind, Span::new(start, self.pos, line, col)));
        }

        Ok(tokens)
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn peek_nth(&self, n: usize) -> Option<char> {
        self.rest().chars().nth(n)
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(ch)
    }

    fn starts_with(&self, s: &str) -> bool {
        self.rest().starts_with(s)
    }

    fn skip_whitespace_and_comments(&mut self) -> Result<(), LexError> {
        loop {
            while let Some(ch) = self.peek() {
                if ch.is_whitespace() {
                    self.bump();
                } else {
                    break;
                }
            }

            if self.starts_with("//") {
                while let Some(ch) = self.peek() {
                    if ch == '\n' {
                        break;
                    }
                    self.bump();
                }
                continue;
            }

            if self.starts_with("/*") {
                let start = self.pos;
                let line = self.line;
                let col = self.column;
                self.bump();
                self.bump();
                let mut closed = false;
                while self.peek().is_some() {
                    if self.starts_with("*/") {
                        self.bump();
                        self.bump();
                        closed = true;
                        break;
                    }
                    self.bump();
                }
                if !closed {
                    return Err(LexError {
                        message: "unterminated block comment '/* ... */'".into(),
                        span: Span::new(start, self.pos, line, col),
                    });
                }
                continue;
            }

            break;
        }
        Ok(())
    }

    fn has_digit_after_dot_and_underscores(&self) -> bool {
        let mut chars = self.rest().chars();
        if chars.next() != Some('.') {
            return false;
        }
        for c in chars {
            if c == '_' {
                continue;
            }
            return c.is_ascii_digit();
        }
        false
    }

    fn lex_string(&mut self, start: usize, line: usize, col: usize) -> Result<TokenKind, LexError> {
        self.bump(); // opening '"'
        let mut buf = String::new();
        while let Some(ch) = self.bump() {
            match ch {
                '"' => return Ok(TokenKind::String(buf)),
                '\\' => {
                    let Some(esc) = self.bump() else {
                        return Err(LexError {
                            message: "unterminated escape sequence in string literal".into(),
                            span: Span::new(start, self.pos, line, col),
                        });
                    };
                    match esc {
                        '"' => buf.push('"'),
                        '\\' => buf.push('\\'),
                        'n' => buf.push('\n'),
                        'r' => buf.push('\r'),
                        't' => buf.push('\t'),
                        '0' => buf.push('\0'),
                        other => {
                            buf.push('\\');
                            buf.push(other);
                        }
                    }
                }
                '\n' => {
                    return Err(LexError {
                        message: "unterminated string literal before newline".into(),
                        span: Span::new(start, self.pos, line, col),
                    });
                }
                other => buf.push(other),
            }
        }
        Err(LexError {
            message: "unterminated string literal".into(),
            span: Span::new(start, self.pos, line, col),
        })
    }

    fn lex_number(&mut self, start: usize, line: usize, col: usize) -> Result<TokenKind, LexError> {
        // Hexadecimal: 0x / 0X
        if self.starts_with("0x") || self.starts_with("0X") {
            self.bump();
            self.bump();
            let mut digits = String::new();
            while let Some(c) = self.peek() {
                if c.is_ascii_hexdigit() {
                    digits.push(c);
                    self.bump();
                } else if c == '_' {
                    self.bump();
                } else {
                    break;
                }
            }
            if digits.is_empty() {
                return Err(LexError {
                    message: "hexadecimal literal requires at least one hex digit".into(),
                    span: Span::new(start, self.pos, line, col),
                });
            }
            let val = i64::from_str_radix(&digits, 16).map_err(|e| LexError {
                message: format!("invalid hexadecimal literal: {e}"),
                span: Span::new(start, self.pos, line, col),
            })?;
            return Ok(TokenKind::Int(val));
        }

        // Binary: 0b / 0B
        if self.starts_with("0b") || self.starts_with("0B") {
            self.bump();
            self.bump();
            let mut digits = String::new();
            while let Some(c) = self.peek() {
                if c == '0' || c == '1' {
                    digits.push(c);
                    self.bump();
                } else if c == '_' {
                    self.bump();
                } else if c.is_ascii_digit() {
                    self.bump();
                    return Err(LexError {
                        message: format!("invalid digit '{c}' in binary literal"),
                        span: Span::new(start, self.pos, line, col),
                    });
                } else {
                    break;
                }
            }
            if digits.is_empty() {
                return Err(LexError {
                    message: "binary literal requires at least one binary digit".into(),
                    span: Span::new(start, self.pos, line, col),
                });
            }
            let val = i64::from_str_radix(&digits, 2).map_err(|e| LexError {
                message: format!("invalid binary literal: {e}"),
                span: Span::new(start, self.pos, line, col),
            })?;
            return Ok(TokenKind::Int(val));
        }

        // Starts with '0': could be 0, float (0.5 / 0e5), or octal (037 / 0_3)
        if self.peek() == Some('0') {
            self.bump();
            match self.peek() {
                Some('.') | Some('e') | Some('E') => {
                    return self.lex_float_after_int_part("0".to_string(), start, line, col);
                }
                Some(c) if c.is_ascii_digit() || c == '_' => {
                    let mut digits = String::new();
                    while let Some(ch) = self.peek() {
                        if ('0'..='7').contains(&ch) {
                            digits.push(ch);
                            self.bump();
                        } else if ch == '_' {
                            self.bump();
                        } else if ch == '8' || ch == '9' {
                            self.bump();
                            return Err(LexError {
                                message: format!("invalid digit '{ch}' in octal literal"),
                                span: Span::new(start, self.pos, line, col),
                            });
                        } else {
                            break;
                        }
                    }
                    if digits.is_empty() {
                        return Err(LexError {
                            message: "octal literal requires at least one octal digit after '0'"
                                .into(),
                            span: Span::new(start, self.pos, line, col),
                        });
                    }
                    let val = i64::from_str_radix(&digits, 8).map_err(|e| LexError {
                        message: format!("invalid octal literal: {e}"),
                        span: Span::new(start, self.pos, line, col),
                    })?;
                    return Ok(TokenKind::Int(val));
                }
                _ => return Ok(TokenKind::Int(0)),
            }
        }

        // Decimal integer or float
        let mut int_digits = String::new();
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                int_digits.push(c);
                self.bump();
            } else if c == '_' {
                self.bump();
            } else {
                break;
            }
        }

        if matches!(self.peek(), Some('.') | Some('e') | Some('E')) {
            // Only treat '.' as float if it is NOT followed by an identifier start (e.g. `123.foo`)
            if self.peek() == Some('.')
                && self.peek_nth(1).is_some_and(|c| is_ident_start(c) && c != '_')
            {
                let val = int_digits.parse::<i64>().map_err(|e| LexError {
                    message: format!("invalid decimal literal: {e}"),
                    span: Span::new(start, self.pos, line, col),
                })?;
                return Ok(TokenKind::Int(val));
            }
            return self.lex_float_after_int_part(int_digits, start, line, col);
        }

        let val = int_digits.parse::<i64>().map_err(|e| LexError {
            message: format!("invalid decimal literal: {e}"),
            span: Span::new(start, self.pos, line, col),
        })?;
        Ok(TokenKind::Int(val))
    }

    fn lex_float_leading_dot(
        &mut self,
        start: usize,
        line: usize,
        col: usize,
    ) -> Result<TokenKind, LexError> {
        self.lex_float_after_int_part("0".to_string(), start, line, col)
    }

    fn lex_float_after_int_part(
        &mut self,
        mut buf: String,
        start: usize,
        line: usize,
        col: usize,
    ) -> Result<TokenKind, LexError> {
        if self.peek() == Some('.') {
            self.bump();
            buf.push('.');
            let mut frac_digits = String::new();
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() {
                    frac_digits.push(c);
                    self.bump();
                } else if c == '_' {
                    self.bump();
                } else {
                    break;
                }
            }
            if frac_digits.is_empty() {
                buf.push('0');
            } else {
                buf.push_str(&frac_digits);
            }
        }

        if matches!(self.peek(), Some('e') | Some('E')) {
            self.bump();
            buf.push('e');
            if let Some(sign @ ('+' | '-')) = self.peek() {
                self.bump();
                buf.push(sign);
            }
            let mut exp_digits = String::new();
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() {
                    exp_digits.push(c);
                    self.bump();
                } else if c == '_' {
                    self.bump();
                } else {
                    break;
                }
            }
            if exp_digits.is_empty() {
                return Err(LexError {
                    message: "floating-point exponent requires at least one digit".into(),
                    span: Span::new(start, self.pos, line, col),
                });
            }
            buf.push_str(&exp_digits);
        }

        let val = buf.parse::<f64>().map_err(|e| LexError {
            message: format!("invalid floating-point literal: {e}"),
            span: Span::new(start, self.pos, line, col),
        })?;
        Ok(TokenKind::Float(val))
    }

    fn lex_ident_or_keyword(&mut self) -> TokenKind {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if is_ident_cont(c) {
                self.bump();
            } else {
                break;
            }
        }
        let text = &self.src[start..self.pos];
        match text {
            "true" => TokenKind::Bool(true),
            "false" => TokenKind::Bool(false),
            "integer" => TokenKind::KwInteger,
            "float" => TokenKind::KwFloat,
            "string" => TokenKind::KwString,
            "bool" => TokenKind::KwBool,
            "array" => TokenKind::KwArray,
            "byte" => TokenKind::KwByte,
            "loop" => TokenKind::KwLoop,
            "define" => TokenKind::KwDefine,
            "condition" => TokenKind::KwCondition,
            "if" => TokenKind::KwIf,
            "else" => TokenKind::KwElse,
            "switch" => TokenKind::KwSwitch,
            "case" => TokenKind::KwCase,
            "default" => TokenKind::KwDefault,
            "for" => TokenKind::KwFor,
            "foreach" => TokenKind::KwForeach,
            "in" => TokenKind::KwIn,
            "while" => TokenKind::KwWhile,
            "do" => TokenKind::KwDo,
            "continue" => TokenKind::KwContinue,
            "break" => TokenKind::KwBreak,
            "return" => TokenKind::KwReturn,
            "bail" => TokenKind::KwBail,
            "try" => TokenKind::KwTry,
            "retry" => TokenKind::KwRetry,
            "recover" => TokenKind::KwRecover,
            "warding" => TokenKind::KwWarding,
            "shared" => TokenKind::KwShared,
            "import" => TokenKind::KwImport,
            "use" => TokenKind::KwUse,
            "as" => TokenKind::KwAs,
            "var" => TokenKind::KwVar,
            "const" => TokenKind::KwConst,
            "func" => TokenKind::KwFunc,
            "contract" => TokenKind::KwContract,
            "public" => TokenKind::KwPublic,
            "protected" => TokenKind::KwProtected,
            "private" => TokenKind::KwPrivate,
            "strict" => TokenKind::KwStrict,
            "unwarded" => TokenKind::KwUnwarded,
            _ => TokenKind::Ident(text.to_string()),
        }
    }
}

fn is_ident_start(c: char) -> bool {
    c == '_' || c.is_alphabetic()
}

fn is_ident_cont(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}
