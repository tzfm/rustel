//! Behavioral coverage for the strudel.cc compatibility features closed in the
//! easy-gaps pass: `hsl`/`hsla`, pure Pattern helpers, `.speak()`/`speak()`,
//! `aliasBank()`, `theme()`, `.fscope()`/`fscope`, and `getDuration()`/`getDur()`.

use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use rustel_core::Value;
use rustel_fraction::Fraction;
use rustel_jsruntime::{JsRuntime, QueryError, ScoreEffects, Slot};
use rustel_transpiler::{TranspileOptions, VISUAL_WIDGET_METHODS};

static NOT_CANCELLED: AtomicBool = AtomicBool::new(false);

fn runtime() -> JsRuntime {
    let runtime = JsRuntime::new().expect("runtime");
    runtime
        .install_semantic_bindings()
        .expect("semantic bindings");
    runtime
}

fn studio_transpile_options() -> TranspileOptions {
    TranspileOptions {
        widget_methods: VISUAL_WIDGET_METHODS
            .iter()
            .map(|method| (*method).to_owned())
            .collect(),
        ..TranspileOptions::default()
    }
}

fn eval_with_effects(runtime: &JsRuntime, source: &str) -> Result<ScoreEffects, QueryError> {
    runtime
        .evaluate_score_with_effects_cancellable(
            source,
            &studio_transpile_options(),
            Duration::from_secs(2),
            &NOT_CANCELLED,
        )
        .map(|(_, effects)| effects)
}

fn eval_haps(runtime: &JsRuntime, source: &str) -> Vec<rustel_core::Hap> {
    eval_with_effects(runtime, source)
        .unwrap_or_else(|error| panic!("score failed ({source}): {error}"));
    runtime
        .query(Slot::Active, 0, Fraction::ZERO, Fraction::ONE)
        .unwrap_or_else(|error| panic!("query failed ({source}): {error}"))
}

fn eval_show(runtime: &JsRuntime, source: &str) -> Vec<String> {
    eval_haps(runtime, source)
        .into_iter()
        .map(|hap| hap.show())
        .collect()
}

