use super::*;

#[test]
fn raw_composers_preserve_js_semantics_laziness_and_steps() {
    let runtime = JsRuntime::new().unwrap();
    runtime.install_semantic_bindings().unwrap();
    runtime
        .evaluate_prelude(
            r#"(() => {
                 let phase = 'setup';
                 try {
                   const check = (condition, message) => {
                     if (!condition) throw new Error(message);
                   };
                   const state = (begin, end) => ({
                     span: { begin, end }, controls: {},
                   });
                   const timing = hap => [
                     hap.whole.begin.show(), hap.whole.end.show(),
                     hap.part.begin.show(), hap.part.end.show(),
                   ].join(':');
                   const single = (left, method, right) => {
                     const haps = pure(left)[method](right).query(state(0, 1));
                     check(haps.length === 1, `${method}: expected 1 hap`);
                     return haps[0].value;
                   };

                   // 1. Shared fmap-composer contract across all seven raw operators:
                   //    laziness, repeated query stability, timing, steps, parser bypass,
                   //    and non-evaluation of Pattern arguments.
                   for (const method of [
                     '_set', '_keep', '_keepif', '_eqt', '_net', '_and', '_or',
                   ]) {
                     phase = `shared:${method}`;
                     const originalFmap = Pattern.prototype.fmap;
                     let calls = 0;
                     Pattern.prototype.fmap = function (mapper) {
                       return Reflect.apply(originalFmap, this, [
                         new Proxy(mapper, {
                           apply(target, thisArg, args) {
                             calls++;
                             return Reflect.apply(target, thisArg, args);
                           },
                         }),
                       ]);
                     };
                     const source = fastcat(pure(false), pure(true), pure(NaN)).setSteps(7);
                     const sourceSteps = source._steps;
                     const result = source[method](true);
                     Pattern.prototype.fmap = originalFmap;
                     check(calls === 0, `${method}: eager mapper call`);
                     check(result !== source && result.query !== source.query,
                       `${method}: identity unchanged`);
                     check(result._steps !== sourceSteps
                       && result._steps.show() === sourceSteps.show(),
                       `${method}: steps not freshly preserved`);
                     const sourceHaps = source.query(state(0, 1));
                     const first = result.query(state(0, 1));
                     const second = result.query(state(0, 1));
                     check(first.length === 3 && second.length === 3 && calls === 6,
                       `${method}: lazy repeated query count`);
                     check(first.map(timing).join('|') === sourceHaps.map(timing).join('|')
                       && second.map(timing).join('|') === sourceHaps.map(timing).join('|'),
                       `${method}: timing changed`);

                     for (const stepSource of [
                       pure('a'),
                       pure('b').setSteps(undefined),
                       pure('c').setSteps(0),
                       pure('d').setSteps(7),
                     ]) {
                       const out = stepSource[method]('rhs');
                       if (stepSource._steps === undefined) {
                         check(out._steps === undefined, `${method}: gained steps`);
                       } else {
                         check(out._steps !== stepSource._steps
                           && out._steps.show() === stepSource._steps.show(),
                           `${method}: step matrix mismatch`);
                       }
                     }

                     let parserCalls = 0;
                     setStringParser(v => { parserCalls++; throw new Error(`parser:${v}`); });
                     const lit = pure('source')[method]('rhs');
                     check(parserCalls === 0, `${method}: parser called at build`);
                     check(lit.query(state(0, 1)).length === 1 && parserCalls === 0,
                       `${method}: parser called at query`);
                     setStringParser(undefined);

                     let rhsQueries = 0;
                     const rhsPat = new Pattern(() => {
                       rhsQueries++;
                       throw new Error(`${method} queried Pattern rhs`);
                     });
                     pure(false)[method](rhsPat).query(state(0, 1));
                     check(rhsQueries === 0, `${method}: queried Pattern rhs`);
                   }

                   // 2. Hostile coercion hooks & revoked Proxies must never be triggered
                   //    by identity/truthiness operators.
                   phase = 'no-coercion-or-traps';
                   let hookReads = 0;
                   let proxyTraps = 0;
                   const hostile = {};
                   for (const key of [Symbol.toPrimitive, 'valueOf', 'toString']) {
                     Object.defineProperty(hostile, key, {
                       configurable: true,
                       get() { hookReads++; throw new Error('coercion hook read'); },
                     });
                   }
                   const revocable = Proxy.revocable({}, {
                     get() { proxyTraps++; throw new Error('proxy get'); },
                     ownKeys() { proxyTraps++; throw new Error('proxy ownKeys'); },
                   });
                   const revoked = revocable.proxy;
                   revocable.revoke();
                   const selected = { marker: 'selected' };
                   const direct = (method, left, right) => Reflect.apply(
                     Pattern.prototype[method],
                     { fmap(mapper) { return mapper(left); } },
                     [right],
                   );
                   check(single(hostile, '_eqt', hostile) === true, '_eqt hostile same');
                   check(single(hostile, '_eqt', {}) === false, '_eqt hostile diff');
                   check(single(revoked, '_eqt', revoked) === true, '_eqt revoked');
                   check(single(hostile, '_net', hostile) === false, '_net hostile same');
                   check(single(revoked, '_net', revoked) === false, '_net revoked');
                   check(Object.is(single(hostile, '_and', selected), selected), '_and hostile');
                   check(Object.is(single(false, '_and', hostile), false), '_and false hostile');
                   check(Object.is(single(revoked, '_and', selected), selected), '_and revoked');
                   check(direct('_or', hostile, selected) === hostile, '_or hostile');
                   check(direct('_or', revoked, selected) === revoked, '_or revoked');
                   check(direct('_or', false, revoked) === revoked, '_or false revoked');
                   check(hookReads === 0 && proxyTraps === 0, 'coerced or trapped');

                   // 3. _set and _keep exact value identity (including live Proxy mutation).
                   phase = 'set-and-keep-matrix';
                   const liveProxy = new Proxy({ marker: 'before' }, {});
                   const setRes = pure(0)._set(liveProxy);
                   const keepRes = pure(liveProxy)._keep('ignored');
                   liveProxy.marker = 'after';
                   check(setRes.query(state(0, 1))[0].value === liveProxy
                     && setRes.query(state(0, 1))[0].value.marker === 'after', '_set live proxy');
                   check(keepRes.query(state(0, 1))[0].value === liveProxy
                     && keepRes.query(state(0, 1))[0].value.marker === 'after', '_keep live proxy');
                   const exactFn = function exactFn() {};
                   const exactObj = { marker: 'obj' };
                   const exactArr = [exactObj, liveProxy];
                   for (const val of [undefined, null, -0, 'str', exactFn, exactObj, liveProxy, exactArr]) {
                     check(Object.is(single('src', '_set', val), val), '_set exact matrix');
                     check(Object.is(single(val, '_keep', 'rhs'), val), '_keep exact matrix');
                     check(Object.is(single(val, '_keepif', true), val), '_keepif true matrix');
                   }

                   // 4. _keepif keeps undefined haps with timing; public keepif filters them out.
                   phase = 'keepif-false';
                   const keepifSrc = pure(exactObj).fast(2);
                   const rawFalse = keepifSrc._keepif(false).query(state(0, 1));
                   check(rawFalse.length === 2 && rawFalse.every(h => h.value === undefined),
                     '_keepif false dropped haps');
                   check(keepifSrc.keepif(false).query(state(0, 1)).length === 0,
                     'public keepif false kept undefined haps');

                   // 5. _eqt and _net strict equality matrix.
                   phase = 'strict-equality-matrix';
                   const eqObj = {};
                   const eqArr = [];
                   const eqCases = [
                     [undefined, undefined, true],
                     [null, null, true],
                     [null, undefined, false],
                     [false, false, true],
                     [true, 1, false],
                     [7, 7, true],
                     [7, '7', false],
                     [-0, 0, true],
                     [NaN, NaN, false],
                     ['same', 'same', true],
                     ['same', 'diff', false],
                     [eqObj, eqObj, true],
                     [eqObj, {}, false],
                     [eqArr, eqArr, true],
                     [eqArr, [], false],
                     [exactFn, exactFn, true],
                     [exactFn, function other() {}, false],
                     [rev, rev, true],
                   ];
                   for (const [l, r, eq] of eqCases) {
                     check(single(l, '_eqt', r) === eq, `_eqt(${String(l)}, ${String(r)})`);
                     check(single(l, '_net', r) === !eq, `_net(${String(l)}, ${String(r)})`);
                   }

                   // 6. _and and _or ECMAScript truthiness & operand selection matrix.
                   phase = 'logical-matrix';
                   const falsyValues = [undefined, null, false, 0, -0, NaN, ''];
                   for (const f of falsyValues) {
                     check(Object.is(single(f, '_and', selected), f), `_and falsy ${String(f)}`);
                     check(Object.is(single(f, '_or', selected), selected), `_or falsy ${String(f)}`);
                   }
                   const truthyValues = [true, 1, -1, 'left', exactObj, exactArr, exactFn];
                   for (const t of truthyValues) {
                     check(Object.is(single(t, '_and', selected), selected), `_and truthy ${String(t)}`);
                     check(Object.is(single(t, '_or', selected), t), `_or truthy ${String(t)}`);
                   }
                   check(Object.is(single(false, '_and', 0), false), '_and false 0');
                   check(Object.is(single(true, '_and', false), false), '_and true false');
                   check(Object.is(single(false, '_or', 0), 0), '_or false 0');
                   check(Object.is(single(2, '_or', 4), 2), '_or 2 4');

                   // 7. Source query throw cuts off mapping cleanly.
                   phase = 'source-throw-cutoff';
                   let srcCalls = 0;
                   let mapCalls = 0;
                   const throwingSource = new Pattern(() => {
                     srcCalls++;
                     throw { marker: 'source-query-throw' };
                   });
                   const origFmap = Pattern.prototype.fmap;
                   Pattern.prototype.fmap = function (mapper) {
                     return Reflect.apply(origFmap, this, [
                       new Proxy(mapper, {
                         apply(target, thisArg, args) {
                           mapCalls++;
                           return Reflect.apply(target, thisArg, args);
                         },
                       }),
                     ]);
                   };
                   const stopped = throwingSource._and('unreachable');
                   Pattern.prototype.fmap = origFmap;
                   const stoppedHaps = stopped.query(state(0, 1));
                   check(stoppedHaps.length === 0 && srcCalls === 1 && mapCalls === 0,
                     'source throw did not stop mapping');

                   globalThis.rawComposersOkay = 1;
                 } catch (error) {
                   globalThis.rawComposersError =
                     `${phase}:${error.name}:${error.message}:${error.stack}`;
                 } finally {
                   setStringParser(undefined);
                 }
               })()"#,
            &TranspileOptions::default(),
            Duration::from_secs(5),
        )
        .unwrap();
    assert_eq!(runtime.get_string("rawComposersError"), None);
    assert_eq!(runtime.get_number("rawComposersOkay"), Some(1.0));
    assert!(
        rustel_core::take_query_error()
            .is_some_and(|error| error.contains("a thrown object value")),
        "source query throw did not retain its query error"
    );
    assert_clean(&runtime, "raw composers semantic contract");
}

