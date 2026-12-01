//! Observable end-to-end tests for the native `mondo`, `mondolang`, and `mondi` frontend.

use rustel_fraction::Fraction;
use rustel_runtime::{Session, SessionConfig};

#[test]
fn mondo_evaluates_brackets_ops_pipes_special_forms_and_offsets() {
    let mut session = Session::new().expect("session");

    // Stacks (`$`), brackets (`[]`, `<>`), infix `*`, `&` + `:`, and `#` pipes.
    session
        .evaluate(
            r#"
              mondo`
                // kick and euclid hat
                $ s [bd sd] # fast 2 # gain 0.8
                $ s hh&3:8 # gain 0.5
              `
            "#,
        )
        .expect("evaluate mondo stacks and pipes");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query mondo");
    assert_eq!(haps.len(), 7, "4 fast drums + 3 euclid hats = 7 haps");
    assert!(haps.iter().any(|h| {
        h.value
            .as_object()
            .and_then(|m| m.get("s"))
            .and_then(|v| v.as_str())
            == Some("bd")
    }));
    assert!(haps.iter().any(|h| {
        h.value
            .as_object()
            .and_then(|m| m.get("s"))
            .and_then(|v| v.as_str())
            == Some("hh")
    }));

    // Leading `#` implicit lambda, `let`, `def`, `fn`, `..` range, and `mondi`.
    session
        .evaluate(
            r#"
              mondo`
                $ (def (double x) (fast 2 x))
                $ (let ((base 60))
                    ([0..3] # add base # note # double # (# gain 0.6)))
              `
            "#,
        )
        .expect("evaluate def, let, range, and pipe lambda");
    let melody = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query melody");
    assert_eq!(melody.len(), 8, "4 notes doubled = 8 haps");
    for h in &melody {
        let obj = h.value.as_object().expect("control object");
        assert_eq!(obj.get("gain").and_then(|v| v.as_f64()), Some(0.6));
        let n = obj.get("note").and_then(|v| v.as_f64()).expect("note");
        assert!((60.0..=63.0).contains(&n), "unexpected note {n}");
    }

    // `mondi` shorthand and exact UTF-8 source offsets.
    let source = "// café\ns(mondi`bd sd`)";
    session.evaluate(source).expect("evaluate mondi");
    let located = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query mondi");
    assert_eq!(located.len(), 2);
    let (bd_start, bd_end) = located[0].context.first().expect("bd location");
    assert_eq!(&source[bd_start..bd_end], "bd");
    let (sd_start, sd_end) = located[1].context.first().expect("sd location");
    assert_eq!(&source[sd_start..sd_end], "sd");

    // Per-event highlighting across piped Mondo notes, synths, and parameters.
    let piped = "// café\n$: mondo`note [c3 e3 g3] # s sawtooth # gain 0.3`";
    session.evaluate(piped).expect("evaluate piped mondo");
    let piped_haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query piped mondo");
    assert_eq!(piped_haps.len(), 3);
    for (hap, expected_note) in piped_haps.iter().zip(["c3", "e3", "g3"]) {
        let tokens: Vec<&str> = hap.context.iter().map(|(s, e)| &piped[s..e]).collect();
        assert!(
            tokens.contains(&expected_note),
            "expected {expected_note} in {tokens:?}"
        );
        assert!(
            tokens.contains(&"sawtooth") && tokens.contains(&"0.3"),
            "expected synth and gain highlights in {tokens:?}"
        );
    }
    let layout = rustel_runtime::ui_events::visual_layout(piped, 1).expect("visual layout");
    let static_tokens: Vec<&str> = layout
        .ui_layout
        .mini_locations
        .iter()
        .map(|&(s, e)| &piped[s..e])
        .collect();
    assert!(
        static_tokens.contains(&"c3")
            && static_tokens.contains(&"e3")
            && static_tokens.contains(&"g3")
            && static_tokens.contains(&"sawtooth"),
        "expected static Mondo mini highlights, got {static_tokens:?}"
    );
}

#[test]
fn mondo_renders_audio_and_supports_mondolang_and_patterned_functions() {
    let mut session = Session::with_config(SessionConfig::default()).expect("session");
    session
        .evaluate(
            r#"
              stack(
                mondolang`s [bd*2 sd] # gain 0.7`,
                mondo`note [c3 e3 g3] # s sawtooth # gain 0.25 # [fast slow] 2`
              )
            "#,
        )
        .expect("evaluate mondolang and patterned fn");
    let pcm = session.render_pcm(1.0).expect("render mondo pcm");
    let peak = pcm.iter().copied().map(f32::abs).fold(0.0_f32, f32::max);
    assert!(
        peak > 0.05,
        "expected audible mondo output, got peak {peak}"
    );
}

#[test]
fn mondo_refuses_invalid_and_oversized_inputs_cleanly() {
    let mut session = Session::new().expect("session");
    assert!(session.evaluate(r#"mondo`s [bd`"#).is_err());
    assert!(session.evaluate(r#"mondo`s "unterminated`"#).is_err());
    assert!(session.evaluate(r#"mondo`s [bd ** 2]`"#).is_err());

    let deep = format!("mondo`{}s bd{}`", "(".repeat(80), ")".repeat(80));
    assert!(session.evaluate(&deep).is_err());
}