#[test]
fn hsl_and_hsla_set_css_color_controls_and_support_patterns_and_currying() {
    let runtime = runtime();

    let haps = eval_haps(&runtime, r#"note("c3 e3").hsl("0 0.5", 1, 0.5)"#);
    assert_eq!(haps.len(), 2);
    assert_eq!(
        haps[0].value.as_object().and_then(|o| o.get("color")),
        Some(&Value::Str("hsl(0turn,100%,50%)".into()))
    );
    assert_eq!(
        haps[1].value.as_object().and_then(|o| o.get("color")),
        Some(&Value::Str("hsl(0.5turn,100%,50%)".into()))
    );

    let hsla_haps = eval_haps(&runtime, r#"note("c3").hsla(0.25, 0.8, 0.6, 0.5)"#);
    assert_eq!(hsla_haps.len(), 1);
    assert_eq!(
        hsla_haps[0].value.as_object().and_then(|o| o.get("color")),
        Some(&Value::Str("hsla(0.25turn,80%,60%,0.5)".into()))
    );

    assert_eq!(
        eval_show(&runtime, r#"hsl(0.5, 1, 0.5, note("c3"))"#),
        eval_show(&runtime, r#"note("c3").hsl(0.5, 1, 0.5)"#)
    );
    assert_eq!(
        eval_show(&runtime, r#"note("c3").every(1, hsl(0.5, 1, 0.5))"#),
        eval_show(&runtime, r#"note("c3").hsl(0.5, 1, 0.5)"#)
    );
    assert_eq!(
        eval_show(&runtime, r#"note("c3")._hsla(0.25, 0.5, 0.5, 0.75)"#),
        eval_show(&runtime, r#"note("c3").hsla(0.25, 0.5, 0.5, 0.75)"#)
    );
}

#[test]
fn chunk_back_into_compress_focus_zoom_and_geometry_helpers_match_strudel() {
    let runtime = runtime();

    // chunkBackInto moves backwards through chunks across cycles (matching
    // Strudel's own unit test vector).
    assert_eq!(
        eval_show(
            &runtime,
            r#"fastcat('a', 'b', 'c').chunkBackInto(3, fast(2)).fast(3)"#
        ),
        eval_show(
            &runtime,
            r#"fastcat(fastcat('a', 'b', fastcat('c', 'c')), fastcat('a', fastcat('b', 'b'), 'c'), fastcat(fastcat('a', 'a'), 'b', 'c'))"#
        )
    );
    assert_eq!(
        eval_show(&runtime, r#"s("bd sd").chunkbackinto(2, fast(2))"#),
        eval_show(&runtime, r#"s("bd sd").chunkBackInto(2, fast(2))"#)
    );

    // TimeSpan forms match their numeric equivalents.
    assert_eq!(
        eval_show(
            &runtime,
            r#"s("bd sd").compressSpan(new TimeSpan(0.25, 0.75))"#
        ),
        eval_show(&runtime, r#"s("bd sd").compress(0.25, 0.75)"#)
    );
    assert_eq!(
        eval_show(
            &runtime,
            r#"s("bd sd").focusSpan(new TimeSpan(0.25, 0.75))"#
        ),
        eval_show(&runtime, r#"s("bd sd").focus(0.25, 0.75)"#)
    );
    assert_eq!(
        eval_show(&runtime, r#"s("bd sd").zoomArc(new TimeSpan(0.25, 0.75))"#),
        eval_show(&runtime, r#"s("bd sd").zoom(0.25, 0.75)"#)
    );

    // Geometry control helpers: rescale, moveXY, zoomIn.
    let rescaled = eval_haps(
        &runtime,
        "pure({ x: 0.4, y: 0.6, w: 0.8, h: 0.2 }).rescale(0.5)",
    );
    let obj = rescaled[0].value.as_object().expect("rescaled object");
    assert_eq!(obj.get("x"), Some(&Value::F64(0.2)));
    assert_eq!(obj.get("y"), Some(&Value::F64(0.3)));
    assert_eq!(obj.get("w"), Some(&Value::F64(0.4)));
    assert_eq!(obj.get("h"), Some(&Value::F64(0.1)));

    let set = eval_haps(&runtime, "s('bd').x(0.5).w(0.8).rescale(2)");
    let obj = set[0].value.as_object().expect("controls");
    assert_eq!(obj.get("x"), Some(&Value::F64(1.0)));
    assert_eq!(obj.get("w"), Some(&Value::F64(1.6)));

    let moved = eval_haps(&runtime, "pure({ x: 0.2, y: 0.5 }).moveXY(0.25, -0.1)");
    let obj = moved[0].value.as_object().expect("moved object");
    assert!((obj.get("x").and_then(Value::as_f64).unwrap() - 0.45).abs() < 1e-9);
    assert!((obj.get("y").and_then(Value::as_f64).unwrap() - 0.4).abs() < 1e-9);

    let zoomed = eval_haps(&runtime, "pure({ x: 0, y: 0, w: 1, h: 1 }).zoomIn(0.5)");
    let obj = zoomed[0].value.as_object().expect("zoomed object");
    assert_eq!(obj.get("x"), Some(&Value::F64(0.25)));
    assert_eq!(obj.get("y"), Some(&Value::F64(0.25)));
    assert_eq!(obj.get("w"), Some(&Value::F64(0.5)));
    assert_eq!(obj.get("h"), Some(&Value::F64(0.5)));
}

#[test]
fn pure_pattern_inspection_context_and_applicative_helpers_work() {
    let runtime = runtime();

    // discreteOnly drops continuous signals, keeps discrete events.
    assert!(eval_haps(&runtime, "sine.discreteOnly()").is_empty());
    assert_eq!(eval_haps(&runtime, r#"s("bd sd").discreteOnly()"#).len(), 2);

    // onsetsOnly drops mid-event fragments.
    eval_with_effects(&runtime, r#"s("bd").onsetsOnly()"#).expect("onsetsOnly");
    assert!(
        runtime
            .query(Slot::Active, 0, Fraction::new(1, 4), Fraction::new(3, 4))
            .expect("mid-event query")
            .is_empty()
    );
    assert_eq!(
        runtime
            .query(Slot::Active, 0, Fraction::ZERO, Fraction::new(1, 2))
            .expect("onset query")
            .len(),
        1
    );

    // stripContext removes source locations, withLoc adds one.
    let located = eval_haps(&runtime, r#"s("bd").stripContext().withLoc(12, 34)"#);
    assert_eq!(
        located[0].context.iter().collect::<Vec<_>>(),
        vec![(12, 34)]
    );
    let stripped = eval_haps(&runtime, r#"s("bd").stripContext()"#);
    assert!(stripped[0].context.is_empty());

    // asNumber parses string values into numbers.
    let nums = eval_haps(&runtime, r#""1 2.5".asNumber()"#);
    assert_eq!(nums[0].value, Value::F64(1.0));
    assert_eq!(nums[1].value, Value::F64(2.5));

    // appRight keeps the right pattern's structure/wholes.
    let app_right = eval_haps(&runtime, "pure(x => x * 10).appRight(seq(1, 2, 3))");
    assert_eq!(app_right.len(), 3);
    assert_eq!(app_right[0].value, Value::F64(10.0));
    assert_eq!(app_right[1].value, Value::F64(20.0));
    assert_eq!(app_right[2].value, Value::F64(30.0));

    // JS-bridged helpers: firstCycle, firstCycleValues, showFirstCycle,
    // defragmentHaps, withQueryTime, withQuerySpanMaybe, withHapSpan,
    // withHapTime, withContext, withState, appWhole, bindWhole.
    eval_with_effects(
        &runtime,
        r#"
          const fc = seq('a', 'b').firstCycle();
          const vals = seq(1, 2, 3).firstCycleValues;
          const shown = seq('x', 'y').showFirstCycle;
          const frag = new Pattern((state) => [
            new Hap(new TimeSpan(Fraction(0), Fraction(1)), new TimeSpan(Fraction(0), Fraction('1/2')), 'k', {}),
            new Hap(new TimeSpan(Fraction(0), Fraction(1)), new TimeSpan(Fraction('1/2'), Fraction(1)), 'k', {}),
          ]).defragmentHaps().firstCycle();
          const qt = seq(1, 2).withQueryTime((t) => t.mul(2)).firstCycleValues;
          const qsm = seq(1, 2).withQuerySpanMaybe(() => null).firstCycleValues;
          const ht = pure('z').withHapTime((t) => t.div(2)).firstCycle();
          const hs = pure('z').withHapSpan((sp) => new TimeSpan(sp.begin, Fraction('1/4'))).firstCycle();
          const wc = pure('z').withContext((c) => ({ ...c, extra: 7 })).firstCycle(true);
          const ws = seq(1, 2).withState((st) => st.setSpan(new TimeSpan(Fraction(0), Fraction('1/2')))).firstCycleValues;
          const aw = pure((x) => x + 100).appWhole((a, b) => b, seq(1, 2)).firstCycleValues;
          const bw = seq(1, 2).bindWhole((a, b) => a, (v) => pure(v * 3)).firstCycleValues;

          const checks = {
            fc: fc.length === 2,
            vals: JSON.stringify(vals) === '[1,2,3]',
            shown: shown.length === 2 && shown[0] === 'x: 0 - 1/2' && shown[1] === 'y: 1/2 - 1',
            frag: frag.length === 1 && frag[0].part.begin.equals(0) && frag[0].part.end.equals(1),
            qt: JSON.stringify(qt) === '[1,2,1,2]',
            qsm: qsm.length === 0,
            ht: ht.length === 1 && ht[0].part.end.equals(Fraction('1/2')),
            hs: hs.length === 1 && hs[0].part.end.equals(Fraction('1/4')),
            wc: wc.length === 1 && wc[0].context.extra === 7,
            ws: JSON.stringify(ws) === '[1]',
            aw: JSON.stringify(aw) === '[101,102]',
            bw: JSON.stringify(bw) === '[3,6]',
          };
          const failed = Object.entries(checks).filter(([, ok]) => !ok).map(([k]) => k);
          if (failed.length > 0) {
            throw new Error(
              'failed helper checks: ' + failed.join(', ')
              + ' | ht=' + JSON.stringify(ht.map(h => h.show()))
              + ' | ws=' + JSON.stringify(ws)
              + ' | hs=' + JSON.stringify(hs.map(h => h.show()))
            );
          }
          globalThis.__helpersOk = 1;
          silence
        "#,
    )
    .expect("JS pattern helpers");
    assert_eq!(runtime.get_number("__helpersOk"), Some(1.0));
}

#[test]
fn speak_maps_onto_native_talkit_with_language_and_voice_selection() {
    let runtime = runtime();
    let _ = runtime.take_logs();

    let haps = eval_haps(&runtime, r#""hello world".speak("es", 1)"#);
    assert_eq!(haps.len(), 2);
    let personalities = rustel_core::reference::reference_choices("talkit", "config.personality")
        .expect("talkit personalities")
        .choices;
    assert!(personalities.len() >= 2);
    for (hap, word) in haps.iter().zip(["hello", "world"]) {
        let obj = hap.value.as_object().expect("speech control object");
        let speech = obj
            .get("talkit")
            .and_then(Value::as_object)
            .expect("talkit sub-object");
        assert_eq!(speech.get("text"), Some(&Value::Str(word.into())));
        assert_eq!(speech.get("language"), Some(&Value::Str("es".into())));
        assert_eq!(
            speech.get("personality"),
            Some(&Value::Str(personalities[1].value.into()))
        );
    }

    // Global & curried forms match method form, and no stand-in warning is logged.
    assert_eq!(
        eval_show(&runtime, r#"speak("en", 0, "hello")"#),
        eval_show(&runtime, r#""hello".speak("en", 0)"#)
    );
    assert_eq!(
        eval_show(&runtime, r#""hello".every(1, speak("en", 0))"#),
        eval_show(&runtime, r#""hello".speak("en", 0)"#)
    );
    assert_eq!(
        eval_show(&runtime, r#""hello"._speak("en", 0)"#),
        eval_show(&runtime, r#""hello".speak("en", 0)"#)
    );
    let logs = runtime.take_logs();
    assert!(
        logs.iter()
            .all(|line| !line.contains("speak is not supported")),
        "speak should not emit a stand-in warning: {logs:?}"
    );
}

#[test]
fn alias_bank_stages_transactional_effects_and_enforces_query_policy() {
    let runtime = runtime();

    let effects = eval_with_effects(
        &runtime,
        r#"
          aliasBank('RolandTR909', 'my909');
          aliasBank("RolandTR808", "my808");
          aliasBank({ LinnDrum: ['linn', 'ld'] });
          aliasBank('https://samples.example/aliases.json');
          s("bd")
        "#,
    )
    .expect("aliasBank effects");

    assert_eq!(
        effects.bank_aliases,
        vec![
            r#"{"RolandTR909":"my909"}"#.to_string(),
            r#"{"RolandTR808":"my808"}"#.to_string(),
            r#"{"LinnDrum":["linn","ld"]}"#.to_string(),
            r#""https://samples.example/aliases.json""#.to_string(),
        ]
    );

    // Rejected scores must roll back staged aliasBank calls.
    let err = eval_with_effects(
        &runtime,
        r#"aliasBank('RolandTR909', 'leaked'); throw new Error('abort')"#,
    )
    .expect_err("throwing score should fail");
    assert!(err.to_string().contains("abort"));
    assert!(
        eval_with_effects(&runtime, r#"s("bd")"#)
            .expect("clean next score")
            .bank_aliases
            .is_empty()
    );

    // Calling aliasBank inside a query-time callback must be refused by policy.
    eval_with_effects(
        &runtime,
        r#"pure('x').fmap(() => { aliasBank('a', 'b'); return 'x'; })"#,
    )
    .expect("construct pattern");
    let query_err = runtime
        .query(Slot::Active, 0, Fraction::ZERO, Fraction::ONE)
        .expect_err("query-time aliasBank must fail");
    assert!(
        matches!(query_err, QueryError::Policy(ref msg) if msg.contains("aliasBank")),
        "expected policy error, got {query_err:?}"
    );
}

#[test]
fn theme_stages_top_level_and_attaches_context_without_altering_hap_values() {
    let runtime = runtime();

    let static_effects = eval_with_effects(&runtime, r#"theme("paper"); s("bd")"#).expect("theme");
    assert_eq!(static_effects.theme.as_deref(), Some("paper"));

    // Patterned .theme(...) attaches ui_theme on hap context without changing hap.value.
    let plain = eval_haps(&runtime, r#"s("bd sd")"#);
    let themed = eval_haps(&runtime, r#"s("bd sd").theme("<night paper>")"#);
    assert_eq!(themed.len(), plain.len());
    for (p, t) in plain.iter().zip(&themed) {
        assert_eq!(t.value, p.value, ".theme() must not mutate hap.value");
        assert_eq!(t.ui_theme(), Some("night"));
    }
    let cycle1 = runtime
        .query(Slot::Active, 0, Fraction::ONE, Fraction::int(2))
        .expect("cycle 1");
    assert_eq!(cycle1[0].ui_theme(), Some("paper"));

    // Global 2-arg form theme(name, pat) also attaches ui_theme cleanly.
    let global_themed = eval_haps(&runtime, r#"theme("greenscreen", s("bd"))"#);
    assert_eq!(global_themed[0].ui_theme(), Some("greenscreen"));
    assert_eq!(global_themed[0].value, plain[0].value);

    // Rejected score discards staged theme.
    assert!(eval_with_effects(&runtime, r#"theme("paper"); throw new Error('nope')"#).is_err());
    assert_eq!(
        eval_with_effects(&runtime, r#"s("bd")"#)
            .expect("next")
            .theme,
        None
    );
}

#[test]
fn fscope_registers_visual_widget_in_inline_method_and_page_forms() {
    let runtime = runtime();

    for source in [
        r#"s("sawtooth").fscope()"#,
        r#"s("sawtooth")._fscope({ scale: 0.5, pos: 0.75 })"#,
        "$: s(\"sawtooth\")\nall(fscope)",
        "$: s(\"sawtooth\")\nall(fscope({ scale: 0.5 }))",
    ] {
        let haps = eval_haps(&runtime, source);
        assert_eq!(haps.len(), 1, "expected 1 hap for {source}");
        if source.contains(".fscope") || source.contains("._fscope") {
            let transpiled = rustel_transpiler::transpile(source, &studio_transpile_options());
            assert!(
                transpiled
                    .widgets
                    .iter()
                    .any(|w| matches!(w.widget_type.as_str(), "fscope" | "_fscope")),
                "missing fscope widget for {source}: {:?}",
                transpiled.widgets
            );
            assert_ne!(
                haps[0].ui_visuals_context(),
                0,
                "expected ui_visuals bit set for {source}"
            );
        }
    }
}

#[test]
fn get_duration_and_get_dur_bridge_to_host_lookup_with_staged_effects() {
    let runtime = runtime();
    runtime.set_sample_duration_lookup(Some(Rc::new(
        |sound: &str,
         index: usize,
         staged_samples: &[(String, Option<String>)],
         staged_aliases: &[String]| {
            if sound == "bd" && index == 0 {
                Ok(0.375)
            } else if sound == "bd" && index == 2 {
                Ok(0.625)
            } else if sound == "custom" && !staged_samples.is_empty() && !staged_aliases.is_empty()
            {
                Ok(1.25)
            } else {
                Err(format!("unknown sample {sound}:{index}"))
            }
        },
    )));

    let haps = eval_haps(
        &runtime,
        r#"
          samples({ custom: ['clip.wav'] });
          aliasBank('RolandTR909', 'r9');
          const d0 = await getDuration('bd');
          const d1 = await getDuration("bd");
          const d2 = await getDur('bd:2');
          const d3 = await getDuration('bd', 2);
          const dc = await getDuration('custom');
          pure([d0, d1, d2, d3, dc])
        "#,
    );
    assert_eq!(
        haps[0].value,
        Value::list(vec![
            Value::F64(0.375),
            Value::F64(0.375),
            Value::F64(0.625),
            Value::F64(0.625),
            Value::F64(1.25),
        ])
    );

    // Unknown sample rejects the returned promise.
    let err = eval_with_effects(&runtime, "await getDuration('missing'); silence")
        .expect_err("unknown sample should reject");
    assert!(
        err.to_string().contains("unknown sample missing:0"),
        "{err}"
    );

    // Query-time getDuration() is refused by host effect policy.
    eval_with_effects(
        &runtime,
        "pure('x').fmap(() => { getDuration('bd'); return 'x'; })",
    )
    .expect("construct pattern");
    let query_err = runtime
        .query(Slot::Active, 0, Fraction::ZERO, Fraction::ONE)
        .expect_err("query-time getDuration must fail");
    assert!(
        matches!(query_err, QueryError::Policy(ref msg) if msg.contains("getDuration")),
        "expected policy error, got {query_err:?}"
    );
}

#[test]
fn remaining_core_aliases_helpers_and_custom_params_work_natively() {
    let runtime = runtime();
    let _ = runtime.take_logs();

    // flux / fluxBy / fluxby match juxFlip / juxFlipBy.
    assert_eq!(
        eval_show(&runtime, r#"s("bd sd").flux(rev)"#),
        eval_show(&runtime, r#"s("bd sd").juxFlip(rev)"#)
    );
    assert_eq!(
        eval_show(&runtime, r#"s("bd sd").fluxBy(0.5, rev)"#),
        eval_show(&runtime, r#"s("bd sd").juxFlipBy(0.5, rev)"#)
    );
    assert_eq!(
        eval_show(&runtime, r#"s("bd sd").fluxby(0.5, rev)"#),
        eval_show(&runtime, r#"s("bd sd").juxFlipBy(0.5, rev)"#)
    );

    // colour is a true alias of color (both global and method, without splitting `color("a:b")`).
    assert_eq!(
        eval_show(&runtime, r#"s("bd").colour("red")"#),
        eval_show(&runtime, r#"s("bd").color("red")"#)
    );
    assert_eq!(
        eval_show(&runtime, r#"colour("red")"#),
        eval_show(&runtime, r#"color("red")"#)
    );
    let col = eval_haps(&runtime, r#"color("rgb:1")"#);
    let obj = col[0].value.as_object().expect("color object");
    assert!(obj.get("color").is_some());
    assert!(obj.get("colour").is_none());

    // Pattern.prototype.removeUndefineds drops undefined haps while keeping global array helper.
    let kept = eval_haps(
        &runtime,
        r#"seq(1, 2, 3).fmap((x) => (x === 2 ? undefined : x)).removeUndefineds()"#,
    );
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[0].value, Value::F64(1.0));
    assert_eq!(kept[1].value, Value::F64(3.0));

    // setContext, isPattern, bjorklund, slowcatPrime, and createParam / createParams.
    eval_with_effects(
        &runtime,
        r#"
          const arrClean = removeUndefineds([1, undefined, 2]);
          const sc = pure('a').setContext({ tag: 'ok' }).firstCycle(true);
          const isP1 = isPattern(s('bd'));
          const isP2 = isPattern('bd');
          const b1 = bjorklund(3, 8);
          const b2 = bjorklund(-3, 8);
          const rotated = bjorklund(3, 8, 1);
          const cycles = slowcat('a', 'b').firstNCycles(3).map(h => h.value);
          let bRangeErr = false;
          try { bjorklund(9, 8); } catch (e) { bRangeErr = e instanceof RangeError; }

          // slowcatPrime advances each pattern's own cycle clock:
          // on cycle 1, `cat('a', 'b')` is on its cycle 1 ('b'), whereas slowcat would still be at 'a'.
          const spC1 = slowcatPrime(cat('x0', 'x1'), cat('a', 'b'))
            .queryArc(1, 2)
            .map((h) => h.value);

          const knob = createParam("myKnob");
          const pStandalone = knob(0.25).firstCycleValues;
          const pChained = s("bd").myKnob(0.75).firstCycleValues;
          const pRaw = s("bd")._myKnob(0.5).firstCycleValues;
          const pTwoArg = knob(0.9, s("sd")).firstCycleValues;
          const { px, py } = createParams("px", "py");
          const pMulti = px(1).py(2).firstCycleValues;
          let protoBlocked = false;
          try { createParam("__proto__"); } catch (e) { protoBlocked = e instanceof TypeError; }

          const checks = {
            arrClean: JSON.stringify(arrClean) === '[1,2]',
            sc: sc.length === 1 && sc[0].context.tag === 'ok',
            isP1: isP1 === true,
            isP2: isP2 === false,
            b1: JSON.stringify(b1) === '[1,0,0,1,0,0,1,0]',
            b2: JSON.stringify(b2) === '[0,1,1,0,1,1,0,1]',
            rotation: JSON.stringify(rotated) === '[0,1,0,0,1,0,0,1]',
            cycles: JSON.stringify(cycles) === '["a","b","a"]',
            bRangeErr,
            spC1: JSON.stringify(spC1) === '["b"]',
            pStandalone: JSON.stringify(pStandalone) === '[{"myKnob":0.25}]',
            pChained: pChained.length === 1 && pChained[0].s === 'bd' && pChained[0].myKnob === 0.75,
            pRaw: pRaw.length === 1 && pRaw[0].s === 'bd' && pRaw[0].myKnob === 0.5,
            pTwoArg: pTwoArg.length === 1 && pTwoArg[0].s === 'sd' && pTwoArg[0].myKnob === 0.9,
            pMulti: pMulti.length === 1 && pMulti[0].px === 1 && pMulti[0].py === 2,
            protoBlocked,
          };
          const failed = Object.entries(checks).filter(([, ok]) => !ok).map(([k]) => k);
          if (failed.length > 0) {
            throw new Error('failed checks: ' + failed.join(', '));
          }
          globalThis.__finalCompatOk = 1;
          silence
        "#,
    )
    .expect("remaining compat helpers");
    assert_eq!(runtime.get_number("__finalCompatOk"), Some(1.0));

    // Displacing a built-in via createParam restores cleanly on the next score.
    let displaced = eval_haps(&runtime, r#"createParam("gain"); s("bd").gain(0.4)"#);
    assert_eq!(
        displaced[0].value.as_object().unwrap().get("gain"),
        Some(&Value::F64(0.4))
    );
    let restored = eval_haps(&runtime, r#"s("bd").gain(0.6)"#);
    assert_eq!(
        restored[0].value.as_object().unwrap().get("gain"),
        Some(&Value::F64(0.6))
    );

    let logs = runtime.take_logs();
    assert!(
        logs.iter().all(|line| !line.contains("is not supported")),
        "unexpected stand-in warnings: {logs:?}"
    );
}
