//! Compiler from SuperCollider AST to `SynthDef` UGen graphs and Rustel score expressions.

use std::collections::HashMap;

use crate::ast::{Arg, AssignTarget, BinOp, Expr, ExprKind, Param, Program, Stmt, UnaryOp};
use crate::lexer::{Diagnostic, Span};
use crate::ugen::{EnvShape, Rate, SynthDef, SynthGraph, UgenOp};

#[derive(Clone, Debug)]
pub struct CompiledProgram {
    pub synth_defs: Vec<SynthDef>,
    /// Rustel JavaScript score expression that plays this SuperCollider program.
    pub score_js: String,
    /// Source byte ranges of playable items for Studio highlight feedback.
    pub source_spans: Vec<(usize, usize)>,
}

/// Parse and compile a SuperCollider program into `SynthDef`s and a playable Rustel expression.
pub fn compile(source: &str) -> Result<CompiledProgram, Diagnostic> {
    let program = crate::parser::parse(source)?;
    compile_program(&program)
}

pub fn compile_program(program: &Program) -> Result<CompiledProgram, Diagnostic> {
    let mut compiler = ProgramCompiler::default();
    for stmt in &program.statements {
        compiler.eval_top_stmt(stmt)?;
    }

    let score_js = match compiler.lanes.len() {
        0 => "silence".to_owned(),
        1 => compiler.lanes.remove(0),
        _ => format!("stack({})", compiler.lanes.join(", ")),
    };

    Ok(CompiledProgram {
        synth_defs: compiler.synth_def_list,
        score_js,
        source_spans: compiler.source_spans,
    })
}

#[derive(Default)]
struct ProgramCompiler {
    synth_defs: HashMap<String, SynthDef>,
    synth_def_list: Vec<SynthDef>,
    vars: HashMap<String, Expr>,
    env_vars: HashMap<String, Expr>,
    lanes: Vec<String>,
    source_spans: Vec<(usize, usize)>,
}

impl ProgramCompiler {
    fn eval_top_stmt(&mut self, stmt: &Stmt) -> Result<(), Diagnostic> {
        match stmt {
            Stmt::VarDecl { bindings, .. } => {
                for (name, init) in bindings {
                    if let Some(expr) = init {
                        self.vars.insert(name.clone(), expr.clone());
                    }
                }
                Ok(())
            }
            Stmt::Expr(expr) => self.eval_top_expr(expr),
        }
    }

    fn eval_top_expr(&mut self, expr: &Expr) -> Result<(), Diagnostic> {
        match &expr.kind {
            ExprKind::Group(stmts) => {
                for s in stmts {
                    self.eval_top_stmt(s)?;
                }
                Ok(())
            }
            ExprKind::Assign { target, value } => {
                match target {
                    AssignTarget::Ident(name) => {
                        self.vars.insert(name.clone(), (**value).clone());
                    }
                    AssignTarget::EnvVar(name) => {
                        self.env_vars.insert(name.clone(), (**value).clone());
                    }
                }
                Ok(())
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args: _,
            } => match method.as_str() {
                "add" | "store" | "load" => {
                    if let Some(def) = self.try_compile_synthdef(receiver)? {
                        self.synth_defs.insert(def.name.clone(), def.clone());
                        self.synth_def_list.push(def);
                        return Ok(());
                    }
                    Ok(())
                }
                "play" => self.emit_playable(receiver, expr.span),
                _ => {
                    if let Some(def) = self.try_compile_synthdef(expr)? {
                        self.synth_defs.insert(def.name.clone(), def.clone());
                        self.synth_def_list.push(def);
                    }
                    Ok(())
                }
            },
            _ => {
                if let Some(def) = self.try_compile_synthdef(expr)? {
                    self.synth_defs.insert(def.name.clone(), def.clone());
                    self.synth_def_list.push(def);
                }
                Ok(())
            }
        }
    }

    fn emit_playable(&mut self, receiver: &Expr, span: Span) -> Result<(), Diagnostic> {
        match &receiver.kind {
            // `{ SinOsc.ar(220) * 0.2 }.play`
            ExprKind::Block { params, body } => {
                let graph = compile_ugen_block(params, body, receiver.span)?;
                let kabel = graph.to_kabel_expr();
                self.lanes
                    .push(format!("worklet(\"{}\")", escape_js_str(&kabel)));
                self.source_spans.push((span.start, span.end));
                Ok(())
            }
            // `Ndef(\drone, { ... }).play`
            ExprKind::Call { callee, args } if is_ident(callee, "Ndef") => {
                if let Some(block) = args.get(1)
                    && let ExprKind::Block { params, body } = &block.value.kind
                {
                    let graph = compile_ugen_block(params, body, block.value.span)?;
                    let kabel = graph.to_kabel_expr();
                    self.lanes
                        .push(format!("worklet(\"{}\")", escape_js_str(&kabel)));
                    self.source_spans.push((span.start, span.end));
                    return Ok(());
                }
                Err(Diagnostic {
                    message: "supercollider: Ndef expects (\\name, { ... })".to_owned(),
                    offset: Some(receiver.span.start),
                })
            }
            // `Pdef(\lead, Pbind(...)).play`
            ExprKind::Call { callee, args } if is_ident(callee, "Pdef") => {
                let Some(inner) = args.get(1) else {
                    return Err(Diagnostic {
                        message: "supercollider: Pdef expects (\\name, Pbind(...))".to_owned(),
                        offset: Some(receiver.span.start),
                    });
                };
                self.emit_playable(&inner.value, span)
            }
            // `Pbind(\instrument, \acid, ...).play`
            ExprKind::Call { callee, args } if is_ident(callee, "Pbind") => {
                let js = self.compile_pbind(args, receiver.span)?;
                self.lanes.push(js);
                self.source_spans.push((span.start, span.end));
                Ok(())
            }
            ExprKind::MethodCall {
                receiver: inner,
                method,
                args,
            } if is_ident(inner, "Pbind") && method == "new" => {
                let js = self.compile_pbind(args, receiver.span)?;
                self.lanes.push(js);
                self.source_spans.push((span.start, span.end));
                Ok(())
            }
            // `~pat.play` or `pat.play`
            ExprKind::Ident(name) => {
                if let Some(bound) = self.vars.get(name).cloned() {
                    self.emit_playable(&bound, span)
                } else {
                    Err(Diagnostic {
                        message: format!("supercollider: unknown identifier `{name}`"),
                        offset: Some(receiver.span.start),
                    })
                }
            }
            ExprKind::EnvVar(name) => {
                if let Some(bound) = self.env_vars.get(name).cloned() {
                    self.emit_playable(&bound, span)
                } else {
                    Err(Diagnostic {
                        message: format!("supercollider: unknown environment variable `~{name}`"),
                        offset: Some(receiver.span.start),
                    })
                }
            }
            _ => Err(Diagnostic {
                message:
                    "supercollider: .play expects a function block `{ ... }`, Pbind, Pdef, or Ndef"
                        .to_owned(),
                offset: Some(receiver.span.start),
            }),
        }
    }

