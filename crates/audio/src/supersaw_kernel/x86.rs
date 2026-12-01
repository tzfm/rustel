//! x86 kernels for static supersaw lane stacks.
//!
//! Eight independent lane oscillators are evaluated together. Stereo sums
//! remain scalar and in lane order, preserving the existing floating-point
//! accumulation order. FMA is deliberately not used.

#[cfg(target_arch = "x86")]
use std::arch::x86::{
    __m256, _CMP_GE_OQ, _CMP_GT_OQ, _CMP_LT_OQ, _mm256_add_ps, _mm256_and_ps, _mm256_blendv_ps,
    _mm256_cmp_ps, _mm256_div_ps, _mm256_loadu_ps, _mm256_movemask_ps, _mm256_mul_ps,
    _mm256_permute2f128_ps, _mm256_set1_ps, _mm256_setzero_ps, _mm256_shuffle_ps, _mm256_storeu_ps,
    _mm256_sub_ps, _mm256_unpackhi_ps, _mm256_unpacklo_ps,
};
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::{
    __m256, _CMP_GE_OQ, _CMP_GT_OQ, _CMP_LT_OQ, _mm256_add_ps, _mm256_and_ps, _mm256_blendv_ps,
    _mm256_cmp_ps, _mm256_div_ps, _mm256_loadu_ps, _mm256_movemask_ps, _mm256_mul_ps,
    _mm256_permute2f128_ps, _mm256_set1_ps, _mm256_setzero_ps, _mm256_shuffle_ps, _mm256_storeu_ps,
    _mm256_sub_ps, _mm256_unpackhi_ps, _mm256_unpacklo_ps,
};

use super::{StaticSupersawKernel, SupersawKernelKind};
use crate::scalar::{next_saw_phase, render_static_supersaw_lanes, saw_blep, saw_step};

const LANES_PER_VECTOR: usize = 8;

pub(super) const AVX2: StaticSupersawKernel = StaticSupersawKernel {
    kind: SupersawKernelKind::Avx2,
    render: avx2_render_static_lanes,
    render_block: avx2_render_static_block,
    minimum_lanes: LANES_PER_VECTOR,
    minimum_block_lanes: 2,
};

