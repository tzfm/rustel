//! Dynamic SuperCollider Pattern runtime (`P*`) and full `Event` pitch/timing model.
//!
//! Evaluates SuperCollider pattern streams (`Pseq`, `Pser`, `Prand`, `Pxrand`,
//! `Pwrand`, `Pshuf`, `Pwhite`, `Pbrown`, `Pgeom`, `Pseries`, `Pseg`, `Penv`,
//! `Pstutter`/`Pdup`, `Pclump`, `Ptuple`, `Pswitch`/`Pswitch1`, `Pstep`,
//! `Pfindur`, `Psync`, `Ptpar`, `Pspawner`, `Pkey`, `Pfunc`/`Pfuncn`, `Prout`,
//! `Plazy`, `Pchain`, `Pbindef`, `Pmono`, `PmonoArtic`) into deterministic
//! event sequences and lowers them directly into `rustel_core::Pattern`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use crate::event_tree::EventPattern;
use crate::jitlib::JitState;
pub use crate::tuning::scale_intervals;
use crate::tuning::{ScScale, ScTuning};
use rustel_core::{OrderedMap, Pattern, Value};
use rustel_fraction::Fraction;

/// Maximum unrolled events per pattern loop to keep pattern evaluation bounded.
pub const MAX_PATTERN_EVENTS: usize = 512;

/// Maximum recursive stream pull steps per event to prevent unbounded loops.
pub(crate) const MAX_CURSOR_STEPS: usize = 65_536;
/// Maximum structural nesting depth of a [`ValueStream`] tree.
pub(crate) const MAX_STREAM_DEPTH: usize = 32;
/// Maximum total AST/value nodes inside a single [`ValueStream`].
pub(crate) const MAX_STREAM_NODES: usize = 2_048;
/// Maximum structural nesting depth of a runtime [`PatVal`].
pub(crate) const MAX_PAT_VAL_DEPTH: usize = 16;
/// Maximum element/node weight of a single runtime [`PatVal`].
pub(crate) const MAX_PAT_VAL_WEIGHT: usize = 1_024;
/// Maximum key/stream pairs in an [`EventPatternSpec`].
pub(crate) const MAX_PATTERN_PAIRS: usize = 128;
/// Maximum cumulative [`ValueStream`] nodes across an [`EventPatternSpec`].
pub(crate) const MAX_PATTERN_STREAM_NODES: usize = 8_192;

/// Deterministic PRNG for reproducible pattern evaluation (`Prand`, `Pshuf`, `Pbrown`, `Pwhite`).
#[derive(Clone, Debug)]
pub struct PatRng(u64);

impl PatRng {
    pub fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    #[inline]
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }

    #[inline]
    pub fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }

    #[inline]
    pub fn index(&mut self, len: usize) -> usize {
        if len == 0 {
            0
        } else {
            (self.next_u64() % (len as u64)) as usize
        }
    }
}

/// The beats that a rest without a length of its own takes as a `\dur`.
const REST_BEATS: f64 = 0.25;

/// Runtime value produced by a SuperCollider value stream inside an `Event`.
#[derive(Clone, Debug, PartialEq)]
pub enum PatVal {
    Num(f64),
    /// A symbol. `\rest` stays one, because its meaning depends on the key.
    Sym(String),
    /// `Rest(beats)`.
    Rest(f64),
    /// `nil`, no value. It is no rest, but a note without a pitch is silent.
    Nil,
    Array(Vec<PatVal>),
    Scale(Box<ScScale>),
    Tuning(Box<ScTuning>),
}

impl PatVal {
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Num(n) if n.is_finite() => Some(*n),
            Self::Rest(n) if n.is_finite() => Some(*n),
            Self::Sym(_) if self.is_rest() => Some(REST_BEATS),
            Self::Array(items) => items.first().and_then(Self::as_f64),
            _ => None,
        }
    }

    pub fn is_rest(&self) -> bool {
        match self {
            Self::Rest(_) => true,
            Self::Sym(s) => matches!(s.as_str(), "rest" | "r" | ""),
            _ => false,
        }
    }

    pub fn as_num_list(&self) -> Vec<f64> {
        match self {
            Self::Num(n) if n.is_finite() => vec![*n],
            Self::Array(items) => items
                .iter()
                .filter(|item| !item.is_rest())
                .filter_map(Self::as_f64)
                .collect(),
            _ => Vec::new(),
        }
    }

    pub(crate) fn weight_capped(&self, limit: usize) -> usize {
        self.weight_inner(limit, 0)
    }

    fn weight_inner(&self, limit: usize, depth: usize) -> usize {
        if depth > MAX_PAT_VAL_DEPTH {
            return limit;
        }
        match self {
            Self::Sym(s) => 1usize.saturating_add(s.len() / 64).min(limit),
            Self::Array(items) => {
                let mut acc = 1usize;
                for item in items {
                    acc = acc.saturating_add(item.weight_inner(limit, depth + 1));
                    if acc >= limit {
                        return limit;
                    }
                }
                acc
            }
            Self::Scale(sc) => 1usize
                .saturating_add(sc.degrees.len())
                .saturating_add(sc.tuning.semitones.len())
                .min(limit),
            Self::Tuning(t) => 1usize.saturating_add(t.semitones.len()).min(limit),
            _ => 1,
        }
    }

    pub(crate) fn depth_capped(&self, limit: usize) -> usize {
        if limit == 0 {
            return 0;
        }
        match self {
            Self::Array(items) => {
                let mut max_child = 0usize;
                for item in items {
                    let d = item.depth_capped(limit.saturating_sub(1));
                    max_child = max_child.max(d);
                    if max_child + 1 >= limit {
                        return limit;
                    }
                }
                1 + max_child
            }
            _ => 1,
        }
    }
}

/// Pure function callback used by `Pfunc`, `Pfuncn`, and `Pfuncn <> Pkey(...)`.
/// Receives the cursor-owned RNG and remaining per-event step/value budget.
pub type PatFn = Arc<
    dyn Fn(&HashMap<String, PatVal>, Option<&PatVal>, &mut PatRng, &mut usize) -> PatVal
        + Send
        + Sync,
>;

/// Binary numeric operator inside a value stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Neq,
}

