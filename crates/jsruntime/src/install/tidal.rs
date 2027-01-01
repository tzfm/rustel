/*
tidal.rs - Native Tidal notation frontend (`tidal` and `initTidal`)
Operator semantics follow Strudel packages/tidal/tidal.mjs.
Copyright (C) 2022 Strudel contributors

Rust implementation and additions:
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

use std::sync::Arc;

use rquickjs::function::{Args, Rest, This};
use rustel_mini::tidal::{CHORDS, Words};
use rustel_transpiler::{MAX_TIDAL_SOURCE_BYTES, TidalExpr, TidalProgram, TidalStmt, parse_tidal};

use crate::surface::{BuiltinGlobal, prove_builtin_global};

use super::native_surface::plugin_from_words;
use super::notation::{
    Reading, ScoreCall, clone_scope, constant, declared_arguments, first_value, holds,
    holds_controls, is_controls, joins_patterns, new_scope, reading,
};
use super::*;

mod scales;
mod selection;

const MAX_TIDAL_EVAL_DEPTH: usize = 128;
const MAX_TIDAL_RANGE_ITEMS: usize = 1024;

/// The lane helpers `initTidal()` installs as globals, and Tidal reads.
pub const LANE_NAMES: [&str; 16] = [
    "d1", "d2", "d3", "d4", "d5", "d6", "d7", "d8", "d9", "d10", "d11", "d12", "d13", "d14", "d15",
    "d16",
];

/// Zero-argument side-effecting Tidal actions that auto-invoke in statement position.
const ZERO_ARG_ACTIONS: &[&str] = &["hush"];

pub(super) const REFERENCE_ENTRIES: &[rustel_core::reference::ReferenceEntry] = &[
    rustel_core::reference::ReferenceEntry {
        name: "tidal",
        synonyms: &[],
        summary: "Evaluates a TidalCycles / Haskell-style pattern snippet.",
        description: "Parses and evaluates Haskell-style Tidal notation with curried function application, lambdas, `do` blocks, `let` and `where` bindings, `if`/`then`/`else`, tuples, list cons and concat (`:`, `++`), backtick infix application, negative arguments, `d1`..`d16` and `p \"name\"` lanes, operator sections, and Tidal combination operators (`$`, `&`, `.`, `#`, `>`, `+`, `-`, `*`, `/`, `|+`, `+|`, `|+|`, `~>`, `<~`, `<$>`). A `d1` lane plays by itself: with `$:` before the template it plays twice. Use as a tagged template ``tidal`...` `` or function call `tidal('...')`.",
        params: &[
            rustel_core::reference::ReferenceParam {
                name: "code",
                r#type: "string",
                description: "TidalCycles expression or multi-line lane block",
            },
            rustel_core::reference::ReferenceParam {
                name: "offset",
                r#type: "number",
                description: "optional source offset for editor highlighting",
            },
        ],
        examples: &[
            "tidal`d1 $ s \"bd*2 sd\" # gain 0.8`",
            "tidal`every 2 (fast 2) $ note \"c3 e3 g3\"`",
        ],
        tags: &["notation", "core"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    rustel_core::reference::ReferenceEntry {
        name: "initTidal",
        synonyms: &[],
        summary: "Installs `d1`..`d16` Tidal lane helpers on the score scope.",
        description: "Returns a resolved promise and exposes `d1` through `d16` (`pat => pat.p('dN')`) globally. Later scores keep the names, as they keep a new name from `register()`. Inside ``tidal`...` ``, `d1`..`d16` and `p` are also available without calling `initTidal()` first.",
        params: &[],
        examples: &["await initTidal()\ntidal`d1 $ s \"bd sd\"`"],
        tags: &["notation", "core"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
];

/// Native curried Haskell/Tidal closure with QuickJS-traced lexical environment.
#[derive(Trace, JsLifetime)]
struct TidalLambda<'js> {
    #[qjs(skip_trace)]
    params: Arc<[String]>,
    #[qjs(skip_trace)]
    body: Arc<TidalExpr>,
    env: rquickjs::Object<'js>,
    #[qjs(skip_trace)]
    base_offset: Option<usize>,
    collected: Vec<rquickjs::Value<'js>>,
}

impl_callable_js_class!(TidalLambda<'js>, "TidalLambda", |this, params| {
    let ctx = params.ctx();
    let (param_names, body, env, base_offset, mut collected) = {
        let current = this.borrow();
        (
            Arc::clone(&current.params),
            Arc::clone(&current.body),
            current.env.clone(),
            current.base_offset,
            current.collected.clone(),
        )
    };
    for idx in 0..params.len() {
        if let Some(arg) = params.arg(idx) {
            collected.push(arg);
        }
    }
    // A call in a score always gives an argument. The host gives none to a
    // function that it only runs, as `ref` does.
    if params.is_empty() {
        collected.resize(param_names.len(), js_util::undefined(ctx));
    }
    if collected.len() < param_names.len() {
        return Ok(rquickjs::Class::instance(
            ctx.clone(),
            TidalLambda {
                params: param_names,
                body,
                env,
                base_offset,
                collected,
            },
        )?
        .into_value());
    }
    let child_env = clone_scope(ctx, &env)?;
    for (name, value) in param_names.iter().zip(collected.iter()) {
        child_env.set(name.as_str(), value.clone())?;
    }
    let call = ScoreCall::enter(ctx, "tidal")?;
    let mut result = eval_expr(ctx, &body, &child_env, base_offset, 0)?;
    drop(call);
    for extra in collected.into_iter().skip(param_names.len()) {
        result = eval_app(ctx, result, extra)?;
    }
    Ok(result)
});

/// Native function composition (`f . g`) callable.
#[derive(Trace, JsLifetime)]
struct TidalCompose<'js> {
    left: rquickjs::Value<'js>,
    right: rquickjs::Value<'js>,
}

impl_callable_js_class!(TidalCompose<'js>, "TidalCompose", |this, params| {
    let ctx = params.ctx();
    let (left, right) = {
        let current = this.borrow();
        (current.left.clone(), current.right.clone())
    };
    let arg = params
        .arg(0)
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    let inner = eval_app(ctx, right, arg)?;
    eval_app(ctx, left, inner)
});

/// Native curried binary operator `(op)` or partial section `(l op)` / `(op r)`.
#[derive(Trace, JsLifetime)]
struct TidalOpFn<'js> {
    #[qjs(skip_trace)]
    op: String,
    left: Option<rquickjs::Value<'js>>,
    right: Option<rquickjs::Value<'js>>,
}

impl_callable_js_class!(TidalOpFn<'js>, "TidalOpFn", |this, params| {
    let ctx = params.ctx();
    let (op, left, right) = {
        let current = this.borrow();
        (
            current.op.clone(),
            current.left.clone(),
            current.right.clone(),
        )
    };
    let arg0 = params
        .arg(0)
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    match (left, right) {
        (Some(l), None) => eval_op(ctx, &op, l, arg0),
        (None, Some(r)) => eval_op(ctx, &op, arg0, r),
        (None, None) => {
            if let Some(arg1) = params.arg(1) {
                eval_op(ctx, &op, arg0, arg1)
            } else {
                Ok(rquickjs::Class::instance(
                    ctx.clone(),
                    TidalOpFn {
                        op,
                        left: Some(arg0),
                        right: None,
                    },
                )?
                .into_value())
            }
        }
        (Some(l), Some(r)) => eval_op(ctx, &op, l, r),
    }
});

/// A library function that joins any number of patterns, as `stack(a, b)`.
/// Tidal gives it one list, as `stack [a, b]`.
#[derive(Trace, JsLifetime)]
struct TidalListAdapter<'js> {
    target: Function<'js>,
}

impl_callable_js_class!(TidalListAdapter<'js>, "TidalListAdapter", |this, params| {
    let ctx = params.ctx();
    let target = this.borrow().target.clone();
    let arg = params
        .arg(0)
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    if let Some(array) = arg.as_array() {
        let mut args = Args::new(ctx.clone(), array.len());
        for idx in 0..array.len() {
            let item: rquickjs::Value = array.get(idx)?;
            args.push_arg(item)?;
        }
        args.apply(&target)
    } else {
        let mut args = Args::new(ctx.clone(), 1);
        args.push_arg(arg)?;
        args.apply(&target)
    }
});

/// A lane, `d1`..`d16` or `p "name"`: it plays the pattern it is given.
#[derive(Trace, JsLifetime)]
struct TidalLane {
    #[qjs(skip_trace)]
    name: Arc<str>,
}

impl_callable_js_class!(TidalLane, "TidalLane", |this, params| {
    let ctx = params.ctx();
    let name = Arc::clone(&this.borrow().name);
    let pattern = params.arg(0).unwrap_or_else(|| js_util::undefined(ctx));
    if pattern.is_function() {
        return Err(throw_type_error(
            ctx,
            &format!("tidal: lane {name} expects a pattern, not a function"),
        ));
    }
    let pattern = pattern
        .into_object()
        .filter(|pattern| unwrap_pattern(pattern).is_some())
        .ok_or_else(|| throw_type_error(ctx, &format!("tidal: lane {name} expects a pattern")))?;
    let method: Function = pattern.get("p")?;
    method.call((This(pattern), &*name))
});

/// A method of a pattern, as `midi` or `sc`, with the arguments it has so far.
/// The pattern comes after them, as in `midi 0 $ s "bd"`, or on the left of
/// `#`.
#[derive(Trace, JsLifetime)]
struct TidalMethod<'js> {
    #[qjs(skip_trace)]
    name: Arc<str>,
    /// How many arguments its entry declares. Each can be left out.
    #[qjs(skip_trace)]
    declared: usize,
    collected: Vec<rquickjs::Value<'js>>,
}

impl_callable_js_class!(TidalMethod<'js>, "TidalMethod", |this, params| {
    let ctx = params.ctx();
    let (name, declared, mut collected) = {
        let current = this.borrow();
        (
            Arc::clone(&current.name),
            current.declared,
            current.collected.clone(),
        )
    };
    for idx in 0..params.len() {
        let Some(arg) = params.arg(idx) else { break };
        let wanted = reading(ctx, &name, collected.len())?;
        // Notes are no value, so the other arguments are left out.
        let left_out = (wanted.value || wanted.data) && holds_controls(&arg)?;
        if collected.len() >= declared || left_out {
            return call_method(ctx, &name, arg, collected);
        }
        collected.push(arg);
    }
    let method = TidalMethod {
        name,
        declared,
        collected,
    };
    Ok(rquickjs::Class::instance(ctx.clone(), method)?.into_value())
});

fn call_method<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    pattern: rquickjs::Value<'js>,
    args: Vec<rquickjs::Value<'js>>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let pattern = reify_value(ctx, pattern)?;
    let method: Function = pattern.get(name)?;
    let mut call = Args::new(ctx.clone(), args.len());
    call.this(pattern)?;
    call.push_args(args)?;
    call.apply(&method)
}

/// Maps a function over the values of a pattern. The function can give a
/// value, as `(+ 12) <$> "48 52"`, or a pattern.
#[derive(Trace, JsLifetime)]
struct TidalMap<'js> {
    function: rquickjs::Value<'js>,
}

impl_callable_js_class!(TidalMap<'js>, "TidalMap", |this, params| {
    let ctx = params.ctx();
    let function = this.borrow().function.clone();
    let value = params
        .arg(0)
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    let mapped = eval_app(ctx, function, value)?;
    Ok(reify_value(ctx, mapped)?.into_value())
});

/// Result of `theme <pat>` inside Tidal: acts both as a function
/// (`theme "<t1 t2>" $ s "hh*4"`) and on the right-hand side of `#`
/// (`s "hh*4" # theme "<q1 q2>"`), attaching `ui_theme` per event.
#[derive(Trace, JsLifetime)]
struct TidalTheme<'js> {
    themes: rquickjs::Value<'js>,
    #[qjs(skip_trace)]
    static_name: Option<String>,
}

impl_callable_js_class!(TidalTheme<'js>, "TidalTheme", |this, params| {
    let ctx = params.ctx();
    // Refcount bump so the class borrow guard drops before re-entering JS.
    let themes = this.borrow().themes.clone();
    let pat = params
        .arg(0)
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    apply_tidal_theme(ctx, pat, themes)
});

fn tidal_theme<'js>(
    value: &rquickjs::Value<'js>,
) -> Option<(rquickjs::Value<'js>, Option<String>)> {
    let cls = rquickjs::Class::<TidalTheme>::from_value(value).ok()?;
    let borrowed = cls.borrow();
    // Refcount bump so the class borrow guard drops before re-entering JS.
    let themes = borrowed.themes.clone();
    let static_name = borrowed.static_name.clone();
    Some((themes, static_name))
}

fn plain_theme_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
    .then(|| trimmed.to_owned())
}

fn static_theme_of_value(value: &rquickjs::Value<'_>) -> Option<String> {
    if let Some(text) = value.as_string().and_then(|s| s.to_string().ok()) {
        return plain_theme_name(&text);
    }
    let (pattern, _) = unwrap_pattern(value)?;
    match pattern.as_pure()? {
        Value::Str(text) => plain_theme_name(text.as_str()),
        number @ Value::F64(_) => plain_theme_name(&number.show()),
        _ => None,
    }
}

fn apply_tidal_theme<'js>(
    ctx: &Ctx<'js>,
    pat: rquickjs::Value<'js>,
    themes: rquickjs::Value<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let (receiver, receiver_sidecar) = reify_bridged(ctx, &pat)?;
    let (theme_pat, theme_sidecar) = reify_bridged(ctx, &themes)?;
    Ok(derive_wrapper(
        ctx.clone(),
        receiver.with_ui_theme(&theme_pat),
        &[receiver_sidecar, theme_sidecar],
    )?
    .into_value())
}

fn lane_id_from_number(ctx: &Ctx<'_>, n: f64) -> rquickjs::Result<String> {
    if !n.is_finite() || n.fract() != 0.0 {
        return Err(throw_type_error(
            ctx,
            "tidal: numeric lane id must be an integer",
        ));
    }
    Ok(format!("d{}", n as i64))
}

fn lane_id_from_str(s: &str) -> String {
    let trimmed = s.trim();
    match trimmed.parse::<i64>() {
        Ok(n) => format!("d{n}"),
        Err(_) => trimmed.to_owned(),
    }
}

fn canonical_lane_id<'js>(ctx: &Ctx<'js>, value: rquickjs::Value<'js>) -> rquickjs::Result<String> {
    if let Some((pat, _)) = unwrap_pattern(&value) {
        let sample = match pat.as_pure() {
            Some(val) => Some(val),
            None => {
                let effects = host_effect_boundary(ctx)?;
                let _policy = EffectPolicyScope::enter_state(&effects, EffectPolicy::NONE);
                let span = rustel_core::TimeSpan::new(Fraction::ZERO, Fraction::ONE);
                pat.try_query_state_with_budget(&rustel_core::State::new(span), 1024)
                    .map_err(|limit| rquickjs::Exception::throw_range(ctx, &limit.to_string()))?
                    .into_iter()
                    .next()
                    .map(|hap| hap.value)
            }
        };
        if let Some(val) = sample {
            return match val {
                Value::F64(n) => lane_id_from_number(ctx, n),
                Value::Str(s) => Ok(lane_id_from_str(s.as_str())),
                other => Ok(other.show()),
            };
        }
    }
    if let Some(n) = value.as_number() {
        return lane_id_from_number(ctx, n);
    }
    if let Some(s) = value.as_string() {
        return Ok(lane_id_from_str(&s.to_string()?));
    }
    Ok(lane_id_from_str(
        &rquickjs::Coerced::<String>::from_js(ctx, value)?.0,
    ))
}

fn reify_value<'js>(
    ctx: &Ctx<'js>,
    value: rquickjs::Value<'js>,
) -> rquickjs::Result<rquickjs::Object<'js>> {
    let reify: Function = ctx.globals().get("reify")?;
    let out: rquickjs::Value = reify.call((value,))?;
    out.into_object()
        .ok_or_else(|| throw_type_error(ctx, "tidal: reify() did not return a pattern"))
}

fn eval_app<'js>(
    ctx: &Ctx<'js>,
    callee: rquickjs::Value<'js>,
    arg: rquickjs::Value<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    call_value(ctx, callee, vec![arg])
}

fn call_value<'js>(
    ctx: &Ctx<'js>,
    callee: rquickjs::Value<'js>,
    args: Vec<rquickjs::Value<'js>>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let Some(func) = callee.into_function() else {
        return Err(throw_type_error(
            ctx,
            "tidal: attempted to call a non-function value",
        ));
    };
    let mut call = Args::new(ctx.clone(), args.len());
    call.push_args(args)?;
    call.apply(&func)
}

fn base_op_method(core: &str) -> Option<&'static str> {
    match core {
        ">" | "#" => Some("set"),
        "<" => Some("keep"),
        "+" => Some("add"),
        "-" => Some("sub"),
        "*" => Some("mul"),
        "/" => Some("div"),
        "%" => Some("mod"),
        "**" => Some("pow"),
        _ => None,
    }
}

/// `left op right` for two values: equal, or in order. Texts are in the order
/// of their letters, and anything else counts as a number.
fn compare<'js>(
    ctx: &Ctx<'js>,
    op: &str,
    left: rquickjs::Value<'js>,
    right: rquickjs::Value<'js>,
) -> rquickjs::Result<bool> {
    let [left, right] = [constant(left)?, constant(right)?];
    if [&left, &right]
        .iter()
        .any(|side| unwrap_pattern(side).is_some())
    {
        return Err(throw_type_error(
            ctx,
            &format!("tidal: {op} compares two values, and a pattern can change"),
        ));
    }
    if matches!(op, "==" | "/=") {
        return Ok(js_util::strict_equal(ctx, &left, &right) == (op == "=="));
    }
    let order = match (text_of(&left), text_of(&right)) {
        (Some(left), Some(right)) => left.partial_cmp(&right),
        _ => {
            let [left, right] =
                [left, right].map(|side| rquickjs::Coerced::<f64>::from_js(ctx, side));
            left?.0.partial_cmp(&right?.0)
        }
    };
    Ok(order.is_some_and(|order| match op {
        "<" => order.is_lt(),
        "<=" => order.is_le(),
        ">" => order.is_gt(),
        _ => order.is_ge(),
    }))
}

/// An operator without its bars, and the alignment that they name. A bar
/// marks the side the structure comes from: `|+` the left, `+|` the right,
/// `|+|` both, and `||+` the left with the right squeezed in.
fn split_bars(sym: &str) -> (&str, Option<&'static str>) {
    if let Some(core) = sym.strip_prefix("||") {
        (core, Some("squeeze"))
    } else if let Some(core) = sym
        .strip_prefix('|')
        .and_then(|rest| rest.strip_suffix('|'))
    {
        (core, Some("mix"))
    } else if let Some(core) = sym.strip_prefix('|') {
        (core, Some("in"))
    } else if let Some(core) = sym.strip_suffix('|') {
        (core, Some("out"))
    } else {
        (sym, None)
    }
}

/// Whether an operator with this core takes its values from the right: `#`
/// is a spelling of `|>`.
fn takes_right(core: &str) -> bool {
    matches!(core, "#" | ">")
}

/// The pattern `left` with the pattern `right` applied by a composition
/// method such as `set`, in the structure that `align` names.
fn compose_with<'js>(
    ctx: &Ctx<'js>,
    method: &str,
    align: Option<&str>,
    left: rquickjs::Object<'js>,
    right: rquickjs::Object<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let target: rquickjs::Object = left.get(method)?;
    if let Some(align_name) = align {
        let aligned: Function = target.get(align_name)?;
        aligned.call((This(target), right))
    } else {
        let func: Function = target
            .into_value()
            .into_function()
            .ok_or_else(|| throw_type_error(ctx, &format!("tidal: {method} is not callable")))?;
        func.call((This(left), right))
    }
}

fn eval_op<'js>(
    ctx: &Ctx<'js>,
    sym: &str,
    left: rquickjs::Value<'js>,
    right: rquickjs::Value<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    match sym {
        "overlay" | "append" | "fastappend" => {
            let join: Function = ctx
                .globals()
                .get(rustel_transpiler::tidal_library_name(sym))?;
            return join.call((left, right));
        }
        "mtrigger" | "mt" => {
            let period = constant(left)?
                .as_number()
                .filter(|n| *n > 0.0 && n.fract() == 0.0)
                .ok_or_else(|| {
                    throw_type_error(ctx, "tidal: mtrigger needs a positive cycle count")
                })?;
            return trigger(ctx, Some(period), right);
        }
        "$" => return eval_app(ctx, left, right),
        "&" => return eval_app(ctx, right, left),
        "." => {
            return Ok(
                rquickjs::Class::instance(ctx.clone(), TidalCompose { left, right })?.into_value(),
            );
        }
        // `t ~> p` plays `p` later by `t`, and `t <~ p` earlier: the time
        // is on the left, as in TidalCycles.
        "~>" => {
            let pattern = reify_value(ctx, right)?;
            let late: Function = pattern.get("late")?;
            return late.call((This(pattern), left));
        }
        "<~" => {
            let pattern = reify_value(ctx, right)?;
            let early: Function = pattern.get("early")?;
            return early.call((This(pattern), left));
        }
        "<$>" => {
            if !left.is_function() {
                return Err(throw_type_error(
                    ctx,
                    "tidal: <$> expects a function on its left",
                ));
            }
            let pattern = reify_value(ctx, right)?;
            let map = rquickjs::Class::instance(ctx.clone(), TidalMap { function: left })?;
            let fmap: Function = pattern.get("fmap")?;
            let mapped: rquickjs::Object = fmap.call((This(pattern), map))?;
            let outer_join: Function = mapped.get("outerJoin")?;
            return outer_join.call((This(mapped),));
        }
        "==" | "/=" | "<=" | ">=" => {
            let holds = compare(ctx, sym, left, right)?;
            return Ok(rquickjs::Value::new_bool(ctx.clone(), holds));
        }
        // On patterns these two take the values of one side.
        "<" | ">" if left.is_number() && right.is_number() => {
            let holds = compare(ctx, sym, left, right)?;
            return Ok(rquickjs::Value::new_bool(ctx.clone(), holds));
        }
        "&&" => {
            return Ok(if holds(ctx, left.clone())? {
                right
            } else {
                left
            });
        }
        "||" => {
            return Ok(if holds(ctx, left.clone())? {
                left
            } else {
                right
            });
        }
        ":" => {
            let out = rquickjs::Array::new(ctx.clone())?;
            out.set(0, left)?;
            if let Some(arr) = right.as_array() {
                for i in 0..arr.len() {
                    let item: rquickjs::Value = arr.get(i)?;
                    out.set(i + 1, item)?;
                }
            } else {
                out.set(1, right)?;
            }
            return Ok(out.into_value());
        }
        "++" => {
            if left.is_array() || right.is_array() {
                let (Some(la), Some(ra)) = (left.as_array(), right.as_array()) else {
                    return Err(throw_type_error(
                        ctx,
                        "tidal: ++ cannot combine a list with a non-list",
                    ));
                };
                let out = rquickjs::Array::new(ctx.clone())?;
                for i in 0..la.len() {
                    let item: rquickjs::Value = la.get(i)?;
                    out.set(i, item)?;
                }
                let offset = la.len();
                for i in 0..ra.len() {
                    let item: rquickjs::Value = ra.get(i)?;
                    out.set(offset + i, item)?;
                }
                return Ok(out.into_value());
            }
            let (lp, lsc) = reify_bridged(ctx, &left)?;
            let (rp, rsc) = reify_bridged(ctx, &right)?;
            return Ok(derive_wrapper(
                ctx.clone(),
                rustel_core::fastcat(vec![lp, rp]),
                &[lsc, rsc],
            )?
            .into_value());
        }
        _ => {}
    }

    let (core, align) = split_bars(sym);
    // Haskell's `%` makes a ratio, so `1%8` is an eighth. With a bar it is
    // Tidal's modulo.
    let core = if align.is_none() && core == "%" {
        "/"
    } else {
        core
    };

    if align.is_none()
        && let (Some(a), Some(b)) = (left.as_number(), right.as_number())
    {
        let res = match core {
            "+" => Some(a + b),
            "-" => Some(a - b),
            "*" => Some(a * b),
            "/" => Some(a / b),
            "**" => Some(a.powf(b)),
            _ => None,
        };
        if let Some(val) = res {
            return Ok(rquickjs::Value::new_float(ctx.clone(), val));
        }
    }

    if let Some(method) = base_op_method(core) {
        let left = operand(ctx, sym, "left", left)?;
        if method == "set" && right.is_function() {
            return apply_right(ctx, sym, left, right);
        }
        let right = operand(ctx, sym, "right", right)?;
        if matches!(method, "set" | "keep") {
            refuse_value_on_controls(ctx, sym, &left, &right)?;
        }
        return compose_with(ctx, method, align, left, right);
    }

    Err(rquickjs::Exception::throw_message(
        ctx,
        &format!("tidal: unsupported operator {sym}"),
    ))
}

/// One side of an operator as a pattern.
fn operand<'js>(
    ctx: &Ctx<'js>,
    op: &str,
    side: &str,
    value: rquickjs::Value<'js>,
) -> rquickjs::Result<rquickjs::Object<'js>> {
    if value.is_function() {
        return Err(throw_type_error(
            ctx,
            &format!("tidal: {op} expects a pattern on its {side}, not a function"),
        ));
    }
    reify_value(ctx, value)
}

/// `s "bd" # csound "triangle"`: the right side is a function that waits for
/// the pattern, as each output, `theme` and `fast 2` are.
fn apply_right<'js>(
    ctx: &Ctx<'js>,
    op: &str,
    left: rquickjs::Object<'js>,
    right: rquickjs::Value<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    if rquickjs::Class::<TidalLane>::from_value(&right).is_ok() {
        return Err(throw_type_error(
            ctx,
            &format!("tidal: a lane goes before its pattern, not on the right of {op}"),
        ));
    }
    // A method can have arguments left out, which the pattern is not.
    let method = rquickjs::Class::<TidalMethod>::from_value(&right).ok();
    let applied = if let Some(method) = method {
        let (name, args) = {
            let method = method.borrow();
            (Arc::clone(&method.name), method.collected.clone())
        };
        call_method(ctx, &name, left.into_value(), args)?
    } else {
        eval_app(ctx, right, left.into_value())?
    };
    if applied.is_function() {
        return Err(throw_type_error(
            ctx,
            &format!("tidal: the function on the right of {op} still needs an argument"),
        ));
    }
    Ok(applied)
}

/// Controls take no bare number or text: `s "bd" # 0.5` names no control for
/// the number, so it would change nothing.
fn refuse_value_on_controls<'js>(
    ctx: &Ctx<'js>,
    op: &str,
    left: &rquickjs::Object<'js>,
    right: &rquickjs::Object<'js>,
) -> rquickjs::Result<()> {
    let Some(value) = first_value(right)?.filter(|value| !is_controls(value)) else {
        return Ok(());
    };
    if !first_value(left)?.is_some_and(|value| is_controls(&value)) {
        return Ok(());
    }
    let text = rquickjs::Coerced::<String>::from_js(ctx, value)?.0;
    Err(throw_type_error(
        ctx,
        &format!(
            "tidal: {op} expects controls on its right, as gain 0.5, or a function, got {text}"
        ),
    ))
}

/// Shift local cycle zero to the evaluation time or its next grid boundary.
fn trigger<'js>(
    ctx: &Ctx<'js>,
    period: Option<f64>,
    pattern: rquickjs::Value<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let time: Function = ctx.globals().get("getTime")?;
    let now: f64 = time.call(())?;
    let start = period.map_or(now, |grid| (now / grid).ceil() * grid);
    if start == 0.0 {
        return Ok(pattern);
    }
    eval_op(
        ctx,
        "~>",
        rquickjs::Value::new_float(ctx.clone(), start),
        pattern,
    )
}

fn eval_tidal_builtin<'js>(
    ctx: &Ctx<'js>,
    name: &str,
) -> rquickjs::Result<Option<rquickjs::Value<'js>>> {
    match name {
        "scale" => return scales::scale(ctx).map(Some),
        "fit" | "stitch" | "sew" | "randslice" => return selection::selection(ctx, name).map(Some),
        "once" => {
            let f = Function::new(
                ctx.clone(),
                |ctx: Ctx<'js>, pattern: rquickjs::Value<'js>| {
                    let section = rquickjs::Array::new(ctx.clone())?;
                    section.set(0, 0)?;
                    section.set(1, 1)?;
                    section.set(2, pattern)?;
                    let sequence: Function = ctx.globals().get("seqP")?;
                    let pattern = trigger(&ctx, None, sequence.call((section,))?)?;
                    // An anonymous lane lets several one-shots play alongside d1.
                    let lane = rquickjs::String::from_str(ctx.clone(), "$")?;
                    call_method(&ctx, "p", pattern, vec![lane.into_value()])
                },
            )?;
            return Ok(Some(f.into_value()));
        }
        "arpeggiate" | "arpg" => {
            let arp: Function = ctx.globals().get("arp")?;
            return arp.call(("up",)).map(Some);
        }
        "trigger" | "qtrigger" | "qt" => {
            let period = (name != "trigger").then_some(1.0);
            let f = Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, pattern: rquickjs::Value<'js>| trigger(&ctx, period, pattern),
            )?;
            return Ok(Some(f.into_value()));
        }
        "True" => return Ok(Some(rquickjs::Value::new_bool(ctx.clone(), true))),
        "False" => return Ok(Some(rquickjs::Value::new_bool(ctx.clone(), false))),
        "not" => {
            let f = Function::new(
                ctx.clone(),
                |ctx: Ctx<'js>, v: rquickjs::Value<'js>| -> rquickjs::Result<bool> {
                    Ok(!holds(&ctx, v)?)
                },
            )?;
            return Ok(Some(f.into_value()));
        }
        // `layer [rev, fast 2] pat` stacks each function applied to `pat`.
        // The library has `layer` only as a method: the global name is
        // Hydra's.
        "layer" => {
            let f = Function::new(
                ctx.clone(),
                |ctx: Ctx<'js>,
                 functions: rquickjs::Value<'js>|
                 -> rquickjs::Result<Function<'js>> {
                    let Some(functions) = functions.into_array() else {
                        return Err(throw_type_error(
                            &ctx,
                            "tidal: layer expects a list of functions",
                        ));
                    };
                    Function::new(
                        ctx.clone(),
                        move |ctx: Ctx<'js>,
                              pat: rquickjs::Value<'js>|
                              -> rquickjs::Result<rquickjs::Value<'js>> {
                            let pat = reify_value(&ctx, pat)?;
                            let layer: Function = pat.get("layer")?;
                            let mut args = Args::new(ctx.clone(), functions.len());
                            args.this(pat)?;
                            for function in functions.iter::<rquickjs::Value>() {
                                args.push_arg(function?)?;
                            }
                            args.apply(&layer)
                        },
                    )
                },
            )?;
            return Ok(Some(f.into_value()));
        }
        "fmap" | "overlay" | "append" | "fastappend" | "mtrigger" | "mt" => {
            let map = TidalOpFn {
                op: if name == "fmap" { "<$>" } else { name }.to_owned(),
                left: None,
                right: None,
            };
            return Ok(Some(
                rquickjs::Class::instance(ctx.clone(), map)?.into_value(),
            ));
        }
        "fst" => {
            let f = Function::new(
                ctx.clone(),
                |ctx: Ctx<'js>,
                 pair: rquickjs::Value<'js>|
                 -> rquickjs::Result<rquickjs::Value<'js>> {
                    if let Some(arr) = pair.as_array() {
                        arr.get::<rquickjs::Value>(0)
                    } else {
                        Err(throw_type_error(&ctx, "tidal: fst expects a tuple"))
                    }
                },
            )?;
            return Ok(Some(f.into_value()));
        }
        "snd" => {
            let f = Function::new(
                ctx.clone(),
                |ctx: Ctx<'js>,
                 pair: rquickjs::Value<'js>|
                 -> rquickjs::Result<rquickjs::Value<'js>> {
                    if let Some(arr) = pair.as_array() {
                        arr.get::<rquickjs::Value>(1)
                    } else {
                        Err(throw_type_error(&ctx, "tidal: snd expects a tuple"))
                    }
                },
            )?;
            return Ok(Some(f.into_value()));
        }
        "p" => {
            let f = Function::new(
                ctx.clone(),
                |ctx: Ctx<'js>,
                 id: rquickjs::Value<'js>|
                 -> rquickjs::Result<rquickjs::Class<'js, TidalLane>> {
                    let name = Arc::from(canonical_lane_id(&ctx, id)?);
                    rquickjs::Class::instance(ctx, TidalLane { name })
                },
            )?;
            return Ok(Some(f.into_value()));
        }
        "theme" => {
            let f = Function::new(
                ctx.clone(),
                |ctx: Ctx<'js>,
                 args: Rest<rquickjs::Value<'js>>|
                 -> rquickjs::Result<rquickjs::Value<'js>> {
                    let themes = js_util::argument(&ctx, &args.0, 0);
                    let pat = js_util::argument(&ctx, &args.0, 1);
                    if !pat.is_null() && !pat.is_undefined() {
                        return apply_tidal_theme(&ctx, pat, themes);
                    }
                    let static_name = static_theme_of_value(&themes);
                    Ok(rquickjs::Class::instance(
                        ctx,
                        TidalTheme {
                            themes,
                            static_name,
                        },
                    )?
                    .into_value())
                },
            )?;
            return Ok(Some(f.into_value()));
        }
        _ => {}
    }
    Ok(None)
}

fn eval_get<'js>(ctx: &Ctx<'js>, name: &str) -> rquickjs::Result<rquickjs::Value<'js>> {
    if let Some(&lane) = LANE_NAMES.iter().find(|&&lane| lane == name) {
        let name = Arc::from(lane);
        return Ok(rquickjs::Class::instance(ctx.clone(), TidalLane { name })?.into_value());
    }
    if let Some(builtin) = eval_tidal_builtin(ctx, name)? {
        return Ok(builtin);
    }
    let library_name = rustel_transpiler::tidal_library_name(name);
    let mut value: rquickjs::Value = ctx.globals().get(library_name)?;
    if value.is_undefined() {
        value = crate::surface::registered_function(ctx, name)?;
    }
    if value.is_undefined() {
        return library_method(ctx, library_name)?.ok_or_else(|| {
            rquickjs::Exception::throw_reference(ctx, &format!("tidal: unknown identifier {name}"))
        });
    }
    if joins_patterns(name)
        && let Some(target) = value.as_function().cloned()
    {
        return Ok(
            rquickjs::Class::instance(ctx.clone(), TidalListAdapter { target })?.into_value(),
        );
    }
    Ok(value)
}

/// The method `name` of a pattern, as a function that waits for the pattern.
fn library_method<'js>(
    ctx: &Ctx<'js>,
    name: &str,
) -> rquickjs::Result<Option<rquickjs::Value<'js>>> {
    let pattern: rquickjs::Object = ctx.globals().get("silence")?;
    let Some(declared) = declared_arguments(name) else {
        return Ok(None);
    };
    if !pattern.get::<_, rquickjs::Value>(name)?.is_function() {
        return Ok(None);
    }
    let method = TidalMethod {
        name: Arc::from(name),
        declared,
        collected: Vec::new(),
    };
    Ok(Some(
        rquickjs::Class::instance(ctx.clone(), method)?.into_value(),
    ))
}

fn eval_neg<'js>(
    ctx: &Ctx<'js>,
    value: rquickjs::Value<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    if let Some(n) = value.as_number() {
        return Ok(rquickjs::Value::new_float(ctx.clone(), -n));
    }
    let zero = reify_value(ctx, rquickjs::Value::new_float(ctx.clone(), 0.0))?;
    let rhs = reify_value(ctx, value)?;
    let sub: Function = zero.get("sub")?;
    sub.call((This(zero), rhs))
}

fn eval_range<'js>(
    ctx: &Ctx<'js>,
    start: rquickjs::Value<'js>,
    end: rquickjs::Value<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let (Some(a), Some(b)) = (start.as_number(), end.as_number()) else {
        return Err(throw_type_error(
            ctx,
            "tidal: list range endpoints must be finite numbers",
        ));
    };
    if !a.is_finite() || !b.is_finite() {
        return Err(throw_type_error(
            ctx,
            "tidal: list range endpoints must be finite numbers",
        ));
    }
    let count = ((b - a).abs().floor() as usize).saturating_add(1);
    if count > MAX_TIDAL_RANGE_ITEMS {
        return Err(rquickjs::Exception::throw_range(
            ctx,
            "tidal: list range exceeds 1024 items",
        ));
    }
    let step = if a <= b { 1.0 } else { -1.0 };
    let out = rquickjs::Array::new(ctx.clone())?;
    for i in 0..count {
        out.set(i, a + (i as f64) * step)?;
    }
    Ok(out.into_value())
}

/// Keep a bound literal until the call determines its type. Compiling a
/// Euclidean rhythm as sounds would discard the false steps needed by sew.
#[rquickjs::class]
#[derive(Trace, JsLifetime)]
struct BoundMini {
    #[qjs(skip_trace)]
    source: String,
    #[qjs(skip_trace)]
    offset: Option<usize>,
}

fn read_binding<'js>(
    ctx: &Ctx<'js>,
    value: rquickjs::Value<'js>,
    words: Words,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    if let Ok(literal) = rquickjs::Class::<BoundMini>::from_value(&value) {
        let literal = literal.borrow();
        return mini_at(ctx, words, &literal.source, literal.offset);
    }
    if words != Words::General
        && let Some((pattern, sidecar)) = unwrap_pattern(&value)
    {
        let typed = pattern.fmap(move |v| {
            // The source pattern keeps its values for other uses of the binding.
            v.as_str()
                .and_then(|s| words.number(s))
                .map_or_else(|| v.clone(), Value::F64)
        });
        return Ok(derive_wrapper(ctx.clone(), typed, &[sidecar])?.into_value());
    }
    Ok(value)
}

fn make_binding_value<'js>(
    ctx: &Ctx<'js>,
    params: &[String],
    body: &TidalExpr,
    env: &rquickjs::Object<'js>,
    base_offset: Option<usize>,
    depth: usize,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    if params.is_empty() {
        if let TidalExpr::MiniString { value, byte_start } = body {
            let literal = BoundMini {
                // The scope can outlive the parsed score in a closure.
                source: value.clone(),
                offset: base_offset.and_then(|base| base.checked_add(*byte_start)),
            };
            return Ok(rquickjs::Class::instance(ctx.clone(), literal)?.into_value());
        }
        eval_expr(ctx, body, env, base_offset, depth)
    } else {
        Ok(rquickjs::Class::instance(
            ctx.clone(),
            TidalLambda {
                params: Arc::from(params.to_vec()),
                body: Arc::new(body.clone()),
                env: env.clone(),
                base_offset,
                collected: Vec::new(),
            },
        )?
        .into_value())
    }
}

fn eval_expr<'js>(
    ctx: &Ctx<'js>,
    expr: &TidalExpr,
    env: &rquickjs::Object<'js>,
    base_offset: Option<usize>,
    depth: usize,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    eval_with_words(ctx, expr, env, base_offset, depth, Words::General)
}

/// Read pitches and flags before arithmetic and time transforms run.
fn eval_with_words<'js>(
    ctx: &Ctx<'js>,
    expr: &TidalExpr,
    env: &rquickjs::Object<'js>,
    base_offset: Option<usize>,
    depth: usize,
    words: Words,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    if depth >= MAX_TIDAL_EVAL_DEPTH {
        return Err(rquickjs::Exception::throw_range(
            ctx,
            "tidal: evaluation depth exceeded",
        ));
    }
    let next = depth + 1;
    match expr {
        TidalExpr::Number(n) => Ok(rquickjs::Value::new_float(ctx.clone(), *n)),
        TidalExpr::Neg(inner) => {
            let value = eval_expr(ctx, inner, env, base_offset, next)?;
            eval_neg(ctx, value)
        }
        TidalExpr::MiniString { value, byte_start } => mini_at(
            ctx,
            words,
            value,
            base_offset.and_then(|base| base.checked_add(*byte_start)),
        ),
        TidalExpr::Var(name) => {
            if env.contains_key(name.as_str())? {
                read_binding(ctx, env.get(name.as_str())?, words)
            } else {
                eval_get(ctx, name)
            }
        }
        TidalExpr::Apply(..) => {
            if let Some(call) = plugin_call(expr, env)? {
                return eval_plugin(ctx, call, expr, env, base_offset, next, None);
            }
            eval_call(ctx, expr, env, base_offset, next, words)
        }
        // A plugin takes its words in one call, without the pattern.
        TidalExpr::Infix { op, left, .. } if op == "$" && plugin_call(left, env)?.is_none() => {
            eval_call(ctx, expr, env, base_offset, next, words)
        }
        TidalExpr::Infix { op, left, right } => {
            let l = eval_with_words(ctx, left, env, base_offset, next, words)?;
            // `# vst "comp"` adds the effect to the chain of the pattern, as
            // `.vst("comp")` does, where a union would replace the chain.
            let (core, align) = split_bars(op);
            if takes_right(core)
                && let Some(call) = plugin_call(right, env)?
            {
                // The call has one event for each cycle, which is the
                // structure that `>|` and `|>|` take from the right.
                let onto = if matches!(align, Some("out" | "mix")) {
                    let cycle = rquickjs::Value::new_bool(ctx.clone(), true);
                    let (l, cycle) = (reify_value(ctx, l)?, reify_value(ctx, cycle)?);
                    compose_with(ctx, "keepif", align, l, cycle)?
                } else {
                    l
                };
                return eval_plugin(ctx, call, right, env, base_offset, next, Some(&onto));
            }
            let r = eval_right(ctx, op, right, env, base_offset, next, words)?;
            eval_op(ctx, op, l, r)
        }
        TidalExpr::OpFn(op) => Ok(rquickjs::Class::instance(
            ctx.clone(),
            TidalOpFn {
                op: op.clone(),
                left: None,
                right: None,
            },
        )?
        .into_value()),
        TidalExpr::LeftSection { left, op } => {
            let l = eval_expr(ctx, left, env, base_offset, next)?;
            Ok(rquickjs::Class::instance(
                ctx.clone(),
                TidalOpFn {
                    op: op.clone(),
                    left: Some(l),
                    right: None,
                },
            )?
            .into_value())
        }
        TidalExpr::RightSection { op, right } => {
            // `(# vst "comp")` is `\p -> p # vst "comp"`, so the effect goes
            // on the chain of the pattern it is given. No Tidal name has a
            // `#`, so the parameter shadows nothing. The section is built
            // once, so its copy of the call costs nothing per note.
            if takes_right(split_bars(op).0) && plugin_call(right, env)?.is_some() {
                let onto = "#onto".to_owned();
                let body = TidalExpr::Infix {
                    op: op.clone(),
                    left: Box::new(TidalExpr::Var(onto.clone())),
                    right: right.clone(),
                };
                let lambda = TidalLambda {
                    params: Arc::from([onto]),
                    body: Arc::new(body),
                    env: env.clone(),
                    base_offset,
                    collected: Vec::new(),
                };
                return Ok(rquickjs::Class::instance(ctx.clone(), lambda)?.into_value());
            }
            let r = eval_right(ctx, op, right, env, base_offset, next, words)?;
            Ok(rquickjs::Class::instance(
                ctx.clone(),
                TidalOpFn {
                    op: op.clone(),
                    left: None,
                    right: Some(r),
                },
            )?
            .into_value())
        }
        TidalExpr::Lambda { params, body } => {
            make_binding_value(ctx, params, body, env, base_offset, next)
        }
        TidalExpr::List(items) | TidalExpr::Tuple(items) => {
            let out = rquickjs::Array::new(ctx.clone())?;
            for (idx, item) in items.iter().enumerate() {
                let value = eval_with_words(ctx, item, env, base_offset, next, words)?;
                out.set(idx, value)?;
            }
            Ok(out.into_value())
        }
        TidalExpr::Range(start, end) => {
            let a = eval_expr(ctx, start, env, base_offset, next)?;
            let b = eval_expr(ctx, end, env, base_offset, next)?;
            eval_range(ctx, a, b)
        }
        TidalExpr::Let { bindings, body } => {
            let child_env = clone_scope(ctx, env)?;
            for (name, params, rhs) in bindings {
                let value = make_binding_value(ctx, params, rhs, &child_env, base_offset, next)?;
                child_env.set(name.as_str(), value)?;
            }
            eval_with_words(ctx, body, &child_env, base_offset, next, words)
        }
        TidalExpr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            if eval_condition(ctx, cond, env, base_offset, next)? {
                eval_with_words(ctx, then_branch, env, base_offset, next, words)
            } else {
                eval_with_words(ctx, else_branch, env, base_offset, next, words)
            }
        }
        TidalExpr::Do(stmts) => {
            let child_env = clone_scope(ctx, env)?;
            eval_stmts(ctx, stmts, &child_env, base_offset, next)
        }
        TidalExpr::Unit => Ok(rquickjs::Value::new_undefined(ctx.clone())),
    }
}

/// The right side of an operator. A name alone there has none of its
/// arguments, and the notes on the left are not one of them. A call that is a
/// method too is the method, as `.noisehat()` for `# noisehat`. Any other one,
/// and each control, needs its value.
fn eval_right<'js>(
    ctx: &Ctx<'js>,
    op: &str,
    right: &TidalExpr,
    env: &rquickjs::Object<'js>,
    base_offset: Option<usize>,
    depth: usize,
    words: Words,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let value = eval_with_words(ctx, right, env, base_offset, depth, words)?;
    let TidalExpr::Var(name) = right else {
        return Ok(value);
    };
    let library_name = rustel_transpiler::tidal_library_name(name);
    if !takes_right(split_bars(op).0)
        || env.contains_key(name.as_str())?
        || !js_util::strict_equal(ctx, &value, &ctx.globals().get(library_name)?)
    {
        return Ok(value);
    }
    let control = prove_builtin_global(ctx, library_name);
    if !matches!(control, Some(BuiltinGlobal::Control(_))) {
        if !reading(ctx, library_name, 0)?.data {
            return Ok(value);
        }
        if let Some(method) = library_method(ctx, library_name)? {
            return Ok(method);
        }
    }
    Err(throw_type_error(
        ctx,
        &format!("tidal: {name} on the right of {op} needs a value"),
    ))
}

/// The parts of a call: `every 2 rev $ p` is `every` and three words, and two
/// of them are written next to it.
struct Call<'e> {
    head: &'e TidalExpr,
    words: Vec<&'e TidalExpr>,
    adjacent: usize,
}

fn call_parts(expr: &TidalExpr) -> Call<'_> {
    let mut call = Call {
        head: expr,
        words: Vec::new(),
        adjacent: 0,
    };
    loop {
        call.head = match call.head {
            TidalExpr::Apply(head, word) => {
                call.words.push(word);
                call.adjacent += 1;
                head
            }
            TidalExpr::Infix { op, left, right } if op == "$" => {
                call.words.push(right);
                call.adjacent = 0;
                left
            }
            _ => break,
        };
    }
    call.words.reverse();
    call
}

/// How `name` reads its argument at `index`. A lane name is one text, so a
/// space in it makes no second lane.
fn argument_reading<'js>(ctx: &Ctx<'js>, name: &str, index: usize) -> rquickjs::Result<Reading> {
    if name == "p" {
        return Ok(Reading {
            value: index == 0,
            text: index == 0,
            ..Reading::default()
        });
    }
    reading(ctx, rustel_transpiler::tidal_library_name(name), index)
}

/// How many of the words next to `callee`, which the score names `name`, go to
/// it in one call. A Tidal function takes one at a time, and so does each
/// combinator of the library. Its other functions know what they got only when
/// they get it in one call, as `base 5 2` and `base 5 2 4`.
fn words_at_once<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    callee: &rquickjs::Value<'js>,
    adjacent: usize,
) -> rquickjs::Result<usize> {
    let name = rustel_transpiler::tidal_library_name(name);
    let library: rquickjs::Value = ctx.globals().get(name)?;
    let declared = js_util::strict_equal(ctx, callee, &library)
        .then(|| declared_arguments(name))
        .flatten();
    Ok(declared.map_or(1, |declared| adjacent.min(declared).max(1)))
}

fn eval_call<'js>(
    ctx: &Ctx<'js>,
    expr: &TidalExpr,
    env: &rquickjs::Object<'js>,
    base_offset: Option<usize>,
    depth: usize,
    output: Words,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let Call {
        head,
        words,
        adjacent,
    } = call_parts(expr);
    let mut result = eval_expr(ctx, head, env, base_offset, depth)?;
    // What the score binds takes its words one at a time, as they are.
    let name = match head {
        TidalExpr::Var(name) if !env.contains_key(name.as_str())? => name.as_str(),
        _ => {
            for word in words {
                let arg = eval_expr(ctx, word, env, base_offset, depth)?;
                result = eval_app(ctx, result, arg)?;
            }
            return Ok(result);
        }
    };
    let at_once = words_at_once(ctx, name, &result, adjacent)?;
    let count = words.len();
    let mut args = Vec::with_capacity(count);
    for (position, word) in words.into_iter().enumerate() {
        let index = args.len();
        let reading = argument_reading(ctx, name, index)?;
        let words = match (name, index) {
            ("n", 0) => Words::Notes,
            ("struct" | "mask" | "stitch" | "sew", 0) => Words::Flags,
            ("overlay" | "append" | "fastappend" | "stitch" | "sew", _) => output,
            ("s" | "sound" | "note" | "up", _) => Words::General,
            _ if position + 1 == count => output,
            _ => Words::General,
        };
        let value = eval_argument(ctx, word, reading, env, base_offset, depth, words)?;
        match tuple_numbers(ctx, name, index, &value)? {
            Some(numbers) => args.extend(numbers),
            None => args.push(value),
        }
    }
    let mut args = args.into_iter();
    let first: Vec<_> = args.by_ref().take(at_once).collect();
    result = call_value(ctx, result, first)?;
    for arg in args {
        result = eval_app(ctx, result, arg)?;
    }
    Ok(result)
}

/// An argument as its call reads it: a string is mini-notation, unless the
/// call takes a text there.
fn eval_argument<'js>(
    ctx: &Ctx<'js>,
    arg: &TidalExpr,
    reading: Reading,
    env: &rquickjs::Object<'js>,
    base_offset: Option<usize>,
    depth: usize,
    words: Words,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    match arg {
        TidalExpr::MiniString { value, .. } if reading.text && reading.value => {
            return Ok(rquickjs::String::from_str(ctx.clone(), value)?.into_value());
        }
        TidalExpr::MiniString { value, byte_start } if reading.text => {
            return text_at(ctx, value, *byte_start, base_offset);
        }
        TidalExpr::List(items) if reading.texts => {
            let item = Reading {
                value: true,
                text: true,
                ..Reading::default()
            };
            let out = rquickjs::Array::new(ctx.clone())?;
            for (index, arg) in items.iter().enumerate() {
                out.set(
                    index,
                    eval_argument(ctx, arg, item, env, base_offset, depth, words)?,
                )?;
            }
            return Ok(out.into_value());
        }
        _ => {}
    }
    let value = eval_with_words(ctx, arg, env, base_offset, depth, words)?;
    if reading.value {
        constant(value)
    } else {
        Ok(value)
    }
}

/// The numbers of a tuple that stands for as many arguments of `name`, from
/// `index` on, as in `zoom (0.25, 0.75)`.
fn tuple_numbers<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    index: usize,
    value: &rquickjs::Value<'js>,
) -> rquickjs::Result<Option<Vec<rquickjs::Value<'js>>>> {
    let Some(tuple) = value.as_array().filter(|tuple| tuple.len() > 1) else {
        return Ok(None);
    };
    for index in index..index + tuple.len() {
        if !argument_reading(ctx, name, index)?.number {
            return Ok(None);
        }
    }
    tuple.iter().collect::<rquickjs::Result<_>>().map(Some)
}

/// Whether the condition of an `if` holds. `<` and `>` compare here, while
/// between two patterns elsewhere they take the values of one side.
fn eval_condition<'js>(
    ctx: &Ctx<'js>,
    cond: &TidalExpr,
    env: &rquickjs::Object<'js>,
    base_offset: Option<usize>,
    depth: usize,
) -> rquickjs::Result<bool> {
    let next = depth + 1;
    if depth < MAX_TIDAL_EVAL_DEPTH {
        if let TidalExpr::Infix { op, left, right } = cond {
            match op.as_str() {
                "<" | ">" => {
                    let left = eval_expr(ctx, left, env, base_offset, next)?;
                    let right = eval_expr(ctx, right, env, base_offset, next)?;
                    return compare(ctx, op, left, right);
                }
                "&&" => {
                    return Ok(eval_condition(ctx, left, env, base_offset, next)?
                        && eval_condition(ctx, right, env, base_offset, next)?);
                }
                "||" => {
                    return Ok(eval_condition(ctx, left, env, base_offset, next)?
                        || eval_condition(ctx, right, env, base_offset, next)?);
                }
                _ => {}
            }
        }
        let call = call_parts(cond);
        if let (TidalExpr::Var(name), [cond]) = (call.head, call.words.as_slice())
            && name == "not"
            && !env.contains_key("not")?
        {
            return Ok(!eval_condition(ctx, cond, env, base_offset, next)?);
        }
    }
    let value = eval_expr(ctx, cond, env, base_offset, depth)?;
    holds(ctx, value)
}

/// The call and the number of its words when `expr` is a plugin call:
/// words applied to `vst` or `vsti`, which no binding of the score holds.
fn plugin_call<'js>(
    expr: &TidalExpr,
    env: &rquickjs::Object<'js>,
) -> rquickjs::Result<Option<(&'static str, usize)>> {
    let mut head = expr;
    let mut count = 0;
    while let TidalExpr::Apply(func, _) = head {
        head = func;
        count += 1;
    }
    let call = match head {
        TidalExpr::Var(name) if name == "vst" => "vst",
        TidalExpr::Var(name) if name == "vsti" => "vsti",
        _ => return Ok(None),
    };
    Ok((count > 0 && !env.contains_key(call)?).then_some((call, count)))
}

/// `vst "ott" "depth" 0.6` is one call, as Tidal has no object to hold
/// the parameters: the name, then a key and a value for each one. The
/// name, the keys and a preset are text, not mini-notation, so "serum 2"
/// stays one name. The plugin goes on `onto`, or starts a line. `call` is
/// what [`plugin_call`] finds in `expr`.
fn eval_plugin<'js>(
    ctx: &Ctx<'js>,
    (call, count): (&'static str, usize),
    expr: &TidalExpr,
    env: &rquickjs::Object<'js>,
    base_offset: Option<usize>,
    depth: usize,
    onto: Option<&rquickjs::Value<'js>>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let mut args = Vec::with_capacity(count);
    let mut spine = expr;
    while let TidalExpr::Apply(func, arg) = spine {
        args.push(arg.as_ref());
        spine = func;
    }
    args.reverse();
    let mut words = Vec::with_capacity(count);
    for (index, arg) in args.iter().enumerate() {
        let text = index == 0
            || index % 2 == 1
            || words.last().and_then(text_of).as_deref() == Some("preset");
        let word = match arg {
            TidalExpr::MiniString { value, byte_start } if text => {
                text_at(ctx, value, *byte_start, base_offset)?
            }
            TidalExpr::Var(name)
                if text
                    && !env.contains_key(name.as_str())?
                    && ctx
                        .globals()
                        .get::<_, rquickjs::Value>(name.as_str())?
                        .is_undefined() =>
            {
                return Err(rquickjs::Exception::throw_reference(
                    ctx,
                    &format!("tidal: {call} takes names in quotes, as \"{name}\""),
                ));
            }
            _ => eval_expr(ctx, arg, env, base_offset, depth)?,
        };
        words.push(word);
    }
    let onto = onto
        .map(|pattern| {
            let pattern = reify_value(ctx, pattern.clone())?.into_value();
            unwrap_pattern(&pattern)
                .ok_or_else(|| throw_type_error(ctx, "tidal: # expects a pattern"))
        })
        .transpose()?;
    let plugin = plugin_from_words(ctx.clone(), call, "tidal", words, onto)?;
    Ok(plugin.into_value())
}

fn mini_at<'js>(
    ctx: &Ctx<'js>,
    words: Words,
    value: &str,
    offset: Option<usize>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let offset = offset.filter(|at| at.checked_add(value.len() + 1).is_some());
    if value.contains(['\'', '&'])
        || words == Words::Flags
        || (words == Words::Notes && value.bytes().any(|b| b.is_ascii_alphabetic()))
    {
        let pattern = words
            .pattern(value, offset)
            .map_err(|error| throw_type_error(ctx, &error.to_string()))?;
        return Ok(derive_wrapper(ctx.clone(), pattern, &[])?.into_value());
    }
    let m: Function = ctx.globals().get("m")?;
    m.call((value, offset.map_or(-1, |at| at as i64)))
}

/// A string as one text, marked at its place in the score.
fn text_at<'js>(
    ctx: &Ctx<'js>,
    text: &str,
    byte_start: usize,
    base_offset: Option<usize>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let pattern = rustel_core::pure(rustel_core::Value::Str(text.into()));
    let pattern = match base_offset {
        // The text starts after the opening quote.
        Some(base) => {
            let start = base.saturating_add(byte_start).saturating_add(1);
            pattern.with_added_context(vec![(start, start.saturating_add(text.len()))])
        }
        None => pattern,
    };
    Ok(derive_wrapper(ctx.clone(), pattern, &[])?.into_value())
}

fn eval_stmts<'js>(
    ctx: &Ctx<'js>,
    stmts: &[TidalStmt],
    env: &rquickjs::Object<'js>,
    base_offset: Option<usize>,
    depth: usize,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let mut result = ctx.globals().get::<_, rquickjs::Value>("silence")?;
    for stmt in stmts {
        match stmt {
            TidalStmt::Bind { name, params, body } => {
                let value = make_binding_value(ctx, params, body, env, base_offset, depth)?;
                env.set(name.as_str(), value.clone())?;
                result = value;
            }
            TidalStmt::Expr(expr) => {
                if let TidalExpr::Var(name) = expr
                    && !env.contains_key(name.as_str())?
                    && let Some(table) = table_text(name)
                {
                    log_lines(ctx, &table)?;
                    continue;
                }
                let val = eval_expr(ctx, expr, env, base_offset, depth)?;
                if let Some(diagram) = val.as_string()
                    && matches!(call_parts(expr).head, TidalExpr::Var(name) if name == "drawLine")
                    && !env.contains_key("drawLine")?
                {
                    log_lines(ctx, &diagram.to_string()?)?;
                    continue;
                }
                if let TidalExpr::Var(name) = expr
                    && ZERO_ARG_ACTIONS.contains(&name.as_str())
                    && !env.contains_key(name.as_str())?
                    && let Some(func) = val.as_function()
                {
                    let args = Args::new(ctx.clone(), 0);
                    result = args.apply(func)?;
                } else if let Some((_, static_name)) = tidal_theme(&val) {
                    let Some(name) = static_name else {
                        return Err(throw_type_error(
                            ctx,
                            "tidal: theme on its own line takes one name, use # theme for patterns",
                        ));
                    };
                    let theme_global: Function = ctx.globals().get("theme")?;
                    let _: rquickjs::Value = theme_global.call((name,))?;
                    result = ctx.globals().get::<_, rquickjs::Value>("silence")?;
                } else {
                    result = val;
                }
            }
        }
    }
    read_binding(ctx, result, Words::General)
}

/// Reference queries and drawings leave the playing lanes alone.
fn log_lines(ctx: &Ctx<'_>, text: &str) -> rquickjs::Result<()> {
    let log: Function = ctx.globals().get("logger")?;
    for line in text.lines() {
        log.call::<_, ()>((line,))?;
    }
    Ok(())
}

fn table_text(name: &str) -> Option<String> {
    match name {
        "scaleList" => Some(scales::names().collect::<Vec<_>>().join(" ")),
        "chordList" => Some(
            CHORDS
                .iter()
                .map(|(names, _)| *names)
                .collect::<Vec<_>>()
                .join(" "),
        ),
        "chordTable" => {
            use std::fmt::Write;
            let mut table = String::new();
            for (names, intervals) in CHORDS {
                writeln!(table, "{names} {intervals:?}").ok()?;
            }
            Some(table)
        }
        _ => None,
    }
}

fn eval_program<'js>(
    ctx: &Ctx<'js>,
    program: &TidalProgram,
    base_offset: Option<usize>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let result = ctx.globals().get::<_, rquickjs::Value>("silence")?;
    if program.stmts.is_empty() {
        return Ok(result);
    }
    let env = new_scope(ctx)?;
    eval_stmts(ctx, &program.stmts, &env, base_offset, 0)
}

pub(super) fn install<'js>(ctx: &Ctx<'js>, globals: &rquickjs::Object<'js>) -> Result<(), String> {
    let tidal_fn = Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>,
         args: Rest<rquickjs::Value<'js>>|
         -> rquickjs::Result<rquickjs::Value<'js>> {
            let (source, offset) = super::extract_tagged_source_and_offset(
                &ctx,
                &args.0,
                "tidal",
                MAX_TIDAL_SOURCE_BYTES,
            )?;
            let program = parse_tidal(&source)
                .map_err(|error| rquickjs::Exception::throw_syntax(&ctx, &error.message))?;
            eval_program(&ctx, &program, offset)
        },
    )
    .map_err(|error| error.to_string())?;
    configure_function(&tidal_fn, "tidal", 1, false).map_err(|error| error.to_string())?;

    let init_tidal = Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>| -> rquickjs::Result<rquickjs::Value<'js>> {
            let globals = ctx.globals();
            for name in LANE_NAMES {
                let lane = TidalLane {
                    name: Arc::from(name),
                };
                globals.set(name, rquickjs::Class::instance(ctx.clone(), lane)?)?;
            }
            crate::js_util::resolved_undefined(&ctx)
        },
    )
    .map_err(|error| error.to_string())?;
    configure_function(&init_tidal, "initTidal", 0, false).map_err(|error| error.to_string())?;

    globals
        .set("tidal", tidal_fn)
        .map_err(|error| error.to_string())?;
    globals
        .set("initTidal", init_tidal)
        .map_err(|error| error.to_string())?;
    Ok(())
}
