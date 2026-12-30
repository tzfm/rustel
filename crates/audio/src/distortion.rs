//! Waveshaping distortion: nine named algorithms, the shape amount
//! pre-warped as `expm1(distort)` and output scaled by the clamped
//! `distortvol` post-gain. The transfer function is evaluated exactly
//! once per sample with no oversampling.

/// Algorithm ids in registry order; `distorttype`
/// indexes modulo the table, exactly like `getDistortionAlgorithm`.
pub const DISTORTION_ALGORITHMS: [&str; 9] = [
    "scurve",
    "soft",
    "hard",
    "cubic",
    "diode",
    "asym",
    "fold",
    "sinefold",
    "chebyshev",
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DistortControls {
    /// Raw `distort` control value; the per-sample shape is `expm1(amount)`.
    pub amount: f32,
    /// `distortvol` clamped to a 0.001..=1 post-gain window.
    pub postgain: f32,
    /// Index into [`DISTORTION_ALGORITHMS`] (already reduced modulo 9).
    pub algorithm: u8,
}

impl DistortControls {
    /// The per-sample transfer, `postgain * algorithm(x, expm1(amount))`.
    ///
    /// The result is always finite. Several curves can overflow: `chebyshev`
    /// runs a 63-term recurrence that diverges for `|x| > 1`, and `inf - inf`
    /// there is `NaN`. One non-finite sample that reaches the orbit's
    /// feedback delay stays in the line, because `NaN * feedback` is `NaN`
    /// for any feedback. The orbit then stays silent, even after the score
    /// changes. This function returns silence for that sample instead.
    pub fn apply(&self, x: f32, shape: f32) -> f32 {
        self.curve(shape).apply(x)
    }

    /// The curve at `shape`, with its shape-only terms computed once.
    pub(crate) fn curve(&self, shape: f32) -> DistortCurve {
        let k = shape;
        let terms = match self.algorithm {
            0 => CurveTerms::Scurve,
            1 => CurveTerms::Soft,
            2 => CurveTerms::Hard,
            3 => {
                let t = squash(k.ln_1p());
                CurveTerms::Cubic {
                    t3: t / 3.0,
                    scale: 1.0 - t / 3.0,
                }
            }
            4 | 5 => {
                let g = 1.0 + 2.0 * k;
                let t = squash(k.ln_1p());
                let bias = 0.07 * t;
                let sech = 1.0 / (g * bias).cosh();
                let sech2 = sech * sech;
                if self.algorithm == 4 {
                    CurveTerms::Diode {
                        bias,
                        denom: (2.0 * g * sech2).max(1e-8),
                    }
                } else {
                    CurveTerms::Asym {
                        bias,
                        neg: soft(bias, 2.0 * k),
                        denom: (g * sech2).max(1e-8),
                    }
                }
            }
            6 => CurveTerms::Fold,
            7 => CurveTerms::Sinefold,
            _ => CurveTerms::Chebyshev {
                kl: 10.0 * k.ln_1p(),
            },
        };
        DistortCurve {
            postgain: self.postgain,
            shape,
            terms,
        }
    }

    /// Keep the static S-curve in double precision through its post-gain.
    pub(crate) fn worklet_curve(&self) -> DistortCurve {
        if self.algorithm != 0 {
            return self.curve(self.shape());
        }
        let shape = f64::from(self.amount)
            .exp_m1()
            .min(f64::from(Self::MAX_SHAPE));
        DistortCurve {
            postgain: self.postgain,
            shape: shape as f32,
            terms: CurveTerms::WorkletScurve { shape },
        }
    }

    /// The largest shape any curve here stays finite at.
    ///
    /// `expm1` overflows f32 above about 88, and every algorithm turns an
    /// infinite shape into `NaN` - `scurve` most directly, as
    /// `(inf * x) / (inf * |x|)`. The reference does this arithmetic in
    /// double, where `expm1(99)` is a perfectly finite `9.9e42` and the
    /// curve saturates into a hard square, so the fault is the narrower
    /// float rather than the value. Computing in `f64` and landing on a
    /// finite ceiling restores that: by `1e30` every curve has long since
    /// saturated, and the headroom left below f32's `3.4e38` is what keeps
    /// `(1 + k) * x` finite for a signal driven well above unity.
    const MAX_SHAPE: f32 = 1e30;

    pub fn shape(&self) -> f32 {
        Self::warp(f64::from(self.amount))
    }

    fn warp(amount: f64) -> f32 {
        let shape = amount.exp_m1();
        if shape > f64::from(Self::MAX_SHAPE) {
            Self::MAX_SHAPE
        } else if shape < f64::from(-Self::MAX_SHAPE) {
            -Self::MAX_SHAPE
        } else {
            shape as f32
        }
    }

    /// The shape for a modulated `distort`. `expm1(distort)` is recomputed
    /// per sample, so a modulator moves the amount and the curve follows -
    /// adding to the shaped value instead would bend a different function.
    pub fn shape_with(&self, added: f32) -> f32 {
        Self::warp(f64::from(self.amount) + f64::from(added))
    }

    /// Correction factor for a modulated `distortvol`, given that [`apply`]
    /// has already multiplied by the unmodulated postgain. The reference clamps
    /// the param to 0.001..=1, so the modulated value is clamped the same way
    /// before the ratio is taken.
    ///
    /// [`apply`]: Self::apply
    pub fn postgain_scale(&self, added: f32) -> f32 {
        let modulated = (self.postgain + added).clamp(0.001, 1.0);
        modulated / self.postgain
    }
}

/// One curve at one shape, ready for the sample loop. The terms that depend
/// only on the shape are already computed, so [`Self::apply`] gives the same
/// result as [`DistortControls::apply`] at that shape with less work.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DistortCurve {
    postgain: f32,
    shape: f32,
    terms: CurveTerms,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum CurveTerms {
    Scurve,
    WorkletScurve {
        shape: f64,
    },
    Soft,
    Hard,
    Cubic {
        t3: f32,
        scale: f32,
    },
    Diode {
        bias: f32,
        denom: f32,
    },
    /// `neg` is the negative branch, which does not depend on the input.
    Asym {
        bias: f32,
        neg: f32,
        denom: f32,
    },
    Fold,
    Sinefold,
    Chebyshev {
        kl: f32,
    },
}

impl DistortCurve {
    /// The per-sample transfer. Like [`DistortControls::apply`], the result
    /// is always finite.
    #[inline]
    pub(crate) fn apply(&self, x: f32) -> f32 {
        let k = self.shape;
        let y = match self.terms {
            CurveTerms::Scurve => scurve(x, k),
            CurveTerms::WorkletScurve { shape } => {
                let x = f64::from(x);
                let y = f64::from(self.postgain) * ((1.0 + shape) * x / (1.0 + shape * x.abs()));
                let y = y as f32;
                return if y.is_finite() { y } else { 0.0 };
            }
            CurveTerms::Soft => soft(x, k),
            CurveTerms::Hard => hard(x, k),
            CurveTerms::Cubic { t3, scale } => soft((x - t3 * x * x * x) / scale, k),
            CurveTerms::Diode { bias, denom } => {
                let y = soft(x + bias, 2.0 * k) - soft(-x + bias, 2.0 * k);
                soft(y / denom, k)
            }
            CurveTerms::Asym { bias, neg, denom } => {
                soft((soft(x + bias, 2.0 * k) - neg) / denom, k)
            }
            CurveTerms::Fold => fold(x, k),
            CurveTerms::Sinefold => sinefold(x, k),
            CurveTerms::Chebyshev { kl } => chebyshev(x, kl),
        };
        let y = self.postgain * y;
        if y.is_finite() { y } else { 0.0 }
    }
}

/// Proof token witnessing AVX2 support for block distortion kernels,
/// prepared once outside the audio callback via [`crate::DspDispatch`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct DistortionSimd(());

impl DistortionSimd {
    pub(crate) fn automatic() -> Option<Self> {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            static HAS_AVX2: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            (*HAS_AVX2.get_or_init(|| std::arch::is_x86_feature_detected!("avx2")))
                .then_some(Self(()))
        }
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
        {
            None
        }
    }
}

