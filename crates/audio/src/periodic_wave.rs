//! Band-limited oscillator tables following Firefox's WebAudio
//! `PeriodicWave` construction and range selection.

use std::sync::{Arc, OnceLock};

use crate::Waveform;

const OCTAVE_BANDS: f32 = 3.0;
const CENTS_PER_RANGE: f32 = 1200.0 / OCTAVE_BANDS;

/// Firefox builds every builtin waveform on a 4096-sample table, at any
/// sample rate.
const BUILTIN_TABLE_SIZE: usize = 4096;

/// A custom wave doubles its table when its coefficients, DC included,
/// outgrow the builtin size.
const MAX_TABLE_SIZE: usize = 8192;

/// The pitch ranges of the largest table.
const MAX_RANGES: usize = 38;

#[derive(Clone, Copy, Default)]
struct Complex {
    re: f64,
    im: f64,
}

impl Complex {
    fn add(self, other: Self) -> Self {
        Self {
            re: self.re + other.re,
            im: self.im + other.im,
        }
    }

    fn sub(self, other: Self) -> Self {
        Self {
            re: self.re - other.re,
            im: self.im - other.im,
        }
    }

    fn mul(self, other: Self) -> Self {
        Self {
            re: self.re * other.re - self.im * other.im,
            im: self.re * other.im + self.im * other.re,
        }
    }
}

fn builtin_twiddles() -> &'static [Complex] {
    static TWIDDLES: OnceLock<Box<[Complex]>> = OnceLock::new();
    TWIDDLES.get_or_init(|| inverse_fft_twiddles(BUILTIN_TABLE_SIZE).into_boxed_slice())
}

struct SineTable {
    /// `table_size + 1` samples with `samples[table_size] == samples[0]` so
    /// linear interpolation reads `[idx]` and `[idx + 1]` without wrapping.
    samples: Box<[f32]>,
    table_size: usize,
}

impl SineTable {
    fn new(table_size: usize) -> Self {
        let mut samples = vec![0.0f32; table_size + 1].into_boxed_slice();
        let step = std::f64::consts::TAU / table_size as f64;
        for (index, slot) in samples.iter_mut().take(table_size).enumerate() {
            *slot = (step * index as f64).sin() as f32;
        }
        samples[table_size] = samples[0];
        Self {
            samples,
            table_size,
        }
    }

    #[inline]
    fn padded(&self) -> &[f32] {
        &self.samples
    }

    #[cfg(test)]
    #[inline]
    fn range(&self, _range: usize) -> &[f32] {
        &self.samples[..self.table_size]
    }

    fn bytes(&self) -> usize {
        self.table_size * std::mem::size_of::<f32>()
    }
}

struct ShapeTables {
    waveform: Waveform,
    table_size: usize,
    range_tables: [u8; MAX_RANGES],
    distinct_partials: Box<[usize]>,
    normalization: OnceLock<f32>,
    /// Each slot holds `table_size + 1` samples (with a wrap-around guard at
    /// `table_size`), built on demand in offline renders or eagerly via
    /// [`Self::warm_all`] for live playback.
    slots: Box<[OnceLock<Box<[f32]>>]>,
}