    fn try_compile_synthdef(&self, expr: &Expr) -> Result<Option<SynthDef>, Diagnostic> {
        let args = match &expr.kind {
            ExprKind::Call { callee, args } if is_ident(callee, "SynthDef") => args,
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if is_ident(receiver, "SynthDef") && method == "new" => args,
            _ => return Ok(None),
        };

        let Some(name_arg) = args.first() else {
            return Err(Diagnostic {
                message: "supercollider: SynthDef requires a symbol name and function block"
                    .to_owned(),
                offset: Some(expr.span.start),
            });
        };
        let name = match &name_arg.value.kind {
            ExprKind::Symbol(s) | ExprKind::String(s) => s.clone(),
            _ => {
                return Err(Diagnostic {
                    message: "supercollider: SynthDef name must be a \\symbol or string".to_owned(),
                    offset: Some(name_arg.span.start),
                });
            }
        };

        let Some(body_arg) = args.get(1) else {
            return Err(Diagnostic {
                message: "supercollider: SynthDef requires a UGen function block `{ ... }`"
                    .to_owned(),
                offset: Some(expr.span.start),
            });
        };
        let ExprKind::Block { params, body } = &body_arg.value.kind else {
            return Err(Diagnostic {
                message:
                    "supercollider: SynthDef second argument must be a function block `{ ... }`"
                        .to_owned(),
                offset: Some(body_arg.span.start),
            });
        };

        let controls = extract_controls(params);
        let graph = compile_ugen_block(params, body, body_arg.span)?;
        Ok(Some(SynthDef {
            name,
            controls,
            graph,
        }))
    }

