//! End-to-end checks for the native SuperCollider (`.scd`) frontend.
#![cfg(feature = "supercollider")]

use rustel_runtime::{EvaluateSource, Language, QUERY_WORKER_STACK_BYTES, ScoreEngine, Session};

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
fn supercollider_evaluates_natively_without_jsruntime() {
    on_score_thread(|| {
        let mut session = Session::new().expect("session");
        session.set_direct_diagnostic_logging(false);
        session
            .evaluate_as("{ SinOsc.ar(220) * 0.2 }.play", Language::SuperCollider)
            .expect("evaluate native .scd");
        assert_eq!(session.last_evaluate_source(), EvaluateSource::Native);
        assert_eq!(session.score_engine(), Some(ScoreEngine::Native));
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

#[test]
fn official_supercollider_homepage_examples_render_audio() {
    on_score_thread(|| {
        // Example 1: FM stereo wobble
        render_scd("{ SinOsc.ar(SinOsc.kr([1, 3]).exprange(100, 2e3), 0, 0.2) }.play");

        // Example 2: Algorithmic drum machine
        render_scd(
            r#"{
  var snare, bdrum, hihat;
  var tempo = 4;

  tempo = Impulse.ar(tempo);
  snare = WhiteNoise.ar(Decay2.ar(PulseDivider.ar(tempo, 4, 2), 0.005, 0.5));
  bdrum = SinOsc.ar(Line.ar(120,60, 1), 0, Decay2.ar(PulseDivider.ar(tempo, 4, 0), 0.005, 0.5));
  hihat = HPF.ar(WhiteNoise.ar(1), 10000) * Decay2.ar(tempo, 0.005, 0.5);

  Out.ar(0, (snare + bdrum + hihat) * 0.4 ! 2)
}.play"#,
        );

        // Example 3: Recursive chaotic saw network
        render_scd(
            r#"(
  var f, g;

  f = { | saw |
    var freq, u, amp, rate;

    rate = ExpRand(0.1, 2);
    freq = if (0.6.coin) {
      LFNoise1.kr(rate.dup).exprange(0.01, 10)
    } {
      LFNoise1.kr(rate.dup).exprange(10, 50)
    };
    u = LFSaw.kr(LinExp.kr(saw, -1, 1, freq, freq * LFNoise1.kr(rate.dup).exprange(2, 10)));
    u = if (0.5.coin) {
      u * [1 - saw, saw.reverse].choose
    } {
      u * LFSaw.kr(freq * 0.1, 0, 0.1, 1)
    };

    u.clip2(1.0)
  };

  g = { | func, n = 5 |
    n.do { func = func <> func };
    func
  };

  {
    var freq;
    freq = g.(f, 4).value(LFSaw.kr(0.2 * [1, 1.1])).exprange(6, 11000);
    BPF.ar(Saw.ar(freq).product, [70, 800, 9000, 5242], 0.2).sum.dup * 0.3
  }.play
)"#,
        );

        // Example 4: 60Hz Gabber Rave 1995
        render_scd(
            r#"(
SynthDef(\gabberkick, {
    var snd, freq, high, lfo;
    freq = \freq.kr(440) * (Env.perc(0.001, 0.08, curve: -1).ar * 48 * \bend.kr(1)).midiratio;
    snd = Saw.ar(freq);
    snd = (snd * 100).tanh + ((snd.sign - snd) * -8.dbamp);
    high = HPF.ar(snd, 300);
    lfo = SinOsc.ar(8, [0, 0.5pi]).range(0, 0.01);
    high = high.dup(2) + (DelayC.ar(high, 0.01, lfo) * -2.dbamp);
    snd = LPF.ar(snd, 100).dup(2) + high;
    snd = RLPF.ar(snd, 7000, 2);
    snd = BPeakEQ.ar(snd, \ffreq.kr(3000) * XLine.kr(1, 0.8, 0.3), 0.5, 15);
    snd = snd * Env.asr(0.001, 1, 0.05).ar(2, \gate.kr(1));
    Out.ar(\out.kr(0), snd * \amp.kr(0.1));
}).add;

SynthDef(\hoover, {
    var snd, freq, bw, delay, decay;
    freq = \freq.kr(440);
    freq = freq * Env([-5, 6, 0], [0.1, 1.7], [\lin, -4]).kr.midiratio;
    bw = 1.035;
    snd = { DelayN.ar(Saw.ar(freq * ExpRand(bw, 1 / bw)) + Saw.ar(freq * 0.5 * ExpRand(bw, 1 / bw)), 0.01, Rand(0, 0.01)) }.dup(20);
    snd = (Splay.ar(snd) * 3).atan;
    snd = snd * Env.asr(0.01, 1.0, 1.0).kr(0, \gate.kr(1));
    snd = FreeVerb2.ar(snd[0], snd[1], 0.3, 0.9);
    snd = snd * Env.asr(0, 1.0, 4, 6).kr(2, \gate.kr(1));
    Out.ar(\out.kr(0), snd * \amp.kr(0.1));
}).add;
)

(
var durations;
durations = [1, 1, 1, 1, 3/4, 1/4, 1/2, 3/4, 1/4, 1/2];
Ppar([
    Pbind(*[
        instrument: \gabberkick,
        amp: -23.dbamp,
        freq: 60,
        legato: 0.8,
        ffreq: Pseq((0..(durations.size * 4 - 1)).normalize, inf).linexp(0, 1, 100, 4000),
        dur: Pseq(durations, inf),
        bend: Pfuncn({ |x| if(x < (1/2), 0.4, 1) }, inf) <> Pkey(\dur),
    ]),
    Pbind(*[
        instrument: \hoover,
        amp: -20.dbamp,
        midinote: 74,
        dur: durations.sum * 2,
        sustain: 7,
    ])
]).play(TempoClock(210 / 60));
)"#,
        );
    });
}
