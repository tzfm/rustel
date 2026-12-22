/*
mondo.rs - Bounded Mondo Lisp/notation parser
Syntax and desugaring follow Strudel packages/mondo/mondo.mjs.
Copyright (C) 2022 Strudel contributors

Rust implementation and additions:
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! Bounded Mondo notation parser and desugarer.

pub const MAX_MONDO_SOURCE_BYTES: usize = 64 * 1024;
const MAX_MONDO_TOKENS: usize = 8_192;
const MAX_MONDO_DEPTH: usize = 64;
const MAX_MONDO_NODES: usize = 4_096;

/// A Mondo syntax error, and the byte of the snippet where it was found
/// when the parser knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MondoError {
    pub message: String,
    pub offset: Option<usize>,
}

impl MondoError {
    fn at(offset: usize, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            offset: Some(offset),
        }
    }
}

/// A message with no place: the error is about the whole snippet.
impl From<&str> for MondoError {
    fn from(message: &str) -> Self {
        Self {
            message: message.to_owned(),
            offset: None,
        }
    }
}

impl From<String> for MondoError {
    fn from(message: String) -> Self {
        Self {
            message,
            offset: None,
        }
    }
}

impl std::fmt::Display for MondoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

#[derive(Clone, Debug, PartialEq)]
enum TokenKind {
    DoubleQuoted(String),
    SingleQuoted(String),
    OpenParen,
    CloseParen,
    OpenAngle,
    CloseAngle,
    OpenSquare,
    CloseSquare,
    OpenCurly,
    CloseCurly,
    Number(String),
    Op(String),
    Pipe,
    Stack,
    Or,
    Plain(String),
}

#[derive(Clone, Debug)]
struct Token {
    kind: TokenKind,
    start: usize,
    end: usize,
}

fn is_plain_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'~' | b'_' | b'^' | b'#')
}

fn is_single_op(b: u8) -> bool {
    matches!(
        b,
        b'*' | b'/' | b':' | b'!' | b'@' | b'%' | b'?' | b'+' | b'-' | b'&'
    )
}

fn tokenize(source: &str) -> Result<Vec<Token>, MondoError> {
    let bytes = source.as_bytes();
    let mut pos = 0usize;
    let mut tokens = Vec::new();

    while pos < bytes.len() {
        // Skip whitespace.
        while let Some(ch) = source[pos..].chars().next() {
            if ch.is_whitespace() {
                pos += ch.len_utf8();
            } else {
                break;
            }
        }
        if pos >= bytes.len() {
            break;
        }

        // Line comments: `//...` until newline or EOF.
        if bytes[pos..].starts_with(b"//") {
            pos += 2;
            while pos < bytes.len() && bytes[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }

        if tokens.len() >= MAX_MONDO_TOKENS {
            return Err(MondoError::at(pos, "mondo: source exceeds token limit"));
        }

        let start = pos;
        let b = bytes[pos];
        let kind = match b {
            b'"' | b'\'' => {
                let quote = b;
                pos += 1;
                let content_start = pos;
                while pos < bytes.len() && bytes[pos] != quote && bytes[pos] != b'\n' {
                    pos += 1;
                }
                if pos >= bytes.len() || bytes[pos] != quote {
                    return Err(MondoError::at(start, "mondo: unterminated string literal"));
                }
                let content = source[content_start..pos].to_owned();
                pos += 1;
                if quote == b'"' {
                    TokenKind::DoubleQuoted(content)
                } else {
                    TokenKind::SingleQuoted(content)
                }
            }
            b'(' => {
                pos += 1;
                TokenKind::OpenParen
            }
            b')' => {
                pos += 1;
                TokenKind::CloseParen
            }
            b'<' => {
                pos += 1;
                TokenKind::OpenAngle
            }
            b'>' => {
                pos += 1;
                TokenKind::CloseAngle
            }
            b'[' => {
                pos += 1;
                TokenKind::OpenSquare
            }
            b']' => {
                pos += 1;
                TokenKind::CloseSquare
            }
            b'{' => {
                pos += 1;
                TokenKind::OpenCurly
            }
            b'}' => {
                pos += 1;
                TokenKind::CloseCurly
            }
            _ => {
                if let Some(num_end) = match_number(bytes, pos) {
                    let raw = source[pos..num_end].to_owned();
                    pos = num_end;
                    TokenKind::Number(raw)
                } else if bytes[pos..].starts_with(b"..") {
                    pos += 2;
                    TokenKind::Op("..".to_owned())
                } else if is_single_op(b) {
                    pos += 1;
                    TokenKind::Op((b as char).to_string())
                } else if b == b'#' {
                    pos += 1;
                    TokenKind::Pipe
                } else if b == b',' || b == b'$' {
                    pos += 1;
                    TokenKind::Stack
                } else if b == b'|' {
                    pos += 1;
                    TokenKind::Or
                } else if is_plain_char(b) {
                    while pos < bytes.len() && is_plain_char(bytes[pos]) {
                        pos += 1;
                    }
                    TokenKind::Plain(source[start..pos].to_owned())
                } else {
                    let ch = source[pos..].chars().next().unwrap_or('?');
                    return Err(MondoError::at(
                        pos,
                        format!("mondo: unexpected character '{ch}'"),
                    ));
                }
            }
        };

        tokens.push(Token {
            kind,
            start,
            end: pos,
        });
    }

    Ok(tokens)
}

/// Match `/^-?[0-9]*\.?[0-9]+/` without swallowing the first dot of `..`.
fn match_number(bytes: &[u8], start: usize) -> Option<usize> {
    let mut pos = start;
    if bytes.get(pos) == Some(&b'-') {
        pos += 1;
    }
    let int_start = pos;
    while pos < bytes.len() && bytes[pos].is_ascii_digit() {
        pos += 1;
    }
    let has_int = pos > int_start;
    let mut has_frac = false;
    if bytes.get(pos) == Some(&b'.') && bytes.get(pos + 1).is_some_and(u8::is_ascii_digit) {
        pos += 1;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        has_frac = true;
    }
    (has_int || has_frac).then_some(pos)
}

#[derive(Clone, Debug)]
enum Node {
    List {
        children: Vec<Node>,
    },
    Plain {
        value: String,
        loc: Option<(usize, usize)>,
    },
    Number {
        raw: String,
        loc: Option<(usize, usize)>,
    },
    String {
        value: String,
        loc: Option<(usize, usize)>,
    },
    Op {
        value: String,
    },
    Pipe,
    Stack,
    Or,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SplitKind {
    Stack,
    Or,
}

impl SplitKind {
    fn head(self) -> &'static str {
        match self {
            Self::Stack => "stack",
            Self::Or => "or",
        }
    }

    fn matches(self, node: &Node) -> bool {
        match self {
            Self::Stack => matches!(node, Node::Stack),
            Self::Or => matches!(node, Node::Or),
        }
    }
}

const OP_PRECEDENCE: &[&[&str]] = &[&["*", "/", ":", "!", "@", "%", "?", "+", "-", ".."], &["&"]];

struct Parser {
    tokens: Vec<Token>,
    /// The snippet's length: where an error at the end of input points.
    end: usize,
    pos: usize,
    depth: usize,
    nodes: usize,
}

impl Parser {
    fn new(tokens: Vec<Token>, end: usize) -> Self {
        Self {
            tokens,
            end,
            pos: 0,
            depth: 0,
            nodes: 0,
        }
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn bump(&mut self) -> Option<Token> {
        let tok = self.tokens.get(self.pos)?.clone();
        self.pos += 1;
        Some(tok)
    }

    /// Where the cursor is: the next token, or the end of input.
    fn here(&self) -> usize {
        self.peek().map_or(self.end, |token| token.start)
    }

    fn enter(&mut self) -> Result<(), MondoError> {
        self.depth += 1;
        if self.depth > MAX_MONDO_DEPTH {
            return Err(MondoError::at(
                self.here(),
                "mondo: expression nesting exceeds limit",
            ));
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn count_node(&mut self) -> Result<(), MondoError> {
        self.nodes += 1;
        if self.nodes > MAX_MONDO_NODES {
            return Err(MondoError::at(
                self.here(),
                "mondo: expression exceeds AST node limit",
            ));
        }
        Ok(())
    }

    fn parse_program(&mut self) -> Result<Node, MondoError> {
        let mut exprs = Vec::new();
        while self.peek().is_some() {
            exprs.push(self.parse_expr()?);
        }
        if exprs.is_empty() {
            return Ok(Node::List {
                children: Vec::new(),
            });
        }
        if exprs.len() > 1 || !matches!(exprs[0], Node::List { .. }) {
            let children = self.desugar(exprs, None)?;
            return Ok(Node::List { children });
        }
        Ok(exprs.into_iter().next().expect("single root"))
    }

    fn parse_expr(&mut self) -> Result<Node, MondoError> {
        let Some(tok) = self.peek().cloned() else {
            return Err(MondoError::at(self.end, "mondo: unexpected end of input"));
        };
        match tok.kind {
            TokenKind::OpenParen => self.parse_pair(TokenKind::CloseParen, None),
            TokenKind::OpenAngle => self.parse_pair(TokenKind::CloseAngle, Some("angle")),
            TokenKind::OpenSquare => self.parse_pair(TokenKind::CloseSquare, Some("square")),
            TokenKind::OpenCurly => self.parse_pair(TokenKind::CloseCurly, Some("curly")),
            TokenKind::CloseParen
            | TokenKind::CloseAngle
            | TokenKind::CloseSquare
            | TokenKind::CloseCurly => Err(MondoError::at(
                tok.start,
                "mondo: unexpected closing delimiter",
            )),
            TokenKind::DoubleQuoted(value) | TokenKind::SingleQuoted(value) => {
                self.bump();
                self.count_node()?;
                Ok(Node::String {
                    value,
                    loc: Some((tok.start, tok.end)),
                })
            }
            TokenKind::Number(raw) => {
                self.bump();
                self.count_node()?;
                Ok(Node::Number {
                    raw,
                    loc: Some((tok.start, tok.end)),
                })
            }
            TokenKind::Plain(value) => {
                self.bump();
                self.count_node()?;
                Ok(Node::Plain {
                    value,
                    loc: Some((tok.start, tok.end)),
                })
            }
            TokenKind::Op(value) => {
                self.bump();
                self.count_node()?;
                Ok(Node::Op { value })
            }
            TokenKind::Pipe => {
                self.bump();
                self.count_node()?;
                Ok(Node::Pipe)
            }
            TokenKind::Stack => {
                self.bump();
                self.count_node()?;
                Ok(Node::Stack)
            }
            TokenKind::Or => {
                self.bump();
                self.count_node()?;
                Ok(Node::Or)
            }
        }
    }

    fn parse_pair(
        &mut self,
        close: TokenKind,
        bracket_head: Option<&'static str>,
    ) -> Result<Node, MondoError> {
        self.enter()?;
        let opener = self.here();
        self.bump();
        let mut children = Vec::new();
        while let Some(tok) = self.peek() {
            if tok.kind == close {
                break;
            }
            children.push(self.parse_expr()?);
        }
        match self.bump() {
            Some(tok) if tok.kind == close => {}
            _ => {
                self.leave();
                return Err(MondoError::at(opener, "mondo: unclosed delimiter"));
            }
        }
        let desugared = self.desugar(children, bracket_head);
        self.leave();
        // A list's own shape error points at the list.
        let children = desugared.map_err(|error| MondoError {
            offset: error.offset.or(Some(opener)),
            ..error
        })?;
        self.count_node()?;
        Ok(Node::List { children })
    }

    fn desugar(
        &mut self,
        children: Vec<Node>,
        bracket_head: Option<&'static str>,
    ) -> Result<Vec<Node>, MondoError> {
        self.enter()?;
        let result = self.desugar_split(children, SplitKind::Stack, |this, chunk| {
            this.desugar_split(chunk, SplitKind::Or, |this, mut chunk| {
                if let Some(head) = bracket_head {
                    chunk.insert(
                        0,
                        Node::Plain {
                            value: head.to_owned(),
                            loc: None,
                        },
                    );
                }
                for group in OP_PRECEDENCE {
                    chunk = this.desugar_ops(chunk, group)?;
                }
                this.desugar_pipes(chunk)
            })
        });
        self.leave();
        result
    }

    fn desugar_split<F>(
        &mut self,
        children: Vec<Node>,
        split_kind: SplitKind,
        mut next: F,
    ) -> Result<Vec<Node>, MondoError>
    where
        F: FnMut(&mut Self, Vec<Node>) -> Result<Vec<Node>, MondoError>,
    {
        let mut chunks: Vec<Vec<Node>> = Vec::new();
        let mut current = Vec::new();
        for child in children {
            if split_kind.matches(&child) {
                chunks.push(current);
                current = Vec::new();
            } else {
                current.push(child);
            }
        }
        chunks.push(current);

        if chunks.len() == 1 {
            return next(self, chunks.into_iter().next().expect("one chunk"));
        }

        let mut args = Vec::with_capacity(chunks.len() + 1);
        args.push(Node::Plain {
            value: split_kind.head().to_owned(),
            loc: None,
        });
        for chunk in chunks {
            if chunk.is_empty() {
                continue;
            }
            if chunk.len() == 1 {
                args.push(chunk.into_iter().next().expect("single item"));
            } else {
                let inner = next(self, chunk)?;
                self.count_node()?;
                args.push(Node::List { children: inner });
            }
        }
        Ok(args)
    }

    fn desugar_ops(
        &mut self,
        mut children: Vec<Node>,
        group: &[&str],
    ) -> Result<Vec<Node>, MondoError> {
        while let Some(op_index) = children
            .iter()
            .position(|node| matches!(node, Node::Op { value } if group.contains(&value.as_str())))
        {
            let op_sym = match &children[op_index] {
                Node::Op { value } => value.clone(),
                _ => unreachable!(),
            };
            let op_plain = Node::Plain {
                value: op_sym.clone(),
                loc: None,
            };

            if op_index == children.len() - 1 || op_index == 0 {
                children[op_index] = op_plain;
                continue;
            }
            if matches!(children[op_index - 1], Node::Pipe) {
                children[op_index] = op_plain;
                continue;
            }
            if let Node::Op { value: left_op } = &children[op_index - 1] {
                return Err(format!("mondo: got 2 ops in a row: \"{left_op}{op_sym}\"").into());
            }
            if let Node::Op { value: right_op } = &children[op_index + 1] {
                return Err(format!("mondo: got 2 ops in a row: \"{op_sym}{right_op}\"").into());
            }

            let right = children.remove(op_index + 1);
            children.remove(op_index);
            let left = children.remove(op_index - 1);
            self.count_node()?;
            let call = Node::List {
                children: vec![op_plain, right, left],
            };
            children.insert(op_index - 1, call);
            if children.len() == 1
                && let Node::List {
                    children: unwrapped,
                } = children.remove(0)
            {
                children = unwrapped;
            }
        }
        Ok(children)
    }

    fn desugar_pipes(&mut self, children: Vec<Node>) -> Result<Vec<Node>, MondoError> {
        if !children.iter().any(|node| matches!(node, Node::Pipe)) {
            return Ok(children);
        }

        // Leading `#` builds an implicit lambda `(fn (_) ...)`.
        if matches!(children.first(), Some(Node::Pipe)) {
            if children.len() == 1 || matches!(children.get(1), Some(Node::Pipe)) {
                return Err("mondo: empty pipe expression".into());
            }
            let arg = Node::Plain {
                value: "_".to_owned(),
                loc: None,
            };
            let mut body_input = Vec::with_capacity(children.len() + 1);
            body_input.push(arg.clone());
            body_input.extend(children);
            let mut desugared = self.desugar(body_input, None)?;
            let body = if desugared.len() == 1 {
                desugared.remove(0)
            } else {
                self.count_node()?;
                Node::List {
                    children: desugared,
                }
            };
            self.count_node()?;
            return Ok(vec![
                Node::Plain {
                    value: "fn".to_owned(),
                    loc: None,
                },
                Node::List {
                    children: vec![arg],
                },
                body,
            ]);
        }

        let mut chunks: Vec<Vec<Node>> = Vec::new();
        let mut current = Vec::new();
        for child in children {
            if matches!(child, Node::Pipe) {
                chunks.push(current);
                current = Vec::new();
            } else {
                current.push(child);
            }
        }
        chunks.push(current);

        let mut iter = chunks.into_iter();
        let mut acc = iter.next().unwrap_or_default();
        for mut right in iter {
            if right.is_empty() {
                return Err("mondo: trailing '#' with no right-hand expression".into());
            }
            let call = if acc.len() > 1 {
                self.count_node()?;
                Node::List { children: acc }
            } else {
                acc.pop().expect("non-empty left pipe chunk")
            };
            right.push(call);
            acc = right;
        }
        Ok(acc)
    }
}

/// Desugared, validated Mondo AST evaluated natively by `rustel-jsruntime`.
#[derive(Clone, Debug)]
pub enum MondoExpr {
    Silence,
    Number {
        value: f64,
        loc: Option<(usize, usize)>,
    },
    String {
        value: String,
        loc: Option<(usize, usize)>,
    },
    Symbol {
        name: String,
        loc: Option<(usize, usize)>,
    },
    Call {
        callee: Box<MondoExpr>,
        args: Vec<MondoExpr>,
    },
    Fn {
        params: Vec<String>,
        body: Vec<MondoExpr>,
    },
    Let {
        bindings: Vec<(String, MondoExpr)>,
        body: Vec<MondoExpr>,
    },
    Def {
        name: String,
        value: Box<MondoExpr>,
    },
    Match {
        clauses: Vec<(Option<MondoExpr>, MondoExpr)>,
    },
    If {
        cond: Box<MondoExpr>,
        then_branch: Box<MondoExpr>,
        else_branch: Box<MondoExpr>,
    },
}

struct Lowerer {
    base_offset: Option<usize>,
    strip_first_byte: bool,
    limit: usize,
}

impl Lowerer {
    fn map_loc(&self, loc: Option<(usize, usize)>) -> Option<(usize, usize)> {
        let (base, (s, e)) = (self.base_offset?, loc?);
        let (start, end) = if self.strip_first_byte {
            (
                base.saturating_add(s.saturating_sub(1)),
                base.saturating_add(e.saturating_sub(1)),
            )
        } else {
            (base.saturating_add(s), base.saturating_add(e))
        };
        (start < end && end <= self.limit).then_some((start, end))
    }

    fn lower(&self, node: &Node) -> Result<MondoExpr, String> {
        match node {
            Node::Number { raw, loc } => {
                let value = raw
                    .parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite())
                    .ok_or_else(|| format!("mondo: invalid numeric literal '{raw}'"))?;
                Ok(MondoExpr::Number {
                    value,
                    loc: self.map_loc(*loc),
                })
            }
            Node::String { value, loc } => Ok(MondoExpr::String {
                value: value.clone(),
                loc: self.map_loc(*loc),
            }),
            Node::Plain { value, loc } => Ok(MondoExpr::Symbol {
                name: value.clone(),
                loc: self.map_loc(*loc),
            }),
            Node::Op { value } => Ok(MondoExpr::Symbol {
                name: value.clone(),
                loc: None,
            }),
            Node::List { children } => self.lower_list(children),
            Node::Pipe | Node::Stack | Node::Or => {
                Err("mondo: unexpected bare operator token".into())
            }
        }
    }

    fn lower_list(&self, children: &[Node]) -> Result<MondoExpr, String> {
        if children.is_empty() {
            return Ok(MondoExpr::Silence);
        }
        if let Node::Plain { value, .. } = &children[0] {
            match value.as_str() {
                "fn" => return self.lower_fn(&children[1..]),
                "let" => return self.lower_let(&children[1..]),
                "def" => return self.lower_def(&children[1..]),
                "match" => return self.lower_match(&children[1..]),
                "if" => return self.lower_if(&children[1..]),
                _ => {}
            }
        }
        let callee = self.lower(&children[0])?;
        let mut args = Vec::with_capacity(children.len().saturating_sub(1));
        for arg in &children[1..] {
            args.push(self.lower(arg)?);
        }
        Ok(MondoExpr::Call {
            callee: Box::new(callee),
            args,
        })
    }

    fn lower_fn(&self, rest: &[Node]) -> Result<MondoExpr, String> {
        if rest.len() < 2 {
            return Err("mondo: 'fn' expects a parameter list and body".into());
        }
        let Node::List {
            children: raw_params,
        } = &rest[0]
        else {
            return Err("mondo: 'fn' parameters must be a list".into());
        };
        let mut params = Vec::with_capacity(raw_params.len());
        for param in raw_params {
            let Node::Plain { value, .. } = param else {
                return Err("mondo: 'fn' parameter must be an identifier".into());
            };
            params.push(value.clone());
        }
        let mut body = Vec::with_capacity(rest.len() - 1);
        for expr in &rest[1..] {
            body.push(self.lower(expr)?);
        }
        Ok(MondoExpr::Fn { params, body })
    }

    fn lower_let(&self, rest: &[Node]) -> Result<MondoExpr, String> {
        if rest.len() < 2 {
            return Err("mondo: 'let' expects bindings and a body".into());
        }
        let Node::List { children: pairs } = &rest[0] else {
            return Err("mondo: 'let' bindings must be a list".into());
        };
        let mut bindings = Vec::with_capacity(pairs.len());
        for pair in pairs {
            let Node::List { children } = pair else {
                return Err("mondo: each 'let' binding must be a (name value) pair".into());
            };
            if children.len() != 2 {
                return Err("mondo: each 'let' binding must have a name and a value".into());
            }
            let Node::Plain { value: name, .. } = &children[0] else {
                return Err("mondo: 'let' binding name must be an identifier".into());
            };
            bindings.push((name.clone(), self.lower(&children[1])?));
        }
        let mut body = Vec::with_capacity(rest.len() - 1);
        for expr in &rest[1..] {
            body.push(self.lower(expr)?);
        }
        Ok(MondoExpr::Let { bindings, body })
    }

    fn lower_def(&self, rest: &[Node]) -> Result<MondoExpr, String> {
        if rest.len() < 2 {
            return Err("mondo: 'def' expects a name and a value".into());
        }
        match &rest[0] {
            Node::List { children } => {
                if children.is_empty() {
                    return Err("mondo: 'def' function header cannot be empty".into());
                }
                let Node::Plain { value: name, .. } = &children[0] else {
                    return Err("mondo: 'def' function name must be an identifier".into());
                };
                let mut params = Vec::with_capacity(children.len() - 1);
                for param in &children[1..] {
                    let Node::Plain { value, .. } = param else {
                        return Err("mondo: 'fn' parameter must be an identifier".into());
                    };
                    params.push(value.clone());
                }
                let mut body = Vec::with_capacity(rest.len() - 1);
                for expr in &rest[1..] {
                    body.push(self.lower(expr)?);
                }
                Ok(MondoExpr::Def {
                    name: name.clone(),
                    value: Box::new(MondoExpr::Fn { params, body }),
                })
            }
            Node::Plain { value: name, .. } => {
                if rest.len() != 2 {
                    return Err("mondo: 'def' expects exactly 2 arguments".into());
                }
                Ok(MondoExpr::Def {
                    name: name.clone(),
                    value: Box::new(self.lower(&rest[1])?),
                })
            }
            _ => Err("mondo: 'def' target must be an identifier or parameter list".into()),
        }
    }

    fn lower_match(&self, clauses: &[Node]) -> Result<MondoExpr, String> {
        let mut lowered = Vec::with_capacity(clauses.len());
        for clause in clauses {
            let Node::List { children } = clause else {
                return Err("mondo: each 'match' clause must be a (predicate expr) pair".into());
            };
            if children.len() != 2 {
                return Err("mondo: each 'match' clause must have 2 elements".into());
            }
            let pred = if matches!(&children[0], Node::Plain { value, .. } if value == "else") {
                None
            } else {
                Some(self.lower(&children[0])?)
            };
            lowered.push((pred, self.lower(&children[1])?));
        }
        Ok(MondoExpr::Match { clauses: lowered })
    }

    fn lower_if(&self, rest: &[Node]) -> Result<MondoExpr, String> {
        if rest.len() != 3 {
            return Ok(MondoExpr::Match {
                clauses: Vec::new(),
            });
        }
        Ok(MondoExpr::If {
            cond: Box::new(self.lower(&rest[0])?),
            then_branch: Box::new(self.lower(&rest[1])?),
            else_branch: Box::new(self.lower(&rest[2])?),
        })
    }
}

/// Parse and desugar a bounded Mondo snippet into a native Rust [`MondoExpr`].
///
/// When `wrap_square` is true (`mondi`), wraps the snippet in `[...]` and shifts
/// byte offsets back by 1 so locations still match the caller's source. An
/// error's offset is a byte of `source`, whatever `base_offset` is.
pub fn parse_mondo(
    source: &str,
    base_offset: Option<usize>,
    wrap_square: bool,
) -> Result<MondoExpr, MondoError> {
    if source.len() > MAX_MONDO_SOURCE_BYTES {
        return Err(format!("mondo: source exceeds {MAX_MONDO_SOURCE_BYTES} bytes").into());
    }
    let owned;
    let effective = if wrap_square {
        // On its own line, so that a comment at the end of the snippet does
        // not take the bracket with it.
        owned = format!("[{source}\n]");
        owned.as_str()
    } else {
        source
    };
    let root = tokenize(effective)
        .and_then(|tokens| Parser::new(tokens, effective.len()).parse_program())
        .map_err(|error| MondoError {
            // Back from the wrapped text to the caller's. The added text is
            // not in the caller's, so an error on it has no place.
            offset: error.offset.and_then(|offset| match wrap_square {
                false => Some(offset),
                true => (1..=source.len()).contains(&offset).then(|| offset - 1),
            }),
            ..error
        })?;
    let lowerer = Lowerer {
        base_offset,
        strip_first_byte: wrap_square,
        limit: base_offset.map_or(usize::MAX, |base| base.saturating_add(source.len())),
    };
    Ok(lowerer.lower(&root)?)
}

/// Playable leaf byte spans inside a Mondo snippet for editor highlighting.
pub fn mondo_locations(source: &str, base_offset: usize, wrap_square: bool) -> Vec<(usize, usize)> {
    let Ok(root) = parse_mondo(source, Some(base_offset), wrap_square) else {
        return Vec::new();
    };
    let mut spans = Vec::new();
    collect_expr_locations(&root, &mut spans);
    spans
}

fn collect_expr_locations(expr: &MondoExpr, spans: &mut Vec<(usize, usize)>) {
    match expr {
        MondoExpr::Silence => {}
        MondoExpr::Number { loc, .. }
        | MondoExpr::String { loc, .. }
        | MondoExpr::Symbol { loc, .. } => {
            if let Some(span) = *loc {
                spans.push(span);
            }
        }
        MondoExpr::Call { callee, args } => {
            collect_expr_locations(callee, spans);
            for arg in args {
                collect_expr_locations(arg, spans);
            }
        }
        MondoExpr::Fn { body, .. } => {
            for item in body {
                collect_expr_locations(item, spans);
            }
        }
        MondoExpr::Let { bindings, body } => {
            for (_, value) in bindings {
                collect_expr_locations(value, spans);
            }
            for item in body {
                collect_expr_locations(item, spans);
            }
        }
        MondoExpr::Def { value, .. } => collect_expr_locations(value, spans),
        MondoExpr::Match { clauses } => {
            for (pred, branch) in clauses {
                if let Some(pred) = pred {
                    collect_expr_locations(pred, spans);
                }
                collect_expr_locations(branch, spans);
            }
        }
        MondoExpr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_expr_locations(cond, spans);
            collect_expr_locations(then_branch, spans);
            collect_expr_locations(else_branch, spans);
        }
    }
}
