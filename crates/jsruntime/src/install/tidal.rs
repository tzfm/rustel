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

use rquickjs::{
    class::{JsCell, JsClass, Readable},
    function::{Args, Params, Rest, This},
};
use rustel_transpiler::{MAX_TIDAL_SOURCE_BYTES, TidalExpr, TidalProgram, TidalStmt, parse_tidal};

use super::*;

const MAX_TIDAL_EVAL_DEPTH: usize = 128;
const MAX_TIDAL_RANGE_ITEMS: usize = 1024;

const LIST_FNS: &[&str] = &[
    "stack",
    "cat",
    "slowcat",
    "fastcat",
    "seq",
    "sequence",
    "timecat",
    "layer",
    "choose",
    "chooseCycles",
    "randcat",
];

const LANE_NAMES: [&str; 9] = ["d1", "d2", "d3", "d4", "d5", "d6", "d7", "d8", "d9"];

pub(super) const REFERENCE_ENTRIES: &[rustel_core::reference::ReferenceEntry] = &[
    rustel_core::reference::ReferenceEntry {
        name: "tidal",
        synonyms: &[],
        summary: "Evaluates a TidalCycles / Haskell-style pattern snippet.",
        description: "Parses and evaluates Haskell-style Tidal notation with curried function application, lambdas, local bindings, `d1`..`d9` lanes, operator sections, and Tidal combination operators (`$`, `&`, `.`, `#`, `>`, `+`, `-`, `*`, `/`, `|+`, `+|`, `|+|`, `~>`, `<~`, `<$>`). Use as a tagged template ``tidal`...` `` or function call `tidal('...')`.",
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
        summary: "Installs `d1`..`d9` Tidal lane helpers on the score scope.",
        description: "Returns a resolved promise and exposes `d1` through `d9` (`pat => pat.p('dN')`) globally. Inside ``tidal`...` ``, `d1`..`d9` are also available without calling `initTidal()` first.",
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

impl<'js> JsClass<'js> for TidalLambda<'js> {
    const NAME: &'static str = "TidalLambda";
    const KIND: rquickjs::class::ClassKind = rquickjs::class::ClassKind::Callable;
    type Mutable = Readable;

    fn prototype(ctx: &Ctx<'js>) -> rquickjs::Result<Option<rquickjs::Object<'js>>> {
        Ok(Some(Function::prototype(ctx.clone())))
    }

    fn constructor(
        _ctx: &Ctx<'js>,
    ) -> rquickjs::Result<Option<rquickjs::function::Constructor<'js>>> {
        Ok(None)
    }

    fn call<'a>(
        this: &JsCell<'js, Self>,
        params: Params<'a, 'js>,
    ) -> rquickjs::Result<rquickjs::Value<'js>> {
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
        let mut result = eval_expr(ctx, &body, &child_env, base_offset, 0)?;
        for extra in collected.into_iter().skip(param_names.len()) {
            result = eval_app(ctx, result, extra)?;
        }
        Ok(result)
    }
}

/// Native function composition (`f . g`) callable.
#[derive(Trace, JsLifetime)]
struct TidalCompose<'js> {
    left: rquickjs::Value<'js>,
    right: rquickjs::Value<'js>,
}

impl<'js> JsClass<'js> for TidalCompose<'js> {
    const NAME: &'static str = "TidalCompose";
    const KIND: rquickjs::class::ClassKind = rquickjs::class::ClassKind::Callable;
    type Mutable = Readable;

    fn prototype(ctx: &Ctx<'js>) -> rquickjs::Result<Option<rquickjs::Object<'js>>> {
        Ok(Some(Function::prototype(ctx.clone())))
    }

    fn constructor(
        _ctx: &Ctx<'js>,
    ) -> rquickjs::Result<Option<rquickjs::function::Constructor<'js>>> {
        Ok(None)
    }

    fn call<'a>(
        this: &JsCell<'js, Self>,
        params: Params<'a, 'js>,
    ) -> rquickjs::Result<rquickjs::Value<'js>> {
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
    }
}

/// Native curried binary operator `(op)` or partial section `(l op)` / `(op r)`.
#[derive(Trace, JsLifetime)]
struct TidalOpFn<'js> {
    #[qjs(skip_trace)]
    op: String,
    left: Option<rquickjs::Value<'js>>,
    right: Option<rquickjs::Value<'js>>,
}

