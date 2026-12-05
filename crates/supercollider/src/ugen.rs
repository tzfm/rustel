//! Native SuperCollider UGen graph IR, DAG-preserving KabelSalat lowering,
//! and allocation-free DSP processor.

use std::f64::consts::TAU;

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

    pub fn to_kabel_expr(&self) -> String {
        self.to_kabel_expr_with_overrides(&[])
    }

    /// Lower this UGen graph into a compact, DAG-preserving KabelSalat script
    /// (`worklet("...")` body), optionally overriding named control defaults
    /// (for example setting `amp = 1.0` when `Pbind` supplies `.gain(...)`).
    pub fn to_kabel_expr_with_overrides(&self, overrides: &[(&str, f64)]) -> String {
        if self.outputs.is_empty() {
            return "n(0).out()".to_owned();
        }

        // Mark only nodes reachable from outputs so dead/unused nodes cost 0 KabelSalat ops.
        let mut reachable = vec![false; self.nodes.len()];
        let mut stack: Vec<usize> = self.outputs.iter().copied().take(2).collect();
        while let Some(idx) = stack.pop() {
            if idx >= self.nodes.len() || reachable[idx] {
                continue;
            }
            reachable[idx] = true;
            visit_op_deps(&self.nodes[idx].op, |dep| stack.push(dep));
        }

        let mut lines = Vec::new();
        for (idx, node) in self.nodes.iter().enumerate() {
            if !reachable[idx] {
                continue;
            }
            let rhs = match &node.op {
                UgenOp::Const(v) => format!("n({})", format_f64(*v)),
                UgenOp::Freq => "n(sFreq)".to_owned(),
                UgenOp::Gate => "sGate".to_owned(),
                UgenOp::Param { name, default } => {
                    let val = overrides
                        .iter()
                        .find(|(k, _)| *k == name.as_str())
                        .map(|(_, v)| *v)
                        .unwrap_or(*default);
                    format!("n({})", format_f64(val))
                }
                UgenOp::Add(a, b) => format!("v{a}.add(v{b})"),
                UgenOp::Sub(a, b) => format!("v{a}.sub(v{b})"),
                UgenOp::Mul(a, b) => format!("v{a}.mul(v{b})"),
                UgenOp::Div(a, b) => format!("v{a}.div(v{b})"),
                UgenOp::Pow(a, b) => format!("v{a}.pow(v{b})"),
                UgenOp::Neg(a) => format!("n(0).sub(v{a})"),
                UgenOp::MidiCps(a) => format!("n(440).mul(n(2).pow(v{a}.sub(69).div(12)))"),
                UgenOp::MidiRatio(a) => format!("n(2).pow(v{a}.div(12))"),
                UgenOp::DbAmp(a) => format!("n(10).pow(v{a}.div(20))"),
                UgenOp::Sign(a) => format!("sign(v{a})"),
                UgenOp::Atan(a) => format!("atan(v{a})"),
                UgenOp::Distort(a) => format!("v{a}.distort(2)"),
                UgenOp::Fold(a, b) => format!("v{a}.fold(v{b})"),
                UgenOp::Clip(a, b) => format!("v{a}.clamp(n(0).sub(v{b}), v{b})"),
                UgenOp::Range { input, lo, hi, exp } => {
                    let op = if *exp { "rangex" } else { "range" };
                    format!("v{input}.{op}(v{lo}, v{hi})")
                }
                UgenOp::LinExp {
                    input,
                    srclo,
                    srchi,
                    dstlo,
                    dsthi,
                } => format!(
                    "v{dstlo}.mul(v{dsthi}.div(v{dstlo}).pow(v{input}.sub(v{srclo}).div(v{srchi}.sub(v{srclo})).clamp(0, 1)))"
                ),
                UgenOp::SinOsc { freq, .. } => format!("sine(v{freq})"),
                UgenOp::Saw { freq } => format!("saw(v{freq})"),
                UgenOp::Pulse { freq, width } => format!("pulse(v{freq}, v{width})"),
                UgenOp::LfTri { freq } => format!("tri(v{freq})"),
                UgenOp::WhiteNoise => "noise()".to_owned(),
                UgenOp::PinkNoise => "pink()".to_owned(),
                UgenOp::BrownNoise => "brown()".to_owned(),
                UgenOp::Dust { density } => format!("dust(v{density})"),
                UgenOp::Impulse { freq } => format!("impulse(v{freq})"),
                UgenOp::PulseDivider { trig, div, start } => {
                    // When dividing a constant-rate Impulse(f), generate an exact phase-offset
                    // trigger gate via time() so beat offsets (e.g. kick on 0, snare on 2) align.
                    if let Some(base_freq) = self.const_impulse_freq(*trig)
                        && let Some(d) = self.const_value(*div).filter(|&d| d > 0.0)
                    {
                        let s = self.const_value(*start).unwrap_or(0.0);
                        let rate = base_freq / d;
                        let offset = (s / d).rem_euclid(1.0);
                        format!(
                            "time().mul({}).add({}).mod(1).lt(0.02)",
                            format_f64(rate),
                            format_f64(offset)
                        )
                    } else {
                        format!("clockdiv(v{trig}, v{div})")
                    }
                }
                UgenOp::Decay2 {
                    input,
                    attack,
                    decay,
                } => format!("v{input}.lag(v{decay}).sub(v{input}.lag(v{attack})).mul(2.5)"),
                UgenOp::Line {
                    start,
                    end,
                    dur,
                    exp,
                } => {
                    if *exp {
                        format!(
                            "v{start}.mul(v{end}.div(v{start}).pow(time().div(v{dur}).clamp(0, 1)))"
                        )
                    } else {
                        format!(
                            "v{start}.add(v{end}.sub(v{start}).mul(time().div(v{dur}).clamp(0, 1)))"
                        )
                    }
                }
                UgenOp::LfNoise { freq } => format!("lfnoise(v{freq})"),
                UgenOp::Lpf { input, freq } => format!("v{input}.lpf(v{freq})"),
                UgenOp::Hpf { input, freq } => format!("v{input}.hpf(v{freq})"),
                UgenOp::Bpf { input, freq, rq } => {
                    format!("v{input}.qbpf(v{freq}, n(1).div(v{rq}.clamp(0.05, 4)))")
                }
                UgenOp::Rlpf { input, freq, rq } => {
                    format!("v{input}.qlpf(v{freq}, n(1).div(v{rq}.clamp(0.05, 4)))")
                }
                UgenOp::Rhpf { input, freq, rq } => {
                    format!("v{input}.qhpf(v{freq}, n(1).div(v{rq}.clamp(0.05, 4)))")
                }
                UgenOp::BPeakEq {
                    input,
                    freq,
                    rq,
                    db,
                } => format!(
                    "v{input}.add(v{input}.qbpf(v{freq}, n(1).div(v{rq}.clamp(0.05, 4))).mul(n(10).pow(v{db}.div(20)).sub(1)))"
                ),
                UgenOp::Delay { input, time } => format!("v{input}.delay(v{time})"),
                UgenOp::Lag { input, time } => format!("v{input}.lag(v{time})"),
                UgenOp::FreeVerb { input, mix, room } => {
                    // Compact stereo diffuser approximation within KabelSalat's node budget.
                    format!(
                        "v{input}.mul(n(1).sub(v{mix})).add(v{input}.delay(v{room}.mul(0.04).add(0.015)).lpf(3500).mul(v{mix}))"
                    )
                }
                UgenOp::EnvGen { shape, gate } => {
                    let g = gate
                        .map(|id| format!("v{id}"))
                        .unwrap_or_else(|| "sGate".to_owned());
                    match shape {
                        EnvShape::Perc { attack, release } => {
                            format!(
                                "{g}.ad({}, {})",
                                format_f64(attack.max(0.0005)),
                                format_f64(release.max(0.001))
                            )
                        }
                        EnvShape::Adsr {
                            attack,
                            decay,
                            sustain,
                            release,
                        } => format!(
                            "{g}.adsr({}, {}, {}, {})",
                            format_f64(attack.max(0.0005)),
                            format_f64(decay.max(0.0005)),
                            format_f64(sustain.clamp(0.0, 1.0)),
                            format_f64(release.max(0.001))
                        ),
                        EnvShape::Asr {
                            attack,
                            sustain,
                            release,
                        }
                        | EnvShape::Linen {
                            attack,
                            sustain,
                            release,
                        } => format!(
                            "{g}.adsr({}, 0.001, {}, {})",
                            format_f64(attack.max(0.0005)),
                            format_f64(sustain.clamp(0.0, 1.0)),
                            format_f64(release.max(0.001))
                        ),
                        EnvShape::Segments { levels, times } => {
                            lower_env_segments_kabel(levels, times)
                        }
                    }
                }
            };
            lines.push(format!("const v{idx} = {rhs};"));
        }

        match self.outputs.as_slice() {
            [] => "n(0).out()".to_owned(),
            [mono] => {
                lines.push(format!("v{mono}.out();"));
                lines.join(" ")
            }
            [left, right, ..] => {
                lines.push(format!("v{left}.out(0); v{right}.out(1);"));
                lines.join(" ")
            }
        }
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

fn lower_env_segments_kabel(levels: &[f64], times: &[f64]) -> String {
    if levels.is_empty() {
        return "n(1)".to_owned();
    }
    if levels.len() == 1 || times.is_empty() {
        return format!("n({})", format_f64(levels[0]));
    }
    // Build piecewise linear ramp over `time()`.
    let mut t_acc = 0.0;
    let mut expr = format!("n({})", format_f64(*levels.last().unwrap_or(&0.0)));
    let seg_count = times.len().min(levels.len() - 1);
    let mut segments = Vec::with_capacity(seg_count);
    for i in 0..seg_count {
        let dur = times[i].max(1e-4);
        segments.push((t_acc, t_acc + dur, levels[i], levels[i + 1], dur));
        t_acc += dur;
    }
    for (t0, t1, l0, l1, dur) in segments.into_iter().rev() {
        let seg = format!(
            "n({}).add(n({}).mul(time().sub({}).div({}).clamp(0, 1)))",
            format_f64(l0),
            format_f64(l1 - l0),
            format_f64(t0),
            format_f64(dur),
        );
        expr = format!("ifelse(time().lt({}), {seg}, {expr})", format_f64(t1));
    }
    expr
}

fn visit_op_deps(op: &UgenOp, mut f: impl FnMut(usize)) {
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
                    let mut x = self.values[*a];
                    while x > lim || x < -lim {
                        if x > lim {
                            x = 2.0 * lim - x;
                        } else if x < -lim {
                            x = -2.0 * lim - x;
                        }
                    }
                    x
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
            for (i, &dur) in times.iter().enumerate() {
                let d = dur.max(1e-4);
                let l0 = levels[i];
                let l1 = *levels.get(i + 1).unwrap_or(&l0);
                if t < acc + d {
                    return l0 + (l1 - l0) * ((t - acc) / d);
                }
                acc += d;
            }
            *levels.last().unwrap_or(&0.0)
        }
    }
}

fn format_f64(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_owned();
    }
    if v.fract() == 0.0 && v.abs() < 1e12 {
        format!("{v:.1}")
    } else {
        format!("{v}")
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

        let kabel = graph.to_kabel_expr();
        assert!(kabel.contains("n(sFreq)"));
        assert!(kabel.contains("sine(v0)"));

        let mut dsp = DspGraph::new(graph, 48_000.0);
        let mut peak = 0.0_f64;
        for _ in 0..480 {
            let [l, r] = dsp.tick(440.0, 1.0);
            assert!(l.is_finite() && r.is_finite());
            peak = peak.max(l.abs());
        }
        assert!(peak > 0.1);
    }
}
