//! Immutable selection for the engine-owned DSP kernels.

use crate::biquad_kernel::BiquadKernel;
use crate::convolution_kernel::{ConvolutionKernel, ConvolutionKernelKind};
use crate::distortion::DistortionSimd;
use crate::oscillator_kernel::OscillatorKernel;
use crate::supersaw_kernel::{StaticSupersawKernel, SupersawKernelKind};
use crate::wavetable_kernel::{WavetableKernel, WavetableKernelKind};

/// Kernels prepared before rendering or asset construction.
///
/// The portable selection uses the scalar references for convolution
/// accumulation, supersaw lanes, wavetable interpolation, oscillator table
/// reads, batched biquad filtering, and block distortion. RustFFT retains its
/// own automatic planning, and compiler-generated SIMD is unaffected.
#[derive(Clone, Copy)]
pub struct DspDispatch {
    forced_portable: bool,
    convolution: ConvolutionKernel,
    convolution_kind: ConvolutionKernelKind,
    supersaw: Option<StaticSupersawKernel>,
    wavetable: Option<WavetableKernel>,
    oscillator: Option<OscillatorKernel>,
    biquad: Option<BiquadKernel>,
    distortion: Option<DistortionSimd>,
}

impl DspDispatch {
    /// Select implementations using cached runtime CPU detection.
    pub fn automatic() -> Self {
        Self {
            forced_portable: false,
            convolution: ConvolutionKernel::automatic(),
            convolution_kind: crate::selected_convolution_kernel_kind(),
            supersaw: StaticSupersawKernel::automatic(),
            wavetable: WavetableKernel::automatic(),
            oscillator: OscillatorKernel::automatic(),
            biquad: BiquadKernel::automatic(),
            distortion: DistortionSimd::automatic(),
        }
    }

    /// Select the scalar references for every engine-owned kernel.
    pub const fn portable() -> Self {
        Self {
            forced_portable: true,
            convolution: ConvolutionKernel::PORTABLE,
            convolution_kind: ConvolutionKernelKind::Portable,
            supersaw: None,
            wavetable: None,
            oscillator: None,
            biquad: None,
            distortion: None,
        }
    }

    /// Whether the caller explicitly requested the scalar kernel references.
    pub const fn is_forced_portable(self) -> bool {
        self.forced_portable
    }

    pub const fn convolution_kernel_kind(self) -> ConvolutionKernelKind {
        self.convolution_kind
    }

    pub const fn supersaw_kernel_kind(self) -> SupersawKernelKind {
        match self.supersaw {
            Some(kernel) => kernel.kind,
            None => SupersawKernelKind::Portable,
        }
    }

    pub const fn wavetable_kernel_kind(self) -> WavetableKernelKind {
        if self.wavetable.is_some() {
            // Exactly one accelerated variant is compiled in, named by the
            // architecture this binary was built for.
            if cfg!(target_arch = "aarch64") {
                WavetableKernelKind::Neon
            } else {
                WavetableKernelKind::Avx2
            }
        } else {
            WavetableKernelKind::Portable
        }
    }

    pub(crate) const fn convolution(self) -> ConvolutionKernel {
        self.convolution
    }

    pub(crate) const fn supersaw(self) -> Option<StaticSupersawKernel> {
        self.supersaw
    }

    pub(crate) const fn wavetable(self) -> Option<WavetableKernel> {
        self.wavetable
    }

    pub(crate) const fn oscillator(self) -> Option<OscillatorKernel> {
        self.oscillator
    }

    pub(crate) const fn biquad(self) -> Option<BiquadKernel> {
        self.biquad
    }

    pub(crate) const fn distortion(self) -> Option<DistortionSimd> {
        self.distortion
    }
}

impl Default for DspDispatch {
    fn default() -> Self {
        Self::automatic()
    }
}

impl std::fmt::Debug for DspDispatch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DspDispatch")
            .field("forced_portable", &self.is_forced_portable())
            .field("convolution", &self.convolution_kernel_kind())
            .field("supersaw", &self.supersaw_kernel_kind())
            .field("wavetable", &self.wavetable_kernel_kind())
            .field("oscillator", &self.oscillator.is_some())
            .field("biquad", &self.biquad.is_some())
            .field("distortion", &self.distortion.is_some())
            .finish()
    }
}
