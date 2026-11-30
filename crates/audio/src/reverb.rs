//! The `room` reverb: generated-impulse convolution, per orbit.
//!
//! - IR synthesis: stereo noise decaying `(1/1000)^(j/decayFrames)` over
//!   `1.5 × decayTime`, a linear fade-in over `fadeInTime`, then ONE lowpass
//!   biquad whose frequency ramps linearly from `lpFreqStart` (roomlp) to
//!   `lpFreqEnd` (roomdim) across `decayTime` and holds - Q is 0.0001 dB,
//!   the same coefficient formulas `crate::biquad` uses.
//! - One reverb per orbit, regenerated only when parameters change; the send
//!   taps post-pan (like the delay send) scaled by `room`, and the return
//!   joins the orbit's summing node - INSIDE the duck gain.
//! - The convolution follows the Web Audio ConvolverNode contract for a
//!   stereo input with a stereo IR: each channel convolves independently.
//!
//! The IR noise is a fixed splitmix64 stream, so renders are deterministic;
//! a random-seeded tail would be unreproducible even against itself. The
//! decay/lowpass ENVELOPE is what defines the sound.
//!
//! Real-time shape: everything here that allocates (IR synthesis, FFT
//! planning, partition spectra) runs at GENERATE time on a producer thread
//! (or inline for offline renders). [`OrbitReverb::process_block`] performs
//! only preplanned transforms into preallocated scratch.

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;

use rustfft::Fft;
#[cfg(not(target_arch = "wasm32"))]
use rustfft::FftPlanner;
use rustfft::num_complex::Complex;
#[cfg(target_arch = "wasm32")]
use rustfft::{FftDirection, algorithm::Radix4};

use crate::DspDispatch;
use crate::convolution_kernel::ConvolutionKernel;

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
        FftPlanner::new().plan_fft_forward(len)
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
        FftPlanner::new().plan_fft_inverse(len)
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
        Arc::new(Radix4::new(len, FftDirection::Forward))
    }

    fn inverse(&mut self, len: usize) -> Arc<dyn Fft<f32>> {
        Arc::new(Radix4::new(len, FftDirection::Inverse))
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

/// Largest `roomsize` accepted: the partition count (and with it the
/// callback's multiply-accumulate cost) grows linearly with the tail.
pub const MAX_REVERB_SECONDS: f32 = 10.0;

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E3779B97F4A7C15);
    let mut z = *state;
    z ^= z >> 30;
    z = z.wrapping_mul(0xBF58476D1CE4E5B9);
    z ^= z >> 27;
    z = z.wrapping_mul(0x94D049BB133111EB);
    z ^= z >> 31;
    z
}

/// Uniform noise in [-1, 1) on the deterministic stream.
fn noise_sample(state: &mut u64) -> f32 {
    ((splitmix64(state) >> 40) as f32 / (1u64 << 24) as f32) * 2.0 - 1.0
}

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

/// Generate raw decayed + faded noise for one IR channel.
fn generate_noise_channel(
    total_frames: usize,
    fade_frames: usize,
    decay_base: f64,
    noise: &mut u64,
) -> Vec<f32> {
    let mut channel: Vec<f32> = Vec::with_capacity(total_frames);
    let mut envelope = 1.0f64;
    for _ in 0..total_frames {
        channel.push((f64::from(noise_sample(noise)) * envelope) as f32);
        envelope *= decay_base;
    }
    let fade_len = fade_frames.min(total_frames);
    let fade_f32 = fade_frames as f32;
    for (j, value) in channel.iter_mut().enumerate().take(fade_len) {
        *value *= j as f32 / fade_f32;
    }
    channel
}

