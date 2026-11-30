//! x86 AVX2 kernels for periodic-wave and FM table interpolation.
//!
//! Uses direct 64-bit pair loads (`[table[i], table[i + 1]]`) instead of
//! `vgatherdps` to avoid gather-mitigation throughput stalls, and provides
//! 4-voice parallel AVX2 kernels for polyphonic oscillators and 2-op sine FM.
//! Phase arithmetic stays in `f64` and FMA is deliberately avoided so results
//! match the scalar path bit-for-bit.

#[cfg(target_arch = "x86")]
use std::arch::x86::{
    __m128, __m128i, _CMP_GE_OQ, _CMP_LT_OQ, _MM_FROUND_NO_EXC, _MM_FROUND_TO_ZERO, _mm_add_ps,
    _mm_and_si128, _mm_castsi128_ps, _mm_cvtsi128_si32, _mm_cvtss_f32, _mm_extract_epi32,
    _mm_loadl_epi64, _mm_loadu_ps, _mm_movehl_ps, _mm_movelh_ps, _mm_mul_ps, _mm_set1_epi32,
    _mm_set1_ps, _mm_shuffle_ps, _mm_storeu_ps, _mm_sub_ps, _mm_unpackhi_ps, _mm_unpacklo_epi64,
    _mm_unpacklo_ps, _mm256_add_pd, _mm256_and_pd, _mm256_cmp_pd, _mm256_cvtepi32_pd,
    _mm256_cvtpd_ps, _mm256_cvtps_pd, _mm256_cvttpd_epi32, _mm256_floor_pd, _mm256_loadu_pd,
    _mm256_movemask_pd, _mm256_mul_pd, _mm256_round_pd, _mm256_set1_pd, _mm256_setr_pd,
    _mm256_storeu_pd, _mm256_sub_pd,
};
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::{
    __m128, __m128i, _CMP_GE_OQ, _CMP_LT_OQ, _MM_FROUND_NO_EXC, _MM_FROUND_TO_ZERO, _mm_add_ps,
    _mm_and_si128, _mm_castsi128_ps, _mm_cvtsi128_si64, _mm_cvtss_f32, _mm_extract_epi64,
    _mm_loadl_epi64, _mm_loadu_ps, _mm_movehl_ps, _mm_movelh_ps, _mm_mul_ps, _mm_set1_epi32,
    _mm_set1_ps, _mm_shuffle_ps, _mm_storeu_ps, _mm_sub_ps, _mm_unpackhi_ps, _mm_unpacklo_epi64,
    _mm_unpacklo_ps, _mm256_add_pd, _mm256_and_pd, _mm256_cmp_pd, _mm256_cvtepi32_pd,
    _mm256_cvtpd_ps, _mm256_cvtps_pd, _mm256_cvttpd_epi32, _mm256_floor_pd, _mm256_loadu_pd,
    _mm256_movemask_pd, _mm256_mul_pd, _mm256_round_pd, _mm256_set1_pd, _mm256_setr_pd,
    _mm256_storeu_pd, _mm256_sub_pd,
};

use super::OscillatorKernel;

pub(super) const AVX2: OscillatorKernel = OscillatorKernel {
    render_single_fast: avx2_render_single_fast,
    render_dual_fast: avx2_render_dual_fast,
    sample_from_vi: avx2_sample_from_vi,
    render_dual_x4: avx2_render_dual_x4,
    render_sine_fm_x4: avx2_render_sine_fm_x4,
    render_sine_fm_x4_mix: avx2_render_sine_fm_x4_mix,
    render_sine_fm_1: avx2_render_sine_fm_1,
};

/// Unpack four non-negative `u32` indices from `idx` using two 64-bit transfers
/// on x86_64 (halving SIMD-to-GPR extract pressure) or four 32-bit transfers on x86.
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn unpack_idx4(idx: __m128i) -> [usize; 4] {
    #[cfg(target_arch = "x86_64")]
    {
        let q0 = _mm_cvtsi128_si64(idx) as u64;
        let q1 = _mm_extract_epi64::<1>(idx) as u64;
        [
            (q0 as u32) as usize,
            (q0 >> 32) as usize,
            (q1 as u32) as usize,
            (q1 >> 32) as usize,
        ]
    }
    #[cfg(target_arch = "x86")]
    {
        [
            _mm_cvtsi128_si32(idx) as usize,
            _mm_extract_epi32::<1>(idx) as usize,
            _mm_extract_epi32::<2>(idx) as usize,
            _mm_extract_epi32::<3>(idx) as usize,
        ]
    }
}

/// Load four adjacent `(table[i], table[i + 1])` pairs from one guard-padded
/// table using four pipelined 64-bit loads (`vmovq`), returning `(a0, a1)`.
///
/// # Safety
///
/// Caller must establish AVX2 and every lane of `idx` must lie in `0..=mask`
/// where `base` points to at least `mask + 2` contiguous `f32` values.
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn load_pair_same_4(base: *const f32, idx: __m128i) -> (__m128, __m128) {
    // SAFETY: AVX2 enabled and each `i* <= mask`, so `i*..=i*+1` (8 bytes) lies in bounds.
    unsafe {
        let [i0, i1, i2, i3] = unpack_idx4(idx);
        let p0 = _mm_loadl_epi64(base.add(i0).cast());
        let p1 = _mm_loadl_epi64(base.add(i1).cast());
        let p2 = _mm_loadl_epi64(base.add(i2).cast());
        let p3 = _mm_loadl_epi64(base.add(i3).cast());
        let lo = _mm_castsi128_ps(_mm_unpacklo_epi64(p0, p1));
        let hi = _mm_castsi128_ps(_mm_unpacklo_epi64(p2, p3));
        (
            _mm_shuffle_ps::<0x88>(lo, hi),
            _mm_shuffle_ps::<0xDD>(lo, hi),
        )
    }
}

/// Load four adjacent `(bases[j][i[j]], bases[j][i[j] + 1])` pairs across
/// four independent guard-padded tables using pre-unpacked indices.
///
/// # Safety
///
/// Caller must establish AVX2 and every index `i[j]` must lie in `0..=mask`
/// where `bases[j]` points to at least `mask + 2` contiguous `f32` values.
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn load_pair_diff_4_idx(bases: [*const f32; 4], i: [usize; 4]) -> (__m128, __m128) {
    // SAFETY: each `i[j] <= mask`, so `i[j]..=i[j]+1` (8 bytes) lies in bounds of `bases[j]`.
    unsafe {
        let p0 = _mm_loadl_epi64(bases[0].add(i[0]).cast());
        let p1 = _mm_loadl_epi64(bases[1].add(i[1]).cast());
        let p2 = _mm_loadl_epi64(bases[2].add(i[2]).cast());
        let p3 = _mm_loadl_epi64(bases[3].add(i[3]).cast());
        let lo = _mm_castsi128_ps(_mm_unpacklo_epi64(p0, p1));
        let hi = _mm_castsi128_ps(_mm_unpacklo_epi64(p2, p3));
        (
            _mm_shuffle_ps::<0x88>(lo, hi),
            _mm_shuffle_ps::<0xDD>(lo, hi),
        )
    }
}

