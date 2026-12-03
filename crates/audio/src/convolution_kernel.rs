//! Prepared frequency-domain convolution kernels.
//!
//! Selection happens while a convolver is built. The audio callback invokes
//! the stored function directly and never performs CPU-feature detection.
//!
//! ## Split-complex row layout & stereo FFT packing
//!
//! Two real channels `x_L` and `x_R` share a single complex FFT of length `N`
//! via `X = FFT(x_L + i * x_R)`. [`ConvolutionKernel::unpack_stereo_split`]
//! separates the Hermitian lower half-spectra (`bins = N/2 + 1`) into rows of
//! 8-bin cache-line tiles:
//!
//! ```text
//!   row (stride = ceil(bins / 8) * 16 + 16 floats):
//!   +------------------------------------+------------------------------------+-------------+
//!   | re0..re7 (32 B) | im0..im7 (32 B)  | re8..re15 (32 B) | im8..im15 (32 B)| 64 B pad    |
//!   +-------- 64-byte cache line --------+-------- 64-byte cache line --------+ (set stagger)
//! ```
//!
//! The trailing 64-byte stagger prevents adjacent rows from aliasing on the
//! same 4 KiB L1d cache sets when `bins` is near a power of two (2049, 8193).
//! On the inverse path, [`ConvolutionKernel::accumulate_stereo_and_pack`] fuses
//! both channels' lag accumulation and packs `Y_L + i * Y_R` directly for one
//! shared inverse FFT.

use std::sync::OnceLock;

use rustfft::num_complex::Complex;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod x86;

type AccumulateSplitAll =
    unsafe fn(&mut [f32], &mut [f32], &[f32], &[f32], usize, usize, usize, usize);
type AccumulateStereoAndPack =
    unsafe fn(&[f32], &[f32], &[f32], &[f32], usize, usize, usize, &mut [Complex<f32>]);
type UnpackStereoSplit = unsafe fn(&[Complex<f32>], &mut [f32], &mut [f32]);
type PackStereoSplit = unsafe fn(&[f32], &[f32], &[f32], &[f32], &mut [Complex<f32>]);

/// Maximum active lag count handled directly by [`ConvolutionKernel::accumulate_stereo_and_pack`].
pub(crate) const STEREO_FUSED_MAX_LAGS: usize = 128;

/// Floats per split-complex half-spectrum row (`blocks8 * 16 + 16`): each
/// 8-bin block stores `[re0..re7, im0..im7]` contiguously in one 64-byte cache
/// line, plus one 64-byte stagger line so consecutive rows never alias on 4 KiB
/// L1d cache sets when `bins` is near a power of two (2049, 8193).
#[inline]
pub(crate) const fn split_row_stride(bins: usize) -> usize {
    bins.div_ceil(8) * 16 + 16
}

/// Frequency-domain convolution implementation available to this binary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ConvolutionKernelKind {
    /// Scalar reference implementation available on every supported target.
    Portable,
    /// Four-bin complex multiply-accumulate using x86 AVX2 instructions.
    Avx2,
    /// Two-bin complex multiply-accumulate using WebAssembly SIMD128 instructions.
    WasmSimd128,
}

impl ConvolutionKernelKind {
    /// Whether this binary contains the implementation.
    pub const fn compiled(self) -> bool {
        match self {
            Self::Portable => true,
            Self::Avx2 => cfg!(any(target_arch = "x86", target_arch = "x86_64")),
            Self::WasmSimd128 => cfg!(all(target_arch = "wasm32", target_feature = "simd128")),
        }
    }
}

/// Implementation selected once for newly prepared convolution reverbs.
pub fn selected_convolution_kernel_kind() -> ConvolutionKernelKind {
    *automatic_kind()
}

