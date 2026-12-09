use super::*;

#[inline]
pub(super) fn step_demand(spec: &DemandSpec, st: &mut NodeState) -> f64 {
    let idx = st.counter;
    st.counter = idx.saturating_add(1);
    eval_demand_at(spec, idx, st)
}

pub(super) fn eval_demand_at(spec: &DemandSpec, idx: usize, st: &mut NodeState) -> f64 {
    match spec {
        DemandSpec::Seq { values, repeats } => {
            if values.is_empty() {
                return 0.0;
            }
            let max_steps = repeats.saturating_mul(values.len());
            if idx >= max_steps && *repeats != usize::MAX {
                *values.last().unwrap_or(&0.0)
            } else {
                values[idx % values.len()]
            }
        }
        DemandSpec::Ser { values, length } => {
            if values.is_empty() {
                return 0.0;
            }
            let clamped = if *length == usize::MAX {
                idx
            } else {
                idx.min(length.saturating_sub(1))
            };
            values[clamped % values.len()]
        }
        DemandSpec::Rand { values, .. } => {
            if values.is_empty() {
                return 0.0;
            }
            let pick = (st.next_rand_unit() * values.len() as f64) as usize % values.len();
            values[pick]
        }
        DemandSpec::Wrand {
            values, weights, ..
        } => {
            if values.is_empty() {
                return 0.0;
            }
            let total: f64 = weights.iter().copied().filter(|w| *w > 0.0).sum();
            if total <= 0.0 {
                return values[0];
            }
            let mut r = st.next_rand_unit() * total;
            for (v, w) in values.iter().zip(weights.iter().copied()) {
                let ww = w.max(0.0);
                if r <= ww {
                    return *v;
                }
                r -= ww;
            }
            *values.last().unwrap_or(&0.0)
        }
        DemandSpec::White { lo, hi, .. } => lo + (hi - lo) * st.next_rand_unit(),
        DemandSpec::IWhite { lo, hi, .. } => {
            let (a, b) = if lo <= hi { (*lo, *hi) } else { (*hi, *lo) };
            let span = (b.saturating_sub(a)).saturating_add(1).max(1) as u64;
            let pick = ((st.next_rand_unit() * span as f64) as u64).min(span - 1);
            (a + pick as i64) as f64
        }
        DemandSpec::Brown { lo, hi, step, .. } => {
            let (a, b) = if lo <= hi { (*lo, *hi) } else { (*hi, *lo) };
            if idx == 0 {
                st.z4 = a + (b - a) * st.next_rand_unit();
            } else {
                let delta = (st.next_rand_unit() * 2.0 - 1.0) * *step;
                st.z4 = (st.z4 + delta).clamp(a, b);
            }
            st.z4
        }
        DemandSpec::IBrown { lo, hi, step, .. } => {
            let (a, b) = if lo <= hi { (*lo, *hi) } else { (*hi, *lo) };
            let cur = if idx == 0 {
                let span = (b.saturating_sub(a)).saturating_add(1).max(1) as u64;
                a + ((st.next_rand_unit() * span as f64) as u64).min(span - 1) as i64
            } else {
                let span = (step.saturating_mul(2).saturating_add(1)).max(1) as u64;
                let delta =
                    ((st.next_rand_unit() * span as f64) as u64).min(span - 1) as i64 - *step;
                (st.z4.round() as i64 + delta).clamp(a, b)
            };
            st.z4 = cur as f64;
            st.z4
        }
        DemandSpec::Stutter { n, inner } => {
            let k = (*n).max(1);
            eval_demand_at(inner, idx / k, st)
        }
        DemandSpec::Switch { index, choices } => {
            if choices.is_empty() {
                return 0.0;
            }
            let which = (eval_demand_at(index, idx, st).round().max(0.0) as usize) % choices.len();
            eval_demand_at(&choices[which], idx, st)
        }
        DemandSpec::Xrand { values, .. } => {
            if values.is_empty() {
                return 0.0;
            }
            if values.len() == 1 {
                return values[0];
            }
            let prev = st.z4.round() as usize;
            let mut pick =
                (st.next_rand_unit() * (values.len() - 1) as f64) as usize % (values.len() - 1);
            if idx > 0 && pick >= prev {
                pick += 1;
            }
            st.z4 = pick as f64;
            values[pick]
        }
        DemandSpec::Series { start, step, .. } => start + step * idx as f64,
        DemandSpec::Geom { start, grow, .. } => start * grow.powi(idx.min(64) as i32),
        DemandSpec::Affine { inner, mul, add } => eval_demand_at(inner, idx, st) * mul + add,
        DemandSpec::MidiCps(inner) => {
            let m = eval_demand_at(inner, idx, st);
            440.0 * 2.0_f64.powf((m - 69.0) / 12.0)
        }
        DemandSpec::MidiRatio(inner) => {
            let m = eval_demand_at(inner, idx, st);
            2.0_f64.powf(m / 12.0)
        }
        DemandSpec::DbAmp(inner) => {
            let db = eval_demand_at(inner, idx, st);
            10.0_f64.powf(db / 20.0)
        }
    }
}
