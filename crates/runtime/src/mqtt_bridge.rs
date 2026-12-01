/*
mqtt_bridge.rs - Route scheduled onsets to an MQTT broker
Onset payload and topic mapping adapted from Strudel packages/mqtt/mqtt.mjs.
Copyright (C) 2022 Strudel contributors

Rust implementation and additions:
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! Turning scheduled onsets into bounded MQTT 3.1.1 publish intents.

use std::io::Write;
use std::net::IpAddr;

use rustel_mqtt::{
    MAX_PAYLOAD_BYTES, MAX_TOPIC_BYTES, MqttEndpoint, ip_is_loopback, ip_is_unsendable,
    parse_mqtt_endpoint, parse_mqtt_ip,
};

use crate::hap_json::{OnsetEventJson, ValueJson};

pub const MAX_MQTT_HOST_BYTES: usize = 512;
const MAX_MQTT_CREDENTIAL_BYTES: usize = 256;
const MAX_MQTT_CLIENT_ID_BYTES: usize = 128;
const DEFAULT_CLIENT_ID: &str = "rustel-mqtt";

/// Destinations an untrusted score may publish MQTT messages to.
///
/// Loopback is permitted by default. Any other IP needs an explicit host grant
/// (`--allow-mqtt-host <IP>`); non-localhost hostnames are refused so playback
/// never blocks on DNS.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScoreMqttAccess {
    allowed_hosts: Vec<IpAddr>,
}

impl ScoreMqttAccess {
    pub fn loopback_only() -> Self {
        Self::default()
    }

    pub fn permit_host(&mut self, host: &str) -> Result<(), String> {
        let ip = canonical_mqtt_ip(parse_mqtt_ip(host)?);
        if ip_is_unsendable(ip) {
            return Err(format!("MQTT host {host} is not a unicast destination"));
        }
        if !self.allowed_hosts.contains(&ip) {
            self.allowed_hosts.push(ip);
        }
        Ok(())
    }

    pub fn approve(&self, host_url: &str) -> Result<MqttEndpoint, String> {
        let mut endpoint = parse_mqtt_endpoint(host_url)?;
        let ip = canonical_mqtt_ip(endpoint.addr.ip());
        if ip_is_unsendable(ip) {
            return Err(format!(
                "MQTT destination {} is not a unicast address",
                endpoint.addr
            ));
        }
        if ip_is_loopback(ip) || self.allowed_hosts.contains(&ip) {
            endpoint.addr.set_ip(ip);
            return Ok(endpoint);
        }
        Err(format!(
            "MQTT destination {} is not permitted; pass --allow-mqtt-host {ip} to grant it",
            endpoint.addr
        ))
    }
}

fn canonical_mqtt_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        IpAddr::V4(v4) => IpAddr::V4(v4),
    }
}

/// One onset's validated MQTT destination, topic, and payload.
#[derive(Clone, Debug)]
pub struct MqttOnset {
    pub onset_id: u64,
    pub generation: u64,
    pub endpoint: MqttEndpoint,
    pub client_id: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub topic: String,
    pub payload: Vec<u8>,
    pub latency_secs: f64,
    pub target_time: f64,
}

impl MqttOnset {
    pub fn owned_bytes(&self) -> usize {
        self.client_id
            .len()
            .saturating_add(self.username.as_ref().map_or(0, String::len))
            .saturating_add(self.password.as_ref().map_or(0, String::len))
            .saturating_add(self.topic.len())
            .saturating_add(self.payload.len())
    }
}

fn object(value: &ValueJson) -> Option<&serde_json::Map<String, serde_json::Value>> {
    match value {
        ValueJson::Raw(serde_json::Value::Object(map)) => Some(map),
        _ => None,
    }
}

/// Routing is checked before cloning or serializing any score-controlled MQTT fields.
pub fn mqtt_route(onset: &OnsetEventJson) -> Option<&str> {
    if onset.is_part_update || onset.is_group_update() {
        return None;
    }
    let map = object(&onset.value)?;
    let host = map.get("__mqttHost")?.as_str()?;
    (!host.is_empty() && host.len() <= MAX_MQTT_HOST_BYTES).then_some(host)
}

fn is_mqtt_internal_key(key: &str) -> bool {
    matches!(
        key,
        "__mqttHost"
            | "__mqttTopic"
            | "__mqttUser"
            | "__mqttPass"
            | "__mqttClient"
            | "__mqttLatency"
            | "__mqttAddMeta"
            | "__mqttRaw"
    )
}

fn resolve_topic(map: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    if let Some(explicit) = map.get("__mqttTopic").and_then(serde_json::Value::as_str)
        && !explicit.is_empty()
    {
        return (explicit.len() <= MAX_TOPIC_BYTES).then(|| explicit.to_owned());
    }
    let raw = map.get("topic")?;
    let joined = match raw {
        serde_json::Value::String(text) if !text.is_empty() => text.clone(),
        serde_json::Value::Array(items) if !items.is_empty() => {
            let mut out = String::new();
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push('/');
                }
                match item {
                    serde_json::Value::String(s) => out.push_str(s),
                    serde_json::Value::Number(n) => out.push_str(&n.to_string()),
                    serde_json::Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
                    _ => return None,
                }
                if out.len() > MAX_TOPIC_BYTES {
                    return None;
                }
            }
            out
        }
        serde_json::Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let topic = if joined.starts_with('/') {
        joined
    } else {
        format!("/{joined}")
    };
    (!topic.is_empty() && topic.len() <= MAX_TOPIC_BYTES).then_some(topic)
}

struct BoundedPayloadWriter {
    bytes: Vec<u8>,
    remaining: usize,
}

impl Write for BoundedPayloadWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.remaining {
            return Err(std::io::Error::other("MQTT payload exceeds size limit"));
        }
        self.bytes.extend_from_slice(bytes);
        self.remaining -= bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Convert one onset with an approved MQTT endpoint into a publish intent.
pub fn mqtt_onset(onset: &OnsetEventJson, endpoint: MqttEndpoint, cps: f64) -> Option<MqttOnset> {
    if !onset.target_time.is_finite() {
        return None;
    }
    let map = object(&onset.value)?;
    let topic = resolve_topic(map)?;
    let client_id = map
        .get("__mqttClient")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= MAX_MQTT_CLIENT_ID_BYTES)
        .unwrap_or(DEFAULT_CLIENT_ID)
        .to_owned();
    let username = match map.get("__mqttUser").and_then(serde_json::Value::as_str) {
        Some(s) if s.len() <= MAX_MQTT_CREDENTIAL_BYTES => Some(s.to_owned()),
        Some(_) => return None,
        None => None,
    };
    let password = match map.get("__mqttPass").and_then(serde_json::Value::as_str) {
        Some(s) if s.len() <= MAX_MQTT_CREDENTIAL_BYTES => Some(s.to_owned()),
        Some(_) => return None,
        None => None,
    };
    let latency_secs = map
        .get("__mqttLatency")
        .and_then(serde_json::Value::as_f64)
        .filter(|v| v.is_finite())
        .map_or(0.0, |v| v.clamp(-2.0, 2.0));
    let add_meta = map
        .get("__mqttAddMeta")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);

    let payload = if let Some(raw) = map.get("__mqttRaw") {
        let text = match raw {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Null => String::new(),
            other => other.to_string(),
        };
        if text.len() > MAX_PAYLOAD_BYTES {
            return None;
        }
        text.into_bytes()
    } else {
        let mut body = serde_json::Map::new();
        for (key, value) in map {
            if is_mqtt_internal_key(key) {
                continue;
            }
            body.insert(key.clone(), value.clone());
        }
        if add_meta {
            let effective_cps = onset.cps_or(cps);
            if onset.duration_secs.is_finite()
                && let Some(num) = serde_json::Number::from_f64(onset.duration_secs)
            {
                body.insert("duration".to_owned(), serde_json::Value::Number(num));
            }
            if effective_cps.is_finite()
                && let Some(num) = serde_json::Number::from_f64(effective_cps)
            {
                body.insert("cps".to_owned(), serde_json::Value::Number(num));
            }
        }
        let mut writer = BoundedPayloadWriter {
            bytes: Vec::with_capacity(128),
            remaining: MAX_PAYLOAD_BYTES,
        };
        serde_json::to_writer(&mut writer, &serde_json::Value::Object(body)).ok()?;
        writer.bytes
    };

    Some(MqttOnset {
        onset_id: onset.onset_id,
        generation: onset.generation,
        endpoint,
        client_id,
        username,
        password,
        topic,
        payload,
        latency_secs,
        target_time: onset.target_time,
    })
}