impl<'js> JsClass<'js> for TidalOpFn<'js> {
    const NAME: &'static str = "TidalOpFn";
    const KIND: rquickjs::class::ClassKind = rquickjs::class::ClassKind::Callable;
    type Mutable = Readable;

    fn prototype(ctx: &Ctx<'js>) -> rquickjs::Result<Option<rquickjs::Object<'js>>> {
        Ok(Some(Function::prototype(ctx.clone())))
    }

    fn constructor(
        _ctx: &Ctx<'js>,
    ) -> rquickjs::Result<Option<rquickjs::function::Constructor<'js>>> {
        Ok(None)
    }

    fn call<'a>(
        this: &JsCell<'js, Self>,
        params: Params<'a, 'js>,
    ) -> rquickjs::Result<rquickjs::Value<'js>> {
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
    }
}

/// Adapts variadic Strudel list combinators (`stack`, `cat`, ...) to Haskell's
/// single list-argument convention (`stack [a, b]`).
#[derive(Trace, JsLifetime)]
struct TidalListAdapter<'js> {
    target: Function<'js>,
}

impl<'js> JsClass<'js> for TidalListAdapter<'js> {
    const NAME: &'static str = "TidalListAdapter";
    const KIND: rquickjs::class::ClassKind = rquickjs::class::ClassKind::Callable;
    type Mutable = Readable;

    fn prototype(ctx: &Ctx<'js>) -> rquickjs::Result<Option<rquickjs::Object<'js>>> {
        Ok(Some(Function::prototype(ctx.clone())))
    }

    fn constructor(
        _ctx: &Ctx<'js>,
    ) -> rquickjs::Result<Option<rquickjs::function::Constructor<'js>>> {
        Ok(None)
    }

    fn call<'a>(
        this: &JsCell<'js, Self>,
        params: Params<'a, 'js>,
    ) -> rquickjs::Result<rquickjs::Value<'js>> {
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
    }
}

/// Tidal lane helper (`d1`..`d9`) tagging a pattern via `.p("dN")`.
#[derive(Trace, JsLifetime)]
struct TidalLane {
    #[qjs(skip_trace)]
    name: &'static str,
}

impl<'js> JsClass<'js> for TidalLane {
    const NAME: &'static str = "TidalLane";
    const KIND: rquickjs::class::ClassKind = rquickjs::class::ClassKind::Callable;
    type Mutable = Readable;

    fn prototype(ctx: &Ctx<'js>) -> rquickjs::Result<Option<rquickjs::Object<'js>>> {
        Ok(Some(Function::prototype(ctx.clone())))
    }

    fn constructor(
        _ctx: &Ctx<'js>,
    ) -> rquickjs::Result<Option<rquickjs::function::Constructor<'js>>> {
        Ok(None)
    }

    fn call<'a>(
        this: &JsCell<'js, Self>,
        params: Params<'a, 'js>,
    ) -> rquickjs::Result<rquickjs::Value<'js>> {
        let ctx = params.ctx();
        let name = this.borrow().name;
        let pat = params
            .arg(0)
            .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
        let obj = pat
            .into_object()
            .ok_or_else(|| throw_type_error(ctx, &format!("tidal: {name} expects a pattern")))?;
        let p_method: Function = obj.get("p")?;
        p_method.call((This(obj), name))
    }
}

fn new_scope<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<rquickjs::Object<'js>> {
    let scope = rquickjs::Object::new(ctx.clone())?;
    scope.set_prototype(None)?;
    Ok(scope)
}

fn clone_scope<'js>(
    ctx: &Ctx<'js>,
    parent: &rquickjs::Object<'js>,
) -> rquickjs::Result<rquickjs::Object<'js>> {
    let child = new_scope(ctx)?;
    for entry in parent.props::<String, rquickjs::Value>() {
        let (key, value) = entry?;
        child.set(key.as_str(), value)?;
    }
    Ok(child)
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
    let Some(func) = callee.into_function() else {
        return Err(throw_type_error(
            ctx,
            "tidal: attempted to call a non-function value",
        ));
    };
    let mut args = Args::new(ctx.clone(), 1);
    args.push_arg(arg)?;
    args.apply(&func)
}

