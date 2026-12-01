//! Prepared kernels for static supersaw lanes.
//!
//! CPU selection happens while the backend is initialized. Portable machines
//! retain the original inline scalar loop; only a proven accelerated
//! implementation crosses this boundary in the audio callback.

use std::sync::OnceLock;

#[cfg(target_arch = "aarch64")]
mod aarch64;
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
mod wasm;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod x86;

type RenderStaticLanes = unsafe fn(&mut [f32], &[f32], usize, f32, f32, (f32, f32)) -> (f32, f32);
type RenderStaticBlock =
    unsafe fn(&mut [f32], &[f32], usize, f32, f32, (f32, f32), &mut [f32], &mut [f32]);

/// Static supersaw-lane implementation available to this binary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum SupersawKernelKind {
    /// Inline scalar implementation available on every supported target.
    Portable,
    /// Eight-lane supersaw evaluation using x86 AVX2 instructions.
    Avx2,
    /// Four-lane supersaw evaluation using aarch64 NEON instructions.
    Neon,
    /// Four-lane supersaw evaluation using WebAssembly SIMD128 instructions.
    WasmSimd128,
}

impl SupersawKernelKind {
    /// Whether this binary contains the implementation.
    pub const fn compiled(self) -> bool {
        match self {
            Self::Portable => true,
            Self::Avx2 => cfg!(any(target_arch = "x86", target_arch = "x86_64")),
            Self::Neon => cfg!(target_arch = "aarch64"),
            Self::WasmSimd128 => cfg!(all(target_arch = "wasm32", target_feature = "simd128")),
        }
    }
}

/// Implementation selected once for newly initialized scalar backends.
pub fn selected_supersaw_kernel_kind() -> SupersawKernelKind {
    *automatic_kind()
}

/// A target-feature implementation selected before the sample loop.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StaticSupersawKernel {
    pub(crate) kind: SupersawKernelKind,
    render: RenderStaticLanes,
    render_block: RenderStaticBlock,
    minimum_lanes: usize,
    minimum_block_lanes: usize,
}

impl StaticSupersawKernel {
    /// Choose the best implementation while the backend is initialized,
    /// before its audio callback can run.
    pub(crate) fn automatic() -> Option<Self> {
        match selected_supersaw_kernel_kind() {
            SupersawKernelKind::Portable => None,
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            SupersawKernelKind::Avx2 => Some(x86::AVX2),
            #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
            SupersawKernelKind::Avx2 => unreachable!("AVX2 is not selectable on this target"),
            #[cfg(target_arch = "aarch64")]
            SupersawKernelKind::Neon => Some(aarch64::NEON),
            #[cfg(not(target_arch = "aarch64"))]
            SupersawKernelKind::Neon => unreachable!("NEON is not selectable on this target"),
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            SupersawKernelKind::WasmSimd128 => Some(wasm::WASM_SIMD128),
            #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
            SupersawKernelKind::WasmSimd128 => {
                unreachable!("WASM SIMD128 is not selectable on this target")
            }
        }
    }

    /// The single-frame kernels become worthwhile at one full vector. Smaller
    /// stacks keep the original scalar source loop.
    pub(crate) const fn supports(self, lanes: usize) -> bool {
        lanes >= self.minimum_lanes
    }

    /// Block-rate kernels hoist per-lane step and BLEP constants across the
    /// block, making them worthwhile at smaller stacks too.
    pub(crate) const fn supports_block(self, lanes: usize) -> bool {
        lanes >= self.minimum_block_lanes
    }

    /// # Safety
    ///
    /// This kernel may be called only after construction by [`Self::automatic`].
    /// `count` must be within both slices, and the ratios must be the finite,
    /// nondecreasing values prepared for a supersaw voice.
    #[inline]
    pub(crate) unsafe fn render(
        self,
        phases: &mut [f32],
        detune_ratios: &[f32],
        count: usize,
        frequency_hz: f32,
        sample_rate: f32,
        pan_gains: (f32, f32),
    ) -> (f32, f32) {
        debug_assert!(
            count >= self.minimum_lanes && count <= phases.len() && count <= detune_ratios.len()
        );
        // SAFETY: construction established the target feature and the caller
        // supplies the prepared supersaw arrays described above.
        unsafe {
            (self.render)(
                phases,
                detune_ratios,
                count,
                frequency_hz,
                sample_rate,
                pan_gains,
            )
        }
    }

