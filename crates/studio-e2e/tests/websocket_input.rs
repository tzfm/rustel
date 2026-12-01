//! Check `websocket(url)` permissions in Studio (standard and Vim navigation)
//! and `--allow-websocket` with the real `rustel` binary.

#[global_allocator]
static AUDIO_CALLBACK_ALLOCATOR: rustel_audio::tripwire::TripwireAlloc =
    rustel_audio::tripwire::TripwireAlloc;

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyModifiers};
use rustel_runtime::WebSocketTestServer;
use rustel_studio_e2e::{Hermetic, hermetic, reopen_over};

fn open_permissions(studio: &mut Hermetic) {
    studio.chord("ctrl+o");
    studio.settle();
    for _ in 0..10 {
        if studio
            .rows()
            .iter()
            .any(|row| row.contains("native orchestras"))
        {
            return;
        }
        studio.press(KeyCode::BackTab, KeyModifiers::SHIFT);
        studio.pump();
    }
    panic!(
        "no page reads native orchestras:\n{}",
        studio.rows().join("\n")
    );
}

fn enable_vim(studio: &mut Hermetic) {
    studio.chord("ctrl+o");
    for _ in 0..9 {
        studio.press(KeyCode::Home, KeyModifiers::NONE);
        if studio.rows().iter().any(|row| row.contains("▸ Terminal")) {
            studio.press(KeyCode::Down, KeyModifiers::NONE);
            studio.press(KeyCode::Right, KeyModifiers::NONE);
            studio.press(KeyCode::Esc, KeyModifiers::NONE);
            studio.settle();
            return;
        }
        studio.press(KeyCode::Tab, KeyModifiers::NONE);
    }
    panic!("the editor keybindings row is missing");
}

fn select_row_with(studio: &mut Hermetic, marker: &str, down_key: KeyCode) {
    for _ in 0..40 {
        if studio.rows().iter().any(|row| row.contains(marker)) {
            return;
        }
        studio.press(down_key, KeyModifiers::NONE);
        studio.pump();
    }
    panic!("no row reads {marker:?}:\n{}", studio.rows().join("\n"));
}

fn row_with(studio: &mut Hermetic, label: &str) -> String {
    studio
        .rows()
        .into_iter()
        .find(|row| row.contains(label))
        .unwrap_or_else(|| panic!("no row reads {label:?}:\n{}", studio.rows().join("\n")))
}

fn wait_until(timeout: Duration, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if check() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    check()
}

