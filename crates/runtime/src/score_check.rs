//! Answering "is this a valid score": the static findings from
//! [`lint::lint`], plus whatever a dry run of the engine itself turns up.
//! `check` reports both together; `query` refuses the lint findings that
//! need no sample library before its own evaluation, so a mistake is not
//! listed as an empty pattern.
//!
//! The lint module is deliberately static - it never evaluates the score,
//! so it cannot see a name that resolves to nothing until the engine runs,
//! or a score that throws outright.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rustel_fraction::Fraction;

use crate::lint::{self, Diagnostic, Level};
use crate::samples::SampleLibrary;
use crate::session::{RuntimeError, ScoreEngine, Session};
use rustel_transpiler::Language;
use rustel_voice::VoiceError;

/// Where an evaluation failure happened, when the underlying message says.
///
/// The host writes a `" - line N[, column C]"` suffix onto a JavaScript
/// error once it can attribute one (see `describe_caught_js_value` in
/// rustel-jsruntime); a mini-notation or transpiler failure may carry no
/// position at all, in which case this is `None` rather than a guess.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalError {
    pub message: String,
    pub line: Option<usize>,
}

/// The lint findings plus the outcome of a dry evaluation, if one ran.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScoreCheck {
    pub diagnostics: Vec<Diagnostic>,
    pub eval_error: Option<EvalError>,
    /// What evaluated the score when evaluation succeeded.
    pub engine: Option<ScoreEngine>,
}

impl ScoreCheck {
    /// Whether the score is clean enough to run: no error-level lint
    /// finding, and no evaluation failure. An informational note never
    /// fails a check, matching `lint::lint`'s own rule.
    pub fn is_ok(&self) -> bool {
        self.eval_error.is_none()
            && !self
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.level != Level::Note)
    }
}

/// Evaluate `source` once against `session`, with the mini-notation
/// compatibility fallback disabled, then lint it.
///
/// When sample checking is enabled, imports have up to five seconds to
/// finish before linting. Pending manifests still defer sound-name checks.
/// Cancellation interrupts that wait and makes the check unsuccessful.
///
/// `session` is spent by this call: it installs whatever `source` evaluates
/// to, with that evaluation's `samples()` registrations and diagnostics,
/// exactly as an ordinary one-shot evaluation would.
pub fn check_score(
    source: &str,
    language: Language,
    library: Option<&SampleLibrary>,
    session: &mut Session,
    cancellation: &AtomicBool,
) -> ScoreCheck {
    check_score_with(
        source,
        language,
        library,
        session,
        cancellation,
        &lint::LintContext::default(),
    )
}

