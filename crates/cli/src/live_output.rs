//! Live stderr formatting and machine-readable event output.

use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(not(feature = "device-audio"), allow(dead_code))]
#[repr(u8)]
pub(crate) enum LiveDetail {
    Essential = 0,
    Verbose = 1,
    Debug = 2,
}

/// Controls live diagnostics on stderr independently of session recordings.
///
/// `--json` changes the format while verbosity still selects events.
/// The live-UI protocol receives every event, regardless of verbosity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LiveOutput {
    pub(crate) verbosity: u8,
    /// The live-UI protocol: every event, filtered by nothing.
    pub(crate) protocol: bool,
    /// Objects rather than sentences.
    pub(crate) json: bool,
}

impl LiveOutput {
    pub(crate) const JSON_VERBOSITY: u8 = 3;

    pub(crate) fn new(verbosity: u8, protocol: bool, json: bool) -> Self {
        Self {
            verbosity,
            protocol,
            json,
        }
    }

    pub(crate) fn event(self, detail: LiveDetail, event: serde_json::Value) {
        if quiet_asked() && !self.protocol {
            return;
        }
        if let Some(line) = self.render(detail, &event) {
            eprintln!("{line}");
        }
    }

    /// Whether what leaves here is machine-readable.
    pub(crate) fn structured(self) -> bool {
        self.protocol || self.json || self.verbosity >= Self::JSON_VERBOSITY
    }

    /// Direct session logging bypasses the quiet check in `event`.
    #[cfg(feature = "device-audio")]
    pub(crate) fn direct_logging(self) -> bool {
        self.protocol || (self.structured() && !quiet_asked())
    }

    #[cfg(feature = "device-audio")]
    pub(crate) fn enabled(self, detail: LiveDetail) -> bool {
        self.structured() || self.verbosity >= detail as u8
    }

    pub(crate) fn render(self, detail: LiveDetail, event: &serde_json::Value) -> Option<String> {
        // How much, then in what form. Only the protocol skips the first
        // question: its consumer asked for the stream, not for a reading of
        // it. `-vvv` passes everything here anyway, being past the deepest
        // detail there is, so the shorthand still means what it did.
        if !self.protocol && self.verbosity < detail as u8 {
            return None;
        }
        // Structured JSON is left as is; human lines show control and bidi
        // characters as visible stand-ins.
        if self.structured() {
            return Some(event.to_string());
        }
        human_live_event(event, self.verbosity).map(|line| style::safe_source(&line))
    }
}

