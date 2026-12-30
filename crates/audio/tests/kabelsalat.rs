//! Native worklet rendering across voice timing, FX ordering and pool reuse.

use rustel_audio::{
    Envelope, FilterControls, FxStage, KabelControls, OnsetEvent, OscillatorControls,
    ScalarBackend, render_pcm, rustel_kabel::Program,
};

const RATE: u32 = 48_000;

fn stereo(signal: &str) -> Program {
    Program::from_json(&format!(
        r#"{{"nodes":[{signal},{{"type":"n","value":0}},{{"type":"n","value":1}},{{"type":"output","inputs":[0,1]}},{{"type":"output","inputs":[0,2]}}]}}"#
    ))
    .expect("the program is valid")
}

fn worklet(program: Program, start: u64, gate_end: u64, end: u64) -> KabelControls {
    KabelControls {
        program: std::sync::Arc::new(program),
        start_secs: start as f64 / f64::from(RATE),
        gate_end_secs: gate_end as f64 / f64::from(RATE),
        end_secs: end as f64 / f64::from(RATE),
    }
}

fn event(program: Program, start: u64, end: u64, gain: f32) -> OnsetEvent {
    OnsetEvent::new(start, 440.0, gain, 0.001).with_controls(OscillatorControls {
        kabel: Some(worklet(program, start, start + 48, end)),
        envelope: Envelope {
            attack_secs: 0.0,
            decay_secs: 0.0,
            sustain: 1.0,
            release_secs: 0.0,
        },
        ..OscillatorControls::default()
    })
}

/// Renders `frames` of a file with `preroll` frames before it, each onset
/// that much later. The times of a worklet stay in the time of the file.
fn render_after(preroll: u64, frames: usize, events: &[OnsetEvent]) -> Vec<f32> {
    let mut backend = ScalarBackend::new();
    backend.set_preroll(preroll);
    let events: Vec<_> = events
        .iter()
        .cloned()
        .map(|mut event| {
            event.onset_frame += preroll;
            event
        })
        .collect();
    let pcm = render_pcm(&mut backend, RATE, frames + preroll as usize, &events).expect("render");
    pcm[preroll as usize * 2..].to_vec()
}

fn stage(kabel: KabelControls, gain: f32) -> FxStage {
    FxStage {
        kabel: Some(kabel),
        stretch: None,
        transient: None,
        gain,
        filters: FilterControls::default(),
        vowel: None,
        coarse: None,
        crush: None,
        shape: None,
        distort: None,
        tremolo: None,
        compressor: None,
        pan_x: None,
        phaser: None,
        delay: None,
        dry: 1.0,
        room: None,
    }
}