/// Transpose four 4-voice vectors (`o0..o3` for frames `k..k+4`) and store
/// four contiguous `f32` samples into each output channel.
///
/// # Safety
///
/// Caller must establish AVX2 and `p[j].add(k..k+4)` must be valid for writes.
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn transpose_store_4x4(
    p: [*mut f32; 4],
    k: usize,
    o0: __m128,
    o1: __m128,
    o2: __m128,
    o3: __m128,
) {
    let u0 = _mm_unpacklo_ps(o0, o1);
    let u1 = _mm_unpacklo_ps(o2, o3);
    let u2 = _mm_unpackhi_ps(o0, o1);
    let u3 = _mm_unpackhi_ps(o2, o3);
    // SAFETY: caller verified `k + 4 <= frames` for all four slices.
    unsafe {
        _mm_storeu_ps(p[0].add(k), _mm_movelh_ps(u0, u1));
        _mm_storeu_ps(p[1].add(k), _mm_movehl_ps(u1, u0));
        _mm_storeu_ps(p[2].add(k), _mm_movelh_ps(u2, u3));
        _mm_storeu_ps(p[3].add(k), _mm_movehl_ps(u3, u2));
    }
}

/// # Safety
///
/// Caller must establish AVX2, `table.len() > mask + 1`, power-of-two
/// `size = (mask + 1) as f64`, and `phase, step in [0, 1)`.
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn avx2_render_single_fast(
    table: &[f32],
    phase: f64,
    step: f64,
    size: f64,
    inv_size: f64,
    mask: usize,
    out: &mut [f32],
) -> f64 {
    let mut vi = phase * size;
    let vi_step = step * size;
    let safe_hi = size - (4.0 * vi_step + 1.0e-6);
    let mask_v = _mm_set1_epi32(mask as i32);
    let base = table.as_ptr();

    let (chunks, remainder) = out.as_chunks_mut::<4>();
    for chunk in chunks {
        if vi < safe_hi {
            let v0 = vi;
            let v1 = v0 + vi_step;
            let v2 = v1 + vi_step;
            let v3 = v2 + vi_step;
            vi = v3 + vi_step;
            // SAFETY: target_feature enables AVX2 and masked indices lie in `0..=mask`.
            unsafe {
                let pd = _mm256_setr_pd(v0, v1, v2, v3);
                let idx_raw = _mm256_cvttpd_epi32(pd);
                let idx = _mm_and_si128(idx_raw, mask_v);
                let frac = _mm256_cvtpd_ps(_mm256_sub_pd(pd, _mm256_cvtepi32_pd(idx_raw)));
                let (a0, a1) = load_pair_same_4(base, idx);
                let res = _mm_add_ps(a0, _mm_mul_ps(frac, _mm_sub_ps(a1, a0)));
                _mm_storeu_ps(chunk.as_mut_ptr(), res);
            }
        } else {
            for slot in chunk.iter_mut() {
                let i = (vi as usize) & mask;
                let f = (vi - i as f64) as f32;
                *slot = table[i] + f * (table[i + 1] - table[i]);
                vi += vi_step;
                if vi >= size {
                    vi -= size;
                }
            }
        }
    }
    for slot in remainder {
        let i = (vi as usize) & mask;
        let f = (vi - i as f64) as f32;
        *slot = table[i] + f * (table[i + 1] - table[i]);
        vi += vi_step;
        if vi >= size {
            vi -= size;
        }
    }
    vi * inv_size
}

/// # Safety
///
/// Caller must establish AVX2, `higher.len() > mask + 1`, `lower.len() > mask + 1`,
/// power-of-two `size = (mask + 1) as f64`, and `phase, step in [0, 1)`.
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn avx2_render_dual_fast(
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
    let mut vi = phase * size;
    let vi_step = step * size;
    let safe_hi = size - (4.0 * vi_step + 1.0e-6);
    let mask_v = _mm_set1_epi32(mask as i32);
    let rf_v = _mm_set1_ps(range_fraction);
    let h_base = higher.as_ptr();
    let l_base = lower.as_ptr();

    let (chunks, remainder) = out.as_chunks_mut::<4>();
    for chunk in chunks {
        if vi < safe_hi {
            let v0 = vi;
            let v1 = v0 + vi_step;
            let v2 = v1 + vi_step;
            let v3 = v2 + vi_step;
            vi = v3 + vi_step;
            // SAFETY: target_feature enables AVX2 and masked indices lie in `0..=mask`.
            unsafe {
                let pd = _mm256_setr_pd(v0, v1, v2, v3);
                let idx_raw = _mm256_cvttpd_epi32(pd);
                let idx = _mm_and_si128(idx_raw, mask_v);
                let frac = _mm256_cvtpd_ps(_mm256_sub_pd(pd, _mm256_cvtepi32_pd(idx_raw)));
                let (h0, h1) = load_pair_same_4(h_base, idx);
                let h = _mm_add_ps(h0, _mm_mul_ps(frac, _mm_sub_ps(h1, h0)));
                let (l0, l1) = load_pair_same_4(l_base, idx);
                let l = _mm_add_ps(l0, _mm_mul_ps(frac, _mm_sub_ps(l1, l0)));
                let res = _mm_add_ps(h, _mm_mul_ps(rf_v, _mm_sub_ps(l, h)));
                _mm_storeu_ps(chunk.as_mut_ptr(), res);
            }
        } else {
            for slot in chunk.iter_mut() {
                let i = (vi as usize) & mask;
                let f = (vi - i as f64) as f32;
                let h = higher[i] + f * (higher[i + 1] - higher[i]);
                let l = lower[i] + f * (lower[i + 1] - lower[i]);
                *slot = h + range_fraction * (l - h);
                vi += vi_step;
                if vi >= size {
                    vi -= size;
                }
            }
        }
    }
    for slot in remainder {
        let i = (vi as usize) & mask;
        let f = (vi - i as f64) as f32;
        let h = higher[i] + f * (higher[i + 1] - higher[i]);
        let l = lower[i] + f * (lower[i + 1] - lower[i]);
        *slot = h + range_fraction * (l - h);
        vi += vi_step;
        if vi >= size {
            vi -= size;
        }
    }
    vi * inv_size
}

/// # Safety
///
/// Caller must establish AVX2, `table.len() > mask + 1`, `vis.len() == out.len()`,
/// and every floored `vis` entry fits in `i32`.
#[target_feature(enable = "avx2")]
unsafe fn avx2_sample_from_vi(table: &[f32], vis: &[f64], mask: usize, out: &mut [f32]) {
    let mask_v = _mm_set1_epi32(mask as i32);
    let base = table.as_ptr();

    let len = vis.len().min(out.len());
    let mut pos = 0usize;
    while pos + 4 <= len {
        // SAFETY: target_feature enables AVX2 and `pos + 4 <= len`.
        unsafe {
            let pd = _mm256_loadu_pd(vis.as_ptr().add(pos));
            let fl = _mm256_floor_pd(pd);
            let idx = _mm_and_si128(_mm256_cvttpd_epi32(fl), mask_v);
            let frac = _mm256_cvtpd_ps(_mm256_sub_pd(pd, fl));
            let (a0, a1) = load_pair_same_4(base, idx);
            let res = _mm_add_ps(a0, _mm_mul_ps(frac, _mm_sub_ps(a1, a0)));
            _mm_storeu_ps(out.as_mut_ptr().add(pos), res);
        }
        pos += 4;
    }
    for (slot, &vi) in out[pos..len].iter_mut().zip(&vis[pos..len]) {
        let whole = vi.floor();
        let idx = whole as i64 as usize & mask;
        let frac = (vi - whole) as f32;
        *slot = table[idx] + frac * (table[idx + 1] - table[idx]);
    }
}

