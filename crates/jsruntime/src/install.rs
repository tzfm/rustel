//! Construction-time bindings for the QuickJS score realm.
//!
//! Pattern semantics and control operations belong in `rustel-core`. Code stays
//! here only when the public contract depends on ECMAScript identity, coercion,
//! reflection, or a user callback that must remain on the JavaScript heap.

use super::*;

mod callable;
mod compat;
mod core_utils;
mod csound;
#[cfg(feature = "extensions")]
mod extensions;
/// Recording a visuals sketch. Compiled only with the `hydra` feature; the
/// default build refuses the names instead, from `unsupported`.
#[cfg(feature = "hydra")]
mod hydra;
pub(crate) mod kabelsalat;
pub(crate) mod worklet;
#[cfg(feature = "hydra")]
pub use hydra::HYDRA_SCOPE_POLICY;
mod mondo;
pub(crate) mod native_surface;
mod repl;
mod slider;
#[cfg(feature = "supercollider")]
mod supercollider;
mod surface;
mod tidal;
mod unsupported;
mod websocket;

mod foundation;
mod generators;
mod pattern_bindings;

use callable::{configure_function, native_curry, native_named_curry};
use foundation::SemanticSurface;
#[cfg(feature = "hydra")]
pub use hydra::HydraCandidate;
#[cfg(feature = "hydra")]
pub(crate) use hydra::run_hooks as run_hydra_hooks;
#[cfg(feature = "hydra")]
pub(crate) use hydra::{HydraChains, restore_surface as restore_hydra_surface};

pub(crate) use repl::{lane_tagged, visual_slot};

/// Extract a notation source string and optional byte offset from either a
/// tagged template call (`tag\`...\``) or a direct function call (`tag(str, off)`).
fn extract_tagged_source_and_offset<'js>(
    ctx: &Ctx<'js>,
    args: &[rquickjs::Value<'js>],
    label: &str,
    max_bytes: usize,
) -> rquickjs::Result<(String, Option<usize>)> {
    let Some(first) = args.first() else {
        return Ok((String::new(), None));
    };
    if let Some(array) = first.as_array()
        && array.as_object().contains_key("raw")?
    {
        let mut source = String::new();
        for idx in 0..array.len() {
            let part: rquickjs::Value = array.get(idx)?;
            if !part.is_null() && !part.is_undefined() {
                source.push_str(&rquickjs::Coerced::<String>::from_js(ctx, part)?.0);
            }
            if let Some(expr) = args.get(idx + 1) {
                source.push_str(&rquickjs::Coerced::<String>::from_js(ctx, expr.clone())?.0);
            }
            if source.len() > max_bytes {
                return Err(rquickjs::Exception::throw_range(
                    ctx,
                    &format!("{label}: source exceeds {max_bytes} bytes"),
                ));
            }
        }
        return Ok((source, None));
    }

    let source = rquickjs::Coerced::<String>::from_js(ctx, first.clone())?.0;
    let offset = args
        .get(1)
        .and_then(rquickjs::Value::as_number)
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|n| n.floor() as usize);
    Ok((source, offset))
}

pub fn reference_entries() -> impl Iterator<Item = &'static rustel_core::reference::ReferenceEntry>
{
    unsupported::REFERENCE_ENTRIES
        .iter()
        .chain(unsupported::ABSENT_VISUALS_ENTRIES.iter())
        .chain(slider::REFERENCE_ENTRIES.iter())
        .chain(generators::REFERENCE_ENTRIES.iter())
        .chain(csound::REFERENCE_ENTRIES.iter())
        .chain(native_surface::bindings::REFERENCE_ENTRIES.iter())
        .chain(pattern_bindings::REFERENCE_ENTRIES.iter())
        .chain(surface::REFERENCE_ENTRIES.iter())
        .chain(tidal::REFERENCE_ENTRIES.iter())
        .chain(mondo::REFERENCE_ENTRIES.iter())
        .chain({
            #[cfg(feature = "supercollider")]
            {
                supercollider::SCORE_ENTRY_REFERENCES.iter()
            }
            #[cfg(not(feature = "supercollider"))]
            {
                [].iter()
            }
        })
        .chain(websocket::REFERENCE_ENTRIES.iter())
        .chain(compat::REFERENCE_ENTRIES.iter())
        .chain(compat::PATTERN_REFERENCE_ENTRIES.iter())
        .chain(crate::surface::JOIN_REFERENCE_ENTRIES.iter())
}