#[test]
fn generated_stereo_uses_native_gain_and_outlives_source_envelope() {
    let graph = stereo(r#"{"type":"n","value":1}"#);
    for gain in [0.0, 0.25, 0.75] {
        let mut backend = ScalarBackend::new();
        let pcm = render_pcm(&mut backend, RATE, 512, &[event(graph, 0, 256, gain)]).unwrap();
        assert!(
            pcm[..512]
                .iter()
                .all(|sample| (*sample - gain).abs() < 1e-6)
        );
        assert!(pcm[512..].iter().all(|sample| *sample == 0.0));
        assert_eq!(backend.missing_kabel_events(), 0);
    }
}

#[test]
fn start_and_gate_follow_absolute_render_quanta() {
    let graph = stereo(r#"{"type":"gate"}"#);
    let mut onset = event(graph, 1, 512, 1.0);
    onset.controls.kabel = Some(worklet(graph, 1, 128, 512));
    let pcm = render_pcm(
        &mut ScalarBackend::new(),
        RATE,
        640,
        std::slice::from_ref(&onset),
    )
    .unwrap();
    assert!(pcm[..256].iter().all(|sample| *sample == 0.0));
    assert!(
        pcm[256..512]
            .iter()
            .all(|sample| (*sample - 1.0).abs() < 1e-6)
    );
    assert!(pcm[512..].iter().all(|sample| *sample == 0.0));
    // A pre-roll of 256 frames gives the same samples.
    assert!(render_after(256, 640, &[onset]) == pcm);
}

#[test]
fn fx_worklet_precedes_stage_gain_and_main_worklet_receives_the_result() {
    let constant = stereo(r#"{"type":"n","value":1}"#);
    let passthrough = stereo(r#"{"type":"audioin"}"#);
    let mut onset = event(passthrough, 0, 256, 0.5);
    onset.controls.fx_stages[0] = Some(stage(worklet(constant, 0, 48, 256), 0.25));
    let pcm = render_pcm(
        &mut ScalarBackend::new(),
        RATE,
        256,
        std::slice::from_ref(&onset),
    )
    .unwrap();
    assert!(pcm.iter().all(|sample| (*sample - 0.125).abs() < 1e-6));
    // A pre-roll of 256 frames gives the same samples.
    assert!(render_after(256, 256, &[onset]) == pcm);
}

#[test]
fn long_sequential_scores_reuse_processor_storage() {
    let constant = stereo(r#"{"type":"n","value":0.25}"#);
    let events: Vec<_> = (0..200)
        .map(|index| event(constant, index * 1024, index * 1024 + 256, 1.0))
        .collect();
    let mut backend = ScalarBackend::new();
    let pcm = render_pcm(&mut backend, RATE, 200 * 1024, &events).unwrap();
    let mut one = ScalarBackend::new();
    render_pcm(&mut one, RATE, 1024, &events[..1]).unwrap();
    // Admission runs one scheduler lookahead ahead, so a graph is prepared
    // while the previous voice still sounds: the storage tracks the peak
    // overlap inside that window - here two graphs - never one per event.
    assert!(
        backend.kabel_resident_bytes() <= 2 * one.kabel_resident_bytes(),
        "200 sequential graphs retained {} bytes against one graph's {}",
        backend.kabel_resident_bytes(),
        one.kabel_resident_bytes()
    );
    assert_eq!(backend.missing_kabel_events(), 0);
    assert!(pcm.iter().any(|sample| *sample > 0.0));
}

#[test]
fn overlapping_graphs_have_independent_state_and_mix() {
    let clock = stereo(r#"{"type":"time"}"#);
    let events = [event(clock, 0, 512, 1.0), event(clock, 128, 512, 1.0)];
    let mut backend = ScalarBackend::new();
    let pcm = render_pcm(&mut backend, RATE, 640, &events).unwrap();
    for (frame, samples) in pcm.as_chunks::<2>().0.iter().enumerate() {
        let expected = if frame >= 512 {
            0.0
        } else {
            (frame + frame.saturating_sub(128)) as f32 / RATE as f32
        };
        assert!(
            samples
                .iter()
                .all(|sample| (*sample - expected).abs() < 1e-6),
            "frame {frame}: {samples:?} != {expected}"
        );
    }
    assert_eq!(backend.missing_kabel_events(), 0);
}

fn whole_graph(program: Program, start: f64, end: f64, lane: u64) -> OnsetEvent {
    let rate = f64::from(RATE);
    let mut onset = event(program, start.ceil() as u64, end.ceil() as u64, 1.0);
    onset.duration_secs = ((end - start) / rate) as f32;
    onset.onset_lead = (start.ceil() - start) as f32;
    onset.controls.kabel_continuation = std::num::NonZeroU64::new(lane);
    let graph = onset.controls.kabel.as_mut().expect("graph onset");
    graph.start_secs = start / rate;
    graph.gate_end_secs = end / rate;
    graph.end_secs = end / rate;
    onset
}

#[test]
fn a_whole_graph_keeps_its_clock_and_delay_across_cycles() {
    let source = r#"{"nodes":[
        {"type":"time"},{"type":"n","value":0.001},{"type":"delay","inputs":[0,1]},
        {"type":"n","value":441},{"type":"sine","inputs":[3]},
        {"type":"n","value":1},{"type":"output","inputs":[2]},{"type":"output","inputs":[4,5]}
    ]}"#;
    let graph = || Program::from_json(source).unwrap();
    // First switch exactly on a block boundary, then between samples at 137 BPM.
    let cycle = 240.0 * f64::from(RATE) / 137.0;
    let end = 256.0 + 2.0 * cycle;
    let continuous = [whole_graph(graph(), 0.0, end, 1)];
    let cycles = [
        whole_graph(graph(), 0.0, 256.0, 1),
        whole_graph(graph(), 256.0, 256.0 + cycle, 1),
        // A MIDI press requeries the same score under a fresh generation.
        whole_graph(graph(), 256.0 + cycle, end, 1).with_generation(1),
    ];
    let stop = end.ceil() as usize;
    let reference = render_after(256, stop + 128, &continuous);
    assert!(reference[(stop - 1) * 2] > 0.1);
    assert!(reference[stop * 2..].iter().all(|s| *s == 0.0));
    assert!(render_after(256, stop + 128, &cycles) == reference);
}

#[test]
fn simultaneous_graphs_keep_their_clocks_when_the_order_changes() {
    let clock = stereo(r#"{"type":"time"}"#);
    let silent = stereo(r#"{"type":"n","value":0}"#);
    let events = [
        whole_graph(silent, 0.0, 256.0, 1),
        whole_graph(clock, 0.0, 256.0, 1),
        whole_graph(clock, 256.0, 512.0, 1),
        whole_graph(silent, 256.0, 512.0, 1),
    ];
    let reference = [whole_graph(clock, 0.0, 512.0, 1)];
    assert!(render_after(0, 512, &events) == render_after(0, 512, &reference));
}

#[test]
fn a_new_lane_a_gap_or_per_note_k_starts_its_own_graph() {
    let clock = stereo(r#"{"type":"time"}"#);
    for (lane, next, gap) in [(1, 2, 0), (1, 1, 16), (0, 0, 0)] {
        let start = (256 + gap) as f64;
        let events = [
            whole_graph(clock, 0.0, 256.0, lane),
            whole_graph(clock, start, start + 256.0, next),
        ];
        let pcm = render_after(0, 512 + gap, &events);
        assert!(pcm[510] > 0.0);
        assert_eq!(pcm[..512], pcm[512 + 2 * gap..]);
    }
}

#[test]
fn only_the_same_lane_inherits_a_named_delay_on_a_live_edit() {
    // The edit changes the delay input within a render block. The next
    // patch must still play every sample of the previous 96-frame tail.
    let source = r#"{"nodes":[
        {"type":"n","value":VALUE},{"type":"n","value":0.002},{"type":"n","value":"echo"},
        {"type":"delay","inputs":[0,1,2]},{"type":"output","inputs":[3]}
    ]}"#;
    let graph = |value| Program::from_json(&source.replace("VALUE", value)).unwrap();
    for lane in [1, 2] {
        let events = [
            whole_graph(graph("0.5"), 0.0, 200.5, 1),
            whole_graph(graph("0"), 200.5, 512.0, lane).with_generation(1),
        ];
        let pcm = render_after(0, 512, &events);
        let expected = if lane == 1 { 0.5 } else { 0.0 };
        for frame in 201..297 {
            assert!((pcm[frame * 2] - expected).abs() < 1e-6, "frame {frame}");
        }
        assert!(pcm[297 * 2..].iter().all(|s| s.abs() < 1e-6));
    }
}

#[test]
fn pooled_graphs_follow_a_new_sample_rate() {
    let sine = Program::from_json(
        r#"{"nodes":[{"type":"n","value":441},{"type":"sine","inputs":[0]},{"type":"n","value":0},{"type":"n","value":1},{"type":"output","inputs":[1,2]},{"type":"output","inputs":[1,3]}]}"#,
    )
    .unwrap();
    let rising = |pcm: &[f32]| {
        let frames = pcm.as_chunks::<2>().0;
        frames
            .windows(2)
            .filter(|pair| pair[0][0] < 0.0 && pair[1][0] >= 0.0)
            .count()
    };
    let mut backend = ScalarBackend::new();
    render_pcm(&mut backend, 48_000, 24_000, &[event(sine, 0, 24_000, 1.0)]).unwrap();
    let pcm = render_pcm(&mut backend, 44_100, 22_050, &[event(sine, 0, 24_000, 1.0)]).unwrap();
    // 441 Hz rises through zero 220 times in half a second.
    assert_eq!(rising(&pcm), 220);
}

#[test]
fn offline_render_reports_processor_capacity_instead_of_silent_notes() {
    let constant = stereo(r#"{"type":"n","value":1}"#);
    let events = vec![event(constant, 0, 256, 1.0); rustel_audio::MAX_KABEL_GRAPHS + 1];
    let error = render_pcm(&mut ScalarBackend::new(), RATE, 512, &events).unwrap_err();
    assert!(error.contains("128-graph"), "{error}");
}