/// Value-stream AST evaluated lazily one step at a time per event.
#[derive(Clone)]
pub enum ValueStream {
    Const(PatVal),
    Seq {
        items: Vec<ValueStream>,
        repeats: usize,
        offset: usize,
    },
    Ser {
        items: Vec<ValueStream>,
        length: usize,
        offset: usize,
    },
    Rand {
        items: Vec<ValueStream>,
        repeats: usize,
    },
    Xrand {
        items: Vec<ValueStream>,
        repeats: usize,
    },
    Wrand {
        items: Vec<ValueStream>,
        weights: Vec<f64>,
        repeats: usize,
    },
    Shuf {
        items: Vec<ValueStream>,
        repeats: usize,
    },
    White {
        lo: Box<ValueStream>,
        hi: Box<ValueStream>,
        length: usize,
    },
    Exprand {
        lo: Box<ValueStream>,
        hi: Box<ValueStream>,
        length: usize,
    },
    Gauss {
        mean: Box<ValueStream>,
        dev: Box<ValueStream>,
        length: usize,
    },
    Meanrand {
        lo: f64,
        hi: f64,
        length: usize,
    },
    Lprand {
        lo: f64,
        hi: f64,
        length: usize,
    },
    Hprand {
        lo: f64,
        hi: f64,
        length: usize,
    },
    Beta {
        lo: f64,
        hi: f64,
        prob1: f64,
        prob2: f64,
        length: usize,
    },
    Cauchy {
        mean: f64,
        spread: f64,
        length: usize,
    },
    Poisson {
        mean: f64,
        length: usize,
    },
    Brown {
        lo: f64,
        hi: f64,
        step: f64,
        length: usize,
    },
    Geom {
        start: f64,
        grow: f64,
        length: usize,
    },
    Series {
        start: f64,
        step: f64,
        length: usize,
    },
    Slide {
        items: Vec<ValueStream>,
        repeats: usize,
        len: usize,
        step: isize,
        start: isize,
        wrap_at_end: bool,
    },
    Patlace {
        items: Vec<ValueStream>,
        repeats: usize,
        offset: usize,
    },
    Walk {
        items: Vec<ValueStream>,
        step: Box<ValueStream>,
        direction: Box<ValueStream>,
        start: isize,
    },
    Clutch {
        inner: Box<ValueStream>,
        connected: Box<ValueStream>,
    },
    If {
        cond: Box<ValueStream>,
        if_true: Box<ValueStream>,
        if_false: Box<ValueStream>,
        default: Option<PatVal>,
    },
    ConstSum {
        sum: f64,
        inner: Box<ValueStream>,
        tolerance: f64,
    },
    Prorate {
        proportion: Box<ValueStream>,
        inner: Box<ValueStream>,
    },
    Filter {
        inner: Box<ValueStream>,
        predicate: PatFn,
        invert: bool,
    },
    Drop {
        count: usize,
        inner: Box<ValueStream>,
    },
    Seg {
        levels: Vec<f64>,
        durs: Vec<f64>,
        repeats: usize,
        exp_curve: bool,
    },
    Step {
        levels: Vec<PatVal>,
        durs: Vec<f64>,
        repeats: usize,
    },
    Stutter {
        n: Box<ValueStream>,
        inner: Box<ValueStream>,
    },
    Clump {
        n: usize,
        inner: Box<ValueStream>,
    },
    Tuple {
        items: Vec<ValueStream>,
        repeats: usize,
    },
    Switch {
        items: Vec<ValueStream>,
        which: Box<ValueStream>,
        single_step: bool,
    },
    Index {
        list: Box<ValueStream>,
        index: Box<ValueStream>,
        repeats: usize,
    },
    Repeat {
        inner: Box<ValueStream>,
        repeats: usize,
    },
    Fin {
        count: usize,
        inner: Box<ValueStream>,
    },
    Key(String),
    Func {
        func: PatFn,
        repeats: usize,
        input: Option<Box<ValueStream>>,
    },
    LinMap {
        inner: Box<ValueStream>,
        srclo: f64,
        srchi: f64,
        dstlo: f64,
        dsthi: f64,
        src_exp: bool,
        dst_exp: bool,
    },
    Binary {
        op: StreamBinOp,
        left: Box<ValueStream>,
        right: Box<ValueStream>,
    },
    UnaryTransform {
        inner: Box<ValueStream>,
        kind: UnaryStreamOp,
    },
    Diff {
        inner: Box<ValueStream>,
    },
    Time {
        repeats: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum UnaryStreamOp {
    MidiCps,
    CpsMidi,
    DbAmp,
    AmpDb,
    MidiRatio,
    CpsOct,
    OctCps,
    Neg,
    Abs,
    Floor,
    Ceil,
    Round(f64),
    Clip(f64, f64),
    Wrap(f64, f64),
    Fold(f64, f64),
}

impl ValueStream {
    /// The items of a pattern that plays its list one item after the other.
    fn list_items(&self) -> &[Self] {
        match self {
            Self::Seq { items, .. }
            | Self::Ser { items, .. }
            | Self::Rand { items, .. }
            | Self::Xrand { items, .. }
            | Self::Wrand { items, .. }
            | Self::Shuf { items, .. }
            | Self::Slide { items, .. }
            | Self::Walk { items, .. }
            | Self::Switch { items, .. } => items,
            _ => &[],
        }
    }

    /// Turn an operator or a method of values into the value it makes. In sclang
    /// it is a value before a pattern sees it, and as a stream it would never end.
    pub(crate) fn folded(self) -> Self {
        let constant = match &self {
            Self::UnaryTransform { inner, .. } | Self::LinMap { inner, .. } => {
                matches!(**inner, Self::Const(_))
            }
            Self::Binary { left, right, .. } => {
                matches!((&**left, &**right), (Self::Const(_), Self::Const(_)))
            }
            _ => false,
        };
        if !constant {
            return self;
        }
        let mut rng = PatRng::new(1);
        let mut cursor = StreamCursor::new(self, &mut rng);
        match cursor.next(&HashMap::new(), 0.0, &mut rng) {
            Some(value) => Self::Const(value),
            None => cursor.stream,
        }
    }

    /// True when the stream never ends by itself.
    pub(crate) fn endless(&self) -> bool {
        // A value in a list is one item, and as an argument it repeats for ever.
        let item = |s: &Self| !matches!(s, Self::Const(_) | Self::Key(_)) && s.endless();
        let forever = |count: usize| count == usize::MAX;
        match self {
            Self::Const(_) | Self::Key(_) => true,
            Self::Seq { repeats: n, .. }
            | Self::Ser { length: n, .. }
            | Self::Rand { repeats: n, .. }
            | Self::Xrand { repeats: n, .. }
            | Self::Wrand { repeats: n, .. }
            | Self::Shuf { repeats: n, .. }
            | Self::Slide { repeats: n, .. } => forever(*n) || self.list_items().iter().any(item),
            Self::Walk { step, items, .. } => step.endless() || items.iter().any(item),
            Self::Switch {
                items,
                which,
                single_step,
            } => match single_step {
                true => which.endless() && items.iter().all(Self::endless),
                false => which.endless() || items.iter().any(item),
            },
            Self::White { lo, hi, length }
            | Self::Exprand { lo, hi, length }
            | Self::Gauss {
                mean: lo,
                dev: hi,
                length,
            } => forever(*length) && lo.endless() && hi.endless(),
            Self::Meanrand { length, .. }
            | Self::Lprand { length, .. }
            | Self::Hprand { length, .. }
            | Self::Beta { length, .. }
            | Self::Cauchy { length, .. }
            | Self::Poisson { length, .. }
            | Self::Brown { length, .. }
            | Self::Geom { length, .. }
            | Self::Series { length, .. } => forever(*length),
            Self::Patlace { items, repeats, .. } => {
                forever(*repeats) && items.iter().any(Self::endless)
            }
            Self::Tuple { items, repeats } => forever(*repeats) || items.iter().all(Self::endless),
            Self::Clutch {
                inner: a,
                connected: b,
            }
            | Self::Prorate {
                proportion: a,
                inner: b,
            }
            | Self::Stutter { n: a, inner: b }
            | Self::Binary {
                left: a, right: b, ..
            } => a.endless() && b.endless(),
            Self::If {
                cond,
                if_true,
                if_false,
                default,
            } => cond.endless() && (default.is_some() || if_true.endless() && if_false.endless()),
            Self::ConstSum { sum, inner, .. } => sum.is_infinite() && inner.endless(),
            Self::Fin { count, inner } => forever(*count) && inner.endless(),
            Self::Filter { inner, .. }
            | Self::Drop { inner, .. }
            | Self::Clump { inner, .. }
            | Self::LinMap { inner, .. }
            | Self::UnaryTransform { inner, .. }
            | Self::Diff { inner } => inner.endless(),
            Self::Seg {
                levels, repeats, ..
            } => levels.len() == 1 || forever(*repeats),
            Self::Step { repeats, .. } | Self::Time { repeats } => forever(*repeats),
            Self::Index { index, repeats, .. } => forever(*repeats) || index.endless(),
            Self::Repeat { inner, repeats } => forever(*repeats) || item(inner),
            Self::Func { repeats, input, .. } => {
                forever(*repeats) && input.as_ref().is_none_or(|input| input.endless())
            }
        }
    }

    /// How many values a list gives before it starts over. A stream without a list
    /// starts over with every value.
    pub(crate) fn pass_len(&self) -> usize {
        let len = match self {
            Self::Seq { items, .. } | Self::Ser { items, .. } | Self::Shuf { items, .. } => {
                items.iter().map(Self::value_count).sum()
            }
            Self::Slide { len, .. } => *len,
            Self::Repeat { inner, .. } => inner.value_count(),
            _ => 1,
        };
        len.max(1)
    }

    /// How many values the stream gives as an item of a list.
    fn value_count(&self) -> usize {
        match self {
            Self::Seq { repeats, .. }
            | Self::Shuf { repeats, .. }
            | Self::Repeat { repeats, .. } => repeats.saturating_mul(self.pass_len()),
            Self::Ser { length: n, .. }
            | Self::Rand { repeats: n, .. }
            | Self::Xrand { repeats: n, .. }
            | Self::Wrand { repeats: n, .. } => *n,
            _ => 1,
        }
    }

    /// True when the stream can give one value only, as `Pseq([x], inf)` does.
    pub(crate) fn is_single(&self) -> bool {
        match self {
            Self::Const(_) => true,
            Self::Repeat { inner, .. } | Self::Fin { inner, .. } => inner.is_single(),
            _ => matches!(self.list_items(), [item] if item.is_single()),
        }
    }

    pub(crate) fn node_count_capped(&self, limit: usize) -> usize {
        self.node_count_inner(limit, 0)
    }

    fn node_count_inner(&self, limit: usize, depth: usize) -> usize {
        if depth > MAX_STREAM_DEPTH || limit == 0 {
            return limit;
        }
        let mut acc = 1usize;
        let add = |acc: &mut usize, child: &ValueStream| -> bool {
            *acc = acc.saturating_add(child.node_count_inner(limit, depth + 1));
            *acc >= limit
        };
        let add_slice = |acc: &mut usize, items: &[ValueStream]| -> bool {
            for item in items {
                if add(acc, item) {
                    return true;
                }
            }
            false
        };
        match self {
            Self::Const(v) => return v.weight_capped(limit),
            Self::Seq { items, .. }
            | Self::Ser { items, .. }
            | Self::Rand { items, .. }
            | Self::Xrand { items, .. }
            | Self::Shuf { items, .. }
            | Self::Slide { items, .. }
            | Self::Patlace { items, .. }
            | Self::Tuple { items, .. } => {
                if add_slice(&mut acc, items) {
                    return limit;
                }
            }
            Self::Wrand { items, weights, .. } => {
                acc = acc.saturating_add(weights.len());
                if acc >= limit || add_slice(&mut acc, items) {
                    return limit;
                }
            }
            Self::Walk {
                items,
                step,
                direction,
                ..
            } => {
                if add_slice(&mut acc, items) || add(&mut acc, step) || add(&mut acc, direction) {
                    return limit;
                }
            }
            Self::White { lo: a, hi: b, .. }
            | Self::Exprand { lo: a, hi: b, .. }
            | Self::Gauss {
                mean: a, dev: b, ..
            }
            | Self::Clutch {
                inner: a,
                connected: b,
            }
            | Self::Prorate {
                proportion: a,
                inner: b,
            }
            | Self::Stutter { n: a, inner: b }
            | Self::Index {
                list: a, index: b, ..
            }
            | Self::Binary {
                left: a, right: b, ..
            } => {
                if add(&mut acc, a) || add(&mut acc, b) {
                    return limit;
                }
            }
            Self::If {
                cond,
                if_true,
                if_false,
                default,
            } => {
                if let Some(d) = default {
                    acc = acc.saturating_add(d.weight_capped(limit));
                }
                if acc >= limit
                    || add(&mut acc, cond)
                    || add(&mut acc, if_true)
                    || add(&mut acc, if_false)
                {
                    return limit;
                }
            }
            Self::Switch { items, which, .. } => {
                if add_slice(&mut acc, items) || add(&mut acc, which) {
                    return limit;
                }
            }
            Self::ConstSum { inner, .. }
            | Self::Filter { inner, .. }
            | Self::Drop { inner, .. }
            | Self::Clump { inner, .. }
            | Self::Repeat { inner, .. }
            | Self::Fin { inner, .. }
            | Self::LinMap { inner, .. }
            | Self::UnaryTransform { inner, .. }
            | Self::Diff { inner } => {
                if add(&mut acc, inner) {
                    return limit;
                }
            }
            Self::Func {
                input: Some(inner), ..
            } => {
                if add(&mut acc, inner) {
                    return limit;
                }
            }
            Self::Seg { levels, durs, .. } => {
                acc = acc.saturating_add(levels.len()).saturating_add(durs.len());
            }
            Self::Step { levels, durs, .. } => {
                acc = acc.saturating_add(durs.len());
                for lv in levels {
                    acc = acc.saturating_add(lv.weight_capped(limit));
                    if acc >= limit {
                        return limit;
                    }
                }
            }
            Self::Key(k) => {
                acc = acc.saturating_add(k.len() / 64);
            }
            _ => {}
        }
        acc.min(limit)
    }

    pub(crate) fn depth_capped(&self, limit: usize) -> usize {
        if limit == 0 {
            return 0;
        }
        let sub = limit.saturating_sub(1);
        let max_slice = |items: &[ValueStream]| -> usize {
            let mut m = 0usize;
            for it in items {
                m = m.max(it.depth_capped(sub));
                if m >= sub {
                    return sub;
                }
            }
            m
        };
        let child = match self {
            Self::Seq { items, .. }
            | Self::Ser { items, .. }
            | Self::Rand { items, .. }
            | Self::Xrand { items, .. }
            | Self::Wrand { items, .. }
            | Self::Shuf { items, .. }
            | Self::Slide { items, .. }
            | Self::Patlace { items, .. }
            | Self::Tuple { items, .. } => max_slice(items),
            Self::Walk {
                items,
                step,
                direction,
                ..
            } => max_slice(items)
                .max(step.depth_capped(sub))
                .max(direction.depth_capped(sub)),
            Self::White { lo: a, hi: b, .. }
            | Self::Exprand { lo: a, hi: b, .. }
            | Self::Gauss {
                mean: a, dev: b, ..
            }
            | Self::Clutch {
                inner: a,
                connected: b,
            }
            | Self::Prorate {
                proportion: a,
                inner: b,
            }
            | Self::Stutter { n: a, inner: b }
            | Self::Index {
                list: a, index: b, ..
            }
            | Self::Binary {
                left: a, right: b, ..
            } => a.depth_capped(sub).max(b.depth_capped(sub)),
            Self::If {
                cond,
                if_true,
                if_false,
                ..
            } => cond
                .depth_capped(sub)
                .max(if_true.depth_capped(sub))
                .max(if_false.depth_capped(sub)),
            Self::Switch { items, which, .. } => max_slice(items).max(which.depth_capped(sub)),
            Self::ConstSum { inner, .. }
            | Self::Filter { inner, .. }
            | Self::Drop { inner, .. }
            | Self::Clump { inner, .. }
            | Self::Repeat { inner, .. }
            | Self::Fin { inner, .. }
            | Self::LinMap { inner, .. }
            | Self::UnaryTransform { inner, .. }
            | Self::Diff { inner } => inner.depth_capped(sub),
            Self::Func {
                input: Some(inner), ..
            } => inner.depth_capped(sub),
            _ => 0,
        };
        (1 + child).min(limit)
    }
}

pub(crate) fn charge_pat_val(val: &PatVal, budget: &mut usize) -> bool {
    let w = val.weight_capped(MAX_PAT_VAL_WEIGHT + 1);
    if w > MAX_PAT_VAL_WEIGHT
        || w > *budget
        || val.depth_capped(MAX_PAT_VAL_DEPTH + 1) > MAX_PAT_VAL_DEPTH
    {
        *budget = 0;
        return false;
    }
    *budget -= w;
    true
}

impl std::fmt::Debug for ValueStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ValueStream(..)")
    }
}

/// Stateful stream cursor created from a [`ValueStream`].
pub struct StreamCursor {
    stream: ValueStream,
    index: usize,
    sub_count: usize,
    last_pick: Option<usize>,
    brown_val: f64,
    brown_init: bool,
    walk_pos: i64,
    walk_dir: i64,
    const_accum: f64,
    const_done: bool,
    prorate_queue: Vec<f64>,
    shuffled: Vec<usize>,
    cached: Option<PatVal>,
    stutter_left: usize,
    start_beat: Option<f64>,
    /// The pattern item that a list pattern plays now.
    active_child: Option<Box<StreamCursor>>,
    children: Vec<StreamCursor>,
    which_cursor: Option<Box<StreamCursor>>,
    input_cursor: Option<Box<StreamCursor>>,
    right_cursor: Option<Box<StreamCursor>>,
}

impl StreamCursor {
    pub fn new(stream: ValueStream, rng: &mut PatRng) -> Self {
        Self::new_at_depth(stream, rng, 0)
    }