    fn compile_pbind(&self, args: &[Arg], span: Span) -> Result<String, Diagnostic> {
        if !args.len().is_multiple_of(2) {
            return Err(Diagnostic {
                message: "supercollider: Pbind expects alternating \\key, value pairs".to_owned(),
                offset: Some(span.start),
            });
        }

        let mut instrument = "default".to_owned();
        let mut midinote: Option<String> = None;
        let mut freq: Option<String> = None;
        let mut degree: Option<String> = None;
        let mut amp: Option<String> = None;
        let mut pan: Option<String> = None;
        let mut dur_beats: Option<f64> = None;
        let mut cutoff: Option<String> = None;
        let mut rq: Option<String> = None;
        let mut legato: Option<String> = None;

        for pair in args.as_chunks::<2>().0 {
            let key = match &pair[0].value.kind {
                ExprKind::Symbol(s) | ExprKind::String(s) => s.as_str(),
                _ => {
                    return Err(Diagnostic {
                        message: "supercollider: Pbind keys must be \\symbols".to_owned(),
                        offset: Some(pair[0].span.start),
                    });
                }
            };
            let val = &pair[1].value;
            match key {
                "instrument" => {
                    if let ExprKind::Symbol(s) | ExprKind::String(s) = &val.kind {
                        instrument = s.clone();
                    }
                }
                "midinote" | "note" => {
                    midinote = Some(compile_pattern_expr(val, key == "note")?);
                }
                "degree" => {
                    degree = Some(compile_pattern_expr(val, false)?);
                }
                "freq" => {
                    freq = Some(compile_pattern_expr(val, false)?);
                }
                "amp" => {
                    amp = Some(compile_pattern_expr(val, false)?);
                }
                "pan" => {
                    pan = Some(compile_pattern_expr(val, false)?);
                }
                "dur" => {
                    if let Some(d) = eval_const_number(val)
                        && d > 0.0
                    {
                        dur_beats = Some(d);
                    }
                }
                "cutoff" | "lpf" => {
                    cutoff = Some(compile_pattern_expr(val, false)?);
                }
                "rq" => {
                    rq = Some(compile_pattern_expr(val, false)?);
                }
                "legato" | "sustain" => {
                    legato = Some(compile_pattern_expr(val, false)?);
                }
                _ => {}
            }
        }

        // Base note/frequency pattern
        let mut chain = if let Some(f) = freq {
            format!("freq({f})")
        } else if let Some(m) = midinote {
            format!("note({m})")
        } else if let Some(d) = degree {
            format!("n({d}).scale(\"C4:major\")")
        } else {
            "note(60)".to_owned()
        };

        // Attach sound source: custom SynthDef lowered to K(...) or built-in default synth.
        if let Some(def) = self.synth_defs.get(&instrument) {
            let kabel = def.graph.to_kabel_expr();
            // Keep frequency/note driving sFreq via `.note(...)` / `.freq(...)` on worklet("...")
            let mut k_chain = format!("worklet(\"{}\")", escape_js_str(&kabel));
            if let Some(f) = extract_pbind_value(args, "freq") {
                k_chain.push_str(&format!(".freq({})", compile_pattern_expr(f, false)?));
            } else if let Some(m) = extract_pbind_value(args, "midinote") {
                k_chain.push_str(&format!(".note({})", compile_pattern_expr(m, false)?));
            } else if let Some(n) = extract_pbind_value(args, "note") {
                k_chain.push_str(&format!(".note({})", compile_pattern_expr(n, true)?));
            } else if let Some(d) = extract_pbind_value(args, "degree") {
                k_chain.push_str(&format!(
                    ".n({}).scale(\"C4:major\")",
                    compile_pattern_expr(d, false)?
                ));
            } else {
                k_chain.push_str(".note(60)");
            }
            chain = k_chain;
        } else {
            let sound_name = if instrument == "default" {
                "sawtooth"
            } else {
                instrument.as_str()
            };
            chain.push_str(&format!(".s(\"{}\")", escape_js_str(sound_name)));
            if instrument == "default" {
                chain.push_str(".lpf(2200).release(0.25)");
            }
        }

        if let Some(a) = amp {
            chain.push_str(&format!(".gain({a})"));
        }
        if let Some(p) = pan {
            // SuperCollider pan is -1..1; Strudel pan is 0..1.
            chain.push_str(&format!(".pan(({p}).mul(0.5).add(0.5))"));
        }
        if let Some(c) = cutoff {
            chain.push_str(&format!(".lpf({c})"));
        }
        if let Some(r) = rq {
            chain.push_str(&format!(".lpq(pure(1).div({r}))"));
        }
        if let Some(l) = legato {
            chain.push_str(&format!(".legato({l})"));
        }
        if let Some(dur) = dur_beats {
            // In SuperCollider default 4-beat bar, dur=0.25 is 4 events per beat.
            let steps_per_cycle = (1.0 / dur).clamp(0.0625, 64.0);
            if (steps_per_cycle - 1.0).abs() > 1e-6 {
                // Keep speed aligned with pattern list length when Pseq was used.
                let seq_len = pbind_sequence_len(args).unwrap_or(1) as f64;
                let factor = (steps_per_cycle / seq_len).clamp(0.0625, 64.0);
                if (factor - 1.0).abs() > 1e-6 {
                    chain.push_str(&format!(".fast({factor})"));
                }
            }
        }

        Ok(chain)
    }
}

fn extract_pbind_value<'a>(args: &'a [Arg], wanted: &str) -> Option<&'a Expr> {
    for pair in args.as_chunks::<2>().0 {
        if let ExprKind::Symbol(s) | ExprKind::String(s) = &pair[0].value.kind
            && s == wanted
        {
            return Some(&pair[1].value);
        }
    }
    None
}

fn pbind_sequence_len(args: &[Arg]) -> Option<usize> {
    for key in ["midinote", "note", "degree", "freq"] {
        if let Some(expr) = extract_pbind_value(args, key)
            && let Some(len) = pattern_list_len(expr)
        {
            return Some(len);
        }
    }
    None
}

fn pattern_list_len(expr: &Expr) -> Option<usize> {
    match &expr.kind {
        ExprKind::Array(items) if !items.is_empty() => Some(items.len()),
        ExprKind::Call { callee, args }
            if matches!(ident_name(callee), Some("Pseq" | "Prand" | "Pxrand")) =>
        {
            args.first().and_then(|a| pattern_list_len(&a.value))
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
        } if matches!(ident_name(receiver), Some("Pseq" | "Prand" | "Pxrand"))
            && method == "new" =>
        {
            args.first().and_then(|a| pattern_list_len(&a.value))
        }
        _ => None,
    }
}

fn compile_pattern_expr(expr: &Expr, shift_middle_c: bool) -> Result<String, Diagnostic> {
    match &expr.kind {
        ExprKind::Number(n) => {
            let v = if shift_middle_c { *n + 60.0 } else { *n };
            Ok(format!("pure({v})"))
        }
        ExprKind::Unary {
            op: UnaryOp::Neg,
            expr: inner,
        } => {
            if let Some(n) = eval_const_number(inner) {
                let v = if shift_middle_c { -n + 60.0 } else { -n };
                return Ok(format!("pure({v})"));
            }
            Err(Diagnostic {
                message: "supercollider: expected numeric pattern value".to_owned(),
                offset: Some(expr.span.start),
            })
        }
        ExprKind::Symbol(s) if s == "rest" => Ok("silence".to_owned()),
        ExprKind::Array(items) => {
            let parts = items
                .iter()
                .map(|item| compile_pattern_expr(item, shift_middle_c))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(format!("fastcat({})", parts.join(", ")))
        }
        ExprKind::Call { callee, args } => {
            compile_pattern_ctor(callee, args, expr.span, shift_middle_c)
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
        } if method == "new" => compile_pattern_ctor(receiver, args, expr.span, shift_middle_c),
        ExprKind::Binary { op, left, right } => {
            let l = compile_pattern_expr(left, shift_middle_c)?;
            let r = compile_pattern_expr(right, false)?;
            let method = match op {
                BinOp::Add => "add",
                BinOp::Sub => "sub",
                BinOp::Mul => "mul",
                BinOp::Div => "div",
                _ => {
                    return Err(Diagnostic {
                        message: "supercollider: unsupported operator in pattern expression"
                            .to_owned(),
                        offset: Some(expr.span.start),
                    });
                }
            };
            Ok(format!("({l}).{method}({r})"))
        }
        _ => Err(Diagnostic {
            message: "supercollider: unsupported expression inside Pbind".to_owned(),
            offset: Some(expr.span.start),
        }),
    }
}

