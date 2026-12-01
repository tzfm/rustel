//! A group update changes sounding voices on its exact frame, without a
//! click and without an allocation in the callback.

use rustel_audio::tripwire::{self, TripwireAlloc, Violations};
use rustel_audio::{
    AudioBackend, Envelope, FilterControls, FilterStages, FmControls, FmOperator, FmRoute, FmWave,
    GroupUpdate, MAX_FM_OPERATORS, MAX_FM_ROUTES, OnsetEvent, OscillatorControls, ScalarBackend,
    StaticBiquad, Waveform,
};
use std::sync::Mutex;

#[global_allocator]
static ALLOCATOR: TripwireAlloc = TripwireAlloc;
static SERIAL: Mutex<()> = Mutex::new(());
const RATE: u32 = 48_000;
/// Off the 128-frame grid, so a change rounded to a block fails.
const CHANGE: u64 = 9_637;
const FRAMES: usize = 24_000;

/// The values a note starts with.
#[derive(Clone, Copy)]
struct Start {
    gain: f32,
    filter: Option<(f32, f32, FilterStages)>,
    fm: Option<f32>,
}

const PLAIN: Start = Start {
    gain: 0.8,
    filter: None,
    fm: None,
};

fn note(group: Option<f32>, at: u64, start: Start) -> OnsetEvent {
    let mut controls = OscillatorControls {
        group,
        waveform: Waveform::Sine,
        envelope: Envelope {
            attack_secs: 0.01,
            decay_secs: 0.0,
            sustain: 1.0,
            release_secs: 0.01,
        },
        ..OscillatorControls::default()
    };
    if let Some((frequency_hz, q, stages)) = start.filter {
        controls.filters = FilterControls {
            lowpass: Some(StaticBiquad { frequency_hz, q }),
            stages,
            ..FilterControls::default()
        };
    }
    if let Some(amount) = start.fm {
        let mut operators = [None; MAX_FM_OPERATORS];
        let mut routes = [None; MAX_FM_ROUTES];
        operators[0] = Some(FmOperator {
            harmonicity: 1.0,
            waveform: FmWave::Sine,
            env: None,
            env_exponential: true,
        });
        routes[0] = Some(FmRoute {
            source: 1,
            target: 0,
            amount,
            mod_slot: Some(0),
        });
        controls.fm = Some(FmControls { operators, routes });
    }
    OnsetEvent::new(at, 220.0, start.gain, 5.0).with_controls(controls)
}

fn update(group: f32, at: u64, update: GroupUpdate) -> OnsetEvent {
    OnsetEvent::new(at, 0.0, 0.0, 0.1).with_controls(OscillatorControls {
        group: Some(group),
        group_update: Some(update),
        ..OscillatorControls::default()
    })
}

fn gain(value: f32) -> GroupUpdate {
    GroupUpdate {
        gain: Some(value),
        ..GroupUpdate::default()
    }
}

/// The left channel of `events`, rendered `block` frames at a time.
fn render(events: &[OnsetEvent], block: usize) -> Vec<f32> {
    let mut backend = ScalarBackend::prepared(RATE, 16).expect("the backend prepares");
    for event in events {
        assert!(backend.try_note_prepared(event.clone().into_prepared()));
    }
    let mut left: Vec<f32> = Vec::with_capacity(FRAMES);
    while left.len() < FRAMES {
        let frames = block.min(FRAMES - left.len());
        let mut output = vec![0.0; frames * 2];
        backend.process_block(&mut output, frames);
        left.extend(output.as_chunks::<2>().0.iter().map(|frame| frame[0]));
    }
    assert!(left.iter().all(|sample| sample.is_finite()));
    left
}

/// The sharpest bend between neighbouring samples. A click is a bend that
/// the steady sound does not have.
fn sharpest(samples: &[f32]) -> f32 {
    samples
        .windows(3)
        .map(|run| (run[2] - 2.0 * run[1] + run[0]).abs())
        .fold(0.0, f32::max)
}

