//! The `room` reverb: generated-impulse convolution, per orbit.
//!
//! - IR synthesis: stereo noise decaying `(1/1000)^(j/decayFrames)` over
//!   `1.5 × decayTime`, a linear fade-in over `fadeInTime`, then one lowpass
//!   biquad whose frequency ramps linearly from `lpFreqStart` (`roomlp`) to
//!   `lpFreqEnd` (`roomdim`) across `decayTime` and holds (Q is 0.0001 dB,
//!   using the same coefficient formulas as `crate::biquad`).
//! - One reverb per orbit, regenerated only when parameters change; the send
//!   taps post-pan (like the delay send) scaled by `room`, and the return
//!   joins the orbit's summing node inside the duck gain.
//! - The convolution follows the Web Audio `ConvolverNode` contract for a
//!   stereo input with a stereo IR: each channel convolves independently.
//!
//! ## Non-uniform partitioned convolution (Gardner schedule)
//!
//! Long impulse responses are split into three overlap-save tiers so the
//! early tail has zero extra latency while the late tail runs on large FFTs:
//!
//! ```text
//!   IR frames:  0              2048              8192                 end
//!               |---- head ----|--- mid tail ----|----- far tail ------>
//!   block size:    128 frames       2048 frames        8192 frames
//!   FFT size:      256 bins         4096 bins          16384 bins
//!   schedule:   every 128-frame  every 16 hops      every 64 hops
//!               audio quantum
//! ```
//!
//! The IR noise is a fixed splitmix64 stream, so renders are deterministic;
//! the decay and lowpass envelope define the sound.
//!
//! Real-time shape: everything that allocates (IR synthesis, FFT planning,
//! partition spectra) runs during preparation on a producer thread (or inline
//! for offline renders). [`OrbitReverb::process_block`] runs only preplanned
//! transforms into preallocated scratch.

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;

#[cfg(not(target_arch = "wasm32"))]
use rustfft::FftPlanner;
use rustfft::num_complex::Complex;
use rustfft::{Fft, FftDirection};

use crate::DspDispatch;
use crate::convolution_kernel::{ConvolutionKernel, split_row_stride};

#[cfg(not(target_arch = "wasm32"))]
struct CachedFftPlans {
    head_fwd: Arc<dyn Fft<f32>>,
    head_inv: Arc<dyn Fft<f32>>,
    stage_fwd: [Arc<dyn Fft<f32>>; TAIL_STAGE_COUNT],
    stage_inv: [Arc<dyn Fft<f32>>; TAIL_STAGE_COUNT],
}

#[cfg(not(target_arch = "wasm32"))]
fn cached_fft_plans() -> &'static CachedFftPlans {
    static PLANS: OnceLock<CachedFftPlans> = OnceLock::new();
    PLANS.get_or_init(|| {
        let mut planner = FftPlanner::new();
        let stage_fwd = TAIL_STAGES.map(|(block, _)| planner.plan_fft_forward(2 * block));
        let stage_inv = TAIL_STAGES.map(|(block, _)| planner.plan_fft_inverse(2 * block));
        CachedFftPlans {
            head_fwd: planner.plan_fft_forward(FFT_SIZE),
            head_inv: planner.plan_fft_inverse(FFT_SIZE),
            stage_fwd,
            stage_inv,
        }
    })
}

#[cfg(not(target_arch = "wasm32"))]
struct FftPlanSource;

#[cfg(not(target_arch = "wasm32"))]
impl FftPlanSource {
    fn new() -> Self {
        Self
    }

    fn forward(&mut self, len: usize) -> Arc<dyn Fft<f32>> {
        let plans = cached_fft_plans();
        if len == FFT_SIZE {
            return Arc::clone(&plans.head_fwd);
        }
        for (idx, &(block, _)) in TAIL_STAGES.iter().enumerate() {
            if len == 2 * block {
                return Arc::clone(&plans.stage_fwd[idx]);
            }
        }
        crate::fft::plan(len, FftDirection::Forward)
    }

    fn inverse(&mut self, len: usize) -> Arc<dyn Fft<f32>> {
        let plans = cached_fft_plans();
        if len == FFT_SIZE {
            return Arc::clone(&plans.head_inv);
        }
        for (idx, &(block, _)) in TAIL_STAGES.iter().enumerate() {
            if len == 2 * block {
                return Arc::clone(&plans.stage_inv[idx]);
            }
        }
        crate::fft::plan(len, FftDirection::Inverse)
    }
}

#[cfg(target_arch = "wasm32")]
struct FftPlanSource;

#[cfg(target_arch = "wasm32")]
impl FftPlanSource {
    fn new() -> Self {
        Self
    }

    fn forward(&mut self, len: usize) -> Arc<dyn Fft<f32>> {
        crate::fft::plan(len, FftDirection::Forward)
    }

    fn inverse(&mut self, len: usize) -> Arc<dyn Fft<f32>> {
        crate::fft::plan(len, FftDirection::Inverse)
    }
}

/// The render quantum the partitioned convolution is built around - the
/// same 128 frames as WebAudio's graph quantum.
pub const REVERB_BLOCK: usize = 128;
const FFT_SIZE: usize = 256;
const HEAD_BINS: usize = FFT_SIZE / 2 + 1;

/// `roomsize`/`roomfade`/`roomlp`/`roomdim`, with the generate defaults
/// (2 / 0.1 / 15000 / 1000) already applied by the resolver.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReverbParams {
    pub size_secs: f32,
    pub fade_secs: f32,
    pub lp_start_hz: f32,
    pub lp_end_hz: f32,
    /// Custom impulse response (`ir`/`irspeed`/`irbegin`); `None` = the
    /// generated IR.
    pub ir: Option<IrParams>,
}

/// A custom IR reference: the decoded sample slot plus the
/// `irspeed`/`irbegin` read transform.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IrParams {
    pub sample: crate::sample::SampleId,
    pub speed: f32,
    pub begin: f32,
}

impl IrParams {
    /// Fraction of the source used as the starting offset of the IR walk.
    pub fn clamp_begin(begin: f32) -> f32 {
        begin.clamp(0.0, 1.0)
    }
}

impl crate::ReverbControls {
    /// The parameters that shape the response, independent of send level.
    /// Only the generated impulse uses the fade and lowpass ramp.
    pub fn response_params(self) -> ReverbParams {
        let generated = self.ir.is_none();
        ReverbParams {
            size_secs: self.size_secs,
            fade_secs: if generated { self.fade_secs } else { 0.0 },
            lp_start_hz: if generated { self.lp_start_hz } else { 0.0 },
            lp_end_hz: if generated { self.lp_end_hz } else { 0.0 },
            ir: self.ir.map(|ir| IrParams {
                begin: IrParams::clamp_begin(ir.begin),
                ..ir
            }),
        }
    }
}

/// Largest `roomsize` accepted: the partition count (and with it the
/// callback's multiply-accumulate cost) grows linearly with the tail.
pub const MAX_REVERB_SECONDS: f32 = 10.0;

/// One lowpass biquad in Direct Form 1, coefficients recomputed every
/// sample - how Web Audio runs a biquad whose frequency is under a linear
/// ramp, which the IR's gradual lowpass is.
struct RampedLowpass {
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    last_freq: f64,
}

impl RampedLowpass {
    fn new() -> Self {
        Self {
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
            b0: 0.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            last_freq: f64::NAN,
        }
    }

    #[inline]
    fn update_coefficients(&mut self, frequency_hz: f64, inv_nyquist: f64, inv_2res: f64) {
        // biquad.cc lowpass with Q in dB (0.0001), normalized frequency.
        if frequency_hz != self.last_freq {
            self.last_freq = frequency_hz;
            let frequency = (frequency_hz * inv_nyquist).clamp(0.0, 1.0);
            let (b0, b1, b2, a1, a2) = if frequency == 1.0 {
                (1.0, 0.0, 0.0, 0.0, 0.0)
            } else if frequency > 0.0 {
                let (sine, cosine) = crate::biquad::sin_cos_pi(frequency);
                let alpha = sine * inv_2res;
                let beta = (1.0 - cosine) * 0.5;
                let inv_a0 = (1.0 + alpha).recip();
                (
                    beta * inv_a0,
                    2.0 * beta * inv_a0,
                    beta * inv_a0,
                    -2.0 * cosine * inv_a0,
                    (1.0 - alpha) * inv_a0,
                )
            } else {
                (0.0, 0.0, 0.0, 0.0, 0.0)
            };
            self.b0 = b0;
            self.b1 = b1;
            self.b2 = b2;
            self.a1 = a1;
            self.a2 = a2;
        }
    }

    #[inline]
    fn step(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }

    #[cfg(test)]
    #[inline]
    fn process(&mut self, x: f64, frequency_hz: f64, inv_nyquist: f64, inv_2res: f64) -> f64 {
        self.update_coefficients(frequency_hz, inv_nyquist, inv_2res);
        self.step(x)
    }
}

#[inline]
fn mix_splitmix64(mut z: u64) -> f32 {
    z ^= z >> 30;
    z = z.wrapping_mul(0xBF58476D1CE4E5B9);
    z ^= z >> 27;
    z = z.wrapping_mul(0x94D049BB133111EB);
    z ^= z >> 31;
    ((z >> 40) as f32 / (1u64 << 24) as f32) * 2.0 - 1.0
}

const SPLITMIX_INC: u64 = 0x9E3779B97F4A7C15;

/// Generate raw decayed + faded noise for one IR channel.
#[cfg(test)]
fn generate_noise_channel(
    total_frames: usize,
    fade_frames: usize,
    decay_base: f64,
    noise: &mut u64,
) -> Vec<f32> {
    let mut channel = vec![0.0f32; total_frames];
    let mut envelope = 1.0f64;
    let mut state = *noise;
    let fade_len = fade_frames.min(total_frames);
    let fade_f32 = fade_frames as f32;
    for (j, slot) in channel[..fade_len].iter_mut().enumerate() {
        state = state.wrapping_add(SPLITMIX_INC);
        let value = (f64::from(mix_splitmix64(state)) * envelope) as f32;
        *slot = value * (j as f32 / fade_f32);
        envelope *= decay_base;
    }
    let rest = &mut channel[fade_len..];
    let (chunks, remainder) = rest.as_chunks_mut::<4>();
    for chunk in chunks {
        let s0 = state.wrapping_add(SPLITMIX_INC);
        let s1 = s0.wrapping_add(SPLITMIX_INC);
        let s2 = s1.wrapping_add(SPLITMIX_INC);
        let s3 = s2.wrapping_add(SPLITMIX_INC);
        state = s3;
        let n0 = mix_splitmix64(s0);
        let n1 = mix_splitmix64(s1);
        let n2 = mix_splitmix64(s2);
        let n3 = mix_splitmix64(s3);
        let e0 = envelope;
        let e1 = e0 * decay_base;
        let e2 = e1 * decay_base;
        let e3 = e2 * decay_base;
        envelope = e3 * decay_base;
        chunk[0] = (f64::from(n0) * e0) as f32;
        chunk[1] = (f64::from(n1) * e1) as f32;
        chunk[2] = (f64::from(n2) * e2) as f32;
        chunk[3] = (f64::from(n3) * e3) as f32;
    }
    for slot in remainder {
        state = state.wrapping_add(SPLITMIX_INC);
        *slot = (f64::from(mix_splitmix64(state)) * envelope) as f32;
        envelope *= decay_base;
    }
    *noise = state;
    channel
}