fn compile_pattern_ctor(
    callee: &Expr,
    args: &[Arg],
    span: Span,
    shift_middle_c: bool,
) -> Result<String, Diagnostic> {
    let Some(name) = ident_name(callee) else {
        return Err(Diagnostic {
            message: "supercollider: unsupported pattern constructor".to_owned(),
            offset: Some(span.start),
        });
    };
    match name {
        "Pseq" => {
            let Some(list) = args.first() else {
                return Err(Diagnostic {
                    message: "supercollider: Pseq requires a list argument".to_owned(),
                    offset: Some(span.start),
                });
            };
            compile_pattern_expr(&list.value, shift_middle_c)
        }
        "Prand" | "Pxrand" => {
            let Some(list) = args.first() else {
                return Err(Diagnostic {
                    message: format!("supercollider: {name} requires a list argument"),
                    offset: Some(span.start),
                });
            };
            let ExprKind::Array(items) = &list.value.kind else {
                return compile_pattern_expr(&list.value, shift_middle_c);
            };
            let parts = items
                .iter()
                .map(|item| compile_pattern_expr(item, shift_middle_c))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(format!("choose({})", parts.join(", ")))
        }
        "Pwhite" => {
            let lo = args
                .first()
                .and_then(|a| eval_const_number(&a.value))
                .unwrap_or(0.0);
            let hi = args
                .get(1)
                .and_then(|a| eval_const_number(&a.value))
                .unwrap_or(1.0);
            let lo = if shift_middle_c { lo + 60.0 } else { lo };
            let hi = if shift_middle_c { hi + 60.0 } else { hi };
            Ok(format!("rand.range({lo}, {hi})"))
        }
        "Pn" => {
            let Some(inner) = args.first() else {
                return Err(Diagnostic {
                    message: "supercollider: Pn requires a pattern argument".to_owned(),
                    offset: Some(span.start),
                });
            };
            compile_pattern_expr(&inner.value, shift_middle_c)
        }
        _ => Err(Diagnostic {
            message: format!("supercollider: unsupported pattern class `{name}`"),
            offset: Some(span.start),
        }),
    }
}

fn extract_controls(params: &[Param]) -> Vec<(String, f64)> {
    params
        .iter()
        .map(|p| {
            let default =
                p.default
                    .as_ref()
                    .and_then(eval_const_number)
                    .unwrap_or(match p.name.as_str() {
                        "freq" => 440.0,
                        "amp" => 0.25,
                        "gate" => 1.0,
                        "rq" => 0.3,
                        "cutoff" => 1200.0,
                        _ => 0.0,
                    });
            (p.name.clone(), default)
        })
        .collect()
}

/// Compile a `{ |...| ... }` UGen block into a native [`SynthGraph`].
fn compile_ugen_block(
    params: &[Param],
    body: &[Stmt],
    span: Span,
) -> Result<SynthGraph, Diagnostic> {
    let mut ctx = GraphBuilder::new(params)?;
    let mut last_sig: Option<Signal> = None;

    for stmt in body {
        match stmt {
            Stmt::VarDecl { bindings, .. } => {
                for (name, init) in bindings {
                    let sig = match init {
                        Some(expr) => ctx.eval_expr(expr)?,
                        None => Signal::Mono(ctx.push_const(0.0, span)?),
                    };
                    ctx.locals.insert(name.clone(), sig);
                }
            }
            Stmt::Expr(expr) => {
                last_sig = Some(ctx.eval_expr(expr)?);
            }
        }
    }

    if ctx.graph.outputs.is_empty() {
        if let Some(sig) = last_sig {
            match sig {
                Signal::Mono(id) => ctx.graph.outputs.push(id),
                Signal::Multi(ids) => ctx.graph.outputs.extend(ids.into_iter().take(2)),
            }
        } else {
            let zero = ctx.push_const(0.0, span)?;
            ctx.graph.outputs.push(zero);
        }
    }

    Ok(ctx.graph)
}

#[derive(Clone, Debug)]
enum Signal {
    Mono(usize),
    Multi(Vec<usize>),
}

impl Signal {
    fn channels(&self) -> Vec<usize> {
        match self {
            Signal::Mono(id) => vec![*id],
            Signal::Multi(ids) => ids.clone(),
        }
    }

    fn first(&self) -> usize {
        match self {
            Signal::Mono(id) => *id,
            Signal::Multi(ids) => ids.first().copied().unwrap_or(0),
        }
    }
}

struct GraphBuilder {
    graph: SynthGraph,
    locals: HashMap<String, Signal>,
}

impl GraphBuilder {
    fn new(params: &[Param]) -> Result<Self, Diagnostic> {
        let mut builder = Self {
            graph: SynthGraph::new(),
            locals: HashMap::new(),
        };
        for p in params {
            let default =
                p.default
                    .as_ref()
                    .and_then(eval_const_number)
                    .unwrap_or(match p.name.as_str() {
                        "freq" => 440.0,
                        "amp" => 0.25,
                        "gate" => 1.0,
                        _ => 0.0,
                    });
            let op = match p.name.as_str() {
                "freq" => UgenOp::Freq,
                "gate" => UgenOp::Gate,
                _ => UgenOp::Param {
                    name: p.name.clone(),
                    default,
                },
            };
            let id = builder.push(Rate::Control, op, p.span)?;
            builder.locals.insert(p.name.clone(), Signal::Mono(id));
        }
        Ok(builder)
    }

