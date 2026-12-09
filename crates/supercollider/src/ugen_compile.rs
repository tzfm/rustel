//! UGen graph compiler lowering SuperCollider `{ |...| ... }` blocks into
//! native [`SynthGraph`] graphs (up to 4,096 nodes, 80+ standard UGens).

use std::collections::HashMap;
use std::sync::Arc;

use crate::ast::{Arg, AssignTarget, BinOp, CompClause, Expr, ExprKind, Param, Stmt, UnaryOp};
use crate::lexer::{Diagnostic, Span};
use crate::server::{BufferRequest, BusHandle, ServerState};
use crate::ugen::{
    BusOutMode, ChaosKind, DemandSpec, EnvCurve, EnvParam, EnvShape, KlankMode, Rate, SynthGraph,
    UgenOp,
};

use crate::compile::MAX_EVAL_VALUES;

/// Cap on duplicated UGen block voices (`{ ... }.dup(N)`, `Mix.fill(N, ...)`, `Array.fill(N, ...)`).
pub(crate) const MAX_DUP_VOICES: usize = 256;
/// Cap on recursive `<>` function compositions inside a UGen graph.
const MAX_COMPOSE_DEPTH: usize = 6;
/// Cap on recursive closure calls inside a UGen graph.
const MAX_CLOSURE_CALL_DEPTH: usize = 32;
/// Cap on total list-comprehension iterations inside a single UGen graph.
const MAX_LIST_COMP_ITERS: usize = 16_384;

/// Deterministic PRNG for compile-time `Rand`/`ExpRand`/`IRand`/`.coin`/`.choose`.
#[derive(Clone, Debug)]
pub(crate) struct DetRng(u64);

mod banks;
mod control;
mod demand;
mod env;
mod eval;
mod graph_ops;
mod methods;
mod processors;
mod sources;

use env::{circle_env_shape, delay_env_shape, rescale_env_shape};

impl DetRng {
    pub(crate) fn new() -> Self {
        Self(0x5C01_2345_6789_ABCD)
    }

    pub(crate) fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    pub(crate) fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }

    pub(crate) fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }

    pub(crate) fn exprange(&mut self, lo: f64, hi: f64) -> f64 {
        if lo > 0.0 && hi > 0.0 {
            lo * libm::pow(hi / lo, self.unit())
        } else {
            self.range(lo, hi)
        }
    }
}

