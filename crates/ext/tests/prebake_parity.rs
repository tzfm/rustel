use std::collections::BTreeSet;
use std::time::Duration;

use rustel_core::{Hap, Value};
use rustel_fraction::Fraction;
use rustel_jsruntime::{JsRuntime, Slot};
use rustel_transpiler::{TranspileOptions, bundle_score_with_prebakes};

fn all_extension_names() -> Vec<String> {
    let registry = rustel_ext::default_registry();
    let mut names: Vec<String> = registry
        .names()
        .into_iter()
        .filter(|name| {
            registry
                .get(name)
                .is_some_and(|entry| entry.declared_in.is_extension())
        })
        .map(ToOwned::to_owned)
        .collect();
    for callable in rustel_ext::pattern_callables() {
        names.extend(callable.names.iter().map(|name| (*name).to_owned()));
    }
    for callable in rustel_ext::value_callables() {
        names.extend(callable.names.iter().map(|name| (*name).to_owned()));
    }
    names.sort_unstable();
    names.dedup();
    names
}

fn wipe_extensions_script() -> String {
    let list = all_extension_names()
        .into_iter()
        .map(|name| format!("'{name}'"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "for (const _n of [{list}]) {{\n\
           delete globalThis[_n];\n\
           delete Pattern.prototype[_n];\n\
           delete Pattern.prototype['_' + _n];\n\
           if (typeof rustelScope === 'object' && rustelScope) delete rustelScope[_n];\n\
         }}\n"
    )
}

fn fresh_runtime() -> JsRuntime {
    let rt = JsRuntime::new().expect("runtime");
    rt.install_semantic_bindings().expect("bindings");
    rt
}

fn eval_pair(score: &str, cycle_time: Option<f64>) -> (JsRuntime, JsRuntime) {
    let bundled = bundle_score_with_prebakes(score, &[rustel_ext::prebake_js()]);
    assert!(!bundled.unparseable_prebake, "prebake_js parse error");
    assert!(
        !bundled.has_dynamic_prebake,
        "prebake_js has dynamic exports"
    );
    assert!(!bundled.unparseable_score, "score parse error: `{score}`");
    assert!(
        bundled.included_statements > 0,
        "expected bundled statements for `{score}`"
    );

    let native = fresh_runtime();
    let converted = fresh_runtime();
    converted
        .evaluate_prelude(
            &wipe_extensions_script(),
            &TranspileOptions::default(),
            Duration::from_secs(5),
        )
        .expect("wipe native extensions");

    if let Some(time) = cycle_time {
        native.set_cycle_time(time);
        converted.set_cycle_time(time);
    }

    native
        .evaluate_score(score, &TranspileOptions::default())
        .unwrap_or_else(|error| panic!("native eval failed for `{score}`: {error}"));
    converted
        .evaluate_score(&bundled.source, &TranspileOptions::default())
        .unwrap_or_else(|error| {
            panic!(
                "prebake eval failed for `{score}`: {error}\n--- BUNDLED ---\n{}",
                bundled.source
            )
        });
    (native, converted)
}

fn values_approx_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::F64(x), Value::F64(y)) => {
            (x.is_nan() && y.is_nan()) || (x - y).abs() <= 1e-9 * x.abs().max(y.abs()).max(1.0)
        }
        (Value::Object(oa), Value::Object(ob)) => {
            oa.len() == ob.len()
                && oa
                    .iter()
                    .all(|(k, va)| ob.get(k).is_some_and(|vb| values_approx_eq(va, vb)))
        }
        (Value::List(la), Value::List(lb)) => {
            la.len() == lb.len()
                && la
                    .iter()
                    .zip(lb.iter())
                    .all(|(x, y)| values_approx_eq(x, y))
        }
        _ => a == b,
    }
}

fn assert_hap_slices_match(label: &str, score: &str, expected: &[Hap], actual: &[Hap]) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "[{label}] hap count mismatch for `{score}`\n  expected: {expected:?}\n  actual:   {actual:?}"
    );
    for (index, (exp, act)) in expected.iter().zip(actual.iter()).enumerate() {
        assert_eq!(
            act.whole(),
            exp.whole(),
            "[{label}] hap {index} whole for `{score}`"
        );
        assert_eq!(
            act.part(),
            exp.part(),
            "[{label}] hap {index} part for `{score}`"
        );
        assert!(
            values_approx_eq(&act.value, &exp.value),
            "[{label}] hap {index} value for `{score}`\n  expected: {:?}\n  actual:   {:?}",
            exp.value,
            act.value
        );
    }
}