impl ShapeTables {
    fn new_lazy(waveform: Waveform, table_size: usize, range_count: usize) -> Self {
        let max_harmonic = table_size / 2 - 1;
        let odd_only = matches!(waveform, Waveform::Square | Waveform::Triangle);
        let mut counts = [0usize; MAX_RANGES];
        for (range, count) in counts.iter_mut().take(range_count).enumerate() {
            let raw = number_of_partials(table_size, range).min(max_harmonic);
            *count = if odd_only && raw > 0 {
                (raw - 1) | 1
            } else {
                raw
            };
        }
        let mut distinct = counts[..range_count].to_vec();
        distinct.dedup();
        let mut range_tables = [0u8; MAX_RANGES];
        for (table, count) in range_tables.iter_mut().zip(&counts[..range_count]) {
            *table = distinct
                .iter()
                .position(|candidate| candidate == count)
                .expect("every count is among the distinct counts") as u8;
        }
        let slots = (0..distinct.len())
            .map(|_| OnceLock::new())
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            waveform,
            table_size,
            range_tables,
            distinct_partials: distinct.into_boxed_slice(),
            normalization: OnceLock::new(),
            slots,
        }
    }

    fn synthesize_slot(&self, slot: usize, twiddles: &[Complex]) -> Box<[f32]> {
        let partials = self.distinct_partials[slot];
        let table_size = self.table_size;
        if partials == 0 {
            return vec![0.0f32; table_size + 1].into_boxed_slice();
        }
        let half_scale = table_size as f64 * 0.5;
        let mut spectrum = vec![Complex::default(); table_size];
        for harmonic in 1..=partials {
            let coeff = coefficient(self.waveform, harmonic);
            if coeff != 0.0 {
                let magnitude = coeff * half_scale;
                spectrum[harmonic].im = -magnitude;
                spectrum[table_size - harmonic].im = magnitude;
            }
        }
        inverse_fft_with_twiddles(&mut spectrum, twiddles);
        let normalization = if slot == 0 {
            let peak = spectrum
                .iter()
                .map(|sample| (sample.re as f32).abs())
                .fold(0.0f32, f32::max);
            let norm = if peak > 0.0 { peak.recip() } else { 1.0 };
            let _ = self.normalization.set(norm);
            norm
        } else {
            self.ensure_normalization(twiddles)
        };
        let mut out = vec![0.0f32; table_size + 1].into_boxed_slice();
        for (dst, sample) in out.iter_mut().take(table_size).zip(spectrum.iter()) {
            *dst = (sample.re as f32) * normalization;
        }
        out[table_size] = out[0];
        out
    }

    fn ensure_normalization(&self, twiddles: &[Complex]) -> f32 {
        if let Some(&norm) = self.normalization.get() {
            return norm;
        }
        let _ = self.slots[0].get_or_init(|| self.synthesize_slot(0, twiddles));
        *self.normalization.get().unwrap_or(&1.0)
    }

    fn warm_all(&self) {
        if self.slots.iter().all(|slot| slot.get().is_some()) {
            return;
        }
        let twiddles = builtin_twiddles();
        for slot in 0..self.slots.len() {
            if self.slots[slot].get().is_none() {
                let _ = self.slots[slot].get_or_init(|| self.synthesize_slot(slot, twiddles));
            }
        }
    }

    #[inline]
    fn range_padded(&self, range: usize) -> &[f32] {
        let slot = usize::from(self.range_tables[range]);
        if let Some(existing) = self.slots[slot].get() {
            return existing;
        }
        self.slots[slot].get_or_init(|| self.synthesize_slot(slot, builtin_twiddles()))
    }

    #[inline]
    fn range(&self, range: usize) -> &[f32] {
        &self.range_padded(range)[..self.table_size]
    }

    fn bytes(&self) -> usize {
        self.slots
            .iter()
            .filter_map(|slot| slot.get())
            .map(|buf| buf.len() * std::mem::size_of::<f32>())
            .sum()
    }
}

/// Builtin waveform tables shared across every sample rate.
struct BuiltinShapes {
    sine: SineTable,
    square: ShapeTables,
    sawtooth: ShapeTables,
    triangle: ShapeTables,
}

impl BuiltinShapes {
    fn new_lazy() -> Self {
        let table_size = BUILTIN_TABLE_SIZE;
        let range_count = range_count(table_size);
        Self {
            sine: SineTable::new(table_size),
            square: ShapeTables::new_lazy(Waveform::Square, table_size, range_count),
            sawtooth: ShapeTables::new_lazy(Waveform::Sawtooth, table_size, range_count),
            triangle: ShapeTables::new_lazy(Waveform::Triangle, table_size, range_count),
        }
    }

    fn warm_all(&self) {
        self.square.warm_all();
        self.sawtooth.warm_all();
        self.triangle.warm_all();
    }

    fn bytes(&self) -> usize {
        self.sine.bytes() + self.square.bytes() + self.sawtooth.bytes() + self.triangle.bytes()
    }
}

fn shared_shapes() -> &'static Arc<BuiltinShapes> {
    static SHAPES: OnceLock<Arc<BuiltinShapes>> = OnceLock::new();
    SHAPES.get_or_init(|| Arc::new(BuiltinShapes::new_lazy()))
}

pub(crate) struct PeriodicWaveTables {
    sample_rate: f32,
    table_size: usize,
    range_count: usize,
    shapes: Arc<BuiltinShapes>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TableSelection {
    higher_range: usize,
    lower_range: usize,
    range_fraction: f32,
}

/// The rate whose tables every backend shares, built once for the process.
pub(crate) const SHARED_TABLES_RATE: u32 = 48_000;

/// Prepare oscillator tables for `sample_rate`, warming every waveform range
/// up front so live callbacks never synthesize a table on the audio thread.
pub(crate) fn prepared_tables(sample_rate: u32) -> Arc<PeriodicWaveTables> {
    let tables = prepared_tables_lazy(sample_rate);
    tables.warm_all();
    tables
}

/// Prepare oscillator tables for `sample_rate` with on-demand pitch-range
/// synthesis for offline renders.
pub(crate) fn prepared_tables_lazy(sample_rate: u32) -> Arc<PeriodicWaveTables> {
    static TABLES_48K: OnceLock<Arc<PeriodicWaveTables>> = OnceLock::new();
    static TABLES_44K: OnceLock<Arc<PeriodicWaveTables>> = OnceLock::new();
    match sample_rate {
        SHARED_TABLES_RATE => TABLES_48K
            .get_or_init(|| Arc::new(PeriodicWaveTables::new_lazy(sample_rate)))
            .clone(),
        44_100 => TABLES_44K
            .get_or_init(|| Arc::new(PeriodicWaveTables::new_lazy(sample_rate)))
            .clone(),
        _ => Arc::new(PeriodicWaveTables::new_lazy(sample_rate)),
    }
}

impl PeriodicWaveTables {
    fn new_lazy(sample_rate: u32) -> Self {
        let table_size = BUILTIN_TABLE_SIZE;
        let range_count = range_count(table_size);
        Self {
            sample_rate: sample_rate as f32,
            table_size,
            range_count,
            // Share immutable waveform tables across sample rates so only
            // range selection depends on `sample_rate`.
            shapes: Arc::clone(shared_shapes()),
        }
    }

