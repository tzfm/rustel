//! Minimal pure-Rust MQTT 3.1.1 packet codec (CONNECT, CONNACK, PUBLISH QoS 0,
//! PINGREQ, PINGRESP, DISCONNECT).

use std::io::{self, Read};

pub const MAX_TOPIC_BYTES: usize = 1024;
pub const MAX_PAYLOAD_BYTES: usize = 16 * 1024;

pub const PACKET_CONNECT: u8 = 1;
pub const PACKET_CONNACK: u8 = 2;
pub const PACKET_PUBLISH: u8 = 3;
pub const PACKET_PINGREQ: u8 = 12;
pub const PACKET_PINGRESP: u8 = 13;
pub const PACKET_DISCONNECT: u8 = 14;

fn push_remaining_length(out: &mut Vec<u8>, mut len: usize) -> Result<(), String> {
    if len > 268_435_455 {
        return Err("MQTT packet exceeds 256 MiB protocol limit".into());
    }
    loop {
        let mut encoded = (len % 128) as u8;
        len /= 128;
        if len > 0 {
            encoded |= 0x80;
        }
        out.push(encoded);
        if len == 0 {
            break;
        }
    }
    Ok(())
}

fn push_utf8(out: &mut Vec<u8>, text: &str) -> Result<(), String> {
    let len = u16::try_from(text.len()).map_err(|_| "MQTT string exceeds 65535 bytes")?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(text.as_bytes());
    Ok(())
}

/// Encode an MQTT 3.1.1 `CONNECT` packet (clean session, QoS 0).
pub fn encode_connect(
    client_id: &str,
    username: Option<&str>,
    password: Option<&str>,
    keep_alive_secs: u16,
) -> Result<Vec<u8>, String> {
    let mut body = Vec::with_capacity(64);
    // Protocol Name "MQTT" + Level 4 (3.1.1)
    push_utf8(&mut body, "MQTT")?;
    body.push(4);
    let mut flags = 0x02u8; // Clean Session
    if username.is_some() {
        flags |= 0x80;
        if password.is_some() {
            flags |= 0x40;
        }
    }
    body.push(flags);
    body.extend_from_slice(&keep_alive_secs.to_be_bytes());

    push_utf8(&mut body, client_id)?;
    if let Some(user) = username {
        push_utf8(&mut body, user)?;
        if let Some(pass) = password {
            push_utf8(&mut body, pass)?;
        }
    }

    let mut packet = Vec::with_capacity(5 + body.len());
    packet.push(PACKET_CONNECT << 4);
    push_remaining_length(&mut packet, body.len())?;
    packet.extend_from_slice(&body);
    Ok(packet)
}

/// Encode an MQTT 3.1.1 QoS 0 `PUBLISH` packet.
pub fn encode_publish(topic: &str, payload: &[u8]) -> Result<Vec<u8>, String> {
    if topic.is_empty() || topic.len() > MAX_TOPIC_BYTES {
        return Err(format!(
            "MQTT topic length must be 1..={MAX_TOPIC_BYTES} bytes"
        ));
    }
    if topic.contains('#') || topic.contains('+') {
        return Err("MQTT publish topic must not contain wildcards ('#' or '+')".into());
    }
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "MQTT payload exceeds the {} KiB limit",
            MAX_PAYLOAD_BYTES >> 10
        ));
    }
    let body_len = 2 + topic.len() + payload.len();
    let mut packet = Vec::with_capacity(5 + body_len);
    packet.push(PACKET_PUBLISH << 4); // DUP=0, QoS=0, RETAIN=0
    push_remaining_length(&mut packet, body_len)?;
    push_utf8(&mut packet, topic)?;
    packet.extend_from_slice(payload);
    Ok(packet)
}

pub fn encode_pingreq() -> [u8; 2] {
    [PACKET_PINGREQ << 4, 0]
}

pub fn encode_disconnect() -> [u8; 2] {
    [PACKET_DISCONNECT << 4, 0]
}

