//! Native SuperCollider (`sclang`) score frontend (`sc` and `supercollider`).

use rquickjs::function::Rest;

use super::*;

pub(super) const SCORE_ENTRY_REFERENCES: &[rustel_core::reference::ReferenceEntry] =
    rustel_supercollider::SCORE_ENTRY_REFERENCES;

pub(super) fn reference_entries()
-> impl Iterator<Item = &'static rustel_core::reference::ReferenceEntry> {
    rustel_supercollider::REFERENCE_ENTRIES.iter()
}

pub(super) fn install<'js>(ctx: &Ctx<'js>, globals: &rquickjs::Object<'js>) -> Result<(), String> {
    for name in ["supercollider", "sclang"] {
        let func = Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>,
             args: Rest<rquickjs::Value<'js>>|
             -> rquickjs::Result<rquickjs::Value<'js>> {
                let (source, _offset) = extract_tagged_source_and_offset(
                    &ctx,
                    &args.0,
                    "supercollider",
                    rustel_supercollider::MAX_SOURCE_BYTES,
                )?;
                let compiled = rustel_supercollider::compile(&source)
                    .map_err(|err| rquickjs::Exception::throw_syntax(&ctx, &err.message))?;
                ctx.eval::<rquickjs::Value<'js>, _>(compiled.score_js)
            },
        )
        .map_err(|error| error.to_string())?;
        configure_function(&func, name, 1, false).map_err(|error| error.to_string())?;
        globals.set(name, func).map_err(|error| error.to_string())?;
    }
    Ok(())
}