#[test]
fn a_change_starts_on_its_frame_for_every_block_size() {
    let _serial = SERIAL.lock().unwrap_or_else(|held| held.into_inner());
    let steady = render(&[note(Some(1.0), 0, PLAIN)], 128);
    let events = [note(Some(1.0), 0, PLAIN), update(1.0, CHANGE, gain(0.2))];
    let changed = render(&events, 128);
    let at = CHANGE as usize;
    assert_eq!(changed[..at], steady[..at]);
    let first = (0..FRAMES).find(|&frame| changed[frame] != steady[frame]);
    assert!(
        first.is_some_and(|first| first < at + 4),
        "first change at {first:?}"
    );
    // 50 ms, after which the change is complete.
    let end = at + RATE as usize / 20;
    for frame in end..FRAMES {
        assert!((changed[frame] - steady[frame] * 0.25).abs() < 1e-5);
    }
    for block in [1, 37, 512, 4_096] {
        assert_eq!(render(&events, block), changed, "blocks of {block}");
    }
}

#[test]
fn each_kind_of_change_is_the_same_for_every_block_size() {
    let _serial = SERIAL.lock().unwrap_or_else(|held| held.into_inner());
    let start = Start {
        filter: Some((400.0, 2.0, FilterStages::Ladder)),
        fm: Some(1.0),
        ..PLAIN
    };
    let all = GroupUpdate {
        gain: Some(0.4),
        cutoff_hz: Some(4_000.0),
        resonance: Some(6.0),
        fm_index: Some(3.0),
    };
    // The second change comes in the middle of the first glide, and the last
    // pair is on one frame. The later one wins.
    let back = GroupUpdate {
        cutoff_hz: Some(-5.0),
        ..all
    };
    let events = [
        note(Some(1.0), 0, start),
        update(1.0, CHANGE, all),
        update(1.0, CHANGE + 101, back),
        update(1.0, CHANGE + 5_000, gain(0.0)),
        update(1.0, CHANGE + 5_000, gain(0.6)),
    ];
    let whole = render(&events, 128);
    let mut last_only = events.to_vec();
    last_only.remove(3);
    assert_eq!(render(&last_only, 128), whole);
    for block in [37, 512, 4_096] {
        assert_eq!(render(&events, block), whole, "blocks of {block}");
    }
}

#[test]
fn a_preview_and_the_score_do_not_change_each_other() {
    let _serial = SERIAL.lock().unwrap_or_else(|held| held.into_inner());
    for (note_epoch, update_epoch) in [(0, 1), (1, 0)] {
        let mut held = note(Some(1.0), 0, PLAIN);
        held.controls.preview_epoch = note_epoch;
        let mut change = update(1.0, CHANGE, gain(0.0));
        change.controls.preview_epoch = update_epoch;
        let alone = render(std::slice::from_ref(&held), 128);
        assert_eq!(render(&[held, change], 128), alone);
    }
}

#[test]
fn a_full_voice_pool_still_takes_an_update() {
    let _serial = SERIAL.lock().unwrap_or_else(|held| held.into_inner());
    let mut backend = ScalarBackend::prepared(RATE, 2).expect("the backend prepares");
    let mut output = [0.0; 256];
    while backend.try_note_prepared(note(Some(1.0), 0, PLAIN).into_prepared()) {
        backend.process_block(&mut output, 128);
    }
    assert!(backend.try_note_prepared(update(1.0, 0, gain(0.0)).into_prepared()));
    for _ in 0..64 {
        backend.process_block(&mut output, 128);
    }
    assert!(output.iter().all(|sample| sample.abs() < 1e-4));
}