/// Fused stereo IR noise synthesis, gradual AVX2 lowpass filtering (no FMA),
/// and 4-lane RMS sum-of-squares in a single pass. Eliminates intermediate
/// noise buffers and duplicate decay-envelope evaluation while staying
/// bit-identical to two scalar [`generate_channel`] passes plus
/// [`sum_squares_f64`].
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn generate_and_lowpass_avx2(
    left: &mut [std::mem::MaybeUninit<f32>],
    right: &mut [std::mem::MaybeUninit<f32>],
    fade_len: usize,
    fade_f32: f32,
    decay_base: f64,
    mut state_l: u64,
    mut state_r: u64,
    ramp_end: usize,
    lp_start: f64,
    lp_end: f64,
    inv_nyquist: f64,
    inv_2res: f64,
    inv_sr: f64,
    inv_decay: f64,
) -> f64 {
    use std::arch::x86_64::{
        _CMP_GT_OQ, _CMP_LE_OQ, _CMP_LT_OQ, _mm_add_pd, _mm_cvtpd_ps, _mm_cvtps_pd, _mm_cvtss_f32,
        _mm_mul_pd, _mm_set_pd, _mm_set1_pd, _mm_setzero_pd, _mm_shuffle_ps, _mm_storeu_pd,
        _mm_sub_pd, _mm_unpackhi_pd, _mm_unpacklo_pd, _mm256_add_pd, _mm256_and_pd,
        _mm256_blendv_pd, _mm256_castpd256_pd128, _mm256_cmp_pd, _mm256_div_pd,
        _mm256_extractf128_pd, _mm256_max_pd, _mm256_min_pd, _mm256_movemask_pd, _mm256_mul_pd,
        _mm256_set1_pd, _mm256_setr_pd, _mm256_sub_pd,
    };

    let total_frames = left.len();
    let mut x1 = _mm_setzero_pd();
    let mut x2 = _mm_setzero_pd();
    let mut y1 = _mm_setzero_pd();
    let mut y2 = _mm_setzero_pd();
    let mut sq0 = _mm_setzero_pd();
    let mut sq1 = _mm_setzero_pd();
    let mut sq2 = _mm_setzero_pd();
    let mut sq3 = _mm_setzero_pd();
    let mut envelope = 1.0f64;

    macro_rules! step_stereo_sample {
        ($idx:expr, $xl:expr, $xr:expr, $b0:expr, $b1:expr, $b2:expr, $a1:expr, $a2:expr, $sq:ident) => {{
            let x = _mm_set_pd(f64::from($xr), f64::from($xl));
            let y = _mm_sub_pd(
                _mm_sub_pd(
                    _mm_add_pd(
                        _mm_add_pd(_mm_mul_pd($b0, x), _mm_mul_pd($b1, x1)),
                        _mm_mul_pd($b2, x2),
                    ),
                    _mm_mul_pd($a1, y1),
                ),
                _mm_mul_pd($a2, y2),
            );
            x2 = x1;
            x1 = x;
            y2 = y1;
            y1 = y;
            let f = _mm_cvtpd_ps(y);
            left[$idx].write(_mm_cvtss_f32(f));
            right[$idx].write(_mm_cvtss_f32(_mm_shuffle_ps::<1>(f, f)));
            let yf = _mm_cvtps_pd(f);
            $sq = _mm_add_pd($sq, _mm_mul_pd(yf, yf));
        }};
    }

    const TILE: usize = 256;
    let mut tmp_l = [0.0f32; TILE];
    let mut tmp_r = [0.0f32; TILE];

    let mut fill_tile = |base: usize, dst_l: &mut [f32], dst_r: &mut [f32]| {
        let len = dst_l.len();
        let mut i = 0usize;
        while i < len && base + i < fade_len {
            state_l = state_l.wrapping_add(SPLITMIX_INC);
            state_r = state_r.wrapping_add(SPLITMIX_INC);
            let s = (base + i) as f32 / fade_f32;
            dst_l[i] = ((f64::from(mix_splitmix64(state_l)) * envelope) as f32) * s;
            dst_r[i] = ((f64::from(mix_splitmix64(state_r)) * envelope) as f32) * s;
            envelope *= decay_base;
            i += 1;
        }
        while i + 4 <= len {
            let sl0 = state_l.wrapping_add(SPLITMIX_INC);
            let sl1 = sl0.wrapping_add(SPLITMIX_INC);
            let sl2 = sl1.wrapping_add(SPLITMIX_INC);
            let sl3 = sl2.wrapping_add(SPLITMIX_INC);
            state_l = sl3;
            let sr0 = state_r.wrapping_add(SPLITMIX_INC);
            let sr1 = sr0.wrapping_add(SPLITMIX_INC);
            let sr2 = sr1.wrapping_add(SPLITMIX_INC);
            let sr3 = sr2.wrapping_add(SPLITMIX_INC);
            state_r = sr3;
            let e0 = envelope;
            let e1 = e0 * decay_base;
            let e2 = e1 * decay_base;
            let e3 = e2 * decay_base;
            envelope = e3 * decay_base;
            dst_l[i] = (f64::from(mix_splitmix64(sl0)) * e0) as f32;
            dst_l[i + 1] = (f64::from(mix_splitmix64(sl1)) * e1) as f32;
            dst_l[i + 2] = (f64::from(mix_splitmix64(sl2)) * e2) as f32;
            dst_l[i + 3] = (f64::from(mix_splitmix64(sl3)) * e3) as f32;
            dst_r[i] = (f64::from(mix_splitmix64(sr0)) * e0) as f32;
            dst_r[i + 1] = (f64::from(mix_splitmix64(sr1)) * e1) as f32;
            dst_r[i + 2] = (f64::from(mix_splitmix64(sr2)) * e2) as f32;
            dst_r[i + 3] = (f64::from(mix_splitmix64(sr3)) * e3) as f32;
            i += 4;
        }
        while i < len {
            state_l = state_l.wrapping_add(SPLITMIX_INC);
            state_r = state_r.wrapping_add(SPLITMIX_INC);
            dst_l[i] = (f64::from(mix_splitmix64(state_l)) * envelope) as f32;
            dst_r[i] = (f64::from(mix_splitmix64(state_r)) * envelope) as f32;
            envelope *= decay_base;
            i += 1;
        }
    };

    let mut j = 0usize;
    if ramp_end > 0 && lp_start != lp_end {
        let lp_span = lp_end - lp_start;
        let zero = _mm256_set1_pd(0.0);
        let one = _mm256_set1_pd(1.0);
        let neg_one = _mm256_set1_pd(-1.0);
        let half = _mm256_set1_pd(0.5);
        let quarter = _mm256_set1_pd(0.25);
        let two = _mm256_set1_pd(2.0);
        let neg_two = _mm256_set1_pd(-2.0);
        let pi = _mm256_set1_pd(std::f64::consts::PI);

        let lp_start_v = _mm256_set1_pd(lp_start);
        let lp_span_v = _mm256_set1_pd(lp_span);
        let inv_sr_v = _mm256_set1_pd(inv_sr);
        let inv_decay_v = _mm256_set1_pd(inv_decay);
        let inv_nyquist_v = _mm256_set1_pd(inv_nyquist);
        let inv_2res_v = _mm256_set1_pd(inv_2res);

        let s1 = _mm256_set1_pd(-1.0 / 6.0);
        let s2 = _mm256_set1_pd(1.0 / 120.0);
        let s3 = _mm256_set1_pd(-1.0 / 5_040.0);
        let s4 = _mm256_set1_pd(1.0 / 362_880.0);
        let s5 = _mm256_set1_pd(-1.0 / 39_916_800.0);
        let s6 = _mm256_set1_pd(1.0 / 6_227_020_800.0);
        let s7 = _mm256_set1_pd(-1.0 / 1_307_674_368_000.0);

        let c1 = _mm256_set1_pd(-0.5);
        let c2 = _mm256_set1_pd(1.0 / 24.0);
        let c3 = _mm256_set1_pd(-1.0 / 720.0);
        let c4 = _mm256_set1_pd(1.0 / 40_320.0);
        let c5 = _mm256_set1_pd(-1.0 / 3_628_800.0);
        let c6 = _mm256_set1_pd(1.0 / 479_001_600.0);
        let c7 = _mm256_set1_pd(-1.0 / 87_178_291_200.0);

        let mut scalar_fallback = RampedLowpass::new();
        while j < ramp_end {
            let chunk = (ramp_end - j).min(TILE);
            fill_tile(j, &mut tmp_l[..chunk], &mut tmp_r[..chunk]);
            let mut k_tile = 0usize;
            while k_tile + 4 <= chunk {
                let idx = j + k_tile;
                let jf = idx as f64;
                let jv = _mm256_setr_pd(jf, jf + 1.0, jf + 2.0, jf + 3.0);
                let t = _mm256_mul_pd(jv, inv_sr_v);
                let freq_hz = _mm256_add_pd(
                    lp_start_v,
                    _mm256_mul_pd(lp_span_v, _mm256_mul_pd(t, inv_decay_v)),
                );
                let freq = _mm256_min_pd(
                    one,
                    _mm256_max_pd(zero, _mm256_mul_pd(freq_hz, inv_nyquist_v)),
                );
                let gt0 = _mm256_cmp_pd::<_CMP_GT_OQ>(freq, zero);
                let lt1 = _mm256_cmp_pd::<_CMP_LT_OQ>(freq, one);
                if _mm256_movemask_pd(_mm256_and_pd(gt0, lt1)) == 0xF {
                    let le_half = _mm256_cmp_pd::<_CMP_LE_OQ>(freq, half);
                    let g = _mm256_blendv_pd(_mm256_sub_pd(one, freq), freq, le_half);
                    let cos_sign = _mm256_blendv_pd(neg_one, one, le_half);
                    let le_quarter = _mm256_cmp_pd::<_CMP_LE_OQ>(g, quarter);
                    let u = _mm256_blendv_pd(_mm256_sub_pd(half, g), g, le_quarter);
                    let x = _mm256_mul_pd(pi, u);
                    let x2 = _mm256_mul_pd(x, x);

                    let mut ps = _mm256_add_pd(s6, _mm256_mul_pd(x2, s7));
                    ps = _mm256_add_pd(s5, _mm256_mul_pd(x2, ps));
                    ps = _mm256_add_pd(s4, _mm256_mul_pd(x2, ps));
                    ps = _mm256_add_pd(s3, _mm256_mul_pd(x2, ps));
                    ps = _mm256_add_pd(s2, _mm256_mul_pd(x2, ps));
                    ps = _mm256_add_pd(s1, _mm256_mul_pd(x2, ps));
                    let s = _mm256_mul_pd(x, _mm256_add_pd(one, _mm256_mul_pd(x2, ps)));

                    let mut pc = _mm256_add_pd(c6, _mm256_mul_pd(x2, c7));
                    pc = _mm256_add_pd(c5, _mm256_mul_pd(x2, pc));
                    pc = _mm256_add_pd(c4, _mm256_mul_pd(x2, pc));
                    pc = _mm256_add_pd(c3, _mm256_mul_pd(x2, pc));
                    pc = _mm256_add_pd(c2, _mm256_mul_pd(x2, pc));
                    pc = _mm256_add_pd(c1, _mm256_mul_pd(x2, pc));
                    let c = _mm256_add_pd(one, _mm256_mul_pd(x2, pc));

                    let sine = _mm256_blendv_pd(c, s, le_quarter);
                    let cos_raw = _mm256_blendv_pd(s, c, le_quarter);
                    let cosine = _mm256_mul_pd(cos_sign, cos_raw);

                    let alpha = _mm256_mul_pd(sine, inv_2res_v);
                    let beta = _mm256_mul_pd(_mm256_sub_pd(one, cosine), half);
                    let inv_a0 = _mm256_div_pd(one, _mm256_add_pd(one, alpha));
                    let b0 = _mm256_mul_pd(beta, inv_a0);
                    let b1 = _mm256_mul_pd(_mm256_mul_pd(two, beta), inv_a0);
                    let a1 = _mm256_mul_pd(_mm256_mul_pd(neg_two, cosine), inv_a0);
                    let a2 = _mm256_mul_pd(_mm256_sub_pd(one, alpha), inv_a0);

                    let b0_lo = _mm256_castpd256_pd128(b0);
                    let b0_hi = _mm256_extractf128_pd::<1>(b0);
                    let b1_lo = _mm256_castpd256_pd128(b1);
                    let b1_hi = _mm256_extractf128_pd::<1>(b1);
                    let a1_lo = _mm256_castpd256_pd128(a1);
                    let a1_hi = _mm256_extractf128_pd::<1>(a1);
                    let a2_lo = _mm256_castpd256_pd128(a2);
                    let a2_hi = _mm256_extractf128_pd::<1>(a2);

                    let b0_0 = _mm_unpacklo_pd(b0_lo, b0_lo);
                    step_stereo_sample!(
                        idx,
                        tmp_l[k_tile],
                        tmp_r[k_tile],
                        b0_0,
                        _mm_unpacklo_pd(b1_lo, b1_lo),
                        b0_0,
                        _mm_unpacklo_pd(a1_lo, a1_lo),
                        _mm_unpacklo_pd(a2_lo, a2_lo),
                        sq0
                    );
                    let b0_1 = _mm_unpackhi_pd(b0_lo, b0_lo);
                    step_stereo_sample!(
                        idx + 1,
                        tmp_l[k_tile + 1],
                        tmp_r[k_tile + 1],
                        b0_1,
                        _mm_unpackhi_pd(b1_lo, b1_lo),
                        b0_1,
                        _mm_unpackhi_pd(a1_lo, a1_lo),
                        _mm_unpackhi_pd(a2_lo, a2_lo),
                        sq1
                    );
                    let b0_2 = _mm_unpacklo_pd(b0_hi, b0_hi);
                    step_stereo_sample!(
                        idx + 2,
                        tmp_l[k_tile + 2],
                        tmp_r[k_tile + 2],
                        b0_2,
                        _mm_unpacklo_pd(b1_hi, b1_hi),
                        b0_2,
                        _mm_unpacklo_pd(a1_hi, a1_hi),
                        _mm_unpacklo_pd(a2_hi, a2_hi),
                        sq2
                    );
                    let b0_3 = _mm_unpackhi_pd(b0_hi, b0_hi);
                    step_stereo_sample!(
                        idx + 3,
                        tmp_l[k_tile + 3],
                        tmp_r[k_tile + 3],
                        b0_3,
                        _mm_unpackhi_pd(b1_hi, b1_hi),
                        b0_3,
                        _mm_unpackhi_pd(a1_hi, a1_hi),
                        _mm_unpackhi_pd(a2_hi, a2_hi),
                        sq3
                    );
                } else {
                    for k in 0..4 {
                        let t = (idx + k) as f64 * inv_sr;
                        let frequency = lp_start + lp_span * (t * inv_decay);
                        scalar_fallback.update_coefficients(frequency, inv_nyquist, inv_2res);
                        let b0v = _mm_set1_pd(scalar_fallback.b0);
                        let b1v = _mm_set1_pd(scalar_fallback.b1);
                        let b2v = _mm_set1_pd(scalar_fallback.b2);
                        let a1v = _mm_set1_pd(scalar_fallback.a1);
                        let a2v = _mm_set1_pd(scalar_fallback.a2);
                        let xl = tmp_l[k_tile + k];
                        let xr = tmp_r[k_tile + k];
                        match k {
                            0 => step_stereo_sample!(idx, xl, xr, b0v, b1v, b2v, a1v, a2v, sq0),
                            1 => {
                                step_stereo_sample!(idx + 1, xl, xr, b0v, b1v, b2v, a1v, a2v, sq1)
                            }
                            2 => {
                                step_stereo_sample!(idx + 2, xl, xr, b0v, b1v, b2v, a1v, a2v, sq2)
                            }
                            _ => {
                                step_stereo_sample!(idx + 3, xl, xr, b0v, b1v, b2v, a1v, a2v, sq3)
                            }
                        }
                    }
                }
                k_tile += 4;
            }
            while k_tile < chunk {
                let idx = j + k_tile;
                let t = idx as f64 * inv_sr;
                let frequency = lp_start + lp_span * (t * inv_decay);
                scalar_fallback.update_coefficients(frequency, inv_nyquist, inv_2res);
                let b0v = _mm_set1_pd(scalar_fallback.b0);
                let b1v = _mm_set1_pd(scalar_fallback.b1);
                let b2v = _mm_set1_pd(scalar_fallback.b2);
                let a1v = _mm_set1_pd(scalar_fallback.a1);
                let a2v = _mm_set1_pd(scalar_fallback.a2);
                let xl = tmp_l[k_tile];
                let xr = tmp_r[k_tile];
                match idx & 3 {
                    0 => step_stereo_sample!(idx, xl, xr, b0v, b1v, b2v, a1v, a2v, sq0),
                    1 => step_stereo_sample!(idx, xl, xr, b0v, b1v, b2v, a1v, a2v, sq1),
                    2 => step_stereo_sample!(idx, xl, xr, b0v, b1v, b2v, a1v, a2v, sq2),
                    _ => step_stereo_sample!(idx, xl, xr, b0v, b1v, b2v, a1v, a2v, sq3),
                }
                k_tile += 1;
            }
            j += chunk;
        }
    }

    if j < total_frames {
        let mut tail_coeff = RampedLowpass::new();
        tail_coeff.update_coefficients(lp_end, inv_nyquist, inv_2res);
        let b0v = _mm_set1_pd(tail_coeff.b0);
        let b1v = _mm_set1_pd(tail_coeff.b1);
        let b2v = _mm_set1_pd(tail_coeff.b2);
        let a1v = _mm_set1_pd(tail_coeff.a1);
        let a2v = _mm_set1_pd(tail_coeff.a2);
        while j < total_frames {
            let chunk = (total_frames - j).min(TILE);
            fill_tile(j, &mut tmp_l[..chunk], &mut tmp_r[..chunk]);
            let mut k_tile = 0usize;
            while k_tile < chunk && ((j + k_tile) & 3) != 0 {
                let idx = j + k_tile;
                let xl = tmp_l[k_tile];
                let xr = tmp_r[k_tile];
                match idx & 3 {
                    1 => step_stereo_sample!(idx, xl, xr, b0v, b1v, b2v, a1v, a2v, sq1),
                    2 => step_stereo_sample!(idx, xl, xr, b0v, b1v, b2v, a1v, a2v, sq2),
                    _ => step_stereo_sample!(idx, xl, xr, b0v, b1v, b2v, a1v, a2v, sq3),
                }
                k_tile += 1;
            }
            while k_tile + 4 <= chunk {
                let idx = j + k_tile;
                step_stereo_sample!(
                    idx,
                    tmp_l[k_tile],
                    tmp_r[k_tile],
                    b0v,
                    b1v,
                    b2v,
                    a1v,
                    a2v,
                    sq0
                );
                step_stereo_sample!(
                    idx + 1,
                    tmp_l[k_tile + 1],
                    tmp_r[k_tile + 1],
                    b0v,
                    b1v,
                    b2v,
                    a1v,
                    a2v,
                    sq1
                );
                step_stereo_sample!(
                    idx + 2,
                    tmp_l[k_tile + 2],
                    tmp_r[k_tile + 2],
                    b0v,
                    b1v,
                    b2v,
                    a1v,
                    a2v,
                    sq2
                );
                step_stereo_sample!(
                    idx + 3,
                    tmp_l[k_tile + 3],
                    tmp_r[k_tile + 3],
                    b0v,
                    b1v,
                    b2v,
                    a1v,
                    a2v,
                    sq3
                );
                k_tile += 4;
            }
            while k_tile < chunk {
                let idx = j + k_tile;
                let xl = tmp_l[k_tile];
                let xr = tmp_r[k_tile];
                match idx & 3 {
                    0 => step_stereo_sample!(idx, xl, xr, b0v, b1v, b2v, a1v, a2v, sq0),
                    1 => step_stereo_sample!(idx, xl, xr, b0v, b1v, b2v, a1v, a2v, sq1),
                    2 => step_stereo_sample!(idx, xl, xr, b0v, b1v, b2v, a1v, a2v, sq2),
                    _ => step_stereo_sample!(idx, xl, xr, b0v, b1v, b2v, a1v, a2v, sq3),
                }
                k_tile += 1;
            }
            j += chunk;
        }
    }

    let sum_pair = _mm_add_pd(_mm_add_pd(sq0, sq1), _mm_add_pd(sq2, sq3));
    let mut lanes = [0.0f64; 2];
    // SAFETY: `lanes` is a 2-element `f64` array valid for 16-byte unaligned store.
    unsafe { _mm_storeu_pd(lanes.as_mut_ptr(), sum_pair) };
    lanes[0] + lanes[1]
}

/// Both channels of the generated impulse response plus the 4-lane sum of
/// squared samples across both channels, sharing one decay envelope and one
/// ramped-lowpass coefficient evaluation per frame while preserving the exact
/// sequential noise stream and bit-identical per-channel filtering.
fn generate_stereo_channels_and_norm(
    sample_rate: u32,
    params: ReverbParams,
    noise: &mut u64,
) -> (Vec<f32>, Vec<f32>, f64) {
    let sr = f64::from(sample_rate);
    let decay_time = f64::from(params.size_secs.clamp(0.001, MAX_REVERB_SECONDS));
    let total_time = decay_time * 1.5;
    let decay_frames = (decay_time * sr).round().max(1.0);
    let total_frames = (total_time * sr).round() as usize;
    let fade_frames = (f64::from(params.fade_secs.max(0.0)) * sr).round() as usize;
    let fade_len = fade_frames.min(total_frames);
    let fade_f32 = fade_frames as f32;
    // 60 dB is a factor of 1000 in amplitude.
    let decay_base = (1.0f64 / 1000.0).powf(1.0 / decay_frames);

    // SplitMix64 has O(1) jump-ahead so left and right stream together while
    // matching drawing `left` completely then `right` completely.
    let state_l = *noise;
    let state_r = state_l.wrapping_add((total_frames as u64).wrapping_mul(SPLITMIX_INC));
    *noise = state_r.wrapping_add((total_frames as u64).wrapping_mul(SPLITMIX_INC));

    let mut left: Vec<f32> = Vec::with_capacity(total_frames);
    let mut right: Vec<f32> = Vec::with_capacity(total_frames);
    let left_dst = &mut left.spare_capacity_mut()[..total_frames];
    let right_dst = &mut right.spare_capacity_mut()[..total_frames];

    // applyGradualLowpass: skipped entirely when lpFreqStart is 0.
    let sum_sq = if params.lp_start_hz != 0.0 {
        let lp_start = f64::from(params.lp_start_hz).min(sr / 2.0);
        let lp_end = f64::from(params.lp_end_hz).min(sr / 2.0);
        let inv_nyquist = 2.0 / sr;
        let inv_2res = 0.5 / 10.0f64.powf(0.0001 / 20.0);
        let inv_sr = 1.0 / sr;
        let inv_decay = 1.0 / decay_time;

        let mut ramp_end = (decay_frames as usize).min(total_frames);
        while ramp_end > 0 && ((ramp_end - 1) as f64 * inv_sr) >= decay_time {
            ramp_end -= 1;
        }
        while ramp_end < total_frames && (ramp_end as f64 * inv_sr) < decay_time {
            ramp_end += 1;
        }

        #[cfg(target_arch = "x86_64")]
        let avx2_sum = if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 feature verified above; `left_dst` and `right_dst`
            // both have length `total_frames >= ramp_end`, and every element
            // `0..total_frames` is written by `generate_and_lowpass_avx2`.
            Some(unsafe {
                generate_and_lowpass_avx2(
                    left_dst,
                    right_dst,
                    fade_len,
                    fade_f32,
                    decay_base,
                    state_l,
                    state_r,
                    ramp_end,
                    lp_start,
                    lp_end,
                    inv_nyquist,
                    inv_2res,
                    inv_sr,
                    inv_decay,
                )
            })
        } else {
            None
        };
        #[cfg(not(target_arch = "x86_64"))]
        let avx2_sum: Option<f64> = None;

        if let Some(sum) = avx2_sum {
            sum
        } else {
            let mut left_filter = RampedLowpass::new();
            let mut right_filter = RampedLowpass::new();
            let effective_ramp = if lp_start == lp_end { 0 } else { ramp_end };
            let lp_span = lp_end - lp_start;
            let mut sl = state_l;
            let mut sr_state = state_r;
            let mut envelope = 1.0f64;
            let mut sq_l = [0.0f64; 4];
            let mut sq_r = [0.0f64; 4];
            for j in 0..effective_ramp {
                sl = sl.wrapping_add(SPLITMIX_INC);
                sr_state = sr_state.wrapping_add(SPLITMIX_INC);
                let mut nl = (f64::from(mix_splitmix64(sl)) * envelope) as f32;
                let mut nr = (f64::from(mix_splitmix64(sr_state)) * envelope) as f32;
                if j < fade_len {
                    let s = j as f32 / fade_f32;
                    nl *= s;
                    nr *= s;
                }
                envelope *= decay_base;
                let t = j as f64 * inv_sr;
                let frequency = lp_start + lp_span * (t * inv_decay);
                left_filter.update_coefficients(frequency, inv_nyquist, inv_2res);
                right_filter.b0 = left_filter.b0;
                right_filter.b1 = left_filter.b1;
                right_filter.b2 = left_filter.b2;
                right_filter.a1 = left_filter.a1;
                right_filter.a2 = left_filter.a2;
                let ol = left_filter.step(f64::from(nl)) as f32;
                let or = right_filter.step(f64::from(nr)) as f32;
                left_dst[j].write(ol);
                right_dst[j].write(or);
                let dl = f64::from(ol);
                let dr = f64::from(or);
                sq_l[j & 3] += dl * dl;
                sq_r[j & 3] += dr * dr;
            }
            if effective_ramp < total_frames {
                left_filter.update_coefficients(lp_end, inv_nyquist, inv_2res);
                right_filter.b0 = left_filter.b0;
                right_filter.b1 = left_filter.b1;
                right_filter.b2 = left_filter.b2;
                right_filter.a1 = left_filter.a1;
                right_filter.a2 = left_filter.a2;
                for j in effective_ramp..total_frames {
                    sl = sl.wrapping_add(SPLITMIX_INC);
                    sr_state = sr_state.wrapping_add(SPLITMIX_INC);
                    let mut nl = (f64::from(mix_splitmix64(sl)) * envelope) as f32;
                    let mut nr = (f64::from(mix_splitmix64(sr_state)) * envelope) as f32;
                    if j < fade_len {
                        let s = j as f32 / fade_f32;
                        nl *= s;
                        nr *= s;
                    }
                    envelope *= decay_base;
                    let ol = left_filter.step(f64::from(nl)) as f32;
                    let or = right_filter.step(f64::from(nr)) as f32;
                    left_dst[j].write(ol);
                    right_dst[j].write(or);
                    let dl = f64::from(ol);
                    let dr = f64::from(or);
                    sq_l[j & 3] += dl * dl;
                    sq_r[j & 3] += dr * dr;
                }
            }
            ((sq_l[0] + sq_l[1]) + (sq_l[2] + sq_l[3]))
                + ((sq_r[0] + sq_r[1]) + (sq_r[2] + sq_r[3]))
        }
    } else {
        let mut sl = state_l;
        let mut sr_state = state_r;
        let mut envelope = 1.0f64;
        let mut sq_l = [0.0f64; 4];
        let mut sq_r = [0.0f64; 4];
        let mut j = 0usize;
        while j < fade_len {
            sl = sl.wrapping_add(SPLITMIX_INC);
            sr_state = sr_state.wrapping_add(SPLITMIX_INC);
            let s = j as f32 / fade_f32;
            let nl = ((f64::from(mix_splitmix64(sl)) * envelope) as f32) * s;
            let nr = ((f64::from(mix_splitmix64(sr_state)) * envelope) as f32) * s;
            envelope *= decay_base;
            left_dst[j].write(nl);
            right_dst[j].write(nr);
            let dl = f64::from(nl);
            let dr = f64::from(nr);
            sq_l[j & 3] += dl * dl;
            sq_r[j & 3] += dr * dr;
            j += 1;
        }
        while j < total_frames && (j & 3) != 0 {
            sl = sl.wrapping_add(SPLITMIX_INC);
            sr_state = sr_state.wrapping_add(SPLITMIX_INC);
            let nl = (f64::from(mix_splitmix64(sl)) * envelope) as f32;
            let nr = (f64::from(mix_splitmix64(sr_state)) * envelope) as f32;
            envelope *= decay_base;
            left_dst[j].write(nl);
            right_dst[j].write(nr);
            let dl = f64::from(nl);
            let dr = f64::from(nr);
            sq_l[j & 3] += dl * dl;
            sq_r[j & 3] += dr * dr;
            j += 1;
        }
        while j + 4 <= total_frames {
            let sl0 = sl.wrapping_add(SPLITMIX_INC);
            let sl1 = sl0.wrapping_add(SPLITMIX_INC);
            let sl2 = sl1.wrapping_add(SPLITMIX_INC);
            let sl3 = sl2.wrapping_add(SPLITMIX_INC);
            sl = sl3;
            let sr0 = sr_state.wrapping_add(SPLITMIX_INC);
            let sr1 = sr0.wrapping_add(SPLITMIX_INC);
            let sr2 = sr1.wrapping_add(SPLITMIX_INC);
            let sr3 = sr2.wrapping_add(SPLITMIX_INC);
            sr_state = sr3;
            let e0 = envelope;
            let e1 = e0 * decay_base;
            let e2 = e1 * decay_base;
            let e3 = e2 * decay_base;
            envelope = e3 * decay_base;
            let l0 = (f64::from(mix_splitmix64(sl0)) * e0) as f32;
            let l1 = (f64::from(mix_splitmix64(sl1)) * e1) as f32;
            let l2 = (f64::from(mix_splitmix64(sl2)) * e2) as f32;
            let l3 = (f64::from(mix_splitmix64(sl3)) * e3) as f32;
            let r0 = (f64::from(mix_splitmix64(sr0)) * e0) as f32;
            let r1 = (f64::from(mix_splitmix64(sr1)) * e1) as f32;
            let r2 = (f64::from(mix_splitmix64(sr2)) * e2) as f32;
            let r3 = (f64::from(mix_splitmix64(sr3)) * e3) as f32;
            left_dst[j].write(l0);
            left_dst[j + 1].write(l1);
            left_dst[j + 2].write(l2);
            left_dst[j + 3].write(l3);
            right_dst[j].write(r0);
            right_dst[j + 1].write(r1);
            right_dst[j + 2].write(r2);
            right_dst[j + 3].write(r3);
            let (dl0, dl1, dl2, dl3) = (f64::from(l0), f64::from(l1), f64::from(l2), f64::from(l3));
            let (dr0, dr1, dr2, dr3) = (f64::from(r0), f64::from(r1), f64::from(r2), f64::from(r3));
            sq_l[0] += dl0 * dl0;
            sq_l[1] += dl1 * dl1;
            sq_l[2] += dl2 * dl2;
            sq_l[3] += dl3 * dl3;
            sq_r[0] += dr0 * dr0;
            sq_r[1] += dr1 * dr1;
            sq_r[2] += dr2 * dr2;
            sq_r[3] += dr3 * dr3;
            j += 4;
        }
        while j < total_frames {
            sl = sl.wrapping_add(SPLITMIX_INC);
            sr_state = sr_state.wrapping_add(SPLITMIX_INC);
            let nl = (f64::from(mix_splitmix64(sl)) * envelope) as f32;
            let nr = (f64::from(mix_splitmix64(sr_state)) * envelope) as f32;
            envelope *= decay_base;
            left_dst[j].write(nl);
            right_dst[j].write(nr);
            let dl = f64::from(nl);
            let dr = f64::from(nr);
            sq_l[j & 3] += dl * dl;
            sq_r[j & 3] += dr * dr;
            j += 1;
        }
        ((sq_l[0] + sq_l[1]) + (sq_l[2] + sq_l[3])) + ((sq_r[0] + sq_r[1]) + (sq_r[2] + sq_r[3]))
    };

    // SAFETY: every branch above wrote every slot `0..total_frames` of both
    // `left_dst` and `right_dst`.
    unsafe {
        left.set_len(total_frames);
        right.set_len(total_frames);
    }
    (left, right, sum_sq)
}

