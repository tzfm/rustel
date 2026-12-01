//! Studio end-to-end verification for the native `mondo` notation frontend.

#[global_allocator]
static AUDIO_CALLBACK_ALLOCATOR: rustel_audio::tripwire::TripwireAlloc =
    rustel_audio::tripwire::TripwireAlloc;

use std::time::Duration;

use rustel_studio_e2e::hermetic;

#[test]
fn studio_plays_mondo_score_without_warnings() {
    let mut studio = hermetic();
    studio.set_score(
        r#"
          mondo`
            $ s [bd*4] # gain 0.7
            $ note [c3 e3 g3 b3] # s sawtooth # gain 0.25
          `
        "#,
    );
    studio.settle();
    let rows = studio.rows();
    let (token_x, token_y) = rows
        .iter()
        .enumerate()
        .find_map(|(y, row)| {
            row.find("bd*4").map(|byte_col| {
                let x = row[..byte_col].chars().count() as u16;
                (x, y as u16)
            })
        })
        .expect("bd*4 should be visible on screen");
    let resting_bg = studio.studio.cell_bg(token_x, token_y);
    let resting_fg = studio.studio.cell_fg(token_x, token_y);

    studio.chord("ctrl+s");
    studio.pump_until(
        Duration::from_secs(6),
        "mondo score plays audio without errors",
        |s| s.studio.is_playing() && s.studio.master_peak() > 0.01,
    );
    assert!(
        studio.studio.errors().is_none(),
        "unexpected studio errors: {:?}",
        studio.studio.errors()
    );
    let logs = studio.studio.log_texts();
    assert!(
        logs.iter().all(|line| !line.contains("is not supported")),
        "unexpected stand-in warning: {logs:?}"
    );

    // Verify Mondo tokens actually light up on the rendered Studio terminal
    // cells during live playback (not only in query metadata).
    studio.pump_until(
        Duration::from_secs(6),
        "mondo token lights up with active playback highlight",
        |s| {
            s.studio.cell_bg(token_x, token_y) != resting_bg
                || s.studio.cell_fg(token_x, token_y) != resting_fg
        },
    );
}

#[cfg(feature = "pty")]
#[test]
fn live_studio_remote_control_plays_mondo_notation() {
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
    let score_path = dir.path().join("live_mondo.strudel");
    std::fs::write(
        &score_path,
        r#"mondo`
  $ s [bd*4] # gain 0.7
  $ note [c3 e3 g3] # s sawtooth # gain 0.25
`
"#,
    )
    .expect("write score");

    let port = {
        let probe = TcpListener::bind("127.0.0.1:0").expect("bind probe");
        probe.local_addr().expect("addr").port()
    };
    let token = "mondotest789";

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

    let connect_deadline = Instant::now() + Duration::from_secs(25);
    let stream = loop {
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(s) => break s,
            Err(_) if Instant::now() < connect_deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(err) => {
                let _ = killer.kill();
                panic!("Studio remote-control listener did not start on port {port}: {err}");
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
        lines.next().expect("tcp reply").expect("read tcp reply")
    };

    assert_eq!(send(&format!("auth {token}")), "ok");
    assert_eq!(send("key ctrl+s"), "ok");

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let reply = send("screen");
        let json = reply.strip_prefix("screen ").expect("screen reply");
        let screen: serde_json::Value = serde_json::from_str(json).expect("screen json");
        let text = screen["text"].as_str().unwrap_or_default();
        if text.contains("PLAYING") {
            assert!(
                !text.contains("is not supported"),
                "unexpected stand-in warning:\n{text}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "mondo score never entered PLAYING:\n{text}"
        );
        std::thread::sleep(Duration::from_millis(150));
    }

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
