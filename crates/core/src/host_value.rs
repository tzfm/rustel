/*
host_value.rs - One number a host writes and a score reads at query time
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! A reading the host owns, such as a pointer position, handed to a score as
//! a pattern.
//!
//! The host writes from whichever thread sees the input and queries read on
//! the thread that plays, so the number is an atomic: a write never blocks a
//! query, a query never blocks a write, and neither allocates.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use crate::{Pattern, Value};

/// One number a host writes and patterns read when they are queried.
///
/// Clones share the number. It reads 0 until the host sets it.
#[derive(Clone, Default)]
pub struct HostValue(Arc<Cell>);

#[derive(Default)]
struct Cell {
    /// The number's `f64` bits.
    bits: AtomicU64,
    /// How many stores changed `bits`.
    changes: AtomicU64,
}

impl HostValue {
    /// Store `value`; a non-finite value stores 0.
    pub fn set(&self, value: f64) {
        let value = if value.is_finite() { value } else { 0.0 };
        let bits = value.to_bits();
        if self.0.bits.swap(bits, Ordering::Relaxed) != bits {
            self.0.changes.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The number last stored.
    pub fn get(&self) -> f64 {
        f64::from_bits(self.0.bits.load(Ordering::Relaxed))
    }

    /// How many stores changed the number. A host that requeries when this
    /// moves hears a change before its lookahead runs out.
    pub fn changes(&self) -> u64 {
        self.0.changes.load(Ordering::Relaxed)
    }

    /// A continuous signal of the number, sampled at each query's begin like
    /// `saw`. Volatile, so no result cache keeps what it answered.
    pub fn signal(&self) -> Pattern {
        let cell = self.clone();
        crate::signal(move |_, _| Value::F64(cell.get())).mark_volatile()
    }
}

impl fmt::Debug for HostValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostValue")
            .field("value", &self.get())
            .field("changes", &self.changes())
            .finish()
    }
}

/// A pointer's position as fractions of the host's surface, 0 at the left
/// and top.
#[derive(Clone, Debug, Default)]
pub struct Pointer {
    pub x: HostValue,
    pub y: HostValue,
}

/// Default hold duration for terminals that report key presses without
/// distinct key-release events.
pub const LEGACY_KEY_HOLD_WINDOW: Duration = Duration::from_millis(350);

/// Live keyboard keys held in the host, read by `keyDown` and `whenKey` at
/// query time.
///
/// Clones share the same table. On hosts that report key-release events
/// (Windows console, Kitty keyboard protocol, or tests), keys stay held until
/// released. On legacy terminals without release events, [`Self::pulse`] holds
/// a key briefly and refreshes it on auto-repeat until [`Self::expire`] clears
/// it.
#[derive(Clone, Default)]
pub struct HeldKeys(Arc<HeldKeysInner>);

#[derive(Default)]
struct HeldKeysInner {
    /// Canonical lowercase key name -> `None` while explicitly held, or
    /// `Some(deadline)` for a legacy terminal pulse that auto-expires.
    keys: RwLock<BTreeMap<String, Option<Instant>>>,
    /// Monotonic counter incremented whenever the held key set changes.
    changes: AtomicU64,
    /// Whether a query asked for a key since [`HeldKeys::take_asked`].
    asked: AtomicBool,
}

/// Normalize a Strudel / MDN `KeyboardEvent.key` name into a canonical
/// lowercase lookup key.
pub fn normalize_key_name(raw: &str) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    if raw == " " {
        return Some(" ".to_string());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some(" ".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    let canonical = match lower.as_str() {
        "ctrl" | "control" => "control",
        "alt" | "option" => "alt",
        "shift" => "shift",
        "meta" | "cmd" | "command" | "super" | "win" => "meta",
        "space" | "spacebar" => " ",
        "esc" | "escape" => "escape",
        "enter" | "return" => "enter",
        "tab" => "tab",
        "backspace" | "bs" => "backspace",
        "del" | "delete" => "delete",
        "up" | "arrowup" => "arrowup",
        "down" | "arrowdown" => "arrowdown",
        "left" | "arrowleft" => "arrowleft",
        "right" | "arrowright" => "arrowright",
        "home" => "home",
        "end" => "end",
        "pageup" => "pageup",
        "pagedown" => "pagedown",
        "insert" | "ins" => "insert",
        other => other,
    };
    Some(canonical.to_string())
}

/// Extract canonical key names from a `keyDown` / `whenKey` chord value.
///
/// Accepts a single key string (`"a"`, `"Control"`), colon-joined chord
/// strings (`"Control:j"`), arrays (`["Control", "j"]`, including what
/// mini-notation produces for `"Control:j"`), or numbers (`1` -> `"1"`).
pub fn parse_key_chord(value: &Value) -> Vec<String> {
    fn push_str(raw: &str, out: &mut Vec<String>) {
        if raw == ":" {
            out.push(":".to_string());
            return;
        }
        if raw.contains(':') {
            for part in raw.split(':') {
                if let Some(key) = normalize_key_name(part) {
                    out.push(key);
                }
            }
        } else if let Some(key) = normalize_key_name(raw) {
            out.push(key);
        }
    }

    fn collect(value: &Value, out: &mut Vec<String>, depth: u8) {
        if depth > 4 || out.len() >= 16 {
            return;
        }
        match value {
            Value::Str(text) => push_str(text, out),
            Value::List(items) => {
                for item in items.iter() {
                    collect(item, out, depth + 1);
                }
            }
            Value::F64(n) if n.is_finite() => {
                if n.fract() == 0.0 && n.abs() < 1e15 {
                    out.push(format!("{}", *n as i64));
                } else {
                    out.push(n.to_string());
                }
            }
            Value::Null | Value::Undefined | Value::Bool(_) => {}
            // Double quotes make a pattern of the name.
            Value::Pattern(pattern) => {
                if let Some(name) = pattern.pattern().as_pure() {
                    collect(&name, out, depth + 1);
                }
            }
            other => push_str(&other.show(), out),
        }
    }

    let mut out = Vec::new();
    collect(value, &mut out, 0);
    out
}

impl HeldKeys {
    /// Mark `key` as held until explicitly released.
    pub fn press(&self, key: &str) {
        let Some(name) = normalize_key_name(key) else {
            return;
        };
        let mut keys = self
            .0
            .keys
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let changed = match keys.get_mut(&name) {
            Some(slot) => {
                if slot.is_some() {
                    *slot = None;
                }
                false
            }
            None => {
                keys.insert(name, None);
                true
            }
        };
        if changed {
            self.0.changes.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Mark `key` as held temporarily until `now + duration` (used when the
    /// host terminal does not deliver key-release events).
    pub fn pulse(&self, key: &str, now: Instant, duration: Duration) {
        let Some(name) = normalize_key_name(key) else {
            return;
        };
        let deadline = now + duration;
        let mut keys = self
            .0
            .keys
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let changed = match keys.get_mut(&name) {
            Some(slot) => {
                if slot.is_some() {
                    *slot = Some(deadline);
                }
                false
            }
            None => {
                keys.insert(name, Some(deadline));
                true
            }
        };
        if changed {
            self.0.changes.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Release `key`.
    pub fn release(&self, key: &str) {
        let Some(name) = normalize_key_name(key) else {
            return;
        };
        let mut keys = self
            .0
            .keys
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if keys.remove(&name).is_some() {
            self.0.changes.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Release every currently held key (for example on window focus loss).
    pub fn clear(&self) {
        let mut keys = self
            .0
            .keys
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !keys.is_empty() {
            keys.clear();
            self.0.changes.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Drop any legacy pulsed keys whose hold deadline has passed at `now`.
    pub fn expire(&self, now: Instant) -> bool {
        let mut keys = self
            .0
            .keys
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = keys.len();
        keys.retain(|_, deadline| deadline.is_none_or(|until| now < until));
        let changed = keys.len() != before;
        if changed {
            self.0.changes.fetch_add(1, Ordering::Relaxed);
        }
        changed
    }

    /// How many updates changed the held key set.
    pub fn changes(&self) -> u64 {
        self.0.changes.load(Ordering::Relaxed)
    }

    /// Whether a query asked for a key since the last call, which clears
    /// it. A host asks the playing score again on a key change only when
    /// the score reads keys.
    pub fn take_asked(&self) -> bool {
        self.0.asked.swap(false, Ordering::Relaxed)
    }

    /// Whether every canonical key in `chord` is currently held.
    pub fn is_chord_down(&self, chord: &[String]) -> bool {
        if chord.is_empty() {
            return false;
        }
        if !self.0.asked.load(Ordering::Relaxed) {
            self.0.asked.store(true, Ordering::Relaxed);
        }
        let now = Instant::now();
        let keys = self
            .0
            .keys
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if keys.is_empty() {
            return false;
        }
        chord.iter().all(|name| {
            keys.get(name)
                .is_some_and(|deadline| deadline.is_none_or(|until| now < until))
        })
    }

    /// Whether every key named by `value` is currently held.
    pub fn is_value_down(&self, value: &Value) -> bool {
        let chord = parse_key_chord(value);
        self.is_chord_down(&chord)
    }
}

impl fmt::Debug for HeldKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self
            .0
            .keys
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        f.debug_struct("HeldKeys")
            .field("count", &count)
            .field("changes", &self.changes())
            .finish()
    }
}

/// Host-owned WebSocket JSON input bridge behind `websocket(url)`.
pub trait WebSocketProvider: Send + Sync + 'static {
    /// Ask the host to connect to `url` if its access policy permits it.
    /// Returns the canonical address key on valid `ws://` URLs (even when
    /// currently denied by policy; refusal is recorded rather than thrown).
    fn request(&self, url: &str) -> Result<String, String>;
    /// Latest parsed JSON message received for canonical `url`, or `{}`.
    fn latest(&self, canonical_url: &str) -> Value;
}

/// Shared handle to the host's [`WebSocketProvider`].
#[derive(Clone)]
pub struct WebSocketBus(Arc<dyn WebSocketProvider>);

impl WebSocketBus {
    pub fn new(provider: Arc<dyn WebSocketProvider>) -> Self {
        Self(provider)
    }

    pub fn request(&self, url: &str) -> Result<String, String> {
        self.0.request(url)
    }

    pub fn latest(&self, canonical_url: &str) -> Value {
        self.0.latest(canonical_url)
    }
}

impl fmt::Debug for WebSocketBus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WebSocketBus(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustel_fraction::Fraction;

    /// The value the signal answers for the first cycle.
    fn first_value(pattern: &Pattern) -> Value {
        let haps = pattern.query_arc(Fraction::ZERO, Fraction::ONE);
        assert_eq!(haps.len(), 1, "one event per cycle");
        haps[0].value.clone()
    }

    #[test]
    fn a_signal_built_before_a_set_reads_the_value_set_since() {
        let value = HostValue::default();
        let signal = value.signal();
        value.clone().set(0.25);
        assert_eq!(first_value(&signal), Value::F64(0.25));
        assert_eq!(first_value(&value.signal()), Value::F64(0.25));
    }

    #[test]
    fn a_non_finite_value_stores_zero() {
        let value = HostValue::default();
        for number in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            value.set(0.5);
            value.set(number);
            assert_eq!(value.get(), 0.0, "{number}");
        }
    }

    #[test]
    fn changes_count_only_stores_that_change_the_value() {
        let value = HostValue::default();
        value.set(0.0);
        assert_eq!(value.changes(), 0);
        value.set(0.5);
        value.set(0.5);
        assert_eq!(value.changes(), 1);
        value.set(0.75);
        value.set(f64::NAN);
        value.set(0.0);
        assert_eq!(value.changes(), 3);
    }
}
