//! WebAssembly SIMD128 frequency-domain convolution kernel.
//!
//! `Complex<f32>` is `repr(C)` with two adjacent `f32` fields. Each `v128`
//! vector holds two complex bins and uses IEEE-754 multiply/add/xor without
//! FMA so every operation rounds identically to the scalar oracle.

#[cfg(test)]
use std::arch::wasm32::{
    f32x4_add, f32x4_mul, i32x4_shuffle, u32x4, v128, v128_load, v128_store, v128_xor,
};

#[cfg(test)]
use rustfft::num_complex::Complex;

use super::{
    ConvolutionKernel, portable_accumulate_split_all, portable_accumulate_stereo_and_pack,
    portable_pack_stereo_split, portable_unpack_stereo_split,
};
#[cfg(test)]
use super::{portable_pack_stereo, portable_unpack_stereo};

#[cfg(test)]
const COMPLEX_PER_VECTOR: usize = 2;

pub(super) const WASM_SIMD128: ConvolutionKernel = ConvolutionKernel {
    #[cfg(test)]
    multiply_accumulate: wasm_simd128_multiply_accumulate,
    #[cfg(test)]
    multiply_accumulate_4: wasm_simd128_multiply_accumulate_4,
    #[cfg(test)]
    unpack_stereo: portable_unpack_stereo,
    #[cfg(test)]
    pack_stereo: portable_pack_stereo,
    accumulate_split_all: portable_accumulate_split_all,
    accumulate_stereo_and_pack: portable_accumulate_stereo_and_pack,
    unpack_stereo_split: portable_unpack_stereo_split,
    pack_stereo_split: portable_pack_stereo_split,
};

/// # Safety
///
/// The caller must compile with WebAssembly `simd128` enabled.
#[cfg(test)]
unsafe fn wasm_simd128_multiply_accumulate_4(
    accumulator: &mut [Complex<f32>],
    spectra: [&[Complex<f32>]; 4],
    partitions: [&[Complex<f32>]; 4],
) {
    let len = accumulator
        .len()
        .min(spectra[0].len())
        .min(spectra[1].len())
        .min(spectra[2].len())
        .min(spectra[3].len())
        .min(partitions[0].len())
        .min(partitions[1].len())
        .min(partitions[2].len())
        .min(partitions[3].len());
    let acc = &mut accumulator[..len];
    for k in 0..4 {
        // SAFETY: target feature verified by caller.
        unsafe { wasm_simd128_multiply_accumulate(acc, &spectra[k][..len], &partitions[k][..len]) };
    }
}

/// # Safety
///
/// The caller must compile with WebAssembly `simd128` enabled.
#[cfg(test)]
unsafe fn wasm_simd128_multiply_accumulate(
    accumulator: &mut [Complex<f32>],
    spectrum: &[Complex<f32>],
    partition: &[Complex<f32>],
) {
    const { assert!(std::mem::size_of::<Complex<f32>>() == 2 * std::mem::size_of::<f32>()) };

    let len = accumulator.len().min(spectrum.len()).min(partition.len());
    let mut index = 0;
    let unrolled_len = len & !3;
    let vectorized_len = len & !1;
    let neg_even = u32x4(0x8000_0000, 0, 0x8000_0000, 0);

    let acc_ptr = accumulator.as_mut_ptr().cast::<f32>();
    let spec_ptr = spectrum.as_ptr().cast::<f32>();
    let part_ptr = partition.as_ptr().cast::<f32>();

    while index < unrolled_len {
        let f0 = index * 2;
        let f1 = f0 + 4;
        // SAFETY: `index..index + 4` is within all three slices, and `v128_load` /
        // `v128_store` perform unaligned 128-bit memory accesses in WebAssembly.
        unsafe {
            let l0 = v128_load(spec_ptr.add(f0).cast::<v128>());
            let r0 = v128_load(part_ptr.add(f0).cast::<v128>());
            let a0 = v128_load(acc_ptr.add(f0).cast::<v128>());

            let l1 = v128_load(spec_ptr.add(f1).cast::<v128>());
            let r1 = v128_load(part_ptr.add(f1).cast::<v128>());
            let a1 = v128_load(acc_ptr.add(f1).cast::<v128>());

            let l0_re = i32x4_shuffle::<0, 0, 2, 2>(l0, l0);
            let l0_im = i32x4_shuffle::<1, 1, 3, 3>(l0, l0);
            let r0_sw = i32x4_shuffle::<1, 0, 3, 2>(r0, r0);
            let p0_re = f32x4_mul(l0_re, r0);
            let p0_im = v128_xor(f32x4_mul(l0_im, r0_sw), neg_even);
            let res0 = f32x4_add(a0, f32x4_add(p0_re, p0_im));

            let l1_re = i32x4_shuffle::<0, 0, 2, 2>(l1, l1);
            let l1_im = i32x4_shuffle::<1, 1, 3, 3>(l1, l1);
            let r1_sw = i32x4_shuffle::<1, 0, 3, 2>(r1, r1);
            let p1_re = f32x4_mul(l1_re, r1);
            let p1_im = v128_xor(f32x4_mul(l1_im, r1_sw), neg_even);
            let res1 = f32x4_add(a1, f32x4_add(p1_re, p1_im));

            v128_store(acc_ptr.add(f0).cast::<v128>(), res0);
            v128_store(acc_ptr.add(f1).cast::<v128>(), res1);
        }
        index += COMPLEX_PER_VECTOR * 2;
    }

    while index < vectorized_len {
        let f0 = index * 2;
        // SAFETY: `index..index + 2` is within all three slices.
        unsafe {
            let l0 = v128_load(spec_ptr.add(f0).cast::<v128>());
            let r0 = v128_load(part_ptr.add(f0).cast::<v128>());
            let a0 = v128_load(acc_ptr.add(f0).cast::<v128>());

            let l0_re = i32x4_shuffle::<0, 0, 2, 2>(l0, l0);
            let l0_im = i32x4_shuffle::<1, 1, 3, 3>(l0, l0);
            let r0_sw = i32x4_shuffle::<1, 0, 3, 2>(r0, r0);
            let p0_re = f32x4_mul(l0_re, r0);
            let p0_im = v128_xor(f32x4_mul(l0_im, r0_sw), neg_even);
            let res0 = f32x4_add(a0, f32x4_add(p0_re, p0_im));

            v128_store(acc_ptr.add(f0).cast::<v128>(), res0);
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
