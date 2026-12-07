//! Native SuperCollider UGen graph IR, DAG-preserving KabelSalat lowering,
//! and allocation-free DSP processor.

use std::collections::HashMap;
use std::f64::consts::TAU;

use rustel_kabel::GraphBuilder;

/// Maximum nodes in a single compiled `SynthGraph`.
pub const MAX_GRAPH_NODES: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rate {
    Scalar,
    Control,
    Audio,
}

#[derive(Clone, Debug, PartialEq)]
pub enum EnvShape {
    Perc {
        attack: f64,
        release: f64,
    },
    Adsr {
        attack: f64,
        decay: f64,
        sustain: f64,
        release: f64,
    },
    Asr {
        attack: f64,
        sustain: f64,
        release: f64,
    },
    Linen {
        attack: f64,
        sustain: f64,
        release: f64,
    },
    /// General breakpoint envelope `Env(levels, times)`.
    Segments {
        levels: Vec<f64>,
        times: Vec<f64>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum UgenOp {
    Const(f64),
    Freq,
    Gate,
    Param {
        name: String,
        default: f64,
    },
    Add(usize, usize),
    Sub(usize, usize),
    Mul(usize, usize),
    Div(usize, usize),
    Pow(usize, usize),
    Neg(usize),
    MidiCps(usize),
    MidiRatio(usize),
    DbAmp(usize),
    Sign(usize),
    Atan(usize),
    Distort(usize),
    Fold(usize, usize),
    Clip(usize, usize),
    Range {
        input: usize,
        lo: usize,
        hi: usize,
        exp: bool,
    },
    LinExp {
        input: usize,
        srclo: usize,
        srchi: usize,
        dstlo: usize,
        dsthi: usize,
    },
    SinOsc {
        freq: usize,
        phase: usize,
    },
    Saw {
        freq: usize,
    },
    Pulse {
        freq: usize,
        width: usize,
    },
    LfTri {
        freq: usize,
    },
    WhiteNoise,
    PinkNoise,
    BrownNoise,
    Dust {
        density: usize,
    },
    Impulse {
        freq: usize,
    },
    PulseDivider {
        trig: usize,
        div: usize,
        start: usize,
    },
    Decay2 {
        input: usize,
        attack: usize,
        decay: usize,
    },
    Line {
        start: usize,
        end: usize,
        dur: usize,
        exp: bool,
    },
    LfNoise {
        freq: usize,
    },
    Lpf {
        input: usize,
        freq: usize,
    },
    Hpf {
        input: usize,
        freq: usize,
    },
    Bpf {
        input: usize,
        freq: usize,
        rq: usize,
    },
    Rlpf {
        input: usize,
        freq: usize,
        rq: usize,
    },
    Rhpf {
        input: usize,
        freq: usize,
        rq: usize,
    },
    BPeakEq {
        input: usize,
        freq: usize,
        rq: usize,
        db: usize,
    },
    Delay {
        input: usize,
        time: usize,
    },
    Lag {
        input: usize,
        time: usize,
    },
    FreeVerb {
        input: usize,
        mix: usize,
        room: usize,
    },
    EnvGen {
        shape: EnvShape,
        gate: Option<usize>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct UgenNode {
    pub rate: Rate,
    pub op: UgenOp,
}

/// Flat topological UGen graph producing mono or stereo output channels.
#[derive(Clone, Debug, PartialEq)]
pub struct SynthGraph {
    pub nodes: Vec<UgenNode>,
    pub outputs: Vec<usize>,
}

impl SynthGraph {
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            outputs: Vec::new(),
        }
    }

    pub fn push(&mut self, rate: Rate, op: UgenOp) -> Result<usize, String> {
        if self.nodes.len() >= MAX_GRAPH_NODES {
            return Err(format!(
                "supercollider: synth graph exceeds {MAX_GRAPH_NODES} UGen nodes"
            ));
        }
        let idx = self.nodes.len();
        self.nodes.push(UgenNode { rate, op });
        Ok(idx)
    }

    /// Lower this UGen graph directly into a validated `rustel_kabel`
    /// `workletGraph` JSON string in pure Rust (zero JavaScript, zero QuickJS).
    pub fn to_kabel_program_json(
        &self,
        freq: f64,
        overrides: &[(&str, f64)],
    ) -> Result<String, String> {
        let mut kb = KabelLower::new();
        if self.outputs.is_empty() {
            let zero = kb.c(0.0);
            kb.op("output", &[zero, zero]);
            return kb.finish();
        }

        // Mark only nodes reachable from outputs so dead/unused nodes cost 0 ops.
        let mut reachable = vec![false; self.nodes.len()];
        let mut stack: Vec<usize> = self.outputs.iter().copied().take(2).collect();
        while let Some(idx) = stack.pop() {
            if idx >= self.nodes.len() || reachable[idx] {
                continue;
            }
            reachable[idx] = true;
            visit_op_deps(&self.nodes[idx].op, &mut |dep| stack.push(dep));
        }

        let mut map = vec![0usize; self.nodes.len()];
        for (idx, node) in self.nodes.iter().enumerate() {
            if !reachable[idx] {
                continue;
            }
            let out_id = match &node.op {
                UgenOp::Const(v) => kb.c(*v),
                UgenOp::Freq => kb.c(freq),
                UgenOp::Gate => kb.gate(),
                UgenOp::Param { name, default } => {
                    let val = overrides
                        .iter()
                        .find(|(k, _)| *k == name.as_str())
                        .map(|(_, v)| *v)
                        .unwrap_or(*default);
                    kb.c(val)
                }
                UgenOp::Add(a, b) => kb.op("add", &[map[*a], map[*b]]),
                UgenOp::Sub(a, b) => kb.op("sub", &[map[*a], map[*b]]),
                UgenOp::Mul(a, b) => kb.op("mul", &[map[*a], map[*b]]),
                UgenOp::Div(a, b) => kb.op("div", &[map[*a], map[*b]]),
                UgenOp::Pow(a, b) => kb.op("pow", &[map[*a], map[*b]]),
                UgenOp::Neg(a) => {
                    let z = kb.c(0.0);
                    kb.op("sub", &[z, map[*a]])
                }
                UgenOp::MidiCps(a) => {
                    let c69 = kb.c(69.0);
                    let c12 = kb.c(12.0);
                    let c2 = kb.c(2.0);
                    let c440 = kb.c(440.0);
                    let shifted = kb.op("sub", &[map[*a], c69]);
                    let oct = kb.op("div", &[shifted, c12]);
                    let ratio = kb.op("pow", &[c2, oct]);
                    kb.op("mul", &[c440, ratio])
                }
                UgenOp::MidiRatio(a) => {
                    let c12 = kb.c(12.0);
                    let c2 = kb.c(2.0);
                    let oct = kb.op("div", &[map[*a], c12]);
                    kb.op("pow", &[c2, oct])
                }
                UgenOp::DbAmp(a) => {
                    let c20 = kb.c(20.0);
                    let c10 = kb.c(10.0);
                    let exp = kb.op("div", &[map[*a], c20]);
                    kb.op("pow", &[c10, exp])
                }
                UgenOp::Sign(a) => kb.op("sign", &[map[*a]]),
                UgenOp::Atan(a) => kb.op("atan", &[map[*a]]),
                UgenOp::Distort(a) => {
                    let amt = kb.c(0.95);
                    kb.op("distort", &[map[*a], amt])
                }
                UgenOp::Fold(a, b) => kb.op("fold", &[map[*a], map[*b]]),
                UgenOp::Clip(a, b) => {
                    let z = kb.c(0.0);
                    let neg_b = kb.op("sub", &[z, map[*b]]);
                    kb.op("clamp", &[map[*a], neg_b, map[*b]])
                }
                UgenOp::Range { input, lo, hi, exp } => {
                    if *exp {
                        let min_l = kb.op("log", &[map[*lo]]);
                        let max_l = kb.op("log", &[map[*hi]]);
                        let span = kb.op("sub", &[max_l, min_l]);
                        let c1 = kb.c(1.0);
                        let c2 = kb.c(2.0);
                        let shifted = kb.op("add", &[map[*input], c1]);
                        let uni = kb.op("div", &[shifted, c2]);
                        let scaled = kb.op("mul", &[uni, span]);
                        let logged = kb.op("add", &[scaled, min_l]);
                        kb.op("exp", &[logged])
                    } else {
                        kb.op("range", &[map[*input], map[*lo], map[*hi]])
                    }
                }
                UgenOp::LinExp {
                    input,
                    srclo,
                    srchi,
                    dstlo,
                    dsthi,
                } => {
                    let c0 = kb.c(0.0);
                    let c1 = kb.c(1.0);
                    let num = kb.op("sub", &[map[*input], map[*srclo]]);
                    let den = kb.op("sub", &[map[*srchi], map[*srclo]]);
                    let norm = kb.op("div", &[num, den]);
                    let clamped = kb.op("clamp", &[norm, c0, c1]);
                    let ratio = kb.op("div", &[map[*dsthi], map[*dstlo]]);
                    let powed = kb.op("pow", &[ratio, clamped]);
                    kb.op("mul", &[map[*dstlo], powed])
                }
                UgenOp::SinOsc { freq, .. } => kb.op("sine", &[map[*freq]]),
                UgenOp::Saw { freq } => kb.op("saw", &[map[*freq]]),
                UgenOp::Pulse { freq, width } => kb.op("pulse", &[map[*freq], map[*width]]),
                UgenOp::LfTri { freq } => kb.op("tri", &[map[*freq]]),
                UgenOp::WhiteNoise => kb.op("noise", &[]),
                UgenOp::PinkNoise => kb.op("pink", &[]),
                UgenOp::BrownNoise => kb.op("brown", &[]),
                UgenOp::Dust { density } => kb.op("dust", &[map[*density]]),
                UgenOp::Impulse { freq } => kb.op("impulse", &[map[*freq]]),
                UgenOp::PulseDivider { trig, div, start } => {
                    if let Some(base_freq) = self.const_impulse_freq(*trig)
                        && let Some(d) = self.const_value(*div).filter(|&d| d > 0.0)
                    {
                        let s = self.const_value(*start).unwrap_or(0.0);
                        let rate = kb.c(base_freq / d);
                        let offset = kb.c((s / d).rem_euclid(1.0));
                        let c1 = kb.c(1.0);
                        let width = kb.c(0.02);
                        let t = kb.time();
                        let scaled = kb.op("mul", &[t, rate]);
                        let shifted = kb.op("add", &[scaled, offset]);
                        let phase = kb.op("mod", &[shifted, c1]);
                        kb.op("lower", &[phase, width])
                    } else {
                        kb.op("clockdiv", &[map[*trig], map[*div]])
                    }
                }
                UgenOp::Decay2 {
                    input,
                    attack,
                    decay,
                } => {
                    let dec = kb.op("lag", &[map[*input], map[*decay]]);
                    let att = kb.op("lag", &[map[*input], map[*attack]]);
                    let diff = kb.op("sub", &[dec, att]);
                    let gain = kb.c(2.5);
                    kb.op("mul", &[diff, gain])
                }
                UgenOp::Line {
                    start,
                    end,
                    dur,
                    exp,
                } => {
                    let t = kb.time();
                    let c0 = kb.c(0.0);
                    let c1 = kb.c(1.0);
                    let frac = kb.op("div", &[t, map[*dur]]);
                    let clamped = kb.op("clamp", &[frac, c0, c1]);
                    if *exp {
                        let ratio = kb.op("div", &[map[*end], map[*start]]);
                        let powed = kb.op("pow", &[ratio, clamped]);
                        kb.op("mul", &[map[*start], powed])
                    } else {
                        let delta = kb.op("sub", &[map[*end], map[*start]]);
                        let step = kb.op("mul", &[delta, clamped]);
                        kb.op("add", &[map[*start], step])
                    }
                }
                UgenOp::LfNoise { freq } => {
                    let n = kb.op("noise", &[]);
                    let trig = kb.op("impulse", &[map[*freq]]);
                    kb.op("hold", &[n, trig])
                }
                UgenOp::Lpf { input, freq } => {
                    let kind = kb.c(0.0);
                    let q = kb.c(0.707);
                    kb.op("qf", &[map[*input], kind, map[*freq], q])
                }
                UgenOp::Hpf { input, freq } => {
                    let kind = kb.c(1.0);
                    let q = kb.c(0.707);
                    kb.op("qf", &[map[*input], kind, map[*freq], q])
                }
                UgenOp::Bpf { input, freq, rq } => {
                    let kind = kb.c(2.0);
                    let q = kb.rq_to_q(map[*rq]);
                    kb.op("qf", &[map[*input], kind, map[*freq], q])
                }
                UgenOp::Rlpf { input, freq, rq } => {
                    let kind = kb.c(0.0);
                    let q = kb.rq_to_q(map[*rq]);
                    kb.op("qf", &[map[*input], kind, map[*freq], q])
                }
                UgenOp::Rhpf { input, freq, rq } => {
                    let kind = kb.c(1.0);
                    let q = kb.rq_to_q(map[*rq]);
                    kb.op("qf", &[map[*input], kind, map[*freq], q])
                }
                UgenOp::BPeakEq {
                    input,
                    freq,
                    rq,
                    db,
                } => {
                    let kind = kb.c(2.0);
                    let q = kb.rq_to_q(map[*rq]);
                    let band = kb.op("qf", &[map[*input], kind, map[*freq], q]);
                    let c10 = kb.c(10.0);
                    let c20 = kb.c(20.0);
                    let c1 = kb.c(1.0);
                    let exp = kb.op("div", &[map[*db], c20]);
                    let lin = kb.op("pow", &[c10, exp]);
                    let gain = kb.op("sub", &[lin, c1]);
                    let boosted = kb.op("mul", &[band, gain]);
                    kb.op("add", &[map[*input], boosted])
                }
                UgenOp::Delay { input, time } => kb.op("delay", &[map[*input], map[*time]]),
                UgenOp::Lag { input, time } => kb.op("lag", &[map[*input], map[*time]]),
                UgenOp::FreeVerb { input, mix, room } => {
                    let c1 = kb.c(1.0);
                    let dry_g = kb.op("sub", &[c1, map[*mix]]);
                    let dry = kb.op("mul", &[map[*input], dry_g]);
                    let c_scale = kb.c(0.04);
                    let c_base = kb.c(0.015);
                    let d_scaled = kb.op("mul", &[map[*room], c_scale]);
                    let d_time = kb.op("add", &[d_scaled, c_base]);
                    let delayed = kb.op("delay", &[map[*input], d_time]);
                    let k_lpf = kb.c(0.0);
                    let f_damp = kb.c(3500.0);
                    let q = kb.c(0.707);
                    let damped = kb.op("qf", &[delayed, k_lpf, f_damp, q]);
                    let wet = kb.op("mul", &[damped, map[*mix]]);
                    kb.op("add", &[dry, wet])
                }
                UgenOp::EnvGen { shape, gate } => {
                    let g = gate.map(|id| map[id]).unwrap_or_else(|| kb.gate());
                    match shape {
                        EnvShape::Perc { attack, release } => {
                            let a = kb.c(attack.max(0.0005));
                            let d = kb.c(release.max(0.001));
                            let s = kb.c(0.0);
                            let r = kb.c(0.0);
                            kb.op("adsr", &[g, a, d, s, r])
                        }
                        EnvShape::Adsr {
                            attack,
                            decay,
                            sustain,
                            release,
                        } => {
                            let a = kb.c(attack.max(0.0005));
                            let d = kb.c(decay.max(0.0005));
                            let s = kb.c(sustain.clamp(0.0, 1.0));
                            let r = kb.c(release.max(0.001));
                            kb.op("adsr", &[g, a, d, s, r])
                        }
                        EnvShape::Asr {
                            attack,
                            sustain,
                            release,
                        }
                        | EnvShape::Linen {
                            attack,
                            sustain,
                            release,
                        } => {
                            let a = kb.c(attack.max(0.0005));
                            let d = kb.c(0.001);
                            let s = kb.c(sustain.clamp(0.0, 1.0));
                            let r = kb.c(release.max(0.001));
                            kb.op("adsr", &[g, a, d, s, r])
                        }
                        EnvShape::Segments { levels, times } => {
                            lower_env_segments_builder(&mut kb, levels, times)
                        }
                    }
                }
            };
            map[idx] = out_id;
        }

        let ch0 = kb.c(0.0);
        let ch1 = kb.c(1.0);
        match self.outputs.as_slice() {
            [] => {
                let z = kb.c(0.0);
                kb.op("output", &[z, ch0]);
            }
            [mono] => {
                let m = map[*mono];
                kb.op("output", &[m, ch0]);
                kb.op("output", &[m, ch1]);
            }
            [left, right, ..] => {
                kb.op("output", &[map[*left], ch0]);
                kb.op("output", &[map[*right], ch1]);
            }
        }
        kb.finish()
    }

    fn const_value(&self, idx: usize) -> Option<f64> {
        match self.nodes.get(idx).map(|n| &n.op) {
            Some(UgenOp::Const(v)) => Some(*v),
            Some(UgenOp::Param { default, .. }) => Some(*default),
            _ => None,
        }
    }

    fn const_impulse_freq(&self, idx: usize) -> Option<f64> {
        if let Some(UgenOp::Impulse { freq }) = self.nodes.get(idx).map(|n| &n.op) {
            self.const_value(*freq)
        } else {
            None
        }
    }
}

struct KabelLower {
    builder: GraphBuilder,
    consts: HashMap<u64, usize>,
    gate_id: Option<usize>,
    time_id: Option<usize>,
}

impl KabelLower {
    fn new() -> Self {
        Self {
            builder: GraphBuilder::new(),
            consts: HashMap::new(),
            gate_id: None,
            time_id: None,
        }
    }

    fn c(&mut self, value: f64) -> usize {
        let value = if value.is_finite() { value } else { 0.0 };
        let key = if value == 0.0 { 0.0_f64 } else { value }.to_bits();
        if let Some(&id) = self.consts.get(&key) {
            return id;
        }
        let id = self.builder.constant(value);
        self.consts.insert(key, id);
        id
    }

    fn gate(&mut self) -> usize {
        if let Some(id) = self.gate_id {
            return id;
        }
        let id = self.builder.op("gate", &[]);
        self.gate_id = Some(id);
        id
    }

    fn time(&mut self) -> usize {
        if let Some(id) = self.time_id {
            return id;
        }
        let id = self.builder.op("time", &[]);
        self.time_id = Some(id);
        id
    }

    fn op(&mut self, kind: &str, inputs: &[usize]) -> usize {
        self.builder.op(kind, inputs)
    }

    fn rq_to_q(&mut self, rq_id: usize) -> usize {
        let lo = self.c(0.05);
        let hi = self.c(4.0);
        let clamped = self.op("clamp", &[rq_id, lo, hi]);
        let one = self.c(1.0);
        self.op("div", &[one, clamped])
    }

    fn finish(self) -> Result<String, String> {
        self.builder.finish_json()
    }
}

fn lower_env_segments_builder(kb: &mut KabelLower, levels: &[f64], times: &[f64]) -> usize {
    if levels.is_empty() {
        return kb.c(1.0);
    }
    if levels.len() == 1 || times.is_empty() {
        return kb.c(levels[0]);
    }
    let mut t_acc = 0.0;
    let mut expr = kb.c(*levels.last().unwrap_or(&0.0));
    let seg_count = times.len().min(levels.len() - 1);
    let mut segments = Vec::with_capacity(seg_count);
    for i in 0..seg_count {
        let dur = times[i].max(1e-4);
        segments.push((t_acc, t_acc + dur, levels[i], levels[i + 1], dur));
        t_acc += dur;
    }
    let t = kb.time();
    let c0 = kb.c(0.0);
    let c1 = kb.c(1.0);
    for (t0, t1, l0, l1, dur) in segments.into_iter().rev() {
        let c_t0 = kb.c(t0);
        let c_t1 = kb.c(t1);
        let c_l0 = kb.c(l0);
        let c_dl = kb.c(l1 - l0);
        let c_dur = kb.c(dur);
        let elapsed = kb.op("sub", &[t, c_t0]);
        let frac = kb.op("div", &[elapsed, c_dur]);
        let clamped = kb.op("clamp", &[frac, c0, c1]);
        let delta = kb.op("mul", &[c_dl, clamped]);
        let seg = kb.op("add", &[c_l0, delta]);
        let cond = kb.op("lower", &[t, c_t1]);
        expr = kb.op("ifelse", &[cond, seg, expr]);
    }
    expr
}

fn visit_op_deps(op: &UgenOp, f: &mut dyn FnMut(usize)) {
    match op {
        UgenOp::Const(_)
        | UgenOp::Freq
        | UgenOp::Gate
        | UgenOp::Param { .. }
        | UgenOp::WhiteNoise
        | UgenOp::PinkNoise
        | UgenOp::BrownNoise => {}
        UgenOp::Neg(a)
        | UgenOp::MidiCps(a)
        | UgenOp::MidiRatio(a)
        | UgenOp::DbAmp(a)
        | UgenOp::Sign(a)
        | UgenOp::Atan(a)
        | UgenOp::Distort(a)
        | UgenOp::Saw { freq: a }
        | UgenOp::LfTri { freq: a }
        | UgenOp::Dust { density: a }
        | UgenOp::Impulse { freq: a }
        | UgenOp::LfNoise { freq: a } => f(*a),
        UgenOp::Add(a, b)
        | UgenOp::Sub(a, b)
        | UgenOp::Mul(a, b)
        | UgenOp::Div(a, b)
        | UgenOp::Pow(a, b)
        | UgenOp::Fold(a, b)
        | UgenOp::Clip(a, b)
        | UgenOp::SinOsc { freq: a, phase: b }
        | UgenOp::Pulse { freq: a, width: b }
        | UgenOp::Lpf { input: a, freq: b }
        | UgenOp::Hpf { input: a, freq: b }
        | UgenOp::Delay { input: a, time: b }
        | UgenOp::Lag { input: a, time: b } => {
            f(*a);
            f(*b);
        }
        UgenOp::Range {
            input: a,
            lo: b,
            hi: c,
            ..
        }
        | UgenOp::PulseDivider {
            trig: a,
            div: b,
            start: c,
        }
        | UgenOp::Decay2 {
            input: a,
            attack: b,
            decay: c,
        }
        | UgenOp::Line {
            start: a,
            end: b,
            dur: c,
            ..
        }
        | UgenOp::Bpf {
            input: a,
            freq: b,
            rq: c,
        }
        | UgenOp::Rlpf {
            input: a,
            freq: b,
            rq: c,
        }
        | UgenOp::Rhpf {
            input: a,
            freq: b,
            rq: c,
        }
        | UgenOp::FreeVerb {
            input: a,
            mix: b,
            room: c,
        } => {
            f(*a);
            f(*b);
            f(*c);
        }
        UgenOp::BPeakEq {
            input: a,
            freq: b,
            rq: c,
            db: d,
        } => {
            f(*a);
            f(*b);
            f(*c);
            f(*d);
        }
        UgenOp::LinExp {
            input: a,
            srclo: b,
            srchi: c,
            dstlo: d,
            dsthi: e,
        } => {
            f(*a);
            f(*b);
            f(*c);
            f(*d);
            f(*e);
        }
        UgenOp::EnvGen { gate, .. } => {
            if let Some(g) = gate {
                f(*g);
            }
        }
    }
}

impl Default for SynthGraph {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SynthDef {
    pub name: String,
    pub controls: Vec<(String, f64)>,
    pub graph: SynthGraph,
}

/// Allocation-free native per-sample DSP foundation for `SynthGraph`.
///
/// Preallocates per-node oscillator/filter/envelope state at construction time
/// so [`DspGraph::tick`] runs with zero heap allocations.
pub struct DspGraph {
    graph: SynthGraph,
    sample_rate: f64,
    values: Vec<f64>,
    phase: Vec<f64>,
    state1: Vec<f64>,
    state2: Vec<f64>,
    rng: u64,
    time: f64,
}

impl DspGraph {
    pub fn new(graph: SynthGraph, sample_rate: f64) -> Self {
        let count = graph.nodes.len();
        Self {
            graph,
            sample_rate: sample_rate.max(1.0),
            values: vec![0.0; count],
            phase: vec![0.0; count],
            state1: vec![0.0; count],
            state2: vec![0.0; count],
            rng: 0x9E37_79B9_7F4A_7C15,
            time: 0.0,
        }
    }

    /// Process one stereo sample frame without allocating.
    pub fn tick(&mut self, freq_hz: f64, gate: f64) -> [f64; 2] {
        let sr = self.sample_rate;
        let dt = 1.0 / sr;

        for idx in 0..self.graph.nodes.len() {
            let out = match &self.graph.nodes[idx].op {
                UgenOp::Const(v) => *v,
                UgenOp::Freq => freq_hz,
                UgenOp::Gate => gate,
                UgenOp::Param { default, .. } => *default,
                UgenOp::Add(a, b) => self.values[*a] + self.values[*b],
                UgenOp::Sub(a, b) => self.values[*a] - self.values[*b],
                UgenOp::Mul(a, b) => self.values[*a] * self.values[*b],
                UgenOp::Div(a, b) => {
                    let denom = self.values[*b];
                    if denom.abs() < 1e-12 {
                        0.0
                    } else {
                        self.values[*a] / denom
                    }
                }
                UgenOp::Pow(a, b) => self.values[*a].powf(self.values[*b]),
                UgenOp::Neg(a) => -self.values[*a],
                UgenOp::MidiCps(a) => 440.0 * 2.0_f64.powf((self.values[*a] - 69.0) / 12.0),
                UgenOp::MidiRatio(a) => 2.0_f64.powf(self.values[*a] / 12.0),
                UgenOp::DbAmp(a) => 10.0_f64.powf(self.values[*a] / 20.0),
                UgenOp::Sign(a) => {
                    let v = self.values[*a];
                    if v > 0.0 {
                        1.0
                    } else if v < 0.0 {
                        -1.0
                    } else {
                        0.0
                    }
                }
                UgenOp::Atan(a) => self.values[*a].atan(),
                UgenOp::Distort(a) => self.values[*a].tanh(),
                UgenOp::Fold(a, b) => {
                    let lim = self.values[*b].abs().max(1e-6);
                    let x = self.values[*a];
                    if !x.is_finite() || !lim.is_finite() {
                        0.0
                    } else {
                        let period = 4.0 * lim;
                        let shifted = (x + lim).rem_euclid(period);
                        if shifted <= 2.0 * lim {
                            shifted - lim
                        } else {
                            3.0 * lim - shifted
                        }
                    }
                }
                UgenOp::Clip(a, b) => {
                    let lim = self.values[*b].abs();
                    self.values[*a].clamp(-lim, lim)
                }
                UgenOp::Range { input, lo, hi, exp } => {
                    let norm = (self.values[*input] * 0.5 + 0.5).clamp(0.0, 1.0);
                    let lo_v = self.values[*lo];
                    let hi_v = self.values[*hi];
                    if *exp && lo_v > 0.0 && hi_v > 0.0 {
                        lo_v * (hi_v / lo_v).powf(norm)
                    } else {
                        lo_v + (hi_v - lo_v) * norm
                    }
                }
                UgenOp::LinExp {
                    input,
                    srclo,
                    srchi,
                    dstlo,
                    dsthi,
                } => {
                    let span = (self.values[*srchi] - self.values[*srclo]).max(1e-9);
                    let norm = ((self.values[*input] - self.values[*srclo]) / span).clamp(0.0, 1.0);
                    let lo = self.values[*dstlo].max(1e-9);
                    let hi = self.values[*dsthi].max(1e-9);
                    lo * (hi / lo).powf(norm)
                }
                UgenOp::SinOsc { freq, phase } => {
                    let f = self.values[*freq];
                    let p = self.phase[idx];
                    self.phase[idx] = (p + f * dt).rem_euclid(1.0);
                    (p * TAU + self.values[*phase]).sin()
                }
                UgenOp::Saw { freq } => {
                    let f = self.values[*freq];
                    let p = self.phase[idx];
                    self.phase[idx] = (p + f * dt).rem_euclid(1.0);
                    2.0 * p - 1.0
                }
                UgenOp::Pulse { freq, width } => {
                    let f = self.values[*freq];
                    let w = self.values[*width].clamp(0.01, 0.99);
                    let p = self.phase[idx];
                    self.phase[idx] = (p + f * dt).rem_euclid(1.0);
                    if p < w { 1.0 } else { -1.0 }
                }
                UgenOp::LfTri { freq } => {
                    let f = self.values[*freq];
                    let p = self.phase[idx];
                    self.phase[idx] = (p + f * dt).rem_euclid(1.0);
                    1.0 - 4.0 * (p - 0.5).abs()
                }
                UgenOp::WhiteNoise => self.next_noise(),
                UgenOp::PinkNoise => {
                    let w = self.next_noise();
                    self.state1[idx] = 0.99 * self.state1[idx] + 0.05 * w;
                    self.state1[idx]
                }
                UgenOp::BrownNoise => {
                    let w = self.next_noise();
                    self.state1[idx] = (self.state1[idx] + 0.02 * w).clamp(-1.0, 1.0);
                    self.state1[idx]
                }
                UgenOp::Dust { density } => {
                    let prob = (self.values[*density].max(0.0) * dt).clamp(0.0, 1.0);
                    let u = self.next_noise() * 0.5 + 0.5;
                    if u < prob { 1.0 } else { 0.0 }
                }
                UgenOp::Impulse { freq } => {
                    let f = self.values[*freq].max(0.0);
                    let p = self.phase[idx];
                    let next = p + f * dt;
                    if next >= 1.0 || self.time == 0.0 {
                        self.phase[idx] = next.rem_euclid(1.0);
                        1.0
                    } else {
                        self.phase[idx] = next;
                        0.0
                    }
                }
                UgenOp::PulseDivider { trig, div, start } => {
                    let t = self.values[*trig];
                    let prev = self.state2[idx];
                    self.state2[idx] = t;
                    let d = self.values[*div].max(1.0);
                    if self.time == 0.0 {
                        self.state1[idx] = self.values[*start];
                    }
                    if t > 0.0 && prev <= 0.0 {
                        self.state1[idx] += 1.0;
                        if self.state1[idx] >= d {
                            self.state1[idx] = 0.0;
                            1.0
                        } else {
                            0.0
                        }
                    } else {
                        0.0
                    }
                }
                UgenOp::Decay2 {
                    input,
                    attack,
                    decay,
                } => {
                    let x = self.values[*input];
                    let ca = (-6.907_755 * dt / self.values[*attack].max(1e-5)).exp();
                    let cd = (-6.907_755 * dt / self.values[*decay].max(1e-5)).exp();
                    self.state1[idx] = x + cd * self.state1[idx];
                    self.state2[idx] = x + ca * self.state2[idx];
                    self.state1[idx] - self.state2[idx]
                }
                UgenOp::Line {
                    start,
                    end,
                    dur,
                    exp,
                } => {
                    let t = (self.time / self.values[*dur].max(1e-5)).clamp(0.0, 1.0);
                    let s = self.values[*start];
                    let e = self.values[*end];
                    if *exp && s > 0.0 && e > 0.0 {
                        s * (e / s).powf(t)
                    } else {
                        s + (e - s) * t
                    }
                }
                UgenOp::LfNoise { freq } => {
                    let f = self.values[*freq].max(0.0);
                    let next = self.phase[idx] + f * dt;
                    if next >= 1.0 || self.time == 0.0 {
                        self.phase[idx] = next.rem_euclid(1.0);
                        self.state1[idx] = self.next_noise();
                    } else {
                        self.phase[idx] = next;
                    }
                    self.state1[idx]
                }
                UgenOp::Lpf { input, freq } | UgenOp::Rlpf { input, freq, .. } => {
                    let cutoff = self.values[*freq].clamp(20.0, sr * 0.45);
                    let alpha = (TAU * cutoff * dt) / (1.0 + TAU * cutoff * dt);
                    self.state1[idx] += alpha * (self.values[*input] - self.state1[idx]);
                    self.state1[idx]
                }
                UgenOp::Hpf { input, freq } | UgenOp::Rhpf { input, freq, .. } => {
                    let cutoff = self.values[*freq].clamp(20.0, sr * 0.45);
                    let alpha = (TAU * cutoff * dt) / (1.0 + TAU * cutoff * dt);
                    self.state1[idx] += alpha * (self.values[*input] - self.state1[idx]);
                    self.values[*input] - self.state1[idx]
                }
                UgenOp::Bpf { input, freq, .. } | UgenOp::BPeakEq { input, freq, .. } => {
                    let cutoff = self.values[*freq].clamp(20.0, sr * 0.45);
                    let alpha = (TAU * cutoff * dt) / (1.0 + TAU * cutoff * dt);
                    self.state1[idx] += alpha * (self.values[*input] - self.state1[idx]);
                    self.state2[idx] += alpha * (self.state1[idx] - self.state2[idx]);
                    self.state1[idx] - self.state2[idx]
                }
                UgenOp::Delay { input, .. } | UgenOp::FreeVerb { input, .. } => {
                    let prev = self.state1[idx];
                    self.state1[idx] = self.values[*input];
                    0.7 * self.values[*input] + 0.3 * prev
                }
                UgenOp::Lag { input, time } => {
                    let t = self.values[*time].max(1e-5);
                    let coeff = (-6.907_755 * dt / t).exp();
                    self.state1[idx] =
                        self.values[*input] + coeff * (self.state1[idx] - self.values[*input]);
                    self.state1[idx]
                }
                UgenOp::EnvGen { shape, .. } => eval_env(shape, self.time, gate),
            };
            self.values[idx] = if out.is_finite() { out } else { 0.0 };
        }

        self.time += dt;
        match self.graph.outputs.as_slice() {
            [] => [0.0, 0.0],
            [mono] => {
                let s = self.values[*mono];
                [s, s]
            }
            [left, right, ..] => [self.values[*left], self.values[*right]],
        }
    }

    fn next_noise(&mut self) -> f64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        let norm = (x >> 11) as f64 / ((1u64 << 53) as f64);
        norm * 2.0 - 1.0
    }
}

fn eval_env(shape: &EnvShape, t: f64, gate: f64) -> f64 {
    match shape {
        EnvShape::Perc { attack, release } => {
            let a = attack.max(1e-4);
            let r = release.max(1e-4);
            if t < a {
                t / a
            } else if t < a + r {
                1.0 - (t - a) / r
            } else {
                0.0
            }
        }
        EnvShape::Adsr {
            attack,
            decay,
            sustain,
            release,
        } => {
            let a = attack.max(1e-4);
            let d = decay.max(1e-4);
            let s = sustain.clamp(0.0, 1.0);
            if gate <= 0.0 {
                (s * (1.0 - (t / release.max(1e-4)))).max(0.0)
            } else if t < a {
                t / a
            } else if t < a + d {
                1.0 - (1.0 - s) * ((t - a) / d)
            } else {
                s
            }
        }
        EnvShape::Asr {
            attack, sustain, ..
        }
        | EnvShape::Linen {
            attack, sustain, ..
        } => {
            let a = attack.max(1e-4);
            if t < a {
                (t / a) * sustain.clamp(0.0, 1.0)
            } else if gate > 0.0 {
                sustain.clamp(0.0, 1.0)
            } else {
                0.0
            }
        }
        EnvShape::Segments { levels, times } => {
            if levels.is_empty() {
                return 0.0;
            }
            let mut acc = 0.0;
            for (i, &dur) in times
                .iter()
                .take(levels.len().saturating_sub(1))
                .enumerate()
            {
                let d = dur.max(1e-4);
                let l0 = levels[i];
                let l1 = levels[i + 1];
                if t < acc + d {
                    return l0 + (l1 - l0) * ((t - acc) / d);
                }
                acc += d;
            }
            *levels.last().unwrap_or(&0.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dsp_graph_ticks_sine_and_lowers_to_kabel() {
        let mut graph = SynthGraph::new();
        let freq = graph.push(Rate::Control, UgenOp::Freq).expect("freq");
        let osc = graph
            .push(Rate::Audio, UgenOp::SinOsc { freq, phase: freq })
            .expect("osc");
        let amp = graph.push(Rate::Scalar, UgenOp::Const(0.25)).expect("amp");
        let scaled = graph.push(Rate::Audio, UgenOp::Mul(osc, amp)).expect("mul");
        graph.outputs.push(scaled);

        let kabel = graph
            .to_kabel_program_json(440.0, &[])
            .expect("valid kabel json");
        assert!(kabel.contains("\"sine\""));
        assert!(kabel.contains("\"output\""));
        let program = rustel_kabel::Program::from_json(&kabel).expect("valid program");
        let mut kg = rustel_kabel::Graph::new(&program, 48_000.0).expect("kabel graph");
        let mut kpeak = 0.0_f64;
        for i in 0..480 {
            let [l, r] = kg.process([0.0, 0.0], 1.0, i as f64 / 48_000.0);
            kpeak = kpeak.max(l.abs()).max(r.abs());
        }
        assert!(kpeak > 0.1);

        let mut dsp = DspGraph::new(graph, 48_000.0);
        let mut peak = 0.0_f64;
        for _ in 0..480 {
            let [l, r] = dsp.tick(440.0, 1.0);
            assert!(l.is_finite() && r.is_finite());
            peak = peak.max(l.abs());
        }
        assert!(peak > 0.1);
    }

    #[test]
    fn fold_handles_extreme_inputs_and_segments_ignore_extra_times() {
        for x in [1e18_f64, -1e18_f64, f64::INFINITY, f64::NAN] {
            let mut graph = SynthGraph::new();
            let a = graph.push(Rate::Scalar, UgenOp::Const(x)).expect("x");
            let lim = graph.push(Rate::Scalar, UgenOp::Const(1.0)).expect("lim");
            let folded = graph.push(Rate::Audio, UgenOp::Fold(a, lim)).expect("fold");
            graph.outputs.push(folded);
            let mut dsp = DspGraph::new(graph, 48_000.0);
            let [l, _] = dsp.tick(440.0, 1.0);
            assert!(l.is_finite() && (-1.0..=1.0).contains(&l), "x={x} -> {l}");
        }

        let mut env_graph = SynthGraph::new();
        let gate = env_graph.push(Rate::Control, UgenOp::Gate).expect("gate");
        let env = env_graph
            .push(
                Rate::Audio,
                UgenOp::EnvGen {
                    shape: EnvShape::Segments {
                        levels: vec![0.0, 1.0],
                        times: vec![0.01, 0.02, 0.03],
                    },
                    gate: Some(gate),
                },
            )
            .expect("env");
        env_graph.outputs.push(env);
        let mut dsp = DspGraph::new(env_graph, 1_000.0);
        for _ in 0..100 {
            let [l, _] = dsp.tick(440.0, 1.0);
            assert!(l.is_finite());
        }
    }
}
