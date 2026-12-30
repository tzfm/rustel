use super::*;

mod bindings;
mod gamepad;
mod midi;
pub(super) use midi::InputOpener;
mod patterns;
mod script_helpers;
mod strudel_surface;

pub(super) use patterns::REFERENCE_ENTRIES as PATTERN_REFERENCE_ENTRIES;
pub(super) use script_helpers::REFERENCE_ENTRIES;
pub(super) use strudel_surface::{install_aliases, install_standins};

pub(super) fn install<'js>(
    runtime: &JsRuntime,
    ctx: &Ctx<'js>,
    proto: &rquickjs::Object<'js>,
    globals: &rquickjs::Object<'js>,
) -> Result<(), String> {
    patterns::install(runtime, ctx, proto, globals)?;
    script_helpers::install(runtime, ctx, globals)?;
    gamepad::install(runtime, ctx, globals)?;
    midi::install(runtime, ctx, globals)
}
