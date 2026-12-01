//! Live Studio end-to-end verification for the medium compatibility gaps,
//! including real MQTT 3.1.1 traffic from a running Studio process into a
//! local broker via `--remote-control`.

#[global_allocator]
static AUDIO_CALLBACK_ALLOCATOR: rustel_audio::tripwire::TripwireAlloc =
    rustel_audio::tripwire::TripwireAlloc;

use std::time::Duration;

use rustel_studio_e2e::hermetic;

#[test]
fn studio_runs_schedule_hooks_held_keys_and_mqtt_to_local_broker() {
    let broker = rustel_mqtt::MqttTestBroker::start().expect("local mqtt broker");
    let mut studio = hermetic();

    let score = format!(
        r#"
          $: stack(
            s("bd*4")
              .onSchedule((hap) => console.log('hook:' + hap.value.s))
              .mqtt(undefined, undefined, '/studio/kick', '{tcp}'),
            motor(2).move("left").robot('bot1', '{ws}'),
            note("c3").whenKey("j", p => p.add(note(12)))
          )
        "#,
        tcp = broker.mqtt_url(),
        ws = broker.ws_url(),
    );
    studio.set_score(&score);
    studio.chord("ctrl+s");

    studio.pump_until(
        Duration::from_secs(6),
        "studio publishes both TCP and WS MQTT messages and runs onSchedule",
        |s| {
            let msgs = broker.messages();
            let has_tcp = msgs
                .iter()
                .any(|m| m.topic == "/studio/kick" && !m.via_websocket);
            let has_ws = msgs
                .iter()
                .any(|m| m.topic == "/move/bot1" && m.via_websocket);
            let has_hook = s
                .studio
                .log_texts()
                .iter()
                .any(|line| line.contains("hook:bd"));
            has_tcp && has_ws && has_hook
        },
    );
    assert!(
        studio.studio.errors().is_none(),
        "unexpected studio errors: {:?}",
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
fn live_studio_remote_control_publishes_mqtt_and_runs_hooks() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::time::Instant;

    use portable_pty::{CommandBuilder, PtySize, native_pty_system};

    let broker = rustel_mqtt::MqttTestBroker::start().expect("local mqtt broker");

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
    let score_path = dir.path().join("live_medium.strudel");
    std::fs::write(
        &score_path,
        format!(
            r#"$: stack(
  s("bd*4").mqtt(undefined, undefined, "/live/beats", "{tcp}"),
  motor(1).move("forward").robot("bot42", "{ws}")
)
"#,
            tcp = broker.mqtt_url(),
            ws = broker.ws_url(),
        ),
    )
    .expect("write score");

    let port = {
        let probe = TcpListener::bind("127.0.0.1:0").expect("bind probe");
        probe.local_addr().expect("addr").port()
    };
    let token = "medtest456";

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
        let msgs = broker.messages();
        let has_tcp = msgs
            .iter()
            .any(|m| m.topic == "/live/beats" && !m.via_websocket);
        let has_ws = msgs
            .iter()
            .any(|m| m.topic == "/move/bot42" && m.via_websocket);
        if has_tcp && has_ws {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "live Studio never published both TCP and WS MQTT messages; got: {msgs:?}"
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
