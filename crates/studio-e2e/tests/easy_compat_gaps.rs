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
    assert!(
        studio.studio.errors().is_none(),
        "{:?}",
        studio.studio.errors()
    );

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
    let mut remote = rustel_studio_e2e::pty::RemoteStudioPty::start(
        "live_easy.strudel",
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
        "easytest123",
    );

    // Wait for first frame with dark theme (`STOPPED`).
    let initial = remote.wait_for_screen(
        Duration::from_secs(15),
        Duration::from_millis(100),
        "never received initial frame",
        |screen| screen["bg"].as_str().is_some_and(|bg| bg.len() >= 6),
    );
    let dark_bg_sample = initial["bg"].as_str().expect("bg string")[..6].to_owned();

    // Evaluate and start playback via Ctrl+S.
    assert_eq!(remote.send("key ctrl+s"), "ok");

    let playing = remote.wait_for_screen(
        Duration::from_secs(15),
        Duration::from_millis(150),
        &format!("score never entered PLAYING with light theme (dark={dark_bg_sample})"),
        |screen| {
            let text = screen["text"].as_str().unwrap_or_default();
            let bg_head = screen["bg"]
                .as_str()
                .unwrap_or_default()
                .get(..6)
                .unwrap_or_default();
            text.contains("PLAYING") && bg_head != dark_bg_sample
        },
    );
    let playing_text = playing["text"].as_str().unwrap_or_default();
    assert!(
        !playing_text.contains("is not supported"),
        "unexpected stand-in warning on live screen"
    );

    // Stop playback (Ctrl+G twice) and confirm dark theme restores.
    assert_eq!(remote.send("key ctrl+g"), "ok");
    assert_eq!(remote.send("key ctrl+g"), "ok");
    remote.wait_for_screen(
        Duration::from_secs(10),
        Duration::from_millis(150),
        &format!("stop never restored original dark background ({dark_bg_sample})"),
        |screen| {
            let text = screen["text"].as_str().unwrap_or_default();
            let bg_head = screen["bg"]
                .as_str()
                .unwrap_or_default()
                .get(..6)
                .unwrap_or_default();
            text.contains("STOPPED") && bg_head == dark_bg_sample
        },
    );

    remote.quit();
}