/// [`check_score`] after a setup: `context` holds the names the setup
/// defined, which the session has already evaluated.
pub fn check_score_with(
    source: &str,
    language: Language,
    library: Option<&SampleLibrary>,
    session: &mut Session,
    cancellation: &AtomicBool,
    context: &lint::LintContext,
) -> ScoreCheck {
    // Only the chords of this check are its to report.
    let _ = rustel_core::voicings::take_unknown_chords();
    // Evaluated as play and export do. A score that defines no pattern plays
    // nothing: a note, not a refusal, since a score of visuals alone is right.
    let evaluated = session.evaluate_playable_cancellable(source, language, cancellation);
    let no_pattern = matches!(evaluated, Err(RuntimeError::NoPattern));
    let mut eval_error = evaluated.err().filter(|_| !no_pattern).map(|error| {
        let message = error.to_string();
        let line = extract_reported_line(&message);
        EvalError { message, line }
    });
    let engine = eval_error
        .is_none()
        .then(|| session.score_engine())
        .flatten();
    // A score can evaluate and still refuse when it is queried: a chunk
    // count or a Euclid step past its limit, or a KabelSalat graph that will
    // not build. Query its first cycle, as the first update would, so the
    // check reports what query and export would.
    let mut first_cycle = None;
    if eval_error.is_none() && !no_pattern && !cancellation.load(Ordering::Relaxed) {
        let thrown = match session.query_report(Fraction::ZERO, Fraction::ONE) {
            Ok(report) => {
                let thrown = query_refusal(&report);
                first_cycle = Some(report);
                thrown
            }
            Err(error) => Some(error.to_string()),
        };
        // A patterned argument can refuse only in a later cycle, as
        // `euclid(3, "<8 1000000>")` does in its second.
        let thrown = thrown.or_else(|| later_cycle_refusal(session, cancellation));
        // A stop that lands during the query is the check's cancellation,
        // reported as such below, not a fault of the score.
        if let Some(message) = thrown.filter(|_| !cancellation.load(Ordering::Relaxed)) {
            let line = extract_reported_line(&message);
            eval_error = Some(EvalError { message, line });
        }
    }
    let unvoiced = rustel_core::voicings::take_unknown_chords();
    // A Csound note renders only with the grant, so the check refuses it as
    // an export would.
    if eval_error.is_none()
        && let Some(report) = &first_cycle
        && report.haps.iter().any(|hap| {
            matches!(&hap.value, crate::hap_json::ValueJson::Raw(value) if crate::csound::plays_csound(value))
        })
        && let Err(error) = session.csound().require_permission()
    {
        eval_error = Some(EvalError {
            message: error.to_string(),
            line: None,
        });
    }
    if eval_error.is_none()
        && library.is_some()
        && !cancellation.load(Ordering::Relaxed)
        && let Some(samples) = session.sample_library()
        && samples.manifests_pending() > 0
    {
        samples.wait_until_idle_cancellable(Duration::from_secs(5), || {
            cancellation.load(Ordering::Relaxed)
        });
    }
    #[cfg(feature = "vst")]
    let refused = if cancellation.load(Ordering::Relaxed) {
        Vec::new()
    } else {
        refused_plugins(source, language, first_cycle.as_ref(), cancellation)
    };
    let context = &lint::LintContext {
        imports_ran: eval_error.is_none(),
        // The session holds the SynthDefs of the score and of what ran before.
        #[cfg(feature = "supercollider")]
        synths: session.supercollider_preset_names(),
        ..context.clone()
    };
    // Evaluation queues imports under the session's existing sample grants.
    // The linter judges only the sources the loader has finished publishing.
    let mut diagnostics = lint::lint_with(source, language, library, context);
    // A slider that the lint marks in the text stops the evaluation too.
    eval_error = eval_error.filter(|error| {
        !diagnostics.iter().any(|marked| {
            marked.level == Level::Value && error.message.contains(marked.message.as_str())
        })
    });
    #[cfg(feature = "vst")]
    diagnostics.extend(refused);
    unvoiced_chords(&unvoiced, source, &mut diagnostics);
    if no_pattern {
        diagnostics.push(Diagnostic {
            level: Level::Note,
            message: "the score defines no pattern, so it plays nothing".into(),
            from: 0,
            to: 0,
        });
    }
    if eval_error.is_none()
        && !cancellation.load(Ordering::Relaxed)
        && let Some(report) = &first_cycle
    {
        diagnostics.extend(talkit_settings(report, source));
        diagnostics.extend(ignored_loop_points(report, source));
        diagnostics.extend(refused_midi_controls(report, source));
        let with_samples = library.is_some();
        let invalid = voice_findings(
            session,
            source,
            with_samples,
            cancellation,
            &mut diagnostics,
        );
        // A control no voice can play, as `gain(Infinity)` or a roomsize
        // above 10, comes after the findings above, which can name it too.
        if !diagnostics
            .iter()
            .any(|diagnostic| diagnostic.level != Level::Note)
        {
            eval_error = invalid;
        }
    }
    #[cfg(feature = "hydra")]
    if eval_error.is_none() {
        eval_error = refused_sketch(session);
    }
    if eval_error.is_none() && cancellation.load(Ordering::Relaxed) {
        eval_error = Some(EvalError {
            message: RuntimeError::Cancelled.to_string(),
            line: None,
        });
    }
    ScoreCheck {
        diagnostics,
        eval_error,
        engine,
    }
}

/// What a query that returned says against the score: a throw, or a
/// failure that left the rest of the cycle playing.
fn query_refusal(report: &crate::hap_json::QueryReport) -> Option<String> {
    let threw = report
        .query_threw
        .as_ref()
        .map(|message| format!("the pattern threw while querying: {message}"));
    threw.or_else(|| {
        report.failed_in_part.as_ref().map(|message| {
            format!("the pattern hit an error while querying, and the rest plays: {message}")
        })
    })
}