/// Block-rate AVX2 static supersaw kernel.
///
/// Hoists per-lane step, PolyBLEP reciprocals, and lane phases into YMM
/// registers for the entire block so the inner frame loop performs zero
/// divisions and zero phase memory traffic. Supports any `count >= 2` by
/// masking inactive tail lanes to zero.
///
/// # Safety
///
/// The caller must establish AVX2 support, valid slice bounds, and ascending
/// finite, nondecreasing detune ratios prepared by `PreparedSupersaw`.
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn avx2_render_static_block(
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
        for (ol, or) in out_l[..frames].iter_mut().zip(&mut out_r[..frames]) {
            let (l, r) = render_static_supersaw_lanes(
                phases,
                detune_ratios,
                count,
                frequency_hz,
                sample_rate,
                (gain_l, gain_r),
            );
            *ol = l;
            *or = r;
        }
        return;
    }

    // SAFETY: target_feature enables AVX2 for every intrinsic below; each chunk
    // accesses only lanes within `count <= phases.len().min(detune_ratios.len())`.
    unsafe {
        let zero = _mm256_setzero_ps();
        let half = _mm256_set1_ps(0.5);
        let one = _mm256_set1_ps(1.0);
        let two = _mm256_set1_ps(2.0);
        let frequency = _mm256_set1_ps(frequency_hz);
        let rate = _mm256_set1_ps(sample_rate);
        let gl_v = _mm256_set1_ps(gain_l);
        let gr_v = _mm256_set1_ps(gain_r);

        let mut lane = 0usize;
        while lane < count {
            let first_chunk = lane == 0;
            let chunk = (count - lane).min(LANES_PER_VECTOR);
            let mut phase_buf = [0.0f32; LANES_PER_VECTOR];
            let mut ratio_buf = [0.0f32; LANES_PER_VECTOR];
            let mut mask_bits = [0u32; LANES_PER_VECTOR];
            if chunk == LANES_PER_VECTOR {
                mask_bits = [u32::MAX; LANES_PER_VECTOR];
            } else {
                phase_buf[..chunk].copy_from_slice(&phases[lane..lane + chunk]);
                ratio_buf[..chunk].copy_from_slice(&detune_ratios[lane..lane + chunk]);
                mask_bits[..chunk].fill(u32::MAX);
            }
            let active_mask = _mm256_loadu_ps(mask_bits.as_ptr().cast::<f32>());
            let mut phase = if chunk == LANES_PER_VECTOR {
                _mm256_loadu_ps(phases.as_ptr().add(lane))
            } else {
                _mm256_loadu_ps(phase_buf.as_ptr())
            };
            let ratios = if chunk == LANES_PER_VECTOR {
                _mm256_loadu_ps(detune_ratios.as_ptr().add(lane))
            } else {
                _mm256_loadu_ps(ratio_buf.as_ptr())
            };

            let voice_frequency = _mm256_mul_ps(frequency, ratios);
            let quotient = _mm256_div_ps(voice_frequency, rate);
            let wrapped = _mm256_cmp_ps::<_CMP_GE_OQ>(quotient, one);
            let dt = _mm256_and_ps(_mm256_blendv_ps(quotient, zero, wrapped), active_mask);
            let blep_dt = _mm256_blendv_ps(
                dt,
                _mm256_sub_ps(one, dt),
                _mm256_cmp_ps::<_CMP_GT_OQ>(dt, half),
            );
            let positive_dt = _mm256_cmp_ps::<_CMP_GT_OQ>(blep_dt, zero);
            let inverse = _mm256_div_ps(one, _mm256_blendv_ps(one, blep_dt, positive_dt));
            let one_minus_blep_dt = _mm256_sub_ps(one, blep_dt);
            // Conservative 4-frame BLEP/wrap-free upper bound (4*dt + rounding
            // margin guarantees neither the 3rd sample's BLEP check nor the 4th
            // advance can round onto or past `one_minus_blep_dt`).
            let safe_hi4 = _mm256_sub_ps(
                one_minus_blep_dt,
                _mm256_add_ps(
                    _mm256_mul_ps(_mm256_set1_ps(4.0), dt),
                    _mm256_set1_ps(1.0e-5),
                ),
            );
            let active_bits = (1i32 << chunk) - 1;

            macro_rules! step_lanes_linear {
                () => {{
                    let raw = _mm256_sub_ps(_mm256_mul_ps(two, phase), one);
                    phase = _mm256_add_ps(phase, dt);
                    raw
                }};
            }

            macro_rules! step_lanes {
                () => {{
                    let value = _mm256_sub_ps(_mm256_mul_ps(two, phase), one);
                    let low_mask = _mm256_cmp_ps::<_CMP_LT_OQ>(phase, blep_dt);
                    let high_mask = _mm256_cmp_ps::<_CMP_GT_OQ>(phase, one_minus_blep_dt);
                    let low_position = _mm256_mul_ps(phase, inverse);
                    let low_blep = _mm256_sub_ps(
                        _mm256_sub_ps(
                            _mm256_mul_ps(two, low_position),
                            _mm256_mul_ps(low_position, low_position),
                        ),
                        one,
                    );
                    let high_position = _mm256_mul_ps(_mm256_sub_ps(phase, one), inverse);
                    let high_blep = _mm256_add_ps(
                        _mm256_add_ps(
                            _mm256_mul_ps(high_position, high_position),
                            _mm256_mul_ps(two, high_position),
                        ),
                        one,
                    );
                    let blep = _mm256_blendv_ps(
                        _mm256_blendv_ps(zero, high_blep, high_mask),
                        low_blep,
                        low_mask,
                    );
                    let raw = _mm256_sub_ps(value, blep);
                    let advanced = _mm256_add_ps(phase, dt);
                    phase = _mm256_blendv_ps(
                        advanced,
                        _mm256_sub_ps(advanced, one),
                        _mm256_cmp_ps::<_CMP_GT_OQ>(advanced, one),
                    );
                    raw
                }};
            }

            macro_rules! step_4_frames {
                () => {{
                    let safe = _mm256_and_ps(
                        _mm256_cmp_ps::<_CMP_GE_OQ>(phase, blep_dt),
                        _mm256_cmp_ps::<_CMP_LT_OQ>(phase, safe_hi4),
                    );
                    if (_mm256_movemask_ps(safe) & active_bits) == active_bits {
                        (
                            step_lanes_linear!(),
                            step_lanes_linear!(),
                            step_lanes_linear!(),
                            step_lanes_linear!(),
                        )
                    } else {
                        (step_lanes!(), step_lanes!(), step_lanes!(), step_lanes!())
                    }
                }};
            }

            // Generate 8 frames of 8 lanes, transpose into per-lane frame
            // vectors, and accumulate in exact lane order `0..chunk` so output
            // matches `render_static_supersaw_lanes` bit-for-bit.
            let mut k = 0usize;
            while k + 8 <= frames {
                let (r0, r1, r2, r3) = step_4_frames!();
                let (r4, r5, r6, r7) = step_4_frames!();

                let t0 = _mm256_unpacklo_ps(r0, r1);
                let t1 = _mm256_unpackhi_ps(r0, r1);
                let t2 = _mm256_unpacklo_ps(r2, r3);
                let t3 = _mm256_unpackhi_ps(r2, r3);
                let t4 = _mm256_unpacklo_ps(r4, r5);
                let t5 = _mm256_unpackhi_ps(r4, r5);
                let t6 = _mm256_unpacklo_ps(r6, r7);
                let t7 = _mm256_unpackhi_ps(r6, r7);

                let s0 = _mm256_shuffle_ps::<0x44>(t0, t2);
                let s1 = _mm256_shuffle_ps::<0xEE>(t0, t2);
                let s2 = _mm256_shuffle_ps::<0x44>(t1, t3);
                let s3 = _mm256_shuffle_ps::<0xEE>(t1, t3);
                let s4 = _mm256_shuffle_ps::<0x44>(t4, t6);
                let s5 = _mm256_shuffle_ps::<0xEE>(t4, t6);
                let s6 = _mm256_shuffle_ps::<0x44>(t5, t7);
                let s7 = _mm256_shuffle_ps::<0xEE>(t5, t7);

                let (mut acc_l, mut acc_r) = if first_chunk {
                    (zero, zero)
                } else {
                    (
                        _mm256_loadu_ps(out_l.as_ptr().add(k)),
                        _mm256_loadu_ps(out_r.as_ptr().add(k)),
                    )
                };
                macro_rules! acc_col {
                    ($col:expr, $ml:expr, $mr:expr) => {{
                        let c: __m256 = $col;
                        acc_l = _mm256_add_ps(acc_l, _mm256_mul_ps(c, $ml));
                        acc_r = _mm256_add_ps(acc_r, _mm256_mul_ps(c, $mr));
                    }};
                }
                acc_col!(_mm256_permute2f128_ps::<0x20>(s0, s4), gl_v, gr_v);
                if chunk > 1 {
                    acc_col!(_mm256_permute2f128_ps::<0x20>(s1, s5), gr_v, gl_v);
                }
                if chunk > 2 {
                    acc_col!(_mm256_permute2f128_ps::<0x20>(s2, s6), gl_v, gr_v);
                }
                if chunk > 3 {
                    acc_col!(_mm256_permute2f128_ps::<0x20>(s3, s7), gr_v, gl_v);
                }
                if chunk > 4 {
                    acc_col!(_mm256_permute2f128_ps::<0x31>(s0, s4), gl_v, gr_v);
                }
                if chunk > 5 {
                    acc_col!(_mm256_permute2f128_ps::<0x31>(s1, s5), gr_v, gl_v);
                }
                if chunk > 6 {
                    acc_col!(_mm256_permute2f128_ps::<0x31>(s2, s6), gl_v, gr_v);
                }
                if chunk > 7 {
                    acc_col!(_mm256_permute2f128_ps::<0x31>(s3, s7), gr_v, gl_v);
                }
                _mm256_storeu_ps(out_l.as_mut_ptr().add(k), acc_l);
                _mm256_storeu_ps(out_r.as_mut_ptr().add(k), acc_r);
                k += 8;
            }

            while k < frames {
                let raw = step_lanes!();
                let mut values = [0.0f32; LANES_PER_VECTOR];
                _mm256_storeu_ps(values.as_mut_ptr(), raw);
                let (mut l, mut r) = if first_chunk {
                    (0.0f32, 0.0f32)
                } else {
                    (out_l[k], out_r[k])
                };
                let (mut gl, mut gr) = (gain_l, gain_r);
                for &v in values.iter().take(chunk) {
                    l += v * gl;
                    r += v * gr;
                    std::mem::swap(&mut gl, &mut gr);
                }
                out_l[k] = l;
                out_r[k] = r;
                k += 1;
            }

            if chunk == LANES_PER_VECTOR {
                _mm256_storeu_ps(phases.as_mut_ptr().add(lane), phase);
            } else {
                _mm256_storeu_ps(phase_buf.as_mut_ptr(), phase);
                phases[lane..lane + chunk].copy_from_slice(&phase_buf[..chunk]);
            }
            lane += LANES_PER_VECTOR;
        }
    }
}

