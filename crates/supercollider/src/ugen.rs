//! Native SuperCollider UGen graph IR, KabelSalat lowering, and allocation-free DSP processor.

use std::f64::consts::TAU;

/// Maximum nodes in a single compiled `SynthGraph`.
pub const MAX_GRAPH_NODES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rate {
    Scalar,
    Control,
    Audio,
}

#[derive(Clone, Copy, Debug, PartialEq)]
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
    DbAmp(usize),
    Distort(usize),
    Fold(usize, usize),
    Clip(usize, usize),
    Range {
        input: usize,
        lo: usize,
        hi: usize,
        exp: bool,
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
    Delay {
        input: usize,
        time: usize,
    },
    Lag {
        input: usize,
        time: usize,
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

    /// Lower this UGen graph into a KabelSalat expression string (`K(...)` body)
    /// so custom `SynthDef`s and `{ ... }.play` graphs render through Rustel's
    /// lock-free real-time audio graph pool.
    pub fn to_kabel_expr(&self) -> String {
        let mut exprs: Vec<String> = Vec::with_capacity(self.nodes.len());
        for node in &self.nodes {
            let expr = match &node.op {
                UgenOp::Const(v) => format!("n({})", format_f64(*v)),
                UgenOp::Freq => "n(sFreq)".to_owned(),
                UgenOp::Gate => "sGate".to_owned(),
                UgenOp::Param { default, .. } => format!("n({})", format_f64(*default)),
                UgenOp::Add(a, b) => format!("({}).add({})", exprs[*a], exprs[*b]),
                UgenOp::Sub(a, b) => format!("({}).sub({})", exprs[*a], exprs[*b]),
                UgenOp::Mul(a, b) => format!("({}).mul({})", exprs[*a], exprs[*b]),
                UgenOp::Div(a, b) => format!("({}).div({})", exprs[*a], exprs[*b]),
                UgenOp::Pow(a, b) => format!("({}).pow({})", exprs[*a], exprs[*b]),
                UgenOp::Neg(a) => format!("n(0).sub({})", exprs[*a]),
                UgenOp::MidiCps(a) => {
                    format!("n(440).mul(n(2).pow(({}).sub(69).div(12)))", exprs[*a])
                }
                UgenOp::DbAmp(a) => format!("n(10).pow(({}).div(20))", exprs[*a]),
                UgenOp::Distort(a) => format!("({}).distort(2)", exprs[*a]),
                UgenOp::Fold(a, b) => format!("({}).fold({})", exprs[*a], exprs[*b]),
                UgenOp::Clip(a, b) => {
                    format!(
                        "({}).clamp(n(0).sub({}), {})",
                        exprs[*a], exprs[*b], exprs[*b]
                    )
                }
                UgenOp::Range { input, lo, hi, exp } => {
                    let op = if *exp { "rangex" } else { "range" };
                    format!("({}).{op}({}, {})", exprs[*input], exprs[*lo], exprs[*hi])
                }
                UgenOp::SinOsc { freq, .. } => format!("sine({})", exprs[*freq]),
                UgenOp::Saw { freq } => format!("saw({})", exprs[*freq]),
                UgenOp::Pulse { freq, width } => {
                    format!("pulse({}, {})", exprs[*freq], exprs[*width])
                }
                UgenOp::LfTri { freq } => format!("tri({})", exprs[*freq]),
                UgenOp::WhiteNoise => "noise()".to_owned(),
                UgenOp::PinkNoise => "pink()".to_owned(),
                UgenOp::BrownNoise => "brown()".to_owned(),
                UgenOp::Dust { density } => format!("dust({})", exprs[*density]),
                UgenOp::Impulse { freq } => format!("impulse({})", exprs[*freq]),
                UgenOp::LfNoise { freq } => format!("lfnoise({})", exprs[*freq]),
                UgenOp::Lpf { input, freq } => format!("({}).lpf({})", exprs[*input], exprs[*freq]),
                UgenOp::Hpf { input, freq } => format!("({}).hpf({})", exprs[*input], exprs[*freq]),
                UgenOp::Bpf { input, freq, rq } => {
                    format!(
                        "({}).qbpf({}, n(1).div(({}).clamp(0.05, 4)))",
                        exprs[*input], exprs[*freq], exprs[*rq]
                    )
                }
                UgenOp::Rlpf { input, freq, rq } => {
                    format!(
                        "({}).qlpf({}, n(1).div(({}).clamp(0.05, 4)))",
                        exprs[*input], exprs[*freq], exprs[*rq]
                    )
                }
                UgenOp::Rhpf { input, freq, rq } => {
                    format!(
                        "({}).qhpf({}, n(1).div(({}).clamp(0.05, 4)))",
                        exprs[*input], exprs[*freq], exprs[*rq]
                    )
                }
                UgenOp::Delay { input, time } => {
                    format!("({}).delay({})", exprs[*input], exprs[*time])
                }
                UgenOp::Lag { input, time } => format!("({}).lag({})", exprs[*input], exprs[*time]),
                UgenOp::EnvGen { shape, .. } => match shape {
                    EnvShape::Perc { attack, release } => {
                        format!("perc({}, {})", format_f64(*attack), format_f64(*release))
                    }
                    EnvShape::Adsr {
                        attack,
                        decay,
                        sustain,
                        release,
                    } => format!(
                        "adsr({}, {}, {}, {})",
                        format_f64(*attack),
                        format_f64(*decay),
                        format_f64(*sustain),
                        format_f64(*release)
                    ),
                    EnvShape::Asr {
                        attack, release, ..
                    }
                    | EnvShape::Linen {
                        attack, release, ..
                    } => format!("ar({}, {})", format_f64(*attack), format_f64(*release)),
                },
            };
            exprs.push(expr);
        }

        match self.outputs.as_slice() {
            [] => "n(0).out()".to_owned(),
            [mono] => format!("({}).out()", exprs[*mono]),
            [left, right, ..] => format!("({}).out(0); ({}).out(1)", exprs[*left], exprs[*right]),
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
                UgenOp::DbAmp(a) => 10.0_f64.powf(self.values[*a] / 20.0),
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
                UgenOp::Bpf { input, freq, .. } => {
                    let cutoff = self.values[*freq].clamp(20.0, sr * 0.45);
                    let alpha = (TAU * cutoff * dt) / (1.0 + TAU * cutoff * dt);
                    self.state1[idx] += alpha * (self.values[*input] - self.state1[idx]);
                    self.state2[idx] += alpha * (self.state1[idx] - self.state2[idx]);
                    self.state1[idx] - self.state2[idx]
                }
                UgenOp::Delay { input, .. } => {
                    let prev = self.state1[idx];
                    self.state1[idx] = self.values[*input];
                    prev
                }
                UgenOp::Lag { input, time } => {
                    let t = self.values[*time].max(1e-5);
                    let coeff = (-6.907_755 * dt / t).exp();
                    self.state1[idx] =
                        self.values[*input] + coeff * (self.state1[idx] - self.values[*input]);
                    self.state1[idx]
                }
                UgenOp::EnvGen { shape, .. } => eval_env(*shape, self.time, gate),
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

fn eval_env(shape: EnvShape, t: f64, gate: f64) -> f64 {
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

        assert!(graph.to_kabel_expr().contains("sine(n(sFreq))"));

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