/// Four-voice parallel steady-frequency periodic-wave renderer with fused
/// constant envelope scaling.
///
/// # Safety
///
/// Caller must establish AVX2, every table holds at least `mask + 2` samples,
/// `phases` and `steps` lie in `[0, 1)`, and `outs[j].len() >= frames`.
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn avx2_render_dual_x4(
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
    if frames == 0 {
        return;
    }
    let h_ptrs = [
        highers[0].as_ptr(),
        highers[1].as_ptr(),
        highers[2].as_ptr(),
        highers[3].as_ptr(),
    ];
    let l_ptrs = [
        lowers[0].as_ptr(),
        lowers[1].as_ptr(),
        lowers[2].as_ptr(),
        lowers[3].as_ptr(),
    ];
    let [o0_s, o1_s, o2_s, o3_s] = outs;
    let out_ptrs = [
        o0_s.as_mut_ptr(),
        o1_s.as_mut_ptr(),
        o2_s.as_mut_ptr(),
        o3_s.as_mut_ptr(),
    ];
    let all_single = range_fractions == [0.0; 4];

    // SAFETY: AVX2 enabled and all slice bounds verified by caller.
    unsafe {
        let size_v = _mm256_set1_pd(size);
        let inv_size_v = _mm256_set1_pd(inv_size);
        let mask_v = _mm_set1_epi32(mask as i32);
        let mut vi = _mm256_mul_pd(_mm256_loadu_pd(phases.as_ptr()), size_v);
        let vi_step = _mm256_mul_pd(_mm256_loadu_pd(steps.as_ptr()), size_v);
        let four_step = _mm256_mul_pd(_mm256_set1_pd(4.0), vi_step);
        // 1e-6 margin (> 10^6 ULPs at size=4096) guarantees `v0..=v3` and `next_vi` stay `< size`.
        let safe_hi = _mm256_sub_pd(size_v, _mm256_add_pd(four_step, _mm256_set1_pd(1.0e-6)));
        let rf_v = _mm_loadu_ps(range_fractions.as_ptr());
        let env_v = _mm_loadu_ps(env_scales.as_ptr());

        macro_rules! eval_vi_x4 {
            ($cur:expr, $single:expr) => {{
                let idx_raw = _mm256_cvttpd_epi32($cur);
                let idx = _mm_and_si128(idx_raw, mask_v);
                let trunc = _mm256_round_pd::<{ _MM_FROUND_TO_ZERO | _MM_FROUND_NO_EXC }>($cur);
                let frac = _mm256_cvtpd_ps(_mm256_sub_pd($cur, trunc));
                let i = unpack_idx4(idx);
                let (h0, h1) = load_pair_diff_4_idx(h_ptrs, i);
                let h = _mm_add_ps(h0, _mm_mul_ps(frac, _mm_sub_ps(h1, h0)));
                let sample = if $single {
                    h
                } else {
                    let (l0, l1) = load_pair_diff_4_idx(l_ptrs, i);
                    let l = _mm_add_ps(l0, _mm_mul_ps(frac, _mm_sub_ps(l1, l0)));
                    _mm_add_ps(h, _mm_mul_ps(rf_v, _mm_sub_ps(l, h)))
                };
                _mm_mul_ps(sample, env_v)
            }};
        }

        macro_rules! step_wrap_x4 {
            ($single:expr) => {{
                let cur = vi;
                let next = _mm256_add_pd(cur, vi_step);
                let wrap = _mm256_cmp_pd::<_CMP_GE_OQ>(next, size_v);
                vi = _mm256_sub_pd(next, _mm256_and_pd(wrap, size_v));
                eval_vi_x4!(cur, $single)
            }};
        }

        let mut k = 0usize;
        if all_single {
            while k + 4 <= frames {
                let (s0, s1, s2, s3) =
                    if _mm256_movemask_pd(_mm256_cmp_pd::<_CMP_LT_OQ>(vi, safe_hi)) == 0b1111 {
                        let v0 = vi;
                        let v1 = _mm256_add_pd(v0, vi_step);
                        let v2 = _mm256_add_pd(v1, vi_step);
                        let v3 = _mm256_add_pd(v2, vi_step);
                        vi = _mm256_add_pd(v3, vi_step);
                        (
                            eval_vi_x4!(v0, true),
                            eval_vi_x4!(v1, true),
                            eval_vi_x4!(v2, true),
                            eval_vi_x4!(v3, true),
                        )
                    } else {
                        (
                            step_wrap_x4!(true),
                            step_wrap_x4!(true),
                            step_wrap_x4!(true),
                            step_wrap_x4!(true),
                        )
                    };
                transpose_store_4x4(out_ptrs, k, s0, s1, s2, s3);
                k += 4;
            }
            while k < frames {
                let s = step_wrap_x4!(true);
                *out_ptrs[0].add(k) = _mm_cvtss_f32(s);
                *out_ptrs[1].add(k) = _mm_cvtss_f32(_mm_shuffle_ps::<0x55>(s, s));
                *out_ptrs[2].add(k) = _mm_cvtss_f32(_mm_movehl_ps(s, s));
                *out_ptrs[3].add(k) = _mm_cvtss_f32(_mm_shuffle_ps::<0xFF>(s, s));
                k += 1;
            }
        } else {
            while k + 4 <= frames {
                let (s0, s1, s2, s3) =
                    if _mm256_movemask_pd(_mm256_cmp_pd::<_CMP_LT_OQ>(vi, safe_hi)) == 0b1111 {
                        let v0 = vi;
                        let v1 = _mm256_add_pd(v0, vi_step);
                        let v2 = _mm256_add_pd(v1, vi_step);
                        let v3 = _mm256_add_pd(v2, vi_step);
                        vi = _mm256_add_pd(v3, vi_step);
                        (
                            eval_vi_x4!(v0, false),
                            eval_vi_x4!(v1, false),
                            eval_vi_x4!(v2, false),
                            eval_vi_x4!(v3, false),
                        )
                    } else {
                        (
                            step_wrap_x4!(false),
                            step_wrap_x4!(false),
                            step_wrap_x4!(false),
                            step_wrap_x4!(false),
                        )
                    };
                transpose_store_4x4(out_ptrs, k, s0, s1, s2, s3);
                k += 4;
            }
            while k < frames {
                let s = step_wrap_x4!(false);
                *out_ptrs[0].add(k) = _mm_cvtss_f32(s);
                *out_ptrs[1].add(k) = _mm_cvtss_f32(_mm_shuffle_ps::<0x55>(s, s));
                *out_ptrs[2].add(k) = _mm_cvtss_f32(_mm_movehl_ps(s, s));
                *out_ptrs[3].add(k) = _mm_cvtss_f32(_mm_shuffle_ps::<0xFF>(s, s));
                k += 1;
            }
        }
        _mm256_storeu_pd(phases.as_mut_ptr(), _mm256_mul_pd(vi, inv_size_v));
    }
}

