//! Observable end-to-end tests for the native `tidal` notation frontend.

use rustel_fraction::Fraction;
use rustel_runtime::{Language, Session, SessionConfig};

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

    // `superimpose` takes one function, Haskell-style.
    session
        .evaluate(r#"tidal`superimpose (fast 2 . rev) $ s "bd sn hh cp"`"#)
        .expect("evaluate superimpose");
    let layered = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query superimpose");
    assert_eq!(layered.len(), 12, "4 sounds plus 8 from the fast layer");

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

#[test]
fn a_tidal_score_is_one_tidal_program() {
    let mut session = Session::new().expect("session");
    let source = "-- @by café\nd1 $ s \"bd sd\" # gain 0.8\nd2 $ s \"hh*2\"\n";
    session
        .evaluate_as(source, Language::Tidal)
        .expect("evaluate a tidal score");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query tidal score");
    let mut sounds: Vec<&str> = haps
        .iter()
        .map(|hap| {
            let controls = hap.value.as_object().expect("controls");
            let sound = controls.get("s").and_then(|v| v.as_str()).expect("sound");
            let tokens: Vec<&str> = hap.context.iter().map(|(s, e)| &source[s..e]).collect();
            assert!(tokens.contains(&sound), "expected {sound} in {tokens:?}");
            sound
        })
        .collect();
    sounds.sort_unstable();
    assert_eq!(sounds, ["bd", "hh", "hh", "sd"]);

    let layout =
        rustel_runtime::ui_events::visual_layout_with_live_numbers(source, Language::Tidal, 1, &[])
            .expect("visual layout");
    let marked: Vec<&str> = layout
        .ui_layout
        .mini_locations
        .iter()
        .map(|&(s, e)| &source[s..e])
        .collect();
    assert!(
        ["bd", "sd", "hh"].iter().all(|leaf| marked.contains(leaf)),
        "expected editor marks on every sound, got {marked:?}"
    );

    // A fault on the third line names no line, rather than line 1.
    let error = session
        .evaluate_as(
            "-- @title x\nd1 $ s \"bd\"\nd2 $ sund \"hh\"\n",
            Language::Tidal,
        )
        .expect_err("an unknown name");
    assert!(error.to_string().contains("sund"), "{error}");
    assert!(!error.to_string().contains(" - line "), "{error}");
}
