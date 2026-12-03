//! Minimal pure-Rust RFC 6455 WebSocket framing + RFC 3174 SHA-1 handshake
//! for MQTT-over-WebSocket (`ws://`) transport.

use std::io::{self, Read, Write};

const WS_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_WS_FRAME_PAYLOAD: usize = 64 * 1024;
const MAX_HANDSHAKE_RESPONSE_BYTES: usize = 8 * 1024;
const MAX_HANDSHAKE_HEADERS: usize = 64;

/// Pure-Rust RFC 3174 SHA-1 digest, used exclusively for RFC 6455
/// `Sec-WebSocket-Accept` handshake validation.
pub(crate) fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for block in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, word) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDCu32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

pub(crate) fn base64_encode(bytes: &[u8]) -> String {
    const ALPHA: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(ALPHA[(b0 >> 2) as usize] as char);
        out.push(ALPHA[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHA[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHA[(b2 & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub(crate) fn websocket_key(nonce: u64) -> String {
    let mut raw_key = [0u8; 16];
    raw_key[0..8].copy_from_slice(&nonce.to_le_bytes());
    raw_key[8..16].copy_from_slice(&nonce.wrapping_mul(0x9E37_79B9_7F4A_7C15).to_be_bytes());
    base64_encode(&raw_key)
}

pub(crate) fn websocket_accept(client_key: &str) -> String {
    let mut input = Vec::with_capacity(client_key.len() + WS_GUID.len());
    input.extend_from_slice(client_key.trim().as_bytes());
    input.extend_from_slice(WS_GUID);
    base64_encode(&sha1(&input))
}

fn has_invalid_http_token_byte(value: &str) -> bool {
    value.bytes().any(|b| b <= 0x20 || b >= 0x7F)
}

/// Read an HTTP/1.1 response header block without buffering past the blank
/// terminator line, so any WebSocket frames coalesced into the same TCP packet
/// remain unread on `reader`.
fn read_http_response_head(reader: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    while buf.len() < MAX_HANDSHAKE_RESPONSE_BYTES {
        let n = reader.read(&mut byte)?;
        if n == 0 {
            break;
        }
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") || buf.ends_with(b"\n\n") {
            return Ok(buf);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "WebSocket handshake response incomplete or exceeds size limit",
    ))
}

/// Perform an RFC 6455 client upgrade requesting the `mqtt` subprotocol.
pub(crate) fn client_handshake(
    stream: &mut (impl Read + Write),
    host_header: &str,
    path: &str,
    nonce: u64,
) -> io::Result<()> {
    let path = if path.is_empty() { "/" } else { path };
    if !path.starts_with('/')
        || has_invalid_http_token_byte(path)
        || host_header.is_empty()
        || has_invalid_http_token_byte(host_header)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid WebSocket handshake host or path",
        ));
    }

    let key = websocket_key(nonce);
    let expected_accept = websocket_accept(&key);

    let request = format!(
        "GET {path} HTTP/1.1\r\n\
         Host: {host_header}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {key}\r\n\
         Sec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Protocol: mqtt\r\n\
         \r\n"
    );
    stream.write_all(request.as_bytes())?;
    stream.flush()?;

    let head = read_http_response_head(stream)?;
    let head_str = std::str::from_utf8(&head).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "WebSocket handshake response is not valid UTF-8",
        )
    })?;
    let mut lines = head_str.lines();
    let status_line = lines.next().unwrap_or_default().trim_end_matches('\r');
    let is_101 = status_line
        .strip_prefix("HTTP/1.1 101")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '));
    if !is_101 {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("WebSocket upgrade failed: {status_line}"),
        ));
    }
    let mut accept_ok = false;
    let mut header_count = 0usize;
    for raw_line in lines {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            break;
        }
        header_count += 1;
        if header_count > MAX_HANDSHAKE_HEADERS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "WebSocket handshake returned too many headers",
            ));
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("sec-websocket-accept")
            && v.trim() == expected_accept
        {
            accept_ok = true;
        }
    }
    if !accept_ok {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "WebSocket server returned missing or invalid Sec-WebSocket-Accept",
        ));
    }
    Ok(())
}

