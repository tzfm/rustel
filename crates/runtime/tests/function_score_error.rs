use rustel_fraction::Fraction;
use rustel_runtime::Language;
use rustel_runtime::Session;
use std::sync::atomic::AtomicBool;

#[test]
fn function_valued_scores_explain_how_to_produce_a_pattern() {
    for source in [
        "s('bd').noise",
        "globalThis.helper = () => 42",
        "() => 42",
        "globalThis.helper = function () { return 42 }",
        "constructor",
    ] {
        let mut session = Session::new().unwrap();
        let message = session.evaluate(source).unwrap_err().to_string();
        assert!(
            message.contains("ends on a function"),
            "{source}: {message}"
        );
        assert!(message.contains(".noise(0.5)"), "{message}");
        assert!(!message.contains("NativePatternWrapper"), "{message}");

        let message = session
            .evaluate_cancellable(source, Language::Strudel, &AtomicBool::new(false))
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("ends on a function"),
            "{source}: {message}"
        );
    }
}

#[test]
fn a_value_that_is_no_pattern_is_named_in_words() {
    for (source, message) in [
        ("42", "the score ends on a number, not a pattern"),
        (
            "({ note: 5 })",
            "the score ends on an object, not a pattern",
        ),
        (
            "$: pure('a'); all(x => 42)",
            "all transform returned a number, not a pattern",
        ),
        (
            "$: pure('a'); all(x => null)",
            "all transform returned null, not a pattern",
        ),
        (
            "each(x => [x]); pure('a')",
            "each transform returned an array, not a pattern",
        ),
    ] {
        let error = Session::new()
            .unwrap()
            .evaluate(source)
            .unwrap_err()
            .to_string();
        assert!(error.contains(message), "{source}: {error}");
        assert!(!error.contains("NativePatternWrapper"), "{source}: {error}");
    }
    // The stack of the lanes makes a pattern of the value of a lane.
    let mut session = Session::new().unwrap();
    session.evaluate("$: pure('a'); each(x => 42)").unwrap();
    let haps = session.query(Fraction::ZERO, Fraction::ONE).unwrap();
    assert_eq!(haps[0].value, rustel_core::Value::F64(42.0));
}

#[test]
fn a_receiver_conversion_error_keeps_its_type_and_source_location() {
    for source in [
        "pure(1).fast.call(() => {}, 2); pure(1)",
        "pure(1).rev.call(() => {}); pure(1)",
    ] {
        let mut session = Session::new().unwrap();
        for message in [
            session.evaluate(source).unwrap_err().to_string(),
            session
                .evaluate_cancellable(source, Language::Strudel, &AtomicBool::new(false))
                .unwrap_err()
                .to_string(),
        ] {
            assert!(message.contains("TypeError:"), "{source}: {message}");
            assert!(message.contains("line 1"), "{source}: {message}");
            assert!(
                !message.contains("ends on a function"),
                "{source}: {message}"
            );
        }
    }
}

#[test]
fn a_function_valued_live_reload_keeps_the_playing_pattern() {
    let mut session = Session::new().unwrap();
    let stopped = AtomicBool::new(false);
    session
        .reload_at_cancellable("pure('playing')", Language::Strudel, 0.0, &stopped)
        .unwrap();
    let message = session
        .reload_at_cancellable("s('bd').noise", Language::Strudel, 0.1, &stopped)
        .unwrap_err()
        .to_string();
    assert!(message.contains("ends on a function"), "{message}");
    let events = session.query(Fraction::ZERO, Fraction::ONE).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].value, rustel_core::Value::Str("playing".into()));
}

#[test]
fn an_all_callback_that_returns_undefined_keeps_the_playing_pattern() {
    let mut session = Session::new().unwrap();
    let stopped = AtomicBool::new(false);
    session
        .reload_at_cancellable("pure('playing')", Language::Strudel, 0.0, &stopped)
        .unwrap();
    let message = session
        .reload_at_cancellable(
            "$: pure('next')\nall(x => x.fast(2).ross)",
            Language::Strudel,
            0.1,
            &stopped,
        )
        .unwrap_err()
        .to_string();
    assert!(
        message.contains("all transform returned undefined"),
        "{message}"
    );
    let events = session.query(Fraction::ZERO, Fraction::ONE).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].value, rustel_core::Value::Str("playing".into()));
}

#[test]
fn an_each_callback_that_returns_undefined_keeps_the_playing_pattern() {
    let mut session = Session::new().unwrap();
    let stopped = AtomicBool::new(false);
    session
        .reload_at_cancellable("pure('playing')", Language::Strudel, 0.0, &stopped)
        .unwrap();
    let message = session
        .reload_at_cancellable(
            "$: pure('next')\neach(x => x.fast(2).ross)",
            Language::Strudel,
            0.1,
            &stopped,
        )
        .unwrap_err()
        .to_string();
    assert!(
        message.contains("each transform returned undefined"),
        "{message}"
    );
    let events = session.query(Fraction::ZERO, Fraction::ONE).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].value, rustel_core::Value::Str("playing".into()));
}

#[test]
fn trailing_register_is_still_valid_definition_only_setup() {
    let mut session = Session::new().unwrap();
    session
        .evaluate("register('identityTail', (pat) => pat)")
        .unwrap();
    assert!(
        session
            .query(Fraction::ZERO, Fraction::ONE)
            .unwrap()
            .is_empty()
    );
    session.evaluate("pure(1).identityTail()").unwrap();
    assert_eq!(
        session.query(Fraction::ZERO, Fraction::ONE).unwrap().len(),
        1
    );
}
