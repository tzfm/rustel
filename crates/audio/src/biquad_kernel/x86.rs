//! x86 AVX2 / SSE2 batched `f64` Direct Form 1 biquad kernels.
//!
//! Two or four channels advance in parallel in `__m128d` / `__m256d` registers,
//! using in-register 4x4 SSE transposes to load/store contiguous `f32` slices
//! without scatter/gather stalls. FMA is deliberately not used.

#[cfg(target_arch = "x86")]
use std::arch::x86::{
    _mm_add_pd, _mm_cvtpd_ps, _mm_cvtps_pd, _mm_cvtss_f32, _mm_loadu_ps, _mm_movehl_ps,
    _mm_movelh_ps, _mm_mul_pd, _mm_setr_pd, _mm_shuffle_ps, _mm_storeu_pd, _mm_storeu_ps,
    _mm_sub_pd, _mm_unpackhi_ps, _mm_unpacklo_ps, _mm256_add_pd, _mm256_cvtpd_ps, _mm256_cvtps_pd,
    _mm256_mul_pd, _mm256_set1_pd, _mm256_setr_pd, _mm256_storeu_pd, _mm256_sub_pd,
};
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::{
    _mm_add_pd, _mm_cvtpd_ps, _mm_cvtps_pd, _mm_cvtss_f32, _mm_loadu_ps, _mm_movehl_ps,
    _mm_movelh_ps, _mm_mul_pd, _mm_setr_pd, _mm_shuffle_ps, _mm_storeu_pd, _mm_storeu_ps,
    _mm_sub_pd, _mm_unpackhi_ps, _mm_unpacklo_ps, _mm256_add_pd, _mm256_cvtpd_ps, _mm256_cvtps_pd,
    _mm256_mul_pd, _mm256_set1_pd, _mm256_setr_pd, _mm256_storeu_pd, _mm256_sub_pd,
};

use super::{BiquadKernel, BiquadLane};

pub(super) const AVX2: BiquadKernel = BiquadKernel {
    process_static_x8: avx2_process_static_x8,
    process_static_x4: avx2_process_static_x4,
    process_static_x2: sse2_process_static_x2,
};