#[test]
fn curated_prebake_has_no_double_quotes_tree_shakes_and_yields_to_user_overrides() {
    let prebake = rustel_ext::prebake_js();
    assert!(
        !prebake.contains('"'),
        "curated prebake JS must use single quotes and mini() so Strudel does not rewrite strings"
    );

    let only_fill = bundle_score_with_prebakes(r#"s("bd*4").fill()"#, &[prebake]);
    assert!(!only_fill.unparseable_prebake);
    assert!(!only_fill.has_dynamic_prebake);
    assert_eq!(only_fill.included_statements, 1);
    assert!(only_fill.source.contains("register('fill'"));
    assert!(!only_fill.source.contains("register('glide'"));
    assert!(!only_fill.source.contains("register('inspire'"));
    assert!(!only_fill.source.contains("_saChordShapes"));

    let trancegate =
        bundle_score_with_prebakes(r#"s("sawtooth").trancegate(0.5, 42, 4)"#, &[prebake]);
    assert_eq!(trancegate.included_statements, 2);
    assert!(trancegate.source.contains("register('fill'"));
    assert!(trancegate.source.contains("register('trancegate'"));

    let inspire = bundle_score_with_prebakes(
        r#"s("piano").seg(8).inspire("<ab:major>", 0.4, 2, 10, 4)"#,
        &[prebake],
    );
    assert_eq!(inspire.included_statements, 2);
    assert!(inspire.source.contains("register('fill'"));
    assert!(inspire.source.contains("register('inspire'"));
    assert!(!inspire.source.contains("register('trancegate'"));

    let user_override = "register('fill', (pat) => pat.gain(0.25))";
    let overridden = bundle_score_with_prebakes(r#"s("bd*4").fill()"#, &[prebake, user_override]);
    assert_eq!(overridden.included_statements, 1);
    assert!(overridden.source.contains(user_override));
    assert!(!overridden.source.contains("new TimeSpan"));
}

#[test]
fn every_shipped_extension_matches_native_hap_for_hap() {
    let cases: &[(&[&str], &str, &str)] = &[
        (
            &["accent"],
            "accent",
            r#"note("c3 e3 g3").s("sawtooth").accent(0.8)"#,
        ),
        (
            &["accent"],
            "accent_zero",
            r#"note("c3 e3").s("sawtooth").accent("0 1")"#,
        ),
        (&["acid"], "acid", r#"note("c2 g2").s("sawtooth").acid()"#),
        (
            &["acidenv"],
            "acidenv_pattern",
            r#"s("sawtooth*2").acidenv("<0.5 1>*2")"#,
        ),
        (
            &["acidenv"],
            "acidenv_dense",
            r#"s("sawtooth*2").acidenv("0.2 0.4 0.6 0.8")"#,
        ),
        (
            &["blockArrange"],
            "blockArrange",
            r#"blockArrange([[note("c4 e4 g4").s("sawtooth"), "<1 0 R B>"], [note("c2*4").s("square"), "<0 1 0 1>"]], [[m => m.includes('1'), x => x.gain(0.5)]])"#,
        ),
        (
            &["chrd"],
            "chrd",
            r#"chrd("<0 3 [4, 2] [0, -1] [2, 999]>").s("sawtooth")"#,
        ),
        (&["col"], "col_method", r#"note("c3 e3").col("0 2 6")"#),
        (
            &["colorparty"],
            "colorparty",
            r#"note("c3 e3 g3 a3").colorparty("0.5 -0.125 2 NaN")"#,
        ),
        (&["cue"], "cue_global", r#"cue(note("c3"), note("e3"))"#),
        (
            &["cue"],
            "cue_method",
            r#"note("c3 e3").cue('0', x => x.fast(2))"#,
        ),
        (
            &["setCue", "getCue"],
            "cue_set_get",
            r#"setCue('1'); getCue()"#,
        ),
        (
            &["oncue"],
            "cue_oncue",
            r#"setCue('1'); note("c3 e3").oncue('1', x => x.fast(2))"#,
        ),
        (&["dly"], "dly", r#"s("bd sd").dly("<0.3 0.7>")"#),
        (&["DX"], "DX_default", r#"DX()"#),
        (&["DX"], "DX_args", r#"DX(2, 1, 2)"#),
        (
            &["fill"],
            "fill",
            r#"s("bd*8").mask("1 0 1 0 1 0 0 0").fill()"#,
        ),
        (
            &["filtval"],
            "filtval",
            r#"s("bd hh sd hh").filtval("s", "bd", x => x.gain(0.5))"#,
        ),
        (&["flood"], "flood", r#"s("bd sd").flood("0.4 0.8")"#),
        (&["fmtime"], "fmtime", r#"note("c3 e3").fmtime(0.25, 1)"#),
        (
            &["glide"],
            "glide",
            r#"note("c3 e3 g3 c4").s("sawtooth").glide(0.1)"#,
        ),
        (
            &["glitch"],
            "glitch",
            r#"note("c3 e3 g3").gain(0.8).orbit(2).glitch(0.3)"#,
        ),
        (&["grab"], "grab_n", r#"n("0 3 5 7 12").grab("e:g:b")"#),
        (
            &["grab"],
            "grab_note",
            r#"note("c3 d3 e3 f3").grab("c:d#:g")"#,
        ),
        (
            &["humanize"],
            "humanize",
            r#"note("c3*4").s("square").humanize(0.5)"#,
        ),
        (&["ifit"], "ifit", r#"s("bd*4").ifit(2)"#),
        (
            &["inspire"],
            "inspire",
            r#"s("piano").seg(8).inspire("<ab:major>", 0.4, 2, 10, 4)"#,
        ),
        (&["irando"], "irando", r#"n(irando(4))"#),
        (&["max"], "max", r#"n("0 4 8 12".max(6))"#),
        (&["min"], "min", r#"n("0 4 8 12".min(4))"#),
        (&["mpan"], "mpan", r#"s("bd*4").mpan("3:4", 0.75)"#),
        (&["noisehat"], "noisehat_default", r#"noisehat()"#),
        (
            &["noisehat"],
            "noisehat_method",
            r#"s("bd*2").noisehat(8, tri, 4, 0.05, 0.2)"#,
        ),
        (
            &["notearp"],
            "notearp",
            r#"note("c3,e3,g3").notearp("0 1 2 1")"#,
        ),
        (&["oneshot"], "oneshot", r#"note("c3 e3 g3").oneshot(2)"#),
        (&["over"], "over", r#"note("c3 e3").over(gain(0.4))"#),
        (&["overin"], "overin", r#"note("c3 e3").overin(gain(0.4))"#),
        (&["p"], "p", r#"p(note("c3"), note("e3"))"#),
        (&["pg"], "pg", r#"s("square*2").postgain(2).pg(0.35)"#),
        (&["pk"], "pk", r#"pk(note("c3"), note("e3"), "0 1 0")"#),
        (&["randm"], "randm", r#"n(randm(4))"#),
        (&["rlpf"], "rlpf", r#"note("c3 e3").rlpf("<0.4 0.7>")"#),
        (&["rhpf"], "rhpf", r#"note("c3 e3").rhpf("<0.4 0.7>")"#),
        (&["roller"], "roller_default", r#"roller()"#),
        (&["roller"], "roller_arg", r#"roller(0.5)"#),
        (&["roller2"], "roller2_default", r#"roller2()"#),
        (&["roller2"], "roller2_arg", r#"roller2(0.4)"#),
        (
            &["sb"],
            "sb",
            r#"note("c3 e3 g3 a3").sb(0.5, x => x.rev())"#,
        ),
        (
            &["setScale", "sc"],
            "scale_sc_mode",
            r#"setScale('d:dorian'); n("0 2 4").sc('minor')"#,
        ),
        (
            &["setScale", "sc"],
            "scale_sc_default",
            r#"setScale('eb:dorian'); n("0 2 4").sc()"#,
        ),
        (
            &["nsc"],
            "scale_nsc",
            r#"setScale('c:minor'); s("sawtooth").nsc("0 2 4", 3)"#,
        ),
        (&["sf"], "sf_default", r#"s("bd sd").sf(2)"#),
        (&["sf"], "sf_segments", r#"s("bd sd").sf(2, 8)"#),
        (&["sq"], "sq", r#"n("0 2 3 4".sq())"#),
        (&["strum"], "strum_chord", r#"n("0,4,7,12").strum(0.08)"#),
        (&["strum"], "strum_single", r#"n("0").strum(0.08)"#),
        (&["stxt"], "stxt", r#"note("c3 e3").stxt("hello")"#),
        (&["swap"], "swap", r#"s("bd hh sd").swap("bd", "cp")"#),
        (&["tgate"], "tgate", r#"note("c3 e3 g3").tgate(0.5, 4, 2)"#),
        (
            &["toMajorKey"],
            "toMajorKey",
            r#"note("c3").s(toMajorKey(['a', 'minor']))"#,
        ),
        (
            &["track"],
            "track",
            r#"track([note("c3 e3"), note("g3 b3")], [2, 1], "a-b", 2, "b-a", [['a', x => x.fast(2)]])"#,
        ),
        (
            &["trancearp"],
            "trancearp_presets",
            r#"n(trancearp("<0:2:6 2:4:8>", 2, 1))"#,
        ),
        (
            &["trancearp"],
            "trancearp_patterns",
            r#"n(trancearp("<0:2:6@3 2:4:8>", "F@5 B@3", "<1 1 1@2 1 1@2 1>*16"))"#,
        ),
        (
            &["trancegate"],
            "trancegate",
            r#"note("c3 e3 g3 a3").trancegate(0.5, 42, 4)"#,
        ),
        (
            &["up"],
            "up_controls",
            r#"s("bd").room(0.1).up("1 0.5 ~ 0.7:4".as("velocity:n"))"#,
        ),
        (
            &["up"],
            "up_bare",
            r#"note("c3 e3").s("sine").up("7 ~ 12")"#,
        ),
        (
            &["vstruct"],
            "vstruct",
            r#"note("c3 e3 g3").vstruct("1 0 0.5 1")"#,
        ),
        (&["zap"], "zap_default", r#"zap()"#),
        (&["zap"], "zap_method", r#"s("bd").zap(0.5, 0.2, 'e3')"#),
    ];

    let covered: BTreeSet<String> = cases
        .iter()
        .flat_map(|(names, _, _)| names.iter().map(|name| (*name).to_owned()))
        .collect();
    let shipped: BTreeSet<String> = all_extension_names().into_iter().collect();
    let missing: Vec<_> = shipped.difference(&covered).cloned().collect();
    assert!(
        missing.is_empty(),
        "uncovered shipped extensions: {missing:?}"
    );

    for &(_, label, score) in cases {
        let (native, converted) = eval_pair(score, None);
        let expected = native
            .query_with_controls(
                Slot::Active,
                0,
                Fraction::ZERO,
                Fraction::int(2),
                &[("randSeed", 7.0)],
            )
            .unwrap_or_else(|error| panic!("native query failed for `{label}`: {error}"));
        let actual = converted
            .query_with_controls(
                Slot::Active,
                0,
                Fraction::ZERO,
                Fraction::int(2),
                &[("randSeed", 7.0)],
            )
            .unwrap_or_else(|error| panic!("prebake query failed for `{label}`: {error}"));
        assert!(
            !expected.is_empty(),
            "[{label}] test case produced zero haps: `{score}`"
        );
        assert_hap_slices_match(label, score, &expected, &actual);
    }
}

#[test]
fn stateful_glide_and_cycle_oneshot_match_native() {
    for score in [
        r#"note("<c3 d3 e3>").s("sine").glide(0.5)"#,
        r#"note("c3*8, g3*3").s("sine").glide(0.05)"#,
        r#"note("c3*8, g2").s("sine").glide(0.05)"#,
        r#"note("c3 e3 c3").s("sine").glide(0.05)"#,
    ] {
        let (native, converted) = eval_pair(score, None);
        for (begin, end) in [
            (Fraction::ZERO, Fraction::new(1, 4)),
            (Fraction::new(1, 4), Fraction::new(1, 2)),
            (Fraction::new(1, 4), Fraction::new(1, 2)),
            (Fraction::new(1, 2), Fraction::ONE),
            (Fraction::ONE, Fraction::int(2)),
        ] {
            let expected = native
                .query_with_controls(Slot::Active, 0, begin, end, &[("_cps", 0.5)])
                .expect("native glide query");
            let actual = converted
                .query_with_controls(Slot::Active, 0, begin, end, &[("_cps", 0.5)])
                .expect("prebake glide query");
            assert_hap_slices_match("glide_triggered", score, &expected, &actual);
        }
    }

    for score in [
        r#"note("c3 e3 g3").oneshot(4)"#,
        r#"note("c3 e3 g3").oneshot()"#,
    ] {
        let (native, converted) = eval_pair(score, Some(3.2));
        let expected = native
            .query(Slot::Active, 0, Fraction::int(3), Fraction::int(6))
            .expect("native oneshot");
        let actual = converted
            .query(Slot::Active, 0, Fraction::int(3), Fraction::int(6))
            .expect("prebake oneshot");
        assert!(
            !expected.is_empty(),
            "oneshot produced zero haps: `{score}`"
        );
        assert_hap_slices_match("oneshot_cycle", score, &expected, &actual);
    }
}