/// The last of three updates on one frame wins, also when it equals the
/// first. An update that comes late leaves a newer note as it is.
#[test]
fn the_newest_values_win() {
    let _serial = SERIAL.lock().unwrap_or_else(|held| held.into_inner());
    let last = [note(Some(1.0), 0, PLAIN), update(1.0, CHANGE, gain(0.0))];
    let three = [
        last[0].clone(),
        last[1].clone(),
        update(1.0, CHANGE, gain(0.6)),
        update(1.0, CHANGE, gain(0.0)),
    ];
    assert_eq!(render(&three, 128), render(&last, 128));

    let mut late = ScalarBackend::prepared(RATE, 4).expect("the backend prepares");
    let mut alone = ScalarBackend::prepared(RATE, 4).expect("the backend prepares");
    let mut outputs = [vec![0.0; 2_560], vec![0.0; 2_560]];
    for backend in [&mut late, &mut alone] {
        assert!(backend.try_note_prepared(note(Some(1.0), 600, PLAIN).into_prepared()));
        backend.process_block(&mut outputs[0], 1_280);
    }
    assert!(late.try_note_prepared(update(1.0, 500, gain(0.0)).into_prepared()));
    late.process_block(&mut outputs[0], 1_280);
    alone.process_block(&mut outputs[1], 1_280);
    assert_eq!(outputs[0], outputs[1]);
}

/// A slider that moves while an update waits sets the value of the update.
/// An update from a number takes the control off the slider.
#[test]
fn a_waiting_update_takes_the_last_move_of_its_slider() {
    let _serial = SERIAL.lock().unwrap_or_else(|held| held.into_inner());
    const SLIDER: u64 = 7;
    let bound = |mut event: OnsetEvent| {
        event.controls.live_controls[0] = SLIDER;
        event
    };
    let level = |step: OnsetEvent, moves: &[(usize, f32)]| {
        let mut backend = ScalarBackend::prepared(RATE, 16).expect("the backend prepares");
        for event in [bound(note(Some(1.0), 0, PLAIN)), step] {
            assert!(backend.try_note_prepared(event.into_prepared()));
        }
        let mut output = vec![0.0; 512];
        let mut peak = 0.0f32;
        for block in 0..80 {
            if let Some((_, value)) = moves.iter().find(|(at, _)| *at == block) {
                backend.set_live_control(rustel_audio::live_control::LiveControlUpdate {
                    binding: SLIDER,
                    value: *value,
                    smooth: false,
                });
            }
            backend.process_block(&mut output, 256);
            if block >= 70 {
                peak = output.iter().fold(peak, |peak, at| peak.max(at.abs()));
            }
        }
        peak
    };
    let near = |found: f32, gain: f32| {
        let steady = level(update(2.0, CHANGE, GroupUpdate::default()), &[(0, 0.8)]);
        assert!(
            (found - steady * gain / 0.8).abs() < 1e-3,
            "{found} is not a gain of {gain}"
        );
    };
    // `CHANGE` is in block 37.
    near(
        level(bound(update(1.0, CHANGE, gain(0.8))), &[(10, 0.2)]),
        0.2,
    );
    near(level(update(1.0, CHANGE, gain(0.4)), &[(50, 0.2)]), 0.4);
}

#[test]
fn waiting_updates_take_no_voice_from_a_note() {
    let _serial = SERIAL.lock().unwrap_or_else(|held| held.into_inner());
    let mut backend = ScalarBackend::prepared(RATE, 3).expect("the backend prepares");
    for at in [48_000, 48_100] {
        assert!(backend.try_note_prepared(update(1.0, at, gain(0.5)).into_prepared()));
    }
    assert!(backend.try_note_prepared(note(Some(1.0), 0, PLAIN).into_prepared()));
    let mut output = [0.0; 256];
    backend.process_block(&mut output, 128);
    assert!(backend.try_note_prepared(note(Some(1.0), 128, PLAIN).into_prepared()));
}

