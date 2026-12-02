//! x86 frequency-domain kernels.
//!
//! `Complex<f32>` is `repr(C)` with two adjacent `f32` fields. The AVX2
//! implementation handles four complex bins in one unaligned eight-float
//! vector. It deliberately avoids FMA so every multiply, add, and subtract
//! rounds at the same boundary as the scalar oracle.

#[cfg(target_arch = "x86")]
use std::arch::x86::{
    _mm256_add_ps, _mm256_castpd_ps, _mm256_castps_pd, _mm256_loadu_ps, _mm256_mul_ps,
    _mm256_permute4x64_pd, _mm256_set1_ps, _mm256_setzero_ps, _mm256_shuffle_ps, _mm256_storeu_ps,
    _mm256_sub_ps, _mm256_unpackhi_ps, _mm256_unpacklo_ps,
};
#[cfg(all(test, target_arch = "x86"))]
use std::arch::x86::{
    _mm256_addsub_ps, _mm256_movehdup_ps, _mm256_moveldup_ps, _mm256_permute_ps, _mm256_setr_ps,
    _mm256_xor_ps,
};
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::{
    _mm256_add_ps, _mm256_castpd_ps, _mm256_castps_pd, _mm256_loadu_ps, _mm256_mul_ps,
    _mm256_permute4x64_pd, _mm256_set1_ps, _mm256_setzero_ps, _mm256_shuffle_ps, _mm256_storeu_ps,
    _mm256_sub_ps, _mm256_unpackhi_ps, _mm256_unpacklo_ps,
};
#[cfg(all(test, target_arch = "x86_64"))]
use std::arch::x86_64::{
    _mm256_addsub_ps, _mm256_movehdup_ps, _mm256_moveldup_ps, _mm256_permute_ps, _mm256_setr_ps,
    _mm256_xor_ps,
};

use rustfft::num_complex::Complex;

use super::{ConvolutionKernel, STEREO_FUSED_MAX_LAGS, split_row_stride};

#[cfg(test)]
const COMPLEX_PER_VECTOR: usize = 4;

pub(super) const AVX2: ConvolutionKernel = ConvolutionKernel {
    #[cfg(test)]
    multiply_accumulate: avx2_multiply_accumulate,
    #[cfg(test)]
    multiply_accumulate_4: avx2_multiply_accumulate_4,
    #[cfg(test)]
    unpack_stereo: avx2_unpack_stereo,
    #[cfg(test)]
    pack_stereo: avx2_pack_stereo,
    accumulate_split_all: avx2_accumulate_split_all,
    accumulate_stereo_and_pack: avx2_accumulate_stereo_and_pack,
    unpack_stereo_split: avx2_unpack_stereo_split,
    pack_stereo_split: avx2_pack_stereo_split,
};

/// Vectorized AVX2 stereo-packed spectrum unpack (`4` complex bins per iteration,
/// bit-identical to scalar).
///
/// # Safety
///
/// The caller must establish AVX2 support; `packed.len()` must be even (`2 * half`)
/// and both output slices must have length `>= half + 1`.
#[cfg(test)]
#[target_feature(enable = "avx2")]
unsafe fn avx2_unpack_stereo(
    packed: &[Complex<f32>],
    left_out: &mut [Complex<f32>],
    right_out: &mut [Complex<f32>],
) {
    const {
        assert!(std::mem::size_of::<Complex<f32>>() == 2 * std::mem::size_of::<f32>());
    }
    let n = packed.len();
    let half = n / 2;
    left_out[0] = Complex::new(packed[0].re, 0.0);
    right_out[0] = Complex::new(packed[0].im, 0.0);
    left_out[half] = Complex::new(packed[half].re, 0.0);
    right_out[half] = Complex::new(packed[half].im, 0.0);

    let p_ptr = packed.as_ptr().cast::<f32>();
    let l_ptr = left_out.as_mut_ptr().cast::<f32>();
    let r_ptr = right_out.as_mut_ptr().cast::<f32>();
    let mut k = 1usize;
    // SAFETY: AVX2 enabled; `k + 4 <= half` bounds `[k..k+4]` and `[n-k-3..=n-k]`.
    unsafe {
        let half_v = _mm256_set1_ps(0.5);
        let neg_odd = _mm256_setr_ps(0.0, -0.0, 0.0, -0.0, 0.0, -0.0, 0.0, -0.0);
        while k + 4 <= half {
            let a = _mm256_loadu_ps(p_ptr.add(k * 2));
            let b_raw = _mm256_loadu_ps(p_ptr.add((n - k - 3) * 2));
            let b = _mm256_castpd_ps(_mm256_permute4x64_pd::<0x1B>(_mm256_castps_pd(b_raw)));
            let left = _mm256_mul_ps(half_v, _mm256_add_ps(a, _mm256_xor_ps(b, neg_odd)));
            let a_sw = _mm256_permute_ps::<0b1011_0001>(a);
            let b_sw = _mm256_permute_ps::<0b1011_0001>(b);
            let right = _mm256_mul_ps(half_v, _mm256_add_ps(b_sw, _mm256_xor_ps(a_sw, neg_odd)));
            _mm256_storeu_ps(l_ptr.add(k * 2), left);
            _mm256_storeu_ps(r_ptr.add(k * 2), right);
            k += 4;
        }
    }
    while k < half {
        let a = packed[k];
        let b = packed[n - k];
        left_out[k] = Complex::new(0.5 * (a.re + b.re), 0.5 * (a.im - b.im));
        right_out[k] = Complex::new(0.5 * (a.im + b.im), 0.5 * (b.re - a.re));
        k += 1;
    }
}

