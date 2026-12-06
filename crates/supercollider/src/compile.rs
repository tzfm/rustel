//! Compiler from SuperCollider AST to `SynthDef` UGen graphs and native
//! `rustel_core::Pattern` values (zero JavaScript, zero QuickJS).
//!
//! ```text
//!  .scd source ──▶ Lexer ──▶ Parser (AST) ──▶ compile::compile()
//!                                                ├──▶ SynthDef UGen graphs ──▶ KabelSalat DSP
//!                                                └──▶ Pbind / .play lanes  ──▶ rustel_core::Pattern
//! ```
//!
//! Compile-time evaluation is strictly bounded by `MAX_PLAYABLE_DEPTH`,
//! `MAX_CLOSURE_CALL_DEPTH`, and `MAX_EVAL_VALUES` so hostile or cyclic scripts
//! fail cleanly without runaway memory or recursion.

use std::collections::HashMap;
use std::sync::Arc;

use rustel_core::{OrderedMap, Pattern, Value};
use rustel_fraction::Fraction;

use crate::ast::{Arg, AssignTarget, BinOp, Expr, ExprKind, Param, Program, Stmt, UnaryOp};
use crate::lexer::{Diagnostic, Span};
use crate::ugen::{EnvShape, Rate, SynthDef, SynthGraph, UgenOp};

/// `base` to the power `exponent`, the same on every platform. The C
/// library `pow` of Windows rounds some results one bit away from Linux and
/// macOS, and an event value must not depend on the platform.
fn pow(base: f64, exponent: f64) -> f64 {
    libm::pow(base, exponent)
}

/// Cap on duplicated UGen block voices when lowering to KabelSalat's 256-node pool.
const MAX_KABEL_DUP_VOICES: usize = 4;
/// Cap on recursive `<>` function compositions so KabelSalat stays well under 256 nodes.
const MAX_KABEL_COMPOSE_DEPTH: usize = 3;
/// Cap on recursive playable-expression resolution (`a = a; a.play`, `Pdef` chains).
const MAX_PLAYABLE_DEPTH: usize = 32;
/// Cap on recursive closure calls inside a UGen graph.
const MAX_CLOSURE_CALL_DEPTH: usize = 32;
/// Cap on cumulative array/list elements built during compile-time evaluation.
const MAX_EVAL_VALUES: usize = 4096;

#[derive(Clone)]
pub struct CompiledProgram {
    pub synth_defs: Vec<SynthDef>,
    /// Native Rustel `Pattern` that plays this SuperCollider program directly.
    pub pattern: Pattern,
    /// Whether the program scheduled at least one playable lane.
    pub has_pattern: bool,
    /// Optional score tempo in cycles per second.
    pub cps: Option<f64>,
    /// Source byte ranges of playable items for Studio highlight feedback.
    pub source_spans: Vec<(usize, usize)>,
}

impl std::fmt::Debug for CompiledProgram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledProgram")
            .field("synth_defs", &self.synth_defs.len())
            .field("cps", &self.cps)
            .field("source_spans", &self.source_spans)
            .finish()
    }
}

/// Deterministic PRNG so compile-time `Rand`/`ExpRand`/`.coin`/`.choose` stay
/// reproducible for corpus audio parity tests.
#[derive(Clone, Debug)]
struct DetRng(u64);

impl DetRng {
    fn new() -> Self {
        Self(0x5C01_2345_6789_ABCD)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }

    fn exprange(&mut self, lo: f64, hi: f64) -> f64 {
        if lo > 0.0 && hi > 0.0 {
            lo * pow(hi / lo, self.unit())
        } else {
            self.range(lo, hi)
        }
    }
}

/// Parse and compile a SuperCollider program into `SynthDef`s and a native `Pattern`.
pub fn compile(source: &str) -> Result<CompiledProgram, Diagnostic> {
    let program = crate::parser::parse(source)?;
    compile_program(&program)
}

pub fn compile_program(program: &Program) -> Result<CompiledProgram, Diagnostic> {
    let mut compiler = ProgramCompiler::new();
    for stmt in &program.statements {
        compiler.eval_top_stmt(stmt)?;
    }

    let has_pattern = !compiler.lanes.is_empty();
    let pattern = match compiler.lanes.len() {
        0 => rustel_core::silence(),
        1 => compiler.lanes.remove(0),
        _ => rustel_core::stack(compiler.lanes),
    };

    Ok(CompiledProgram {
        synth_defs: compiler.synth_def_list,
        pattern,
        has_pattern,
        cps: None,
        source_spans: compiler.source_spans,
    })
}

/// Compile-time value used for top-level variables, closures, and `sclang` control flow.
#[derive(Clone, Debug)]
enum TopVal {
    Num(f64),
    Bool(bool),
    Sym,
    Array(Vec<TopVal>),
    Closure {
        params: Arc<[Param]>,
        body: Arc<[Stmt]>,
        env: Arc<HashMap<String, TopVal>>,
    },
    Composed(Box<TopVal>, Box<TopVal>),
    Expr(Expr),
}

fn top_val_weight(val: &TopVal) -> usize {
    match val {
        TopVal::Array(items) => items
            .iter()
            .fold(1usize, |acc, item| acc.saturating_add(top_val_weight(item))),
        TopVal::Composed(a, b) => 1usize
            .saturating_add(top_val_weight(a))
            .saturating_add(top_val_weight(b)),
        _ => 1,
    }
}

struct ProgramCompiler {
    synth_defs: HashMap<String, SynthDef>,
    synth_def_list: Vec<SynthDef>,
    vars: HashMap<String, TopVal>,
    env_vars: HashMap<String, TopVal>,
    lanes: Vec<Pattern>,
    source_spans: Vec<(usize, usize)>,
    rng: DetRng,
}

impl ProgramCompiler {
    fn new() -> Self {
        Self {
            synth_defs: HashMap::new(),
            synth_def_list: Vec::new(),
            vars: HashMap::new(),
            env_vars: HashMap::new(),
            lanes: Vec::new(),
            source_spans: Vec::new(),
            rng: DetRng::new(),
        }
    }

