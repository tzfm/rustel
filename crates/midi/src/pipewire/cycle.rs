/*
cycle.rs - Timing of one PipeWire graph cycle
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! Conversion between `CLOCK_MONOTONIC` nanoseconds and the frames of a graph
//! cycle.
//!
//! A cycle cannot carry a message that is due while it runs, so output runs
//! one cycle late. Input runs one cycle early for the same reason: a source
//! puts what it heard during one cycle into the next. The delay is constant
//! while the graph keeps its cycle length, so messages keep their spacing.

use std::time::{Duration, Instant};

/// The same moment on `Instant` and on `CLOCK_MONOTONIC`, which PipeWire
/// stamps its cycles with.
#[derive(Clone, Copy, Debug)]
pub(super) struct ClockPair {
    pub instant: Instant,
    pub nanos: u64,
}

impl ClockPair {
    pub(super) fn now() -> Self {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `time` is valid for the write. The clock always exists.
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) };
        Self {
            instant: Instant::now(),
            nanos: time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64,
        }
    }

    pub(super) fn nanos_at(&self, at: Instant) -> u64 {
        let ahead = at.saturating_duration_since(self.instant).as_nanos() as u64;
        let behind = self.instant.saturating_duration_since(at).as_nanos() as u64;
        self.nanos.saturating_add(ahead).saturating_sub(behind)
    }

    /// The `Instant` of a moment that is already past. A later one is now.
    pub(super) fn past_instant(&self, nanos: u64) -> Instant {
        let behind = Duration::from_nanos(self.nanos.saturating_sub(nanos));
        self.instant.checked_sub(behind).unwrap_or(self.instant)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Cycle {
    start_nanos: u64,
    nanos: u64,
    frames: u32,
}

impl Cycle {
    /// `rate_num / rate_denom` is the length of one frame in seconds. `None`
    /// when the graph has no usable clock.
    pub(super) fn new(
        start_nanos: u64,
        frames: u64,
        rate_num: u32,
        rate_denom: u32,
    ) -> Option<Self> {
        let frames = u32::try_from(frames).ok()?;
        let nanos = (u128::from(frames) * u128::from(rate_num) * 1_000_000_000)
            .checked_div(u128::from(rate_denom))?;
        let nanos = u64::try_from(nanos).ok()?;
        (start_nanos > 0 && nanos > 0).then_some(Self {
            start_nanos,
            nanos,
            frames,
        })
    }

    /// The frame for a message due at `due_nanos`, or `None` when it belongs
    /// to the next cycle. A late message takes the first frame. When the
    /// clock is more than a cycle behind, the message takes the last frame,
    /// so a stopped clock cannot hold it.
    pub(super) fn output_frame(&self, due_nanos: u64) -> Option<u32> {
        let after = due_nanos
            .saturating_add(self.nanos)
            .saturating_sub(self.start_nanos);
        if after >= self.nanos.saturating_mul(2) {
            return Some(self.frames - 1);
        }
        if after >= self.nanos {
            return None;
        }
        let frame = u128::from(after) * u128::from(self.frames) / u128::from(self.nanos);
        Some(frame as u32)
    }

    /// When a message at `frame` arrived.
    pub(super) fn input_nanos(&self, frame: u32) -> u64 {
        let frame = frame.min(self.frames - 1);
        let after = u128::from(frame) * u128::from(self.nanos) / u128::from(self.frames);
        self.start_nanos
            .saturating_add(after as u64)
            .saturating_sub(self.nanos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MILLI: u64 = 1_000_000;

    #[test]
    fn midi_clock_ticks_keep_their_spacing_across_cycles() {
        // A tick every 20.8 ms against cycles of 21.3 ms.
        let frames = 1024;
        let cycle_nanos = frames * 1_000_000_000 / 48_000;
        let first = 1_000 * MILLI;
        let tick = 20_833_333;
        let mut placed = Vec::new();
        let mut next = 0;
        for index in 0..50 {
            let start = first + index * cycle_nanos;
            let cycle = Cycle::new(start, frames, 1, 48_000).expect("clock");
            while let Some(frame) = cycle.output_frame(first + next * tick) {
                placed.push((index * frames + u64::from(frame)) as i64);
                next += 1;
            }
        }
        assert!(placed.len() > 45, "{placed:?}");
        for pair in placed.windows(2) {
            assert!((pair[1] - pair[0] - 1000).abs() <= 1, "{pair:?}");
        }
    }

    #[test]
    fn output_places_late_future_and_stalled_messages() {
        let cycle = Cycle::new(1_000 * MILLI, 480, 1, 48_000).expect("clock");
        for (due_millis, expected) in [
            (100, Some(0)),
            (990, Some(0)),
            (995, Some(240)),
            (1_000, None),
            (1_009, None),
            (1_010, Some(479)),
        ] {
            assert_eq!(
                cycle.output_frame(due_millis * MILLI),
                expected,
                "due at {due_millis} ms"
            );
        }
    }

    #[test]
    fn input_frames_become_arrival_times() {
        let cycle = Cycle::new(1_000 * MILLI, 480, 1, 48_000).expect("clock");
        assert_eq!(cycle.input_nanos(0), 990 * MILLI);
        assert_eq!(cycle.input_nanos(240), 995 * MILLI);
        assert_eq!(cycle.input_nanos(u32::MAX), cycle.input_nanos(479));
    }

    #[test]
    fn instants_convert_both_ways() {
        let clock = ClockPair::now();
        let step = Duration::from_millis(5);
        assert_eq!(
            clock.nanos_at(clock.instant + step),
            clock.nanos + 5 * MILLI
        );
        let earlier = clock.past_instant(clock.nanos - 5 * MILLI);
        assert_eq!(clock.instant - earlier, step);
        assert_eq!(clock.nanos_at(earlier), clock.nanos - 5 * MILLI);
        assert_eq!(clock.past_instant(u64::MAX), clock.instant);
    }

    #[test]
    fn a_graph_without_a_clock_has_no_cycle() {
        for (start, frames, num, denom) in [
            (0, 480, 1, 48_000),
            (1, 0, 1, 48_000),
            (1, 480, 0, 48_000),
            (1, 480, 1, 0),
        ] {
            assert!(Cycle::new(start, frames, num, denom).is_none());
        }
    }
}
