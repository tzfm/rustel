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

/// The pattern that a free call acts on comes last, as in `fold(2, s("bd"))`,
/// and a Mondo pipe adds it there. A call with nothing piped starts its own
/// pattern.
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
/// pipe adds holds controls, and an argument of the call does not. So it can
/// be the only one, as in `s bd # soft`.
pub(super) fn piped_controls<'a, 'js>(
    args: &'a [rquickjs::Value<'js>],
) -> rquickjs::Result<Piped<'a, 'js>> {
    match args.split_last() {
        Some((last, before)) if super::notation::holds_controls(last)? => {
            Ok((unwrap_pattern(last), before))
        }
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
