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

use super::*;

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

const TIDAL_FACTORY_JS: &str = r#"(function (runCompiled, maxBytes) {
  const BASE_OPS = { '>': 'set', '#': 'set', '+': 'add', '-': 'sub', '*': 'mul', '/': 'div' };
  const LIST_FNS = new Set([
    'stack', 'cat', 'slowcat', 'fastcat', 'seq', 'sequence',
    'timecat', 'layer', 'choose', 'chooseCycles', 'randcat'
  ]);
  const LANES = {};
  for (let i = 1; i <= 9; i++) {
    const name = 'd' + i;
    LANES[name] = (pat) => pat.p(name);
  }
  function op(sym, l, r) {
    if (sym === '$') return app(l, r);
    if (sym === '&') return app(r, l);
    if (sym === '.') return (x) => app(l, app(r, x));
    if (sym === '~>') return reify(l).late(reify(r));
    if (sym === '<~') return reify(l).early(reify(r));
    if (sym === '<$>') return reify(r).fmap(l).outerJoin();
    if (sym === '==') return l === r;
    if (sym === '/=') return l !== r;
    if (sym === '<') return l < r;
    if (sym === '<=') return l <= r;
    if (sym === '>=') return l >= r;
    if (sym === '&&') return l && r;
    if (sym === '||') return l || r;

    let core = sym;
    let align = null;
    if (sym.length === 3 && sym[0] === '|' && sym[2] === '|') {
      core = sym[1];
      align = 'mix';
    } else if (sym.length === 2 && sym[0] === '|') {
      core = sym[1];
      align = 'in';
    } else if (sym.length === 2 && sym[1] === '|') {
      core = sym[0];
      align = 'out';
    }
    const method = BASE_OPS[core];
    if (method) {
      const target = reify(l)[method];
      const rhs = reify(r);
      return align ? target[align](rhs) : target.call(reify(l), rhs);
    }
    throw new Error('tidal: unsupported operator ' + sym);
  }
  function app(fn, arg) {
    if (typeof fn !== 'function') {
      throw new TypeError('tidal: attempted to call a non-function value');
    }
    return fn(arg);
  }
  function get(name) {
    if (Object.prototype.hasOwnProperty.call(LANES, name)) {
      return LANES[name];
    }
    const value = globalThis[name];
    if (typeof value === 'undefined') {
      throw new ReferenceError('tidal: unknown identifier ' + name);
    }
    if (typeof value === 'function' && LIST_FNS.has(name)) {
      return (arg) => Array.isArray(arg) ? value(...arg) : value(arg);
    }
    return value;
  }
  function neg(x) {
    if (typeof x === 'number') return -x;
    return reify(0).sub(reify(x));
  }
  function range(a, b) {
    if (typeof a !== 'number' || typeof b !== 'number' || !Number.isFinite(a) || !Number.isFinite(b)) {
      throw new TypeError('tidal: list range endpoints must be finite numbers');
    }
    const step = a <= b ? 1 : -1;
    const count = Math.floor(Math.abs(b - a)) + 1;
    if (count > 1024) {
      throw new RangeError('tidal: list range exceeds 1024 items');
    }
    const out = [];
    for (let i = 0; i < count; i++) out.push(a + i * step);
    return out;
  }
  function mini(str, col) {
    return typeof col === 'number' ? m(str, col) : m(str);
  }
  const helper = { op, app, get, neg, range, m: mini };

  function tidal(code) {
    let source = '';
    let offset;
    if (arguments.length > 0) {
      if (Array.isArray(code) && Object.prototype.hasOwnProperty.call(code, 'raw')) {
        for (let i = 0; i < code.length; i++) {
          if (code[i] != null) source += String(code[i]);
          if (i + 1 < arguments.length) source += String(arguments[i + 1]);
          if (source.length > maxBytes) {
            throw new RangeError('tidal: source exceeds ' + maxBytes + ' bytes');
          }
        }
      } else {
        source = String(code);
        const maybeOffset = arguments[1];
        if (typeof maybeOffset === 'number' && Number.isFinite(maybeOffset) && maybeOffset >= 0) {
          offset = Math.floor(maybeOffset);
        }
      }
    }
    return runCompiled(source, offset, helper);
  }

  function initTidal() {
    for (let i = 1; i <= 9; i++) {
      const name = 'd' + i;
      globalThis[name] = LANES[name];
    }
    return Promise.resolve();
  }

  return { tidal, initTidal };
})"#;

pub(super) fn install<'js>(ctx: &Ctx<'js>, globals: &rquickjs::Object<'js>) -> Result<(), String> {
    let run_compiled = Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>,
         source: String,
         offset: rquickjs::Value<'js>,
         helper: rquickjs::Value<'js>|
         -> rquickjs::Result<rquickjs::Value<'js>> {
            let base_offset = offset
                .as_number()
                .filter(|n| n.is_finite() && *n >= 0.0)
                .map(|n| n as usize);
            let compiled = rustel_transpiler::compile_tidal(&source, base_offset)
                .map_err(|msg| rquickjs::Exception::throw_syntax(&ctx, &msg))?;
            let runner: Function = ctx.eval(compiled)?;
            runner.call((helper,))
        },
    )
    .map_err(|error| error.to_string())?;

    let factory: Function = ctx
        .eval(TIDAL_FACTORY_JS)
        .map_err(|error| describe_js_error(ctx, error))?;
    let exports: rquickjs::Object = factory
        .call((run_compiled, rustel_transpiler::MAX_TIDAL_SOURCE_BYTES))
        .map_err(|error| describe_js_error(ctx, error))?;

    let tidal_fn: Function = exports.get("tidal").map_err(|error| error.to_string())?;
    let init_tidal: Function = exports
        .get("initTidal")
        .map_err(|error| error.to_string())?;
    globals
        .set("tidal", tidal_fn)
        .map_err(|error| error.to_string())?;
    globals
        .set("initTidal", init_tidal)
        .map_err(|error| error.to_string())?;
    Ok(())
}
