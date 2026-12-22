//! `console.log`, `console.warn` and `console.error`: one log line for each call.

use super::{values::coerced_string, *};
use crate::surface::effects::quiet;

/// Where a deeper object is not written out.
const MAX_DEPTH: usize = 3;

/// Where the text of one object ends.
const MAX_OBJECT_TEXT: usize = 2_000;

pub(super) fn call<'js>(
    ctx: Ctx<'js>,
    args: rquickjs::function::Rest<rquickjs::Value<'js>>,
    level: Option<&'static str>,
) {
    let mut line = String::new();
    for (index, value) in args.0.into_iter().enumerate() {
        if index > 0 {
            line.push(' ');
        }
        let limit = line.len() + MAX_OBJECT_TEXT;
        if write_value(&ctx, value, 0, limit, &mut line).is_err() {
            return;
        }
    }
    let Ok(logger) = ctx.globals().get::<_, Function>("logger") else {
        return;
    };
    let _ = match level {
        Some(level) => logger.call::<_, ()>((line, level)),
        None => logger.call::<_, ()>((line,)),
    };
}

/// An event or a time writes its own `show()`. Another object writes its
/// entries, since its default text is only `[object Object]`.
fn write_value<'js>(
    ctx: &Ctx<'js>,
    value: rquickjs::Value<'js>,
    depth: usize,
    limit: usize,
    line: &mut String,
) -> rquickjs::Result<()> {
    if depth > 0 && value.is_string() {
        line.push('\'');
        line.push_str(&coerced_string(ctx, value)?);
        line.push('\'');
        return Ok(());
    }
    let Some(object) = value.as_object().filter(|_| !value.is_function()) else {
        line.push_str(&coerced_string(ctx, value)?);
        return Ok(());
    };
    if unwrap_pattern(&value).is_some() {
        line.push_str("Pattern");
        return Ok(());
    }
    if let Some(Some(show)) = quiet(ctx, object.get::<_, Option<Function>>("show"))
        && let Some(text) = quiet(
            ctx,
            show.call::<_, String>((rquickjs::function::This(object.clone()),)),
        )
    {
        line.push_str(&text);
        return Ok(());
    }
    if let Some(items) = value.as_array() {
        let items = items
            .iter::<rquickjs::Value>()
            .map(|item| Ok((None, item?)));
        return write_entries(ctx, items, ['[', ']'], depth, limit, line);
    }
    if let Some(text) = quiet(ctx, coerced_string(ctx, value.clone()))
        && text != "[object Object]"
    {
        line.push_str(&text);
        return Ok(());
    }
    let entries = object
        .props::<String, rquickjs::Value>()
        .map(|entry| entry.map(|(name, value)| (Some(name), value)));
    write_entries(ctx, entries, ['{', '}'], depth, limit, line)
}

fn write_entries<'js>(
    ctx: &Ctx<'js>,
    entries: impl Iterator<Item = rquickjs::Result<(Option<String>, rquickjs::Value<'js>)>>,
    [open, close]: [char; 2],
    depth: usize,
    limit: usize,
    line: &mut String,
) -> rquickjs::Result<()> {
    line.push(open);
    for (index, entry) in entries.enumerate() {
        if index > 0 {
            line.push_str(", ");
        }
        if depth == MAX_DEPTH || line.len() >= limit {
            line.push('…');
            break;
        }
        let (name, value) = entry?;
        if let Some(name) = name {
            line.push_str(&name);
            line.push_str(": ");
        }
        write_value(ctx, value, depth + 1, limit, line)?;
    }
    line.push(close);
    Ok(())
}
