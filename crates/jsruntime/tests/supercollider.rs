//! Inline `supercollider` tagged-template staging and `.scsynth(...)` route controls.
#![cfg(feature = "supercollider")]

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use rustel_core::{Hap, Value};
use rustel_fraction::Fraction;
use rustel_jsruntime::{JsRuntime, QueryError, Slot};
use rustel_transpiler::TranspileOptions;

fn runtime() -> JsRuntime {
    let runtime = JsRuntime::new().expect("runtime");
    runtime.install_semantic_bindings().expect("bindings");
    runtime
}

fn evaluate(runtime: &JsRuntime, source: &str) -> Vec<Hap> {
    runtime
        .evaluate_score(source, &TranspileOptions::default())
        .unwrap_or_else(|error| panic!("{source}: {error}"));
    runtime
        .query(Slot::Active, 0, Fraction::ZERO, Fraction::ONE)
        .expect("query")
}

#[test]
fn scsynth_control_attaches_named_synth_and_supports_patterning() {
    let runtime = runtime();
    let haps = evaluate(&runtime, r#"note("c2 eb2").scsynth("acid bell").gain(0.5)"#);
    assert_eq!(haps.len(), 2);
    assert_eq!(
        haps[0].value.get("scsynth").and_then(Value::as_str),
        Some("acid")
    );
    assert_eq!(
        haps[1].value.get("scsynth").and_then(Value::as_str),
        Some("bell")
    );
    assert_eq!(haps[0].value.get("gain"), Some(&Value::F64(0.5)));
}

#[test]
fn supercollider_tagged_template_preserves_raw_backslashes_unescapes_backticks_and_substitutes() {
    let runtime = runtime();
    let cancel = AtomicBool::new(false);
    let source = r#"
        const cutoff = 1800;
        supercollider`SynthDef(\bell, { |out=0, freq=440| Out.ar(out, LPF.ar(SinOsc.ar(freq), ${cutoff}) * 0.2) }).add;`
        $: scd`SynthDef(\res, { Out.ar(0, Klank.ar(\`[[440, 880], [1, 0.5], [1, 1]], Impulse.ar(1))) }).add;`
        scd("SynthDef(\\bass, { SinOsc.ar(110) * 0.2 }).add;")
        loadSuperCollider("SynthDef(\\pad, { SinOsc.ar(220) * 0.1 }).add;")
        $: note("c4 e4").scsynth("bell")
    "#;
    let (_, effects) = runtime
        .evaluate_score_with_effects_cancellable(
            source,
            &TranspileOptions::default(),
            Duration::from_secs(2),
            &cancel,
        )
        .expect("evaluate score with inline supercollider");
    assert_eq!(
        effects.supercollider,
        vec![
            r"SynthDef(\bell, { |out=0, freq=440| Out.ar(out, LPF.ar(SinOsc.ar(freq), 1800) * 0.2) }).add;",
            r"SynthDef(\res, { Out.ar(0, Klank.ar(`[[440, 880], [1, 0.5], [1, 1]], Impulse.ar(1))) }).add;",
            r"SynthDef(\bass, { SinOsc.ar(110) * 0.2 }).add;",
            r"SynthDef(\pad, { SinOsc.ar(220) * 0.1 }).add;",
        ]
    );
}

#[test]
fn supercollider_is_refused_outside_session_score_or_setup_scope() {
    let runtime = runtime();
    let raw_err = runtime
        .eval(r#"supercollider("SynthDef(\\x, { SinOsc.ar(220) }).add;")"#)
        .expect_err("raw eval must refuse supercollider()");
    assert!(raw_err.contains("supercollider"), "{raw_err}");

    let cancel = AtomicBool::new(false);
    let _ = runtime
        .evaluate_score_with_effects_cancellable(
            r#"note("c4").fmap(() => { supercollider("SynthDef(\\x, { SinOsc.ar(220) }).add;"); return { note: "c4" }; })"#,
            &TranspileOptions::default(),
            Duration::from_secs(2),
            &cancel,
        )
        .expect("score evaluates");
    let err = runtime
        .query_cancellable(
            Slot::Active,
            0,
            Fraction::ZERO,
            Fraction::ONE,
            Duration::from_secs(2),
            &cancel,
        )
        .expect_err("query callback must refuse supercollider()");
    assert!(
        matches!(err, QueryError::Policy(ref msg) if msg.contains("supercollider")),
        "expected policy refusal, got {err:?}"
    );
}
