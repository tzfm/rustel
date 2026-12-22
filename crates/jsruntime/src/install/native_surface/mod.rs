use super::*;

pub(crate) mod bindings;
mod callbacks;
mod composition;
mod console;
mod controls;
pub(crate) mod gain_curve;
mod modulation;
mod patterns;
mod plugin;
mod speech;
mod values;

pub(in crate::install) use plugin::plugin_from_words;

/// The pattern a free call acts on, and the arguments before it.
type Piped<'a, 'js> = (Option<(Pattern, Sidecar<'js>)>, &'a [rquickjs::Value<'js>]);

/// A Mondo pipe passes the pattern that a call acts on last, as upstream's
/// free form takes it: `fold(2, s("bd"))`. A call with nothing piped starts
/// its own pattern.
fn piped<'a, 'js>(args: &'a [rquickjs::Value<'js>]) -> Piped<'a, 'js> {
    match args.split_last() {
        Some((last, before)) if !before.is_empty() => match unwrap_pattern(last) {
            Some(pattern) => (Some(pattern), before),
            None => (None, args),
        },
        _ => (None, args),
    }
}

/// As `piped`, for a call whose own arguments can be patterns: the pattern a
/// pipe adds holds controls, and an argument of the call does not.
pub(super) fn piped_controls<'a, 'js>(
    args: &'a [rquickjs::Value<'js>],
) -> rquickjs::Result<Piped<'a, 'js>> {
    match args.last() {
        Some(last) if super::notation::holds_controls(last)? => Ok(piped(args)),
        _ => Ok((None, args)),
    }
}

pub(super) fn install<'js>(
    ctx: &Ctx<'js>,
    proto: &rquickjs::Object<'js>,
    globals: &rquickjs::Object<'js>,
) -> Result<(), String> {
    bindings::install(ctx, proto, globals)
}
