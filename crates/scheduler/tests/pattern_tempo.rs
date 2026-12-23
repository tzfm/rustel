//! A hap's `cps` control changes the tempo at its onset.
//!
//! Each onset sounds at the tempo in force at it, no onset is skipped or
//! doubled when the tempo rises or falls inside one fill, and an outside
//! clock that owns the tempo turns the control off.

use rustel_core::{Pattern, Value, fastcat, pure, slowcat, stack};
use rustel_fraction::Fraction;
use rustel_scheduler::{Clock, Event, Scheduler, Transport, VirtualClock};
use std::sync::Arc;

fn note() -> Pattern {
    pure(Value::Str("n".into()))
}

/// Four notes a cycle.
fn quarters() -> Pattern {
    fastcat(vec![note(), note(), note(), note()])
}

fn tempo(cps: f64) -> Pattern {
    pure(Value::object([("cps".into(), Value::F64(cps))]))
}

/// Play `pattern` from time zero for `seconds`, ticking every 10 ms, and
/// give each event delivered with the horizon each tick left.
fn play(scheduler: &mut Scheduler, pattern: Pattern, seconds: f64) -> Vec<Event> {
    let clock = VirtualClock::new(0.0);
    scheduler.set_pattern(pattern, clock.now());
    let mut events = Vec::new();
    while clock.now() < seconds {
        scheduler.tick(&clock);
        events.extend(scheduler.drain_through(&clock, clock.now() + 1.0));
        clock.advance(0.01);
    }
    events
}

fn notes(events: &[Event]) -> Vec<(Fraction, f64, Option<f64>)> {
    events
        .iter()
        .filter(|event| event.value == Value::Str("n".into()))
        .map(|event| (event.whole_begin, event.target_time, event.cps))
        .collect()
}

fn scheduler(cps: f64, horizon: f64) -> Scheduler {
    Scheduler::new(Arc::new(Transport::default()), cps, horizon)
}

/// Each note at quarter `q` of the first `cycles` cycles, at the time
/// `time_of(q)`, exactly once.
fn assert_notes(
    played: &[(Fraction, f64, Option<f64>)],
    cycles: i128,
    time_of: impl Fn(i128) -> f64,
) {
    for q in 0..cycles * 4 {
        let begin = Fraction::new(q, 4);
        let at: Vec<_> = played.iter().filter(|(b, ..)| *b == begin).collect();
        assert_eq!(at.len(), 1, "quarter {q}: {at:?}");
        let want = time_of(q);
        assert!(
            (at[0].1 - want).abs() < 1e-9,
            "quarter {q} at {} s, want {want} s",
            at[0].1
        );
    }
}

/// The tempo rises from 1 to 2 at cycle 1 and falls back at cycle 2. The
/// notes of the faster cycle all play, half as far apart, and the note on
/// the cycle of a change already plays at the new tempo.
#[test]
fn a_rising_tempo_skips_no_onset() {
    let mut scheduler = scheduler(1.0, 0.5);
    let pattern = stack(vec![quarters(), slowcat(vec![tempo(1.0), tempo(2.0)])]);
    let played = notes(&play(&mut scheduler, pattern, 5.0));
    // Cycle c of a pair starts at 1.5 s per pair: 1 s at cps 1, 0.5 s at 2.
    assert_notes(&played, 4, |q| {
        let (pair, rest) = (q / 8, q % 8);
        let start = pair as f64 * 1.5;
        if rest < 4 {
            start + rest as f64 * 0.25
        } else {
            start + 1.0 + (rest - 4) as f64 * 0.125
        }
    });
    let cps_of = |q: i128| {
        played
            .iter()
            .find(|(begin, ..)| *begin == Fraction::new(q, 4))
            .map(|(.., cps)| *cps)
            .expect("the note")
    };
    assert_eq!(cps_of(0), None, "cycle 0 plays at the session tempo");
    assert_eq!(cps_of(4), Some(2.0), "the change comes first on its cycle");
    assert_eq!(cps_of(8), Some(1.0));
}

/// The tempo falls from 4 to 1/4 at cycle 1. The fill that finds the change
/// stops at the horizon, and later fills play on from there.
#[test]
fn a_falling_tempo_stops_the_fill_at_the_horizon() {
    let mut scheduler = scheduler(4.0, 0.5);
    let pattern = stack(vec![
        quarters(),
        slowcat(vec![tempo(4.0), tempo(0.25), tempo(0.25), tempo(0.25)]),
    ]);
    let clock = VirtualClock::new(0.0);
    scheduler.set_pattern(pattern, clock.now());
    let mut events = Vec::new();
    while clock.now() < 9.0 {
        scheduler.tick(&clock);
        let queued = scheduler.drain_through(&clock, f64::INFINITY);
        for event in &queued {
            assert!(
                event.target_time <= clock.now() + 0.5 + 1e-9,
                "an onset at {} s is past the horizon at {} s",
                event.target_time,
                clock.now()
            );
        }
        events.extend(queued);
        clock.advance(0.01);
    }
    let played = notes(&events);
    // Cycle 0 takes 1/4 s; each later quarter takes 1 s.
    assert_notes(&played, 3, |q| {
        if q < 4 {
            q as f64 / 16.0
        } else {
            0.25 + (q - 4) as f64
        }
    });
}

