/*
rustel-runtime - log(), logValues() and print()
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! `.log()` prints when a note sounds, not when it is queried.
//!
//! Upstream attaches the callback to `hap.context.onSchedule` and calls it
//! from the browser's scheduler. This engine formats the text when the hap is
//! produced and prints it when the onset fires, the moment upstream logs at.
//! A re-queried span therefore cannot print twice.

use rustel_fraction::Fraction;
use rustel_runtime::Session;

/// The log lines a score's first `cycles` cycles produce, in order.
///
/// Scheduled in short steps because one transfer may not reach further than
/// the horizon; the point of the test is the ONSETS, not the window size.
fn lines(source: &str, cycles: i64) -> Vec<String> {
    let mut session = Session::new().expect("session");
    session.evaluate(source).expect("evaluate");
    scheduled(source, cycles).0
}

/// The log lines AND the onset count they came from. The scheduler runs ahead
/// of the window it is asked for, so an exact count is the wrong assertion:
/// the property that matters is one line per onset, no more and no fewer.
fn scheduled(source: &str, cycles: i64) -> (Vec<String>, usize) {
    let mut session = Session::new().expect("session");
    session.evaluate(source).expect("evaluate");
    let seconds = cycles as f64 / session.cps();
    let (mut collected, mut onsets) = (Vec::new(), 0usize);
    let mut at = 0.0f64;
    while at < seconds {
        let through = (at + 0.25).min(seconds);
        for onset in session.schedule_through(at, through).expect("schedule") {
            onsets += 1;
            if let Some(line) = onset.log_line {
                collected.push(line);
            }
        }
        at = through;
    }
    (collected, onsets)
}

#[test]
fn log_prints_one_line_for_each_note_that_sounds() {
    // Exactly one line per onset. A re-queried span cannot print twice
    // because the printing is driven by the onset, not by the query.
    let (lines, onsets) = scheduled(r#"$: s("bd*2").log()"#, 2);
    assert_eq!(lines.len(), onsets, "{lines:?}");
    assert!(onsets >= 4, "expected at least two cycles: {onsets}");
    assert!(lines[0].starts_with("[hap] "), "{lines:?}");
    assert!(lines[0].contains("s:bd"), "{lines:?}");
}

#[test]
fn log_values_shows_the_controls_rather_than_the_span() {
    let lines = lines(r#"$: s("bd sd").gain("0.25 0.5").n("2 1").logValues()"#, 1);
    assert_eq!(lines[0], "[hap] s:bd gain:0.25 n:2");
    assert_eq!(lines[1], "[hap] s:sd gain:0.5 n:1");
}

#[test]
fn a_formatter_of_your_own_is_used() {
    // Single quotes: a double-quoted string inside the callback is
    // mini-notation and would arrive as a Pattern, printing [object Object].
    let (lines, onsets) = scheduled(r#"$: s("bd*2").log(h => 'v:' + h.value.s)"#, 1);
    assert_eq!(lines.len(), onsets);
    assert!(lines.iter().all(|line| line == "v:bd"), "{lines:?}");
}

#[test]
fn print_shows_its_label_the_event_time_and_the_values() {
    let (printed, onsets) = scheduled(r#"$: s("bd sd").print()"#, 1);
    assert_eq!(printed.len(), onsets, "{printed:?}");
    assert_eq!(printed[0], "[print(line:1)] 0       : s:bd");
    assert_eq!(printed[1], "[print(line:1)] 0.5     : s:sd");
    let late = lines(r#"$: s("bd sd").late(0.25).print()"#, 1);
    assert_eq!(
        late[..2],
        [
            "[print(line:1)] 0.25    : s:bd",
            "[print(line:1)] 0.75    : s:sd"
        ]
    );
}

#[test]
fn print_options_set_the_digits_of_the_time() {
    let rounded = lines(r#"$: s("bd*3").print({ round: 2, padding: 1 })"#, 1);
    assert_eq!(
        rounded[..3],
        [
            "[print(line:1)] 0   : s:bd",
            "[print(line:1)] 0.33: s:bd",
            "[print(line:1)] 0.67: s:bd",
        ]
    );
    let cycles = lines(r#"$: s("bd sd").slow(2).print({ round: 0 })"#, 2);
    assert_eq!(
        cycles[..2],
        ["[print(line:1)] 0  : s:bd", "[print(line:1)] 1  : s:sd"]
    );
}

#[test]
fn each_print_call_has_its_own_number_and_each_score_counts_from_one() {
    let source = "$: s(\"bd\").print()\n$: s(\"hh\").print()";
    let mut session = Session::new().expect("session");
    for _ in 0..2 {
        session.evaluate(source).expect("evaluate");
        let mut printed: Vec<String> = session
            .query(Fraction::ZERO, Fraction::ONE)
            .expect("query")
            .iter()
            .filter_map(|hap| hap.log_line().map(str::to_owned))
            .collect();
        printed.sort();
        assert_eq!(
            printed,
            [
                "[print(line:1)] 0       : s:bd",
                "[print(line:2)] 0       : s:hh",
            ]
        );
    }
}

#[test]
fn logging_leaves_the_value_exactly_as_it_was() {
    // The reason the text rides the hap's CONTEXT and not its value: a value
    // is what a score means. `"0 1"` carries a bare number, and adding a key
    // to it would make the pattern mean something else.
    let show = |source: &str| {
        let mut session = Session::new().expect("session");
        session.evaluate(source).expect("evaluate");
        session
            .query(Fraction::ZERO, Fraction::ONE)
            .expect("query")
            .iter()
            .map(|hap| hap.value.show())
            .collect::<Vec<_>>()
    };
    let without = show(r#"$: note("0 1")"#);
    for logged in [r#"$: note("0 1".log())"#, r#"$: note("0 1".print())"#] {
        assert_eq!(show(logged), without, "{logged}");
    }
}

/// What a score writes with `logger`/`console.log` while it EVALUATES,
/// drained the way the offline render path drains it.
fn written(source: &str) -> Vec<String> {
    let mut session = Session::new().expect("session");
    // Queue diagnostics whatever the process default, the same path the
    // studio drains into its log pane.
    session.set_direct_diagnostic_logging(false);
    session.evaluate(source).expect("evaluate");
    session.play(1.0).expect("play");
    session
        .take_diagnostics()
        .into_iter()
        .filter(|d| d.kind == "log")
        .map(|d| d.message)
        .collect()
}

#[test]
fn console_log_reaches_the_terminal() {
    // The shim was already routing to `logger`, inside a `try {} catch (_) {}`
    // that swallowed the ReferenceError when nothing answered to that name.
    // So `console.log` in a score was silent rather than broken, which is
    // harder to notice.
    assert_eq!(
        written(r#"console.log('hello'); $: s("bd")"#),
        vec!["hello"]
    );
    assert_eq!(
        written(r#"console.log('a', 'b', 1); $: s("bd")"#),
        vec!["a b 1"]
    );
}

#[test]
fn a_type_is_kept_in_front_of_the_message() {
    assert_eq!(
        written(r#"console.warn('careful'); $: s("bd")"#),
        vec!["[warn] careful"]
    );
    assert_eq!(
        written(r#"console.error('bad'); $: s("bd")"#),
        vec!["[error] bad"]
    );
    assert_eq!(
        written(r#"logger('typed', 'warning'); $: s("bd")"#),
        vec!["[warning] typed"]
    );
}

#[test]
fn nan_fallback_can_finally_say_what_it_did() {
    // The call returns the fallback either way. This checks the warning.
    let written = written(r#"nanFallback(NaN, 7); $: s("bd")"#);
    assert_eq!(written.len(), 1, "{written:?}");
    assert!(written[0].contains("not a number"), "{written:?}");
}
