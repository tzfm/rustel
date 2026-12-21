//! Biquad and ladder filter stages for the scalar renderer.
//!
//! Biquad coefficients and double-precision state updates preserve the
//! Web Audio response, including its cutoff and resonance boundary cases.

use crate::biquad_kernel::{BiquadKernel, BiquadLane};
use crate::{FilterControls, FilterEnvelope, FilterStages, StaticBiquad};

#[derive(Clone, Copy, Debug)]
enum Kind {
    Lowpass,
    Highpass,
    Bandpass,
}

/// Simultaneous `(sin(π·f), cos(π·f))` for normalized frequency `f ∈ [0.0, 1.0]`.
///
/// Reduces `f` to `[0.0, 0.25]` (`x ∈ [0, π/4]`) and evaluates degree-15/14
/// polynomials accurate to ~1e-15 (within ~1–2 ULPs of `f64`, eight orders of
/// magnitude tighter than the `f32` audio path) without libm calls.
#[inline]
pub(crate) fn sin_cos_pi(frequency: f64) -> (f64, f64) {
    let (g, cos_sign) = if frequency <= 0.5 {
        (frequency, 1.0)
    } else {
        (1.0 - frequency, -1.0)
    };
    let (u, swap) = if g <= 0.25 {
        (g, false)
    } else {
        (0.5 - g, true)
    };
    let x = std::f64::consts::PI * u;
    let x2 = x * x;
    let s = x
        * (1.0
            + x2 * (-1.0 / 6.0
                + x2 * (1.0 / 120.0
                    + x2 * (-1.0 / 5_040.0
                        + x2 * (1.0 / 362_880.0
                            + x2 * (-1.0 / 39_916_800.0
                                + x2 * (1.0 / 6_227_020_800.0
                                    + x2 * (-1.0 / 1_307_674_368_000.0))))))));
    let c = 1.0
        + x2 * (-0.5
            + x2 * (1.0 / 24.0
                + x2 * (-1.0 / 720.0
                    + x2 * (1.0 / 40_320.0
                        + x2 * (-1.0 / 3_628_800.0
                            + x2 * (1.0 / 479_001_600.0 + x2 * (-1.0 / 87_178_291_200.0)))))));
    if swap {
        (c, cos_sign * s)
    } else {
        (s, cos_sign * c)
    }
}

#[derive(Clone, Copy, Debug)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
    last_freq_bits: u32,
    last_q_bits: u32,
    last_inv_2res: f64,
}

impl Default for Biquad {
    fn default() -> Self {
        Self {
            b0: 0.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
            last_freq_bits: f32::NAN.to_bits(),
            last_q_bits: f32::NAN.to_bits(),
            last_inv_2res: 0.5,
        }
    }
}

impl Biquad {
    fn new(kind: Kind, controls: StaticBiquad, sample_rate: u32) -> Self {
        let mut filter = Self::default();
        filter.configure(kind, controls, sample_rate);
        filter
    }

    #[inline]
    fn inv_2res(kind: Kind, q: f32) -> f64 {
        let q = f64::from(q);
        match kind {
            Kind::Lowpass | Kind::Highpass => {
                if q.is_nan() {
                    0.5
                } else if q < -6000.0 {
                    0.5 * 10.0f64.powf((-q / 20.0).min(300.0))
                } else {
                    0.5 / 10.0f64.powf(q / 20.0)
                }
            }
            Kind::Bandpass => {
                if q > 0.0 {
                    0.5 / q
                } else {
                    0.0
                }
            }
        }
    }

    #[inline]
    fn copy_coefficients_from(&mut self, other: &Self) {
        self.b0 = other.b0;
        self.b1 = other.b1;
        self.b2 = other.b2;
        self.a1 = other.a1;
        self.a2 = other.a2;
        self.last_freq_bits = other.last_freq_bits;
        self.last_q_bits = other.last_q_bits;
        self.last_inv_2res = other.last_inv_2res;
    }

    #[inline]
    fn configure_with_inv_2res(
        &mut self,
        kind: Kind,
        frequency_hz: f32,
        q: f32,
        inv_2res: f64,
        inv_nyquist: f64,
    ) {
        let freq_bits = frequency_hz.to_bits();
        let q_bits = q.to_bits();
        if freq_bits == self.last_freq_bits && q_bits == self.last_q_bits {
            return;
        }
        self.last_freq_bits = freq_bits;
        self.last_q_bits = q_bits;
        self.last_inv_2res = inv_2res;

        let frequency = (f64::from(frequency_hz) * inv_nyquist).clamp(0.0, 1.0);
        let (b0, b1, b2, a0, a1, a2) = match kind {
            Kind::Lowpass if frequency == 1.0 => (1.0, 0.0, 0.0, 1.0, 0.0, 0.0),
            Kind::Lowpass if frequency > 0.0 => {
                let (sine, cosine) = sin_cos_pi(frequency);
                let alpha = sine * inv_2res;
                let beta = (1.0 - cosine) * 0.5;
                (
                    beta,
                    2.0 * beta,
                    beta,
                    1.0 + alpha,
                    -2.0 * cosine,
                    1.0 - alpha,
                )
            }
            Kind::Lowpass => (0.0, 0.0, 0.0, 1.0, 0.0, 0.0),
            Kind::Highpass if frequency == 1.0 => (0.0, 0.0, 0.0, 1.0, 0.0, 0.0),
            Kind::Highpass if frequency > 0.0 => {
                let (sine, cosine) = sin_cos_pi(frequency);
                let alpha = sine * inv_2res;
                let beta = (1.0 + cosine) * 0.5;
                (
                    beta,
                    -2.0 * beta,
                    beta,
                    1.0 + alpha,
                    -2.0 * cosine,
                    1.0 - alpha,
                )
            }
            Kind::Highpass => (1.0, 0.0, 0.0, 1.0, 0.0, 0.0),
            Kind::Bandpass if frequency > 0.0 && frequency < 1.0 && q > 0.0 => {
                let (sine, cosine) = sin_cos_pi(frequency);
                let alpha = sine * inv_2res;
                (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cosine, 1.0 - alpha)
            }
            Kind::Bandpass if frequency > 0.0 && frequency < 1.0 => (1.0, 0.0, 0.0, 1.0, 0.0, 0.0),
            Kind::Bandpass => (0.0, 0.0, 0.0, 1.0, 0.0, 0.0),
        };
        let inverse_a0 = a0.recip();
        self.b0 = b0 * inverse_a0;
        self.b1 = b1 * inverse_a0;
        self.b2 = b2 * inverse_a0;
        self.a1 = a1 * inverse_a0;
        self.a2 = a2 * inverse_a0;
    }