    fn new_at_depth(stream: ValueStream, rng: &mut PatRng, depth: usize) -> Self {
        if depth >= MAX_STREAM_DEPTH {
            return Self {
                stream: ValueStream::Const(PatVal::Num(0.0)),
                index: 0,
                sub_count: 0,
                last_pick: None,
                brown_val: 0.0,
                brown_init: false,
                walk_pos: 0,
                walk_dir: 1,
                const_accum: 0.0,
                const_done: false,
                prorate_queue: Vec::new(),
                shuffled: Vec::new(),
                cached: None,
                stutter_left: 0,
                start_beat: None,
                active_child: None,
                children: Vec::new(),
                which_cursor: None,
                input_cursor: None,
                right_cursor: None,
            };
        }
        let mut children = Vec::new();
        let mut which_cursor = None;
        let mut input_cursor = None;
        let mut right_cursor = None;
        let mut shuffled = Vec::new();
        let mut brown_val = 0.0;
        let mut walk_pos = 0i64;
        let child_depth = depth + 1;

        match &stream {
            ValueStream::Seq { items, .. }
            | ValueStream::Ser { items, .. }
            | ValueStream::Rand { items, .. }
            | ValueStream::Xrand { items, .. }
            | ValueStream::Wrand { items, .. }
            | ValueStream::Slide { items, .. }
            | ValueStream::Patlace { items, .. }
            | ValueStream::Tuple { items, .. } => {
                children = items
                    .iter()
                    .cloned()
                    .map(|s| StreamCursor::new_at_depth(s, rng, child_depth))
                    .collect();
            }
            ValueStream::Walk {
                items,
                step,
                direction,
                start,
            } => {
                children = items
                    .iter()
                    .cloned()
                    .map(|s| StreamCursor::new_at_depth(s, rng, child_depth))
                    .collect();
                input_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**step).clone(),
                    rng,
                    child_depth,
                )));
                right_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**direction).clone(),
                    rng,
                    child_depth,
                )));
                walk_pos = *start as i64;
            }
            ValueStream::Clutch { inner, connected } => {
                input_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**inner).clone(),
                    rng,
                    child_depth,
                )));
                which_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**connected).clone(),
                    rng,
                    child_depth,
                )));
            }
            ValueStream::If {
                cond,
                if_true,
                if_false,
                ..
            } => {
                which_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**cond).clone(),
                    rng,
                    child_depth,
                )));
                input_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**if_true).clone(),
                    rng,
                    child_depth,
                )));
                right_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**if_false).clone(),
                    rng,
                    child_depth,
                )));
            }
            ValueStream::Prorate { proportion, inner } => {
                input_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**inner).clone(),
                    rng,
                    child_depth,
                )));
                which_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**proportion).clone(),
                    rng,
                    child_depth,
                )));
            }
            ValueStream::Shuf { items, .. } => {
                children = items
                    .iter()
                    .cloned()
                    .map(|s| StreamCursor::new_at_depth(s, rng, child_depth))
                    .collect();
                shuffled = (0..items.len()).collect();
                shuffle_indices(&mut shuffled, rng);
            }
            ValueStream::Brown { lo, hi, .. } => {
                let (a, b) = if lo.is_finite() && hi.is_finite() {
                    (lo.min(*hi), lo.max(*hi))
                } else {
                    (0.0, 0.0)
                };
                brown_val = rng.range(a, b);
            }
            ValueStream::White { lo, hi, .. } | ValueStream::Exprand { lo, hi, .. } => {
                input_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**lo).clone(),
                    rng,
                    child_depth,
                )));
                right_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**hi).clone(),
                    rng,
                    child_depth,
                )));
            }
            ValueStream::Gauss { mean, dev, .. } => {
                input_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**mean).clone(),
                    rng,
                    child_depth,
                )));
                right_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**dev).clone(),
                    rng,
                    child_depth,
                )));
            }
            ValueStream::Stutter { n, inner } => {
                which_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**n).clone(),
                    rng,
                    child_depth,
                )));
                input_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**inner).clone(),
                    rng,
                    child_depth,
                )));
            }
            ValueStream::Clump { inner, .. }
            | ValueStream::Repeat { inner, .. }
            | ValueStream::Fin { inner, .. }
            | ValueStream::ConstSum { inner, .. }
            | ValueStream::Filter { inner, .. }
            | ValueStream::Drop { inner, .. }
            | ValueStream::LinMap { inner, .. }
            | ValueStream::UnaryTransform { inner, .. }
            | ValueStream::Diff { inner } => {
                input_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**inner).clone(),
                    rng,
                    child_depth,
                )));
            }
            ValueStream::Switch { items, which, .. } => {
                children = items
                    .iter()
                    .cloned()
                    .map(|s| StreamCursor::new_at_depth(s, rng, child_depth))
                    .collect();
                which_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**which).clone(),
                    rng,
                    child_depth,
                )));
            }
            ValueStream::Index { list, index, .. } => {
                input_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**list).clone(),
                    rng,
                    child_depth,
                )));
                which_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**index).clone(),
                    rng,
                    child_depth,
                )));
            }
            ValueStream::Func {
                input: Some(inp), ..
            } => {
                input_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**inp).clone(),
                    rng,
                    child_depth,
                )));
            }
            ValueStream::Binary { left, right, .. } => {
                input_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**left).clone(),
                    rng,
                    child_depth,
                )));
                right_cursor = Some(Box::new(StreamCursor::new_at_depth(
                    (**right).clone(),
                    rng,
                    child_depth,
                )));
            }
            _ => {}
        }

        Self {
            stream,
            index: 0,
            sub_count: 0,
            last_pick: None,
            brown_val,
            brown_init: false,
            walk_pos,
            walk_dir: 1,
            const_accum: 0.0,
            const_done: false,
            prorate_queue: Vec::new(),
            shuffled,
            cached: None,
            stutter_left: 0,
            start_beat: None,
            active_child: None,
            children,
            which_cursor,
            input_cursor,
            right_cursor,
        }
    }

    /// Pull the next value from this stream given the current `event` map and beat `time`.
    pub fn next(
        &mut self,
        event: &HashMap<String, PatVal>,
        beat_time: f64,
        rng: &mut PatRng,
    ) -> Option<PatVal> {
        let mut budget = MAX_CURSOR_STEPS;
        self.next_budgeted(event, beat_time, rng, &mut budget)
    }

    fn rebuild_cursor(stream: &ValueStream, rng: &mut PatRng, budget: &mut usize) -> Option<Self> {
        let cost = stream.node_count_capped((*budget).saturating_add(1));
        if cost > *budget {
            *budget = 0;
            return None;
        }
        *budget -= cost;
        Some(Self::new_at_depth(stream.clone(), rng, 0))
    }

    /// Play the items of a list pattern as `embedInStream` does. A value plays once,
    /// and a pattern plays to its end before the list chooses the next item.
    fn next_embedded(
        &mut self,
        event: &HashMap<String, PatVal>,
        beat_time: f64,
        rng: &mut PatRng,
        budget: &mut usize,
    ) -> Option<PatVal> {
        // An item can be an empty pattern, so a list of only such items has to end.
        for _ in 0..self.stream.list_items().len() + 4 {
            if let Some(child) = &mut self.active_child {
                if let Some(v) = child.next_budgeted(event, beat_time, rng, budget) {
                    return Some(v);
                }
                self.active_child = None;
            }
            let slot = self.next_slot(event, beat_time, rng, budget)?;
            let item = self.stream.list_items().get(slot)?;
            if matches!(item, ValueStream::Const(_) | ValueStream::Key(_)) {
                return self
                    .children
                    .get_mut(slot)?
                    .next_budgeted(event, beat_time, rng, budget);
            }
            self.active_child = Some(Box::new(Self::rebuild_cursor(item, rng, budget)?));
        }
        None
    }

    /// Choose the list item that plays next. `None` ends the pattern.
    fn next_slot(
        &mut self,
        event: &HashMap<String, PatVal>,
        beat_time: f64,
        rng: &mut PatRng,
        budget: &mut usize,
    ) -> Option<usize> {
        let len = self.stream.list_items().len();
        if len == 0 {
            return None;
        }
        let slot = match &self.stream {
            ValueStream::Seq {
                repeats, offset, ..
            } => {
                if self.index >= repeats.saturating_mul(len) {
                    return None;
                }
                self.index.wrapping_add(*offset) % len
            }
            ValueStream::Ser { length, offset, .. } => {
                if self.index >= *length {
                    return None;
                }
                self.index.wrapping_add(*offset) % len
            }
            ValueStream::Rand { repeats, .. } => {
                if self.index >= *repeats {
                    return None;
                }
                rng.index(len)
            }
            ValueStream::Xrand { repeats, .. } => {
                if self.index >= *repeats {
                    return None;
                }
                let pick = match self.last_pick {
                    _ if len == 1 => 0,
                    Some(last) => {
                        let p = rng.index(len - 1);
                        p + usize::from(p >= last)
                    }
                    None => rng.index(len),
                };
                self.last_pick = Some(pick);
                pick
            }
            ValueStream::Wrand {
                weights, repeats, ..
            } => {
                if self.index >= *repeats {
                    return None;
                }
                let total: f64 = weights.iter().copied().filter(|w| *w > 0.0).sum();
                let mut target = rng.unit() * total.max(1e-9);
                let mut pick = len - 1;
                for (i, w) in weights.iter().enumerate() {
                    let w = w.max(0.0);
                    if target <= w {
                        pick = i.min(len - 1);
                        break;
                    }
                    target -= w;
                }
                pick
            }
            ValueStream::Shuf { repeats, .. } => {
                if self.index >= repeats.saturating_mul(len) {
                    return None;
                }
                self.shuffled[self.index % len]
            }
            ValueStream::Slide {
                repeats,
                len: window,
                step,
                start,
                wrap_at_end,
                ..
            } => {
                if *window == 0 || self.index >= repeats.saturating_mul(*window) {
                    return None;
                }
                let at = (*start as i128)
                    .saturating_add(((self.index / window) as i128).saturating_mul(*step as i128))
                    .saturating_add((self.index % window) as i128);
                if *wrap_at_end {
                    at.rem_euclid(len as i128) as usize
                } else {
                    usize::try_from(at).ok().filter(|slot| *slot < len)?
                }
            }
            ValueStream::Walk { .. } => {
                if self.index == 0 {
                    self.walk_dir = self.next_direction(event, beat_time, rng, budget);
                }
                let step = self
                    .input_cursor
                    .as_mut()?
                    .next_budgeted(event, beat_time, rng, budget)?
                    .as_f64()?
                    .round() as i64;
                let at = self.walk_pos;
                let mut next = at.saturating_add(step.saturating_mul(self.walk_dir));
                if usize::try_from(next).map_or(true, |next| next >= len) {
                    self.walk_dir = self.next_direction(event, beat_time, rng, budget);
                    next = at.saturating_add(step.saturating_mul(self.walk_dir));
                }
                self.walk_pos = next.rem_euclid(len as i64);
                usize::try_from(at).ok()?
            }
            ValueStream::Switch { .. } => {
                let which = self
                    .which_cursor
                    .as_mut()?
                    .next_budgeted(event, beat_time, rng, budget)?
                    .as_f64()?;
                wrap_index_f64(which, len)
            }
            _ => return None,
        };
        self.index += 1;
        Some(slot)
    }

    /// The way `Pwalk` goes next. It goes forward unless its pattern says otherwise.
    fn next_direction(
        &mut self,
        event: &HashMap<String, PatVal>,
        beat_time: f64,
        rng: &mut PatRng,
        budget: &mut usize,
    ) -> i64 {
        self.right_cursor
            .as_mut()
            .and_then(|c| c.next_budgeted(event, beat_time, rng, budget))
            .and_then(|v| v.as_f64())
            .map_or(1, |direction| direction.round() as i64)
    }

    pub(crate) fn next_budgeted(
        &mut self,
        event: &HashMap<String, PatVal>,
        beat_time: f64,
        rng: &mut PatRng,
        budget: &mut usize,
    ) -> Option<PatVal> {
        if *budget == 0 {
            return None;
        }
        *budget -= 1;
        match &self.stream {
            ValueStream::Const(v) => {
                if !charge_pat_val(v, budget) {
                    return None;
                }
                Some(v.clone())
            }
            ValueStream::Key(k) => {
                let v = event_value(event, k)?;
                charge_pat_val(&v, budget).then(|| v.into_owned())
            }
            ValueStream::Seq { .. }
            | ValueStream::Ser { .. }
            | ValueStream::Rand { .. }
            | ValueStream::Xrand { .. }
            | ValueStream::Wrand { .. }
            | ValueStream::Shuf { .. }
            | ValueStream::Slide { .. }
            | ValueStream::Walk { .. }
            | ValueStream::Switch {
                single_step: false, ..
            } => self.next_embedded(event, beat_time, rng, budget),
            ValueStream::Switch { .. } => {
                let slot = self.next_slot(event, beat_time, rng, budget)?;
                self.children
                    .get_mut(slot)?
                    .next_budgeted(event, beat_time, rng, budget)
            }
            ValueStream::White { length, .. } => {
                if *length != usize::MAX && self.index >= *length {
                    return None;
                }
                let lo = self
                    .input_cursor
                    .as_mut()
                    .and_then(|c| c.next_budgeted(event, beat_time, rng, budget))?
                    .as_f64()?;
                let hi = self
                    .right_cursor
                    .as_mut()
                    .and_then(|c| c.next_budgeted(event, beat_time, rng, budget))?
                    .as_f64()?;
                self.index += 1;
                Some(PatVal::Num(rng.range(lo, hi)))
            }
            ValueStream::Exprand { length, .. } => {
                if *length != usize::MAX && self.index >= *length {
                    return None;
                }
                let lo = self
                    .input_cursor
                    .as_mut()
                    .and_then(|c| c.next_budgeted(event, beat_time, rng, budget))?
                    .as_f64()?;
                let hi = self
                    .right_cursor
                    .as_mut()
                    .and_then(|c| c.next_budgeted(event, beat_time, rng, budget))?
                    .as_f64()?;
                self.index += 1;
                let val = if lo > 0.0 && hi > 0.0 {
                    lo * libm::pow(hi / lo, rng.unit())
                } else if lo < 0.0 && hi < 0.0 {
                    -((-lo) * libm::pow((-hi) / (-lo), rng.unit()))
                } else {
                    rng.range(lo, hi)
                };
                Some(PatVal::Num(val))
            }
            ValueStream::Gauss { length, .. } => {
                if *length != usize::MAX && self.index >= *length {
                    return None;
                }
                let mean = self
                    .input_cursor
                    .as_mut()
                    .and_then(|c| c.next_budgeted(event, beat_time, rng, budget))?
                    .as_f64()?;
                let dev = self
                    .right_cursor
                    .as_mut()
                    .and_then(|c| c.next_budgeted(event, beat_time, rng, budget))?
                    .as_f64()?
                    .abs();
                self.index += 1;
                let u1 = rng.unit().clamp(1e-12, 1.0 - 1e-12);
                let u2 = rng.unit();
                let z = (-2.0 * libm::log(u1)).sqrt() * libm::cos(std::f64::consts::TAU * u2);
                Some(PatVal::Num(mean + dev * z))
            }
            ValueStream::Meanrand { lo, hi, length } => {
                if *length != usize::MAX && self.index >= *length {
                    return None;
                }
                self.index += 1;
                let u = 0.5 * (rng.unit() + rng.unit());
                Some(PatVal::Num(lo + (hi - lo) * u))
            }
            ValueStream::Lprand { lo, hi, length } => {
                if *length != usize::MAX && self.index >= *length {
                    return None;
                }
                self.index += 1;
                let u = rng.unit().min(rng.unit());
                Some(PatVal::Num(lo + (hi - lo) * u))
            }
            ValueStream::Hprand { lo, hi, length } => {
                if *length != usize::MAX && self.index >= *length {
                    return None;
                }
                self.index += 1;
                let u = rng.unit().max(rng.unit());
                Some(PatVal::Num(lo + (hi - lo) * u))
            }
            ValueStream::Beta {
                lo,
                hi,
                prob1,
                prob2,
                length,
            } => {
                if *length != usize::MAX && self.index >= *length {
                    return None;
                }
                self.index += 1;
                // Johnk's exact Beta(a, b) sampler (matches SC's Pbeta).
                let a = prob1.max(1e-4);
                let b = prob2.max(1e-4);
                let inv_a = 1.0 / a;
                let inv_b = 1.0 / b;
                let mut u = 0.5;
                for _ in 0..64 {
                    let r1 = rng.unit().clamp(1e-9, 1.0 - 1e-9);
                    let r2 = rng.unit().clamp(1e-9, 1.0 - 1e-9);
                    let x = libm::pow(r1, inv_a);
                    let y = libm::pow(r2, inv_b);
                    let sum = x + y;
                    if sum <= 1.0 && sum > 0.0 {
                        u = x / sum;
                        break;
                    }
                }
                Some(PatVal::Num(lo + (hi - lo) * u.clamp(0.0, 1.0)))
            }
            ValueStream::Cauchy {
                mean,
                spread,
                length,
            } => {
                if *length != usize::MAX && self.index >= *length {
                    return None;
                }
                self.index += 1;
                let u = rng.unit().clamp(1e-4, 1.0 - 1e-4);
                let sp = spread.abs();
                if !mean.is_finite() || !sp.is_finite() {
                    return Some(PatVal::Num(0.0));
                }
                let lo = mean - sp * 50.0;
                let hi = mean + sp * 50.0;
                if !lo.is_finite() || !hi.is_finite() || lo > hi {
                    return Some(PatVal::Num(*mean));
                }
                let val = mean + sp * libm::tan(std::f64::consts::PI * (u - 0.5));
                Some(PatVal::Num(if val.is_finite() {
                    val.clamp(lo, hi)
                } else {
                    *mean
                }))
            }
            ValueStream::Poisson { mean, length } => {
                if *length != usize::MAX && self.index >= *length {
                    return None;
                }
                self.index += 1;
                let l = libm::exp(-mean.clamp(0.0, 50.0));
                let mut k = 0usize;
                let mut p = 1.0;
                while p > l && k < 256 {
                    k += 1;
                    p *= rng.unit().max(1e-12);
                }
                Some(PatVal::Num(k.saturating_sub(1) as f64))
            }
            ValueStream::Patlace {
                items,
                repeats,
                offset,
            } => {
                if items.is_empty() {
                    return None;
                }
                let n = items.len();
                let limit = if *repeats == usize::MAX {
                    usize::MAX
                } else {
                    repeats.saturating_mul(n)
                };
                for _ in 0..n {
                    if self.index >= limit {
                        return None;
                    }
                    let slot = (self.index.wrapping_add(*offset)) % n;
                    self.index += 1;
                    if let Some(v) =
                        self.children[slot].next_budgeted(event, beat_time, rng, budget)
                    {
                        return Some(v);
                    }
                }
                None
            }
            ValueStream::Clutch { .. } => {
                let conn = self
                    .which_cursor
                    .as_mut()?
                    .next_budgeted(event, beat_time, rng, budget)?
                    .as_f64()
                    .unwrap_or(1.0);
                if self.cached.is_none() || conn != 0.0 {
                    let next_v = self
                        .input_cursor
                        .as_mut()?
                        .next_budgeted(event, beat_time, rng, budget)?;
                    self.cached = Some(next_v);
                }
                let v = self.cached.as_ref()?;
                if !charge_pat_val(v, budget) {
                    return None;
                }
                Some(v.clone())
            }
            ValueStream::If { default, .. } => {
                let cond_v = self
                    .which_cursor
                    .as_mut()?
                    .next_budgeted(event, beat_time, rng, budget)?;
                let truthy = match &cond_v {
                    rest if rest.is_rest() => false,
                    PatVal::Num(n) => *n != 0.0,
                    PatVal::Sym(s) => s != "false" && s != "nil",
                    PatVal::Array(a) => !a.is_empty(),
                    PatVal::Rest(_) | PatVal::Nil => false,
                    PatVal::Scale(_) | PatVal::Tuning(_) => true,
                };
                let branch = if truthy {
                    self.input_cursor
                        .as_mut()
                        .and_then(|c| c.next_budgeted(event, beat_time, rng, budget))
                } else {
                    self.right_cursor
                        .as_mut()
                        .and_then(|c| c.next_budgeted(event, beat_time, rng, budget))
                };
                if let Some(v) = branch {
                    Some(v)
                } else if let Some(d) = default {
                    charge_pat_val(d, budget).then(|| d.clone())
                } else {
                    None
                }
            }
            ValueStream::ConstSum { sum, tolerance, .. } => {
                if self.const_done {
                    return None;
                }
                let next_v = self
                    .input_cursor
                    .as_mut()?
                    .next_budgeted(event, beat_time, rng, budget)?;
                let x = next_v.as_f64().unwrap_or(0.0).max(0.0);
                let rem = *sum - self.const_accum;
                if rem <= 0.0 {
                    return None;
                }
                if x + *tolerance >= rem {
                    self.const_done = true;
                    self.const_accum = *sum;
                    Some(PatVal::Num(rem))
                } else {
                    self.const_accum += x;
                    Some(PatVal::Num(x))
                }
            }
            ValueStream::Prorate { .. } => {
                if let Some(v) = self.prorate_queue.pop() {
                    return Some(PatVal::Num(v));
                }
                let prop = self
                    .which_cursor
                    .as_mut()?
                    .next_budgeted(event, beat_time, rng, budget)?;
                let val = self
                    .input_cursor
                    .as_mut()?
                    .next_budgeted(event, beat_time, rng, budget)?
                    .as_f64()?;
                let parts: Vec<f64> = match prop {
                    PatVal::Array(items) => {
                        let mut ps: Vec<f64> = items
                            .iter()
                            .filter_map(PatVal::as_f64)
                            .map(|p| (p * val).max(1e-4))
                            .collect();
                        if ps.is_empty() {
                            ps.push(val.max(1e-4));
                        }
                        ps
                    }
                    other => {
                        let p = other.as_f64().unwrap_or(0.5).clamp(0.01, 0.99);
                        vec![p * val, (1.0 - p) * val]
                    }
                };
                // Push in reverse so `pop()` yields in order.
                for &part in parts.iter().rev() {
                    self.prorate_queue.push(part);
                }
                self.prorate_queue.pop().map(PatVal::Num)
            }
            ValueStream::Filter {
                predicate, invert, ..
            } => {
                for _ in 0..64 {
                    let v = self
                        .input_cursor
                        .as_mut()?
                        .next_budgeted(event, beat_time, rng, budget)?;
                    let keep = predicate(event, Some(&v), rng, budget)
                        .as_f64()
                        .unwrap_or(0.0)
                        != 0.0;
                    if keep != *invert {
                        return Some(v);
                    }
                }
                None
            }
            ValueStream::Drop { count, .. } => {
                while self.sub_count < *count {
                    if *budget == 0 {
                        return None;
                    }
                    self.input_cursor
                        .as_mut()?
                        .next_budgeted(event, beat_time, rng, budget)?;
                    self.sub_count += 1;
                }
                self.input_cursor
                    .as_mut()?
                    .next_budgeted(event, beat_time, rng, budget)
            }
            ValueStream::Brown {
                lo,
                hi,
                step,
                length,
            } => {
                if *length != usize::MAX && self.index >= *length {
                    return None;
                }
                let (a, b) = if lo.is_finite() && hi.is_finite() {
                    (lo.min(*hi), lo.max(*hi))
                } else {
                    (0.0, 0.0)
                };
                if self.brown_init {
                    let st = if step.is_finite() { *step } else { 0.0 };
                    let delta = rng.range(-st, st);
                    let next = self.brown_val + delta;
                    self.brown_val = if next.is_finite() {
                        next.clamp(a, b)
                    } else {
                        a
                    };
                } else {
                    self.brown_init = true;
                }
                self.index += 1;
                Some(PatVal::Num(self.brown_val))
            }
            ValueStream::Geom {
                start,
                grow,
                length,
            } => {
                if *length != usize::MAX && self.index >= *length {
                    return None;
                }
                let val = start * libm::pow(*grow, self.index.min(64) as f64);
                self.index += 1;
                Some(PatVal::Num(val))
            }
            ValueStream::Series {
                start,
                step,
                length,
            } => {
                if *length != usize::MAX && self.index >= *length {
                    return None;
                }
                let val = start + step * self.index as f64;
                self.index += 1;
                Some(PatVal::Num(val))
            }
            ValueStream::Seg {
                levels,
                durs,
                repeats,
                exp_curve,
            } => {
                // A number as the levels, as in `Pseg(60, 4)`, is a constant without an end.
                if let [level] = levels[..]
                    && durs.iter().any(|d| *d > 0.0)
                {
                    return Some(PatVal::Num(level));
                }
                let seg_count = levels.len().saturating_sub(1);
                let t = beat_in_pass(&mut self.start_beat, beat_time, durs, seg_count, *repeats)?;
                let mut acc = 0.0;
                for i in 0..seg_count {
                    let dur = durs[i % durs.len()].max(0.0);
                    let l0 = levels[i % levels.len()];
                    let l1 = levels[(i + 1) % levels.len()];
                    if t < acc + dur {
                        let frac = ((t - acc) / dur).clamp(0.0, 1.0);
                        let val = if *exp_curve && l0 > 0.0 && l1 > 0.0 {
                            l0 * libm::pow(l1 / l0, frac)
                        } else {
                            l0 + (l1 - l0) * frac
                        };
                        return Some(PatVal::Num(val));
                    }
                    acc += dur;
                }
                Some(PatVal::Num(*levels.last().unwrap_or(&0.0)))
            }
            ValueStream::Step {
                levels,
                durs,
                repeats,
            } => {
                let t = beat_in_pass(
                    &mut self.start_beat,
                    beat_time,
                    durs,
                    levels.len(),
                    *repeats,
                )?;
                let mut end = 0.0;
                for (i, level) in levels.iter().enumerate() {
                    end += durs[i % durs.len()].max(0.0);
                    // The last level also takes what rounding leaves over.
                    if t < end || i + 1 == levels.len() {
                        return charge_pat_val(level, budget).then(|| level.clone());
                    }
                }
                None
            }
            ValueStream::Stutter { .. } => {
                while self.stutter_left == 0 {
                    if *budget == 0 {
                        return None;
                    }
                    let count = self
                        .which_cursor
                        .as_mut()
                        .and_then(|c| c.next_budgeted(event, beat_time, rng, budget))
                        .and_then(|v| v.as_f64())
                        .map(|n| n.round().clamp(0.0, 64.0) as usize)?;
                    self.cached = self
                        .input_cursor
                        .as_mut()
                        .and_then(|c| c.next_budgeted(event, beat_time, rng, budget));
                    self.cached.as_ref()?;
                    self.stutter_left = count;
                }
                let v = self.cached.as_ref()?;
                if !charge_pat_val(v, budget) {
                    return None;
                }
                self.stutter_left -= 1;
                Some(v.clone())
            }
            ValueStream::Clump { n, .. } => {
                let n = (*n).min(256);
                let mut group = Vec::with_capacity(n);
                let mut weight = 1usize;
                for _ in 0..n {
                    if let Some(v) = self
                        .input_cursor
                        .as_mut()
                        .and_then(|c| c.next_budgeted(event, beat_time, rng, budget))
                    {
                        let w = v.weight_capped(MAX_PAT_VAL_WEIGHT + 1);
                        if weight.saturating_add(w) > MAX_PAT_VAL_WEIGHT
                            || v.depth_capped(MAX_PAT_VAL_DEPTH) >= MAX_PAT_VAL_DEPTH
                        {
                            *budget = 0;
                            return None;
                        }
                        weight += w;
                        group.push(v);
                    } else {
                        break;
                    }
                }
                if group.is_empty() {
                    None
                } else {
                    Some(PatVal::Array(group))
                }
            }
            ValueStream::Tuple { items, repeats } => {
                if self.children.is_empty() || (*repeats != usize::MAX && self.index >= *repeats) {
                    return None;
                }
                let mut rebuilt = false;
                loop {
                    if *budget == 0 {
                        return None;
                    }
                    let mut vals = Vec::with_capacity(self.children.len());
                    let mut weight = 1usize;
                    let mut complete = true;
                    for c in &mut self.children {
                        if let Some(v) = c.next_budgeted(event, beat_time, rng, budget) {
                            let w = v.weight_capped(MAX_PAT_VAL_WEIGHT + 1);
                            if weight.saturating_add(w) > MAX_PAT_VAL_WEIGHT
                                || v.depth_capped(MAX_PAT_VAL_DEPTH) >= MAX_PAT_VAL_DEPTH
                            {
                                *budget = 0;
                                return None;
                            }
                            weight += w;
                            vals.push(v);
                        } else {
                            complete = false;
                            break;
                        }
                    }
                    if complete {
                        return Some(PatVal::Array(vals));
                    }
                    if rebuilt {
                        return None;
                    }
                    self.index += 1;
                    if *repeats != usize::MAX && self.index >= *repeats {
                        return None;
                    }
                    let mut fresh = Vec::with_capacity(items.len());
                    for s in items {
                        fresh.push(Self::rebuild_cursor(s, rng, budget)?);
                    }
                    self.children = fresh;
                    rebuilt = true;
                }
            }
            ValueStream::Index {
                list,
                index,
                repeats,
            } => {
                let mut attempts = 0usize;
                loop {
                    if self.sub_count >= *repeats || attempts >= 8 {
                        return None;
                    }
                    attempts += 1;
                    let idx_opt = self
                        .which_cursor
                        .as_mut()
                        .and_then(|c| c.next_budgeted(event, beat_time, rng, budget));
                    let Some(idx_val) = idx_opt else {
                        self.sub_count += 1;
                        if self.sub_count >= *repeats {
                            return None;
                        }
                        self.which_cursor =
                            Some(Box::new(Self::rebuild_cursor(index, rng, budget)?));
                        self.input_cursor =
                            Some(Box::new(Self::rebuild_cursor(list, rng, budget)?));
                        continue;
                    };
                    let list_val = match self
                        .input_cursor
                        .as_mut()
                        .and_then(|c| c.next_budgeted(event, beat_time, rng, budget))
                    {
                        Some(v) => v,
                        None => {
                            self.input_cursor =
                                Some(Box::new(Self::rebuild_cursor(list, rng, budget)?));
                            self.input_cursor
                                .as_mut()
                                .and_then(|c| c.next_budgeted(event, beat_time, rng, budget))?
                        }
                    };
                    let Some(i_f) = idx_val.as_f64() else {
                        return Some(idx_val);
                    };
                    return match list_val {
                        PatVal::Array(xs) if xs.is_empty() => None,
                        PatVal::Array(xs) => {
                            let elem = &xs[wrap_index_f64(i_f, xs.len())];
                            if !charge_pat_val(elem, budget) {
                                return None;
                            }
                            Some(elem.clone())
                        }
                        other => Some(other),
                    };
                }
            }
            ValueStream::Repeat { inner, repeats } => {
                if self.sub_count >= *repeats {
                    return None;
                }
                if let Some(v) = self
                    .input_cursor
                    .as_mut()
                    .and_then(|c| c.next_budgeted(event, beat_time, rng, budget))
                {
                    // A value is a whole pass. A pattern has more to give.
                    if matches!(**inner, ValueStream::Const(_)) {
                        self.sub_count += 1;
                    }
                    return Some(v);
                }
                self.sub_count += 1;
                if self.sub_count >= *repeats {
                    return None;
                }
                // Guard against empty inner streams (e.g. `Pn(Pseq([], 1))`): if a fresh
                // cursor immediately yields `None`, terminate instead of looping forever.
                let mut fresh = Self::rebuild_cursor(inner, rng, budget)?;
                let first = fresh.next_budgeted(event, beat_time, rng, budget)?;
                self.input_cursor = Some(Box::new(fresh));
                Some(first)
            }
            ValueStream::Fin { count, .. } => {
                if self.sub_count >= *count {
                    return None;
                }
                let val = self
                    .input_cursor
                    .as_mut()
                    .and_then(|c| c.next_budgeted(event, beat_time, rng, budget))?;
                self.sub_count += 1;
                Some(val)
            }
            ValueStream::Func { func, repeats, .. } => {
                if *repeats != usize::MAX && self.index >= *repeats {
                    return None;
                }
                let arg = if let Some(inp) = &mut self.input_cursor {
                    Some(inp.next_budgeted(event, beat_time, rng, budget)?)
                } else {
                    None
                };
                self.index += 1;
                let out = func(event, arg.as_ref(), rng, budget);
                if !charge_pat_val(&out, budget) {
                    return None;
                }
                Some(out)
            }
            ValueStream::LinMap {
                srclo,
                srchi,
                dstlo,
                dsthi,
                src_exp,
                dst_exp,
                ..
            } => {
                let v = self
                    .input_cursor
                    .as_mut()?
                    .next_budgeted(event, beat_time, rng, budget)?;
                let map_scalar = |x: f64| -> f64 {
                    let norm = if *src_exp && *srclo > 0.0 && *srchi > 0.0 && x > 0.0 {
                        let denom = libm::log(*srchi / *srclo);
                        if denom.abs() > 1e-12 {
                            (libm::log(x / *srclo) / denom).clamp(0.0, 1.0)
                        } else {
                            0.0
                        }
                    } else {
                        let span = srchi - srclo;
                        if span.abs() > 1e-12 {
                            ((x - srclo) / span).clamp(0.0, 1.0)
                        } else {
                            0.0
                        }
                    };
                    if *dst_exp && *dstlo > 0.0 && *dsthi > 0.0 {
                        dstlo * libm::pow(dsthi / dstlo, norm)
                    } else {
                        dstlo + norm * (dsthi - dstlo)
                    }
                };
                Some(map_pat_val_unary(&v, map_scalar))
            }
            ValueStream::Binary { op, .. } => {
                let lv = self
                    .input_cursor
                    .as_mut()?
                    .next_budgeted(event, beat_time, rng, budget)?;
                let rv = self
                    .right_cursor
                    .as_mut()?
                    .next_budgeted(event, beat_time, rng, budget)?;
                let op = *op;
                let mut weight = 0usize;
                map_pat_val_binary(
                    &lv,
                    &rv,
                    |a, b| apply_stream_bin_op(op, a, b),
                    budget,
                    &mut weight,
                    0,
                )
            }
            ValueStream::UnaryTransform { kind, .. } => {
                let v = self
                    .input_cursor
                    .as_mut()?
                    .next_budgeted(event, beat_time, rng, budget)?;
                let kind = *kind;
                Some(map_pat_val_unary(&v, |x| apply_stream_unary_op(kind, x)))
            }
            ValueStream::Diff { .. } => {
                let cur = self.input_cursor.as_mut()?;
                if !self.brown_init {
                    let first = cur
                        .next_budgeted(event, beat_time, rng, budget)?
                        .as_f64()
                        .unwrap_or(0.0);
                    let second = cur
                        .next_budgeted(event, beat_time, rng, budget)?
                        .as_f64()
                        .unwrap_or(first);
                    self.brown_init = true;
                    self.brown_val = second;
                    Some(PatVal::Num(second - first))
                } else {
                    let next_v = cur
                        .next_budgeted(event, beat_time, rng, budget)?
                        .as_f64()
                        .unwrap_or(0.0);
                    let diff = next_v - self.brown_val;
                    self.brown_val = next_v;
                    Some(PatVal::Num(diff))
                }
            }
            ValueStream::Time { repeats } => {
                if *repeats != usize::MAX && self.index >= *repeats {
                    return None;
                }
                self.index += 1;
                let start = *self.start_beat.get_or_insert(beat_time);
                Some(PatVal::Num(beat_time - start))
            }
        }
    }
}

