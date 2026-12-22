//! `stretch` - a phase vocoder that shifts pitch without changing duration.
//!
//! Classic overlap-add framing: a 2048-sample analysis block advanced 128 at
//! a time, a Hann window applied on the way in and again on the way out,
//! spectral peaks found and translated by the pitch factor while their
//! surrounding bins ride along, and the overlapping results summed and
//! divided by the overlap count.
//!
//! Input and output live in ring buffers the size of the analysis block.
//! Every analysis adds one windowed result into every output slot, so a slot
//! is read and cleared exactly once per overlap cycle, between the last of
//! the sixteen sums that fill it and the first of the next cycle. Sliding
//! the buffers a sample at a time would cost two 8 KiB moves per sample per
//! channel, which a full pattern of stretched voices cannot afford.
//!
//! The window carries a deliberate 1.62 amplitude factor, applied twice -
//! that scaling is part of the effect's sound. Do not normalize it away.

use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftDirection};
use std::sync::Arc;

/// Analysis window and FFT length.
const BLOCK: usize = 2048;

/// Hop size - one 128-frame render quantum, the only hop this framing
/// supports.
const HOP: usize = 128;

/// `BLOCK / HOP`: how many analysis windows cover any one output sample, and
/// therefore what the summed result is divided by.
const OVERLAPS: usize = BLOCK / HOP;

/// Ring index mask for BLOCK-sized rings, which are powers of two.
const MASK: usize = BLOCK - 1;

/// The rings wrap on a power of two, and a window fills a ring exactly, so
/// every analysis lands on every slot once and each hop starts a new cycle.
const _: () = assert!(BLOCK.is_power_of_two() && BLOCK.is_multiple_of(HOP));

/// Frames by which this vocoder's output trails that of one run a render
/// quantum at a time. That one analyses a window when the quantum completing
/// it arrives and emits the window's first frame at once, `BLOCK - HOP`
/// frames after that frame came in; this one takes a frame at a time and
/// emits it once the window's last frame is in, `BLOCK - 1` frames after.
pub const QUANTUM_LAG_FRAMES: u32 = HOP as u32 - 1;

/// Shared temporary analysis buffers for [`Stretch`].
///
/// One vocoder per channel holds its own 2048-sample input and output rings,
/// while the FFT work buffers are only live during a single `analyse` hop on
/// the audio thread. Sharing one scratch across the backend avoids keeping 128
/// idle copies of those 56 KiB buffers in the stretch pool.
#[derive(Default)]
pub struct StretchScratch {
    spectrum: Vec<Complex32>,
    shifted: Vec<Complex32>,
    /// Working space rustfft needs for an in-place transform.
    ///
    /// Without it, `Fft::process` allocates this buffer on every call: once
    /// per hop, per voice, inside the audio callback.
    fft_scratch: Vec<Complex32>,
    magnitudes: Vec<f32>,
    peaks: Vec<usize>,
}

impl StretchScratch {
    /// Preallocate all analysis buffers sized for `stretch`'s FFT plans.
    pub fn for_stretch(stretch: &Stretch) -> Self {
        let scratch_len = stretch.scratch_len();
        Self {
            spectrum: vec![Complex32::default(); BLOCK],
            shifted: vec![Complex32::default(); BLOCK],
            fft_scratch: vec![Complex32::default(); scratch_len],
            magnitudes: vec![0.0; BLOCK / 2 + 1],
            peaks: Vec::with_capacity(BLOCK / 2 + 1),
        }
    }

    /// Heap capacity owned by this scratch.
    pub fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        self.magnitudes.capacity() * size_of::<f32>()
            + (self.spectrum.capacity() + self.shifted.capacity() + self.fft_scratch.capacity())
                * size_of::<Complex32>()
            + self.peaks.capacity() * size_of::<usize>()
    }
}

/// One channel of phase-vocoded audio.
///
/// Clone gives a FRESH vocoder rather than a copy of one mid-flight: the FFT
/// plans and Hann window are shared, and the ring buffers start empty. A voice
/// is cloned before it sounds, so there is no state worth carrying, and
/// copying a half-filled analysis window into a second voice would leak one
/// into the other.
pub struct Stretch {
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
    window: Arc<[f32]>,
    /// The last BLOCK input samples as a ring. `in_write` names the oldest
    /// sample, the one the next call overwrites.
    input: Vec<f32>,
    in_write: usize,
    /// Output waiting to be emitted, summed across overlapping windows, as a
    /// ring. `out_read` names the slot the next call returns and clears; an
    /// analysis adds its window starting at that same slot.
    output: Vec<f32>,
    out_read: usize,
    /// Samples taken in since the last analysis.
    filled: usize,
    /// Advances one hop per analysis; the phase correction is relative to it,
    /// so a shifted partial stays coherent across windows.
    time_cursor: f32,
}