/// How many cycles a check queries for a refusal. A pattern with a longer
/// period can still refuse past them.
const CHECKED_CYCLES: i64 = 8;

/// What the first query after cycle zero that fails says, with its cycle.
fn later_cycle_refusal(session: &mut Session, cancellation: &AtomicBool) -> Option<String> {
    for cycle in 1..CHECKED_CYCLES {
        if cancellation.load(Ordering::Relaxed) {
            return None;
        }
        let begin = Fraction::from(cycle as i32);
        let end = Fraction::from(cycle as i32 + 1);
        let thrown = match session.query_report(begin, end) {
            Ok(report) => query_refusal(&report),
            Err(error) => Some(error.to_string()),
        };
        if let Some(message) = thrown {
            return Some(format!("cycle {cycle}: {message}"));
        }
    }
    None
}

/// Reports the chords that a `voicing()` of the checked cycles found no notes
/// for, with the words an export uses. The lint already names a chord that
/// the text gives to its `voicing()`. A chord can also reach it through a
/// function, or have a name that the score builds.
fn unvoiced_chords(chords: &[String], source: &str, diagnostics: &mut Vec<Diagnostic>) {
    for chord in chords {
        if names(diagnostics, chord) {
            continue;
        }
        let place = [chord.as_str(), "voicing"].into_iter().find_map(|word| {
            source
                .match_indices(word)
                .find(|(at, _)| lint::blanked_at(source, *at) != Some(lint::Blanked::Comment))
                .map(|(at, word)| at..at + word.len())
        });
        let place = place.unwrap_or(0..0);
        diagnostics.push(Diagnostic {
            level: Level::Value,
            message: format!("cannot voice chord \"{chord}\" - it is silent"),
            from: place.start,
            to: place.end,
        });
    }
}

/// The reason the visuals of the score draw nothing, as Studio gives it.
#[cfg(feature = "hydra")]
fn refused_sketch(session: &mut Session) -> Option<EvalError> {
    let candidate = session.take_pending_hydra()?;
    let message = match crate::hydra::HydraUpdate::from_candidate(&candidate) {
        Ok(update) => update.refused_chain()?,
        Err(message) => message,
    };
    Some(EvalError {
        message,
        line: None,
    })
}

