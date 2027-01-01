//! Tidal selectors either supply the rhythm or keep the source onsets.

use num_traits::ToPrimitive;
use rquickjs::{Ctx, Function, Value as JsValue};
use rustel_core::{JoinMode, Pattern, PickIndexMode, Value, combinators};

use super::{call_method, derive_wrapper, native_curry, reify_bridged, throw_type_error};
use crate::surface::{derive_pick_unpatternified, js_array_len};

pub(super) fn selection<'js>(ctx: &Ctx<'js>, name: &str) -> rquickjs::Result<JsValue<'js>> {
    let select: fn(&Pattern, &Pattern) -> Pattern = match name {
        "fit" => return Ok(Function::new(ctx.clone(), fit)?.into_value()),
        "randslice" => {
            let raw = Function::new(ctx.clone(), random_slice)?;
            return Ok(native_curry(ctx, raw, 2, Vec::new())?.into_value());
        }
        "stitch" => combinators::struct_with,
        "sew" => combinators::mask,
        _ => return Err(throw_type_error(ctx, "tidal: unknown selector")),
    };
    let raw = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, flags: JsValue<'js>, yes: JsValue<'js>, no: JsValue<'js>| {
            let (flags, mask) = reify_bridged(&ctx, &flags)?;
            let (yes, left) = reify_bridged(&ctx, &yes)?;
            let (no, right) = reify_bridged(&ctx, &no)?;
            let pattern = rustel_core::stack(vec![
                select(&yes, &flags),
                select(&no, &combinators::invert(&flags)),
            ]);
            derive_wrapper(ctx, pattern, &[mask, left, right])
        },
    )?;
    Ok(native_curry(ctx, raw, 3, Vec::new())?.into_value())
}

fn random_slice<'js>(
    ctx: Ctx<'js>,
    slices: JsValue<'js>,
    sound: JsValue<'js>,
) -> rquickjs::Result<JsValue<'js>> {
    let (count, counts) = reify_bridged(&ctx, &slices)?;
    let (source, sounds) = reify_bridged(&ctx, &sound)?;
    let indices = combinators::segment(
        &rustel_core::signal::irand(&count),
        rustel_fraction::Fraction::ONE,
    );
    let sliced = combinators::slice(&source, &count, &indices);
    Ok(derive_wrapper(ctx, sliced, &[counts, sounds])?.into_value())
}

fn integer(n: f64) -> Option<i128> {
    if n.fract() != 0.0 {
        return None;
    }
    n.to_i64().map(i128::from)
}

fn fit<'js>(ctx: Ctx<'js>, first: JsValue<'js>) -> rquickjs::Result<JsValue<'js>> {
    // A pattern on its own, including `# fit`, still fits the sample to its step.
    let Some(step) = first.as_number() else {
        return call_method(&ctx, "fit", first, Vec::new());
    };
    let step = integer(step)
        .ok_or_else(|| throw_type_error(&ctx, "tidal: fit expects an integer step"))?;
    let raw = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, values: JsValue<'js>, indices: JsValue<'js>| {
            let list = values
                .as_array()
                .ok_or_else(|| throw_type_error(&ctx, "tidal: fit expects a list"))?;
            let len = js_array_len(list)? as i128;
            if len == 0 {
                return derive_wrapper(ctx, rustel_core::silence(), &[]);
            }
            let (indices, sidecar) = reify_bridged(&ctx, &indices)?;
            let selector = indices
                .map_haps_native(move |hap| {
                    let Some(index) = hap.value.as_f64().and_then(integer) else {
                        rustel_core::signal_query_error(|| {
                            "tidal: fit expects integer indices".into()
                        });
                        return None;
                    };
                    // Reducing the cycle first bounds the product even on a long timeline.
                    let cycle = hap.whole_or_part().begin.floor_int().rem_euclid(len);
                    let slot = (index + cycle * step).rem_euclid(len);
                    Some(hap.with_value(|_| Value::F64(slot as f64)))
                })
                .with_steps_of(&indices);
            derive_pick_unpatternified(
                ctx,
                &values,
                selector,
                vec![sidecar],
                PickIndexMode::Clamp,
                JoinMode::Outer,
            )
        },
    )?;
    Ok(native_curry(&ctx, raw, 2, Vec::new())?.into_value())
}