/// One channel of the generated impulse response.
#[cfg(test)]
fn generate_channel(sample_rate: u32, params: ReverbParams, noise: &mut u64) -> Vec<f32> {
    let sr = f64::from(sample_rate);
    let decay_time = f64::from(params.size_secs.clamp(0.001, MAX_REVERB_SECONDS));
    let total_time = decay_time * 1.5;
    let decay_frames = (decay_time * sr).round().max(1.0);
    let total_frames = (total_time * sr).round() as usize;
    let fade_frames = (f64::from(params.fade_secs.max(0.0)) * sr).round() as usize;
    let decay_base = (1.0f64 / 1000.0).powf(1.0 / decay_frames);

    let mut channel = generate_noise_channel(total_frames, fade_frames, decay_base, noise);

    if params.lp_start_hz != 0.0 {
        let lp_start = f64::from(params.lp_start_hz).min(sr / 2.0);
        let lp_end = f64::from(params.lp_end_hz).min(sr / 2.0);
        let inv_nyquist = 2.0 / sr;
        let inv_2res = 0.5 / 10.0f64.powf(0.0001 / 20.0);
        let inv_sr = 1.0 / sr;
        let inv_decay = 1.0 / decay_time;
        let mut filter = RampedLowpass::new();
        for (j, value) in channel.iter_mut().enumerate() {
            let t = j as f64 * inv_sr;
            let frequency = if t >= decay_time {
                lp_end
            } else {
                lp_start + (lp_end - lp_start) * (t * inv_decay)
            };
            *value = filter.process(f64::from(*value), frequency, inv_nyquist, inv_2res) as f32;
        }
    }
    channel
}

/// Where the head stops and the first coarse tail stage begins, in samples.
///
/// The head stays at [`REVERB_BLOCK`] (128 frames, 16 partitions covering
/// `[0, 2048)`) so a note is heard within one 128-frame callback. Later IR
/// offsets step up to `2048` (`[2048, 8192)`) and `8192` (`[8192, end)`),
/// keeping every FFT size an L2-resident power of four (`256`, `4096`, `16384`)
/// with zero extra latency.
const TAIL_START: usize = 2_048;
const TAIL_STAGE_COUNT: usize = 2;
const TAIL_STAGES: [(usize, usize); TAIL_STAGE_COUNT] = [(2_048, 8_192), (8_192, usize::MAX)];

/// Impulse responses shorter than this stay on two stages (`128` + `2048`) to
/// avoid paying an extra 16384-point FFT pair for only 1-2 far partitions.
const FAR_STAGE_MIN_IR: usize = 24_576;

#[inline]
fn stage_bounds_for_ir(ir_len: usize) -> [(usize, usize); TAIL_STAGE_COUNT] {
    if ir_len <= FAR_STAGE_MIN_IR {
        [(2_048, usize::MAX), (usize::MAX, usize::MAX)]
    } else {
        TAIL_STAGES
    }
}

/// Allocate a zero-initialized `Arc<[f32]>` directly so partition spectra
/// never pay for a temporary `Vec<f32>` copy and free on `into()`.
#[inline]
fn alloc_zeroed_arc_f32(len: usize) -> Arc<[f32]> {
    let uninit = Arc::<[f32]>::new_zeroed_slice(len);
    // SAFETY: all-zero bit pattern is valid `0.0f32`.
    unsafe { uninit.assume_init() }
}

/// Copy the lower Hermitian half-spectrum (`bins` complex bins) into one
/// interleaved-8 split-complex row (`[re0..re7, im0..im7]` per 8-bin block).
#[inline]
fn copy_half_to_split(src: &[Complex<f32>], dst_row: &mut [f32], bins: usize) {
    let blocks8 = bins.div_ceil(8);
    let last_off = (blocks8 - 1) * 16;
    dst_row[last_off..last_off + 16].fill(0.0);
    for (k, c) in src.iter().enumerate().take(bins) {
        let off = (k >> 3) * 16 + (k & 7);
        dst_row[off] = c.re;
        dst_row[off + 8] = c.im;
    }
}

/// Fill a full Hermitian spectrum (`fft_size` bins) from a split-complex lower
/// half-spectrum (`bins = fft_size / 2 + 1`).
#[inline]
fn fill_hermitian_from_split(re: &[f32], im: &[f32], spectrum: &mut [Complex<f32>]) {
    let len = spectrum.len();
    let half = len / 2;
    spectrum[0] = Complex::new(re[0], im[0]);
    spectrum[half] = Complex::new(re[half], im[half]);
    for k in 1..half {
        let r = re[k];
        let i = im[k];
        spectrum[k] = Complex::new(r, i);
        spectrum[len - k] = Complex::new(r, -i);
    }
}

/// Update `silent_frames` over a contiguous slice identically to the
/// per-sample silence counter.
#[inline]
fn update_silent_frames(silent_frames: &mut usize, samples: &[f32]) {
    if let Some(last_loud) = samples.iter().rposition(|&s| s.abs() > SILENCE_EPSILON) {
        *silent_frames = samples.len() - 1 - last_loud;
    } else {
        *silent_frames = silent_frames.saturating_add(samples.len());
    }
}

/// One coarse stage of a Gardner non-uniform partitioned convolution.
///
/// Handles impulse-response offsets `[block_size, stage_end)`. Because every
/// offset it owns is at least one `block_size` old, a hop computes the NEXT
/// block of output from input it already has, adding zero latency.
struct TailConvolver {
    kernel: ConvolutionKernel,
    block_size: usize,
    fft_size: usize,
    bins: usize,
    fft: Arc<dyn Fft<f32>>,
    ifft: Arc<dyn Fft<f32>>,
    /// Flat split-complex Hermitian half-spectra (`partition_count * 2 * bins`:
    /// `[re: bins, im: bins]` per partition), shared across reverbs from one
    /// [`ReverbResponse`].
    partitions: Arc<[f32]>,
    partition_count: usize,
    /// Flat split-complex input history (`partition_count * 2 * bins`, or empty
    /// when held inside a [`ReverbResponse`]).
    history: Box<[f32]>,
    head: usize,
    /// Number of hops written into `history` since creation or reset, capped
    /// at `partition_count`. Slots at lags `>= filled` are guaranteed exact `+0.0`.
    filled: usize,
    previous_block: Vec<f32>,
    stage: Vec<f32>,
    stage_fill: usize,
    work: Vec<Complex<f32>>,
    acc_re: Box<[f32]>,
    acc_im: Box<[f32]>,
    scratch: Vec<Complex<f32>>,
    scratch_len: usize,
    /// Output for the block now being played, produced one hop ahead.
    wet: Vec<f32>,
    wet_read: usize,
    /// Silent frames a reset stages, a multiple of [`REVERB_BLOCK`]. It moves
    /// the tail hops on the head clock, see [`OrbitReverb::spread_tail_hops`].
    phase: usize,
}

impl TailConvolver {
    fn approx_bytes(&self) -> usize {
        let complex = std::mem::size_of::<Complex<f32>>();
        let f32_size = std::mem::size_of::<f32>();
        (self.work.len() + self.scratch.len()) * complex
            + (self.partitions.len()
                + self.history.len()
                + self.acc_re.len()
                + self.acc_im.len()
                + self.previous_block.len()
                + self.stage.len()
                + self.wet.len())
                * f32_size
    }

    #[allow(clippy::too_many_arguments)]
    fn from_partitions(
        block_size: usize,
        partitions: Arc<[f32]>,
        partition_count: usize,
        fft: Arc<dyn Fft<f32>>,
        ifft: Arc<dyn Fft<f32>>,
        scratch_len: usize,
        work: Option<Vec<Complex<f32>>>,
        scratch: Option<Vec<Complex<f32>>>,
        allocate_workspace: bool,
        kernel: ConvolutionKernel,
    ) -> Self {
        let fft_size = 2 * block_size;
        let bins = block_size + 1;
        let row_stride = split_row_stride(bins);
        let acc_len = bins.div_ceil(8) * 8;
        let history = vec![0.0f32; partition_count * row_stride].into_boxed_slice();
        let work = work.unwrap_or_else(|| {
            if allocate_workspace {
                vec![Complex::default(); fft_size]
            } else {
                Vec::new()
            }
        });
        let scratch = scratch.unwrap_or_else(|| {
            if allocate_workspace {
                vec![Complex::default(); scratch_len]
            } else {
                Vec::new()
            }
        });
        Self {
            kernel,
            block_size,
            fft_size,
            bins,
            fft,
            ifft,
            partitions,
            partition_count,
            history,
            head: 0,
            filled: 0,
            previous_block: vec![0.0; block_size],
            stage: vec![0.0; block_size],
            stage_fill: 0,
            work,
            acc_re: vec![0.0f32; acc_len].into_boxed_slice(),
            acc_im: vec![0.0f32; acc_len].into_boxed_slice(),
            scratch,
            scratch_len,
            wet: vec![0.0; block_size],
            wet_read: 0,
            phase: 0,
        }
    }

    fn stage_slice(ir: &[f32], start: usize, end: usize) -> Option<&[f32]> {
        let end = end.min(ir.len());
        (start < end).then(|| &ir[start..end])
    }

    /// Build one coarse tail stage covering `ir[block_size..stage_end]`.
    fn new_stage(
        ir: &[f32],
        scale: f64,
        block_size: usize,
        stage_end: usize,
        planner: &mut FftPlanSource,
        kernel: ConvolutionKernel,
    ) -> Option<Self> {
        let tail = Self::stage_slice(ir, block_size, stage_end)?;
        let fft_size = 2 * block_size;
        let bins = block_size + 1;
        let row_stride = split_row_stride(bins);
        let fft = planner.forward(fft_size);
        let ifft = planner.inverse(fft_size);
        let scratch_len = fft
            .get_inplace_scratch_len()
            .max(ifft.get_inplace_scratch_len());
        let mut scratch = vec![Complex::default(); scratch_len];
        let mut work = vec![Complex::default(); fft_size];
        let count = tail.len().div_ceil(block_size);
        let mut partitions = alloc_zeroed_arc_f32(count * row_stride);
        let parts_mut = Arc::get_mut(&mut partitions).expect("unique newly allocated arc");
        for (p, chunk) in tail.chunks(block_size).enumerate() {
            if scale == 1.0 {
                for (bin, &sample) in work.iter_mut().zip(chunk) {
                    *bin = Complex::new(sample, 0.0);
                }
            } else {
                for (bin, &sample) in work.iter_mut().zip(chunk) {
                    *bin = Complex::new((f64::from(sample) * scale) as f32, 0.0);
                }
            }
            work[chunk.len()..].fill(Complex::default());
            fft.process_with_scratch(&mut work, &mut scratch);
            copy_half_to_split(
                &work,
                &mut parts_mut[p * row_stride..(p + 1) * row_stride],
                bins,
            );
        }
        Some(Self::from_partitions(
            block_size,
            partitions,
            count,
            fft,
            ifft,
            scratch_len,
            Some(work),
            Some(scratch),
            true,
            kernel,
        ))
    }

    fn new_stages(
        ir: &[f32],
        scale: f64,
        planner: &mut FftPlanSource,
        kernel: ConvolutionKernel,
    ) -> [Option<Self>; TAIL_STAGE_COUNT] {
        stage_bounds_for_ir(ir.len())
            .map(|(block, end)| Self::new_stage(ir, scale, block, end, planner, kernel))
    }

    /// Build left and right tail stages together using one stereo-packed FFT
    /// per IR partition when both channels share the same stage length.
    #[allow(clippy::too_many_arguments)]
    fn new_stereo_stage(
        left_ir: &[f32],
        right_ir: &[f32],
        scale: f64,
        block_size: usize,
        stage_end: usize,
        planner: &mut FftPlanSource,
        kernel: ConvolutionKernel,
    ) -> (Option<Self>, Option<Self>) {
        let left_tail = Self::stage_slice(left_ir, block_size, stage_end);
        let right_tail = Self::stage_slice(right_ir, block_size, stage_end);
        let (Some(lt), Some(rt)) = (left_tail, right_tail) else {
            return (
                Self::new_stage(left_ir, scale, block_size, stage_end, planner, kernel),
                Self::new_stage(right_ir, scale, block_size, stage_end, planner, kernel),
            );
        };
        if lt.len() != rt.len() {
            return (
                Self::new_stage(left_ir, scale, block_size, stage_end, planner, kernel),
                Self::new_stage(right_ir, scale, block_size, stage_end, planner, kernel),
            );
        }
        let fft_size = 2 * block_size;
        let bins = block_size + 1;
        let row_stride = split_row_stride(bins);
        let fft = planner.forward(fft_size);
        let ifft = planner.inverse(fft_size);
        let scratch_len = fft
            .get_inplace_scratch_len()
            .max(ifft.get_inplace_scratch_len());
        let mut scratch = vec![Complex::default(); scratch_len];
        let mut work = vec![Complex::default(); fft_size];
        let count = lt.len().div_ceil(block_size);
        let mut left_parts = alloc_zeroed_arc_f32(count * row_stride);
        let mut right_parts = alloc_zeroed_arc_f32(count * row_stride);
        let left_mut = Arc::get_mut(&mut left_parts).expect("unique newly allocated arc");
        let right_mut = Arc::get_mut(&mut right_parts).expect("unique newly allocated arc");
        for (p, (lc, rc)) in lt.chunks(block_size).zip(rt.chunks(block_size)).enumerate() {
            if scale == 1.0 {
                for (bin, (&l, &r)) in work.iter_mut().zip(lc.iter().zip(rc.iter())) {
                    *bin = Complex::new(l, r);
                }
            } else {
                for (bin, (&l, &r)) in work.iter_mut().zip(lc.iter().zip(rc.iter())) {
                    *bin =
                        Complex::new((f64::from(l) * scale) as f32, (f64::from(r) * scale) as f32);
                }
            }
            work[lc.len()..].fill(Complex::default());
            fft.process_with_scratch(&mut work, &mut scratch);
            kernel.unpack_stereo_split(
                &work,
                &mut left_mut[p * row_stride..(p + 1) * row_stride],
                &mut right_mut[p * row_stride..(p + 1) * row_stride],
            );
        }
        let left = Self::from_partitions(
            block_size,
            left_parts,
            count,
            Arc::clone(&fft),
            Arc::clone(&ifft),
            scratch_len,
            Some(work),
            Some(scratch),
            true,
            kernel,
        );
        // Right channel borrows `left.work`/`left.scratch` on every hop.
        let right = Self::from_partitions(
            block_size,
            right_parts,
            count,
            fft,
            ifft,
            scratch_len,
            None,
            None,
            false,
            kernel,
        );
        (Some(left), Some(right))
    }

