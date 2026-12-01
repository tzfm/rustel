//! aarch64 kernels for static supersaw lane stacks.
//!
//! Four independent lane oscillators are evaluated together. Stereo sums
//! remain scalar and in lane order, preserving the existing floating-point
//! accumulation order. FMA is deliberately not used.

use std::arch::aarch64::{
    vaddq_f32, vbslq_f32, vcgeq_f32, vcgtq_f32, vcltq_f32, vdivq_f32, vdupq_n_f32, vld1q_f32,
    vmulq_f32, vst1q_f32, vsubq_f32,
};

use super::{StaticSupersawKernel, SupersawKernelKind};
use crate::scalar::{next_saw_phase, render_static_supersaw_lanes, saw_blep, saw_step};

const LANES_PER_VECTOR: usize = 4;

pub(super) const NEON: StaticSupersawKernel = StaticSupersawKernel {
    kind: SupersawKernelKind::Neon,
    render: neon_render_static_lanes,
    render_block: neon_render_static_block,
    minimum_lanes: LANES_PER_VECTOR,
    minimum_block_lanes: LANES_PER_VECTOR,
};

/// Block-rate static supersaw renderer for aarch64 NEON: hoists per-lane
/// step/reciprocal math and keeps lane phases in NEON registers across the
/// block while matching per-frame rendering bit-for-bit.
///
/// # Safety
///
/// Same preconditions as [`neon_render_static_lanes`], plus `out_l.len() == out_r.len()`.
#[target_feature(enable = "neon")]
#[allow(clippy::too_many_arguments)]
unsafe fn neon_render_static_block(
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
    let mut lane = 0;

    // SAFETY: target feature guarantees NEON and `lane + 4 <= count`.
    unsafe {
        let zero = vdupq_n_f32(0.0);
        let half = vdupq_n_f32(0.5);
        let one = vdupq_n_f32(1.0);
        let two = vdupq_n_f32(2.0);
        let frequency = vdupq_n_f32(frequency_hz);
        let rate = vdupq_n_f32(sample_rate);

        while lane < vectorized {
            let mut phase = vld1q_f32(phases.as_ptr().add(lane));
            let ratios = vld1q_f32(detune_ratios.as_ptr().add(lane));
            let quotient = vdivq_f32(vmulq_f32(frequency, ratios), rate);
            let wrapped = vcgeq_f32(quotient, one);
            let dt = vbslq_f32(wrapped, zero, quotient);
            let blep_dt = vbslq_f32(vcgtq_f32(dt, half), vsubq_f32(one, dt), dt);
            let positive_dt = vcgtq_f32(blep_dt, zero);
            let inverse = vdivq_f32(one, vbslq_f32(positive_dt, blep_dt, one));
            let one_minus_blep = vsubq_f32(one, blep_dt);

            for (ol, or) in out_l[..frames].iter_mut().zip(&mut out_r[..frames]) {
                let value = vsubq_f32(vmulq_f32(two, phase), one);
                let low_position = vmulq_f32(phase, inverse);
                let low_blep = vsubq_f32(
                    vsubq_f32(
                        vmulq_f32(two, low_position),
                        vmulq_f32(low_position, low_position),
                    ),
                    one,
                );
                let high_position = vmulq_f32(vsubq_f32(phase, one), inverse);
                let high_blep = vaddq_f32(
                    vaddq_f32(
                        vmulq_f32(high_position, high_position),
                        vmulq_f32(two, high_position),
                    ),
                    one,
                );
                let low_mask = vcltq_f32(phase, blep_dt);
                let high_mask = vcgtq_f32(phase, one_minus_blep);
                let blep = vbslq_f32(low_mask, low_blep, vbslq_f32(high_mask, high_blep, zero));
                let samples = vsubq_f32(value, blep);

                let advanced = vaddq_f32(phase, dt);
                phase = vbslq_f32(vcgtq_f32(advanced, one), vsubq_f32(advanced, one), advanced);

                let mut values = [0.0f32; LANES_PER_VECTOR];
                vst1q_f32(values.as_mut_ptr(), samples);
                *ol = (((*ol + values[0] * gain_l) + values[1] * gain_r) + values[2] * gain_l)
                    + values[3] * gain_r;
                *or = (((*or + values[0] * gain_r) + values[1] * gain_l) + values[2] * gain_r)
                    + values[3] * gain_l;
            }
            vst1q_f32(phases.as_mut_ptr().add(lane), phase);
            lane += LANES_PER_VECTOR;
        }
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
/// The caller must establish NEON support, valid slice bounds, and ascending
/// finite, nondecreasing detune ratios prepared by `PreparedSupersaw`.
#[target_feature(enable = "neon")]
unsafe fn neon_render_static_lanes(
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

    // SAFETY: this function's target feature supplies every intrinsic below.
    // Each vector starts below `vectorized`, so all four loaded/stored lanes
    // are within both prepared slices.
    unsafe {
        let zero = vdupq_n_f32(0.0);
        let half = vdupq_n_f32(0.5);
        let one = vdupq_n_f32(1.0);
        let two = vdupq_n_f32(2.0);
        let frequency = vdupq_n_f32(frequency_hz);
        let rate = vdupq_n_f32(sample_rate);

        while lane < vectorized {
            let phase = vld1q_f32(phases.as_ptr().add(lane));
            let ratios = vld1q_f32(detune_ratios.as_ptr().add(lane));
            let voice_frequency = vmulq_f32(frequency, ratios);
            let quotient = vdivq_f32(voice_frequency, rate);

            // The validated quotient is in (0, 1], where rem_euclid(1) is
            // either the quotient or zero at the rounded upper endpoint.
            let wrapped = vcgeq_f32(quotient, one);
            let dt = vbslq_f32(wrapped, zero, quotient);
            let blep_dt = vbslq_f32(vcgtq_f32(dt, half), vsubq_f32(one, dt), dt);
            // The scalar returns before dividing when the step is zero.
            // Substitute one in those lanes so masked-off calculations do
            // not introduce a floating-point divide-by-zero exception.
            let positive_dt = vcgtq_f32(blep_dt, zero);
            let inverse = vdivq_f32(one, vbslq_f32(positive_dt, blep_dt, one));

            let value = vsubq_f32(vmulq_f32(two, phase), one);
            let low_position = vmulq_f32(phase, inverse);
            let low_blep = vsubq_f32(
                vsubq_f32(
                    vmulq_f32(two, low_position),
                    vmulq_f32(low_position, low_position),
                ),
                one,
            );
            let high_position = vmulq_f32(vsubq_f32(phase, one), inverse);
            let high_blep = vaddq_f32(
                vaddq_f32(
                    vmulq_f32(high_position, high_position),
                    vmulq_f32(two, high_position),
                ),
                one,
            );
            let low_mask = vcltq_f32(phase, blep_dt);
            let high_mask = vcgtq_f32(phase, vsubq_f32(one, blep_dt));
            let blep = vbslq_f32(low_mask, low_blep, vbslq_f32(high_mask, high_blep, zero));
            let samples = vsubq_f32(value, blep);

            // An exact cycle end stays 1.0, as `next_saw_phase` keeps it.
            let advanced = vaddq_f32(phase, dt);
            let next = vbslq_f32(vcgtq_f32(advanced, one), vsubq_f32(advanced, one), advanced);
            vst1q_f32(phases.as_mut_ptr().add(lane), next);

            let mut values = [0.0f32; LANES_PER_VECTOR];
            vst1q_f32(values.as_mut_ptr(), samples);
            for value in values {
                left += value * gain_l;
                right += value * gain_r;
                std::mem::swap(&mut gain_l, &mut gain_r);
            }
            lane += LANES_PER_VECTOR;
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_LANES: usize = 32;

    fn ratios() -> [f32; TEST_LANES] {
        std::array::from_fn(|lane| 2.0f32.powf(((lane as f32 * 0.17) - 2.4) / 12.0))
    }

    fn phases() -> [f32; TEST_LANES] {
        std::array::from_fn(|lane| {
            ((lane as f32 * 0.137) + if lane % 3 == 0 { 0.999_91 } else { 0.000_03 })
                .rem_euclid(1.0)
        })
    }

    #[test]
    fn neon_matches_scalar_bit_for_bit_over_stateful_renders() {
        if !std::arch::is_aarch64_feature_detected!("neon") {
            return;
        }
        let ratios = ratios();
        // Miri interprets each frame, so the count is small there.
        let frames = if cfg!(miri) { 8 } else { 4096 };
        for count in [4, 5, 7, 8, 15, 16, 31, 32] {
            for (frequency_hz, sample_rate, pan_gains) in [
                (55.0, 44_100.0, (0.2, 0.9)),
                (440.0, 48_000.0, (0.7, 0.3)),
                (18_000.0, 96_000.0, (1.0, 0.0)),
            ] {
                let mut expected_phases = phases();
                let mut actual_phases = expected_phases;
                for frame in 0..frames {
                    let expected = render_static_supersaw_lanes(
                        &mut expected_phases,
                        &ratios,
                        count,
                        frequency_hz,
                        sample_rate,
                        pan_gains,
                    );
                    // SAFETY: the test checked NEON and provides valid arrays.
                    let actual = unsafe {
                        neon_render_static_lanes(
                            &mut actual_phases,
                            &ratios,
                            count,
                            frequency_hz,
                            sample_rate,
                            pan_gains,
                        )
                    };
                    assert_eq!(
                        actual.0.to_bits(),
                        expected.0.to_bits(),
                        "left {count}:{frame}"
                    );
                    assert_eq!(
                        actual.1.to_bits(),
                        expected.1.to_bits(),
                        "right {count}:{frame}"
                    );
                    for (lane, (actual, expected)) in actual_phases
                        .iter()
                        .zip(&expected_phases)
                        .take(count)
                        .enumerate()
                    {
                        assert_eq!(
                            actual.to_bits(),
                            expected.to_bits(),
                            "phase {count}:{frame}:{lane}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn neon_falls_back_exactly_for_non_vectorizable_frequencies() {
        if !std::arch::is_aarch64_feature_detected!("neon") {
            return;
        }
        let ratios = ratios();
        for frequency_hz in [0.0, -220.0, 100_000.0, f32::INFINITY, f32::NAN] {
            let mut expected_phases = phases();
            let mut actual_phases = expected_phases;
            let expected = render_static_supersaw_lanes(
                &mut expected_phases,
                &ratios,
                TEST_LANES,
                frequency_hz,
                48_000.0,
                (0.4, 0.6),
            );
            // SAFETY: the test checked NEON and provides valid arrays.
            let actual = unsafe {
                neon_render_static_lanes(
                    &mut actual_phases,
                    &ratios,
                    TEST_LANES,
                    frequency_hz,
                    48_000.0,
                    (0.4, 0.6),
                )
            };
            for (actual, expected) in [actual.0, actual.1]
                .into_iter()
                .zip([expected.0, expected.1])
            {
                if expected.is_nan() {
                    assert!(actual.is_nan());
                } else {
                    assert_eq!(actual.to_bits(), expected.to_bits());
                }
            }
            for (actual, expected) in actual_phases.iter().zip(&expected_phases) {
                if expected.is_nan() {
                    assert!(actual.is_nan());
                } else {
                    assert_eq!(actual.to_bits(), expected.to_bits());
                }
            }
        }
    }

    /// A step of exactly 0.25 takes a phase of 0.75 onto 1.0. The render
    /// path keeps that phase as the end of the cycle, and so does the
    /// kernel, in the vectors and in the lanes after them.
    #[test]
    fn neon_keeps_an_exact_cycle_end_as_the_render_path_does() {
        if !std::arch::is_aarch64_feature_detected!("neon") {
            return;
        }
        let ratios = [1.0f32; TEST_LANES];
        let mut expected_phases = [0.75f32; TEST_LANES];
        let mut actual_phases = expected_phases;
        for frame in 0..8 {
            let expected = render_static_supersaw_lanes(
                &mut expected_phases,
                &ratios,
                9,
                12_000.0,
                48_000.0,
                (0.3, 0.7),
            );
            if frame == 0 {
                assert_eq!(expected_phases[0], 1.0);
            }
            // SAFETY: the test checked the feature and provides valid arrays.
            let actual = unsafe {
                neon_render_static_lanes(
                    &mut actual_phases,
                    &ratios,
                    9,
                    12_000.0,
                    48_000.0,
                    (0.3, 0.7),
                )
            };
            assert_eq!(actual.0.to_bits(), expected.0.to_bits(), "left {frame}");
            assert_eq!(actual.1.to_bits(), expected.1.to_bits(), "right {frame}");
            for (lane, (actual, expected)) in actual_phases.iter().zip(&expected_phases).enumerate()
            {
                assert_eq!(actual.to_bits(), expected.to_bits(), "phase {frame}:{lane}");
            }
        }
    }

    #[test]
    fn neon_block_matches_scalar_bit_for_bit() {
        if !std::arch::is_aarch64_feature_detected!("neon") {
            return;
        }
        let ratios = ratios();
        let frames = if cfg!(miri) { 8 } else { 512 };
        for count in [1, 4, 5, 7, 8, 15, 16, 31, 32] {
            for (frequency_hz, sample_rate, pan_gains) in [
                (55.0, 44_100.0, (0.2, 0.9)),
                (440.0, 48_000.0, (0.7, 0.3)),
                (18_000.0, 96_000.0, (1.0, 0.0)),
            ] {
                let mut exp_phases = phases();
                let mut neon_phases = exp_phases;
                let mut scalar_blk_phases = exp_phases;
                let mut exp_l = vec![0.0f32; frames];
                let mut exp_r = vec![0.0f32; frames];
                for frame in 0..frames {
                    let (l, r) = render_static_supersaw_lanes(
                        &mut exp_phases,
                        &ratios,
                        count,
                        frequency_hz,
                        sample_rate,
                        pan_gains,
                    );
                    exp_l[frame] = l;
                    exp_r[frame] = r;
                }
                let mut got_l = vec![0.0f32; frames];
                let mut got_r = vec![0.0f32; frames];
                // SAFETY: checked NEON above and arrays are in bounds.
                unsafe {
                    neon_render_static_block(
                        &mut neon_phases,
                        &ratios,
                        count,
                        frequency_hz,
                        sample_rate,
                        pan_gains,
                        &mut got_l,
                        &mut got_r,
                    );
                }
                let mut blk_l = vec![0.0f32; frames];
                let mut blk_r = vec![0.0f32; frames];
                crate::supersaw_kernel::render_static_supersaw_block_scalar(
                    &mut scalar_blk_phases,
                    &ratios,
                    count,
                    frequency_hz,
                    sample_rate,
                    pan_gains,
                    &mut blk_l,
                    &mut blk_r,
                );
                for f in 0..frames {
                    assert_eq!(got_l[f].to_bits(), exp_l[f].to_bits(), "neon L {count}:{f}");
                    assert_eq!(got_r[f].to_bits(), exp_r[f].to_bits(), "neon R {count}:{f}");
                    assert_eq!(
                        blk_l[f].to_bits(),
                        exp_l[f].to_bits(),
                        "scalar L {count}:{f}"
                    );
                    assert_eq!(
                        blk_r[f].to_bits(),
                        exp_r[f].to_bits(),
                        "scalar R {count}:{f}"
                    );
                }
                assert_eq!(neon_phases, exp_phases, "neon phases {count}");
                assert_eq!(scalar_blk_phases, exp_phases, "scalar phases {count}");
            }
        }
    }
}