/// Four-voice parallel 2-op sine-carrier/sine-modulator FM renderer with fused
/// constant envelope scaling and software-pipelined 4-frame phase stepping.
///
/// # Safety
///
/// Caller must establish AVX2, `sine_padded.len() > mask + 1`, `mod_phases`
/// and `mod_steps` lie in `[0, 1)`, carrier `vi` stays within `i32` bounds
/// across `frames`, and `outs[j].len() >= frames`.
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn avx2_render_sine_fm_x4(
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
    if frames == 0 {
        return;
    }
    let base = sine_padded.as_ptr();
    let [o0_s, o1_s, o2_s, o3_s] = outs;
    let out_ptrs = [
        o0_s.as_mut_ptr(),
        o1_s.as_mut_ptr(),
        o2_s.as_mut_ptr(),
        o3_s.as_mut_ptr(),
    ];

    // SAFETY: AVX2 enabled and all bounds verified by caller.
    unsafe {
        let size_v = _mm256_set1_pd(size);
        let inv_size_v = _mm256_set1_pd(inv_size);
        let inv_sr_size_v = _mm256_set1_pd(inv_sr_size);
        let mask_v = _mm_set1_epi32(mask as i32);

        let mut mod_vi = _mm256_mul_pd(_mm256_loadu_pd(mod_phases.as_ptr()), size_v);
        let mod_step = _mm256_mul_pd(_mm256_loadu_pd(mod_steps.as_ptr()), size_v);
        let safe_mod_hi = _mm256_sub_pd(
            size_v,
            _mm256_add_pd(
                _mm256_mul_pd(_mm256_set1_pd(4.0), mod_step),
                _mm256_set1_pd(1.0e-6),
            ),
        );
        let mut car_vi = _mm256_mul_pd(_mm256_loadu_pd(car_phases.as_ptr()), size_v);
        let mut min_nonneg = [0.0f64; 4];
        for i in 0..4 {
            let max_step = (f64::from(car_freqs[i].abs())
                + f64::from((amounts[i] * op_bases[i]).abs()))
                * inv_sr_size
                + 1.0;
            min_nonneg[i] = 4.0 * max_step;
        }
        let min_nonneg_v = _mm256_loadu_pd(min_nonneg.as_ptr());

        let freq_v = _mm_loadu_ps(car_freqs.as_ptr());
        let amount_v = _mm_loadu_ps(amounts.as_ptr());
        let op_base_v = _mm_loadu_ps(op_bases.as_ptr());
        let env_v = _mm_loadu_ps(env_scales.as_ptr());

        macro_rules! eval_mod_delta {
            ($mvi:expr) => {{
                let midx_raw = _mm256_cvttpd_epi32($mvi);
                let midx = _mm_and_si128(midx_raw, mask_v);
                let mtrunc = _mm256_round_pd::<{ _MM_FROUND_TO_ZERO | _MM_FROUND_NO_EXC }>($mvi);
                let mfrac = _mm256_cvtpd_ps(_mm256_sub_pd($mvi, mtrunc));
                let (m0, m1) = load_pair_same_4(base, midx);
                let mod_out = _mm_add_ps(m0, _mm_mul_ps(mfrac, _mm_sub_ps(m1, m0)));
                let fm_offset = _mm_mul_ps(_mm_mul_ps(mod_out, amount_v), op_base_v);
                let car_freq = _mm_add_ps(freq_v, fm_offset);
                _mm256_mul_pd(_mm256_cvtps_pd(car_freq), inv_sr_size_v)
            }};
        }

        macro_rules! eval_car_out_nonneg {
            ($cvi:expr) => {{
                let cidx_raw = _mm256_cvttpd_epi32($cvi);
                let cidx = _mm_and_si128(cidx_raw, mask_v);
                let ctrunc = _mm256_round_pd::<{ _MM_FROUND_TO_ZERO | _MM_FROUND_NO_EXC }>($cvi);
                let cfrac = _mm256_cvtpd_ps(_mm256_sub_pd($cvi, ctrunc));
                let (c0, c1) = load_pair_same_4(base, cidx);
                let car_out = _mm_add_ps(c0, _mm_mul_ps(cfrac, _mm_sub_ps(c1, c0)));
                _mm_mul_ps(car_out, env_v)
            }};
        }

        macro_rules! eval_car_out {
            ($cvi:expr) => {{
                let car_fl = _mm256_floor_pd($cvi);
                let cidx = _mm_and_si128(_mm256_cvttpd_epi32(car_fl), mask_v);
                let cfrac = _mm256_cvtpd_ps(_mm256_sub_pd($cvi, car_fl));
                let (c0, c1) = load_pair_same_4(base, cidx);
                let car_out = _mm_add_ps(c0, _mm_mul_ps(cfrac, _mm_sub_ps(c1, c0)));
                _mm_mul_ps(car_out, env_v)
            }};
        }

        macro_rules! adv_mod_wrap {
            () => {{
                let cur = mod_vi;
                let next = _mm256_add_pd(cur, mod_step);
                let wrap = _mm256_cmp_pd::<_CMP_GE_OQ>(next, size_v);
                mod_vi = _mm256_sub_pd(next, _mm256_and_pd(wrap, size_v));
                cur
            }};
        }

        let mut k = 0usize;
        while k + 4 <= frames {
            let (mv0, mv1, mv2, mv3) =
                if _mm256_movemask_pd(_mm256_cmp_pd::<_CMP_LT_OQ>(mod_vi, safe_mod_hi)) == 0b1111 {
                    let v0 = mod_vi;
                    let v1 = _mm256_add_pd(v0, mod_step);
                    let v2 = _mm256_add_pd(v1, mod_step);
                    let v3 = _mm256_add_pd(v2, mod_step);
                    mod_vi = _mm256_add_pd(v3, mod_step);
                    (v0, v1, v2, v3)
                } else {
                    (
                        adv_mod_wrap!(),
                        adv_mod_wrap!(),
                        adv_mod_wrap!(),
                        adv_mod_wrap!(),
                    )
                };
            let cd0 = eval_mod_delta!(mv0);
            let cd1 = eval_mod_delta!(mv1);
            let cd2 = eval_mod_delta!(mv2);
            let cd3 = eval_mod_delta!(mv3);

            let nonneg =
                _mm256_movemask_pd(_mm256_cmp_pd::<_CMP_GE_OQ>(car_vi, min_nonneg_v)) == 0b1111;
            let cv0 = car_vi;
            let cv1 = _mm256_add_pd(cv0, cd0);
            let cv2 = _mm256_add_pd(cv1, cd1);
            let cv3 = _mm256_add_pd(cv2, cd2);
            car_vi = _mm256_add_pd(cv3, cd3);

            let (s0, s1, s2, s3) = if nonneg {
                (
                    eval_car_out_nonneg!(cv0),
                    eval_car_out_nonneg!(cv1),
                    eval_car_out_nonneg!(cv2),
                    eval_car_out_nonneg!(cv3),
                )
            } else {
                (
                    eval_car_out!(cv0),
                    eval_car_out!(cv1),
                    eval_car_out!(cv2),
                    eval_car_out!(cv3),
                )
            };
            transpose_store_4x4(out_ptrs, k, s0, s1, s2, s3);
            k += 4;
        }
        while k < frames {
            let mv = adv_mod_wrap!();
            let cd = eval_mod_delta!(mv);
            let s = eval_car_out!(car_vi);
            car_vi = _mm256_add_pd(car_vi, cd);
            *out_ptrs[0].add(k) = _mm_cvtss_f32(s);
            *out_ptrs[1].add(k) = _mm_cvtss_f32(_mm_shuffle_ps::<0x55>(s, s));
            *out_ptrs[2].add(k) = _mm_cvtss_f32(_mm_movehl_ps(s, s));
            *out_ptrs[3].add(k) = _mm_cvtss_f32(_mm_shuffle_ps::<0xFF>(s, s));
            k += 1;
        }

        _mm256_storeu_pd(mod_phases.as_mut_ptr(), _mm256_mul_pd(mod_vi, inv_size_v));
        let end_car = _mm256_mul_pd(car_vi, inv_size_v);
        let wrapped_car = _mm256_sub_pd(end_car, _mm256_floor_pd(end_car));
        _mm256_storeu_pd(car_phases.as_mut_ptr(), wrapped_car);
    }
}

