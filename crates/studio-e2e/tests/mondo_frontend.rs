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
    let mut remote = rustel_studio_e2e::pty::RemoteStudioPty::start(
        "live_mondo.strudel",
        r#"mondo`
  $ s [bd*4] # gain 0.7
  $ note [c3 e3 g3] # s sawtooth # gain 0.25
`
"#,
        "mondotest789",
    );
    assert_eq!(remote.send("key ctrl+s"), "ok");

    let screen = remote.wait_for_screen(
        Duration::from_secs(15),
        Duration::from_millis(150),
        "mondo score never entered PLAYING",
        |screen| {
            screen["text"]
                .as_str()
                .unwrap_or_default()
                .contains("PLAYING")
        },
    );
    let text = screen["text"].as_str().unwrap_or_default();
    assert!(
        !text.contains("is not supported"),
        "unexpected stand-in warning:\n{text}"
    );

    remote.quit();
}
