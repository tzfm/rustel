//! Studio end-to-end verification for the native SuperCollider frontend and Post Window.

#[global_allocator]
static AUDIO_CALLBACK_ALLOCATOR: rustel_audio::tripwire::TripwireAlloc =
    rustel_audio::tripwire::TripwireAlloc;

use std::time::Duration;

use crossterm::event::{KeyCode, KeyModifiers};
use rustel_studio_e2e::hermetic;

#[test]
fn studio_plays_scd_scene_and_updates_post_window() {
    let mut studio = hermetic();
    studio.chord("ctrl+e");
    let body = r#"
SynthDef(\bell, { |freq = 440, amp = 0.25, gate = 1|
    var env = EnvGen.kr(Env.perc(0.005, 0.25), gate, doneAction: 2);
    Out.ar(0, Pan2.ar(SinOsc.ar(freq) * env * amp, 0));
}).add;
"hello post".postln;
Pbind(\instrument, \bell, \degree, Pseq([0, 2, 4, 7], inf), \dur, 0.25).play;
"#;
    studio.set_score(body);
    let scene = studio.current_scene().expect("a scene");
    let scd = studio.set_directory().join(format!("{scene}.scd"));

    // Scene -> Language -> SuperCollider ('o')
    studio.press(KeyCode::F(1), KeyModifiers::NONE);
    studio.press(KeyCode::Char('s'), KeyModifiers::NONE);
    studio.press(KeyCode::Char('o'), KeyModifiers::NONE);
    assert!(scd.is_file(), "scene file should rename to .scd");

    studio.chord("ctrl+s");
    studio.pump_until(
        Duration::from_secs(6),
        "scd score plays audio and posts SynthDef output",
        |s| {
            s.studio.is_playing()
                && s.studio.master_peak() > 0.01
                && s.studio
                    .log_texts()
                    .iter()
                    .any(|line| line.contains("-> a SynthDef('bell')"))
        },
    );
    assert!(
        studio.studio.errors().is_none(),
        "unexpected studio errors: {:?}",
        studio.studio.errors()
    );
    let logs = studio.studio.log_texts();
    assert!(
        logs.iter().any(|line| line.contains("hello post")),
        "expected postln output in log: {logs:?}"
    );

    // Refused edit reports an evaluation error while playback keeps running.
    studio.set_score("SynthDef(\\broken, { SinOsc.ar(");
    studio.chord("ctrl+s");
    studio.pump_until(
        Duration::from_secs(4),
        "refused scd edit reports error while playback continues",
        |s| s.studio.is_playing() && s.studio.status().contains("refused"),
    );

    // Show Events in Visuals 1, then focus the original Strudel pane.
    studio.chord("f1");
    studio.type_text("vu");
    for _ in 0..3 {
        studio.chord("up");
    }
    studio.chord("esc");
    assert!(studio.screen().contains("hello post"));
    studio.chord("f10");
    assert_eq!(studio.current_scene_index(), 0);
    assert!(studio.screen().contains("hello post"));

    studio.chord("f8");
    studio.pump_until(Duration::from_secs(4), "playback stops", |s| {
        !s.is_playing()
    });
    assert!(!studio.screen().contains("hello post"));
}

#[test]
fn studio_plays_inline_scd_synth_in_strudel() {
    let mut studio = hermetic();
    studio.set_score(
        r#"
scd`
  SynthDef(\acid, { |freq = 220, amp = 0.25, gate = 1|
    var env = EnvGen.kr(Env.perc(0.005, 0.2), gate, doneAction: 2);
    Out.ar(0, Pan2.ar(RLPF.ar(Saw.ar(freq), 1200, 0.3) * env * amp, 0));
  }).add;
`
$: note("c3 e3 g3 b3").s("acid").gain(0.4)
"#,
    );
    studio.chord("ctrl+s");
    studio.pump_until(
        Duration::from_secs(6),
        "inline scd synth plays audio in Strudel",
        |s| s.studio.is_playing() && s.studio.master_peak() > 0.01,
    );
    assert!(
        studio.studio.errors().is_none(),
        "unexpected studio errors: {:?}",
        studio.studio.errors()
    );
}