/// Vectorized AVX2 stereo-packed spectrum pack (`4` complex bins per iteration,
/// bit-identical to scalar).
///
/// # Safety
///
/// The caller must establish AVX2 support; `packed.len()` must be even (`2 * half`)
/// and both input slices must have length `>= half + 1`.
#[cfg(test)]
#[target_feature(enable = "avx2")]
unsafe fn avx2_pack_stereo(
    left_in: &[Complex<f32>],
    right_in: &[Complex<f32>],
    packed: &mut [Complex<f32>],
) {
    const {
        assert!(std::mem::size_of::<Complex<f32>>() == 2 * std::mem::size_of::<f32>());
    }
    let n = packed.len();
    let half = n / 2;
    packed[0] = Complex::new(left_in[0].re, right_in[0].re);
    packed[half] = Complex::new(left_in[half].re, right_in[half].re);

    let l_ptr = left_in.as_ptr().cast::<f32>();
    let r_ptr = right_in.as_ptr().cast::<f32>();
    let p_ptr = packed.as_mut_ptr().cast::<f32>();
    let mut k = 1usize;
    // SAFETY: AVX2 enabled; `k + 4 <= half` bounds `[k..k+4]` and `[n-k-3..=n-k]`.
    unsafe {
        let neg_odd = _mm256_setr_ps(0.0, -0.0, 0.0, -0.0, 0.0, -0.0, 0.0, -0.0);
        while k + 4 <= half {
            let l = _mm256_loadu_ps(l_ptr.add(k * 2));
            let r = _mm256_loadu_ps(r_ptr.add(k * 2));
            let r_sw = _mm256_permute_ps::<0b1011_0001>(r);
            let fwd = _mm256_addsub_ps(l, r_sw);
            let bwd = _mm256_add_ps(_mm256_xor_ps(l, neg_odd), r_sw);
            let bwd_rev = _mm256_castpd_ps(_mm256_permute4x64_pd::<0x1B>(_mm256_castps_pd(bwd)));
            _mm256_storeu_ps(p_ptr.add(k * 2), fwd);
            _mm256_storeu_ps(p_ptr.add((n - k - 3) * 2), bwd_rev);
            k += 4;
        }
    }
    while k < half {
        let l = left_in[k];
        let r = right_in[k];
        packed[k] = Complex::new(l.re - r.im, l.im + r.re);
        packed[n - k] = Complex::new(l.re + r.im, r.re - l.im);
        k += 1;
    }
}

