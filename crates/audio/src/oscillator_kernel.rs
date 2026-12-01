//! Prepared kernels for steady-frequency periodic-wave and FM table reads.
//!
//! CPU feature selection happens once while the backend is initialized.
//! Portable targets use the scalar reference loops in [`crate::periodic_wave`].

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod x86;

type RenderSingleFast = unsafe fn(&[f32], f64, f64, f64, f64, usize, &mut [f32]) -> f64;
type RenderDualFast = unsafe fn(&[f32], &[f32], f32, f64, f64, f64, f64, usize, &mut [f32]) -> f64;
type SampleFromVi = unsafe fn(&[f32], &[f64], usize, &mut [f32]);
type RenderDualX4 = unsafe fn(
    [&[f32]; 4],
    [&[f32]; 4],
    [f32; 4],
    &mut [f64; 4],
    [f64; 4],
    [f32; 4],
    f64,
    f64,
    usize,
    [&mut [f32]; 4],
    usize,
);
type RenderSineFmX4 = unsafe fn(
    &[f32],
    &mut [f64; 4],
    [f64; 4],
    &mut [f64; 4],
    [f32; 4],
    [f32; 4],
    [f32; 4],
    [f32; 4],
    f64,
    f64,
    f64,
    usize,
    [&mut [f32]; 4],
    usize,
);
type RenderSineFmX4Mix = unsafe fn(
    &[f32],
    &mut [f64; 4],
    [f64; 4],
    &mut [f64; 4],
    [f32; 4],
    [f32; 4],
    [f32; 4],
    [f32; 4],
    [f32; 4],
    f64,
    f64,
    f64,
    usize,
    &mut [f32],
    &mut [f32],
    Option<(&mut [f32], &mut [f32], [f32; 4])>,
    usize,
);
type RenderSineFm1 =
    unsafe fn(&[f32], f64, f64, f64, f32, f32, f32, f64, f64, f64, usize, &mut [f32]) -> (f64, f64);

/// Target-feature kernels for guard-padded periodic-wave table interpolation.
#[derive(Clone, Copy, Debug)]
pub(crate) struct OscillatorKernel {
    render_single_fast: RenderSingleFast,
    render_dual_fast: RenderDualFast,
    sample_from_vi: SampleFromVi,
    render_dual_x4: RenderDualX4,
    render_sine_fm_x4: RenderSineFmX4,
    render_sine_fm_x4_mix: RenderSineFmX4Mix,
    render_sine_fm_1: RenderSineFm1,
}

impl OscillatorKernel {
    /// Select the fastest supported kernel for this CPU, or `None` when the
    /// portable scalar loops should run.
    pub(crate) fn automatic() -> Option<Self> {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if std::arch::is_x86_feature_detected!("avx2") {
            return Some(x86::AVX2);
        }
        None
    }