    fn configure(&mut self, kind: Kind, controls: StaticBiquad, sample_rate: u32) {
        let freq_bits = controls.frequency_hz.to_bits();
        let q_bits = controls.q.to_bits();
        if freq_bits == self.last_freq_bits && q_bits == self.last_q_bits {
            return;
        }
        let inv_2res = if q_bits == self.last_q_bits {
            self.last_inv_2res
        } else {
            Self::inv_2res(kind, controls.q)
        };
        let inv_nyquist = 2.0 / f64::from(sample_rate);
        self.configure_with_inv_2res(
            kind,
            controls.frequency_hz,
            controls.q,
            inv_2res,
            inv_nyquist,
        );
    }

    #[inline(always)]
    fn process(&mut self, input: f32) -> f32 {
        let input = f64::from(input);
        let fir = (self.b0 * input + self.b1 * self.x1) + self.b2 * self.x2;
        let output = (fir - self.a2 * self.y2) - self.a1 * self.y1;
        self.x2 = self.x1;
        self.x1 = input;
        self.y2 = self.y1;
        // Flush subnormals: without this, IIR feedback decays into them
        // after minutes of quiet filtered playback and the callback cost
        // spikes into audible glitches. Zero exponent bits cover +/-0 and
        // every subnormal in one mask without a libm/classification call.
        self.y1 = if (output.to_bits() & 0x7ff0_0000_0000_0000) == 0 {
            0.0
        } else {
            output
        };
        self.y1 as f32
    }

    #[inline]
    fn process_block_static(&mut self, samples: &mut [f32]) {
        let (b0, b1, b2, a1, a2) = (self.b0, self.b1, self.b2, self.a1, self.a2);
        let (mut x1, mut x2, mut y1, mut y2) = (self.x1, self.x2, self.y1, self.y2);
        for slot in samples.iter_mut() {
            let input = f64::from(*slot);
            let fir = (b0 * input + b1 * x1) + b2 * x2;
            let output = (fir - a2 * y2) - a1 * y1;
            x2 = x1;
            x1 = input;
            y2 = y1;
            y1 = if (output.to_bits() & 0x7ff0_0000_0000_0000) == 0 {
                0.0
            } else {
                output
            };
            *slot = y1 as f32;
        }
        self.x1 = x1;
        self.x2 = x2;
        self.y1 = y1;
        self.y2 = y2;
    }

    #[inline]
    fn to_lane(self) -> BiquadLane {
        BiquadLane {
            b0: self.b0,
            b1: self.b1,
            b2: self.b2,
            a1: self.a1,
            a2: self.a2,
            x1: self.x1,
            x2: self.x2,
            y1: self.y1,
            y2: self.y2,
        }
    }

    #[inline]
    fn writeback_lane(&mut self, lane: BiquadLane) {
        self.x1 = lane.x1;
        self.x2 = lane.x2;
        self.y1 = lane.y1;
        self.y2 = lane.y2;
    }

    /// Static biquad block loop when hardware FTZ+DAZ is active on x86_64
    /// (set by `ScalarBackend::process_block`). Splits FIR and `a2*y2` off the
    /// `y1` feedback chain and avoids per-sample GPR subnormal bit-masking.
    #[inline]
    fn process_block_static_ftz(&mut self, samples: &mut [f32]) {
        let (b0, b1, b2, a1, a2) = (self.b0, self.b1, self.b2, self.a1, self.a2);
        let (mut x1, mut x2, mut y1, mut y2) = (self.x1, self.x2, self.y1, self.y2);
        #[cfg(all(target_arch = "x86_64", not(miri)))]
        {
            for slot in samples.iter_mut() {
                let input = f64::from(*slot);
                let fir = (b0 * input + b1 * x1) + b2 * x2;
                let output = (fir - a2 * y2) - a1 * y1;
                x2 = x1;
                x1 = input;
                y2 = y1;
                y1 = output;
                *slot = output as f32;
            }
        }
        #[cfg(not(all(target_arch = "x86_64", not(miri))))]
        {
            for slot in samples.iter_mut() {
                let input = f64::from(*slot);
                let fir = (b0 * input + b1 * x1) + b2 * x2;
                let output = (fir - a2 * y2) - a1 * y1;
                x2 = x1;
                x1 = input;
                y2 = y1;
                y1 = if (output.to_bits() & 0x7ff0_0000_0000_0000) == 0 {
                    0.0
                } else {
                    output
                };
                *slot = y1 as f32;
            }
        }
        self.x1 = x1;
        self.x2 = x2;
        self.y1 = y1;
        self.y2 = y2;
    }
}

/// The ladder's rational tanh approximation - part of its sound, not a
/// shortcut; do not swap for `tanh`.
#[inline]
fn fast_tanh(x: f64) -> f64 {
    let x2 = x * x;
    (x * (27.0 + x2)) / (27.0 + 9.0 * x2)
}

/// The largest magnitude a ladder stage keeps. `fast_tanh` grows past
/// |x| = 3, so high drive and feedback can run the stages away to infinity.
/// A ladder that does not run away stays far below this, so its sound does
/// not change.
const LADDER_STATE_LIMIT: f64 = 1.0e4;

/// One ladder stage after its step: bounded, and silent if it was lost.
#[inline]
fn ladder_state(state: f64) -> f64 {
    if state.is_nan() {
        0.0
    } else {
        state.clamp(-LADDER_STATE_LIMIT, LADDER_STATE_LIMIT)
    }
}

/// Ladder filter: 4 cascaded one-pole tanh stages with feedback
/// `k = min(8, q·0.13)` from a 4-tap weighted output history, and makeup
/// gain `(1/drive)·min(1.75, 1 + k)`.
#[derive(Clone, Copy, Debug, Default)]
struct Ladder {
    p: [f64; 4],
    /// Cached `fast_tanh(p[i])` values updated alongside `p[i]`.
    tanh_p: [f64; 4],
    history: [f64; 3],
    /// Cutoff and Q latched at each 128-frame boundary, so modulation changes
    /// once per block. Until the first boundary, `None` selects static values.
    latch: Option<(f32, f32)>,
    /// Cached `(cutoff_bits, q_bits, cutoff, k, makeup_scale)` for the latched pair.
    cached: Option<(u32, u32, f64, f64, f64)>,
    until_block: u8,
    /// Latch on this frame too. A glide held for a block is a row of steps.
    relatch: bool,
}

impl Ladder {
    #[inline]
    fn params(
        &mut self,
        cutoff_hz: f32,
        q: f32,
        inv_drive: f64,
        sample_rate: u32,
    ) -> (f64, f64, f64) {
        let freq_bits = cutoff_hz.to_bits();
        let q_bits = q.to_bits();
        if let Some((cf, cq, cutoff, k, makeup_scale)) = self.cached
            && cf == freq_bits
            && cq == q_bits
        {
            return (cutoff, k, inv_drive * makeup_scale);
        }
        // A negative cutoff makes the four stages diverge.
        let cutoff_hz = f64::from(cutoff_hz.max(0.0));
        let cutoff = (cutoff_hz * std::f64::consts::TAU / f64::from(sample_rate)).min(1.0);
        // Below -7.69 the feedback gain passes 1 and the four stages diverge.
        let k = (f64::from(q.max(-7.0)) * 0.13).min(8.0);
        let makeup_scale = (1.0 + k).min(1.75);
        self.cached = Some((freq_bits, q_bits, cutoff, k, makeup_scale));
        (cutoff, k, inv_drive * makeup_scale)
    }