    fn push(&mut self, rate: Rate, op: UgenOp, span: Span) -> Result<usize, Diagnostic> {
        self.graph.push(rate, op).map_err(|message| Diagnostic {
            message,
            offset: Some(span.start),
        })
    }

    fn push_const(&mut self, value: f64, span: Span) -> Result<usize, Diagnostic> {
        self.push(Rate::Scalar, UgenOp::Const(value), span)
    }

    fn eval_expr(&mut self, expr: &Expr) -> Result<Signal, Diagnostic> {
        match &expr.kind {
            ExprKind::Number(n) => Ok(Signal::Mono(self.push_const(*n, expr.span)?)),
            ExprKind::Bool(b) => Ok(Signal::Mono(
                self.push_const(if *b { 1.0 } else { 0.0 }, expr.span)?,
            )),
            ExprKind::Ident(name) => {
                if let Some(sig) = self.locals.get(name) {
                    return Ok(sig.clone());
                }
                match name.as_str() {
                    "freq" => Ok(Signal::Mono(self.push(
                        Rate::Control,
                        UgenOp::Freq,
                        expr.span,
                    )?)),
                    "gate" => Ok(Signal::Mono(self.push(
                        Rate::Control,
                        UgenOp::Gate,
                        expr.span,
                    )?)),
                    _ => Err(Diagnostic {
                        message: format!(
                            "supercollider: unknown identifier `{name}` in UGen graph"
                        ),
                        offset: Some(expr.span.start),
                    }),
                }
            }
            ExprKind::Array(items) => {
                let mut chs = Vec::new();
                for item in items {
                    chs.extend(self.eval_expr(item)?.channels());
                }
                if chs.len() == 1 {
                    Ok(Signal::Mono(chs[0]))
                } else {
                    Ok(Signal::Multi(chs))
                }
            }
            ExprKind::Group(stmts) => {
                let mut last = Signal::Mono(self.push_const(0.0, expr.span)?);
                for stmt in stmts {
                    match stmt {
                        Stmt::VarDecl { bindings, .. } => {
                            for (name, init) in bindings {
                                let sig = match init {
                                    Some(e) => self.eval_expr(e)?,
                                    None => Signal::Mono(self.push_const(0.0, expr.span)?),
                                };
                                self.locals.insert(name.clone(), sig);
                            }
                        }
                        Stmt::Expr(e) => last = self.eval_expr(e)?,
                    }
                }
                Ok(last)
            }
            ExprKind::Assign { target, value } => {
                let sig = self.eval_expr(value)?;
                if let AssignTarget::Ident(name) = target {
                    self.locals.insert(name.clone(), sig.clone());
                }
                Ok(sig)
            }
            ExprKind::Unary {
                op: UnaryOp::Neg,
                expr: inner,
            } => {
                let sig = self.eval_expr(inner)?;
                self.map_unary(&sig, expr.span, UgenOp::Neg)
            }
            ExprKind::Binary { op, left, right } => {
                if *op == BinOp::Dup {
                    let sig = self.eval_expr(left)?;
                    let count = eval_const_number(right).unwrap_or(2.0).clamp(1.0, 8.0) as usize;
                    let base = sig.first();
                    return Ok(Signal::Multi(vec![base; count]));
                }
                let l = self.eval_expr(left)?;
                let r = self.eval_expr(right)?;
                self.map_binary(&l, &r, expr.span, |a, b| match op {
                    BinOp::Add => UgenOp::Add(a, b),
                    BinOp::Sub => UgenOp::Sub(a, b),
                    BinOp::Mul => UgenOp::Mul(a, b),
                    BinOp::Div => UgenOp::Div(a, b),
                    BinOp::Pow => UgenOp::Pow(a, b),
                    _ => UgenOp::Add(a, b),
                })
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => self.eval_method_call(receiver, method, args, expr.span),
            _ => Err(Diagnostic {
                message: "supercollider: unsupported expression inside UGen graph".to_owned(),
                offset: Some(expr.span.start),
            }),
        }
    }

    fn eval_method_call(
        &mut self,
        receiver: &Expr,
        method: &str,
        args: &[Arg],
        span: Span,
    ) -> Result<Signal, Diagnostic> {
        // Class UGen constructors: `SinOsc.ar(...)`, `RLPF.ar(...)`, `Out.ar(...)`, `EnvGen.kr(...)`
        if let Some(class_name) = ident_name(receiver)
            && class_name
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase())
        {
            let rate = match method {
                "ar" => Rate::Audio,
                "kr" => Rate::Control,
                "ir" | "new" => Rate::Scalar,
                _ => {
                    return Err(Diagnostic {
                        message: format!(
                            "supercollider: unsupported rate/method `.{method}` on `{class_name}`"
                        ),
                        offset: Some(span.start),
                    });
                }
            };
            return self.eval_ugen_ctor(class_name, rate, args, span);
        }

        // Instance methods on signals: `.midicps`, `.dbamp`, `.tanh`, `.dup`, `.range`, etc.
        let recv = self.eval_expr(receiver)?;
        match method {
            "midicps" => self.map_unary(&recv, span, UgenOp::MidiCps),
            "dbamp" => self.map_unary(&recv, span, UgenOp::DbAmp),
            "tanh" | "distort" | "softclip" => self.map_unary(&recv, span, UgenOp::Distort),
            "dup" => {
                let count = args
                    .first()
                    .and_then(|a| eval_const_number(&a.value))
                    .unwrap_or(2.0)
                    .clamp(1.0, 8.0) as usize;
                let base = recv.first();
                Ok(Signal::Multi(vec![base; count]))
            }
            "fold2" => {
                let lim = self.arg_or_const(args, 0, "amount", 1.0, span)?;
                self.map_binary(&recv, &lim, span, UgenOp::Fold)
            }
            "clip2" => {
                let lim = self.arg_or_const(args, 0, "amount", 1.0, span)?;
                self.map_binary(&recv, &lim, span, UgenOp::Clip)
            }
            "range" | "exprange" => {
                let lo = self.arg_or_const(args, 0, "lo", 0.0, span)?;
                let hi = self.arg_or_const(args, 1, "hi", 1.0, span)?;
                let exp = method == "exprange";
                let lo_id = lo.first();
                let hi_id = hi.first();
                self.map_unary(&recv, span, |input| UgenOp::Range {
                    input,
                    lo: lo_id,
                    hi: hi_id,
                    exp,
                })
            }
            "lag" => {
                let time = self.arg_or_const(args, 0, "lagTime", 0.1, span)?;
                let t = time.first();
                self.map_unary(&recv, span, |input| UgenOp::Lag { input, time: t })
            }
            _ => Err(Diagnostic {
                message: format!("supercollider: unsupported signal method `.{method}`"),
                offset: Some(span.start),
            }),
        }
    }