/// Both channels of the generated impulse response, sharing one ramped-lowpass
/// coefficient evaluation per frame while preserving the exact sequential noise
/// stream and bit-identical per-channel filtering.
fn generate_stereo_channels(
    sample_rate: u32,
    params: ReverbParams,
    noise: &mut u64,
) -> (Vec<f32>, Vec<f32>) {
    let sr = f64::from(sample_rate);
    let decay_time = f64::from(params.size_secs.clamp(0.001, MAX_REVERB_SECONDS));
    let total_time = decay_time * 1.5;
    let decay_frames = (decay_time * sr).round().max(1.0);
    let total_frames = (total_time * sr).round() as usize;
    let fade_frames = (f64::from(params.fade_secs.max(0.0)) * sr).round() as usize;
    // 60 dB is a factor of 1000 in amplitude.
    let decay_base = (1.0f64 / 1000.0).powf(1.0 / decay_frames);

    // Draw left then right in order, matching `generate_channel` twice.
    let mut left = generate_noise_channel(total_frames, fade_frames, decay_base, noise);
    let mut right = generate_noise_channel(total_frames, fade_frames, decay_base, noise);

    // applyGradualLowpass: skipped entirely when lpFreqStart is 0.
    if params.lp_start_hz != 0.0 {
        let lp_start = f64::from(params.lp_start_hz).min(sr / 2.0);
        let lp_end = f64::from(params.lp_end_hz).min(sr / 2.0);
        let inv_nyquist = 2.0 / sr;
        let inv_2res = 0.5 / 10.0f64.powf(0.0001 / 20.0);
        let inv_sr = 1.0 / sr;
        let inv_decay = 1.0 / decay_time;
        let mut left_filter = RampedLowpass::new();
        let mut right_filter = RampedLowpass::new();
        for (j, (l, r)) in left.iter_mut().zip(right.iter_mut()).enumerate() {
            let t = j as f64 * inv_sr;
            let frequency = if t >= decay_time {
                lp_end
            } else {
                lp_start + (lp_end - lp_start) * (t * inv_decay)
            };
            left_filter.update_coefficients(frequency, inv_nyquist, inv_2res);
            right_filter.b0 = left_filter.b0;
            right_filter.b1 = left_filter.b1;
            right_filter.b2 = left_filter.b2;
            right_filter.a1 = left_filter.a1;
            right_filter.a2 = left_filter.a2;
            *l = left_filter.step(f64::from(*l)) as f32;
            *r = right_filter.step(f64::from(*r)) as f32;
        }
    }
    (left, right)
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

/// Fill a spectrum's upper half with the conjugates of its lower half.
fn fill_conjugate_half(spectrum: &mut [Complex<f32>]) {
    let len = spectrum.len();
    for k in 1..len / 2 {
        let lower = spectrum[k];
        spectrum[len - k] = Complex {
            re: lower.re,
            im: -lower.im,
        };
    }
}

/// Accumulate `count` partitioned half-spectra (`bins` complex values each)
/// from flat ring `history` and flat `partitions` in exact lag order `0..count`,
/// tiling across frequency bins so the active accumulator slice stays in L1d
/// cache while register-blocking four partitions per pass.
#[inline]
fn accumulate_flat(
    kernel: ConvolutionKernel,
    accumulator: &mut [Complex<f32>],
    history: &[Complex<f32>],
    partitions: &[Complex<f32>],
    head: usize,
    count: usize,
    bins: usize,
) {
    const BIN_TILE: usize = 1024;
    let acc = &mut accumulator[..bins];
    let mut base = 0usize;
    while base < bins {
        let end = (base + BIN_TILE).min(bins);
        let acc_tile = &mut acc[base..end];
        acc_tile.fill(Complex::default());
        let mut lag = 0usize;
        while lag + 4 <= count {
            let s0 = (head + count - lag) % count;
            let s1 = (head + count - (lag + 1)) % count;
            let s2 = (head + count - (lag + 2)) % count;
            let s3 = (head + count - (lag + 3)) % count;
            kernel.multiply_accumulate_4(
                acc_tile,
                [
                    &history[s0 * bins + base..s0 * bins + end],
                    &history[s1 * bins + base..s1 * bins + end],
                    &history[s2 * bins + base..s2 * bins + end],
                    &history[s3 * bins + base..s3 * bins + end],
                ],
                [
                    &partitions[lag * bins + base..lag * bins + end],
                    &partitions[(lag + 1) * bins + base..(lag + 1) * bins + end],
                    &partitions[(lag + 2) * bins + base..(lag + 2) * bins + end],
                    &partitions[(lag + 3) * bins + base..(lag + 3) * bins + end],
                ],
            );
            lag += 4;
        }
        while lag < count {
            let slot = (head + count - lag) % count;
            kernel.multiply_accumulate(
                acc_tile,
                &history[slot * bins + base..slot * bins + end],
                &partitions[lag * bins + base..lag * bins + end],
            );
            lag += 1;
        }
        base = end;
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
    /// Flat contiguous Hermitian half-spectra (`partition_count * bins`),
    /// shared by the reverbs made from one [`ReverbResponse`].
    partitions: Arc<[Complex<f32>]>,
    partition_count: usize,
    /// Flat contiguous input history (`partition_count * bins`, or empty
    /// when held inside a [`ReverbResponse`]).
    history: Box<[Complex<f32>]>,
    head: usize,
    previous_block: Vec<f32>,
    stage: Vec<f32>,
    stage_fill: usize,
    work: Vec<Complex<f32>>,
    accumulator: Vec<Complex<f32>>,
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
        (self.partitions.len()
            + self.history.len()
            + self.work.len()
            + self.accumulator.len()
            + self.scratch.len())
            * complex
            + (self.previous_block.len() + self.stage.len() + self.wet.len())
                * std::mem::size_of::<f32>()
    }

    #[allow(clippy::too_many_arguments)]
    fn from_partitions(
        block_size: usize,
        partitions: Arc<[Complex<f32>]>,
        partition_count: usize,
        fft: Arc<dyn Fft<f32>>,
        ifft: Arc<dyn Fft<f32>>,
        scratch_len: usize,
        kernel: ConvolutionKernel,
    ) -> Self {
        let fft_size = 2 * block_size;
        let bins = block_size + 1;
        let history = vec![Complex::default(); partition_count * bins].into_boxed_slice();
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
            previous_block: vec![0.0; block_size],
            stage: vec![0.0; block_size],
            stage_fill: 0,
            work: vec![Complex::default(); fft_size],
            accumulator: vec![Complex::default(); fft_size],
            scratch: vec![Complex::default(); scratch_len],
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
        block_size: usize,
        stage_end: usize,
        planner: &mut FftPlanSource,
        kernel: ConvolutionKernel,
    ) -> Option<Self> {
        let tail = Self::stage_slice(ir, block_size, stage_end)?;
        let fft_size = 2 * block_size;
        let bins = block_size + 1;
        let fft = planner.forward(fft_size);
        let ifft = planner.inverse(fft_size);
        let scratch_len = fft
            .get_inplace_scratch_len()
            .max(ifft.get_inplace_scratch_len());
        let mut scratch = vec![Complex::default(); scratch_len];
        let mut work = vec![Complex::default(); fft_size];
        let count = tail.len().div_ceil(block_size);
        let mut partitions = vec![Complex::default(); count * bins];
        for (p, chunk) in tail.chunks(block_size).enumerate() {
            work.fill(Complex::default());
            for (bin, &sample) in work.iter_mut().zip(chunk) {
                bin.re = sample;
            }
            fft.process_with_scratch(&mut work, &mut scratch);
            partitions[p * bins..(p + 1) * bins].copy_from_slice(&work[..bins]);
        }
        Some(Self::from_partitions(
            block_size,
            partitions.into(),
            count,
            fft,
            ifft,
            scratch_len,
            kernel,
        ))
    }

    fn new_stages(
        ir: &[f32],
        planner: &mut FftPlanSource,
        kernel: ConvolutionKernel,
    ) -> [Option<Self>; TAIL_STAGE_COUNT] {
        stage_bounds_for_ir(ir.len())
            .map(|(block, end)| Self::new_stage(ir, block, end, planner, kernel))
    }

    /// Build left and right tail stages together using one stereo-packed FFT
    /// per IR partition when both channels share the same stage length.
    fn new_stereo_stage(
        left_ir: &[f32],
        right_ir: &[f32],
        block_size: usize,
        stage_end: usize,
        planner: &mut FftPlanSource,
        kernel: ConvolutionKernel,
    ) -> (Option<Self>, Option<Self>) {
        let left_tail = Self::stage_slice(left_ir, block_size, stage_end);
        let right_tail = Self::stage_slice(right_ir, block_size, stage_end);
        let (Some(lt), Some(rt)) = (left_tail, right_tail) else {
            return (
                Self::new_stage(left_ir, block_size, stage_end, planner, kernel),
                Self::new_stage(right_ir, block_size, stage_end, planner, kernel),
            );
        };
        if lt.len() != rt.len() {
            return (
                Self::new_stage(left_ir, block_size, stage_end, planner, kernel),
                Self::new_stage(right_ir, block_size, stage_end, planner, kernel),
            );
        }
        let fft_size = 2 * block_size;
        let bins = block_size + 1;
        let fft = planner.forward(fft_size);
        let ifft = planner.inverse(fft_size);
        let scratch_len = fft
            .get_inplace_scratch_len()
            .max(ifft.get_inplace_scratch_len());
        let mut scratch = vec![Complex::default(); scratch_len];
        let mut work = vec![Complex::default(); fft_size];
        let count = lt.len().div_ceil(block_size);
        let mut left_parts = vec![Complex::default(); count * bins];
        let mut right_parts = vec![Complex::default(); count * bins];
        for (p, (lc, rc)) in lt.chunks(block_size).zip(rt.chunks(block_size)).enumerate() {
            work.fill(Complex::default());
            for (bin, (&l, &r)) in work.iter_mut().zip(lc.iter().zip(rc.iter())) {
                *bin = Complex::new(l, r);
            }
            fft.process_with_scratch(&mut work, &mut scratch);
            kernel.unpack_stereo(
                &work,
                &mut left_parts[p * bins..(p + 1) * bins],
                &mut right_parts[p * bins..(p + 1) * bins],
            );
        }
        let left = Self::from_partitions(
            block_size,
            left_parts.into(),
            count,
            Arc::clone(&fft),
            Arc::clone(&ifft),
            scratch_len,
            kernel,
        );
        let right = Self::from_partitions(
            block_size,
            right_parts.into(),
            count,
            fft,
            ifft,
            scratch_len,
            kernel,
        );
        (Some(left), Some(right))
    }

    fn new_stereo_stages(
        left_ir: &[f32],
        right_ir: &[f32],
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
            let (l, r) = Self::new_stereo_stage(left_ir, right_ir, block, end, planner, kernel);
            left[idx] = l;
            right[idx] = r;
        }
        (left, right)
    }

    /// A tail with the same response and no input. With `history` false it
    /// holds no input history or working buffers and must not run.
    fn share(&self, history: bool) -> Self {
        let (hist_len, work_len, scratch_len, buf_len) = if history {
            (
                self.partition_count * self.bins,
                self.fft_size,
                self.scratch_len,
                self.block_size,
            )
        } else {
            (0, 0, 0, 0)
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
            history: vec![Complex::default(); hist_len].into_boxed_slice(),
            head: 0,
            previous_block: vec![0.0; buf_len],
            stage: vec![0.0; buf_len],
            stage_fill: 0,
            work: vec![Complex::default(); work_len],
            accumulator: vec![Complex::default(); work_len],
            scratch: vec![Complex::default(); scratch_len],
            scratch_len: self.scratch_len,
            wet: vec![0.0; buf_len],
            wet_read: 0,
            phase: 0,
        }
    }

    fn reset(&mut self) {
        self.history.fill(Complex::default());
        self.previous_block.fill(0.0);
        self.stage.fill(0.0);
        self.wet.fill(0.0);
        self.stage_fill = self.phase;
        self.wet_read = self.phase;
        self.head = 0;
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
        accumulate_flat(
            self.kernel,
            &mut self.accumulator,
            &self.history,
            &self.partitions,
            self.head,
            self.partition_count,
            self.bins,
        );
    }

    fn run_hop(&mut self) {
        let block = self.block_size;
        let bins = self.bins;
        for (slot, &sample) in self.work.iter_mut().zip(self.previous_block.iter()) {
            *slot = Complex {
                re: sample,
                im: 0.0,
            };
        }
        for (slot, &sample) in self.work[block..].iter_mut().zip(self.stage.iter()) {
            *slot = Complex {
                re: sample,
                im: 0.0,
            };
        }
        self.previous_block.copy_from_slice(&self.stage);
        self.stage_fill = 0;

        self.fft
            .process_with_scratch(&mut self.work, &mut self.scratch);
        self.head = (self.head + 1) % self.partition_count;
        let off = self.head * bins;
        self.history[off..off + bins].copy_from_slice(&self.work[..bins]);

        self.accumulate();
        fill_conjugate_half(&mut self.accumulator);
        self.ifft
            .process_with_scratch(&mut self.accumulator, &mut self.scratch);
        let scale = 1.0 / self.fft_size as f32;
        for (slot, bin) in self.wet.iter_mut().zip(&self.accumulator[block..]) {
            *slot = bin.re * scale;
        }
    }
}