/// Where a fresh vocoder's output read cursor starts. Call `t` reads slot
/// `(t - HOP + 1) mod BLOCK`, which at call zero is `BLOCK + 1 - HOP`: the
/// first analysis fires at call `HOP - 1` and writes its window from the
/// slot being read at that call.
fn initial_out_read() -> usize {
    (BLOCK + 1 - HOP) & MASK
}

impl Clone for Stretch {
    fn clone(&self) -> Self {
        Self {
            forward: Arc::clone(&self.forward),
            inverse: Arc::clone(&self.inverse),
            window: Arc::clone(&self.window),
            input: vec![0.0; BLOCK],
            in_write: 0,
            output: vec![0.0; BLOCK],
            out_read: initial_out_read(),
            filled: 0,
            time_cursor: 0.0,
        }
    }
}

impl std::fmt::Debug for Stretch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stretch")
            .field("time_cursor", &self.time_cursor)
            .finish_non_exhaustive()
    }
}

impl Stretch {
    pub(crate) fn new() -> Self {
        let forward = crate::fft::plan(BLOCK, FftDirection::Forward);
        let inverse = crate::fft::plan(BLOCK, FftDirection::Inverse);
        let window: Arc<[f32]> = (0..BLOCK)
            .map(|i| {
                let phase = std::f32::consts::TAU * i as f32 / BLOCK as f32;
                0.5 * (1.0 - phase.cos())
            })
            .collect();
        Self {
            forward,
            inverse,
            window,
            input: vec![0.0; BLOCK],
            in_write: 0,
            output: vec![0.0; BLOCK],
            out_read: initial_out_read(),
            filled: 0,
            time_cursor: 0.0,
        }
    }

    /// Working elements required by the forward and inverse FFT plans.
    pub fn scratch_len(&self) -> usize {
        self.forward
            .get_inplace_scratch_len()
            .max(self.inverse.get_inplace_scratch_len())
    }

    /// Shared Hann window bytes, counted once for the whole pool.
    pub fn shared_window_bytes(&self) -> usize {
        std::mem::size_of_val(&*self.window)
    }

