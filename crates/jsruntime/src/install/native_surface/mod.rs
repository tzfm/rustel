use super::*;

pub(crate) mod bindings;
mod callbacks;
mod composition;
mod controls;
mod modulation;
mod patterns;
mod plugin;
mod speech;
mod values;

pub(in crate::install) use plugin::plugin_from_words;

pub(super) fn install<'js>(
    ctx: &Ctx<'js>,
    proto: &rquickjs::Object<'js>,
    globals: &rquickjs::Object<'js>,
) -> Result<(), String> {
    bindings::install(ctx, proto, globals)
}