fn base_op_method(core: &str) -> Option<&'static str> {
    match core {
        ">" | "#" => Some("set"),
        "+" => Some("add"),
        "-" => Some("sub"),
        "*" => Some("mul"),
        "/" => Some("div"),
        _ => None,
    }
}

fn strict_eq<'js>(left: &rquickjs::Value<'js>, right: &rquickjs::Value<'js>) -> bool {
    if left.type_of() != right.type_of() {
        return false;
    }
    if left.is_undefined() || left.is_null() {
        return true;
    }
    if let (Some(a), Some(b)) = (left.as_bool(), right.as_bool()) {
        return a == b;
    }
    if let (Some(a), Some(b)) = (left.as_number(), right.as_number()) {
        return a == b;
    }
    if let (Some(a), Some(b)) = (left.as_string(), right.as_string()) {
        return a.to_string().ok() == b.to_string().ok();
    }
    left == right
}

fn is_truthy<'js>(ctx: &Ctx<'js>, value: &rquickjs::Value<'js>) -> rquickjs::Result<bool> {
    Ok(rquickjs::Coerced::<bool>::from_js(ctx, value.clone())?.0)
}

fn eval_op<'js>(
    ctx: &Ctx<'js>,
    sym: &str,
    left: rquickjs::Value<'js>,
    right: rquickjs::Value<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    match sym {
        "$" => return eval_app(ctx, left, right),
        "&" => return eval_app(ctx, right, left),
        "." => {
            return Ok(
                rquickjs::Class::instance(ctx.clone(), TidalCompose { left, right })?.into_value(),
            );
        }
        "~>" => {
            let l = reify_value(ctx, left)?;
            let r = reify_value(ctx, right)?;
            let late: Function = l.get("late")?;
            return late.call((This(l), r));
        }
        "<~" => {
            let l = reify_value(ctx, left)?;
            let r = reify_value(ctx, right)?;
            let early: Function = l.get("early")?;
            return early.call((This(l), r));
        }
        "<$>" => {
            let r = reify_value(ctx, right)?;
            let fmap: Function = r.get("fmap")?;
            let mapped: rquickjs::Object = fmap.call((This(r), left))?;
            let outer_join: Function = mapped.get("outerJoin")?;
            return outer_join.call((This(mapped),));
        }
        "==" => {
            return Ok(rquickjs::Value::new_bool(
                ctx.clone(),
                strict_eq(&left, &right),
            ));
        }
        "/=" => {
            return Ok(rquickjs::Value::new_bool(
                ctx.clone(),
                !strict_eq(&left, &right),
            ));
        }
        "<" | "<=" | ">=" => {
            let a = rquickjs::Coerced::<f64>::from_js(ctx, left)?.0;
            let b = rquickjs::Coerced::<f64>::from_js(ctx, right)?.0;
            let cmp = match sym {
                "<" => a < b,
                "<=" => a <= b,
                ">=" => a >= b,
                _ => unreachable!(),
            };
            return Ok(rquickjs::Value::new_bool(ctx.clone(), cmp));
        }
        "&&" => {
            return Ok(if is_truthy(ctx, &left)? { right } else { left });
        }
        "||" => {
            return Ok(if is_truthy(ctx, &left)? { left } else { right });
        }
        _ => {}
    }

    let bytes = sym.as_bytes();
    let (core, align) = if bytes.len() == 3 && bytes[0] == b'|' && bytes[2] == b'|' {
        (&sym[1..2], Some("mix"))
    } else if bytes.len() == 2 && bytes[0] == b'|' {
        (&sym[1..2], Some("in"))
    } else if bytes.len() == 2 && bytes[1] == b'|' {
        (&sym[0..1], Some("out"))
    } else {
        (sym, None)
    };

    if let Some(method) = base_op_method(core) {
        let lhs = reify_value(ctx, left)?;
        let rhs = reify_value(ctx, right)?;
        let target: rquickjs::Object = lhs.get(method)?;
        return if let Some(align_name) = align {
            let aligned: Function = target.get(align_name)?;
            aligned.call((This(target), rhs))
        } else {
            let func: Function = target.into_value().into_function().ok_or_else(|| {
                throw_type_error(ctx, &format!("tidal: {method} is not callable"))
            })?;
            func.call((This(lhs), rhs))
        };
    }

    Err(rquickjs::Exception::throw_message(
        ctx,
        &format!("tidal: unsupported operator {sym}"),
    ))
}