/// The clock reaches each change once, and the tempo that plays follows.
#[test]
fn the_tempo_that_plays_follows_the_clock() {
    let mut scheduler = scheduler(1.0, 0.5);
    let pattern = stack(vec![quarters(), slowcat(vec![tempo(1.0), tempo(2.0)])]);
    let clock = VirtualClock::new(0.0);
    scheduler.set_pattern(pattern, clock.now());
    let mut changes = Vec::new();
    let mut playing = scheduler.cps();
    while clock.now() < 2.0 {
        scheduler.tick(&clock);
        let _ = scheduler.drain_due(&clock);
        if scheduler.cps() != playing {
            playing = scheduler.cps();
            changes.push((clock.now(), playing));
        }
        clock.advance(0.01);
    }
    let times: Vec<f64> = changes.iter().map(|(time, _)| *time).collect();
    assert_eq!(changes.len(), 2, "{changes:?}");
    assert!((times[0] - 1.0).abs() < 0.011 && changes[0].1 == 2.0);
    assert!((times[1] - 1.5).abs() < 0.011 && changes[1].1 == 1.0);
}

/// A tempo hap longer than a fill is in several fills, and only the one
/// with its onset changes the tempo.
#[test]
fn a_tempo_hap_without_its_onset_changes_nothing() {
    let mut scheduler = scheduler(1.0, 0.5);
    let pattern = stack(vec![quarters(), tempo(2.0).slow(Fraction::int(4))]);
    let played = notes(&play(&mut scheduler, pattern, 2.0));
    assert_notes(&played, 3, |q| q as f64 * 0.125);
}

/// An outside clock that owns the tempo turns the control off.
#[test]
fn an_outside_clock_ignores_the_control() {
    let mut scheduler = scheduler(1.0, 0.5);
    scheduler.set_pattern_tempo(false);
    let pattern = stack(vec![quarters(), slowcat(vec![tempo(1.0), tempo(2.0)])]);
    let played = notes(&play(&mut scheduler, pattern, 3.0));
    assert_notes(&played, 2, |q| q as f64 * 0.25);
    assert!(played.iter().all(|(.., cps)| cps.is_none()));
    assert_eq!(scheduler.cps(), 1.0);
}

/// Restarting at cycle zero or installing a score without a `cps` lane returns
/// to the session tempo instead of leaking the previous pattern's tempo.
#[test]
fn a_restart_or_replacement_without_cps_returns_to_session_tempo() {
    let mut scheduler = scheduler(1.0, 0.5);
    let with_tempo = stack(vec![quarters(), slowcat(vec![tempo(1.0), tempo(2.0)])]);
    let _ = play(&mut scheduler, with_tempo.clone(), 1.25);
    assert_eq!(scheduler.cps(), 2.0, "cycle 1 moved the tempo to 2.0");

    // Re-starting from cycle zero restores the session tempo (1.0) on cycle 0.
    let clock = VirtualClock::new(0.0);
    scheduler.set_pattern(with_tempo, clock.now());
    scheduler.rebase_start_anchor(clock.now());
    assert_eq!(scheduler.cps(), 1.0);
    let mut events = Vec::new();
    while clock.now() < 1.0 {
        scheduler.tick(&clock);
        events.extend(scheduler.drain_through(&clock, clock.now() + 1.0));
        clock.advance(0.01);
    }
    let played = notes(&events);
    assert_notes(&played, 1, |q| q as f64 * 0.25);
    assert_eq!(played[0].2, None, "cycle 0 plays at session tempo");

    // Installing a score without `setcps` also restores session tempo.
    let _ = play(
        &mut scheduler,
        stack(vec![quarters(), slowcat(vec![tempo(1.0), tempo(2.0)])]),
        1.25,
    );
    assert_eq!(scheduler.cps(), 2.0);
    scheduler.replace_pattern(quarters(), 2.0, None);
    assert_eq!(scheduler.cps(), 1.0);

    // Continuous live edit that keeps a covering `cps(2)` stays at 2.0, while
    // removing the `cps` lane returns to 1.0.
    let mut live = scheduler_at_two();
    live.replace_pattern_continued(stack(vec![quarters(), tempo(2.0)]), 1.25, None, 1.5, 1.6);
    let clock = VirtualClock::new(1.25);
    live.tick(&clock);
    assert_eq!(live.cps(), 2.0, "kept tempo lane stays active mid-cycle");

    live.replace_pattern_continued(quarters(), 1.35, None, 1.7, 1.8);
    let clock = VirtualClock::new(1.35);
    live.tick(&clock);
    assert_eq!(
        live.cps(),
        1.0,
        "removing tempo lane restores session tempo"
    );
}