/// Run left and right tail hops together with one stereo-packed forward FFT
/// and one stereo-packed inverse FFT.
fn run_stereo_tail_hop(left: &mut TailConvolver, right: &mut TailConvolver) {
    let block = left.block_size;
    let bins = left.bins;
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
    let l_off = left.head * bins;
    let r_off = right.head * bins;
    left.kernel.unpack_stereo(
        &left.work,
        &mut left.history[l_off..l_off + bins],
        &mut right.history[r_off..r_off + bins],
    );

    left.accumulate();
    right.accumulate();
    left.kernel.pack_stereo(
        &left.accumulator[..bins],
        &right.accumulator[..bins],
        &mut left.work,
    );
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
    /// Flat contiguous IR block half-spectra (`partition_count * HEAD_BINS`),
    /// oldest lag first. Shared by the reverbs made from one [`ReverbResponse`].
    partitions: Arc<[Complex<f32>]>,
    partition_count: usize,
    /// Flat contiguous ring of recent input-block half-spectra; `head` is the newest.
    history: Box<[Complex<f32>]>,
    head: usize,
    previous_block: [f32; REVERB_BLOCK],
    /// Any input processed since the last reset (guards the reset cost).
    dirty: bool,
    work: Vec<Complex<f32>>,
    accumulator: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    scratch_len: usize,
    /// Input staging: a hop runs only on exactly REVERB_BLOCK gathered
    /// frames. Live hosts deliver callback buffers that are NOT multiples of
    /// 128 (pulse: 2062-frame blocks), so the caller's final sub-block is
    /// short; treating it as a full hop corrupted the overlap-save history
    /// and clicked at every callback boundary.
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
        (self.partitions.len()
            + self.history.len()
            + self.work.len()
            + self.accumulator.len()
            + self.scratch.len())
            * complex
            + self
                .tails
                .iter()
                .flatten()
                .map(TailConvolver::approx_bytes)
                .sum::<usize>()
    }

    #[cfg(test)]
    fn new(ir: &[f32], planner: &mut FftPlanSource, kernel: ConvolutionKernel) -> Self {
        Self::build_partitioned(ir, planner, None, kernel)
    }

    fn split_direct(ir: &[f32], streaming: bool) -> (Option<Box<DirectHead>>, &[f32]) {
        if streaming {
            let mut taps = [0.0f32; REVERB_BLOCK];
            for (slot, sample) in taps.iter_mut().zip(ir) {
                *slot = *sample;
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
        partitions: Arc<[Complex<f32>]>,
        partition_count: usize,
        fft: Arc<dyn Fft<f32>>,
        ifft: Arc<dyn Fft<f32>>,
        scratch_len: usize,
        tails: [Option<TailConvolver>; TAIL_STAGE_COUNT],
        ir_frames: usize,
        direct: Option<Box<DirectHead>>,
        kernel: ConvolutionKernel,
    ) -> Self {
        let history = vec![Complex::default(); partition_count * HEAD_BINS].into_boxed_slice();
        let max_tail_block = tails
            .iter()
            .flatten()
            .map(|t| t.block_size)
            .max()
            .unwrap_or(0);
        Self {
            kernel,
            fft,
            ifft,
            partitions,
            partition_count,
            history,
            head: 0,
            previous_block: [0.0; REVERB_BLOCK],
            dirty: false,
            work: vec![Complex::default(); FFT_SIZE],
            accumulator: vec![Complex::default(); FFT_SIZE],
            scratch: vec![Complex::default(); scratch_len],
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
        let mut partitions = vec![Complex::default(); count * HEAD_BINS];
        for (p, chunk) in head.chunks(REVERB_BLOCK).enumerate() {
            work.fill(Complex::default());
            for (bin, &sample) in work.iter_mut().zip(chunk) {
                bin.re = sample;
            }
            fft.process_with_scratch(&mut work, &mut scratch);
            partitions[p * HEAD_BINS..(p + 1) * HEAD_BINS].copy_from_slice(&work[..HEAD_BINS]);
        }
        let tails = TailConvolver::new_stages(ir, planner, kernel);
        Self::from_parts(
            partitions.into(),
            count,
            fft,
            ifft,
            scratch_len,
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
        planner: &mut FftPlanSource,
        streaming: bool,
        kernel: ConvolutionKernel,
    ) -> (Self, Self) {
        let (left_direct, left_ir) = Self::split_direct(left_ir, streaming);
        let (right_direct, right_ir) = Self::split_direct(right_ir, streaming);
        if left_ir.len() != right_ir.len() {
            return (
                Self::build_partitioned(left_ir, planner, left_direct, kernel),
                Self::build_partitioned(right_ir, planner, right_direct, kernel),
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
        let mut left_parts = vec![Complex::default(); count * HEAD_BINS];
        let mut right_parts = vec![Complex::default(); count * HEAD_BINS];
        for (p, (lc, rc)) in left_ir[..head_len]
            .chunks(REVERB_BLOCK)
            .zip(right_ir[..head_len].chunks(REVERB_BLOCK))
            .enumerate()
        {
            work.fill(Complex::default());
            for (bin, (&l, &r)) in work.iter_mut().zip(lc.iter().zip(rc.iter())) {
                *bin = Complex::new(l, r);
            }
            fft.process_with_scratch(&mut work, &mut scratch);
            kernel.unpack_stereo(
                &work,
                &mut left_parts[p * HEAD_BINS..(p + 1) * HEAD_BINS],
                &mut right_parts[p * HEAD_BINS..(p + 1) * HEAD_BINS],
            );
        }
        let (left_tails, right_tails) =
            TailConvolver::new_stereo_stages(left_ir, right_ir, planner, kernel);
        let left = Self::from_parts(
            left_parts.into(),
            count,
            Arc::clone(&fft),
            Arc::clone(&ifft),
            scratch_len,
            left_tails,
            left_ir.len(),
            left_direct,
            kernel,
        );
        let right = Self::from_parts(
            right_parts.into(),
            count,
            fft,
            ifft,
            scratch_len,
            right_tails,
            right_ir.len(),
            right_direct,
            kernel,
        );
        (left, right)
    }

    /// A convolver with the same response and no input. With `history`
    /// false it holds no input history or working buffers and must not run.
    fn share(&self, history: bool) -> Self {
        let (hist_len, work_len, scratch_len) = if history {
            (self.partition_count * HEAD_BINS, FFT_SIZE, self.scratch_len)
        } else {
            (0, 0, 0)
        };
        Self {
            kernel: self.kernel,
            fft: Arc::clone(&self.fft),
            ifft: Arc::clone(&self.ifft),
            partitions: Arc::clone(&self.partitions),
            partition_count: self.partition_count,
            history: vec![Complex::default(); hist_len].into_boxed_slice(),
            head: 0,
            previous_block: [0.0; REVERB_BLOCK],
            dirty: false,
            work: vec![Complex::default(); work_len],
            accumulator: vec![Complex::default(); work_len],
            scratch: vec![Complex::default(); scratch_len],
            scratch_len: self.scratch_len,
            stage: [0.0; REVERB_BLOCK],
            stage_fill: 0,
            wet: [0.0; WET_CAP],
            wet_head: 0,
            wet_len: 0,
            tails: std::array::from_fn(|i| self.tails[i].as_ref().map(|t| t.share(history))),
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
        let complex = std::mem::size_of::<Complex<f32>>();
        let tail: usize = self
            .tails
            .iter()
            .flatten()
            .map(|t| t.partitions.len())
            .sum();
        (self.partitions.len() + tail) * complex
    }

    fn reset(&mut self) {
        if !self.dirty {
            return;
        }
        self.history.fill(Complex::default());
        self.previous_block.fill(0.0);
        if let Some(head) = self.direct.as_mut() {
            head.history.fill(0.0);
            head.pos = 0;
        }
        self.stage_fill = 0;
        self.wet_head = 0;
        self.wet_len = 0;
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
        accumulate_flat(
            self.kernel,
            &mut self.accumulator,
            &self.history,
            &self.partitions,
            self.head,
            self.partition_count,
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
            // The head is time-domain and lands on THIS sample; the
            // partitioned remainder is the response from REVERB_BLOCK on, so
            // its one hop of delay is exactly the offset it represents.
            *slot += wet
                + self
                    .direct
                    .as_mut()
                    .map_or(0.0, |head| head.process(sample));
        }
    }

    /// One overlap-save hop over the gathered stage; wet lands in the FIFO.
    fn run_hop(&mut self) {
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
        for (slot, &sample) in self.work.iter_mut().zip(self.previous_block.iter()) {
            *slot = Complex {
                re: sample,
                im: 0.0,
            };
        }
        for (slot, &sample) in self.work[REVERB_BLOCK..].iter_mut().zip(self.stage.iter()) {
            *slot = Complex {
                re: sample,
                im: 0.0,
            };
        }
        let staged = self.stage;
        self.previous_block.copy_from_slice(&self.stage);
        self.stage_fill = 0;

        self.fft
            .process_with_scratch(&mut self.work, &mut self.scratch);
        self.head = (self.head + 1) % self.partition_count;
        let off = self.head * HEAD_BINS;
        self.history[off..off + HEAD_BINS].copy_from_slice(&self.work[..HEAD_BINS]);

        self.accumulate();
        fill_conjugate_half(&mut self.accumulator);
        self.ifft
            .process_with_scratch(&mut self.accumulator, &mut self.scratch);
        // rustfft's inverse is unnormalized; the valid overlap-save half is
        // the SECOND 128 samples.
        let scale = 1.0 / FFT_SIZE as f32;
        for (bin, &sample) in self.accumulator[REVERB_BLOCK..].iter().zip(staged.iter()) {
            let mut sum = bin.re * scale;
            for tail in self.tails.iter_mut().flatten() {
                sum += tail.step(sample);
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
    let l_off = left.head * HEAD_BINS;
    let r_off = right.head * HEAD_BINS;
    left.kernel.unpack_stereo(
        &left.work,
        &mut left.history[l_off..l_off + HEAD_BINS],
        &mut right.history[r_off..r_off + HEAD_BINS],
    );

    left.accumulate();
    right.accumulate();
    left.kernel.pack_stereo(
        &left.accumulator[..HEAD_BINS],
        &right.accumulator[..HEAD_BINS],
        &mut left.work,
    );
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
            right_tail.run_hop();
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
        OrbitReverb {
            params: self.0.params,
            dispatch: self.0.dispatch,
            left: self.0.left.share(true),
            right: self.0.right.share(true),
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
    /// Build from a CUSTOM impulse response (the `irspeed`/`irbegin` walk +
    /// the ConvolverNode normalization). NOT real-time safe.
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
        let (mut left_ir, mut right_ir, logical_frames) =
            custom_ir(sample_rate, params, source, max_frames);
        // Include the omitted zero tail in the RMS divisor to preserve the
        // wet level of the full-length IR.
        Self::normalize_and_plan_mode(
            sample_rate,
            params,
            &mut left_ir,
            &mut right_ir,
            logical_frames * 2,
            false,
            dispatch,
        )
    }

    fn normalize_and_plan(
        sample_rate: u32,
        params: ReverbParams,
        left_ir: &mut [f32],
        right_ir: &mut [f32],
        dispatch: DspDispatch,
    ) -> Self {
        let power_frames = left_ir.len() + right_ir.len();
        Self::normalize_and_plan_mode(
            sample_rate,
            params,
            left_ir,
            right_ir,
            power_frames,
            false,
            dispatch,
        )
    }

    /// `power_frames` is the sample count the RMS power is averaged over:
    /// both IRs' lengths, unless the caller dropped trailing zeros it still
    /// wants counted (a custom IR bounded by the tail ceiling).
    fn normalize_and_plan_mode(
        sample_rate: u32,
        params: ReverbParams,
        left_ir: &mut [f32],
        right_ir: &mut [f32],
        power_frames: usize,
        streaming: bool,
        dispatch: DspDispatch,
    ) -> Self {
        let scale = normalization_scale(sample_rate, left_ir, right_ir, power_frames);
        for sample in left_ir.iter_mut().chain(right_ir.iter_mut()) {
            *sample = (f64::from(*sample) * scale) as f32;
        }
        let mut planner = FftPlanSource::new();
        let kernel = dispatch.convolution();
        let (left, right) =
            MonoConvolver::build_stereo_pair(left_ir, right_ir, &mut planner, streaming, kernel);
        Self {
            params,
            dispatch,
            left,
            right,
        }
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
        let (mut left_ir, mut right_ir) = generate_stereo_channels(sample_rate, params, &mut noise);
        let power_frames = left_ir.len() + right_ir.len();
        Self::normalize_and_plan_mode(
            sample_rate,
            params,
            &mut left_ir,
            &mut right_ir,
            power_frames,
            true,
            dispatch,
        )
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
        let (mut left_ir, mut right_ir) = generate_stereo_channels(sample_rate, params, &mut noise);
        Self::normalize_and_plan(sample_rate, params, &mut left_ir, &mut right_ir, dispatch)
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
            left: self.left.share(false),
            right: self.right.share(false),
        })
    }

    /// Whether the reverb can still give a sample other than zero while its
    /// input is zero from now on: its tail still sounds.
    pub(crate) fn rings(&self) -> bool {
        self.left.rings() || self.right.rings()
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
            self.right.run_hop();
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
                        self.right.run_hop();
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
        self.right.process_block(input_right, out_right);
    }
}

/// ConvolverNode normalization: RMS level across both channels, with
/// `power_frames` counting samples from both channels. Apply a 0.000125 RMS
/// floor and a -58 dB calibration at the 44100 Hz reference rate.
fn normalization_scale(
    sample_rate: u32,
    left_ir: &[f32],
    right_ir: &[f32],
    power_frames: usize,
) -> f64 {
    let sum: f64 = left_ir
        .iter()
        .chain(right_ir.iter())
        .map(|sample| f64::from(*sample) * f64::from(*sample))
        .sum();
    let power = (sum / power_frames.max(1) as f64).sqrt().max(0.000125);
    (1.0 / power) * 10f64.powf(-58.0 / 20.0) * (44_100.0 / f64::from(sample_rate))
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
        let offset = (f64::from(ir.begin).clamp(0.0, 1.0) * len).floor();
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
}
