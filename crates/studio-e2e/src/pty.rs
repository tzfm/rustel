//! Shared PTY harness helpers for tests that spawn the real `rustel` binary.

use std::io::{BufRead, BufReader, Lines, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use portable_pty::{Child, ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

/// Locate the `rustel` binary in the running test's Cargo profile directory.
/// For a relocated test, fall back to the configured or workspace target root.
pub fn rustel_binary() -> Option<PathBuf> {
    let exe = if cfg!(windows) {
        "rustel.exe"
    } else {
        "rustel"
    };
    if let Ok(test) = std::env::current_exe()
        && let Some(profile) = test
            .ancestors()
            .skip(1)
            .find(|dir| {
                dir.file_name()
                    .is_some_and(|name| name == "deps" || name == "build")
            })
            .and_then(Path::parent)
    {
        let binary = profile.join(exe);
        return binary.is_file().then_some(binary);
    }
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    let roots = match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) => vec![PathBuf::from(dir), workspace],
        None => vec![workspace],
    };
    roots
        .into_iter()
        .map(|root| root.join(profile).join(exe))
        .find(|path| path.is_file())
}

/// Live `rustel studio` child process in a PTY driven over `--remote-control`.
pub struct RemoteStudioPty {
    writer: TcpStream,
    lines: Lines<BufReader<TcpStream>>,
    child: Box<dyn Child + Send + Sync>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    // Keep the PTY master alive until the child exits: on Windows dropping it
    // closes ConPTY and terminates the child.
    _master: Box<dyn MasterPty + Send>,
    _dir: tempfile::TempDir,
    exited: bool,
}

impl RemoteStudioPty {
    /// Spawn `rustel studio` over a fresh temporary score file, connect to its
    /// `--remote-control` loopback socket, and authenticate with `token`.
    pub fn start(score_filename: &str, score: &str, token: &str) -> Self {
        let binary = rustel_binary()
            .expect("build `cargo build -p rustel` before running pty remote-control tests");

        let dir = tempfile::tempdir().expect("tempdir");
        let score_path = dir.path().join(score_filename);
        std::fs::write(&score_path, score).expect("write score");

        let port = {
            let probe = TcpListener::bind("127.0.0.1:0").expect("bind probe");
            probe.local_addr().expect("addr").port()
        };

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

        let child = pair.slave.spawn_command(command).expect("spawn studio");
        let mut killer = child.clone_killer();
        let mut reader = pair.master.try_clone_reader().expect("pty reader");
        std::thread::spawn(move || {
            let mut sink = [0u8; 4096];
            while matches!(reader.read(&mut sink), Ok(n) if n > 0) {}
        });

        let connect_deadline = Instant::now() + Duration::from_secs(25);
        let stream = loop {
            match TcpStream::connect(("127.0.0.1", port)) {
                Ok(stream) => break stream,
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
        let writer = stream.try_clone().expect("clone tcp");
        let lines = BufReader::new(stream).lines();

        let mut session = Self {
            writer,
            lines,
            child,
            killer,
            _master: pair.master,
            _dir: dir,
            exited: false,
        };
        assert_eq!(session.send(&format!("auth {token}")), "ok");
        session
    }

    pub fn send(&mut self, cmd: &str) -> String {
        writeln!(self.writer, "{cmd}").expect("write cmd");
        self.writer.flush().expect("flush cmd");
        self.lines
            .next()
            .expect("tcp reply")
            .expect("read tcp reply")
    }

    pub fn screen(&mut self) -> serde_json::Value {
        let reply = self.send("screen");
        let json = reply
            .strip_prefix("screen ")
            .unwrap_or_else(|| panic!("expected screen reply, got: {reply}"));
        serde_json::from_str(json).expect("valid screen json")
    }

    pub fn wait_for_screen(
        &mut self,
        timeout: Duration,
        poll: Duration,
        what: &str,
        mut predicate: impl FnMut(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        let deadline = Instant::now() + timeout;
        loop {
            let screen = self.screen();
            if predicate(&screen) {
                return screen;
            }
            if Instant::now() >= deadline {
                let text = screen["text"].as_str().unwrap_or_default();
                let bg = screen["bg"].as_str().unwrap_or_default();
                let bg_head = bg.get(..6).unwrap_or(bg);
                panic!("{what} (bg={bg_head}):\n{text}");
            }
            std::thread::sleep(poll);
        }
    }

    pub fn quit(mut self) {
        let _ = self.send("key ctrl+q");
        let _ = self.send("key ctrl+q");
        let quit_deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if self.child.try_wait().ok().flatten().is_some() {
                self.exited = true;
                return;
            }
            if Instant::now() >= quit_deadline {
                let _ = self.killer.kill();
                let _ = self.child.wait();
                self.exited = true;
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for RemoteStudioPty {
    fn drop(&mut self) {
        if !self.exited && self.child.try_wait().ok().flatten().is_none() {
            let _ = self.killer.kill();
            let _ = self.child.wait();
        }
    }
}