    #[cfg(test)]
    pub(crate) fn new(sample_rate: u32) -> Self {
        let tables = Self::new_lazy(sample_rate);
        tables.warm_all();
        tables
    }

    pub(crate) fn warm_all(&self) {
        self.shapes.warm_all();
    }

    /// The four shapes' initialized tables.
    pub(crate) fn bytes(&self) -> usize {
        self.shapes.bytes()
    }

    pub(crate) fn selection(&self, frequency: f32) -> TableSelection {
        select(
            frequency,
            self.sample_rate,
            self.table_size,
            self.range_count,
        )
    }

    /// Sample a builtin oscillator at its nominal frequency.
    ///
    /// Sine never consults the band-limited ranges: a sine has one partial,
    /// nothing to cull, and a frequency past Nyquist aliases exactly as
    /// Firefox's oscillator does. Calculating the logarithmic selection
    /// would be dead work.
    #[inline]
    pub(crate) fn sample_for_frequency(
        &self,
        waveform: Waveform,
        phase: f64,
        frequency: f32,
    ) -> f32 {
        if waveform == Waveform::Sine {
            return self.sample_sine(phase);
        }
        self.sample(waveform, phase, self.selection(frequency))
    }

    pub(crate) fn sample(&self, waveform: Waveform, phase: f64, selection: TableSelection) -> f32 {
        if waveform == Waveform::Sine {
            return self.sample_sine(phase);
        }
        let shape = match waveform {
            Waveform::Square => &self.shapes.square,
            Waveform::Sawtooth => &self.shapes.sawtooth,
            Waveform::Triangle => &self.shapes.triangle,
            Waveform::Sine => unreachable!("sine reads its own table"),
        };
        read(
            shape.range(selection.higher_range),
            shape.range(selection.lower_range),
            phase,
            selection.range_fraction,
        )
    }

    /// The sine table with one wrap-around guard sample appended at index
    /// `table_size` (`table[table_size] == table[0]`).
    #[inline]
    pub(crate) fn sine_table_padded(&self) -> &[f32] {
        self.shapes.sine.padded()
    }

    #[inline]
    pub(crate) fn table_size(&self) -> usize {
        self.table_size
    }

    /// Return guard-padded `(higher, lower, range_fraction)` slices for a
    /// builtin waveform and preselected pitch range.
    #[inline]
    pub(crate) fn padded_pair(
        &self,
        waveform: Waveform,
        selection: TableSelection,
    ) -> (&[f32], &[f32], f32) {
        if waveform == Waveform::Sine {
            let sine = self.shapes.sine.padded();
            return (sine, sine, 0.0);
        }
        let shape = match waveform {
            Waveform::Square => &self.shapes.square,
            Waveform::Sawtooth => &self.shapes.sawtooth,
            Waveform::Triangle => &self.shapes.triangle,
            Waveform::Sine => unreachable!("sine handled above"),
        };
        let higher = shape.range_padded(selection.higher_range);
        let lower = shape.range_padded(selection.lower_range);
        let rf = if higher.as_ptr() == lower.as_ptr() {
            0.0
        } else {
            selection.range_fraction
        };
        (higher, lower, rf)
    }

    #[inline]
    pub(crate) fn sample_sine(&self, phase: f64) -> f32 {
        let table = self.shapes.sine.padded();
        let table_size = self.table_size;
        let virtual_index = phase * table_size as f64;
        let whole = virtual_index.floor();
        let index = whole as i64 as usize & (table_size - 1);
        let fraction = (virtual_index - whole) as f32;
        table[index] + fraction * (table[index + 1] - table[index])
    }