/// # Safety
///
/// Caller must establish AVX2 and `bufs[i].len() >= frames` for all `i < 8`.
#[target_feature(enable = "avx2")]
unsafe fn avx2_process_static_x8(
    lanes: &mut [BiquadLane; 8],
    bufs: [&mut [f32]; 8],
    frames: usize,
) {
    if frames == 0 {
        return;
    }
    let l0 = lanes[0];
    let shared_coeffs = lanes[1..].iter().all(|l| {
        l.b0.to_bits() == l0.b0.to_bits()
            && l.b1.to_bits() == l0.b1.to_bits()
            && l.b2.to_bits() == l0.b2.to_bits()
            && l.a1.to_bits() == l0.a1.to_bits()
            && l.a2.to_bits() == l0.a2.to_bits()
    });
    let [s0, s1, s2, s3, s4, s5, s6, s7] = bufs;
    if !shared_coeffs {
        let mut a = [lanes[0], lanes[1], lanes[2], lanes[3]];
        let mut b = [lanes[4], lanes[5], lanes[6], lanes[7]];
        // SAFETY: AVX2 enabled and slice bounds verified by caller.
        unsafe {
            avx2_process_static_x4(&mut a, [s0, s1, s2, s3], frames);
            avx2_process_static_x4(&mut b, [s4, s5, s6, s7], frames);
        }
        lanes[0..4].copy_from_slice(&a);
        lanes[4..8].copy_from_slice(&b);
        return;
    }

    // SAFETY: AVX2 enabled and all eight slices have length `>= frames`.
    unsafe {
        let b0 = _mm256_set1_pd(l0.b0);
        let b1 = _mm256_set1_pd(l0.b1);
        let b2 = _mm256_set1_pd(l0.b2);
        let a1 = _mm256_set1_pd(l0.a1);
        let a2 = _mm256_set1_pd(l0.a2);

        let mut x1a = _mm256_setr_pd(lanes[0].x1, lanes[1].x1, lanes[2].x1, lanes[3].x1);
        let mut x2a = _mm256_setr_pd(lanes[0].x2, lanes[1].x2, lanes[2].x2, lanes[3].x2);
        let mut y1a = _mm256_setr_pd(lanes[0].y1, lanes[1].y1, lanes[2].y1, lanes[3].y1);
        let mut y2a = _mm256_setr_pd(lanes[0].y2, lanes[1].y2, lanes[2].y2, lanes[3].y2);

        let mut x1b = _mm256_setr_pd(lanes[4].x1, lanes[5].x1, lanes[6].x1, lanes[7].x1);
        let mut x2b = _mm256_setr_pd(lanes[4].x2, lanes[5].x2, lanes[6].x2, lanes[7].x2);
        let mut y1b = _mm256_setr_pd(lanes[4].y1, lanes[5].y1, lanes[6].y1, lanes[7].y1);
        let mut y2b = _mm256_setr_pd(lanes[4].y2, lanes[5].y2, lanes[6].y2, lanes[7].y2);

        let pa = [
            s0.as_mut_ptr(),
            s1.as_mut_ptr(),
            s2.as_mut_ptr(),
            s3.as_mut_ptr(),
        ];
        let pb = [
            s4.as_mut_ptr(),
            s5.as_mut_ptr(),
            s6.as_mut_ptr(),
            s7.as_mut_ptr(),
        ];

        macro_rules! load_4x4 {
            ($p:expr, $k:expr) => {{
                let r0 = _mm_loadu_ps($p[0].add($k));
                let r1 = _mm_loadu_ps($p[1].add($k));
                let r2 = _mm_loadu_ps($p[2].add($k));
                let r3 = _mm_loadu_ps($p[3].add($k));
                let tmp0 = _mm_unpacklo_ps(r0, r1);
                let tmp1 = _mm_unpacklo_ps(r2, r3);
                let tmp2 = _mm_unpackhi_ps(r0, r1);
                let tmp3 = _mm_unpackhi_ps(r2, r3);
                (
                    _mm_movelh_ps(tmp0, tmp1),
                    _mm_movehl_ps(tmp1, tmp0),
                    _mm_movelh_ps(tmp2, tmp3),
                    _mm_movehl_ps(tmp3, tmp2),
                )
            }};
        }

        macro_rules! store_4x4 {
            ($p:expr, $k:expr, $o0:expr, $o1:expr, $o2:expr, $o3:expr) => {{
                let u0 = _mm_unpacklo_ps($o0, $o1);
                let u1 = _mm_unpacklo_ps($o2, $o3);
                let u2 = _mm_unpackhi_ps($o0, $o1);
                let u3 = _mm_unpackhi_ps($o2, $o3);
                _mm_storeu_ps($p[0].add($k), _mm_movelh_ps(u0, u1));
                _mm_storeu_ps($p[1].add($k), _mm_movehl_ps(u1, u0));
                _mm_storeu_ps($p[2].add($k), _mm_movelh_ps(u2, u3));
                _mm_storeu_ps($p[3].add($k), _mm_movehl_ps(u3, u2));
            }};
        }

        macro_rules! step_pair {
            ($ta:expr, $tb:expr) => {{
                let xa = _mm256_cvtps_pd($ta);
                let xb = _mm256_cvtps_pd($tb);
                let fira = _mm256_add_pd(
                    _mm256_add_pd(_mm256_mul_pd(b0, xa), _mm256_mul_pd(b1, x1a)),
                    _mm256_mul_pd(b2, x2a),
                );
                let firb = _mm256_add_pd(
                    _mm256_add_pd(_mm256_mul_pd(b0, xb), _mm256_mul_pd(b1, x1b)),
                    _mm256_mul_pd(b2, x2b),
                );
                let ya = _mm256_sub_pd(
                    _mm256_sub_pd(fira, _mm256_mul_pd(a2, y2a)),
                    _mm256_mul_pd(a1, y1a),
                );
                let yb = _mm256_sub_pd(
                    _mm256_sub_pd(firb, _mm256_mul_pd(a2, y2b)),
                    _mm256_mul_pd(a1, y1b),
                );
                x2a = x1a;
                x1a = xa;
                y2a = y1a;
                y1a = ya;
                x2b = x1b;
                x1b = xb;
                y2b = y1b;
                y1b = yb;
                (_mm256_cvtpd_ps(ya), _mm256_cvtpd_ps(yb))
            }};
        }

        let mut k = 0usize;
        while k + 4 <= frames {
            let (ta0, ta1, ta2, ta3) = load_4x4!(pa, k);
            let (tb0, tb1, tb2, tb3) = load_4x4!(pb, k);
            let (oa0, ob0) = step_pair!(ta0, tb0);
            let (oa1, ob1) = step_pair!(ta1, tb1);
            let (oa2, ob2) = step_pair!(ta2, tb2);
            let (oa3, ob3) = step_pair!(ta3, tb3);
            store_4x4!(pa, k, oa0, oa1, oa2, oa3);
            store_4x4!(pb, k, ob0, ob1, ob2, ob3);
            k += 4;
        }

        while k < frames {
            let xa = _mm256_setr_pd(
                f64::from(*pa[0].add(k)),
                f64::from(*pa[1].add(k)),
                f64::from(*pa[2].add(k)),
                f64::from(*pa[3].add(k)),
            );
            let xb = _mm256_setr_pd(
                f64::from(*pb[0].add(k)),
                f64::from(*pb[1].add(k)),
                f64::from(*pb[2].add(k)),
                f64::from(*pb[3].add(k)),
            );
            let fira = _mm256_add_pd(
                _mm256_add_pd(_mm256_mul_pd(b0, xa), _mm256_mul_pd(b1, x1a)),
                _mm256_mul_pd(b2, x2a),
            );
            let firb = _mm256_add_pd(
                _mm256_add_pd(_mm256_mul_pd(b0, xb), _mm256_mul_pd(b1, x1b)),
                _mm256_mul_pd(b2, x2b),
            );
            let ya = _mm256_sub_pd(
                _mm256_sub_pd(fira, _mm256_mul_pd(a2, y2a)),
                _mm256_mul_pd(a1, y1a),
            );
            let yb = _mm256_sub_pd(
                _mm256_sub_pd(firb, _mm256_mul_pd(a2, y2b)),
                _mm256_mul_pd(a1, y1b),
            );
            x2a = x1a;
            x1a = xa;
            y2a = y1a;
            y1a = ya;
            x2b = x1b;
            x1b = xb;
            y2b = y1b;
            y1b = yb;

            let oa = _mm256_cvtpd_ps(ya);
            let ob = _mm256_cvtpd_ps(yb);
            *pa[0].add(k) = _mm_cvtss_f32(oa);
            *pa[1].add(k) = _mm_cvtss_f32(_mm_shuffle_ps::<0x55>(oa, oa));
            *pa[2].add(k) = _mm_cvtss_f32(_mm_movehl_ps(oa, oa));
            *pa[3].add(k) = _mm_cvtss_f32(_mm_shuffle_ps::<0xFF>(oa, oa));
            *pb[0].add(k) = _mm_cvtss_f32(ob);
            *pb[1].add(k) = _mm_cvtss_f32(_mm_shuffle_ps::<0x55>(ob, ob));
            *pb[2].add(k) = _mm_cvtss_f32(_mm_movehl_ps(ob, ob));
            *pb[3].add(k) = _mm_cvtss_f32(_mm_shuffle_ps::<0xFF>(ob, ob));
            k += 1;
        }

        let mut sx1 = [0.0f64; 8];
        let mut sx2 = [0.0f64; 8];
        let mut sy1 = [0.0f64; 8];
        let mut sy2 = [0.0f64; 8];
        _mm256_storeu_pd(sx1.as_mut_ptr(), x1a);
        _mm256_storeu_pd(sx1.as_mut_ptr().add(4), x1b);
        _mm256_storeu_pd(sx2.as_mut_ptr(), x2a);
        _mm256_storeu_pd(sx2.as_mut_ptr().add(4), x2b);
        _mm256_storeu_pd(sy1.as_mut_ptr(), y1a);
        _mm256_storeu_pd(sy1.as_mut_ptr().add(4), y1b);
        _mm256_storeu_pd(sy2.as_mut_ptr(), y2a);
        _mm256_storeu_pd(sy2.as_mut_ptr().add(4), y2b);
        for i in 0..8 {
            lanes[i].x1 = sx1[i];
            lanes[i].x2 = sx2[i];
            lanes[i].y1 = sy1[i];
            lanes[i].y2 = sy2[i];
        }
    }
}

