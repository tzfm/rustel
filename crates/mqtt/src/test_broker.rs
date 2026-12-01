//! Tiny in-process local MQTT 3.1.1 + WebSocket test broker for end-to-end
//! verification (TCP `mqtt://` and WebSocket `ws://` on the same ephemeral
//! loopback port).

use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::packet::{
    MAX_PAYLOAD_BYTES, MAX_TOPIC_BYTES, PACKET_CONNECT, PACKET_DISCONNECT, PACKET_PINGREQ,
    PACKET_PUBLISH, decode_packet_slice, encode_connack, encode_pingresp, parse_connect_body,
    parse_publish_body, read_packet,
};
use crate::ws::{read_frame, websocket_accept, write_server_binary_frame};

/// One `PUBLISH` packet received by [`MqttTestBroker`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceivedPublish {
    pub topic: String,
    pub payload: Vec<u8>,
    pub client_id: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub via_websocket: bool,
}

impl ReceivedPublish {
    pub fn payload_utf8(&self) -> Option<&str> {
        std::str::from_utf8(&self.payload).ok()
    }
}

struct BrokerState {
    messages: Mutex<Vec<ReceivedPublish>>,
    notify: Condvar,
    stop: AtomicBool,
}

/// Real local MQTT 3.1.1 broker bound to `127.0.0.1:0` accepting both raw TCP
/// (`mqtt://127.0.0.1:<port>`) and WebSocket (`ws://127.0.0.1:<port>/mqtt`).
pub struct MqttTestBroker {
    addr: SocketAddr,
    state: Arc<BrokerState>,
    accept_thread: Option<JoinHandle<()>>,
}

impl MqttTestBroker {
    /// Start a fresh broker on an ephemeral loopback port.
    pub fn start() -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let state = Arc::new(BrokerState {
            messages: Mutex::new(Vec::new()),
            notify: Condvar::new(),
            stop: AtomicBool::new(false),
        });
        let worker_state = Arc::clone(&state);
        let accept_thread = thread::Builder::new()
            .name("rustel-mqtt-test-broker".into())
            .spawn(move || accept_loop(listener, worker_state))?;
        Ok(Self {
            addr,
            state,
            accept_thread: Some(accept_thread),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn mqtt_url(&self) -> String {
        format!("mqtt://{}", self.addr)
    }

    pub fn ws_url(&self) -> String {
        format!("ws://{}/mqtt", self.addr)
    }

    /// Snapshot every `PUBLISH` received so far.
    pub fn messages(&self) -> Vec<ReceivedPublish> {
        self.state
            .messages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Wait until at least `count` `PUBLISH` packets arrive or `timeout` passes.
    pub fn wait_for_messages(&self, count: usize, timeout: Duration) -> Vec<ReceivedPublish> {
        let deadline = Instant::now() + timeout;
        let mut guard = self
            .state
            .messages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while guard.len() < count {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let wait = deadline.saturating_duration_since(now);
            let (next, _) = self
                .state
                .notify
                .wait_timeout(guard, wait)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard = next;
        }
        guard.clone()
    }
}

impl Drop for MqttTestBroker {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(50));
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

fn accept_loop(listener: TcpListener, state: Arc<BrokerState>) {
    let mut clients: Vec<JoinHandle<()>> = Vec::new();
    while !state.stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _)) => {
                if state.stop.load(Ordering::Acquire) {
                    break;
                }
                let client_state = Arc::clone(&state);
                if let Ok(handle) = thread::Builder::new()
                    .name("rustel-mqtt-test-client".into())
                    .spawn(move || handle_client(stream, client_state))
                {
                    clients.push(handle);
                }
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    }
    for handle in clients {
        let _ = handle.join();
    }
}

fn handle_client(stream: TcpStream, state: Arc<BrokerState>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));

    let mut peek = [0u8; 4];
    loop {
        if state.stop.load(Ordering::Acquire) {
            return;
        }
        match stream.peek(&mut peek) {
            Ok(n) if n >= 3 => break,
            Ok(0) => return,
            Ok(_) => thread::sleep(Duration::from_millis(5)),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(_) => return,
        }
    }

    if &peek[0..3] == b"GET" {
        let _ = handle_ws_client(stream, &state);
    } else {
        let _ = handle_tcp_client(stream, &state);
    }
}

