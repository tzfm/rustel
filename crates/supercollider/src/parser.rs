//! Bounded recursive-descent parser for SuperCollider (`sclang`) syntax.

use crate::ast::{Arg, AssignTarget, BinOp, Expr, ExprKind, Param, Program, Stmt, UnaryOp};
use crate::lexer::{Diagnostic, Span, Token, TokenKind, tokenize};

const MAX_PARSE_DEPTH: usize = 64;
const MAX_EXPR_NODES: usize = 4_096;

pub fn parse(source: &str) -> Result<Program, Diagnostic> {
    let tokens = tokenize(source)?;
    let mut parser = Parser {
        tokens,
        pos: 0,
        depth: 0,
        expr_nodes: 0,
    };
    let statements = parser.parse_statement_list(None)?;
    if !matches!(parser.peek().kind, TokenKind::Eof) {
        return Err(Diagnostic {
            message: "supercollider: unexpected trailing token".to_owned(),
            offset: Some(parser.peek().span.start),
        });
    }
    Ok(Program { statements })
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
    expr_nodes: usize,
}

impl Parser {
    fn peek(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .or_else(|| self.tokens.last())
            .expect("token stream always ends with Eof")
    }

    fn peek_at(&self, offset: usize) -> Option<&Token> {
        self.tokens.get(self.pos + offset)
    }