    /// Fill `out` with consecutive samples of a steady-frequency builtin
    /// oscillator, advancing `*phase` by `step` per sample.
    ///
    /// Hoists waveform dispatch, band-limited table selection, guard-padded
    /// lookups, and power-of-two `virtual_index` stepping out of the inner
    /// loop while preserving bit-for-bit parity with [`Self::sample`].
    #[inline]
    pub(crate) fn render_block(
        &self,
        waveform: Waveform,
        phase: &mut f64,
        step: f64,
        selection: TableSelection,
        out: &mut [f32],
        osc_kernel: Option<crate::oscillator_kernel::OscillatorKernel>,
    ) {
        let p = *phase;
        let fast_unit = (0.0..1.0).contains(&p) && (0.0..1.0).contains(&step);
        let table_size = self.table_size;
        let mask = table_size - 1;
        let size = table_size as f64;
        let inv_size = 1.0 / size;
        if waveform == Waveform::Sine {
            let table = self.shapes.sine.padded();
            if fast_unit {
                *phase = match osc_kernel {
                    Some(kernel) => {
                        // SAFETY: table is guard-padded (`table_size + 1`) and
                        // `fast_unit` verified `p, step in [0, 1)`.
                        unsafe {
                            kernel.render_single_fast(table, p, step, size, inv_size, mask, out)
                        }
                    }
                    None => render_single_table_fast(table, p, step, size, inv_size, mask, out),
                };
            } else {
                *phase = render_single_table_general(table, p, step, size, mask, out);
            }
            return;
        }
        let shape = match waveform {
            Waveform::Square => &self.shapes.square,
            Waveform::Sawtooth => &self.shapes.sawtooth,
            Waveform::Triangle => &self.shapes.triangle,
            Waveform::Sine => unreachable!("sine handled above"),
        };
        let higher = shape.range_padded(selection.higher_range);
        let lower = shape.range_padded(selection.lower_range);
        let range_fraction = selection.range_fraction;
        let same_table = higher.as_ptr() == lower.as_ptr() || range_fraction == 0.0;
        if fast_unit && same_table {
            *phase = match osc_kernel {
                Some(kernel) => {
                    // SAFETY: table is guard-padded and `p, step in [0, 1)`.
                    unsafe { kernel.render_single_fast(higher, p, step, size, inv_size, mask, out) }
                }
                None => render_single_table_fast(higher, p, step, size, inv_size, mask, out),
            };
        } else if fast_unit {
            *phase = match osc_kernel {
                Some(kernel) => {
                    // SAFETY: both tables are guard-padded and `p, step in [0, 1)`.
                    unsafe {
                        kernel.render_dual_fast(
                            higher,
                            lower,
                            range_fraction,
                            p,
                            step,
                            size,
                            inv_size,
                            mask,
                            out,
                        )
                    }
                }
                None => render_dual_table_fast(
                    higher,
                    lower,
                    range_fraction,
                    p,
                    step,
                    size,
                    inv_size,
                    mask,
                    out,
                ),
            };
        } else {
            let mut p = p;
            for slot in out.iter_mut() {
                let virtual_index = p * size;
                let whole = virtual_index.floor();
                let index = whole as i64 as usize & mask;
                let fraction = (virtual_index - whole) as f32;
                let h = higher[index] + fraction * (higher[index + 1] - higher[index]);
                let l = lower[index] + fraction * (lower[index + 1] - lower[index]);
                *slot = h + range_fraction * (l - h);
                p += step;
                p -= p.floor();
            }
            *phase = p;
        }
    }
}

/// Fast steady-frequency single-table interpolation for `phase, step in [0, 1)`.
///
/// Since `size` is a power of two (`4096`), `vi = phase * size` and
/// `vi_step = step * size` shift only exponents, so advancing `vi` and
/// scaling back by `1.0 / size` is bit-identical to advancing `phase`.
#[inline]
fn render_single_table_fast(
    table: &[f32],
    phase: f64,
    step: f64,
    size: f64,
    inv_size: f64,
    mask: usize,
    out: &mut [f32],
) -> f64 {
    let mut vi = phase * size;
    let vi_step = step * size;
    let safe_hi = size - (4.0 * vi_step + 1.0e-6);
    let (chunks, remainder) = out.as_chunks_mut::<4>();
    for chunk in chunks {
        if vi < safe_hi {
            let v0 = vi;
            let v1 = v0 + vi_step;
            let v2 = v1 + vi_step;
            let v3 = v2 + vi_step;
            vi = v3 + vi_step;
            let i0 = (v0 as usize) & mask;
            let i1 = (v1 as usize) & mask;
            let i2 = (v2 as usize) & mask;
            let i3 = (v3 as usize) & mask;
            let f0 = (v0 - i0 as f64) as f32;
            let f1 = (v1 - i1 as f64) as f32;
            let f2 = (v2 - i2 as f64) as f32;
            let f3 = (v3 - i3 as f64) as f32;
            chunk[0] = table[i0] + f0 * (table[i0 + 1] - table[i0]);
            chunk[1] = table[i1] + f1 * (table[i1 + 1] - table[i1]);
            chunk[2] = table[i2] + f2 * (table[i2 + 1] - table[i2]);
            chunk[3] = table[i3] + f3 * (table[i3 + 1] - table[i3]);
        } else {
            for slot in chunk.iter_mut() {
                let i = (vi as usize) & mask;
                let f = (vi - i as f64) as f32;
                *slot = table[i] + f * (table[i + 1] - table[i]);
                vi += vi_step;
                if vi >= size {
                    vi -= size;
                }
            }
        }
    }
    for slot in remainder {
        let i = (vi as usize) & mask;
        let f = (vi - i as f64) as f32;
        *slot = table[i] + f * (table[i + 1] - table[i]);
        vi += vi_step;
        if vi >= size {
            vi -= size;
        }
    }
    vi * inv_size
}

#[inline]
fn render_single_table_general(
    table: &[f32],
    mut p: f64,
    step: f64,
    size: f64,
    mask: usize,
    out: &mut [f32],
) -> f64 {
    for slot in out.iter_mut() {
        let virtual_index = p * size;
        let whole = virtual_index.floor();
        let index = whole as i64 as usize & mask;
        let fraction = (virtual_index - whole) as f32;
        *slot = table[index] + fraction * (table[index + 1] - table[index]);
        p += step;
        p -= p.floor();
    }
    p
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn render_dual_table_fast(
    higher: &[f32],
    lower: &[f32],
    range_fraction: f32,
    phase: f64,
    step: f64,
    size: f64,
    inv_size: f64,
    mask: usize,
    out: &mut [f32],
) -> f64 {
    let mut vi = phase * size;
    let vi_step = step * size;
    let safe_hi = size - (4.0 * vi_step + 1.0e-6);
    let (chunks, remainder) = out.as_chunks_mut::<4>();
    for chunk in chunks {
        if vi < safe_hi {
            let v0 = vi;
            let v1 = v0 + vi_step;
            let v2 = v1 + vi_step;
            let v3 = v2 + vi_step;
            vi = v3 + vi_step;
            let i0 = (v0 as usize) & mask;
            let i1 = (v1 as usize) & mask;
            let i2 = (v2 as usize) & mask;
            let i3 = (v3 as usize) & mask;
            let f0 = (v0 - i0 as f64) as f32;
            let f1 = (v1 - i1 as f64) as f32;
            let f2 = (v2 - i2 as f64) as f32;
            let f3 = (v3 - i3 as f64) as f32;
            let h0 = higher[i0] + f0 * (higher[i0 + 1] - higher[i0]);
            let l0 = lower[i0] + f0 * (lower[i0 + 1] - lower[i0]);
            let h1 = higher[i1] + f1 * (higher[i1 + 1] - higher[i1]);
            let l1 = lower[i1] + f1 * (lower[i1 + 1] - lower[i1]);
            let h2 = higher[i2] + f2 * (higher[i2 + 1] - higher[i2]);
            let l2 = lower[i2] + f2 * (lower[i2 + 1] - lower[i2]);
            let h3 = higher[i3] + f3 * (higher[i3 + 1] - higher[i3]);
            let l3 = lower[i3] + f3 * (lower[i3 + 1] - lower[i3]);
            chunk[0] = h0 + range_fraction * (l0 - h0);
            chunk[1] = h1 + range_fraction * (l1 - h1);
            chunk[2] = h2 + range_fraction * (l2 - h2);
            chunk[3] = h3 + range_fraction * (l3 - h3);
        } else {
            for slot in chunk.iter_mut() {
                let i = (vi as usize) & mask;
                let f = (vi - i as f64) as f32;
                let h = higher[i] + f * (higher[i + 1] - higher[i]);
                let l = lower[i] + f * (lower[i + 1] - lower[i]);
                *slot = h + range_fraction * (l - h);
                vi += vi_step;
                if vi >= size {
                    vi -= size;
                }
            }
        }
    }
    for slot in remainder {
        let i = (vi as usize) & mask;
        let f = (vi - i as f64) as f32;
        let h = higher[i] + f * (higher[i + 1] - higher[i]);
        let l = lower[i] + f * (lower[i + 1] - lower[i]);
        *slot = h + range_fraction * (l - h);
        vi += vi_step;
        if vi >= size {
            vi -= size;
        }
    }
    vi * inv_size
}

/// The two pitch ranges that play `frequency` and the crossfade between them.
fn select(
    frequency: f32,
    sample_rate: f32,
    table_size: usize,
    range_count: usize,
) -> TableSelection {
    let lowest_frequency = (sample_rate * 0.5) / (table_size / 2) as f32;
    let frequency = frequency.abs();
    let ratio = if frequency > 0.0 {
        frequency / lowest_frequency
    } else {
        0.5
    };
    let pitch_range =
        (1.0 + ratio.log2() * 1200.0 / CENTS_PER_RANGE).clamp(0.0, (range_count - 1) as f32);
    let higher_range = pitch_range as usize;
    let lower_range = (higher_range + 1).min(range_count - 1);
    let range_fraction = pitch_range - higher_range as f32;
    TableSelection {
        higher_range,
        lower_range,
        range_fraction,
    }
}

/// Interpolate each table at `phase`, then crossfade from `higher` (more
/// partials) toward `lower` by `range_fraction`. Both tables hold one
/// period of the same power-of-two length.
#[inline]
fn read(higher: &[f32], lower: &[f32], phase: f64, range_fraction: f32) -> f32 {
    let table_size = higher.len();
    let virtual_index = phase * table_size as f64;
    let whole = virtual_index.floor();
    // The table size is a power of two, so masking the signed index
    // wraps any phase, a negative one included, into one period.
    let index = whole as i64 as usize & (table_size - 1);
    let next = (index + 1) & (table_size - 1);
    let fraction = (virtual_index - whole) as f32;
    let interpolate = |table: &[f32]| table[index] + fraction * (table[next] - table[index]);
    let higher = interpolate(higher);
    let lower = interpolate(lower);
    higher + range_fraction * (lower - higher)
}

/// Firefox's range count, `3·log2(size)` computed in `f32` and truncated:
/// 36 for 4096 samples, and 38, not 39, for 8192.
fn range_count(table_size: usize) -> usize {
    if table_size > BUILTIN_TABLE_SIZE {
        MAX_RANGES
    } else {
        36
    }
}

fn number_of_partials(table_size: usize, range: usize) -> usize {
    (table_size as f32 * 0.5 * 2.0f32.powf(-(range as f32 * CENTS_PER_RANGE) / 1200.0)) as usize
}

fn coefficient(waveform: Waveform, harmonic: usize) -> f64 {
    let n = harmonic as f64;
    match waveform {
        Waveform::Sine => {
            if harmonic == 1 {
                1.0
            } else {
                0.0
            }
        }
        Waveform::Square => {
            if harmonic & 1 == 1 {
                4.0 / (n * std::f64::consts::PI)
            } else {
                0.0
            }
        }
        Waveform::Sawtooth => {
            let sign = if harmonic & 1 == 1 { 1.0 } else { -1.0 };
            sign * 2.0 / (n * std::f64::consts::PI)
        }
        Waveform::Triangle => {
            if harmonic & 1 == 1 {
                let sign = if ((harmonic - 1) / 2) & 1 == 1 {
                    -1.0
                } else {
                    1.0
                };
                sign * 8.0 / (std::f64::consts::PI * n).powi(2)
            } else {
                0.0
            }
        }
    }
}

fn inverse_fft_twiddles(len: usize) -> Vec<Complex> {
    let half = len / 2;
    let step = std::f64::consts::TAU / len as f64;
    (0..half)
        .map(|k| {
            let angle = step * k as f64;
            Complex {
                re: angle.cos(),
                im: angle.sin(),
            }
        })
        .collect()
}

fn inverse_fft_with_twiddles(values: &mut [Complex], twiddles: &[Complex]) {
    let len = values.len();
    let mut reversed = 0usize;
    for index in 1..len {
        let mut bit = len >> 1;
        while reversed & bit != 0 {
            reversed ^= bit;
            bit >>= 1;
        }
        reversed ^= bit;
        if index < reversed {
            values.swap(index, reversed);
        }
    }

    // Width 2: root is 1, no complex multiply needed.
    for start in (0..len).step_by(2) {
        let even = values[start];
        let odd = values[start + 1];
        values[start] = even.add(odd);
        values[start + 1] = even.sub(odd);
    }

    // Width 4: factors are (1, 0) and (0, 1).
    for start in (0..len).step_by(4) {
        let e0 = values[start];
        let o0 = values[start + 2];
        values[start] = e0.add(o0);
        values[start + 2] = e0.sub(o0);

        let e1 = values[start + 1];
        let raw_o1 = values[start + 3];
        let o1 = Complex {
            re: -raw_o1.im,
            im: raw_o1.re,
        };
        values[start + 1] = e1.add(o1);
        values[start + 3] = e1.sub(o1);
    }

    // Fused radix-4 (radix-2x2) passes for widths 16, 64, 256, 1024, 4096...
    // Halves memory passes over the spectrum relative to radix-2 while
    // retaining the exact same radix-2 bit-reversal order.
    let mut q = 4;
    while q * 4 <= len {
        let width = q * 4;
        let stride = len / width;
        for start in (0..len).step_by(width) {
            for offset in 0..q {
                let w1 = twiddles[offset * stride];
                let w2 = twiddles[offset * (stride * 2)];
                let i0 = start + offset;
                let i1 = i0 + q;
                let i2 = i1 + q;
                let i3 = i2 + q;

                let a0 = values[i0];
                let a1 = values[i1].mul(w2);
                let a2 = values[i2];
                let a3 = values[i3].mul(w2);

                let t0 = a0.add(a1);
                let t1 = a0.sub(a1);
                let t2 = a2.add(a3);
                let t3 = a2.sub(a3);

                let u2 = t2.mul(w1);
                let p3 = t3.mul(w1);
                let u3 = Complex {
                    re: -p3.im,
                    im: p3.re,
                };

                values[i0] = t0.add(u2);
                values[i2] = t0.sub(u2);
                values[i1] = t1.add(u3);
                values[i3] = t1.sub(u3);
            }
        }
        q = width;
    }
    if q < len {
        let half = q;
        for start in (0..len).step_by(len) {
            for offset in 0..half {
                let factor = twiddles[offset];
                let even = values[start + offset];
                let odd = values[start + offset + half].mul(factor);
                values[start + offset] = even.add(odd);
                values[start + offset + half] = even.sub(odd);
            }
        }
    }
    let scale = 1.0 / len as f64;
    for value in values {
        value.re *= scale;
        value.im *= scale;
    }
}

/// A periodic wave built from custom partials, as Firefox builds one for
/// `createPeriodicWave`: one band-limited table per pitch range, read like a
/// builtin waveform, and the peak of each partial count for normalization.
///
/// A note normalizes by the peak of its first `n` partials, where `n` is
/// the most partials below Nyquist at any pitch the note has played so far
/// (see [`CustomWave::partial_limit`]). A falling pitch raises `n` and can
/// change the level mid-note, as in Firefox.
pub(crate) struct CustomWave {
    table_size: usize,
    range_count: usize,
    /// The partials the lowest pitches play.
    partials: usize,
    /// One unnormalized table per distinct partial count, `table_size`
    /// samples each.
    tables: Box<[f32]>,
    /// The table of each pitch range.
    range_tables: [u8; MAX_RANGES],
    /// `norms[n - 1]` is the scale while the note plays at most `n` partials.
    norms: Box<[f32]>,
}

impl CustomWave {
    /// The table for a list of `requested` partials. Firefox counts the DC
    /// term as a coefficient.
    pub(crate) fn table_size(requested: usize) -> usize {
        if requested < BUILTIN_TABLE_SIZE {
            BUILTIN_TABLE_SIZE
        } else {
            MAX_TABLE_SIZE
        }
    }

    /// The partials a list of `requested` plays: the table keeps half its
    /// size in coefficients, DC included, so 2047 or 4095.
    pub(crate) fn played_partials(requested: usize) -> usize {
        requested.min(Self::table_size(requested) / 2 - 1)
    }

    /// `real` and `imag` hold the cosine and sine terms of partials 1, 2, ...
    /// Each table holds `Σ real·cos + imag·sin` over its partials; the
    /// normalization is applied when the note reads it.
    pub(crate) fn new(table_size: usize, real: &[f32], imag: &[f32]) -> Self {
        let partials = real.len().min(imag.len()).min(table_size / 2 - 1);
        let range_count = range_count(table_size);
        let mut counts = [0usize; MAX_RANGES];
        for (range, count) in counts.iter_mut().take(range_count).enumerate() {
            *count = number_of_partials(table_size, range).min(partials);
        }
        // Higher ranges cull more partials, so the counts never rise.
        let mut distinct = counts[..range_count].to_vec();
        distinct.dedup();
        let mut range_tables = [0u8; MAX_RANGES];
        for (table, count) in range_tables.iter_mut().zip(&counts[..range_count]) {
            *table = distinct
                .iter()
                .position(|candidate| candidate == count)
                .expect("every count is among the distinct counts") as u8;
        }

        // Sum the partials in order. After partial `n` the sum is the table
        // of every range that plays `n` partials, and its peak normalizes a
        // note that plays at most `n`.
        let circle = unit_circle();
        let stride = MAX_TABLE_SIZE / table_size;
        let mask = table_size - 1;
        let mut tables = vec![0.0f32; distinct.len() * table_size].into_boxed_slice();
        let mut norms = Vec::with_capacity(partials);
        let mut sum = vec![0.0f64; table_size];
        let mut peak = 0.0f64;
        // A range with no partial keeps its silent table.
        let mut next = distinct.iter().rposition(|&count| count > 0).map(|i| i + 1);
        for partial in 1..=partials {
            let (re, im) = (f64::from(real[partial - 1]), f64::from(imag[partial - 1]));
            if re != 0.0 || im != 0.0 {
                peak = 0.0;
                let mut index = 0usize;
                for value in &mut sum {
                    let (cos, sin) = circle[index * stride];
                    *value += re * cos + im * sin;
                    peak = peak.max(value.abs());
                    index = (index + partial) & mask;
                }
            }
            // A silent table keeps Firefox's initial scale of 1.
            norms.push(if peak > 0.0 { (1.0 / peak) as f32 } else { 1.0 });
            if let Some(slot) = next
                && distinct[slot - 1] == partial
            {
                let table = &mut tables[(slot - 1) * table_size..slot * table_size];
                for (sample, value) in table.iter_mut().zip(&sum) {
                    *sample = *value as f32;
                }
                next = (slot > 1).then_some(slot - 1);
            }
        }
        Self {
            table_size,
            range_count,
            partials,
            tables,
            range_tables,
            norms: norms.into_boxed_slice(),
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + std::mem::size_of_val(&*self.tables)
            + std::mem::size_of_val(&*self.norms)
    }

    pub(crate) fn selection(&self, frequency: f32, sample_rate: f32) -> TableSelection {
        select(frequency, sample_rate, self.table_size, self.range_count)
    }

    /// The unnormalized wave at `phase`.
    #[inline]
    pub(crate) fn sample(&self, phase: f64, selection: TableSelection) -> f32 {
        read(
            self.table(selection.higher_range),
            self.table(selection.lower_range),
            phase,
            selection.range_fraction,
        )
    }

    fn table(&self, range: usize) -> &[f32] {
        let index = usize::from(self.range_tables[range]);
        &self.tables[index * self.table_size..(index + 1) * self.table_size]
    }

    /// Partials below Nyquist at `frequency`, up to half the table. A note
    /// keeps the largest value it has met: its normalization never falls
    /// back to fewer partials.
    #[inline]
    pub(crate) fn partial_limit(&self, frequency: f32, sample_rate: f32) -> usize {
        let half = self.table_size / 2;
        let frequency = frequency.abs();
        if frequency == 0.0 {
            half
        } else {
            half.min((sample_rate * 0.5 / frequency) as usize)
        }
    }

    /// The scale for a note whose [`Self::partial_limit`] reached `limit`.
    #[inline]
    pub(crate) fn norm(&self, limit: usize) -> f32 {
        match limit.min(self.partials) {
            0 => 1.0,
            count => self.norms[count - 1],
        }
    }
}

/// `cos` and `sin` of `2π·j/8192`. A 4096-sample table reads every second
/// entry.
fn unit_circle() -> &'static [(f64, f64)] {
    static CIRCLE: OnceLock<Box<[(f64, f64)]>> = OnceLock::new();
    CIRCLE.get_or_init(|| {
        (0..MAX_TABLE_SIZE)
            .map(|step| {
                let angle = std::f64::consts::TAU * step as f64 / MAX_TABLE_SIZE as f64;
                (angle.cos(), angle.sin())
            })
            .collect()
    })
}

#[cfg(test)]
mod phase_wrap_tests {
    use super::*;

    /// A phase outside one period reads the point its wrapped value reads, a
    /// negative phase included: a frequency swung far enough moves the phase more
    /// than one period in a sample.
    #[test]
    fn any_phase_reads_the_point_of_its_wrapped_phase() {
        let tables = PeriodicWaveTables::new(48_000);
        let selection = tables.selection(440.0);
        for waveform in [Waveform::Square, Waveform::Sawtooth, Waveform::Triangle] {
            for step in 0..64 {
                // Binary fractions, so shifting by whole periods is exact.
                let phase = f64::from(step) / 64.0 + 1.0 / 8192.0;
                let wrapped = tables.sample(waveform, phase, selection);
                for periods in [-3.0, -1.0, 1.0, 2.0] {
                    assert_eq!(
                        tables.sample(waveform, phase + periods, selection),
                        wrapped,
                        "{waveform:?} at {phase} + {periods} periods"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webaudio_tables_are_normalized_and_band_limited() {
        let tables = PeriodicWaveTables::new(48_000);
        for waveform in [
            Waveform::Sine,
            Waveform::Square,
            Waveform::Sawtooth,
            Waveform::Triangle,
        ] {
            let range0 = match waveform {
                Waveform::Sine => tables.shapes.sine.range(0),
                Waveform::Square => tables.shapes.square.range(0),
                Waveform::Sawtooth => tables.shapes.sawtooth.range(0),
                Waveform::Triangle => tables.shapes.triangle.range(0),
            };
            let low_peak = range0.iter().copied().map(f32::abs).fold(0.0, f32::max);
            assert!((low_peak - 1.0).abs() < 1e-5, "{waveform:?}: {low_peak}");
            assert_eq!(tables.sample(waveform, 0.0, tables.selection(440.0)), 0.0);
        }
    }

    /// The table's interpolated sine agrees with the library sine the old
    /// path computed, well under the float32 quantum the mix carries.
    #[test]
    fn sine_table_reads_track_the_library_sine() {
        let tables = PeriodicWaveTables::new(48_000);
        for frequency in [55.0f32, 440.0, 3_000.0, 11_000.0] {
            let selection = tables.selection(frequency);
            let mut phase = 0.0f64;
            let step = f64::from(frequency) / 48_000.0;
            let mut worst = 0.0f32;
            for _ in 0..20_000 {
                let table = tables.sample(Waveform::Sine, phase, selection);
                let direct = ((phase * std::f64::consts::TAU).sin()) as f32;
                worst = worst.max((table - direct).abs());
                phase = (phase + step).rem_euclid(1.0);
            }
            assert!(worst < 2e-6, "{frequency} Hz drifted {worst}");
        }
    }

    /// A custom wave with the sawtooth's own terms plays the builtin
    /// sawtooth: the same tables per pitch range, the same normalization.
    #[test]
    fn a_custom_sawtooth_plays_the_builtin_sawtooth() {
        let tables = PeriodicWaveTables::new(48_000);
        let partials = CustomWave::played_partials(2047);
        let real = vec![0.0; partials];
        let imag: Vec<f32> = (1..=partials)
            .map(|harmonic| coefficient(Waveform::Sawtooth, harmonic) as f32)
            .collect();
        let custom = CustomWave::new(CustomWave::table_size(partials), &real, &imag);
        for frequency in [5.0f32, 55.0, 440.0, 3_520.0, 15_000.0] {
            let selection = custom.selection(frequency, 48_000.0);
            for phase in [0.0, 0.1, 0.37, 0.5, 0.93] {
                let played = custom.sample(phase, selection) * custom.norm(usize::MAX);
                let builtin = tables.sample(Waveform::Sawtooth, phase, selection);
                assert!(
                    (played - builtin).abs() < 1e-5,
                    "{frequency} Hz at phase {phase}: {played} against {builtin}"
                );
            }
        }
    }

    /// Firefox keeps half its table in coefficients, DC included, and
    /// doubles the table once a list outgrows it.
    #[test]
    fn a_long_list_keeps_what_firefoxs_table_holds() {
        for (requested, table_size, played) in [
            (128, 4096, 128),
            (2047, 4096, 2047),
            (3000, 4096, 2047),
            (4095, 4096, 2047),
            (4096, 8192, 4095),
            (100_000, 8192, 4095),
        ] {
            assert_eq!(CustomWave::table_size(requested), table_size, "{requested}");
            assert_eq!(
                CustomWave::played_partials(requested),
                played,
                "{requested}"
            );
        }
    }
}
