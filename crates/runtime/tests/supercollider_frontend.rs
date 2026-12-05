//! End-to-end checks for the native SuperCollider (`.scd`) frontend.
#![cfg(feature = "supercollider")]

use rustel_runtime::{Language, QUERY_WORKER_STACK_BYTES, Session};

fn on_score_thread(test: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(QUERY_WORKER_STACK_BYTES)
        .spawn(test)
        .expect("score thread")
        .join()
        .expect("score test");
}

fn render_scd(source: &str) -> Vec<f32> {
    let mut session = Session::new().expect("session");
    session.set_direct_diagnostic_logging(false);
    session
        .evaluate_as(source, Language::SuperCollider)
        .unwrap_or_else(|err| panic!("evaluate .scd failed for:\n{source}\nerror: {err}"));
    let pcm = session.render_pcm(0.25).expect("render .scd");
    assert!(pcm.iter().all(|sample| sample.is_finite()));
    assert!(
        pcm.iter().any(|sample| sample.abs() > 0.001),
        "expected audible output for:\n{source}"
    );
    pcm
}

#[test]
fn synthdef_and_pbind_render_audible_stereo_pcm() {
    on_score_thread(|| {
        let src = r#"
            SynthDef(\acid, { |freq = 220, amp = 0.25, cutoff = 1200, rq = 0.25|
                var sig = RLPF.ar(Saw.ar(freq) + (LFTri.ar(freq * 0.5) * 0.4), cutoff, rq);
                var env = EnvGen.kr(Env.perc(0.01, 0.35), doneAction: 2);
                Out.ar(0, Pan2.ar(sig * env * amp, 0));
            }).add;

            Pbind(
                \instrument, \acid,
                \midinote, Pseq([48, 55, 60, 58], inf),
                \dur, 0.25,
                \amp, 0.3
            ).play;
        "#;
        let pcm = render_scd(src);
        assert!(pcm.len() > 100);
    });
}

#[test]
fn direct_ugen_block_and_ndef_render_audio() {
    on_score_thread(|| {
        render_scd("{ SinOsc.ar([220, 221]) * 0.2 }.play");
        render_scd("Ndef(\\drone, { RLPF.ar(Saw.ar([110, 110.5]), 800, 0.3) * 0.2 }).play;");
        render_scd("Pdef(\\lead, Pbind(\\degree, Pseq([0, 2, 4, 7], inf), \\dur, 0.25)).play;");
    });
}

#[test]
fn tagged_template_works_inside_strudel_scores() {
    on_score_thread(|| {
        let mut session = Session::new().expect("session");
        session.set_direct_diagnostic_logging(false);
        session
            .evaluate("supercollider`{ SinOsc.ar(220) * 0.2 }.play`")
            .expect("evaluate tagged supercollider`...`");
        let pcm = session.render_pcm(0.1).expect("render");
        assert!(pcm.iter().any(|sample| sample.abs() > 0.001));
    });
}

#[test]
fn linter_reports_supercollider_syntax_errors() {
    let diags = rustel_runtime::lint::lint(
        "SynthDef(\\acid, { UnknownUgen.ar(220) }).add;",
        Language::SuperCollider,
        None,
    );
    assert!(
        !diags.is_empty(),
        "expected diagnostic for unsupported UGen"
    );
}
