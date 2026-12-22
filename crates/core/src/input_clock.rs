/*
input_clock.rs - The clock of live input
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! The clock that stamps a key or a button, and that a query reads.
//!
//! The driver stamps an event with this clock and the producer measures its
//! age against it, so both sides must read the same clock. Two `Instant`s
//! taken in different modules differ by the time between their creation, and
//! that offset would make the staleness check wrong.
//!
//! A WebAssembly module has no clock of its own. Its host sets the time
//! before each event and before each query.

/// Nanoseconds since a process-wide epoch.
#[cfg(not(target_arch = "wasm32"))]
pub fn now_nanos() -> u64 {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    EPOCH
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_nanos() as u64
}

#[cfg(target_arch = "wasm32")]
static HOST_NANOS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The time that the host set last, in nanoseconds.
#[cfg(target_arch = "wasm32")]
pub fn now_nanos() -> u64 {
    HOST_NANOS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Sets the time, in nanoseconds since an epoch of the host.
#[cfg(target_arch = "wasm32")]
pub fn set_now_nanos(nanos: u64) {
    HOST_NANOS.store(nanos, std::sync::atomic::Ordering::Relaxed);
}
