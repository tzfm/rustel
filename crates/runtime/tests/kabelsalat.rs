//! Score-to-audio checks for graph sources, effects, and replacement errors.

use rustel_fraction::Fraction;
use rustel_runtime::Language;
use rustel_runtime::{QUERY_WORKER_STACK_BYTES, Session};
use std::sync::atomic::AtomicBool;

fn on_score_thread(test: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(QUERY_WORKER_STACK_BYTES)
        .spawn(test)
        .expect("score thread")
        .join()
        .expect("score test");
}

fn render(source: &str) -> Vec<f32> {
    let mut session = Session::new().expect("session");
    session.set_direct_diagnostic_logging(false);
    session.evaluate(source).expect("score");
    let pcm = session.render_pcm(0.1).expect("render");
    assert!(pcm.iter().all(|sample| sample.is_finite()));
    assert!(pcm.iter().any(|sample| sample.abs() > 0.001));
    pcm
}

#[test]
fn graph_sources_and_effects_reach_the_offline_renderer() {
    on_score_thread(|| {
        let direct = render("K(n(0.2).out())");
        let effect = render("K(audioin().mul(2).out()).FX(K(n(0.1).out()).gain(1))");
        assert_eq!(direct.len(), effect.len());
        assert!(
            direct
                .iter()
                .zip(&effect)
                .all(|(left, right)| (left - right).abs() < 1e-6)
        );
        let stereo = render("K(n([0.05,0.1]).out([0,1]))");
        assert!(
            stereo
                .as_chunks::<2>()
                .0
                .iter()
                .all(|frame| (frame[1] - 2.0 * frame[0]).abs() < 1e-6)
        );
    });
}

#[test]
fn a_graph_written_as_a_function_plays() {
    on_score_thread(|| {
        let direct = render("K(n(0.2).out())");
        for graph in [
            "() => { n(0.2).out() }",
            "() => n(0.2).out()",
            "(() => { n(0.2).out() })",
            "function () { n(0.2).out() }",
            "// a bass\n() => n(0.2).out() // the end\n",
        ] {
            assert_eq!(render(&format!("K({graph})")), direct, "{graph}");
        }
    });
}

#[test]
fn invalid_graph_replacements_keep_the_playing_score() {
    on_score_thread(|| {
        let mut session = Session::new().expect("session");
        session.set_direct_diagnostic_logging(false);
        let stopped = AtomicBool::new(false);
        session
            .reload_at_cancellable("pure('playing')", Language::Strudel, 0.0, &stopped)
            .expect("initial score");
        for source in [
            "K(noSuchNode().out())",
            "K(n(1).raw('unknown(t)').out())",
            "K(n(Infinity).out())",
            "K(n(1) + )",
        ] {
            let error =
                match session.reload_at_cancellable(source, Language::Strudel, 0.1, &stopped) {
                    Err(error) => error,
                    Ok(generation) => panic!("accepted invalid graph {source}: {generation}"),
                };
            assert!(!error.to_string().is_empty());
            let haps = session
                .query(Fraction::ZERO, Fraction::ONE)
                .expect("old score query");
            assert_eq!(haps.len(), 1, "{source}");
            assert_eq!(
                haps[0].value,
                rustel_core::Value::Str("playing".into()),
                "{source}"
            );
        }
    });
}

#[test]
fn a_whole_graph_and_its_literal_keep_time_across_cycles() {
    on_score_thread(|| {
        let graph = "const amp = 0.05; time().mul(amp).out()";
        let mut session = Session::new().expect("session");
        session
            .evaluate_as(graph, Language::KabelSalat)
            .expect("score");
        let pcm = session.render_pcm(2.2).expect("render");
        let at =
            |seconds: f64| pcm[(seconds * f64::from(session.config().sample_rate)) as usize * 2];
        assert!(at(0.5) > 0.0);
        assert!(
            at(2.1) > at(1.9),
            "graph time restarted at a cycle boundary"
        );
        for source in [
            Language::KabelSalat.as_strudel(graph),
            format!("kabelsalat('{graph}')"),
            format!("kabelsalat(\"{graph}\")"),
        ] {
            session.evaluate(&source).expect("score");
            assert!(session.render_pcm(2.2).expect("render") == pcm, "{source}");
        }
    });
}