fn apply_stream_bin_op(op: StreamBinOp, a: f64, b: f64) -> f64 {
    let out = match op {
        StreamBinOp::Add => a + b,
        StreamBinOp::Sub => a - b,
        StreamBinOp::Mul => a * b,
        StreamBinOp::Div if b.abs() > 1e-12 => a / b,
        StreamBinOp::Div => 0.0,
        StreamBinOp::Mod if b.abs() > 1e-12 => a.rem_euclid(b),
        StreamBinOp::Mod => 0.0,
        StreamBinOp::Pow => libm::pow(a, b),
        StreamBinOp::Lt => f64::from(a < b),
        StreamBinOp::Le => f64::from(a <= b),
        StreamBinOp::Gt => f64::from(a > b),
        StreamBinOp::Ge => f64::from(a >= b),
        StreamBinOp::Eq => f64::from((a - b).abs() < 1e-12),
        StreamBinOp::Neq => f64::from((a - b).abs() >= 1e-12),
    };
    if out.is_finite() { out } else { 0.0 }
}

fn apply_stream_unary_op(kind: UnaryStreamOp, x: f64) -> f64 {
    let out = match kind {
        UnaryStreamOp::MidiCps => crate::units::midi_cps(x),
        UnaryStreamOp::CpsMidi => crate::units::cps_midi(x),
        UnaryStreamOp::DbAmp => crate::units::db_amp(x),
        UnaryStreamOp::AmpDb => crate::units::amp_db(x),
        UnaryStreamOp::MidiRatio => crate::units::midi_ratio(x),
        UnaryStreamOp::CpsOct => crate::units::cps_oct(x),
        UnaryStreamOp::OctCps => crate::units::oct_cps(x),
        UnaryStreamOp::Neg => -x,
        UnaryStreamOp::Abs => x.abs(),
        UnaryStreamOp::Floor => x.floor(),
        UnaryStreamOp::Ceil => x.ceil(),
        UnaryStreamOp::Round(step) => {
            if step.abs() > 1e-12 {
                (x / step).round() * step
            } else {
                x.round()
            }
        }
        UnaryStreamOp::Clip(lo, hi) => {
            let (a, b) = (lo.min(hi), lo.max(hi));
            if a.is_nan() || b.is_nan() {
                x
            } else {
                x.clamp(a, b)
            }
        }
        UnaryStreamOp::Wrap(lo, hi) => {
            let (a, b) = (lo.min(hi), lo.max(hi));
            let range = b - a;
            if range > 1e-12 {
                a + (x - a).rem_euclid(range)
            } else {
                a
            }
        }
        UnaryStreamOp::Fold(lo, hi) => {
            let (a, b) = (lo.min(hi), lo.max(hi));
            let range = b - a;
            if range > 1e-12 {
                let p = (x - a).rem_euclid(2.0 * range);
                if p <= range { a + p } else { b - (p - range) }
            } else {
                a
            }
        }
    };
    if out.is_finite() { out } else { 0.0 }
}