    fn eval_top_stmt(&mut self, stmt: &Stmt) -> Result<(), Diagnostic> {
        match stmt {
            Stmt::VarDecl { bindings, .. } => {
                for (name, init) in bindings {
                    let val = match init {
                        Some(expr) => self.eval_top_value(expr)?,
                        None => TopVal::Num(0.0),
                    };
                    self.vars.insert(name.clone(), val);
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
                let val = self.eval_top_value(value)?;
                match target {
                    AssignTarget::Ident(name) => {
                        self.vars.insert(name.clone(), val);
                    }
                    AssignTarget::EnvVar(name) => {
                        self.env_vars.insert(name.clone(), val);
                    }
                }
                Ok(())
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => match method.as_str() {
                "add" | "store" | "load" => {
                    if let Some(def) = self.try_compile_synthdef(receiver)? {
                        self.synth_defs.insert(def.name.clone(), def.clone());
                        self.synth_def_list.push(def);
                        return Ok(());
                    }
                    Ok(())
                }
                "play" => {
                    let tempo_bps = args
                        .first()
                        .and_then(|a| extract_tempo_clock_bps(&a.value, &self.vars));
                    self.emit_playable(receiver, expr.span, tempo_bps)
                }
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

    fn eval_top_value(&mut self, expr: &Expr) -> Result<TopVal, Diagnostic> {
        match &expr.kind {
            ExprKind::Number(n) => Ok(TopVal::Num(*n)),
            ExprKind::Bool(b) => Ok(TopVal::Bool(*b)),
            ExprKind::Symbol(_) | ExprKind::String(_) => Ok(TopVal::Sym),
            ExprKind::Ident(name) => Ok(self
                .vars
                .get(name)
                .cloned()
                .unwrap_or_else(|| TopVal::Expr(expr.clone()))),
            ExprKind::EnvVar(name) => Ok(self
                .env_vars
                .get(name)
                .cloned()
                .unwrap_or_else(|| TopVal::Expr(expr.clone()))),
            ExprKind::Block { params, body } => Ok(TopVal::Closure {
                params: Arc::from(params.as_slice()),
                body: Arc::from(body.as_slice()),
                env: Arc::new(self.vars.clone()),
            }),
            ExprKind::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                let mut weight = 1usize;
                for item in items {
                    let val = self.eval_top_value(item)?;
                    weight = weight.saturating_add(top_val_weight(&val));
                    if weight > MAX_EVAL_VALUES {
                        return Err(Diagnostic {
                            message: "supercollider: expression value limit exceeded".to_owned(),
                            offset: Some(expr.span.start),
                        });
                    }
                    out.push(val);
                }
                Ok(TopVal::Array(out))
            }
            ExprKind::Group(stmts) if stmts.len() == 1 => match &stmts[0] {
                Stmt::Expr(inner) => self.eval_top_value(inner),
                _ => Ok(TopVal::Expr(expr.clone())),
            },
            ExprKind::Unary {
                op: UnaryOp::Neg,
                expr: inner,
            } => {
                if let TopVal::Num(n) = self.eval_top_value(inner)? {
                    Ok(TopVal::Num(-n))
                } else {
                    Ok(TopVal::Expr(expr.clone()))
                }
            }
            ExprKind::Binary { op, left, right } => {
                let l = self.eval_top_value(left)?;
                let r = self.eval_top_value(right)?;
                eval_top_binary(*op, l, r, expr)
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => {
                let recv = self.eval_top_value(receiver)?;
                eval_top_method(recv, method, args, expr, &mut self.rng)
            }
            _ => Ok(TopVal::Expr(expr.clone())),
        }
    }

    fn emit_playable(
        &mut self,
        receiver: &Expr,
        span: Span,
        tempo_bps: Option<f64>,
    ) -> Result<(), Diagnostic> {
        let mut lane = self.compile_playable_expr(receiver, 0)?;
        if let Some(bps) = tempo_bps
            && bps > 0.0
        {
            // Default Rustel cps = 0.5 (120 BPM = 2 beats/sec -> 4 beats/cycle).
            let scale = (bps / 2.0).clamp(0.1, 8.0);
            if (scale - 1.0).abs() > 1e-4 {
                lane = lane.fast(fraction_from_f64(scale));
            }
        }
        self.lanes.push(lane);
        self.source_spans.push((span.start, span.end));
        Ok(())
    }

    fn compile_playable_expr(
        &mut self,
        receiver: &Expr,
        depth: usize,
    ) -> Result<Pattern, Diagnostic> {
        if depth >= MAX_PLAYABLE_DEPTH {
            return Err(Diagnostic {
                message: "supercollider: playable expression nesting limit exceeded".to_owned(),
                offset: Some(receiver.span.start),
            });
        }
        match &receiver.kind {
            // `{ SinOsc.ar(220) * 0.2 }.play`
            ExprKind::Block { params, body } => {
                let graph =
                    compile_ugen_block(params, body, receiver.span, &self.vars, &mut self.rng)?;
                worklet_graph_pattern(&graph, receiver.span)
            }
            // `Ndef(\drone, { ... }).play`
            ExprKind::Call { callee, args } if is_ident(callee, "Ndef") => {
                if let Some(block) = args.get(1)
                    && let ExprKind::Block { params, body } = &block.value.kind
                {
                    let graph = compile_ugen_block(
                        params,
                        body,
                        block.value.span,
                        &self.vars,
                        &mut self.rng,
                    )?;
                    return worklet_graph_pattern(&graph, block.value.span);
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
                self.compile_playable_expr(&inner.value, depth + 1)
            }
            // `Ppar([Pbind(...), Pbind(...)]).play`
            ExprKind::Call { callee, args } if is_ident(callee, "Ppar") => {
                let Some(list_arg) = args.first() else {
                    return Err(Diagnostic {
                        message: "supercollider: Ppar expects an array of patterns".to_owned(),
                        offset: Some(receiver.span.start),
                    });
                };
                let ExprKind::Array(items) = &list_arg.value.kind else {
                    return self.compile_playable_expr(&list_arg.value, depth + 1);
                };
                let mut parts = Vec::with_capacity(items.len());
                for item in items {
                    parts.push(self.compile_playable_expr(item, depth + 1)?);
                }
                Ok(match parts.len() {
                    0 => rustel_core::silence(),
                    1 => parts.remove(0),
                    _ => rustel_core::stack(parts),
                })
            }
            // `Pbind(\instrument, \acid, ...).play` or `Pbind(*[ ... ]).play`
            ExprKind::Call { callee, args } if is_ident(callee, "Pbind") => {
                self.compile_pbind(args, receiver.span)
            }
            ExprKind::MethodCall {
                receiver: inner,
                method,
                args,
            } if is_ident(inner, "Pbind") && method == "new" => {
                self.compile_pbind(args, receiver.span)
            }
            // `~pat.play` or `pat.play`
            ExprKind::Ident(name) => match self.vars.get(name).cloned() {
                Some(TopVal::Expr(bound)) => self.compile_playable_expr(&bound, depth + 1),
                Some(TopVal::Closure { params, body, .. }) => {
                    let graph = compile_ugen_block(
                        &params,
                        &body,
                        receiver.span,
                        &self.vars,
                        &mut self.rng,
                    )?;
                    worklet_graph_pattern(&graph, receiver.span)
                }
                _ => Err(Diagnostic {
                    message: format!("supercollider: unknown identifier `{name}`"),
                    offset: Some(receiver.span.start),
                }),
            },
            ExprKind::EnvVar(name) => match self.env_vars.get(name).cloned() {
                Some(TopVal::Expr(bound)) => self.compile_playable_expr(&bound, depth + 1),
                Some(TopVal::Closure { params, body, .. }) => {
                    let graph = compile_ugen_block(
                        &params,
                        &body,
                        receiver.span,
                        &self.vars,
                        &mut self.rng,
                    )?;
                    worklet_graph_pattern(&graph, receiver.span)
                }
                _ => Err(Diagnostic {
                    message: format!("supercollider: unknown environment variable `~{name}`"),
                    offset: Some(receiver.span.start),
                }),
            },
            _ => Err(Diagnostic {
                message: "supercollider: .play expects a function block `{ ... }`, Pbind, Pdef, Ppar, or Ndef".to_owned(),
                offset: Some(receiver.span.start),
            }),
        }
    }

    fn try_compile_synthdef(&mut self, expr: &Expr) -> Result<Option<SynthDef>, Diagnostic> {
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
        let graph = compile_ugen_block(params, body, body_arg.span, &self.vars, &mut self.rng)?;
        Ok(Some(SynthDef {
            name,
            controls,
            graph,
        }))
    }

    fn compile_pbind(&mut self, raw_args: &[Arg], span: Span) -> Result<Pattern, Diagnostic> {
        // Expand splat `Pbind(*[instrument: \acid, ...])` into flat alternating key/value args.
        let mut flat: Vec<Expr> = Vec::new();
        for arg in raw_args {
            if let ExprKind::Unary {
                op: UnaryOp::Splat,
                expr: inner,
            } = &arg.value.kind
            {
                if let ExprKind::Array(items) = &inner.kind {
                    flat.extend(items.iter().cloned());
                } else {
                    return Err(Diagnostic {
                        message: "supercollider: Pbind splat `*` expects an array literal"
                            .to_owned(),
                        offset: Some(arg.span.start),
                    });
                }
            } else {
                flat.push(arg.value.clone());
            }
        }

        if !flat.len().is_multiple_of(2) {
            return Err(Diagnostic {
                message: "supercollider: Pbind expects alternating \\key, value pairs".to_owned(),
                offset: Some(span.start),
            });
        }

        let mut instrument = "default".to_owned();
        let mut midinote_expr: Option<Expr> = None;
        let mut note_expr: Option<Expr> = None;
        let mut freq_expr: Option<Expr> = None;
        let mut degree_expr: Option<Expr> = None;
        let mut amp_expr: Option<Expr> = None;
        let mut pan_expr: Option<Expr> = None;
        let mut dur_expr: Option<Expr> = None;
        let mut cutoff_expr: Option<Expr> = None;
        let mut rq_expr: Option<Expr> = None;
        let mut legato_expr: Option<Expr> = None;
        let mut synth_param_exprs: Vec<(String, Expr)> = Vec::new();

        for pair in flat.as_chunks::<2>().0 {
            let key = match &pair[0].kind {
                ExprKind::Symbol(s) | ExprKind::String(s) => s.as_str(),
                _ => {
                    return Err(Diagnostic {
                        message: "supercollider: Pbind keys must be \\symbols".to_owned(),
                        offset: Some(pair[0].span.start),
                    });
                }
            };
            let val = pair[1].clone();
            match key {
                "instrument" => {
                    if let ExprKind::Symbol(s) | ExprKind::String(s) = &val.kind {
                        instrument = s.clone();
                    }
                }
                "midinote" => midinote_expr = Some(val),
                "note" => note_expr = Some(val),
                "degree" => degree_expr = Some(val),
                "freq" => freq_expr = Some(val),
                "amp" => amp_expr = Some(val),
                "pan" => pan_expr = Some(val),
                "dur" => dur_expr = Some(val),
                "cutoff" | "lpf" => {
                    cutoff_expr = Some(val.clone());
                    synth_param_exprs.push((key.to_owned(), val));
                }
                "ffreq" => {
                    cutoff_expr = Some(val.clone());
                    synth_param_exprs.push(("ffreq".to_owned(), val));
                }
                "rq" => {
                    rq_expr = Some(val.clone());
                    synth_param_exprs.push(("rq".to_owned(), val));
                }
                "legato" | "sustain" => legato_expr = Some(val),
                other => {
                    synth_param_exprs.push((other.to_owned(), val));
                }
            }
        }

        // Check whether `\dur` is a variable-duration array (`Pseq(durations, inf)`).
        let dur_list = dur_expr
            .as_ref()
            .and_then(|e| self.eval_pattern_num_list(e));
        let single_dur = dur_expr
            .as_ref()
            .and_then(|e| self.eval_const_num(e))
            .filter(|&d| d > 0.0);

        let user_def = self.synth_defs.get(&instrument).cloned();

        // Build base event pattern (timed by `time_cat` for variable durations,
        // or driven directly by the pitch pattern so `Pseq` plays sequentially).
        let mut chain = if user_def.is_some()
            && let Some(durs) = &dur_list
            && durs.len() > 1
            && durs.iter().all(|d| d.is_finite() && *d > 0.0)
        {
            let entries: Vec<(Fraction, Pattern)> = durs
                .iter()
                .map(|d| (fraction_from_f64(*d), empty_object_pattern()))
                .collect();
            let mut c = rustel_core::combinators::time_cat(&entries);
            c = self.apply_pitch_controls(
                c,
                freq_expr.as_ref(),
                midinote_expr.as_ref(),
                note_expr.as_ref(),
                degree_expr.as_ref(),
            )?;
            let total_beats: f64 = durs.iter().sum();
            if total_beats > 0.0 {
                // 4 beats = 1 default cycle at 120 BPM (0.5 cps).
                let factor = (4.0 / total_beats).clamp(0.0625, 64.0);
                if (factor - 1.0).abs() > 1e-4 {
                    c = c.fast(fraction_from_f64(factor));
                }
            }
            c
        } else {
            let mut c = self.build_pitch_base(
                freq_expr.as_ref(),
                midinote_expr.as_ref(),
                note_expr.as_ref(),
                degree_expr.as_ref(),
            )?;
            if user_def.is_none() {
                let sound_name = if instrument == "default" {
                    "sawtooth"
                } else {
                    instrument.as_str()
                };
                c = set_const_control(c, "s", Value::Str(sound_name.into()));
                if instrument == "default" {
                    c = set_const_control(c, "lpf", Value::F64(2200.0));
                    c = set_const_control(c, "release", Value::F64(0.25));
                }
            }
            c
        };

        if let Some(a) = &amp_expr {
            let pat = self.compile_pattern_expr(a, false)?;
            chain = set_control(chain, "gain", pat);
        }
        if let Some(p) = &pan_expr {
            let pat = self.compile_pattern_expr(p, false)?.fmap(|v| match v {
                Value::F64(n) => Value::F64(n * 0.5 + 0.5),
                other => other.clone(),
            });
            chain = set_control(chain, "pan", pat);
        }
        if let Some(c) = &cutoff_expr {
            let pat = self.compile_pattern_expr(c, false)?;
            chain = set_control(chain, "lpf", pat);
        }
        if let Some(r) = &rq_expr {
            let pat = self.compile_pattern_expr(r, false)?.fmap(|v| match v {
                Value::F64(n) if n.abs() > 1e-6 => Value::F64(1.0 / n),
                _ => Value::F64(1.0),
            });
            chain = set_control(chain, "lpq", pat);
        }
        if let Some(l) = &legato_expr {
            let pat = self.compile_pattern_expr(l, false)?;
            chain = set_control(chain, "legato", pat);
        }

        // Fixed duration scaling (when not already timed by `time_cat`).
        if dur_list.as_ref().is_none_or(|d| d.len() <= 1)
            && let Some(dur) = single_dur
        {
            let steps_per_cycle = (4.0 / dur).clamp(0.0625, 64.0);
            let seq_len = [
                midinote_expr.as_ref(),
                note_expr.as_ref(),
                degree_expr.as_ref(),
                freq_expr.as_ref(),
            ]
            .into_iter()
            .flatten()
            .find_map(|e| self.pattern_list_len(e))
            .unwrap_or(1) as f64;
            let factor = (steps_per_cycle / seq_len).clamp(0.0625, 64.0);
            if (factor - 1.0).abs() > 1e-4 {
                chain = chain.fast(fraction_from_f64(factor));
            }
        }

        // For user-defined SynthDefs, validate compilation once and attach a pure-Rust
        // `fmap` that bakes each event's frequency and SynthDef parameter overrides into
        // a validated `rustel_kabel` `workletGraph` JSON string.
        if let Some(def) = user_def {
            let has_amp = amp_expr.is_some();
            let mut param_names = Vec::new();
            for (pname, pexpr) in &synth_param_exprs {
                if def.controls.iter().any(|(n, _)| n == pname)
                    && let Ok(pat) = self.compile_pattern_expr(pexpr, false)
                {
                    let key: Arc<str> = format!("_sc_{pname}").into();
                    chain = set_control_arc(chain, key, pat);
                    param_names.push(pname.clone());
                }
            }
            let init_overrides: Vec<(&str, f64)> = if has_amp {
                vec![("amp", 1.0)]
            } else {
                Vec::new()
            };
            def.graph
                .to_kabel_program_json(440.0, &init_overrides)
                .map_err(|message| Diagnostic {
                    message: format!("supercollider: {message}"),
                    offset: Some(span.start),
                })?;
            let graph = Arc::new(def.graph);
            let param_names = Arc::new(param_names);
            chain = chain.fmap(move |val| {
                let Value::Object(map) = val else {
                    return val.clone();
                };
                let freq = event_freq_hz(map);
                let mut overrides: Vec<(&str, f64)> = Vec::new();
                if has_amp {
                    overrides.push(("amp", 1.0));
                }
                for pname in param_names.iter() {
                    let key = format!("_sc_{pname}");
                    if let Some(Value::F64(n)) = map.get(key.as_str())
                        && n.is_finite()
                    {
                        overrides.push((pname.as_str(), *n));
                    }
                }
                let Ok(json) = graph.to_kabel_program_json(freq, &overrides) else {
                    return val.clone();
                };
                let mut next = map.clone();
                next.insert("workletGraph".to_owned(), Value::Str(json.into()));
                Value::Object(next)
            });
        }

        Ok(chain)
    }

    fn build_pitch_base(
        &mut self,
        freq_expr: Option<&Expr>,
        midinote_expr: Option<&Expr>,
        note_expr: Option<&Expr>,
        degree_expr: Option<&Expr>,
    ) -> Result<Pattern, Diagnostic> {
        let (key, pat) = if let Some(f) = freq_expr {
            ("freq", self.compile_pattern_expr(f, false)?)
        } else if let Some(m) = midinote_expr {
            ("note", self.compile_pattern_expr(m, false)?)
        } else if let Some(n) = note_expr {
            ("note", self.compile_pattern_expr(n, true)?)
        } else if let Some(d) = degree_expr {
            let p = self.compile_pattern_expr(d, false)?.fmap(|v| match v {
                Value::F64(deg) => Value::F64(major_scale_degree_to_midi(*deg)),
                other => other.clone(),
            });
            ("note", p)
        } else {
            ("note", rustel_core::pure(Value::F64(60.0)))
        };
        Ok(pat.fmap(move |v| {
            let mut map = OrderedMap::new();
            map.insert(key.to_owned(), v.clone());
            Value::Object(map)
        }))
    }

    fn apply_pitch_controls(
        &mut self,
        base: Pattern,
        freq_expr: Option<&Expr>,
        midinote_expr: Option<&Expr>,
        note_expr: Option<&Expr>,
        degree_expr: Option<&Expr>,
    ) -> Result<Pattern, Diagnostic> {
        if let Some(f) = freq_expr {
            let pat = self.compile_pattern_expr(f, false)?;
            Ok(set_control(base, "freq", pat))
        } else if let Some(m) = midinote_expr {
            let pat = self.compile_pattern_expr(m, false)?;
            Ok(set_control(base, "note", pat))
        } else if let Some(n) = note_expr {
            let pat = self.compile_pattern_expr(n, true)?;
            Ok(set_control(base, "note", pat))
        } else if let Some(d) = degree_expr {
            let pat = self.compile_pattern_expr(d, false)?.fmap(|v| match v {
                Value::F64(deg) => Value::F64(major_scale_degree_to_midi(*deg)),
                other => other.clone(),
            });
            Ok(set_control(base, "note", pat))
        } else {
            Ok(set_const_control(base, "note", Value::F64(60.0)))
        }
    }

    fn eval_const_num(&mut self, expr: &Expr) -> Option<f64> {
        match self.eval_top_value(expr).ok()? {
            TopVal::Num(n) if n.is_finite() => Some(n),
            _ => None,
        }
    }

    fn eval_pattern_num_list(&mut self, expr: &Expr) -> Option<Vec<f64>> {
        match &expr.kind {
            ExprKind::Call { callee, args } if is_ident(callee, "Pseq") => args
                .first()
                .and_then(|a| self.eval_pattern_num_list(&a.value)),
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if is_ident(receiver, "Pseq") && method == "new" => args
                .first()
                .and_then(|a| self.eval_pattern_num_list(&a.value)),
            _ => match self.eval_top_value(expr).ok()? {
                TopVal::Array(items) => {
                    let nums: Option<Vec<f64>> = items
                        .into_iter()
                        .map(|v| match v {
                            TopVal::Num(n) => Some(n),
                            _ => None,
                        })
                        .collect();
                    nums.filter(|v| !v.is_empty())
                }
                _ => None,
            },
        }
    }

    fn pattern_list_len(&mut self, expr: &Expr) -> Option<usize> {
        match &expr.kind {
            ExprKind::Array(items) if !items.is_empty() => Some(items.len()),
            ExprKind::Call { callee, args }
                if matches!(ident_name(callee), Some("Pseq" | "Prand" | "Pxrand")) =>
            {
                args.first().and_then(|a| self.pattern_list_len(&a.value))
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if matches!(ident_name(receiver), Some("Pseq" | "Prand" | "Pxrand"))
                && method == "new" =>
            {
                args.first().and_then(|a| self.pattern_list_len(&a.value))
            }
            ExprKind::Ident(name) => match self.vars.get(name) {
                Some(TopVal::Array(items)) if !items.is_empty() => Some(items.len()),
                _ => None,
            },
            _ => None,
        }
    }

    fn compile_pattern_expr(
        &mut self,
        expr: &Expr,
        shift_middle_c: bool,
    ) -> Result<Pattern, Diagnostic> {
        if let Some(n) = self.eval_const_num(expr) {
            let v = if shift_middle_c { n + 60.0 } else { n };
            return Ok(rustel_core::pure(Value::F64(v)));
        }

        match &expr.kind {
            ExprKind::Symbol(s) if s == "rest" => Ok(rustel_core::silence()),
            ExprKind::Array(items) => {
                let parts = items
                    .iter()
                    .map(|item| self.compile_pattern_expr(item, shift_middle_c))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rustel_core::fastcat(parts))
            }
            ExprKind::Ident(name) => {
                if let Some(TopVal::Array(items)) = self.vars.get(name).cloned() {
                    return Ok(compile_topval_array_pattern(&items, shift_middle_c));
                }
                Err(Diagnostic {
                    message: format!("supercollider: unknown pattern identifier `{name}`"),
                    offset: Some(expr.span.start),
                })
            }
            ExprKind::Call { callee, args } => {
                self.compile_pattern_ctor(callee, args, expr.span, shift_middle_c)
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => {
                if method == "new" {
                    return self.compile_pattern_ctor(receiver, args, expr.span, shift_middle_c);
                }
                // Pattern transforms like `Pseq(...).linexp(0, 1, 100, 4000)` or `.linlin(...)`.
                if matches!(method.as_str(), "linexp" | "linlin") {
                    let inner = self.compile_pattern_expr(receiver, shift_middle_c)?;
                    let srclo = args
                        .first()
                        .and_then(|a| self.eval_const_num(&a.value))
                        .unwrap_or(0.0);
                    let srchi = args
                        .get(1)
                        .and_then(|a| self.eval_const_num(&a.value))
                        .unwrap_or(1.0);
                    let dstlo = args
                        .get(2)
                        .and_then(|a| self.eval_const_num(&a.value))
                        .unwrap_or(0.0);
                    let dsthi = args
                        .get(3)
                        .and_then(|a| self.eval_const_num(&a.value))
                        .unwrap_or(1.0);
                    let span = (srchi - srclo).max(1e-9);
                    let is_exp = method == "linexp" && dstlo > 0.0 && dsthi > 0.0;
                    return Ok(inner.fmap(move |v| match v {
                        Value::F64(x) => {
                            let norm = ((x - srclo) / span).clamp(0.0, 1.0);
                            let out = if is_exp {
                                dstlo * pow(dsthi / dstlo, norm)
                            } else {
                                dstlo + norm * (dsthi - dstlo)
                            };
                            Value::F64(out)
                        }
                        other => other.clone(),
                    }));
                }
                // Try evaluating as a compile-time array (e.g. `(0..39).normalize`).
                if let Ok(TopVal::Array(items)) = self.eval_top_value(expr) {
                    return Ok(compile_topval_array_pattern(&items, shift_middle_c));
                }
                Err(Diagnostic {
                    message: format!("supercollider: unsupported pattern method `.{method}`"),
                    offset: Some(expr.span.start),
                })
            }
            ExprKind::Binary { op, left, right } => {
                if *op == BinOp::Compose {
                    // `Pfuncn(...) <> Pkey(\dur)` — keep the key/default pattern cleanly.
                    return Ok(rustel_core::pure(Value::F64(1.0)));
                }
                if *op == BinOp::Range
                    && let Ok(TopVal::Array(items)) = self.eval_top_value(expr)
                {
                    return Ok(compile_topval_array_pattern(&items, shift_middle_c));
                }
                let l = self.compile_pattern_expr(left, shift_middle_c)?;
                let r = self.compile_pattern_expr(right, false)?;
                let op = *op;
                if !matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div) {
                    return Err(Diagnostic {
                        message: "supercollider: unsupported operator in pattern expression"
                            .to_owned(),
                        offset: Some(expr.span.start),
                    });
                }
                Ok(l.app_left_with(r, move |lv, rv| {
                    let (Value::F64(a), Value::F64(b)) = (lv, rv) else {
                        return Value::F64(0.0);
                    };
                    let out = match op {
                        BinOp::Add => a + b,
                        BinOp::Sub => a - b,
                        BinOp::Mul => a * b,
                        BinOp::Div if b.abs() > 1e-12 => a / b,
                        _ => 0.0,
                    };
                    Value::F64(if out.is_finite() { out } else { 0.0 })
                }))
            }
            _ => Err(Diagnostic {
                message: "supercollider: unsupported expression inside Pbind".to_owned(),
                offset: Some(expr.span.start),
            }),
        }
    }

    fn compile_pattern_ctor(
        &mut self,
        callee: &Expr,
        args: &[Arg],
        span: Span,
        shift_middle_c: bool,
    ) -> Result<Pattern, Diagnostic> {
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
                if let Ok(TopVal::Array(items)) = self.eval_top_value(&list.value) {
                    return Ok(compile_topval_array_pattern(&items, shift_middle_c));
                }
                self.compile_pattern_expr(&list.value, shift_middle_c)
            }
            "Prand" | "Pxrand" => {
                let Some(list) = args.first() else {
                    return Err(Diagnostic {
                        message: format!("supercollider: {name} requires a list argument"),
                        offset: Some(span.start),
                    });
                };
                let ExprKind::Array(items) = &list.value.kind else {
                    return self.compile_pattern_expr(&list.value, shift_middle_c);
                };
                let pairs = items
                    .iter()
                    .map(|item| {
                        self.compile_pattern_expr(item, shift_middle_c)
                            .map(|p| (p, rustel_core::pure(Value::F64(1.0))))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rustel_core::wchoose(pairs, false))
            }
            "Pwhite" => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_const_num(&a.value))
                    .unwrap_or(0.0);
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_const_num(&a.value))
                    .unwrap_or(1.0);
                let lo = if shift_middle_c { lo + 60.0 } else { lo };
                let hi = if shift_middle_c { hi + 60.0 } else { hi };
                let base = rustel_core::signal::rand();
                Ok(rustel_core::combinators::range(&base, lo, hi))
            }
            "Pn" => {
                let Some(inner) = args.first() else {
                    return Err(Diagnostic {
                        message: "supercollider: Pn requires a pattern argument".to_owned(),
                        offset: Some(span.start),
                    });
                };
                self.compile_pattern_expr(&inner.value, shift_middle_c)
            }
            "Pkey" | "Pfuncn" | "Pfunc" => Ok(rustel_core::pure(Value::F64(1.0))),
            _ => Err(Diagnostic {
                message: format!("supercollider: unsupported pattern class `{name}`"),
                offset: Some(span.start),
            }),
        }
    }
}

fn compile_topval_array_pattern(items: &[TopVal], shift_c: bool) -> Pattern {
    let mut parts = Vec::with_capacity(items.len());
    for item in items {
        if let TopVal::Num(n) = item {
            let v = if shift_c { *n + 60.0 } else { *n };
            parts.push(rustel_core::pure(Value::F64(v)));
        }
    }
    if parts.is_empty() {
        rustel_core::silence()
    } else {
        rustel_core::fastcat(parts)
    }
}

fn empty_object_pattern() -> Pattern {
    rustel_core::pure(Value::Object(OrderedMap::new()))
}

fn set_const_control(base: Pattern, key: &'static str, value: Value) -> Pattern {
    base.fmap(move |cur| {
        let mut map = match cur {
            Value::Object(m) => m.clone(),
            _ => OrderedMap::new(),
        };
        map.insert(key.to_owned(), value.clone());
        Value::Object(map)
    })
}

fn set_control(base: Pattern, key: &'static str, values: Pattern) -> Pattern {
    set_control_arc(base, key.into(), values)
}

fn set_control_arc(base: Pattern, key: Arc<str>, values: Pattern) -> Pattern {
    base.outer_bind_controls(values, move |cur, val| {
        let mut map = match cur {
            Value::Object(m) => m.clone(),
            _ => OrderedMap::new(),
        };
        map.insert(key.to_string(), val.clone());
        Value::Object(map)
    })
}

fn worklet_graph_pattern(graph: &SynthGraph, span: Span) -> Result<Pattern, Diagnostic> {
    let json = graph
        .to_kabel_program_json(440.0, &[])
        .map_err(|message| Diagnostic {
            message: format!("supercollider: {message}"),
            offset: Some(span.start),
        })?;
    let mut map = OrderedMap::new();
    map.insert("workletGraph".to_owned(), Value::Str(json.into()));
    Ok(rustel_core::pure(Value::Object(map)))
}

fn event_freq_hz(map: &OrderedMap) -> f64 {
    if let Some(Value::F64(f)) = map.get("freq")
        && f.is_finite()
        && *f > 0.0
    {
        return *f;
    }
    if let Some(Value::F64(midi)) = map.get("note")
        && midi.is_finite()
    {
        return 440.0 * pow(2.0, (*midi - 69.0) / 12.0);
    }
    440.0
}

fn major_scale_degree_to_midi(deg: f64) -> f64 {
    const MAJOR: [i64; 7] = [0, 2, 4, 5, 7, 9, 11];
    if !deg.is_finite() {
        return 60.0;
    }
    let d = deg.round().clamp(-1000.0, 1000.0) as i64;
    let octave = d.div_euclid(7);
    let step = d.rem_euclid(7) as usize;
    (60 + octave * 12 + MAJOR[step]) as f64
}

fn fraction_from_f64(value: f64) -> Fraction {
    Fraction::from_f64(value).unwrap_or_else(|| Fraction::new(1, 1))
}

fn extract_tempo_clock_bps(expr: &Expr, vars: &HashMap<String, TopVal>) -> Option<f64> {
    let args = match &expr.kind {
        ExprKind::Call { callee, args } if is_ident(callee, "TempoClock") => args,
        ExprKind::MethodCall {
            receiver,
            method,
            args,
        } if is_ident(receiver, "TempoClock") && method == "new" => args,
        _ => return None,
    };
    let first = args.first()?;
    eval_static_num(&first.value, vars)
}

fn eval_top_binary(
    op: BinOp,
    left: TopVal,
    right: TopVal,
    orig: &Expr,
) -> Result<TopVal, Diagnostic> {
    match (op, left, right) {
        (BinOp::Compose, a, b) => Ok(TopVal::Composed(Box::new(a), Box::new(b))),
        (BinOp::Range, TopVal::Num(a), TopVal::Num(b)) if a.is_finite() && b.is_finite() => {
            let start = a.round() as i64;
            let end = b.round() as i64;
            let len = end.abs_diff(start).min(256) as usize + 1;
            let step = if end >= start { 1i64 } else { -1i64 };
            let mut out = Vec::with_capacity(len);
            for i in 0..len {
                out.push(TopVal::Num(start.saturating_add(step * i as i64) as f64));
            }
            Ok(TopVal::Array(out))
        }
        (BinOp::Add, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Num(a + b)),
        (BinOp::Sub, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Num(a - b)),
        (BinOp::Mul, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Num(a * b)),
        (BinOp::Div, TopVal::Num(a), TopVal::Num(b)) if b != 0.0 => Ok(TopVal::Num(a / b)),
        (BinOp::Pow, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Num(pow(a, b))),
        (BinOp::Lt, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Bool(a < b)),
        (BinOp::Le, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Bool(a <= b)),
        (BinOp::Gt, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Bool(a > b)),
        (BinOp::Ge, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Bool(a >= b)),
        (BinOp::Eq, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Bool((a - b).abs() < 1e-12)),
        (BinOp::Neq, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Bool((a - b).abs() >= 1e-12)),
        _ => Ok(TopVal::Expr(orig.clone())),
    }
}

fn eval_top_method(
    recv: TopVal,
    method: &str,
    args: &[Arg],
    orig: &Expr,
    rng: &mut DetRng,
) -> Result<TopVal, Diagnostic> {
    match (recv, method) {
        (TopVal::Num(n), "dbamp") => Ok(TopVal::Num(pow(10.0, n / 20.0))),
        (TopVal::Num(n), "midicps") => Ok(TopVal::Num(440.0 * pow(2.0, (n - 69.0) / 12.0))),
        (TopVal::Num(n), "midiratio") => Ok(TopVal::Num(pow(2.0, n / 12.0))),
        (TopVal::Num(p), "coin") => Ok(TopVal::Bool(rng.unit() < p)),
        (TopVal::Array(items), "size") => Ok(TopVal::Num(items.len() as f64)),
        (TopVal::Array(items), "sum") => {
            let total: f64 = items
                .iter()
                .filter_map(|v| match v {
                    TopVal::Num(n) => Some(*n),
                    _ => None,
                })
                .sum();
            Ok(TopVal::Num(total))
        }
        (TopVal::Array(items), "normalize") => {
            let nums: Vec<f64> = items
                .iter()
                .filter_map(|v| match v {
                    TopVal::Num(n) => Some(*n),
                    _ => None,
                })
                .collect();
            let lo = nums.iter().copied().fold(f64::INFINITY, f64::min);
            let hi = nums.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let span = (hi - lo).max(1e-9);
            let out = nums
                .into_iter()
                .map(|x| TopVal::Num((x - lo) / span))
                .collect();
            Ok(TopVal::Array(out))
        }
        (TopVal::Array(mut items), "reverse") => {
            items.reverse();
            Ok(TopVal::Array(items))
        }
        (TopVal::Array(items), "choose") if !items.is_empty() => {
            let idx = (rng.next_u64() as usize) % items.len();
            Ok(items[idx].clone())
        }
        _ => {
            let _ = args;
            Ok(TopVal::Expr(orig.clone()))
        }
    }
}

fn eval_static_num(expr: &Expr, vars: &HashMap<String, TopVal>) -> Option<f64> {
    match &expr.kind {
        ExprKind::Number(n) => Some(*n),
        ExprKind::Ident(name) => match vars.get(name) {
            Some(TopVal::Num(n)) => Some(*n),
            _ => None,
        },
        ExprKind::Group(stmts) if stmts.len() == 1 => match &stmts[0] {
            Stmt::Expr(inner) => eval_static_num(inner, vars),
            _ => None,
        },
        ExprKind::Unary {
            op: UnaryOp::Neg,
            expr,
        } => eval_static_num(expr, vars).map(|v| -v),
        ExprKind::Binary { op, left, right } => {
            let a = eval_static_num(left, vars)?;
            let b = eval_static_num(right, vars)?;
            Some(match op {
                BinOp::Add => a + b,
                BinOp::Sub => a - b,
                BinOp::Mul => a * b,
                BinOp::Div if b != 0.0 => a / b,
                BinOp::Pow => pow(a, b),
                _ => return None,
            })
        }
        ExprKind::MethodCall {
            receiver, method, ..
        } => {
            let v = eval_static_num(receiver, vars)?;
            match method.as_str() {
                "dbamp" => Some(pow(10.0, v / 20.0)),
                "midicps" => Some(440.0 * pow(2.0, (v - 69.0) / 12.0)),
                "midiratio" => Some(pow(2.0, v / 12.0)),
                _ => None,
            }
        }
        _ => None,
    }
}

fn extract_controls(params: &[Param]) -> Vec<(String, f64)> {
    params
        .iter()
        .map(|p| {
            let default = p
                .default
                .as_ref()
                .and_then(|e| eval_static_num(e, &HashMap::new()))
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
    outer_vars: &HashMap<String, TopVal>,
    rng: &mut DetRng,
) -> Result<SynthGraph, Diagnostic> {
    let mut ctx = GraphBuilder::new(params, outer_vars, rng)?;
    let last_val = ctx.eval_stmt_list(body, span)?;

    if ctx.graph.outputs.is_empty() {
        if let Some(sig) = last_val.into_signal() {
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

#[derive(Clone, Debug)]
enum GraphVal {
    Sig(Signal),
    Bool(bool),
    List(Vec<GraphVal>),
    Closure {
        params: Arc<[Param]>,
        body: Arc<[Stmt]>,
        env: Arc<HashMap<String, GraphVal>>,
    },
    Composed(Box<GraphVal>, Box<GraphVal>),
}

fn graph_val_weight(val: &GraphVal) -> usize {
    match val {
        GraphVal::List(items) => items.iter().fold(1usize, |acc, item| {
            acc.saturating_add(graph_val_weight(item))
        }),
        GraphVal::Composed(a, b) => 1usize
            .saturating_add(graph_val_weight(a))
            .saturating_add(graph_val_weight(b)),
        _ => 1,
    }
}

impl GraphVal {
    fn into_signal(self) -> Option<Signal> {
        match self {
            GraphVal::Sig(s) => Some(s),
            GraphVal::List(items) => {
                let mut chs = Vec::new();
                for item in items {
                    if let Some(s) = item.into_signal() {
                        chs.extend(s.channels());
                    }
                }
                if chs.is_empty() {
                    None
                } else if chs.len() == 1 {
                    Some(Signal::Mono(chs[0]))
                } else {
                    Some(Signal::Multi(chs))
                }
            }
            _ => None,
        }
    }

    fn as_bool(&self) -> bool {
        match self {
            GraphVal::Bool(b) => *b,
            _ => false,
        }
    }
}

struct GraphBuilder<'r> {
    graph: SynthGraph,
    locals: HashMap<String, GraphVal>,
    rng: &'r mut DetRng,
    compose_depth: usize,
    call_depth: usize,
    imported_envs: HashMap<usize, Arc<HashMap<String, GraphVal>>>,
}

impl<'r> GraphBuilder<'r> {
    fn new(
        params: &[Param],
        outer_vars: &HashMap<String, TopVal>,
        rng: &'r mut DetRng,
    ) -> Result<Self, Diagnostic> {
        let mut builder = Self {
            graph: SynthGraph::new(),
            locals: HashMap::new(),
            rng,
            compose_depth: 0,
            call_depth: 0,
            imported_envs: HashMap::new(),
        };
        let empty = HashMap::new();
        for (name, val) in outer_vars {
            if let Some(gv) = builder.import_top_val(val)? {
                builder.locals.insert(name.clone(), gv);
            }
        }
        for p in params {
            let default = p
                .default
                .as_ref()
                .and_then(|e| eval_static_num(e, &empty))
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
            builder
                .locals
                .insert(p.name.clone(), GraphVal::Sig(Signal::Mono(id)));
        }
        Ok(builder)
    }

    fn import_top_val(&mut self, val: &TopVal) -> Result<Option<GraphVal>, Diagnostic> {
        let span = Span { start: 0, end: 0 };
        Ok(match val {
            TopVal::Num(n) => Some(GraphVal::Sig(Signal::Mono(self.push_const(*n, span)?))),
            TopVal::Bool(b) => Some(GraphVal::Bool(*b)),
            TopVal::Array(items) => {
                let mut out = Vec::new();
                for item in items {
                    if let Some(gv) = self.import_top_val(item)? {
                        out.push(gv);
                    }
                }
                Some(GraphVal::List(out))
            }
            TopVal::Closure { params, body, env } => {
                let ptr = Arc::as_ptr(env) as usize;
                let captured = if let Some(cached) = self.imported_envs.get(&ptr) {
                    Arc::clone(cached)
                } else {
                    let mut map = HashMap::with_capacity(env.len());
                    for (k, v) in env.as_ref() {
                        if let Some(gv) = self.import_top_val(v)? {
                            map.insert(k.clone(), gv);
                        }
                    }
                    let arc = Arc::new(map);
                    self.imported_envs.insert(ptr, Arc::clone(&arc));
                    arc
                };
                Some(GraphVal::Closure {
                    params: Arc::clone(params),
                    body: Arc::clone(body),
                    env: captured,
                })
            }
            TopVal::Composed(a, b) => {
                if let (Some(ga), Some(gb)) = (self.import_top_val(a)?, self.import_top_val(b)?) {
                    Some(GraphVal::Composed(Box::new(ga), Box::new(gb)))
                } else {
                    None
                }
            }
            TopVal::Sym | TopVal::Expr(_) => None,
        })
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

    fn eval_stmt_list(&mut self, stmts: &[Stmt], span: Span) -> Result<GraphVal, Diagnostic> {
        let mut last = GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?));
        for stmt in stmts {
            match stmt {
                Stmt::VarDecl { bindings, .. } => {
                    for (name, init) in bindings {
                        let val = match init {
                            Some(expr) => self.eval_val(expr)?,
                            None => GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?)),
                        };
                        self.locals.insert(name.clone(), val);
                    }
                }
                Stmt::Expr(expr) => {
                    last = self.eval_val(expr)?;
                }
            }
        }
        Ok(last)
    }

    fn eval_expr(&mut self, expr: &Expr) -> Result<Signal, Diagnostic> {
        let val = self.eval_val(expr)?;
        val.into_signal().ok_or_else(|| Diagnostic {
            message: "supercollider: expected signal expression inside UGen graph".to_owned(),
            offset: Some(expr.span.start),
        })
    }

    fn eval_const_num_in_graph(&mut self, expr: &Expr) -> Option<f64> {
        let sig = self.eval_expr(expr).ok()?;
        let Signal::Mono(id) = sig else {
            return None;
        };
        match self.graph.nodes.get(id).map(|n| &n.op) {
            Some(UgenOp::Const(v)) => Some(*v),
            Some(UgenOp::Param { default, .. }) => Some(*default),
            _ => None,
        }
    }

    fn eval_val(&mut self, expr: &Expr) -> Result<GraphVal, Diagnostic> {
        match &expr.kind {
            ExprKind::Number(n) => Ok(GraphVal::Sig(Signal::Mono(self.push_const(*n, expr.span)?))),
            ExprKind::Bool(b) => Ok(GraphVal::Bool(*b)),
            ExprKind::Ident(name) => {
                if let Some(val) = self.locals.get(name) {
                    return Ok(val.clone());
                }
                match name.as_str() {
                    "freq" => Ok(GraphVal::Sig(Signal::Mono(self.push(
                        Rate::Control,
                        UgenOp::Freq,
                        expr.span,
                    )?))),
                    "gate" => Ok(GraphVal::Sig(Signal::Mono(self.push(
                        Rate::Control,
                        UgenOp::Gate,
                        expr.span,
                    )?))),
                    _ => Err(Diagnostic {
                        message: format!(
                            "supercollider: unknown identifier `{name}` in UGen graph"
                        ),
                        offset: Some(expr.span.start),
                    }),
                }
            }
            ExprKind::Block { params, body } => Ok(GraphVal::Closure {
                params: Arc::from(params.as_slice()),
                body: Arc::from(body.as_slice()),
                env: Arc::new(self.locals.clone()),
            }),
            ExprKind::Array(items) => {
                let mut vals = Vec::with_capacity(items.len());
                let mut weight = 1usize;
                for item in items {
                    let val = self.eval_val(item)?;
                    weight = weight.saturating_add(graph_val_weight(&val));
                    if weight > MAX_EVAL_VALUES {
                        return Err(Diagnostic {
                            message: "supercollider: expression value limit exceeded".to_owned(),
                            offset: Some(expr.span.start),
                        });
                    }
                    vals.push(val);
                }
                Ok(GraphVal::List(vals))
            }
            ExprKind::Group(stmts) => self.eval_stmt_list(stmts, expr.span),
            ExprKind::Assign { target, value } => {
                let val = self.eval_val(value)?;
                if let AssignTarget::Ident(name) = target {
                    self.locals.insert(name.clone(), val.clone());
                }
                Ok(val)
            }
            ExprKind::Index { receiver, index } => {
                let recv = self.eval_val(receiver)?;
                let idx = self.eval_const_num_in_graph(index).unwrap_or(0.0).max(0.0) as usize;
                match recv {
                    GraphVal::Sig(Signal::Multi(chs)) => {
                        let ch = chs.get(idx).or_else(|| chs.first()).copied().unwrap_or(0);
                        Ok(GraphVal::Sig(Signal::Mono(ch)))
                    }
                    GraphVal::Sig(Signal::Mono(id)) => Ok(GraphVal::Sig(Signal::Mono(id))),
                    GraphVal::List(items) => Ok(items
                        .get(idx)
                        .or_else(|| items.first())
                        .cloned()
                        .unwrap_or(GraphVal::Sig(Signal::Mono(0)))),
                    _ => Err(Diagnostic {
                        message: "supercollider: cannot index non-array value".to_owned(),
                        offset: Some(expr.span.start),
                    }),
                }
            }
            ExprKind::Unary {
                op: UnaryOp::Neg,
                expr: inner,
            } => {
                let sig = self.eval_expr(inner)?;
                Ok(GraphVal::Sig(self.map_unary(
                    &sig,
                    expr.span,
                    UgenOp::Neg,
                )?))
            }
            ExprKind::Binary { op, left, right } => {
                if *op == BinOp::Compose {
                    let l = self.eval_val(left)?;
                    let r = self.eval_val(right)?;
                    return Ok(GraphVal::Composed(Box::new(l), Box::new(r)));
                }
                if *op == BinOp::Dup {
                    let count = self
                        .eval_const_num_in_graph(right)
                        .filter(|n| n.is_finite())
                        .unwrap_or(2.0)
                        .clamp(1.0, 20.0) as usize;
                    return self.eval_dup(left, count, expr.span);
                }
                let l = self.eval_expr(left)?;
                let r = self.eval_expr(right)?;
                Ok(GraphVal::Sig(self.map_binary(
                    &l,
                    &r,
                    expr.span,
                    |a, b| match op {
                        BinOp::Add => UgenOp::Add(a, b),
                        BinOp::Sub => UgenOp::Sub(a, b),
                        BinOp::Mul => UgenOp::Mul(a, b),
                        BinOp::Div => UgenOp::Div(a, b),
                        BinOp::Pow => UgenOp::Pow(a, b),
                        _ => UgenOp::Add(a, b),
                    },
                )?))
            }
            ExprKind::Call { callee, args } => self.eval_call(callee, args, expr.span),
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

    fn eval_dup(
        &mut self,
        target: &Expr,
        count: usize,
        span: Span,
    ) -> Result<GraphVal, Diagnostic> {
        // `{ ... }.dup(N)`: re-evaluate the block N times with fresh Rand/ExpRand.
        if let ExprKind::Block { params, body } = &target.kind {
            let capped = count.clamp(1, MAX_KABEL_DUP_VOICES);
            let mut chs = Vec::with_capacity(capped);
            let saved = self.locals.clone();
            for _ in 0..capped {
                let _ = params;
                let v = self.eval_stmt_list(body, span)?;
                if let Some(sig) = v.into_signal() {
                    chs.extend(sig.channels());
                }
                self.locals = saved.clone();
            }
            if chs.is_empty() {
                return Err(Diagnostic {
                    message: "supercollider: dup block produced no signal".to_owned(),
                    offset: Some(span.start),
                });
            }
            return Ok(GraphVal::Sig(if chs.len() == 1 {
                Signal::Mono(chs[0])
            } else {
                Signal::Multi(chs)
            }));
        }
        let sig = self.eval_expr(target)?;
        let base = sig.first();
        Ok(GraphVal::Sig(Signal::Multi(vec![base; count.clamp(1, 8)])))
    }

    fn eval_call(
        &mut self,
        callee: &Expr,
        args: &[Arg],
        span: Span,
    ) -> Result<GraphVal, Diagnostic> {
        if let Some(name) = ident_name(callee) {
            match name {
                "if" => {
                    let cond = args
                        .first()
                        .map(|a| self.eval_val(&a.value))
                        .transpose()?
                        .is_some_and(|v| v.as_bool());
                    let branch = if cond { args.get(1) } else { args.get(2) };
                    let Some(branch_arg) = branch else {
                        return Ok(GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?)));
                    };
                    if let ExprKind::Block { body, .. } = &branch_arg.value.kind {
                        return self.eval_stmt_list(body, branch_arg.span);
                    }
                    return self.eval_val(&branch_arg.value);
                }
                "Rand" => {
                    let lo = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(0.0);
                    let hi = args
                        .get(1)
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0);
                    let val = self.rng.range(lo, hi);
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(val, span)?)));
                }
                "ExpRand" => {
                    let lo = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(0.01);
                    let hi = args
                        .get(1)
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0);
                    let val = self.rng.exprange(lo, hi);
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(val, span)?)));
                }
                _ => {}
            }
        }
        Err(Diagnostic {
            message: "supercollider: unsupported function call inside UGen graph".to_owned(),
            offset: Some(span.start),
        })
    }

    fn call_graph_val(
        &mut self,
        func: GraphVal,
        arg_vals: Vec<GraphVal>,
        span: Span,
    ) -> Result<GraphVal, Diagnostic> {
        match func {
            GraphVal::Closure { params, body, env } => {
                if self.call_depth >= MAX_CLOSURE_CALL_DEPTH {
                    return Err(Diagnostic {
                        message: "supercollider: closure call depth limit exceeded".to_owned(),
                        offset: Some(span.start),
                    });
                }
                self.call_depth += 1;
                let saved = std::mem::replace(&mut self.locals, env.as_ref().clone());
                let result = (|| {
                    for (i, p) in params.iter().enumerate() {
                        let val = if let Some(v) = arg_vals.get(i) {
                            v.clone()
                        } else if let Some(def) = &p.default {
                            self.eval_val(def)?
                        } else {
                            GraphVal::Sig(Signal::Mono(self.push_const(0.0, p.span)?))
                        };
                        self.locals.insert(p.name.clone(), val);
                    }
                    self.eval_stmt_list(&body, span)
                })();
                self.locals = saved;
                self.call_depth -= 1;
                result
            }
            GraphVal::Composed(outer, inner) => {
                if self.compose_depth >= MAX_KABEL_COMPOSE_DEPTH {
                    return Ok(arg_vals
                        .into_iter()
                        .next()
                        .unwrap_or(GraphVal::Sig(Signal::Mono(0))));
                }
                self.compose_depth += 1;
                let mid = self.call_graph_val(*inner, arg_vals, span)?;
                let res = self.call_graph_val(*outer, vec![mid], span);
                self.compose_depth -= 1;
                res
            }
            _ => Err(Diagnostic {
                message: "supercollider: value is not callable".to_owned(),
                offset: Some(span.start),
            }),
        }
    }

    fn eval_method_call(
        &mut self,
        receiver: &Expr,
        method: &str,
        args: &[Arg],
        span: Span,
    ) -> Result<GraphVal, Diagnostic> {
        // Named control shorthand: `\freq.kr(440)`, `\bend.kr(1)`, `\gate.kr(1)`, `\amp.kr(0.1)`.
        if let ExprKind::Symbol(ctrl_name) = &receiver.kind
            && matches!(method, "kr" | "ar" | "ir")
        {
            let default = args
                .first()
                .and_then(|a| self.eval_const_num_in_graph(&a.value))
                .unwrap_or(match ctrl_name.as_str() {
                    "freq" => 440.0,
                    "gate" => 1.0,
                    "amp" => 0.25,
                    _ => 0.0,
                });
            let op = match ctrl_name.as_str() {
                "freq" => UgenOp::Freq,
                "gate" => UgenOp::Gate,
                _ => UgenOp::Param {
                    name: ctrl_name.clone(),
                    default,
                },
            };
            let id = self.push(Rate::Control, op, span)?;
            return Ok(GraphVal::Sig(Signal::Mono(id)));
        }

        // `Env.perc(...).ar`, `Env.asr(...).kr(2, gate)`, `Env([..], [..]).kr`
        if matches!(method, "ar" | "kr") && is_env_expr(receiver) {
            let shape = parse_env_shape(receiver)?;
            let gate = find_arg(args, 1, "gate")
                .map(|e| self.eval_expr(e).map(|s| s.first()))
                .transpose()?;
            let rate = if method == "ar" {
                Rate::Audio
            } else {
                Rate::Control
            };
            let id = self.push(rate, UgenOp::EnvGen { shape, gate }, span)?;
            return Ok(GraphVal::Sig(Signal::Mono(id)));
        }

        // `{ ... }.dup(N)`
        if method == "dup" && matches!(receiver.kind, ExprKind::Block { .. }) {
            let count = args
                .first()
                .and_then(|a| self.eval_const_num_in_graph(&a.value))
                .unwrap_or(2.0)
                .clamp(1.0, 20.0) as usize;
            return self.eval_dup(receiver, count, span);
        }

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
            return Ok(GraphVal::Sig(
                self.eval_ugen_ctor(class_name, rate, args, span)?,
            ));
        }

        // `n.do { ... }` loop mutating locals in current scope!
        if method == "do" {
            let count = self
                .eval_const_num_in_graph(receiver)
                .unwrap_or(0.0)
                .clamp(0.0, 32.0) as usize;
            if let Some(block_arg) = args.first()
                && let ExprKind::Block { params, body } = &block_arg.value.kind
            {
                for i in 0..count {
                    if let Some(first_param) = params.first() {
                        let idx_id = self.push_const(i as f64, first_param.span)?;
                        self.locals.insert(
                            first_param.name.clone(),
                            GraphVal::Sig(Signal::Mono(idx_id)),
                        );
                    }
                    let _ = self.eval_stmt_list(body, block_arg.span)?;
                }
            }
            return Ok(GraphVal::Sig(Signal::Mono(
                self.push_const(count as f64, span)?,
            )));
        }

        // `func.value(args)` / `func.(args)`
        if method == "value" {
            let func = self.eval_val(receiver)?;
            let mut arg_vals = Vec::with_capacity(args.len());
            for a in args {
                arg_vals.push(self.eval_val(&a.value)?);
            }
            return self.call_graph_val(func, arg_vals, span);
        }

        // `.coin` on probability literal
        if method == "coin" {
            let prob = self.eval_const_num_in_graph(receiver).unwrap_or(0.5);
            return Ok(GraphVal::Bool(self.rng.unit() < prob));
        }

        // `.choose` on array of signals
        if method == "choose" {
            let recv_val = self.eval_val(receiver)?;
            if let GraphVal::List(ref items) = recv_val
                && !items.is_empty()
            {
                let idx = (self.rng.next_u64() as usize) % items.len();
                return Ok(items[idx].clone());
            }
            return Ok(recv_val);
        }

        // Instance methods on signals: `.midicps`, `.midiratio`, `.dbamp`, `.sign`, `.atan`, `.tanh`, `.dup`, `.range`, `.reverse`, `.product`, `.sum`, etc.
        let recv = self.eval_expr(receiver)?;
        let out = match method {
            "midicps" => self.map_unary(&recv, span, UgenOp::MidiCps)?,
            "midiratio" => self.map_unary(&recv, span, UgenOp::MidiRatio)?,
            "dbamp" => self.map_unary(&recv, span, UgenOp::DbAmp)?,
            "sign" => self.map_unary(&recv, span, UgenOp::Sign)?,
            "atan" => self.map_unary(&recv, span, UgenOp::Atan)?,
            "tanh" | "distort" | "softclip" => self.map_unary(&recv, span, UgenOp::Distort)?,
            "dup" => {
                let count = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .filter(|n| n.is_finite())
                    .unwrap_or(2.0)
                    .clamp(1.0, 8.0) as usize;
                let base = recv.first();
                Signal::Multi(vec![base; count])
            }
            "reverse" => {
                let mut chs = recv.channels();
                chs.reverse();
                if chs.len() == 1 {
                    Signal::Mono(chs[0])
                } else {
                    Signal::Multi(chs)
                }
            }
            "sum" => {
                let chs = recv.channels();
                let mut acc = chs.first().copied().unwrap_or(0);
                for &ch in chs.iter().skip(1) {
                    acc = self.push(Rate::Audio, UgenOp::Add(acc, ch), span)?;
                }
                Signal::Mono(acc)
            }
            "product" => {
                let chs = recv.channels();
                let mut acc = chs.first().copied().unwrap_or(0);
                for &ch in chs.iter().skip(1) {
                    acc = self.push(Rate::Audio, UgenOp::Mul(acc, ch), span)?;
                }
                Signal::Mono(acc)
            }
            "fold2" => {
                let lim = self.arg_or_const(args, 0, "amount", 1.0, span)?;
                self.map_binary(&recv, &lim, span, UgenOp::Fold)?
            }
            "clip2" => {
                let lim = self.arg_or_const(args, 0, "amount", 1.0, span)?;
                self.map_binary(&recv, &lim, span, UgenOp::Clip)?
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
                })?
            }
            "lag" => {
                let time = self.arg_or_const(args, 0, "lagTime", 0.1, span)?;
                let t = time.first();
                self.map_unary(&recv, span, |input| UgenOp::Lag { input, time: t })?
            }
            _ => {
                return Err(Diagnostic {
                    message: format!("supercollider: unsupported signal method `.{method}`"),
                    offset: Some(span.start),
                });
            }
        };
        Ok(GraphVal::Sig(out))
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
                let eq_power = self.push_const(std::f64::consts::SQRT_2, span)?;
                let p = pos.first();
                let right_gain = self.push(Rate::Control, UgenOp::Add(p, one), span)?;
                let right_gain = self.push(Rate::Control, UgenOp::Mul(right_gain, half), span)?;
                let left_gain = self.push(Rate::Control, UgenOp::Sub(one, right_gain), span)?;
                let left_gain = self.push(Rate::Control, UgenOp::Mul(left_gain, eq_power), span)?;
                let right_gain =
                    self.push(Rate::Control, UgenOp::Mul(right_gain, eq_power), span)?;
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
                let mul = if class == "LFSaw" {
                    self.arg_or_const(args, 2, "mul", 1.0, span)?
                } else {
                    self.arg_or_const(args, 1, "mul", 1.0, span)?
                };
                let add = if class == "LFSaw" {
                    self.arg_or_const(args, 3, "add", 0.0, span)?
                } else {
                    self.arg_or_const(args, 2, "add", 0.0, span)?
                };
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
            "PulseDivider" => {
                let trig = self.arg_or_const(args, 0, "trig", 0.0, span)?;
                let div = self.arg_or_const(args, 1, "div", 2.0, span)?;
                let start = self.arg_or_const(args, 2, "start", 0.0, span)?;
                let d = div.first();
                let s = start.first();
                self.map_unary(&trig, span, |t| UgenOp::PulseDivider {
                    trig: t,
                    div: d,
                    start: s,
                })
            }
            "Decay2" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let attack = self.arg_or_const(args, 1, "attackTime", 0.01, span)?;
                let decay = self.arg_or_const(args, 2, "decayTime", 1.0, span)?;
                let a = attack.first();
                let d = decay.first();
                self.map_unary(&input, span, |i| UgenOp::Decay2 {
                    input: i,
                    attack: a,
                    decay: d,
                })
            }
            "Line" | "XLine" => {
                let start = self.arg_or_const(args, 0, "start", 0.0, span)?;
                let end = self.arg_or_const(args, 1, "end", 1.0, span)?;
                let dur = self.arg_or_const(args, 2, "dur", 1.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::Line {
                        start: start.first(),
                        end: end.first(),
                        dur: dur.first(),
                        exp: class == "XLine",
                    },
                    span,
                )?;
                Ok(Signal::Mono(id))
            }
            "LinExp" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let srclo = self.arg_or_const(args, 1, "srclo", -1.0, span)?;
                let srchi = self.arg_or_const(args, 2, "srchi", 1.0, span)?;
                let dstlo = self.arg_or_const(args, 3, "dstlo", 1.0, span)?;
                let dsthi = self.arg_or_const(args, 4, "dsthi", 2.0, span)?;
                let sl = srclo.first();
                let sh = srchi.first();
                let dl = dstlo.channels();
                let dh = dsthi.channels();
                let inp = input.channels();
                if inp.is_empty() || dl.is_empty() || dh.is_empty() {
                    return Err(Diagnostic {
                        message: "supercollider: empty signal channel list in LinExp".to_owned(),
                        offset: Some(span.start),
                    });
                }
                let n = inp.len().max(dl.len()).max(dh.len());
                if n == 1 {
                    let id = self.push(
                        rate,
                        UgenOp::LinExp {
                            input: inp[0],
                            srclo: sl,
                            srchi: sh,
                            dstlo: dl[0],
                            dsthi: dh[0],
                        },
                        span,
                    )?;
                    Ok(Signal::Mono(id))
                } else {
                    let mut out = Vec::with_capacity(n);
                    for i in 0..n {
                        out.push(self.push(
                            rate,
                            UgenOp::LinExp {
                                input: inp[i % inp.len()],
                                srclo: sl,
                                srchi: sh,
                                dstlo: dl[i % dl.len()],
                                dsthi: dh[i % dh.len()],
                            },
                            span,
                        )?);
                    }
                    Ok(Signal::Multi(out))
                }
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
            "BPeakEQ" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 1200.0, span)?;
                let rq = self.arg_or_const(args, 2, "rq", 1.0, span)?;
                let db = self.arg_or_const(args, 3, "db", 0.0, span)?;
                let rq_id = rq.first();
                let db_id = db.first();
                self.map_binary(&input, &freq, span, |i, f| UgenOp::BPeakEq {
                    input: i,
                    freq: f,
                    rq: rq_id,
                    db: db_id,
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
            "FreeVerb" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let mix = self.arg_or_const(args, 1, "mix", 0.33, span)?;
                let room = self.arg_or_const(args, 2, "room", 0.5, span)?;
                let m = mix.first();
                let r = room.first();
                self.map_unary(&input, span, |i| UgenOp::FreeVerb {
                    input: i,
                    mix: m,
                    room: r,
                })
            }
            "FreeVerb2" => {
                let in_l = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let in_r = self.arg_or_const(args, 1, "in2", 0.0, span)?;
                let mix = self.arg_or_const(args, 2, "mix", 0.33, span)?;
                let room = self.arg_or_const(args, 3, "room", 0.5, span)?;
                let m = mix.first();
                let r = room.first();
                let l = self.push(
                    rate,
                    UgenOp::FreeVerb {
                        input: in_l.first(),
                        mix: m,
                        room: r,
                    },
                    span,
                )?;
                let r_out = self.push(
                    rate,
                    UgenOp::FreeVerb {
                        input: in_r.first(),
                        mix: m,
                        room: r,
                    },
                    span,
                )?;
                Ok(Signal::Multi(vec![l, r_out]))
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
            "Rand" => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.0);
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(1.0);
                let val = self.rng.range(lo, hi);
                Ok(Signal::Mono(self.push_const(val, span)?))
            }
            "ExpRand" => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.01);
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(1.0);
                let val = self.rng.exprange(lo, hi);
                Ok(Signal::Mono(self.push_const(val, span)?))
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
        if l.is_empty() || r.is_empty() {
            return Err(Diagnostic {
                message: "supercollider: empty signal channel list".to_owned(),
                offset: Some(span.start),
            });
        }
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

