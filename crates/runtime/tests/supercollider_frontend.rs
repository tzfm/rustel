//! End-to-end checks for the native SuperCollider (`.scd`) frontend.
#![cfg(feature = "supercollider")]

use rustel_fraction::Fraction;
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

#[test]
fn jitlib_proxyspace_ndef_filters_and_midi_osc_bridges() {
    on_score_thread(|| {
        let mut session = Session::new().expect("session");
        session.set_direct_diagnostic_logging(false);
        let src = r#"
            ProxySpace.push(s);
            ~src = { Saw.ar([110, 110.5]) * 0.25 };
            ~src.fadeTime = 1.5;
            ~fx = { |in| in };
            ~fx[1] = \filter -> { |in| MoogFF.ar(in, 1200, 1.8) };
            ~src <>> ~fx;
            ~fx.play;

            MIDIdef.noteOn(\keys, { |vel, num| Synth(\default, [\freq, num.midicps]) });
            OSCdef(\ctrl, { |msg| Ndef(\fx).set(\cutoff, msg[1]) }, "/rustel/cutoff");
            ~net = NetAddr("127.0.0.1", 57120);
            ~net.sendMsg("/rustel/ping", 1);
        "#;
        session
            .evaluate_as(src, Language::SuperCollider)
            .expect("evaluate jitlib");
        let pcm = session.render_pcm(0.25).expect("render jitlib");
        assert!(pcm.iter().any(|s| s.abs() > 0.001));
        assert_eq!(session.supercollider_midi_defs().len(), 1);
        assert_eq!(session.supercollider_midi_defs()[0].name, "keys");
        assert_eq!(session.supercollider_osc_defs().len(), 1);
        assert_eq!(session.supercollider_osc_defs()[0].path, "/rustel/cutoff");

        // Live reload with Ndef.fadeTime > 0 must crossfade cleanly without error.
        let reload = r#"
            Ndef(\src).fadeTime = 0.05;
            Ndef(\src, { SinOsc.ar([220, 221]) * 0.25 }).play;
        "#;
        session
            .evaluate_as(reload, Language::SuperCollider)
            .expect("evaluate Ndef fadeTime reload");
        let pcm2 = session.render_pcm(0.25).expect("render Ndef reload");
        assert!(pcm2.iter().any(|s| s.abs() > 0.001));

        // Switching back to a Strudel score must clear active SuperCollider MIDI/OSC defs.
        session
            .evaluate_as(r#"note("c3 e3 g3").s("sine")"#, Language::Strudel)
            .expect("evaluate Strudel after SuperCollider");
        assert!(
            session.supercollider_midi_defs().is_empty(),
            "Strudel switch must clear stale SC MIDIdef registrations"
        );
        assert!(
            session.supercollider_osc_defs().is_empty(),
            "Strudel switch must clear stale SC OSCdef registrations"
        );
    });
}

#[test]
fn trand_texprand_tirand_and_pdef_ppar_render_audio_cleanly() {
    on_score_thread(|| {
        render_scd(
            r#"
            Ndef(\shimmer, {
                var trig = Impulse.kr(6);
                var freq = TExpRand.kr(330, 1320, trig);
                var pan = TRand.kr(-0.6, 0.6, trig);
                var harm = TIRand.kr(1, 3, trig);
                var env = Decay2.kr(trig, 0.005, 0.25);
                Pan2.ar(SinOsc.ar(freq * harm) * env * 0.2, pan);
            }).play;
            "#,
        );

        render_scd(
            r#"
            SynthDef(\kick, { |out=0, amp=0.4|
                var env = EnvGen.kr(Env.perc(0.002, 0.2), doneAction: Done.freeSelf);
                Out.ar(out, Pan2.ar(SinOsc.ar(XLine.kr(160, 48, 0.05)) * env * amp, 0));
            }).add;
            SynthDef(\hat, { |out=0, amp=0.15, pan=0|
                var env = EnvGen.kr(Env.perc(0.001, 0.05), doneAction: Done.freeSelf);
                Out.ar(out, Pan2.ar(RHPF.ar(WhiteNoise.ar, 7000, 0.3) * env * amp, pan));
            }).add;
            Pdef(\drums, Ppar([
                Pbind(\instrument, \kick, \dur, 0.5, \amp, 0.4),
                Pbind(\instrument, \hat, \dur, 0.25, \amp, 0.15, \pan, Pseq([-0.4, 0.4], inf))
            ])).play;
            "#,
        );
    });
}

#[test]
fn inline_supercollider_in_strudel_renders_audio_recovers_on_error_and_cleans_up() {
    on_score_thread(|| {
        let mut session = Session::new().expect("session");
        session.set_direct_diagnostic_logging(false);

        let acid_via_s = r#"
            supercollider`
            SynthDef(\acid, { |out=0, freq=110, amp=0.3, cutoff=1200, rq=0.22, dec=0.2, pan=0|
                var env = EnvGen.kr(Env.perc(0.005, dec), doneAction: 2);
                var sig = RLPF.ar(Saw.ar(freq), (cutoff * (0.5 + env * 2.0)).clip(100, 10000), rq);
                Out.ar(out, Pan2.ar((sig * 1.4).tanh * env * amp, pan));
            }).add;
            `
            note("c2 eb2 f2 g2").s("acid").lpf("<700 1400 2200 1100>").pan("<0.2 0.8>")
        "#;
        session
            .evaluate(acid_via_s)
            .expect("evaluate Strudel score with inline supercollider via .s()");
        assert_eq!(&*session.supercollider_preset_names(), &["acid".to_owned()]);
        let pcm_s = session.render_pcm(0.25).expect("render inline SC via .s()");
        assert!(pcm_s.iter().all(|s| s.is_finite()));
        assert!(
            pcm_s.iter().any(|s| s.abs() > 0.001),
            "expected audible output from inline SC SynthDef via .s()"
        );

        let acid_via_sc = r#"
            supercollider`
            SynthDef(\bell, { |out=0, freq=440, amp=0.25, modIndex=2.0|
                var env = EnvGen.kr(Env.perc(0.004, 0.3), doneAction: 2);
                var mod = SinOsc.ar(freq * 3.0) * freq * modIndex * env;
                Out.ar(out, Pan2.ar(SinOsc.ar(freq + mod) * env * amp, 0));
            }).add;
            `
            note("c4 e4 g4 b4").scsynth("bell").fm(3.0)
        "#;
        // The index of `.fm()` reaches the `modIndex` of the SynthDef.
        session
            .evaluate(&acid_via_sc.replace(".fm(3.0)", ""))
            .expect("evaluate the score with the index of the SynthDef");
        let own_index = session.render_pcm(0.25).expect("render the own index");
        session
            .evaluate(acid_via_sc)
            .expect("evaluate Strudel score with inline supercollider via .scsynth()");
        assert_eq!(&*session.supercollider_preset_names(), &["bell".to_owned()]);
        let pcm_sc = session
            .render_pcm(0.25)
            .expect("render inline SC via .scsynth()");
        assert!(pcm_sc.iter().any(|s| s.abs() > 0.001));
        assert_ne!(pcm_sc, own_index);

        // Compile error in inline supercollider must reject cleanly and leave the previous score playing.
        let broken = r#"
            supercollider`
            SynthDef(\broken, { UnknownUgen.ar(220) }).add;
            `
            note("c4").scsynth("broken")
        "#;
        let err = session
            .evaluate(broken)
            .expect_err("broken inline SC must fail cleanly");
        assert!(err.to_string().contains("UnknownUgen"), "got {err}");
        assert_eq!(
            &*session.supercollider_preset_names(),
            &["bell".to_owned()],
            "failed inline SC edit must preserve previously committed SynthDefs"
        );
        let pcm_still_playing = session
            .render_pcm(0.25)
            .expect("previous score still renders");
        assert!(pcm_still_playing.iter().any(|s| s.abs() > 0.001));

        // Removing the inline supercollider block tears down active SC state cleanly.
        session
            .evaluate(r#"note("c4").s("sine")"#)
            .expect("evaluate plain Strudel score");
        assert!(
            session.supercollider_preset_names().is_empty(),
            "removing inline supercollider block must clear active SC SynthDefs"
        );

        // Existing `.osc()` path stays untouched even when an inline SC SynthDef exists.
        let osc_score = r#"
            supercollider`SynthDef(\acid, { Out.ar(0, SinOsc.ar(220) * 0.2) }).add;`
            s("acid").osc()
        "#;
        session.evaluate(osc_score).expect("evaluate .osc() score");
        let haps = session
            .query(
                rustel_fraction::Fraction::ZERO,
                rustel_fraction::Fraction::ONE,
            )
            .expect("query .osc()");
        assert_eq!(haps.len(), 1);
        assert_eq!(
            haps[0].value.get("oscport"),
            Some(&rustel_core::Value::F64(57120.0))
        );

        // Short `scd` alias (tagged template and function call) must behave identically to `supercollider`.
        let scd_alias_score = r#"
            scd`
            SynthDef(\pluck, { |out=0, freq=220, amp=0.3|
                var env = EnvGen.kr(Env.perc(0.004, 0.2), doneAction: 2);
                Out.ar(out, Pan2.ar(Saw.ar(freq) * env * amp, 0));
            }).add;
            `
            note("c3 g3 bb3 c4").s("pluck")
        "#;
        session
            .evaluate(scd_alias_score)
            .expect("evaluate Strudel score with scd`...` alias");
        assert_eq!(
            &*session.supercollider_preset_names(),
            &["pluck".to_owned()]
        );
        let pcm_scd = session.render_pcm(0.25).expect("render scd`...` alias");
        assert!(pcm_scd.iter().any(|s| s.abs() > 0.001));
        assert!(
            rustel_runtime::lint::lint(scd_alias_score, Language::Strudel, None).is_empty(),
            "scd`...` alias must lint cleanly"
        );

        // Linter must accept inline SC blocks cleanly without syntax diagnostics.
        let diags = rustel_runtime::lint::lint(acid_via_s, Language::Strudel, None);
        assert!(
            diags.is_empty(),
            "inline SC SynthDef used via .s() must not trigger lint errors: {diags:?}"
        );
    });
}

#[test]
fn balance2_env_curves_pfin_and_inline_strudel_pitch_ndef_and_collision_work() {
    on_score_thread(|| {
        // 1. Balance2 + Env.new curves + Pfin (value stream and event pattern).
        render_scd(
            r#"
            SynthDef(\curved, { |out=0, freq=220, amp=0.3|
                var env = EnvGen.kr(
                    Env.new([0, 1, 0.3, 0], [0.01, 0.08, 0.2], [\lin, -4, \sin]),
                    doneAction: 2
                );
                var sig = SinOsc.ar(freq) * env * amp;
                Out.ar(out, Balance2.ar(sig, sig * 0.8, 0.25, 1.0));
            }).add;
            Pfin(4, Pbind(
                \instrument, \curved,
                \degree, Pn(Pfin(2, Pseq([0, 4, 7], inf)), inf),
                \dur, 0.25,
                \sustain, 0.18
            )).play;
            "#,
        );

        // 2. Inline Strudel `scd` respects exact Strudel note pitches (not 440 Hz fallback!).
        let measure_zero_crossings = |note_name: &str| -> usize {
            let mut session = Session::new().expect("session");
            session.set_direct_diagnostic_logging(false);
            let score = format!(
                r#"
                scd`
                SynthDef(\pureTone, {{ |out=0, freq=440, amp=0.4|
                    Out.ar(out, Pan2.ar(SinOsc.ar(freq) * amp, 0));
                }}).add;
                `
                note("{note_name}").s("pureTone")
                "#
            );
            session.evaluate(&score).expect("evaluate pureTone");
            let pcm = session.render_pcm(0.25).expect("render pureTone");
            // Count positive-going zero crossings on left channel (even indices).
            let mut crossings = 0usize;
            let mut prev = 0.0f32;
            for &sample in pcm.iter().step_by(2) {
                if prev <= 0.0 && sample > 0.0 {
                    crossings += 1;
                }
                prev = sample;
            }
            crossings
        };
        let zc_c2 = measure_zero_crossings("c2"); // ~65.4 Hz -> ~32 cycles in 0.5s
        let zc_c4 = measure_zero_crossings("c4"); // ~261.6 Hz -> ~130 cycles in 0.5s
        assert!(
            zc_c2 > 5 && zc_c4 > zc_c2 * 3,
            "expected c4 (~261.6 Hz) to be ~4x higher pitch than c2 (~65.4 Hz), got zc_c2={zc_c2}, zc_c4={zc_c4}"
        );

        // 3. Inline `Ndef(...).play` inside `scd` renders audio alongside Strudel and tears down on removal.
        let mut session = Session::new().expect("session");
        session.set_direct_diagnostic_logging(false);
        let with_ndef = r#"
            const drive = 1.8
            scd`
            Ndef(\drone, { SinOsc.ar([110, 111]) * 0.25 }).play;
            SynthDef(\acid, { |out=0, freq=110, amp=0.25, cutoff=1200, hpf=80|
                var env = EnvGen.kr(Env.perc(0.004, 0.2), doneAction: 2);
                var sig = HPF.ar(RLPF.ar(Saw.ar(freq), cutoff, 0.25), hpf);
                Out.ar(out, Pan2.ar((sig * ${drive}).tanh * env * amp, 0));
            }).add;
            `
            note("c2 eb2").s("acid").lpf(1400).hpf(90)
        "#;
        session
            .evaluate(with_ndef)
            .expect("evaluate Strudel with inline Ndef + interpolated scd");
        assert!(session.has_supercollider_persistent());
        let pcm_ndef = session.render_pcm(0.25).expect("render inline Ndef");
        assert!(pcm_ndef.iter().any(|s| s.abs() > 0.05));

        // Removing the `scd` block clears persistent Ndef cleanly.
        session.evaluate("silence").expect("evaluate silence");
        assert!(!session.has_supercollider_persistent());
        let pcm_silent = session.render_pcm(0.1).expect("render silence");
        assert!(
            pcm_silent.iter().all(|s| s.abs() < 1e-5),
            "removing inline Ndef block must produce clean silence"
        );

        // 4. Name collision: `.s("sawtooth")` keeps built-in Strudel sawtooth, while `.scsynth("sawtooth")` selects SC SynthDef.
        let collision_score = r#"
            scd`
            SynthDef(\sawtooth, { |out=0, freq=440, amp=0.3|
                Out.ar(out, Pan2.ar(SinOsc.ar(freq * 2) * amp, 0));
            }).add;
            `
            stack(note("c3").s("sawtooth").gain(0.2), note("c3").scsynth("sawtooth"))
        "#;
        session
            .evaluate(collision_score)
            .expect("evaluate collision score");
        let pcm_col = session.render_pcm(0.1).expect("render collision score");
        assert!(pcm_col.iter().any(|s| s.abs() > 0.01));
    });
}

#[cfg(feature = "device-audio")]
#[test]
fn live_producer_preserves_distinct_supercollider_insert_chains() {
    on_score_thread(|| {
        let mut session = Session::new().expect("session");
        session.set_direct_diagnostic_logging(false);
        let src = r#"
            SynthDef(\kick, { |out=0, amp=0.5|
                var env = EnvGen.kr(Env.perc(0.002, 0.25), doneAction: 2);
                Out.ar(out, Pan2.ar(SinOsc.ar(XLine.kr(180, 48, 0.05)) * env * amp, 0));
            }).add;
            SynthDef(\lead, { |out=0, freq=220, amp=0.3|
                var env = EnvGen.kr(Env.perc(0.005, 0.2), doneAction: 2);
                Out.ar(out, Pan2.ar(Saw.ar(freq) * env * amp, 0));
            }).add;
            Ndef(\sub, { SinOsc.ar(55) ! 2 * 0.15 }).play;
            Pdef(\kit, Ppar([
                Pbind(\instrument, \kick, \dur, 0.5, \amp, 0.5),
                Pbind(\instrument, \lead, \degree, Pseq([0, 2, 4], inf), \dur, 0.25, \amp, 0.3)
            ])).play;
        "#;
        session
            .evaluate_as(src, Language::SuperCollider)
            .expect("evaluate multi-synth scd");
        let mut producer =
            rustel_runtime::LiveFileProducer::unwatched(std::time::Duration::from_millis(25))
                .expect("live producer");
        let mut events = Vec::new();
        producer
            .step(
                &mut session,
                std::time::Duration::ZERO,
                0.0,
                48_000,
                |_, _, _| {},
                |ev| {
                    events.push(ev);
                    true
                },
            )
            .expect("step live producer");
        assert!(
            !events.is_empty(),
            "live producer must emit SuperCollider events"
        );
        let mut chains = std::collections::HashSet::new();
        for ev in &events {
            let chain = ev
                .controls
                .insert_chain
                .expect("every live SuperCollider event must preserve its dedicated insert_chain");
            chains.insert(chain);
        }
        assert!(
            chains.len() >= 3,
            "kick, lead, and Ndef(sub) must occupy at least 3 distinct live insert chains, got {:?}",
            chains
        );
    });
}

#[test]
fn ugen_selectx_finite_pbind_and_64voice_mix_work() {
    on_score_thread(|| {
        let src = r#"
            SynthDef(\synth_a, { |out=0, freq=220, amp=0.25, dur=0.35, morph=0.5, pan=0|
                var env = EnvGen.kr(Env.perc(0.01, 1.0, 1, -4), 1, 1, 0, dur, doneAction: 2);
                var fb = SinOscFB.ar(freq, SinOsc.kr(2).unipolar(1.2));
                var kl = Klang.ar(`[[1, 2, 3], [0.5, 0.3, 0.2], [0, 0, 0]], freq, 0);
                var nz = (GrayNoise.ar(0.04) + ClipNoise.ar(0.02)) * Gate.ar(1, LFPulse.kr(8));
                var mix = SelectX.ar(morph.lagud(0.02, 0.1), [fb, kl, Saw.ar(freq)]);
                var filt = MoogLadder.ar(mix + nz, freq.explin(50, 2000, 400, 3600), 0.45);
                var eq = BHiShelf.ar(BLowShelf.ar(filt, 160, 1, 3), 4200, 1, -2);
                var shifted = FreqShift.ar(eq, SinOsc.kr(0.5).bipolar(6));
                var shaped = MulAdd.ar(shifted, env * amp, 0);
                Out.ar(out, Pan2.ar(FreeVerb.ar(shaped, 0.3, 0.7, 0.4), pan));
            }).add;
            Pbind(
                \instrument, \synth_a,
                \degree, Pseq(#[0, 2, 4, 7], inf),
                \morph, Pseq([0.0, 0.7, 1.4, 2.0], inf),
                \dur, 0.25,
                \amp, 0.25
            ).play;
        "#;
        let pcm = render_scd(src);
        assert!(pcm.iter().any(|s| s.abs() > 0.01));

        // 2. Mix.fill(64, ...) runs all 64 voices cleanly (not clamped to 32) and >256 returns an error.
        let mix64 = r#"{ Mix.fill(64, { |i| RLPF.ar(Saw.ar(110 + (i * 7.5), 0.015), 400 + (i * 40), 0.2) }) ! 2 }.play;"#;
        let pcm64 = render_scd(mix64);
        assert!(pcm64.iter().any(|s| s.abs() > 0.02));
        let mut s = Session::new().expect("session");
        s.set_direct_diagnostic_logging(false);
        let err = s
            .evaluate_as(
                r#"{ Mix.fill(300, { |i| SinOsc.ar(110 + i, 0, 0.002) }) ! 2 }.play;"#,
                Language::SuperCollider,
            )
            .expect_err(
                "Mix.fill above MAX_DUP_VOICES must return a diagnostic instead of silently clamping",
            );
        assert!(
            err.to_string().contains("supercollider:"),
            "expected supercollider diagnostic, got {err}"
        );

        // 3. Finite Pbind (`Pseq([0, 2, 4, 7], 2)`) plays its 8 notes and goes silent afterwards.
        let finite_src = r#"
            SynthDef(\ping, { |out=0, freq=440, amp=0.3|
                var env = EnvGen.kr(Env.perc(0.005, 0.12), doneAction: 2);
                Out.ar(out, Pan2.ar(SinOsc.ar(freq) * env * amp, 0));
            }).add;
            Pbind(\instrument, \ping, \degree, Pseq([0, 2, 4, 7], 2), \dur, 0.25, \amp, 0.3).play;
        "#;
        s.evaluate_as(finite_src, Language::SuperCollider)
            .expect("evaluate finite pbind");
        // Default SC TempoClock is 60 BPM (1 beat/sec): 8 notes * 0.25s = 2.0s.
        let pcm_finite = s.render_pcm(3.0).expect("render 3s");
        let tail_start = pcm_finite.len() * 3 / 4; // 2.25s..3.0s
        let first_half_pk = pcm_finite[..tail_start]
            .iter()
            .fold(0.0_f32, |a, b| a.max(b.abs()));
        let tail_pk = pcm_finite[tail_start..]
            .iter()
            .fold(0.0_f32, |a, b| a.max(b.abs()));
        assert!(
            first_half_pk > 0.05,
            "finite Pbind should sound during first 2s, got peak={first_half_pk}"
        );
        assert!(
            tail_pk < 1e-4,
            "finite Pbind must stop cleanly after exhausting stream, got tail_pk={tail_pk}"
        );
    });
}

#[test]
fn inline_strudel_multiblock_combinators_and_teardown_work() {
    on_score_thread(|| {
        let mut session = Session::new().expect("session");
        session.set_direct_diagnostic_logging(false);

        // Multiple `scd` / `supercollider` blocks without trailing semicolons + `${...}` interpolation
        // + Strudel combinators (.jux, .off, .lpf, .lpq, .pan, .room, .delay, .distort -> drive) + Ndef.
        let src = r#"
            const ratio = 2.01
            scd`
            SynthDef(\acid, { |out=0, freq=110, amp=0.3, cutoff=1200, rq=0.25, drive=1.5, pan=0|
                var env = EnvGen.kr(Env.perc(0.005, 0.22), doneAction: 2);
                var sig = RLPF.ar(Saw.ar(freq), cutoff, rq);
                Out.ar(out, Pan2.ar((sig * drive).tanh * env * amp, pan));
            }).add
            `
            supercollider`
            SynthDef(\chime, { |out=0, freq=440, amp=0.2, fm=1.5, pan=0|
                var env = EnvGen.kr(Env.perc(0.004, 0.35), doneAction: 2);
                var mod = SinOsc.ar(freq * ${ratio}) * freq * fm;
                Out.ar(out, Pan2.ar(SinOsc.ar(freq + mod) * env * amp, pan));
            }).add
            Ndef(\drone, { SinOsc.ar(55) * 0.15 ! 2 }).play
            `
            stack(
                note("c2 eb2 f2 g2").s("acid").lpf(1600).lpq(4).distort(2.2).jux(rev),
                note("c5 g4").s("chime").fm(2.5).off(0.25, x => x.add(7)).room(0.3).delay(0.2)
            )
        "#;
        session
            .evaluate_as(src, Language::Strudel)
            .expect("evaluate multi-block inline scd without trailing semicolons");
        let pcm = session.render_pcm(1.0).expect("render inline scd");
        let peak = pcm.iter().fold(0.0_f32, |a, b| a.max(b.abs()));
        assert!(
            peak > 0.05,
            "multi-block inline scd should render audible stereo PCM, got peak={peak}"
        );

        // Removing all `scd` blocks from a Strudel score tears down old SynthDefs and Ndefs.
        session
            .evaluate_as(r#"silence"#, Language::Strudel)
            .expect("evaluate silence without scd");
        let silent_pcm = session.render_pcm(0.5).expect("render silence");
        let silent_peak = silent_pcm.iter().fold(0.0_f32, |a, b| a.max(b.abs()));
        assert!(
            silent_peak < 1e-4,
            "removing scd blocks must silence previous inline Ndef drone, got peak={silent_peak}"
        );
    });
}

/// What an inline block plays is a part of the score: a query and a render
/// have it, beside the lanes and also when the block is the whole score. The
/// callback of the lane still answers.
#[test]
fn a_query_and_a_render_have_what_an_inline_block_plays() {
    on_score_thread(|| {
        let mut session = Session::new().expect("session");
        session.set_direct_diagnostic_logging(false);
        let lane = "$: note(\"c4 e4\").fmap(v => ({ ...v, gain: 0 }))";
        for block in [
            r"scd`ProxySpace.push(s); ~pad = { SinOsc.ar(110, 0, 0.5) }; ~pad.play;`",
            r"scd`Pbind(\degree, Pseq([0, 4], inf), \dur, 2).play;`",
        ] {
            for (score, lane_notes) in [
                (format!("{block}\n{lane}"), 2),
                (format!("$: {block}\n{lane}"), 2),
                (block.to_owned(), 0),
            ] {
                session.evaluate(&score).expect("evaluate");
                let haps = session.query(Fraction::ZERO, Fraction::ONE).expect("query");
                let (played, notes): (Vec<_>, Vec<_>) = haps
                    .iter()
                    .partition(|hap| hap.value.get("sc_synth").is_some());
                assert!(!played.is_empty(), "{score}");
                assert_eq!(notes.len(), lane_notes, "{score}");
                let pcm = session.render_pcm(0.5).expect("render");
                assert!(pcm.iter().any(|sample| sample.abs() > 0.05), "{score}");
            }
        }
    });
}

#[test]
fn bus_group_fx_chain_with_pdef_and_duty_renders_audible_audio() {
    on_score_thread(|| {
        let src = r#"
            ~fxBus = Bus.audio(s, 2);
            ~srcGroup = Group.head(s);
            ~fxGroup = Group.after(~srcGroup);
            SynthDef(\dubFx, { |inBus=0, out=0|
                var dry = In.ar(inBus, 2);
                var wet = CombC.ar(dry, 0.5, [0.18, 0.24], 1.2) * 0.4;
                Out.ar(out, dry + wet);
            }).add;
            SynthDef(\modular, { |out=0, amp=0.22|
                var durs = Dseq([0.125, 0.25], inf);
                var freq = Duty.kr(durs, 0, (Dseq([0, 3, 7, 10], inf) + 55).midicps);
                var trig = TDuty.kr(durs, 0, 1);
                var env = Decay2.kr(trig, 0.005, 0.18);
                Out.ar(out, RLPF.ar(Saw.ar(freq), 1600, 0.3) * env * amp ! 2);
            }).add;
            SynthDef(\chords, { |out=0, freq=220, amp=0.18|
                var env = EnvGen.kr(Env.perc(0.01, 0.3), doneAction: 2);
                Out.ar(out, Pan2.ar(SinOsc.ar(freq) * env * amp, 0));
            }).add;
            Synth.tail(~fxGroup, \dubFx, [\inBus, ~fxBus.index, \out, 0]);
            Synth.head(~srcGroup, \modular, [\out, ~fxBus.index, \amp, 0.22]);
            Pdef(\stab, Pbind(\instrument, \chords, \out, ~fxBus.index, \degree, Pseq([[0, 2, 4], \rest], inf), \dur, 0.5, \amp, 0.18)).play;
        "#;
        let pcm = render_scd(src);
        let peak = pcm.iter().fold(0.0_f32, |a, b| a.max(b.abs()));
        assert!(
            peak > 0.08,
            "Bus.audio + Group + Synth.tail FX + Synth.head Duty + Pdef chords must render loud audio, got peak={peak}"
        );
    });
}

#[test]
fn live_reeval_and_auto_eval_keep_ndef_and_pdef_continuous_without_dropout() {
    on_score_thread(|| {
        let mut session = Session::new().expect("session");
        session.set_direct_diagnostic_logging(false);
        let score_a = r#"
            SynthDef(\pluck, { |out=0, freq=220, amp=0.25, pan=0|
                var env = EnvGen.kr(Env.perc(0.005, 0.18), doneAction: 2);
                Out.ar(out, Pan2.ar(Saw.ar(freq) * env * amp, pan));
            }).add;
            Ndef(\pad, {
                RLPF.ar(Saw.ar([110, 110.5]), 900, 0.35) * 0.25
            }).play;
            Pdef(\groove, Pbind(
                \instrument, \pluck,
                \degree, Pseq([0, 2, 4, 7], inf),
                \pan, Pfunc #{ 0.6.rand2 },
                \dur, 0.25
            )).play;
        "#;
        session
            .evaluate_as(score_a, Language::SuperCollider)
            .expect("initial scd evaluate");

        // Live reload with a Pdef edit (Ndef unchanged): keep TakeoverCut::None.
        let score_b = score_a.replace("Pseq([0, 2, 4, 7], inf)", "Pseq([0, 3, 5, 7], inf)");
        session
            .reload_continuous_at(&score_b, Language::SuperCollider, 1.0)
            .expect("live reload with unchanged Ndef");
        let (_, cut_b) = session
            .take_requery_takeover()
            .expect("live reload must arm takeover");
        assert_eq!(
            cut_b,
            rustel_runtime::TakeoverCut::None,
            "live auto-eval of .scd with Ndef must not force TakeoverCut::AtFlip"
        );

        // Live reload with a modified Ndef: keep TakeoverCut::None.
        let score_c = score_b.replace("900, 0.35", "1800, 0.25");
        session
            .reload_continuous_at(&score_c, Language::SuperCollider, 2.0)
            .expect("live reload with modified Ndef");
        let (_, cut_c) = session
            .take_requery_takeover()
            .expect("live reload must arm takeover");
        assert_eq!(
            cut_c,
            rustel_runtime::TakeoverCut::None,
            "live auto-eval modifying an Ndef must crossfade without AtFlip silence"
        );

        // Gibberish typed mid-performance must be rejected while preserving the last good score.
        let bad = score_c.replace(
            "Pfunc #{ 0.6.rand2 }",
            "Pfunc #{ 0.7.raqwdwqdl qwldk lqwkd }",
        );
        let bad_err = session
            .reload_continuous_at(&bad, Language::SuperCollider, 2.5)
            .expect_err("gibberish inside Pfunc must be rejected during auto-eval");
        assert!(
            bad_err.to_string().contains("supercollider:"),
            "expected supercollider diagnostic, got {bad_err}"
        );

        // Audio must still render continuously after the failed auto-eval.
        let pcm = session.render_pcm(0.5).expect("render after failed reload");
        let peak = pcm.iter().fold(0.0_f32, |a, b| a.max(b.abs()));
        assert!(
            peak > 0.05,
            "last-good .scd score must keep playing after rejected gibberish edit, got peak={peak}"
        );
    });
}

#[test]
fn sustain_legato_gate_release_linpan2_and_localbuf_clear_work() {
    on_score_thread(|| {
        let make_score = |sus: f64| {
            format!(
                r#"
                SynthDef(\hold, {{ |out=0, freq=220, gate=1, amp=0.3|
                    var env = EnvGen.kr(Env.adsr(0.005, 0.05, 0.8, 0.02), gate, doneAction: 2);
                    Out.ar(out, Pan2.ar(SinOsc.ar(freq) * env * amp, 0));
                }}).add;
                Pbind(\instrument, \hold, \freq, 220, \dur, 2.0, \sustain, {sus}).play;
                "#
            )
        };
        let render_mid_rms = |src: &str| -> f32 {
            let mut session = Session::new().expect("session");
            session.set_direct_diagnostic_logging(false);
            session
                .evaluate_as(src, Language::SuperCollider)
                .expect("eval sustain score");
            let pcm = session.render_pcm(1.0).expect("render sustain score");
            // Stereo interleaved at 48 kHz: [0.3s .. 0.7s] = samples [28_800 .. 67_200]
            let slice = &pcm[28_800..67_200.min(pcm.len())];
            (slice.iter().map(|&s| s * s).sum::<f32>() / slice.len().max(1) as f32).sqrt()
        };
        let short_mid = render_mid_rms(&make_score(0.05));
        let long_mid = render_mid_rms(&make_score(0.8));
        assert!(
            short_mid < 1e-4,
            "sustain=0.05 must release Env.adsr gate well before 0.3s, got mid_rms={short_mid}"
        );
        assert!(
            long_mid > 0.03,
            "sustain=0.8 must hold Env.adsr gate audibly through 0.3..0.7s, got mid_rms={long_mid}"
        );

        let extra = r#"
            {
                var b = LocalBuf(24000, 1).clear;
                var src = Decay2.ar(Impulse.ar(4), 0.002, 0.08) * SinOsc.ar(440) * 0.3;
                LinPan2.ar(src + (BufDelayL.ar(b, src, 0.12) * 0.5), -1.0)
            }.play;
        "#;
        let pcm = render_scd(extra);
        let l_peak = pcm.iter().step_by(2).fold(0.0f32, |m, &s| m.max(s.abs()));
        let r_peak = pcm
            .iter()
            .skip(1)
            .step_by(2)
            .fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(
            l_peak > 0.05 && r_peak < 1e-4,
            "LinPan2(-1.0) + LocalBuf.clear + BufDelayL must pan hard left, L={l_peak} R={r_peak}"
        );
    });
}

#[test]
fn inline_scd_escaped_backtick_klank_and_pbind_multichannel_work() {
    on_score_thread(|| {
        let strudel_src = r#"
scd`
SynthDef(\kbell, { |out=0, freq=220, amp=0.3, pan=0|
    var exc = WhiteNoise.ar * Env.perc(0.0005, 0.006).ar;
    var sig = Klank.ar(\`[[1, 2.02, 3.05], [0.5, 0.3, 0.2], [0.4, 0.3, 0.2]], exc, freq);
    var env = Env.perc(0.001, 0.35).kr(2);
    Out.ar(out, Pan2.ar(sig * env * amp, pan));
}).add;
`
note("c4 e4 g4 c5").s("kbell").gain(0.8)
"#;
        let diags = rustel_runtime::lint::lint(strudel_src, Language::Strudel, None);
        assert!(
            diags.is_empty(),
            "inline scd with escaped backtick Klank ref must lint cleanly, got {diags:?}"
        );
        let mut session = Session::new().expect("session");
        session
            .evaluate_as(strudel_src, Language::Strudel)
            .expect("eval inline scd with escaped backtick Klank");
        let pcm = session.render_pcm(1.0).expect("render inline scd klank");
        let peak = pcm.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(
            peak > 0.02 && pcm.iter().all(|s| s.is_finite()),
            "inline scd Klank with escaped backtick must render audio, peak={peak}"
        );

        let stereo_pbind = r#"
            SynthDef(\ping, { |out=0, freq=220, amp=0.25, pan=0|
                var sig = SinOsc.ar(freq) * Env.perc(0.002, 0.12).ar(2) * amp;
                Out.ar(out, Pan2.ar(sig, pan));
            }).add;
            Pbind(\instrument, \ping, \degree, Pseq([[0, 7]], inf), \pan, [-1.0, 1.0], \dur, 0.5).play;
        "#;
        let pcm2 = render_scd(stereo_pbind);
        let l_rms = (pcm2.iter().step_by(2).map(|&s| s * s).sum::<f32>()
            / (pcm2.len() / 2).max(1) as f32)
            .sqrt();
        let r_rms = (pcm2.iter().skip(1).step_by(2).map(|&s| s * s).sum::<f32>()
            / (pcm2.len() / 2).max(1) as f32)
            .sqrt();
        assert!(
            l_rms > 0.01 && r_rms > 0.01 && (l_rms / r_rms - 1.0).abs() < 0.25,
            "Pbind multichannel \\pan [-1, 1] must balance L and R, l_rms={l_rms} r_rms={r_rms}"
        );
    });
}

/// Checks that a synth of a pattern plays with the level 0.5 when it reads its level by `level`.
fn assert_level_heard(score: &str, level: &str, keys: &str) {
    let play = |score: &str, level: &str, keys: &str| {
        render_scd(&format!(
            "{score} SynthDef(\\v, {{ Out.ar(0, SinOsc.ar(220) * {level} * \\amount.kr(0) ! 2) }}).add;
             Pbind(\\instrument, \\v, \\amount, 1, {keys} \\dur, 0.5).play;"
        ))
    };
    let heard = play(score, level, keys);
    let expected = play("", "0.5", "");
    let differ = |(a, b): (&f32, &f32)| (a - b).abs() > 1e-4;
    assert_eq!(
        heard.iter().zip(&expected).position(differ),
        None,
        "{level}"
    );
}

#[test]
fn a_synth_of_a_pattern_hears_the_proxies_that_it_reads() {
    on_score_thread(|| {
        // `\mid` reads `\src`, and none of them plays.
        let proxies = "Ndef(\\src, { DC.kr(0.25) }); Ndef(\\mid, { DC.ar(2) * Ndef(\\src).kr });";
        assert_level_heard(proxies, "Ndef(\\mid).ar", "");
    });
}

#[test]
fn a_synth_of_a_pattern_hears_the_control_buses_that_other_synths_write() {
    on_score_thread(|| {
        let buses = "~a = Bus.control(s, 1); ~b = Bus.control(s, 1);";
        let score = format!("{buses} {{ Out.kr(~b, DC.kr(0.5)) }}.play;");
        assert_level_heard(&score, "In.kr(~b)", "");
        assert_level_heard(&score, "In.kr(\\bus.kr(0))", "\\bus, ~b,");
    });
}