fn map_pat_val_unary(val: &PatVal, f: impl Fn(f64) -> f64 + Copy) -> PatVal {
    match val {
        PatVal::Rest(d) => PatVal::Rest(f(*d)),
        PatVal::Nil => PatVal::Nil,
        PatVal::Sym(s) => PatVal::Sym(s.clone()),
        PatVal::Num(x) => PatVal::Num(f(*x)),
        PatVal::Array(items) => {
            PatVal::Array(items.iter().map(|it| map_pat_val_unary(it, f)).collect())
        }
        PatVal::Scale(sc) => PatVal::Scale(sc.clone()),
        PatVal::Tuning(t) => PatVal::Tuning(t.clone()),
    }
}

fn map_pat_val_binary(
    lv: &PatVal,
    rv: &PatVal,
    f: impl Fn(f64, f64) -> f64 + Copy,
    budget: &mut usize,
    weight: &mut usize,
    depth: usize,
) -> Option<PatVal> {
    if depth > MAX_PAT_VAL_DEPTH || *budget == 0 || *weight >= MAX_PAT_VAL_WEIGHT {
        *budget = 0;
        return None;
    }
    *budget -= 1;
    *weight += 1;
    match (lv, rv) {
        // `Rest(1) * 2` is a rest of two beats.
        (PatVal::Rest(a), PatVal::Rest(b) | PatVal::Num(b)) | (PatVal::Num(a), PatVal::Rest(b)) => {
            Some(PatVal::Rest(f(*a, *b)))
        }
        (v, _) | (_, v) if v.is_rest() || *v == PatVal::Nil => Some(v.clone()),
        (PatVal::Array(la), PatVal::Array(ra)) => {
            if la.is_empty() || ra.is_empty() {
                return Some(PatVal::Array(Vec::new()));
            }
            let len = la.len().max(ra.len());
            let mut out = Vec::with_capacity(len.min(MAX_PAT_VAL_WEIGHT));
            for i in 0..len {
                out.push(map_pat_val_binary(
                    &la[i % la.len()],
                    &ra[i % ra.len()],
                    f,
                    budget,
                    weight,
                    depth + 1,
                )?);
            }
            Some(PatVal::Array(out))
        }
        (PatVal::Array(la), right) => {
            let mut out = Vec::with_capacity(la.len().min(MAX_PAT_VAL_WEIGHT));
            for item in la {
                out.push(map_pat_val_binary(
                    item,
                    right,
                    f,
                    budget,
                    weight,
                    depth + 1,
                )?);
            }
            Some(PatVal::Array(out))
        }
        (left, PatVal::Array(ra)) => {
            let mut out = Vec::with_capacity(ra.len().min(MAX_PAT_VAL_WEIGHT));
            for item in ra {
                out.push(map_pat_val_binary(
                    left,
                    item,
                    f,
                    budget,
                    weight,
                    depth + 1,
                )?);
            }
            Some(PatVal::Array(out))
        }
        (PatVal::Num(a), PatVal::Num(b)) => Some(PatVal::Num(f(*a, *b))),
        _ => {
            let a = lv.as_f64().unwrap_or(0.0);
            let b = rv.as_f64().unwrap_or(0.0);
            Some(PatVal::Num(f(a, b)))
        }
    }
}

