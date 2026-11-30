//! x86 frequency-domain kernels.
//!
//! `Complex<f32>` is `repr(C)` with two adjacent `f32` fields. The AVX2
//! implementation handles four complex bins in one unaligned eight-float
//! vector. It deliberately avoids FMA so every multiply, add, and subtract
//! rounds at the same boundary as the scalar oracle.

#[cfg(target_arch = "x86")]
use std::arch::x86::{
    _mm256_add_ps, _mm256_addsub_ps, _mm256_castpd_ps, _mm256_castps_pd, _mm256_loadu_ps,
    _mm256_movehdup_ps, _mm256_moveldup_ps, _mm256_mul_ps, _mm256_permute_ps,
    _mm256_permute4x64_pd, _mm256_set1_ps, _mm256_setr_ps, _mm256_storeu_ps, _mm256_xor_ps,
};
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::{
    _mm256_add_ps, _mm256_addsub_ps, _mm256_castpd_ps, _mm256_castps_pd, _mm256_loadu_ps,
    _mm256_movehdup_ps, _mm256_moveldup_ps, _mm256_mul_ps, _mm256_permute_ps,
    _mm256_permute4x64_pd, _mm256_set1_ps, _mm256_setr_ps, _mm256_storeu_ps, _mm256_xor_ps,
};

use rustfft::num_complex::Complex;

use super::ConvolutionKernel;

const COMPLEX_PER_VECTOR: usize = 4;

pub(super) const AVX2: ConvolutionKernel = ConvolutionKernel {
    multiply_accumulate: avx2_multiply_accumulate,
    multiply_accumulate_4: avx2_multiply_accumulate_4,
    unpack_stereo: avx2_unpack_stereo,
    pack_stereo: avx2_pack_stereo,
};

/// Vectorized AVX2 stereo-packed spectrum unpack (`4` complex bins per iteration,
/// bit-identical to scalar).
///
/// # Safety
///
/// The caller must establish AVX2 support; `packed.len()` must be even (`2 * half`)
/// and both output slices must have length `>= half + 1`.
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
