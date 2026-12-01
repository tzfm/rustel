#![cfg(feature = "test-support")]

use std::time::{Duration, Instant};

use rustel_fraction::Fraction;
use rustel_runtime::{ScoreWebSocketAccess, Session, SessionConfig, WebSocketTestServer};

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

fn first_cutoff(session: &Session) -> Option<f64> {
    let haps = session
        .query(Fraction::from(0), Fraction::from(1))
        .expect("query");
    haps.first()?.value.get("cutoff")?.as_f64()
}

#[test]
fn websocket_is_off_by_default_and_connects_live_when_permitted_and_disconnects_when_revoked() {
    let server = WebSocketTestServer::start().expect("ws test server");
    let url = server.url();
    let score = format!(
        "const ws = websocket('{url}')\n\
         $: s('sawtooth').note('c3').lpf(ws.fmap(m => m.cutoff ?? 500))"
    );

    // Off by default: evaluating never opens a socket and records the refused address.
    let mut session = Session::new().expect("session");
    session.evaluate(&score).expect("evaluate denied websocket");
    assert_eq!(first_cutoff(&session), Some(500.0));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        server.connection_count(),
        0,
        "denied websocket must never connect"
    );
    assert_eq!(
        session
            .config()
            .score_websocket_access
            .take_refused_addresses(),
        vec![url.clone()]
    );

    // Granting permission live connects without re-evaluating the score.
    let mut granted = ScoreWebSocketAccess::denied();
    granted.permit_address(&url).expect("permit url");
    session.set_score_websocket_access(granted);

    assert!(
        server.wait_for_client(Duration::from_secs(3)),
        "live grant should connect websocket client"
    );
    server.send_text(r#"{"cutoff": 2400}"#);
    assert!(
        wait_until(Duration::from_secs(3), || first_cutoff(&session)
            == Some(2400.0)),
        "expected cutoff to update from JSON message, got {:?}",
        first_cutoff(&session)
    );

    // Invalid JSON is ignored and keeps the last valid value.
    server.send_text("not valid json {{{");
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(first_cutoff(&session), Some(2400.0));

    // A later valid message updates the pattern again.
    let changes_before = session.websocket_changes();
    server.send_text(r#"{"cutoff": 1200}"#);
    assert!(
        wait_until(Duration::from_secs(3), || {
            session.websocket_changes() > changes_before && first_cutoff(&session) == Some(1200.0)
        }),
        "expected second JSON message to update cutoff"
    );

    // Revoking permission disconnects and resets the value back to `{}`.
    session.set_score_websocket_access(ScoreWebSocketAccess::denied());
    assert_eq!(first_cutoff(&session), Some(500.0));
    assert!(
        wait_until(Duration::from_secs(3), || server.live_client_count() == 0),
        "revoking websocket permission should disconnect the client"
    );
}

#[test]
fn websocket_origin_prefix_allows_subpaths_and_rejects_bad_schemes() {
    let server = WebSocketTestServer::start().expect("ws test server");
    let origin = server.url();
    let subpath = format!("{origin}/sensors/imu?rate=60");

    let mut access = ScoreWebSocketAccess::denied();
    access.permit_address(&origin).expect("permit origin");
    let mut session =
        Session::with_config(SessionConfig::default().with_score_websocket_access(access))
            .expect("session");

    let score = format!(
        "const imu = websocket('{subpath}')\n\
         $: s('sine').note('c3').lpf(imu.fmap(m => m.freq ?? 400))"
    );
    session.evaluate(&score).expect("evaluate subpath");
    assert!(
        server.wait_for_client(Duration::from_secs(3)),
        "origin grant should allow subpath connection"
    );
    server.send_text(r#"{"freq": 1850}"#);
    assert!(
        wait_until(Duration::from_secs(3), || first_cutoff(&session)
            == Some(1850.0)),
        "subpath websocket should receive JSON updates"
    );

    let err = session
        .evaluate("websocket('http://127.0.0.1:8080')")
        .expect_err("non-ws scheme must be rejected");
    assert!(err.to_string().contains("ws://"), "{err}");
}
