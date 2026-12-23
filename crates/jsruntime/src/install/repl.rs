//! Native terminal score bindings.

use super::*;
use crate::js_util;

mod lanes;
mod query;
mod tempo;
mod timeline;
mod visuals;

pub(super) use lanes::collected_lanes;
pub(crate) use lanes::lane_tagged;
pub(super) use query::run_query;
pub(super) use visuals::install_clear_scope;
pub(crate) use visuals::visual_slot;

pub(super) fn install<'js>(
    runtime: &JsRuntime,
    ctx: &Ctx<'js>,
    proto: &rquickjs::Object<'js>,
    globals: &rquickjs::Object<'js>,
) -> Result<(), String> {
    query::install(ctx, proto)?;
    tempo::install(runtime, ctx, globals)?;
    visuals::install(runtime, ctx, proto, globals)?;
    lanes::install(runtime, ctx, proto, globals)?;
    timeline::install(runtime, ctx, globals)?;
    Ok(())
}
