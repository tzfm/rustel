//! Bounded recursive-descent parser for SuperCollider (`sclang`) syntax.

use crate::ast::{Arg, AssignTarget, BinOp, Expr, ExprKind, Param, Program, Stmt, UnaryOp};
use crate::lexer::{Diagnostic, Span, Token, TokenKind, tokenize};

const MAX_PARSE_DEPTH: usize = 64;

pub fn parse(source: &str) -> Result<Program, Diagnostic> {
    let tokens = tokenize(source)?;
    let mut parser = Parser {
        tokens,
        pos: 0,
        depth: 0,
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

    fn parse_expr(&mut self) -> Result<Expr, Diagnostic> {
        let start = self.peek().span.start;
        self.enter(start)?;
        let res = self.parse_assign();
        self.leave();
        res
    }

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
            self.advance();
            let value = self.parse_assign()?;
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
        let mut expr = self.parse_additive()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Eq => BinOp::Eq,
                TokenKind::Neq => BinOp::Neq,
                TokenKind::Lt => BinOp::Lt,
                TokenKind::Le => BinOp::Le,
                TokenKind::Gt => BinOp::Gt,
                TokenKind::Ge => BinOp::Ge,
                _ => break,
            };
            self.advance();
            let right = self.parse_additive()?;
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

    fn parse_additive(&mut self) -> Result<Expr, Diagnostic> {
        let mut expr = self.parse_multiplicative()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Plus => BinOp::Add,
                TokenKind::Minus => BinOp::Sub,
                _ => break,
            };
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
        loop {
            let op = match self.peek().kind {
                TokenKind::Star => BinOp::Mul,
                TokenKind::Slash => BinOp::Div,
                TokenKind::Percent => BinOp::Mod,
                TokenKind::Pow => BinOp::Pow,
                _ => break,
            };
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
        while matches!(self.peek().kind, TokenKind::Bang) {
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
        if matches!(self.peek().kind, TokenKind::Minus) {
            let start = self.advance().span.start;
            let inner = self.parse_unary()?;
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
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, Diagnostic> {
        let mut expr = self.parse_primary()?;
        loop {
            match self.peek().kind {
                TokenKind::Dot => {
                    self.advance();
                    let (method, method_span) = self.expect_ident("method name after '.'")?;
                    let (args, end) = if matches!(self.peek().kind, TokenKind::LParen) {
                        self.parse_arg_list()?
                    } else {
                        (Vec::new(), method_span.end)
                    };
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
                TokenKind::LParen => {
                    let (args, end) = self.parse_arg_list()?;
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
                    items.push(self.parse_expr()?);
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
}