/// Write one masked binary WebSocket frame (client -> broker).
pub(crate) fn write_client_binary_frame(
    writer: &mut impl Write,
    payload: &[u8],
    mask_seed: u32,
) -> io::Result<()> {
    let mask = mask_seed.to_ne_bytes();
    let mut header = [0u8; 14];
    header[0] = 0x82; // FIN=1, opcode=2 (binary)
    let len = payload.len();
    let hdr_len = if len < 126 {
        header[1] = 0x80 | (len as u8);
        header[2..6].copy_from_slice(&mask);
        6
    } else if len <= 0xFFFF {
        header[1] = 0x80 | 126;
        header[2..4].copy_from_slice(&(len as u16).to_be_bytes());
        header[4..8].copy_from_slice(&mask);
        8
    } else {
        header[1] = 0x80 | 127;
        header[2..10].copy_from_slice(&(len as u64).to_be_bytes());
        header[10..14].copy_from_slice(&mask);
        14
    };

    const STACK_FRAME_CAP: usize = 256;
    if hdr_len + len <= STACK_FRAME_CAP {
        let mut frame = [0u8; STACK_FRAME_CAP];
        frame[..hdr_len].copy_from_slice(&header[..hdr_len]);
        for (i, &byte) in payload.iter().enumerate() {
            frame[hdr_len + i] = byte ^ mask[i & 3];
        }
        writer.write_all(&frame[..hdr_len + len])?;
    } else {
        let mut frame = Vec::with_capacity(hdr_len + len);
        frame.extend_from_slice(&header[..hdr_len]);
        frame.extend(
            payload
                .iter()
                .enumerate()
                .map(|(i, &byte)| byte ^ mask[i & 3]),
        );
        writer.write_all(&frame)?;
    }
    writer.flush()
}

/// Write one unmasked binary WebSocket frame (broker -> client).
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn write_server_binary_frame(writer: &mut impl Write, payload: &[u8]) -> io::Result<()> {
    let mut header = Vec::with_capacity(10);
    header.push(0x82);
    let len = payload.len();
    if len < 126 {
        header.push(len as u8);
    } else if len <= 0xFFFF {
        header.push(126);
        header.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        header.push(127);
        header.extend_from_slice(&(len as u64).to_be_bytes());
    }
    writer.write_all(&header)?;
    writer.write_all(payload)?;
    writer.flush()
}

/// Read one WebSocket frame payload, returning `(opcode, unmasked_payload)`.
pub(crate) fn read_frame(reader: &mut impl Read) -> io::Result<(u8, Vec<u8>)> {
    let mut hdr = [0u8; 2];
    reader.read_exact(&mut hdr)?;
    let opcode = hdr[0] & 0x0F;
    let masked = (hdr[1] & 0x80) != 0;
    let mut len = u64::from(hdr[1] & 0x7F);
    if len == 126 {
        let mut ext = [0u8; 2];
        reader.read_exact(&mut ext)?;
        len = u64::from(u16::from_be_bytes(ext));
    } else if len == 127 {
        let mut ext = [0u8; 8];
        reader.read_exact(&mut ext)?;
        len = u64::from_be_bytes(ext);
    }
    let len = usize::try_from(len)
        .ok()
        .filter(|&n| n <= MAX_WS_FRAME_PAYLOAD)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "WebSocket frame too large"))?;
    let mask = if masked {
        let mut m = [0u8; 4];
        reader.read_exact(&mut m)?;
        Some(m)
    } else {
        None
    };
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    if let Some(m) = mask {
        for (i, byte) in payload.iter_mut().enumerate() {
            *byte ^= m[i & 3];
        }
    }
    Ok((opcode, payload))
}