impl DistortCurve {
    /// Block-rate distortion hoisting algorithm dispatch out of the sample loop
    /// while remaining bit-identical to [`Self::apply`].
    #[inline]
    pub(crate) fn process_block(&self, samples: &mut [f32], simd: Option<DistortionSimd>) {
        let k = self.shape;
        let postgain = self.postgain;
        match self.terms {
            CurveTerms::WorkletScurve { .. } => {
                for slot in samples {
                    *slot = self.apply(*slot);
                }
            }
            CurveTerms::Scurve => {
                #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                if simd.is_some() {
                    // SAFETY: `DistortionSimd` is only constructed after AVX2 detection.
                    unsafe {
                        avx2_scurve_block(samples, k, postgain);
                    }
                    return;
                }
                #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
                let _ = simd;
                let one_plus_k = 1.0 + k;
                for slot in samples.iter_mut() {
                    let x = *slot;
                    let y = postgain * ((one_plus_k * x) / (1.0 + k * x.abs()));
                    *slot = if y.is_finite() { y } else { 0.0 };
                }
            }
            CurveTerms::Soft => {
                let one_plus_k = 1.0 + k;
                for slot in samples.iter_mut() {
                    let y = postgain * tanh(*slot * one_plus_k);
                    *slot = if y.is_finite() { y } else { 0.0 };
                }
            }
            CurveTerms::Hard => {
                #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                if simd.is_some() {
                    // SAFETY: `DistortionSimd` is only constructed after AVX2 detection.
                    unsafe {
                        avx2_hard_block(samples, k, postgain);
                    }
                    return;
                }
                let one_plus_k = 1.0 + k;
                for slot in samples.iter_mut() {
                    let y = postgain * clamp(one_plus_k * *slot, -1.0, 1.0);
                    *slot = if y.is_finite() { y } else { 0.0 };
                }
            }
            CurveTerms::Cubic { t3, scale } => {
                for slot in samples.iter_mut() {
                    let x = *slot;
                    let y = postgain * soft((x - t3 * x * x * x) / scale, k);
                    *slot = if y.is_finite() { y } else { 0.0 };
                }
            }
            CurveTerms::Diode { bias, denom } => {
                let two_k = 2.0 * k;
                for slot in samples.iter_mut() {
                    let x = *slot;
                    let inner = soft(x + bias, two_k) - soft(-x + bias, two_k);
                    let y = postgain * soft(inner / denom, k);
                    *slot = if y.is_finite() { y } else { 0.0 };
                }
            }
            CurveTerms::Asym { bias, neg, denom } => {
                let two_k = 2.0 * k;
                for slot in samples.iter_mut() {
                    let y = postgain * soft((soft(*slot + bias, two_k) - neg) / denom, k);
                    *slot = if y.is_finite() { y } else { 0.0 };
                }
            }
            CurveTerms::Fold => {
                for slot in samples.iter_mut() {
                    let y = postgain * fold(*slot, k);
                    *slot = if y.is_finite() { y } else { 0.0 };
                }
            }
            CurveTerms::Sinefold => {
                for slot in samples.iter_mut() {
                    let y = postgain * sinefold(*slot, k);
                    *slot = if y.is_finite() { y } else { 0.0 };
                }
            }
            CurveTerms::Chebyshev { kl } => {
                for slot in samples.iter_mut() {
                    let y = postgain * chebyshev(*slot, kl);
                    *slot = if y.is_finite() { y } else { 0.0 };
                }
            }
        }
    }
}