#[cfg(any(test, feature = "test-support"))]
pub fn encode_connack(return_code: u8) -> [u8; 4] {
    [PACKET_CONNACK << 4, 2, 0, return_code]
}

#[cfg(any(test, feature = "test-support"))]
pub fn encode_pingresp() -> [u8; 2] {
    [PACKET_PINGRESP << 4, 0]
}

/// Decode one MQTT fixed-header + body packet from `reader`.
pub fn read_packet(reader: &mut impl Read, max_body: usize) -> io::Result<(u8, u8, Vec<u8>)> {
    let mut first = [0u8; 1];
    reader.read_exact(&mut first)?;
    let packet_type = first[0] >> 4;
    let flags = first[0] & 0x0F;

    let mut multiplier: usize = 1;
    let mut remaining: usize = 0;
    for i in 0..4 {
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte)?;
        remaining =
            remaining.saturating_add(usize::from(byte[0] & 0x7F).saturating_mul(multiplier));
        if (byte[0] & 0x80) == 0 {
            break;
        }
        if i == 3 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "malformed MQTT remaining length",
            ));
        }
        multiplier *= 128;
    }
    if remaining > max_body {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "MQTT packet exceeds size bound",
        ));
    }
    let mut body = vec![0u8; remaining];
    reader.read_exact(&mut body)?;
    Ok((packet_type, flags, body))
}

/// Decode one MQTT packet directly from an already-buffered byte slice (used
/// after unwrapping a WebSocket binary frame).
pub fn decode_packet_slice(slice: &[u8], max_body: usize) -> io::Result<(u8, u8, Vec<u8>)> {
    let mut cursor = io::Cursor::new(slice);
    read_packet(&mut cursor, max_body)
}

#[cfg(any(test, feature = "test-support"))]
pub fn parse_connect_body(body: &[u8]) -> io::Result<(String, Option<String>, Option<String>)> {
    let read_str = |cursor: &mut usize| -> io::Result<String> {
        let len_bytes = body
            .get(*cursor..*cursor + 2)
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "truncated utf8 len"))?;
        let len = usize::from(u16::from_be_bytes([len_bytes[0], len_bytes[1]]));
        *cursor += 2;
        let bytes = body
            .get(*cursor..*cursor + len)
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "truncated utf8 body"))?;
        *cursor += len;
        String::from_utf8(bytes.to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid utf8"))
    };
    let mut cursor = 0usize;
    let proto = read_str(&mut cursor)?;
    if proto != "MQTT" && proto != "MQIsdp" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected MQTT protocol name",
        ));
    }
    if cursor + 4 > body.len() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "truncated CONNECT header",
        ));
    }
    let _level = body[cursor];
    let flags = body[cursor + 1];
    cursor += 4; // level + flags + keep_alive (2)
    let client_id = read_str(&mut cursor)?;
    // Skip will topic/message if will flag set.
    if (flags & 0x04) != 0 {
        let _ = read_str(&mut cursor)?;
        let _ = read_str(&mut cursor)?;
    }
    let username = if (flags & 0x80) != 0 {
        Some(read_str(&mut cursor)?)
    } else {
        None
    };
    let password = if (flags & 0x40) != 0 {
        Some(read_str(&mut cursor)?)
    } else {
        None
    };
    Ok((client_id, username, password))
}

#[cfg(any(test, feature = "test-support"))]
pub fn parse_publish_body(flags: u8, body: &[u8]) -> io::Result<(String, Vec<u8>)> {
    if body.len() < 2 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "truncated PUBLISH topic len",
        ));
    }
    let topic_len = usize::from(u16::from_be_bytes([body[0], body[1]]));
    let mut cursor = 2 + topic_len;
    if cursor > body.len() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "truncated PUBLISH topic",
        ));
    }
    let topic = String::from_utf8(body[2..cursor].to_vec())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid PUBLISH topic"))?;
    let qos = (flags >> 1) & 0x03;
    if qos > 0 {
        cursor = cursor.saturating_add(2);
    }
    if cursor > body.len() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "truncated PUBLISH packet id",
        ));
    }
    Ok((topic, body[cursor..].to_vec()))
}