/// Adds what the voice stage says of the notes of the first cycle, in the
/// words of a render: a note its soundfont has no zone for, a plugin call the
/// host does not serve, and a control that plays as something else. Each
/// sentence comes one time, at the first note that has it. Gives the first
/// control that no voice can play.
fn voice_findings(
    session: &Session,
    source: &str,
    with_samples: bool,
    cancellation: &AtomicBool,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<EvalError> {
    let ask = || {
        let voices = session.checked_voices(Fraction::ZERO, Fraction::ONE);
        voices.unwrap_or_default()
    };
    let samples = session.sample_library().filter(|_| with_samples);
    let mut voices = ask();
    // Asking is what starts the fetch of a sound. The voice says the rest
    // once the sound is in.
    if let Some(samples) = samples
        && voices
            .iter()
            .any(|voice| matches!(voice.refusal, Some(VoiceError::SampleLoading(_))))
    {
        samples.wait_until_idle_cancellable(Duration::from_secs(5), || {
            cancellation.load(Ordering::Relaxed)
        });
        voices = ask();
    }
    // A `samples()` still on its way may name the sound.
    let knows_sounds = samples.is_some_and(|samples| samples.manifests_pending() == 0);
    let mut invalid = None;
    for voice in voices {
        let (from, to) = voice.place.unwrap_or((0, 0));
        let (from, to) = (char_floor(source, from), char_floor(source, to));
        let outside = match voice.refusal {
            Some(VoiceError::NoteOutsideFont(message)) if knows_sounds => Some(message),
            Some(VoiceError::InvalidControl(message)) if invalid.is_none() => {
                invalid = Some(EvalError {
                    message: format!("the score contains an invalid audio control ({message})"),
                    line: voice
                        .place
                        .map(|_| source[..from].matches('\n').count() + 1),
                });
                None
            }
            _ => None,
        };
        let notices = voice.notices.iter();
        let said = notices.filter_map(|notice| notice_finding(notice, knows_sounds, diagnostics));
        let said: Vec<_> = said
            .chain(outside.map(|message| (Level::Value, message)))
            .collect();
        for (level, message) in said {
            let notes = || diagnostics.iter().filter(|said| said.level == Level::Note);
            if diagnostics.iter().any(|said| said.message == message)
                || (level == Level::Note && notes().count() >= MAX_NOTE_FINDINGS)
            {
                continue;
            }
            diagnostics.push(Diagnostic {
                level,
                message,
                from,
                to,
            });
        }
    }
    invalid
}

/// The finding for what a voice plays without. A plugin, a preset or a
/// parameter that is not there is an issue, as in the plugin calls the lint
/// reads. Each other control plays, so its finding is a note. `None` for a
/// notice that `diagnostics` already covers, or that is about the state of
/// the samples on this machine.
fn notice_finding(
    notice: &rustel_voice::VoiceNotice,
    knows_sounds: bool,
    diagnostics: &[Diagnostic],
) -> Option<(Level, String)> {
    let about = |kind: &str| notice.record.get(kind);
    if about("vst_skipped").is_some() {
        // `vst skipped: ...` for a call, `vst value skipped: ...` for a value.
        let (_, reason) = notice.message.split_once(" skipped: ")?;
        if reason.starts_with("a note carries ") {
            return Some((Level::Note, reason.to_owned()));
        }
        let named = reason.rsplit('\'').nth(1);
        return (!named.is_some_and(|word| names(diagnostics, word)))
            .then(|| (Level::Value, reason.to_owned()));
    }
    if about("sample_hidden").is_some() {
        return None;
    }
    if let Some(response) = about("ir_fallback") {
        let state = response.get("state").and_then(serde_json::Value::as_str);
        if !knows_sounds || state != Some("unknown") {
            return None;
        }
    }
    Some((Level::Note, notice.message.clone()))
}

/// Whether a finding already has `word` between quotes.
fn names(diagnostics: &[Diagnostic], word: &str) -> bool {
    diagnostics.iter().any(|diagnostic| {
        let bytes = diagnostic.message.as_bytes();
        let quoted = |at: usize| matches!(bytes.get(at), Some(b'"' | b'\''));
        diagnostic
            .message
            .match_indices(word)
            .any(|(at, _)| at > 0 && quoted(at - 1) && quoted(at + word.len()))
    })
}

/// The most findings of one kind that a check takes from the notes: a
/// patterned value that is out of range is one mistake, with a different
/// number on each note.
const MAX_NOTE_FINDINGS: usize = 8;

/// The `talkit` notes of the first cycle whose text or settings a render
/// refuses, in the words the render uses, one time each. A note sent to
/// MIDI, OSC or serial speaks nothing here, so it is not judged. A phrase in
/// single quotes has no place of its own: the finding marks the first
/// `talkit(` of the score.
fn talkit_settings(report: &crate::hap_json::QueryReport, source: &str) -> Vec<Diagnostic> {
    let mut said = std::collections::HashSet::new();
    let mut diagnostics = Vec::new();
    let first_call = source.find("talkit(").map(|at| (at, at + "talkit".len()));
    for hap in report.haps.iter().filter(|hap| hap.has_onset) {
        let crate::hap_json::ValueJson::Raw(value) = &hap.value else {
            continue;
        };
        if ["midiport", "oscport", "serialport"]
            .iter()
            .any(|key| value.get(*key).is_some_and(|port| !port.is_null()))
        {
            continue;
        }
        let Some(message) = rustel_voice::talkit_refusal(value) else {
            continue;
        };
        if !said.insert(message.clone()) {
            continue;
        }
        let (from, to) = hap
            .context
            .first()
            .copied()
            .or(first_call)
            .unwrap_or((0, 0));
        diagnostics.push(Diagnostic {
            level: Level::Value,
            message,
            from: char_floor(source, from),
            to: char_floor(source, to),
        });
        if diagnostics.len() == MAX_NOTE_FINDINGS {
            break;
        }
    }
    diagnostics
}

/// A note for the first sample in the first cycle whose loop points loop
/// the whole sample. The score plays, so it is not a refusal.
fn ignored_loop_points(report: &crate::hap_json::QueryReport, source: &str) -> Option<Diagnostic> {
    report
        .haps
        .iter()
        .filter(|hap| hap.has_onset)
        .find_map(|hap| {
            let crate::hap_json::ValueJson::Raw(value) = &hap.value else {
                return None;
            };
            let (begin, end) = rustel_voice::ignored_loop_points(value)?;
            let (from, to) = hap.context.first().copied().unwrap_or((0, 0));
            Some(Diagnostic {
                level: Level::Note,
                message: format!(
                    "loopBegin {begin} and loopEnd {end} make no loop, so the whole sample loops"
                ),
                from: char_floor(source, from),
                to: char_floor(source, to),
            })
        })
}

/// For each MIDI control whose value can send no message, a note at the
/// first note in the first cycle with such a value. The note plays, with no
/// message for the control.
fn refused_midi_controls(
    report: &crate::hap_json::QueryReport,
    source: &str,
) -> impl Iterator<Item = Diagnostic> {
    crate::midi_onset::REFUSALS
        .iter()
        .filter_map(move |refused| {
            report
                .haps
                .iter()
                .filter(|hap| hap.has_onset)
                .find_map(|hap| {
                    let crate::hap_json::ValueJson::Raw(value) = &hap.value else {
                        return None;
                    };
                    let message = refused(value.as_object()?)?;
                    let (from, to) = hap.context.first().copied().unwrap_or((0, 0));
                    Some(Diagnostic {
                        level: Level::Note,
                        message,
                        from: char_floor(source, from),
                        to: char_floor(source, to),
                    })
                })
        })
}

/// The plugin calls of the live code that the plugin host refuses for
/// their name or their kind, as a render skips them. The host loads each
/// plugin the code names, as an export does, so the lint then judges the
/// keys and the preset of each call. The lint reads the calls of JavaScript
/// only. The host also loads each plugin the notes name, so the voice stage
/// can judge the calls of another language and a name in a variable.
#[cfg(feature = "vst")]
fn refused_plugins(
    source: &str,
    language: Language,
    first_cycle: Option<&crate::hap_json::QueryReport>,
    cancellation: &AtomicBool,
) -> Vec<Diagnostic> {
    let plugins = match language {
        Language::Strudel => lint::live_plugins(source),
        _ => Vec::new(),
    };
    let mut calls: Vec<_> = plugins
        .iter()
        .map(|plugin| (plugin.name.as_str(), plugin.instrument))
        .collect();
    let notes = first_cycle.into_iter().flat_map(|report| &report.haps);
    for hap in notes.filter(|hap| hap.has_onset) {
        if let crate::hap_json::ValueJson::Raw(value) = &hap.value {
            for call in crate::vst::called_plugins(value) {
                if !calls.contains(&call) {
                    calls.push(call);
                }
            }
        }
    }
    crate::vst::refused_calls(&calls, || cancellation.load(Ordering::Relaxed))
        .into_iter()
        .filter_map(|(at, message)| {
            let name_at = &plugins.get(at)?.name_at;
            Some(Diagnostic {
                level: Level::Value,
                message,
                from: name_at.start,
                to: name_at.end,
            })
        })
        .collect()
}

/// `at`, moved back to the start of the character it falls in, and no
/// further than the end of `source`.
fn char_floor(source: &str, at: usize) -> usize {
    let mut at = at.min(source.len());
    while !source.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Pull the line number back out of a `" - line N"` or `" - line N, column
/// C"` suffix, the shape the JS host writes. A message without that exact
/// marker reports no line.
fn extract_reported_line(message: &str) -> Option<usize> {
    let (_, after) = message.rsplit_once(" - line ")?;
    let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_without_samples(source: &str) -> ScoreCheck {
        let mut session = Session::new().expect("session");
        let cancellation = AtomicBool::new(false);
        check_score(source, Language::Strudel, None, &mut session, &cancellation)
    }

    /// A slider that cannot be a control is one finding of the check, and no
    /// evaluation plays the score, whatever the command.
    #[test]
    fn a_faulty_slider_is_one_finding_and_stops_every_evaluation() {
        let source = "$: s(\"bd\")\n$: s(\"hh\").gain(slider(1.5, 0, 1))";
        let check = check_without_samples(source);
        assert!(check.eval_error.is_none(), "{check:?}");
        let [finding] = check.diagnostics.as_slice() else {
            panic!("one finding: {check:?}");
        };
        let refused = Session::new().expect("session").evaluate(source);
        let error = refused.expect_err("refused").to_string();
        assert!(error.contains(&finding.message), "{error}");
        assert_eq!(extract_reported_line(&error), Some(2), "{error}");
    }

    /// Without samples, a check does not judge what only a library can
    /// answer: the slot of a named bus, or a stretched sample.
    #[test]
    fn a_check_without_samples_takes_a_named_bus_and_a_stretched_sample() {
        for source in [
            r#"note("c4").s("sine").bus("drums")"#,
            r#"s("bus:drums")"#,
            r#"s("bus").n("drums")"#,
            r#"note("c4").s("sine").bmod({ b: "drums", control: "lpf" })"#,
            r#"s("bd").timeStretch(2)"#,
        ] {
            let check = check_without_samples(source);
            assert!(check.is_ok(), "{source}: {check:?}");
        }
        let past_the_last = check_without_samples(r#"note("c4").s("sine").bus(99)"#);
        assert!(!past_the_last.is_ok(), "{past_the_last:?}");
    }

    /// A MIDI control whose value sends no message is a note at the first
    /// event that has it. The score is right, because its notes play.
    #[test]
    fn a_midi_control_that_sends_no_message_is_noted() {
        for (controls, said) in [
            (
                r#"nrpnn("1:128").nrpv("64")"#,
                "nrpnn 1:128 is not two whole numbers from 0 to 127, so no NRPN is sent",
            ),
            (
                r#"nrpnn(1).nrpv(64)"#,
                "nrpnn 1 is not two whole numbers from 0 to 127, so no NRPN is sent",
            ),
            (
                r#"nrpnn("1:8").nrpv("64:128")"#,
                "nrpv 64:128 is not one or two numbers from 0 to 127, so no NRPN is sent",
            ),
            (
                r#"ccn(128).ccv(1)"#,
                "ccn 128 is not a controller number from 0 to 127, so no controller message is sent",
            ),
            (
                r#"progNum(128)"#,
                "progNum 128 is not a program number from 0 to 127, so it selects no program",
            ),
        ] {
            let check = check_without_samples(&format!(r#"note("c4 e4").{controls}.midi()"#));
            let messages: Vec<_> = check
                .diagnostics
                .iter()
                .map(|note| (note.level, note.message.as_str()))
                .collect();
            assert_eq!(messages, [(Level::Note, said)], "{controls}");
            assert!(check.is_ok(), "{controls}");
        }
        let right = check_without_samples(r#"note("c4").nrpnn("1:8").nrpv("64:1").midi()"#);
        assert!(right.diagnostics.is_empty(), "{right:?}");
    }

    /// The check says what a render says of a note. A control that plays as
    /// something else is a note, and a voice that does not play is an error.
    #[test]
    fn a_check_says_what_the_voices_of_the_first_cycle_say() {
        let source = "note(\"c4 e4\").s(\"sine\").gain(\"bogus\")";
        let word = check_without_samples(source);
        assert!(word.is_ok(), "{word:?}");
        let [said] = &word.diagnostics[..] else {
            panic!("one note for the two events: {word:?}");
        };
        assert_eq!(said.level, Level::Note);
        assert_eq!(
            said.message,
            "gain \"bogus\" is not a number, falling back to 1"
        );
        assert_eq!(&source[said.from..said.to], "bogus");
        // A note for another instrument has no local voice.
        let elsewhere = check_without_samples("note(\"c4\").gain(\"bogus\").midi()");
        assert!(elsewhere.diagnostics.is_empty(), "{elsewhere:?}");
        #[cfg(feature = "supercollider")]
        {
            let unknown = check_without_samples("// a\nnote(\"c4\").scsynth(\"nosuchdef\")");
            let error = unknown.eval_error.expect("no such SynthDef");
            assert!(
                error.message.contains("unknown SynthDef 'nosuchdef'"),
                "{error:?}"
            );
            assert_eq!(error.line, Some(2));
        }
    }

    /// A sketch that Studio refuses fails the check. A chain that a later
    /// call replaces draws nothing, so it is no fault.
    #[cfg(feature = "hydra")]
    #[test]
    fn a_sketch_that_studio_refuses_fails_the_check() {
        let sketch = |code: &str| {
            let setup = "await initHydra()\nconst x = 5";
            check_without_samples(&format!("{setup}\n{code}\n$: note(\"c4\")"))
        };
        for (code, words) in [
            (
                "osc(() => time + x).out()",
                "`x` is not something this compiles",
            ),
            (
                "speed = 1001\nosc(6).out()",
                "speed must be from -1000 to 1000",
            ),
        ] {
            let error = sketch(code).eval_error.expect("a refusal");
            assert!(error.message.contains(words), "{error:?}");
        }
        for code in [
            "osc(() => time + 5).out()",
            "osc(() => time + x).out(o1)\nosc(4).out(o1)",
            "osc(() => time + x).out()\nhush()",
        ] {
            let check = sketch(code);
            assert!(check.is_ok(), "{code}: {check:?}");
        }
    }

    /// The engine finds a chord with no voicing where the text alone does
    /// not say which chord a `voicing()` gets.
    #[test]
    fn a_chord_that_the_engine_cannot_voice_is_a_finding() {
        for source in [
            "// Cfoo\nconst voiced = p => p.voicing()\n$: voiced(chord(\"Cfoo\"))",
            "$: chord(\"C^7\")\n  .voicing()\n$: chord(\"Cfoo\").layer(x => x.voicing())",
        ] {
            let check = check_without_samples(source);
            assert_eq!(check.diagnostics.len(), 1, "{source}: {check:?}");
            let finding = &check.diagnostics[0];
            assert_eq!(finding.level, Level::Value);
            assert_eq!(
                finding.message,
                "cannot voice chord \"Cfoo\" - it is silent"
            );
            assert_eq!(source[..finding.from].matches('\n').count(), 2, "{source}");
        }
        // The lint names this one, and the engine does not repeat it.
        let named = check_without_samples("chord(\"Cfoo\").voicing()");
        assert_eq!(named.diagnostics.len(), 1, "{named:?}");
        let bass = check_without_samples("chord(\"Cfoo\").rootNotes(2)");
        assert!(bass.is_ok(), "{bass:?}");
    }

    /// A SynthDef that a setup defines is a sound of the scores after it.
    #[cfg(feature = "supercollider")]
    #[test]
    fn a_synthdef_of_a_setup_is_a_sound() {
        let library = SampleLibrary::empty();
        library
            .register_trusted_custom(r#"{"kick":["http://127.0.0.1:9/a.wav"]}"#, None)
            .expect("bank");
        let mut session = Session::new().expect("session");
        session
            .evaluate_prebake(r"scd`SynthDef(\bell, { Out.ar(0, SinOsc.ar(440)) }).add;`")
            .expect("setup");
        let mut check = |source| {
            let cancellation = AtomicBool::new(false);
            let library = Some(&library);
            check_score(
                source,
                Language::Strudel,
                library,
                &mut session,
                &cancellation,
            )
        };
        let right = check(r#"note("c4").s("bell")"#);
        assert!(right.is_ok(), "{right:?}");
        let wrong = check(r#"note("c4").s("belll")"#);
        assert_eq!(
            wrong.diagnostics[0].message,
            "unknown sound \"belll\" - did you mean \"bell\"?"
        );
    }

    /// A position inside a character moves back to its start, so a
    /// finding never cuts the score's text in two.
    #[test]
    fn a_finding_starts_on_a_character() {
        let source = "// 🎵\nnote(\"c2\")";
        assert_eq!(char_floor(source, 4), 3);
        assert_eq!(char_floor(source, 3), 3);
        assert_eq!(char_floor(source, 999), source.len());
    }

    #[test]
    fn extracts_a_line_ahead_of_a_column() {
        assert_eq!(
            extract_reported_line("SyntaxError: unexpected token - line 3, column 5"),
            Some(3)
        );
    }
}
