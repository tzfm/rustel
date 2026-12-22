//! End-to-end tests for SuperDirt mid-note control bus modulation (`.superdirt()` / `.sdbus()`).

#![cfg(feature = "osc")]

use std::net::UdpSocket;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

use rustel_osc::{C_SET, DIRT_PLAY, OscSender, OscValue, decode_bundle};
use rustel_runtime::score_check::check_score;
use rustel_runtime::{Language, Session, SessionConfig};

#[test]
fn superdirt_sdbus_sends_onset_and_mid_note_c_set_updates_over_udp() {
    let dirt_rx = UdpSocket::bind("127.0.0.1:0").expect("bind dirt socket");
    dirt_rx
        .set_read_timeout(Some(Duration::from_millis(50)))
        .expect("timeout");
    let dirt_port = dirt_rx.local_addr().expect("dirt addr").port();

    let bus_rx = UdpSocket::bind("127.0.0.1:0").expect("bind bus socket");
    bus_rx
        .set_read_timeout(Some(Duration::from_millis(50)))
        .expect("timeout");
    let bus_port = bus_rx.local_addr().expect("bus addr").port();

    let mut session =
        Session::with_config(SessionConfig::default().with_cps(1.0)).expect("session");
    session
        .evaluate(&format!(
            r#"s("sawtooth").note("c2").slow(2).sdbus(0, "lpf", "200 800 2000 400").superdirt({dirt_port}, {bus_port})"#
        ))
        .expect("evaluate superdirt score");

    let sender = OscSender::new().expect("osc sender");
    let mut dirt_messages = Vec::new();
    let mut bus_messages = Vec::new();
    let mut buf = [0u8; 4096];

    // Step across 1.9 seconds (almost one 2-cycle note at 1 cps) in 50 ms ticks.
    let mut t = 0.0;
    while t < 1.9 {
        let _ = session
            .schedule_audio_through(t, t + 0.05, 48_000)
            .expect("schedule window");
        let pending = session.take_pending_osc();
        for (_, intent) in pending {
            let dest = intent.destination.expect("approved destination");
            assert!(sender.send_message(dest, SystemTime::now(), intent.address, &intent.args));
        }
        t += 0.05;
    }
    while let Ok((n, _)) = dirt_rx.recv_from(&mut buf) {
        let bundle = decode_bundle(&buf[..n]).expect("decode dirt bundle");
        dirt_messages.extend(bundle.messages);
    }
    while let Ok((n, _)) = bus_rx.recv_from(&mut buf) {
        let bundle = decode_bundle(&buf[..n]).expect("decode bus bundle");
        bus_messages.extend(bundle.messages);
    }

    assert_eq!(
        dirt_messages.len(),
        1,
        "one 2-cycle note triggers /dirt/play exactly once: {dirt_messages:?}"
    );
    assert_eq!(dirt_messages[0].address, DIRT_PLAY);
    let pairs: Vec<(&str, &OscValue)> = dirt_messages[0]
        .args
        .as_chunks::<2>()
        .0
        .iter()
        .filter_map(|pair| match pair {
            [OscValue::Str(k), v] => Some((k.as_str(), v)),
            _ => None,
        })
        .collect();
    assert!(
        pairs
            .iter()
            .any(|(k, v)| *k == "cutoff" && **v == OscValue::Str("c0".into())),
        "lpf alias must resolve to SuperDirt canonical cutoff=c0: {pairs:?}"
    );
    assert!(
        pairs
            .iter()
            .all(|(k, _)| !k.starts_with('^') && *k != "superdirt" && *k != "busport"),
        "internal bus metadata must not leak into /dirt/play: {pairs:?}"
    );

    let bus_vals: Vec<(i32, f32)> = bus_messages
        .iter()
        .map(|msg| {
            assert_eq!(msg.address, C_SET);
            match msg.args.as_slice() {
                [OscValue::Int(id), OscValue::Float(val)] => (*id, *val),
                other => panic!("unexpected /c_set args: {other:?}"),
            }
        })
        .collect();
    assert_eq!(
        bus_vals,
        vec![
            (0, 200.0),
            (0, 800.0),
            (0, 2000.0),
            (0, 400.0),
            (0, 200.0),
            (0, 800.0),
            (0, 2000.0),
            (0, 400.0),
        ],
        "expected four discrete bus updates per cycle across the 2-cycle sustaining note"
    );
}