#[test]
fn a_group_number_alone_changes_no_sound() {
    let _serial = SERIAL.lock().unwrap_or_else(|held| held.into_inner());
    for start in [
        PLAIN,
        Start {
            filter: Some((900.0, 6.0, FilterStages::One)),
            ..PLAIN
        },
        Start {
            fm: Some(2.0),
            ..PLAIN
        },
    ] {
        let plain = render(&[note(None, 0, start)], 128);
        let grouped = render(&[note(Some(1.0), 0, start)], 128);
        for (frame, (plain, grouped)) in plain.iter().zip(&grouped).enumerate() {
            assert!(
                (plain - grouped).abs() < 1e-5,
                "frame {frame}: {plain} and {grouped}"
            );
        }
    }
}

#[test]
fn only_the_voices_of_the_group_that_sound_change() {
    let _serial = SERIAL.lock().unwrap_or_else(|held| held.into_inner());
    for other in [
        // Another group, no group, and a note that starts later.
        note(Some(2.0), 0, PLAIN),
        note(None, 0, PLAIN),
        note(Some(1.0), CHANGE + 100, PLAIN),
    ] {
        let alone = render(std::slice::from_ref(&other), 128);
        let updated = render(&[other, update(1.0, CHANGE, gain(0.0))], 128);
        assert_eq!(updated, alone);
    }
}

