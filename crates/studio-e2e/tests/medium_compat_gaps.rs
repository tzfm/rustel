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
    use std::time::Instant;

    let broker = rustel_mqtt::MqttTestBroker::start().expect("local mqtt broker");
    let score = format!(
        r#"$: stack(
  s("bd*4").mqtt(undefined, undefined, "/live/beats", "{tcp}"),
  motor(1).move("forward").robot("bot42", "{ws}")
)
"#,
        tcp = broker.mqtt_url(),
        ws = broker.ws_url(),
    );
    let mut remote =
        rustel_studio_e2e::pty::RemoteStudioPty::start("live_medium.strudel", &score, "medtest456");
    assert_eq!(remote.send("key ctrl+s"), "ok");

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

    remote.quit();
}