/// # Safety
///
/// The caller must establish AVX2 support before invoking this function.
#[cfg(test)]
#[target_feature(enable = "avx2")]
unsafe fn avx2_multiply_accumulate_4(
    accumulator: &mut [Complex<f32>],
    spectra: [&[Complex<f32>]; 4],
    partitions: [&[Complex<f32>]; 4],
) {
    const { assert!(std::mem::size_of::<Complex<f32>>() == 2 * std::mem::size_of::<f32>()) };

    let mut len = accumulator.len();
    for s in spectra {
        len = len.min(s.len());
    }
    for p in partitions {
        len = len.min(p.len());
    }

    let acc_ptr = accumulator.as_mut_ptr().cast::<f32>();
    let sp0 = spectra[0].as_ptr().cast::<f32>();
    let sp1 = spectra[1].as_ptr().cast::<f32>();
    let sp2 = spectra[2].as_ptr().cast::<f32>();
    let sp3 = spectra[3].as_ptr().cast::<f32>();
    let pp0 = partitions[0].as_ptr().cast::<f32>();
    let pp1 = partitions[1].as_ptr().cast::<f32>();
    let pp2 = partitions[2].as_ptr().cast::<f32>();
    let pp3 = partitions[3].as_ptr().cast::<f32>();

    let mut index = 0usize;
    let unrolled8 = len & !7;
    let unrolled4 = len & !3;

    macro_rules! cmac_step {
        ($acc:ident, $sp:expr, $pp:expr, $off:expr) => {{
            let left = _mm256_loadu_ps($sp.add($off));
            let right = _mm256_loadu_ps($pp.add($off));
            let left_real = _mm256_moveldup_ps(left);
            let left_imag = _mm256_movehdup_ps(left);
            let right_swapped = _mm256_permute_ps::<0b1011_0001>(right);
            let real_products = _mm256_mul_ps(left_real, right);
            let imag_products = _mm256_mul_ps(left_imag, right_swapped);
            let product = _mm256_addsub_ps(real_products, imag_products);
            $acc = _mm256_add_ps($acc, product);
        }};
    }

    while index < unrolled8 {
        let f0 = index * 2;
        let f1 = f0 + 8;
        // SAFETY: `index + 8 <= len` bounds every load/store across all slices.
        unsafe {
            let mut acc0 = _mm256_loadu_ps(acc_ptr.add(f0));
            let mut acc1 = _mm256_loadu_ps(acc_ptr.add(f1));

            cmac_step!(acc0, sp0, pp0, f0);
            cmac_step!(acc1, sp0, pp0, f1);
            cmac_step!(acc0, sp1, pp1, f0);
            cmac_step!(acc1, sp1, pp1, f1);
            cmac_step!(acc0, sp2, pp2, f0);
            cmac_step!(acc1, sp2, pp2, f1);
            cmac_step!(acc0, sp3, pp3, f0);
            cmac_step!(acc1, sp3, pp3, f1);

            _mm256_storeu_ps(acc_ptr.add(f0), acc0);
            _mm256_storeu_ps(acc_ptr.add(f1), acc1);
        }
        index += 8;
    }

    while index < unrolled4 {
        let f0 = index * 2;
        // SAFETY: `index + 4 <= len` bounds every load/store across all slices.
        unsafe {
            let mut acc0 = _mm256_loadu_ps(acc_ptr.add(f0));
            cmac_step!(acc0, sp0, pp0, f0);
            cmac_step!(acc0, sp1, pp1, f0);
            cmac_step!(acc0, sp2, pp2, f0);
            cmac_step!(acc0, sp3, pp3, f0);
            _mm256_storeu_ps(acc_ptr.add(f0), acc0);
        }
        index += 4;
    }

    for i in index..len {
        let mut acc = accumulator[i];
        acc += spectra[0][i] * partitions[0][i];
        acc += spectra[1][i] * partitions[1][i];
        acc += spectra[2][i] * partitions[2][i];
        acc += spectra[3][i] * partitions[3][i];
        accumulator[i] = acc;
    }
}

/// # Safety
///
/// The caller must establish AVX2 support before invoking this function.
#[cfg(test)]
#[target_feature(enable = "avx2")]
unsafe fn avx2_multiply_accumulate(
    accumulator: &mut [Complex<f32>],
    spectrum: &[Complex<f32>],
    partition: &[Complex<f32>],
) {
    const { assert!(std::mem::size_of::<Complex<f32>>() == 2 * std::mem::size_of::<f32>()) };

    let len = accumulator.len().min(spectrum.len()).min(partition.len());
    let vectorized_len = len - len % COMPLEX_PER_VECTOR;
    let mut index = 0;

    while index < vectorized_len {
        let float_index = index * 2;
        // SAFETY: `index..index + 4` is within all three slices. A
        // `Complex<f32>` is two adjacent floats, and unaligned loads and
        // stores impose no stronger alignment requirement.
        unsafe {
            let left = _mm256_loadu_ps(spectrum.as_ptr().cast::<f32>().add(float_index));
            let right = _mm256_loadu_ps(partition.as_ptr().cast::<f32>().add(float_index));
            let current = _mm256_loadu_ps(accumulator.as_ptr().cast::<f32>().add(float_index));

            let left_real = _mm256_moveldup_ps(left);
            let left_imag = _mm256_movehdup_ps(left);
            let right_swapped = _mm256_permute_ps::<0b1011_0001>(right);
            let real_products = _mm256_mul_ps(left_real, right);
            let imag_products = _mm256_mul_ps(left_imag, right_swapped);
            let product = _mm256_addsub_ps(real_products, imag_products);
            let result = _mm256_add_ps(current, product);

            _mm256_storeu_ps(
                accumulator.as_mut_ptr().cast::<f32>().add(float_index),
                result,
            );
        }
        index += COMPLEX_PER_VECTOR;
    }

    for ((slot, left), right) in accumulator[index..len]
        .iter_mut()
        .zip(&spectrum[index..len])
        .zip(&partition[index..len])
    {
        *slot += left * right;
    }
}