fn eval_get<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    env: &rquickjs::Object<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    if env.contains_key(name)? {
        return env.get(name);
    }
    if let Some(&lane) = LANE_NAMES.iter().find(|&&lane| lane == name) {
        return Ok(rquickjs::Class::instance(ctx.clone(), TidalLane { name: lane })?.into_value());
    }
    let value: rquickjs::Value = ctx.globals().get(name)?;
    if value.is_undefined() {
        return Err(rquickjs::Exception::throw_reference(
            ctx,
            &format!("tidal: unknown identifier {name}"),
        ));
    }
    if LIST_FNS.contains(&name)
        && let Some(target) = value.as_function().cloned()
    {
        return Ok(
            rquickjs::Class::instance(ctx.clone(), TidalListAdapter { target })?.into_value(),
        );
    }
    Ok(value)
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

fn make_binding_value<'js>(
    ctx: &Ctx<'js>,
    params: &[String],
    body: &TidalExpr,
    env: &rquickjs::Object<'js>,
    base_offset: Option<usize>,
    depth: usize,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    if params.is_empty() {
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
        TidalExpr::MiniString { value, byte_start } => {
            let m: Function = ctx.globals().get("m")?;
            let offset = match base_offset {
                Some(base) => base.saturating_add(*byte_start) as i64,
                None => -1,
            };
            m.call((value.as_str(), offset))
        }
        TidalExpr::Var(name) => eval_get(ctx, name, env),
        TidalExpr::Apply(func, arg) => {
            let f = eval_expr(ctx, func, env, base_offset, next)?;
            let a = eval_expr(ctx, arg, env, base_offset, next)?;
            eval_app(ctx, f, a)
        }
        TidalExpr::Infix { op, left, right } => {
            let l = eval_expr(ctx, left, env, base_offset, next)?;
            let r = eval_expr(ctx, right, env, base_offset, next)?;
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
            let r = eval_expr(ctx, right, env, base_offset, next)?;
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
        TidalExpr::List(items) => {
            let out = rquickjs::Array::new(ctx.clone())?;
            for (idx, item) in items.iter().enumerate() {
                let value = eval_expr(ctx, item, env, base_offset, next)?;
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
            eval_expr(ctx, body, &child_env, base_offset, next)
        }
        TidalExpr::Unit => Ok(rquickjs::Value::new_undefined(ctx.clone())),
    }
}

fn eval_program<'js>(
    ctx: &Ctx<'js>,
    program: &TidalProgram,
    base_offset: Option<usize>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let mut result = ctx.globals().get::<_, rquickjs::Value>("silence")?;
    if program.stmts.is_empty() {
        return Ok(result);
    }
    let env = new_scope(ctx)?;
    for stmt in &program.stmts {
        match stmt {
            TidalStmt::Bind { name, params, body } => {
                let value = make_binding_value(ctx, params, body, &env, base_offset, 0)?;
                env.set(name.as_str(), value.clone())?;
                result = value;
            }
            TidalStmt::Expr(expr) => {
                result = eval_expr(ctx, expr, &env, base_offset, 0)?;
            }
        }
    }
    Ok(result)
}

fn extract_source_and_offset<'js>(
    ctx: &Ctx<'js>,
    args: &[rquickjs::Value<'js>],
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
            if source.len() > MAX_TIDAL_SOURCE_BYTES {
                return Err(rquickjs::Exception::throw_range(
                    ctx,
                    &format!("tidal: source exceeds {MAX_TIDAL_SOURCE_BYTES} bytes"),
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

pub(super) fn install<'js>(ctx: &Ctx<'js>, globals: &rquickjs::Object<'js>) -> Result<(), String> {
    let tidal_fn = Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>,
         args: Rest<rquickjs::Value<'js>>|
         -> rquickjs::Result<rquickjs::Value<'js>> {
            let (source, offset) = extract_source_and_offset(&ctx, &args.0)?;
            let program = parse_tidal(&source)
                .map_err(|msg| rquickjs::Exception::throw_syntax(&ctx, &msg))?;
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
                let lane = rquickjs::Class::instance(ctx.clone(), TidalLane { name })?.into_value();
                globals.set(name, lane)?;
            }
            let promise: rquickjs::Object = globals.get("Promise")?;
            let resolve: Function = promise.get("resolve")?;
            resolve.call((This(promise),))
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