fn handle_tcp_client(mut stream: TcpStream, state: &BrokerState) -> io::Result<()> {
    let max_body = MAX_TOPIC_BYTES + MAX_PAYLOAD_BYTES + 64;
    let mut client_id = String::new();
    let mut username = None;
    let mut password = None;

    while !state.stop.load(Ordering::Acquire) {
        let (pkt_type, flags, body) = match read_packet(&mut stream, max_body) {
            Ok(pkt) => pkt,
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(_) => break,
        };
        if !process_packet(
            pkt_type,
            flags,
            &body,
            false,
            &mut client_id,
            &mut username,
            &mut password,
            state,
            |reply| stream.write_all(reply).and_then(|()| stream.flush()),
        )? {
            break;
        }
    }
    Ok(())
}

fn handle_ws_client(mut stream: TcpStream, state: &BrokerState) -> io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut key = None;
    let mut protocol_mqtt = false;
    for _ in 0..64 {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("sec-websocket-key") {
                key = Some(v.trim().to_owned());
            } else if k.trim().eq_ignore_ascii_case("sec-websocket-protocol")
                && v.to_ascii_lowercase().contains("mqtt")
            {
                protocol_mqtt = true;
            }
        }
    }
    let key = key.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing ws key"))?;
    let accept = websocket_accept(&key);
    let mut response = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {accept}\r\n"
    );
    if protocol_mqtt {
        response.push_str("Sec-WebSocket-Protocol: mqtt\r\n");
    }
    response.push_str("\r\n");
    stream.write_all(response.as_bytes())?;
    stream.flush()?;

    let max_body = MAX_TOPIC_BYTES + MAX_PAYLOAD_BYTES + 64;
    let mut client_id = String::new();
    let mut username = None;
    let mut password = None;

    while !state.stop.load(Ordering::Acquire) {
        let (opcode, frame) = match read_frame(&mut reader) {
            Ok(f) => f,
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(_) => break,
        };
        if opcode == 0x08 {
            // Close frame
            break;
        }
        if opcode != 0x02 {
            continue;
        }
        let Ok((pkt_type, flags, body)) = decode_packet_slice(&frame, max_body) else {
            break;
        };
        if !process_packet(
            pkt_type,
            flags,
            &body,
            true,
            &mut client_id,
            &mut username,
            &mut password,
            state,
            |reply| write_server_binary_frame(&mut stream, reply),
        )? {
            break;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn process_packet(
    pkt_type: u8,
    flags: u8,
    body: &[u8],
    via_websocket: bool,
    client_id: &mut String,
    username: &mut Option<String>,
    password: &mut Option<String>,
    state: &BrokerState,
    mut send_reply: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<bool> {
    match pkt_type {
        PACKET_CONNECT => {
            let (cid, user, pass) = parse_connect_body(body)?;
            *client_id = cid;
            *username = user;
            *password = pass;
            send_reply(&encode_connack(0))?;
            Ok(true)
        }
        PACKET_PUBLISH => {
            let (topic, payload) = parse_publish_body(flags, body)?;
            let mut guard = state
                .messages
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.push(ReceivedPublish {
                topic,
                payload,
                client_id: client_id.clone(),
                username: username.clone(),
                password: password.clone(),
                via_websocket,
            });
            state.notify.notify_all();
            Ok(true)
        }
        PACKET_PINGREQ => {
            send_reply(&encode_pingresp())?;
            Ok(true)
        }
        PACKET_DISCONNECT => Ok(false),
        _ => Ok(true),
    }
}
