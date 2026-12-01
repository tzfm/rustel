//! WebAssembly SIMD128 kernels for static supersaw lane stacks.
//!
//! Four independent lane oscillators are evaluated together. Stereo sums
//! remain scalar and in lane order, preserving the existing floating-point
//! accumulation order. FMA is deliberately not used.

use std::arch::wasm32::{
    f32x4_add, f32x4_div, f32x4_extract_lane, f32x4_ge, f32x4_gt, f32x4_lt, f32x4_mul, f32x4_splat,
    f32x4_sub, v128, v128_bitselect, v128_load, v128_store,
};

use super::{StaticSupersawKernel, SupersawKernelKind};
use crate::scalar::{next_saw_phase, render_static_supersaw_lanes, saw_blep, saw_step};

const LANES_PER_VECTOR: usize = 4;

pub(super) const WASM_SIMD128: StaticSupersawKernel = StaticSupersawKernel {
    kind: SupersawKernelKind::WasmSimd128,
    render: wasm_simd128_render_static_lanes,
    render_block: wasm_simd128_render_static_block,
    minimum_lanes: LANES_PER_VECTOR,
    minimum_block_lanes: LANES_PER_VECTOR,
};

/// Block-rate static supersaw renderer: hoists `dt`, `blep_dt`, `inverse`, and
/// `phases` out of the per-sample loop while preserving exact lane-order
/// stereo summation.
///
/// # Safety
///
/// Same preconditions as [`wasm_simd128_render_static_lanes`], plus
/// `out_l.len() == out_r.len()`.
#[allow(clippy::too_many_arguments)]
unsafe fn wasm_simd128_render_static_block(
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
            let (l, r) = render_static_supersaw_lanes(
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

    let vectorized = count - count % LANES_PER_VECTOR;
    let zero = f32x4_splat(0.0);
    let half = f32x4_splat(0.5);
    let one = f32x4_splat(1.0);
    let two = f32x4_splat(2.0);
    let frequency = f32x4_splat(frequency_hz);
    let rate = f32x4_splat(sample_rate);

    let mut lane = 0;
    while lane < vectorized {
        // SAFETY: `lane + 4 <= vectorized <= count <= phases.len()` and `detune_ratios.len()`.
        unsafe {
            let mut phase = v128_load(phases.as_ptr().add(lane).cast::<v128>());
            let ratios = v128_load(detune_ratios.as_ptr().add(lane).cast::<v128>());
            let quotient = f32x4_div(f32x4_mul(frequency, ratios), rate);
            let wrapped = f32x4_ge(quotient, one);
            let dt = v128_bitselect(zero, quotient, wrapped);
            let blep_dt = v128_bitselect(f32x4_sub(one, dt), dt, f32x4_gt(dt, half));
            let positive_dt = f32x4_gt(blep_dt, zero);
            let inverse = f32x4_div(one, v128_bitselect(blep_dt, one, positive_dt));
            let one_minus_blep = f32x4_sub(one, blep_dt);

            for (ol, or) in out_l[..frames].iter_mut().zip(&mut out_r[..frames]) {
                let value = f32x4_sub(f32x4_mul(two, phase), one);
                let low_position = f32x4_mul(phase, inverse);
                let low_blep = f32x4_sub(
                    f32x4_sub(
                        f32x4_mul(two, low_position),
                        f32x4_mul(low_position, low_position),
                    ),
                    one,
                );
                let high_position = f32x4_mul(f32x4_sub(phase, one), inverse);
                let high_blep = f32x4_add(
                    f32x4_add(
                        f32x4_mul(high_position, high_position),
                        f32x4_mul(two, high_position),
                    ),
                    one,
                );
                let low_mask = f32x4_lt(phase, blep_dt);
                let high_mask = f32x4_gt(phase, one_minus_blep);
                let blep = v128_bitselect(
                    low_blep,
                    v128_bitselect(high_blep, zero, high_mask),
                    low_mask,
                );
                let samples = f32x4_sub(value, blep);

                let advanced = f32x4_add(phase, dt);
                phase = v128_bitselect(f32x4_sub(advanced, one), advanced, f32x4_gt(advanced, one));

                // Even `lane` starts on `(gain_l, gain_r)` and alternates per lane.
                let s0 = f32x4_extract_lane::<0>(samples);
                let s1 = f32x4_extract_lane::<1>(samples);
                let s2 = f32x4_extract_lane::<2>(samples);
                let s3 = f32x4_extract_lane::<3>(samples);
                *ol = (((*ol + s0 * gain_l) + s1 * gain_r) + s2 * gain_l) + s3 * gain_r;
                *or = (((*or + s0 * gain_r) + s1 * gain_l) + s2 * gain_r) + s3 * gain_l;
            }
            v128_store(phases.as_mut_ptr().add(lane).cast::<v128>(), phase);
        }
        lane += LANES_PER_VECTOR;
    }

    let (mut gl, mut gr) = (gain_l, gain_r);
    for (phase_slot, &ratio) in phases[lane..count]
        .iter_mut()
        .zip(&detune_ratios[lane..count])
    {
        let dt = saw_step(frequency_hz * ratio / sample_rate);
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

/// # Safety
///
/// The caller must compile with WebAssembly `simd128` enabled, supply valid
/// slice bounds, and provide ascending finite nondecreasing detune ratios
/// prepared by `PreparedSupersaw`.
unsafe fn wasm_simd128_render_static_lanes(
    phases: &mut [f32],
    detune_ratios: &[f32],
    count: usize,
    frequency_hz: f32,
    sample_rate: f32,
    (mut gain_l, mut gain_r): (f32, f32),
) -> (f32, f32) {
    let maximum_frequency = frequency_hz * detune_ratios[count - 1];
    let minimum_frequency = frequency_hz * detune_ratios[0];
    if !(sample_rate.is_finite()
        && sample_rate > 0.0
        && minimum_frequency.is_finite()
        && minimum_frequency > 0.0
        && maximum_frequency.is_finite()
        && maximum_frequency < sample_rate)
    {
        return render_static_supersaw_lanes(
            phases,
            detune_ratios,
            count,
            frequency_hz,
            sample_rate,
            (gain_l, gain_r),
        );
    }

    let mut left = 0.0f32;
    let mut right = 0.0f32;
    let vectorized = count - count % LANES_PER_VECTOR;
    let mut lane = 0;

    let zero = f32x4_splat(0.0);
    let half = f32x4_splat(0.5);
    let one = f32x4_splat(1.0);
    let two = f32x4_splat(2.0);
    let frequency = f32x4_splat(frequency_hz);
    let rate = f32x4_splat(sample_rate);

    while lane < vectorized {
        // SAFETY: `lane + 4 <= vectorized <= count <= phases.len()` and
        // `detune_ratios.len()`, and `v128_load`/`v128_store` allow unaligned
        // accesses in WebAssembly.
        let samples = unsafe {
            let phase = v128_load(phases.as_ptr().add(lane).cast::<v128>());
            let ratios = v128_load(detune_ratios.as_ptr().add(lane).cast::<v128>());
            let voice_frequency = f32x4_mul(frequency, ratios);
            let quotient = f32x4_div(voice_frequency, rate);

            let wrapped = f32x4_ge(quotient, one);
            let dt = v128_bitselect(zero, quotient, wrapped);
            let blep_dt = v128_bitselect(f32x4_sub(one, dt), dt, f32x4_gt(dt, half));
            let positive_dt = f32x4_gt(blep_dt, zero);
            let inverse = f32x4_div(one, v128_bitselect(blep_dt, one, positive_dt));

            let value = f32x4_sub(f32x4_mul(two, phase), one);
            let low_position = f32x4_mul(phase, inverse);
            let low_blep = f32x4_sub(
                f32x4_sub(
                    f32x4_mul(two, low_position),
                    f32x4_mul(low_position, low_position),
                ),
                one,
            );
            let high_position = f32x4_mul(f32x4_sub(phase, one), inverse);
            let high_blep = f32x4_add(
                f32x4_add(
                    f32x4_mul(high_position, high_position),
                    f32x4_mul(two, high_position),
                ),
                one,
            );
            let low_mask = f32x4_lt(phase, blep_dt);
            let high_mask = f32x4_gt(phase, f32x4_sub(one, blep_dt));
            let blep = v128_bitselect(
                low_blep,
                v128_bitselect(high_blep, zero, high_mask),
                low_mask,
            );
            let samples = f32x4_sub(value, blep);

            let advanced = f32x4_add(phase, dt);
            let next = v128_bitselect(f32x4_sub(advanced, one), advanced, f32x4_gt(advanced, one));
            v128_store(phases.as_mut_ptr().add(lane).cast::<v128>(), next);
            samples
        };

        for value in [
            f32x4_extract_lane::<0>(samples),
            f32x4_extract_lane::<1>(samples),
            f32x4_extract_lane::<2>(samples),
            f32x4_extract_lane::<3>(samples),
        ] {
            left += value * gain_l;
            right += value * gain_r;
            std::mem::swap(&mut gain_l, &mut gain_r);
        }
        lane += LANES_PER_VECTOR;
    }

    for (phase, ratio) in phases[lane..count]
        .iter_mut()
        .zip(&detune_ratios[lane..count])
    {
        let dt = saw_step(frequency_hz * ratio / sample_rate);
        let value = saw_blep(*phase, dt);
        left += value * gain_l;
        right += value * gain_r;
        *phase = next_saw_phase(*phase, dt);
        std::mem::swap(&mut gain_l, &mut gain_r);
    }
    (left, right)
}