/// Four-voice parallel 2-op sine FM renderer fused with exact-order stereo
/// orbit dry mix (and optional reverb send) in registers, eliminating per-voice
/// stack buffers and store-reload passes.
///
/// # Safety
///
/// Caller must establish AVX2, `sine_padded.len() > mask + 1`, `mod_phases`
/// and `mod_steps` lie in `[0, 1)`, carrier `vi` stays within `i32` bounds
/// across `frames`, and all output slices have length `>= frames`.
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn avx2_render_sine_fm_x4_mix(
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
    if frames == 0 {
        return;
    }
    let base = sine_padded.as_ptr();
    let ml_ptr = mix_l.as_mut_ptr();
    let mr_ptr = mix_r.as_mut_ptr();
    let all_pan_one = pan_gains == [1.0; 4];

    // SAFETY: AVX2 enabled and all bounds verified by caller.
    unsafe {
        let size_v = _mm256_set1_pd(size);
        let inv_size_v = _mm256_set1_pd(inv_size);
        let inv_sr_size_v = _mm256_set1_pd(inv_sr_size);
        let mask_v = _mm_set1_epi32(mask as i32);

        let mut mod_vi = _mm256_mul_pd(_mm256_loadu_pd(mod_phases.as_ptr()), size_v);
        let mod_step = _mm256_mul_pd(_mm256_loadu_pd(mod_steps.as_ptr()), size_v);
        let safe_mod_hi = _mm256_sub_pd(
            size_v,
            _mm256_add_pd(
                _mm256_mul_pd(_mm256_set1_pd(4.0), mod_step),
                _mm256_set1_pd(1.0e-6),
            ),
        );
        let mut car_vi = _mm256_mul_pd(_mm256_loadu_pd(car_phases.as_ptr()), size_v);
        let mut min_nonneg = [0.0f64; 4];
        for i in 0..4 {
            let max_step = (f64::from(car_freqs[i].abs())
                + f64::from((amounts[i] * op_bases[i]).abs()))
                * inv_sr_size
                + 1.0;
            min_nonneg[i] = 4.0 * max_step;
        }
        let min_nonneg_v = _mm256_loadu_pd(min_nonneg.as_ptr());

        let freq_v = _mm_loadu_ps(car_freqs.as_ptr());
        let amount_v = _mm_loadu_ps(amounts.as_ptr());
        let op_base_v = _mm_loadu_ps(op_bases.as_ptr());
        let env_v = _mm_loadu_ps(env_scales.as_ptr());
        let pan_v = _mm_loadu_ps(pan_gains.as_ptr());

        macro_rules! eval_mod_delta {
            ($mvi:expr) => {{
                let midx_raw = _mm256_cvttpd_epi32($mvi);
                let midx = _mm_and_si128(midx_raw, mask_v);
                let mtrunc = _mm256_round_pd::<{ _MM_FROUND_TO_ZERO | _MM_FROUND_NO_EXC }>($mvi);
                let mfrac = _mm256_cvtpd_ps(_mm256_sub_pd($mvi, mtrunc));
                let (m0, m1) = load_pair_same_4(base, midx);
                let mod_out = _mm_add_ps(m0, _mm_mul_ps(mfrac, _mm_sub_ps(m1, m0)));
                let fm_offset = _mm_mul_ps(_mm_mul_ps(mod_out, amount_v), op_base_v);
                let car_freq = _mm_add_ps(freq_v, fm_offset);
                _mm256_mul_pd(_mm256_cvtps_pd(car_freq), inv_sr_size_v)
            }};
        }

        macro_rules! eval_car_out_nonneg {
            ($cvi:expr) => {{
                let cidx_raw = _mm256_cvttpd_epi32($cvi);
                let cidx = _mm_and_si128(cidx_raw, mask_v);
                let ctrunc = _mm256_round_pd::<{ _MM_FROUND_TO_ZERO | _MM_FROUND_NO_EXC }>($cvi);
                let cfrac = _mm256_cvtpd_ps(_mm256_sub_pd($cvi, ctrunc));
                let (c0, c1) = load_pair_same_4(base, cidx);
                let car_out = _mm_add_ps(c0, _mm_mul_ps(cfrac, _mm_sub_ps(c1, c0)));
                _mm_mul_ps(car_out, env_v)
            }};
        }

        macro_rules! eval_car_out {
            ($cvi:expr) => {{
                let car_fl = _mm256_floor_pd($cvi);
                let cidx = _mm_and_si128(_mm256_cvttpd_epi32(car_fl), mask_v);
                let cfrac = _mm256_cvtpd_ps(_mm256_sub_pd($cvi, car_fl));
                let (c0, c1) = load_pair_same_4(base, cidx);
                let car_out = _mm_add_ps(c0, _mm_mul_ps(cfrac, _mm_sub_ps(c1, c0)));
                _mm_mul_ps(car_out, env_v)
            }};
        }

        macro_rules! adv_mod_wrap {
            () => {{
                let cur = mod_vi;
                let next = _mm256_add_pd(cur, mod_step);
                let wrap = _mm256_cmp_pd::<_CMP_GE_OQ>(next, size_v);
                mod_vi = _mm256_sub_pd(next, _mm256_and_pd(wrap, size_v));
                cur
            }};
        }

        macro_rules! step_4_samples {
            () => {{
                let (mv0, mv1, mv2, mv3) =
                    if _mm256_movemask_pd(_mm256_cmp_pd::<_CMP_LT_OQ>(mod_vi, safe_mod_hi))
                        == 0b1111
                    {
                        let v0 = mod_vi;
                        let v1 = _mm256_add_pd(v0, mod_step);
                        let v2 = _mm256_add_pd(v1, mod_step);
                        let v3 = _mm256_add_pd(v2, mod_step);
                        mod_vi = _mm256_add_pd(v3, mod_step);
                        (v0, v1, v2, v3)
                    } else {
                        (
                            adv_mod_wrap!(),
                            adv_mod_wrap!(),
                            adv_mod_wrap!(),
                            adv_mod_wrap!(),
                        )
                    };
                let cd0 = eval_mod_delta!(mv0);
                let cd1 = eval_mod_delta!(mv1);
                let cd2 = eval_mod_delta!(mv2);
                let cd3 = eval_mod_delta!(mv3);

                let nonneg =
                    _mm256_movemask_pd(_mm256_cmp_pd::<_CMP_GE_OQ>(car_vi, min_nonneg_v)) == 0b1111;
                let cv0 = car_vi;
                let cv1 = _mm256_add_pd(cv0, cd0);
                let cv2 = _mm256_add_pd(cv1, cd1);
                let cv3 = _mm256_add_pd(cv2, cd2);
                car_vi = _mm256_add_pd(cv3, cd3);

                let (mut s0, mut s1, mut s2, mut s3) = if nonneg {
                    (
                        eval_car_out_nonneg!(cv0),
                        eval_car_out_nonneg!(cv1),
                        eval_car_out_nonneg!(cv2),
                        eval_car_out_nonneg!(cv3),
                    )
                } else {
                    (
                        eval_car_out!(cv0),
                        eval_car_out!(cv1),
                        eval_car_out!(cv2),
                        eval_car_out!(cv3),
                    )
                };
                if !all_pan_one {
                    s0 = _mm_mul_ps(s0, pan_v);
                    s1 = _mm_mul_ps(s1, pan_v);
                    s2 = _mm_mul_ps(s2, pan_v);
                    s3 = _mm_mul_ps(s3, pan_v);
                }
                let u0 = _mm_unpacklo_ps(s0, s1);
                let u1 = _mm_unpacklo_ps(s2, s3);
                let u2 = _mm_unpackhi_ps(s0, s1);
                let u3 = _mm_unpackhi_ps(s2, s3);
                (
                    _mm_movelh_ps(u0, u1),
                    _mm_movehl_ps(u1, u0),
                    _mm_movelh_ps(u2, u3),
                    _mm_movehl_ps(u3, u2),
                )
            }};
        }

        let mut k = 0usize;
        if let Some((rev_l, rev_r, rev_wets)) = rev_out {
            let rl_ptr = rev_l.as_mut_ptr();
            let rr_ptr = rev_r.as_mut_ptr();
            let rw0 = _mm_set1_ps(rev_wets[0]);
            let rw1 = _mm_set1_ps(rev_wets[1]);
            let rw2 = _mm_set1_ps(rev_wets[2]);
            let rw3 = _mm_set1_ps(rev_wets[3]);
            while k + 4 <= frames {
                let (r0, r1, r2, r3) = step_4_samples!();
                let ml = _mm_loadu_ps(ml_ptr.add(k));
                let mr = _mm_loadu_ps(mr_ptr.add(k));
                let ml = _mm_add_ps(_mm_add_ps(_mm_add_ps(_mm_add_ps(ml, r0), r1), r2), r3);
                let mr = _mm_add_ps(_mm_add_ps(_mm_add_ps(_mm_add_ps(mr, r0), r1), r2), r3);
                _mm_storeu_ps(ml_ptr.add(k), ml);
                _mm_storeu_ps(mr_ptr.add(k), mr);

                let rv0 = _mm_mul_ps(r0, rw0);
                let rv1 = _mm_mul_ps(r1, rw1);
                let rv2 = _mm_mul_ps(r2, rw2);
                let rv3 = _mm_mul_ps(r3, rw3);
                let rl = _mm_loadu_ps(rl_ptr.add(k));
                let rr = _mm_loadu_ps(rr_ptr.add(k));
                let rl = _mm_add_ps(_mm_add_ps(_mm_add_ps(_mm_add_ps(rl, rv0), rv1), rv2), rv3);
                let rr = _mm_add_ps(_mm_add_ps(_mm_add_ps(_mm_add_ps(rr, rv0), rv1), rv2), rv3);
                _mm_storeu_ps(rl_ptr.add(k), rl);
                _mm_storeu_ps(rr_ptr.add(k), rr);
                k += 4;
            }
            while k < frames {
                let mv = adv_mod_wrap!();
                let cd = eval_mod_delta!(mv);
                let mut s = eval_car_out!(car_vi);
                if !all_pan_one {
                    s = _mm_mul_ps(s, pan_v);
                }
                car_vi = _mm256_add_pd(car_vi, cd);
                let v0 = _mm_cvtss_f32(s);
                let v1 = _mm_cvtss_f32(_mm_shuffle_ps::<0x55>(s, s));
                let v2 = _mm_cvtss_f32(_mm_movehl_ps(s, s));
                let v3 = _mm_cvtss_f32(_mm_shuffle_ps::<0xFF>(s, s));
                let mut ml = *ml_ptr.add(k);
                let mut mr = *mr_ptr.add(k);
                let mut rl = *rl_ptr.add(k);
                let mut rr = *rr_ptr.add(k);
                for (val, rw) in [v0, v1, v2, v3].into_iter().zip(rev_wets) {
                    let rs = val * rw;
                    ml += val;
                    mr += val;
                    rl += rs;
                    rr += rs;
                }
                *ml_ptr.add(k) = ml;
                *mr_ptr.add(k) = mr;
                *rl_ptr.add(k) = rl;
                *rr_ptr.add(k) = rr;
                k += 1;
            }
        } else {
            while k + 4 <= frames {
                let (r0, r1, r2, r3) = step_4_samples!();
                let ml = _mm_loadu_ps(ml_ptr.add(k));
                let mr = _mm_loadu_ps(mr_ptr.add(k));
                let ml = _mm_add_ps(_mm_add_ps(_mm_add_ps(_mm_add_ps(ml, r0), r1), r2), r3);
                let mr = _mm_add_ps(_mm_add_ps(_mm_add_ps(_mm_add_ps(mr, r0), r1), r2), r3);
                _mm_storeu_ps(ml_ptr.add(k), ml);
                _mm_storeu_ps(mr_ptr.add(k), mr);
                k += 4;
            }
            while k < frames {
                let mv = adv_mod_wrap!();
                let cd = eval_mod_delta!(mv);
                let mut s = eval_car_out!(car_vi);
                if !all_pan_one {
                    s = _mm_mul_ps(s, pan_v);
                }
                car_vi = _mm256_add_pd(car_vi, cd);
                let v0 = _mm_cvtss_f32(s);
                let v1 = _mm_cvtss_f32(_mm_shuffle_ps::<0x55>(s, s));
                let v2 = _mm_cvtss_f32(_mm_movehl_ps(s, s));
                let v3 = _mm_cvtss_f32(_mm_shuffle_ps::<0xFF>(s, s));
                let mut ml = *ml_ptr.add(k);
                let mut mr = *mr_ptr.add(k);
                for val in [v0, v1, v2, v3] {
                    ml += val;
                    mr += val;
                }
                *ml_ptr.add(k) = ml;
                *mr_ptr.add(k) = mr;
                k += 1;
            }
        }

        _mm256_storeu_pd(mod_phases.as_mut_ptr(), _mm256_mul_pd(mod_vi, inv_size_v));
        let end_car = _mm256_mul_pd(car_vi, inv_size_v);
        let wrapped_car = _mm256_sub_pd(end_car, _mm256_floor_pd(end_car));
        _mm256_storeu_pd(car_phases.as_mut_ptr(), wrapped_car);
    }
}