/// # Safety
///
/// Caller must establish AVX2 and `bufs[i].len() >= frames` for all `i < 4`.
#[target_feature(enable = "avx2")]
unsafe fn avx2_process_static_x4(
    lanes: &mut [BiquadLane; 4],
    bufs: [&mut [f32]; 4],
    frames: usize,
) {
    if frames == 0 {
        return;
    }
    let [s0, s1, s2, s3] = bufs;
    // SAFETY: caller verified `s*.len() >= frames` and AVX2 is enabled.
    unsafe {
        let b0 = _mm256_setr_pd(lanes[0].b0, lanes[1].b0, lanes[2].b0, lanes[3].b0);
        let b1 = _mm256_setr_pd(lanes[0].b1, lanes[1].b1, lanes[2].b1, lanes[3].b1);
        let b2 = _mm256_setr_pd(lanes[0].b2, lanes[1].b2, lanes[2].b2, lanes[3].b2);
        let a1 = _mm256_setr_pd(lanes[0].a1, lanes[1].a1, lanes[2].a1, lanes[3].a1);
        let a2 = _mm256_setr_pd(lanes[0].a2, lanes[1].a2, lanes[2].a2, lanes[3].a2);

        let mut x1 = _mm256_setr_pd(lanes[0].x1, lanes[1].x1, lanes[2].x1, lanes[3].x1);
        let mut x2 = _mm256_setr_pd(lanes[0].x2, lanes[1].x2, lanes[2].x2, lanes[3].x2);
        let mut y1 = _mm256_setr_pd(lanes[0].y1, lanes[1].y1, lanes[2].y1, lanes[3].y1);
        let mut y2 = _mm256_setr_pd(lanes[0].y2, lanes[1].y2, lanes[2].y2, lanes[3].y2);

        let p0 = s0.as_mut_ptr();
        let p1 = s1.as_mut_ptr();
        let p2 = s2.as_mut_ptr();
        let p3 = s3.as_mut_ptr();

        let mut k = 0usize;
        while k + 4 <= frames {
            let r0 = _mm_loadu_ps(p0.add(k));
            let r1 = _mm_loadu_ps(p1.add(k));
            let r2 = _mm_loadu_ps(p2.add(k));
            let r3 = _mm_loadu_ps(p3.add(k));

            let tmp0 = _mm_unpacklo_ps(r0, r1);
            let tmp1 = _mm_unpacklo_ps(r2, r3);
            let tmp2 = _mm_unpackhi_ps(r0, r1);
            let tmp3 = _mm_unpackhi_ps(r2, r3);
            let t0 = _mm_movelh_ps(tmp0, tmp1);
            let t1 = _mm_movehl_ps(tmp1, tmp0);
            let t2 = _mm_movelh_ps(tmp2, tmp3);
            let t3 = _mm_movehl_ps(tmp3, tmp2);

            macro_rules! step_x4 {
                ($t:expr) => {{
                    let x = _mm256_cvtps_pd($t);
                    let fir = _mm256_add_pd(
                        _mm256_add_pd(_mm256_mul_pd(b0, x), _mm256_mul_pd(b1, x1)),
                        _mm256_mul_pd(b2, x2),
                    );
                    let y = _mm256_sub_pd(
                        _mm256_sub_pd(fir, _mm256_mul_pd(a2, y2)),
                        _mm256_mul_pd(a1, y1),
                    );
                    x2 = x1;
                    x1 = x;
                    y2 = y1;
                    y1 = y;
                    _mm256_cvtpd_ps(y)
                }};
            }

            let o0 = step_x4!(t0);
            let o1 = step_x4!(t1);
            let o2 = step_x4!(t2);
            let o3 = step_x4!(t3);

            let u0 = _mm_unpacklo_ps(o0, o1);
            let u1 = _mm_unpacklo_ps(o2, o3);
            let u2 = _mm_unpackhi_ps(o0, o1);
            let u3 = _mm_unpackhi_ps(o2, o3);
            _mm_storeu_ps(p0.add(k), _mm_movelh_ps(u0, u1));
            _mm_storeu_ps(p1.add(k), _mm_movehl_ps(u1, u0));
            _mm_storeu_ps(p2.add(k), _mm_movelh_ps(u2, u3));
            _mm_storeu_ps(p3.add(k), _mm_movehl_ps(u3, u2));
            k += 4;
        }

        while k < frames {
            let x = _mm256_setr_pd(
                f64::from(*p0.add(k)),
                f64::from(*p1.add(k)),
                f64::from(*p2.add(k)),
                f64::from(*p3.add(k)),
            );
            let fir = _mm256_add_pd(
                _mm256_add_pd(_mm256_mul_pd(b0, x), _mm256_mul_pd(b1, x1)),
                _mm256_mul_pd(b2, x2),
            );
            let y = _mm256_sub_pd(
                _mm256_sub_pd(fir, _mm256_mul_pd(a2, y2)),
                _mm256_mul_pd(a1, y1),
            );
            x2 = x1;
            x1 = x;
            y2 = y1;
            y1 = y;

            let out = _mm256_cvtpd_ps(y);
            *p0.add(k) = _mm_cvtss_f32(out);
            *p1.add(k) = _mm_cvtss_f32(_mm_shuffle_ps::<0x55>(out, out));
            *p2.add(k) = _mm_cvtss_f32(_mm_movehl_ps(out, out));
            *p3.add(k) = _mm_cvtss_f32(_mm_shuffle_ps::<0xFF>(out, out));
            k += 1;
        }

        let mut sx1 = [0.0f64; 4];
        let mut sx2 = [0.0f64; 4];
        let mut sy1 = [0.0f64; 4];
        let mut sy2 = [0.0f64; 4];
        _mm256_storeu_pd(sx1.as_mut_ptr(), x1);
        _mm256_storeu_pd(sx2.as_mut_ptr(), x2);
        _mm256_storeu_pd(sy1.as_mut_ptr(), y1);
        _mm256_storeu_pd(sy2.as_mut_ptr(), y2);
        for i in 0..4 {
            lanes[i].x1 = sx1[i];
            lanes[i].x2 = sx2[i];
            lanes[i].y1 = sy1[i];
            lanes[i].y2 = sy2[i];
        }
    }
}

