//! Studio end-to-end verification for the native `tidal` notation frontend.

#[global_allocator]
static AUDIO_CALLBACK_ALLOCATOR: rustel_audio::tripwire::TripwireAlloc =
    rustel_audio::tripwire::TripwireAlloc;

use std::time::Duration;

use rustel_studio_e2e::hermetic;

#[test]
fn studio_plays_multi_lane_tidal_score_without_warnings() {
    let mut studio = hermetic();
    studio.set_score(
        r#"
          await initTidal()
          tidal`
            d1 $ s "bd*4" # gain 0.7
            d2 $ note "c3 e3 g3 b3" # s "sawtooth" # gain 0.25
          `
        "#,
    );
    studio.chord("ctrl+s");
    studio.pump_until(
        Duration::from_secs(6),
        "tidal score plays audio without errors",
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
}

#[cfg(feature = "pty")]
#[test]
fn live_studio_remote_control_plays_tidal_notation() {
    let mut remote = rustel_studio_e2e::pty::RemoteStudioPty::start(
        "live_tidal.strudel",
        r#"await initTidal()
tidal`
  d1 $ s "bd*4" # gain 0.7
  d2 $ every 2 (fast 2) $ note "c3 e3 g3" # s "sawtooth" # gain 0.25
`
"#,
        "tidaltest789",
    );
    assert_eq!(remote.send("key ctrl+s"), "ok");

    let screen = remote.wait_for_screen(
        Duration::from_secs(15),
        Duration::from_millis(150),
        "tidal score never entered PLAYING",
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