#[test]
fn template_escapes_sound_the_same_with_or_without_substitutions() {
    on_score_thread(|| {
        let expected = render("kabelsalat('n(0.1).out()')");
        for score in [
            r"kabelsalat`n(\`a\${1}\`.length * 0.05).out()`",
            r"kabelsalat`n(\`a\${1}\`.length * ${0.05}).out()`",
            r"kabelsalat`n(/\\d/.test('5') ? 0.1 : 0.2).out()`",
        ] {
            assert!(render(score) == expected, "{score}");
        }
    });
}

#[test]
fn the_same_graph_in_two_parts_has_independent_clocks() {
    on_score_thread(|| {
        let mut session = Session::new().expect("session");
        for (part, order) in [(u64::MAX - 1, "p, silence"), (u64::MAX, "silence, p")] {
            let source = format!("const p = kabelsalat`time().mul(.05).out()`; slowcat({order})");
            session
                .evaluate_part(rustel_runtime::PartId(part), &source, Language::Strudel)
                .expect("part");
        }
        let pcm = session.render_pcm(2.1).expect("render");
        let boundary = session.config().sample_rate as usize * 4;
        assert!(pcm[boundary - 2] > 0.01);
        assert!(pcm[boundary + 512] > 0.0);
        assert_eq!(pcm[..1024], pcm[boundary..boundary + 1024]);
    });
}

#[test]
fn a_mixed_score_keeps_graph_names_local_and_k_per_note() {
    on_score_thread(|| {
        let mut session = Session::new().expect("session");
        session
            .evaluate(
                r#"
            $: kabelsalat`const osc = module("osc", x => sine(x)); osc(220).mul(.1).out()`
            $: note("a2 c3").K(sine(sFreq).mul(.1).out())
            $: tidal`s "sine"`
            $: mondo`s bd`
        "#,
            )
            .expect("score");
        let events = session.query(Fraction::ZERO, Fraction::ONE).expect("query");
        let count = |key| {
            events
                .iter()
                .filter(|hap| hap.value.get(key).is_some())
                .count()
        };
        assert_eq!(count("_kabelContinuous"), 1);
        assert_eq!(count("workletGraph"), 3);
        assert_eq!(events.len(), 5);
        assert!(
            session
                .evaluate_as("noSuchNode().out()", Language::KabelSalat)
                .is_err()
        );
        let after = session.query(Fraction::ZERO, Fraction::ONE).expect("query");
        assert_eq!(after.len(), events.len());
    });
}

#[test]
fn only_graphs_that_read_midi_open_the_default_input() {
    on_score_thread(|| {
        for (lang, text) in [
            (
                Language::KabelSalat,
                "sine(midifreq()).mul(midigate()).out()",
            ),
            (Language::Strudel, "K(midicc(1).out())"),
            (Language::Strudel, "K(n(74).midicc().out())"),
        ] {
            let mut session = Session::new().expect("session");
            session.evaluate_as(text, lang).expect("score");
            assert!(session.midi_input_bus().find("0").is_some());
            session
                .evaluate_as("sine(440).out()", Language::KabelSalat)
                .expect("score");
            assert!(session.midi_input_bus().is_empty());
        }
    });
}

#[test]
fn a_repeated_graph_call_keeps_its_lane_across_reloads() {
    on_score_thread(|| {
        let mut session = Session::new().expect("session");
        let mut evaluate = || {
            session
                .evaluate("kabelsalat('sine(220).out()')")
                .expect("score");
            session
                .query(Fraction::ZERO, Fraction::ONE)
                .expect("query")
                .remove(0)
                .value
        };
        assert_eq!(evaluate(), evaluate());
    });
}