    /// # Safety
    ///
    /// Same safety invariants as [`Self::render`], plus `out_l.len() == out_r.len()`.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn render_block(
        self,
        phases: &mut [f32],
        detune_ratios: &[f32],
        count: usize,
        frequency_hz: f32,
        sample_rate: f32,
        pan_gains: (f32, f32),
        out_l: &mut [f32],
        out_r: &mut [f32],
    ) {
        debug_assert!(
            count >= self.minimum_block_lanes
                && count <= phases.len()
                && count <= detune_ratios.len()
                && out_l.len() == out_r.len()
        );
        // SAFETY: construction established the target feature and bounds.
        unsafe {
            (self.render_block)(
                phases,
                detune_ratios,
                count,
                frequency_hz,
                sample_rate,
                pan_gains,
                out_l,
                out_r,
            )
        }
    }
}

/// Scalar block-rate static supersaw renderer hoisting per-lane step math out
/// of the inner sample loop while matching [`crate::scalar::render_static_supersaw_lanes`]
/// bit-for-bit.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_static_supersaw_block_scalar(
    phases: &mut [f32],
    detune_ratios: &[f32],
    count: usize,
    frequency_hz: f32,
    sample_rate: f32,
    (gain_l, gain_r): (f32, f32),
    out_l: &mut [f32],
    out_r: &mut [f32],
) {
    let frames = out_l.len().min(out_r.len());
    if frames == 0 || count == 0 {
        return;
    }
    let maximum_frequency = frequency_hz * detune_ratios[count - 1];
    let minimum_frequency = frequency_hz * detune_ratios[0];
    if !(sample_rate.is_finite()
        && sample_rate > 0.0
        && minimum_frequency.is_finite()
        && minimum_frequency > 0.0
        && maximum_frequency.is_finite()
        && maximum_frequency < sample_rate)
    {
        for k in 0..frames {
            let (l, r) = crate::scalar::render_static_supersaw_lanes(
                phases,
                detune_ratios,
                count,
                frequency_hz,
                sample_rate,
                (gain_l, gain_r),
            );
            out_l[k] = l;
            out_r[k] = r;
        }
        return;
    }

    out_l[..frames].fill(0.0);
    out_r[..frames].fill(0.0);
    let (mut gl, mut gr) = (gain_l, gain_r);
    for (phase_slot, &ratio) in phases.iter_mut().zip(detune_ratios).take(count) {
        let dt = crate::scalar::saw_step(frequency_hz * ratio / sample_rate);
        let blep_dt = dt.min(1.0 - dt);
        let mut p = *phase_slot;
        if blep_dt <= 0.0 {
            for (ol, or) in out_l[..frames].iter_mut().zip(&mut out_r[..frames]) {
                let value = 2.0 * p - 1.0;
                *ol += value * gl;
                *or += value * gr;
                let adv = p + dt;
                p = if adv > 1.0 { adv - 1.0 } else { adv };
            }
        } else {
            let invdt = 1.0 / blep_dt;
            let hi = 1.0 - blep_dt;
            for (ol, or) in out_l[..frames].iter_mut().zip(&mut out_r[..frames]) {
                let v = 2.0 * p - 1.0;
                let blep = if p < blep_dt {
                    let u = p * invdt;
                    2.0 * u - u * u - 1.0
                } else if p > hi {
                    let u = (p - 1.0) * invdt;
                    u * u + 2.0 * u + 1.0
                } else {
                    0.0
                };
                let value = v - blep;
                *ol += value * gl;
                *or += value * gr;
                let adv = p + dt;
                p = if adv > 1.0 { adv - 1.0 } else { adv };
            }
        }
        *phase_slot = p;
        std::mem::swap(&mut gl, &mut gr);
    }
}

fn automatic_kind() -> &'static SupersawKernelKind {
    static SELECTION: OnceLock<SupersawKernelKind> = OnceLock::new();
    SELECTION.get_or_init(detect_best_kernel)
}

fn detect_best_kernel() -> SupersawKernelKind {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if std::arch::is_x86_feature_detected!("avx2") {
        return SupersawKernelKind::Avx2;
    }

    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("neon") {
        return SupersawKernelKind::Neon;
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        return SupersawKernelKind::WasmSimd128;
    }

    #[allow(unreachable_code)]
    SupersawKernelKind::Portable
}