/// Graph-scoped reference entries, separate from same-named pattern functions.
pub fn kabelsalat_reference_entries()
-> impl Iterator<Item = &'static rustel_core::reference::ReferenceEntry> {
    kabelsalat::reference_entries()
}

/// Hydra-scoped reference entries, separate from same-named pattern functions.
#[cfg(feature = "hydra")]
pub fn hydra_reference_entries()
-> impl Iterator<Item = &'static rustel_core::reference::ReferenceEntry> {
    hydra::reference_entries()
}

/// SuperCollider-scoped reference entries for `.scd` scenes.
#[cfg(feature = "supercollider")]
pub fn supercollider_reference_entries()
-> impl Iterator<Item = &'static rustel_core::reference::ReferenceEntry> {
    supercollider::reference_entries()
}

fn install_logger<'js>(
    runtime: &JsRuntime,
    ctx: &Ctx<'js>,
    globals: &rquickjs::Object<'js>,
) -> Result<(), String> {
    let current: rquickjs::Value = globals.get("logger").map_err(|error| error.to_string())?;
    if !current.is_undefined() {
        return Ok(());
    }
    let sink = Rc::clone(runtime.logs());
    let logger = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, args: rquickjs::function::Rest<rquickjs::Value<'js>>| {
            let message = args
                .0
                .first()
                .cloned()
                .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
            let message = rquickjs::Coerced::<String>::from_js(&ctx, message)?.0;
            let kind = args.0.get(1).cloned();
            let line = match kind {
                Some(kind) if rquickjs::Coerced::<bool>::from_js(&ctx, kind.clone())?.0 => {
                    let kind = rquickjs::Coerced::<String>::from_js(&ctx, kind)?.0;
                    format!("[{kind}] {message}")
                }
                _ => message,
            };
            let mut sink = sink.borrow_mut();
            if sink.len() < MAX_BUFFERED_LOGS {
                sink.push(line);
            }
            Ok::<(), rquickjs::Error>(())
        },
    )
    .map_err(|error| error.to_string())?;
    configure_function(&logger, "logger", 2, false).map_err(|error| error.to_string())?;
    globals
        .set("logger", logger)
        .map_err(|error| error.to_string())
}

impl JsRuntime {
    /// Install the native pure-pattern host surface used by transpiled user
    /// JavaScript. Returned objects are real `PatternWrapper` instances, so
    /// identity and prototype methods use the same callback ownership shape.
    ///
    /// The surface is generated from the native registries. Controls are
    /// installed before combinators because later registrations replace
    /// same-named control aliases on the prototype.
    pub fn install_semantic_bindings(&self) -> Result<(), String> {
        let _settings = self.core_settings.bind();
        with_ctx(self, |ctx| -> Result<(), String> {
            let surface = foundation::install(self, ctx.clone())?;
            install_logger(self, &ctx, &surface.globals)?;
            kabelsalat::install(&ctx).map_err(|error| error.to_string())?;
            generators::install(self, ctx.clone(), &surface)?;
            #[cfg(feature = "extensions")]
            extensions::install(self, &ctx, &surface.proto, &surface.globals)?;
            pattern_bindings::install(ctx.clone(), &surface)?;
            let registration_seal = install_user_setup_surface(
                &ctx,
                &surface.proto,
                &surface.globals,
                &surface.install_canonical_shrink_grow,
            )?;
            native_surface::install(&ctx, &surface.proto, &surface.globals)?;
            csound::install(self, &ctx, &surface.globals)?;
            tidal::install(&ctx, &surface.globals)?;
            mondo::install(&ctx, &surface.globals)?;
            #[cfg(feature = "supercollider")]
            supercollider::install(&ctx, &surface.globals)?;
            websocket::install(self, &ctx, &surface.globals)?;
            core_utils::install(&ctx, &surface.globals)?;
            unsupported::install(self, &ctx, &surface.globals)?;
            compat::install(self, &ctx, &surface.proto, &surface.globals)?;
            repl::install(self, &ctx, &surface.proto, &surface.globals)?;
            #[cfg(feature = "hydra")]
            hydra::install(self, &ctx, &surface.globals)?;
            install_midimap_surface(&ctx)?;
            compat::install_aliases(&ctx, &surface.proto, &surface.globals)?;
            registration_seal.finish(&surface.proto)?;
            compat::install_standins(self, &ctx, &surface.proto, &surface.globals)?;
            repl::install_clear_scope(&ctx)?;
            // Last: every layer that can replace a built-in method has run.
            seal_builtin_methods(&ctx, &surface.proto, &surface.globals)
                .map_err(|error| error.to_string())?;
            self.bindings_installed.set(true);
            Ok(())
        })
    }
}