#[test]
fn raw_composers_retain_operands_prune_transients_and_respect_stepwise_budget() {
    for (method, source_expr, expected_marker) in [
        ("_set", "pure(srcVal).fast(4).setSteps(5)", "marker:kept"),
        ("_keep", "pure(srcVal).fast(4).setSteps(5)", "marker:src"),
        ("_keepif", "pure(srcVal).fast(4).setSteps(5)", "marker:src"),
        ("_and", "pure(srcVal).fast(4).setSteps(5)", "marker:kept"),
        ("_or", "pure(false).fast(4).setSteps(5)", "marker:kept"),
    ] {
        let owned = semantic_runtime(&format!(
            r#"(() => {{
                 let kept = {{ marker: 'kept' }};
                 let srcVal = {{ marker: 'src' }};
                 let source = {source_expr};
                 let extra = {{ marker: 'extra' }};
                 globalThis.keptRef = new WeakRef(kept);
                 globalThis.droppedRefs = [new WeakRef(source), new WeakRef(extra)];
                 const result = Reflect.apply(Pattern.prototype.{method}, source, [kept, extra]);
                 kept = srcVal = source = extra = null;
                 return result;
               }})()"#
        ));
        assert!(owned.active_needs_host(), "{method}: lost query owner");
        assert_eq!(
            owned.active_pattern().expect("active pattern").steps(),
            Some(Fraction::int(5)),
            "{method}: steps mismatch"
        );
        for _ in 0..3 {
            owned.run_gc();
        }
        owned
            .eval(
                r#"globalThis.keptAlive = Number(keptRef.deref()?.marker === 'kept');
                   globalThis.pruned = Number(droppedRefs.every(r => r.deref() === undefined));"#,
            )
            .unwrap();
        assert_eq!(
            owned.get_number("keptAlive"),
            Some(1.0),
            "{method}: operand GC'd"
        );
        assert_eq!(
            owned.get_number("pruned"),
            Some(1.0),
            "{method}: transient retained"
        );
        let values = query_active(&owned, Fraction::ZERO, Fraction::ONE).unwrap();
        assert_eq!(values.len(), 4, "{method}: hap count");
        assert_clean(&owned, method);
        owned.clear_active();
        drop(owned);
        assert!(
            values
                .iter()
                .all(|hap| hap.value.show().contains(expected_marker)),
            "{method}: expected {expected_marker}"
        );
    }

    // Custom host-free fmap terminals prune transient receivers and arguments.
    for method in ["_set", "_keep", "_keepif", "_eqt", "_net", "_and", "_or"] {
        let terminal = semantic_runtime(&format!(
            r#"(() => {{
                 let target = {{}};
                 let arg = {{ marker: 'unused' }};
                 let helper = function () {{ return pure('terminal-ok'); }};
                 target.fmap = helper;
                 globalThis.dropped = [new WeakRef(target), new WeakRef(arg), new WeakRef(helper)];
                 const result = Reflect.apply(Pattern.prototype.{method}, target, [arg]);
                 target = arg = helper = null;
                 return result;
               }})()"#
        ));
        assert!(
            !terminal.active_needs_host(),
            "{method}: host-free terminal retained host"
        );
        for _ in 0..3 {
            terminal.run_gc();
        }
        terminal
            .eval("globalThis.pruned = Number(dropped.every(r => r.deref() === undefined));")
            .unwrap();
        assert_eq!(
            terminal.get_number("pruned"),
            Some(1.0),
            "{method}: terminal transient retained"
        );
        assert_eq!(
            query_active(&terminal, Fraction::ZERO, Fraction::ONE).unwrap()[0]
                .value
                .show(),
            "terminal-ok"
        );
        assert_clean(&terminal, method);
        terminal.clear_active();
    }

    // Stepwise materialization neutrality, exact limit, and +1 atomic refusal.
    let limit = rustel_core::MAX_STEPWISE_ENTRIES;
    for method in ["_set", "_keep", "_keepif", "_eqt", "_net", "_and", "_or"] {
        rustel_core::reset_stepwise_entries_materialised();
        let direct = semantic_runtime(&format!("pure(0).fast(4).setSteps(5).{method}(1)"));
        assert_eq!(
            rustel_core::stepwise_entries_materialised(),
            0,
            "{method}: construction charged stepwise"
        );
        query_active(&direct, Fraction::ZERO, Fraction::ONE).unwrap();
        assert_eq!(
            rustel_core::stepwise_entries_materialised(),
            0,
            "{method}: query charged stepwise"
        );
        assert_clean(&direct, method);
        direct.clear_active();

        let exact = semantic_runtime(&format!(
            r#"fastcat(pure(0), pure(1)).polyBind(v => v === 0 ? pure(0).{method}(1) : gap({limit}).shrink(0))"#
        ));
        rustel_core::reset_stepwise_entries_materialised();
        query_active(&exact, Fraction::ZERO, Fraction::ONE).unwrap();
        assert_eq!(
            rustel_core::stepwise_entries_materialised(),
            limit,
            "{method}: nested exact stepwise"
        );
        assert_clean(&exact, method);
        exact.clear_active();

        let over = semantic_runtime(&format!(
            r#"fastcat(pure(0), pure(1)).polyBind(v => v === 0 ? pure(0).{method}(1) : gap({}).shrink(0))"#,
            limit + 1
        ));
        rustel_core::reset_stepwise_entries_materialised();
        assert!(matches!(
            query_active(&over, Fraction::ZERO, Fraction::ONE),
            Err(QueryError::Limit(QueryLimit::StepwiseExpansion {
                operation: "shrink/grow",
                minimum_entries,
                limit: actual,
            })) if minimum_entries == limit + 1 && actual == limit
        ));
        assert_eq!(
            rustel_core::stepwise_entries_materialised(),
            0,
            "{method}: +1 refusal partially materialised"
        );
        assert_clean(&over, method);
        over.clear_active();
    }
}