/// # Safety
///
/// Caller must establish AVX2 (implying SSE2) and `bufs[i].len() >= frames` for `i < 2`.
#[target_feature(enable = "avx2")]
unsafe fn sse2_process_static_x2(
    lanes: &mut [BiquadLane; 2],
    bufs: [&mut [f32]; 2],
    frames: usize,
) {
    if frames == 0 {
        return;
    }
    let [s0, s1] = bufs;
    // SAFETY: caller verified `s*.len() >= frames` and AVX2/SSE2 is enabled.
    unsafe {
        let b0 = _mm_setr_pd(lanes[0].b0, lanes[1].b0);
        let b1 = _mm_setr_pd(lanes[0].b1, lanes[1].b1);
        let b2 = _mm_setr_pd(lanes[0].b2, lanes[1].b2);
        let a1 = _mm_setr_pd(lanes[0].a1, lanes[1].a1);
        let a2 = _mm_setr_pd(lanes[0].a2, lanes[1].a2);

        let mut x1 = _mm_setr_pd(lanes[0].x1, lanes[1].x1);
        let mut x2 = _mm_setr_pd(lanes[0].x2, lanes[1].x2);
        let mut y1 = _mm_setr_pd(lanes[0].y1, lanes[1].y1);
        let mut y2 = _mm_setr_pd(lanes[0].y2, lanes[1].y2);

        let p0 = s0.as_mut_ptr();
        let p1 = s1.as_mut_ptr();

        let mut k = 0usize;
        while k + 4 <= frames {
            let r0 = _mm_loadu_ps(p0.add(k));
            let r1 = _mm_loadu_ps(p1.add(k));
            let lo = _mm_unpacklo_ps(r0, r1);
            let hi = _mm_unpackhi_ps(r0, r1);

            macro_rules! step_x2 {
                ($pair:expr) => {{
                    let x = _mm_cvtps_pd($pair);
                    let fir = _mm_add_pd(
                        _mm_add_pd(_mm_mul_pd(b0, x), _mm_mul_pd(b1, x1)),
                        _mm_mul_pd(b2, x2),
                    );
                    let y = _mm_sub_pd(_mm_sub_pd(fir, _mm_mul_pd(a2, y2)), _mm_mul_pd(a1, y1));
                    x2 = x1;
                    x1 = x;
                    y2 = y1;
                    y1 = y;
                    _mm_cvtpd_ps(y)
                }};
            }

            let o0 = step_x2!(lo);
            let o1 = step_x2!(_mm_movehl_ps(lo, lo));
            let o2 = step_x2!(hi);
            let o3 = step_x2!(_mm_movehl_ps(hi, hi));

            let p01 = _mm_unpacklo_ps(o0, o1);
            let p23 = _mm_unpacklo_ps(o2, o3);
            _mm_storeu_ps(p0.add(k), _mm_movelh_ps(p01, p23));
            _mm_storeu_ps(p1.add(k), _mm_movehl_ps(p23, p01));
            k += 4;
        }

        while k < frames {
            let x = _mm_setr_pd(f64::from(*p0.add(k)), f64::from(*p1.add(k)));
            let fir = _mm_add_pd(
                _mm_add_pd(_mm_mul_pd(b0, x), _mm_mul_pd(b1, x1)),
                _mm_mul_pd(b2, x2),
            );
            let y = _mm_sub_pd(_mm_sub_pd(fir, _mm_mul_pd(a2, y2)), _mm_mul_pd(a1, y1));
            x2 = x1;
            x1 = x;
            y2 = y1;
            y1 = y;

            let out = _mm_cvtpd_ps(y);
            *p0.add(k) = _mm_cvtss_f32(out);
            *p1.add(k) = _mm_cvtss_f32(_mm_shuffle_ps::<0x55>(out, out));
            k += 1;
        }

        let mut sx1 = [0.0f64; 2];
        let mut sx2 = [0.0f64; 2];
        let mut sy1 = [0.0f64; 2];
        let mut sy2 = [0.0f64; 2];
        _mm_storeu_pd(sx1.as_mut_ptr(), x1);
        _mm_storeu_pd(sx2.as_mut_ptr(), x2);
        _mm_storeu_pd(sy1.as_mut_ptr(), y1);
        _mm_storeu_pd(sy2.as_mut_ptr(), y2);
        for i in 0..2 {
            lanes[i].x1 = sx1[i];
            lanes[i].x2 = sx2[i];
            lanes[i].y1 = sy1[i];
            lanes[i].y2 = sy2[i];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scalar_step(lane: &mut BiquadLane, sample: f32) -> f32 {
        let x = f64::from(sample);
        let fir = (lane.b0 * x + lane.b1 * lane.x1) + lane.b2 * lane.x2;
        let y = (fir - lane.a2 * lane.y2) - lane.a1 * lane.y1;
        lane.x2 = lane.x1;
        lane.x1 = x;
        lane.y2 = lane.y1;
        lane.y1 = y;
        y as f32
    }

    fn assert_lane_bits_eq(actual: BiquadLane, expected: BiquadLane, label: &str) {
        assert_eq!(actual.x1.to_bits(), expected.x1.to_bits(), "{label} x1");
        assert_eq!(actual.x2.to_bits(), expected.x2.to_bits(), "{label} x2");
        assert_eq!(actual.y1.to_bits(), expected.y1.to_bits(), "{label} y1");
        assert_eq!(actual.y2.to_bits(), expected.y2.to_bits(), "{label} y2");
    }

    #[test]
    fn avx2_four_lane_and_two_lane_biquads_match_scalar_f32_output() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        let mut expected_lanes = [
            BiquadLane {
                b0: 0.0048,
                b1: 0.0096,
                b2: 0.0048,
                a1: -1.7991,
                a2: 0.8183,
                x1: 0.0,
                x2: 0.0,
                y1: 0.0,
                y2: 0.0,
            },
            BiquadLane {
                b0: 0.0201,
                b1: 0.0402,
                b2: 0.0201,
                a1: -1.5610,
                a2: 0.6414,
                x1: 0.0,
                x2: 0.0,
                y1: 0.0,
                y2: 0.0,
            },
            BiquadLane {
                b0: 0.0675,
                b1: 0.1349,
                b2: 0.0675,
                a1: -1.1430,
                a2: 0.4128,
                x1: 0.0,
                x2: 0.0,
                y1: 0.0,
                y2: 0.0,
            },
            BiquadLane {
                b0: 0.0112,
                b1: 0.0224,
                b2: 0.0112,
                a1: -1.6900,
                a2: 0.7348,
                x1: 0.0,
                x2: 0.0,
                y1: 0.0,
                y2: 0.0,
            },
        ];
        let mut actual_lanes = expected_lanes;
        let mut actual_x2 = [expected_lanes[0], expected_lanes[1]];
        // Non-multiple-of-4 length exercises both the 4-frame transpose loop and scalar tail.
        let frames = if cfg!(miri) { 19 } else { 131 };
        let mut exp_bufs: [Vec<f32>; 4] = std::array::from_fn(|ch| {
            (0..frames)
                .map(|k| ((k as f32 * 0.19 + ch as f32 * 0.7).sin()) * 0.5)
                .collect()
        });
        let mut act_bufs = exp_bufs.clone();
        let mut act_x2_bufs = [exp_bufs[0].clone(), exp_bufs[1].clone()];

        for ch in 0..4 {
            for slot in &mut exp_bufs[ch] {
                *slot = scalar_step(&mut expected_lanes[ch], *slot);
            }
        }
        let [b0, b1, b2, b3] = &mut act_bufs;
        // SAFETY: AVX2 checked above and all four slices have length `frames`.
        unsafe { avx2_process_static_x4(&mut actual_lanes, [b0, b1, b2, b3], frames) };

        let [x2_0, x2_1] = &mut act_x2_bufs;
        // SAFETY: AVX2 checked above and both slices have length `frames`.
        unsafe { sse2_process_static_x2(&mut actual_x2, [x2_0, x2_1], frames) };

        for ch in 0..4 {
            assert_lane_bits_eq(actual_lanes[ch], expected_lanes[ch], &format!("x4 ch={ch}"));
            for k in 0..frames {
                assert_eq!(
                    act_bufs[ch][k].to_bits(),
                    exp_bufs[ch][k].to_bits(),
                    "x4 ch={ch} k={k}"
                );
            }
        }
        for ch in 0..2 {
            assert_lane_bits_eq(actual_x2[ch], expected_lanes[ch], &format!("x2 ch={ch}"));
            for k in 0..frames {
                assert_eq!(
                    act_x2_bufs[ch][k].to_bits(),
                    exp_bufs[ch][k].to_bits(),
                    "x2 ch={ch} k={k}"
                );
            }
        }

        // Verify x8 shared-coefficient and mixed-coefficient paths across tail lengths.
        let lengths: &[usize] = if cfg!(miri) {
            &[0, 1, 3, 4, 5, 19]
        } else {
            &[0, 1, 2, 3, 4, 5, 7, 8, 131]
        };
        for &len in lengths {
            for shared in [true, false] {
                let mut exp8 = [BiquadLane {
                    b0: 0.0048,
                    b1: 0.0096,
                    b2: 0.0048,
                    a1: -1.7991,
                    a2: 0.8183,
                    x1: 0.0,
                    x2: 0.0,
                    y1: 0.0,
                    y2: 0.0,
                }; 8];
                if !shared {
                    exp8[5] = BiquadLane {
                        b0: 0.0675,
                        b1: 0.1349,
                        b2: 0.0675,
                        a1: -1.1430,
                        a2: 0.4128,
                        x1: 0.0,
                        x2: 0.0,
                        y1: 0.0,
                        y2: 0.0,
                    };
                }
                let mut act8 = exp8;
                let mut exp8_bufs: [Vec<f32>; 8] = std::array::from_fn(|ch| {
                    (0..len)
                        .map(|k| ((k as f32 * 0.17 + ch as f32 * 0.5).sin()) * 0.5)
                        .collect()
                });
                let mut act8_bufs = exp8_bufs.clone();
                for ch in 0..8 {
                    for slot in &mut exp8_bufs[ch] {
                        *slot = scalar_step(&mut exp8[ch], *slot);
                    }
                }
                let [c0, c1, c2, c3, c4, c5, c6, c7] = &mut act8_bufs;
                // SAFETY: AVX2 checked above and all eight slices have length `len`.
                unsafe { avx2_process_static_x8(&mut act8, [c0, c1, c2, c3, c4, c5, c6, c7], len) };
                for ch in 0..8 {
                    assert_lane_bits_eq(
                        act8[ch],
                        exp8[ch],
                        &format!("x8(shared={shared},len={len}) ch={ch}"),
                    );
                    for k in 0..len {
                        assert_eq!(
                            act8_bufs[ch][k].to_bits(),
                            exp8_bufs[ch][k].to_bits(),
                            "x8(shared={shared},len={len}) ch={ch} k={k}"
                        );
                    }
                }
            }
        }
    }
}