    fn new_stereo_stages(
        left_ir: &[f32],
        right_ir: &[f32],
        scale: f64,
        planner: &mut FftPlanSource,
        kernel: ConvolutionKernel,
    ) -> (
        [Option<Self>; TAIL_STAGE_COUNT],
        [Option<Self>; TAIL_STAGE_COUNT],
    ) {
        let mut left: [Option<Self>; TAIL_STAGE_COUNT] = [const { None }; TAIL_STAGE_COUNT];
        let mut right: [Option<Self>; TAIL_STAGE_COUNT] = [const { None }; TAIL_STAGE_COUNT];
        let bounds = stage_bounds_for_ir(left_ir.len().max(right_ir.len()));
        for (idx, &(block, end)) in bounds.iter().enumerate() {
            let (l, r) =
                Self::new_stereo_stage(left_ir, right_ir, scale, block, end, planner, kernel);
            left[idx] = l;
            right[idx] = r;
        }
        (left, right)
    }

    /// A tail with the same response and no input. With `history` false it
    /// holds no input history or working buffers and must not run.
    fn share(&self, history: bool, allocate_workspace: bool) -> Self {
        let row_stride = split_row_stride(self.bins);
        let (hist_len, work_len, acc_len, scratch_len, buf_len) = if history {
            (
                self.partition_count * row_stride,
                if allocate_workspace { self.fft_size } else { 0 },
                self.bins.div_ceil(8) * 8,
                if allocate_workspace {
                    self.scratch_len
                } else {
                    0
                },
                self.block_size,
            )
        } else {
            (0, 0, 0, 0, 0)
        };
        Self {
            kernel: self.kernel,
            block_size: self.block_size,
            fft_size: self.fft_size,
            bins: self.bins,
            fft: Arc::clone(&self.fft),
            ifft: Arc::clone(&self.ifft),
            partitions: Arc::clone(&self.partitions),
            partition_count: self.partition_count,
            history: vec![0.0f32; hist_len].into_boxed_slice(),
            head: 0,
            filled: 0,
            previous_block: vec![0.0; buf_len],
            stage: vec![0.0; buf_len],
            stage_fill: 0,
            work: vec![Complex::default(); work_len],
            acc_re: vec![0.0f32; acc_len].into_boxed_slice(),
            acc_im: vec![0.0f32; acc_len].into_boxed_slice(),
            scratch: vec![Complex::default(); scratch_len],
            scratch_len: self.scratch_len,
            wet: vec![0.0; buf_len],
            wet_read: 0,
            phase: 0,
        }
    }

    fn reset(&mut self) {
        self.previous_block.fill(0.0);
        self.stage.fill(0.0);
        self.wet.fill(0.0);
        self.stage_fill = self.phase;
        self.wet_read = self.phase;
        self.head = 0;
        self.filled = 0;
    }

    /// Stages `hops` head hops of silence, so the tail hops come that much
    /// sooner. Only for a tail that has run no hop since its reset.
    fn set_phase(&mut self, hops: usize) {
        let stage_hops = self.block_size / REVERB_BLOCK;
        self.phase = (hops % stage_hops) * REVERB_BLOCK;
        self.stage_fill = self.phase;
        self.wet_read = self.phase;
    }

    /// Take one input sample and give back this sample's tail contribution.
    #[inline]
    fn step(&mut self, sample: f32) -> f32 {
        let wet = self.wet[self.wet_read];
        self.wet_read += 1;
        self.stage[self.stage_fill] = sample;
        self.stage_fill += 1;
        if self.stage_fill == self.block_size {
            self.run_hop();
            self.wet_read = 0;
        }
        wet
    }

    /// Take one input sample, running any completed hop using a borrowed
    /// `(work, scratch)` workspace when this tail shares one with its stereo peer.
    #[inline]
    fn step_with_workspace(
        &mut self,
        sample: f32,
        work: &mut [Complex<f32>],
        scratch: &mut [Complex<f32>],
    ) -> f32 {
        let wet = self.wet[self.wet_read];
        self.wet_read += 1;
        self.stage[self.stage_fill] = sample;
        self.stage_fill += 1;
        if self.stage_fill == self.block_size {
            self.run_hop_with_workspace(work, scratch);
            self.wet_read = 0;
        }
        wet
    }

    /// Advance the tail's staging without transforming anything.
    fn skip_hop(&mut self) {
        self.stage[self.stage_fill..self.stage_fill + REVERB_BLOCK].fill(0.0);
        self.stage_fill += REVERB_BLOCK;
        self.wet_read += REVERB_BLOCK;
        if self.stage_fill == self.block_size {
            self.previous_block.copy_from_slice(&self.stage);
            self.stage_fill = 0;
            self.wet.fill(0.0);
            self.wet_read = 0;
        }
    }

    #[inline]
    fn accumulate(&mut self) {
        self.kernel.accumulate_split_all(
            &mut self.acc_re,
            &mut self.acc_im,
            &self.history,
            &self.partitions,
            self.head,
            self.partition_count,
            self.filled,
            self.bins,
        );
    }

    fn run_hop(&mut self) {
        let mut work = std::mem::take(&mut self.work);
        let mut scratch = std::mem::take(&mut self.scratch);
        self.run_hop_with_workspace(&mut work, &mut scratch);
        self.work = work;
        self.scratch = scratch;
    }

    fn run_hop_with_workspace(&mut self, work: &mut [Complex<f32>], scratch: &mut [Complex<f32>]) {
        let block = self.block_size;
        let bins = self.bins;
        let row_stride = split_row_stride(bins);
        for (slot, &sample) in work.iter_mut().zip(self.previous_block.iter()) {
            *slot = Complex {
                re: sample,
                im: 0.0,
            };
        }
        for (slot, &sample) in work[block..].iter_mut().zip(self.stage.iter()) {
            *slot = Complex {
                re: sample,
                im: 0.0,
            };
        }
        self.previous_block.copy_from_slice(&self.stage);
        self.stage_fill = 0;

        self.fft.process_with_scratch(work, scratch);
        self.head = (self.head + 1) % self.partition_count;
        self.filled = (self.filled + 1).min(self.partition_count);
        let off = self.head * row_stride;
        copy_half_to_split(work, &mut self.history[off..off + row_stride], bins);

        self.accumulate();
        fill_hermitian_from_split(&self.acc_re, &self.acc_im, work);
        self.ifft.process_with_scratch(work, scratch);
        let scale = 1.0 / self.fft_size as f32;
        for (slot, bin) in self.wet.iter_mut().zip(&work[block..]) {
            *slot = bin.re * scale;
        }
    }
}

/// Run left and right tail hops together with one stereo-packed forward FFT
/// and one stereo-packed inverse FFT.
fn run_stereo_tail_hop(left: &mut TailConvolver, right: &mut TailConvolver) {
    let block = left.block_size;
    let bins = left.bins;
    let row_stride = split_row_stride(bins);
    for (slot, (&l, &r)) in left
        .work
        .iter_mut()
        .zip(left.previous_block.iter().zip(right.previous_block.iter()))
    {
        *slot = Complex::new(l, r);
    }
    for (slot, (&l, &r)) in left.work[block..]
        .iter_mut()
        .zip(left.stage.iter().zip(right.stage.iter()))
    {
        *slot = Complex::new(l, r);
    }
    left.previous_block.copy_from_slice(&left.stage);
    right.previous_block.copy_from_slice(&right.stage);
    left.stage_fill = 0;
    right.stage_fill = 0;

    left.fft
        .process_with_scratch(&mut left.work, &mut left.scratch);
    left.head = (left.head + 1) % left.partition_count;
    right.head = (right.head + 1) % right.partition_count;
    left.filled = (left.filled + 1).min(left.partition_count);
    right.filled = (right.filled + 1).min(right.partition_count);
    let l_off = left.head * row_stride;
    let r_off = right.head * row_stride;
    left.kernel.unpack_stereo_split(
        &left.work,
        &mut left.history[l_off..l_off + row_stride],
        &mut right.history[r_off..r_off + row_stride],
    );

    if left.head == right.head
        && left.partition_count == right.partition_count
        && left.filled == right.filled
        && left.filled <= crate::convolution_kernel::STEREO_FUSED_MAX_LAGS
    {
        left.kernel.accumulate_stereo_and_pack(
            &left.history,
            &left.partitions,
            &right.history,
            &right.partitions,
            left.head,
            left.partition_count,
            left.filled,
            &mut left.work,
        );
    } else {
        left.accumulate();
        right.accumulate();
        left.kernel.pack_stereo_split(
            &left.acc_re,
            &left.acc_im,
            &right.acc_re,
            &right.acc_im,
            &mut left.work,
        );
    }
    left.ifft
        .process_with_scratch(&mut left.work, &mut left.scratch);
    let scale = 1.0 / left.fft_size as f32;
    for ((wl, wr), bin) in left
        .wet
        .iter_mut()
        .zip(right.wet.iter_mut())
        .zip(&left.work[block..])
    {
        *wl = bin.re * scale;
        *wr = bin.im * scale;
    }
}

/// Partitioned overlap-save convolution of one channel: fine partitions for
/// the head so it stays playable live, coarse ones for the tail so a long
/// room does not cost a partition every 128 samples.
struct MonoConvolver {
    kernel: ConvolutionKernel,
    fft: Arc<dyn Fft<f32>>,
    ifft: Arc<dyn Fft<f32>>,
    /// Flat split-complex IR block half-spectra (`partition_count * 2 * HEAD_BINS`),
    /// oldest lag first. Shared by the reverbs made from one [`ReverbResponse`].
    partitions: Arc<[f32]>,
    partition_count: usize,
    /// Flat split-complex ring of recent input-block half-spectra; `head` is the newest.
    history: Box<[f32]>,
    head: usize,
    /// Number of hops written into `history` since creation or reset, capped
    /// at `partition_count`. Slots at lags `>= filled` are guaranteed exact `+0.0`.
    filled: usize,
    previous_block: [f32; REVERB_BLOCK],
    /// Any input processed since the last reset (guards the reset cost).
    dirty: bool,
    work: Vec<Complex<f32>>,
    acc_re: Box<[f32]>,
    acc_im: Box<[f32]>,
    scratch: Vec<Complex<f32>>,
    scratch_len: usize,
    /// Input staging: a hop runs only on exactly `REVERB_BLOCK` gathered
    /// frames. Live hosts can deliver callback buffers that are not multiples
    /// of 128 (for example 2062-frame PulseAudio blocks), so a trailing
    /// sub-block waits in `stage` until the next callback completes the hop.
    stage: [f32; REVERB_BLOCK],
    stage_fill: usize,
    /// Wet output FIFO (ring). Aligned 128-frame feeds drain it exactly each
    /// call, with zero latency. The first short call underflows once;
    /// `bridge_underflow` then front-fills one hop of silence. After that the
    /// wet stream runs one hop late (at most 2.9 ms, inaudible for a reverb
    /// tail) and has no further gaps.
    wet: [f32; WET_CAP],
    wet_head: usize,
    wet_len: usize,
    /// Impulse-response offsets past `TAIL_START`, partitioned across Gardner stages.
    tails: [Option<TailConvolver>; TAIL_STAGE_COUNT],
    /// Largest active tail stage block size (`0` when all taps fit in the head).
    max_tail_block: usize,
    /// How long the impulse response is, and how long the input has been
    /// silent. Once the second exceeds the first, every remaining
    /// contribution multiplies silence by the response, so the output is
    /// exactly zero and the transforms that would produce it are skipped.
    ir_frames: usize,
    silent_frames: usize,
    /// Zero-latency head, present only for a convolver fed one sample at a
    /// time.
    ///
    /// A uniformly-partitioned convolver cannot emit partition 0's
    /// contribution until the whole current block has arrived, so a per-sample
    /// feed comes out one hop late. With aligned 128-frame blocks the hop runs
    /// before the drain and there is no latency, which is how the orbit sends
    /// work. The head is therefore a mode: on an aligned convolver it would
    /// make the output one hop early.
    ///
    /// When present, the response is split. `direct` holds its first
    /// REVERB_BLOCK samples and is convolved in the time domain. The
    /// partitions are built from the response from REVERB_BLOCK onwards, so
    /// their one hop of delay is exactly the offset they represent:
    ///
    /// ```text
    /// response offset:  [0, 128)      [128, 2176)           [2176, end)
    ///                   `direct`      128-frame partitions  `tail`
    ///                   time domain   one hop of delay      2048-frame blocks
    /// ```
    direct: Option<Box<DirectHead>>,
}

/// The time-domain head of a streaming convolver.
struct DirectHead {
    ir: [f32; REVERB_BLOCK],
    history: [f32; REVERB_BLOCK],
    pos: usize,
}

impl DirectHead {
    #[inline]
    fn process(&mut self, sample: f32) -> f32 {
        self.history[self.pos] = sample;
        let mut sum = 0.0f32;
        for (k, tap) in self.ir.iter().enumerate() {
            let idx = (self.pos + REVERB_BLOCK - k) % REVERB_BLOCK;
            sum += tap * self.history[idx];
        }
        self.pos = (self.pos + 1) % REVERB_BLOCK;
        sum
    }
}

/// Below this counts as silence for the idle check. Not zero, because a
/// decaying voice approaches zero without arriving; -140 dBFS is far under
/// anything a 16-bit render can carry, so treating it as silence cannot
/// change an audible sample.
const SILENCE_EPSILON: f32 = 1e-7;

/// Wet FIFO bound: ≤ one hop of standing balance + one hop just produced.
const WET_CAP: usize = 2 * REVERB_BLOCK;

impl MonoConvolver {
    fn approx_bytes(&self) -> usize {
        let complex = std::mem::size_of::<Complex<f32>>();
        let f32_size = std::mem::size_of::<f32>();
        (self.work.len() + self.scratch.len()) * complex
            + (self.partitions.len() + self.history.len() + self.acc_re.len() + self.acc_im.len())
                * f32_size
            + self
                .tails
                .iter()
                .flatten()
                .map(TailConvolver::approx_bytes)
                .sum::<usize>()
    }

    #[cfg(test)]
    fn new(ir: &[f32], planner: &mut FftPlanSource, kernel: ConvolutionKernel) -> Self {
        Self::build_partitioned(ir, 1.0, planner, None, kernel)
    }

