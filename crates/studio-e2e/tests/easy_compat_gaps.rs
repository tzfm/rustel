//! Studio end-to-end coverage for the easy-gaps pass: live `theme()` switching
//! and restore on stop, `.fscope()` rendering, `.hsl()` coloring, `.speak()`,
//! `aliasBank()`, and `getDuration()`/`getDur()` under the audio-callback
//! tripwire allocator.

#[global_allocator]
static AUDIO_CALLBACK_ALLOCATOR: rustel_audio::tripwire::TripwireAlloc =
    rustel_audio::tripwire::TripwireAlloc;

use std::time::Duration;

use rustel_studio_e2e::hermetic;

#[test]
fn score_theme_switches_studio_live_and_restores_on_stop_without_touching_prefs() {
    let mut studio = hermetic();
    assert_eq!(studio.studio.theme_name(), "rustel-dark");

    // Top-level theme("paper") switches Studio to rustel-light during playback.
    studio.set_score("theme(\"paper\")\n$: s(\"bd\")");
    studio.chord("ctrl+s");
    studio.pump_until(
        Duration::from_secs(5),
        "score theme('paper') applies rustel-light",
        |s| s.studio.theme_name() == "rustel-light",
    );
    assert!(studio.studio.errors().is_none(), "{:?}", studio.studio.errors());

    // Stopping playback restores the user's original theme.
    studio.chord("ctrl+g");
    studio.chord("ctrl+g");
    studio.pump_until(
        Duration::from_secs(5),
        "stop restores original rustel-dark theme",
        |s| !s.studio.is_playing() && s.studio.theme_name() == "rustel-dark",
    );

    // prefs.json must not have been rewritten to rustel-light.
    let prefs_path = studio.config_home().join("studio.json");
    if let Ok(contents) = std::fs::read_to_string(&prefs_path) {
        assert!(
            !contents.contains("rustel-light"),
            "score theme leaked into prefs: {contents}"
        );
    }

    // Patterned .theme(...) also switches themes dynamically during playback.
    studio.set_score("$: s(\"bd*4\").theme(\"whitescreen\")");
    studio.chord("ctrl+s");
    studio.pump_until(
        Duration::from_secs(5),
        "patterned .theme('whitescreen') applies rustel-light",
        |s| s.studio.theme_name() == "rustel-light",
    );
}

#[test]
fn speak_alias_bank_get_duration_hsl_and_fscope_play_cleanly_in_studio() {
    let mut studio = hermetic();

    studio.set_score(
        r#"
          aliasBank('RolandTR909', 'custom909')
          const dur = await getDuration('bd')
          $: stack(
            s("bd").bank("custom909").gain(dur > 0 ? 0.6 : 0),
            "hello rustel".slow(2).speak("en", 0),
            note("c3 e3 g3").hsl("0 0.5 0.75", 1, 0.5)._pianoroll(),
            s("sawtooth").gain(0.25)._fscope()
          )
        "#,
    );
    studio.chord("ctrl+s");
    studio.pump_until(
        Duration::from_secs(8),
        "combined score produces audio without errors",
        |s| s.studio.is_playing() && s.studio.master_peak() > 0.01,
    );
    assert!(
        studio.studio.errors().is_none(),
        "unexpected score errors: {:?}",
        studio.studio.errors()
    );
    let logs = studio.studio.log_texts();
    assert!(
        logs.iter().all(|line| !line.contains("is not supported")),
        "unexpected unsupported stand-in warning: {logs:?}"
    );
}