/// Top-level values that can be captured into a UGen graph block.
#[derive(Clone, Debug)]
pub(crate) enum ImportedVal {
    Num(f64),
    Bool(bool),
    Str(String),
    Bus(BusHandle),
    Buffer(usize),
    Array(Vec<ImportedVal>),
    Closure {
        params: Arc<[Param]>,
        body: Arc<[Stmt]>,
        env: Arc<HashMap<String, ImportedVal>>,
    },
    Composed(Box<ImportedVal>, Box<ImportedVal>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockCompileMode {
    SynthDef,
    UgenBlock,
    Filter,
}

/// Compile a `SynthDef` `{ |...| ... }` block (explicit `Out` required; never
/// leaks implicit last-expression values like `Out.kr` to audio speakers).
pub(crate) fn compile_synthdef_block(
    params: &[Param],
    body: &[Stmt],
    span: Span,
    outer_vars: &HashMap<String, ImportedVal>,
    server: &mut ServerState,
    rng: &mut DetRng,
) -> Result<SynthGraph, Diagnostic> {
    compile_ugen_block_inner(
        params,
        body,
        span,
        outer_vars,
        server,
        rng,
        BlockCompileMode::SynthDef,
    )
}

/// Compile a `{ |...| ... }` UGen block (`{ ... }.play` / `Ndef`) where the
/// final expression is implicitly routed to stereo speakers unless explicit
/// `Out` / `ReplaceOut` / `XOut` is present.
pub(crate) fn compile_ugen_block(
    params: &[Param],
    body: &[Stmt],
    span: Span,
    outer_vars: &HashMap<String, ImportedVal>,
    server: &mut ServerState,
    rng: &mut DetRng,
) -> Result<SynthGraph, Diagnostic> {
    compile_ugen_block_inner(
        params,
        body,
        span,
        outer_vars,
        server,
        rng,
        BlockCompileMode::UgenBlock,
    )
}

/// Compile an `Ndef(\fx)[1] = \filter -> { |in| ... }` filter block where the
/// first parameter receives stereo `UgenOp::FilterInput { channel: 0 | 1 }`.
pub(crate) fn compile_filter_block(
    params: &[Param],
    body: &[Stmt],
    span: Span,
    outer_vars: &HashMap<String, ImportedVal>,
    server: &mut ServerState,
    rng: &mut DetRng,
) -> Result<SynthGraph, Diagnostic> {
    compile_ugen_block_inner(
        params,
        body,
        span,
        outer_vars,
        server,
        rng,
        BlockCompileMode::Filter,
    )
}

fn compile_ugen_block_inner(
    params: &[Param],
    body: &[Stmt],
    span: Span,
    outer_vars: &HashMap<String, ImportedVal>,
    server: &mut ServerState,
    rng: &mut DetRng,
    mode: BlockCompileMode,
) -> Result<SynthGraph, Diagnostic> {
    let is_filter = mode == BlockCompileMode::Filter;
    let allow_implicit_output = mode != BlockCompileMode::SynthDef;
    let mut ctx = GraphBuilder::new(params, outer_vars, server, rng, is_filter)?;
    let last_val = ctx.eval_stmt_list(body, span)?;

    if allow_implicit_output && ctx.graph.outputs.is_empty() && !ctx.graph.writes_explicit_bus {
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
    fn from_ids(ids: Vec<usize>) -> Option<Self> {
        match ids.len() {
            0 => None,
            1 => Some(Self::Mono(ids[0])),
            _ => Some(Self::Multi(ids)),
        }
    }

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
struct EnvVal {
    shape: EnvShape,
    dyn_range: Option<(Signal, Signal, bool)>,
}

impl EnvVal {
    fn new(shape: EnvShape) -> Box<Self> {
        Box::new(Self {
            shape,
            dyn_range: None,
        })
    }
}

#[derive(Clone, Debug)]
enum GraphVal {
    Sig(Signal),
    Bool(bool),
    Str(String),
    Env(Box<EnvVal>),
    Demand(Box<DemandSpec>),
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

fn checked_list(items: Vec<GraphVal>, span: Span) -> Result<GraphVal, Diagnostic> {
    let total = items.iter().fold(1usize, |acc, item| {
        acc.saturating_add(graph_val_weight(item))
    });
    if total > MAX_EVAL_VALUES {
        return Err(Diagnostic {
            message: "supercollider: expression value limit exceeded".to_owned(),
            offset: Some(span.start),
        });
    }
    Ok(GraphVal::List(items))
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
    server: &'r mut ServerState,
    rng: &'r mut DetRng,
    compose_depth: usize,
    call_depth: usize,
    list_comp_iters: usize,
    imported_envs: HashMap<usize, Arc<HashMap<String, GraphVal>>>,
}

impl<'r> GraphBuilder<'r> {
    fn new(
        params: &[Param],
        outer_vars: &HashMap<String, ImportedVal>,
        server: &'r mut ServerState,
        rng: &'r mut DetRng,
        is_filter: bool,
    ) -> Result<Self, Diagnostic> {
        let mut builder = Self {
            graph: SynthGraph::new(),
            locals: HashMap::new(),
            server,
            rng,
            compose_depth: 0,
            call_depth: 0,
            list_comp_iters: 0,
            imported_envs: HashMap::new(),
        };
        for (name, val) in outer_vars {
            if let Some(gv) = builder.import_val(val)? {
                builder.locals.insert(name.clone(), gv);
            }
        }
        for (idx, p) in params.iter().enumerate() {
            if is_filter && idx == 0 {
                let in_l = builder.push(Rate::Audio, UgenOp::FilterInput { channel: 0 }, p.span)?;
                let in_r = builder.push(Rate::Audio, UgenOp::FilterInput { channel: 1 }, p.span)?;
                builder.locals.insert(
                    p.name.clone(),
                    GraphVal::Sig(Signal::Multi(vec![in_l, in_r])),
                );
                continue;
            }
            let default =
                p.default
                    .as_ref()
                    .and_then(eval_literal_num)
                    .unwrap_or(match p.name.as_str() {
                        "freq" => 440.0,
                        "amp" => 0.25,
                        "gate" => 1.0,
                        "rq" => 0.3,
                        "cutoff" => 1200.0,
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

    fn import_val(&mut self, val: &ImportedVal) -> Result<Option<GraphVal>, Diagnostic> {
        let span = Span { start: 0, end: 0 };
        Ok(match val {
            ImportedVal::Num(n) => Some(GraphVal::Sig(Signal::Mono(self.push_const(*n, span)?))),
            ImportedVal::Bool(b) => Some(GraphVal::Bool(*b)),
            ImportedVal::Str(s) => Some(GraphVal::Str(s.clone())),
            ImportedVal::Bus(bus) => Some(GraphVal::Sig(Signal::Mono(
                self.push_const(bus.index as f64, span)?,
            ))),
            ImportedVal::Buffer(bufnum) => Some(GraphVal::Sig(Signal::Mono(
                self.push_const(*bufnum as f64, span)?,
            ))),
            ImportedVal::Array(items) => {
                let mut out = Vec::new();
                for item in items {
                    if let Some(gv) = self.import_val(item)? {
                        out.push(gv);
                    }
                }
                Some(GraphVal::List(out))
            }
            ImportedVal::Closure { params, body, env } => {
                let ptr = Arc::as_ptr(env) as usize;
                let captured = if let Some(cached) = self.imported_envs.get(&ptr) {
                    Arc::clone(cached)
                } else {
                    let mut map = HashMap::with_capacity(env.len());
                    for (k, v) in env.as_ref() {
                        if let Some(gv) = self.import_val(v)? {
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
            ImportedVal::Composed(a, b) => {
                if let (Some(ga), Some(gb)) = (self.import_val(a)?, self.import_val(b)?) {
                    Some(GraphVal::Composed(Box::new(ga), Box::new(gb)))
                } else {
                    None
                }
            }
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
        if let Some(n) = eval_literal_num(expr) {
            return Some(n);
        }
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
}

pub(crate) fn find_arg<'a>(args: &'a [Arg], pos: usize, name: &str) -> Option<&'a Expr> {
    if let Some(named) = args.iter().find(|a| a.name.as_deref() == Some(name)) {
        return Some(&named.value);
    }
    args.get(pos).filter(|a| a.name.is_none()).map(|a| &a.value)
}

pub(crate) fn ident_name(expr: &Expr) -> Option<&str> {
    match &expr.kind {
        ExprKind::Ident(s) => Some(s.as_str()),
        _ => None,
    }
}

fn is_env_expr(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Call { callee, .. } => ident_name(callee) == Some("Env"),
        ExprKind::MethodCall { receiver, .. } => ident_name(receiver) == Some("Env"),
        _ => false,
    }
}

fn eval_literal_num(expr: &Expr) -> Option<f64> {
    match &expr.kind {
        ExprKind::Number(n) => Some(*n),
        ExprKind::Group(stmts) if stmts.len() == 1 => match &stmts[0] {
            Stmt::Expr(inner) => eval_literal_num(inner),
            _ => None,
        },
        ExprKind::Unary {
            op: UnaryOp::Neg,
            expr,
        } => eval_literal_num(expr).map(|v| -v),
        ExprKind::Binary { op, left, right } => {
            let a = eval_literal_num(left)?;
            let b = eval_literal_num(right)?;
            Some(match op {
                BinOp::Add => a + b,
                BinOp::Sub => a - b,
                BinOp::Mul => a * b,
                BinOp::Div if b != 0.0 => a / b,
                BinOp::Pow => libm::pow(a, b),
                _ => return None,
            })
        }
        ExprKind::MethodCall {
            receiver, method, ..
        } => {
            let v = eval_literal_num(receiver)?;
            match method.as_str() {
                "dbamp" => Some(libm::pow(10.0, v / 20.0)),
                "midicps" => Some(440.0 * libm::pow(2.0, (v - 69.0) / 12.0)),
                "midiratio" => Some(libm::pow(2.0, v / 12.0)),
                _ => None,
            }
        }
        _ => None,
    }
}