pub(crate) fn human_live_event(event: &serde_json::Value, verbosity: u8) -> Option<String> {
    fn string<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a str> {
        value.get(key)?.as_str()
    }
    // A score that the script engine runs costs more time and memory than
    // a native one, so the line says it, with the line of the score that
    // needs the engine. A native score needs no word.
    fn script_engine(value: &serde_json::Value) -> String {
        if string(value, "engine") != Some("script") {
            return String::new();
        }
        match value.get("script_line").and_then(serde_json::Value::as_u64) {
            Some(line) => format!(" · script engine, line {line} needs it"),
            None => " · script engine".to_owned(),
        }
    }

    if let Some(live) = event.get("live") {
        return match string(live, "status")? {
            "started" => {
                let path = string(live, "path").unwrap_or("score");
                let engine = script_engine(live);
                if verbosity == 0 {
                    Some(format!("Started {path}{engine}"))
                } else {
                    let device = string(live, "device").unwrap_or("audio device");
                    let sample_rate = live
                        .get("sample_rate")
                        .and_then(serde_json::Value::as_u64)
                        .map(|rate| format!(" at {rate} Hz"))
                        .unwrap_or_default();
                    Some(format!("Started {path} on {device}{sample_rate}{engine}"))
                }
            }
            // A run that ended on its own -- a finished `--duration`, a host
            // calling stop -- says so, because otherwise it just stops
            // printing and leaves the player wondering. An INTERRUPTED one
            // has already said "Playback stopped, letting the tail ring
            // out": a bare "Stopped" under that only repeats the half they
            // had read, so it is left out rather than the line being
            // dropped for everyone.
            "stopped" => (!live
                .get("interrupted")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false))
            .then(|| "Stopped".to_owned()),
            "recycled" => Some(format!(
                "Restarted audio output {}",
                string(live, "device").unwrap_or("device")
            )),
            _ => None,
        };
    }

    if let Some(reload) = event.get("reload") {
        let path = string(reload, "path").unwrap_or("score");
        return match string(reload, "status")? {
            "installed" => Some(format!("Updated {path}{}", script_engine(reload))),
            "rejected" => Some(format!(
                "Update failed for {path}: {}",
                string(reload, "message").unwrap_or("the score was rejected")
            )),
            _ => None,
        };
    }

    if let Some(room) = event.get("room") {
        let message = string(room, "message")?;
        return Some(if string(room, "response") == Some("custom") {
            message.to_owned()
        } else {
            format!("warning: {message}")
        });
    }
    if let Some(error) = event.get("live_error") {
        let message = string(error, "message").unwrap_or("live playback failed");
        // A `.log()` line is score output, one line per note that sounds.
        // Print the text as the score wrote it. An "Error:" prefix would
        // suggest that the run failed.
        if string(error, "kind") == Some("log") {
            return Some(message.to_owned());
        }
        // A sound the library is still fetching is not a fault of anything:
        // the set is playing and it joins when it lands. This used to print
        // as "Error:" beside the real ones, which on a save that introduces
        // a new sound reads as the save having failed when it took. A plugin
        // copy still loading is waiting too: the last score plays on, and the
        // save plays when the copy is ready.
        if matches!(
            string(error, "kind"),
            Some(
                rustel_runtime::SAMPLE_LOADING_DIAGNOSTIC
                    | rustel_runtime::SAMPLE_AWAITED_DIAGNOSTIC
            )
        ) {
            return Some(format!("waiting: {message}"));
        }
        // A sound that could not be fetched is skipped and the set plays
        // on: a warning, not an error, so a 404 on one soundfont does not
        // read as the run having died. A refused voice is the same news:
        // that layer stays silent and the rest plays. A score that failed
        // to compile is still an error, recoverable or not: the musician
        // has to act.
        // A serial baud that could not change mid-set is reported once and
        // the writes go out at the open baud: news, not a failure. So are
        // serial writes refused, dropped late or rejected: the set plays on.
        // A plugin line is a warning too: the note plays with no plugin or
        // with one value less. So is a live output that fell behind and
        // resumed at the present: the run plays on. So is a bundled sound
        // that plays in place of a file with the same name.
        if matches!(
            string(error, "kind"),
            Some(
                "voice-refused"
                    | "serial-baud"
                    | "serial-trouble"
                    | "live-recovered"
                    | "audition"
                    | rustel_runtime::IR_FALLBACK_DIAGNOSTIC
                    | rustel_runtime::PLUGIN_DIAGNOSTIC
                    | rustel_runtime::SAMPLE_HIDDEN_DIAGNOSTIC
            )
        ) {
            return Some(format!("warning: {message}"));
        }
        // A serial port still opening is waiting, like a sound still
        // loading: an offline Bluetooth adapter answers in seconds and then
        // works, and its writes wait for it meanwhile.
        if string(error, "kind") == Some("serial-opening") {
            return Some(format!("waiting: {message}"));
        }
        let skipped_sound = string(error, "kind") == Some("sample-failed");
        return Some(if skipped_sound {
            format!("warning: {message} - skipped, the set plays on")
        } else {
            format!("Error: {message}")
        });
    }

    if let Some(clock) = event.get("midi_clock") {
        let port = string(clock, "port").unwrap_or("port");
        return match string(clock, "status")? {
            "out" => Some(format!(
                "MIDI clock out to {port} - the hardware follows rustel"
            )),
            "in" => Some(format!("Following MIDI clock from {port}")),
            "locked" => Some(format!("Locked to the MIDI clock from {port}")),
            "lost" => Some(format!("Lost the MIDI clock from {port}")),
            "echo" => Some(format!(
                "warning: the MIDI clock from {port} is rustel's own clock out - not followed"
            )),
            _ => None,
        };
    }

    // What opened, once: the host, the device and the buffer's real cost.
    // This is essential detail, so the human form prints it at the default
    // verbosity, as the structured form does.
    if let Some(audio) = event.get("audio").and_then(serde_json::Value::as_str) {
        return Some(format!("Audio out {audio}"));
    }

    if let Some(input) = event.get("audio_input") {
        let name = string(input, "device").unwrap_or("input");
        return match string(input, "status")? {
            "open" => Some(
                match input.get("channels").and_then(serde_json::Value::as_u64) {
                    Some(1) => format!("Audio in {name} - 1 channel; s(\"in\") plays it"),
                    Some(channels) => format!(
                        "Audio in {name} - {channels} channels; s(\"in\") plays the first, \
                         in:1 the next"
                    ),
                    None => format!("Audio in {name}"),
                },
            ),
            _ => None,
        };
    }

    #[cfg(feature = "hydra")]
    if let Some(hydra) = event.get("hydra") {
        return Some(format!(
            "Note: {}",
            string(hydra, "message").unwrap_or("this score draws visuals")
        ));
    }

    if let Some(replay) = event.get("replay") {
        let session = string(replay, "session").unwrap_or("session");
        if verbosity == 0 {
            return Some(format!("Replaying {session}"));
        }
        let saves = replay
            .get("saves")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let duration = replay
            .get("duration_secs")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(0.0);
        return Some(format!(
            "Replaying {session} ({saves} saves, {duration:.1}s)"
        ));
    }

    if let Some(save) = event.get("replay_save") {
        let at = save
            .get("t")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(0.0);
        return Some(format!("The save at {at:.3}s was rejected when recorded"));
    }

    if let Some(recording) = event.get("session_recording") {
        if string(recording, "status") == Some("unavailable") {
            return Some(format!(
                "Warning: session recording unavailable: {}",
                string(recording, "message").unwrap_or("unknown error")
            ));
        }
        return Some(format!(
            "Recording session to {}",
            string(recording, "path").unwrap_or("session file")
        ));
    }

    if let Some(samples) = event.get("sample_library") {
        return Some(format!(
            "Warning: sample library unavailable: {}",
            string(samples, "message").unwrap_or("unknown error")
        ));
    }

    if let Some(warmup) = event.get("sample_warmup") {
        return Some(format!(
            "Prepared {} sample files in {} ms",
            warmup
                .get("files")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
            warmup
                .get("waited_ms")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0)
        ));
    }

    if let Some(settle) = event.get("device_settle") {
        let waited = settle
            .get("waited_ms")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        return Some(
            if settle
                .get("settled")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            {
                format!("Audio device settled in {waited} ms")
            } else {
                format!("Audio device did not settle after {waited} ms")
            },
        );
    }

    if let Some(stopping) = event.get("stopping") {
        return Some(format!(
            "Playback stopped, {}",
            string(stopping, "message").unwrap_or("letting the tail ring out")
        ));
    }

    if let Some(stopped) = event.get("stopped") {
        return Some(format!(
            "Audio tail: {}",
            string(stopped, "message").unwrap_or("finished")
        ));
    }

    if let Some(pressure) = event.get("engine_pressure") {
        let Some(status) = pressure.get("status").filter(|value| !value.is_null()) else {
            return Some("Load: unavailable".into());
        };
        let percent = |section: &str| {
            pressure
                .get(section)
                .and_then(|value| value.get("slow_load_basis_points"))
                .and_then(serde_json::Value::as_u64)
                .map(|basis_points| (basis_points + 50) / 100)
                .unwrap_or(0)
        };
        let voices = pressure.get("voices");
        let active_voices = voices
            .and_then(|value| value.get("active"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let voice_capacity = voices
            .and_then(|value| value.get("semantic_capacity"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let cover_ms = pressure
            .get("scheduler")
            .and_then(|value| value.get("cover_end_nanos"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
            / 1_000_000;
        return Some(format!(
            "Load: {} (DSP {}%, scheduler {}%, voices {active_voices}/{voice_capacity}, cover {cover_ms}ms)",
            string(status, "message").unwrap_or("unknown"),
            percent("dsp"),
            percent("scheduler"),
        ));
    }

    if let Some(load) = event.get("live_load") {
        let busy = load
            .get("producer_busy")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(0.0)
            * 100.0;
        return Some(format!(
            "Load: {} ({busy:.1}% producer)",
            string(load, "verdict").unwrap_or("unknown")
        ));
    }

    if let Some(midi) = event.get("midi_published") {
        return Some(format!(
            "Published MIDI port {}",
            string(midi, "port").unwrap_or("unknown")
        ));
    }

    if let Some(capture) = event.get("debug_capture") {
        return Some(format!(
            "Warning: {}",
            string(capture, "message").unwrap_or("debug capture failed")
        ));
    }

    event
        .as_object()?
        .values()
        .find_map(|body| string(body, "message"))
        .map(|message| format!("Warning: {message}"))
}

#[cfg(test)]
mod live_output_contract_tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn update_checks_require_an_interactive_human_command() {
        let human =
            Cli::try_parse_from(["rustel", "check", "-e", "silence"]).expect("the arguments parse");
        assert!(human.checks_for_updates(true, false));
        assert!(!human.checks_for_updates(false, false));
        assert!(!human.checks_for_updates(true, true));

        for args in [
            vec!["check", "-e", "silence", "--no-update-check"],
            vec!["check", "-e", "silence", "--quiet"],
            vec!["check", "-e", "silence", "--no-input"],
            vec!["check", "-e", "silence", "--json"],
            vec!["check", "-e", "silence", "-vvv"],
            vec!["play", "song.strudel", "--ui-events"],
            vec!["play", "song.strudel", "--score-events"],
            vec!["play", "song.strudel", "--follow"],
            vec!["replay", "set.rustel-session", "--score-events"],
            vec!["replay", "set.rustel-session", "--follow"],
            vec![
                "trace",
                "song.strudel",
                "--device-audio",
                "--watch",
                "--score-events",
            ],
            vec!["watch-code"],
            vec!["samples", "cache"],
            vec!["samples", "clear"],
            vec!["serve-samples"],
            vec!["completions", "bash"],
            vec!["config", "get", "check_updates"],
            vec!["config", "set", "check_updates", "false"],
        ] {
            let cli = Cli::try_parse_from(std::iter::once("rustel").chain(args.clone()))
                .unwrap_or_else(|error| panic!("{args:?}: {error}"));
            assert!(!cli.checks_for_updates(true, false), "{args:?}");
        }
        #[cfg(feature = "studio")]
        {
            let studio = Cli::try_parse_from(["rustel", "studio"]).expect("the arguments parse");
            assert!(studio.checks_for_updates(true, false));
            for flag in ["--list-themes", "--probe-terminal", "--performance-events"] {
                let cli =
                    Cli::try_parse_from(["rustel", "studio", flag]).expect("the arguments parse");
                assert!(!cli.checks_for_updates(true, false), "{flag}");
            }
            for args in [vec!["rustel", "lsp"], vec!["rustel", "lsp", "--stdio"]] {
                let cli = Cli::try_parse_from(&args).expect("lsp parses");
                assert!(!cli.checks_for_updates(true, false), "{args:?}");
                assert!(!cli.wants_json(), "{args:?}");
            }
            let doc_all = Cli::try_parse_from(["rustel", "doc", "--all", "--json"])
                .expect("doc --all --json parses");
            assert!(doc_all.wants_json());
            assert!(
                Cli::try_parse_from(["rustel", "doc"]).is_err(),
                "doc needs either a name or --all"
            );
            assert!(
                Cli::try_parse_from(["rustel", "doc", "lpf", "--all"]).is_err(),
                "doc rejects name together with --all"
            );
        }
    }

    fn fixture() -> Vec<(LiveDetail, serde_json::Value)> {
        vec![
            (
                LiveDetail::Verbose,
                serde_json::json!({
                    "session_recording": {
                        "path": "take.rustel-session",
                        "keeps": "installed-saves",
                    }
                }),
            ),
            (
                LiveDetail::Verbose,
                serde_json::json!({
                    "sample_warmup": {
                        "files": 4,
                        "waited_ms": 23,
                    }
                }),
            ),
            (
                LiveDetail::Essential,
                serde_json::json!({
                    "live": {
                        "status": "started",
                        "path": "song.strudel",
                        "device": "Built-in Output",
                        "sample_rate": 48_000,
                        "stream_id": 9,
                    }
                }),
            ),
            (
                LiveDetail::Debug,
                serde_json::json!({
                    "live_load": {
                        "producer_busy": 0.125,
                        "steps": 500,
                        "verdict": "healthy",
                    }
                }),
            ),
            (
                LiveDetail::Essential,
                serde_json::json!({
                    "reload": {
                        "target": "score",
                        "path": "song.strudel",
                        "status": "installed",
                        "generation_before": 1,
                        "generation_after": 2,
                    }
                }),
            ),
            (
                LiveDetail::Essential,
                serde_json::json!({
                    "reload": {
                        "target": "score",
                        "path": "song.strudel",
                        "status": "rejected",
                        "generation_before": 2,
                        "generation_after": 2,
                        "error_kind": "evaluation",
                        "message": "javascript: Expected `)`",
                    }
                }),
            ),
            (
                LiveDetail::Essential,
                serde_json::json!({
                    "live": {
                        "status": "stopped",
                        "outcome_kind": "cancelled",
                        "stream_id": 9,
                    }
                }),
            ),
        ]
    }

    /// A score that the script engine runs says so where it starts and
    /// where a save installs it, with the line that needs the engine. A
    /// native score adds no word.
    #[test]
    fn a_score_in_the_script_engine_is_said_with_its_line() {
        let reload = |engine: &str, line: Option<u64>| {
            serde_json::json!({
                "reload": {
                    "path": "song.strudel",
                    "status": "installed",
                    "engine": engine,
                    "script_line": line,
                }
            })
        };
        let said = |event: &serde_json::Value| human_live_event(event, 0);
        assert_eq!(
            said(&reload("native", None)).as_deref(),
            Some("Updated song.strudel")
        );
        assert_eq!(
            said(&reload("script", Some(12))).as_deref(),
            Some("Updated song.strudel · script engine, line 12 needs it")
        );
        assert_eq!(
            said(&reload("script", None)).as_deref(),
            Some("Updated song.strudel · script engine")
        );
        let started = serde_json::json!({
            "live": {
                "status": "started",
                "path": "song.strudel",
                "engine": "script",
                "script_line": 3,
            }
        });
        assert_eq!(
            said(&started).as_deref(),
            Some("Started song.strudel · script engine, line 3 needs it")
        );
    }

    /// Playback and replay both accept `--json` and use the same live event stream.
    /// Test the parser so the accepted command forms stay consistent.
    #[test]
    fn a_replay_speaks_json_like_any_other_played_score() {
        let replay = Cli::try_parse_from([
            product::COMMAND_NAME,
            "replay",
            "set.rustel-session",
            "--json",
        ])
        .expect("a replay in json");
        assert!(replay.wants_json());
        let watched = Cli::try_parse_from([
            product::COMMAND_NAME,
            "play",
            "foo.strudel",
            "--watch",
            "--json",
        ])
        .expect("a watched score in json");
        assert!(watched.wants_json());
        // And neither is JSON without being asked.
        for args in [
            vec![product::COMMAND_NAME, "replay", "set.rustel-session"],
            vec![product::COMMAND_NAME, "play", "foo.strudel", "--watch"],
        ] {
            assert!(
                !Cli::try_parse_from(args).expect("plain").wants_json(),
                "human is what a person gets by default"
            );
        }
    }

    /// `--json` selects the output format; verbosity selects the event detail.
    /// The hidden live-UI protocol receives all events regardless of verbosity.
    #[test]
    fn json_picks_the_form_and_v_picks_the_volume() {
        let quiet = rendered(LiveOutput::new(0, false, true));
        let loud = rendered(LiveOutput::new(2, false, true));
        assert!(
            quiet.len() < loud.len(),
            "-vv says more than none: {} vs {}",
            quiet.len(),
            loud.len()
        );
        for line in quiet.iter().chain(&loud) {
            serde_json::from_str::<serde_json::Value>(line)
                .unwrap_or_else(|_| panic!("--json emitted a human line: {line}"));
        }
        // The same events either way; only the words change.
        assert_eq!(
            quiet.len(),
            rendered(LiveOutput::new(0, false, false)).len()
        );
        assert_eq!(loud.len(), rendered(LiveOutput::new(2, false, false)).len());

        // The protocol is not a reading and keeps everything.
        let protocol = rendered(LiveOutput::new(0, true, false));
        assert!(
            protocol.len() > quiet.len(),
            "--ui-events is the whole stream: {} vs {}",
            protocol.len(),
            quiet.len()
        );
        assert_eq!(protocol.len(), fixture().len());
        // And `-vvv` still means everything, being past the deepest detail.
        assert_eq!(
            rendered(LiveOutput::new(3, false, false)).len(),
            fixture().len()
        );
    }

    fn rendered(output: LiveOutput) -> Vec<String> {
        fixture()
            .iter()
            .filter_map(|(detail, event)| output.render(*detail, event))
            .collect()
    }

    fn assert_human(lines: &[String]) {
        for line in lines {
            assert!(
                serde_json::from_str::<serde_json::Value>(line).is_err(),
                "human verbosity emitted a JSON diagnostic: {line}"
            );
        }
    }

    #[test]
    fn compact_verbosity_counts_work_before_and_after_a_subcommand() {
        for (args, expected) in [
            (
                vec![product::COMMAND_NAME, "query", "-v", "-e", "pure(1)"],
                1,
            ),
            (
                vec![product::COMMAND_NAME, "query", "-e", "pure(1)", "-vv"],
                2,
            ),
            (
                vec![product::COMMAND_NAME, "query", "-vvv", "-e", "pure(1)"],
                3,
            ),
        ] {
            let parsed = Cli::try_parse_from(&args)
                .unwrap_or_else(|error| panic!("could not parse {args:?}: {error}"));
            assert_eq!(parsed.verbose, expected, "{args:?}");
            assert!(matches!(parsed.command, Command::Query { .. }));
        }

        for args in [
            vec![
                product::COMMAND_NAME,
                "-vv",
                "play",
                "song.strudel",
                "--watch",
            ],
            vec![
                product::COMMAND_NAME,
                "play",
                "song.strudel",
                "--watch",
                "-vv",
            ],
        ] {
            let parsed = Cli::try_parse_from(&args)
                .unwrap_or_else(|error| panic!("could not parse {args:?}: {error}"));
            assert_eq!(parsed.verbose, 2, "{args:?}");
            assert_eq!(parsed.play().file, Some(PathBuf::from("song.strudel")));
            assert!(parsed.play().watch);
            assert!(!parsed.play().announce_score);
        }

        let score_events = Cli::try_parse_from([
            product::COMMAND_NAME,
            "play",
            "song.strudel",
            "--watch",
            "--score-events",
        ])
        .expect("explicit score event transport");
        assert!(score_events.play().announce_score);

        let finite_live = Cli::try_parse_from([
            product::COMMAND_NAME,
            "play",
            "song.strudel",
            "--duration",
            "40",
        ])
        .expect("finite live playback");
        assert_eq!(finite_live.play().duration, Some(40.0));

        let help = Cli::command().render_long_help().to_string();
        // Phrase assertions match the whitespace-normalised help: clap rewraps
        // this text to the terminal width (or $COLUMNS), and a phrase split
        // across a soft wrap is still the same phrase.
        let flat = help.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(flat.contains("-v, -vv, -vvv"), "{help}");
        assert!(flat.contains("per-second engine-pressure"), "{help}");
        let mut command = Cli::command();
        let play = command
            .find_subcommand_mut("play")
            .expect("the play subcommand");
        let help = play.render_long_help().to_string();
        let flat = help.split_whitespace().collect::<Vec<_>>().join(" ");
        // The buffer knob is not a callback size everywhere: on Windows the
        // callback keeps the device period and the size is queued ahead.
        assert!(
            flat.contains("the callback size on macOS and Linux; on Windows (WASAPI shared mode) the callback stays at the 10 ms device period and this is the buffer queued ahead of it"),
            "{help}"
        );
        assert!(!flat.contains("frames per callback"), "{help}");
        assert!(help.contains("--score-events"), "{help}");
        #[cfg(feature = "studio")]
        {
            let studio = command
                .find_subcommand_mut("studio")
                .expect("the studio subcommand");
            let help = studio.render_long_help().to_string();
            let flat = help.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(
                flat.contains("on Windows (WASAPI shared mode) the callback stays at the 10 ms device period and this is the buffer queued ahead of it"),
                "{help}"
            );
            assert!(!flat.contains("frames per callback"), "{help}");
        }
    }

    #[test]
    fn default_live_output_is_only_the_human_lifecycle_and_reload_result() {
        let lines = rendered(LiveOutput::new(0, false, false));
        assert_eq!(
            lines,
            [
                "Started song.strudel",
                "Updated song.strudel",
                "Update failed for song.strudel: javascript: Expected `)`",
                "Stopped",
            ]
        );
        assert_human(&lines);
    }

    #[test]
    fn v_and_vv_add_setup_then_performance_detail_without_switching_to_json() {
        let verbose = rendered(LiveOutput::new(1, false, false));
        assert_eq!(
            verbose,
            [
                "Recording session to take.rustel-session",
                "Prepared 4 sample files in 23 ms",
                "Started song.strudel on Built-in Output at 48000 Hz",
                "Updated song.strudel",
                "Update failed for song.strudel: javascript: Expected `)`",
                "Stopped",
            ]
        );
        assert_human(&verbose);

        let debug = rendered(LiveOutput::new(2, false, false));
        assert_eq!(
            debug,
            [
                "Recording session to take.rustel-session",
                "Prepared 4 sample files in 23 ms",
                "Started song.strudel on Built-in Output at 48000 Hz",
                "Load: healthy (12.5% producer)",
                "Updated song.strudel",
                "Update failed for song.strudel: javascript: Expected `)`",
                "Stopped",
            ]
        );
        assert_human(&debug);
    }

    #[test]
    fn versioned_engine_pressure_is_human_at_vv_and_structured_at_vvv() {
        let event = serde_json::json!({
            "live_load": {
                "producer_busy": 0.11,
                "steps": 256,
                "verdict": "healthy",
            },
            "engine_pressure": {
                "schema_version": 1,
                "status": {
                    "level": "normal",
                    "cause": "healthy",
                    "message": "healthy",
                },
                "dsp": { "slow_load_basis_points": 2_400 },
                "scheduler": {
                    "slow_load_basis_points": 1_100,
                    "cover_end_nanos": 420_000_000,
                },
                "voices": {
                    "active": 18,
                    "semantic_capacity": 128,
                },
            },
        });
        assert_eq!(
            LiveOutput::new(2, false, false).render(LiveDetail::Debug, &event),
            Some("Load: healthy (DSP 24%, scheduler 11%, voices 18/128, cover 420ms)".into())
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(
                &LiveOutput::new(3, false, false)
                    .render(LiveDetail::Debug, &event)
                    .expect("structured pressure event")
            )
            .expect("pressure event JSON"),
            event
        );
    }

    #[cfg(feature = "device-audio")]
    #[test]
    fn live_pressure_event_keeps_legacy_load_and_adds_the_v1_projection() {
        use std::time::{Duration, Instant};

        let mut pressure = rustel_runtime::EnginePressureSnapshot {
            cause: rustel_runtime::EnginePressureCause::DeviceUnderrun,
            callback_xruns: 1,
            ..Default::default()
        };
        pressure.device.callback_xruns = 3;
        pressure.device.stream_id = 42;
        pressure.device.realtime_load.publication = 1;
        pressure.device.realtime_load.sample_rate_hz = 48_000;
        pressure.device.realtime_pressure.publication = 1;
        pressure.producer.publication = 1;
        pressure.producer.slow_load_basis_points = 1_250;
        pressure.producer.window_turns = 64;
        let event = live_engine_pressure_event(
            pressure,
            rustel_runtime::EnginePressureReportContext {
                device_name: Some("silent".into()),
                requested_buffer_frames: Some(256),
                process_cpu_percent: Some(12.5),
                process_resident_bytes: Some(1_024),
                ..rustel_runtime::EnginePressureReportContext::default()
            },
        );
        assert_eq!(event["live_load"]["producer_busy"], 0.125);
        assert_eq!(event["live_load"]["steps"], 64);
        assert_eq!(
            event["live_load"]["verdict"],
            "audio device reported an underrun"
        );
        assert_eq!(
            event["engine_pressure"]["status"]["cause"],
            "device_underrun"
        );
        assert_eq!(event["engine_pressure"]["dsp"]["callback_xruns"], 3);
        assert_eq!(event["engine_pressure"]["dsp"]["recent_callback_xruns"], 1);
        assert_eq!(event["engine_pressure"]["schema_version"], 1);
        assert_eq!(event["engine_pressure"]["device"]["name"], "silent");
        assert_eq!(
            event["engine_pressure"]["process"],
            serde_json::json!({ "cpu_percent": 12.5, "resident_bytes": 1_024 })
        );

        let now = Instant::now();
        let mut last_notice = None;
        let output = LiveOutput::new(0, false, false);
        let detail = live_engine_pressure_detail(&pressure, now, &mut last_notice);
        let line = output
            .render(detail, &event)
            .expect("the default CLI warns");
        assert!(line.contains("audio device underrun"), "{line}");

        pressure.callback_xruns = 0;
        let detail =
            live_engine_pressure_detail(&pressure, now + Duration::from_secs(1), &mut last_notice);
        assert!(
            output.render(detail, &event).is_none(),
            "a held cause is quiet"
        );

        pressure.callback_xruns = 1;
        let detail =
            live_engine_pressure_detail(&pressure, now + Duration::from_secs(2), &mut last_notice);
        assert!(
            output.render(detail, &event).is_none(),
            "a new burst is throttled"
        );
        assert!(
            LiveOutput::new(2, false, false)
                .render(detail, &event)
                .is_some()
        );
        assert_eq!(
            live_engine_pressure_detail(&pressure, now + Duration::from_secs(10), &mut last_notice,),
            LiveDetail::Essential
        );

        pressure.cause = rustel_runtime::EnginePressureCause::DspOverload;
        assert_eq!(
            live_engine_pressure_detail(&pressure, now + Duration::from_secs(20), &mut last_notice,),
            LiveDetail::Debug
        );

        // An output on Windows counts an underrun from its playback clock,
        // and the warning shows it as one the device reports. A buffer of
        // 256 frames lasts 5.3 ms, and the device plays it 10 ms after its
        // callback. The clock runs 30 ms ahead at the 16th buffer, where the
        // load meter publishes.
        let mut manual =
            rustel_audio::device::ManualLiveOutput::new(48_000, 1).expect("manual output");
        let mut buffer = [0.0f32; 256 * 2];
        for index in 0..16 {
            let ahead = if index == 15 { 30_000_000 } else { 0 };
            manual.render_at(&mut buffer, index * 5_333_333 + ahead, 10_000_000);
        }
        let report = manual.device().report();
        assert_eq!(report.callback_xruns, 1);
        let pressure = rustel_runtime::EnginePressureMonitor::default().sample(
            report,
            rustel_runtime::ProducerLoadSnapshot::default(),
            256,
        );
        let event = live_engine_pressure_event(
            pressure,
            rustel_runtime::EnginePressureReportContext::default(),
        );
        let line = output
            .render(
                live_engine_pressure_detail(&pressure, now, &mut None),
                &event,
            )
            .expect("the default CLI warns");
        assert!(line.contains("audio device underrun"), "{line}");
    }

    #[test]
    fn vvv_and_ui_event_mode_preserve_every_legacy_json_record() {
        let verbose_json = rendered(LiveOutput::new(3, false, false));
        let ui_json = rendered(LiveOutput::new(0, true, false));
        assert_eq!(ui_json, verbose_json, "UI mode did not force JSON output");

        let actual = verbose_json
            .iter()
            .map(|line| {
                serde_json::from_str::<serde_json::Value>(line).unwrap_or_else(|error| {
                    panic!("legacy diagnostic is not JSON: {error}: {line}")
                })
            })
            .collect::<Vec<_>>();
        let expected = fixture()
            .into_iter()
            .map(|(_, event)| event)
            .collect::<Vec<_>>();
        assert_eq!(actual, expected);
    }

    #[test]
    fn a_score_log_line_is_printed_as_itself() {
        let event = serde_json::json!({
            "live_error": {
                "kind": "log",
                "message": "[hap] 0/1 → 1/4: note:c s:sine",
                "recoverable": true,
            }
        });
        for verbosity in 0..=2 {
            assert_eq!(
                LiveOutput::new(verbosity, false, false).render(LiveDetail::Essential, &event),
                Some("[hap] 0/1 → 1/4: note:c s:sine".into()),
                "a log line carries no verdict of its own"
            );
        }
    }

    #[test]
    fn recoverable_compile_errors_are_never_hidden_at_human_levels() {
        let event = serde_json::json!({
            "live_error": {
                "kind": "evaluation",
                "message": "javascript: Unexpected token",
                "recoverable": true,
            }
        });
        for verbosity in 0..=2 {
            assert_eq!(
                LiveOutput::new(verbosity, false, false).render(LiveDetail::Essential, &event),
                Some("Error: javascript: Unexpected token".into())
            );
        }
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(
                &LiveOutput::new(3, false, false)
                    .render(LiveDetail::Essential, &event)
                    .expect("-vvv diagnostic")
            )
            .expect("-vvv compile error JSON"),
            event
        );
    }

    #[test]
    fn replay_metadata_is_human_until_full_json_verbosity() {
        let event = serde_json::json!({
            "replay": {
                "session": "take.rustel-session",
                "saves": 12,
                "duration_secs": 42.25,
            }
        });
        assert_eq!(
            LiveOutput::new(0, false, false).render(LiveDetail::Essential, &event),
            Some("Replaying take.rustel-session".into())
        );
        assert_eq!(
            LiveOutput::new(1, false, false).render(LiveDetail::Essential, &event),
            Some("Replaying take.rustel-session (12 saves, 42.2s)".into())
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(
                &LiveOutput::new(3, false, false)
                    .render(LiveDetail::Essential, &event)
                    .expect("JSON replay metadata")
            )
            .expect("parse replay metadata"),
            event
        );
    }

    #[cfg(feature = "midi")]
    #[test]
    fn midi_summary_is_json_even_without_messages() {
        use rustel_midi::input::{InputSummary, MidiEvent};
        let mut summary = InputSummary::default();
        assert_eq!(midi_summary_json(&summary, 0.0)["midi_summary"]["total"], 0);
        summary.observe(MidiEvent::ControlChange {
            channel: 2,
            controller: 74,
            value: 42,
        });
        let report = midi_summary_json(&summary, 1.5);
        assert_eq!(report["midi_summary"]["total"], 1);
        assert_eq!(
            report["midi_summary"]["controls"][0],
            serde_json::json!([2, 74, 42, 42, 1])
        );
    }

    #[test]
    fn verbose_json_shorthand_is_limited_to_live_commands() {
        let cli = Cli::try_parse_from(["rustel", "devices", "-vvv"]).expect("the arguments parse");
        assert!(!cli.wants_json());
        let cli = Cli::try_parse_from(["rustel", "devices", "-vvv", "--json"])
            .expect("the arguments parse");
        assert!(cli.wants_json());
    }

    #[test]
    fn human_events_show_untrusted_controls_without_running_them() {
        let event = serde_json::json!({"replay": {"session": "set\u{1b}]52;c;payload\u{7}\u{202e}", "saves": 1}});
        let human = LiveOutput::new(0, false, false)
            .render(LiveDetail::Essential, &event)
            .expect("the render output builds");
        assert!(human.contains("set␛]52;c;payload␇�"), "{human}");
        assert!(!human.contains('\u{1b}'));
        assert!(!human.contains('\u{7}'));
        assert!(!human.contains('\u{202e}'));

        let structured = LiveOutput::new(0, false, true)
            .render(LiveDetail::Essential, &event)
            .expect("the render output builds");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&structured)
                .expect("the render output builds"),
            event
        );
    }
}
