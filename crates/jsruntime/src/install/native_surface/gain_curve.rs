//! The gain curve of `setGainCurve(fn)`.
//!
//! It is a setting of the session: it shapes each later score until another
//! call replaces it. A score that does not go in play gives back the curve
//! that it found.

use rquickjs::function::Rest;
use rquickjs::{Ctx, Function, Value};

use crate::host::host_stack;
use crate::surface::effects::throw_type_error;

/// The curve in play, under a name of the private host array.
const CURVE: &str = "__rustel_gain_curve";
/// The curve that was in play before a score that is not accepted yet.
const LAST_GOOD: &str = "__rustel_last_good_gain_curve";

/// `setGainCurve(fn)`. A call with no function ends the curve.
pub(super) fn set<'js>(ctx: Ctx<'js>, args: Rest<Value<'js>>) -> rquickjs::Result<()> {
    let curve = args.0.into_iter().next();
    let curve = curve.unwrap_or_else(|| Value::new_undefined(ctx.clone()));
    if !curve.is_function() && !curve.is_undefined() && !curve.is_null() {
        return Err(throw_type_error(
            &ctx,
            "setGainCurve requires a function, such as x => x * x",
        ));
    }
    host_stack(&ctx)?.as_object().set(CURVE, curve)
}

/// The curve in play.
pub(crate) fn current<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Option<Function<'js>>> {
    let curve: Value = host_stack(ctx)?.as_object().get(CURVE)?;
    Ok(curve.into_function())
}

/// A score is about to run: remember the curve that it finds.
pub(crate) fn begin_score(ctx: &Ctx<'_>) -> rquickjs::Result<()> {
    let host = host_stack(ctx)?.into_object();
    if !host.contains_key(LAST_GOOD)? {
        host.set(LAST_GOOD, host.get::<_, Value>(CURVE)?)?;
    }
    Ok(())
}

/// The score went in play, and its curve with it.
pub(crate) fn accept(ctx: &Ctx<'_>) -> rquickjs::Result<()> {
    host_stack(ctx)?.as_object().remove(LAST_GOOD)
}

/// The score did not go in play: put back the curve that it found.
pub(crate) fn restore(ctx: &Ctx<'_>) -> rquickjs::Result<()> {
    let host = host_stack(ctx)?.into_object();
    if host.contains_key(LAST_GOOD)? {
        host.set(CURVE, host.get::<_, Value>(LAST_GOOD)?)?;
        host.remove(LAST_GOOD)?;
    }
    Ok(())
}