/// Single-pass AVX2 split-complex multiply-accumulate across all `active` lags.
///
/// Precomputes row base pointers once outside the bin loop (avoiding hardware
/// modulo divisions per bin tile) and keeps real/imaginary accumulators in YMM
/// registers across every active lag without FMA so every operation rounds
/// identically to the scalar oracle.
///
/// # Safety
///
/// The caller must establish AVX2 support and uphold the slice length
/// preconditions checked by [`ConvolutionKernel::accumulate_split_all`].
#[allow(clippy::too_many_arguments)]
#[target_feature(enable = "avx2")]
unsafe fn avx2_accumulate_split_all(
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
    if active == 0 {
        acc_re[..blocks8 * 8].fill(0.0);
        acc_im[..blocks8 * 8].fill(0.0);
        return;
    }
    const MAX_STACK_LAGS: usize = 128;
    const BLK_TILE: usize = 32;
    let row_stride = split_row_stride(bins);
    let h_base = history.as_ptr();
    let p_base = partitions.as_ptr();
    let acc_re_ptr = acc_re.as_mut_ptr();
    let acc_im_ptr = acc_im.as_mut_ptr();

    let mut lag_start = 0usize;
    while lag_start < active {
        let chunk_lags = (active - lag_start).min(MAX_STACK_LAGS);
        let first_chunk = lag_start == 0;
        let mut h_ptrs = [const { std::mem::MaybeUninit::<*const f32>::uninit() }; MAX_STACK_LAGS];
        let mut p_ptrs = [const { std::mem::MaybeUninit::<*const f32>::uninit() }; MAX_STACK_LAGS];
        for k in 0..chunk_lags {
            let lag = lag_start + k;
            let slot = (head + count - lag) % count;
            // SAFETY: `slot < count` and `lag < active <= count`, and callers
            // validate `history.len() >= count * row_stride` and
            // `partitions.len() >= count * row_stride`.
            unsafe {
                h_ptrs[k].write(h_base.add(slot * row_stride));
                p_ptrs[k].write(p_base.add(lag * row_stride));
            }
        }

        let mut blk_base = 0usize;
        while blk_base < blocks8 {
            let blk_end = (blk_base + BLK_TILE).min(blocks8);
            let mut blk = blk_base;
            // SAFETY: AVX2 enabled; each block `blk < blocks8` has 16 floats
            // `[re0..re7, im0..im7]` in every row and 8 floats in `acc_re`/`acc_im`.
            unsafe {
                while blk + 2 <= blk_end {
                    let off0 = blk * 16;
                    let off1 = off0 + 16;
                    let aoff0 = blk * 8;
                    let aoff1 = aoff0 + 8;
                    let (mut ar0, mut ai0, mut ar1, mut ai1) = if first_chunk {
                        (
                            _mm256_setzero_ps(),
                            _mm256_setzero_ps(),
                            _mm256_setzero_ps(),
                            _mm256_setzero_ps(),
                        )
                    } else {
                        (
                            _mm256_loadu_ps(acc_re_ptr.add(aoff0)),
                            _mm256_loadu_ps(acc_im_ptr.add(aoff0)),
                            _mm256_loadu_ps(acc_re_ptr.add(aoff1)),
                            _mm256_loadu_ps(acc_im_ptr.add(aoff1)),
                        )
                    };
                    for k in 0..chunk_lags {
                        let hp = h_ptrs.get_unchecked(k).assume_init();
                        let pp = p_ptrs.get_unchecked(k).assume_init();

                        let hr0 = _mm256_loadu_ps(hp.add(off0));
                        let hi0 = _mm256_loadu_ps(hp.add(off0 + 8));
                        let pr0 = _mm256_loadu_ps(pp.add(off0));
                        let pi0 = _mm256_loadu_ps(pp.add(off0 + 8));
                        let re0 = _mm256_sub_ps(_mm256_mul_ps(hr0, pr0), _mm256_mul_ps(hi0, pi0));
                        let im0 = _mm256_add_ps(_mm256_mul_ps(hr0, pi0), _mm256_mul_ps(hi0, pr0));
                        ar0 = _mm256_add_ps(ar0, re0);
                        ai0 = _mm256_add_ps(ai0, im0);

                        let hr1 = _mm256_loadu_ps(hp.add(off1));
                        let hi1 = _mm256_loadu_ps(hp.add(off1 + 8));
                        let pr1 = _mm256_loadu_ps(pp.add(off1));
                        let pi1 = _mm256_loadu_ps(pp.add(off1 + 8));
                        let re1 = _mm256_sub_ps(_mm256_mul_ps(hr1, pr1), _mm256_mul_ps(hi1, pi1));
                        let im1 = _mm256_add_ps(_mm256_mul_ps(hr1, pi1), _mm256_mul_ps(hi1, pr1));
                        ar1 = _mm256_add_ps(ar1, re1);
                        ai1 = _mm256_add_ps(ai1, im1);
                    }
                    _mm256_storeu_ps(acc_re_ptr.add(aoff0), ar0);
                    _mm256_storeu_ps(acc_im_ptr.add(aoff0), ai0);
                    _mm256_storeu_ps(acc_re_ptr.add(aoff1), ar1);
                    _mm256_storeu_ps(acc_im_ptr.add(aoff1), ai1);
                    blk += 2;
                }
                while blk < blk_end {
                    let off0 = blk * 16;
                    let aoff0 = blk * 8;
                    let (mut ar0, mut ai0) = if first_chunk {
                        (_mm256_setzero_ps(), _mm256_setzero_ps())
                    } else {
                        (
                            _mm256_loadu_ps(acc_re_ptr.add(aoff0)),
                            _mm256_loadu_ps(acc_im_ptr.add(aoff0)),
                        )
                    };
                    for k in 0..chunk_lags {
                        let hp = h_ptrs.get_unchecked(k).assume_init();
                        let pp = p_ptrs.get_unchecked(k).assume_init();
                        let hr0 = _mm256_loadu_ps(hp.add(off0));
                        let hi0 = _mm256_loadu_ps(hp.add(off0 + 8));
                        let pr0 = _mm256_loadu_ps(pp.add(off0));
                        let pi0 = _mm256_loadu_ps(pp.add(off0 + 8));
                        let re0 = _mm256_sub_ps(_mm256_mul_ps(hr0, pr0), _mm256_mul_ps(hi0, pi0));
                        let im0 = _mm256_add_ps(_mm256_mul_ps(hr0, pi0), _mm256_mul_ps(hi0, pr0));
                        ar0 = _mm256_add_ps(ar0, re0);
                        ai0 = _mm256_add_ps(ai0, im0);
                    }
                    _mm256_storeu_ps(acc_re_ptr.add(aoff0), ar0);
                    _mm256_storeu_ps(acc_im_ptr.add(aoff0), ai0);
                    blk += 1;
                }
            }
            blk_base = blk_end;
        }
        lag_start += chunk_lags;
    }
}