    fn split_direct(ir: &[f32], scale: f64, streaming: bool) -> (Option<Box<DirectHead>>, &[f32]) {
        if streaming {
            let mut taps = [0.0f32; REVERB_BLOCK];
            for (slot, &sample) in taps.iter_mut().zip(ir) {
                *slot = if scale == 1.0 {
                    sample
                } else {
                    (f64::from(sample) * scale) as f32
                };
            }
            let rest = ir.get(REVERB_BLOCK..).unwrap_or(&[]);
            (
                Some(Box::new(DirectHead {
                    ir: taps,
                    history: [0.0; REVERB_BLOCK],
                    pos: 0,
                })),
                rest,
            )
        } else {
            (None, ir)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn from_parts(
        partitions: Arc<[f32]>,
        partition_count: usize,
        fft: Arc<dyn Fft<f32>>,
        ifft: Arc<dyn Fft<f32>>,
        scratch_len: usize,
        work: Option<Vec<Complex<f32>>>,
        scratch: Option<Vec<Complex<f32>>>,
        allocate_workspace: bool,
        tails: [Option<TailConvolver>; TAIL_STAGE_COUNT],
        ir_frames: usize,
        direct: Option<Box<DirectHead>>,
        kernel: ConvolutionKernel,
    ) -> Self {
        let row_stride = split_row_stride(HEAD_BINS);
        let acc_len = HEAD_BINS.div_ceil(8) * 8;
        let history = vec![0.0f32; partition_count * row_stride].into_boxed_slice();
        let max_tail_block = tails
            .iter()
            .flatten()
            .map(|t| t.block_size)
            .max()
            .unwrap_or(0);
        let work = work.unwrap_or_else(|| {
            if allocate_workspace {
                vec![Complex::default(); FFT_SIZE]
            } else {
                Vec::new()
            }
        });
        let scratch = scratch.unwrap_or_else(|| {
            if allocate_workspace {
                vec![Complex::default(); scratch_len]
            } else {
                Vec::new()
            }
        });
        Self {
            kernel,
            fft,
            ifft,
            partitions,
            partition_count,
            history,
            head: 0,
            filled: 0,
            previous_block: [0.0; REVERB_BLOCK],
            dirty: false,
            work,
            acc_re: vec![0.0f32; acc_len].into_boxed_slice(),
            acc_im: vec![0.0f32; acc_len].into_boxed_slice(),
            scratch,
            scratch_len,
            stage: [0.0; REVERB_BLOCK],
            stage_fill: 0,
            wet: [0.0; WET_CAP],
            wet_head: 0,
            wet_len: 0,
            tails,
            max_tail_block,
            ir_frames,
            // Starts idle: nothing has been fed in yet, so nothing can ring.
            silent_frames: usize::MAX / 2,
            direct,
        }
    }

    fn build_partitioned(
        ir: &[f32],
        scale: f64,
        planner: &mut FftPlanSource,
        direct: Option<Box<DirectHead>>,
        kernel: ConvolutionKernel,
    ) -> Self {
        let fft = planner.forward(FFT_SIZE);
        let ifft = planner.inverse(FFT_SIZE);
        let scratch_len = fft
            .get_inplace_scratch_len()
            .max(ifft.get_inplace_scratch_len());
        let mut scratch = vec![Complex::default(); scratch_len];
        let mut work = vec![Complex::default(); FFT_SIZE];
        let head = &ir[..ir.len().min(TAIL_START)];
        let count = head.len().div_ceil(REVERB_BLOCK).max(1);
        let row_stride = split_row_stride(HEAD_BINS);
        let mut partitions = alloc_zeroed_arc_f32(count * row_stride);
        let parts_mut = Arc::get_mut(&mut partitions).expect("unique newly allocated arc");
        for (p, chunk) in head.chunks(REVERB_BLOCK).enumerate() {
            if scale == 1.0 {
                for (bin, &sample) in work.iter_mut().zip(chunk) {
                    *bin = Complex::new(sample, 0.0);
                }
            } else {
                for (bin, &sample) in work.iter_mut().zip(chunk) {
                    *bin = Complex::new((f64::from(sample) * scale) as f32, 0.0);
                }
            }
            work[chunk.len()..].fill(Complex::default());
            fft.process_with_scratch(&mut work, &mut scratch);
            copy_half_to_split(
                &work,
                &mut parts_mut[p * row_stride..(p + 1) * row_stride],
                HEAD_BINS,
            );
        }
        let tails = TailConvolver::new_stages(ir, scale, planner, kernel);
        Self::from_parts(
            partitions,
            count,
            fft,
            ifft,
            scratch_len,
            Some(work),
            Some(scratch),
            true,
            tails,
            ir.len(),
            direct,
            kernel,
        )
    }

    /// Build left and right convolvers together using stereo-packed FFTs for
    /// both head and tail IR partitions.
    fn build_stereo_pair(
        left_ir: &[f32],
        right_ir: &[f32],
        scale: f64,
        planner: &mut FftPlanSource,
        streaming: bool,
        kernel: ConvolutionKernel,
    ) -> (Self, Self) {
        let (left_direct, left_ir) = Self::split_direct(left_ir, scale, streaming);
        let (right_direct, right_ir) = Self::split_direct(right_ir, scale, streaming);
        if left_ir.len() != right_ir.len() {
            return (
                Self::build_partitioned(left_ir, scale, planner, left_direct, kernel),
                Self::build_partitioned(right_ir, scale, planner, right_direct, kernel),
            );
        }
        let fft = planner.forward(FFT_SIZE);
        let ifft = planner.inverse(FFT_SIZE);
        let scratch_len = fft
            .get_inplace_scratch_len()
            .max(ifft.get_inplace_scratch_len());
        let mut scratch = vec![Complex::default(); scratch_len];
        let mut work = vec![Complex::default(); FFT_SIZE];
        let head_len = left_ir.len().min(TAIL_START);
        let count = head_len.div_ceil(REVERB_BLOCK).max(1);
        let row_stride = split_row_stride(HEAD_BINS);
        let mut left_parts = alloc_zeroed_arc_f32(count * row_stride);
        let mut right_parts = alloc_zeroed_arc_f32(count * row_stride);
        let left_mut = Arc::get_mut(&mut left_parts).expect("unique newly allocated arc");
        let right_mut = Arc::get_mut(&mut right_parts).expect("unique newly allocated arc");
        for (p, (lc, rc)) in left_ir[..head_len]
            .chunks(REVERB_BLOCK)
            .zip(right_ir[..head_len].chunks(REVERB_BLOCK))
            .enumerate()
        {
            if scale == 1.0 {
                for (bin, (&l, &r)) in work.iter_mut().zip(lc.iter().zip(rc.iter())) {
                    *bin = Complex::new(l, r);
                }
            } else {
                for (bin, (&l, &r)) in work.iter_mut().zip(lc.iter().zip(rc.iter())) {
                    *bin =
                        Complex::new((f64::from(l) * scale) as f32, (f64::from(r) * scale) as f32);
                }
            }
            work[lc.len()..].fill(Complex::default());
            fft.process_with_scratch(&mut work, &mut scratch);
            kernel.unpack_stereo_split(
                &work,
                &mut left_mut[p * row_stride..(p + 1) * row_stride],
                &mut right_mut[p * row_stride..(p + 1) * row_stride],
            );
        }
        let (left_tails, right_tails) =
            TailConvolver::new_stereo_stages(left_ir, right_ir, scale, planner, kernel);
        let left = Self::from_parts(
            left_parts,
            count,
            Arc::clone(&fft),
            Arc::clone(&ifft),
            scratch_len,
            Some(work),
            Some(scratch),
            true,
            left_tails,
            left_ir.len(),
            left_direct,
            kernel,
        );
        // Right channel keeps the small head workspace (4 KiB) for standalone
        // accounting minimums while sharing `left`'s large tail workspaces.
        let right = Self::from_parts(
            right_parts,
            count,
            fft,
            ifft,
            scratch_len,
            None,
            None,
            true,
            right_tails,
            right_ir.len(),
            right_direct,
            kernel,
        );
        (left, right)
    }

    /// A convolver with the same response and no input. With `history`
    /// false it holds no input history or working buffers and must not run.
    fn share(&self, history: bool, allocate_tail_workspace: bool) -> Self {
        let row_stride = split_row_stride(HEAD_BINS);
        let (hist_len, work_len, acc_len, scratch_len) = if history {
            (
                self.partition_count * row_stride,
                FFT_SIZE,
                HEAD_BINS.div_ceil(8) * 8,
                self.scratch_len,
            )
        } else {
            (0, 0, 0, 0)
        };
        Self {
            kernel: self.kernel,
            fft: Arc::clone(&self.fft),
            ifft: Arc::clone(&self.ifft),
            partitions: Arc::clone(&self.partitions),
            partition_count: self.partition_count,
            history: vec![0.0f32; hist_len].into_boxed_slice(),
            head: 0,
            filled: 0,
            previous_block: [0.0; REVERB_BLOCK],
            dirty: false,
            work: vec![Complex::default(); work_len],
            acc_re: vec![0.0f32; acc_len].into_boxed_slice(),
            acc_im: vec![0.0f32; acc_len].into_boxed_slice(),
            scratch: vec![Complex::default(); scratch_len],
            scratch_len: self.scratch_len,
            stage: [0.0; REVERB_BLOCK],
            stage_fill: 0,
            wet: [0.0; WET_CAP],
            wet_head: 0,
            wet_len: 0,
            tails: std::array::from_fn(|i| {
                self.tails[i]
                    .as_ref()
                    .map(|t| t.share(history, allocate_tail_workspace))
            }),
            max_tail_block: self.max_tail_block,
            ir_frames: self.ir_frames,
            silent_frames: usize::MAX / 2,
            direct: self.direct.as_ref().map(|head| {
                Box::new(DirectHead {
                    ir: head.ir,
                    history: [0.0; REVERB_BLOCK],
                    pos: 0,
                })
            }),
        }
    }

    /// Bytes of the response spectra, which the reverbs made from one
    /// response share.
    fn response_bytes(&self) -> usize {
        let f32_size = std::mem::size_of::<f32>();
        let tail: usize = self
            .tails
            .iter()
            .flatten()
            .map(|t| t.partitions.len())
            .sum();
        (self.partitions.len() + tail) * f32_size
    }

    fn reset(&mut self) {
        if !self.dirty {
            return;
        }
        self.previous_block.fill(0.0);
        if let Some(head) = self.direct.as_mut() {
            head.history.fill(0.0);
            head.pos = 0;
        }
        self.stage_fill = 0;
        self.wet_head = 0;
        self.wet_len = 0;
        self.head = 0;
        self.filled = 0;
        self.dirty = false;
        self.silent_frames = usize::MAX / 2;
        for tail in self.tails.iter_mut().flatten() {
            tail.reset();
        }
    }

    /// See [`TailConvolver::set_phase`]. A convolver that ran since its
    /// reset keeps its phase.
    #[cfg(test)]
    fn set_tail_phase(&mut self, hops: usize) {
        if self.dirty {
            return;
        }
        for tail in self.tails.iter_mut().flatten() {
            tail.set_phase(hops);
        }
    }

    fn spread_tail_phases(&mut self, frame: u64, slot: usize, channel: usize) {
        if self.dirty {
            return;
        }
        for tail in self.tails.iter_mut().flatten() {
            let stage_hops = tail.block_size / REVERB_BLOCK;
            let block = (frame / REVERB_BLOCK as u64 % stage_hops as u64) as usize;
            let target = (2 * slot + channel) % stage_hops;
            tail.set_phase(block + stage_hops - target);
        }
    }

    /// Minimum silence margin beyond `ir_frames` so every head history slot
    /// (and any active tail stage) is flushed with zeros before idle-skipping.
    #[inline]
    fn idle_margin(&self) -> usize {
        self.max_tail_block.max(2 * REVERB_BLOCK)
    }

    /// Whether the output can still be other than zero while the input is
    /// zero from now on.
    fn rings(&self) -> bool {
        self.silent_frames < self.ir_frames + self.idle_margin() + 2 * REVERB_BLOCK
    }

    #[inline]
    fn is_idle_hop(&self) -> bool {
        self.silent_frames >= self.ir_frames + self.idle_margin() + REVERB_BLOCK
    }

    #[inline]
    fn accumulate(&mut self) {
        self.kernel.accumulate_split_all(
            &mut self.acc_re,
            &mut self.acc_im,
            &self.history,
            &self.partitions,
            self.head,
            self.partition_count,
            self.filled,
            HEAD_BINS,
        );
    }

    /// Convolve one ≤128-frame block and ADD the wet result into `out`.
    /// Allocation-free. Hops run on the absolute input-sample grid (every
    /// 128 gathered frames), independent of how the caller chunks the
    /// stream, so misaligned host buffers cannot desync the overlap-save.
    fn process_block(&mut self, input: &[f32], out: &mut [f32]) {
        debug_assert!(input.len() <= REVERB_BLOCK && out.len() >= input.len());
        self.dirty = true;
        for &sample in input {
            if sample.abs() > SILENCE_EPSILON {
                self.silent_frames = 0;
            } else {
                self.silent_frames = self.silent_frames.saturating_add(1);
            }
            self.stage[self.stage_fill] = sample;
            self.stage_fill += 1;
            if self.stage_fill == REVERB_BLOCK {
                self.run_hop();
            }
        }
        if self.wet_len < input.len() {
            self.bridge_underflow();
        }
        for (slot, &sample) in out[..input.len()].iter_mut().zip(input) {
            let wet = self.wet[self.wet_head];
            self.wet_head = (self.wet_head + 1) % WET_CAP;
            self.wet_len -= 1;
            // The direct head is time-domain and lands on the current sample;
            // the partitioned remainder starts at `REVERB_BLOCK`, so its
            // one-hop latency matches that offset.
            *slot += wet
                + self
                    .direct
                    .as_mut()
                    .map_or(0.0, |head| head.process(sample));
        }
    }

    /// Convolve one ≤128-frame block and add the wet result into `out`,
    /// borrowing FFT workspaces from `peer` when this channel holds none.
    fn process_block_borrowing(&mut self, input: &[f32], out: &mut [f32], peer: &mut Self) {
        debug_assert!(input.len() <= REVERB_BLOCK && out.len() >= input.len());
        self.dirty = true;
        for &sample in input {
            if sample.abs() > SILENCE_EPSILON {
                self.silent_frames = 0;
            } else {
                self.silent_frames = self.silent_frames.saturating_add(1);
            }
            self.stage[self.stage_fill] = sample;
            self.stage_fill += 1;
            if self.stage_fill == REVERB_BLOCK {
                self.run_hop_borrowing(peer);
            }
        }
        if self.wet_len < input.len() {
            self.bridge_underflow();
        }
        for (slot, &sample) in out[..input.len()].iter_mut().zip(input) {
            let wet = self.wet[self.wet_head];
            self.wet_head = (self.wet_head + 1) % WET_CAP;
            self.wet_len -= 1;
            *slot += wet
                + self
                    .direct
                    .as_mut()
                    .map_or(0.0, |head| head.process(sample));
        }
    }

    /// One overlap-save hop over the gathered stage; wet lands in the FIFO.
    fn run_hop(&mut self) {
        let mut work = std::mem::take(&mut self.work);
        let mut scratch = std::mem::take(&mut self.scratch);
        self.run_hop_inner(&mut work, &mut scratch, None);
        self.work = work;
        self.scratch = scratch;
    }

    /// One overlap-save hop borrowing workspaces from stereo peer `peer` when
    /// this channel owns no `work`/`scratch` buffers. A tail stage built for
    /// a stereo pair owns none either way, so the tails always borrow.
    fn run_hop_borrowing(&mut self, peer: &mut Self) {
        if self.work.is_empty() {
            self.run_hop_inner(&mut peer.work, &mut peer.scratch, Some(&mut peer.tails));
            return;
        }
        let mut work = std::mem::take(&mut self.work);
        let mut scratch = std::mem::take(&mut self.scratch);
        self.run_hop_inner(&mut work, &mut scratch, Some(&mut peer.tails));
        self.work = work;
        self.scratch = scratch;
    }

    fn run_hop_inner(
        &mut self,
        work: &mut [Complex<f32>],
        scratch: &mut [Complex<f32>],
        mut peer_tails: Option<&mut [Option<TailConvolver>; TAIL_STAGE_COUNT]>,
    ) {
        debug_assert!(self.wet_len + REVERB_BLOCK <= WET_CAP);
        if self.is_idle_hop() {
            self.previous_block.copy_from_slice(&self.stage);
            self.stage_fill = 0;
            for _ in 0..REVERB_BLOCK {
                self.wet[(self.wet_head + self.wet_len) % WET_CAP] = 0.0;
                self.wet_len += 1;
            }
            for tail in self.tails.iter_mut().flatten() {
                tail.skip_hop();
            }
            return;
        }
        // Overlap-save frame: previous block then this one.
        for (slot, &sample) in work.iter_mut().zip(self.previous_block.iter()) {
            *slot = Complex {
                re: sample,
                im: 0.0,
            };
        }
        for (slot, &sample) in work[REVERB_BLOCK..].iter_mut().zip(self.stage.iter()) {
            *slot = Complex {
                re: sample,
                im: 0.0,
            };
        }
        let staged = self.stage;
        self.previous_block.copy_from_slice(&self.stage);
        self.stage_fill = 0;

        self.fft.process_with_scratch(work, scratch);
        self.head = (self.head + 1) % self.partition_count;
        self.filled = (self.filled + 1).min(self.partition_count);
        let row_stride = split_row_stride(HEAD_BINS);
        let off = self.head * row_stride;
        copy_half_to_split(work, &mut self.history[off..off + row_stride], HEAD_BINS);

        self.accumulate();
        fill_hermitian_from_split(&self.acc_re, &self.acc_im, work);
        self.ifft.process_with_scratch(work, scratch);
        // rustfft's inverse is unnormalized; the valid overlap-save half is
        // the SECOND 128 samples.
        let scale = 1.0 / FFT_SIZE as f32;
        for (bin, &sample) in work[REVERB_BLOCK..].iter().zip(staged.iter()) {
            let mut sum = bin.re * scale;
            if let Some(peer) = peer_tails.as_deref_mut() {
                for (tail_opt, peer_opt) in self.tails.iter_mut().zip(peer.iter_mut()) {
                    if let Some(tail) = tail_opt.as_mut() {
                        if tail.work.is_empty()
                            && let Some(pt) = peer_opt.as_mut()
                        {
                            sum += tail.step_with_workspace(sample, &mut pt.work, &mut pt.scratch);
                        } else {
                            sum += tail.step(sample);
                        }
                    }
                }
            } else {
                for tail in self.tails.iter_mut().flatten() {
                    sum += tail.step(sample);
                }
            }
            self.wet[(self.wet_head + self.wet_len) % WET_CAP] = sum;
            self.wet_len += 1;
        }
    }

    /// First short call on a misaligned stream: the hop for those frames
    /// hasn't gathered yet. Front-fill one hop of silence ONCE; from then on
    /// the FIFO balance stays at `128 − (total mod 128) ≥ 1`, so the wet
    /// stream never gaps again (it just runs one hop late).
    fn bridge_underflow(&mut self) {
        self.wet_head = (self.wet_head + WET_CAP - REVERB_BLOCK) % WET_CAP;
        for offset in 0..REVERB_BLOCK {
            self.wet[(self.wet_head + offset) % WET_CAP] = 0.0;
        }
        self.wet_len += REVERB_BLOCK;
    }
}

/// Core stereo-packed head FFT + accumulate + IFFT step. Leaves the 128 valid
/// overlap-save samples in `left.work[REVERB_BLOCK..FFT_SIZE]` (`re` = left,
/// `im` = right).
#[inline]
fn compute_stereo_head_wet(
    left: &mut MonoConvolver,
    right: &mut MonoConvolver,
    in_l: &[f32],
    in_r: &[f32],
) {
    for (slot, (&l, &r)) in left
        .work
        .iter_mut()
        .zip(left.previous_block.iter().zip(right.previous_block.iter()))
    {
        *slot = Complex::new(l, r);
    }
    for (slot, (&l, &r)) in left.work[REVERB_BLOCK..]
        .iter_mut()
        .zip(in_l.iter().zip(in_r.iter()))
    {
        *slot = Complex::new(l, r);
    }
    left.previous_block.copy_from_slice(in_l);
    right.previous_block.copy_from_slice(in_r);

    left.fft
        .process_with_scratch(&mut left.work, &mut left.scratch);
    left.head = (left.head + 1) % left.partition_count;
    right.head = (right.head + 1) % right.partition_count;
    left.filled = (left.filled + 1).min(left.partition_count);
    right.filled = (right.filled + 1).min(right.partition_count);
    let row_stride = split_row_stride(HEAD_BINS);
    let l_off = left.head * row_stride;
    let r_off = right.head * row_stride;
    left.kernel.unpack_stereo_split(
        &left.work,
        &mut left.history[l_off..l_off + row_stride],
        &mut right.history[r_off..r_off + row_stride],
    );

    if left.head == right.head
        && left.partition_count == right.partition_count
        && left.filled == right.filled
        && left.filled <= crate::convolution_kernel::STEREO_FUSED_MAX_LAGS
    {
        left.kernel.accumulate_stereo_and_pack(
            &left.history,
            &left.partitions,
            &right.history,
            &right.partitions,
            left.head,
            left.partition_count,
            left.filled,
            &mut left.work,
        );
    } else {
        left.accumulate();
        right.accumulate();
        left.kernel.pack_stereo_split(
            &left.acc_re,
            &left.acc_im,
            &right.acc_re,
            &right.acc_im,
            &mut left.work,
        );
    }
    left.ifft
        .process_with_scratch(&mut left.work, &mut left.scratch);
}

/// Advance one stereo tail stage by one 128-frame block, running one
/// stereo-packed tail hop when both channels wrap on the same block.
#[inline]
fn advance_stereo_tail_stage(
    left_tail: &mut TailConvolver,
    right_tail: &mut TailConvolver,
    in_l: &[f32],
    in_r: &[f32],
) {
    let block = left_tail.block_size;
    left_tail.stage[left_tail.stage_fill..left_tail.stage_fill + REVERB_BLOCK]
        .copy_from_slice(in_l);
    right_tail.stage[right_tail.stage_fill..right_tail.stage_fill + REVERB_BLOCK]
        .copy_from_slice(in_r);
    left_tail.stage_fill += REVERB_BLOCK;
    right_tail.stage_fill += REVERB_BLOCK;
    left_tail.wet_read += REVERB_BLOCK;
    right_tail.wet_read += REVERB_BLOCK;
    if left_tail.stage_fill == block && right_tail.stage_fill == block {
        run_stereo_tail_hop(left_tail, right_tail);
        left_tail.wet_read = 0;
        right_tail.wet_read = 0;
    } else {
        if left_tail.stage_fill == block {
            left_tail.run_hop();
            left_tail.wet_read = 0;
        }
        if right_tail.stage_fill == block {
            if right_tail.work.is_empty() {
                right_tail.run_hop_with_workspace(&mut left_tail.work, &mut left_tail.scratch);
            } else {
                right_tail.run_hop();
            }
            right_tail.wet_read = 0;
        }
    }
}

/// Advance one mono tail stage by one 128-frame block.
#[inline]
fn advance_mono_tail_stage(tail: &mut TailConvolver, input: &[f32]) {
    tail.stage[tail.stage_fill..tail.stage_fill + REVERB_BLOCK].copy_from_slice(input);
    tail.stage_fill += REVERB_BLOCK;
    tail.wet_read += REVERB_BLOCK;
    if tail.stage_fill == tail.block_size {
        tail.run_hop();
        tail.wet_read = 0;
    }
}

/// Aligned 128-frame stereo-packed hop writing head + tail wet directly into
/// `out_left` and `out_right` without touching the wet FIFO ring.
fn run_stereo_hop_direct(
    left: &mut MonoConvolver,
    right: &mut MonoConvolver,
    in_l: &[f32],
    in_r: &[f32],
    out_l: &mut [f32],
    out_r: &mut [f32],
) {
    compute_stereo_head_wet(left, right, in_l, in_r);
    let scale = 1.0 / FFT_SIZE as f32;
    let mut wet_l = [0.0f32; REVERB_BLOCK];
    let mut wet_r = [0.0f32; REVERB_BLOCK];
    for k in 0..REVERB_BLOCK {
        let z = left.work[REVERB_BLOCK + k];
        wet_l[k] = z.re * scale;
        wet_r[k] = z.im * scale;
    }
    for (lt_opt, rt_opt) in left.tails.iter_mut().zip(right.tails.iter_mut()) {
        match (lt_opt.as_mut(), rt_opt.as_mut()) {
            (Some(lt), Some(rt)) => {
                let wl = &lt.wet[lt.wet_read..lt.wet_read + REVERB_BLOCK];
                let wr = &rt.wet[rt.wet_read..rt.wet_read + REVERB_BLOCK];
                for k in 0..REVERB_BLOCK {
                    wet_l[k] += wl[k];
                    wet_r[k] += wr[k];
                }
                advance_stereo_tail_stage(lt, rt, in_l, in_r);
            }
            (Some(lt), None) => {
                let wl = &lt.wet[lt.wet_read..lt.wet_read + REVERB_BLOCK];
                for k in 0..REVERB_BLOCK {
                    wet_l[k] += wl[k];
                }
                advance_mono_tail_stage(lt, in_l);
            }
            (None, Some(rt)) => {
                let wr = &rt.wet[rt.wet_read..rt.wet_read + REVERB_BLOCK];
                for k in 0..REVERB_BLOCK {
                    wet_r[k] += wr[k];
                }
                advance_mono_tail_stage(rt, in_r);
            }
            (None, None) => {}
        }
    }
    for k in 0..REVERB_BLOCK {
        out_l[k] += wet_l[k];
        out_r[k] += wet_r[k];
    }
}

/// Misaligned/streaming stereo-packed hop pushing wet into the per-channel wet
/// FIFOs using the exact same stereo-packed FFTs as [`run_stereo_hop_direct`].
fn run_stereo_hop_fifo(left: &mut MonoConvolver, right: &mut MonoConvolver) {
    let staged_l = left.stage;
    let staged_r = right.stage;
    left.stage_fill = 0;
    right.stage_fill = 0;
    compute_stereo_head_wet(left, right, &staged_l, &staged_r);
    let scale = 1.0 / FFT_SIZE as f32;
    let mut wet_l = [0.0f32; REVERB_BLOCK];
    let mut wet_r = [0.0f32; REVERB_BLOCK];
    for k in 0..REVERB_BLOCK {
        let z = left.work[REVERB_BLOCK + k];
        wet_l[k] = z.re * scale;
        wet_r[k] = z.im * scale;
    }
    for (lt_opt, rt_opt) in left.tails.iter_mut().zip(right.tails.iter_mut()) {
        match (lt_opt.as_mut(), rt_opt.as_mut()) {
            (Some(lt), Some(rt)) => {
                let wl = &lt.wet[lt.wet_read..lt.wet_read + REVERB_BLOCK];
                let wr = &rt.wet[rt.wet_read..rt.wet_read + REVERB_BLOCK];
                for k in 0..REVERB_BLOCK {
                    wet_l[k] += wl[k];
                    wet_r[k] += wr[k];
                }
                advance_stereo_tail_stage(lt, rt, &staged_l, &staged_r);
            }
            (Some(lt), None) => {
                let wl = &lt.wet[lt.wet_read..lt.wet_read + REVERB_BLOCK];
                for k in 0..REVERB_BLOCK {
                    wet_l[k] += wl[k];
                }
                advance_mono_tail_stage(lt, &staged_l);
            }
            (None, Some(rt)) => {
                let wr = &rt.wet[rt.wet_read..rt.wet_read + REVERB_BLOCK];
                for k in 0..REVERB_BLOCK {
                    wet_r[k] += wr[k];
                }
                advance_mono_tail_stage(rt, &staged_r);
            }
            (None, None) => {}
        }
    }
    for k in 0..REVERB_BLOCK {
        left.wet[(left.wet_head + left.wet_len) % WET_CAP] = wet_l[k];
        left.wet_len += 1;
        right.wet[(right.wet_head + right.wet_len) % WET_CAP] = wet_r[k];
        right.wet_len += 1;
    }
}

/// The impulse response of a reverb without the state that runs it. A
/// reverb made from it shares its spectra and allocates only its own input
/// history, a fraction of a new reverb, and needs no new response. The
/// spectra stay while the response or any reverb made from it stays.
pub struct ReverbResponse(OrbitReverb);

impl ReverbResponse {
    pub fn params(&self) -> ReverbParams {
        self.0.params
    }

    /// A new reverb with this response and no sound in it. Not real-time
    /// safe: it allocates the input history.
    pub fn reverb(&self) -> OrbitReverb {
        let same_shape = self.0.left.ir_frames == self.0.right.ir_frames;
        OrbitReverb {
            params: self.0.params,
            dispatch: self.0.dispatch,
            left: self.0.left.share(true, true),
            right: self.0.right.share(true, !same_shape),
        }
    }

    /// Whether a reverb made from this response still exists.
    pub fn in_use(&self) -> bool {
        Arc::strong_count(&self.0.left.partitions) > 1
    }

    /// Bytes of the spectra: what this response keeps alone.
    pub fn approx_bytes(&self) -> usize {
        self.0.left.response_bytes() + self.0.right.response_bytes()
    }
}

/// One orbit's reverb: parameters + a stereo pair of partitioned convolvers.
impl std::fmt::Debug for OrbitReverb {
    /// The convolvers are megabytes of spectra; only the params identify one.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrbitReverb")
            .field("params", &self.params)
            .finish_non_exhaustive()
    }
}

pub struct OrbitReverb {
    params: ReverbParams,
    dispatch: DspDispatch,
    left: MonoConvolver,
    right: MonoConvolver,
}

impl OrbitReverb {
    /// Build from a custom impulse response (`irspeed`/`irbegin` walk plus
    /// `ConvolverNode` normalization). Allocates; call outside the audio callback.
    pub fn generate_custom(
        sample_rate: u32,
        params: ReverbParams,
        source: &crate::sample::DecodedSample,
    ) -> Self {
        Self::generate_custom_with_dispatch(sample_rate, params, source, DspDispatch::automatic())
    }