/// On the cycle of a live edit, a tempo that starts there wins over one that
/// started before it, also when the notes read the tempo.
#[test]
fn a_tempo_on_the_cycle_of_an_edit_wins_over_an_earlier_one() {
    for notes in [quarters(), quarters().cpm(Fraction::int(60))] {
        let mut live = scheduler(1.0, 0.5);
        let _ = play(&mut live, quarters(), 1.0);
        let long = tempo(3.0).slow(Fraction::int(4));
        let lanes = stack(vec![notes, long, slowcat(vec![tempo(1.0), tempo(2.0)])]);
        live.replace_pattern_continued(lanes, 1.0, None, 1.0, 1.1);
        live.tick(&VirtualClock::new(1.0));
        assert_eq!(live.cps(), 2.0);
    }
}

fn scheduler_at_two() -> Scheduler {
    let mut scheduler = scheduler(1.0, 0.5);
    let pattern = stack(vec![quarters(), slowcat(vec![tempo(1.0), tempo(2.0)])]);
    let clock = VirtualClock::new(0.0);
    scheduler.set_pattern(pattern, 0.0);
    while clock.now() < 1.25 {
        scheduler.tick(&clock);
        let _ = scheduler.drain_due(&clock);
        clock.advance(0.01);
    }
    assert_eq!(scheduler.cps(), 2.0);
    scheduler
}

/// Soloing a musical lane keeps a separate pure `cps(...)` tempo lane active.
#[test]
fn soloing_a_lane_keeps_a_separate_cps_tempo_lane_active() {
    let mut scheduler = scheduler(1.0, 0.5);
    scheduler.lane_controls_mut().set_solo(Some(0));
    let pattern = stack(vec![
        quarters().with_lane(0),
        slowcat(vec![tempo(1.0), tempo(2.0)]).with_lane(1),
    ]);
    let played = notes(&play(&mut scheduler, pattern, 2.0));
    assert_notes(&played, 2, |q| {
        if q < 4 {
            q as f64 * 0.25
        } else {
            1.0 + (q - 4) as f64 * 0.125
        }
    });
}

/// `cpm(60)` plays a cycle a second at any tempo. Its notes stay a quarter of
/// a second apart through each change of the tempo, and through a live edit
/// while the tempo of the pattern plays.
#[test]
fn a_pattern_that_reads_the_tempo_follows_each_change() {
    let pattern = stack(vec![
        quarters().cpm(Fraction::int(60)),
        slowcat(vec![tempo(1.0), tempo(0.5), tempo(2.0)]),
    ]);
    let on_the_beat = |played: &[(Fraction, f64, Option<f64>)], first: usize| {
        for (n, (begin, time, _)) in played.iter().enumerate() {
            let want = (first + n) as f64 * 0.25;
            assert!(
                (time - want).abs() < 1e-9,
                "note {n}, on cycle {begin}, at {time} s, want {want} s"
            );
        }
    };
    let mut through = scheduler(0.5, 0.5);
    let played = notes(&play(&mut through, pattern.clone(), 6.0));
    assert!(played.len() >= 24, "{} notes", played.len());
    on_the_beat(&played, 0);

    let mut edited = scheduler(0.5, 0.5);
    let _ = play(&mut edited, pattern.clone(), 0.6);
    let (from, takeover) = (edited.cycle_at_time(0.6), edited.cycle_at_time(0.7));
    edited.replace_pattern_continued(pattern, 0.6, None, from, takeover);
    let clock = VirtualClock::new(0.6);
    edited.tick(&clock);
    let played = notes(&edited.drain_through(&clock, 2.0));
    assert_eq!(played.len(), 2, "{played:?}");
    on_the_beat(&played, 3);
}

/// Under `cpm`, a tempo lane reads the tempo that it sets. Each change comes
/// from the tempo before it, and the lane then plays on at the new one.
#[test]
fn a_tempo_lane_that_reads_the_tempo_makes_each_change_once() {
    let lane = slowcat(vec![tempo(1.0), tempo(0.5)]).cpm(Fraction::int(60));
    let pattern = stack(vec![quarters(), lane]);
    let played = notes(&play(&mut scheduler(0.5, 0.5), pattern, 6.0));
    // A pair of cycles takes 3 s: 1 s at cps 1, then 2 s at 1/2.
    assert_notes(&played, 4, |q| {
        let (pair, rest) = (q / 8, q % 8);
        let start = pair as f64 * 3.0;
        if rest < 4 {
            start + rest as f64 * 0.25
        } else {
            start + 1.0 + (rest - 4) as f64 * 0.5
        }
    });
}
