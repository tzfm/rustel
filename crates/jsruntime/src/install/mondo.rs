/*
mondo.rs - Native Mondo notation frontend (`mondo`, `mondolang`, and `mondi`)
Evaluator semantics follow Strudel packages/mondough/mondough.mjs.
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
use rustel_core::{Pattern, Value};
use rustel_transpiler::{MAX_MONDO_SOURCE_BYTES, MondoExpr, parse_mondo};

use super::native_surface::plugin_from_words;
use super::notation::{
    Reading, ScoreCall, clone_scope, constant, first_value, holds_controls, new_scope, reading,
};
use super::*;

const MAX_MONDO_EVAL_DEPTH: usize = 128;
const MAX_MONDO_RANGE_ITEMS: usize = 1024;

pub(super) const REFERENCE_ENTRIES: &[rustel_core::reference::ReferenceEntry] = &[
    rustel_core::reference::ReferenceEntry {
        name: "mondo",
        synonyms: &[],
        summary: "Evaluates a Mondo Lisp/mini-hybrid pattern expression.",
        description: "Parses and evaluates Mondo notation with `[]` (`square`), `<>` (`angle`), `{}` (`curly`), `,`/`$` (`stack`), `|` (`or`), infix operators (`*`, `/`, `:`, `!`, `@`, `%`, `?`, `+`, `-`, `..`, `&`), `#` pipes, leading `#` lambdas, and Lisp forms (`fn`, `let`, `def`, `match`, `if`). Use as a tagged template ``mondo`...` `` or function call `mondo('...')`.",
        params: &[
            rustel_core::reference::ReferenceParam {
                name: "code",
                r#type: "string",
                description: "Mondo notation expression",
            },
            rustel_core::reference::ReferenceParam {
                name: "offset",
                r#type: "number",
                description: "optional source offset for editor highlighting",
            },
        ],
        examples: &[
            "mondo`s [bd sd] # fast 2`",
            "mondo`note [c3 e3 g3] # s sawtooth # gain 0.3`",
        ],
        tags: &["notation", "core"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    rustel_core::reference::ReferenceEntry {
        name: "mondolang",
        synonyms: &[],
        summary: "Evaluates a Mondo notation expression.",
        description: "Alias for `mondo` matching Strudel's `mondolang` export.",
        params: &[
            rustel_core::reference::ReferenceParam {
                name: "code",
                r#type: "string",
                description: "Mondo notation expression",
            },
            rustel_core::reference::ReferenceParam {
                name: "offset",
                r#type: "number",
                description: "optional source offset for editor highlighting",
            },
        ],
        examples: &["mondolang`s [bd hh*2]`"],
        tags: &["notation", "core"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    rustel_core::reference::ReferenceEntry {
        name: "mondi",
        synonyms: &[],
        summary: "Evaluates a Mondo sequence wrapped in implicit square brackets.",
        description: "Shorthand for ``mondo`[...]` `` that treats its input as a `square` sequence, matching Strudel's `mondi` export.",
        params: &[
            rustel_core::reference::ReferenceParam {
                name: "code",
                r#type: "string",
                description: "Mondo sequence body without outer brackets",
            },
            rustel_core::reference::ReferenceParam {
                name: "offset",
                r#type: "number",
                description: "optional source offset for editor highlighting",
            },
        ],
        examples: &["s(mondi`bd sd hh*2`)"],
        tags: &["notation", "core"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
];

/// Native Mondo closure (`fn` / leading `#` lambda) with QuickJS-traced scope.
#[derive(Trace, JsLifetime)]
struct MondoClosure<'js> {
    #[qjs(skip_trace)]
    params: Arc<[String]>,
    #[qjs(skip_trace)]
    body: Arc<[MondoExpr]>,
    env: rquickjs::Object<'js>,
}

impl_callable_js_class!(MondoClosure<'js>, "MondoClosure", |this, params| {
    let ctx = params.ctx();
    let (param_names, body, env) = {
        let current = this.borrow();
        (
            Arc::clone(&current.params),
            Arc::clone(&current.body),
            current.env.clone(),
        )
    };
    let child_env = clone_scope(ctx, &env)?;
    for (idx, name) in param_names.iter().enumerate() {
        let value = params
            .arg(idx)
            .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
        child_env.set(name.as_str(), value)?;
    }
    let _call = ScoreCall::enter(ctx, "mondo")?;
    eval_body(ctx, &body, &child_env, 0)
});

/// Applies captured arguments to each function yielded by a pattern of functions.
#[derive(Trace, JsLifetime)]
struct MondoCallMapper<'js> {
    args: Vec<rquickjs::Value<'js>>,
}

impl_callable_js_class!(MondoCallMapper<'js>, "MondoCallMapper", |this, params| {
    let ctx = params.ctx();
    let callee = params
        .arg(0)
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    let args = this.borrow().args.clone();
    let result = call_function(ctx, &function_of(ctx, callee)?, args)?;
    reify_js(ctx, result)
});

/// The function a callee holds.
fn function_of<'js>(
    ctx: &Ctx<'js>,
    callee: rquickjs::Value<'js>,
) -> rquickjs::Result<Function<'js>> {
    if let Some(function) = callee.as_function() {
        return Ok(function.clone());
    }
    let text = rquickjs::Coerced::<String>::from_js(ctx, callee)
        .map(|c| c.0)
        .unwrap_or_default();
    Err(throw_type_error(
        ctx,
        &format!("mondo: expected function, got {text}"),
    ))
}

/// The result of a call. A call that sets up the score, as `(setCpm 30)`,
/// has nothing to play and is silence.
fn call_function<'js>(
    ctx: &Ctx<'js>,
    function: &Function<'js>,
    args: Vec<rquickjs::Value<'js>>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let mut call = Args::new(ctx.clone(), args.len());
    call.push_args(args)?;
    let result: rquickjs::Value = call.apply(function)?;
    if result.is_undefined() || result.is_null() || result.is_promise() {
        return ctx.globals().get("silence");
    }
    Ok(result)
}

fn reify_js<'js>(
    ctx: &Ctx<'js>,
    value: rquickjs::Value<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let reify: Function = ctx.globals().get("reify")?;
    reify.call((value,))
}

fn reify_native<'js>(
    ctx: &Ctx<'js>,
    value: rquickjs::Value<'js>,
) -> rquickjs::Result<(Pattern, Sidecar<'js>)> {
    let wrapped = reify_js(ctx, value)?;
    unwrap_pattern(&wrapped)
        .ok_or_else(|| throw_type_error(ctx, "mondo: reify() did not return a pattern"))
}

fn with_span<'js>(
    ctx: &Ctx<'js>,
    value: rquickjs::Value<'js>,
    loc: Option<(usize, usize)>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let Some((start, end)) = loc else {
        return Ok(value);
    };
    if let Some((pattern, sidecar)) = unwrap_pattern(&value) {
        let located = pattern.with_added_context(vec![(start, end)]);
        return Ok(derive_wrapper(ctx.clone(), located, &[sidecar])?.into_value());
    }
    Ok(value)
}

fn mondo_tail<'js>(
    ctx: Ctx<'js>,
    args: Rest<rquickjs::Value<'js>>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let friend = args
        .0
        .first()
        .cloned()
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    let pat = args
        .0
        .get(1)
        .cloned()
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    let (friend_pat, friend_sidecar) = reify_native(&ctx, friend)?;
    let (pat_pat, pat_sidecar) = reify_native(&ctx, pat)?;
    let combined = pat_pat.app_left_collect(friend_pat);
    Ok(derive_wrapper(ctx, combined, &[pat_sidecar, friend_sidecar])?.into_value())
}

fn pattern_value(pattern: Pattern) -> Value {
    Value::Pattern(Box::new(rustel_core::value::PatternValue::new(0, pattern)))
}

fn mondo_range<'js>(
    ctx: Ctx<'js>,
    args: Rest<rquickjs::Value<'js>>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let max_val = args
        .0
        .first()
        .cloned()
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    let min_val = args
        .0
        .get(1)
        .cloned()
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    let (max_pat, max_sidecar) = reify_native(&ctx, max_val)?;
    let (min_pat, min_sidecar) = reify_native(&ctx, min_val)?;

    let min_first = min_pat.query_arc(Fraction::ZERO, Fraction::ONE);
    let max_first = max_pat.query_arc(Fraction::ZERO, Fraction::ONE);
    for (haps, label) in [(&min_first, "start"), (&max_first, "stop")] {
        for hap in haps {
            if !hap.value.as_f64().is_some_and(f64::is_finite) {
                return Err(throw_type_error(
                    &ctx,
                    &format!("mondo: range {label} must be a finite number"),
                ));
            }
        }
    }
    if let (Some(a), Some(b)) = (
        min_first.first().and_then(|h| h.value.as_f64()),
        max_first.first().and_then(|h| h.value.as_f64()),
    ) {
        let len = ((b - a).abs().floor() as usize).saturating_add(1);
        if len > MAX_MONDO_RANGE_ITEMS {
            return Err(rquickjs::Exception::throw_range(
                &ctx,
                "mondo: range exceeds 1024 items",
            ));
        }
    }

    let pattern = min_pat
        .fmap(move |a| {
            let a_num = a.as_f64();
            let inner = max_pat
                .fmap(move |b| {
                    let (Some(start), Some(stop)) = (a_num, b.as_f64()) else {
                        return pattern_value(rustel_core::silence());
                    };
                    if !start.is_finite() || !stop.is_finite() {
                        return pattern_value(rustel_core::silence());
                    }
                    let len = ((stop - start).abs().floor() as usize).saturating_add(1);
                    if len > MAX_MONDO_RANGE_ITEMS {
                        return pattern_value(rustel_core::silence());
                    }
                    let dir = if start <= stop { 1.0 } else { -1.0 };
                    let items = (0..len)
                        .map(|i| rustel_core::pure(Value::F64(start + (i as f64) * dir)))
                        .collect();
                    pattern_value(rustel_core::fastcat(items))
                })
                .mix_join();
            pattern_value(inner)
        })
        .squeeze_join();
    Ok(derive_wrapper(ctx, pattern, &[min_sidecar, max_sidecar])?.into_value())
}

fn call_global_variadic<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    items: Vec<rquickjs::Value<'js>>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let func: Function = ctx.globals().get(name)?;
    let mut args = Args::new(ctx.clone(), items.len());
    args.push_args(items)?;
    args.apply(&func)
}

fn mondo_lib_lookup<'js>(
    ctx: &Ctx<'js>,
    name: &str,
) -> rquickjs::Result<Option<rquickjs::Value<'js>>> {
    let globals = ctx.globals();
    let value: rquickjs::Value = match name {
        "nope" => Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, args: Rest<rquickjs::Value<'js>>| {
                Ok::<_, rquickjs::Error>(
                    args.0
                        .last()
                        .cloned()
                        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx)),
                )
            },
        )?
        .into_value(),
        "-" => Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, a: rquickjs::Value<'js>, b: rquickjs::Value<'js>| {
                let pat = reify_js(&ctx, b)?
                    .into_object()
                    .ok_or_else(|| throw_type_error(&ctx, "mondo: '-' expects a pattern"))?;
                let early: Function = pat.get("early")?;
                early.call::<_, rquickjs::Value>((This(pat), a))
            },
        )?
        .into_value(),
        "+" => Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, a: rquickjs::Value<'js>, b: rquickjs::Value<'js>| {
                let pat = reify_js(&ctx, b)?
                    .into_object()
                    .ok_or_else(|| throw_type_error(&ctx, "mondo: '+' expects a pattern"))?;
                let late: Function = pat.get("late")?;
                late.call::<_, rquickjs::Value>((This(pat), a))
            },
        )?
        .into_value(),
        "_" | "~" => globals.get("silence")?,
        "curly" => globals.get("stepcat")?,
        "square" => Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, args: Rest<rquickjs::Value<'js>>| {
                let cat = call_global_variadic(&ctx, "stepcat", args.0)?
                    .into_object()
                    .ok_or_else(|| {
                        throw_type_error(&ctx, "mondo: stepcat did not return a pattern")
                    })?;
                let set_steps: Function = cat.get("setSteps")?;
                set_steps.call::<_, rquickjs::Value>((This(cat), 1))
            },
        )?
        .into_value(),
        "angle" => Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, args: Rest<rquickjs::Value<'js>>| {
                let cat = call_global_variadic(&ctx, "stepcat", args.0)?
                    .into_object()
                    .ok_or_else(|| {
                        throw_type_error(&ctx, "mondo: stepcat did not return a pattern")
                    })?;
                let pace: Function = cat.get("pace")?;
                pace.call::<_, rquickjs::Value>((This(cat), 1))
            },
        )?
        .into_value(),
        "*" => globals.get("fast")?,
        "/" => globals.get("slow")?,
        "!" => globals.get("replicate")?,
        "@" => globals.get("expand")?,
        "%" => globals.get("pace")?,
        "?" => globals.get("degradeBy")?,
        "&" => globals.get("bjork")?,
        ":" => Function::new(ctx.clone(), mondo_tail)?.into_value(),
        ".." => Function::new(ctx.clone(), mondo_range)?.into_value(),
        "def" => Function::new(ctx.clone(), |ctx: Ctx<'js>| {
            ctx.globals().get::<_, rquickjs::Value>("silence")
        })?
        .into_value(),
        "or" => Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, args: Rest<rquickjs::Value<'js>>| {
                call_global_variadic(&ctx, "chooseIn", args.0)
            },
        )?
        .into_value(),
        // A plugin takes its name when the score is built, so `vst` and
        // `vsti` are called there, not once per note. The name comes first,
        // then a key and a value for each parameter, as Strudel's object
        // holds them: `vst ott depth 0.6`. A pipe adds the pattern last, so
        // `s bd # vst ott depth 0.6` is `(vst ott depth 0.6 (s bd))`, an
        // even count, and `vsti dexed` on its own starts a pattern.
        "vst" | "vsti" => {
            let call: &'static str = if name == "vst" { "vst" } else { "vsti" };
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, args: Rest<rquickjs::Value<'js>>| {
                    mondo_plugin(&ctx, call, args.0)
                },
            )?
            .into_value()
        }
        _ => return Ok(None),
    };
    Ok(Some(value))
}

/// What a name outside the score's own bindings means: one of Mondo's own
/// words, else a function `register()` published, else a global, else
/// undefined.
fn global_binding<'js>(ctx: &Ctx<'js>, name: &str) -> rquickjs::Result<rquickjs::Value<'js>> {
    if let Some(found) = mondo_lib_lookup(ctx, name)? {
        return Ok(found);
    }
    let registered = crate::surface::registered_function(ctx, name)?;
    if !registered.is_undefined() {
        return Ok(registered);
    }
    ctx.globals().get(name)
}

/// What the score binds to `name`, with `def`, `let` or a parameter of `fn`.
fn local<'js>(
    scope: &rquickjs::Object<'js>,
    name: &str,
) -> rquickjs::Result<Option<rquickjs::Value<'js>>> {
    if !scope.contains_key(name)? {
        return Ok(None);
    }
    let value: rquickjs::Value = scope.get(name)?;
    Ok((!value.is_undefined()).then_some(value))
}

fn eval_symbol<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    loc: Option<(usize, usize)>,
    scope: &rquickjs::Object<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    if let Some(local) = local(scope, name)? {
        // A function stays one, for a call that takes a function.
        return if local.is_function() {
            Ok(local)
        } else {
            reify_js(ctx, local)
        };
    }
    let variable = global_binding(ctx, name)?;
    if variable.is_undefined() {
        return word(ctx, name, loc);
    }
    with_span(ctx, reify_js(ctx, variable)?, loc)
}

/// A bare word or a quoted string: one text, at its place in the score.
fn word<'js>(
    ctx: &Ctx<'js>,
    text: &str,
    loc: Option<(usize, usize)>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let text = rquickjs::String::from_str(ctx.clone(), text)?.into_value();
    with_span(ctx, reify_js(ctx, text)?, loc)
}

/// How a call of `name` with `count` arguments reads the one at `index`.
///
/// `vst` and `vsti` name a plugin and its parameters, as `vst verb room 0.5`:
/// the name is the first argument, and the keys the odd ones up to the
/// pattern a pipe adds last.
fn argument_reading<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    index: usize,
    count: usize,
) -> rquickjs::Result<Reading> {
    if matches!(name, "vst" | "vsti") {
        let words = if count.is_multiple_of(2) {
            count - 1
        } else {
            count
        };
        return Ok(Reading {
            text: index == 0 || (index % 2 == 1 && index < words),
            ..Reading::default()
        });
    }
    reading(ctx, name, index)
}

/// An argument as its call reads it. A bare word where the call takes a text
/// is that text, though a function can have the same name, as `delay` in
/// `vst delay`. A local of the score is what the score binds to it.
fn eval_argument<'js>(
    ctx: &Ctx<'js>,
    arg: &MondoExpr,
    reading: Reading,
    scope: &rquickjs::Object<'js>,
    depth: usize,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    if let MondoExpr::Symbol { name, loc } = arg {
        match local(scope, name)? {
            Some(local) if reading.value => return constant(local),
            None if reading.value && reading.flag && matches!(name.as_str(), "true" | "false") => {
                return Ok(rquickjs::Value::new_bool(ctx.clone(), name == "true"));
            }
            None if reading.text => {
                let text = word(ctx, name, *loc)?;
                return if reading.value {
                    constant(text)
                } else {
                    Ok(text)
                };
            }
            _ => {}
        }
    }
    let value = eval_expr(ctx, arg, scope, depth)?;
    if reading.value {
        constant(value)
    } else {
        Ok(value)
    }
}

/// A name no function holds, called as a method of the pattern a pipe adds
/// last. Switch Angel's `sc` is only a method, so `n [0 2 4] # sc` is
/// `n("0 2 4").sc()`.
fn call_method<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    args: &[rquickjs::Value<'js>],
) -> rquickjs::Result<Option<rquickjs::Value<'js>>> {
    let Some((receiver, rest)) = args.split_last() else {
        return Ok(None);
    };
    let Some(receiver) = receiver
        .as_object()
        .filter(|_| unwrap_pattern(receiver).is_some())
    else {
        return Ok(None);
    };
    let Some(method) = receiver.get::<_, rquickjs::Value>(name)?.into_function() else {
        return Ok(None);
    };
    let mut call = Args::new(ctx.clone(), rest.len());
    call.this(receiver.clone())?;
    call.push_args(rest.iter().cloned())?;
    call.apply(&method).map(Some)
}

/// A call. A name is called once, when the score is built, so its result
/// keeps its steps, and a call that sets the tempo or takes a sample map
/// runs while the score is read. Strudel maps the call over a pattern of the
/// function instead, which loses the steps of the result.
fn eval_call<'js>(
    ctx: &Ctx<'js>,
    callee: &MondoExpr,
    args: &[MondoExpr],
    scope: &rquickjs::Object<'js>,
    depth: usize,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let (function, name, loc) = match callee {
        MondoExpr::Symbol { name, loc } => match local(scope, name)? {
            Some(local) => (local, None, None),
            None => (global_binding(ctx, name)?, Some(name.as_str()), *loc),
        },
        callee => (eval_expr(ctx, callee, scope, depth)?, None, None),
    };
    let is_method = name.is_some() && function.is_undefined();
    let mut values = Vec::with_capacity(args.len());
    for (index, arg) in args.iter().enumerate() {
        let reading = match name {
            // The last argument of a method is the pattern that it is of.
            Some(name) if !is_method || index + 1 < args.len() => {
                argument_reading(ctx, name, index, args.len())?
            }
            _ => Reading::default(),
        };
        values.push(eval_argument(ctx, arg, reading, scope, depth)?);
    }
    if let Some(name) = name.filter(|_| is_method) {
        return match call_method(ctx, name, &values)? {
            Some(called) => Ok(called),
            None => Err(throw_type_error(
                ctx,
                &format!("mondo: expected function, got {name}"),
            )),
        };
    }
    call_value(ctx, function, values, loc)
}

/// Calls what a callee evaluates to: a function, or a pattern of functions
/// as `<rev (fast 2)>`, where a rest plays nothing. `loc` is the place of a
/// function in the score. A pattern holds the places of its own.
fn call_value<'js>(
    ctx: &Ctx<'js>,
    callee: rquickjs::Value<'js>,
    args: Vec<rquickjs::Value<'js>>,
    loc: Option<(usize, usize)>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let Some((pattern, _)) = unwrap_pattern(&callee) else {
        let called = call_function(ctx, &function_of(ctx, callee)?, args)?;
        return result_of(ctx, called, loc.into_iter().collect());
    };
    let first = first_value(&callee)?;
    if pattern.as_pure().is_some() {
        let function = function_of(ctx, first.unwrap_or_else(|| js_util::undefined(ctx)))?;
        let events = pattern.query_arc(Fraction::ZERO, Fraction::ONE);
        let places = events.first().map(|event| event.context.to_vec());
        let called = call_function(ctx, &function, args)?;
        return result_of(ctx, called, places.unwrap_or_default());
    }
    if let Some(first) = first {
        function_of(ctx, first)?;
    }
    let mapper = rquickjs::Class::instance(ctx.clone(), MondoCallMapper { args })?.into_value();
    let callee: rquickjs::Object = callee.get()?;
    let fmap: Function = callee.get("fmap")?;
    let mapped: rquickjs::Object = fmap.call((This(callee), mapper))?;
    let inner_join: Function = mapped.get("innerJoin")?;
    inner_join.call((This(mapped),))
}

/// The result of a call, with the places of its callee on each event.
///
/// A signal answers for the span that asks, and so does a random choice, as
/// `(chooseIn bd sd)`. Strudel asks a call cycle by cycle, so the choice holds
/// for a cycle, and here it does too.
fn result_of<'js>(
    ctx: &Ctx<'js>,
    called: rquickjs::Value<'js>,
    places: Vec<(usize, usize)>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let Some((mut pattern, sidecar)) = unwrap_pattern(&called) else {
        return Ok(called);
    };
    if pattern.purity().span_read == rustel_core::purity::SpanRead::Yes {
        pattern = pattern.split_queries().with_steps_of(&pattern);
    } else if places.is_empty() {
        return Ok(called);
    }
    if !places.is_empty() {
        pattern = pattern.with_added_context(places);
    }
    Ok(derive_wrapper(ctx.clone(), pattern, &[sidecar])?.into_value())
}

fn eval_body<'js>(
    ctx: &Ctx<'js>,
    body: &[MondoExpr],
    scope: &rquickjs::Object<'js>,
    depth: usize,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let mut last = rquickjs::Value::new_undefined(ctx.clone());
    for expr in body {
        last = eval_expr(ctx, expr, scope, depth)?;
    }
    Ok(last)
}

fn is_truthy<'js>(ctx: &Ctx<'js>, value: &rquickjs::Value<'js>) -> rquickjs::Result<bool> {
    Ok(rquickjs::Coerced::<bool>::from_js(ctx, value.clone())?.0)
}

fn eval_expr<'js>(
    ctx: &Ctx<'js>,
    expr: &MondoExpr,
    scope: &rquickjs::Object<'js>,
    depth: usize,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    if depth >= MAX_MONDO_EVAL_DEPTH {
        return Err(rquickjs::Exception::throw_range(
            ctx,
            "mondo: evaluation depth exceeded",
        ));
    }
    let next = depth + 1;
    match expr {
        MondoExpr::Silence => ctx.globals().get("silence"),
        MondoExpr::Number { value, loc } => {
            let pat = reify_js(ctx, rquickjs::Value::new_float(ctx.clone(), *value))?;
            with_span(ctx, pat, *loc)
        }
        MondoExpr::String { value, loc } => word(ctx, value, *loc),
        MondoExpr::Symbol { name, loc } => eval_symbol(ctx, name, *loc, scope),
        MondoExpr::Call { callee, args } => eval_call(ctx, callee, args, scope, next),
        MondoExpr::Fn { params, body } => Ok(rquickjs::Class::instance(
            ctx.clone(),
            MondoClosure {
                params: Arc::from(params.as_slice()),
                body: Arc::from(body.as_slice()),
                env: scope.clone(),
            },
        )?
        .into_value()),
        MondoExpr::Let { bindings, body } => {
            let child_scope = clone_scope(ctx, scope)?;
            for (name, value_expr) in bindings {
                let value = eval_expr(ctx, value_expr, scope, next)?;
                child_scope.set(name.as_str(), value)?;
            }
            eval_body(ctx, body, &child_scope, next)
        }
        MondoExpr::Def { name, value } => {
            let bound = eval_expr(ctx, value, scope, next)?;
            scope.set(name.as_str(), bound)?;
            ctx.globals().get("silence")
        }
        MondoExpr::Match { clauses } => {
            for (pred, branch) in clauses {
                match pred {
                    None => return eval_expr(ctx, branch, scope, next),
                    Some(cond) => {
                        if is_truthy(ctx, &eval_expr(ctx, cond, scope, next)?)? {
                            return eval_expr(ctx, branch, scope, next);
                        }
                    }
                }
            }
            Ok(rquickjs::Value::new_undefined(ctx.clone()))
        }
        MondoExpr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            if is_truthy(ctx, &eval_expr(ctx, cond, scope, next)?)? {
                eval_expr(ctx, then_branch, scope, next)
            } else {
                eval_expr(ctx, else_branch, scope, next)
            }
        }
    }
}

/// `vst` or `vsti` from Mondo: `args` holds the name, a key and a value for
/// each parameter, and, when piped, the pattern last.
fn mondo_plugin<'js>(
    ctx: &Ctx<'js>,
    call: &'static str,
    mut args: Vec<rquickjs::Value<'js>>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    // An even count: the name is out, and a piped control pattern sits last.
    // Only pop when the trailing argument is actually a control pattern so a
    // stray trailing key (`vst ott depth`) or scalar pattern is not misread as
    // a piped receiver.
    let pattern = if args.len().is_multiple_of(2)
        && match args.last() {
            Some(last) => holds_controls(last)?,
            None => false,
        } {
        args.pop()
    } else {
        None
    };
    // A pipe whose last key has no value makes the count odd, as a call
    // on its own: the pattern then stands where that value would, and a
    // pattern of controls is never the value of a parameter.
    if pattern.is_none()
        && args.len() > 1
        && let Some(last) = args.last()
        && holds_controls(last)?
    {
        return Err(throw_type_error(
            ctx,
            &format!("mondo: each parameter of {call} needs a value"),
        ));
    }
    let onto = pattern
        .map(|pattern| reify_native(ctx, pattern))
        .transpose()?;
    Ok(plugin_from_words(ctx.clone(), call, "mondo", args, onto)?.into_value())
}

/// The parts of a score, each after a `$`, in one stack. A `hush` drops the
/// parts before it, as it drops the lanes.
fn eval_parts<'js>(
    ctx: &Ctx<'js>,
    parts: &[MondoExpr],
    scope: &rquickjs::Object<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let mut playing = Vec::with_capacity(parts.len());
    let mut lanes = repl::collected_lanes(ctx)?;
    for part in parts {
        let played = eval_expr(ctx, part, scope, 1)?;
        if constant(played.clone())?.is_function() {
            return Err(throw_type_error(
                ctx,
                "mondo: a part of the score is a function, not a pattern. Call it with all of its arguments, as `(fast 2 bd)` or `(hush)`",
            ));
        }
        let left = repl::collected_lanes(ctx)?;
        if !js_util::strict_equal(ctx, &left, &lanes) {
            playing.clear();
            lanes = left;
        }
        // A call that sets up the score can return its argument, as
        // `setDefaultVoicings` does. That is nothing to play.
        if unwrap_pattern(&played).is_some() {
            playing.push(played);
        }
    }
    call_value(ctx, global_binding(ctx, "stack")?, playing, None)
}

fn run_mondo<'js>(
    ctx: &Ctx<'js>,
    args: &[rquickjs::Value<'js>],
    wrap_square: bool,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let (source, offset) =
        super::extract_tagged_source_and_offset(ctx, args, "mondo", MAX_MONDO_SOURCE_BYTES)?;
    let root = parse_mondo(&source, offset, wrap_square)
        .map_err(|error| rquickjs::Exception::throw_syntax(ctx, &error.message))?;
    let scope = new_scope(ctx)?;
    match &root {
        MondoExpr::Call { callee, args } if matches!(callee.as_ref(), MondoExpr::Symbol { name, loc: None } if name == "stack") => {
            eval_parts(ctx, args, &scope)
        }
        root => eval_expr(ctx, root, &scope, 0),
    }
}

pub(super) fn install<'js>(ctx: &Ctx<'js>, globals: &rquickjs::Object<'js>) -> Result<(), String> {
    for (name, wrap_square) in [("mondo", false), ("mondolang", false), ("mondi", true)] {
        let func = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<rquickjs::Value<'js>>| {
                run_mondo(&ctx, &args.0, wrap_square)
            },
        )
        .map_err(|error| error.to_string())?;
        configure_function(&func, name, 1, false).map_err(|error| error.to_string())?;
        globals.set(name, func).map_err(|error| error.to_string())?;
    }
    Ok(())
}
