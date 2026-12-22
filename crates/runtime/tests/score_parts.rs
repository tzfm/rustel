//! Score parts: texts that evaluate apart and play together as one stack.

use std::sync::atomic::AtomicBool;

use rustel_fraction::Fraction;
use rustel_runtime::{Language, PartId, ScoreOrigin, Session, SessionConfig};

const A: PartId = PartId(1);
const B: PartId = PartId(2);
const C: PartId = PartId(3);

fn haps(session: &Session) -> Vec<rustel_core::Hap> {
    session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query the first cycle")
}

/// The sound of each hap of the first cycle, sorted.
fn sounds(session: &Session) -> Vec<String> {
    let mut sounds: Vec<String> = haps(session)
        .iter()
        .filter_map(|hap| Some(hap.value.as_object()?.get("s")?.as_str()?.to_owned()))
        .collect();
    sounds.sort();
    sounds
}

fn part(session: &mut Session, part: PartId, source: &str) {
    session
        .evaluate_part(part, source, Language::Strudel)
        .unwrap_or_else(|error| panic!("part {part:?} evaluates: {error}"));
}

#[test]
fn each_part_changes_alone_and_the_others_play_on() {
    let mut session = Session::new().expect("session");
    // Each part runs in a scope of its own: both declare `k`, and the
    // lanes of a part stack inside it.
    part(&mut session, A, "const k = 'bd'\n$: s(k)\n$: s('sd')");
    // A text that counts its evaluations in the realm both parts share.
    part(
        &mut session,
        B,
        "const k = 'hh'\nglobalThis.evaluations = (globalThis.evaluations ?? 0) + 1\ns(k).gain(globalThis.evaluations)",
    );
    assert_eq!(sounds(&session), ["bd", "hh", "sd"]);
    // Each hap names the part whose text made it.
    let mut made_by: Vec<(String, Option<u64>)> = haps(&session)
        .iter()
        .map(|hap| {
            let sound = hap.value.as_object().and_then(|map| map.get("s"));
            let sound = sound.and_then(|sound| sound.as_str()).unwrap_or_default();
            (sound.to_owned(), hap.score_part_context())
        })
        .collect();
    made_by.sort();
    assert_eq!(
        made_by,
        [
            ("bd".to_owned(), Some(A.0)),
            ("hh".to_owned(), Some(B.0)),
            ("sd".to_owned(), Some(A.0)),
        ]
    );

    for kick in ["clap", "cp", "bd"] {
        part(&mut session, A, &format!("const k = '{kick}'\n$: s(k)"));
        assert_eq!(sounds(&session), [kick, "hh"]);
    }
    // B evaluated once: its hap keeps the count of its one evaluation.
    let gains: Vec<f64> = haps(&session)
        .iter()
        .filter_map(|hap| hap.value.as_object()?.get("gain")?.as_f64())
        .collect();
    assert_eq!(gains, [1.0]);
}

#[test]
fn a_part_that_fails_leaves_the_stack_and_its_last_good_text_playing() {
    let mut session = Session::new().expect("session");
    part(&mut session, A, "s('bd')");
    part(&mut session, B, "s('hh')");

    session
        .evaluate_part(A, "s('cp').nope()", Language::Strudel)
        .expect_err("a text that throws");
    assert_eq!(sounds(&session), ["bd", "hh"]);

    // A text that evaluates but throws when queried fails the probe of the
    // stack on the running timeline.
    let never = AtomicBool::new(false);
    session
        .reload_part_at_cancellable(
            A,
            "s('cp').fmap(v => { throw new Error('at query') })",
            Language::Strudel,
            0.0,
            &never,
        )
        .expect_err("a stack whose part throws at query");
    assert_eq!(sounds(&session), ["bd", "hh"]);

    // The parts stay parts: the next good text of A replaces A only.
    part(&mut session, A, "s('cp')");
    assert_eq!(sounds(&session), ["cp", "hh"]);
}