    fn eval_ugen_ctor(
        &mut self,
        class: &str,
        rate: Rate,
        args: &[Arg],
        span: Span,
    ) -> Result<Signal, Diagnostic> {
        match class {
            "Out" => {
                let sig = self.arg_or_const(args, 1, "channelsArray", 0.0, span)?;
                self.graph.outputs.clear();
                self.graph
                    .outputs
                    .extend(sig.channels().into_iter().take(2));
                Ok(sig)
            }
            "Pan2" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let pos = self.arg_or_const(args, 1, "pos", 0.0, span)?;
                let level = self.arg_or_const(args, 2, "level", 1.0, span)?;
                let half = self.push_const(0.5, span)?;
                let one = self.push_const(1.0, span)?;
                // Equal-power-like linear stereo split in [-1, 1].
                let p = pos.first();
                let right_gain = self.push(Rate::Control, UgenOp::Add(p, one), span)?;
                let right_gain = self.push(Rate::Control, UgenOp::Mul(right_gain, half), span)?;
                let left_gain = self.push(Rate::Control, UgenOp::Sub(one, right_gain), span)?;
                let inp = input.first();
                let lvl = level.first();
                let left = self.push(Rate::Audio, UgenOp::Mul(inp, left_gain), span)?;
                let left = self.push(Rate::Audio, UgenOp::Mul(left, lvl), span)?;
                let right = self.push(Rate::Audio, UgenOp::Mul(inp, right_gain), span)?;
                let right = self.push(Rate::Audio, UgenOp::Mul(right, lvl), span)?;
                Ok(Signal::Multi(vec![left, right]))
            }
            "Mix" => {
                let input = self.arg_or_const(args, 0, "array", 0.0, span)?;
                let chs = input.channels();
                let Some(&first) = chs.first() else {
                    return Ok(Signal::Mono(self.push_const(0.0, span)?));
                };
                let mut acc = first;
                for &ch in &chs[1..] {
                    acc = self.push(rate, UgenOp::Add(acc, ch), span)?;
                }
                Ok(Signal::Mono(acc))
            }
            "Splay" => {
                let input = self.arg_or_const(args, 0, "inArray", 0.0, span)?;
                let chs = input.channels();
                if chs.len() <= 1 {
                    let s = chs.first().copied().unwrap_or(0);
                    return Ok(Signal::Multi(vec![s, s]));
                }
                let mut left = chs[0];
                let mut right = chs[chs.len() - 1];
                for (idx, &ch) in chs.iter().enumerate().skip(1) {
                    if idx % 2 == 0 {
                        left = self.push(rate, UgenOp::Add(left, ch), span)?;
                    } else if idx + 1 < chs.len() {
                        right = self.push(rate, UgenOp::Add(right, ch), span)?;
                    }
                }
                let scale = self.push_const(1.0 / (chs.len() as f64).sqrt(), span)?;
                let left = self.push(rate, UgenOp::Mul(left, scale), span)?;
                let right = self.push(rate, UgenOp::Mul(right, scale), span)?;
                Ok(Signal::Multi(vec![left, right]))
            }
            "SinOsc" => {
                let freq = self.arg_or_const(args, 0, "freq", 440.0, span)?;
                let phase = self.arg_or_const(args, 1, "phase", 0.0, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let sig = self.map_binary(&freq, &phase, span, |f, p| UgenOp::SinOsc {
                    freq: f,
                    phase: p,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Saw" | "LFSaw" => {
                let freq = self.arg_or_const(args, 0, "freq", 440.0, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                let sig = self.map_unary(&freq, span, |f| UgenOp::Saw { freq: f })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Pulse" | "LFPulse" => {
                let freq = self.arg_or_const(args, 0, "freq", 440.0, span)?;
                let width = self.arg_or_const(args, 1, "width", 0.5, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let sig = self.map_binary(&freq, &width, span, |f, w| UgenOp::Pulse {
                    freq: f,
                    width: w,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "LFTri" => {
                let freq = self.arg_or_const(args, 0, "freq", 440.0, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let sig = self.map_unary(&freq, span, |f| UgenOp::LfTri { freq: f })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "WhiteNoise" => {
                let mul = self.arg_or_const(args, 0, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 1, "add", 0.0, span)?;
                let id = self.push(rate, UgenOp::WhiteNoise, span)?;
                self.apply_mul_add(Signal::Mono(id), mul, add, span)
            }
            "PinkNoise" => {
                let mul = self.arg_or_const(args, 0, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 1, "add", 0.0, span)?;
                let id = self.push(rate, UgenOp::PinkNoise, span)?;
                self.apply_mul_add(Signal::Mono(id), mul, add, span)
            }
            "BrownNoise" => {
                let mul = self.arg_or_const(args, 0, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 1, "add", 0.0, span)?;
                let id = self.push(rate, UgenOp::BrownNoise, span)?;
                self.apply_mul_add(Signal::Mono(id), mul, add, span)
            }
            "Dust" => {
                let density = self.arg_or_const(args, 0, "density", 1.0, span)?;
                self.map_unary(&density, span, |d| UgenOp::Dust { density: d })
            }
            "Impulse" => {
                let freq = self.arg_or_const(args, 0, "freq", 1.0, span)?;
                self.map_unary(&freq, span, |f| UgenOp::Impulse { freq: f })
            }
            "LFNoise0" | "LFNoise1" | "LFNoise2" => {
                let freq = self.arg_or_const(args, 0, "freq", 5.0, span)?;
                self.map_unary(&freq, span, |f| UgenOp::LfNoise { freq: f })
            }
            "LPF" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 1000.0, span)?;
                self.map_binary(&input, &freq, span, |i, f| UgenOp::Lpf {
                    input: i,
                    freq: f,
                })
            }
            "HPF" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 440.0, span)?;
                self.map_binary(&input, &freq, span, |i, f| UgenOp::Hpf {
                    input: i,
                    freq: f,
                })
            }
            "RLPF" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 1000.0, span)?;
                let rq = self.arg_or_const(args, 2, "rq", 0.5, span)?;
                let rq_id = rq.first();
                self.map_binary(&input, &freq, span, |i, f| UgenOp::Rlpf {
                    input: i,
                    freq: f,
                    rq: rq_id,
                })
            }
            "RHPF" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 440.0, span)?;
                let rq = self.arg_or_const(args, 2, "rq", 0.5, span)?;
                let rq_id = rq.first();
                self.map_binary(&input, &freq, span, |i, f| UgenOp::Rhpf {
                    input: i,
                    freq: f,
                    rq: rq_id,
                })
            }
            "BPF" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 1000.0, span)?;
                let rq = self.arg_or_const(args, 2, "rq", 0.5, span)?;
                let rq_id = rq.first();
                self.map_binary(&input, &freq, span, |i, f| UgenOp::Bpf {
                    input: i,
                    freq: f,
                    rq: rq_id,
                })
            }
            "DelayN" | "DelayL" | "DelayC" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let delay_time = self.arg_or_const(args, 2, "delaytime", 0.2, span)?;
                self.map_binary(&input, &delay_time, span, |i, t| UgenOp::Delay {
                    input: i,
                    time: t,
                })
            }
            "Lag" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let time = self.arg_or_const(args, 1, "lagTime", 0.1, span)?;
                self.map_binary(&input, &time, span, |i, t| UgenOp::Lag {
                    input: i,
                    time: t,
                })
            }
            "EnvGen" => {
                let shape = args
                    .first()
                    .map(|a| parse_env_shape(&a.value))
                    .transpose()?
                    .unwrap_or(EnvShape::Perc {
                        attack: 0.01,
                        release: 0.5,
                    });
                let gate = find_arg(args, 1, "gate")
                    .map(|e| self.eval_expr(e).map(|s| s.first()))
                    .transpose()?;
                let id = self.push(rate, UgenOp::EnvGen { shape, gate }, span)?;
                Ok(Signal::Mono(id))
            }
            _ => Err(Diagnostic {
                message: format!("supercollider: unsupported UGen `{class}`"),
                offset: Some(span.start),
            }),
        }
    }

    fn apply_mul_add(
        &mut self,
        sig: Signal,
        mul: Signal,
        add: Signal,
        span: Span,
    ) -> Result<Signal, Diagnostic> {
        let mut out = sig;
        if !self.is_const_value(&mul, 1.0) {
            out = self.map_binary(&out, &mul, span, UgenOp::Mul)?;
        }
        if !self.is_const_value(&add, 0.0) {
            out = self.map_binary(&out, &add, span, UgenOp::Add)?;
        }
        Ok(out)
    }

    fn is_const_value(&self, sig: &Signal, expected: f64) -> bool {
        let Signal::Mono(id) = sig else {
            return false;
        };
        matches!(
            self.graph.nodes.get(*id).map(|n| &n.op),
            Some(UgenOp::Const(v)) if (*v - expected).abs() < 1e-12
        )
    }

    fn arg_or_const(
        &mut self,
        args: &[Arg],
        pos: usize,
        name: &str,
        default: f64,
        span: Span,
    ) -> Result<Signal, Diagnostic> {
        if let Some(expr) = find_arg(args, pos, name) {
            self.eval_expr(expr)
        } else {
            Ok(Signal::Mono(self.push_const(default, span)?))
        }
    }

    fn map_unary(
        &mut self,
        sig: &Signal,
        span: Span,
        mut build: impl FnMut(usize) -> UgenOp,
    ) -> Result<Signal, Diagnostic> {
        match sig {
            Signal::Mono(id) => Ok(Signal::Mono(self.push(Rate::Audio, build(*id), span)?)),
            Signal::Multi(ids) => {
                let mut out = Vec::with_capacity(ids.len());
                for &id in ids {
                    out.push(self.push(Rate::Audio, build(id), span)?);
                }
                Ok(Signal::Multi(out))
            }
        }
    }

    fn map_binary(
        &mut self,
        left: &Signal,
        right: &Signal,
        span: Span,
        mut build: impl FnMut(usize, usize) -> UgenOp,
    ) -> Result<Signal, Diagnostic> {
        let l = left.channels();
        let r = right.channels();
        let n = l.len().max(r.len());
        if n == 1 {
            return Ok(Signal::Mono(self.push(
                Rate::Audio,
                build(l[0], r[0]),
                span,
            )?));
        }
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let a = l[i % l.len()];
            let b = r[i % r.len()];
            out.push(self.push(Rate::Audio, build(a, b), span)?);
        }
        Ok(Signal::Multi(out))
    }
}

