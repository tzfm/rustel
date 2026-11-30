//! Prepared kernels for batched static `f64` biquad processing.
//!
//! Processes four independent Direct Form 1 `f64` biquad channels simultaneously
//! in one 256-bit AVX2 vector, preserving full double-precision filter state
//! without FMA.

#[cfg(all(target_arch = "x86_64", not(miri)))]
mod x86;

/// Coefficients and delay state of one static `f64` Direct Form 1 biquad lane.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(all(target_arch = "x86_64", not(miri))), allow(dead_code))]
pub(crate) struct BiquadLane {
    pub(crate) b0: f64,
    pub(crate) b1: f64,
    pub(crate) b2: f64,
    pub(crate) a1: f64,
    pub(crate) a2: f64,
    pub(crate) x1: f64,
    pub(crate) x2: f64,
    pub(crate) y1: f64,
    pub(crate) y2: f64,
}

type ProcessStaticX8 = unsafe fn(&mut [BiquadLane; 8], [&mut [f32]; 8], usize);
type ProcessStaticX4 = unsafe fn(&mut [BiquadLane; 4], [&mut [f32]; 4], usize);
type ProcessStaticX2 = unsafe fn(&mut [BiquadLane; 2], [&mut [f32]; 2], usize);

/// Target-feature kernel for batched `f64` biquad filtering.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BiquadKernel {
    process_static_x8: ProcessStaticX8,
    process_static_x4: ProcessStaticX4,
    process_static_x2: ProcessStaticX2,
}

impl BiquadKernel {
    /// Select the fastest supported batched biquad kernel for this CPU.
    ///
    /// Gated to `x86_64` outside Miri to match hardware FTZ+DAZ availability in
    /// `ScalarBackend::process_segment` and `Biquad::process_block_static_ftz`.
    pub(crate) fn automatic() -> Option<Self> {
        #[cfg(all(target_arch = "x86_64", not(miri)))]
        if std::arch::is_x86_feature_detected!("avx2") {
            return Some(x86::AVX2);
        }
        None
    }

    /// Process `frames` samples across eight independent static biquad channels,
    /// interleaving two 4-wide `f64` DF1 chains when all eight share coefficients.
    ///
    /// # Safety
    ///
    /// Every buffer in `bufs` must have length `>= frames`. Hardware FTZ+DAZ
    /// should be enabled by the caller on x86_64 so decaying IIR tails flush
    /// without scalar bit masks.
    #[inline]
    pub(crate) unsafe fn process_static_x8(
        self,
        lanes: &mut [BiquadLane; 8],
        bufs: [&mut [f32]; 8],
        frames: usize,
    ) {
        debug_assert!(bufs.iter().all(|b| b.len() >= frames));
        // SAFETY: construction verified AVX2 and caller verified slice lengths.
        unsafe { (self.process_static_x8)(lanes, bufs, frames) }
    }

    /// Process `frames` samples across four independent static biquad channels.
    ///
    /// # Safety
    ///
    /// Every buffer in `bufs` must have length `>= frames`. Hardware FTZ+DAZ
    /// should be enabled by the caller on x86_64 so decaying IIR tails flush
    /// without scalar bit masks.
    #[inline]
    pub(crate) unsafe fn process_static_x4(
        self,
        lanes: &mut [BiquadLane; 4],
        bufs: [&mut [f32]; 4],
        frames: usize,
    ) {
        debug_assert!(bufs.iter().all(|b| b.len() >= frames));
        // SAFETY: construction verified AVX2 and caller verified slice lengths.
        unsafe { (self.process_static_x4)(lanes, bufs, frames) }
    }

    /// Process `frames` samples across two independent static biquad channels
    /// (for example a stereo voice's left and right filter chains).
    ///
    /// # Safety
    ///
    /// Every buffer in `bufs` must have length `>= frames`. Hardware FTZ+DAZ
    /// should be enabled by the caller on x86_64 so decaying IIR tails flush
    /// without scalar bit masks.
    #[inline]
    pub(crate) unsafe fn process_static_x2(
        self,
        lanes: &mut [BiquadLane; 2],
        bufs: [&mut [f32]; 2],
        frames: usize,
    ) {
        debug_assert!(bufs.iter().all(|b| b.len() >= frames));
        // SAFETY: construction verified AVX2/SSE2 and caller verified slice lengths.
        unsafe { (self.process_static_x2)(lanes, bufs, frames) }
    }
}