/// One prepared implementation of the convolution inner loop.
#[derive(Clone, Copy)]
pub(crate) struct ConvolutionKernel {
    accumulate_split_all: AccumulateSplitAll,
    accumulate_stereo_and_pack: AccumulateStereoAndPack,
    unpack_stereo_split: UnpackStereoSplit,
    pack_stereo_split: PackStereoSplit,
}

impl ConvolutionKernel {
    /// Portable reference implementation available on every target.
    pub(crate) const PORTABLE: Self = Self {
        accumulate_split_all: portable_accumulate_split_all,
        accumulate_stereo_and_pack: portable_accumulate_stereo_and_pack,
        unpack_stereo_split: portable_unpack_stereo_split,
        pack_stereo_split: portable_pack_stereo_split,
    };

    /// Best implementation supported by this binary and running CPU.
    ///
    /// Detection is cached for the process. Convolvers copy only the selected
    /// function pointer into their prepared state.
    pub(crate) fn automatic() -> Self {
        match selected_convolution_kernel_kind() {
            ConvolutionKernelKind::Portable => Self::PORTABLE,
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            ConvolutionKernelKind::Avx2 => x86::AVX2,
            #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
            ConvolutionKernelKind::Avx2 => unreachable!("AVX2 is not selectable on this target"),
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            ConvolutionKernelKind::WasmSimd128 => Self::PORTABLE,
            #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
            ConvolutionKernelKind::WasmSimd128 => {
                unreachable!("WASM SIMD128 is not selectable on this target")
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn same_implementation(self, other: Self) -> bool {
        std::ptr::fn_addr_eq(self.accumulate_split_all, other.accumulate_split_all)
    }

    /// Accumulate `active` (`<= count`) interleaved-8 split-complex half-spectrum
    /// rows (stride [`split_row_stride(bins)`]) from ring `history` and
    /// `partitions` in exact lag order `0..active` into `(acc_re, acc_im)`.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn accumulate_split_all(
        self,
        acc_re: &mut [f32],
        acc_im: &mut [f32],
        history: &[f32],
        partitions: &[f32],
        head: usize,
        count: usize,
        active: usize,
        bins: usize,
    ) {
        let padded = bins.div_ceil(8) * 8;
        assert!(acc_re.len() >= padded && acc_im.len() >= padded);
        assert!(count > 0 && head < count && active <= count);
        let need = count
            .checked_mul(split_row_stride(bins))
            .expect("split spectrum length");
        assert!(history.len() >= need && partitions.len() >= need);
        // SAFETY: kernels stored in this type are either portable or selected
        // only after their target features have been detected; slice bounds
        // are asserted above.
        unsafe {
            (self.accumulate_split_all)(
                acc_re, acc_im, history, partitions, head, count, active, bins,
            );
        }
    }

    /// Fused stereo split-complex accumulate + pack directly into `packed`
    /// (`Y_L + i * Y_R`), skipping intermediate `acc_re`/`acc_im` buffers.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn accumulate_stereo_and_pack(
        self,
        left_history: &[f32],
        left_partitions: &[f32],
        right_history: &[f32],
        right_partitions: &[f32],
        head: usize,
        count: usize,
        active: usize,
        packed: &mut [Complex<f32>],
    ) {
        let n = packed.len();
        assert!(n >= 2 && n.is_multiple_of(2));
        let bins = n / 2 + 1;
        assert!(count > 0 && head < count && active <= count && active <= STEREO_FUSED_MAX_LAGS);
        let need = count
            .checked_mul(split_row_stride(bins))
            .expect("split spectrum length");
        assert!(
            left_history.len() >= need
                && left_partitions.len() >= need
                && right_history.len() >= need
                && right_partitions.len() >= need
        );
        // SAFETY: kernels stored in this type are either portable or selected
        // only after their target features have been detected; slice bounds
        // are asserted above.
        unsafe {
            (self.accumulate_stereo_and_pack)(
                left_history,
                left_partitions,
                right_history,
                right_partitions,
                head,
                count,
                active,
                packed,
            );
        }
    }

    /// Separate `FFT(x_L + i * x_R)` into interleaved-8 split-complex lower
    /// Hermitian half-spectrum rows (`[re0..re7, im0..im7]` per 8-bin block).
    #[inline]
    pub(crate) fn unpack_stereo_split(
        self,
        packed: &[Complex<f32>],
        left_row: &mut [f32],
        right_row: &mut [f32],
    ) {
        let half = packed.len() / 2;
        let bins = half + 1;
        let need = bins.div_ceil(8) * 16;
        assert!(
            packed.len() >= 2 && packed.len().is_multiple_of(2),
            "packed spectrum length must be even and >= 2, got {}",
            packed.len()
        );
        assert!(
            left_row.len() >= need && right_row.len() >= need,
            "output split rows need at least {need} floats",
        );
        // SAFETY: kernels stored in this type are either portable or selected
        // only after their target features have been detected; slice lengths
        // are asserted above.
        unsafe { (self.unpack_stereo_split)(packed, left_row, right_row) };
    }

    /// Pack two split-complex Hermitian half-spectra `Y_L` and `Y_R`
    /// (`N / 2 + 1` bins each) into one full `N`-bin spectrum `Y_L + i * Y_R`.
    #[inline]
    pub(crate) fn pack_stereo_split(
        self,
        left_re: &[f32],
        left_im: &[f32],
        right_re: &[f32],
        right_im: &[f32],
        packed: &mut [Complex<f32>],
    ) {
        let half = packed.len() / 2;
        assert!(
            packed.len() >= 2 && packed.len().is_multiple_of(2),
            "packed spectrum length must be even and >= 2, got {}",
            packed.len()
        );
        assert!(
            left_re.len() > half
                && left_im.len() > half
                && right_re.len() > half
                && right_im.len() > half,
            "input half-spectra need at least {} bins",
            half + 1
        );
        // SAFETY: kernels stored in this type are either portable or selected
        // only after their target features have been detected; slice lengths
        // are asserted above.
        unsafe { (self.pack_stereo_split)(left_re, left_im, right_re, right_im, packed) };
    }
}

fn automatic_kind() -> &'static ConvolutionKernelKind {
    static SELECTION: OnceLock<ConvolutionKernelKind> = OnceLock::new();
    SELECTION.get_or_init(detect_best_kernel)
}

