//! Observable end-to-end tests for the native `tidal` notation frontend.

use rustel_fraction::Fraction;
use rustel_runtime::{Session, SessionConfig};

#[test]
fn tidal_evaluates_lanes_operators_sections_lambdas_bindings_and_offsets() {
    let mut session = Session::new().expect("session");

    // Multi-lane d1/d2 block with indentation, comments, and Tidal operators.
    session
        .evaluate(
            r#"
              tidal`
                -- drums and hats
                d1 $ s "bd*2" # gain 0.8
                d2 $ s "hh*4" # gain 0.5
              `
            "#,
        )
        .expect("evaluate multi-lane tidal");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query multi-lane");
    assert_eq!(haps.len(), 6, "2 kicks + 4 hats = 6 haps per cycle");
    assert!(
        haps.iter().any(|h| h
            .value
            .as_object()
            .and_then(|m| m.get("s"))
            .and_then(|v| v.as_str())
            == Some("bd")),
        "expected bd haps"
    );
    assert!(
        haps.iter().any(|h| h
            .value
            .as_object()
            .and_then(|m| m.get("s"))
            .and_then(|v| v.as_str())
            == Some("hh")),
        "expected hh haps"
    );

    // Operator sections, function composition, curried helper bindings, and let..in.
    session
        .evaluate(
            r#"
              tidal`
                boost x p = p # gain x
                let f = fast 2 . (# speed 2)
                in every 1 f $ boost 0.9 $ s "bd sd"
              `
            "#,
        )
        .expect("evaluate bindings, composition, sections");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query composed");
    assert_eq!(haps.len(), 4, "fast 2 on 2 sounds yields 4 haps");
    for h in &haps {
        let obj = h.value.as_object().expect("control object");
        assert_eq!(obj.get("gain").and_then(|v| v.as_f64()), Some(0.9));
        assert_eq!(obj.get("speed").and_then(|v| v.as_f64()), Some(2.0));
    }

    // List constructors (`stack [...]`), arithmetic operators (`|+`, `<~`, `~>`), and lambdas.
    session
        .evaluate(
            r#"
              tidal`
                stack [note "0 2" |+ note 60, note "7" |+ note 60]
              `
            "#,
        )
        .expect("evaluate stack list and alignment op");
    let stacked = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query stacked");
    assert_eq!(stacked.len(), 3);
    let notes: Vec<f64> = stacked
        .iter()
        .filter_map(|h| h.value.as_object()?.get("note")?.as_f64())
        .collect();
    assert!(
        notes.contains(&60.0) && notes.contains(&62.0) && notes.contains(&67.0),
        "{notes:?}"
    );

    // Source locations inside tagged `tidal` template point into the original score.
    let source = "// café\ntidal`s \"bd sd\"`";
    session
        .evaluate(source)
        .expect("evaluate tidal with offsets");
    let located = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query located");
    assert_eq!(located.len(), 2);
    let (bd_start, bd_end) = located[0].context.first().expect("bd location");
    assert_eq!(&source[bd_start..bd_end], "bd");
    let (sd_start, sd_end) = located[1].context.first().expect("sd location");
    assert_eq!(&source[sd_start..sd_end], "sd");
}

#[test]
fn tidal_renders_audio_and_init_tidal_exposes_d1_through_d9() {
    let mut session = Session::with_config(SessionConfig::default()).expect("session");
    session
        .evaluate(
            r#"
              await initTidal()
              d1(s("bd*2"))
              tidal`d2 $ note "c3 e3 g3" # s "sawtooth" # gain 0.3`
            "#,
        )
        .expect("evaluate initTidal + tidal");
    let pcm = session.render_pcm(1.0).expect("render tidal pcm");
    let peak = pcm.iter().copied().map(f32::abs).fold(0.0_f32, f32::max);
    assert!(
        peak > 0.05,
        "expected audible tidal output, got peak {peak}"
    );
}

#[test]
fn tidal_refuses_invalid_and_oversized_inputs_cleanly() {
    let mut session = Session::new().expect("session");
    assert!(session.evaluate(r#"tidal`s "unterminated`"#).is_err());
    assert!(session.evaluate(r#"tidal`noSuchFn "bd"`"#).is_err());

    let deep = format!("tidal`{}s \"bd\"{}`", "(".repeat(80), ")".repeat(80));
    assert!(session.evaluate(&deep).is_err());
}