fn find_arg<'a>(args: &'a [Arg], pos: usize, name: &str) -> Option<&'a Expr> {
    if let Some(named) = args.iter().find(|a| a.name.as_deref() == Some(name)) {
        return Some(&named.value);
    }
    args.get(pos).filter(|a| a.name.is_none()).map(|a| &a.value)
}

fn parse_env_shape(expr: &Expr) -> Result<EnvShape, Diagnostic> {
    let ExprKind::MethodCall {
        receiver,
        method,
        args,
    } = &expr.kind
    else {
        return Ok(EnvShape::Perc {
            attack: 0.01,
            release: 0.5,
        });
    };
    if !is_ident(receiver, "Env") {
        return Err(Diagnostic {
            message: "supercollider: EnvGen expects an Env.* specification".to_owned(),
            offset: Some(expr.span.start),
        });
    }
    let num = |pos: usize, name: &str, default: f64| {
        find_arg(args, pos, name)
            .and_then(eval_const_number)
            .unwrap_or(default)
    };
    match method.as_str() {
        "perc" => Ok(EnvShape::Perc {
            attack: num(0, "attackTime", 0.01),
            release: num(1, "releaseTime", 1.0),
        }),
        "adsr" => Ok(EnvShape::Adsr {
            attack: num(0, "attackTime", 0.01),
            decay: num(1, "decayTime", 0.3),
            sustain: num(2, "sustainLevel", 0.5),
            release: num(3, "releaseTime", 1.0),
        }),
        "asr" => Ok(EnvShape::Asr {
            attack: num(0, "attackTime", 0.01),
            sustain: num(1, "sustainLevel", 1.0),
            release: num(2, "releaseTime", 1.0),
        }),
        "linen" => Ok(EnvShape::Linen {
            attack: num(0, "attackTime", 0.01),
            sustain: num(1, "sustainTime", 1.0),
            release: num(2, "releaseTime", 1.0),
        }),
        "triangle" | "sine" => {
            let dur = num(0, "dur", 1.0);
            Ok(EnvShape::Perc {
                attack: dur * 0.5,
                release: dur * 0.5,
            })
        }
        _ => Err(Diagnostic {
            message: format!("supercollider: unsupported Env constructor `.{method}`"),
            offset: Some(expr.span.start),
        }),
    }
}