    #[inline]
    fn process(
        &mut self,
        x: f32,
        cutoff_hz: f32,
        q: f32,
        drive: f64,
        inv_drive: f64,
        sample_rate: u32,
    ) -> f32 {
        let (cutoff, k, makeup) = self.params(cutoff_hz, q, inv_drive, sample_rate);
        let out = self.p[3] * 0.360891
            + self.history[0] * 0.41729
            + self.history[1] * 0.177896
            + self.history[2] * 0.0439725;
        self.history[2] = self.history[1];
        self.history[1] = self.history[0];
        self.history[0] = self.p[3];
        self.p[0] = ladder_state(
            self.p[0] + (fast_tanh(f64::from(x) * drive - k * out) - self.tanh_p[0]) * cutoff,
        );
        let t0 = fast_tanh(self.p[0]);
        self.tanh_p[0] = t0;
        self.p[1] = ladder_state(self.p[1] + (t0 - self.tanh_p[1]) * cutoff);
        let t1 = fast_tanh(self.p[1]);
        self.tanh_p[1] = t1;
        self.p[2] = ladder_state(self.p[2] + (t1 - self.tanh_p[2]) * cutoff);
        let t2 = fast_tanh(self.p[2]);
        self.tanh_p[2] = t2;
        self.p[3] = ladder_state(self.p[3] + (t2 - self.tanh_p[3]) * cutoff);
        self.tanh_p[3] = fast_tanh(self.p[3]);
        (out * makeup) as f32
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FilterStage {
    kind: Kind,
    controls: StaticBiquad,
    /// The static cutoff before any per-frame modulation, kept because the
    /// envelope path mutates `controls.frequency_hz` in place.
    base_hz: f32,
    /// The static Q before any per-frame modulation.
    base_q: f32,
    envelope: Option<FilterEnvelope>,
    first: Biquad,
    second: Option<Biquad>,
    /// Ladder model replaces the biquads entirely.
    ladder: Option<Ladder>,
    /// Precomputed `clamp(exp(drive), 0.1, 2000)` for the ladder.
    drive: f64,
    /// Precomputed `1.0 / drive` for the ladder makeup gain.
    inv_drive: f64,
    sample_rate: u32,
}

impl FilterStage {
    fn new(
        kind: Kind,
        controls: StaticBiquad,
        envelope: Option<FilterEnvelope>,
        stages: FilterStages,
        drive: f32,
        sample_rate: u32,
    ) -> Self {
        let drive = f64::from(drive).exp().clamp(0.1, 2000.0);
        Self {
            kind,
            controls,
            base_hz: controls.frequency_hz,
            base_q: controls.q,
            envelope,
            first: Biquad::new(kind, controls, sample_rate),
            second: matches!(stages, FilterStages::Two)
                .then(|| Biquad::new(kind, controls, sample_rate)),
            ladder: matches!(stages, FilterStages::Ladder).then(Ladder::default),
            drive,
            inv_drive: 1.0 / drive,
            sample_rate,
        }
    }

    /// One exponential segment, `start · (end/start)^progress`.
    ///
    /// Nonzero endpoints with the same sign give a positive base for `powf`.
    /// Otherwise hold the start value until the segment ends, then step to
    /// the target. This preserves Web Audio's exponential-ramp boundary
    /// semantics; interpolating across zero would change the envelope.
    fn exponential_ramp(start: f64, end: f64, progress: f64) -> f64 {
        let progress = progress.clamp(0.0, 1.0);
        if !start.is_finite() || !end.is_finite() {
            // Keep non-finite envelope values out of the frequency path.
            return if end.is_finite() { end } else { 0.0 };
        }
        if start != 0.0 && end / start > 0.0 {
            start * (end / start).powf(progress)
        } else if progress >= 1.0 {
            end
        } else {
            start
        }
    }

    pub(crate) fn frequency_at(envelope: FilterEnvelope, t: f32, gate_secs: f32) -> f32 {
        let min = if envelope.min_hz == 0.0 {
            0.001
        } else {
            envelope.min_hz
        };
        let max = if envelope.max_hz == 0.0 {
            0.001
        } else {
            envelope.max_hz
        };
        let attack = f64::from(envelope.attack_secs);
        let decay = f64::from(envelope.decay_secs);
        let release = f64::from(envelope.release_secs);
        // Replace zero targets with 0.001 so exponential segments can ramp
        // to them instead of holding. Compute the target in f64: pitch
        // envelope bounds can cancel exactly, and f32 rounding can leave a
        // residue that bypasses this replacement.
        let non_zero = |value: f64| if value == 0.0 { 0.001 } else { value };
        let sustain = non_zero(min + envelope.sustain * (max - min));
        let gate = f64::from(gate_secs.max(0.0));
        let t = f64::from(t.max(0.0));

        let gate_value = non_zero(if gate < attack {
            min + (max - min) * gate / attack
        } else if gate < attack + decay {
            max + (sustain - max) * (gate - attack) / decay
        } else {
            sustain
        });

        let value = if t >= gate {
            if release <= 0.0 || t >= gate + release {
                min
            } else {
                Self::exponential_ramp(gate_value, min, (t - gate) / release)
            }
        } else if gate < attack {
            Self::exponential_ramp(min, gate_value, t / gate.max(f64::MIN_POSITIVE))
        } else if t < attack {
            Self::exponential_ramp(min, max, t / attack)
        } else if gate < attack + decay {
            Self::exponential_ramp(max, gate_value, (t - attack) / (gate - attack))
        } else if t < attack + decay {
            Self::exponential_ramp(max, sustain, (t - attack) / decay)
        } else {
            sustain
        };
        value as f32
    }

    /// `add_hz`/`add_q` are the summed LFO/env modulator outputs riding the
    /// frequency and Q params this frame; modulation ADDS to a param's
    /// intrinsic value.
    fn process(&mut self, mut sample: f32, t: f32, gate_secs: f32, add_hz: f32, add_q: f32) -> f32 {
        let modulated = self.envelope.is_some() || add_hz != 0.0 || add_q != 0.0;
        if let Some(ladder) = &mut self.ladder {
            let relatch = std::mem::take(&mut ladder.relatch);
            if ladder.until_block == 0 || relatch {
                let frequency = if modulated {
                    let base = match self.envelope {
                        Some(envelope) => Self::frequency_at(envelope, t, gate_secs),
                        None => self.base_hz,
                    };
                    // A NaN sum gives the worklet param its default.
                    let sum = base + add_hz;
                    if sum.is_nan() { 500.0 } else { sum }
                } else {
                    self.base_hz
                };
                ladder.latch = Some((frequency, self.base_q + add_q));
                if ladder.until_block == 0 {
                    ladder.until_block = 128;
                }
            }
            ladder.until_block -= 1;
            let (frequency, q) = ladder.latch.unwrap_or((self.base_hz, self.base_q));
            return ladder.process(
                sample,
                frequency,
                q,
                self.drive,
                self.inv_drive,
                self.sample_rate,
            );
        }
        if modulated {
            let base = match self.envelope {
                Some(envelope) => Self::frequency_at(envelope, t, gate_secs),
                None => self.base_hz,
            };
            // A NaN sum gives the BiquadFilterNode param its default.
            let sum = base + add_hz;
            self.controls.frequency_hz = if sum.is_nan() { 350.0 } else { sum };
            self.controls.q = self.base_q + add_q;
            self.first
                .configure(self.kind, self.controls, self.sample_rate);
            if let Some(second) = &mut self.second {
                second.copy_coefficients_from(&self.first);
            }
        } else if self.controls.frequency_hz != self.base_hz || self.controls.q != self.base_q {
            // Restore static coefficients when modulation ends. A filter's
            // own LFO stops at the note's hold end, while the voice can keep
            // sounding through its release tail.
            self.controls.frequency_hz = self.base_hz;
            self.controls.q = self.base_q;
            self.first
                .configure(self.kind, self.controls, self.sample_rate);
            if let Some(second) = &mut self.second {
                second.copy_coefficients_from(&self.first);
            }
        }
        sample = self.first.process(sample);
        if let Some(second) = &mut self.second {
            sample = second.process(sample);
        }
        sample
    }

    #[inline]
    fn ensure_static_coefficients(&mut self) {
        if self.controls.frequency_hz != self.base_hz || self.controls.q != self.base_q {
            self.controls.frequency_hz = self.base_hz;
            self.controls.q = self.base_q;
            self.first
                .configure(self.kind, self.controls, self.sample_rate);
            if let Some(second) = &mut self.second {
                second.copy_coefficients_from(&self.first);
            }
        }
    }

    #[inline]
    fn process_unmodulated_block_ftz(
        &mut self,
        samples: &mut [f32],
        frame_offset_start: u64,
        onset_lead: f32,
        gate_secs: f32,
    ) {
        if samples.is_empty() {
            return;
        }
        if self.ladder.is_none() && self.envelope.is_none() {
            self.ensure_static_coefficients();
            self.first.process_block_static_ftz(samples);
            if let Some(second) = &mut self.second {
                second.process_block_static_ftz(samples);
            }
            return;
        }
        self.process_unmodulated_block(samples, frame_offset_start, onset_lead, gate_secs);
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn process_unmodulated_block_stereo_ftz(
        &mut self,
        right: &mut Self,
        left_samples: &mut [f32],
        right_samples: &mut [f32],
        frame_offset_start: u64,
        onset_lead: f32,
        gate_secs: f32,
        biquad_kernel: Option<BiquadKernel>,
    ) {
        let frames = left_samples.len().min(right_samples.len());
        if frames == 0 {
            return;
        }
        if self.ladder.is_none()
            && self.envelope.is_none()
            && right.ladder.is_none()
            && right.envelope.is_none()
            && let Some(kernel) = biquad_kernel
        {
            self.ensure_static_coefficients();
            right.ensure_static_coefficients();
            let mut lanes = [self.first.to_lane(), right.first.to_lane()];
            // SAFETY: both slices have length `>= frames` and caller enabled FTZ.
            unsafe {
                kernel.process_static_x2(&mut lanes, [left_samples, right_samples], frames);
            }
            self.first.writeback_lane(lanes[0]);
            right.first.writeback_lane(lanes[1]);
            match (&mut self.second, &mut right.second) {
                (Some(second_l), Some(second_r)) => {
                    let mut lanes2 = [second_l.to_lane(), second_r.to_lane()];
                    // SAFETY: both slices have length `>= frames`.
                    unsafe {
                        kernel.process_static_x2(
                            &mut lanes2,
                            [left_samples, right_samples],
                            frames,
                        );
                    }
                    second_l.writeback_lane(lanes2[0]);
                    second_r.writeback_lane(lanes2[1]);
                }
                (Some(second_l), None) => {
                    second_l.process_block_static_ftz(&mut left_samples[..frames])
                }
                (None, Some(second_r)) => {
                    second_r.process_block_static_ftz(&mut right_samples[..frames])
                }
                (None, None) => {}
            }
            return;
        }
        self.process_unmodulated_block_ftz(
            &mut left_samples[..frames],
            frame_offset_start,
            onset_lead,
            gate_secs,
        );
        right.process_unmodulated_block_ftz(
            &mut right_samples[..frames],
            frame_offset_start,
            onset_lead,
            gate_secs,
        );
    }

    /// Process a contiguous block of unmodulated samples (`add_hz == 0`,
    /// `add_q == 0`) starting at frame offset `frame_offset_start` with
    /// fractional `onset_lead`.
    ///
    /// Static filters and flat envelope segments run in a tight register loop;
    /// active exponential envelope ramps step incrementally with one `powf` per
    /// block instead of per sample.
    fn process_unmodulated_block(
        &mut self,
        samples: &mut [f32],
        frame_offset_start: u64,
        onset_lead: f32,
        gate_secs: f32,
    ) {
        if samples.is_empty() {
            return;
        }
        let sr_f32 = self.sample_rate as f32;
        if let Some(ladder) = &mut self.ladder {
            let mut offset = 0usize;
            let drive = self.drive;
            let inv_drive = self.inv_drive;
            let sample_rate = self.sample_rate;
            while offset < samples.len() {
                if ladder.until_block == 0 {
                    let t = ((frame_offset_start + offset as u64) as f32 + onset_lead) / sr_f32;
                    let frequency = match self.envelope {
                        Some(envelope) => {
                            let base = Self::frequency_at(envelope, t, gate_secs);
                            if base.is_nan() { 500.0 } else { base }
                        }
                        None => self.base_hz,
                    };
                    ladder.latch = Some((frequency, self.base_q));
                    ladder.until_block = 128;
                }
                let run = (samples.len() - offset).min(usize::from(ladder.until_block));
                ladder.until_block -= run as u8;
                let (frequency, q) = ladder.latch.unwrap_or((self.base_hz, self.base_q));
                let (cutoff, k, makeup) = ladder.params(frequency, q, inv_drive, sample_rate);
                let [mut p0, mut p1, mut p2, mut p3] = ladder.p;
                let [mut tp0, mut tp1, mut tp2, mut tp3] = ladder.tanh_p;
                let [mut h0, mut h1, mut h2] = ladder.history;
                for slot in &mut samples[offset..offset + run] {
                    let out = p3 * 0.360891 + h0 * 0.41729 + h1 * 0.177896 + h2 * 0.0439725;
                    h2 = h1;
                    h1 = h0;
                    h0 = p3;
                    p0 = ladder_state(
                        p0 + (fast_tanh(f64::from(*slot) * drive - k * out) - tp0) * cutoff,
                    );
                    tp0 = fast_tanh(p0);
                    p1 = ladder_state(p1 + (tp0 - tp1) * cutoff);
                    tp1 = fast_tanh(p1);
                    p2 = ladder_state(p2 + (tp1 - tp2) * cutoff);
                    tp2 = fast_tanh(p2);
                    p3 = ladder_state(p3 + (tp2 - tp3) * cutoff);
                    tp3 = fast_tanh(p3);
                    *slot = (out * makeup) as f32;
                }
                ladder.p = [p0, p1, p2, p3];
                ladder.tanh_p = [tp0, tp1, tp2, tp3];
                ladder.history = [h0, h1, h2];
                offset += run;
            }
            return;
        }

        let Some(envelope) = self.envelope else {
            if self.controls.frequency_hz != self.base_hz || self.controls.q != self.base_q {
                self.controls.frequency_hz = self.base_hz;
                self.controls.q = self.base_q;
                self.first
                    .configure(self.kind, self.controls, self.sample_rate);
                if let Some(second) = &mut self.second {
                    second.copy_coefficients_from(&self.first);
                }
            }
            self.first.process_block_static(samples);
            if let Some(second) = &mut self.second {
                second.process_block_static(samples);
            }
            return;
        };

        // Enveloped biquad: classify whether the entire block sits inside one
        // flat or single exponential segment.
        let min = if envelope.min_hz == 0.0 {
            0.001
        } else {
            envelope.min_hz
        };
        let max = if envelope.max_hz == 0.0 {
            0.001
        } else {
            envelope.max_hz
        };
        let attack = f64::from(envelope.attack_secs);
        let decay = f64::from(envelope.decay_secs);
        let release = f64::from(envelope.release_secs);
        let non_zero = |value: f64| if value == 0.0 { 0.001 } else { value };
        let sustain = non_zero(min + envelope.sustain * (max - min));
        let gate = f64::from(gate_secs.max(0.0));
        let t_first = ((frame_offset_start as f32 + onset_lead) / sr_f32).max(0.0);
        let t_last = (((frame_offset_start + (samples.len() - 1) as u64) as f32 + onset_lead)
            / sr_f32)
            .max(0.0);
        let t_start = f64::from(t_first);
        let t_end = f64::from(t_last);

        // Flat segments: sustain plateau or post-release hold.
        let constant_freq = if t_start >= gate && (release <= 0.0 || t_start >= gate + release) {
            Some(min as f32)
        } else if t_start >= attack + decay && t_end < gate {
            Some(sustain as f32)
        } else {
            None
        };
        if let Some(freq_hz) = constant_freq {
            self.controls.frequency_hz = if freq_hz.is_nan() { 350.0 } else { freq_hz };
            self.controls.q = self.base_q;
            self.first
                .configure(self.kind, self.controls, self.sample_rate);
            if let Some(second) = &mut self.second {
                second.copy_coefficients_from(&self.first);
            }
            self.first.process_block_static(samples);
            if let Some(second) = &mut self.second {
                second.process_block_static(samples);
            }
            return;
        }

        // Single exponential ramp segment across the whole block.
        let gate_value = non_zero(if gate < attack {
            min + (max - min) * gate / attack
        } else if gate < attack + decay {
            max + (sustain - max) * (gate - attack) / decay
        } else {
            sustain
        });
        let segment = if t_start >= gate && t_end < gate + release && release > 0.0 {
            Some((gate_value, min, gate, release))
        } else if t_end < gate {
            if gate < attack {
                Some((min, gate_value, 0.0, gate.max(f64::MIN_POSITIVE)))
            } else if t_end < attack {
                Some((min, max, 0.0, attack))
            } else if t_start >= attack {
                if gate < attack + decay {
                    Some((max, gate_value, attack, gate - attack))
                } else if t_end < attack + decay {
                    Some((max, sustain, attack, decay))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        if let Some((seg_start, seg_end, seg_t0, seg_dur)) = segment
            && seg_start.is_finite()
            && seg_end.is_finite()
            && seg_start != 0.0
            && seg_end / seg_start > 0.0
            && seg_dur > 0.0
            && t_first > 0.0
        {
            let ratio = seg_end / seg_start;
            let progress0 = ((t_start - seg_t0) / seg_dur).clamp(0.0, 1.0);
            let mut freq_val = seg_start * ratio.powf(progress0);
            let step_mult = ratio.powf(1.0 / (f64::from(self.sample_rate) * seg_dur));
            let q = self.base_q;
            let inv_2res = if q.to_bits() == self.first.last_q_bits {
                self.first.last_inv_2res
            } else {
                Biquad::inv_2res(self.kind, q)
            };
            let inv_nyquist = 2.0 / f64::from(self.sample_rate);
            let kind = self.kind;
            let mut last_hz = freq_val as f32;
            if let Some(second) = &mut self.second {
                for slot in samples.iter_mut() {
                    let hz = freq_val as f32;
                    last_hz = hz;
                    self.first
                        .configure_with_inv_2res(kind, hz, q, inv_2res, inv_nyquist);
                    second.copy_coefficients_from(&self.first);
                    let s = self.first.process(*slot);
                    *slot = second.process(s);
                    freq_val *= step_mult;
                }
            } else {
                for slot in samples.iter_mut() {
                    let hz = freq_val as f32;
                    last_hz = hz;
                    self.first
                        .configure_with_inv_2res(kind, hz, q, inv_2res, inv_nyquist);
                    *slot = self.first.process(*slot);
                    freq_val *= step_mult;
                }
            }
            self.controls.frequency_hz = last_hz;
            self.controls.q = q;
            return;
        }

        // Block straddles an envelope segment boundary (at most twice per note).
        for (idx, slot) in samples.iter_mut().enumerate() {
            let t = ((frame_offset_start + idx as u64) as f32 + onset_lead) / sr_f32;
            *slot = self.process(*slot, t, gate_secs, 0.0, 0.0);
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FilterChain {
    lowpass: Option<FilterStage>,
    highpass: Option<FilterStage>,
    bandpass: Option<FilterStage>,
}

impl FilterChain {
    pub(crate) fn new(controls: FilterControls, sample_rate: u32) -> Self {
        // The ladder is a low-pass, so it replaces only the low-pass section.
        let biquad_stages = match controls.stages {
            FilterStages::Ladder => FilterStages::One,
            stages => stages,
        };
        Self {
            lowpass: controls.lowpass.map(|filter| {
                FilterStage::new(
                    Kind::Lowpass,
                    filter,
                    controls.lowpass_envelope,
                    controls.stages,
                    controls.drive,
                    sample_rate,
                )
            }),
            highpass: controls.highpass.map(|filter| {
                FilterStage::new(
                    Kind::Highpass,
                    filter,
                    controls.highpass_envelope,
                    biquad_stages,
                    controls.drive,
                    sample_rate,
                )
            }),
            bandpass: controls.bandpass.map(|filter| {
                FilterStage::new(
                    Kind::Bandpass,
                    filter,
                    controls.bandpass_envelope,
                    biquad_stages,
                    controls.drive,
                    sample_rate,
                )
            }),
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.lowpass.is_some() || self.highpass.is_some() || self.bandpass.is_some()
    }

    pub(crate) fn reconfigure(
        &mut self,
        controls: FilterControls,
        sample_rate: u32,
        first_frame: u64,
    ) {
        let mut next = Self::new(controls, sample_rate);
        next.set_block_phase(first_frame);
        for (next, old) in [
            (next.lowpass.as_mut(), self.lowpass.as_ref()),
            (next.highpass.as_mut(), self.highpass.as_ref()),
            (next.bandpass.as_mut(), self.bandpass.as_ref()),
        ] {
            if let (Some(next), Some(old)) = (next, old) {
                if next.ladder.is_some() && old.ladder.is_some() {
                    next.ladder = old.ladder;
                    if let Some(ladder) = &mut next.ladder {
                        ladder.cached = None;
                    }
                } else if next.ladder.is_none() && old.ladder.is_none() {
                    next.first = old.first;
                    next.first.configure(next.kind, next.controls, sample_rate);
                    if let (Some(second), Some(old_second)) = (&mut next.second, old.second) {
                        *second = old_second;
                        second.configure(next.kind, next.controls, sample_rate);
                    }
                }
            }
        }
        *self = next;
    }

    /// Move the intrinsic cutoff while retaining the filter's delay state.
    /// Once the ramp settles, the ordinary static path stops rebuilding its
    /// coefficients. Envelopes own their cutoff and are excluded by binding.
    pub(crate) fn set_lowpass_frequency(&mut self, frequency: f32) {
        if let Some(filter) = &mut self.lowpass
            && filter.envelope.is_none()
        {
            filter.base_hz = frequency;
        }
    }

    /// Sets the base resonance. A cutoff envelope does not change the
    /// resonance.
    pub(crate) fn set_lowpass_q(&mut self, q: f32) {
        if let Some(filter) = &mut self.lowpass {
            filter.base_q = q;
        }
    }

    pub(crate) fn lowpass_has_envelope(&self) -> bool {
        self.lowpass
            .as_ref()
            .is_some_and(|filter| filter.envelope.is_some())
    }

    /// Makes a low-pass ladder take its cutoff and resonance on the next
    /// frame, and not at the next block.
    pub(crate) fn relatch_lowpass(&mut self) {
        if let Some(ladder) = self
            .lowpass
            .as_mut()
            .and_then(|filter| filter.ladder.as_mut())
        {
            ladder.relatch = true;
        }
    }

    /// Align block-rate behaviour to the render clock: `first_frame` is the
    /// absolute frame this chain first processes.
    pub(crate) fn set_block_phase(&mut self, first_frame: u64) {
        let until = ((128 - (first_frame % 128)) % 128) as u8;
        for stage in [
            self.lowpass.as_mut(),
            self.highpass.as_mut(),
            self.bandpass.as_mut(),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(ladder) = &mut stage.ladder {
                ladder.until_block = until;
            }
        }
    }

    /// Apply low-pass, high-pass and band-pass stages in order for an
    /// unmodulated block under hardware FTZ+DAZ.
    #[inline]
    pub(crate) fn process_unmodulated_block_ftz(
        &mut self,
        samples: &mut [f32],
        frame_offset_start: u64,
        onset_lead: f32,
        gate_secs: f32,
    ) {
        if let Some(filter) = self.lowpass.as_mut() {
            filter.process_unmodulated_block_ftz(
                samples,
                frame_offset_start,
                onset_lead,
                gate_secs,
            );
        }
        if let Some(filter) = self.highpass.as_mut() {
            filter.process_unmodulated_block_ftz(
                samples,
                frame_offset_start,
                onset_lead,
                gate_secs,
            );
        }
        if let Some(filter) = self.bandpass.as_mut() {
            filter.process_unmodulated_block_ftz(
                samples,
                frame_offset_start,
                onset_lead,
                gate_secs,
            );
        }
    }

    /// Apply paired left/right unmodulated filter chains under hardware FTZ+DAZ,
    /// using the two-lane SIMD kernel for static biquad stages.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn process_unmodulated_block_stereo_ftz(
        &mut self,
        right: &mut Self,
        left_samples: &mut [f32],
        right_samples: &mut [f32],
        frame_offset_start: u64,
        onset_lead: f32,
        gate_secs: f32,
        biquad_kernel: Option<BiquadKernel>,
    ) {
        let frames = left_samples.len().min(right_samples.len());
        let left = &mut left_samples[..frames];
        let right_buf = &mut right_samples[..frames];
        for (stage_l, stage_r) in [
            (self.lowpass.as_mut(), right.lowpass.as_mut()),
            (self.highpass.as_mut(), right.highpass.as_mut()),
            (self.bandpass.as_mut(), right.bandpass.as_mut()),
        ] {
            match (stage_l, stage_r) {
                (Some(l), Some(r)) => l.process_unmodulated_block_stereo_ftz(
                    r,
                    left,
                    right_buf,
                    frame_offset_start,
                    onset_lead,
                    gate_secs,
                    biquad_kernel,
                ),
                (Some(l), None) => {
                    l.process_unmodulated_block_ftz(left, frame_offset_start, onset_lead, gate_secs)
                }
                (None, Some(r)) => r.process_unmodulated_block_ftz(
                    right_buf,
                    frame_offset_start,
                    onset_lead,
                    gate_secs,
                ),
                (None, None) => {}
            }
        }
    }

    /// True when this chain has exactly one active single-stage unmodulated
    /// biquad filter (no envelope, no ladder, no second stage).
    #[inline]
    pub(crate) fn is_single_static_biquad(&self) -> bool {
        let stage = match (&self.lowpass, &self.highpass, &self.bandpass) {
            (Some(s), None, None) | (None, Some(s), None) | (None, None, Some(s)) => s,
            _ => return false,
        };
        stage.ladder.is_none() && stage.envelope.is_none() && stage.second.is_none()
    }

    /// Extract the single static biquad lane when this chain has exactly one
    /// active single-stage unmodulated biquad filter (no envelope, no ladder,
    /// no second stage).
    #[inline]
    pub(crate) fn single_static_biquad_lane(&mut self) -> Option<BiquadLane> {
        let stage = match (
            self.lowpass.as_mut(),
            self.highpass.as_mut(),
            self.bandpass.as_mut(),
        ) {
            (Some(s), None, None) | (None, Some(s), None) | (None, None, Some(s)) => s,
            _ => return None,
        };
        if stage.ladder.is_some() || stage.envelope.is_some() || stage.second.is_some() {
            return None;
        }
        stage.ensure_static_coefficients();
        Some(stage.first.to_lane())
    }

    /// Write back updated delay state into the single static biquad stage
    /// previously returned by [`Self::single_static_biquad_lane`].
    #[inline]
    pub(crate) fn writeback_single_static_biquad(&mut self, lane: BiquadLane) {
        if let Some(stage) = self.lowpass.as_mut() {
            stage.first.writeback_lane(lane);
        } else if let Some(stage) = self.highpass.as_mut() {
            stage.first.writeback_lane(lane);
        } else if let Some(stage) = self.bandpass.as_mut() {
            stage.first.writeback_lane(lane);
        }
    }

    /// Apply low-pass, high-pass and band-pass stages in order. `adds` and
    /// `q_adds` hold their summed cutoff (Hz) and resonance modulation.
    pub(crate) fn process_modulated(
        &mut self,
        mut sample: f32,
        t: f32,
        gate_secs: f32,
        adds: [f32; 3],
        q_adds: [f32; 3],
    ) -> f32 {
        for (filter, add, q_add) in [
            (self.lowpass.as_mut(), adds[0], q_adds[0]),
            (self.highpass.as_mut(), adds[1], q_adds[1]),
            (self.bandpass.as_mut(), adds[2], q_adds[2]),
        ] {
            if let Some(filter) = filter {
                sample = filter.process(sample, t, gate_secs, add, q_add);
            }
        }
        sample
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// When a modulator ends before its voice, the param returns to its
    /// intrinsic value and does not hold the last modulated value. A filter's
    /// own LFO ends at the note's hold end, so every release tail is such a
    /// case.
    #[test]
    fn a_filter_returns_to_its_base_when_modulation_stops() {
        let make = || {
            FilterStage::new(
                Kind::Lowpass,
                StaticBiquad {
                    frequency_hz: 700.0,
                    q: 1.0,
                },
                None,
                FilterStages::One,
                0.0,
                48_000,
            )
        };
        let mut modulated = make();
        let mut plain = make();

        // A saw at 55 Hz, so there is real content either side of the cutoff.
        let input = |n: usize| ((n as f32 * 55.0 / 48_000.0).fract() * 2.0 - 1.0) * 0.5;

        // 4000 samples with the cutoff swung a long way, then it stops dead.
        for n in 0..4_000 {
            let add = (n as f32 * 0.01).sin() * 240.0;
            modulated.process(input(n), 0.0, 1.0, add, 0.0);
            plain.process(input(n), 0.0, 1.0, 0.0, 0.0);
        }

        // Both filters now see identical input at identical cutoffs. Whatever
        // state the swing left behind decays in a few hundred samples; if the
        // coefficients stayed detuned the two never converge at all.
        let mut worst = 0.0f32;
        for n in 4_000..8_000 {
            let a = modulated.process(input(n), 0.0, 1.0, 0.0, 0.0);
            let b = plain.process(input(n), 0.0, 1.0, 0.0, 0.0);
            if n >= 5_000 {
                worst = worst.max((a - b).abs());
            }
        }
        assert!(
            worst < 1e-4,
            "a filter whose modulation stopped never came back to its base: worst {worst}"
        );
    }

    #[test]
    fn a_ladder_with_a_negative_cutoff_or_resonance_stays_finite() {
        for (add_hz, add_q) in [(-5_000.0, 0.0), (0.0, -5_000.0)] {
            let mut ladder = FilterStage::new(
                Kind::Lowpass,
                StaticBiquad {
                    frequency_hz: 800.0,
                    q: 1.0,
                },
                None,
                FilterStages::Ladder,
                0.0,
                48_000,
            );
            for n in 0..48_000 {
                let input = ((n as f32 * 55.0 / 48_000.0).fract() * 2.0 - 1.0) * 0.5;
                let output = ladder.process(input, 0.0, 1.0, add_hz, add_q);
                assert!(
                    output.is_finite(),
                    "add_hz {add_hz}, add_q {add_q}: sample {n} is {output}"
                );
            }
        }
    }

    /// High drive and resonance run the ladder away. It must stay finite,
    /// sample by sample and a block at a time.
    #[test]
    fn a_driven_ladder_that_runs_away_stays_finite() {
        let stage = || {
            FilterStage::new(
                Kind::Lowpass,
                StaticBiquad {
                    frequency_hz: 1_500.0,
                    q: 40.0,
                },
                None,
                FilterStages::Ladder,
                7.6,
                48_000,
            )
        };
        let saw = |n: usize| (n as f32 * 130.8 / 48_000.0).fract() * 2.0 - 1.0;
        let mut ladder = stage();
        for n in 0..96_000 {
            let output = ladder.process(saw(n), 0.0, 1.0, 0.0, 0.0);
            assert!(output.is_finite(), "sample {n} is {output}");
        }
        let mut ladder = stage();
        let mut block: Vec<f32> = (0..96_000).map(saw).collect();
        ladder.process_unmodulated_block(&mut block, 0, 0.0, 1.0);
        assert!(block.iter().all(|sample| sample.is_finite()));
    }

    #[test]
    fn webaudio_frequency_boundaries_are_not_generic_clamps() {
        let mut low_at_zero = Biquad::new(
            Kind::Lowpass,
            StaticBiquad {
                frequency_hz: 0.0,
                q: 1.0,
            },
            48_000,
        );
        let mut high_at_zero = Biquad::new(
            Kind::Highpass,
            StaticBiquad {
                frequency_hz: 0.0,
                q: 1.0,
            },
            48_000,
        );
        let mut band_at_nyquist = Biquad::new(
            Kind::Bandpass,
            StaticBiquad {
                frequency_hz: 24_000.0,
                q: 1.0,
            },
            48_000,
        );
        assert_eq!(low_at_zero.process(1.0), 0.0);
        assert_eq!(high_at_zero.process(1.0), 1.0);
        assert_eq!(band_at_nyquist.process(1.0), 0.0);
    }

    #[test]
    fn long_quiet_lowpass_does_not_enter_subnormals() {
        let mut low = Biquad::new(
            Kind::Lowpass,
            StaticBiquad {
                frequency_hz: 200.0,
                q: 1.0,
            },
            48_000,
        );
        let _ = low.process(1.0);
        for _ in 0..200_000 {
            let _ = low.process(0.0);
        }
        assert!(
            !low.y1.is_subnormal() && !low.y2.is_subnormal(),
            "biquad feedback decayed into subnormals: y1={} y2={}",
            low.y1,
            low.y2
        );
    }

    /// `penv(12).pdecay(0.2).pcurve(1)`: `min + sustain*(max-min)` cancels to
    /// exactly zero, so the `val || 0.001` rewrite applies and the decay runs
    /// from 1198.8 to 0.001. In f32 the sum can miss zero and skip the rewrite.
    #[test]
    fn an_exponential_pitch_envelope_decays_to_the_rewritten_floor() {
        let cents = 1200.0_f64;
        let panchor = 0.001_f64; // psustain's floor, which panchor defaults to
        let envelope = FilterEnvelope {
            attack_secs: 0.001,
            decay_secs: 0.2,
            sustain: 0.001,
            release_secs: 0.01,
            min_hz: 0.0 - cents * panchor,
            max_hz: cents - cents * panchor,
        };
        assert_eq!(
            envelope.min_hz + envelope.sustain * (envelope.max_hz - envelope.min_hz),
            0.0,
            "the decay target must cancel exactly, or the 0.001 rewrite cannot fire"
        );

        let max = envelope.max_hz;
        for progress in [0.25_f64, 0.5, 0.75] {
            let t = (0.001 + progress * 0.2) as f32;
            let got = f64::from(FilterStage::frequency_at(envelope, t, 0.5));
            let want = max * (0.001 / max).powf(progress);
            assert!(
                (got - want).abs() < 0.2 * want,
                "at {progress} of the decay expected ~{want:.4} cents, got {got:.6}"
            );
        }

        // Halfway is the geometric mean, about 1.09 cents. An inexact
        // cancellation gives about 0.008 instead, two orders of magnitude low.
        let midpoint = f64::from(FilterStage::frequency_at(envelope, 0.101, 0.5));
        assert!(
            midpoint > 0.5,
            "the decay collapsed to the floor far too early: {midpoint}"
        );
    }

    #[test]
    fn exponential_pitch_envelope_across_zero_stays_finite() {
        let envelope = FilterEnvelope {
            attack_secs: 0.2,
            decay_secs: 0.001,
            sustain: 1.0,
            release_secs: 0.001,
            // penv(7), panchor defaulting to sustain: min = -700, max = 0
            // with the `max == 0 → 0.001` rewrite already applied.
            min_hz: -700.0,
            max_hz: 0.001,
        };
        let gate = 0.5_f32;
        let mut swept = false;
        for step in 0..=200 {
            let t = step as f32 * gate * 1.5 / 200.0;
            let cents = FilterStage::frequency_at(envelope, t, gate);
            assert!(
                cents.is_finite(),
                "pitch envelope produced {cents} at t={t}; a NaN here silences the voice"
            );
            // The ramp must actually travel, not sit pinned at one end.
            if cents > -650.0 {
                swept = true;
            }
        }
        assert!(swept, "envelope never left its floor, so penv did nothing");
    }

    #[test]
    fn sin_cos_pi_matches_libm_across_unit_interval() {
        let mut worst_sin = 0.0f64;
        let mut worst_cos = 0.0f64;
        for step in 0..=10_000 {
            let f = step as f64 / 10_000.0;
            let (s, c) = sin_cos_pi(f);
            let theta = std::f64::consts::PI * f;
            worst_sin = worst_sin.max((s - theta.sin()).abs());
            worst_cos = worst_cos.max((c - theta.cos()).abs());
        }
        assert!(worst_sin < 1e-14, "sin_cos_pi sin error {worst_sin}");
        assert!(worst_cos < 1e-14, "sin_cos_pi cos error {worst_cos}");
    }

    #[test]
    fn unmodulated_block_matches_per_sample_for_static_and_enveloped_filters() {
        let sr = 48_000u32;
        let signal: Vec<f32> = (0..16_384)
            .map(|n| ((n as f32 * 110.0 / sr as f32).fract() * 2.0 - 1.0) * 0.4)
            .collect();

        // 1. Static lowpass matches bit-for-bit.
        let mut block_static = FilterStage::new(
            Kind::Lowpass,
            StaticBiquad {
                frequency_hz: 1200.0,
                q: 2.5,
            },
            None,
            FilterStages::Two,
            0.0,
            sr,
        );
        let mut scalar_static = block_static;
        let mut got_static = signal.clone();
        let mut want_static = signal.clone();
        for (chunk_idx, chunk) in got_static.chunks_mut(128).enumerate() {
            block_static.process_unmodulated_block(chunk, (chunk_idx * 128) as u64, 0.0, 0.5);
        }
        for (n, slot) in want_static.iter_mut().enumerate() {
            *slot = scalar_static.process(*slot, n as f32 / sr as f32, 0.5, 0.0, 0.0);
        }
        for (n, (a, b)) in got_static.iter().zip(&want_static).enumerate() {
            assert_eq!(a.to_bits(), b.to_bits(), "static sample {n}");
        }

        // 2. Enveloped lowpass across attack, decay, sustain, and release.
        let env = FilterEnvelope {
            attack_secs: 0.05,
            decay_secs: 0.1,
            sustain: 0.25,
            release_secs: 0.08,
            min_hz: 300.0,
            max_hz: 4500.0,
        };
        let mut block_env = FilterStage::new(
            Kind::Lowpass,
            StaticBiquad {
                frequency_hz: 900.0,
                q: 3.0,
            },
            Some(env),
            FilterStages::One,
            0.0,
            sr,
        );
        let mut scalar_env = block_env;
        let mut got_env = signal.clone();
        let mut want_env = signal;
        for (chunk_idx, chunk) in got_env.chunks_mut(128).enumerate() {
            block_env.process_unmodulated_block(chunk, (chunk_idx * 128) as u64, 0.0, 0.22);
        }
        for (n, slot) in want_env.iter_mut().enumerate() {
            *slot = scalar_env.process(*slot, n as f32 / sr as f32, 0.22, 0.0, 0.0);
        }
        let mut worst = 0.0f32;
        for (a, b) in got_env.iter().zip(&want_env) {
            worst = worst.max((a - b).abs());
        }
        assert!(worst < 1e-5, "enveloped block drifted {worst}");
    }

    #[test]
    fn extreme_negative_q_stays_finite_and_recovers() {
        for kind in [Kind::Lowpass, Kind::Highpass] {
            for q in [-7_000.0_f32, f32::NEG_INFINITY, f32::NAN] {
                let mut filter = Biquad::new(
                    kind,
                    StaticBiquad {
                        frequency_hz: 1_000.0,
                        q,
                    },
                    48_000,
                );
                assert!(filter.b0.is_finite() && filter.a1.is_finite() && filter.a2.is_finite());
                for _ in 0..32 {
                    let out = filter.process(1.0);
                    assert!(out.is_finite(), "{kind:?} q={q} produced {out}");
                }
                assert!(filter.y1.is_finite() && filter.y1 != 0.0);
            }
            let mut stage = FilterStage::new(
                kind,
                StaticBiquad {
                    frequency_hz: 1_000.0,
                    q: 1.0,
                },
                None,
                FilterStages::One,
                0.0,
                48_000,
            );
            for n in 0..64 {
                let x = ((n as f32 * 220.0 / 48_000.0).fract() * 2.0 - 1.0) * 0.5;
                assert!(stage.process(x, 0.0, 1.0, 0.0, -7_001.0).is_finite());
            }
            let mut peak = 0.0_f32;
            for n in 64..512 {
                let x = ((n as f32 * 220.0 / 48_000.0).fract() * 2.0 - 1.0) * 0.5;
                let y = stage.process(x, 0.0, 1.0, 0.0, 0.0);
                assert!(y.is_finite());
                peak = peak.max(y.abs());
            }
            assert!(
                peak > 0.05,
                "{kind:?} stayed silent after negative q: {peak}"
            );
        }
    }
}
