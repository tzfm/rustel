//! Allocation tripwire proving the native SuperCollider audio callback path
//! performs no heap allocations and no frees.
#![cfg(feature = "supercollider")]

use rustel_audio::tripwire::{self, TripwireAlloc, Violations};
use rustel_supercollider::ScVoiceEngine;

#[global_allocator]
static A: TripwireAlloc = TripwireAlloc;

#[test]
fn supercollider_dsp_engine_audio_callback_performs_zero_allocations_or_frees() {
    let compiled = rustel_supercollider::compile(
        r#"
        ~buf = Buffer.sine1(s, [1, 0.5, 0.25]);
        ~fxBus = Bus.audio(s, 2);
        SynthDef(\full, { |freq = 220, cutoff = 1600, amp = 0.3|
            var osc = VarSaw.ar(freq, 0, 0.3) + PMOsc.ar(freq, freq * 1.5, 1.2) * 0.3 + Osc.ar(~buf, freq) * 0.2;
            var filt = MoogFF.ar(osc, cutoff, 2.0);
            var plucked = Pluck.ar(WhiteNoise.ar(0.2), Impulse.kr(4), 0.1, 220.reciprocal, 1.5, 0.4);
            var comb = CombL.ar(filt + plucked * 0.2, 0.2, 0.03, 0.4);
            var wet = FreeVerb.ar(comb, 0.3, 0.7, 0.4);
            var env = EnvGen.kr(Env.perc(0.005, 0.05), doneAction: 2);
            Out.ar(0, Pan2.ar(LeakDC.ar(wet) * env * amp, 0));
        }).add;
        Pbind(\instrument, \full, \midinote, Pseq([48, 55, 60], inf), \dur, 0.25).play;
        "#,
    )
    .expect("compile full DSP graph");

    let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
    let mut left = [0.0f32; 128];
    let mut right = [0.0f32; 128];

    // Also verify persistent node + Ndef fadeTime crossfade completion performs no alloc/free.
    let ndef_prog = rustel_supercollider::compile(
        r#"
        Ndef(\pad, { MoogFF.ar(Saw.ar([110, 110.5]), 900, 1.8) * 0.2 });
        Ndef(\pad).fadeTime = 0.005;
        Ndef(\pad)[1] = \filter -> { |in| AllpassL.ar(in, 0.1, 0.02, 0.3) };
        Ndef(\pad).play;
        "#,
    )
    .expect("compile ndef");
    let mut spec = ndef_prog.programs[0].clone();
    let prev = spec.persistent_nodes[0].graph.clone();
    spec.persistent_nodes[0].previous_graph = Some(prev);
    let mut ndef_engine = ScVoiceEngine::new(&spec, 48_000.0);

    // The engine of a voice that reads a proxy runs a copy of the proxy.
    let fed_prog = rustel_supercollider::compile(
        r#"
        Ndef(\lfo, { SinOsc.ar(3).range(0.5, 1) });
        SynthDef(\fed, { Out.ar(0, Saw.ar(220) * Ndef(\lfo).ar ! 2) }).add;
        Pbind(\instrument, \fed, \dur, 0.25).play;
        "#,
    )
    .expect("compile a voice that reads a proxy");
    let mut fed_engine = ScVoiceEngine::new(&fed_prog.programs[0], 48_000.0);

    let before = Violations::capture();
    let peak = tripwire::audio_scope(|| {
        engine.queue_param(0, 2200.0);
        engine.trigger_note(60.0, 0.7, 2400, true);
        engine.trigger_note(67.0, 0.5, 2400, true);
        fed_engine.trigger_note(60.0, 0.5, 2400, true);
        let mut max_sample = 0.0f32;
        for _ in 0..32 {
            left.fill(0.0);
            right.fill(0.0);
            engine.process_block(&mut left, &mut right);
            ndef_engine.process_block(&mut left, &mut right);
            fed_engine.process_block(&mut left, &mut right);
            for &s in &left {
                max_sample = max_sample.max(s.abs());
            }
        }
        engine.cut_notes();
        engine.reset();
        ndef_engine.stop_persistent();
        ndef_engine.resume_persistent();
        ndef_engine.reset();
        max_sample
    });
    let delta = Violations::capture().since(before);
    assert!(
        delta.clean(),
        "SuperCollider audio callback allocated or freed heap memory: {delta:?}"
    );
    assert!(
        peak > 0.01 && peak.is_finite(),
        "expected audio, peak={peak}"
    );
}