/// A display draws the text that changed last, since a stack has no one text.
#[test]
fn the_part_that_changed_last_is_the_text_to_show() {
    let mut session = Session::new().expect("session");
    part(&mut session, A, "s('bd')");
    part(&mut session, B, "s('hh')");
    assert_eq!(session.changed_part(), Some(B));
    assert_eq!(session.active_score(), Some(("s('hh')", Language::Strudel)));
    assert_eq!(session.active_source(), None, "a stack has no replay text");
    assert!(session.remove_part_at(B, 0.0).expect("removed"));
    assert_eq!(session.active_score().map(|(text, _)| text), Some(""));
    assert!(session.plays_part(A) && !session.plays_part(B));
    session
        .evaluate_as("s('cp')", Language::Strudel)
        .expect("whole score");
    assert_eq!(session.changed_part(), None);
    assert_eq!(session.active_source(), Some("s('cp')"));
}

#[test]
fn a_part_callback_answers_while_other_parts_change() {
    let mut session = Session::new().expect("session");
    part(
        &mut session,
        A,
        "const names = ['bd', 'sd']\ns(\"x*2\").fmap(v => ({ ...v, s: names[Math.round(v.n ?? 0)] ?? names[0] }))",
    );
    assert!(
        session.active_needs_host(),
        "the part plays a script callback"
    );
    for round in 0..40 {
        part(&mut session, B, &format!("s('hh').gain({round} / 40)"));
        session.run_js_gc();
    }
    assert_eq!(sounds(&session), ["bd", "bd", "hh"]);
}

#[test]
fn a_part_leaves_and_a_whole_score_ends_the_parts() {
    let mut session = Session::new().expect("session");
    part(&mut session, A, "s('bd')");
    part(&mut session, B, "s('hh')");

    assert!(session.remove_part_at(A, 0.0).expect("remove A"));
    assert_eq!(sounds(&session), ["hh"]);
    assert!(
        !session.remove_part_at(A, 0.0).expect("remove A again"),
        "A plays no more"
    );

    session.evaluate("s('cp')").expect("a whole score");
    assert_eq!(sounds(&session), ["cp"]);
    // The parts ended: the next part starts a new stack.
    part(&mut session, C, "s('rim')");
    assert_eq!(sounds(&session), ["rim"]);
}

#[test]
fn a_part_keeps_the_tempo_unless_it_sets_one() {
    let mut session =
        Session::with_config(SessionConfig::default().with_cps(1.0)).expect("session");
    let shared_part = |session: &mut Session, id: PartId, source: &str| {
        session.set_next_origin(ScoreOrigin::Shared);
        part(session, id, source);
    };
    // A shared stack starts at the tempo of shared text.
    shared_part(&mut session, A, "s('bd')");
    assert_eq!(session.cps(), 0.5);
    shared_part(&mut session, B, "setcps(0.75)\ns('hh')");
    assert_eq!(session.cps(), 0.75);
    shared_part(&mut session, A, "s('cp')");
    assert_eq!(session.cps(), 0.75, "a part with no tempo keeps it");

    // Own text does not join a shared stack.
    session.set_next_origin(ScoreOrigin::Own);
    session
        .evaluate_part(C, "s('rim')", Language::Strudel)
        .expect_err("own text in a shared stack");
    assert_eq!(sounds(&session), ["cp", "hh"]);

    // A part that leaves keeps the tempo too.
    assert!(session.remove_part_at(B, 0.0).expect("remove B"));
    assert_eq!(session.cps(), 0.75);
}

#[test]
fn a_part_whose_query_callback_fails_silent_keeps_its_last_good_pattern() {
    let mut session = Session::new().expect("session");
    part(&mut session, A, "s('bd')");
    part(&mut session, B, "s('hh')");

    let never = AtomicBool::new(false);
    // A query callback failure that leaves Part B silent must fail the probe
    // even while Part A still emits haps in the stacked cycle.
    session
        .reload_part_at_cancellable(
            B,
            "s('cp').filterHaps(() => { throw new Error('broken filter') }).filterHaps(() => false)",
            Language::Strudel,
            0.0,
            &never,
        )
        .expect_err("a broken query callback leaving Part B silent");
    assert_eq!(sounds(&session), ["bd", "hh"]);

    // A pure scale lookup failure that drops Part B's haps is also refused.
    session
        .reload_part_at_cancellable(
            B,
            r#"n("0 2").scale("C4:notascale").s("sine")"#,
            Language::Strudel,
            0.0,
            &never,
        )
        .expect_err("an invalid scale leaving Part B silent");
    assert_eq!(sounds(&session), ["bd", "hh"]);
}