/// Each change is as large as a score is likely to make. Around it, the
/// sound may bend more than the steady sounds before and after it only by
/// the last number of its case. That number is between the bend of the
/// glide and the bend of the same change as a step, or of a ladder that
/// follows the glide only once a block: both must fail here.
#[test]
fn large_changes_make_no_click() {
    let _serial = SERIAL.lock().unwrap_or_else(|held| held.into_inner());
    let filtered = |hz, q, stages| Start {
        filter: Some((hz, q, stages)),
        ..PLAIN
    };
    let fm = |index| Start {
        fm: Some(index),
        ..PLAIN
    };
    let quiet = Start { gain: 0.0, ..PLAIN };
    let set = |gain, cutoff_hz, resonance, fm_index| GroupUpdate {
        gain,
        cutoff_hz,
        resonance,
        fm_index,
    };
    let (one, two, ladder) = (FilterStages::One, FilterStages::Two, FilterStages::Ladder);
    let cases = [
        (
            "gain down",
            PLAIN,
            set(Some(0.0), None, None, None),
            quiet,
            1e-4,
        ),
        (
            "gain up",
            quiet,
            set(Some(0.8), None, None, None),
            PLAIN,
            1e-4,
        ),
        (
            "fm up",
            fm(0.5),
            set(None, None, None, Some(6.0)),
            fm(6.0),
            1e-3,
        ),
        (
            "fm down",
            fm(6.0),
            set(None, None, None, Some(0.5)),
            fm(0.5),
            1e-3,
        ),
        (
            "12db up",
            filtered(80.0, 1.0, one),
            set(None, Some(8e3), None, None),
            filtered(8e3, 1.0, one),
            1e-3,
        ),
        (
            "12db up, high q",
            filtered(80.0, 15.0, one),
            set(None, Some(8e3), None, None),
            filtered(8e3, 15.0, one),
            5e-3,
        ),
        (
            "24db up",
            filtered(80.0, 1.0, two),
            set(None, Some(8e3), None, None),
            filtered(8e3, 1.0, two),
            2e-3,
        ),
        (
            "ladder up",
            filtered(80.0, 1.0, ladder),
            set(None, Some(8e3), None, None),
            filtered(8e3, 1.0, ladder),
            1e-3,
        ),
        (
            "ladder down",
            filtered(8e3, 1.0, ladder),
            set(None, Some(80.0), None, None),
            filtered(80.0, 1.0, ladder),
            1e-3,
        ),
        (
            "ladder q",
            filtered(220.0, 0.0, ladder),
            set(None, None, Some(12.0), None),
            filtered(220.0, 12.0, ladder),
            1e-3,
        ),
    ];
    let mut failures = Vec::new();
    for (name, before, change, after, limit) in cases {
        let old = render(&[note(Some(1.0), 0, before)], 128);
        let new = render(&[note(Some(1.0), 0, after)], 128);
        let steady = sharpest(&old[4_800..]).max(sharpest(&new[9_600..]));
        // Every phase of the 220 Hz wave, as the worst moment differs.
        let worst = (0..8)
            .map(|phase| {
                let at = CHANGE + phase * 27;
                let heard = render(&[note(Some(1.0), 0, before), update(1.0, at, change)], 128);
                sharpest(&heard[at as usize - 4..at as usize + 4_800])
            })
            .fold(0.0f32, f32::max);
        if worst - steady > limit {
            failures.push(format!("{name}: {worst} with {steady} steady"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// At 0 Hz a low-pass stops a near-constant signal in one frame. A cutoff
/// that glides to 0 must not get there.
#[test]
fn a_cutoff_of_zero_does_not_stop_a_slow_wave_in_one_frame() {
    let _serial = SERIAL.lock().unwrap_or_else(|held| held.into_inner());
    let start = Start {
        filter: Some((800.0, 1.0, FilterStages::One)),
        ..PLAIN
    };
    let mut slow = note(Some(1.0), 0, start);
    slow.freq_hz = 4.0;
    let to_zero = GroupUpdate {
        cutoff_hz: Some(0.0),
        ..GroupUpdate::default()
    };
    let heard = render(&[slow, update(1.0, 3_000, to_zero)], 128);
    let step = heard[3_000..]
        .windows(2)
        .map(|pair| (pair[1] - pair[0]).abs())
        .fold(0.0, f32::max);
    assert!(step < 1e-3, "the largest step is {step}");
}

/// Changes faster than the ramp start from where the last one got to.
#[test]
fn rapid_changes_make_no_click() {
    let _serial = SERIAL.lock().unwrap_or_else(|held| held.into_inner());
    let steady = sharpest(&render(&[note(Some(1.0), 0, PLAIN)], 128)[4_800..]);
    for gap in [1, 48, 97, 240] {
        let mut backend = ScalarBackend::prepared(RATE, 256).expect("the backend prepares");
        assert!(backend.try_note_prepared(note(Some(1.0), 0, PLAIN).into_prepared()));
        for index in 0..200 {
            let value = if index % 2 == 0 { 0.0 } else { 0.8 };
            let event = update(1.0, 9_600 + index * gap, gain(value));
            assert!(backend.try_note_prepared(event.into_prepared()));
        }
        let mut output = vec![0.0; FRAMES * 2 * 3];
        backend.process_block(&mut output, FRAMES * 3);
        let left: Vec<f32> = output.as_chunks::<2>().0.iter().map(|f| f[0]).collect();
        let bend = sharpest(&left[4_800..]);
        assert!(bend < steady * 1.5, "gap {gap}: {bend} and {steady}");
    }
}

#[test]
fn an_update_allocates_nothing_in_the_callback_and_takes_no_voice() {
    let _serial = SERIAL.lock().unwrap_or_else(|held| held.into_inner());
    let mut backend = ScalarBackend::prepared(RATE, 4).expect("the backend prepares");
    backend.set_max_polyphony(1);
    assert!(backend.try_note_prepared(note(Some(1.0), 0, PLAIN).into_prepared()));
    let mut output = [0.0; 256];
    backend.process_block(&mut output, 128);
    let changes = [0.3, 0.6].map(|value| update(1.0, 150, gain(value)).into_prepared());
    let before = Violations::capture();
    tripwire::audio_scope(|| {
        for change in changes {
            assert!(backend.try_note_prepared(change));
        }
        for _ in 0..16 {
            backend.process_block(&mut output, 128);
        }
    });
    let delta = Violations::capture().since(before);
    assert!(delta.clean(), "the update allocated or freed: {delta:?}");
    assert!(
        output.iter().any(|sample| sample.abs() > 0.01),
        "the update must not end the one voice"
    );
}