/// Fused AVX2 stereo split-complex accumulation and packing directly into
/// `packed` (`Y_L + i * Y_R`), avoiding intermediate `acc_re`/`acc_im` writes
/// and reads while keeping 4 independent accumulator chains (`lr, li, rr, ri`)
/// in YMM registers without FMA.
///
/// # Safety
///
/// The caller must establish AVX2 support and uphold the slice length and
/// `active <= STEREO_FUSED_MAX_LAGS` preconditions checked by
/// [`ConvolutionKernel::accumulate_stereo_and_pack`].
#[allow(clippy::too_many_arguments)]
#[target_feature(enable = "avx2")]
unsafe fn avx2_accumulate_stereo_and_pack(
    left_history: &[f32],
    left_partitions: &[f32],
    right_history: &[f32],
    right_partitions: &[f32],
    head: usize,
    count: usize,
    active: usize,
    packed: &mut [Complex<f32>],
) {
    const {
        assert!(std::mem::size_of::<Complex<f32>>() == 2 * std::mem::size_of::<f32>());
    }
    let n = packed.len();
    let half = n / 2;
    let bins = half + 1;
    if active == 0 {
        packed.fill(Complex::default());
        return;
    }
    let blocks8 = bins.div_ceil(8);
    let row_stride = split_row_stride(bins);
    let lh_base = left_history.as_ptr();
    let lp_base = left_partitions.as_ptr();
    let rh_base = right_history.as_ptr();
    let rp_base = right_partitions.as_ptr();
    let p_ptr = packed.as_mut_ptr().cast::<f32>();

    let mut lh_ptrs =
        [const { std::mem::MaybeUninit::<*const f32>::uninit() }; STEREO_FUSED_MAX_LAGS];
    let mut lp_ptrs =
        [const { std::mem::MaybeUninit::<*const f32>::uninit() }; STEREO_FUSED_MAX_LAGS];
    let mut rh_ptrs =
        [const { std::mem::MaybeUninit::<*const f32>::uninit() }; STEREO_FUSED_MAX_LAGS];
    let mut rp_ptrs =
        [const { std::mem::MaybeUninit::<*const f32>::uninit() }; STEREO_FUSED_MAX_LAGS];
    for lag in 0..active {
        let slot = (head + count - lag) % count;
        let h_off = slot * row_stride;
        let p_off = lag * row_stride;
        // SAFETY: `slot < count`, `lag < active <= count`, and callers assert
        // all four buffers have length `>= count * row_stride`.
        unsafe {
            lh_ptrs[lag].write(lh_base.add(h_off));
            lp_ptrs[lag].write(lp_base.add(p_off));
            rh_ptrs[lag].write(rh_base.add(h_off));
            rp_ptrs[lag].write(rp_base.add(p_off));
        }
    }

    macro_rules! accum_block {
        ($off:expr) => {{
            let mut lr = _mm256_setzero_ps();
            let mut li = _mm256_setzero_ps();
            let mut rr = _mm256_setzero_ps();
            let mut ri = _mm256_setzero_ps();
            for lag in 0..active {
                let lhp = lh_ptrs.get_unchecked(lag).assume_init();
                let lpp = lp_ptrs.get_unchecked(lag).assume_init();
                let rhp = rh_ptrs.get_unchecked(lag).assume_init();
                let rpp = rp_ptrs.get_unchecked(lag).assume_init();

                let lhr = _mm256_loadu_ps(lhp.add($off));
                let lhi = _mm256_loadu_ps(lhp.add($off + 8));
                let lpr = _mm256_loadu_ps(lpp.add($off));
                let lpi = _mm256_loadu_ps(lpp.add($off + 8));
                let lre = _mm256_sub_ps(_mm256_mul_ps(lhr, lpr), _mm256_mul_ps(lhi, lpi));
                let lim = _mm256_add_ps(_mm256_mul_ps(lhr, lpi), _mm256_mul_ps(lhi, lpr));
                lr = _mm256_add_ps(lr, lre);
                li = _mm256_add_ps(li, lim);

                let rhr = _mm256_loadu_ps(rhp.add($off));
                let rhi = _mm256_loadu_ps(rhp.add($off + 8));
                let rpr = _mm256_loadu_ps(rpp.add($off));
                let rpi = _mm256_loadu_ps(rpp.add($off + 8));
                let rre = _mm256_sub_ps(_mm256_mul_ps(rhr, rpr), _mm256_mul_ps(rhi, rpi));
                let rim = _mm256_add_ps(_mm256_mul_ps(rhr, rpi), _mm256_mul_ps(rhi, rpr));
                rr = _mm256_add_ps(rr, rre);
                ri = _mm256_add_ps(ri, rim);
            }
            (lr, li, rr, ri)
        }};
    }

    // Block 0 (bins 0..min(8, bins)).
    let mut lr_b = [0.0f32; 8];
    let mut li_b = [0.0f32; 8];
    let mut rr_b = [0.0f32; 8];
    let mut ri_b = [0.0f32; 8];
    // SAFETY: AVX2 enabled; block 0 is always in bounds (`bins >= 2`).
    unsafe {
        let (lr, li, rr, ri) = accum_block!(0);
        _mm256_storeu_ps(lr_b.as_mut_ptr(), lr);
        _mm256_storeu_ps(li_b.as_mut_ptr(), li);
        _mm256_storeu_ps(rr_b.as_mut_ptr(), rr);
        _mm256_storeu_ps(ri_b.as_mut_ptr(), ri);
    }
    packed[0] = Complex::new(lr_b[0], rr_b[0]);
    for k in 1..half.min(8) {
        packed[k] = Complex::new(lr_b[k] - ri_b[k], li_b[k] + rr_b[k]);
        packed[n - k] = Complex::new(lr_b[k] + ri_b[k], rr_b[k] - li_b[k]);
    }
    if half < 8 {
        packed[half] = Complex::new(lr_b[half], rr_b[half]);
        return;
    }

    // Interior aligned 8-bin blocks `blk = 1..(half / 8)` pack directly in registers.
    let full_blocks = half / 8;
    // SAFETY: AVX2 enabled; for every `blk in 1..full_blocks`, `k = blk * 8`
    // satisfies `8 <= k` and `k + 8 <= half`, bounding both `[k..k+8]` and
    // `[n-k-7..=n-k]` inside `packed` and `blk * 16 + 16 <= row_stride`.
    unsafe {
        for blk in 1..full_blocks {
            let off = blk * 16;
            let k = blk * 8;
            let (lr, li, rr, ri) = accum_block!(off);

            let fwd_re = _mm256_sub_ps(lr, ri);
            let fwd_im = _mm256_add_ps(li, rr);
            let bwd_re = _mm256_add_ps(lr, ri);
            let bwd_im = _mm256_sub_ps(rr, li);

            let fwd_re_p =
                _mm256_castpd_ps(_mm256_permute4x64_pd::<0xD8>(_mm256_castps_pd(fwd_re)));
            let fwd_im_p =
                _mm256_castpd_ps(_mm256_permute4x64_pd::<0xD8>(_mm256_castps_pd(fwd_im)));
            let fwd_lo = _mm256_unpacklo_ps(fwd_re_p, fwd_im_p);
            let fwd_hi = _mm256_unpackhi_ps(fwd_re_p, fwd_im_p);
            _mm256_storeu_ps(p_ptr.add(k * 2), fwd_lo);
            _mm256_storeu_ps(p_ptr.add((k + 4) * 2), fwd_hi);

            let bwd_re_p =
                _mm256_castpd_ps(_mm256_permute4x64_pd::<0xD8>(_mm256_castps_pd(bwd_re)));
            let bwd_im_p =
                _mm256_castpd_ps(_mm256_permute4x64_pd::<0xD8>(_mm256_castps_pd(bwd_im)));
            let bwd_lo = _mm256_unpacklo_ps(bwd_re_p, bwd_im_p);
            let bwd_hi = _mm256_unpackhi_ps(bwd_re_p, bwd_im_p);
            let bwd_lo_rev =
                _mm256_castpd_ps(_mm256_permute4x64_pd::<0x1B>(_mm256_castps_pd(bwd_lo)));
            let bwd_hi_rev =
                _mm256_castpd_ps(_mm256_permute4x64_pd::<0x1B>(_mm256_castps_pd(bwd_hi)));
            _mm256_storeu_ps(p_ptr.add((n - k - 3) * 2), bwd_lo_rev);
            _mm256_storeu_ps(p_ptr.add((n - k - 7) * 2), bwd_hi_rev);
        }
    }

    // Trailing partial block(s) containing any remainder interior bins and Nyquist `half`.
    for blk in full_blocks..blocks8 {
        let off = blk * 16;
        // SAFETY: AVX2 enabled; `blk < blocks8` bounds `off + 16 <= row_stride`.
        unsafe {
            let (lr, li, rr, ri) = accum_block!(off);
            _mm256_storeu_ps(lr_b.as_mut_ptr(), lr);
            _mm256_storeu_ps(li_b.as_mut_ptr(), li);
            _mm256_storeu_ps(rr_b.as_mut_ptr(), rr);
            _mm256_storeu_ps(ri_b.as_mut_ptr(), ri);
        }
        let base = blk * 8;
        for lane in 0..8 {
            let k = base + lane;
            if k < half {
                packed[k] = Complex::new(lr_b[lane] - ri_b[lane], li_b[lane] + rr_b[lane]);
                packed[n - k] = Complex::new(lr_b[lane] + ri_b[lane], rr_b[lane] - li_b[lane]);
            } else if k == half {
                packed[half] = Complex::new(lr_b[lane], rr_b[lane]);
                return;
            } else {
                return;
            }
        }
    }
}