fn eval_const_number(expr: &Expr) -> Option<f64> {
    match &expr.kind {
        ExprKind::Number(n) => Some(*n),
        ExprKind::Unary {
            op: UnaryOp::Neg,
            expr,
        } => eval_const_number(expr).map(|v| -v),
        ExprKind::Binary { op, left, right } => {
            let a = eval_const_number(left)?;
            let b = eval_const_number(right)?;
            Some(match op {
                BinOp::Add => a + b,
                BinOp::Sub => a - b,
                BinOp::Mul => a * b,
                BinOp::Div if b != 0.0 => a / b,
                BinOp::Pow => a.powf(b),
                _ => return None,
            })
        }
        _ => None,
    }
}

fn ident_name(expr: &Expr) -> Option<&str> {
    match &expr.kind {
        ExprKind::Ident(name) => Some(name.as_str()),
        _ => None,
    }
}

fn is_ident(expr: &Expr, expected: &str) -> bool {
    ident_name(expr) == Some(expected)
}

fn escape_js_str(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_synthdef_and_pbind_to_playable_js() {
        let src = r#"
            SynthDef(\acid, { |freq = 220, amp = 0.25, cutoff = 1200, rq = 0.25|
                var sig = RLPF.ar(Saw.ar(freq), cutoff, rq);
                var env = EnvGen.kr(Env.perc(0.01, 0.35), doneAction: 2);
                Out.ar(0, Pan2.ar(sig * env * amp, 0));
            }).add;

            Pbind(
                \instrument, \acid,
                \midinote, Pseq([48, 55, 60, 58], inf),
                \dur, 0.25,
                \amp, 0.3
            ).play;
        "#;
        let compiled = compile(src).expect("compile");
        assert_eq!(compiled.synth_defs.len(), 1);
        assert_eq!(compiled.synth_defs[0].name, "acid");
        assert!(compiled.score_js.contains("worklet("));
        assert!(compiled.score_js.contains("saw(n(sFreq))"));
        assert!(
            compiled
                .score_js
                .contains("fastcat(pure(48), pure(55), pure(60), pure(58))")
        );
    }

    #[test]
    fn compiles_direct_block_and_multichannel_expansion() {
        let src = "{ SinOsc.ar([220, 221]) * 0.2 }.play";
        let compiled = compile(src).expect("compile");
        assert!(compiled.score_js.contains("sine(n(220.0))"));
        assert!(compiled.score_js.contains("sine(n(221.0))"));
    }
}
