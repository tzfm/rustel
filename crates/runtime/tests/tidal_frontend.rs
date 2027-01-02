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

    // `t ~> p` plays `p` later by `t` and `t <~ p` earlier, and a section
    // of either is a function, as in `every 1 (0.25 <~)`.
    for (score, bd) in [
        (r#"tidal`0.25 ~> s "bd sn"`"#, Fraction::new(1, 4)),
        (r#"tidal`(0.25 ~>) $ s "bd sn"`"#, Fraction::new(1, 4)),
        (r#"tidal`"<0.25>" ~> s "bd sn"`"#, Fraction::new(1, 4)),
        (r#"tidal`0.25 <~ s "bd sn"`"#, Fraction::new(3, 4)),
        (
            r#"tidal`every 1 (0.25 <~) $ s "bd sn"`"#,
            Fraction::new(3, 4),
        ),
    ] {
        session.evaluate(score).expect(score);
        let haps = session.query(Fraction::ZERO, Fraction::ONE).expect(score);
        let starts: Vec<Fraction> = haps
            .iter()
            .filter(|h| h.value.as_object().and_then(|o| o.get("s")?.as_str()) == Some("bd"))
            .filter_map(|h| h.whole().map(|whole| whole.begin))
            .filter(|begin| *begin >= Fraction::ZERO)
            .collect();
        assert_eq!(starts, [bd], "{score}");
    }

    // Every operator family takes its side from the bars, and `1%4` is a
    // ratio.
    for (score, expected) in [
        ("if 1 > 2 then n 1 else n 2", &[2.0][..]),
        ("if 2 > 1 then n 1 else n 2", &[1.0]),
        ("n 1 > n 2", &[2.0]),
        (r#"n "0 1" |< n "5 6 7""#, &[0.0, 1.0]),
        (r#"n "0 1" <| n "5 6 7""#, &[0.0, 0.0, 1.0]),
        (r#"n ("0 5" |% 3)"#, &[0.0, 2.0]),
        (r#"n ("2" |** 3)"#, &[8.0]),
        (r#"n "0 1" ||+ n "10 20""#, &[10.0, 20.0, 11.0, 21.0]),
        (r#"n ("1 2" * 2 |+ (1%4))"#, &[2.25, 4.25]),
    ] {
        let score = format!("tidal`{score}`");
        session.evaluate(&score).expect(&score);
        let mut haps = session.query(Fraction::ZERO, Fraction::ONE).expect(&score);
        haps.sort_by_key(|h| h.whole().map(|whole| whole.begin));
        let values: Vec<f64> = haps
            .iter()
            .filter(|h| h.has_onset())
            .filter_map(|h| h.value.as_object()?.get("n")?.as_f64())
            .collect();
        assert_eq!(values, expected, "{score}");
    }

    // A type annotation or signature reads as nothing more than its value.
    for score in [
        "let pat = \"0 2\" :: Pattern Double\nn pat # s \"insect\"",
        "pat :: Pattern Double\npat = \"0 2\"\nn (pat :: Pattern Double) # s \"insect\"",
        "do\n  let pat :: Pattern Double\n      pat = \"0 2\"\n  d1 $ n pat # s \"insect\"",
    ] {
        let score = format!("tidal`{score}`");
        session.evaluate(&score).expect(&score);
        let notes: Vec<f64> = session
            .query(Fraction::ZERO, Fraction::ONE)
            .expect(&score)
            .iter()
            .filter_map(|h| h.value.as_object()?.get("n")?.as_f64())
            .collect();
        assert_eq!(notes, [0.0, 2.0], "{score}");
    }

    // `up` is Tidal's word for `note`.
    session
        .evaluate(r#"tidal`up "0 12" # s "arpy"`"#)
        .expect("evaluate up");
    let notes: Vec<f64> = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query up")
        .iter()
        .filter_map(|h| h.value.as_object()?.get("note")?.as_f64())
        .collect();
    assert_eq!(notes, [0.0, 12.0]);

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
fn tidal_layer_and_fmap_call_the_library_methods() {
    let mut session = Session::new().expect("session");
    session
        .evaluate(r#"tidal`d1 $ layer [rev, fast 2] $ note "c3 e3"`"#)
        .expect("evaluate layer");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query layer");
    assert_eq!(haps.len(), 6, "2 reversed notes and 4 fast notes");

    session
        .evaluate(r#"tidal`d1 $ note (fmap (+ 12) "48 52 55")`"#)
        .expect("evaluate fmap");
    let notes: Vec<f64> = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query fmap")
        .iter()
        .filter_map(|h| h.value.as_object()?.get("note")?.as_f64())
        .collect();
    assert_eq!(notes, [60.0, 64.0, 67.0]);
}

#[test]
fn tidal_refuses_invalid_and_oversized_inputs_cleanly() {
    let mut session = Session::new().expect("session");
    assert!(session.evaluate(r#"tidal`s "unterminated`"#).is_err());
    assert!(session.evaluate(r#"tidal`noSuchFn "bd"`"#).is_err());
    for bad in ["c'noSuchChord", "c'maj'129", "c'maj'd0", "c'maj'"] {
        let score = format!("d1 $ n \"{bad}\"");
        assert!(
            session.evaluate_as(&score, Language::Tidal).is_err(),
            "{score}"
        );
    }

    let deep = format!("tidal`{}s \"bd\"{}`", "(".repeat(80), ")".repeat(80));
    assert!(session.evaluate(&deep).is_err());
}

#[test]
fn tidal_refuses_unbounded_lambda_recursion_cleanly() {
    // Scores evaluate on a worker with this stack, as in the CLI and Studio.
    std::thread::Builder::new()
        .stack_size(rustel_runtime::QUERY_WORKER_STACK_BYTES)
        .spawn(|| {
            let mut session = Session::new().expect("session");
            for source in [
                "tidal`let f x = f x\nd1 $ f (note \"c3\")`",
                "tidal`let a x = b x\n    b x = a x\nd1 $ a (note \"c3\")`",
            ] {
                let error = session.evaluate(source).expect_err("recursion is refused");
                assert!(
                    error.to_string().contains("evaluation depth exceeded"),
                    "{source}: {error}"
                );
            }
        })
        .expect("score thread")
        .join()
        .expect("recursion is refused without a panic");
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

#[test]
fn tidal_supports_do_where_let_if_tuples_cons_negatives_and_backticks() {
    let mut session = Session::new().expect("session");

    // Indented do block with let statement, hush (clears d3), and multiple lanes.
    session
        .evaluate_as(
            "d3 $ s \"cp\"\ndo\n  hush\n  let kick = \"bd*2\"\n  d1 $ s kick\n  d2 $ s \"hh*2\"\n",
            Language::Tidal,
        )
        .expect("evaluate indented do");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query do");
    let mut sounds: Vec<&str> = haps
        .iter()
        .filter_map(|h| h.value.as_object()?.get("s")?.as_str())
        .collect();
    sounds.sort_unstable();
    assert_eq!(sounds, ["bd", "bd", "hh", "hh"]);

    // Braced do block with arithmetic tempo calculation.
    session
        .evaluate_as(
            r#"do { setcps (120/60/4); d1 $ s "bd"; d2 $ s "sd" }"#,
            Language::Tidal,
        )
        .expect("evaluate braced do");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query braced do");
    assert_eq!(haps.len(), 2);

    // Inline and block where clauses plus multi-arg top-level let.
    session
        .evaluate_as(
            "let mk f pat = fast f $ s pat\nd1 $ mk n p # gain g\n  where\n    n = 2\n    p = \"bd\"\n    g = 0.7\nd2 $ s hat where hat = \"hh\"\n",
            Language::Tidal,
        )
        .expect("evaluate where and multi-arg let");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query where");
    assert_eq!(haps.len(), 3);
    let bd_gains: Vec<f64> = haps
        .iter()
        .filter(|h| h.value.as_object().and_then(|m| m.get("s")?.as_str()) == Some("bd"))
        .filter_map(|h| h.value.as_object()?.get("gain")?.as_f64())
        .collect();
    assert_eq!(bd_gains, [0.7, 0.7]);

    // if/then/else, tuples (fst/snd and within), cons `:`, negative args, backtick infix.
    session
        .evaluate_as(
            r#"
              let pair = (0, 0.5)
              let chosen = if not False && 1 + 1 == 2 then "bd sd" else "cp"
              d1 $ within pair (fast 2) $ s chosen # pan (-0.5)
              d2 $ 2 `fast` (note (-12) # s "sawtooth")
              d3 $ stack (s "hh" : [s "rim"])
            "#,
            Language::Tidal,
        )
        .expect("evaluate sugar features");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query sugar");
    let bd_pans: Vec<f64> = haps
        .iter()
        .filter(|h| h.value.as_object().and_then(|m| m.get("s")?.as_str()) == Some("bd"))
        .filter_map(|h| h.value.as_object()?.get("pan")?.as_f64())
        .collect();
    assert_eq!(bd_pans, [-0.5, -0.5]);
    let saw_notes: Vec<f64> = haps
        .iter()
        .filter(|h| h.value.as_object().and_then(|m| m.get("s")?.as_str()) == Some("sawtooth"))
        .filter_map(|h| h.value.as_object()?.get("note")?.as_f64())
        .collect();
    assert_eq!(saw_notes, [-12.0, -12.0]);
    assert!(
        haps.iter()
            .any(|h| h.value.as_object().and_then(|m| m.get("s")?.as_str()) == Some("hh"))
    );
    assert!(
        haps.iter()
            .any(|h| h.value.as_object().and_then(|m| m.get("s")?.as_str()) == Some("rim"))
    );

    // Negative parenthesized arguments negate values rather than forming right sections.
    session
        .evaluate_as(r#"d1 $ s "bd" # speed (-1) # pan (- 0.5)"#, Language::Tidal)
        .expect("evaluate negative control args");
    let neg_haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query negative control args");
    assert_eq!(neg_haps.len(), 1);
    let neg_obj = neg_haps[0].value.as_object().expect("control object");
    assert_eq!(neg_obj.get("speed").and_then(|v| v.as_f64()), Some(-1.0));
    assert_eq!(neg_obj.get("pan").and_then(|v| v.as_f64()), Some(-0.5));
}

#[test]
fn tidal_concat_joins_string_patterns_and_lists() {
    let mut session = Session::new().expect("session");

    // `"bd*2 " ++ "sn"` joins patterns (`bd` at 0 and 1/4, `sn` at 1/2), never `"bdsn"`.
    session
        .evaluate_as(r#"d1 $ s ("bd*2 " ++ "sn")"#, Language::Tidal)
        .expect("evaluate string pattern concat");
    let mut haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query string pattern concat");
    haps.sort_by_key(|h| h.part().begin);
    let sounds: Vec<&str> = haps
        .iter()
        .filter_map(|h| h.value.as_object()?.get("s")?.as_str())
        .collect();
    assert_eq!(sounds, ["bd", "bd", "sn"]);
    let onsets: Vec<Fraction> = haps.iter().map(|h| h.part().begin).collect();
    assert_eq!(
        onsets,
        [Fraction::ZERO, Fraction::new(1, 4), Fraction::new(1, 2)]
    );

    // Pattern-level `++` joins two sound patterns in sequence.
    session
        .evaluate_as(r#"d1 $ s "bd*2" ++ s "sn""#, Language::Tidal)
        .expect("evaluate pattern concat");
    let mut haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query pattern concat");
    haps.sort_by_key(|h| h.part().begin);
    let sounds: Vec<&str> = haps
        .iter()
        .filter_map(|h| h.value.as_object()?.get("s")?.as_str())
        .collect();
    assert_eq!(sounds, ["bd", "bd", "sn"]);

    // List `++` concatenates arrays.
    session
        .evaluate_as(
            r#"d1 $ stack ([s "bd"] ++ [s "sn", s "hh"])"#,
            Language::Tidal,
        )
        .expect("evaluate list concat");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query list concat");
    let mut sounds: Vec<&str> = haps
        .iter()
        .filter_map(|h| h.value.as_object()?.get("s")?.as_str())
        .collect();
    sounds.sort_unstable();
    assert_eq!(sounds, ["bd", "hh", "sn"]);
}

#[test]
fn tidal_supports_d1_through_d16_and_named_p_lanes() {
    let mut session = Session::new().expect("session");

    session
        .evaluate_as(
            r#"
              d1 $ s "cp"
              p 1 $ s "bd"
              d10 $ s "sd"
              d16 $ s "hh"
              p "perc" $ s "rim"
            "#,
            Language::Tidal,
        )
        .expect("evaluate d1..d16 and p lanes");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query lanes");
    let mut sounds: Vec<&str> = haps
        .iter()
        .filter_map(|h| h.value.as_object()?.get("s")?.as_str())
        .collect();
    sounds.sort_unstable();
    assert_eq!(sounds, ["bd", "hh", "rim", "sd"]);

    // Strudel scope does not expose Tidal's `d1`..`d16` before `initTidal()`,
    // and Strudel's own `p(...)` extension stays untouched.
    session
        .evaluate(
            r#"
              if (typeof d1 !== 'undefined' || typeof d16 !== 'undefined') {
                throw new Error('Tidal lane helpers leaked into Strudel global scope');
              }
              p(s("bd"), s("sd"))
            "#,
        )
        .expect("Strudel p(...) works and d1..d16 do not leak before initTidal");
    let strudel_p_haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query strudel p");
    assert_eq!(strudel_p_haps.len(), 2);

    session
        .evaluate(
            r#"
              await initTidal()
              d16(s("bd"))
            "#,
        )
        .expect("initTidal exposes d16");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query d16 via initTidal");
    assert_eq!(haps.len(), 1);
}

#[test]
fn tidal_theme_works_with_hash_and_as_function() {
    let mut session = Session::new().expect("session");

    // `# theme "<q1 q2>"` changes theme across cycles.
    session
        .evaluate_as(r#"d1 $ s "hh*4" # theme "<q1 q2>""#, Language::Tidal)
        .expect("evaluate # theme alternating cycles");
    assert_eq!(session.score_theme(), None);
    let c0 = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("cycle 0");
    let c1 = session
        .query(Fraction::ONE, Fraction::int(2))
        .expect("cycle 1");
    assert_eq!(c0.len(), 4);
    assert_eq!(c1.len(), 4);
    for hap in &c0 {
        assert_eq!(
            hap.value.as_object().and_then(|m| m.get("s")?.as_str()),
            Some("hh")
        );
        assert_eq!(hap.ui_theme(), Some("q1"));
    }
    for hap in &c1 {
        assert_eq!(
            hap.value.as_object().and_then(|m| m.get("s")?.as_str()),
            Some("hh")
        );
        assert_eq!(hap.ui_theme(), Some("q2"));
    }

    // `# theme "z1 z2"` changes theme per event.
    session
        .evaluate_as(r#"d1 $ s "hh*4" # theme "z1 z2""#, Language::Tidal)
        .expect("evaluate # theme per event");
    assert_eq!(session.score_theme(), None);
    let mut haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("cycle 0");
    haps.sort_by_key(|h| h.part().begin);
    assert_eq!(haps.len(), 4);
    let themes: Vec<Option<&str>> = haps.iter().map(|h| h.ui_theme()).collect();
    assert_eq!(themes, [Some("z1"), Some("z1"), Some("z2"), Some("z2")]);
    for hap in &haps {
        assert_eq!(
            hap.value.as_object().and_then(|m| m.get("s")?.as_str()),
            Some("hh")
        );
    }

    // `theme "<t1 t2>" $ s "hh*4"` applies theme as a function.
    session
        .evaluate_as(r#"d1 $ theme "<t1 t2>" $ s "hh*4""#, Language::Tidal)
        .expect("evaluate theme as function");
    assert_eq!(session.score_theme(), None);
    let c0 = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("cycle 0");
    let c1 = session
        .query(Fraction::ONE, Fraction::int(2))
        .expect("cycle 1");
    assert_eq!(c0.len(), 4);
    assert_eq!(c1.len(), 4);
    assert!(c0.iter().all(|h| h.ui_theme() == Some("t1")));
    assert!(c1.iter().all(|h| h.ui_theme() == Some("t2")));

    // Chained `#` after `# theme`, right section, and standalone `theme "paper"`.
    session
        .evaluate_as(
            r#"d1 $ s "hh*4" # theme "z1 z2" # gain 0.6"#,
            Language::Tidal,
        )
        .expect("evaluate # theme followed by # gain");
    let mut haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("cycle 0");
    haps.sort_by_key(|h| h.part().begin);
    assert_eq!(
        haps.iter().map(|h| h.ui_theme()).collect::<Vec<_>>(),
        [Some("z1"), Some("z1"), Some("z2"), Some("z2")]
    );
    assert!(
        haps.iter()
            .all(|h| h.value.as_object().and_then(|m| m.get("gain")?.as_f64()) == Some(0.6))
    );

    session
        .evaluate_as(
            r#"d1 $ every 2 (# theme "z1 z2") $ s "hh*4""#,
            Language::Tidal,
        )
        .expect("evaluate right-section # theme");
    let mut c0 = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("cycle 0");
    c0.sort_by_key(|h| h.part().begin);
    assert_eq!(
        c0.iter().map(|h| h.ui_theme()).collect::<Vec<_>>(),
        [Some("z1"), Some("z1"), Some("z2"), Some("z2")]
    );
    let c1 = session
        .query(Fraction::ONE, Fraction::int(2))
        .expect("cycle 1");
    assert!(c1.iter().all(|h| h.ui_theme().is_none()));

    session
        .evaluate_as("theme \"paper\"\nd1 $ s \"hh*4\"\n", Language::Tidal)
        .expect("evaluate standalone theme");
    assert_eq!(session.score_theme(), Some("paper"));

    // A patterned theme on its own line is rejected instead of sticking on one cycle.
    assert!(
        session
            .evaluate_as("theme \"<a a b>\"\nd1 $ s \"hh*4\"\n", Language::Tidal)
            .is_err()
    );
}

#[test]
fn tidal_list_functions_spread_their_list_as_the_library_call_does() {
    let count = |source: &str| {
        let mut session = Session::new().expect("session");
        session.evaluate(source).expect("evaluate");
        session
            .query(Fraction::ZERO, Fraction::ONE)
            .expect("query")
            .len()
    };
    for (name, list) in [
        ("zip", r#""c4 d4", "e4 f4 g4""#),
        ("stackCenter", r#""bd sd cp", "hh hh""#),
        ("polymeter", r#""bd sd cp", "hh hh""#),
        ("stepcat", r#""bd sd cp", "hh hh", "cb""#),
        ("stepalt", r#""c4 d4", "e4 f4 g4""#),
        ("tour", r#""c4 d4", "e4 f4 g4""#),
    ] {
        assert_eq!(
            count(&format!("tidal`d1 $ s $ {name} [{list}]`")),
            count(&format!("$: s({name}({list}))")),
            "{name}"
        );
    }
}

/// The events of the first two cycles of a score, as texts.
fn events(source: &str, language: Language) -> Vec<String> {
    let mut config = SessionConfig::default();
    config.score_import_access.permit_csound();
    let mut session = Session::with_config(config).expect("session");
    session.evaluate_as(source, language).expect(source);
    let haps = session
        .query(Fraction::ZERO, Fraction::int(2))
        .expect(source);
    let mut events: Vec<String> = haps.iter().map(|hap| hap.show()).collect();
    assert!(!events.is_empty(), "{source}");
    events.sort_unstable();
    events
}

/// Each Tidal score plays what the score beside it plays.
fn assert_plays_as(rows: &[(&str, &str)]) {
    for (tidal, strudel) in rows {
        assert_eq!(
            events(tidal, Language::Tidal),
            events(strudel, Language::Strudel),
            "{tidal}"
        );
    }
}

#[test]
fn tidal_chords_are_parallel_semitones_and_arpeggios_share_each_step() {
    assert_plays_as(&[
        (r#"d1 $ n "'maj e'maj""#, r#"n("[0,4,7] [4,8,11]")"#),
        (
            r#"d1 $ n "c'sevenFlat9 a'm9sharp5""#,
            r#"n("[0,4,7,10,13] [9,10,23]")"#,
        ),
        (r#"d1 $ n "c4 ds5 gf b" |+ n 12"#, r#"n("0 15 18 23")"#),
        (r#"d1 $ n ("c e" |+ "'maj")"#, r#"n("[0,4,7] [4,8,11]")"#),
        (
            r#"d1 $ arpeggiate $ n "c'maj e'min7""#,
            r#"n("[0 4 7] [4 7 11 14]")"#,
        ),
        (
            r#"d1 $ n (arpg "c'maj'4'i e'min7'd2")"#,
            r#"n("[4 7 12 12] [-1 4 7 14]")"#,
        ),
        (
            r#"d1 $ arp "updown thumbup" $ n "<c'maj'4 e'min7'4>""#,
            r#"n("<[0,4,7,12] [4,7,11,14]>").arp("updown thumbup")"#,
        ),
    ]);
}

#[test]
fn tidal_chord_voices_highlight_one_written_chord_and_sound_locally() {
    for (sound, count) in [("supermandolin", 8), ("superpiano", 12)] {
        let chord = format!("c'maj'{count}");
        let source = format!("d1 $ n \"{chord}\" # sound \"{sound}\"\n # legato 2 # gain 1.4");
        let mut session = Session::new().expect("session");
        session
            .evaluate_as(&source, Language::Tidal)
            .expect(&source);
        let haps = session.query(Fraction::ZERO, Fraction::ONE).expect(&source);
        assert_eq!(haps.len(), count);
        for hap in haps {
            assert!(hap.context.iter().any(|(s, e)| source[s..e] == chord));
        }
        let layout = rustel_runtime::ui_events::visual_layout_with_live_numbers(
            &source,
            Language::Tidal,
            1,
            &[],
        )
        .expect("layout");
        assert_eq!(
            layout
                .ui_layout
                .mini_locations
                .iter()
                .filter(|&&(s, e)| source[s..e] == chord)
                .count(),
            1
        );
        let pcm = session.render_pcm(0.25).expect(&source);
        assert!(pcm.iter().any(|sample| sample.abs() > 0.05), "{sound}");
    }
}

#[test]
fn tidal_trigger_aligns_an_alternation_at_a_live_edit() {
    let mut session = Session::new().expect("session");
    session
        .evaluate_as(r#"d1 $ s "sine""#, Language::Tidal)
        .expect("start");
    let now = 0.5 / session.cps();
    session.schedule_at(now).expect("play half a cycle");
    session
        .reload_at(
            r#"d1 $ qtrigger $ n "<c'maj d'min>" # s "superpiano""#,
            Language::Tidal,
            now,
        )
        .expect("edit");
    let notes: Vec<_> = session
        .query(Fraction::ONE, Fraction::int(2))
        .expect("query")
        .into_iter()
        .filter_map(|h| h.value.as_object()?.get("n")?.as_f64())
        .collect();
    assert_eq!(notes, [0.0, 4.0, 7.0]);
}

#[test]
fn tidal_tables_leave_the_chord_lane_playing() {
    let source = r#"
        import Sound.Tidal.Chords
        chordList
        drawLine "a b ~ c"
        d1 $ qtrigger $ jux ((|- n "12") . rev) $ struct "t(5,8,<0 4>)"
          $ n "<g'maj b'maj c'maj c'min>" # s "supermandolin"
          # room 0.6 # sz 0.9
        chordTable
    "#;
    let mut session = Session::new().expect("session");
    session.set_direct_diagnostic_logging(false);
    session.evaluate_as(source, Language::Tidal).expect(source);
    let lines = session.take_diagnostics();
    assert!(lines.iter().any(|line| line.message.starts_with("|ab.c")));
    assert!(
        lines
            .iter()
            .any(|line| line.message.contains("major maj M"))
    );
    assert!(
        lines
            .iter()
            .any(|line| line.message.contains("m9sharp5") && line.message.ends_with("[0, 1, 14]"))
    );
    let haps = session
        .query(Fraction::ZERO, Fraction::int(4))
        .expect(source);
    assert_eq!(haps.len(), 4 * 5 * 3 * 2);
    assert!(
        haps.iter()
            .any(|h| h.value.as_object().and_then(|v| v.get("n")?.as_f64()) == Some(-12.0))
    );
}

#[test]
fn tidal_course_combinations_keep_their_rhythm() {
    assert_plays_as(&[
        (
            r#"d1 $ n (scale "ritusen" $ "-1 0 2 5")"#,
            r#"n("-3 0 5 12")"#,
        ),
        (
            r#"d1 $ n (scale "<major minor>" "0 2 4")"#,
            r#"n("<[0 4 7] [0 3 7]>")"#,
        ),
        (
            r#"d1 $ scale "C:minor" $ n "0 2 4""#,
            r#"n("0 2 4").scale("C:minor")"#,
        ),
        (
            r#"d1 $ overlay (s "bd") (s "hh*2")"#,
            r#"stack(s("bd"), s("hh*2"))"#,
        ),
        (
            r#"d1 $ append (s "bd") (s "hh*2")"#,
            r#"cat(s("bd"), s("hh*2"))"#,
        ),
        (
            r#"d1 $ fastappend (s "bd") (s "hh*2")"#,
            r#"fastcat(s("bd"), s("hh*2"))"#,
        ),
        (r#"d1 $ struct "t f 0 1" $ s "bd""#, r#"s("bd ~ ~ bd")"#),
        (r#"d1 $ struct "1(5,4)" $ s "bd""#, r#"s("bd(5,4)")"#),
        (
            r#"let hits = "t f"
d1 $ struct hits $ s "bd""#,
            r#"s("bd ~")"#,
        ),
        (
            r#"d1 $ struct "f(3,8)" $ s "hh""#,
            r#"s("~ hh hh ~ hh hh ~ hh")"#,
        ),
        (
            r#"d1 $ stitch "t(3,8)" (s "bd") (s "sd")"#,
            r#"s("bd sd sd bd sd sd bd sd")"#,
        ),
        (
            r#"let gate = "t(<1 0>,4,5)"
d1 $ n (stitch gate "c" "e")"#,
            r#"n("<[4 4 4 0] [4 4 4 4]>")"#,
        ),
        (
            r#"d1 $ sew "t f" (s "bd") (s "hh*4")"#,
            r#"stack(s("bd").mask("1 0"), s("~ ~ hh hh"))"#,
        ),
        (
            r#"d1 $ n (fit 1 [4,5,6] "0 1 -1")"#,
            r#"n("<[4 5 6] [5 6 4]>")"#,
        ),
        (r#"once $ s "bd*2""#, r#"seqP([0, 1, s("bd*2")])"#),
        (
            "once $ s \"bd\"\nd1 $ s \"sd\"",
            r#"stack(seqP([0, 1, s("bd")]), s("sd"))"#,
        ),
        (
            r#"d1 $ randslice 4 $ s "bd""#,
            r#"s("bd").slice(4, irand(4).segment(1))"#,
        ),
    ]);
}

/// The pairs of a list are arguments of their own, as `[3, "bd"]` is.
#[test]
fn tidal_list_functions_take_pairs() {
    assert_plays_as(&[
        (
            r#"d1 $ s $ timeCat [(3, "bd*2"), (1, "sd")]"#,
            r#"$: s(timeCat([3, "bd*2"], [1, "sd"]))"#,
        ),
        (
            r#"d1 $ s $ s_cat [(3, "bd*2"), (1, "sd")]"#,
            r#"$: s(s_cat([3, "bd*2"], [1, "sd"]))"#,
        ),
        (
            r#"d1 $ seg 4 $ wchoose [(s "bd", 3), (s "sd", 1)]"#,
            r#"$: wchoose([s("bd"), 3], [s("sd"), 1]).seg(4)"#,
        ),
        (
            r#"d1 $ wrandcat [(s "bd*3", 3), (s "sd", 1)]"#,
            r#"$: wrandcat([s("bd*3"), 3], [s("sd"), 1])"#,
        ),
        (
            r#"d1 $ arrange [(1, s "bd*2"), (1, s "sd")]"#,
            r#"$: arrange([1, s("bd*2")], [1, s("sd")])"#,
        ),
        (
            r#"d1 $ seqPLoop [(0, 1, s "bd*2"), (1, 2, s "sd")]"#,
            r#"$: seqPLoop([0, 1, s("bd*2")], [1, 2, s("sd")])"#,
        ),
        (
            r#"d1 $ slowcatPrime [s "bd*2", s "sd"]"#,
            r#"$: slowcatPrime(s("bd*2"), s("sd"))"#,
        ),
        (
            r#"d1 $ note "c3 e3" # diode 2 0.5"#,
            r#"$: note("c3 e3").diode(2, 0.5)"#,
        ),
        (
            r#"d1 $ note "c3 e3" # diode "2:0.5""#,
            r#"$: note("c3 e3").diode("2:0.5")"#,
        ),
        // A list of functions stays one argument, and the pattern follows it.
        (
            r#"d1 $ superimpose [fast 2, fast 3] $ s "bd""#,
            r#"$: s("bd").superimpose(x => x.fast(2), x => x.fast(3))"#,
        ),
    ]);
}

/// `pick` and `squeeze` wait for their second argument, in both languages.
#[test]
fn a_pick_can_get_its_arguments_one_at_a_time() {
    assert_plays_as(&[
        (
            r#"d1 $ pick [note "c3 e3", note "g3 b3"] "0 1""#,
            r#""0 1".pick([note("c3 e3"), note("g3 b3")])"#,
        ),
        (
            r#"d1 $ pick "0 1" $ [note "c3 e3", note "g3 b3"]"#,
            r#"pick([note("c3 e3"), note("g3 b3")])("0 1")"#,
        ),
        (
            r#"d1 $ squeeze "0 1" $ [note "c3 e3", note "g3 b3"]"#,
            r#"squeeze("0 1")([note("c3 e3"), note("g3 b3")])"#,
        ),
    ]);
}

/// The reference entry of a call says which arguments are texts and values.
/// Any other string is mini-notation.
#[test]
fn a_call_takes_texts_and_values_where_its_entry_declares_them() {
    assert_plays_as(&[
        (
            r#"d1 $ note "c3" # s "bytebeat" # bbexpr "t*(t>>5|t>>8)""#,
            "note('c3').s('bytebeat').bbexpr('t*(t>>5|t>>8)')",
        ),
        (
            r#"d1 $ note "c3" # worklet "sine(sFreq).mul(0.2).out()""#,
            "note('c3').worklet('sine(sFreq).mul(0.2).out()')",
        ),
        (
            r#"d1 $ edoScale ["C4", "LLsLLLs", 2, 1] $ n "0 1 2 3""#,
            r#"n("0 1 2 3").edoScale(['C4', 'LLsLLLs', 2, 1])"#,
        ),
        (
            r#"d1 $ as ["note", "clip"] $ "c:.5 a:1""#,
            r#""c:.5 a:1".as(['note', 'clip'])"#,
        ),
        (
            "setDefaultJoin \"squeeze\"\nd1 $ note \"c4 e4\" # gain \"0.2 0.3 0.4\"",
            "setDefaultJoin('squeeze')\nnote(\"c4 e4\").gain(\"0.2 0.3 0.4\")",
        ),
        (
            "setDefaultVoicings \"lefthand\"\nd1 $ voicing $ chord \"Cm7\"",
            "setDefaultVoicings('lefthand')\nchord('Cm7').voicing()",
        ),
        (
            "useRNG \"precise\"\nd1 $ note \"c4\" # gain rand",
            "useRNG('precise')\nnote('c4').gain(rand)",
        ),
        (
            r#"d1 $ struct (binaryN 5 4) $ s "bd""#,
            "s('bd').struct(binaryN(5, 4))",
        ),
        ("d1 $ n (base 5 2 4)", "n(base(5, 2, 4))"),
        ("d1 $ n (base 5 2)", "n(base(5, 2))"),
        ("d1 $ (binaryNL 5) 4", "binaryNL(5, 4)"),
        // A tuple gives the numbers of a span.
        (
            r#"d1 $ zoom (0.25, 0.75) $ note "c3 d3 e3 f3""#,
            r#"note("c3 d3 e3 f3").zoom(0.25, 0.75)"#,
        ),
        (
            r#"d1 $ compress (0.25, 0.75) $ note "c3 d3 e3 f3""#,
            r#"note("c3 d3 e3 f3").compress(0.25, 0.75)"#,
        ),
        (
            "let span = (0.25, 0.75)\nd1 $ focus span $ note \"c3 d3 e3 f3\"",
            r#"note("c3 d3 e3 f3").focus(0.25, 0.75)"#,
        ),
    ]);
}

/// A condition compares numbers and texts. Between two patterns `<` and `>`
/// take the values of one side.
#[test]
fn a_condition_compares_the_values_of_both_sides() {
    for (condition, holds) in [
        (r#""a" == "a""#, true),
        (r#""a" /= "a""#, false),
        (r#""a" == "b""#, false),
        (r#""a" < "b""#, true),
        (r#""b" > "a" && not (2 < 1)"#, true),
        (r#""2" < "10""#, true),
        (r#""2" <= 1 || "a" >= "b""#, false),
        (r#""0""#, false),
        (r#""~""#, false),
        (r#""1 2""#, true),
    ] {
        let source = format!("d1 $ n (if {condition} then 1 else 0)");
        let expected = if holds { "n(1)" } else { "n(0)" };
        assert_eq!(
            events(&source, Language::Tidal),
            events(expected, Language::Strudel),
            "{source}"
        );
    }
    assert_plays_as(&[(
        r#"d1 $ s "sine" # note "c3 e3" < gain "0.2 0.8""#,
        r#"s("sine").note("c3 e3").keep(gain("0.2 0.8"))"#,
    )]);
}

#[test]
fn a_mapped_function_gives_a_value_or_a_pattern() {
    assert_plays_as(&[
        (r#"d1 $ note ((+ 12) <$> "48 52")"#, "note(\"60 64\")"),
        (
            r#"d1 $ note (fmap (\x -> x * 2) "24 26")"#,
            "note(\"48 52\")",
        ),
        (
            r#"d1 $ (# gain 0.5) <$> s "bd sn""#,
            "s(\"bd sn\").gain(0.5)",
        ),
    ]);
}

/// The host calls the function of a `ref` with no argument.
#[test]
fn a_ref_runs_its_function() {
    assert_plays_as(&[(
        r#"d1 $ note "c4 e4" # gain (ref (\x -> 0.5))"#,
        r#"note("c4 e4").gain(0.5)"#,
    )]);
}

/// An output, an effect of the library and a method each wait for a pattern.
#[test]
fn a_function_on_the_right_of_hash_gets_the_pattern() {
    for (call, method) in [
        (r#"csound "triangle""#, "csound('triangle')"),
        ("csoundm 1.5", "csoundm(1.5)"),
        (r#"scsynth "default""#, "scsynth('default')"),
        ("osc 57125", "osc(57125)"),
        ("osc", "osc()"),
        ("superdirt 57120 57110", "superdirt(57120, 57110)"),
        (r#"sdbus 0 "lpf" 500"#, "sdbus(0, 'lpf', 500)"),
        (r#"midi "IAC Bus 1""#, "midi('IAC Bus 1')"),
        ("midi", "midi()"),
        ("serial 9600", "serial(9600)"),
        (r#"over (n "0 3")"#, r#"over(n("0 3"))"#),
        ("noisehat", "noisehat()"),
        ("dough", "dough()"),
        ("fast 2", "fast(2)"),
    ] {
        let strudel = events(&format!(r#"note("c3 e3").{method}"#), Language::Strudel);
        for tidal in [
            format!(r#"d1 $ note "c3 e3" # {call}"#),
            format!(r#"d1 $ note "c3 e3" |> {call}"#),
            format!(r#"d1 $ (# {call}) $ note "c3 e3""#),
            format!(r#"d1 $ {call} $ note "c3 e3""#),
        ] {
            assert_eq!(events(&tidal, Language::Tidal), strudel, "{tidal}");
        }
    }
}

#[test]
fn a_right_side_that_changes_nothing_is_an_error() {
    let mut session = Session::new().expect("session");
    for (source, message) in [
        (
            r#"d1 $ note "c3 e3" # 5"#,
            "# expects controls on its right",
        ),
        (
            r#"d1 $ note "c3 e3" # "x y""#,
            "# expects controls on its right",
        ),
        (
            r#"d1 $ note "c3 e3" # gain"#,
            "gain on the right of # needs a value",
        ),
        (
            r#"d1 $ note "c3 e3" # run"#,
            "run on the right of # needs a value",
        ),
        (r#"d1 $ note "c3 e3" # sdbus 0"#, "still needs an argument"),
        (
            r#"d1 $ fast 2 # note "c3""#,
            "# expects a pattern on its left",
        ),
        (
            r#"d1 $ n ("0 1" + fast 2)"#,
            "+ expects a pattern on its right",
        ),
        (
            r#"d1 $ note "c3 e3" # p "lead""#,
            "a lane goes before its pattern",
        ),
        ("d1 $ fast 2", "d1 expects a pattern, not a function"),
        ("d1 $ [1, 2]", "d1 expects a pattern"),
        (r#"d1 $ 12 <$> "48 52""#, "<$> expects a function"),
        (
            r#"d1 $ if "1 2" < "3" then n 1 else n 2"#,
            "< compares two values",
        ),
    ] {
        let error = session
            .evaluate_as(source, Language::Tidal)
            .expect_err(source);
        assert!(error.to_string().contains(message), "{source}: {error}");
    }
    // Two patterns of numbers are no controls, so `#` takes the right ones.
    assert_plays_as(&[(r#"d1 $ n ("0 1" # "5")"#, "n(\"5 5\")")]);
}