/// Vectorized AVX2 stereo-packed spectrum unpack directly into interleaved-8
/// split-complex half-spectrum rows (`8` complex bins per iteration, bit-identical
/// to scalar).
///
/// # Safety
///
/// The caller must establish AVX2 support and uphold the slice length
/// preconditions checked by [`ConvolutionKernel::unpack_stereo_split`].
#[target_feature(enable = "avx2")]
unsafe fn avx2_unpack_stereo_split(
    packed: &[Complex<f32>],
    left_row: &mut [f32],
    right_row: &mut [f32],
) {
    const {
        assert!(std::mem::size_of::<Complex<f32>>() == 2 * std::mem::size_of::<f32>());
    }
    let n = packed.len();
    let half = n / 2;
    let bins = half + 1;
    let blocks8 = bins.div_ceil(8);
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

    // Block 0 interior bins (1..min(8, half)) via scalar, then every aligned
    // 8-bin block `k = 8, 16, ...` lands directly on a 16-float split block.
    let first_vec = half.min(8);
    for k in 1..first_vec {
        let a = packed[k];
        let b = packed[n - k];
        set(left_row, k, 0.5 * (a.re + b.re), 0.5 * (a.im - b.im));
        set(right_row, k, 0.5 * (a.im + b.im), 0.5 * (b.re - a.re));
    }

    let p_ptr = packed.as_ptr().cast::<f32>();
    let l_ptr = left_row.as_mut_ptr();
    let r_ptr = right_row.as_mut_ptr();
    let mut k = 8usize;
    // SAFETY: AVX2 enabled; `k` is a multiple of 8 with `k + 8 <= half`,
    // bounding `[k..k+8]`, `[n-k-7..=n-k]`, and split block `[k*2..k*2+16]`.
    unsafe {
        let half_v = _mm256_set1_ps(0.5);
        while k + 8 <= half {
            let a0 = _mm256_loadu_ps(p_ptr.add(k * 2));
            let a1 = _mm256_loadu_ps(p_ptr.add((k + 4) * 2));
            let a_re = _mm256_castpd_ps(_mm256_permute4x64_pd::<0xD8>(_mm256_castps_pd(
                _mm256_shuffle_ps::<0x88>(a0, a1),
            )));
            let a_im = _mm256_castpd_ps(_mm256_permute4x64_pd::<0xD8>(_mm256_castps_pd(
                _mm256_shuffle_ps::<0xDD>(a0, a1),
            )));

            let b_hi = _mm256_loadu_ps(p_ptr.add((n - k - 3) * 2));
            let b_lo = _mm256_loadu_ps(p_ptr.add((n - k - 7) * 2));
            let b0 = _mm256_castpd_ps(_mm256_permute4x64_pd::<0x1B>(_mm256_castps_pd(b_hi)));
            let b1 = _mm256_castpd_ps(_mm256_permute4x64_pd::<0x1B>(_mm256_castps_pd(b_lo)));
            let b_re = _mm256_castpd_ps(_mm256_permute4x64_pd::<0xD8>(_mm256_castps_pd(
                _mm256_shuffle_ps::<0x88>(b0, b1),
            )));
            let b_im = _mm256_castpd_ps(_mm256_permute4x64_pd::<0xD8>(_mm256_castps_pd(
                _mm256_shuffle_ps::<0xDD>(b0, b1),
            )));

            let l_re = _mm256_mul_ps(half_v, _mm256_add_ps(a_re, b_re));
            let l_im = _mm256_mul_ps(half_v, _mm256_sub_ps(a_im, b_im));
            let r_re = _mm256_mul_ps(half_v, _mm256_add_ps(a_im, b_im));
            let r_im = _mm256_mul_ps(half_v, _mm256_sub_ps(b_re, a_re));

            let dst = k * 2;
            _mm256_storeu_ps(l_ptr.add(dst), l_re);
            _mm256_storeu_ps(l_ptr.add(dst + 8), l_im);
            _mm256_storeu_ps(r_ptr.add(dst), r_re);
            _mm256_storeu_ps(r_ptr.add(dst + 8), r_im);
            k += 8;
        }
    }
    while k < half {
        let a = packed[k];
        let b = packed[n - k];
        set(left_row, k, 0.5 * (a.re + b.re), 0.5 * (a.im - b.im));
        set(right_row, k, 0.5 * (a.im + b.im), 0.5 * (b.re - a.re));
        k += 1;
    }
}