/// # Safety
///
/// The caller must establish AVX2 support, valid slice bounds, and ascending
/// finite, nondecreasing detune ratios prepared by `PreparedSupersaw`.
#[target_feature(enable = "avx2")]
unsafe fn avx2_render_static_lanes(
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
    // Each vector starts below `vectorized`, so all eight loaded/stored lanes
    // are within both prepared slices.
    unsafe {
        let zero = _mm256_setzero_ps();
        let half = _mm256_set1_ps(0.5);
        let one = _mm256_set1_ps(1.0);
        let two = _mm256_set1_ps(2.0);
        let frequency = _mm256_set1_ps(frequency_hz);
        let rate = _mm256_set1_ps(sample_rate);

        while lane < vectorized {
            let phase = _mm256_loadu_ps(phases.as_ptr().add(lane));
            let ratios = _mm256_loadu_ps(detune_ratios.as_ptr().add(lane));
            let voice_frequency = _mm256_mul_ps(frequency, ratios);
            let quotient = _mm256_div_ps(voice_frequency, rate);

            // The validated quotient is in (0, 1], where rem_euclid(1) is
            // either the quotient or zero at the rounded upper endpoint.
            let wrapped = _mm256_cmp_ps::<_CMP_GE_OQ>(quotient, one);
            let dt = _mm256_blendv_ps(quotient, zero, wrapped);
            let blep_dt = _mm256_blendv_ps(
                dt,
                _mm256_sub_ps(one, dt),
                _mm256_cmp_ps::<_CMP_GT_OQ>(dt, half),
            );
            // The scalar returns before dividing when the step is zero.
            // Substitute one in those lanes so masked-off calculations do
            // not introduce a floating-point divide-by-zero exception.
            let positive_dt = _mm256_cmp_ps::<_CMP_GT_OQ>(blep_dt, zero);
            let inverse = _mm256_div_ps(one, _mm256_blendv_ps(one, blep_dt, positive_dt));

            let value = _mm256_sub_ps(_mm256_mul_ps(two, phase), one);
            let low_position = _mm256_mul_ps(phase, inverse);
            let low_blep = _mm256_sub_ps(
                _mm256_sub_ps(
                    _mm256_mul_ps(two, low_position),
                    _mm256_mul_ps(low_position, low_position),
                ),
                one,
            );
            let high_position = _mm256_mul_ps(_mm256_sub_ps(phase, one), inverse);
            let high_blep = _mm256_add_ps(
                _mm256_add_ps(
                    _mm256_mul_ps(high_position, high_position),
                    _mm256_mul_ps(two, high_position),
                ),
                one,
            );
            let low_mask = _mm256_cmp_ps::<_CMP_LT_OQ>(phase, blep_dt);
            let high_mask = _mm256_cmp_ps::<_CMP_GT_OQ>(phase, _mm256_sub_ps(one, blep_dt));
            let blep = _mm256_blendv_ps(
                _mm256_blendv_ps(zero, high_blep, high_mask),
                low_blep,
                low_mask,
            );
            let samples = _mm256_sub_ps(value, blep);

            // An exact cycle end stays 1.0, as `next_saw_phase` keeps it.
            let advanced = _mm256_add_ps(phase, dt);
            let next = _mm256_blendv_ps(
                advanced,
                _mm256_sub_ps(advanced, one),
                _mm256_cmp_ps::<_CMP_GT_OQ>(advanced, one),
            );
            _mm256_storeu_ps(phases.as_mut_ptr().add(lane), next);

            let mut values = [0.0f32; LANES_PER_VECTOR];
            _mm256_storeu_ps(values.as_mut_ptr(), samples);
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
    fn avx2_matches_scalar_bit_for_bit_over_stateful_renders() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        let ratios = ratios();
        // Miri interprets each frame, so the count is small there.
        let frames = if cfg!(miri) { 8 } else { 4096 };
        for count in [8, 9, 15, 16, 31, 32] {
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
                    // SAFETY: the test checked AVX2 and provides valid arrays.
                    let actual = unsafe {
                        avx2_render_static_lanes(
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
    fn avx2_falls_back_exactly_for_non_vectorizable_frequencies() {
        if !std::arch::is_x86_feature_detected!("avx2") {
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
            // SAFETY: the test checked AVX2 and provides valid arrays.
            let actual = unsafe {
                avx2_render_static_lanes(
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
    fn avx2_keeps_an_exact_cycle_end_as_the_render_path_does() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        let ratios = [1.0f32; TEST_LANES];
        let mut expected_phases = [0.75f32; TEST_LANES];
        let mut actual_phases = expected_phases;
        for frame in 0..8 {
            let expected = render_static_supersaw_lanes(
                &mut expected_phases,
                &ratios,
                17,
                12_000.0,
                48_000.0,
                (0.3, 0.7),
            );
            if frame == 0 {
                assert_eq!(expected_phases[0], 1.0);
            }
            // SAFETY: the test checked the feature and provides valid arrays.
            let actual = unsafe {
                avx2_render_static_lanes(
                    &mut actual_phases,
                    &ratios,
                    17,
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
    fn avx2_block_matches_scalar_bit_for_bit() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        let ratios = ratios();
        let frames = if cfg!(miri) { 19 } else { 133 };
        for count in [2, 5, 7, 8, 9, 16] {
            for (frequency_hz, sample_rate, pan_gains) in
                [(55.0, 44_100.0, (0.2, 0.9)), (440.0, 48_000.0, (0.7, 0.3))]
            {
                let mut expected_phases = phases();
                let mut actual_phases = expected_phases;
                let mut exp_l = vec![0.0f32; frames];
                let mut exp_r = vec![0.0f32; frames];
                let mut act_l = vec![0.0f32; frames];
                let mut act_r = vec![0.0f32; frames];
                crate::supersaw_kernel::render_static_supersaw_block_scalar(
                    &mut expected_phases,
                    &ratios,
                    count,
                    frequency_hz,
                    sample_rate,
                    pan_gains,
                    &mut exp_l,
                    &mut exp_r,
                );
                // SAFETY: AVX2 checked above and arrays have valid bounds.
                unsafe {
                    avx2_render_static_block(
                        &mut actual_phases,
                        &ratios,
                        count,
                        frequency_hz,
                        sample_rate,
                        pan_gains,
                        &mut act_l,
                        &mut act_r,
                    );
                }
                for frame in 0..frames {
                    assert_eq!(
                        act_l[frame].to_bits(),
                        exp_l[frame].to_bits(),
                        "L {count}:{frame}"
                    );
                    assert_eq!(
                        act_r[frame].to_bits(),
                        exp_r[frame].to_bits(),
                        "R {count}:{frame}"
                    );
                }
                for lane in 0..count {
                    assert_eq!(
                        actual_phases[lane].to_bits(),
                        expected_phases[lane].to_bits(),
                        "phase {count}:{lane}"
                    );
                }
            }
        }
    }
}