/// A refused `websocket(url)` address surfaces in Settings -> Permissions as a
/// `socket` row turned off. Allowing it connects live (including with Vim
/// navigation), toggling it off disconnects, and the saved address persists
/// across restart until `d` removes it.
#[test]
fn a_refused_websocket_is_allowed_in_permissions_with_vim_and_persists() {
    let server = WebSocketTestServer::start().expect("ws test server");
    let url = server.url();
    let score = format!(
        "const sensor = websocket('{url}')\n\
         $: s('sawtooth').note('c3').lpf(sensor.fmap(m => m.cutoff ?? 600))"
    );

    let mut studio = hermetic();
    enable_vim(&mut studio);
    studio.set_score(&score);
    studio.chord("ctrl+s");
    studio.pump_until(
        Duration::from_secs(10),
        "refused websocket surfaces in status",
        |studio| studio.status().contains("is not allowed for websocket"),
    );
    assert_eq!(
        server.connection_count(),
        0,
        "denied websocket must never connect"
    );

    open_permissions(&mut studio);
    select_row_with(&mut studio, &format!("▸ {url}"), KeyCode::Char('j'));
    let row = row_with(&mut studio, &url);
    assert!(row.contains("socket") && row.contains("off"), "{row}");

    // Allow with Enter -> connects immediately and streams live JSON.
    studio.press(KeyCode::Enter, KeyModifiers::NONE);
    studio.settle();
    let row = row_with(&mut studio, &url);
    assert!(row.contains("socket") && row.contains("on"), "{row}");
    assert!(
        server.wait_for_client(Duration::from_secs(5)),
        "allowing websocket in Permissions should connect live"
    );
    server.send_text(r#"{"cutoff": 2200}"#);
    studio.settle();
    assert!(
        server.live_client_count() >= 1,
        "client should stay connected after receiving JSON"
    );

    // Space toggles off -> disconnects and keeps the row listed.
    studio.press(KeyCode::Char(' '), KeyModifiers::NONE);
    studio.settle();
    let row = row_with(&mut studio, &url);
    assert!(row.contains("socket") && row.contains("off"), "{row}");
    assert!(
        wait_until(Duration::from_secs(3), || server.live_client_count() == 0),
        "turning websocket off should disconnect"
    );

    // Space toggles back on and persists across restart.
    studio.press(KeyCode::Char(' '), KeyModifiers::NONE);
    studio.settle();
    assert!(row_with(&mut studio, &url).contains("on"));
    studio.press(KeyCode::Esc, KeyModifiers::NONE);
    studio.settle();
    std::thread::sleep(Duration::from_millis(700));
    studio.pump();
    studio.quit();

    let mut studio = reopen_over(studio);
    open_permissions(&mut studio);
    select_row_with(&mut studio, &format!("▸ {url}"), KeyCode::Down);
    assert!(row_with(&mut studio, &url).contains("on"));
    studio.press(KeyCode::Char('d'), KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio
            .rows()
            .into_iter()
            .all(|row| !row.contains(&format!("▸ {url}"))),
        "d should remove the saved websocket row"
    );
    studio.quit();
}

#[cfg(feature = "pty")]
mod pty {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    use rustel_studio_e2e::printable;

    fn rustel_binary() -> std::path::PathBuf {
        let exe = if cfg!(windows) {
            "rustel.exe"
        } else {
            "rustel"
        };
        if let Ok(test) = std::env::current_exe()
            && let Some(deps) = test.parent()
            && deps.file_name().is_some_and(|name| name == "deps")
            && let Some(profile) = deps.parent()
        {
            let binary = profile.join(exe);
            if binary.is_file() {
                return binary;
            }
        }
        let profile = if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        };
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(profile)
            .join(exe)
    }

    #[test]
    fn studio_pty_connects_with_allow_websocket_flag_and_cli_rejects_bad_url() {
        let binary = rustel_binary();
        assert!(
            binary.is_file(),
            "rustel binary missing at {}",
            binary.display()
        );

        // CLI rejects non-ws:// URL cleanly.
        let bad = std::process::Command::new(&binary)
            .args([
                "query",
                "-e",
                "$: s('bd')",
                "--allow-websocket",
                "http://127.0.0.1:8080",
            ])
            .output()
            .expect("run rustel query");
        assert!(!bad.status.success(), "http:// must be rejected");
        let stderr = String::from_utf8_lossy(&bad.stderr);
        assert!(stderr.contains("ws://"), "unexpected stderr: {stderr}");

        // Real Studio binary in a PTY connects when --allow-websocket grants the server.
        let server = WebSocketTestServer::start().expect("ws test server");
        let url = server.url();
        let home = tempfile::tempdir().expect("tempdir");
        let score_path = home.path().join("live.strudel");
        std::fs::write(
            &score_path,
            format!(
                "const sensor = websocket('{url}')\n\
                 $: s('sawtooth').note('c3').lpf(sensor.fmap(m => m.cutoff ?? 600))\n"
            ),
        )
        .expect("write score");

        let pty = native_pty_system();
        let pair = pty
            .openpty(PtySize {
                rows: 30,
                cols: 100,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let mut command = CommandBuilder::new(&binary);
        command.arg("studio");
        command.arg(&score_path);
        command.arg("--output");
        command.arg("silent");
        command.arg("--allow-websocket");
        command.arg(&url);
        command.cwd(home.path());
        command.env("RUSTEL_CONFIG_DIR", home.path());
        command.env("RUSTEL_NO_UPDATE_CHECK", "1");
        command.env(rustel_studio::reveal::HEADLESS_ENV, "1");
        command.env(rustel_runtime::vst::FOLDERS_ENV, "");
        for key in [
            "TERM",
            "TERM_PROGRAM",
            "TERM_PROGRAM_VERSION",
            "COLORTERM",
            "COLORFGBG",
            "KITTY_WINDOW_ID",
            "KONSOLE_VERSION",
            "XTERM_VERSION",
            "RXVT_SOCKET",
            "VTE_VERSION",
            "WT_SESSION",
            "RUSTEL_SESSION_DIR",
            "RUSTEL_THEME",
            "RUSTEL_THEME_DIR",
        ] {
            command.env_remove(key);
        }

        let mut child = pair.slave.spawn_command(command).expect("spawn studio");
        let mut killer = child.clone_killer();
        let mut reader = pair.master.try_clone_reader().expect("reader");
        let mut writer = pair.master.take_writer().expect("writer");
        let buffer = Arc::new(Mutex::new(Vec::<u8>::new()));
        let gathered = Arc::clone(&buffer);
        std::thread::Builder::new()
            .name("ws-pty-drain".into())
            .spawn(move || {
                let mut chunk = [0u8; 4096];
                while let Ok(n) = reader.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    if let Ok(mut buf) = gathered.lock() {
                        buf.extend_from_slice(&chunk[..n]);
                    }
                }
            })
            .expect("drain thread");

        let painted = wait_until(Duration::from_secs(30), || {
            let text = printable(&String::from_utf8_lossy(
                &buffer.lock().unwrap_or_else(|e| e.into_inner()),
            ));
            text.contains("websocket")
        });
        assert!(painted, "studio did not paint score in time");

        // Ctrl+S saves & evaluates in Studio.
        writer.write_all(&[0x13]).expect("ctrl+s");
        writer.flush().expect("flush");

        assert!(
            server.wait_for_client(Duration::from_secs(10)),
            "real rustel studio with --allow-websocket should connect to server"
        );
        server.send_text(r#"{"cutoff": 3100}"#);
        std::thread::sleep(Duration::from_millis(150));
        assert!(
            server.live_client_count() >= 1,
            "websocket client should remain healthy after JSON frame"
        );

        // Quit cleanly with Ctrl+Q twice (or kill fallback on timeout).
        let _ = writer.write_all(&[0x11]);
        let _ = writer.flush();
        std::thread::sleep(Duration::from_millis(200));
        let _ = writer.write_all(&[0x11]);
        let _ = writer.flush();

        let exited = wait_until(Duration::from_secs(30), || {
            child.try_wait().ok().flatten().is_some()
        });
        if !exited {
            let _ = killer.kill();
            let _ = child.wait();
            panic!("rustel studio did not exit cleanly on Ctrl+Q");
        }
    }
}