fn is_env_expr(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Call { callee, .. } => is_ident(callee, "Env"),
        ExprKind::MethodCall { receiver, .. } => is_ident(receiver, "Env"),
        _ => false,
    }
}

fn parse_env_shape(expr: &Expr) -> Result<EnvShape, Diagnostic> {
    let empty = HashMap::new();
    if let ExprKind::Call { callee, args } = &expr.kind
        && is_ident(callee, "Env")
    {
        let levels = args
            .first()
            .and_then(|a| extract_num_array(&a.value, &empty))
            .unwrap_or_else(|| vec![0.0, 1.0, 0.0]);
        let times = args
            .get(1)
            .and_then(|a| extract_num_array(&a.value, &empty))
            .unwrap_or_else(|| vec![0.1, 0.5]);
        return Ok(EnvShape::Segments { levels, times });
    }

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
            .and_then(|e| eval_static_num(e, &empty))
            .unwrap_or(default)
    };
    match method.as_str() {
        "new" => {
            let levels = args
                .first()
                .and_then(|a| extract_num_array(&a.value, &empty))
                .unwrap_or_else(|| vec![0.0, 1.0, 0.0]);
            let times = args
                .get(1)
                .and_then(|a| extract_num_array(&a.value, &empty))
                .unwrap_or_else(|| vec![0.1, 0.5]);
            Ok(EnvShape::Segments { levels, times })
        }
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

fn extract_num_array(expr: &Expr, vars: &HashMap<String, TopVal>) -> Option<Vec<f64>> {
    let ExprKind::Array(items) = &expr.kind else {
        return None;
    };
    items.iter().map(|e| eval_static_num(e, vars)).collect()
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

#[cfg(test)]
mod tests {
    use super::*;
    use rustel_core::{State, TimeSpan};

    #[test]
    fn compiles_synthdef_and_pbind_to_native_pattern() {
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
        let haps = compiled.pattern.query(&State::new(TimeSpan::new(
            Fraction::new(0, 1),
            Fraction::new(1, 1),
        )));
        assert_eq!(haps.len(), 16);
        let first = match &haps[0].value {
            Value::Object(m) => m,
            other => panic!("expected event object, got {other:?}"),
        };
        let graph_json = match first.get("workletGraph") {
            Some(Value::Str(s)) => s.as_ref(),
            other => panic!("expected workletGraph string, got {other:?}"),
        };
        rustel_kabel::Program::from_json(graph_json).expect("valid kabel program");
    }

    #[test]
    fn compiles_direct_block_and_multichannel_expansion() {
        let src = "{ SinOsc.ar([220, 221]) * 0.2 }.play";
        let compiled = compile(src).expect("compile");
        let haps = compiled.pattern.query(&State::new(TimeSpan::new(
            Fraction::new(0, 1),
            Fraction::new(1, 1),
        )));
        assert_eq!(haps.len(), 1);
        let graph_json = match &haps[0].value {
            Value::Object(m) => match m.get("workletGraph") {
                Some(Value::Str(s)) => s.as_ref(),
                other => panic!("expected workletGraph, got {other:?}"),
            },
            other => panic!("expected object, got {other:?}"),
        };
        assert!(graph_json.contains("220"));
        assert!(graph_json.contains("221"));
        rustel_kabel::Program::from_json(graph_json).expect("valid kabel program");
    }

    #[test]
    fn bounds_closures_arrays_cycles_dup_and_extreme_numbers() {
        // Sequential closures share Arc env without exponential blowup.
        let mut closures = String::new();
        for i in 1..=30 {
            closures.push_str(&format!("var f{i} = {{ {i} }};\n"));
        }
        closures.push_str("{ SinOsc.ar(220) * 0.1 }.play;");
        assert!(compile(&closures).is_ok());

        // Exponential array doubling is rejected cleanly at top level and in graphs.
        let mut top_double = String::from("a = [1, 1];\n");
        for _ in 0..25 {
            top_double.push_str("a = [a, a];\n");
        }
        assert!(compile(&top_double).is_err());
        let mut graph_double = String::from("{\nvar a = [1, 1];\n");
        for _ in 0..25 {
            graph_double.push_str("a = [a, a];\n");
        }
        graph_double.push_str("SinOsc.ar(220)\n}.play;");
        assert!(compile(&graph_double).is_err());

        // Self-referential / mutual cycles and recursive closures fail cleanly.
        assert!(compile("a = a; a.play").is_err());
        assert!(compile("~a = ~a; ~a.play").is_err());
        assert!(compile("~a = ~b; ~b = ~a; ~a.play").is_err());
        assert!(compile("{ var f = { |g| g.(g) }; f.(f) }.play").is_err());

        // Empty dup blocks and NaN dup counts never panic.
        assert!(compile("{ { true }.dup(2) + 1 }.play").is_err());
        assert!(compile("{ { true }.dup(2) + [1, 2] }.play").is_err());
        let nan_dup = "var x = 1e308 * 10 - (1e308 * 10); { SinOsc.ar(220).dup(x) + 1 }.play";
        assert!(compile(nan_dup).is_ok());

        // Extreme Pbind durations, ranges, and degrees never overflow or panic.
        let extreme_dur = "SynthDef(\\a, { SinOsc.ar(220) }).add; Pbind(\\instrument, \\a, \\dur, Pseq([1e38, 1e38], inf)).play;";
        let compiled = compile(extreme_dur).expect("compile extreme dur");
        assert!(matches!(
            compiled
                .pattern
                .query_arc_outcome(&State::new(TimeSpan::new(
                    Fraction::new(0, 1),
                    Fraction::new(1, 1),
                ))),
            Err(rustel_core::QueryLimit::NativeFraction {
                operation: "timeCat"
            })
        ));
        let zero_dur = "SynthDef(\\a, { SinOsc.ar(220) }).add; Pbind(\\instrument, \\a, \\dur, Pseq([0, 1], inf)).play;";
        assert!(compile(zero_dur).is_ok());
        assert!(compile("(-1e20..1e20)").is_ok());
        for src in ["Pbind(\\degree, 1e10).play", "Pbind(\\degree, -1e10).play"] {
            let compiled = compile(src).expect("compile extreme degree");
            let haps = compiled.pattern.query(&State::new(TimeSpan::new(
                Fraction::new(0, 1),
                Fraction::new(1, 1),
            )));
            assert!(!haps.is_empty());
        }

        // Pattern-less score reports has_pattern == false.
        let no_play = compile("SynthDef(\\a, { SinOsc.ar(220) }).add;").expect("synthdef only");
        assert!(!no_play.has_pattern);
    }
}
