//! Prepared frequency-domain convolution kernels.
//!
//! Selection happens while a convolver is built. The audio callback invokes
//! the stored function directly and never performs CPU-feature detection.

use std::sync::OnceLock;

use rustfft::num_complex::Complex;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
mod wasm;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod x86;

type MultiplyAccumulate = unsafe fn(&mut [Complex<f32>], &[Complex<f32>], &[Complex<f32>]);
type MultiplyAccumulate4 =
    unsafe fn(&mut [Complex<f32>], [&[Complex<f32>]; 4], [&[Complex<f32>]; 4]);
type UnpackStereo = unsafe fn(&[Complex<f32>], &mut [Complex<f32>], &mut [Complex<f32>]);
type PackStereo = unsafe fn(&[Complex<f32>], &[Complex<f32>], &mut [Complex<f32>]);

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
    multiply_accumulate: MultiplyAccumulate,
    multiply_accumulate_4: MultiplyAccumulate4,
    unpack_stereo: UnpackStereo,
    pack_stereo: PackStereo,
}

impl ConvolutionKernel {
    /// Portable reference implementation available on every target.
    pub(crate) const PORTABLE: Self = Self {
        multiply_accumulate: portable_multiply_accumulate,
        multiply_accumulate_4: portable_multiply_accumulate_4,
        unpack_stereo: portable_unpack_stereo,
        pack_stereo: portable_pack_stereo,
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
            ConvolutionKernelKind::WasmSimd128 => wasm::WASM_SIMD128,
            #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
            ConvolutionKernelKind::WasmSimd128 => {
                unreachable!("WASM SIMD128 is not selectable on this target")
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn same_implementation(self, other: Self) -> bool {
        std::ptr::fn_addr_eq(self.multiply_accumulate, other.multiply_accumulate)
    }

    #[inline]
    pub(crate) fn multiply_accumulate(
        self,
        accumulator: &mut [Complex<f32>],
        spectrum: &[Complex<f32>],
        partition: &[Complex<f32>],
    ) {
        debug_assert_eq!(accumulator.len(), spectrum.len());
        debug_assert_eq!(accumulator.len(), partition.len());
        // SAFETY: kernels stored in this type are either portable or selected
        // only after their target features have been detected. Implementations
        // retain the portable zip semantics for unequal slices.
        unsafe { (self.multiply_accumulate)(accumulator, spectrum, partition) };
    }

    /// Accumulate four `(spectrum, partition)` pairs into `accumulator` in exact
    /// pair order `0, 1, 2, 3`, keeping accumulator bins in registers across all
    /// four products.
    #[inline]
    pub(crate) fn multiply_accumulate_4(
        self,
        accumulator: &mut [Complex<f32>],
        spectra: [&[Complex<f32>]; 4],
        partitions: [&[Complex<f32>]; 4],
    ) {
        debug_assert!(spectra.iter().all(|s| s.len() == accumulator.len()));
        debug_assert!(partitions.iter().all(|p| p.len() == accumulator.len()));
        // SAFETY: kernels stored in this type are either portable or selected
        // only after their target features have been detected.
        unsafe { (self.multiply_accumulate_4)(accumulator, spectra, partitions) };
    }

    /// Separate `FFT(x_L + i * x_R)` into the lower Hermitian half-spectra
    /// (`N / 2 + 1` bins) of two real signals `x_L` and `x_R`.
    #[inline]
    pub(crate) fn unpack_stereo(
        self,
        packed: &[Complex<f32>],
        left_out: &mut [Complex<f32>],
        right_out: &mut [Complex<f32>],
    ) {
        let half = packed.len() / 2;
        assert!(
            packed.len() >= 2 && packed.len().is_multiple_of(2),
            "packed spectrum length must be even and >= 2, got {}",
            packed.len()
        );
        assert!(
            left_out.len() > half && right_out.len() > half,
            "output half-spectra need at least {} bins",
            half + 1
        );
        // SAFETY: kernels stored in this type are either portable or selected
        // only after their target features have been detected; slice lengths
        // are asserted above.
        unsafe { (self.unpack_stereo)(packed, left_out, right_out) };
    }

    /// Pack two Hermitian half-spectra `Y_L` and `Y_R` (`N / 2 + 1` bins each)
    /// into one full `N`-bin spectrum `Y_L + i * Y_R`.
    #[inline]
    pub(crate) fn pack_stereo(
        self,
        left_in: &[Complex<f32>],
        right_in: &[Complex<f32>],
        packed: &mut [Complex<f32>],
    ) {
        let half = packed.len() / 2;
        assert!(
            packed.len() >= 2 && packed.len().is_multiple_of(2),
            "packed spectrum length must be even and >= 2, got {}",
            packed.len()
        );
        assert!(
            left_in.len() > half && right_in.len() > half,
            "input half-spectra need at least {} bins",
            half + 1
        );
        // SAFETY: kernels stored in this type are either portable or selected
        // only after their target features have been detected; slice lengths
        // are asserted above.
        unsafe { (self.pack_stereo)(left_in, right_in, packed) };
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

/// Scalar fidelity oracle for every architecture-specific implementation.
unsafe fn portable_multiply_accumulate(
    accumulator: &mut [Complex<f32>],
    spectrum: &[Complex<f32>],
    partition: &[Complex<f32>],
) {
    for ((accumulator, spectrum), partition) in accumulator.iter_mut().zip(spectrum).zip(partition)
    {
        *accumulator += spectrum * partition;
    }
}

/// Scalar fidelity oracle for four-partition register-blocked accumulation.
unsafe fn portable_multiply_accumulate_4(
    accumulator: &mut [Complex<f32>],
    spectra: [&[Complex<f32>]; 4],
    partitions: [&[Complex<f32>]; 4],
) {
    let mut len = accumulator.len();
    for s in spectra {
        len = len.min(s.len());
    }
    for p in partitions {
        len = len.min(p.len());
    }
    for i in 0..len {
        let mut acc = accumulator[i];
        acc += spectra[0][i] * partitions[0][i];
        acc += spectra[1][i] * partitions[1][i];
        acc += spectra[2][i] * partitions[2][i];
        acc += spectra[3][i] * partitions[3][i];
        accumulator[i] = acc;
    }
}

/// Scalar fidelity oracle for stereo-packed spectrum unpacking.
pub(super) unsafe fn portable_unpack_stereo(
    packed: &[Complex<f32>],
    left_out: &mut [Complex<f32>],
    right_out: &mut [Complex<f32>],
) {
    let n = packed.len();
    let half = n / 2;
    left_out[0] = Complex::new(packed[0].re, 0.0);
    right_out[0] = Complex::new(packed[0].im, 0.0);
    left_out[half] = Complex::new(packed[half].re, 0.0);
    right_out[half] = Complex::new(packed[half].im, 0.0);
    for k in 1..half {
        let a = packed[k];
        let b = packed[n - k];
        left_out[k] = Complex::new(0.5 * (a.re + b.re), 0.5 * (a.im - b.im));
        right_out[k] = Complex::new(0.5 * (a.im + b.im), 0.5 * (b.re - a.re));
    }
}

/// Scalar fidelity oracle for stereo-packed spectrum packing.
pub(super) unsafe fn portable_pack_stereo(
    left_in: &[Complex<f32>],
    right_in: &[Complex<f32>],
    packed: &mut [Complex<f32>],
) {
    let n = packed.len();
    let half = n / 2;
    packed[0] = Complex::new(left_in[0].re, right_in[0].re);
    packed[half] = Complex::new(left_in[half].re, right_in[half].re);
    for k in 1..half {
        let l = left_in[k];
        let r = right_in[k];
        packed[k] = Complex::new(l.re - r.im, l.im + r.re);
        packed[n - k] = Complex::new(l.re + r.im, r.re - l.im);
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
    fn portable_kernel_matches_the_scalar_expression_for_varied_lengths() {
        assert_kernel_matches_scalar(ConvolutionKernel::PORTABLE);
    }

    fn assert_kernel_matches_scalar(kernel: ConvolutionKernel) {
        for len in [0, 1, 2, 3, 4, 7, 8, 15, 16, 255, 256, 4096] {
            for offset in 0..4 {
                let accumulator = (0..len + offset)
                    .map(|index| value(index, 1))
                    .collect::<Vec<_>>();
                let spectrum = (0..len + offset)
                    .map(|index| value(index, 2))
                    .collect::<Vec<_>>();
                let partition = (0..len + offset)
                    .map(|index| value(index, 3))
                    .collect::<Vec<_>>();
                let mut expected = accumulator[offset..].to_vec();
                for ((slot, left), right) in expected
                    .iter_mut()
                    .zip(&spectrum[offset..])
                    .zip(&partition[offset..])
                {
                    *slot += left * right;
                }

                let mut actual = accumulator;
                kernel.multiply_accumulate(
                    &mut actual[offset..],
                    &spectrum[offset..],
                    &partition[offset..],
                );

                for (index, (actual, expected)) in
                    actual[offset..].iter().zip(&expected).enumerate()
                {
                    assert_eq!(
                        actual.re.to_bits(),
                        expected.re.to_bits(),
                        "real {len}:{offset}:{index}"
                    );
                    assert_eq!(
                        actual.im.to_bits(),
                        expected.im.to_bits(),
                        "imag {len}:{offset}:{index}"
                    );
                }
            }
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[test]
    fn avx2_kernel_matches_the_scalar_expression_bit_for_bit() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        assert_kernel_matches_scalar(x86::AVX2);
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[test]
    fn avx2_kernel_4_matches_four_scalar_accumulations_bit_for_bit() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        let lengths: &[usize] = if cfg!(miri) {
            &[0, 1, 3, 4, 7, 8, 13]
        } else {
            &[0, 1, 2, 3, 4, 7, 8, 9, 15, 16, 129, 2049]
        };
        for &len in lengths {
            let acc_init: Vec<Complex<f32>> = (0..len).map(|i| value(i, 1)).collect();
            let s: [Vec<Complex<f32>>; 4] =
                std::array::from_fn(|k| (0..len).map(|i| value(i, 2 + k)).collect());
            let p: [Vec<Complex<f32>>; 4] =
                std::array::from_fn(|k| (0..len).map(|i| value(i, 10 + k)).collect());
            let mut expected = acc_init.clone();
            for k in 0..4 {
                ConvolutionKernel::PORTABLE.multiply_accumulate(&mut expected, &s[k], &p[k]);
            }
            let mut actual = acc_init;
            x86::AVX2.multiply_accumulate_4(
                &mut actual,
                [&s[0], &s[1], &s[2], &s[3]],
                [&p[0], &p[1], &p[2], &p[3]],
            );
            for (i, (a, e)) in actual.iter().zip(&expected).enumerate() {
                assert_eq!(a.re.to_bits(), e.re.to_bits(), "re {len}:{i}");
                assert_eq!(a.im.to_bits(), e.im.to_bits(), "im {len}:{i}");
            }
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[test]
    fn avx2_kernel_matches_scalar_special_float_behavior() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }

        let tiny = f32::from_bits(1);
        let mut actual = vec![
            Complex::new(0.0, -0.0),
            Complex::new(tiny, -tiny),
            Complex::new(f32::MIN_POSITIVE, -f32::MIN_POSITIVE),
            Complex::new(f32::MAX, -f32::MAX),
            Complex::new(f32::INFINITY, f32::NEG_INFINITY),
            Complex::new(f32::NAN, 1.0),
            Complex::new(-1.0, f32::NAN),
            Complex::new(0.5, -0.25),
        ];
        let spectrum = [
            Complex::new(-0.0, 0.0),
            Complex::new(-tiny, tiny),
            Complex::new(0.5, -0.25),
            Complex::new(2.0, -2.0),
            Complex::new(0.0, 1.0),
            Complex::new(2.0, 3.0),
            Complex::new(4.0, 5.0),
            Complex::new(f32::INFINITY, 0.0),
        ];
        let partition = [
            Complex::new(1.0, -1.0),
            Complex::new(tiny, tiny),
            Complex::new(-0.0, 0.0),
            Complex::new(0.5, 0.5),
            Complex::new(f32::INFINITY, 0.0),
            Complex::new(7.0, 11.0),
            Complex::new(13.0, 17.0),
            Complex::new(0.0, 1.0),
        ];
        let mut expected = actual.clone();
        for ((slot, left), right) in expected.iter_mut().zip(&spectrum).zip(&partition) {
            *slot += left * right;
        }

        x86::AVX2.multiply_accumulate(&mut actual, &spectrum, &partition);
        for (index, (actual, expected)) in actual.iter().zip(&expected).enumerate() {
            for (part, actual, expected) in [
                ("real", actual.re, expected.re),
                ("imaginary", actual.im, expected.im),
            ] {
                if expected.is_nan() {
                    assert!(actual.is_nan(), "{part} component {index}");
                } else {
                    assert_eq!(
                        actual.to_bits(),
                        expected.to_bits(),
                        "{part} component {index}"
                    );
                }
            }
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[test]
    fn avx2_stereo_pack_unpack_matches_portable_bit_for_bit() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        let sizes: &[usize] = if cfg!(miri) {
            &[2, 4, 6, 8, 10, 12, 16]
        } else {
            &[2, 4, 6, 8, 10, 12, 14, 16, 32, 256]
        };
        for &n in sizes {
            let bins = n / 2 + 1;
            let mut packed: Vec<Complex<f32>> = (0..n).map(|i| value(i, 11)).collect();
            if n >= 6 {
                packed[0] = Complex::new(-0.0, 0.0);
                packed[1] = Complex::new(f32::INFINITY, f32::NEG_INFINITY);
                packed[n - 1] = Complex::new(-0.0, 1.5);
            }
            let mut l_e = vec![Complex::default(); bins];
            let mut r_e = vec![Complex::default(); bins];
            let mut l_a = vec![Complex::default(); bins];
            let mut r_a = vec![Complex::default(); bins];
            ConvolutionKernel::PORTABLE.unpack_stereo(&packed, &mut l_e, &mut r_e);
            x86::AVX2.unpack_stereo(&packed, &mut l_a, &mut r_a);
            for i in 0..bins {
                assert_eq!(
                    l_a[i].re.to_bits(),
                    l_e[i].re.to_bits(),
                    "unpack lr {n}:{i}"
                );
                assert_eq!(
                    l_a[i].im.to_bits(),
                    l_e[i].im.to_bits(),
                    "unpack li {n}:{i}"
                );
                assert_eq!(
                    r_a[i].re.to_bits(),
                    r_e[i].re.to_bits(),
                    "unpack rr {n}:{i}"
                );
                assert_eq!(
                    r_a[i].im.to_bits(),
                    r_e[i].im.to_bits(),
                    "unpack ri {n}:{i}"
                );
            }
            let mut out_e = vec![Complex::default(); n];
            let mut out_a = vec![Complex::default(); n];
            ConvolutionKernel::PORTABLE.pack_stereo(&l_e, &r_e, &mut out_e);
            x86::AVX2.pack_stereo(&l_a, &r_a, &mut out_a);
            for i in 0..n {
                assert_eq!(
                    out_a[i].re.to_bits(),
                    out_e[i].re.to_bits(),
                    "pack re {n}:{i}"
                );
                assert_eq!(
                    out_a[i].im.to_bits(),
                    out_e[i].im.to_bits(),
                    "pack im {n}:{i}"
                );
            }
        }
    }
}