/// SuperCollider numbers its control buses from 0. Any other bus is refused
/// with the score, so no `/dirt/play` goes out with a broken bus name.
#[test]
fn sdbus_refuses_what_no_bus_message_can_carry() {
    for (arguments, needs) in [
        (r#"-1, "lpf", 800"#, "a whole bus number from 0, not -1"),
        (r#"1.5, "lpf", 800"#, "a whole bus number from 0, not 1.5"),
        (
            r#""abc", "lpf", 800"#,
            "a whole bus number from 0, not \"abc\"",
        ),
        (r#"0, 5, 800"#, "a control name in quotes, not 5"),
        (
            r#"0, "lpf", "loud""#,
            "a number for the bus value, not \"loud\"",
        ),
    ] {
        let mut session = Session::new().expect("session");
        session.set_direct_diagnostic_logging(false);
        let score = format!(r#"s("sawtooth").sdbus({arguments}).superdirt()"#);
        let check = check_score(
            &score,
            Language::Strudel,
            None,
            &mut session,
            &AtomicBool::new(false),
        );
        let refusal = check.eval_error.map(|error| error.message);
        assert!(
            refusal
                .as_ref()
                .is_some_and(|refusal| refusal.contains(&format!("sdbus needs {needs}"))),
            "{score}: {refusal:?}"
        );
        let _ = session.schedule_audio_through(0.0, 0.5, 48_000);
        let sent = session.take_pending_osc();
        assert!(sent.is_empty(), "{score}: {} messages", sent.len());
    }
}

#[test]
fn superdirt_sdbus_streams_continuous_signal_updates_and_respects_host_policy() {
    let mut session =
        Session::with_config(SessionConfig::default().with_cps(1.0)).expect("session");
    session
        .evaluate(
            r#"s("sawtooth").note("c2").slow(2).sdbus(3, "lpf", sine.range(200, 2000).seg(16)).superdirt(57120, 57110)"#,
        )
        .expect("evaluate continuous sdbus");

    let mut dirt_count = 0usize;
    let mut bus_values = Vec::new();
    let mut t = 0.0;
    while t < 0.8 {
        let _ = session
            .schedule_audio_through(t, t + 0.05, 48_000)
            .expect("schedule window");
        for (_, intent) in session.take_pending_osc() {
            if intent.address == DIRT_PLAY {
                dirt_count += 1;
            } else if intent.address == C_SET
                && let [OscValue::Int(3), OscValue::Float(val)] = intent.args.as_slice()
            {
                bus_values.push(*val);
            }
        }
        t += 0.05;
    }
    assert_eq!(
        dirt_count, 1,
        "continuous sdbus must not re-trigger /dirt/play"
    );
    assert!(
        bus_values.len() >= 4,
        "expected smooth continuous /c_set updates, got {bus_values:?}"
    );
    let min = bus_values.iter().copied().fold(f32::INFINITY, f32::min);
    let max = bus_values.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    assert!(
        max - min > 100.0,
        "expected varying bus values from sine.range(200, 2000), got {bus_values:?}"
    );

    // Non-loopback host is refused on both /c_set and /dirt/play without a grant.
    let mut blocked = Session::new().expect("session");
    blocked.set_direct_diagnostic_logging(false);
    blocked
        .evaluate(r#"s("bd").oschost('10.0.0.9').sdbus(0, "lpf", "400 800").superdirt()"#)
        .expect("evaluate blocked superdirt");
    let _ = blocked
        .schedule_audio_through(0.0, 0.5, 48_000)
        .expect("schedule");
    assert!(blocked.take_pending_osc().is_empty());
    assert!(
        blocked
            .take_diagnostics()
            .iter()
            .any(|d| d.kind == "osc-refused")
    );
}