/// # Safety
///
/// Caller must establish AVX2 support.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn avx2_scurve_block(samples: &mut [f32], k: f32, postgain: f32) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::{
        _CMP_LT_OQ, _mm256_add_ps, _mm256_and_ps, _mm256_andnot_ps, _mm256_cmp_ps, _mm256_div_ps,
        _mm256_loadu_ps, _mm256_mul_ps, _mm256_set1_ps, _mm256_storeu_ps,
    };
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::{
        _CMP_LT_OQ, _mm256_add_ps, _mm256_and_ps, _mm256_andnot_ps, _mm256_cmp_ps, _mm256_div_ps,
        _mm256_loadu_ps, _mm256_mul_ps, _mm256_set1_ps, _mm256_storeu_ps,
    };
    let len = samples.len();
    let ptr = samples.as_mut_ptr();
    let mut i = 0usize;
    let one_plus_k_s = 1.0 + k;
    // SAFETY: AVX2 enabled by target_feature and `i + 8 <= len` bounds every load/store.
    unsafe {
        let one = _mm256_set1_ps(1.0);
        let k_v = _mm256_set1_ps(k);
        let one_plus_k = _mm256_set1_ps(one_plus_k_s);
        let pg = _mm256_set1_ps(postgain);
        let sign_mask = _mm256_set1_ps(-0.0);
        let inf = _mm256_set1_ps(f32::INFINITY);
        while i + 8 <= len {
            let x = _mm256_loadu_ps(ptr.add(i));
            let abs_x = _mm256_andnot_ps(sign_mask, x);
            let num = _mm256_mul_ps(one_plus_k, x);
            let den = _mm256_add_ps(one, _mm256_mul_ps(k_v, abs_x));
            let y = _mm256_mul_ps(pg, _mm256_div_ps(num, den));
            let finite = _mm256_cmp_ps::<_CMP_LT_OQ>(_mm256_andnot_ps(sign_mask, y), inf);
            _mm256_storeu_ps(ptr.add(i), _mm256_and_ps(y, finite));
            i += 8;
        }
    }
    for slot in &mut samples[i..] {
        let x = *slot;
        let y = postgain * ((one_plus_k_s * x) / (1.0 + k * x.abs()));
        *slot = if y.is_finite() { y } else { 0.0 };
    }
}

