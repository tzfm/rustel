//! Step offsets and order. A step can contain several events or a rest.

use super::{checked_fast, native_fraction_refusal};
use crate::ops::PatOps;
use crate::value::FunctionRef;
use crate::{Hap, Value};
use rustel_fraction::Fraction;

pub(crate) fn step_shift<P: PatOps>(pat: P, amount: Fraction, shift: fn(&P, Fraction) -> P) -> P {
    let Some(steps) = pat.pat_steps() else {
        return pat;
    };
    let Some(offset) = amount.checked_div(steps) else {
        return native_fraction_refusal("step shift");
    };
    shift(&pat, offset)
}

pub(crate) fn with_step<P: PatOps>(pat: P, function: Option<&FunctionRef>) -> P {
    let Some(id) = function.and_then(FunctionRef::callback_id) else {
        return P::pat_query_error("withStep needs a function".into());
    };
    with_step_by(pat, move |step, steps| {
        crate::host_call_step(id, step, steps)
    })
}

/// Select a source step by absolute index and number of steps per cycle.
pub fn with_step_by<P: PatOps>(
    pat: P,
    select: impl Fn(f64, Fraction) -> Option<f64> + Send + Sync + 'static,
) -> P {
    let Some(steps) = pat.pat_steps() else {
        return P::pat_silence();
    };
    reorder(pat, steps, move |step| select(step, steps))
}

pub(crate) fn fair_share<P: PatOps>(pat: P) -> P {
    let Some(steps) = pat.pat_steps() else {
        return pat;
    };
    let base = steps.to_f64();
    if base <= 1.0 {
        return pat;
    }
    reorder(pat, steps, move |mut step| {
        // Generalised Thue-Morse order: sum the digits in base `steps`.
        let mut sum = 0.0;
        while step > 0.0 {
            // A fractional base near one can take many iterations.
            if base < 2.0 {
                crate::charge_stepwise_entries("fairShare", 1).ok()?;
            }
            sum += step % base;
            step = (step / base).floor();
        }
        Some(sum % base)
    })
}

fn reorder<P: PatOps>(
    pat: P,
    steps: Fraction,
    select: impl Fn(f64) -> Option<f64> + Send + Sync + 'static,
) -> P {
    fn index(hap: &Hap) -> Option<Hap> {
        let step = hap.whole()?.begin.to_f64();
        Some(hap.with_value(|_| Value::F64(step)))
    }
    // Number whole cycles before speeding up, so a partial query of a step
    // keeps its index. The inner join moves every event in the selected step.
    let cycles = P::pat_pure(Value::Null).map_haps_native_static(index);
    checked_fast(&cycles, steps, "withStep").inner_bind(move |value| {
        let Some(step) = value.as_f64() else {
            return P::pat_silence();
        };
        let Some(source) = select(step) else {
            return P::pat_silence();
        };
        let Some(offset) = Fraction::from_f64((step - source) / steps.to_f64()) else {
            return native_fraction_refusal("withStep");
        };
        pat.late(offset)
    })
}