    /// The buffers this vocoder owns, by capacity. The FFT plans and Hann
    /// window are shared by the whole pool and not counted here.
    pub fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        (self.input.capacity() + self.output.capacity()) * size_of::<f32>()
    }

    /// Clear analysis history so a pooled vocoder can be leased to another
    /// voice. FFT plans and the Hann window stay put; only the running state
    /// is wiped. Called when a voice retires, never while it is sounding.
    pub fn reset(&mut self) {
        self.input.fill(0.0);
        self.in_write = 0;
        self.output.fill(0.0);
        self.out_read = initial_out_read();
        self.filled = 0;
        self.time_cursor = 0.0;
    }

    /// Take one sample and return one using preallocated shared scratch.
    /// Zero allocations on the audio callback path.
    pub fn process_with_scratch(
        &mut self,
        sample: f32,
        pitch_factor: f32,
        scratch: &mut StretchScratch,
    ) -> f32 {
        self.input[self.in_write] = sample;
        self.in_write = (self.in_write + 1) & MASK;

        // Analyse and THEN emit: the block going out must already carry the
        // window just transformed. Emitting first would put the output a
        // whole hop late.
        self.filled += 1;
        if self.filled >= HOP {
            self.filled = 0;
            self.analyse(pitch_factor, scratch);
        }

        let slot = self.out_read;
        self.out_read = (self.out_read + 1) & MASK;
        std::mem::replace(&mut self.output[slot], 0.0)
    }

    /// Take one sample and return one. Standalone callers that do not hold a
    /// [`StretchScratch`] allocate a scratch on hop boundaries; realtime paths
    /// should call [`Self::process_with_scratch`].
    pub fn process(&mut self, sample: f32, pitch_factor: f32) -> f32 {
        self.input[self.in_write] = sample;
        self.in_write = (self.in_write + 1) & MASK;

        self.filled += 1;
        if self.filled >= HOP {
            self.filled = 0;
            let mut scratch = StretchScratch::for_stretch(self);
            self.analyse(pitch_factor, &mut scratch);
        }

        let slot = self.out_read;
        self.out_read = (self.out_read + 1) & MASK;
        std::mem::replace(&mut self.output[slot], 0.0)
    }

    fn analyse(&mut self, pitch_factor: f32, scratch: &mut StretchScratch) {
        // Negative factors are quartered before the +1, so `stretch(-1)` is a
        // slow downward shift rather than an inversion.
        let factor = if pitch_factor < 0.0 {
            pitch_factor * 0.25
        } else {
            pitch_factor
        };
        let factor = (factor + 1.0).max(0.0);

        // The analysis window is the whole input ring, oldest sample first:
        // the two contiguous halves of the ring, in order. Same values and
        // order as indexing around the ring, but as slices the compiler can
        // vectorize the windowing.
        let start = self.in_write;
        let oldest_first = self.input[start..].iter().chain(self.input[..start].iter());
        for (bin, (sample, window)) in oldest_first.zip(self.window.iter()).enumerate() {
            scratch.spectrum[bin] = Complex32::new(sample * window * 1.62, 0.0);
        }
        self.forward
            .process_with_scratch(&mut scratch.spectrum, &mut scratch.fft_scratch);

        for (magnitude, bin) in scratch.magnitudes.iter_mut().zip(&scratch.spectrum) {
            // Peak finding only compares magnitudes, so the square root is
            // wasted work.
            *magnitude = bin.re * bin.re + bin.im * bin.im;
        }
        Self::find_peaks(scratch);
        self.shift_peaks(factor, scratch);

        // A real signal's spectrum is conjugate-symmetric; the shifted half
        // has to be mirrored before the inverse transform.
        for bin in 1..BLOCK / 2 {
            scratch.shifted[BLOCK - bin] = scratch.shifted[bin].conj();
        }
        self.inverse
            .process_with_scratch(&mut scratch.shifted, &mut scratch.fft_scratch);

        // An analysis window spans the whole output ring, so its first
        // sample lands on the slot about to be read and its last on the slot
        // the next BLOCK - 1 reads return. The two contiguous halves carry
        // the window in order, as vectorizable slices.
        let scale = 1.0 / BLOCK as f32;
        let base = self.out_read;
        let (wrapped, from_base) = self.output.split_at_mut(base);
        let slots = from_base.iter_mut().chain(wrapped.iter_mut());
        for ((out, bin), window) in slots.zip(&scratch.shifted).zip(self.window.iter()) {
            *out += bin.re * scale * window * 1.62 / OVERLAPS as f32;
        }
        self.time_cursor += HOP as f32;
    }

    /// A bin is a peak when it stands above its two neighbours on each side.
    /// Stepping two past a hit keeps the pair around a peak from both counting.
    fn find_peaks(scratch: &mut StretchScratch) {
        scratch.peaks.clear();
        let mut i = 2;
        let end = scratch.magnitudes.len() - 2;
        while i < end {
            let magnitude = scratch.magnitudes[i];
            if scratch.magnitudes[i - 1] >= magnitude || scratch.magnitudes[i - 2] >= magnitude {
                i += 1;
                continue;
            }
            if scratch.magnitudes[i + 1] >= magnitude || scratch.magnitudes[i + 2] >= magnitude {
                i += 1;
                continue;
            }
            scratch.peaks.push(i);
            i += 2;
        }
    }

    /// Move each peak to `peak * factor`, carrying the bins around it - its
    /// region of influence, bounded halfway to each neighbouring peak - and
    /// rotating them by the phase the move implies at the current time.
    fn shift_peaks(&self, factor: f32, scratch: &mut StretchScratch) {
        scratch.shifted.fill(Complex32::default());
        let half = scratch.magnitudes.len();
        for index in 0..scratch.peaks.len() {
            let peak = scratch.peaks[index];
            let shifted_peak = (peak as f32 * factor + 0.5).floor() as usize;
            if shifted_peak > half {
                break;
            }
            let start = if index > 0 {
                let previous = scratch.peaks[index - 1];
                peak - (((peak - previous) as f32 / 2.0) + 0.5).floor() as usize
            } else {
                0
            };
            // `floor(x + 1)`, not `ceil(x)`: at an even gap the bin halfway
            // rides with both neighbouring peaks.
            let end = if index + 1 < scratch.peaks.len() {
                let next = scratch.peaks[index + 1];
                peak + (((next - peak) as f32 / 2.0) + 1.0).floor() as usize
            } else {
                BLOCK
            };

            let omega_delta =
                std::f32::consts::TAU / BLOCK as f32 * (shifted_peak as f32 - peak as f32);
            let rotation = Complex32::new(
                (omega_delta * self.time_cursor).cos(),
                (omega_delta * self.time_cursor).sin(),
            );

            for offset in (start as isize - peak as isize)..(end as isize - peak as isize) {
                let bin = peak as isize + offset;
                let bin_shifted = shifted_peak as isize + offset;
                if bin < 0 || bin_shifted < 0 {
                    continue;
                }
                let (bin, bin_shifted) = (bin as usize, bin_shifted as usize);
                if bin_shifted >= half || bin >= scratch.spectrum.len() {
                    break;
                }
                scratch.shifted[bin_shifted] += scratch.spectrum[bin] * rotation;
            }
        }
    }
}

