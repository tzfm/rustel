//! FFT plans for transforms whose length is a power of two.

use std::sync::Arc;

use rustfft::{Fft, FftDirection};

/// One plan of `len` points. It allocates, so it never runs on the audio
/// thread.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn plan(len: usize, direction: FftDirection) -> Arc<dyn Fft<f32>> {
    rustfft::FftPlanner::new().plan_fft(len, direction)
}

/// One plan of `len` points. The planner of `rustfft` picks this transform
/// too, but it also links the ones for every other length, and a page has to
/// load them.
#[cfg(target_arch = "wasm32")]
pub(crate) fn plan(len: usize, direction: FftDirection) -> Arc<dyn Fft<f32>> {
    Arc::new(rustfft::algorithm::Radix4::new(len, direction))
}