fn detect_best_kernel() -> ConvolutionKernelKind {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if std::arch::is_x86_feature_detected!("avx2") {
        return ConvolutionKernelKind::Avx2;
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        return ConvolutionKernelKind::WasmSimd128;
    }

    #[allow(unreachable_code)]
    ConvolutionKernelKind::Portable
}

/// Scalar fidelity oracle for single-pass interleaved-8 split-complex accumulation.
#[allow(clippy::too_many_arguments)]
unsafe fn portable_accumulate_split_all(
    acc_re: &mut [f32],
    acc_im: &mut [f32],
    history: &[f32],
    partitions: &[f32],
    head: usize,
    count: usize,
    active: usize,
    bins: usize,
) {
    let blocks8 = bins.div_ceil(8);
    let row_stride = split_row_stride(bins);
    if active == 0 {
        acc_re[..blocks8 * 8].fill(0.0);
        acc_im[..blocks8 * 8].fill(0.0);
        return;
    }
    const BLK_TILE: usize = 32;
    let mut blk_base = 0usize;
    while blk_base < blocks8 {
        let blk_end = (blk_base + BLK_TILE).min(blocks8);
        acc_re[blk_base * 8..blk_end * 8].fill(0.0);
        acc_im[blk_base * 8..blk_end * 8].fill(0.0);
        for lag in 0..active {
            let slot = (head + count - lag) % count;
            let h_row = &history[slot * row_stride..(slot + 1) * row_stride];
            let p_row = &partitions[lag * row_stride..(lag + 1) * row_stride];
            for blk in blk_base..blk_end {
                let off = blk * 16;
                let acc_off = blk * 8;
                for lane in 0..8 {
                    let hr = h_row[off + lane];
                    let hi = h_row[off + 8 + lane];
                    let pr = p_row[off + lane];
                    let pi = p_row[off + 8 + lane];
                    acc_re[acc_off + lane] += hr * pr - hi * pi;
                    acc_im[acc_off + lane] += hr * pi + hi * pr;
                }
            }
        }
        blk_base = blk_end;
    }
}

