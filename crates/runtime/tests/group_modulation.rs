//! `groupmod` from the score to the rendered sound.

use rustel_fraction::Fraction;
use rustel_runtime::{QUERY_WORKER_STACK_BYTES, Session};

fn on_score_thread(test: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(QUERY_WORKER_STACK_BYTES)
        .spawn(test)
        .expect("score thread")
        .join()
        .expect("score test");
}

fn session(source: &str) -> Session {
    let mut session = Session::new().expect("session");
    session.set_direct_diagnostic_logging(false);
    session.evaluate(source).expect("score");
    session
}

/// The begin and the values of each event of the first cycle, sorted.
fn events(source: &str) -> Vec<String> {
    let mut events: Vec<String> = session(source)
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query")
        .iter()
        .filter(|hap| hap.has_onset())
        .map(|hap| format!("{} {}", hap.part().begin.to_f64(), hap.value.show()))
        .collect();
    events.sort();
    events
}

#[test]
fn the_notes_take_the_first_values_and_each_step_makes_an_update() {
    on_score_thread(|| {
        for name in ["groupmod", "gmod"] {
            assert_eq!(
                events(&format!(
                    "$: note(60).group(1).{name}(lpf(\"400 800\").lpq(2))"
                )),
                [
                    "0 cutoff:400 resonance:2 dough:update_group group:1",
                    "0 note:60 group:1 cutoff:400 resonance:2",
                    "0.5 cutoff:800 resonance:2 dough:update_group group:1",
                ]
            );
        }
        // Each update names the group of the note under it, and a rest has
        // no note to update.
        assert_eq!(
            events("$: note(\"60 ~\").group(\"3 4\").groupmod(gain(\".2 .4 .6 .8\"))"),
            [
                "0 gain:0.2 dough:update_group group:3",
                "0 note:60 group:3 gain:0.2",
                "0.25 gain:0.4 dough:update_group group:3",
            ]
        );
    });
}

/// The slots of a live control: gain, cutoff, resonance and FM index.
#[test]
fn a_slider_in_the_modulator_stays_bound_in_the_note_and_the_updates() {
    on_score_thread(|| {
        let haps =
            session("$: note(60).group(1).groupmod(lpf(slider(400, 100, 1000)).fast(2)).lpq(2)")
                .query(Fraction::ZERO, Fraction::ONE)
                .expect("query");
        let bound: Vec<[bool; 4]> = haps
            .iter()
            .filter(|hap| hap.has_onset())
            .map(|hap| hap.live_controls().map(|binding| binding != 0))
            .collect();
        assert_eq!(bound, [[false, true, false, false]; 3]);
    });
}

#[test]
fn an_update_repeats_no_log_line_of_its_note() {
    on_score_thread(|| {
        let haps = session("$: note(60).group(1).print().groupmod(gain(\".2 .4 .6\"))")
            .query(Fraction::ZERO, Fraction::ONE)
            .expect("query");
        let lines: Vec<bool> = haps
            .iter()
            .filter(|hap| hap.has_onset())
            .map(|hap| hap.log_line().is_some())
            .collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines.iter().filter(|line| **line).count(), 1);
    });
}

#[test]
fn a_log_after_groupmod_leaves_the_updates_out() {
    on_score_thread(|| {
        for log in [
            "print()",
            "log()",
            "logValues()",
            "log(hap => hap.value.note + 1)",
        ] {
            let source = format!("$: note(60).group(1).groupmod(gain(\".2 .4 .6\")).{log}");
            let haps = session(&source)
                .query(Fraction::ZERO, Fraction::ONE)
                .expect("query");
            let lines = haps
                .iter()
                .filter(|hap| hap.has_onset() && hap.log_line().is_some())
                .count();
            assert_eq!(lines, 1, "{log}");
        }
    });
}

/// At the default tempo a cycle takes two seconds. The note holds for all
/// of it, and the second half is the second gain.
#[test]
fn a_held_note_changes_level_with_no_new_note() {
    on_score_thread(|| {
        let render = |source: &str| session(source).render_pcm(2.0).expect("render");
        let plain = render("$: note(60).s(\"sine\").gain(.8)");
        let changed = render("$: note(60).s(\"sine\").group(1).groupmod(gain(\".8 .2\"))");
        assert_eq!(plain.len(), changed.len());
        let half = plain.len() / 2;
        let settled = half + plain.len() / 40;
        for (index, (changed, plain)) in changed.iter().zip(&plain).enumerate() {
            let expected = match index {
                index if index < half - 8 => *plain,
                index if index > settled => plain * 0.25,
                _ => continue,
            };
            assert!(
                (changed - expected).abs() < 1e-4,
                "sample {index}: {changed} and {expected}"
            );
        }
    });
}
