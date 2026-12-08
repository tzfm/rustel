/*
lib.rs - Non-blocking MQTT 3.1.1 output over TCP and WebSocket
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! Non-blocking MQTT 3.1.1 QoS 0 output over TCP (`mqtt://`, `tcp://`) and
//! RFC 6455 WebSocket (`ws://`) for Strudel's `.mqtt()` and `.robot()`.
//!
//! Destination parsing never calls DNS (`getaddrinfo`): only IP literals and
//! `localhost` are accepted so live playback can never block on a resolver.
//! All network I/O runs on a dedicated background worker fed by a bounded
//! channel; the caller's `try_send` never blocks or allocates unboundedly.

pub mod packet;
#[cfg(any(test, feature = "test-support"))]
pub mod test_broker;
mod ws;

use std::collections::HashMap;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use packet::{
    PACKET_CONNACK, decode_packet_slice, encode_connect, encode_disconnect, encode_pingreq,
    encode_publish, read_packet,
};
use ws::{client_handshake, read_frame, write_client_binary_frame};

pub use packet::{MAX_PAYLOAD_BYTES, MAX_TOPIC_BYTES};
#[cfg(any(test, feature = "test-support"))]
pub use test_broker::{MqttTestBroker, ReceivedPublish};

pub const DEFAULT_MQTT_HOST: &str = "mqtt://127.0.0.1:1883";
pub const DEFAULT_TCP_PORT: u16 = 1883;
pub const DEFAULT_WS_PORT: u16 = 9001;

const WORKER_QUEUE_CAPACITY: usize = 256;
const MAX_POOLED_CONNECTIONS: usize = 8;
const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
const IO_TIMEOUT: Duration = Duration::from_millis(500);
const KEEP_ALIVE_SECS: u16 = 30;
const INITIAL_BACKOFF: Duration = Duration::from_millis(100);
const MAX_BACKOFF: Duration = Duration::from_secs(2);

/// Wire framing used to reach an MQTT broker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MqttTransport {
    /// Raw MQTT 3.1.1 over TCP (`mqtt://` or `tcp://`).
    Tcp,
    /// MQTT 3.1.1 binary frames over RFC 6455 WebSocket (`ws://`).
    WebSocket,
}

/// A validated, resolver-free MQTT broker endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MqttEndpoint {
    pub transport: MqttTransport,
    pub addr: SocketAddr,
    pub host_header: String,
    pub path: String,
}

/// Whether `ip` stays on this machine (including IPv4-mapped IPv6 loopback).
pub fn ip_is_loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

/// Whether `ip` is unspecified, multicast, or broadcast (refused as an MQTT
/// target, mirroring `rustel_osc::ip_is_unsendable`).
pub fn ip_is_unsendable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_unspecified() || v4.is_multicast() || v4.is_broadcast(),
        IpAddr::V6(v6) => {
            v6.is_unspecified()
                || v6.is_multicast()
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| v4.is_unspecified() || v4.is_multicast() || v4.is_broadcast())
        }
    }
}

/// Parse an IP literal or `localhost` without invoking DNS.
pub fn parse_mqtt_ip(host: &str) -> Result<IpAddr, String> {
    let trimmed = host.trim();
    if trimmed.eq_ignore_ascii_case("localhost") {
        return Ok(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    unbracketed.parse::<IpAddr>().map_err(|_| {
        format!(
            "MQTT host {host:?} must be an IP address or localhost; hostnames are not resolved during playback"
        )
    })
}

/// Parse an MQTT broker URL (`mqtt://`, `tcp://`, or `ws://`) without DNS.
///
/// Accepts IPv4, bracketed IPv6, and `localhost`. Refuses `wss://` / `mqtts://`
/// explicitly because native TLS MQTT is not bundled (use a local TLS tunnel
/// or `mqtt://` / `ws://`).
pub fn parse_mqtt_endpoint(raw: &str) -> Result<MqttEndpoint, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("MQTT host URL must not be empty".into());
    }
    let (scheme, rest) = trimmed.split_once("://").ok_or_else(|| {
        format!("MQTT host {raw:?} must include a scheme (mqtt://, tcp://, or ws://)")
    })?;
    let scheme_lower = scheme.to_ascii_lowercase();
    let (transport, default_port) = match scheme_lower.as_str() {
        "mqtt" | "tcp" => (MqttTransport::Tcp, DEFAULT_TCP_PORT),
        "ws" => (MqttTransport::WebSocket, DEFAULT_WS_PORT),
        "wss" | "mqtts" => {
            return Err(format!(
                "MQTT transport {scheme_lower}:// is not supported directly; use mqtt:// or ws:// (or connect through a local loopback TLS proxy)"
            ));
        }
        other => {
            return Err(format!(
                "unsupported MQTT scheme {other:?}; expected mqtt://, tcp://, or ws://"
            ));
        }
    };

    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.contains('@') {
        return Err("MQTT host URL must not embed credentials; pass username and password arguments to .mqtt()".into());
    }
    let (host_str, port) = split_host_port(authority, default_port)?;
    if port == 0 {
        return Err("MQTT port must be between 1 and 65535".into());
    }
    let ip = parse_mqtt_ip(host_str)?;
    let addr = SocketAddr::new(ip, port);
    let host_header = match ip {
        IpAddr::V6(_) => format!("[{ip}]:{port}"),
        IpAddr::V4(_) => format!("{host_str}:{port}"),
    };
    if path.bytes().any(|b| b <= 0x20 || b >= 0x7F) {
        return Err(
            "MQTT WebSocket path contains invalid whitespace, control, or non-ASCII characters"
                .into(),
        );
    }
    let path = if path.is_empty() {
        "/".to_owned()
    } else {
        path.to_owned()
    };
    Ok(MqttEndpoint {
        transport,
        addr,
        host_header,
        path,
    })
}

fn split_host_port(authority: &str, default_port: u16) -> Result<(&str, u16), String> {
    if authority.is_empty() {
        return Err("MQTT host URL is missing a host".into());
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let Some(end) = rest.find(']') else {
            return Err("unterminated IPv6 literal in MQTT host URL".into());
        };
        let host = &authority[..=end + 1];
        let tail = &rest[end + 1..];
        if tail.is_empty() {
            return Ok((host, default_port));
        }
        let port_str = tail.strip_prefix(':').ok_or_else(|| {
            "unexpected characters after IPv6 address in MQTT host URL".to_owned()
        })?;
        let port = port_str
            .parse::<u16>()
            .map_err(|_| format!("invalid MQTT port {port_str:?}"))?;
        return Ok((host, port));
    }
    if let Some((host, port_str)) = authority.rsplit_once(':') {
        let port = port_str
            .parse::<u16>()
            .map_err(|_| format!("invalid MQTT port {port_str:?}"))?;
        Ok((host, port))
    } else {
        Ok((authority, default_port))
    }
}

/// One queued outbound MQTT QoS 0 publish message.
#[derive(Clone, Debug)]
pub struct MqttOutbound {
    pub endpoint: MqttEndpoint,
    pub client_id: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub topic: String,
    pub payload: Vec<u8>,
    pub due: Option<Instant>,
}

enum WorkerCommand {
    Publish(Box<MqttOutbound>),
    Flush(mpsc::Sender<()>),
    Shutdown,
}

#[derive(Default)]
struct Metrics {
    sent: AtomicU64,
    dropped: AtomicU64,
    failed: AtomicU64,
}

/// Non-blocking MQTT output worker. Spawns one background thread on first
/// construction and closes every broker socket cleanly on `Drop`.
pub struct MqttOutput {
    tx: SyncSender<WorkerCommand>,
    metrics: Arc<Metrics>,
    worker: Option<JoinHandle<()>>,
}

impl MqttOutput {
    pub fn spawn() -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel(WORKER_QUEUE_CAPACITY);
        let metrics = Arc::new(Metrics::default());
        let worker_metrics = Arc::clone(&metrics);
        let worker = thread::Builder::new()
            .name("rustel-mqtt-out".into())
            .spawn(move || worker_loop(rx, worker_metrics))?;
        Ok(Self {
            tx,
            metrics,
            worker: Some(worker),
        })
    }

    /// Queue one publish without blocking. Returns `false` if the bounded queue
    /// is full or the worker has shut down.
    pub fn try_send(&self, msg: MqttOutbound) -> bool {
        match self.tx.try_send(WorkerCommand::Publish(Box::new(msg))) {
            Ok(()) => true,
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.metrics.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    pub fn sent(&self) -> u64 {
        self.metrics.sent.load(Ordering::Relaxed)
    }

    pub fn dropped(&self) -> u64 {
        self.metrics.dropped.load(Ordering::Relaxed)
    }

    pub fn failed(&self) -> u64 {
        self.metrics.failed.load(Ordering::Relaxed)
    }

    /// Wait until the worker has processed every message queued before this call.
    pub fn flush(&self, timeout: Duration) -> bool {
        let (done_tx, done_rx) = mpsc::channel();
        if self.tx.send(WorkerCommand::Flush(done_tx)).is_err() {
            return false;
        }
        done_rx.recv_timeout(timeout).is_ok()
    }
}

impl Drop for MqttOutput {
    fn drop(&mut self) {
        let _ = self.tx.try_send(WorkerCommand::Shutdown);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ConnKey {
    endpoint: MqttEndpoint,
    client_id: String,
    username: Option<String>,
    password: Option<String>,
}

struct LiveConn {
    stream: TcpStream,
    transport: MqttTransport,
    last_activity: Instant,
    mask_counter: u32,
}

impl LiveConn {
    fn connect(key: &ConnKey, nonce: u64) -> io::Result<Self> {
        let mut stream = TcpStream::connect_timeout(&key.endpoint.addr, CONNECT_TIMEOUT)?;
        let _ = stream.set_nodelay(true);
        stream.set_read_timeout(Some(IO_TIMEOUT))?;
        stream.set_write_timeout(Some(IO_TIMEOUT))?;

        if key.endpoint.transport == MqttTransport::WebSocket {
            client_handshake(
                &mut stream,
                &key.endpoint.host_header,
                &key.endpoint.path,
                nonce,
            )?;
        }

        let connect_pkt = encode_connect(
            &key.client_id,
            key.username.as_deref(),
            key.password.as_deref(),
            KEEP_ALIVE_SECS,
        )
        .map_err(|msg| io::Error::new(io::ErrorKind::InvalidInput, msg))?;

        let mut conn = Self {
            stream,
            transport: key.endpoint.transport,
            last_activity: Instant::now(),
            mask_counter: (nonce as u32).wrapping_add(1),
        };
        conn.write_packet(&connect_pkt)?;
        let (pkt_type, _flags, body) = conn.read_packet()?;
        if pkt_type != PACKET_CONNACK || body.len() < 2 || body[1] != 0 {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                "MQTT broker rejected CONNECT",
            ));
        }
        conn.last_activity = Instant::now();
        Ok(conn)
    }

    fn write_packet(&mut self, bytes: &[u8]) -> io::Result<()> {
        match self.transport {
            MqttTransport::Tcp => {
                self.stream.write_all(bytes)?;
                self.stream.flush()?;
            }
            MqttTransport::WebSocket => {
                self.mask_counter = self
                    .mask_counter
                    .wrapping_mul(1_664_525)
                    .wrapping_add(1_013_904_223);
                write_client_binary_frame(&mut self.stream, bytes, self.mask_counter)?;
            }
        }
        self.last_activity = Instant::now();
        Ok(())
    }

    fn read_packet(&mut self) -> io::Result<(u8, u8, Vec<u8>)> {
        match self.transport {
            MqttTransport::Tcp => read_packet(&mut self.stream, 1024),
            MqttTransport::WebSocket => {
                let (opcode, payload) = read_frame(&mut self.stream)?;
                if opcode != 0x02 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "expected binary WebSocket frame from MQTT broker",
                    ));
                }
                decode_packet_slice(&payload, 1024)
            }
        }
    }

    fn disconnect_gracefully(&mut self) {
        let _ = self.write_packet(&encode_disconnect());
    }
}

struct BackoffState {
    next_retry: Instant,
    delay: Duration,
}

const MAX_SCHEDULE_AHEAD: Duration = Duration::from_secs(2);
const MAX_BACKOFF_ENTRIES: usize = 256;

fn record_backoff(
    backoffs: &mut HashMap<ConnKey, BackoffState>,
    key: ConnKey,
    now: Instant,
    delay: Duration,
) {
    prune_backoffs(backoffs, now);
    if !backoffs.contains_key(&key)
        && backoffs.len() >= MAX_BACKOFF_ENTRIES
        && let Some(oldest_key) = backoffs
            .iter()
            .min_by_key(|(_, state)| state.next_retry)
            .map(|(k, _)| k.clone())
    {
        backoffs.remove(&oldest_key);
    }
    backoffs.insert(
        key,
        BackoffState {
            next_retry: now + delay,
            delay,
        },
    );
}

/// Forget a backoff that ran out longer ago than the longest delay. One
/// that ran out just now stays, so the next failure of its broker doubles
/// the delay.
fn prune_backoffs(backoffs: &mut HashMap<ConnKey, BackoffState>, now: Instant) {
    backoffs.retain(|_, state| now.saturating_duration_since(state.next_retry) < MAX_BACKOFF);
}

fn deliver_publish(
    msg: MqttOutbound,
    conns: &mut HashMap<ConnKey, LiveConn>,
    backoffs: &mut HashMap<ConnKey, BackoffState>,
    nonce: &mut u64,
    metrics: &Metrics,
) {
    let Ok(packet) = encode_publish(&msg.topic, &msg.payload) else {
        metrics.failed.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let key = ConnKey {
        endpoint: msg.endpoint,
        client_id: msg.client_id,
        username: msg.username,
        password: msg.password,
    };
    let now = Instant::now();
    if let Some(backoff) = backoffs.get(&key)
        && now < backoff.next_retry
    {
        metrics.failed.fetch_add(1, Ordering::Relaxed);
        return;
    }
    if !conns.contains_key(&key) {
        if conns.len() >= MAX_POOLED_CONNECTIONS
            && let Some(oldest_key) = conns
                .iter()
                .min_by_key(|(_, conn)| conn.last_activity)
                .map(|(k, _)| k.clone())
            && let Some(mut evicted) = conns.remove(&oldest_key)
        {
            evicted.disconnect_gracefully();
        }
        *nonce = nonce.wrapping_add(1);
        match LiveConn::connect(&key, *nonce) {
            Ok(conn) => {
                backoffs.remove(&key);
                conns.insert(key.clone(), conn);
            }
            Err(_) => {
                let delay = backoffs
                    .get(&key)
                    .map_or(INITIAL_BACKOFF, |b| (b.delay * 2).min(MAX_BACKOFF));
                record_backoff(backoffs, key, now, delay);
                metrics.failed.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
    }
    if let Some(conn) = conns.get_mut(&key) {
        if conn.write_packet(&packet).is_ok() {
            metrics.sent.fetch_add(1, Ordering::Relaxed);
        } else {
            conns.remove(&key);
            *nonce = nonce.wrapping_add(1);
            if let Ok(mut fresh) = LiveConn::connect(&key, *nonce)
                && fresh.write_packet(&packet).is_ok()
            {
                conns.insert(key, fresh);
                metrics.sent.fetch_add(1, Ordering::Relaxed);
            } else {
                record_backoff(backoffs, key, now, INITIAL_BACKOFF);
                metrics.failed.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

// Used only to seed the RFC 6455 WebSocket handshake nonce from OS entropy
// while keeping this crate dependency-free, not for HashMap iteration order.
#[allow(clippy::disallowed_types)]
fn initial_ws_nonce() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish()
}

fn worker_loop(rx: mpsc::Receiver<WorkerCommand>, metrics: Arc<Metrics>) {
    let mut conns: HashMap<ConnKey, LiveConn> = HashMap::new();
    let mut backoffs: HashMap<ConnKey, BackoffState> = HashMap::new();
    let mut scheduled: Vec<(Instant, MqttOutbound)> = Vec::new();
    let mut nonce: u64 = initial_ws_nonce();

    loop {
        let now = Instant::now();
        let mut idx = 0;
        while idx < scheduled.len() {
            if scheduled[idx].0 <= now {
                let (_, msg) = scheduled.remove(idx);
                deliver_publish(msg, &mut conns, &mut backoffs, &mut nonce, &metrics);
            } else {
                idx += 1;
            }
        }

        let wait = scheduled
            .iter()
            .map(|(due, _)| due.saturating_duration_since(Instant::now()))
            .min()
            .unwrap_or(Duration::from_secs(5))
            .min(Duration::from_secs(5));

        let cmd = match rx.recv_timeout(wait) {
            Ok(cmd) => cmd,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if scheduled.is_empty() {
                    let now = Instant::now();
                    prune_backoffs(&mut backoffs, now);
                    let ping_after = Duration::from_secs(u64::from(KEEP_ALIVE_SECS) / 2);
                    conns.retain(|_, conn| {
                        if now.duration_since(conn.last_activity) >= ping_after {
                            conn.write_packet(&encode_pingreq()).is_ok()
                        } else {
                            true
                        }
                    });
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        match cmd {
            WorkerCommand::Shutdown => break,
            WorkerCommand::Flush(reply) => {
                for (_, msg) in scheduled.drain(..) {
                    deliver_publish(msg, &mut conns, &mut backoffs, &mut nonce, &metrics);
                }
                let _ = reply.send(());
            }
            WorkerCommand::Publish(msg) => {
                let msg = *msg;
                let now = Instant::now();
                if let Some(due) = msg.due
                    && due > now
                {
                    if scheduled.len() >= WORKER_QUEUE_CAPACITY {
                        metrics.dropped.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    let capped = due.min(now + MAX_SCHEDULE_AHEAD);
                    scheduled.push((capped, msg));
                } else {
                    deliver_publish(msg, &mut conns, &mut backoffs, &mut nonce, &metrics);
                }
            }
        }
    }

    for (_, mut conn) in conns {
        conn.disconnect_gracefully();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tcp_and_ws_endpoints_without_dns() {
        let tcp = parse_mqtt_endpoint("mqtt://127.0.0.1:1883").expect("tcp");
        assert_eq!(tcp.transport, MqttTransport::Tcp);
        assert_eq!(tcp.addr.port(), 1883);
        assert!(ip_is_loopback(tcp.addr.ip()));

        let ws = parse_mqtt_endpoint("ws://localhost:9001/mqtt").expect("ws");
        assert_eq!(ws.transport, MqttTransport::WebSocket);
        assert_eq!(ws.addr.port(), 9001);
        assert_eq!(ws.path, "/mqtt");
        assert!(ip_is_loopback(ws.addr.ip()));

        assert!(parse_mqtt_endpoint("mqtt://example.com:1883").is_err());
        assert!(parse_mqtt_endpoint("wss://127.0.0.1:8883/").is_err());
        assert!(parse_mqtt_endpoint("mqtt://user:pass@127.0.0.1:1883").is_err());
        assert!(
            parse_mqtt_endpoint("ws://127.0.0.1:9001/mqtt HTTP/1.1\r\nX-Inject: 1\r\n\r\n")
                .is_err()
        );
        assert!(parse_mqtt_endpoint("ws://127.0.0.1:9001/mqtt\nEvil: 1").is_err());
        assert!(parse_mqtt_endpoint("ws://127.0.0.1:9001/mqtt with spaces").is_err());
    }

    #[test]
    fn ws_handshake_preserves_coalesced_frame_and_rejects_oversized_response() {
        use std::io::Cursor;

        struct MockStream {
            read: Cursor<Vec<u8>>,
            written: Vec<u8>,
        }
        impl io::Read for MockStream {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.read.read(buf)
            }
        }
        impl io::Write for MockStream {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.written.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let nonce = initial_ws_nonce();
        let accept = ws::websocket_accept(&ws::websocket_key(nonce));

        // Coalesce a server binary CONNACK frame into the same buffer right after 101 headers.
        let mut wire = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\r\n"
        )
        .into_bytes();
        ws::write_server_binary_frame(&mut wire, &[0x20, 0x02, 0x00, 0x00]).expect("frame");

        let mut mock = MockStream {
            read: Cursor::new(wire),
            written: Vec::new(),
        };
        ws::client_handshake(&mut mock, "127.0.0.1:9001", "/mqtt", nonce).expect("handshake");
        let (opcode, payload) = ws::read_frame(&mut mock).expect("coalesced frame");
        assert_eq!(opcode, 0x02);
        assert_eq!(payload, vec![0x20, 0x02, 0x00, 0x00]);

        // Unterminated oversized header stream is rejected without reading past the cap.
        let mut flooded = MockStream {
            read: Cursor::new(vec![b'A'; 32 * 1024]),
            written: Vec::new(),
        };
        assert!(
            ws::client_handshake(&mut flooded, "127.0.0.1:9001", "/mqtt", initial_ws_nonce())
                .is_err()
        );

        // CRLF path injection is refused even if client_handshake is called directly.
        let mut injected = MockStream {
            read: Cursor::new(Vec::new()),
            written: Vec::new(),
        };
        assert!(
            ws::client_handshake(
                &mut injected,
                "127.0.0.1:9001",
                "/a\r\nHost: evil",
                initial_ws_nonce(),
            )
            .is_err()
        );
        assert!(injected.written.is_empty());
    }

    #[test]
    fn backoff_map_stays_bounded_and_prunes_expired() {
        let ep = parse_mqtt_endpoint("mqtt://127.0.0.1:1883").expect("ep");
        let now = Instant::now();
        let mut backoffs = HashMap::new();
        for i in 0..(MAX_BACKOFF_ENTRIES + 32) {
            let key = ConnKey {
                endpoint: ep.clone(),
                client_id: format!("c-{i}"),
                username: None,
                password: None,
            };
            record_backoff(&mut backoffs, key, now, Duration::from_secs(10));
        }
        assert_eq!(backoffs.len(), MAX_BACKOFF_ENTRIES);

        let later = now + Duration::from_secs(20);
        let key = ConnKey {
            endpoint: ep,
            client_id: "fresh".into(),
            username: None,
            password: None,
        };
        record_backoff(&mut backoffs, key.clone(), later, Duration::from_secs(10));
        assert_eq!(backoffs.len(), 1);

        // A backoff that just ran out stays while another broker fails, so
        // its own next failure still doubles it.
        let other = ConnKey {
            client_id: "other".into(),
            ..key.clone()
        };
        let retry = later + Duration::from_secs(10) + INITIAL_BACKOFF;
        record_backoff(&mut backoffs, other, retry, INITIAL_BACKOFF);
        assert!(backoffs.contains_key(&key));
    }

    #[test]
    fn publishes_over_raw_tcp_and_websocket_to_local_broker() {
        let broker = MqttTestBroker::start().expect("broker");
        let output = MqttOutput::spawn().expect("mqtt output");

        let tcp_ep = parse_mqtt_endpoint(&broker.mqtt_url()).expect("tcp url");
        let ws_ep = parse_mqtt_endpoint(&broker.ws_url()).expect("ws url");

        assert!(output.try_send(MqttOutbound {
            endpoint: tcp_ep,
            client_id: "rustel-tcp-test".into(),
            username: Some("alice".into()),
            password: Some("secret".into()),
            topic: "/synth/kick".into(),
            payload: br#"{"s":"bd"}"#.to_vec(),
            due: None,
        }));
        assert!(output.try_send(MqttOutbound {
            endpoint: ws_ep,
            client_id: "rustel-ws-test".into(),
            username: None,
            password: None,
            topic: "/move/bot1".into(),
            payload: br#"{"motor":1,"move":"forward"}"#.to_vec(),
            due: None,
        }));

        assert!(output.flush(Duration::from_secs(3)));
        let received = broker.wait_for_messages(2, Duration::from_secs(3));
        assert_eq!(received.len(), 2, "got: {received:?}");

        let tcp_msg = received
            .iter()
            .find(|m| !m.via_websocket)
            .expect("tcp publish");
        assert_eq!(tcp_msg.topic, "/synth/kick");
        assert_eq!(tcp_msg.payload_utf8(), Some(r#"{"s":"bd"}"#));
        assert_eq!(tcp_msg.client_id, "rustel-tcp-test");
        assert_eq!(tcp_msg.username.as_deref(), Some("alice"));
        assert_eq!(tcp_msg.password.as_deref(), Some("secret"));

        let ws_msg = received
            .iter()
            .find(|m| m.via_websocket)
            .expect("ws publish");
        assert_eq!(ws_msg.topic, "/move/bot1");
        assert_eq!(
            ws_msg.payload_utf8(),
            Some(r#"{"motor":1,"move":"forward"}"#)
        );
        assert_eq!(ws_msg.client_id, "rustel-ws-test");
        assert_eq!(output.sent(), 2);
        assert_eq!(output.failed(), 0);
    }
}
