/*
tidal.rs - Bounded Haskell/Tidal expression parser and JS compiler
Operator semantics follow Strudel packages/tidal/tidal.mjs and packages/hs2js.
Copyright (C) 2022 Strudel contributors

Rust implementation and additions:
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! Bounded Haskell/Tidal parser and JavaScript compiler for `tidal\`...\``.

use std::collections::HashSet;

pub const MAX_TIDAL_SOURCE_BYTES: usize = 64 * 1024;
const MAX_TIDAL_TOKENS: usize = 8_192;
const MAX_TIDAL_DEPTH: usize = 64;
const MAX_TIDAL_NODES: usize = 4_096;

#[derive(Clone, Debug, PartialEq)]
enum TokenKind {
    Ident(String),
    Number(String),
    String(String),
    Op(String),
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    Semi,
    Backslash,
    Equals,
    Arrow,
    DotDot,
    KwLet,
    KwIn,
}

#[derive(Clone, Debug)]
struct Token {
    kind: TokenKind,
    /// UTF-8 byte offset of the token start within the Tidal snippet.
    byte_start: usize,
    /// Zero-based column on its line, for layout statement breaks.
    col: usize,
    /// Line number (zero-based).
    line: usize,
    /// Whether there was whitespace immediately before this token.
    preceded_by_space: bool,
}

struct Lexer<'a> {
    bytes: &'a [u8],
    src: &'a str,
    pos: usize,
    line: usize,
    col: usize,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            src,
            pos: 0,
            line: 0,
            col: 0,
        }
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.col = 0;
        } else {
            self.col += 1;
        }
        Some(ch)
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_ws_and_comments(&mut self) -> Result<bool, String> {
        let mut skipped = false;
        loop {
            while let Some(ch) = self.peek() {
                if ch.is_whitespace() {
                    skipped = true;
                    self.bump();
                } else {
                    break;
                }
            }
            if self.rest().starts_with("--") {
                // Haskell line comments only start on `--` not followed by another operator char
                // (except `-`), matching standard Haskell `--` / `---` comments.
                let after = self.rest()[2..].chars().next();
                if after.is_none_or(|c| c == '-' || !is_op_char(c)) {
                    skipped = true;
                    while let Some(ch) = self.bump() {
                        if ch == '\n' {
                            break;
                        }
                    }
                    continue;
                }
            }
            if self.rest().starts_with("{-") {
                skipped = true;
                self.bump();
                self.bump();
                let mut depth = 1usize;
                while depth > 0 {
                    if self.rest().starts_with("{-") {
                        self.bump();
                        self.bump();
                        depth += 1;
                    } else if self.rest().starts_with("-}") {
                        self.bump();
                        self.bump();
                        depth -= 1;
                    } else if self.bump().is_none() {
                        return Err("tidal: unterminated block comment".into());
                    }
                }
                continue;
            }
            break;
        }
        Ok(skipped)
    }

    fn tokenize(mut self) -> Result<Vec<Token>, String> {
        let mut tokens = Vec::new();
        loop {
            let preceded_by_space = self.skip_ws_and_comments()?;
            let Some(ch) = self.peek() else {
                break;
            };
            if tokens.len() >= MAX_TIDAL_TOKENS {
                return Err("tidal: source exceeds token limit".into());
            }
            let byte_start = self.pos;
            let col = self.col;
            let line = self.line;

            let kind = match ch {
                '(' => {
                    self.bump();
                    TokenKind::LParen
                }
                ')' => {
                    self.bump();
                    TokenKind::RParen
                }
                '[' => {
                    self.bump();
                    TokenKind::LBracket
                }
                ']' => {
                    self.bump();
                    TokenKind::RBracket
                }
                ',' => {
                    self.bump();
                    TokenKind::Comma
                }
                ';' => {
                    self.bump();
                    TokenKind::Semi
                }
                '\\' => {
                    self.bump();
                    TokenKind::Backslash
                }
                '"' => TokenKind::String(self.read_string('"')?),
                '\'' => TokenKind::String(self.read_string('\'')?),
                c if c.is_ascii_digit()
                    || (c == '.'
                        && self.bytes.get(self.pos + 1).is_some_and(u8::is_ascii_digit)) =>
                {
                    TokenKind::Number(self.read_number())
                }
                c if c.is_ascii_alphabetic() || c == '_' => {
                    let ident = self.read_ident();
                    match ident.as_str() {
                        "let" => TokenKind::KwLet,
                        "in" => TokenKind::KwIn,
                        _ => TokenKind::Ident(ident),
                    }
                }
                c if is_op_char(c) => self.read_operator(),
                other => {
                    return Err(format!("tidal: unexpected character '{other}'"));
                }
            };
            tokens.push(Token {
                kind,
                byte_start,
                col,
                line,
                preceded_by_space,
            });
        }
        Ok(tokens)
    }

    fn read_string(&mut self, quote: char) -> Result<String, String> {
        self.bump();
        let mut out = String::new();
        while let Some(ch) = self.bump() {
            if ch == quote {
                return Ok(out);
            }
            if ch == '\\' {
                let Some(esc) = self.bump() else {
                    return Err("tidal: unterminated string escape".into());
                };
                match esc {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    '\'' => out.push('\''),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
            } else {
                out.push(ch);
            }
        }
        Err("tidal: unterminated string literal".into())
    }

    fn read_number(&mut self) -> String {
        let start = self.pos;
        let mut saw_dot = false;
        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() {
                self.bump();
            } else if ch == '.' && !saw_dot {
                let next_is_digit = self.bytes.get(self.pos + 1).is_some_and(u8::is_ascii_digit);
                if next_is_digit {
                    saw_dot = true;
                    self.bump();
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            let saved = (self.pos, self.line, self.col);
            self.bump();
            if matches!(self.peek(), Some('+' | '-')) {
                self.bump();
            }
            let digits_start = self.pos;
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.bump();
            }
            if self.pos == digits_start {
                (self.pos, self.line, self.col) = saved;
            }
        }
        self.src[start..self.pos].to_owned()
    }

    fn read_ident(&mut self) -> String {
        let start = self.pos;
        while let Some(ch) = self.peek() {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '\'' {
                self.bump();
            } else {
                break;
            }
        }
        self.src[start..self.pos].to_owned()
    }

    fn read_operator(&mut self) -> TokenKind {
        const MULTI: &[&str] = &[
            "|+|", "|-|", "|*|", "|/|", "|>|", "|#|", "|+", "+|", "|-", "-|", "|*", "*|", "|/",
            "/|", "|>", ">|", "|#", "#|", "~>", "<~", "<$>", "->", "..", "==", "/=", "<=", ">=",
            "&&", "||",
        ];
        for op in MULTI {
            if self.rest().starts_with(op) {
                for _ in 0..op.len() {
                    self.bump();
                }
                return match *op {
                    "->" => TokenKind::Arrow,
                    ".." => TokenKind::DotDot,
                    other => TokenKind::Op(other.to_owned()),
                };
            }
        }
        let ch = self.bump().expect("operator char");
        if ch == '=' {
            TokenKind::Equals
        } else {
            TokenKind::Op(ch.to_string())
        }
    }
}

fn is_op_char(ch: char) -> bool {
    matches!(
        ch,
        '$' | '&' | '#' | '>' | '<' | '+' | '-' | '*' | '/' | '.' | '=' | '|' | '~'
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Assoc {
    Left,
    Right,
}

fn operator_info(op: &str) -> Option<(u8, Assoc)> {
    Some(match op {
        "$" => (0, Assoc::Right),
        "&" => (1, Assoc::Left),
        "||" => (2, Assoc::Left),
        "&&" => (3, Assoc::Left),
        "#" | ">" | "|#" | "#|" | "|#|" | "|>" | ">|" | "|>|" | "<$>" | "==" | "/=" | "<"
        | "<=" | ">=" => (4, Assoc::Left),
        "+" | "-" | "|+" | "+|" | "|+|" | "|-" | "-|" | "|-|" => (6, Assoc::Left),
        "*" | "/" | "|*" | "*|" | "|*|" | "|/" | "/|" | "|/|" => (7, Assoc::Left),
        "~>" | "<~" => (8, Assoc::Left),
        "." => (9, Assoc::Right),
        _ => return None,
    })
}

enum Stmt {
    Bind {
        name: String,
        params: Vec<String>,
        body: Expr,
    },
    Expr(Expr),
}

enum Expr {
    Number(String),
    Neg(Box<Expr>),
    MiniString {
        value: String,
        byte_start: usize,
    },
    Var(String),
    Apply(Box<Expr>, Box<Expr>),
    Infix {
        op: String,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    OpFn(String),
    LeftSection {
        left: Box<Expr>,
        op: String,
    },
    RightSection {
        op: String,
        right: Box<Expr>,
    },
    Lambda {
        params: Vec<String>,
        body: Box<Expr>,
    },
    List(Vec<Expr>),
    Range(Box<Expr>, Box<Expr>),
    Let {
        bindings: Vec<(String, Vec<String>, Expr)>,
        body: Box<Expr>,
    },
    Unit,
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    base_col: usize,
    depth: usize,
    nodes: usize,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        let base_col = tokens.first().map_or(0, |t| t.col);
        Self {
            tokens,
            pos: 0,
            base_col,
            depth: 0,
            nodes: 0,
        }
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn bump(&mut self) -> Option<&Token> {
        let tok = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn count_node(&mut self) -> Result<(), String> {
        self.nodes += 1;
        if self.nodes > MAX_TIDAL_NODES {
            return Err("tidal: expression exceeds AST node limit".into());
        }
        Ok(())
    }

    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_TIDAL_DEPTH {
            return Err("tidal: expression nesting exceeds limit".into());
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn is_stmt_boundary(&self, min_col: usize) -> bool {
        let Some(next) = self.peek() else {
            return true;
        };
        if matches!(next.kind, TokenKind::Semi | TokenKind::KwIn) {
            return true;
        }
        if self.pos == 0 {
            return false;
        }
        let prev = &self.tokens[self.pos - 1];
        if next.line <= prev.line || next.col > min_col {
            return false;
        }
        // Continuation if previous token expects a RHS or next token is a binary operator.
        if matches!(
            prev.kind,
            TokenKind::Op(_)
                | TokenKind::Equals
                | TokenKind::Arrow
                | TokenKind::Comma
                | TokenKind::LParen
                | TokenKind::LBracket
                | TokenKind::KwLet
                | TokenKind::KwIn
                | TokenKind::Backslash
        ) {
            return false;
        }
        if matches!(
            next.kind,
            TokenKind::Op(_) | TokenKind::RParen | TokenKind::RBracket | TokenKind::Comma
        ) {
            return false;
        }
        true
    }

    fn parse_program(&mut self) -> Result<Vec<Stmt>, String> {
        let mut stmts = Vec::new();
        while let Some(tok) = self.peek() {
            if tok.kind == TokenKind::Semi {
                self.bump();
                continue;
            }
            let stmt = self.parse_stmt(self.base_col)?;
            stmts.push(stmt);
            while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Semi)) {
                self.bump();
            }
        }
        Ok(stmts)
    }

    fn try_binding_head(&self) -> Option<(String, Vec<String>, usize)> {
        let mut idx = self.pos;
        let TokenKind::Ident(name) = &self.tokens.get(idx)?.kind else {
            return None;
        };
        let head_line = self.tokens[idx].line;
        idx += 1;
        let mut params = Vec::new();
        while let Some(tok) = self.tokens.get(idx) {
            if tok.line != head_line {
                return None;
            }
            match &tok.kind {
                TokenKind::Equals => return Some((name.clone(), params, idx + 1)),
                TokenKind::Ident(p) => {
                    params.push(p.clone());
                    idx += 1;
                }
                _ => return None,
            }
        }
        None
    }

    fn parse_stmt(&mut self, min_col: usize) -> Result<Stmt, String> {
        if let Some((name, params, after_eq)) = self.try_binding_head() {
            self.pos = after_eq;
            let body = self.parse_expr(0, Some(min_col))?;
            Ok(Stmt::Bind { name, params, body })
        } else {
            let expr = self.parse_expr(0, Some(min_col))?;
            Ok(Stmt::Expr(expr))
        }
    }

    fn parse_expr(&mut self, min_prec: u8, layout_col: Option<usize>) -> Result<Expr, String> {
        self.enter()?;
        let res = self.parse_expr_inner(min_prec, layout_col);
        self.leave();
        res
    }

    fn parse_expr_inner(
        &mut self,
        min_prec: u8,
        layout_col: Option<usize>,
    ) -> Result<Expr, String> {
        let mut left = self.parse_prefix_or_app(layout_col)?;

        loop {
            if let Some(col) = layout_col
                && self.is_stmt_boundary(col)
            {
                break;
            }
            let Some(Token {
                kind: TokenKind::Op(op),
                ..
            }) = self.peek()
            else {
                break;
            };
            let Some((prec, assoc)) = operator_info(op) else {
                break;
            };
            if prec < min_prec {
                break;
            }
            let op = op.clone();
            self.bump();
            let next_min = match assoc {
                Assoc::Left => prec + 1,
                Assoc::Right => prec,
            };
            let right = self.parse_expr(next_min, layout_col)?;
            self.count_node()?;
            left = Expr::Infix {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_prefix_or_app(&mut self, layout_col: Option<usize>) -> Result<Expr, String> {
        match self.peek().map(|t| &t.kind) {
            Some(TokenKind::Backslash) => return self.parse_lambda(layout_col),
            Some(TokenKind::KwLet) => return self.parse_let(layout_col),
            Some(TokenKind::Op(op)) if op == "-" => {
                self.bump();
                let operand = self.parse_app(layout_col)?;
                self.count_node()?;
                return Ok(match operand {
                    Expr::Number(n) => Expr::Number(format!("-{n}")),
                    other => Expr::Neg(Box::new(other)),
                });
            }
            _ => {}
        }
        self.parse_app(layout_col)
    }

    fn parse_lambda(&mut self, layout_col: Option<usize>) -> Result<Expr, String> {
        self.bump(); // '\'
        let mut params = Vec::new();
        while let Some(Token {
            kind: TokenKind::Ident(p),
            ..
        }) = self.peek()
        {
            params.push(p.clone());
            self.bump();
        }
        if params.is_empty() {
            return Err("tidal: lambda requires at least one parameter".into());
        }
        if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Arrow)) {
            return Err("tidal: expected '->' in lambda".into());
        }
        self.bump();
        let body = self.parse_expr(0, layout_col)?;
        self.count_node()?;
        Ok(Expr::Lambda {
            params,
            body: Box::new(body),
        })
    }

    fn parse_let(&mut self, layout_col: Option<usize>) -> Result<Expr, String> {
        self.bump(); // 'let'
        let let_col = self.peek().map_or(self.base_col, |t| t.col);
        let mut bindings = Vec::new();
        while let Some(tok) = self.peek() {
            if tok.kind == TokenKind::KwIn {
                break;
            }
            if tok.kind == TokenKind::Semi {
                self.bump();
                continue;
            }
            let Some((name, params, after_eq)) = self.try_binding_head() else {
                return Err("tidal: expected binding inside 'let'".into());
            };
            self.pos = after_eq;
            let val = self.parse_expr(0, Some(let_col))?;
            bindings.push((name, params, val));
        }
        if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::KwIn)) {
            return Err("tidal: expected 'in' after 'let' bindings".into());
        }
        self.bump();
        let body = self.parse_expr(0, layout_col)?;
        self.count_node()?;
        Ok(Expr::Let {
            bindings,
            body: Box::new(body),
        })
    }

    fn parse_app(&mut self, layout_col: Option<usize>) -> Result<Expr, String> {
        let mut expr = self.parse_atom()?;
        while self.can_start_atom(layout_col) {
            let arg = self.parse_atom()?;
            self.count_node()?;
            expr = Expr::Apply(Box::new(expr), Box::new(arg));
        }
        Ok(expr)
    }

    fn can_start_atom(&self, layout_col: Option<usize>) -> bool {
        if let Some(col) = layout_col
            && self.is_stmt_boundary(col)
        {
            return false;
        }
        matches!(
            self.peek().map(|t| &t.kind),
            Some(
                TokenKind::Ident(_)
                    | TokenKind::Number(_)
                    | TokenKind::String(_)
                    | TokenKind::LParen
                    | TokenKind::LBracket
            )
        )
    }

    fn parse_atom(&mut self) -> Result<Expr, String> {
        let Some(tok) = self.peek().cloned() else {
            return Err("tidal: unexpected end of expression".into());
        };
        self.count_node()?;
        match tok.kind {
            TokenKind::Number(n) => {
                self.bump();
                Ok(Expr::Number(n))
            }
            TokenKind::String(value) => {
                self.bump();
                Ok(Expr::MiniString {
                    value,
                    byte_start: tok.byte_start,
                })
            }
            TokenKind::Ident(name) => {
                self.bump();
                Ok(Expr::Var(name))
            }
            TokenKind::LParen => self.parse_paren(),
            TokenKind::LBracket => self.parse_list(),
            other => Err(format!("tidal: unexpected token {other:?}")),
        }
    }

    fn parse_paren(&mut self) -> Result<Expr, String> {
        self.bump(); // '('
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen)) {
            self.bump();
            return Ok(Expr::Unit);
        }

        // Check `(op)` or right section `(op expr)` (keeping `(-1)` as negative number).
        if let Some(Token {
            kind: TokenKind::Op(op),
            ..
        }) = self.peek().cloned()
            && operator_info(&op).is_some()
        {
            let next_tok = self.tokens.get(self.pos + 1);
            let is_neg_number = op == "-"
                && next_tok.is_some_and(|t| {
                    matches!(t.kind, TokenKind::Number(_)) && !t.preceded_by_space
                });
            if !is_neg_number {
                self.bump();
                if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen)) {
                    self.bump();
                    return Ok(Expr::OpFn(op));
                }
                let right = self.parse_expr(0, None)?;
                if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen)) {
                    return Err("tidal: expected ')' after operator section".into());
                }
                self.bump();
                return Ok(Expr::RightSection {
                    op,
                    right: Box::new(right),
                });
            }
        }

        let inner = self.parse_expr(0, None)?;
        // Check left section `(expr op)`.
        if let Some(Token {
            kind: TokenKind::Op(op),
            ..
        }) = self.peek().cloned()
            && operator_info(&op).is_some()
        {
            self.bump();
            if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen)) {
                return Err("tidal: expected ')' after left operator section".into());
            }
            self.bump();
            return Ok(Expr::LeftSection {
                left: Box::new(inner),
                op,
            });
        }
        if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen)) {
            return Err("tidal: expected ')'".into());
        }
        self.bump();
        Ok(inner)
    }

    fn parse_list(&mut self) -> Result<Expr, String> {
        self.bump(); // '['
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RBracket)) {
            self.bump();
            return Ok(Expr::List(Vec::new()));
        }
        let first = self.parse_expr(0, None)?;
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::DotDot)) {
            self.bump();
            let end = self.parse_expr(0, None)?;
            if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RBracket)) {
                return Err("tidal: expected ']' after range".into());
            }
            self.bump();
            return Ok(Expr::Range(Box::new(first), Box::new(end)));
        }
        let mut items = vec![first];
        while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
            self.bump();
            if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RBracket)) {
                break;
            }
            items.push(self.parse_expr(0, None)?);
        }
        if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RBracket)) {
            return Err("tidal: expected ']'".into());
        }
        self.bump();
        Ok(Expr::List(items))
    }
}

fn mangle_local(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    out.push_str("__h_");
    for ch in name.chars() {
        if ch == '\'' {
            out.push_str("$p");
        } else {
            out.push(ch);
        }
    }
    out
}

fn push_js_string(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

struct Emitter {
    out: String,
    scopes: Vec<HashSet<String>>,
    base_offset: Option<usize>,
}

impl Emitter {
    fn new(base_offset: Option<usize>) -> Self {
        Self {
            out: String::new(),
            scopes: vec![HashSet::new()],
            base_offset,
        }
    }

    fn is_local(&self, name: &str) -> bool {
        self.scopes.iter().rev().any(|scope| scope.contains(name))
    }

    fn emit_binding_rhs(&mut self, params: &[String], body: &Expr) {
        if params.is_empty() {
            self.emit_expr(body);
            return;
        }
        self.scopes.push(params.iter().cloned().collect());
        for param in params {
            self.out.push('(');
            self.out.push_str(&mangle_local(param));
            self.out.push_str(")=>");
        }
        self.out.push('(');
        self.emit_expr(body);
        self.out.push(')');
        self.scopes.pop();
    }

    fn emit_expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Number(n) => self.out.push_str(n),
            Expr::Neg(inner) => {
                self.out.push_str("__t.neg(");
                self.emit_expr(inner);
                self.out.push(')');
            }
            Expr::MiniString { value, byte_start } => {
                self.out.push_str("__t.m(");
                push_js_string(&mut self.out, value);
                if let Some(base) = self.base_offset {
                    use std::fmt::Write as _;
                    let _ = write!(self.out, ",{}", base.saturating_add(*byte_start));
                } else {
                    self.out.push_str(",-1");
                }
                self.out.push(')');
            }
            Expr::Var(name) => {
                if self.is_local(name) {
                    self.out.push_str(&mangle_local(name));
                } else {
                    self.out.push_str("__t.get(");
                    push_js_string(&mut self.out, name);
                    self.out.push(')');
                }
            }
            Expr::Apply(func, arg) => {
                self.out.push_str("__t.app(");
                self.emit_expr(func);
                self.out.push(',');
                self.emit_expr(arg);
                self.out.push(')');
            }
            Expr::Infix { op, left, right } => {
                self.out.push_str("__t.op(");
                push_js_string(&mut self.out, op);
                self.out.push(',');
                self.emit_expr(left);
                self.out.push(',');
                self.emit_expr(right);
                self.out.push(')');
            }
            Expr::OpFn(op) => {
                self.out.push_str("((__l)=>(__r)=>__t.op(");
                push_js_string(&mut self.out, op);
                self.out.push_str(",__l,__r))");
            }
            Expr::LeftSection { left, op } => {
                self.out.push_str("((__r)=>__t.op(");
                push_js_string(&mut self.out, op);
                self.out.push(',');
                self.emit_expr(left);
                self.out.push_str(",__r))");
            }
            Expr::RightSection { op, right } => {
                self.out.push_str("((__l)=>__t.op(");
                push_js_string(&mut self.out, op);
                self.out.push_str(",__l,");
                self.emit_expr(right);
                self.out.push_str("))");
            }
            Expr::Lambda { params, body } => self.emit_binding_rhs(params, body),
            Expr::List(items) => {
                self.out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        self.out.push(',');
                    }
                    self.emit_expr(item);
                }
                self.out.push(']');
            }
            Expr::Range(start, end) => {
                self.out.push_str("__t.range(");
                self.emit_expr(start);
                self.out.push(',');
                self.emit_expr(end);
                self.out.push(')');
            }
            Expr::Let { bindings, body } => {
                self.out.push_str("(()=>{");
                self.scopes.push(HashSet::new());
                for (name, _, _) in bindings {
                    self.scopes.last_mut().expect("scope").insert(name.clone());
                }
                for (name, params, rhs) in bindings {
                    self.out.push_str("const ");
                    self.out.push_str(&mangle_local(name));
                    self.out.push('=');
                    self.emit_binding_rhs(params, rhs);
                    self.out.push(';');
                }
                self.out.push_str("return ");
                self.emit_expr(body);
                self.out.push_str(";})()");
                self.scopes.pop();
            }
            Expr::Unit => self.out.push_str("undefined"),
        }
    }
}

/// Mini-notation leaf byte spans inside a Tidal snippet, shifted by `base_offset`.
pub fn tidal_mini_locations(source: &str, base_offset: usize) -> Vec<(usize, usize)> {
    if source.len() > MAX_TIDAL_SOURCE_BYTES {
        return Vec::new();
    }
    let Ok(tokens) = Lexer::new(source).tokenize() else {
        return Vec::new();
    };
    let limit = base_offset.saturating_add(source.len());
    let mut spans = Vec::new();
    for tok in tokens {
        if let TokenKind::String(value) = tok.kind
            && let Ok(leaves) =
                rustel_mini::leaf_locations(&value, base_offset.saturating_add(tok.byte_start + 1))
        {
            for (start, end) in leaves {
                if start < end && end <= limit {
                    spans.push((start, end));
                }
            }
        }
    }
    spans
}

/// Compile a bounded Haskell/Tidal snippet into a JS function `(__t) => { ... }`.
///
/// When `base_offset` is `Some(offset)`, every string literal passes
/// `offset + token_byte_start` to `__t.m` for live source highlighting.
pub fn compile_tidal(source: &str, base_offset: Option<usize>) -> Result<String, String> {
    if source.len() > MAX_TIDAL_SOURCE_BYTES {
        return Err(format!(
            "tidal: source exceeds {MAX_TIDAL_SOURCE_BYTES} bytes"
        ));
    }
    let tokens = Lexer::new(source).tokenize()?;
    if tokens.is_empty() {
        return Ok("(__t)=>__t.get(\"silence\")".to_owned());
    }
    let mut parser = Parser::new(tokens);
    let stmts = parser.parse_program()?;
    let mut emitter = Emitter::new(base_offset);
    emitter
        .out
        .push_str("(__t)=>{let __res=__t.get(\"silence\");");
    // Pre-register top-level bindings so mutual/recursive helpers resolve cleanly.
    for stmt in &stmts {
        if let Stmt::Bind { name, .. } = stmt {
            emitter.scopes[0].insert(name.clone());
        }
    }
    for stmt in &stmts {
        match stmt {
            Stmt::Bind { name, params, body } => {
                emitter.out.push_str("const ");
                emitter.out.push_str(&mangle_local(name));
                emitter.out.push('=');
                emitter.emit_binding_rhs(params, body);
                emitter.out.push_str(";__res=");
                emitter.out.push_str(&mangle_local(name));
                emitter.out.push(';');
            }
            Stmt::Expr(expr) => {
                emitter.out.push_str("__res=");
                emitter.emit_expr(expr);
                emitter.out.push(';');
            }
        }
    }
    emitter.out.push_str("return __res;}");
    Ok(emitter.out)
}