/// # Safety
///
/// Caller must establish AVX2 support.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn avx2_hard_block(samples: &mut [f32], k: f32, postgain: f32) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::{
        _CMP_LT_OQ, _mm256_and_ps, _mm256_andnot_ps, _mm256_cmp_ps, _mm256_loadu_ps, _mm256_max_ps,
        _mm256_min_ps, _mm256_mul_ps, _mm256_set1_ps, _mm256_storeu_ps,
    };
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::{
        _CMP_LT_OQ, _mm256_and_ps, _mm256_andnot_ps, _mm256_cmp_ps, _mm256_loadu_ps, _mm256_max_ps,
        _mm256_min_ps, _mm256_mul_ps, _mm256_set1_ps, _mm256_storeu_ps,
    };
    let len = samples.len();
    let ptr = samples.as_mut_ptr();
    let mut i = 0usize;
    let one_plus_k_s = 1.0 + k;
    // SAFETY: AVX2 enabled by target_feature and `i + 8 <= len` bounds every load/store.
    unsafe {
        let neg_one = _mm256_set1_ps(-1.0);
        let one = _mm256_set1_ps(1.0);
        let one_plus_k = _mm256_set1_ps(one_plus_k_s);
        let pg = _mm256_set1_ps(postgain);
        let sign_mask = _mm256_set1_ps(-0.0);
        let inf = _mm256_set1_ps(f32::INFINITY);
        while i + 8 <= len {
            let x = _mm256_loadu_ps(ptr.add(i));
            let scaled = _mm256_mul_ps(one_plus_k, x);
            // Operand order `(scaled, neg_one)` then `(.., one)` is required so
            // x86 `vmaxps`/`vminps` returns the second operand on NaN, matching
            // scalar `f32::max`/`f32::min`.
            let clamped = _mm256_min_ps(_mm256_max_ps(scaled, neg_one), one);
            let y = _mm256_mul_ps(pg, clamped);
            let finite = _mm256_cmp_ps::<_CMP_LT_OQ>(_mm256_andnot_ps(sign_mask, y), inf);
            _mm256_storeu_ps(ptr.add(i), _mm256_and_ps(y, finite));
            i += 8;
        }
    }
    for slot in &mut samples[i..] {
        let y = postgain * clamp(one_plus_k_s * *slot, -1.0, 1.0);
        *slot = if y.is_finite() { y } else { 0.0 };
    }
}