/// Vectorized AVX2 split-complex stereo spectrum pack (`8` complex bins per
/// iteration, bit-identical to scalar).
///
/// # Safety
///
/// The caller must establish AVX2 support and uphold the slice length
/// preconditions checked by [`ConvolutionKernel::pack_stereo_split`].
#[target_feature(enable = "avx2")]
unsafe fn avx2_pack_stereo_split(
    left_re: &[f32],
    left_im: &[f32],
    right_re: &[f32],
    right_im: &[f32],
    packed: &mut [Complex<f32>],
) {
    const {
        assert!(std::mem::size_of::<Complex<f32>>() == 2 * std::mem::size_of::<f32>());
    }
    let n = packed.len();
    let half = n / 2;
    packed[0] = Complex::new(left_re[0], right_re[0]);
    packed[half] = Complex::new(left_re[half], right_re[half]);

    let lr_ptr = left_re.as_ptr();
    let li_ptr = left_im.as_ptr();
    let rr_ptr = right_re.as_ptr();
    let ri_ptr = right_im.as_ptr();
    let p_ptr = packed.as_mut_ptr().cast::<f32>();
    let mut k = 1usize;
    // SAFETY: AVX2 enabled; `k + 8 <= half` bounds `[k..k+8]` and `[n-k-7..=n-k]`.
    unsafe {
        while k + 8 <= half {
            let lr = _mm256_loadu_ps(lr_ptr.add(k));
            let li = _mm256_loadu_ps(li_ptr.add(k));
            let rr = _mm256_loadu_ps(rr_ptr.add(k));
            let ri = _mm256_loadu_ps(ri_ptr.add(k));

            let fwd_re = _mm256_sub_ps(lr, ri);
            let fwd_im = _mm256_add_ps(li, rr);
            let bwd_re = _mm256_add_ps(lr, ri);
            let bwd_im = _mm256_sub_ps(rr, li);

            let fwd_re_p =
                _mm256_castpd_ps(_mm256_permute4x64_pd::<0xD8>(_mm256_castps_pd(fwd_re)));
            let fwd_im_p =
                _mm256_castpd_ps(_mm256_permute4x64_pd::<0xD8>(_mm256_castps_pd(fwd_im)));
            let fwd_lo = _mm256_unpacklo_ps(fwd_re_p, fwd_im_p);
            let fwd_hi = _mm256_unpackhi_ps(fwd_re_p, fwd_im_p);
            _mm256_storeu_ps(p_ptr.add(k * 2), fwd_lo);
            _mm256_storeu_ps(p_ptr.add((k + 4) * 2), fwd_hi);

            let bwd_re_p =
                _mm256_castpd_ps(_mm256_permute4x64_pd::<0xD8>(_mm256_castps_pd(bwd_re)));
            let bwd_im_p =
                _mm256_castpd_ps(_mm256_permute4x64_pd::<0xD8>(_mm256_castps_pd(bwd_im)));
            let bwd_lo = _mm256_unpacklo_ps(bwd_re_p, bwd_im_p);
            let bwd_hi = _mm256_unpackhi_ps(bwd_re_p, bwd_im_p);
            let bwd_lo_rev =
                _mm256_castpd_ps(_mm256_permute4x64_pd::<0x1B>(_mm256_castps_pd(bwd_lo)));
            let bwd_hi_rev =
                _mm256_castpd_ps(_mm256_permute4x64_pd::<0x1B>(_mm256_castps_pd(bwd_hi)));
            _mm256_storeu_ps(p_ptr.add((n - k - 3) * 2), bwd_lo_rev);
            _mm256_storeu_ps(p_ptr.add((n - k - 7) * 2), bwd_hi_rev);
            k += 8;
        }
    }
    while k < half {
        let lr = left_re[k];
        let li = left_im[k];
        let rr = right_re[k];
        let ri = right_im[k];
        packed[k] = Complex::new(lr - ri, li + rr);
        packed[n - k] = Complex::new(lr + ri, rr - li);
        k += 1;
    }
}