fn shuffle_indices(indices: &mut [usize], rng: &mut PatRng) {
    for i in (1..indices.len()).rev() {
        let j = (rng.unit() * (i + 1) as f64) as usize % (i + 1);
        indices.swap(i, j);
    }
}

/// Keys that give an event its pitch, the strongest first.
pub(crate) const PITCH_KEYS: [&str; 4] = ["freq", "midinote", "note", "degree"];

/// True for an event that plays nothing: any of its values is a rest,
/// or its pitch or its length is `nil`.
pub(crate) fn event_is_rest(event: &HashMap<String, PatVal>) -> bool {
    event.values().any(PatVal::is_rest)
        || PITCH_KEYS
            .iter()
            .chain(&["dur"])
            .any(|k| event.get(*k) == Some(&PatVal::Nil))
}

/// The list index that `raw` stands for when an index past either end wraps around.
pub(crate) fn wrap_index_f64(raw: f64, len: usize) -> usize {
    if len == 0 || !raw.is_finite() {
        return 0;
    }
    (raw.clamp(-1e15, 1e15) as i64).rem_euclid(len as i64) as usize
}

/// The beat inside the current pass of `Pseg` or `Pstep`. `None` after the last pass,
/// and for a pass that takes no time.
fn beat_in_pass(
    start: &mut Option<f64>,
    beat_time: f64,
    durs: &[f64],
    segments: usize,
    repeats: usize,
) -> Option<f64> {
    if durs.is_empty() {
        return None;
    }
    let pass: f64 = (0..segments).map(|i| durs[i % durs.len()].max(0.0)).sum();
    if pass <= 0.0 {
        return None;
    }
    let beat = (beat_time - *start.get_or_insert(beat_time)).max(0.0);
    (beat < pass * repeats as f64).then(|| beat.rem_euclid(pass))
}

/// Resolve the full SuperCollider `Event` pitch hierarchy into one or more frequencies (Hz)
/// and corresponding MIDI notes.
///
/// Follows SuperCollider's standard precedence:
/// `freq` > `midinote` > `note` > `degree` (through `\scale`, `\mtranspose`,
/// `\root`, `\octave`, `\ctranspose`, `\harmonic`, `\detune`).
pub fn resolve_event_pitches(event: &HashMap<String, PatVal>) -> Vec<(f64, f64)> {
    let sanitize_pair = |hz: f64, midi: f64| -> (f64, f64) {
        let clean_hz = if hz.is_finite() {
            hz.clamp(1.0, 24_000.0)
        } else {
            440.0
        };
        let clean_midi = if midi.is_finite() {
            midi.clamp(-128.0, 256.0)
        } else {
            crate::units::cps_midi(clean_hz)
        };
        (clean_hz, clean_midi)
    };
    let detune = event.get("detune").and_then(PatVal::as_f64).unwrap_or(0.0);
    let harmonic = event
        .get("harmonic")
        .and_then(PatVal::as_f64)
        .unwrap_or(1.0)
        .max(0.01);

    // 1. Explicit `\freq`
    if let Some(fv) = event.get("freq") {
        let freqs = fv.as_num_list();
        if !freqs.is_empty() {
            return freqs
                .into_iter()
                .map(|f| {
                    let hz = (f * harmonic + detune).max(1.0);
                    let midi = crate::units::cps_midi(hz);
                    sanitize_pair(hz, midi)
                })
                .collect();
        }
    }

    let ctranspose = event
        .get("ctranspose")
        .and_then(PatVal::as_f64)
        .unwrap_or(0.0);
    let root = event.get("root").and_then(PatVal::as_f64).unwrap_or(0.0);
    let octave = event.get("octave").and_then(PatVal::as_f64).unwrap_or(5.0);

    // 2. Explicit `\midinote`
    if let Some(mv) = event.get("midinote") {
        let notes = mv.as_num_list();
        if !notes.is_empty() {
            return notes
                .into_iter()
                .map(|m| {
                    let midi = m + ctranspose;
                    let hz = (crate::units::midi_cps(midi) * harmonic + detune).max(1.0);
                    sanitize_pair(hz, midi)
                })
                .collect();
        }
    }

    let gtranspose = event
        .get("gtranspose")
        .and_then(PatVal::as_f64)
        .unwrap_or(0.0);
    let steps_per_octave = event
        .get("stepsPerOctave")
        .and_then(PatVal::as_f64)
        .filter(|x| x.is_finite() && *x > 0.0);
    let tuning_override = match event.get("tuning") {
        Some(PatVal::Tuning(t)) => Some((**t).clone()),
        Some(PatVal::Sym(name)) => Some(ScTuning::from_name(name)),
        _ => None,
    };

    // 3. Explicit `\note` (steps above octave * octave_semitones)
    if let Some(nv) = event.get("note") {
        let notes = nv.as_num_list();
        if !notes.is_empty() {
            return notes
                .into_iter()
                .map(|n| {
                    let step = n + root + gtranspose;
                    let (semi, oct_semi) = if let Some(ref t) = tuning_override {
                        let len = t.semitones.len().max(1) as f64;
                        let oct_shift = (step / len).floor();
                        let rem = step - oct_shift * len;
                        (
                            oct_shift * t.octave_semitones() + t.step_to_semitone(rem),
                            t.octave_semitones(),
                        )
                    } else if let Some(spo) = steps_per_octave {
                        (step * (12.0 / spo), 12.0)
                    } else {
                        (step, 12.0)
                    };
                    let midi = 60.0 + (octave - 5.0) * oct_semi + semi + ctranspose;
                    let hz = (crate::units::midi_cps(midi) * harmonic + detune).max(1.0);
                    sanitize_pair(hz, midi)
                })
                .collect();
        }
    }

    // 4. `\degree` through `\scale` (+ optional `\tuning` / `\stepsPerOctave`) + `\mtranspose`
    let mut degrees = event.get("degree").map_or(Vec::new(), PatVal::as_num_list);
    if degrees.is_empty() {
        degrees.push(0.0);
    }
    let mtranspose = event
        .get("mtranspose")
        .and_then(PatVal::as_f64)
        .unwrap_or(0.0);
    let mut scale = match event.get("scale") {
        Some(PatVal::Scale(sc)) => (**sc).clone(),
        Some(PatVal::Array(arr)) => {
            let degs: Vec<f64> = arr.iter().filter_map(PatVal::as_f64).collect();
            ScScale::new(degs, steps_per_octave.unwrap_or(12.0), None)
        }
        Some(PatVal::Sym(name)) => ScScale::from_name(name),
        _ => ScScale::from_name("major"),
    };
    if let Some(t) = tuning_override {
        scale.pitches_per_octave = t.semitones.len().max(1) as f64;
        scale.tuning = t;
    } else if let Some(spo) = steps_per_octave
        && !matches!(event.get("scale"), Some(PatVal::Scale(_)))
    {
        scale.pitches_per_octave = spo;
        scale.tuning = ScTuning::et(spo.round().clamp(1.0, 120.0) as usize);
    }
    let oct_semi = scale.tuning.octave_semitones();
    let root_semi = (root + gtranspose) * (oct_semi / scale.pitches_per_octave.max(1.0));
    degrees
        .into_iter()
        .map(|deg| {
            let semi = scale.degree_to_semitone(deg + mtranspose);
            let midi = 60.0 + (octave - 5.0) * oct_semi + semi + root_semi + ctranspose;
            let hz = (crate::units::midi_cps(midi) * harmonic + detune).max(1.0);
            sanitize_pair(hz, midi)
        })
        .collect()
}

/// `\amp` and `\legato` of an event that does not set them.
const DEFAULT_AMP: f64 = 0.1;
pub(crate) const DEFAULT_LEGATO: f64 = 0.8;
/// The level of a note relative to an event without `\amp`, which plays at the level of its
/// SynthDef.
const LEVEL_KEY: &str = "__level";

fn db_level(db: f64) -> f64 {
    crate::units::db_amp(db.clamp(-160.0, 24.0))
}

/// The value of a key of an event. A key that the event does not set has its default.
pub(crate) fn event_value<'a>(
    event: &'a HashMap<String, PatVal>,
    key: &str,
) -> Option<Cow<'a, PatVal>> {
    match event.get(key) {
        Some(value) => Some(Cow::Borrowed(value)),
        None => event_default(event, key).map(Cow::Owned),
    }
}