#[test]
fn per_part_sliders_remain_live_across_other_part_evaluations() {
    let mut session = Session::new().expect("session");
    part(&mut session, A, "s('bd').gain(sliderWithID('mix', 0.25))");
    part(&mut session, B, "s('hh').gain(sliderWithID('mix', 0.75))");

    let binding_a = session
        .slider_binding("part:1:mix")
        .expect("Part A slider binding");
    let binding_b = session
        .slider_binding("part:2:mix")
        .expect("Part B slider binding");
    assert_ne!(binding_a, binding_b, "each part keeps its own binding");

    assert_eq!(
        session
            .slider_value("part:1:mix")
            .expect("read Part A slider"),
        Some(0.25)
    );
    assert_eq!(
        session
            .slider_value("part:2:mix")
            .expect("read Part B slider"),
        Some(0.75)
    );

    let gains = |session: &Session| -> Vec<(Option<u64>, f64)> {
        let mut out: Vec<(Option<u64>, f64)> = haps(session)
            .iter()
            .filter_map(|hap| {
                Some((
                    hap.score_part_context(),
                    hap.value.as_object()?.get("gain")?.as_f64()?,
                ))
            })
            .collect();
        out.sort_by_key(|(part, _)| *part);
        out
    };

    assert!(
        session
            .set_slider_value("part:1:mix", 0.4)
            .expect("update Part A slider")
    );
    assert_eq!(gains(&session), [(Some(A.0), 0.4), (Some(B.0), 0.75)]);

    // Replacing Part B with another slider ID keeps Part A's slider reachable
    // under both its prefixed ID and plain ID fallback.
    part(&mut session, B, "s('hh').gain(sliderWithID('other', 0.6))");
    assert_eq!(session.slider_binding("part:1:mix"), Some(binding_a));
    assert!(
        session
            .set_slider_value("mix", 0.3)
            .expect("unprefixed update of Part A slider while Part B has another ID")
    );
    assert_eq!(gains(&session), [(Some(A.0), 0.3), (Some(B.0), 0.6)]);

    // Replacing Part B with a plain native pattern still keeps Part A live.
    part(&mut session, B, "s('hh').gain(0.5)");
    assert_eq!(session.slider_binding("part:1:mix"), Some(binding_a));
    assert!(
        session
            .set_slider_value("part:1:mix", 0.9)
            .expect("update Part A slider after native Part B change")
    );
    assert_eq!(gains(&session), [(Some(A.0), 0.9), (Some(B.0), 0.5)]);
}

#[test]
fn clear_parts_ends_the_stack_cleanly_across_origins() {
    let mut session = Session::new().expect("session");
    part(&mut session, A, "s('bd')");
    part(&mut session, B, "s('hh')");
    assert_eq!(sounds(&session), ["bd", "hh"]);

    session.clear_parts();
    assert_eq!(sounds(&session), ["bd", "hh"]);

    // Starting a Shared part after clear_parts passes origin checks and does
    // not resurrect old Own parts.
    session.set_next_origin(ScoreOrigin::Shared);
    part(&mut session, C, "s('rim')");
    assert_eq!(sounds(&session), ["rim"]);

    // Clearing while on Shared clears both active and parked runtimes, so
    // returning to Own starts a fresh stack cleanly.
    session.clear_parts();
    session.set_next_origin(ScoreOrigin::Own);
    part(&mut session, A, "s('cp')");
    assert_eq!(sounds(&session), ["cp"]);

    // A whole shared score also clears parked Own parts so returning to Own
    // starts fresh.
    part(&mut session, B, "s('sd')");
    assert_eq!(sounds(&session), ["cp", "sd"]);
    session.set_next_origin(ScoreOrigin::Shared);
    session.evaluate("s('oh')").expect("whole shared score");
    assert_eq!(sounds(&session), ["oh"]);
    session.set_next_origin(ScoreOrigin::Own);
    part(&mut session, C, "s('cb')");
    assert_eq!(sounds(&session), ["cb"]);
}