#[inline]
fn clamp(x: f32, lo: f32, hi: f32) -> f32 {
    x.max(lo).min(hi)
}

/// `__squash`: [0, inf) → [0, 1).
#[inline]
fn squash(x: f32) -> f32 {
    x / (1.0 + x)
}

/// Wrapping remainder with the sign of `m` (double-mod idiom).
#[inline]
fn js_mod(n: f32, m: f32) -> f32 {
    ((n % m) + m) % m
}

#[inline]
fn scurve(x: f32, k: f32) -> f32 {
    ((1.0 + k) * x) / (1.0 + k * x.abs())
}

#[inline]
fn soft(x: f32, k: f32) -> f32 {
    tanh(x * (1.0 + k))
}

/// `tanh` in f64, rounded once to f32. Over every input it stays within one
/// ulp of the exact value. glibc's `tanhf` is off by up to two ulps and is
/// slower, and the diode alone calls this six times per stereo sample.
#[inline]
fn tanh(x: f32) -> f32 {
    let a = f64::from(x).abs();
    let t = if a < 0.125 {
        // Taylor series. The first omitted term is below 2^-36 of the result.
        let a2 = a * a;
        a * (1.0
            + a2 * (-1.0 / 3.0 + a2 * (2.0 / 15.0 + a2 * (-17.0 / 315.0 + a2 * (62.0 / 2835.0)))))
    } else if a < 10.0 {
        let e = (2.0 * a).exp();
        (e - 1.0) / (e + 1.0)
    } else if a.is_nan() {
        return x;
    } else {
        // Past 9.02 the exact value rounds to one in f32.
        1.0
    };
    (t as f32).copysign(x)
}

#[inline]
fn hard(x: f32, k: f32) -> f32 {
    clamp((1.0 + k) * x, -1.0, 1.0)
}

#[inline]
fn fold(x: f32, k: f32) -> f32 {
    let y = (1.0 + 0.5 * k) * x;
    let window = js_mod(y + 1.0, 4.0);
    1.0 - (window - 2.0).abs()
}

#[inline]
fn sinefold(x: f32, k: f32) -> f32 {
    ((std::f32::consts::PI / 2.0) * fold(x, k)).sin()
}