fn event_default(event: &HashMap<String, PatVal>, key: &str) -> Option<PatVal> {
    let num = |key: &str| event.get(key).and_then(PatVal::as_f64);
    // The pitch without the keys that act on it after `key`, because they act when it plays.
    let pitch = |later: &[&str], from_pair: &dyn Fn((f64, f64)) -> f64| {
        let mut event = event.clone();
        event.retain(|key, _| !later.contains(&key.as_str()));
        let pairs = resolve_event_pitches(&event).into_iter();
        let mut values: Vec<PatVal> = pairs.map(|p| PatVal::Num(from_pair(p))).collect();
        match values.len() {
            1 => values.remove(0),
            _ => PatVal::Array(values),
        }
    };
    let level = |level: f64| level * DEFAULT_AMP;
    Some(match key {
        "degree" | "mtranspose" | "gtranspose" | "ctranspose" | "root" | "detune" | "pan"
        | "strum" | "lag" | "timingOffset" | "out" | "chan" => PatVal::Num(0.0),
        "dur" | "stretch" | "harmonic" => PatVal::Num(1.0),
        "octave" => PatVal::Num(5.0),
        "stepsPerOctave" => PatVal::Num(12.0),
        "legato" => PatVal::Num(DEFAULT_LEGATO),
        "sustain" => PatVal::Num(event_dur(event) * num("legato").unwrap_or(DEFAULT_LEGATO)),
        "amp" => match (event.get("db"), event.get(LEVEL_KEY)) {
            (Some(db), _) => map_pat_val_unary(db, db_level),
            (None, Some(own)) => map_pat_val_unary(own, level),
            (None, None) => PatVal::Num(DEFAULT_AMP),
        },
        "db" => map_pat_val_unary(event.get(LEVEL_KEY).unwrap_or(&PatVal::Num(1.0)), |own| {
            crate::units::amp_db(level(own))
        }),
        "freq" => pitch(&["harmonic", "detune"], &|(hz, _)| hz),
        "midinote" => pitch(&["freq", "ctranspose"], &|(_, midi)| midi),
        "note" => {
            let steps = num("stepsPerOctave").filter(|n| *n > 0.0).unwrap_or(12.0);
            let later = [
                "freq",
                "midinote",
                "octave",
                "root",
                "gtranspose",
                "ctranspose",
                "tuning",
            ];
            pitch(&later, &|(_, midi)| (midi - 60.0) * steps / 12.0)
        }
        _ => return None,
    })
}

/// Change a key of an event as `Padd` and `Pmul` do.
pub(crate) fn change_event_key(
    event: &mut HashMap<String, PatVal>,
    key: &str,
    op: StreamBinOp,
    by: &PatVal,
) {
    let Some(old) = event_value(event, key) else {
        event.insert(key.to_owned(), by.clone());
        return;
    };
    let mut budget = MAX_PAT_VAL_WEIGHT;
    let apply = |a, b| apply_stream_bin_op(op, a, b);
    let new = map_pat_val_binary(&old, by, apply, &mut budget, &mut 0, 0).unwrap_or(PatVal::Nil);
    let relative = |amp: f64| amp / DEFAULT_AMP;
    let (key, new) = match key {
        "amp" if !event.contains_key("amp") && !event.contains_key("db") => {
            (LEVEL_KEY, map_pat_val_unary(&new, relative))
        }
        "db" if !event.contains_key("amp") && !event.contains_key("db") => (
            LEVEL_KEY,
            map_pat_val_unary(&new, |db| relative(db_level(db))),
        ),
        _ => (key, new),
    };
    event.insert(key.to_owned(), new);
}

/// Ordered key/stream pairs of a `Pbind`, `Pmono`, `PmonoArtic`, or `Pbindef`.
#[derive(Clone, Debug, Default)]
pub struct EventPatternSpec {
    pub pairs: Vec<(String, ValueStream)>,
    pub mono: bool,
    pub articulate: bool,
}

impl EventPatternSpec {
    pub fn new(pairs: Vec<(String, ValueStream)>) -> Self {
        Self {
            pairs,
            mono: false,
            articulate: false,
        }
    }

    pub(crate) fn stream_node_count_capped(&self, limit: usize) -> usize {
        let mut total = 0usize;
        for (k, s) in &self.pairs {
            total = total
                .saturating_add(1)
                .saturating_add(k.len() / 64)
                .saturating_add(s.node_count_capped(limit));
            if total >= limit {
                return limit;
            }
        }
        total
    }
}

/// One materialized musical event produced by unrolling an [`EventPatternSpec`].
#[derive(Clone, Debug)]
pub struct MaterializedEvent {
    pub start_beat: f64,
    pub dur_beats: f64,
    pub instrument: String,
    pub event_type: String,
    pub is_rest: bool,
    pub freq_hz: f64,
    pub midi_note: f64,
    pub amp: f64,
    /// True when the event explicitly specified `\amp` or `\db` (not a rest or default).
    pub explicit_amp: bool,
    /// True when the event explicitly specified `\freq`, `\midinote`, `\note`, or `\degree`.
    pub explicit_pitch: bool,
    pub pan: Option<f64>,
    pub legato: Option<f64>,
    pub lpf: Option<f64>,
    pub lpq: Option<f64>,
    /// MIDI channel, counted from 0 as in sclang.
    pub midi_chan: Option<f64>,
    pub midi_port: Option<String>,
    pub osc_host: Option<String>,
    pub osc_port: Option<u16>,
    pub osc_path: Option<String>,
    pub mono: bool,
    pub retrigger: bool,
    pub extra_params: Vec<(String, f64)>,
}

impl Default for MaterializedEvent {
    fn default() -> Self {
        Self {
            start_beat: 0.0,
            dur_beats: 1.0,
            instrument: "default".to_owned(),
            event_type: "note".to_owned(),
            is_rest: false,
            freq_hz: 440.0,
            midi_note: 60.0,
            amp: 0.5,
            explicit_amp: false,
            explicit_pitch: false,
            pan: None,
            legato: None,
            lpf: None,
            lpq: None,
            midi_chan: None,
            midi_port: None,
            osc_host: None,
            osc_port: None,
            osc_path: None,
            mono: false,
            retrigger: true,
            extra_params: Vec::new(),
        }
    }
}

/// Unroll the first `target_beats` of a `Pbind`. Also returns the beat that it ends at.
pub fn materialize_event_pattern(
    spec: &EventPatternSpec,
    target_beats: f64,
    rng: &mut PatRng,
) -> (Vec<MaterializedEvent>, f64) {
    let pattern = Arc::new(EventPattern::Limit {
        count: None,
        beats: Some(target_beats),
        quant: None,
        inner: Arc::new(EventPattern::Bind(spec.clone())),
    });
    let lane = crate::event_tree::unroll(&pattern, &JitState::default(), rng)
        .into_iter()
        .flatten()
        .next();
    lane.map_or((Vec::new(), 0.25), |lane| (lane.notes, lane.beats))
}

/// The beats from an event to the next one, as its own keys give them.
pub(crate) fn event_dur(event: &HashMap<String, PatVal>) -> f64 {
    let stretch = event
        .get("stretch")
        .and_then(PatVal::as_f64)
        .filter(|s| *s > 0.0)
        .unwrap_or(1.0);
    let dur = match event.get("dur") {
        Some(PatVal::Nil) => Some(REST_BEATS),
        dur => dur.and_then(PatVal::as_f64),
    }
    .filter(|d| *d > 0.0)
    .unwrap_or(1.0);
    (dur * stretch).max(1e-4)
}

/// Add what one event plays to `out`: a rest, or a note for each voice of its chord.
/// No note lasts longer than `room` beats.
pub(crate) fn push_event_notes(
    ev_map: &HashMap<String, PatVal>,
    beat: f64,
    room: f64,
    out: &mut Vec<MaterializedEvent>,
) {
    let dur = event_dur(ev_map);
    let clipped_dur = dur.min(room);

    let event_type = match ev_map.get("type") {
        Some(PatVal::Sym(s)) => s.clone(),
        _ => "note".to_owned(),
    };
    let instrument = match ev_map.get("instrument") {
        Some(PatVal::Sym(s)) => s.clone(),
        _ => "default".to_owned(),
    };

    let is_rest = event_is_rest(ev_map);

    let val_f64_at = |v: &PatVal, idx: usize| -> Option<f64> {
        match v {
            PatVal::Array(items) if !items.is_empty() => items[idx % items.len()].as_f64(),
            other => other.as_f64(),
        }
    };
    let val_len = |v: &PatVal| -> usize {
        match v {
            PatVal::Array(items) if !items.is_empty() => items.len(),
            _ => 1,
        }
    };

    let explicit_amp_val = ev_map
        .get("amp")
        .and_then(PatVal::as_f64)
        .or_else(|| ev_map.get("db").and_then(PatVal::as_f64).map(db_level))
        .filter(|a| a.is_finite());
    let explicit_pitch = PITCH_KEYS.iter().any(|k| ev_map.contains_key(*k));
    let explicit_amp = !is_rest && explicit_amp_val.is_some();
    let amp = explicit_amp_val.unwrap_or(0.5);
    let pan = ev_map.get("pan").and_then(PatVal::as_f64);
    let legato = ev_map.get("legato").and_then(PatVal::as_f64).or_else(|| {
        ev_map
            .get("sustain")
            .and_then(PatVal::as_f64)
            .map(|sus| (sus / dur).clamp(0.005, 16.0))
    });
    let lpf = ev_map
        .get("cutoff")
        .or_else(|| ev_map.get("lpf"))
        .or_else(|| ev_map.get("ffreq"))
        .and_then(PatVal::as_f64);
    let lpq = ev_map
        .get("rq")
        .and_then(PatVal::as_f64)
        .filter(|r| r.abs() > 1e-6)
        .map(|r| 1.0 / r);
    // `\midichan` is the control of Rustel, which counts from 1.
    let midi_chan = ev_map
        .get("chan")
        .and_then(PatVal::as_f64)
        .or_else(|| Some(ev_map.get("midichan")?.as_f64()? - 1.0));
    let midi_port = match ev_map.get("midiout") {
        Some(PatVal::Sym(s)) => Some(s.clone()),
        _ => None,
    };
    let strum = ev_map.get("strum").and_then(PatVal::as_f64).unwrap_or(0.0);
    let timing_offset = ev_map
        .get("timingOffset")
        .and_then(PatVal::as_f64)
        .unwrap_or(0.0);
    let lag = ev_map.get("lag").and_then(PatVal::as_f64).unwrap_or(0.0);
    let time_shift = (timing_offset + lag).max(0.0);

    let is_extra_key = |k: &str| {
        !k.starts_with("__")
            && !matches!(
                k,
                "instrument"
                    | "type"
                    | "dur"
                    | "stretch"
                    | "legato"
                    | "sustain"
                    | "amp"
                    | "db"
                    | "freq"
                    | "midinote"
                    | "note"
                    | "degree"
                    | "scale"
                    | "root"
                    | "octave"
                    | "mtranspose"
                    | "ctranspose"
                    | "detune"
                    | "harmonic"
                    | "strum"
                    | "lag"
                    | "timingOffset"
                    | "midiout"
            )
    };

    let mut extra_params = Vec::new();
    for (k, v) in ev_map {
        if is_extra_key(k.as_str())
            && let Some(num) = v.as_f64()
        {
            extra_params.push((k.clone(), num));
        }
    }
    extra_params.sort_by(|a, b| a.0.cmp(&b.0));

    if is_rest {
        out.push(MaterializedEvent {
            start_beat: beat,
            dur_beats: clipped_dur,
            instrument,
            event_type,
            is_rest: true,
            freq_hz: 440.0,
            midi_note: 69.0,
            amp: 0.0,
            explicit_amp: false,
            explicit_pitch: false,
            pan,
            legato,
            lpf,
            lpq,
            midi_chan,
            midi_port,
            extra_params,
            ..MaterializedEvent::default()
        });
    } else {
        let pitches = resolve_event_pitches(ev_map);
        let mut voice_count = pitches.len();
        for k in [
            "pan", "amp", "db", LEVEL_KEY, "legato", "sustain", "cutoff", "lpf", "ffreq", "rq",
        ] {
            if let Some(v) = ev_map.get(k) {
                voice_count = voice_count.max(val_len(v));
            }
        }
        for (k, v) in ev_map {
            if is_extra_key(k.as_str()) {
                voice_count = voice_count.max(val_len(v));
            }
        }
        voice_count = voice_count.clamp(1, 16);
        for chord_idx in 0..voice_count {
            let (freq_hz, midi_note) = pitches[chord_idx % pitches.len()];
            let offset = (chord_idx as f64) * strum.max(0.0) + time_shift;
            if offset >= room {
                continue;
            }
            let note_dur = (clipped_dur - offset).max(0.02);
            let amp_i = ev_map
                .get("amp")
                .and_then(|v| val_f64_at(v, chord_idx))
                .or_else(|| {
                    ev_map
                        .get("db")
                        .and_then(|v| val_f64_at(v, chord_idx))
                        .map(db_level)
                })
                .filter(|a| a.is_finite())
                .unwrap_or_else(|| {
                    let level = ev_map.get(LEVEL_KEY).filter(|_| !explicit_amp);
                    amp * level.and_then(|v| val_f64_at(v, chord_idx)).unwrap_or(1.0)
                });
            let pan_i = ev_map.get("pan").and_then(|v| val_f64_at(v, chord_idx));
            let legato_i = ev_map
                .get("legato")
                .and_then(|v| val_f64_at(v, chord_idx))
                .or_else(|| {
                    ev_map
                        .get("sustain")
                        .and_then(|v| val_f64_at(v, chord_idx))
                        .map(|sus| (sus / dur).clamp(0.005, 16.0))
                });
            let lpf_i = ev_map
                .get("cutoff")
                .or_else(|| ev_map.get("lpf"))
                .or_else(|| ev_map.get("ffreq"))
                .and_then(|v| val_f64_at(v, chord_idx));
            let lpq_i = ev_map
                .get("rq")
                .and_then(|v| val_f64_at(v, chord_idx))
                .filter(|r| r.abs() > 1e-6)
                .map(|r| 1.0 / r);
            let extra_i = if voice_count == 1 {
                extra_params.clone()
            } else {
                let mut ep = Vec::with_capacity(extra_params.len());
                for (k, v) in ev_map {
                    if is_extra_key(k.as_str())
                        && let Some(num) = val_f64_at(v, chord_idx)
                    {
                        ep.push((k.clone(), num));
                    }
                }
                ep.sort_by(|a, b| a.0.cmp(&b.0));
                ep
            };
            out.push(MaterializedEvent {
                start_beat: beat + offset,
                dur_beats: note_dur,
                instrument: instrument.clone(),
                event_type: event_type.clone(),
                is_rest: false,
                freq_hz,
                midi_note,
                amp: amp_i,
                explicit_amp,
                explicit_pitch,
                pan: pan_i,
                legato: legato_i,
                lpf: lpf_i,
                lpq: lpq_i,
                midi_chan,
                midi_port: midi_port.clone(),
                extra_params: extra_i,
                ..MaterializedEvent::default()
            });
        }
    }
}