    /// Prepare a custom IR with the renderer's engine-kernel selection.
    /// This allocates and must run outside the audio callback.
    pub fn generate_custom_with_dispatch(
        sample_rate: u32,
        params: ReverbParams,
        source: &crate::sample::DecodedSample,
        dispatch: DspDispatch,
    ) -> Self {
        let max_frames = custom_ir_ceiling_frames(source.sample_rate());
        let (left_ir, right_ir, logical_frames) =
            custom_ir(sample_rate, params, source, max_frames);
        // Include the omitted zero tail in the RMS divisor to preserve the
        // wet level of the full-length IR.
        Self::normalize_and_plan_mode(
            sample_rate,
            params,
            &left_ir,
            &right_ir,
            logical_frames * 2,
            false,
            dispatch,
        )
    }

    fn plan_with_scale(
        params: ReverbParams,
        left_ir: &[f32],
        right_ir: &[f32],
        scale: f64,
        streaming: bool,
        dispatch: DspDispatch,
    ) -> Self {
        let mut planner = FftPlanSource::new();
        let kernel = dispatch.convolution();
        let (left, right) = MonoConvolver::build_stereo_pair(
            left_ir,
            right_ir,
            scale,
            &mut planner,
            streaming,
            kernel,
        );
        Self {
            params,
            dispatch,
            left,
            right,
        }
    }

    /// `power_frames` is the sample count the RMS power is averaged over:
    /// both IRs' lengths, unless the caller dropped trailing zeros it still
    /// wants counted (a custom IR bounded by the tail ceiling).
    fn normalize_and_plan_mode(
        sample_rate: u32,
        params: ReverbParams,
        left_ir: &[f32],
        right_ir: &[f32],
        power_frames: usize,
        streaming: bool,
        dispatch: DspDispatch,
    ) -> Self {
        let scale = normalization_scale(sample_rate, left_ir, right_ir, power_frames);
        Self::plan_with_scale(params, left_ir, right_ir, scale, streaming, dispatch)
    }

    /// Generate the IR and preplan the convolution for a caller that feeds
    /// one sample at a time instead of aligned 128-frame blocks: an `.FX()`
    /// stage, which runs inside the per-sample voice chain. The head is
    /// convolved in the time domain so the wet signal is not one hop late.
    /// See [`MonoConvolver::direct`]. Not real-time safe: call it from the
    /// producer thread or an offline render only.
    pub fn generate_streaming(sample_rate: u32, params: ReverbParams) -> Self {
        Self::generate_streaming_with_dispatch(sample_rate, params, DspDispatch::automatic())
    }

    /// Prepare a sample-fed IR with the renderer's engine-kernel selection.
    /// This allocates and must run outside the audio callback.
    pub fn generate_streaming_with_dispatch(
        sample_rate: u32,
        params: ReverbParams,
        dispatch: DspDispatch,
    ) -> Self {
        let mut noise = 0x5EEDC0DE_u64;
        let (left_ir, right_ir, sum_sq) =
            generate_stereo_channels_and_norm(sample_rate, params, &mut noise);
        let scale =
            normalization_scale_from_sum(sample_rate, sum_sq, left_ir.len() + right_ir.len());
        Self::plan_with_scale(params, &left_ir, &right_ir, scale, true, dispatch)
    }

    pub fn generate(sample_rate: u32, params: ReverbParams) -> Self {
        Self::generate_with_dispatch(sample_rate, params, DspDispatch::automatic())
    }

    /// Prepare a block-fed IR with the renderer's engine-kernel selection.
    /// This allocates and must run outside the audio callback.
    pub fn generate_with_dispatch(
        sample_rate: u32,
        params: ReverbParams,
        dispatch: DspDispatch,
    ) -> Self {
        // Fixed stream; both channels draw from it in order, mirroring the
        // two-channel loop in generateReverb.
        let mut noise = 0x5EEDC0DE_u64;
        let (left_ir, right_ir, sum_sq) =
            generate_stereo_channels_and_norm(sample_rate, params, &mut noise);
        let scale =
            normalization_scale_from_sum(sample_rate, sum_sq, left_ir.len() + right_ir.len());
        Self::plan_with_scale(params, &left_ir, &right_ir, scale, false, dispatch)
    }

    pub const fn dispatch(&self) -> DspDispatch {
        self.dispatch
    }

    /// Retarget only the exact engine-owned accumulation kernels. Existing
    /// spectra, FFT plans and convolution history stay valid and untouched.
    pub(crate) fn set_dispatch(&mut self, dispatch: DspDispatch) {
        let kernel = dispatch.convolution();
        for convolver in [&mut self.left, &mut self.right] {
            convolver.kernel = kernel;
            for tail in convolver.tails.iter_mut().flatten() {
                tail.kernel = kernel;
            }
        }
        self.dispatch = dispatch;
    }

    pub fn params(&self) -> ReverbParams {
        self.params
    }

    /// Roughly how much heap this instance holds, for pool accounting.
    ///
    /// The struct size of a convolver does not show its memory cost: the FFT
    /// of the impulse response and the matching input history dominate, and
    /// both grow with `roomsize`. A pool bounded by instance count therefore
    /// does not bound memory.
    pub fn approx_bytes(&self) -> usize {
        self.left.approx_bytes() + self.right.approx_bytes()
    }

    /// The bytes of this reverb that it does not share with the other
    /// reverbs of its [`ReverbResponse`].
    pub fn state_bytes(&self) -> usize {
        let response = self.left.response_bytes() + self.right.response_bytes();
        self.approx_bytes().saturating_sub(response)
    }

    /// Drop the tail (input history and overlap), keeping the planned IR.
    /// Cheap when the convolver never ran since the last reset.
    pub fn reset(&mut self) {
        self.left.reset();
        self.right.reset();
    }

    /// Gives each channel of `slot` its own block of the tail-hop grid, for
    /// a reverb that has run no block since its reset and that gets its next
    /// block at `frame`. A tail hop transforms a whole tail block in one
    /// callback, so reverbs that hop together can miss the deadline of that
    /// callback. Live orbits that each take their own slot hop apart. The
    /// silence in front of the input moves the output by float rounding only.
    pub(crate) fn spread_tail_hops(&mut self, frame: u64, slot: usize) {
        for (channel, convolver) in [&mut self.left, &mut self.right].into_iter().enumerate() {
            convolver.spread_tail_phases(frame, slot, channel);
        }
    }

    /// The impulse response of this reverb, for more reverbs that share its
    /// spectra. See [`ReverbResponse`].
    pub fn response(&self) -> ReverbResponse {
        ReverbResponse(Self {
            params: self.params,
            dispatch: self.dispatch,
            left: self.left.share(false, false),
            right: self.right.share(false, false),
        })
    }

    /// Whether the reverb can still give a sample other than zero while its
    /// input is zero from now on: its tail still sounds.
    pub(crate) fn rings(&self) -> bool {
        self.left.rings()
            || self.right.rings()
            || (self.left.wet_len == 0
                && [&self.left, &self.right].iter().any(|c| {
                    c.stage[..c.stage_fill]
                        .iter()
                        .any(|s| s.abs() > SILENCE_EPSILON)
                }))
    }

    /// Keep a newly selected room on the callback's hop grid. Only the
    /// switch needs a partial transform on an otherwise aligned stream.
    pub(crate) fn start_segment(&mut self, frame: u64, slot: usize, offset: usize) {
        self.spread_tail_hops(frame, slot);
        for channel in [&mut self.left, &mut self.right] {
            channel.stage[..offset].fill(0.0);
            channel.stage_fill = offset;
        }
    }

    /// A room switch can split a hop. The usual short-block bridge adds
    /// one hop of silence, which would move sound before the switch.
    pub(crate) fn process_segment(
        &mut self,
        split: bool,
        input: [&[f32]; 2],
        left: &mut [f32],
        right: &mut [f32],
    ) {
        if self.left.wet_len != 0
            || (self.left.stage_fill == 0 && (!split || left.len() == REVERB_BLOCK))
        {
            return self.process_block(input[0], input[1], left, right);
        }
        let mut at = 0;
        while at < left.len() {
            let start = self.left.stage_fill;
            let count = (REVERB_BLOCK - start).min(left.len() - at);
            let end = start + count;
            for (channel, samples) in [&mut self.left, &mut self.right].into_iter().zip(input) {
                channel.dirty = true;
                channel.stage[start..end].copy_from_slice(&samples[at..at + count]);
                channel.stage[end..].fill(0.0);
                channel.stage_fill = end % REVERB_BLOCK;
            }
            let (l, r) = (self.left.stage, self.right.stage);
            let mut wet = [[0.0; REVERB_BLOCK]; 2];
            let [wl, wr] = &mut wet;
            if end == REVERB_BLOCK {
                self.process_block(&l, &r, wl, wr);
            } else {
                if !self.rings() {
                    break;
                }
                // Only the head depends on this hop. Preview its causal
                // prefix with zero padding. The next preview or complete
                // hop overwrites the same (oldest) history row.
                let previous = |c: &MonoConvolver| (c.previous_block, c.head, c.filled);
                let saved = [previous(&self.left), previous(&self.right)];
                compute_stereo_head_wet(&mut self.left, &mut self.right, &l, &r);
                for (channel, state) in [&mut self.left, &mut self.right].into_iter().zip(saved) {
                    (channel.previous_block, channel.head, channel.filled) = state;
                }
                for i in start..end {
                    let z = self.left.work[REVERB_BLOCK + i];
                    wl[i] = z.re / FFT_SIZE as f32;
                    wr[i] = z.im / FFT_SIZE as f32;
                }
                for (channel, out) in [&self.left, &self.right].into_iter().zip(&mut wet) {
                    for tail in channel.tails.iter().flatten() {
                        for (sample, value) in out[start..end]
                            .iter_mut()
                            .zip(&tail.wet[tail.wet_read + start..])
                        {
                            *sample += value;
                        }
                    }
                }
            }
            for i in 0..count {
                left[at + i] += wet[0][start + i];
                right[at + i] += wet[1][start + i];
            }
            at += count;
        }
    }

