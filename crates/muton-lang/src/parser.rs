use std::fmt;

use crate::ast::*;
use crate::token::{Span, Token, TokenKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub message: String,
    pub span: Span,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ParseError at {}:{}: {}",
            self.span.line, self.span.column, self.message
        )
    }
}

impl std::error::Error for ParseError {}

/// Deepest nesting of blocks and expressions in a script. Parsing and the later passes recurse
/// once per level, so a deeper script would overflow the stack and abort the engine.
const MAX_NESTING: usize = 200;
/// Most operators (`+`, `<<`, `>>`, `.`, `:msg`, ...) chained at one level of an expression.
const MAX_CHAIN: usize = 1_000;

pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    in_returnable_depth: usize,
    in_module_depth: usize,
    nesting: usize,
}

impl Parser {
    pub fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            pos: 0,
            in_returnable_depth: 0,
            in_module_depth: 0,
            nesting: 0,
        }
    }

    pub fn parse_program(&mut self) -> Result<Program, ParseError> {
        let mut items = Vec::new();
        while !self.is_eof() {
            items.push(self.parse_item()?);
        }
        Ok(Program { items })
    }

    fn peek(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().expect("tokens must contain Eof"))
    }

    fn peek_nth(&self, offset: usize) -> &Token {
        self.tokens
            .get(self.pos + offset)
            .unwrap_or_else(|| self.tokens.last().expect("tokens must contain Eof"))
    }

    fn is_eof(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Eof)
    }

    fn bump(&mut self) -> Token {
        let tok = self.peek().clone();
        if !matches!(tok.kind, TokenKind::Eof) {
            self.pos += 1;
        }
        tok
    }

    fn check(&self, kind: &TokenKind) -> bool {
        &self.peek().kind == kind
    }

    fn eat(&mut self, kind: &TokenKind) -> Option<Token> {
        if self.check(kind) {
            Some(self.bump())
        } else {
            None
        }
    }

    fn expect(&mut self, kind: &TokenKind) -> Result<Token, ParseError> {
        if self.check(kind) {
            Ok(self.bump())
        } else {
            let tok = self.peek().clone();
            Err(ParseError {
                message: format!("expected '{}', found '{}'", kind, tok.kind),
                span: tok.span,
            })
        }
    }

    fn is_ident_like(kind: &TokenKind) -> bool {
        matches!(kind, TokenKind::Ident(_) | TokenKind::KwShared)
    }

    fn expect_ident(&mut self) -> Result<(String, Span), ParseError> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Ident(name) => {
                self.bump();
                Ok((name, tok.span))
            }
            TokenKind::KwShared => {
                self.bump();
                Ok(("shared".to_string(), tok.span))
            }
            TokenKind::KwFunc => Err(ParseError {
                message: "lambda expressions are only allowed in call argument positions (ADR-020)"
                    .to_string(),
                span: tok.span,
            }),
            _ => Err(ParseError {
                message: format!("expected identifier, found '{}'", tok.kind),
                span: tok.span,
            }),
        }
    }

    fn expect_func_name(&mut self) -> Result<(String, Span), ParseError> {
        if let Some(ty_name) = self.peek().kind.type_keyword_name() {
            let tok = self.bump();
            return Ok((ty_name.to_string(), tok.span));
        }
        self.expect_ident()
    }

    fn parse_qualified_ident(&mut self) -> Result<(Vec<String>, Span), ParseError> {
        let (first, mut span) = self.expect_ident()?;
        let mut parts = vec![first];
        while self.eat(&TokenKind::Dot).is_some() {
            let (next, next_span) = self.expect_func_name()?;
            span = span.merge(next_span);
            parts.push(next);
        }
        Ok((parts, span))
    }

    fn is_module_shorthand_at(&self, mut offset: usize) -> bool {
        if !Self::is_ident_like(&self.peek_nth(offset).kind) {
            return false;
        }
        offset += 1;
        while matches!(self.peek_nth(offset).kind, TokenKind::Dot) {
            offset += 1;
            if !Self::is_ident_like(&self.peek_nth(offset).kind) {
                return false;
            }
            offset += 1;
        }
        // ADR-016: optional `: ContractA, ContractB` before `{`
        if matches!(self.peek_nth(offset).kind, TokenKind::Colon) {
            offset += 1;
            loop {
                if !Self::is_ident_like(&self.peek_nth(offset).kind) {
                    return false;
                }
                offset += 1;
                while matches!(self.peek_nth(offset).kind, TokenKind::Dot) {
                    offset += 1;
                    if !Self::is_ident_like(&self.peek_nth(offset).kind) {
                        return false;
                    }
                    offset += 1;
                }
                if matches!(self.peek_nth(offset).kind, TokenKind::Comma) {
                    offset += 1;
                } else {
                    break;
                }
            }
        }
        matches!(self.peek_nth(offset).kind, TokenKind::LBrace)
    }

    fn parse_item(&mut self) -> Result<Item, ParseError> {
        self.nested(Self::parse_item_inner)
    }

    fn parse_item_inner(&mut self) -> Result<Item, ParseError> {
        match &self.peek().kind {
            TokenKind::KwImport => {
                if self.in_module_depth > 0 {
                    let tok = self.peek().clone();
                    return Err(ParseError {
                        message: "import is only allowed at file top level (ADR-003)".to_string(),
                        span: tok.span,
                    });
                }
                self.parse_import()
            }
            TokenKind::KwUse => Ok(Item::Stmt(self.parse_use()?)),
            TokenKind::KwConst => {
                let mut look = 1;
                while matches!(
                    self.peek_nth(look).kind,
                    TokenKind::KwWarding | TokenKind::KwUnwarded
                ) {
                    look += 1;
                }
                if self.is_module_shorthand_at(look) {
                    let c_tok = self.bump();
                    self.parse_module(Visibility::Private, true, false, Some(c_tok.span))
                } else {
                    Ok(Item::Stmt(self.parse_stmt()?))
                }
            }
            k if Self::is_ident_like(k) && self.is_module_shorthand_at(0) => {
                self.parse_module(Visibility::Private, false, false, None)
            }
            TokenKind::KwContract => Ok(Item::Contract(
                self.parse_contract(Visibility::Private, None)?,
            )),
            TokenKind::KwFunc => Ok(Item::Func(self.parse_func(
                Visibility::Private,
                BlockModifiers::default(),
                None,
            )?)),
            TokenKind::KwPublic | TokenKind::KwProtected | TokenKind::KwPrivate => {
                // Peek past optional visibility + block modifiers to see if a boundary declaration or `func` follows
                let mut look = 1;
                let mut saw_strict = false;
                while matches!(
                    self.peek_nth(look).kind,
                    TokenKind::KwStrict | TokenKind::KwWarding | TokenKind::KwUnwarded
                ) {
                    if matches!(self.peek_nth(look).kind, TokenKind::KwStrict) {
                        saw_strict = true;
                    }
                    look += 1;
                }
                match &self.peek_nth(look).kind {
                    TokenKind::KwShared
                        if look == 1
                            && !matches!(
                                self.peek_nth(2).kind,
                                TokenKind::Dot | TokenKind::LBrace
                            ) =>
                    {
                        let vis_tok = self.bump();
                        let _shared_tok = self.bump();
                        let vis = token_to_visibility(&vis_tok.kind);
                        let is_const = self.eat(&TokenKind::KwConst).is_some();
                        self.parse_module(vis, is_const, true, Some(vis_tok.span))
                    }
                    TokenKind::KwConst if look == 1 => {
                        let mut c_look = 2;
                        while matches!(
                            self.peek_nth(c_look).kind,
                            TokenKind::KwWarding | TokenKind::KwUnwarded
                        ) {
                            c_look += 1;
                        }
                        if self.is_module_shorthand_at(c_look) {
                            let vis_tok = self.bump();
                            let _const_tok = self.bump();
                            let vis = token_to_visibility(&vis_tok.kind);
                            self.parse_module(vis, true, false, Some(vis_tok.span))
                        } else {
                            Ok(Item::Stmt(self.parse_stmt()?))
                        }
                    }
                    k if !saw_strict
                        && Self::is_ident_like(k)
                        && self.is_module_shorthand_at(look) =>
                    {
                        let vis_tok = self.bump();
                        let vis = token_to_visibility(&vis_tok.kind);
                        self.parse_module(vis, false, false, Some(vis_tok.span))
                    }
                    TokenKind::KwContract if look == 1 => {
                        let vis_tok = self.bump();
                        let vis = token_to_visibility(&vis_tok.kind);
                        Ok(Item::Contract(self.parse_contract(vis, Some(vis_tok.span))?))
                    }
                    TokenKind::KwFunc if !saw_strict => {
                        let vis_tok = self.bump();
                        let vis = token_to_visibility(&vis_tok.kind);
                        let (mods, _) = self.parse_block_modifiers()?;
                        Ok(Item::Func(self.parse_func(vis, mods, Some(vis_tok.span))?))
                    }
                    TokenKind::KwFunc if saw_strict => {
                        let tok = self.peek_nth(look - 1).clone();
                        Err(ParseError {
                            message: "'strict' is no longer a block or func modifier; declare 'strict var' instead (ADR-018)".to_string(),
                            span: tok.span,
                        })
                    }
                    k if Self::is_ident_like(k) && self.is_script_include_at(look) => {
                        let vis_tok = self.peek().clone();
                        Err(ParseError {
                            message: "cannot attach visibility modifier ('public'/'protected'/'private') to script include".to_string(),
                            span: vis_tok.span,
                        })
                    }
                    _ => Ok(Item::Stmt(self.parse_stmt()?)),
                }
            }
            TokenKind::KwStrict | TokenKind::KwWarding | TokenKind::KwUnwarded => {
                let mut look = 0;
                let mut saw_strict = false;
                while matches!(
                    self.peek_nth(look).kind,
                    TokenKind::KwStrict | TokenKind::KwWarding | TokenKind::KwUnwarded
                ) {
                    if matches!(self.peek_nth(look).kind, TokenKind::KwStrict) {
                        saw_strict = true;
                    }
                    look += 1;
                }
                if matches!(self.peek_nth(look).kind, TokenKind::KwFunc) {
                    if saw_strict {
                        let tok = self.peek().clone();
                        return Err(ParseError {
                            message: "'strict' is no longer a block or func modifier; declare 'strict var' instead (ADR-018)".to_string(),
                            span: tok.span,
                        });
                    }
                    let (mods, mod_span) = self.parse_block_modifiers()?;
                    Ok(Item::Func(self.parse_func(
                        Visibility::Private,
                        mods,
                        mod_span,
                    )?))
                } else if !saw_strict && self.is_module_shorthand_at(look) {
                    self.parse_module(Visibility::Private, false, false, None)
                } else {
                    Ok(Item::Stmt(self.parse_stmt()?))
                }
            }
            _ => Ok(Item::Stmt(self.parse_stmt()?)),
        }
    }

    fn parse_contract(
        &mut self,
        visibility: Visibility,
        prefix_span: Option<Span>,
    ) -> Result<ContractDecl, ParseError> {
        let kw = self.expect(&TokenKind::KwContract)?;
        let start_span = prefix_span.unwrap_or(kw.span);
        let (name, _) = self.expect_ident()?;
        self.expect(&TokenKind::LBrace)?;
        let mut members = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            match self.peek().kind {
                TokenKind::KwVar | TokenKind::KwConst => {
                    let is_const = matches!(self.peek().kind, TokenKind::KwConst);
                    let v_kw = self.bump();
                    let (m_name, _) = self.expect_ident()?;
                    let type_hint = if self.eat(&TokenKind::Colon).is_some() {
                        Some(self.parse_type_name()?.0)
                    } else {
                        None
                    };
                    let semi = self.expect(&TokenKind::Semi)?;
                    members.push(ContractMember::Var {
                        is_const,
                        name: m_name,
                        type_hint,
                        span: v_kw.span.merge(semi.span),
                    });
                }
                TokenKind::KwFunc => {
                    let f_kw = self.bump();
                    let (m_name, _) = self.expect_func_name()?;
                    let mut param_types = Vec::new();
                    if self.eat(&TokenKind::LParen).is_some() {
                        if !self.check(&TokenKind::RParen) {
                            let p = self.parse_func_param()?;
                            param_types.push(p.type_hint);
                            while self.eat(&TokenKind::Comma).is_some() {
                                if self.check(&TokenKind::RParen) {
                                    break;
                                }
                                let p = self.parse_func_param()?;
                                param_types.push(p.type_hint);
                            }
                        }
                        self.expect(&TokenKind::RParen)?;
                    }
                    let return_type = if self.eat(&TokenKind::Colon).is_some() {
                        Some(self.parse_type_name()?.0)
                    } else {
                        None
                    };
                    let semi = self.expect(&TokenKind::Semi)?;
                    let param_count = param_types.len();
                    members.push(ContractMember::Func {
                        name: m_name,
                        param_count,
                        param_types,
                        return_type,
                        span: f_kw.span.merge(semi.span),
                    });
                }
                _ => {
                    let tok = self.peek().clone();
                    return Err(ParseError {
                        message: format!(
                            "expected 'var', 'const', or 'func' inside contract, found '{}'",
                            tok.kind
                        ),
                        span: tok.span,
                    });
                }
            }
        }
        let close = self.expect(&TokenKind::RBrace)?;
        Ok(ContractDecl {
            visibility,
            name,
            members,
            span: start_span.merge(close.span),
            source: DefSource::default(),
        })
    }

    fn parse_func(
        &mut self,
        visibility: Visibility,
        modifiers: BlockModifiers,
        prefix_span: Option<Span>,
    ) -> Result<FuncDecl, ParseError> {
        let kw = self.expect(&TokenKind::KwFunc)?;
        let start_span = prefix_span.unwrap_or(kw.span);
        let (name, _) = self.expect_func_name()?;

        let (target_param, target_contract) = if self.eat(&TokenKind::Lt).is_some() {
            let (tp, _) = self.expect_ident()?;
            let contract = if self.eat(&TokenKind::Colon).is_some() {
                Some(self.parse_qualified_ident()?.0)
            } else {
                None
            };
            self.expect(&TokenKind::Gt)?;
            (Some(tp), contract)
        } else {
            (None, None)
        };

        let mut params = Vec::new();
        if self.eat(&TokenKind::LParen).is_some() {
            if !self.check(&TokenKind::RParen) {
                params.push(self.parse_func_param()?);
                while self.eat(&TokenKind::Comma).is_some() {
                    if self.check(&TokenKind::RParen) {
                        break;
                    }
                    params.push(self.parse_func_param()?);
                }
            }
            self.expect(&TokenKind::RParen)?;
        }

        // ADR-016: optional return type annotation `: type_name`
        let return_type = if self.eat(&TokenKind::Colon).is_some() {
            Some(self.parse_type_name()?.0)
        } else {
            None
        };

        self.in_returnable_depth += 1;
        let body_res = self.parse_brace_stmts();
        self.in_returnable_depth -= 1;
        let (body, body_span) = body_res?;
        Ok(FuncDecl {
            visibility,
            modifiers,
            name,
            target_param,
            target_contract,
            params,
            return_type,
            body,
            span: start_span.merge(body_span),
            source: DefSource::default(),
        })
    }

    fn parse_func_param(&mut self) -> Result<FuncParam, ParseError> {
        let (name, mut span) = self.expect_ident()?;
        let type_hint = if self.eat(&TokenKind::Colon).is_some() {
            let (ty, ty_span) = self.parse_type_name()?;
            span = span.merge(ty_span);
            Some(ty)
        } else {
            None
        };
        Ok(FuncParam {
            name,
            type_hint,
            span,
        })
    }

    fn parse_import(&mut self) -> Result<Item, ParseError> {
        let kw = self.expect(&TokenKind::KwImport)?;
        let (path, _) = self.parse_qualified_ident()?;
        let alias = if self.eat(&TokenKind::KwAs).is_some() {
            let (a, _) = self.expect_ident()?;
            Some(a)
        } else {
            None
        };
        let semi = self.expect(&TokenKind::Semi)?;
        Ok(Item::Import {
            path,
            alias,
            span: kw.span.merge(semi.span),
        })
    }

    fn parse_use(&mut self) -> Result<Stmt, ParseError> {
        let kw = self.expect(&TokenKind::KwUse)?;
        let (path, _) = self.parse_qualified_ident()?;
        self.expect(&TokenKind::KwAs)?;
        let (alias, _) = self.expect_ident()?;
        let semi = self.expect(&TokenKind::Semi)?;
        Ok(Stmt::Use {
            path,
            alias,
            span: kw.span.merge(semi.span),
        })
    }

    fn parse_module(
        &mut self,
        visibility: Visibility,
        is_const: bool,
        is_shared: bool,
        pub_span: Option<Span>,
    ) -> Result<Item, ParseError> {
        let mut kind: Option<SpaceKind> = None;
        let mut kw_span: Option<Span> = None;
        loop {
            match self.peek().kind {
                TokenKind::KwWarding => {
                    let t = self.bump();
                    if kind == Some(SpaceKind::Unwarded) {
                        return Err(ParseError {
                            message: "cannot specify both 'warding' and 'unwarded'".to_string(),
                            span: t.span,
                        });
                    }
                    kind = Some(SpaceKind::Warding);
                    kw_span = Some(kw_span.map_or(t.span, |s| s.merge(t.span)));
                }
                TokenKind::KwUnwarded => {
                    let t = self.bump();
                    if kind == Some(SpaceKind::Warding) {
                        return Err(ParseError {
                            message: "cannot specify both 'warding' and 'unwarded'".to_string(),
                            span: t.span,
                        });
                    }
                    kind = Some(SpaceKind::Unwarded);
                    kw_span = Some(kw_span.map_or(t.span, |s| s.merge(t.span)));
                }
                _ => break,
            }
        }
        let kind = kind.unwrap_or(SpaceKind::Warding);
        let (path, path_span) = self.parse_qualified_ident()?;
        let start_span = pub_span.or(kw_span).unwrap_or(path_span);
        // ADR-016: optional `: ContractA, ContractB` contract list on module_decl
        let mut contracts = Vec::new();
        if self.eat(&TokenKind::Colon).is_some() {
            contracts.push(self.parse_qualified_ident()?.0);
            while self.eat(&TokenKind::Comma).is_some() {
                contracts.push(self.parse_qualified_ident()?.0);
            }
        }
        self.expect(&TokenKind::LBrace)?;
        self.in_module_depth += 1;
        let mut items = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            match self.parse_item() {
                Ok(it) => items.push(it),
                Err(e) => {
                    self.in_module_depth -= 1;
                    return Err(e);
                }
            }
        }
        self.in_module_depth -= 1;
        let end = self.expect(&TokenKind::RBrace)?;
        Ok(Item::Module {
            visibility,
            is_const,
            is_shared,
            kind,
            path,
            contracts,
            items,
            span: start_span.merge(end.span),
        })
    }

    fn parse_block_modifiers(&mut self) -> Result<(BlockModifiers, Option<Span>), ParseError> {
        let mut mods = BlockModifiers::default();
        let mut span: Option<Span> = None;
        loop {
            match self.peek().kind {
                TokenKind::KwStrict => {
                    let t = self.bump();
                    return Err(ParseError {
                        message: "'strict' is no longer a block or func modifier; declare 'strict var' instead (ADR-018)".to_string(),
                        span: t.span,
                    });
                }
                TokenKind::KwWarding => {
                    let t = self.bump();
                    if mods.warding == Some(SpaceKind::Unwarded) {
                        return Err(ParseError {
                            message: "cannot specify both 'warding' and 'unwarded'".to_string(),
                            span: t.span,
                        });
                    }
                    mods.warding = Some(SpaceKind::Warding);
                    span = Some(span.map_or(t.span, |s| s.merge(t.span)));
                }
                TokenKind::KwUnwarded => {
                    let t = self.bump();
                    if mods.warding == Some(SpaceKind::Warding) {
                        return Err(ParseError {
                            message: "cannot specify both 'warding' and 'unwarded'".to_string(),
                            span: t.span,
                        });
                    }
                    mods.warding = Some(SpaceKind::Unwarded);
                    span = Some(span.map_or(t.span, |s| s.merge(t.span)));
                }
                _ => break,
            }
        }
        Ok((mods, span))
    }

    /// Run `parse` one nesting level deeper.
    fn nested<T>(
        &mut self,
        parse: impl FnOnce(&mut Self) -> Result<T, ParseError>,
    ) -> Result<T, ParseError> {
        if self.nesting >= MAX_NESTING {
            return Err(ParseError {
                message: format!("nesting is too deep (limit: {MAX_NESTING} levels)"),
                span: self.peek().span,
            });
        }
        self.nesting += 1;
        let res = parse(self);
        self.nesting -= 1;
        res
    }

    /// Count one more operator in a chain, which makes the expression tree one level deeper.
    fn chain(&self, count: &mut usize) -> Result<(), ParseError> {
        *count += 1;
        if *count > MAX_CHAIN {
            return Err(ParseError {
                message: format!(
                    "too many chained operators in one expression (limit: {MAX_CHAIN}); split it into several statements"
                ),
                span: self.peek().span,
            });
        }
        Ok(())
    }

    fn parse_brace_stmts(&mut self) -> Result<(Vec<Stmt>, Span), ParseError> {
        let open = self.expect(&TokenKind::LBrace)?;
        let mut stmts = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            stmts.push(self.parse_stmt()?);
        }
        let close = self.expect(&TokenKind::RBrace)?;
        Ok((stmts, open.span.merge(close.span)))
    }

    /// Returns true if tokens starting at `offset` match `<qualified_ident> (':' <contracts>)? <string_literal>`.
    fn is_script_include_at(&self, mut offset: usize) -> bool {
        if !Self::is_ident_like(&self.peek_nth(offset).kind) {
            return false;
        }
        offset += 1;
        while matches!(self.peek_nth(offset).kind, TokenKind::Dot) {
            offset += 1;
            if !Self::is_ident_like(&self.peek_nth(offset).kind) {
                return false;
            }
            offset += 1;
        }
        if matches!(self.peek_nth(offset).kind, TokenKind::Colon) {
            offset += 1;
            loop {
                if !Self::is_ident_like(&self.peek_nth(offset).kind) {
                    return false;
                }
                offset += 1;
                while matches!(self.peek_nth(offset).kind, TokenKind::Dot) {
                    offset += 1;
                    if !Self::is_ident_like(&self.peek_nth(offset).kind) {
                        return false;
                    }
                    offset += 1;
                }
                if matches!(self.peek_nth(offset).kind, TokenKind::Comma) {
                    offset += 1;
                } else {
                    break;
                }
            }
        }
        matches!(self.peek_nth(offset).kind, TokenKind::String(_))
    }

    fn parse_stmt(&mut self) -> Result<Stmt, ParseError> {
        self.nested(Self::parse_stmt_inner)
    }

    fn parse_stmt_inner(&mut self) -> Result<Stmt, ParseError> {
        if matches!(self.peek().kind, TokenKind::KwWarding | TokenKind::KwUnwarded) {
            let (modifiers, mod_span) = self.parse_block_modifiers()?;
            let start = mod_span.unwrap();
            if Self::is_ident_like(&self.peek().kind) && self.is_script_include_at(0) {
                let kind = modifiers.warding.ok_or_else(|| ParseError {
                    message: "script include requires 'warding' or 'unwarded'".to_string(),
                    span: start,
                })?;
                let (name, name_span) = self.parse_qualified_ident()?;
                if self.check(&TokenKind::Colon) {
                    return Err(ParseError {
                        message: "cannot attach contract to script include (ADR-015)".to_string(),
                        span: self.peek().span,
                    });
                }
                let path_tok = self.bump();
                let path = match path_tok.kind {
                    TokenKind::String(s) => s,
                    other => {
                        return Err(ParseError {
                            message: format!(
                                "expected string literal path in script include, found '{other}'"
                            ),
                            span: path_tok.span,
                        });
                    }
                };
                let semi = self.expect(&TokenKind::Semi)?;
                let _ = name_span;
                return Ok(Stmt::Include {
                    kind,
                    name,
                    path,
                    span: start.merge(semi.span),
                });
            }
            return match self.peek().kind {
                TokenKind::KwLoop => self.parse_loop(modifiers, Some(start)),
                TokenKind::KwWhile => self.parse_while(modifiers, Some(start)),
                TokenKind::KwDo => self.parse_do_while(modifiers, Some(start)),
                TokenKind::KwFor => self.parse_for(modifiers, Some(start)),
                TokenKind::KwForeach => self.parse_foreach(modifiers, Some(start)),
                TokenKind::KwIf => self.parse_if(modifiers, Some(start)),
                TokenKind::KwSwitch => self.parse_switch(modifiers, Some(start)),
                TokenKind::KwTry => self.parse_try_recover(modifiers, Some(start), false),
                TokenKind::KwRetry => self.parse_try_recover(modifiers, Some(start), true),
                TokenKind::LBrace => {
                    let (stmts, brace_span) = self.parse_brace_stmts()?;
                    Ok(Stmt::Block {
                        modifiers,
                        stmts,
                        span: start.merge(brace_span),
                    })
                }
                _ => {
                    let tok = self.peek().clone();
                    Err(ParseError {
                        message: format!(
                            "block modifier must be followed by a block or control statement, found '{}'",
                            tok.kind
                        ),
                        span: tok.span,
                    })
                }
            };
        }

        match &self.peek().kind {
            TokenKind::KwUse => self.parse_use(),
            TokenKind::KwFunc => {
                let kw = self.peek().clone();
                if Self::is_ident_like(&self.peek_nth(1).kind)
                    || self.peek_nth(1).kind.type_keyword_name().is_some()
                {
                    return Err(ParseError {
                        message: "nested named 'func' declarations are not allowed inside a block or function".to_string(),
                        span: kw.span,
                    });
                }
                return Err(ParseError {
                    message: "lambda expressions are only allowed in call argument positions (ADR-020)".to_string(),
                    span: kw.span,
                });
            }
            TokenKind::KwImport => {
                let tok = self.peek().clone();
                Err(ParseError {
                    message: "import is only allowed at file top level (ADR-003)".to_string(),
                    span: tok.span,
                })
            }
            TokenKind::KwPublic
            | TokenKind::KwProtected
            | TokenKind::KwPrivate
            | TokenKind::KwStrict
            | TokenKind::KwConst
            | TokenKind::KwVar => Ok(Stmt::VarDecl(self.parse_var_decl()?)),
            TokenKind::KwDefine => {
                let kw = self.bump();
                Err(ParseError {
                    message: "'define' is only allowed at the beginning of a 'loop' block (ADR-014)".to_string(),
                    span: kw.span,
                })
            }
            TokenKind::KwCondition => {
                let kw = self.bump();
                Err(ParseError {
                    message: "'condition' is only allowed directly inside a 'loop' block (ADR-014)".to_string(),
                    span: kw.span,
                })
            }
            TokenKind::KwLoop => self.parse_loop(BlockModifiers::default(), None),
            TokenKind::KwWhile => self.parse_while(BlockModifiers::default(), None),
            TokenKind::KwDo => self.parse_do_while(BlockModifiers::default(), None),
            TokenKind::KwFor => self.parse_for(BlockModifiers::default(), None),
            TokenKind::KwForeach => self.parse_foreach(BlockModifiers::default(), None),
            TokenKind::KwIf => self.parse_if(BlockModifiers::default(), None),
            TokenKind::KwSwitch => self.parse_switch(BlockModifiers::default(), None),
            TokenKind::KwTry => self.parse_try_recover(BlockModifiers::default(), None, false),
            TokenKind::KwRetry => self.parse_try_recover(BlockModifiers::default(), None, true),
            TokenKind::KwBreak => {
                let kw = self.bump();
                let semi = self.expect(&TokenKind::Semi)?;
                Ok(Stmt::Break(kw.span.merge(semi.span)))
            }
            TokenKind::KwContinue => {
                let kw = self.bump();
                let semi = self.expect(&TokenKind::Semi)?;
                Ok(Stmt::Continue(kw.span.merge(semi.span)))
            }
            TokenKind::KwReturn => {
                let kw = self.bump();
                if self.in_returnable_depth == 0 {
                    return Err(ParseError {
                        message: "'return' is only allowed inside a 'func' or pipeline 'recover' block".to_string(),
                        span: kw.span,
                    });
                }
                let value = if self.check(&TokenKind::Semi) {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                let semi = self.expect(&TokenKind::Semi)?;
                Ok(Stmt::Return {
                    value,
                    span: kw.span.merge(semi.span),
                })
            }
            TokenKind::KwBail => {
                let kw = self.bump();
                let mut args = Vec::new();
                if !self.check(&TokenKind::Semi) {
                    args.push(self.parse_expr()?);
                    if self.eat(&TokenKind::Comma).is_some() {
                        args.push(self.parse_expr()?);
                    }
                }
                let semi = self.expect(&TokenKind::Semi)?;
                Ok(Stmt::Bail {
                    args,
                    span: kw.span.merge(semi.span),
                })
            }
            TokenKind::LBrace => {
                let (stmts, span) = self.parse_brace_stmts()?;
                Ok(Stmt::Block {
                    modifiers: BlockModifiers::default(),
                    stmts,
                    span,
                })
            }
            TokenKind::Semi => {
                let semi = self.bump();
                Ok(Stmt::Empty(semi.span))
            }
            _ => {
                let expr = self.parse_expr()?;
                let semi = self.expect(&TokenKind::Semi)?;
                let span = expr.span.merge(semi.span);
                Ok(Stmt::Expr { expr, span })
            }
        }
    }

    fn parse_var_decl(&mut self) -> Result<VarDecl, ParseError> {
        let (visibility, is_const, is_strict, start_span) = match self.peek().kind {
            TokenKind::KwPublic | TokenKind::KwProtected | TokenKind::KwPrivate => {
                let vis_tok = self.bump();
                let vis = match vis_tok.kind {
                    TokenKind::KwPublic => Visibility::Public,
                    TokenKind::KwProtected => Visibility::Protected,
                    TokenKind::KwPrivate => Visibility::Private,
                    _ => unreachable!(),
                };
                if self.eat(&TokenKind::KwStrict).is_some() {
                    if self.check(&TokenKind::KwConst) {
                        let c_tok = self.peek().clone();
                        return Err(ParseError {
                            message: "'strict' can only be applied to 'var', not 'const' (ADR-018)".to_string(),
                            span: c_tok.span,
                        });
                    }
                    let _var_tok = self.expect(&TokenKind::KwVar)?;
                    (vis, false, true, vis_tok.span)
                } else if self.eat(&TokenKind::KwConst).is_some() {
                    (vis, true, false, vis_tok.span)
                } else {
                    let _var_tok = self.expect(&TokenKind::KwVar)?;
                    (vis, false, false, vis_tok.span)
                }
            }
            TokenKind::KwStrict => {
                let s_tok = self.bump();
                if self.check(&TokenKind::KwConst) {
                    let c_tok = self.peek().clone();
                    return Err(ParseError {
                        message: "'strict' can only be applied to 'var', not 'const' (ADR-018)".to_string(),
                        span: c_tok.span,
                    });
                }
                if !self.check(&TokenKind::KwVar) {
                    let tok = self.peek().clone();
                    return Err(ParseError {
                        message: format!(
                            "'strict' is only allowed on 'var' declarations (ADR-018), found '{}'",
                            tok.kind
                        ),
                        span: s_tok.span,
                    });
                }
                let _var_tok = self.expect(&TokenKind::KwVar)?;
                (Visibility::Private, false, true, s_tok.span)
            }
            TokenKind::KwConst => {
                let c_tok = self.bump();
                (Visibility::Private, true, false, c_tok.span)
            }
            _ => {
                let var_tok = self.expect(&TokenKind::KwVar)?;
                (Visibility::Private, false, false, var_tok.span)
            }
        };

        let mut bindings = vec![self.parse_var_binding()?];
        while self.eat(&TokenKind::Comma).is_some() {
            bindings.push(self.parse_var_binding()?);
        }
        let semi = self.expect(&TokenKind::Semi)?;
        Ok(VarDecl {
            visibility,
            is_const,
            is_strict,
            bindings,
            span: start_span.merge(semi.span),
        })
    }

    fn parse_var_binding(&mut self) -> Result<VarBinding, ParseError> {
        let (parts, mut span) = self.parse_qualified_ident()?;
        let name = parts.join(".");
        let type_hint = if self.eat(&TokenKind::Colon).is_some() {
            let (ty, ty_span) = self.parse_type_name()?;
            span = span.merge(ty_span);
            Some(ty)
        } else {
            None
        };
        // ADR-011: variable declarations require an explicit initializer (`= expr`)
        self.expect(&TokenKind::Eq)?;
        let expr = self.parse_expr()?;
        span = span.merge(expr.span);
        let init = Some(expr);
        Ok(VarBinding {
            name,
            type_hint,
            init,
            span,
        })
    }

    fn parse_type_name(&mut self) -> Result<(Vec<String>, Span), ParseError> {
        if let Some(name) = self.peek().kind.type_keyword_name() {
            let tok = self.bump();
            let (name, end) = self.parse_element_type(name, tok.span)?;
            Ok((vec![name], end))
        } else {
            let (parts, span) = self.parse_qualified_ident()?;
            // `bytes` is another name of `byte[]` where a type is written, and an ordinary name
            // everywhere else (ADR-028).
            if parts == ["bytes"] {
                return Ok((vec!["byte[]".to_string()], span));
            }
            Ok((parts, span))
        }
    }

    /// Parses `[]` or `<T>` after a type keyword. Bytes are the only element type so far (ADR-028):
    /// `byte[]` and `array<byte>` are two spellings of one type, kept as `byte[]`.
    fn parse_element_type(&mut self, name: &str, span: Span) -> Result<(String, Span), ParseError> {
        let element = if name == "array" && self.check(&TokenKind::Lt) {
            self.bump();
            let (element, _) = self.parse_type_name()?;
            element.join(".")
        } else if self.check(&TokenKind::LBracket) {
            self.bump();
            let close = self.expect(&TokenKind::RBracket)?;
            return self.check_element_type(name, span.merge(close.span));
        } else {
            return Ok((name.to_string(), span));
        };
        let close = if self.check(&TokenKind::GtEq) {
            // `array<byte>= x` without a space: the lexer joined `>` and `=`.
            let tok = &mut self.tokens[self.pos];
            tok.kind = TokenKind::Eq;
            tok.span
        } else {
            self.expect(&TokenKind::Gt)?.span
        };
        self.check_element_type(&element, span.merge(close))
    }

    fn check_element_type(&self, element: &str, span: Span) -> Result<(String, Span), ParseError> {
        if element == "byte" {
            return Ok(("byte[]".to_string(), span));
        }
        Err(ParseError {
            message: format!(
                "an array of '{element}' cannot be declared: 'byte' is the only element type so far, use 'array' (ADR-028)"
            ),
            span,
        })
    }

    fn parse_loop(
        &mut self,
        modifiers: BlockModifiers,
        mod_span: Option<Span>,
    ) -> Result<Stmt, ParseError> {
        let kw = self.expect(&TokenKind::KwLoop)?;
        let start = mod_span.unwrap_or(kw.span);
        self.expect(&TokenKind::LBrace)?;

        let mut body = Vec::new();
        // ADR-014: `define` is only allowed at the beginning of a `loop` block (before other statements)
        // and forbids visibility modifiers (`public` / `protected` / `private`).
        while self.check(&TokenKind::KwDefine) {
            let def_kw = self.bump();
            if matches!(
                self.peek().kind,
                TokenKind::KwPublic | TokenKind::KwProtected | TokenKind::KwPrivate
            ) {
                let tok = self.peek().clone();
                return Err(ParseError {
                    message: format!(
                        "visibility modifier '{}' is not allowed in 'define' (ADR-014)",
                        tok.kind
                    ),
                    span: tok.span,
                });
            }
            if matches!(self.peek().kind, TokenKind::KwStrict) {
                let tok = self.peek().clone();
                return Err(ParseError {
                    message: "'strict' is not allowed in 'define' (ADR-018)".to_string(),
                    span: tok.span,
                });
            }
            let is_const = if self.eat(&TokenKind::KwConst).is_some() {
                true
            } else {
                self.expect(&TokenKind::KwVar)?;
                false
            };
            let mut bindings = vec![self.parse_var_binding()?];
            while self.eat(&TokenKind::Comma).is_some() {
                bindings.push(self.parse_var_binding()?);
            }
            let semi = self.expect(&TokenKind::Semi)?;
            body.push(Stmt::Define(VarDecl {
                visibility: Visibility::Private,
                is_const,
                is_strict: false,
                bindings,
                span: def_kw.span.merge(semi.span),
            }));
        }

        // ADR-014: `loop_body_stmt` allows `condition` directly inside `loop`, or any general `statement`.
        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            if self.check(&TokenKind::KwDefine) {
                let tok = self.peek().clone();
                return Err(ParseError {
                    message: "'define' must appear at the beginning of a 'loop' block before other statements (ADR-014)".to_string(),
                    span: tok.span,
                });
            }
            if self.check(&TokenKind::KwCondition) {
                let ckw = self.bump();
                let expr = self.parse_expr()?;
                let semi = self.expect(&TokenKind::Semi)?;
                body.push(Stmt::Condition {
                    expr,
                    span: ckw.span.merge(semi.span),
                });
            } else {
                body.push(self.parse_stmt()?);
            }
        }
        let close = self.expect(&TokenKind::RBrace)?;
        Ok(Stmt::Loop {
            modifiers,
            body,
            span: start.merge(close.span),
        })
    }

    fn parse_while(
        &mut self,
        modifiers: BlockModifiers,
        mod_span: Option<Span>,
    ) -> Result<Stmt, ParseError> {
        let kw = self.expect(&TokenKind::KwWhile)?;
        let start = mod_span.unwrap_or(kw.span);
        self.expect(&TokenKind::LParen)?;
        let condition = self.parse_expr()?;
        self.expect(&TokenKind::RParen)?;
        let (body, body_span) = self.parse_brace_stmts()?;
        Ok(Stmt::While {
            modifiers,
            condition,
            body,
            span: start.merge(body_span),
        })
    }

    fn parse_do_while(
        &mut self,
        modifiers: BlockModifiers,
        mod_span: Option<Span>,
    ) -> Result<Stmt, ParseError> {
        let kw = self.expect(&TokenKind::KwDo)?;
        let start = mod_span.unwrap_or(kw.span);
        let (body, _) = self.parse_brace_stmts()?;
        self.expect(&TokenKind::KwWhile)?;
        self.expect(&TokenKind::LParen)?;
        let condition = self.parse_expr()?;
        self.expect(&TokenKind::RParen)?;
        let semi = self.expect(&TokenKind::Semi)?;
        Ok(Stmt::DoWhile {
            modifiers,
            body,
            condition,
            span: start.merge(semi.span),
        })
    }

    fn parse_for(
        &mut self,
        modifiers: BlockModifiers,
        mod_span: Option<Span>,
    ) -> Result<Stmt, ParseError> {
        let kw = self.expect(&TokenKind::KwFor)?;
        let start = mod_span.unwrap_or(kw.span);
        self.expect(&TokenKind::LParen)?;
        let init = if matches!(
            self.peek().kind,
            TokenKind::KwVar | TokenKind::KwPublic | TokenKind::KwProtected | TokenKind::KwPrivate
        ) {
            ForInit::VarDecl(self.parse_var_decl()?)
        } else if self.eat(&TokenKind::Semi).is_some() {
            ForInit::Empty
        } else {
            let expr = self.parse_expr()?;
            self.expect(&TokenKind::Semi)?;
            ForInit::Expr(expr)
        };
        let condition = if self.check(&TokenKind::Semi) {
            None
        } else {
            Some(self.parse_expr()?)
        };
        self.expect(&TokenKind::Semi)?;
        let post = if self.check(&TokenKind::RParen) {
            None
        } else {
            Some(self.parse_expr()?)
        };
        self.expect(&TokenKind::RParen)?;
        let (body, body_span) = self.parse_brace_stmts()?;
        Ok(Stmt::For {
            modifiers,
            init,
            condition,
            post,
            body,
            span: start.merge(body_span),
        })
    }

    fn parse_foreach(
        &mut self,
        modifiers: BlockModifiers,
        mod_span: Option<Span>,
    ) -> Result<Stmt, ParseError> {
        let kw = self.expect(&TokenKind::KwForeach)?;
        let start = mod_span.unwrap_or(kw.span);
        self.expect(&TokenKind::LParen)?;
        let is_var = self.eat(&TokenKind::KwVar).is_some();
        let (ident, _) = self.expect_ident()?;
        self.expect(&TokenKind::KwIn)?;
        let iterable = self.parse_expr()?;
        self.expect(&TokenKind::RParen)?;
        let (body, body_span) = self.parse_brace_stmts()?;
        Ok(Stmt::ForEach {
            modifiers,
            is_var,
            ident,
            iterable,
            body,
            span: start.merge(body_span),
        })
    }

    fn parse_if(
        &mut self,
        modifiers: BlockModifiers,
        mod_span: Option<Span>,
    ) -> Result<Stmt, ParseError> {
        let kw = self.expect(&TokenKind::KwIf)?;
        let start = mod_span.unwrap_or(kw.span);
        self.expect(&TokenKind::LParen)?;
        let condition = self.parse_expr()?;
        self.expect(&TokenKind::RParen)?;
        let (then_body, mut end_span) = self.parse_brace_stmts()?;

        let mut else_ifs = Vec::new();
        let mut else_body = None;

        while self.eat(&TokenKind::KwElse).is_some() {
            if self.eat(&TokenKind::KwIf).is_some() {
                self.expect(&TokenKind::LParen)?;
                let cond = self.parse_expr()?;
                self.expect(&TokenKind::RParen)?;
                let (body, span) = self.parse_brace_stmts()?;
                end_span = span;
                else_ifs.push((cond, body));
            } else {
                let (body, span) = self.parse_brace_stmts()?;
                end_span = span;
                else_body = Some(body);
                break;
            }
        }

        Ok(Stmt::If {
            modifiers,
            condition,
            then_body,
            else_ifs,
            else_body,
            span: start.merge(end_span),
        })
    }

    fn parse_switch(
        &mut self,
        modifiers: BlockModifiers,
        mod_span: Option<Span>,
    ) -> Result<Stmt, ParseError> {
        let kw = self.expect(&TokenKind::KwSwitch)?;
        let start = mod_span.unwrap_or(kw.span);
        self.expect(&TokenKind::LParen)?;
        let expr = self.parse_expr()?;
        self.expect(&TokenKind::RParen)?;
        self.expect(&TokenKind::LBrace)?;

        let mut cases = Vec::new();
        let mut default = None;

        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            if let Some(case_kw) = self.eat(&TokenKind::KwCase) {
                let mut labels = vec![self.parse_case_label()?];
                while self.eat(&TokenKind::Comma).is_some() {
                    labels.push(self.parse_case_label()?);
                }
                self.eat(&TokenKind::Colon);
                let (body, body_span) = self.parse_brace_stmts()?;
                cases.push(SwitchCase {
                    labels,
                    body,
                    span: case_kw.span.merge(body_span),
                });
            } else if self.eat(&TokenKind::KwDefault).is_some() {
                self.eat(&TokenKind::Colon);
                let (body, _) = self.parse_brace_stmts()?;
                default = Some(body);
            } else {
                let tok = self.peek().clone();
                return Err(ParseError {
                    message: format!("expected 'case' or 'default', found '{}'", tok.kind),
                    span: tok.span,
                });
            }
        }

        let close = self.expect(&TokenKind::RBrace)?;
        Ok(Stmt::Switch {
            modifiers,
            expr,
            cases,
            default,
            span: start.merge(close.span),
        })
    }

    fn parse_case_label(&mut self) -> Result<CaseLabel, ParseError> {
        if matches!(self.peek().kind, TokenKind::Ident(_)) {
            let (parts, _) = self.parse_qualified_ident()?;
            Ok(CaseLabel::ConstPath(parts))
        } else {
            let (lit, _) = self.parse_literal()?;
            Ok(CaseLabel::Literal(lit))
        }
    }

    fn parse_try_recover(
        &mut self,
        modifiers: BlockModifiers,
        mod_span: Option<Span>,
        is_retry: bool,
    ) -> Result<Stmt, ParseError> {
        let kw = if is_retry {
            self.expect(&TokenKind::KwRetry)?
        } else {
            self.expect(&TokenKind::KwTry)?
        };
        let start = mod_span.unwrap_or(kw.span);

        let retries = if is_retry {
            self.expect(&TokenKind::LParen)?;
            let n = self.parse_expr()?;
            self.expect(&TokenKind::RParen)?;
            Some(n)
        } else {
            None
        };

        let (body, body_span) = self.parse_brace_stmts()?;
        let mut end_span = body_span;

        let (err_var, recover_body) = if self.eat(&TokenKind::KwRecover).is_some() {
            let err_var = if self.eat(&TokenKind::LParen).is_some() {
                let (name, _) = self.expect_ident()?;
                self.expect(&TokenKind::RParen)?;
                Some(name)
            } else {
                None
            };
            let (rbody, rspan) = self.parse_brace_stmts()?;
            end_span = rspan;
            (err_var, Some(rbody))
        } else {
            (None, None)
        };

        Ok(Stmt::TryRecover {
            modifiers,
            retries,
            body,
            err_var,
            recover_body,
            span: start.merge(end_span),
        })
    }

    fn parse_literal(&mut self) -> Result<(Literal, Span), ParseError> {
        let tok = self.peek().clone();
        let lit = match tok.kind {
            TokenKind::Int(v) => Literal::Int(v),
            TokenKind::Float(v) => Literal::Float(v),
            TokenKind::String(s) => Literal::String(s),
            TokenKind::Bool(b) => Literal::Bool(b),
            _ => {
                return Err(ParseError {
                    message: format!("expected literal, found '{}'", tok.kind),
                    span: tok.span,
                });
            }
        };
        self.bump();
        Ok((lit, tok.span))
    }

    // ------------------------------------------------------------------------
    // Expressions
    // ------------------------------------------------------------------------

    pub fn parse_expr(&mut self) -> Result<Expr, ParseError> {
        self.parse_assign_expr()
    }

    fn parse_assign_expr(&mut self) -> Result<Expr, ParseError> {
        self.nested(Self::parse_assign_expr_inner)
    }

    fn parse_assign_expr_inner(&mut self) -> Result<Expr, ParseError> {
        let left = self.parse_stream_expr()?;
        let op = match self.peek().kind {
            TokenKind::Eq => Some(AssignOp::Assign),
            TokenKind::PlusEq => Some(AssignOp::AddAssign),
            TokenKind::MinusEq => Some(AssignOp::SubAssign),
            TokenKind::StarEq => Some(AssignOp::MulAssign),
            TokenKind::SlashEq => Some(AssignOp::DivAssign),
            TokenKind::PercentEq => Some(AssignOp::ModAssign),
            TokenKind::ShlEq => Some(AssignOp::ShlAssign),
            TokenKind::ShrEq => Some(AssignOp::ShrAssign),
            _ => None,
        };
        if let Some(op) = op {
            if !is_lvalue(&left) {
                return Err(ParseError {
                    message: "left-hand side of assignment must be a variable, field, or index expression".to_string(),
                    span: left.span,
                });
            }
            self.bump();
            let right = self.parse_assign_expr()?;
            let span = left.span.merge(right.span);
            Ok(Expr {
                kind: ExprKind::Assign {
                    op,
                    target: Box::new(left),
                    value: Box::new(right),
                },
                span,
            })
        } else {
            Ok(left)
        }
    }

    fn parse_stream_expr(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.parse_or_expr()?;
        let mut chained = 0;
        while self.eat(&TokenKind::StreamOut).is_some() {
            self.chain(&mut chained)?;
            let right = self.parse_or_expr()?;
            let span = left.span.merge(right.span);
            left = Expr {
                kind: ExprKind::Binary {
                    op: BinaryOp::StreamOut,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span,
            };
        }
        Ok(left)
    }

    fn parse_or_expr(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.parse_and_expr()?;
        let mut chained = 0;
        while self.eat(&TokenKind::OrOr).is_some() {
            self.chain(&mut chained)?;
            let right = self.parse_and_expr()?;
            let span = left.span.merge(right.span);
            left = Expr {
                kind: ExprKind::Binary {
                    op: BinaryOp::Or,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span,
            };
        }
        Ok(left)
    }

    fn parse_and_expr(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.parse_equality_expr()?;
        let mut chained = 0;
        while self.eat(&TokenKind::AndAnd).is_some() {
            self.chain(&mut chained)?;
            let right = self.parse_equality_expr()?;
            let span = left.span.merge(right.span);
            left = Expr {
                kind: ExprKind::Binary {
                    op: BinaryOp::And,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span,
            };
        }
        Ok(left)
    }

    fn parse_equality_expr(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.parse_relational_expr()?;
        let mut chained = 0;
        loop {
            let op = match self.peek().kind {
                TokenKind::EqEq => BinaryOp::Eq,
                TokenKind::BangEq => BinaryOp::Ne,
                _ => break,
            };
            self.bump();
            self.chain(&mut chained)?;
            let right = self.parse_relational_expr()?;
            let span = left.span.merge(right.span);
            left = Expr {
                kind: ExprKind::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span,
            };
        }
        Ok(left)
    }

    fn parse_relational_expr(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.parse_pipe_expr()?;
        let mut chained = 0;
        loop {
            let op = match self.peek().kind {
                TokenKind::Lt => BinaryOp::Lt,
                TokenKind::LtEq => BinaryOp::Le,
                TokenKind::Gt => BinaryOp::Gt,
                TokenKind::GtEq => BinaryOp::Ge,
                _ => break,
            };
            self.bump();
            self.chain(&mut chained)?;
            let right = self.parse_pipe_expr()?;
            let span = left.span.merge(right.span);
            left = Expr {
                kind: ExprKind::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span,
            };
        }
        Ok(left)
    }

    fn parse_pipe_expr(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.parse_shift_expr()?;
        let mut chained = 0;
        while self.eat(&TokenKind::Pipe).is_some() {
            self.chain(&mut chained)?;
            if self.eat(&TokenKind::KwRecover).is_some() {
                let err_var = if self.eat(&TokenKind::LParen).is_some() {
                    let (name, _) = self.expect_ident()?;
                    self.expect(&TokenKind::RParen)?;
                    Some(name)
                } else {
                    None
                };
                self.in_returnable_depth += 1;
                let rbody_res = self.parse_brace_stmts();
                self.in_returnable_depth -= 1;
                let (recover_body, rspan) = rbody_res?;
                let span = left.span.merge(rspan);
                left = Expr {
                    kind: ExprKind::PipeRecover {
                        expr: Box::new(left),
                        err_var,
                        recover_body,
                    },
                    span,
                };
                continue;
            }
            if self.eat(&TokenKind::Colon).is_some() {
                let (qualifier, selector, args, end_span) = self.parse_message_suffix()?;
                check_byte_literal(&left, &selector)?;
                let span = left.span.merge(end_span);
                left = Expr {
                    kind: ExprKind::Message {
                        target: Box::new(left),
                        qualifier,
                        selector,
                        args,
                    },
                    span,
                };
                continue;
            }
            let right = self.parse_postfix_expr()?;
            let span = left.span.merge(right.span);
            left = Expr {
                kind: ExprKind::Binary {
                    op: BinaryOp::Pipe,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span,
            };
        }
        Ok(left)
    }

    fn parse_shift_expr(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.parse_add_expr()?;
        let mut chained = 0;
        loop {
            let op = match self.peek().kind {
                TokenKind::BitShl => BinaryOp::Shl,
                TokenKind::BitShr => BinaryOp::Shr,
                _ => break,
            };
            self.bump();
            self.chain(&mut chained)?;
            let right = self.parse_add_expr()?;
            let span = left.span.merge(right.span);
            left = Expr {
                kind: ExprKind::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span,
            };
        }
        Ok(left)
    }

    fn parse_add_expr(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.parse_mul_expr()?;
        let mut chained = 0;
        loop {
            let op = match self.peek().kind {
                TokenKind::Plus => BinaryOp::Add,
                TokenKind::Minus => BinaryOp::Sub,
                _ => break,
            };
            self.bump();
            self.chain(&mut chained)?;
            let right = self.parse_mul_expr()?;
            let span = left.span.merge(right.span);
            left = Expr {
                kind: ExprKind::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span,
            };
        }
        Ok(left)
    }

    fn parse_mul_expr(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.parse_unary_expr()?;
        let mut chained = 0;
        loop {
            let op = match self.peek().kind {
                TokenKind::Star => BinaryOp::Mul,
                TokenKind::Slash => BinaryOp::Div,
                TokenKind::Percent => BinaryOp::Mod,
                _ => break,
            };
            self.bump();
            self.chain(&mut chained)?;
            let right = self.parse_unary_expr()?;
            let span = left.span.merge(right.span);
            left = Expr {
                kind: ExprKind::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span,
            };
        }
        Ok(left)
    }

    fn parse_unary_expr(&mut self) -> Result<Expr, ParseError> {
        match self.peek().kind {
            TokenKind::Plus | TokenKind::Minus | TokenKind::Bang => {
                let tok = self.bump();
                let op = match tok.kind {
                    TokenKind::Plus => UnaryOp::Plus,
                    TokenKind::Minus => UnaryOp::Minus,
                    TokenKind::Bang => UnaryOp::Not,
                    _ => unreachable!(),
                };
                let expr = self.nested(Self::parse_unary_expr)?;
                let span = tok.span.merge(expr.span);
                Ok(Expr {
                    kind: ExprKind::Unary {
                        op,
                        expr: Box::new(expr),
                    },
                    span,
                })
            }
            _ => self.parse_postfix_expr(),
        }
    }

    fn parse_postfix_expr(&mut self) -> Result<Expr, ParseError> {
        let mut expr = self.parse_primary_expr()?;
        let mut chained = 0;
        loop {
            if matches!(
                self.peek().kind,
                TokenKind::LBracket | TokenKind::LParen | TokenKind::Dot | TokenKind::Colon
            ) {
                self.chain(&mut chained)?;
            }
            match self.peek().kind {
                TokenKind::LBracket => {
                    self.bump();
                    let index = self.parse_expr()?;
                    let close = self.expect(&TokenKind::RBracket)?;
                    let span = expr.span.merge(close.span);
                    expr = Expr {
                        kind: ExprKind::Index {
                            target: Box::new(expr),
                            index: Box::new(index),
                        },
                        span,
                    };
                }
                TokenKind::LParen => {
                    self.bump();
                    let mut args = Vec::new();
                    if !self.check(&TokenKind::RParen) {
                        args.push(self.parse_call_arg()?);
                        while self.eat(&TokenKind::Comma).is_some() {
                            if self.check(&TokenKind::RParen) {
                                break;
                            }
                            args.push(self.parse_call_arg()?);
                        }
                    }
                    let close = self.expect(&TokenKind::RParen)?;
                    let span = expr.span.merge(close.span);
                    expr = Expr {
                        kind: ExprKind::Call {
                            callee: Box::new(expr),
                            args,
                        },
                        span,
                    };
                }
                TokenKind::Dot => {
                    self.bump();
                    let (field, field_span) = self.expect_func_name()?;
                    let span = expr.span.merge(field_span);
                    expr = Expr {
                        kind: ExprKind::Member {
                            target: Box::new(expr),
                            field,
                        },
                        span,
                    };
                }
                TokenKind::Colon => {
                    self.bump();
                    let (qualifier, selector, args, end_span) = self.parse_message_suffix()?;
                    check_byte_literal(&expr, &selector)?;
                    let span = expr.span.merge(end_span);
                    expr = Expr {
                        kind: ExprKind::Message {
                            target: Box::new(expr),
                            qualifier,
                            selector,
                            args,
                        },
                        span,
                    };
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    /// Parses the part after `:` in `target:selector(args...)` or `val >> :selector(args...)`.
    /// Allows both identifiers and primitive type keywords (`integer`, `float`, `string`, `bool`, `array`, `accessor`) as the terminal selector.
    fn parse_message_suffix(
        &mut self,
    ) -> Result<(Option<Vec<String>>, String, Vec<Expr>, Span), ParseError> {
        let mut parts = Vec::new();
        let mut end_span;
        if let Some(ty_name) = self.peek().kind.type_keyword_name() {
            let tok = self.bump();
            end_span = tok.span;
            let brackets = matches!(self.peek().kind, TokenKind::LBracket)
                && matches!(self.peek_nth(1).kind, TokenKind::RBracket);
            if brackets {
                let (name, span) = self.parse_element_type(ty_name, tok.span)?;
                parts.push(name);
                end_span = span;
            } else {
                parts.push(ty_name.to_string());
            }
        } else {
            let (first, first_span) = self.expect_ident()?;
            parts.push(first);
            end_span = first_span;
            while self.eat(&TokenKind::Dot).is_some() {
                if let Some(ty_name) = self.peek().kind.type_keyword_name() {
                    let tok = self.bump();
                    parts.push(ty_name.to_string());
                    end_span = end_span.merge(tok.span);
                    break;
                }
                let (next, next_span) = self.expect_ident()?;
                parts.push(next);
                end_span = end_span.merge(next_span);
            }
        }
        let selector = parts.pop().expect("selector path is non-empty");
        let qualifier = if parts.is_empty() { None } else { Some(parts) };
        let mut args = Vec::new();
        if self.eat(&TokenKind::LParen).is_some() {
            if !self.check(&TokenKind::RParen) {
                args.push(self.parse_call_arg()?);
                while self.eat(&TokenKind::Comma).is_some() {
                    if self.check(&TokenKind::RParen) {
                        break;
                    }
                    args.push(self.parse_call_arg()?);
                }
            }
            let close = self.expect(&TokenKind::RParen)?;
            end_span = close.span;
        }
        Ok((qualifier, selector, args, end_span))
    }

    /// Parse a call/message argument, allowing lightweight lambda expressions
    /// (`func [caps](params) [: ret] { ... }`) only in argument positions (ADR-020).
    fn parse_call_arg(&mut self) -> Result<Expr, ParseError> {
        if self.check(&TokenKind::KwFunc) {
            self.parse_lambda_expr()
        } else {
            self.parse_expr()
        }
    }

    fn parse_lambda_expr(&mut self) -> Result<Expr, ParseError> {
        let kw = self.expect(&TokenKind::KwFunc)?;
        let mut captures = Vec::new();
        if self.eat(&TokenKind::LBracket).is_some() {
            if !self.check(&TokenKind::RBracket) {
                captures.push(self.parse_qualified_ident()?.0);
                while self.eat(&TokenKind::Comma).is_some() {
                    if self.check(&TokenKind::RBracket) {
                        break;
                    }
                    captures.push(self.parse_qualified_ident()?.0);
                }
            }
            self.expect(&TokenKind::RBracket)?;
        }
        self.expect(&TokenKind::LParen)?;
        let mut params = Vec::new();
        if !self.check(&TokenKind::RParen) {
            params.push(self.parse_func_param()?);
            while self.eat(&TokenKind::Comma).is_some() {
                if self.check(&TokenKind::RParen) {
                    break;
                }
                params.push(self.parse_func_param()?);
            }
        }
        self.expect(&TokenKind::RParen)?;
        let return_type = if self.eat(&TokenKind::Colon).is_some() {
            Some(self.parse_type_name()?.0)
        } else {
            None
        };
        let prev_ret = self.in_returnable_depth;
        self.in_returnable_depth = 1;
        let body_res = self.parse_brace_stmts();
        self.in_returnable_depth = prev_ret;
        let (body, body_span) = body_res?;
        Ok(Expr {
            kind: ExprKind::Lambda {
                captures,
                params,
                return_type,
                body,
            },
            span: kw.span.merge(body_span),
        })
    }

    fn parse_primary_expr(&mut self) -> Result<Expr, ParseError> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Int(v) => {
                self.bump();
                Ok(Expr {
                    kind: ExprKind::Literal(Literal::Int(v)),
                    span: tok.span,
                })
            }
            TokenKind::Float(v) => {
                self.bump();
                Ok(Expr {
                    kind: ExprKind::Literal(Literal::Float(v)),
                    span: tok.span,
                })
            }
            TokenKind::String(s) => {
                self.bump();
                Ok(Expr {
                    kind: ExprKind::Literal(Literal::String(s)),
                    span: tok.span,
                })
            }
            TokenKind::Bool(b) => {
                self.bump();
                Ok(Expr {
                    kind: ExprKind::Literal(Literal::Bool(b)),
                    span: tok.span,
                })
            }
            TokenKind::Ident(name) => {
                self.bump();
                Ok(Expr {
                    kind: ExprKind::Ident(name),
                    span: tok.span,
                })
            }
            TokenKind::KwShared => {
                self.bump();
                Ok(Expr {
                    kind: ExprKind::Ident("shared".to_string()),
                    span: tok.span,
                })
            }
            TokenKind::LParen => {
                let open = self.bump();
                let mut inner = self.parse_expr()?;
                let close = self.expect(&TokenKind::RParen)?;
                inner.span = open.span.merge(close.span);
                Ok(inner)
            }
            TokenKind::LBracket => {
                let open = self.bump();
                let mut elems = Vec::new();
                if !self.check(&TokenKind::RBracket) {
                    elems.push(self.parse_expr()?);
                    while self.eat(&TokenKind::Comma).is_some() {
                        if self.check(&TokenKind::RBracket) {
                            break;
                        }
                        elems.push(self.parse_expr()?);
                    }
                }
                let close = self.expect(&TokenKind::RBracket)?;
                Ok(Expr {
                    kind: ExprKind::Array(elems),
                    span: open.span.merge(close.span),
                })
            }
            TokenKind::KwFunc => Err(ParseError {
                message: "lambda expressions are only allowed in call argument positions (ADR-020)"
                    .to_string(),
                span: tok.span,
            }),
            _ => Err(ParseError {
                message: format!("expected expression, found '{}'", tok.kind),
                span: tok.span,
            }),
        }
    }
}

fn is_lvalue(expr: &Expr) -> bool {
    matches!(
        expr.kind,
        ExprKind::Ident(_) | ExprKind::Member { .. } | ExprKind::Index { .. }
    )
}

fn token_to_visibility(kind: &TokenKind) -> Visibility {
    match kind {
        TokenKind::KwPublic => Visibility::Public,
        TokenKind::KwProtected => Visibility::Protected,
        _ => Visibility::Private,
    }
}

/// `300:byte` can never succeed, so it is rejected before the script starts.
fn check_byte_literal(target: &Expr, selector: &str) -> Result<(), ParseError> {
    let check = |e: &Expr| match &e.kind {
        ExprKind::Literal(Literal::Int(n)) if u8::try_from(*n).is_err() => Err(ParseError {
            message: format!("{n} does not fit in a byte (0 to 255)"),
            span: e.span,
        }),
        _ => Ok(()),
    };
    match (selector, &target.kind) {
        ("byte", _) => check(target),
        ("byte[]" | "bytes", ExprKind::Array(elems)) => elems.iter().try_for_each(check),
        _ => Ok(()),
    }
}