/// Convert materialized SuperCollider events into a `rustel_core::Pattern`
/// scheduled over `loop_beats` (at 4 beats per default Rustel cycle),
/// optionally clamping playback to a single finite pass (`[0, loop_beats)`).
pub fn events_to_rustel_pattern_with_finite<F>(
    events: &[MaterializedEvent],
    loop_beats: f64,
    beat_offset: f64,
    finite: bool,
    mut build_controls: F,
) -> Pattern
where
    F: FnMut(&MaterializedEvent) -> Option<OrderedMap>,
{
    if events.is_empty() || !loop_beats.is_finite() || loop_beats <= 0.0 {
        return rustel_core::silence();
    }

    // Group events by chord voice index so simultaneous strummed/chorded notes stack cleanly.
    let mut tracks: Vec<Vec<&MaterializedEvent>> = Vec::new();
    for ev in events {
        let placed = tracks.iter_mut().find(|track| {
            track
                .last()
                .is_none_or(|prev| prev.start_beat + prev.dur_beats <= ev.start_beat + 1e-5)
        });
        if let Some(track) = placed {
            track.push(ev);
        } else {
            tracks.push(vec![ev]);
        }
    }

    let mut lane_patterns = Vec::with_capacity(tracks.len());
    for track in tracks {
        let mut slices: Vec<(Fraction, Pattern)> = Vec::new();
        let mut cursor = 0.0;
        for ev in track {
            let gap = ev.start_beat - cursor;
            if gap > 1e-5 {
                slices.push((fraction_from_f64(gap), rustel_core::silence()));
            }
            let pat = if ev.is_rest {
                rustel_core::silence()
            } else if let Some(map) = build_controls(ev) {
                rustel_core::pure(Value::Object(map))
            } else {
                rustel_core::silence()
            };
            slices.push((fraction_from_f64(ev.dur_beats.max(1e-4)), pat));
            cursor = ev.start_beat + ev.dur_beats;
        }
        let tail = loop_beats - cursor;
        if tail > 1e-5 {
            slices.push((fraction_from_f64(tail), rustel_core::silence()));
        }
        if !slices.is_empty() {
            lane_patterns.push(rustel_core::combinators::time_cat(&slices));
        }
    }

    let mut combined = match lane_patterns.len() {
        0 => rustel_core::silence(),
        1 => lane_patterns.remove(0),
        _ => rustel_core::stack(lane_patterns),
    };

    // Scale loop_beats onto Rustel's 4-beat cycle (0.5 cps = 120 BPM = 2 beats/sec)
    // using exact rational ticks (`384 / round(loop_beats * 96)`) so long loops
    // (40, 60, 140 beats) never drift against other lanes.
    let loop_ticks = (loop_beats * 96.0).round().clamp(1.0, 96.0 * 1024.0) as i128;
    if loop_ticks != 384 {
        combined = combined.fast(Fraction::new(384, loop_ticks));
    }

    // Apply `Ptpar` beat offset if present using exact 1/384-cycle ticks (1 cycle = 4 beats).
    let shift_ticks = if beat_offset.is_finite() && beat_offset.abs() > 1e-5 {
        let ticks = (beat_offset * 96.0)
            .round()
            .clamp(-(96.0 * 1_048_576.0), 96.0 * 1_048_576.0) as i128;
        if ticks != 0 {
            combined = combined.late(Fraction::new(ticks, 384));
        }
        ticks
    } else {
        0
    };

    // A pattern has no notes before its start, and one that ends has none after its last
    // event, so it must not repeat as a cyclic pattern does.
    if finite || shift_ticks > 0 {
        let start_cycle = Fraction::new(shift_ticks.max(0), 384);
        let end_cycle = Fraction::new(loop_ticks.saturating_add(shift_ticks).max(1), 384);
        combined = combined.filter_haps(move |hap| {
            let begin = hap.whole_or_part().begin;
            begin >= start_cycle && (!finite || begin < end_cycle)
        });
    }

    combined
}

/// Quantize a beat duration onto a bounded 1/96-beat rational grid so random
/// durations (`Pwhite(0.1, 0.4)`) never blow up `Fraction` denominators in `time_cat`.
pub fn fraction_from_f64(value: f64) -> Fraction {
    if !value.is_finite() || value <= 0.0 {
        return Fraction::new(1, 96);
    }
    let ticks = (value * 96.0).round().clamp(1.0, 96.0 * 1024.0) as i128;
    Fraction::new(ticks, 96)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_pitch_hierarchy_resolves_scale_root_octave_transpose_and_detune() {
        let mut ev = HashMap::new();
        ev.insert("degree".to_owned(), PatVal::Num(2.0));
        ev.insert("scale".to_owned(), PatVal::Sym("minor".to_owned()));
        ev.insert("root".to_owned(), PatVal::Num(2.0)); // D minor
        ev.insert("octave".to_owned(), PatVal::Num(5.0)); // C4 = 60
        ev.insert("ctranspose".to_owned(), PatVal::Num(12.0)); // +1 oct
        // degree 2 in minor = +3 semitones -> 60 + 3 + 2 + 12 = MIDI 77 (F5)
        let pitches = resolve_event_pitches(&ev);
        assert_eq!(pitches.len(), 1);
        assert!((pitches[0].1 - 77.0).abs() < 1e-6);
    }

    #[test]
    fn pkey_and_pfuncn_evaluate_dynamically_per_event() {
        let dur_stream = ValueStream::Seq {
            items: vec![
                ValueStream::Const(PatVal::Num(1.0)),
                ValueStream::Const(PatVal::Num(0.25)),
            ],
            repeats: usize::MAX,
            offset: 0,
        };
        let bend_stream = ValueStream::Func {
            func: Arc::new(|_ev, input, _rng, _budget| {
                let d = input.and_then(PatVal::as_f64).unwrap_or(1.0);
                PatVal::Num(if d < 0.5 { 0.4 } else { 1.0 })
            }),
            repeats: usize::MAX,
            input: Some(Box::new(ValueStream::Key("dur".to_owned()))),
        };
        let spec = EventPatternSpec::new(vec![
            ("dur".to_owned(), dur_stream),
            ("bend".to_owned(), bend_stream),
        ]);
        let mut rng = PatRng::new(42);
        let (events, _) = materialize_event_pattern(&spec, 2.5, &mut rng);
        assert!(events.len() >= 3);
        let b0 = events[0]
            .extra_params
            .iter()
            .find(|(k, _)| k == "bend")
            .unwrap()
            .1;
        let b1 = events[1]
            .extra_params
            .iter()
            .find(|(k, _)| k == "bend")
            .unwrap()
            .1;
        assert!((b0 - 1.0).abs() < 1e-6, "dur=1.0 -> bend=1.0, got {b0}");
        assert!((b1 - 0.4).abs() < 1e-6, "dur=0.25 -> bend=0.4, got {b1}");
    }

    #[test]
    fn pchain_and_pbrown_and_pseg_and_pstep_work() {
        let base = EventPatternSpec::new(vec![
            ("dur".to_owned(), ValueStream::Const(PatVal::Num(0.5))),
            (
                "midinote".to_owned(),
                ValueStream::Brown {
                    lo: 48.0,
                    hi: 72.0,
                    step: 3.0,
                    length: usize::MAX,
                },
            ),
        ]);
        let over = EventPatternSpec::new(vec![(
            "amp".to_owned(),
            ValueStream::Seg {
                levels: vec![0.1, 0.9],
                durs: vec![2.0],
                repeats: usize::MAX,
                exp_curve: false,
            },
        )]);
        let chained = Arc::new(EventPattern::Limit {
            count: None,
            beats: Some(2.0),
            quant: None,
            inner: Arc::new(EventPattern::Chain {
                base: Arc::new(EventPattern::Bind(base)),
                over: Arc::new(EventPattern::Bind(over)),
            }),
        });
        let mut rng = PatRng::new(7);
        let lanes = crate::event_tree::unroll(&chained, &JitState::default(), &mut rng);
        let events = &lanes.unwrap()[0].notes;
        assert_eq!(events.len(), 4);
        assert!(events[0].amp < events[3].amp);
        for ev in events {
            assert!((48.0..=72.0).contains(&ev.midi_note));
        }
    }

    #[test]
    fn pbind_multichannel_expands_pan_amp_and_extra_params_across_voices() {
        let spec = EventPatternSpec::new(vec![
            ("dur".to_owned(), ValueStream::Const(PatVal::Num(1.0))),
            (
                "degree".to_owned(),
                ValueStream::Const(PatVal::Array(vec![
                    PatVal::Num(0.0),
                    PatVal::Num(4.0),
                    PatVal::Num(7.0),
                ])),
            ),
            (
                "pan".to_owned(),
                ValueStream::Const(PatVal::Array(vec![
                    PatVal::Num(-0.8),
                    PatVal::Num(0.0),
                    PatVal::Num(0.8),
                ])),
            ),
            (
                "amp".to_owned(),
                ValueStream::Const(PatVal::Array(vec![
                    PatVal::Num(0.3),
                    PatVal::Num(0.2),
                    PatVal::Num(0.1),
                ])),
            ),
            (
                "cut".to_owned(),
                ValueStream::Const(PatVal::Array(vec![PatVal::Num(500.0), PatVal::Num(2000.0)])),
            ),
        ]);
        let mut rng = PatRng::new(11);
        let (events, _) = materialize_event_pattern(&spec, 1.0, &mut rng);
        assert_eq!(events.len(), 3);
        assert!((events[0].pan.unwrap() - (-0.8)).abs() < 1e-6);
        assert!((events[1].pan.unwrap() - 0.0).abs() < 1e-6);
        assert!((events[2].pan.unwrap() - 0.8).abs() < 1e-6);
        assert!((events[0].amp - 0.3).abs() < 1e-6);
        assert!((events[2].amp - 0.1).abs() < 1e-6);
        let cut_of = |e: &MaterializedEvent| {
            e.extra_params
                .iter()
                .find(|(k, _)| k == "cut")
                .map(|(_, v)| *v)
                .unwrap()
        };
        assert!((cut_of(&events[0]) - 500.0).abs() < 1e-6);
        assert!((cut_of(&events[1]) - 2000.0).abs() < 1e-6);
        assert!((cut_of(&events[2]) - 500.0).abs() < 1e-6);
    }
}