    /// Convolve one ≤128-frame block of the orbit's stereo send and ADD the
    /// wet result into the stereo block buffers. Allocation-free.
    pub fn process_block(
        &mut self,
        input_left: &[f32],
        input_right: &[f32],
        out_left: &mut [f32],
        out_right: &mut [f32],
    ) {
        if input_left.is_empty() && input_right.is_empty() {
            return;
        }
        let len = input_left.len();
        // Aligned 128-frame fast path: stereo-packed FFT + direct wet addition
        // with no intermediate wet FIFO staging.
        if len == REVERB_BLOCK
            && input_right.len() == REVERB_BLOCK
            && out_left.len() >= REVERB_BLOCK
            && out_right.len() >= REVERB_BLOCK
            && self.left.direct.is_none()
            && self.right.direct.is_none()
            && self.left.stage_fill == 0
            && self.right.stage_fill == 0
            && self.left.wet_len == 0
            && self.right.wet_len == 0
        {
            self.left.dirty = true;
            self.right.dirty = true;
            update_silent_frames(&mut self.left.silent_frames, input_left);
            update_silent_frames(&mut self.right.silent_frames, input_right);
            let left_idle = self.left.is_idle_hop();
            let right_idle = self.right.is_idle_hop();
            if left_idle && right_idle {
                self.left.previous_block.copy_from_slice(input_left);
                self.right.previous_block.copy_from_slice(input_right);
                for tail in self.left.tails.iter_mut().flatten() {
                    tail.skip_hop();
                }
                for tail in self.right.tails.iter_mut().flatten() {
                    tail.skip_hop();
                }
                return;
            }
            if !left_idle && !right_idle {
                run_stereo_hop_direct(
                    &mut self.left,
                    &mut self.right,
                    input_left,
                    input_right,
                    &mut out_left[..REVERB_BLOCK],
                    &mut out_right[..REVERB_BLOCK],
                );
                return;
            }
            // One channel active, one channel idle: stage each through `run_hop`.
            self.left.stage.copy_from_slice(input_left);
            self.left.stage_fill = REVERB_BLOCK;
            self.left.run_hop();
            self.right.stage.copy_from_slice(input_right);
            self.right.stage_fill = REVERB_BLOCK;
            self.right.run_hop_borrowing(&mut self.left);
            for k in 0..REVERB_BLOCK {
                out_left[k] += self.left.wet[self.left.wet_head];
                self.left.wet_head = (self.left.wet_head + 1) % WET_CAP;
                self.left.wet_len -= 1;
                out_right[k] += self.right.wet[self.right.wet_head];
                self.right.wet_head = (self.right.wet_head + 1) % WET_CAP;
                self.right.wet_len -= 1;
            }
            return;
        }

        // General / misaligned / streaming stereo path: stage L and R in
        // lockstep so hops still execute the exact same stereo-packed FFTs as
        // the aligned fast path (bit-identical wet stream across chunking).
        if input_right.len() == len && self.left.stage_fill == self.right.stage_fill {
            debug_assert!(len <= REVERB_BLOCK && out_left.len() >= len && out_right.len() >= len);
            self.left.dirty = true;
            self.right.dirty = true;
            for (&sl, &sr) in input_left.iter().zip(input_right.iter()) {
                if sl.abs() > SILENCE_EPSILON {
                    self.left.silent_frames = 0;
                } else {
                    self.left.silent_frames = self.left.silent_frames.saturating_add(1);
                }
                if sr.abs() > SILENCE_EPSILON {
                    self.right.silent_frames = 0;
                } else {
                    self.right.silent_frames = self.right.silent_frames.saturating_add(1);
                }
                self.left.stage[self.left.stage_fill] = sl;
                self.left.stage_fill += 1;
                self.right.stage[self.right.stage_fill] = sr;
                self.right.stage_fill += 1;
                if self.left.stage_fill == REVERB_BLOCK {
                    if !self.left.is_idle_hop() && !self.right.is_idle_hop() {
                        run_stereo_hop_fifo(&mut self.left, &mut self.right);
                    } else {
                        self.left.run_hop();
                        self.right.run_hop_borrowing(&mut self.left);
                    }
                }
            }
            if self.left.wet_len < len {
                self.left.bridge_underflow();
            }
            if self.right.wet_len < len {
                self.right.bridge_underflow();
            }
            for ((ol, &sl), (or, &sr)) in out_left[..len]
                .iter_mut()
                .zip(input_left)
                .zip(out_right[..len].iter_mut().zip(input_right))
            {
                let wl = self.left.wet[self.left.wet_head];
                self.left.wet_head = (self.left.wet_head + 1) % WET_CAP;
                self.left.wet_len -= 1;
                let wr = self.right.wet[self.right.wet_head];
                self.right.wet_head = (self.right.wet_head + 1) % WET_CAP;
                self.right.wet_len -= 1;
                *ol += wl
                    + self
                        .left
                        .direct
                        .as_mut()
                        .map_or(0.0, |head| head.process(sl));
                *or += wr
                    + self
                        .right
                        .direct
                        .as_mut()
                        .map_or(0.0, |head| head.process(sr));
            }
            return;
        }

        self.left.process_block(input_left, out_left);
        self.right
            .process_block_borrowing(input_right, out_right, &mut self.left);
    }
}

/// ConvolverNode normalization: RMS level across both channels, with
/// `power_frames` counting samples from both channels. Apply a 0.000125 RMS
/// floor and a -58 dB calibration at the 44100 Hz reference rate.
fn sum_squares_f64(samples: &[f32]) -> f64 {
    let mut s0 = 0.0f64;
    let mut s1 = 0.0f64;
    let mut s2 = 0.0f64;
    let mut s3 = 0.0f64;
    let (chunks, rem) = samples.as_chunks::<4>();
    for chunk in chunks {
        let a = f64::from(chunk[0]);
        let b = f64::from(chunk[1]);
        let c = f64::from(chunk[2]);
        let d = f64::from(chunk[3]);
        s0 += a * a;
        s1 += b * b;
        s2 += c * c;
        s3 += d * d;
    }
    if let Some(&v) = rem.first() {
        let a = f64::from(v);
        s0 += a * a;
    }
    if let Some(&v) = rem.get(1) {
        let b = f64::from(v);
        s1 += b * b;
    }
    if let Some(&v) = rem.get(2) {
        let c = f64::from(v);
        s2 += c * c;
    }
    (s0 + s1) + (s2 + s3)
}

#[inline]
fn normalization_scale_from_sum(sample_rate: u32, sum: f64, power_frames: usize) -> f64 {
    let power = (sum / power_frames.max(1) as f64).sqrt().max(0.000125);
    (1.0 / power) * 10f64.powf(-58.0 / 20.0) * (44_100.0 / f64::from(sample_rate))
}

fn normalization_scale(
    sample_rate: u32,
    left_ir: &[f32],
    right_ir: &[f32],
    power_frames: usize,
) -> f64 {
    let sum = sum_squares_f64(left_ir) + sum_squares_f64(right_ir);
    normalization_scale_from_sum(sample_rate, sum, power_frames)
}

/// Maximum filled source frames for a resolver-admitted `roomsize`, whose
/// limit is [`MAX_REVERB_SECONDS`]. Frames beyond this are zero.
fn custom_ir_ceiling_frames(src_rate: u32) -> usize {
    (f64::from(MAX_REVERB_SECONDS) * f64::from(src_rate)).ceil() as usize
}

/// A custom IR's two channels at `sample_rate`, plus its full per-channel
/// length for normalization, including the omitted zero tail.
///
/// Deliberate quirks of the IR walk, after Strudel's `adjustLength`: output
/// starts with the source length and fills at most `src_rate * size_secs`
/// frames. Position walks `(offset + i * |speed|) % len`, is negated when
/// speed < 1, and indexes from the end when negative. Length, offset and
/// modulo use the whole source so bounding the output preserves the walk.
///
/// Retain only `ceiling_frames` plus one guard frame. For admitted room
/// sizes, omitted frames are zero and need no convolution partitions. The
/// guard frame lets resampling interpolate into that zero tail instead of
/// repeating the last filled frame.
fn custom_ir(
    sample_rate: u32,
    params: ReverbParams,
    source: &crate::sample::DecodedSample,
    ceiling_frames: usize,
) -> (Vec<f32>, Vec<f32>, usize) {
    let ir = params.ir.unwrap_or(IrParams {
        sample: crate::sample::SampleId(0),
        speed: 1.0,
        begin: 0.0,
    });
    let src_rate = source.sample_rate();
    let channels = source.channels().max(1);
    let src_frames = source.frames();
    let out_frames = src_frames.min(ceiling_frames.saturating_add(1));
    let pcm = source.pcm();
    let adjusted_channel = |channel: usize| -> Vec<f32> {
        let read = |frame: usize| -> f32 {
            let idx = frame * usize::from(channels) + channel.min(usize::from(channels) - 1);
            pcm.get(idx).copied().unwrap_or(0.0)
        };
        let len = src_frames as f64;
        let offset = (f64::from(IrParams::clamp_begin(ir.begin)) * len).floor();
        let fill = ((f64::from(src_rate) * f64::from(params.size_secs)) as usize)
            .min(src_frames)
            .min(out_frames);
        let mut out = vec![0.0f32; out_frames];
        for (i, slot) in out.iter_mut().enumerate().take(fill) {
            let mut position = (offset + i as f64 * f64::from(ir.speed.abs())) % len;
            if ir.speed < 1.0 {
                position = -position;
            }
            // Truncate toward zero; negative indexes from the end;
            // out of range reads 0.
            let idx = position.trunc();
            let resolved = if idx < 0.0 { len + idx } else { idx };
            *slot = if (0.0..len).contains(&resolved) {
                read(resolved as usize)
            } else {
                0.0
            };
        }
        out
    };
    let left_src = adjusted_channel(0);
    let right_src = adjusted_channel(1);
    // A decoded IR is normally already at the context rate when the walk
    // above runs, which is why it uses `src_rate` for its fill length. The
    // loader converts on the same terms, so this is a guard for a caller
    // that hands over something else, not a stage the sample path passes
    // through.
    let ratio = f64::from(src_rate) / f64::from(sample_rate);
    let resampled_len = |frames: usize| ((frames as f64) / ratio).floor() as usize;
    let resample = |data: &[f32]| -> Vec<f32> {
        if src_rate == sample_rate || data.is_empty() {
            return data.to_vec();
        }
        (0..resampled_len(data.len()))
            .map(|i| {
                let pos = i as f64 * ratio;
                let base = pos as usize;
                let t = (pos - base as f64) as f32;
                let a = data.get(base).copied().unwrap_or(0.0);
                let b = data.get(base + 1).copied().unwrap_or(a);
                a + (b - a) * t
            })
            .collect()
    };
    let logical_frames = if src_rate == sample_rate || src_frames == 0 {
        src_frames
    } else {
        resampled_len(src_frames)
    };
    (resample(&left_src), resample(&right_src), logical_frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_accumulation_dispatch_preserves_fft_plans_and_running_tails() {
        let params = ReverbParams {
            ir: None,
            size_secs: 0.2,
            fade_secs: 0.01,
            lp_start_hz: 8_000.0,
            lp_end_hz: 1_000.0,
        };
        let mut actual = OrbitReverb::generate(24_000, params);
        let mut expected =
            OrbitReverb::generate_with_dispatch(24_000, params, DspDispatch::portable());
        let fft = Arc::clone(&actual.left.fft);
        let tail_fft = Arc::clone(&actual.left.tails[0].as_ref().expect("long IR tail").fft);
        for block in 0..64 {
            if block == 23 {
                actual.set_dispatch(DspDispatch::portable());
                assert!(actual.dispatch().is_forced_portable());
                for convolver in [&actual.left, &actual.right] {
                    assert!(
                        convolver
                            .kernel
                            .same_implementation(ConvolutionKernel::PORTABLE)
                    );
                    for tail in convolver.tails.iter().flatten() {
                        assert!(tail.kernel.same_implementation(ConvolutionKernel::PORTABLE));
                    }
                }
                assert!(Arc::ptr_eq(&fft, &actual.left.fft));
                assert!(Arc::ptr_eq(
                    &tail_fft,
                    &actual.left.tails[0].as_ref().unwrap().fft
                ));
            }
            let input = std::array::from_fn::<_, REVERB_BLOCK, _>(|index| {
                if block < 16 {
                    ((index * 17 % 71) as f32 - 35.0) / 35.0
                } else {
                    0.0
                }
            });
            let (mut actual_left, mut actual_right) = ([0.0; REVERB_BLOCK], [0.0; REVERB_BLOCK]);
            let (mut expected_left, mut expected_right) =
                ([0.0; REVERB_BLOCK], [0.0; REVERB_BLOCK]);
            actual.process_block(&input, &input, &mut actual_left, &mut actual_right);
            expected.process_block(&input, &input, &mut expected_left, &mut expected_right);
            for (actual, expected) in actual_left
                .into_iter()
                .chain(actual_right)
                .zip(expected_left.into_iter().chain(expected_right))
            {
                assert!(actual.is_finite() && expected.is_finite());
                assert_eq!(actual.to_bits(), expected.to_bits(), "block {block}");
            }
        }
    }

    /// A callback buffer that is not a multiple of 128 frames (for example
    /// 2062) yields the aligned wet stream exactly, one hop (128 frames) late
    /// after one silent bridge at the first short call.
    #[test]
    fn misaligned_chunking_matches_the_aligned_wet_stream_one_hop_late() {
        let params = ReverbParams {
            ir: None,
            size_secs: 0.3,
            fade_secs: 0.02,
            lp_start_hz: 15_000.0,
            lp_end_hz: 1_000.0,
        };
        let mut aligned = OrbitReverb::generate(44_100, params);
        let mut chunked = OrbitReverb::generate(44_100, params);
        // Deterministic noise input, long enough for several "callbacks".
        let mut state = 0x1234_5678_u64;
        let total = 2062 * 8;
        let input: Vec<f32> = (0..total)
            .map(|_| {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                ((state >> 33) as f32 / (1u64 << 31) as f32) - 1.0
            })
            .collect();

        let render = |reverb: &mut OrbitReverb, chunks: &dyn Fn(usize) -> usize| -> Vec<f32> {
            let mut out = vec![0.0f32; total];
            let mut at = 0;
            while at < total {
                let len = chunks(at).min(total - at);
                let (left, right) = (input[at..at + len].to_vec(), input[at..at + len].to_vec());
                let mut wet_l = vec![0.0f32; len];
                let mut wet_r = vec![0.0f32; len];
                reverb.process_block(&left, &right, &mut wet_l, &mut wet_r);
                out[at..at + len].copy_from_slice(&wet_l);
                at += len;
            }
            out
        };
        let a = render(&mut aligned, &|_| REVERB_BLOCK);
        // The live pattern: within each 2062-frame callback, 16×128 then 14.
        let b = render(&mut chunked, &|at| {
            let in_callback = at % 2062;
            (2062 - in_callback).min(REVERB_BLOCK)
        });

        // Before the first short call (frame 2048) the streams are identical.
        assert_eq!(a[..2048], b[..2048]);
        // One silent bridge hop while the true hop gathers…
        assert!(b[2048..2176].iter().all(|s| *s == 0.0));
        // …then the aligned stream continues exactly one hop late, forever.
        for i in 2176..total {
            assert_eq!(a[i - REVERB_BLOCK], b[i], "diverged at frame {i}");
        }
        // And the wet stream carries real (nonzero) signal after the bridge.
        assert!(b[2176..].iter().any(|s| s.abs() > 1e-6));
    }

    #[test]
    fn split_room_returns_match_both_channels_through_the_tail() {
        let mut aligned = OrbitReverb::generate(
            48_000,
            ReverbParams {
                ir: None,
                size_secs: 0.3,
                fade_secs: 0.01,
                lp_start_hz: 15_000.0,
                lp_end_hz: 1_000.0,
            },
        );
        let mut split = aligned.response().reverb();
        let mut left = [0.0; REVERB_BLOCK];
        let mut right = [0.0; REVERB_BLOCK];
        left[17] = 1.0;
        right[102] = -0.5;
        for block in 0..128 {
            let [mut l, mut r] = [[0.0; REVERB_BLOCK]; 2];
            let [mut a, mut b] = [[0.0; REVERB_BLOCK]; 2];
            aligned.process_block(&left, &right, &mut l, &mut r);
            let cut = 1 + block % 127;
            for range in [0..cut, cut..REVERB_BLOCK] {
                split.process_segment(
                    true,
                    [&left[range.clone()], &right[range.clone()]],
                    &mut a[range.clone()],
                    &mut b[range],
                );
            }
            for (expected, actual) in l.into_iter().chain(r).zip(a.into_iter().chain(b)) {
                assert!((actual - expected).abs() < 1e-6, "block {block}");
            }
            if block == 4 {
                left.fill(0.0);
            }
            if block == 8 {
                right.fill(0.0);
            }
        }
    }

    #[test]
    fn impulse_response_envelope_matches_the_generator_contract() {
        let params = ReverbParams {
            ir: None,
            size_secs: 0.5,
            fade_secs: 0.05,
            lp_start_hz: 0.0, // skip the lowpass so the envelope is exact
            lp_end_hz: 0.0,
        };
        let mut noise = 1u64;
        let channel = generate_channel(48_000, params, &mut noise);
        assert_eq!(channel.len(), (0.5 * 1.5 * 48_000.0) as usize);
        // Fade-in: first sample silent, ramp up.
        assert_eq!(channel[0], 0.0);
        // Decay: |envelope| at decayTime is 1/1000 of the start.
        let window = |at: usize| -> f32 {
            channel[at..at + 480]
                .iter()
                .fold(0.0f32, |peak, s| peak.max(s.abs()))
        };
        let early = window(2_400); // just past fade-in
        let at_decay = window(24_000 - 480);
        assert!(
            at_decay < early * 0.01,
            "decay must reach ~-60 dB at decayTime: early {early}, late {at_decay}"
        );
    }

    /// The roomsize ceiling bounds a custom IR. The bound drops only zero
    /// frames: the planned IR is an exact prefix of the unbounded walk at
    /// every `irbegin`/`irspeed` and context rate, and the wet level is equal.
    #[test]
    fn a_custom_ir_past_the_ceiling_plans_a_prefix_of_the_unbounded_walk() {
        let rate = 8_000;
        let max_frames = custom_ir_ceiling_frames(rate);
        // Three ceilings of PCM - 30 s at 8 kHz - is cheap to build here.
        let pcm: Vec<f32> = (0..max_frames * 3)
            .map(|i| (((i * 37) % 211) as f32 - 105.0) / 105.0)
            .collect();
        let over =
            crate::sample::DecodedSample::from_parts(rate, 1, pcm).expect("over-ceiling IR source");
        let params = |speed: f32, begin: f32| ReverbParams {
            ir: Some(IrParams {
                sample: crate::sample::SampleId(0),
                speed,
                begin,
            }),
            // The longest walk the resolver admits; fade/lowpass are
            // generated-path knobs and are ignored by the custom walk.
            size_secs: MAX_REVERB_SECONDS,
            fade_secs: 0.01,
            lp_start_hz: 0.0,
            lp_end_hz: 0.0,
        };
        for (speed, begin) in [
            (1.0, 0.0),
            (1.0, 0.5),
            (2.0, 0.25),
            (-1.0, 0.0),
            (-2.0, 0.75),
        ] {
            for context_rate in [rate, 48_000] {
                let what = format!("speed {speed}, begin {begin}, at {context_rate} Hz");
                let (left, right, logical) =
                    custom_ir(context_rate, params(speed, begin), &over, max_frames);
                let (full_left, full_right, full_logical) =
                    custom_ir(context_rate, params(speed, begin), &over, usize::MAX);
                assert_eq!(logical, full_logical, "{what}");
                assert_eq!(full_left.len(), full_logical, "{what}");
                for (bounded, full) in [(&left, &full_left), (&right, &full_right)] {
                    assert!(
                        bounded.len() * 2 < full.len(),
                        "the ceiling bounds the IR: {what}"
                    );
                    assert!(
                        bounded[..] == full[..bounded.len()],
                        "the bounded IR is a prefix of the unbounded walk: {what}"
                    );
                    assert!(
                        full[bounded.len()..].iter().all(|sample| *sample == 0.0),
                        "only frames that were always zero are dropped: {what}"
                    );
                }
                // Averaged over the unbounded length, the power - and so the
                // wet level - is exactly the unbounded IR's.
                assert_eq!(
                    normalization_scale(context_rate, &left, &right, logical * 2),
                    normalization_scale(
                        context_rate,
                        &full_left,
                        &full_right,
                        full_left.len() + full_right.len()
                    ),
                    "{what}"
                );
                assert!(
                    full_left.iter().any(|sample| *sample != 0.0),
                    "the walk reads audio: {what}"
                );
            }
        }
        // The planned convolver is the bounded IR, not the source.
        let planned = OrbitReverb::generate_custom(rate, params(1.0, 0.0), &over);
        let bounded_len = max_frames + 1;
        let expected_tail_parts: usize = stage_bounds_for_ir(bounded_len)
            .iter()
            .map(|&(block, end)| {
                let slice_end = end.min(bounded_len);
                if block < slice_end {
                    (slice_end - block).div_ceil(block)
                } else {
                    0
                }
            })
            .sum();
        for convolver in [&planned.left, &planned.right] {
            assert_eq!(convolver.ir_frames, bounded_len);
            let actual_parts: usize = convolver
                .tails
                .iter()
                .flatten()
                .map(|t| t.partition_count)
                .sum();
            assert_eq!(actual_parts, expected_tail_parts);
        }
    }

    /// The same equality for an impulse response past the 2048-sample head,
    /// so the coarse tail partitions run.
    #[test]
    fn a_long_impulse_response_still_matches_direct_convolution() {
        let ir: Vec<f32> = (0..9_000)
            .map(|i| (((i * 37) % 211) as f32 - 105.0) / 105.0 * (1.0 - i as f32 / 9_000.0))
            .collect();
        let mut planner = FftPlanSource::new();
        let mut convolver = MonoConvolver::new(&ir, &mut planner, ConvolutionKernel::PORTABLE);

        let frames = 6_144;
        let input: Vec<f32> = (0..frames)
            .map(|i| (((i * 53) % 97) as f32 - 48.0) / 48.0)
            .collect();
        let mut partitioned = vec![0.0f32; frames];
        for block in 0..frames / REVERB_BLOCK {
            let range = block * REVERB_BLOCK..(block + 1) * REVERB_BLOCK;
            let mut out = [0.0f32; REVERB_BLOCK];
            convolver.process_block(&input[range.clone()], &mut out);
            partitioned[range].copy_from_slice(&out);
        }

        let mut worst = 0.0f64;
        for n in 0..frames {
            let mut direct = 0.0f64;
            for (k, tap) in ir.iter().enumerate() {
                if n >= k {
                    direct += f64::from(input[n - k]) * f64::from(*tap);
                }
            }
            worst = worst.max((f64::from(partitioned[n]) - direct).abs());
        }
        // Float32 FFT round-trip over thousands of taps; the signal itself
        // reaches into the tens, so this is parts-per-million.
        assert!(worst < 5e-2, "worst tail divergence {worst}");
    }

    /// An orbit that goes quiet must stop costing anything, and must come
    /// back intact. The skip is only sound if a resumed reverb is identical
    /// to one that never idled, so this compares the two directly.
    #[test]
    fn an_idle_reverb_resumes_exactly_as_if_it_had_never_idled() {
        let ir: Vec<f32> = (0..6_000)
            .map(|i| (((i * 37) % 211) as f32 - 105.0) / 105.0 * (1.0 - i as f32 / 6_000.0))
            .collect();
        let frames = 64 * REVERB_BLOCK;
        // A hit, a long silence well past the idle threshold, then another.
        let mut input = vec![0.0f32; frames];
        for (n, slot) in input.iter_mut().enumerate() {
            if n < REVERB_BLOCK || (n >= frames - 2 * REVERB_BLOCK && n < frames - REVERB_BLOCK) {
                *slot = (((n * 53) % 97) as f32 - 48.0) / 48.0;
            }
        }

        let mut planner = FftPlanSource::new();
        let mut convolver = MonoConvolver::new(&ir, &mut planner, ConvolutionKernel::PORTABLE);
        let mut got = vec![0.0f32; frames];
        for block in 0..frames / REVERB_BLOCK {
            let range = block * REVERB_BLOCK..(block + 1) * REVERB_BLOCK;
            let mut out = [0.0f32; REVERB_BLOCK];
            convolver.process_block(&input[range.clone()], &mut out);
            got[range].copy_from_slice(&out);
        }

        let mut worst = 0.0f64;
        for n in 0..frames {
            let mut direct = 0.0f64;
            for (k, tap) in ir.iter().enumerate() {
                if n >= k {
                    direct += f64::from(input[n - k]) * f64::from(*tap);
                }
            }
            worst = worst.max((f64::from(got[n]) - direct).abs());
        }
        assert!(worst < 5e-2, "idling changed the output: worst {worst}");
        // And the second hit must actually be audible, or the test would pass
        // on a convolver that fell silent for good.
        let after = &got[frames - 2 * REVERB_BLOCK..];
        let peak = after.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
        assert!(peak > 0.01, "the reverb never woke up: peak {peak}");
    }

    /// The split point itself: an impulse response of exactly one head plus
    /// one sample has a one-sample tail, and an all-head one has none.
    #[test]
    fn the_head_tail_boundary_convolves_correctly() {
        for length in [TAIL_START - 1, TAIL_START, TAIL_START + 1, TAIL_START * 2] {
            let ir: Vec<f32> = (0..length)
                .map(|i| (((i * 17) % 71) as f32 - 35.0) / 35.0)
                .collect();
            let mut planner = FftPlanSource::new();
            let mut convolver = MonoConvolver::new(&ir, &mut planner, ConvolutionKernel::PORTABLE);
            let frames = length + 2 * REVERB_BLOCK;
            let frames = frames.next_multiple_of(REVERB_BLOCK);
            let input: Vec<f32> = (0..frames)
                .map(|i| if i == 0 { 1.0 } else { 0.0 })
                .collect();
            let mut got = vec![0.0f32; frames];
            for block in 0..frames / REVERB_BLOCK {
                let range = block * REVERB_BLOCK..(block + 1) * REVERB_BLOCK;
                let mut out = [0.0f32; REVERB_BLOCK];
                convolver.process_block(&input[range.clone()], &mut out);
                got[range].copy_from_slice(&out);
            }
            // A unit impulse in must give the impulse response back.
            for (n, tap) in ir.iter().enumerate() {
                assert!(
                    (got[n] - tap).abs() < 1e-3,
                    "ir length {length}, sample {n}: got {} want {tap}",
                    got[n]
                );
            }
        }
    }

    /// A reverb rings while its tail can still give a sample other than
    /// zero. Once it says it does not, it gives exact zeros, also on input
    /// blocks that do not line up with its hops.
    #[test]
    fn a_reverb_gives_zeros_once_it_no_longer_rings() {
        let params = ReverbParams {
            ir: None,
            size_secs: 0.05,
            fade_secs: 0.01,
            lp_start_hz: 8_000.0,
            lp_end_hz: 1_000.0,
        };
        for first in [REVERB_BLOCK, 100] {
            let mut reverb = OrbitReverb::generate(48_000, params);
            assert!(!reverb.rings(), "a new reverb is idle");
            let burst = [0.5f32; REVERB_BLOCK];
            let [mut left, mut right] = [[0.0f32; REVERB_BLOCK]; 2];
            let (sent_left, sent_right) = (&burst[..first], &burst[..first]);
            reverb.process_block(
                sent_left,
                sent_right,
                &mut left[..first],
                &mut right[..first],
            );
            assert!(reverb.rings());
            let silence = [0.0f32; REVERB_BLOCK];
            let (mut last_sound, mut quiet_from) = (0, None);
            for block in 1..100 {
                let [mut left, mut right] = [[0.0f32; REVERB_BLOCK]; 2];
                reverb.process_block(&silence, &silence, &mut left, &mut right);
                let sounds = left.iter().chain(&right).any(|sample| *sample != 0.0);
                if sounds {
                    last_sound = block;
                }
                if quiet_from.is_none() && !reverb.rings() {
                    quiet_from = Some(block);
                }
                assert!(
                    quiet_from.is_none() || !sounds,
                    "block {block} sounds after the reverb went quiet"
                );
            }
            let quiet_from = quiet_from.expect("the tail never ended");
            // The response is 3 600 frames, 28 blocks.
            assert!(last_sound >= 28, "the tail sounded {last_sound} blocks");
            // The margin of the idle skip.
            let margin = (reverb.left.max_tail_block + 2 * REVERB_BLOCK) / REVERB_BLOCK + 1;
            assert!(
                quiet_from <= last_sound + margin,
                "{quiet_from} after {last_sound}"
            );
        }
    }

    /// A tail that hops on another block of the head clock gives the same
    /// output, up to float rounding.
    #[test]
    fn a_tail_phase_keeps_the_output() {
        let ir: Vec<f32> = (0..6_000)
            .map(|i| (((i * 37) % 211) as f32 - 105.0) / 105.0 * (1.0 - i as f32 / 6_000.0))
            .collect();
        let frames = 64 * REVERB_BLOCK;
        let input: Vec<f32> = (0..frames)
            .map(|n| (((n * 53) % 97) as f32 - 48.0) / 48.0)
            .collect();
        let run = |hops: Option<usize>| {
            let mut planner = FftPlanSource::new();
            let mut convolver = MonoConvolver::new(&ir, &mut planner, ConvolutionKernel::PORTABLE);
            if let Some(hops) = hops {
                convolver.set_tail_phase(hops);
            }
            let mut got = vec![0.0f32; frames];
            for (block, out) in input.chunks(REVERB_BLOCK).zip(got.chunks_mut(REVERB_BLOCK)) {
                convolver.process_block(block, out);
            }
            got
        };
        let reference = run(None);
        let peak = reference.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
        for hops in 1..16 {
            let got = run(Some(hops));
            let worst = got
                .iter()
                .zip(&reference)
                .fold(0.0f32, |worst, (a, b)| worst.max((a - b).abs()));
            assert!(
                worst <= peak * 1e-5,
                "phase {hops}: worst {worst} of {peak}"
            );
        }
    }

    /// A reverb made from a response sounds as the reverb that made the
    /// response, and the response knows while such a reverb exists.
    #[test]
    fn a_reverb_from_a_response_matches_a_new_one() {
        let params = ReverbParams {
            ir: None,
            size_secs: 0.2,
            fade_secs: 0.05,
            lp_start_hz: 15_000.0,
            lp_end_hz: 1_000.0,
        };
        let mut made = OrbitReverb::generate(48_000, params);
        let response = made.response();
        assert!(response.in_use());
        let mut shared = response.reverb();
        assert!(response.approx_bytes() > 0);
        assert!(shared.state_bytes() < shared.approx_bytes());
        let input: Vec<f32> = (0..32 * REVERB_BLOCK)
            .map(|n| (((n * 53) % 97) as f32 - 48.0) / 48.0)
            .collect();
        for block in input.chunks(REVERB_BLOCK) {
            let mut a = [[0.0f32; REVERB_BLOCK]; 2];
            let mut b = [[0.0f32; REVERB_BLOCK]; 2];
            let [a_left, a_right] = &mut a;
            let [b_left, b_right] = &mut b;
            made.process_block(block, block, a_left, a_right);
            shared.process_block(block, block, b_left, b_right);
            assert_eq!(a, b);
        }
        drop((made, shared));
        assert!(!response.in_use());
    }

    #[test]
    fn three_stage_asymmetric_stereo_matches_portable_and_direct_convolution() {
        // Exercises the 8192-sample third Gardner stage (ir_len > 24_576) with
        // distinct L/R signals and verifies zero L/R crosstalk plus bit-exact
        // automatic-vs-portable parity.
        let params = ReverbParams {
            ir: None,
            size_secs: 0.4,
            fade_secs: 0.02,
            lp_start_hz: 15_000.0,
            lp_end_hz: 1_000.0,
        };
        let mut auto =
            OrbitReverb::generate_with_dispatch(48_000, params, DspDispatch::automatic());
        let mut portable =
            OrbitReverb::generate_with_dispatch(48_000, params, DspDispatch::portable());
        assert!(auto.left.ir_frames > FAR_STAGE_MIN_IR);
        assert!(auto.left.tails[1].is_some());
        let blocks = 240; // > 30_720 frames, spanning multiple 8192-frame hops.
        for b in 0..blocks {
            let mut in_l = [0.0f32; REVERB_BLOCK];
            let mut in_r = [0.0f32; REVERB_BLOCK];
            if b == 0 {
                in_l[0] = 1.0;
            } else if b == 3 {
                in_r[17] = -0.75;
            }
            let (mut al, mut ar) = ([0.0f32; REVERB_BLOCK], [0.0f32; REVERB_BLOCK]);
            let (mut pl, mut pr) = ([0.0f32; REVERB_BLOCK], [0.0f32; REVERB_BLOCK]);
            auto.process_block(&in_l, &in_r, &mut al, &mut ar);
            portable.process_block(&in_l, &in_r, &mut pl, &mut pr);
            for i in 0..REVERB_BLOCK {
                assert_eq!(al[i].to_bits(), pl[i].to_bits(), "L {b}:{i}");
                assert_eq!(ar[i].to_bits(), pr[i].to_bits(), "R {b}:{i}");
            }
            // Before R receives any signal (b < 3), R output must stay silent.
            if b < 3 {
                assert!(ar.iter().all(|&s| s == 0.0), "L leaked into R at block {b}");
            }
        }
    }

    /// A signal on the right channel alone, into a reverb that never rang,
    /// rings the right channel as it does with the left channel playing too.
    #[test]
    fn a_right_only_signal_rings_a_cold_stereo_reverb() {
        let params = ReverbParams {
            ir: None,
            size_secs: 0.4,
            fade_secs: 0.02,
            lp_start_hz: 15_000.0,
            lp_end_hz: 1_000.0,
        };
        let mut alone =
            OrbitReverb::generate_with_dispatch(48_000, params, DspDispatch::portable());
        let mut both = OrbitReverb::generate_with_dispatch(48_000, params, DspDispatch::portable());
        assert!(alone.right.tails[0].is_some(), "test premise: a tail stage");
        let silence = [0.0f32; REVERB_BLOCK];
        let mut peak = 0.0f32;
        // Past the first hop of each tail stage.
        for block in 0..96 {
            let mut hit = [0.0f32; REVERB_BLOCK];
            if block == 0 {
                hit[5] = 0.8;
            }
            let (mut alone_l, mut alone_r) = ([0.0f32; REVERB_BLOCK], [0.0f32; REVERB_BLOCK]);
            let (mut both_l, mut both_r) = ([0.0f32; REVERB_BLOCK], [0.0f32; REVERB_BLOCK]);
            alone.process_block(&silence, &hit, &mut alone_l, &mut alone_r);
            both.process_block(&hit, &hit, &mut both_l, &mut both_r);
            assert!(alone_l.iter().all(|&s| s == 0.0), "block {block}");
            // The two runs take different transforms, so they agree to
            // rounding, not to the bit.
            for (i, (alone, both)) in alone_r.iter().zip(&both_r).enumerate() {
                assert!((alone - both).abs() < 1e-5, "{block}:{i} {alone} {both}");
                peak = peak.max(alone.abs());
            }
        }
        assert!(peak > 1e-3, "the right channel never rang: peak {peak}");
    }

    #[test]
    fn short_ir_idle_resume_flushes_head_history_completely() {
        // Short IR (max_tail_block == 0, partition_count == 2) must flush all
        // head history slots before idling so resuming after a large impulse
        // matches a freshly reset convolver.
        let mut ir = vec![0.0f32; 200];
        ir[0] = 0.5;
        ir[150] = 0.25;
        let kernel = ConvolutionKernel::automatic();
        let mut planner = FftPlanSource::new();
        let mut resumed = MonoConvolver::new(&ir, &mut planner, kernel);
        let mut fresh = MonoConvolver::new(&ir, &mut planner, kernel);
        let mut loud = [0.0f32; REVERB_BLOCK];
        loud[0] = 1_000_000.0;
        let zeros = [0.0f32; REVERB_BLOCK];
        let mut out = [0.0f32; REVERB_BLOCK];
        resumed.process_block(&loud, &mut out);
        // Feed silence until idle triggers and stays idle for several blocks.
        for _ in 0..10 {
            out.fill(0.0);
            resumed.process_block(&zeros, &mut out);
        }
        assert!(resumed.is_idle_hop());
        // Resume with a tiny unit impulse and compare against a fresh convolver.
        let mut tiny = [0.0f32; REVERB_BLOCK];
        tiny[0] = 1.0;
        for step in 0..4 {
            let input = if step == 0 { &tiny } else { &zeros };
            let mut got = [0.0f32; REVERB_BLOCK];
            let mut want = [0.0f32; REVERB_BLOCK];
            resumed.process_block(input, &mut got);
            fresh.process_block(input, &mut want);
            for i in 0..REVERB_BLOCK {
                assert_eq!(got[i].to_bits(), want[i].to_bits(), "step {step}:{i}");
            }
        }
    }

    #[test]
    fn generate_stereo_channels_matches_scalar_channel_bit_for_bit() {
        let cases = [
            ReverbParams {
                ir: None,
                size_secs: 0.25,
                fade_secs: 0.02,
                lp_start_hz: 15_000.0,
                lp_end_hz: 1_000.0,
            },
            ReverbParams {
                ir: None,
                size_secs: 0.1,
                fade_secs: 0.0,
                lp_start_hz: 24_000.0,
                lp_end_hz: 0.0,
            },
            ReverbParams {
                ir: None,
                size_secs: 0.1,
                fade_secs: 0.01,
                lp_start_hz: 4_000.0,
                lp_end_hz: 4_000.0,
            },
            ReverbParams {
                ir: None,
                size_secs: 0.1,
                fade_secs: 0.01,
                lp_start_hz: 0.0,
                lp_end_hz: 1_000.0,
            },
        ];
        for params in cases {
            let mut n_stereo = 0x5EEDC0DE_u64;
            let (sl, sr, fused_sum) =
                generate_stereo_channels_and_norm(48_000, params, &mut n_stereo);
            let mut n_scalar = 0x5EEDC0DE_u64;
            let xl = generate_channel(48_000, params, &mut n_scalar);
            let xr = generate_channel(48_000, params, &mut n_scalar);
            assert_eq!(n_stereo, n_scalar);
            assert_eq!(sl.len(), xl.len());
            assert_eq!(sr.len(), xr.len());
            let expected_sum = sum_squares_f64(&xl) + sum_squares_f64(&xr);
            assert_eq!(
                fused_sum.to_bits(),
                expected_sum.to_bits(),
                "sum_sq {params:?}"
            );
            for i in 0..sl.len() {
                assert_eq!(sl[i].to_bits(), xl[i].to_bits(), "L {params:?}:{i}");
                assert_eq!(sr[i].to_bits(), xr[i].to_bits(), "R {params:?}:{i}");
            }
        }
    }
}