/// `kl` is `10 * ln(1 + shape)`.
#[inline]
fn chebyshev(x: f32, kl: f32) -> f32 {
    let mut tnm1 = 1.0f32;
    let mut tnm2 = x;
    let mut y = 0.0f32;
    for i in 1..64 {
        if i < 2 {
            y += if i == 0 { tnm1 } else { tnm2 };
            continue;
        }
        let tn = 2.0 * x * tnm1 - tnm2;
        tnm2 = tnm1;
        tnm1 = tn;
        if i % 2 == 0 {
            y += ((1.3 * kl) / i as f32).min(2.0) * tn;
        }
    }
    soft(y, kl / 20.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `distort(99)` must give a finite sample. `expm1(99)` overflows f32 to
    /// `inf`, and `scurve(x, inf)` is `(inf * x) / (1 + inf * |x|)`: `NaN` for
    /// every input, silence included. That `NaN` stays in the orbit's
    /// feedback delay, so the orbit stays silent.
    #[test]
    fn no_amount_of_distortion_can_produce_a_sample_that_is_not_a_number() {
        for algorithm in 0..DISTORTION_ALGORITHMS.len() as u8 {
            let controls = DistortControls {
                amount: 0.0,
                postgain: 1.0,
                algorithm,
            };
            let name = DISTORTION_ALGORITHMS[usize::from(algorithm)];
            for amount in [
                0.0, 0.5, 1.0, 8.0, 20.0, 87.0, 88.0, 89.0, 99.0, 500.0, 1e6, -4.0,
            ] {
                let shaped = DistortControls { amount, ..controls };
                let shape = shaped.shape();
                assert!(
                    shape.is_finite(),
                    "{name}: distort({amount}) warped to {shape}"
                );
                // Well past unity too: a voice reaches the shaper after its
                // own gain, and `chebyshev` diverges hardest above one.
                for x in [
                    0.0, 1e-9, 0.25, -0.25, 0.999, 1.0, -1.0, 1.5, -1.5, 8.0, -8.0, 100.0,
                ] {
                    let y = shaped.apply(x, shape);
                    assert!(y.is_finite(), "{name}: distort({amount}) on {x} gave {y}");
                }
            }
        }
    }

    #[test]
    fn tanh_stays_within_one_ulp_of_the_exact_value() {
        for bits in (0..=20.0f32.to_bits()).step_by(997) {
            let x = f32::from_bits(bits);
            let exact = f64::from(x).tanh() as f32;
            let got = tanh(x);
            assert!(
                got.to_bits().abs_diff(exact.to_bits()) <= 1,
                "{x}: {got} vs {exact}"
            );
            assert_eq!(tanh(-x).to_bits(), (-got).to_bits(), "odd at {x}");
        }
        assert!(tanh(f32::NAN).is_nan());
        assert_eq!(tanh(f32::INFINITY), 1.0);
        assert_eq!(tanh(f32::NEG_INFINITY), -1.0);
        assert_eq!(tanh(-0.0).to_bits(), (-0.0f32).to_bits());
    }

    /// The browser computes this in double, where `expm1(99)` is finite and
    /// the curve saturates into a hard square. Matching that is the point of
    /// the ceiling: loud, not silent.
    #[test]
    fn an_enormous_distort_saturates_the_way_the_reference_does() {
        let controls = DistortControls {
            amount: 99.0,
            postgain: 1.0,
            algorithm: 0,
        };
        let shape = controls.shape();
        for (x, expected) in [(0.5f32, 1.0f32), (-0.5, -1.0), (0.01, 1.0)] {
            let y = controls.apply(x, shape);
            assert!(
                (y - expected).abs() < 1e-3,
                "scurve at distort(99) should square up: {x} -> {y}"
            );
        }
        assert_eq!(controls.apply(0.0, shape), 0.0, "silence stays silent");

        // And an ordinary amount is untouched by any of this.
        let gentle = DistortControls {
            amount: 2.0,
            ..controls
        };
        assert!((gentle.shape() - 2.0f32.exp_m1()).abs() < 1e-4);
    }

    #[test]
    fn block_distortion_matches_per_sample_apply_bit_for_bit() {
        let inputs = [
            -2.5f32,
            -1.0,
            -0.37,
            -0.0,
            0.0,
            0.125,
            0.99,
            3.25,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
            -1e-20,
            1e20,
            -0.75,
            0.5,
            -0.1,
            0.8,
        ];
        let algs: &[u8] = if cfg!(miri) {
            &[0, 2]
        } else {
            &[0, 1, 2, 3, 4, 5, 6, 7, 8]
        };
        let amounts: &[f32] = if cfg!(miri) {
            &[0.0, 4.0]
        } else {
            &[-0.5, 0.0, 0.3, 4.0, 99.0]
        };
        let simd = DistortionSimd::automatic();
        for &algorithm in algs {
            for &amount in amounts {
                let controls = DistortControls {
                    amount,
                    postgain: 0.85,
                    algorithm,
                };
                let curve = controls.curve(controls.shape());
                for &len in &[0usize, 1, 7, 8, 9, inputs.len()] {
                    let expected: Vec<f32> =
                        inputs[..len].iter().map(|&x| curve.apply(x)).collect();
                    for mode in [simd, None] {
                        let mut actual = inputs[..len].to_vec();
                        curve.process_block(&mut actual, mode);
                        for (i, (&e, &a)) in expected.iter().zip(&actual).enumerate() {
                            assert_eq!(
                                a.to_bits(),
                                e.to_bits(),
                                "alg={algorithm} amount={amount} len={len} idx={i} x={}",
                                inputs[i]
                            );
                        }
                    }
                }
            }
        }
    }
}