#[cfg(test)]
mod pitch_property {
    use super::*;

    /// The dominant frequency of a rendered tone, by finding the largest DFT
    /// bin over the band a shifted 440 Hz partial can land in. A plain
    /// Goertzel-free scan is enough: one strong partial, no need for an FFT.
    fn dominant_hz(signal: &[f32], sample_rate: f32) -> f32 {
        let n = signal.len();
        let mut best_power = 0.0f32;
        let mut best_hz = 0.0f32;
        let mut hz = 100.0;
        while hz <= 3000.0 {
            let w = std::f32::consts::TAU * hz / sample_rate;
            let (mut re, mut im) = (0.0f32, 0.0f32);
            for (i, &s) in signal.iter().enumerate() {
                re += s * (w * i as f32).cos();
                im += s * (w * i as f32).sin();
            }
            let power = (re * re + im * im) / (n * n) as f32;
            if power > best_power {
                best_power = power;
                best_hz = hz;
            }
            hz += 1.0;
        }
        best_hz
    }

    /// `stretch` shifts pitch by `factor + 1` and keeps the duration. The
    /// vocoder moves spectral peaks by whole 23.4 Hz bins, so a fractional
    /// factor can be half a bin off: about 30 cents near 660 Hz.
    #[test]
    fn a_tone_comes_out_shifted_by_the_factor() {
        let sample_rate = 48_000.0;
        let input_hz = 440.0;
        for (factor, expected_hz, cents_tol) in
            [(0.0, 440.0, 20.0), (1.0, 880.0, 20.0), (0.5, 660.0, 40.0)]
        {
            let mut stretch = Stretch::new();
            let frames = BLOCK * 8;
            let tone: Vec<f32> = (0..frames)
                .map(|n| (std::f32::consts::TAU * input_hz * n as f32 / sample_rate).sin())
                .collect();
            let out: Vec<f32> = tone.iter().map(|s| stretch.process(*s, factor)).collect();

            // Same number of samples out as in: duration is preserved.
            assert_eq!(out.len(), tone.len());

            // Measure past the priming window, where the output is steady.
            let tail = &out[BLOCK * 3..];
            let peak = tail.iter().fold(0.0f32, |a, s| a.max(s.abs()));
            assert!(peak > 0.05, "factor {factor}: near-silent, peak {peak}");

            let measured = dominant_hz(tail, sample_rate);
            let cents = 1200.0 * (measured / expected_hz).log2();
            assert!(
                cents.abs() < cents_tol,
                "factor {factor}: expected {expected_hz} Hz, got {measured} Hz ({cents:+.1} cents)"
            );
        }
    }

    /// A negative factor shifts DOWN. `stretch(-1)` quarters the factor before
    /// the +1, so the ratio is 0.75: a 440 Hz tone comes out near 330 Hz. This
    /// pins the direction and the negative-factor scaling together.
    #[test]
    fn a_negative_factor_shifts_the_tone_down() {
        let sample_rate = 48_000.0;
        let mut stretch = Stretch::new();
        let tone: Vec<f32> = (0..BLOCK * 8)
            .map(|n| (std::f32::consts::TAU * 440.0 * n as f32 / sample_rate).sin())
            .collect();
        let out: Vec<f32> = tone.iter().map(|s| stretch.process(*s, -1.0)).collect();
        let measured = dominant_hz(&out[BLOCK * 3..], sample_rate);
        let cents = 1200.0 * (measured / 330.0).log2();
        assert!(
            cents.abs() < 40.0,
            "stretch(-1): expected ~330 Hz, got {measured} Hz ({cents:+.1} cents)"
        );
    }
}