    fn advance(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn enter(&mut self, offset: usize) -> Result<(), Diagnostic> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH {
            return Err(Diagnostic {
                message: "supercollider: expression nesting exceeds limit".to_owned(),
                offset: Some(offset),
            });
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn parse_statement_list(&mut self, stop: Option<&TokenKind>) -> Result<Vec<Stmt>, Diagnostic> {
        let mut stmts = Vec::new();
        loop {
            while matches!(self.peek().kind, TokenKind::Semicolon) {
                self.advance();
            }
            if matches!(self.peek().kind, TokenKind::Eof) {
                break;
            }
            if let Some(end_kind) = stop
                && &self.peek().kind == end_kind
            {
                break;
            }
            stmts.push(self.parse_stmt()?);
            if matches!(self.peek().kind, TokenKind::Semicolon) {
                self.advance();
            } else if let Some(end_kind) = stop {
                if &self.peek().kind == end_kind {
                    break;
                }
            } else if matches!(self.peek().kind, TokenKind::Eof) {
                break;
            }
        }
        Ok(stmts)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        if matches!(&self.peek().kind, TokenKind::Ident(name) if name == "var") {
            let start = self.advance().span.start;
            let mut bindings = Vec::new();
            loop {
                let (name, name_span) = self.expect_ident("variable name")?;
                let init = if matches!(self.peek().kind, TokenKind::Assign) {
                    self.advance();
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                let _ = name_span;
                bindings.push((name, init));
                if matches!(self.peek().kind, TokenKind::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
            let end = self.peek().span.start;
            return Ok(Stmt::VarDecl {
                bindings,
                span: Span { start, end },
            });
        }

        Ok(Stmt::Expr(self.parse_expr()?))
    }

    fn count_node(&mut self, offset: usize) -> Result<(), Diagnostic> {
        self.expr_nodes += 1;
        if self.expr_nodes > MAX_EXPR_NODES {
            return Err(Diagnostic {
                message: "supercollider: expression complexity exceeds limit".to_owned(),
                offset: Some(offset),
            });
        }
        Ok(())
    }

    fn parse_expr(&mut self) -> Result<Expr, Diagnostic> {
        let start = self.peek().span.start;
        self.count_node(start)?;
        self.enter(start)?;
        let res = self.parse_assign();
        self.leave();
        res
    }

    const MAX_BINARY_CHAIN: usize = 256;

    fn parse_assign(&mut self) -> Result<Expr, Diagnostic> {
        let left = self.parse_comparison()?;
        if matches!(self.peek().kind, TokenKind::Assign) {
            let target = match left.kind {
                ExprKind::Ident(name) => AssignTarget::Ident(name),
                ExprKind::EnvVar(name) => AssignTarget::EnvVar(name),
                _ => {
                    return Err(Diagnostic {
                        message: "supercollider: invalid assignment target".to_owned(),
                        offset: Some(left.span.start),
                    });
                }
            };
            let op_start = self.advance().span.start;
            self.enter(op_start)?;
            let value = self.parse_assign();
            self.leave();
            let value = value?;
            let span = Span {
                start: left.span.start,
                end: value.span.end,
            };
            return Ok(Expr {
                kind: ExprKind::Assign {
                    target,
                    value: Box::new(value),
                },
                span,
            });
        }
        Ok(left)
    }

    fn parse_comparison(&mut self) -> Result<Expr, Diagnostic> {
        let mut expr = self.parse_range()?;
        let mut chain = 0usize;
        loop {
            let op = match self.peek().kind {
                TokenKind::Compose => BinOp::Compose,
                TokenKind::Eq => BinOp::Eq,
                TokenKind::Neq => BinOp::Neq,
                TokenKind::Lt => BinOp::Lt,
                TokenKind::Le => BinOp::Le,
                TokenKind::Gt => BinOp::Gt,
                TokenKind::Ge => BinOp::Ge,
                _ => break,
            };
            chain += 1;
            if chain > Self::MAX_BINARY_CHAIN {
                return Err(Diagnostic {
                    message: "supercollider: expression chain too long".to_owned(),
                    offset: Some(self.peek().span.start),
                });
            }
            self.count_node(self.peek().span.start)?;
            self.advance();
            let right = self.parse_range()?;
            let span = Span {
                start: expr.span.start,
                end: right.span.end,
            };
            expr = Expr {
                kind: ExprKind::Binary {
                    op,
                    left: Box::new(expr),
                    right: Box::new(right),
                },
                span,
            };
        }
        Ok(expr)
    }

    fn parse_range(&mut self) -> Result<Expr, Diagnostic> {
        let mut expr = self.parse_additive()?;
        let mut chain = 0usize;
        while matches!(self.peek().kind, TokenKind::DotDot) {
            chain += 1;
            if chain > Self::MAX_BINARY_CHAIN {
                return Err(Diagnostic {
                    message: "supercollider: expression chain too long".to_owned(),
                    offset: Some(self.peek().span.start),
                });
            }
            self.count_node(self.peek().span.start)?;
            self.advance();
            let right = self.parse_additive()?;
            let span = Span {
                start: expr.span.start,
                end: right.span.end,
            };
            expr = Expr {
                kind: ExprKind::Binary {
                    op: BinOp::Range,
                    left: Box::new(expr),
                    right: Box::new(right),
                },
                span,
            };
        }
        Ok(expr)
    }

    fn parse_additive(&mut self) -> Result<Expr, Diagnostic> {
        let mut expr = self.parse_multiplicative()?;
        let mut chain = 0usize;
        loop {
            let op = match self.peek().kind {
                TokenKind::Plus => BinOp::Add,
                TokenKind::Minus => BinOp::Sub,
                _ => break,
            };
            chain += 1;
            if chain > Self::MAX_BINARY_CHAIN {
                return Err(Diagnostic {
                    message: "supercollider: expression chain too long".to_owned(),
                    offset: Some(self.peek().span.start),
                });
            }
            self.count_node(self.peek().span.start)?;
            self.advance();
            let right = self.parse_multiplicative()?;
            let span = Span {
                start: expr.span.start,
                end: right.span.end,
            };
            expr = Expr {
                kind: ExprKind::Binary {
                    op,
                    left: Box::new(expr),
                    right: Box::new(right),
                },
                span,
            };
        }
        Ok(expr)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr, Diagnostic> {
        let mut expr = self.parse_dup()?;
        let mut chain = 0usize;
        loop {
            let op = match self.peek().kind {
                TokenKind::Star => BinOp::Mul,
                TokenKind::Slash => BinOp::Div,
                TokenKind::Percent => BinOp::Mod,
                TokenKind::Pow => BinOp::Pow,
                _ => break,
            };
            chain += 1;
            if chain > Self::MAX_BINARY_CHAIN {
                return Err(Diagnostic {
                    message: "supercollider: expression chain too long".to_owned(),
                    offset: Some(self.peek().span.start),
                });
            }
            self.count_node(self.peek().span.start)?;
            self.advance();
            let right = self.parse_dup()?;
            let span = Span {
                start: expr.span.start,
                end: right.span.end,
            };
            expr = Expr {
                kind: ExprKind::Binary {
                    op,
                    left: Box::new(expr),
                    right: Box::new(right),
                },
                span,
            };
        }
        Ok(expr)
    }

    fn parse_dup(&mut self) -> Result<Expr, Diagnostic> {
        let mut expr = self.parse_unary()?;
        let mut chain = 0usize;
        while matches!(self.peek().kind, TokenKind::Bang) {
            chain += 1;
            if chain > Self::MAX_BINARY_CHAIN {
                return Err(Diagnostic {
                    message: "supercollider: expression chain too long".to_owned(),
                    offset: Some(self.peek().span.start),
                });
            }
            self.count_node(self.peek().span.start)?;
            self.advance();
            let right = self.parse_unary()?;
            let span = Span {
                start: expr.span.start,
                end: right.span.end,
            };
            expr = Expr {
                kind: ExprKind::Binary {
                    op: BinOp::Dup,
                    left: Box::new(expr),
                    right: Box::new(right),
                },
                span,
            };
        }
        Ok(expr)
    }

    fn parse_unary(&mut self) -> Result<Expr, Diagnostic> {
        if matches!(self.peek().kind, TokenKind::Minus)
            && !matches!(self.peek_at(1).map(|t| &t.kind), Some(TokenKind::Number(_)))
        {
            let start = self.advance().span.start;
            self.enter(start)?;
            let inner = self.parse_unary();
            self.leave();
            let inner = inner?;
            let span = Span {
                start,
                end: inner.span.end,
            };
            return Ok(Expr {
                kind: ExprKind::Unary {
                    op: UnaryOp::Neg,
                    expr: Box::new(inner),
                },
                span,
            });
        }
        if matches!(self.peek().kind, TokenKind::Star) {
            let start = self.advance().span.start;
            self.enter(start)?;
            let inner = self.parse_unary();
            self.leave();
            let inner = inner?;
            let span = Span {
                start,
                end: inner.span.end,
            };
            return Ok(Expr {
                kind: ExprKind::Unary {
                    op: UnaryOp::Splat,
                    expr: Box::new(inner),
                },
                span,
            });
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, Diagnostic> {
        let mut expr = self.parse_primary()?;
        let mut chain = 0usize;
        loop {
            match self.peek().kind {
                TokenKind::Dot => {
                    chain += 1;
                    if chain > Self::MAX_BINARY_CHAIN {
                        return Err(Diagnostic {
                            message: "supercollider: expression chain too long".to_owned(),
                            offset: Some(self.peek().span.start),
                        });
                    }
                    self.count_node(self.peek().span.start)?;
                    self.advance();
                    // Shorthand `fn.(args)` is `fn.value(args)` in sclang.
                    if matches!(self.peek().kind, TokenKind::LParen) {
                        let (mut args, mut end) = self.parse_arg_list()?;
                        while matches!(self.peek().kind, TokenKind::LBrace) {
                            let block = self.parse_block()?;
                            end = block.span.end;
                            let span = block.span;
                            args.push(Arg {
                                name: None,
                                value: block,
                                span,
                            });
                        }
                        let span = Span {
                            start: expr.span.start,
                            end,
                        };
                        expr = Expr {
                            kind: ExprKind::MethodCall {
                                receiver: Box::new(expr),
                                method: "value".to_owned(),
                                args,
                            },
                            span,
                        };
                        continue;
                    }
                    let (method, method_span) = self.expect_ident("method name after '.'")?;
                    let (mut args, mut end) = if matches!(self.peek().kind, TokenKind::LParen) {
                        self.parse_arg_list()?
                    } else {
                        (Vec::new(), method_span.end)
                    };
                    // Trailing block arguments: `n.do { ... }`, `cond.if { ... } { ... }`.
                    while matches!(self.peek().kind, TokenKind::LBrace) {
                        let block = self.parse_block()?;
                        end = block.span.end;
                        let span = block.span;
                        args.push(Arg {
                            name: None,
                            value: block,
                            span,
                        });
                    }
                    let span = Span {
                        start: expr.span.start,
                        end,
                    };
                    expr = Expr {
                        kind: ExprKind::MethodCall {
                            receiver: Box::new(expr),
                            method,
                            args,
                        },
                        span,
                    };
                }
                TokenKind::LParen if matches!(expr.kind, ExprKind::Ident(_)) => {
                    let (mut args, mut end) = self.parse_arg_list()?;
                    // Trailing block arguments: `if (cond) { then } { else }`.
                    while matches!(self.peek().kind, TokenKind::LBrace) {
                        let block = self.parse_block()?;
                        end = block.span.end;
                        let span = block.span;
                        args.push(Arg {
                            name: None,
                            value: block,
                            span,
                        });
                    }
                    let span = Span {
                        start: expr.span.start,
                        end,
                    };
                    expr = Expr {
                        kind: ExprKind::Call {
                            callee: Box::new(expr),
                            args,
                        },
                        span,
                    };
                }
                TokenKind::LBracket => {
                    chain += 1;
                    if chain > Self::MAX_BINARY_CHAIN {
                        return Err(Diagnostic {
                            message: "supercollider: expression chain too long".to_owned(),
                            offset: Some(self.peek().span.start),
                        });
                    }
                    self.count_node(self.peek().span.start)?;
                    self.advance();
                    let index = self.parse_expr()?;
                    if !matches!(self.peek().kind, TokenKind::RBracket) {
                        return Err(Diagnostic {
                            message: "supercollider: expected ']' after index".to_owned(),
                            offset: Some(self.peek().span.start),
                        });
                    }
                    let close = self.advance();
                    let span = Span {
                        start: expr.span.start,
                        end: close.span.end,
                    };
                    expr = Expr {
                        kind: ExprKind::Index {
                            receiver: Box::new(expr),
                            index: Box::new(index),
                        },
                        span,
                    };
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_arg_list(&mut self) -> Result<(Vec<Arg>, usize), Diagnostic> {
        let open = self.advance();
        debug_assert_eq!(open.kind, TokenKind::LParen);
        let mut args = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RParen | TokenKind::Eof) {
            let arg_start = self.peek().span.start;
            let named = matches!(self.peek().kind, TokenKind::Ident(_))
                && matches!(self.peek_at(1).map(|t| &t.kind), Some(TokenKind::Colon));
            let (name, value) = if named {
                let (key, _) = self.expect_ident("keyword argument")?;
                self.advance(); // ':'
                (Some(key), self.parse_expr()?)
            } else {
                (None, self.parse_expr()?)
            };
            let span = Span {
                start: arg_start,
                end: value.span.end,
            };
            args.push(Arg { name, value, span });
            if matches!(self.peek().kind, TokenKind::Comma) {
                self.advance();
            } else {
                break;
            }
        }
        if !matches!(self.peek().kind, TokenKind::RParen) {
            return Err(Diagnostic {
                message: "supercollider: expected ')' to close argument list".to_owned(),
                offset: Some(self.peek().span.start),
            });
        }
        let close = self.advance();
        Ok((args, close.span.end))
    }

    fn parse_primary(&mut self) -> Result<Expr, Diagnostic> {
        let tok = self.peek().clone();
        // Negative numeric literal binds tighter than postfix methods (`-23.dbamp`).
        if matches!(tok.kind, TokenKind::Minus)
            && matches!(self.peek_at(1).map(|t| &t.kind), Some(TokenKind::Number(_)))
        {
            self.advance();
            let num = self.advance();
            if let TokenKind::Number(n) = num.kind {
                return Ok(Expr {
                    kind: ExprKind::Number(-n),
                    span: Span {
                        start: tok.span.start,
                        end: num.span.end,
                    },
                });
            }
        }
        match tok.kind {
            TokenKind::Number(n) => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::Number(n),
                    span: tok.span,
                })
            }
            TokenKind::String(s) => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::String(s),
                    span: tok.span,
                })
            }
            TokenKind::Symbol(s) => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::Symbol(s),
                    span: tok.span,
                })
            }
            TokenKind::EnvVar(name) => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::EnvVar(name),
                    span: tok.span,
                })
            }
            TokenKind::Ident(name) => {
                self.advance();
                let kind = match name.as_str() {
                    "true" => ExprKind::Bool(true),
                    "false" => ExprKind::Bool(false),
                    "nil" => ExprKind::Nil,
                    "inf" => ExprKind::Inf,
                    _ => ExprKind::Ident(name),
                };
                Ok(Expr {
                    kind,
                    span: tok.span,
                })
            }
            TokenKind::LBracket => {
                self.advance();
                let mut items = Vec::new();
                while !matches!(self.peek().kind, TokenKind::RBracket | TokenKind::Eof) {
                    // Key-value pair syntax in arrays: `[instrument: \acid, amp: 0.2]`.
                    let is_kv = matches!(self.peek().kind, TokenKind::Ident(_))
                        && matches!(self.peek_at(1).map(|t| &t.kind), Some(TokenKind::Colon));
                    if is_kv {
                        let (key, key_span) = self.expect_ident("array key")?;
                        self.advance(); // ':'
                        items.push(Expr {
                            kind: ExprKind::Symbol(key),
                            span: key_span,
                        });
                        items.push(self.parse_expr()?);
                    } else {
                        items.push(self.parse_expr()?);
                    }
                    if matches!(self.peek().kind, TokenKind::Comma) {
                        self.advance();
                    } else {
                        break;
                    }
                }
                if !matches!(self.peek().kind, TokenKind::RBracket) {
                    return Err(Diagnostic {
                        message: "supercollider: expected ']' to close array".to_owned(),
                        offset: Some(self.peek().span.start),
                    });
                }
                let close = self.advance();
                Ok(Expr {
                    kind: ExprKind::Array(items),
                    span: Span {
                        start: tok.span.start,
                        end: close.span.end,
                    },
                })
            }
            TokenKind::LBrace => self.parse_block(),
            TokenKind::LParen => {
                self.advance();
                let body = self.parse_statement_list(Some(&TokenKind::RParen))?;
                if !matches!(self.peek().kind, TokenKind::RParen) {
                    return Err(Diagnostic {
                        message: "supercollider: expected ')' to close group".to_owned(),
                        offset: Some(self.peek().span.start),
                    });
                }
                let close = self.advance();
                Ok(Expr {
                    kind: ExprKind::Group(body),
                    span: Span {
                        start: tok.span.start,
                        end: close.span.end,
                    },
                })
            }
            _ => Err(Diagnostic {
                message: "supercollider: expected expression".to_owned(),
                offset: Some(tok.span.start),
            }),
        }
    }

    fn parse_block(&mut self) -> Result<Expr, Diagnostic> {
        let open = self.advance();
        debug_assert_eq!(open.kind, TokenKind::LBrace);
        let mut params = Vec::new();

        // Pipe parameter list: { |freq = 440, amp = 0.2| ... }
        if matches!(self.peek().kind, TokenKind::Pipe) {
            self.advance();
            while !matches!(self.peek().kind, TokenKind::Pipe | TokenKind::Eof) {
                let p_start = self.peek().span.start;
                let (name, name_span) = self.expect_ident("parameter name")?;
                let default = if matches!(self.peek().kind, TokenKind::Assign) {
                    self.advance();
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                let p_end = default.as_ref().map_or(name_span.end, |e| e.span.end);
                params.push(Param {
                    name,
                    default,
                    span: Span {
                        start: p_start,
                        end: p_end,
                    },
                });
                if matches!(self.peek().kind, TokenKind::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
            if !matches!(self.peek().kind, TokenKind::Pipe) {
                return Err(Diagnostic {
                    message: "supercollider: expected '|' to close parameter list".to_owned(),
                    offset: Some(self.peek().span.start),
                });
            }
            self.advance();
        } else if matches!(&self.peek().kind, TokenKind::Ident(word) if word == "arg") {
            // `arg freq = 440, amp = 0.2;`
            self.advance();
            while !matches!(
                self.peek().kind,
                TokenKind::Semicolon | TokenKind::RBrace | TokenKind::Eof
            ) {
                let p_start = self.peek().span.start;
                let (name, name_span) = self.expect_ident("argument name")?;
                let default = if matches!(self.peek().kind, TokenKind::Assign) {
                    self.advance();
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                let p_end = default.as_ref().map_or(name_span.end, |e| e.span.end);
                params.push(Param {
                    name,
                    default,
                    span: Span {
                        start: p_start,
                        end: p_end,
                    },
                });
                if matches!(self.peek().kind, TokenKind::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
            if matches!(self.peek().kind, TokenKind::Semicolon) {
                self.advance();
            }
        }

        let body = self.parse_statement_list(Some(&TokenKind::RBrace))?;
        if !matches!(self.peek().kind, TokenKind::RBrace) {
            return Err(Diagnostic {
                message: "supercollider: expected '}' to close function block".to_owned(),
                offset: Some(self.peek().span.start),
            });
        }
        let close = self.advance();
        Ok(Expr {
            kind: ExprKind::Block { params, body },
            span: Span {
                start: open.span.start,
                end: close.span.end,
            },
        })
    }

    fn expect_ident(&mut self, what: &str) -> Result<(String, Span), Diagnostic> {
        let tok = self.peek().clone();
        if let TokenKind::Ident(name) = tok.kind {
            self.advance();
            Ok((name, tok.span))
        } else {
            Err(Diagnostic {
                message: format!("supercollider: expected {what}"),
                offset: Some(tok.span.start),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_synthdef_and_pbind() {
        let src = r#"
            SynthDef(\acid, { |freq = 220, amp = 0.25|
                var sig = RLPF.ar(Saw.ar(freq), 1200, 0.3);
                var env = EnvGen.kr(Env.perc(0.01, 0.35), doneAction: 2);
                Out.ar(0, Pan2.ar(sig * env * amp, 0));
            }).add;

            Pbind(
                \instrument, \acid,
                \midinote, Pseq([48, 55, 60], inf),
                \dur, 0.25
            ).play;
        "#;
        let program = parse(src).expect("parse");
        assert_eq!(program.statements.len(), 2);
    }

    #[test]
    fn parses_arg_style_block_and_dup_operator() {
        let src = "{ arg freq = 330; SinOsc.ar(freq) * 0.2 ! 2 }.play";
        let program = parse(src).expect("parse");
        assert_eq!(program.statements.len(), 1);
    }

    #[test]
    fn parses_gabber_example() {
        let src = r#"(
SynthDef(\gabberkick, {
    var snd, freq, high, lfo;
    freq = \freq.kr(440) * (Env.perc(0.001, 0.08, curve: -1).ar * 48 * \bend.kr(1)).midiratio;
    snd = Saw.ar(freq);
    snd = (snd * 100).tanh + ((snd.sign - snd) * -8.dbamp);
    high = HPF.ar(snd, 300);
    lfo = SinOsc.ar(8, [0, 0.5pi]).range(0, 0.01);
    high = high.dup(2) + (DelayC.ar(high, 0.01, lfo) * -2.dbamp);
    snd = LPF.ar(snd, 100).dup(2) + high;
    snd = RLPF.ar(snd, 7000, 2);
    snd = BPeakEQ.ar(snd, \ffreq.kr(3000) * XLine.kr(1, 0.8, 0.3), 0.5, 15);
    snd = snd * Env.asr(0.001, 1, 0.05).ar(2, \gate.kr(1));
    Out.ar(\out.kr(0), snd * \amp.kr(0.1));
}).add;
)
(
var durations;
durations = [1, 1, 1, 1, 3/4, 1/4, 1/2, 3/4, 1/4, 1/2];
Ppar([
    Pbind(*[
        instrument: \gabberkick,
        amp: -23.dbamp,
        freq: 60,
        legato: 0.8,
        ffreq: Pseq((0..(durations.size * 4 - 1)).normalize, inf).linexp(0, 1, 100, 4000),
        dur: Pseq(durations, inf),
        bend: Pfuncn({ |x| if(x < (1/2), 0.4, 1) }, inf) <> Pkey(\dur),
    ]),
]).play(TempoClock(210 / 60));
)"#;
        if let Err(err) = parse(src) {
            let off = err.offset.unwrap_or(0);
            let ctx = &src[off.saturating_sub(20)..(off + 40).min(src.len())];
            panic!("parse failed at {off}: {} near {ctx:?}", err.message);
        }
    }

    #[test]
    fn rejects_deep_assignment_unary_and_binary_chains() {
        let assigns = format!("{}1", "a=".repeat(200));
        assert!(parse(&assigns).is_err());
        let unaries = format!("{}a", "-".repeat(200));
        assert!(parse(&unaries).is_err());
        let splats = format!("{}a", "*".repeat(200));
        assert!(parse(&splats).is_err());
        let adds = format!("{}1", "1+".repeat(300));
        assert!(parse(&adds).is_err());
        let postfix = format!("a{}", ".b".repeat(300));
        assert!(parse(&postfix).is_err());
        let mut nested = String::from("1");
        for _ in 0..25 {
            nested = format!("({}{nested})", "1+".repeat(200));
        }
        assert!(parse(&nested).is_err());
    }
}