    /// # Safety
    ///
    /// `table` must hold `mask + 2` samples (`table[mask + 1] == table[0]`)
    /// where `mask + 1` is a power of two (`size`), and `phase, step` must lie
    /// in `[0, 1)`.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) unsafe fn render_single_fast(
        self,
        table: &[f32],
        phase: f64,
        step: f64,
        size: f64,
        inv_size: f64,
        mask: usize,
        out: &mut [f32],
    ) -> f64 {
        debug_assert!(table.len() > mask + 1);
        // SAFETY: construction verified target features and caller verified bounds.
        unsafe { (self.render_single_fast)(table, phase, step, size, inv_size, mask, out) }
    }

    /// # Safety
    ///
    /// Both `higher` and `lower` must hold `mask + 2` samples with wrap guards,
    /// where `mask + 1` is a power of two (`size`), and `phase, step` lie in
    /// `[0, 1)`.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) unsafe fn render_dual_fast(
        self,
        higher: &[f32],
        lower: &[f32],
        range_fraction: f32,
        phase: f64,
        step: f64,
        size: f64,
        inv_size: f64,
        mask: usize,
        out: &mut [f32],
    ) -> f64 {
        debug_assert!(higher.len() > mask + 1 && lower.len() > mask + 1);
        // SAFETY: construction verified target features and caller verified bounds.
        unsafe {
            (self.render_dual_fast)(
                higher,
                lower,
                range_fraction,
                phase,
                step,
                size,
                inv_size,
                mask,
                out,
            )
        }
    }

    /// # Safety
    ///
    /// `table` must hold `mask + 2` samples with wrap guard, `vis.len() == out.len()`,
    /// and every entry of `vis` must fit in `i32` after `floor`.
    #[inline]
    pub(crate) unsafe fn sample_from_vi(
        self,
        table: &[f32],
        vis: &[f64],
        mask: usize,
        out: &mut [f32],
    ) {
        debug_assert!(table.len() > mask + 1 && vis.len() == out.len());
        // SAFETY: construction verified target features and caller verified bounds.
        unsafe { (self.sample_from_vi)(table, vis, mask, out) }
    }

    /// Render four steady-frequency periodic-wave voices in parallel and apply
    /// their constant `env_scales`.
    ///
    /// # Safety
    ///
    /// Every table slice must hold `mask + 2` samples (`mask + 1 == size`, power
    /// of two, `mask <= i32::MAX as usize`), all `phases` and `steps` must lie
    /// in `[0, 1)` without `-0.0`, and every output slice must have length
    /// `>= frames`.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) unsafe fn render_dual_x4(
        self,
        highers: [&[f32]; 4],
        lowers: [&[f32]; 4],
        range_fractions: [f32; 4],
        phases: &mut [f64; 4],
        steps: [f64; 4],
        env_scales: [f32; 4],
        size: f64,
        inv_size: f64,
        mask: usize,
        outs: [&mut [f32]; 4],
        frames: usize,
    ) {
        debug_assert!(mask <= i32::MAX as usize);
        debug_assert!(highers.iter().all(|t| t.len() > mask + 1));
        debug_assert!(lowers.iter().all(|t| t.len() > mask + 1));
        debug_assert!(outs.iter().all(|o| o.len() >= frames));
        // SAFETY: construction verified target features and caller verified bounds.
        unsafe {
            (self.render_dual_x4)(
                highers,
                lowers,
                range_fractions,
                phases,
                steps,
                env_scales,
                size,
                inv_size,
                mask,
                outs,
                frames,
            )
        }
    }

    /// Render four steady 2-op sine-carrier/sine-modulator FM voices in parallel
    /// and apply their constant `env_scales`.
    ///
    /// # Safety
    ///
    /// `sine_padded` must hold `mask + 2` samples (`mask <= i32::MAX as usize`,
    /// entries bounded in `[-1.0, 1.0]`), `mod_phases` and `mod_steps` must lie
    /// in `[0, 1)` without `-0.0`, carrier `vi` must remain within `i32` bounds
    /// across `frames`, and every output slice must have length `>= frames`.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) unsafe fn render_sine_fm_x4(
        self,
        sine_padded: &[f32],
        mod_phases: &mut [f64; 4],
        mod_steps: [f64; 4],
        car_phases: &mut [f64; 4],
        car_freqs: [f32; 4],
        amounts: [f32; 4],
        op_bases: [f32; 4],
        env_scales: [f32; 4],
        size: f64,
        inv_size: f64,
        inv_sr_size: f64,
        mask: usize,
        outs: [&mut [f32]; 4],
        frames: usize,
    ) {
        debug_assert!(mask <= i32::MAX as usize && sine_padded.len() > mask + 1);
        debug_assert!(outs.iter().all(|o| o.len() >= frames));
        // SAFETY: construction verified target features and caller verified bounds.
        unsafe {
            (self.render_sine_fm_x4)(
                sine_padded,
                mod_phases,
                mod_steps,
                car_phases,
                car_freqs,
                amounts,
                op_bases,
                env_scales,
                size,
                inv_size,
                inv_sr_size,
                mask,
                outs,
                frames,
            )
        }
    }

    /// Render four steady 2-op sine FM voices in parallel and accumulate them
    /// directly into `mix_l`/`mix_r` (and optional reverb sends) in exact voice
    /// order without intermediate stack buffers.
    ///
    /// # Safety
    ///
    /// `sine_padded` must hold `mask + 2` samples (`mask <= i32::MAX as usize`,
    /// entries bounded in `[-1.0, 1.0]`), `mod_phases` and `mod_steps` must lie
    /// in `[0, 1)` without `-0.0`, carrier `vi` must remain within `i32` bounds
    /// across `frames`, and all output slices must have length `>= frames`.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) unsafe fn render_sine_fm_x4_mix(
        self,
        sine_padded: &[f32],
        mod_phases: &mut [f64; 4],
        mod_steps: [f64; 4],
        car_phases: &mut [f64; 4],
        car_freqs: [f32; 4],
        amounts: [f32; 4],
        op_bases: [f32; 4],
        env_scales: [f32; 4],
        pan_gains: [f32; 4],
        size: f64,
        inv_size: f64,
        inv_sr_size: f64,
        mask: usize,
        mix_l: &mut [f32],
        mix_r: &mut [f32],
        rev_out: Option<(&mut [f32], &mut [f32], [f32; 4])>,
        frames: usize,
    ) {
        debug_assert!(mask <= i32::MAX as usize && sine_padded.len() > mask + 1);
        debug_assert!(mix_l.len() >= frames && mix_r.len() >= frames);
        // SAFETY: construction verified target features and caller verified bounds.
        unsafe {
            (self.render_sine_fm_x4_mix)(
                sine_padded,
                mod_phases,
                mod_steps,
                car_phases,
                car_freqs,
                amounts,
                op_bases,
                env_scales,
                pan_gains,
                size,
                inv_size,
                inv_sr_size,
                mask,
                mix_l,
                mix_r,
                rev_out,
                frames,
            )
        }
    }

    /// Single-pass 2-op sine FM voice renderer avoiding intermediate buffers.
    ///
    /// # Safety
    ///
    /// `sine_padded` must hold `mask + 2` samples (`mask <= i32::MAX as usize`),
    /// `mod_phase` and `mod_step` must lie in `[0, 1)`, and carrier `vi` must
    /// stay in `i32` range.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) unsafe fn render_sine_fm_1(
        self,
        sine_padded: &[f32],
        mod_phase: f64,
        mod_step: f64,
        car_phase: f64,
        car_freq: f32,
        amount: f32,
        op_base: f32,
        size: f64,
        inv_size: f64,
        inv_sr_size: f64,
        mask: usize,
        out: &mut [f32],
    ) -> (f64, f64) {
        debug_assert!(mask <= i32::MAX as usize && sine_padded.len() > mask + 1);
        // SAFETY: construction verified target features and caller verified bounds.
        unsafe {
            (self.render_sine_fm_1)(
                sine_padded,
                mod_phase,
                mod_step,
                car_phase,
                car_freq,
                amount,
                op_base,
                size,
                inv_size,
                inv_sr_size,
                mask,
                out,
            )
        }
    }
}