/// Single-voice single-pass 2-op sine FM renderer using AVX2 `vroundsd` and
/// direct table reads with zero intermediate stack buffers.
///
/// # Safety
///
/// Caller must establish AVX2, `sine_padded.len() > mask + 1`, `mod_phase`
/// and `mod_step` lie in `[0, 1)`, and carrier `vi` stays within `i32` range.
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn avx2_render_sine_fm_1(
    sine_padded: &[f32],
    mod_phase: f64,
    mod_step: f64,
    car_phase: f64,
    car_freq_base: f32,
    amount: f32,
    op_base: f32,
    size: f64,
    inv_size: f64,
    inv_sr_size: f64,
    mask: usize,
    out: &mut [f32],
) -> (f64, f64) {
    let mut mod_vi = mod_phase * size;
    let mod_step_vi = mod_step * size;
    let mut car_vi = car_phase * size;
    let ptr = sine_padded.as_ptr();
    for slot in out.iter_mut() {
        let mi = (mod_vi as usize) & mask;
        let mf = (mod_vi - mi as f64) as f32;
        // SAFETY: `mi <= mask` and `sine_padded.len() > mask + 1`.
        let (m0, m1) = unsafe { (*ptr.add(mi), *ptr.add(mi + 1)) };
        let mod_out = m0 + mf * (m1 - m0);
        mod_vi += mod_step_vi;
        if mod_vi >= size {
            mod_vi -= size;
        }

        let c_whole = car_vi.floor();
        let ci = (c_whole as i32 as usize) & mask;
        let cf = (car_vi - c_whole) as f32;
        // SAFETY: `ci <= mask` and `sine_padded.len() > mask + 1`.
        let (c0, c1) = unsafe { (*ptr.add(ci), *ptr.add(ci + 1)) };
        *slot = c0 + cf * (c1 - c0);

        let fm_offset = mod_out * amount * op_base;
        let car_freq = car_freq_base + fm_offset;
        car_vi += f64::from(car_freq) * inv_sr_size;
    }
    let end_car = car_vi * inv_size;
    (mod_vi * inv_size, end_car - end_car.floor())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn padded_table(size: usize, scale: f64) -> Vec<f32> {
        let mut table = Vec::with_capacity(size + 1);
        for i in 0..size {
            table.push(((i as f64 / size as f64) * std::f64::consts::TAU * scale).sin() as f32);
        }
        table.push(table[0]);
        table
    }

    #[test]
    fn avx2_single_and_dual_match_scalar_bit_for_bit() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        let size = 64usize;
        let mask = size - 1;
        let higher = padded_table(size, 1.0);
        let lower = padded_table(size, 2.0);
        let frames = if cfg!(miri) { 19 } else { 128 };
        for (phase, step, rf) in [(0.1234, 0.0173, 0.37f32), (0.97, 0.089, 0.61f32)] {
            let mut expected_single = vec![0.0f32; frames];
            let mut p = phase;
            for slot in &mut expected_single {
                let vi = p * size as f64;
                let i = vi as usize & mask;
                let f = (vi - i as f64) as f32;
                *slot = higher[i] + f * (higher[i + 1] - higher[i]);
                p += step;
                if p >= 1.0 {
                    p -= 1.0;
                }
            }
            let mut actual_single = vec![0.0f32; frames];
            // SAFETY: AVX2 checked above and table is guard-padded.
            let actual_p = unsafe {
                avx2_render_single_fast(
                    &higher,
                    phase,
                    step,
                    size as f64,
                    1.0 / size as f64,
                    mask,
                    &mut actual_single,
                )
            };
            assert_eq!(actual_p.to_bits(), p.to_bits());
            for (k, (a, e)) in actual_single.iter().zip(&expected_single).enumerate() {
                assert_eq!(a.to_bits(), e.to_bits(), "single[{k}]");
            }

            let mut expected_dual = vec![0.0f32; frames];
            let mut p = phase;
            for slot in &mut expected_dual {
                let vi = p * size as f64;
                let i = vi as usize & mask;
                let f = (vi - i as f64) as f32;
                let h = higher[i] + f * (higher[i + 1] - higher[i]);
                let l = lower[i] + f * (lower[i + 1] - lower[i]);
                *slot = h + rf * (l - h);
                p += step;
                if p >= 1.0 {
                    p -= 1.0;
                }
            }
            let mut actual_dual = vec![0.0f32; frames];
            // SAFETY: AVX2 checked above and tables are guard-padded.
            let actual_p = unsafe {
                avx2_render_dual_fast(
                    &higher,
                    &lower,
                    rf,
                    phase,
                    step,
                    size as f64,
                    1.0 / size as f64,
                    mask,
                    &mut actual_dual,
                )
            };
            assert_eq!(actual_p.to_bits(), p.to_bits());
            for (k, (a, e)) in actual_dual.iter().zip(&expected_dual).enumerate() {
                assert_eq!(a.to_bits(), e.to_bits(), "dual[{k}]");
            }
        }
    }

    #[test]
    fn avx2_sample_from_vi_matches_scalar_including_negative_phases() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        let size = 64usize;
        let mask = size - 1;
        let table = padded_table(size, 1.0);
        let len = if cfg!(miri) { 19 } else { 128 };
        let vis: Vec<f64> = (0..len).map(|i| (i as f64 - 11.37) * 7.25).collect();
        let mut expected = vec![0.0f32; len];
        for (slot, &vi) in expected.iter_mut().zip(&vis) {
            let whole = vi.floor();
            let idx = whole as i64 as usize & mask;
            let frac = (vi - whole) as f32;
            *slot = table[idx] + frac * (table[idx + 1] - table[idx]);
        }
        let mut actual = vec![0.0f32; len];
        // SAFETY: AVX2 checked above and table is guard-padded.
        unsafe { avx2_sample_from_vi(&table, &vis, mask, &mut actual) };
        for (k, (a, e)) in actual.iter().zip(&expected).enumerate() {
            assert_eq!(a.to_bits(), e.to_bits(), "vi[{k}]");
        }
    }

    #[test]
    fn avx2_dual_x4_and_fm_x4_match_scalar_bit_for_bit() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        let size = 64usize;
        let mask = size - 1;
        let h0 = padded_table(size, 1.0);
        let h1 = padded_table(size, 2.0);
        let l0 = padded_table(size, 3.0);
        let l1 = padded_table(size, 4.0);
        let frames = if cfg!(miri) { 11 } else { 67 };

        let init_phases = [0.11, 0.43, 0.87, 0.99];
        let steps = [0.013, 0.027, 0.041, 0.073];
        let rfs = [0.25f32, 0.0, 0.62, 0.81];
        let envs = [0.3f32, 0.5, 0.7, 0.9];
        let highers = [h0.as_slice(), h1.as_slice(), h0.as_slice(), h1.as_slice()];
        let lowers = [l0.as_slice(), l1.as_slice(), l1.as_slice(), l0.as_slice()];

        let mut exp_phases = init_phases;
        let mut exp_outs = [
            vec![0.0f32; frames],
            vec![0.0f32; frames],
            vec![0.0f32; frames],
            vec![0.0f32; frames],
        ];
        for v in 0..4 {
            let mut p = exp_phases[v];
            for slot in &mut exp_outs[v][..frames] {
                let vi = p * size as f64;
                let i = vi as usize & mask;
                let f = (vi - i as f64) as f32;
                let h = highers[v][i] + f * (highers[v][i + 1] - highers[v][i]);
                let l = lowers[v][i] + f * (lowers[v][i + 1] - lowers[v][i]);
                *slot = (h + rfs[v] * (l - h)) * envs[v];
                p += steps[v];
                if p >= 1.0 {
                    p -= 1.0;
                }
            }
            exp_phases[v] = p;
        }
        let mut act_phases = init_phases;
        let mut a0 = vec![0.0f32; frames];
        let mut a1 = vec![0.0f32; frames];
        let mut a2 = vec![0.0f32; frames];
        let mut a3 = vec![0.0f32; frames];
        // SAFETY: AVX2 checked above and tables are guard-padded.
        unsafe {
            avx2_render_dual_x4(
                highers,
                lowers,
                rfs,
                &mut act_phases,
                steps,
                envs,
                size as f64,
                1.0 / size as f64,
                mask,
                [&mut a0, &mut a1, &mut a2, &mut a3],
                frames,
            );
        }
        let act_outs = [&a0, &a1, &a2, &a3];
        for v in 0..4 {
            assert_eq!(
                act_phases[v].to_bits(),
                exp_phases[v].to_bits(),
                "dual_x4 phase {v}"
            );
            for k in 0..frames {
                assert_eq!(
                    act_outs[v][k].to_bits(),
                    exp_outs[v][k].to_bits(),
                    "dual_x4[{v}][{k}]"
                );
            }
        }

        // FM x4 and FM 1 parity check.
        let sr = 44_100.0f64;
        let inv_sr_size = size as f64 / sr;
        let car_freqs = [220.0f32, 330.0, 440.0, 554.37];
        let amounts = [2.5f32, 4.0, 6.0, 1.5];
        let op_bases = [440.0f32, 660.0, 220.0, 880.0];
        let mod_steps = [440.0 / sr, 660.0 / sr, 220.0 / sr, 880.0 / sr];
        let mut exp_mod = [0.05, 0.25, 0.75, 0.98];
        let mut exp_car = [0.1, 0.3, 0.6, 0.9];
        let mut act_mod = exp_mod;
        let mut act_car = exp_car;
        for v in 0..4 {
            let mut mp = exp_mod[v];
            let mut cv = exp_car[v] * size as f64;
            for slot in &mut exp_outs[v][..frames] {
                let mvi = mp * size as f64;
                let mi = mvi as usize & mask;
                let mf = (mvi - mi as f64) as f32;
                let mod_out = h0[mi] + mf * (h0[mi + 1] - h0[mi]);
                mp += mod_steps[v];
                if mp >= 1.0 {
                    mp -= 1.0;
                }
                let cw = cv.floor();
                let ci = cw as i64 as usize & mask;
                let cf = (cv - cw) as f32;
                let car_out = h0[ci] + cf * (h0[ci + 1] - h0[ci]);
                *slot = car_out * envs[v];
                let car_freq = car_freqs[v] + mod_out * amounts[v] * op_bases[v];
                cv += f64::from(car_freq) * inv_sr_size;
            }
            exp_mod[v] = mp;
            let ep = cv / size as f64;
            exp_car[v] = ep - ep.floor();
        }
        // SAFETY: AVX2 checked above and `h0` is guard-padded.
        unsafe {
            avx2_render_sine_fm_x4(
                &h0,
                &mut act_mod,
                mod_steps,
                &mut act_car,
                car_freqs,
                amounts,
                op_bases,
                envs,
                size as f64,
                1.0 / size as f64,
                inv_sr_size,
                mask,
                [&mut a0, &mut a1, &mut a2, &mut a3],
                frames,
            );
        }
        let act_outs = [&a0, &a1, &a2, &a3];
        for v in 0..4 {
            assert_eq!(act_mod[v].to_bits(), exp_mod[v].to_bits(), "fm_x4 mod {v}");
            assert_eq!(act_car[v].to_bits(), exp_car[v].to_bits(), "fm_x4 car {v}");
            for k in 0..frames {
                assert_eq!(
                    act_outs[v][k].to_bits(),
                    exp_outs[v][k].to_bits(),
                    "fm_x4[{v}][{k}]"
                );
            }
        }
        let mut fm1_out = vec![0.0f32; frames];
        // SAFETY: AVX2 checked above and `h0` is guard-padded.
        let (fm1_mp, fm1_cp) = unsafe {
            avx2_render_sine_fm_1(
                &h0,
                0.05,
                mod_steps[0],
                0.1,
                car_freqs[0],
                amounts[0],
                op_bases[0],
                size as f64,
                1.0 / size as f64,
                inv_sr_size,
                mask,
                &mut fm1_out,
            )
        };
        assert_eq!(fm1_mp.to_bits(), exp_mod[0].to_bits());
        assert_eq!(fm1_cp.to_bits(), exp_car[0].to_bits());
        for k in 0..frames {
            assert_eq!(
                (fm1_out[k] * envs[0]).to_bits(),
                exp_outs[0][k].to_bits(),
                "fm1[{k}]"
            );
        }

        // FM x4 fused mix parity check (dry-only unit pan, and custom pan + reverb send).
        for (pan_gains, with_reverb) in [([1.0f32; 4], false), ([0.707f32, 0.5, 0.85, 1.0], true)] {
            let rev_wets = [0.25f32, 0.5, 0.6, 0.35];
            let mut exp_ml: Vec<f32> = (0..frames).map(|k| (k as f32) * 0.01 - 0.3).collect();
            let mut exp_mr: Vec<f32> = (0..frames).map(|k| (k as f32) * -0.02 + 0.4).collect();
            let mut exp_rl: Vec<f32> = (0..frames).map(|k| (k as f32) * 0.005).collect();
            let mut exp_rr: Vec<f32> = (0..frames).map(|k| (k as f32) * -0.005).collect();
            let mut act_ml = exp_ml.clone();
            let mut act_mr = exp_mr.clone();
            let mut act_rl = exp_rl.clone();
            let mut act_rr = exp_rr.clone();
            for k in 0..frames {
                for v in 0..4 {
                    let s = exp_outs[v][k] * pan_gains[v];
                    exp_ml[k] += s;
                    exp_mr[k] += s;
                    if with_reverb {
                        let rs = s * rev_wets[v];
                        exp_rl[k] += rs;
                        exp_rr[k] += rs;
                    }
                }
            }
            let mut mix_mod = [0.05, 0.25, 0.75, 0.98];
            let mut mix_car = [0.1, 0.3, 0.6, 0.9];
            let rev_arg = if with_reverb {
                Some((act_rl.as_mut_slice(), act_rr.as_mut_slice(), rev_wets))
            } else {
                None
            };
            // SAFETY: AVX2 checked above and `h0` is guard-padded.
            unsafe {
                avx2_render_sine_fm_x4_mix(
                    &h0,
                    &mut mix_mod,
                    mod_steps,
                    &mut mix_car,
                    car_freqs,
                    amounts,
                    op_bases,
                    envs,
                    pan_gains,
                    size as f64,
                    1.0 / size as f64,
                    inv_sr_size,
                    mask,
                    &mut act_ml,
                    &mut act_mr,
                    rev_arg,
                    frames,
                );
            }
            for v in 0..4 {
                assert_eq!(
                    mix_mod[v].to_bits(),
                    exp_mod[v].to_bits(),
                    "fm_x4_mix mod {v}"
                );
                assert_eq!(
                    mix_car[v].to_bits(),
                    exp_car[v].to_bits(),
                    "fm_x4_mix car {v}"
                );
            }
            for k in 0..frames {
                assert_eq!(
                    act_ml[k].to_bits(),
                    exp_ml[k].to_bits(),
                    "fm_x4_mix ml[{k}]"
                );
                assert_eq!(
                    act_mr[k].to_bits(),
                    exp_mr[k].to_bits(),
                    "fm_x4_mix mr[{k}]"
                );
                if with_reverb {
                    assert_eq!(
                        act_rl[k].to_bits(),
                        exp_rl[k].to_bits(),
                        "fm_x4_mix rl[{k}]"
                    );
                    assert_eq!(
                        act_rr[k].to_bits(),
                        exp_rr[k].to_bits(),
                        "fm_x4_mix rr[{k}]"
                    );
                }
            }
        }
    }
}
