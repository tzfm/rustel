//! Studio end-to-end test for `.sdbus()` + `.superdirt()` UDP output.

#[global_allocator]
static AUDIO_CALLBACK_ALLOCATOR: rustel_audio::tripwire::TripwireAlloc =
    rustel_audio::tripwire::TripwireAlloc;

use std::net::UdpSocket;
use std::time::Duration;

use rustel_osc::{C_SET, DIRT_PLAY, OscValue, decode_bundle};
use rustel_studio_e2e::hermetic;

#[test]
fn studio_sends_superdirt_play_and_mid_note_c_set_bus_updates() {
    let dirt_rx = UdpSocket::bind("127.0.0.1:0").expect("bind dirt socket");
    dirt_rx.set_nonblocking(true).expect("nonblocking");
    let dirt_port = dirt_rx.local_addr().expect("dirt addr").port();

    let bus_rx = UdpSocket::bind("127.0.0.1:0").expect("bind bus socket");
    bus_rx.set_nonblocking(true).expect("nonblocking");
    let bus_port = bus_rx.local_addr().expect("bus addr").port();

    let mut studio = hermetic();
    studio.set_score(&format!(
        r#"setcps(2)
$: s("sawtooth").note("c2").slow(2).sdbus(0, "lpf", "200 800 2000 400").superdirt({dirt_port}, {bus_port})"#
    ));
    studio.chord("ctrl+s");

    let mut dirt_seen = 0usize;
    let mut bus_vals = Vec::new();
    let mut buf = [0u8; 4096];

    studio.pump_until(
        Duration::from_secs(6),
        "studio receives /dirt/play and multiple mid-note /c_set updates",
        |s| {
            while let Ok((n, _)) = dirt_rx.recv_from(&mut buf) {
                if let Some(bundle) = decode_bundle(&buf[..n]) {
                    dirt_seen += bundle
                        .messages
                        .iter()
                        .filter(|m| m.address == DIRT_PLAY)
                        .count();
                }
            }
            while let Ok((n, _)) = bus_rx.recv_from(&mut buf) {
                if let Some(bundle) = decode_bundle(&buf[..n]) {
                    for msg in bundle.messages {
                        if msg.address == C_SET
                            && let [OscValue::Int(0), OscValue::Float(val)] = msg.args.as_slice()
                        {
                            bus_vals.push(*val);
                        }
                    }
                }
            }
            s.studio.is_playing() && dirt_seen >= 1 && bus_vals.len() >= 3
        },
    );

    assert!(
        studio.studio.errors().is_none(),
        "unexpected studio errors: {:?}",
        studio.studio.errors()
    );
    assert!(
        bus_vals.contains(&200.0) && bus_vals.contains(&800.0),
        "{bus_vals:?}"
    );
}