#[cfg(feature = "pty")]
#[test]
fn live_studio_remote_control_drives_theme_fscope_speak_alias_bank_and_get_duration() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::time::Instant;

    use portable_pty::{CommandBuilder, PtySize, native_pty_system};

    let exe = if cfg!(windows) {
        "rustel.exe"
    } else {
        "rustel"
    };
    let binary = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent()?.parent().map(|d| d.join(exe)))
        .filter(|p| p.is_file())
        .or_else(|| {
            let profile = if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            };
            let candidate = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target")
                .join(profile)
                .join(exe);
            candidate.is_file().then_some(candidate)
        })
        .expect("build `cargo build -p rustel` before running pty remote-control tests");

    let dir = tempfile::tempdir().expect("tempdir");
    let score_path = dir.path().join("live_easy.strudel");
    std::fs::write(
        &score_path,
        r#"theme("paper")
aliasBank('RolandTR909', 'custom909')
const dur = await getDuration('bd')
$: stack(
  s("bd").bank("custom909").gain(dur > 0 ? 0.6 : 0),
  "hello rustel".slow(2).speak("en", 0),
  note("c3 e3 g3").hsl("0 0.5 0.75", 1, 0.5)._pianoroll(),
  s("sawtooth").gain(0.25)._fscope()
)
"#,
    )
    .expect("write score");

    // Pick a free loopback port.
    let port = {
        let probe = TcpListener::bind("127.0.0.1:0").expect("bind probe");
        probe.local_addr().expect("addr").port()
    };
    let token = "easytest123";

    let pty = native_pty_system();
    let pair = pty
        .openpty(PtySize {
            rows: 40,
            cols: 140,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("open pty");

    let mut command = CommandBuilder::new(&binary);
    command.arg("studio");
    command.arg(&score_path);
    command.arg("--output");
    command.arg("silent");
    command.arg("--theme");
    command.arg("rustel-dark");
    command.arg(format!("--remote-control=127.0.0.1:{port}"));
    command.arg("--auth-token");
    command.arg(token);
    command.arg("--no-save-session");
    command.cwd(dir.path());
    command.env_remove("RUSTEL_THEME");
    command.env_remove("RUSTEL_THEME_DIR");
    command.env("RUSTEL_CONFIG_DIR", dir.path());
    command.env("RUSTEL_NO_UPDATE_CHECK", "1");
    command.env(rustel_studio::reveal::HEADLESS_ENV, "1");
    command.env(rustel_runtime::vst::FOLDERS_ENV, "");

    let mut child = pair.slave.spawn_command(command).expect("spawn studio");
    let mut killer = child.clone_killer();
    let mut reader = pair.master.try_clone_reader().expect("pty reader");
    std::thread::spawn(move || {
        let mut sink = [0u8; 4096];
        while matches!(reader.read(&mut sink), Ok(n) if n > 0) {}
    });

    // Wait for remote-control TCP listener to accept connections.
    let connect_deadline = Instant::now() + Duration::from_secs(25);
    let stream = loop {
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(s) => break s,
            Err(_) if Instant::now() < connect_deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(err) => {
                let _ = killer.kill();
                panic!("Studio remote-control listener did not come up on port {port}: {err}");
            }
        }
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("read timeout");
    let mut writer = stream.try_clone().expect("clone tcp");
    let mut lines = BufReader::new(stream).lines();

    let mut send = |cmd: &str| -> String {
        writeln!(writer, "{cmd}").expect("write cmd");
        writer.flush().expect("flush cmd");
        lines
            .next()
            .expect("tcp reply")
            .expect("read tcp reply")
    };

    assert_eq!(send(&format!("auth {token}")), "ok");

    let fetch_screen = |send: &mut dyn FnMut(&str) -> String| -> serde_json::Value {
        let reply = send("screen");
        let json = reply
            .strip_prefix("screen ")
            .unwrap_or_else(|| panic!("expected screen reply, got: {reply}"));
        serde_json::from_str(json).expect("valid screen json")
    };

    // Wait for first frame with dark theme (`STOPPED`).
    let initial = {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let screen = fetch_screen(&mut send);
            let bg = screen["bg"].as_str().unwrap_or_default().to_owned();
            if !bg.is_empty() && bg.len() >= 6 {
                break screen;
            }
            assert!(Instant::now() < deadline, "never received initial frame");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let dark_bg_sample = initial["bg"].as_str().expect("bg string")[..6].to_owned();

    // Evaluate and start playback via Ctrl+S.
    assert_eq!(send("key ctrl+s"), "ok");

    let playing = {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let screen = fetch_screen(&mut send);
            let text = screen["text"].as_str().unwrap_or_default();
            let bg_sample = screen["bg"].as_str().unwrap_or_default();
            let bg_head = bg_sample.get(..6).unwrap_or_default();
            if text.contains("PLAYING") && bg_head != dark_bg_sample {
                break screen;
            }
            assert!(
                Instant::now() < deadline,
                "score never entered PLAYING with light theme (dark={dark_bg_sample}, got bg={bg_head}):\n{text}"
            );
            std::thread::sleep(Duration::from_millis(150));
        }
    };
    let playing_text = playing["text"].as_str().unwrap_or_default();
    assert!(
        !playing_text.contains("is not supported"),
        "unexpected stand-in warning on live screen"
    );

    // Stop playback (Ctrl+G twice) and confirm dark theme restores.
    assert_eq!(send("key ctrl+g"), "ok");
    assert_eq!(send("key ctrl+g"), "ok");
    let stop_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let screen = fetch_screen(&mut send);
        let text = screen["text"].as_str().unwrap_or_default();
        let bg_head = screen["bg"]
            .as_str()
            .unwrap_or_default()
            .get(..6)
            .unwrap_or_default();
        if text.contains("STOPPED") && bg_head == dark_bg_sample {
            break;
        }
        assert!(
            Instant::now() < stop_deadline,
            "stop never restored original dark background ({dark_bg_sample} vs {bg_head}):\n{text}"
        );
        std::thread::sleep(Duration::from_millis(150));
    }

    // Quit cleanly via Ctrl+Q twice.
    let _ = send("key ctrl+q");
    let _ = send("key ctrl+q");
    let quit_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
        if Instant::now() >= quit_deadline {
            let _ = killer.kill();
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
