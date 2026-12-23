//! Observable end-to-end tests for the native `mondo`, `mondolang`, and `mondi` frontend.

use rustel_fraction::Fraction;
use rustel_runtime::Language;
use rustel_runtime::{QUERY_WORKER_STACK_BYTES, Session, SessionConfig};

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

/// The events of the first two cycles of `source`, as text: when each one
/// starts, and what it plays.
fn notes(source: &str) -> Vec<String> {
    let mut session = Session::new().expect("session");
    session
        .evaluate(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"));
    session
        .query(Fraction::ZERO, Fraction::from(2))
        .unwrap_or_else(|error| panic!("{source}: {error}"))
        .iter()
        .map(|hap| format!("{} {}", hap.part().begin, hap.value.show()))
        .collect()
}

#[test]
fn a_method_only_function_is_piped_in_mondo() {
    for (strudel, mondo) in [
        (r#"n("0 2 4").sc()"#, "mondo`n [0 2 4] # sc`"),
        (r#"n("0 2 4").nsc()"#, "mondo`n [0 2 4] # nsc`"),
    ] {
        let scale = "setScale('d:dorian')\n";
        let expected = notes(&format!("{scale}{strudel}"));
        assert_eq!(expected.len(), 6, "{strudel}");
        assert_eq!(notes(&format!("{scale}{mondo}")), expected, "{mondo}");
    }
    // Only a pattern lends its methods: a function's `call` is not one.
    let mut session = Session::new().expect("session");
    assert!(session.evaluate("mondo`setcpm # call 0 120`").is_err());
}

/// A function a prebake registers is a Mondo name like any other: piped,
/// chosen from a pattern of functions, and over a built-in it replaces. It is
/// a Tidal name too.
#[test]
fn a_registered_function_is_a_mondo_and_tidal_name() {
    let mut session = Session::new().expect("session");
    session
        .evaluate_prebake(
            "register('twice', (n, pat) => pat.fast(n))\n\
             register('ply', (n, pat) => pat.slow(n))",
        )
        .expect("prebake");
    let mut first_cycle = |source: &str| -> Vec<String> {
        session
            .evaluate(source)
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        session
            .query(Fraction::ZERO, Fraction::ONE)
            .expect("query")
            .iter()
            .map(|hap| hap.value.show())
            .collect()
    };
    for (strudel, mondo) in [
        (r#"note("0 4").twice(2)"#, "mondo`note [0 4] # twice 2`"),
        (
            r#"note("0 4").twice(2)"#,
            "mondo`note [0 4] # <twice fast> 2`",
        ),
        (r#"note("0 4").ply(2)"#, "mondo`note [0 4] # ply 2`"),
        (r#"note("0 4").twice(2)"#, r#"tidal`twice 2 $ note "0 4"`"#),
        (r#"note("0 4").twice(2)"#, r#"tidal`note "0 4" # twice 2`"#),
    ] {
        let expected = first_cycle(strudel);
        assert_eq!(first_cycle(mondo), expected, "{mondo}");
    }
}

/// A free function takes a piped pattern last and acts on it, as its
/// method does on the pattern it is called on.
#[test]
fn a_free_function_acts_on_the_pattern_piped_to_it() {
    for (strudel, mondo) in [
        (
            r#"note("c3").s("sawtooth").fold(2)"#,
            "mondo`note c3 # s sawtooth # fold 2`",
        ),
        (
            r#"note("c3").s("sawtooth").fold(2, 0.5)"#,
            "mondo`note c3 # s sawtooth # fold 2 0.5`",
        ),
        (
            r#"note("c3").s("sawtooth").partials(1)"#,
            "mondo`note c3 # s sawtooth # partials 1`",
        ),
        (
            r#"note("c3").talkit("hello")"#,
            "mondo`note c3 # talkit hello`",
        ),
        // A pattern that starts with a rest is still the piped pattern.
        (
            r#"note("<~ c3>").s("sawtooth").fold(2)"#,
            "mondo`note <~ c3> # s sawtooth # fold 2`",
        ),
    ] {
        let expected = notes(strudel);
        assert!(expected[0].contains("note:c3"), "{strudel}: {expected:?}");
        assert_eq!(notes(mondo), expected, "{mondo}");
    }
}

/// A call that takes a value gets the value, whether it is called on its own
/// or piped, and with its defaults when it has any.
#[test]
fn a_call_reads_its_arguments_as_its_method_does() {
    for (strudel, mondo) in [
        (r#"note("c4 e4").midi(0)"#, "note [c4 e4] # midi 0"),
        (
            r#"note("c4 e4").midi('Midi Through')"#,
            r#"note [c4 e4] # midi "Midi Through""#,
        ),
        (
            r#"note("c4").serial(9600, 1, 1, '/dev/ttyUSB0')"#,
            r#"note c4 # serial 9600 1 1 "/dev/ttyUSB0""#,
        ),
        (
            r#"note("c4").robot('bot1', 'mqtt://127.0.0.1:1883')"#,
            "note c4 # robot 'bot1' 'mqtt://127.0.0.1:1883'",
        ),
        (
            r#"note("c4").topic("lead").mqtt('', '', '', 'mqtt://127.0.0.1:1883', 0.1, false)"#,
            "note c4 # topic lead # mqtt '' '' '' 'mqtt://127.0.0.1:1883' 0.1 false",
        ),
        (r#"note("c4").osc()"#, "note c4 # osc"),
        (r#"note("c4").csound()"#, "note c4 # csound"),
        (r#"s("hola").speak("es")"#, "s hola # speak es"),
        (r#"s("hola").speak("es", 1)"#, "s hola # speak es 1"),
        (r#"note("c4").scsynth()"#, "note c4 # scsynth"),
        (r#"note("c4").superdirt()"#, "note c4 # superdirt"),
        (
            r#"note("c4").superdirt(57125)"#,
            "note c4 # superdirt 57125",
        ),
        (
            r#"note("c4").worklet('sine(sFreq).mul(sGate).out()')"#,
            "note c4 # worklet 'sine(sFreq).mul(sGate).out()'",
        ),
        (r#"s("bd").noisehat()"#, "s bd # noisehat"),
        (r#"s("bd").zap(0.5)"#, "s bd # zap 0.5"),
        (
            r#"s("bd").markcss('color:red')"#,
            "s bd # markcss 'color:red'",
        ),
        ("randrun(4).note()", "randrun 4 # note"),
        ("pure(60).note()", "pure 60 # note"),
        (
            r#"note("c3 e3").bind(x => pure(x).fast(2))"#,
            "note [c3 e3] # bind (fn (x) (pure x # fast 2))",
        ),
        (
            r#"s("bd sd").every(2, x => x.fast(2))"#,
            "s [bd sd] # every 2 (fast 2)",
        ),
        (
            r#"s("bd sd").superimpose(rev)"#,
            "s [bd sd] # superimpose rev",
        ),
        (
            r#"s("bd sd").echoWith(2, 0.125, rev)"#,
            "s [bd sd] # echoWith 2 0.125 rev",
        ),
        (r#"s("bd").cps(1)"#, "s bd # cps 1"),
    ] {
        let expected = notes(strudel);
        assert!(!expected.is_empty(), "{strudel}");
        assert_eq!(notes(&format!("mondo`{mondo}`")), expected, "{mondo}");
    }
}

/// A call gives a pattern with steps, so a bracket or `%` counts them.
#[test]
fn the_result_of_a_call_keeps_its_steps() {
    for (strudel, mondo) in [
        (r#"s("{bd hh sd}%4")"#, "s {bd hh sd}%4"),
        (r#"stepcat(stepcat("a", "b", "c"), "d")"#, "{{a b c} d}"),
        (r#""a!2 b""#, "[(replicate 2 a) b]"),
        (
            r#"stackLeft("c4 d4 e4", "g4 a4").pace(6).note()"#,
            "stackLeft {c4 d4 e4} {g4 a4} # pace 6 # note",
        ),
    ] {
        assert_eq!(notes(&format!("mondo`{mondo}`")), notes(strudel), "{mondo}");
    }
}

/// Where a pattern of functions rests, nothing plays, and the functions after
/// the rest still apply.
#[test]
fn a_rest_in_a_pattern_of_functions_plays_nothing() {
    for (strudel, mondo) in [
        (
            r#"note("c3 e3 g3").rev().mask("<0 1>")"#,
            "note [c3 e3 g3] # <~ rev>",
        ),
        (
            r#"note("c3 e3").fast(2).mask("<0 1>")"#,
            "note [c3 e3] # <~ (# fast 2)>",
        ),
    ] {
        let expected = notes(strudel);
        assert!(!expected.is_empty(), "{strudel}");
        assert_eq!(notes(&format!("mondo`{mondo}`")), expected, "{mondo}");
    }
}

/// A call that sets up the score runs while the score is read, and once.
#[test]
fn a_call_on_the_whole_score_runs_while_it_is_read() {
    let parts = "$ (note [c3 e3])\n$ (note [g4 b4])";
    let doubled = notes("$: note(\"c3 e3\").fast(2)\n$: note(\"g4 b4\").fast(2)");
    for call in ["each (# fast 2)", "all (# fast 2)", "each (fast 2)"] {
        let mondo = format!("mondo`{parts}\n$ ({call})`");
        assert_eq!(notes(&mondo), doubled, "{call}");
    }
    for score in [
        "$ (note [c3 e3])\n$ (hush)\n$ (note [g4 b4])",
        // Piped, it silences that pattern and no other part.
        "$ (note [g4 b4])\n$ (note [c3 e3] # hush)",
    ] {
        assert_eq!(
            notes(&format!("mondo`{score}`")),
            notes(r#"note("g4 b4")"#),
            "{score}"
        );
    }
    assert_eq!(
        notes("mondo`$ (setDefaultVoicings lefthand)\n$ (chord Cm7 # voicing)`"),
        notes("setDefaultVoicings('lefthand')\nchord(\"Cm7\").voicing()")
    );
    assert_eq!(
        notes("mondo`$ (setGainCurve (# mul 0.5))\n$ (note c3 # gain 0.5)`"),
        notes("note(\"c3\").gain(0.25)")
    );
    for call in ["setCpm 30", "setCps 0.5", "setcpm 30", "cps 0.5 # gain 0"] {
        let mut session = Session::new().expect("session");
        session
            .evaluate_as(&format!("$ ({call})\n{parts}"), Language::Mondo)
            .unwrap_or_else(|error| panic!("{call}: {error}"));
        assert_eq!(session.cps(), 0.5, "{call}");
        let events = session
            .query(Fraction::ZERO, Fraction::ONE)
            .unwrap_or_else(|error| panic!("{call}: {error}"));
        assert_eq!(events.len(), 4, "{call}");
    }
}

#[test]
fn a_condition_on_a_constant_reads_its_value() {
    let branch = |condition: &str| notes(&format!("mondo`note (if {condition} c3 g3)`"));
    let [holds, fails] = [r#"note("c3")"#, r#"note("g3")"#].map(notes);
    for condition in ["1", "0.5", "true", "bd", "[1 1]", "<~ 1>"] {
        assert_eq!(branch(condition), holds, "{condition}");
    }
    for condition in ["0", "false", "''", "~"] {
        assert_eq!(branch(condition), fails, "{condition}");
    }
    assert_eq!(notes("mondo`note (match (0 c3) (else g3))`"), fails);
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

    for (source, reason) in [
        ("s bd # 5", "expected function, got 5"),
        ("$ s bd\n$ s hh # fast", "is a function, not a pattern"),
        ("$ s bd\n$ hush", "is a function, not a pattern"),
    ] {
        let error = session
            .evaluate(&format!("mondo`{source}`"))
            .expect_err(source)
            .to_string();
        assert!(error.contains(reason), "{source}: {error}");
    }
}

#[test]
fn mondo_refuses_unbounded_recursion_cleanly() {
    std::thread::Builder::new()
        .stack_size(QUERY_WORKER_STACK_BYTES)
        .spawn(|| {
            let mut session = Session::new().expect("session");
            let error = session
                .evaluate("mondo`$ (def (again x) (again x))\n$ (again 1)`")
                .expect_err("endless recursion")
                .to_string();
            assert!(error.contains("evaluation depth exceeded"), "{error}");
            session.evaluate("mondo`s bd`").expect("the next score");
        })
        .expect("score thread")
        .join()
        .expect("score test");
}

#[test]
fn a_mondo_score_is_one_mondo_program() {
    let mut session = Session::new().expect("session");
    let source = "// @by café\n$ s [bd sd] # gain 0.8\n$ s hh*2\n";
    session
        .evaluate_as(source, Language::Mondo)
        .expect("evaluate a mondo score");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query mondo score");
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
        rustel_runtime::ui_events::visual_layout_with_live_numbers(source, Language::Mondo, 1, &[])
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
}

/// A text that plays as Strudel is read again when its language changes.
#[test]
fn a_text_is_read_again_when_its_language_changes() {
    let mut session = Session::new().expect("session");
    let text = "s(\"bd sd\")";
    session
        .evaluate_as(text, Language::Strudel)
        .expect("the Strudel score");
    session
        .evaluate_as(text, Language::Mondo)
        .expect_err("the text is not a Mondo program");
}