/// Scalar fidelity oracle for fused stereo split-complex accumulation and packing.
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn portable_accumulate_stereo_and_pack(
    left_history: &[f32],
    left_partitions: &[f32],
    right_history: &[f32],
    right_partitions: &[f32],
    head: usize,
    count: usize,
    active: usize,
    packed: &mut [Complex<f32>],
) {
    let n = packed.len();
    let half = n / 2;
    let bins = half + 1;
    if active == 0 {
        packed.fill(Complex::default());
        return;
    }
    let row_stride = split_row_stride(bins);
    for k in 0..=half {
        let off = (k >> 3) * 16 + (k & 7);
        let mut lr = 0.0f32;
        let mut li = 0.0f32;
        let mut rr = 0.0f32;
        let mut ri = 0.0f32;
        for lag in 0..active {
            let slot = (head + count - lag) % count;
            let h_off = slot * row_stride + off;
            let p_off = lag * row_stride + off;
            let lhr = left_history[h_off];
            let lhi = left_history[h_off + 8];
            let lpr = left_partitions[p_off];
            let lpi = left_partitions[p_off + 8];
            lr += lhr * lpr - lhi * lpi;
            li += lhr * lpi + lhi * lpr;

            let rhr = right_history[h_off];
            let rhi = right_history[h_off + 8];
            let rpr = right_partitions[p_off];
            let rpi = right_partitions[p_off + 8];
            rr += rhr * rpr - rhi * rpi;
            ri += rhr * rpi + rhi * rpr;
        }
        if k == 0 || k == half {
            packed[k] = Complex::new(lr, rr);
        } else {
            packed[k] = Complex::new(lr - ri, li + rr);
            packed[n - k] = Complex::new(lr + ri, rr - li);
        }
    }
}

/// Scalar fidelity oracle for interleaved-8 split-complex stereo unpacking.
pub(super) unsafe fn portable_unpack_stereo_split(
    packed: &[Complex<f32>],
    left_row: &mut [f32],
    right_row: &mut [f32],
) {
    let n = packed.len();
    let half = n / 2;
    let bins = half + 1;
    let blocks8 = bins.div_ceil(8);
    // Zero trailing lanes of the final 8-bin block so full-vector loads stay clean.
    let last_off = (blocks8 - 1) * 16;
    left_row[last_off..last_off + 16].fill(0.0);
    right_row[last_off..last_off + 16].fill(0.0);

    let set = |row: &mut [f32], k: usize, re: f32, im: f32| {
        let off = (k >> 3) * 16 + (k & 7);
        row[off] = re;
        row[off + 8] = im;
    };
    set(left_row, 0, packed[0].re, 0.0);
    set(right_row, 0, packed[0].im, 0.0);
    set(left_row, half, packed[half].re, 0.0);
    set(right_row, half, packed[half].im, 0.0);
    for k in 1..half {
        let a = packed[k];
        let b = packed[n - k];
        set(left_row, k, 0.5 * (a.re + b.re), 0.5 * (a.im - b.im));
        set(right_row, k, 0.5 * (a.im + b.im), 0.5 * (b.re - a.re));
    }
}

/// Scalar fidelity oracle for split-complex stereo-packed spectrum packing.
pub(super) unsafe fn portable_pack_stereo_split(
    left_re: &[f32],
    left_im: &[f32],
    right_re: &[f32],
    right_im: &[f32],
    packed: &mut [Complex<f32>],
) {
    let n = packed.len();
    let half = n / 2;
    packed[0] = Complex::new(left_re[0], right_re[0]);
    packed[half] = Complex::new(left_re[half], right_re[half]);
    for k in 1..half {
        let lr = left_re[k];
        let li = left_im[k];
        let rr = right_re[k];
        let ri = right_im[k];
        packed[k] = Complex::new(lr - ri, li + rr);
        packed[n - k] = Complex::new(lr + ri, rr - li);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(index: usize, series: usize) -> Complex<f32> {
        Complex {
            re: ((index * 17 + series * 11) as f32 * 0.03125).sin(),
            im: ((index * 13 + series * 7) as f32 * 0.0625).cos(),
        }
    }

    #[test]
    fn portable_fused_stereo_matches_separate_accumulate_and_pack() {
        for &(n, count, active, head) in &[(4, 4, 3, 2), (16, 4, 4, 1), (32, 5, 3, 4)] {
            let bins = n / 2 + 1;
            let stride = split_row_stride(bins);
            let padded = bins.div_ceil(8) * 8;
            let mut lh = vec![0.0f32; count * stride];
            let mut lp = vec![0.0f32; count * stride];
            let mut rh = vec![0.0f32; count * stride];
            let mut rp = vec![0.0f32; count * stride];
            for r in 0..count {
                for b in 0..bins {
                    let off = (b >> 3) * 16 + (b & 7);
                    let lhv = value(r * 31 + b, 3);
                    let lpv = value(r * 17 + b, 7);
                    let rhv = value(r * 23 + b, 5);
                    let rpv = value(r * 19 + b, 11);
                    lh[r * stride + off] = lhv.re;
                    lh[r * stride + off + 8] = lhv.im;
                    lp[r * stride + off] = lpv.re;
                    lp[r * stride + off + 8] = lpv.im;
                    rh[r * stride + off] = rhv.re;
                    rh[r * stride + off + 8] = rhv.im;
                    rp[r * stride + off] = rpv.re;
                    rp[r * stride + off + 8] = rpv.im;
                }
            }
            let (mut lr, mut li, mut rr, mut ri) = (
                vec![0.0f32; padded],
                vec![0.0f32; padded],
                vec![0.0f32; padded],
                vec![0.0f32; padded],
            );
            ConvolutionKernel::PORTABLE
                .accumulate_split_all(&mut lr, &mut li, &lh, &lp, head, count, active, bins);
            ConvolutionKernel::PORTABLE
                .accumulate_split_all(&mut rr, &mut ri, &rh, &rp, head, count, active, bins);
            let mut expected = vec![Complex::default(); n];
            ConvolutionKernel::PORTABLE.pack_stereo_split(&lr, &li, &rr, &ri, &mut expected);
            let mut fused = vec![Complex::new(9.0, 9.0); n];
            ConvolutionKernel::PORTABLE
                .accumulate_stereo_and_pack(&lh, &lp, &rh, &rp, head, count, active, &mut fused);
            for i in 0..n {
                assert_eq!(
                    fused[i].re.to_bits(),
                    expected[i].re.to_bits(),
                    "re {n}:{i}"
                );
                assert_eq!(
                    fused[i].im.to_bits(),
                    expected[i].im.to_bits(),
                    "im {n}:{i}"
                );
            }
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[test]
    fn avx2_split_kernels_match_portable_bit_for_bit() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        let sizes: &[usize] = if cfg!(miri) {
            &[2, 4, 16, 18, 32]
        } else {
            &[2, 4, 6, 14, 16, 18, 32, 256, 4096]
        };
        for &n in sizes {
            let bins = n / 2 + 1;
            let mut packed: Vec<Complex<f32>> = (0..n).map(|i| value(i, 13)).collect();
            if n >= 6 {
                packed[0] = Complex::new(-0.0, 0.0);
                packed[1] = Complex::new(f32::INFINITY, f32::NEG_INFINITY);
                packed[n - 1] = Complex::new(-0.0, 1.5);
            }
            let stride = split_row_stride(bins);
            let (mut l_e, mut r_e) = (vec![0.0; stride], vec![0.0; stride]);
            let (mut l_a, mut r_a) = (vec![0.0; stride], vec![0.0; stride]);
            ConvolutionKernel::PORTABLE.unpack_stereo_split(&packed, &mut l_e, &mut r_e);
            x86::AVX2.unpack_stereo_split(&packed, &mut l_a, &mut r_a);
            for i in 0..bins.div_ceil(8) * 16 {
                assert_eq!(l_a[i].to_bits(), l_e[i].to_bits(), "split unpack L {n}:{i}");
                assert_eq!(r_a[i].to_bits(), r_e[i].to_bits(), "split unpack R {n}:{i}");
            }
            let (mut lr, mut li, mut rr, mut ri) = (
                vec![0.0; bins],
                vec![0.0; bins],
                vec![0.0; bins],
                vec![0.0; bins],
            );
            for k in 0..bins {
                let off = (k >> 3) * 16 + (k & 7);
                lr[k] = l_e[off];
                li[k] = l_e[off + 8];
                rr[k] = r_e[off];
                ri[k] = r_e[off + 8];
            }
            let mut out_e = vec![Complex::default(); n];
            let mut out_a = vec![Complex::default(); n];
            ConvolutionKernel::PORTABLE.pack_stereo_split(&lr, &li, &rr, &ri, &mut out_e);
            x86::AVX2.pack_stereo_split(&lr, &li, &rr, &ri, &mut out_a);
            for i in 0..n {
                assert_eq!(
                    out_a[i].re.to_bits(),
                    out_e[i].re.to_bits(),
                    "split pack re {n}:{i}"
                );
                assert_eq!(
                    out_a[i].im.to_bits(),
                    out_e[i].im.to_bits(),
                    "split pack im {n}:{i}"
                );
            }
        }

        // Accumulate split all across varied bin counts, counts, active counts (including > 128).
        let cases: &[(usize, usize, usize, usize)] = if cfg!(miri) {
            &[(17, 5, 3, 2), (33, 4, 4, 1)]
        } else {
            &[
                (129, 16, 0, 0),
                (129, 16, 1, 0),
                (129, 16, 7, 5),
                (129, 16, 16, 11),
                (2049, 3, 3, 2),
                (531, 140, 140, 37),
            ]
        };
        for &(bins, count, active, head) in cases {
            let stride = split_row_stride(bins);
            let padded = bins.div_ceil(8) * 8;
            let mut history = vec![0.0f32; count * stride];
            let mut partitions = vec![0.0f32; count * stride];
            for r in 0..count {
                for b in 0..bins {
                    let hv = value(r * 31 + b, 3);
                    let pv = value(r * 17 + b, 7);
                    let off = (b >> 3) * 16 + (b & 7);
                    history[r * stride + off] = hv.re;
                    history[r * stride + off + 8] = hv.im;
                    partitions[r * stride + off] = pv.re;
                    partitions[r * stride + off + 8] = pv.im;
                }
            }
            let (mut ar_e, mut ai_e) = (vec![1.0f32; padded], vec![1.0f32; padded]);
            let (mut ar_a, mut ai_a) = (vec![1.0f32; padded], vec![1.0f32; padded]);
            ConvolutionKernel::PORTABLE.accumulate_split_all(
                &mut ar_e,
                &mut ai_e,
                &history,
                &partitions,
                head,
                count,
                active,
                bins,
            );
            x86::AVX2.accumulate_split_all(
                &mut ar_a,
                &mut ai_a,
                &history,
                &partitions,
                head,
                count,
                active,
                bins,
            );
            for b in 0..bins {
                assert_eq!(
                    ar_a[b].to_bits(),
                    ar_e[b].to_bits(),
                    "acc re {bins}:{count}:{active}:{b}"
                );
                assert_eq!(
                    ai_a[b].to_bits(),
                    ai_e[b].to_bits(),
                    "acc im {bins}:{count}:{active}:{b}"
                );
            }
        }

        // Fused stereo accumulate + pack matches portable AND separate accumulate+pack bit-for-bit.
        let fused_cases: &[(usize, usize, usize, usize)] = if cfg!(miri) {
            &[(4, 4, 3, 2), (16, 4, 4, 1), (32, 5, 3, 4)]
        } else {
            &[
                (2, 4, 2, 1),
                (4, 4, 3, 2),
                (6, 4, 3, 2),
                (14, 5, 4, 3),
                (16, 4, 0, 0),
                (16, 4, 4, 1),
                (18, 5, 3, 2),
                (256, 16, 16, 11),
                (4096, 3, 3, 2),
            ]
        };
        for &(n, count, active, head) in fused_cases {
            let bins = n / 2 + 1;
            let stride = split_row_stride(bins);
            let padded = bins.div_ceil(8) * 8;
            let mut lh = vec![0.0f32; count * stride];
            let mut lp = vec![0.0f32; count * stride];
            let mut rh = vec![0.0f32; count * stride];
            let mut rp = vec![0.0f32; count * stride];
            for r in 0..count {
                for b in 0..bins {
                    let off = (b >> 3) * 16 + (b & 7);
                    let lhv = value(r * 31 + b, 3);
                    let lpv = value(r * 17 + b, 7);
                    let rhv = value(r * 23 + b, 5);
                    let rpv = value(r * 19 + b, 11);
                    lh[r * stride + off] = lhv.re;
                    lh[r * stride + off + 8] = lhv.im;
                    lp[r * stride + off] = lpv.re;
                    lp[r * stride + off + 8] = lpv.im;
                    rh[r * stride + off] = rhv.re;
                    rh[r * stride + off + 8] = rhv.im;
                    rp[r * stride + off] = rpv.re;
                    rp[r * stride + off + 8] = rpv.im;
                }
            }
            let (mut lr, mut li, mut rr, mut ri) = (
                vec![0.0f32; padded],
                vec![0.0f32; padded],
                vec![0.0f32; padded],
                vec![0.0f32; padded],
            );
            ConvolutionKernel::PORTABLE
                .accumulate_split_all(&mut lr, &mut li, &lh, &lp, head, count, active, bins);
            ConvolutionKernel::PORTABLE
                .accumulate_split_all(&mut rr, &mut ri, &rh, &rp, head, count, active, bins);
            let mut expected = vec![Complex::default(); n];
            ConvolutionKernel::PORTABLE.pack_stereo_split(&lr, &li, &rr, &ri, &mut expected);
            let mut port_fused = vec![Complex::new(9.0, 9.0); n];
            let mut avx2_fused = vec![Complex::new(9.0, 9.0); n];
            ConvolutionKernel::PORTABLE.accumulate_stereo_and_pack(
                &lh,
                &lp,
                &rh,
                &rp,
                head,
                count,
                active,
                &mut port_fused,
            );
            x86::AVX2.accumulate_stereo_and_pack(
                &lh,
                &lp,
                &rh,
                &rp,
                head,
                count,
                active,
                &mut avx2_fused,
            );
            for i in 0..n {
                assert_eq!(
                    port_fused[i].re.to_bits(),
                    expected[i].re.to_bits(),
                    "pf re {n}:{i}"
                );
                assert_eq!(
                    port_fused[i].im.to_bits(),
                    expected[i].im.to_bits(),
                    "pf im {n}:{i}"
                );
                assert_eq!(
                    avx2_fused[i].re.to_bits(),
                    expected[i].re.to_bits(),
                    "af re {n}:{i}"
                );
                assert_eq!(
                    avx2_fused[i].im.to_bits(),
                    expected[i].im.to_bits(),
                    "af im {n}:{i}"
                );
            }
        }
    }
}
