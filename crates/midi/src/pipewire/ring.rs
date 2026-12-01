/*
ring.rs - MIDI output queue between a sender thread and PipeWire's RT thread
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! Wait-free queue with one producer, the `MidiSender` worker, and one
//! consumer, PipeWire's `process()` callback.
//!
//! ```text
//! frame: | length u16 | due u64, CLOCK_MONOTONIC nanoseconds | payload |
//! ```
//!
//! `head` and `tail` count bytes and wrap with `usize`. The capacity is a
//! power of two, so a mask maps a count to its byte. Storing `tail` with
//! `Release` publishes a frame, and storing `head` with `Release` frees one.

use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};

use super::cycle::Cycle;
use super::pod::MidiSequenceWriter;
use crate::{MAX_QUEUE_LATENESS, ends_sound, is_emergency_silence};

/// Smaller under Miri, which is slow to fill the full size.
const RING_CAP: usize = if cfg!(miri) { 1_024 } else { 16_384 };
const RING_MASK: usize = RING_CAP - 1;
const FRAME_HEADER_BYTES: usize = 10;
pub(super) const MAX_FRAME_BYTES: usize = 4_096;

/// Room for all-notes-off and all-sound-off on 16 channels. Other messages
/// leave it free, so a full silence always fits after the last of them.
const SILENCE_BYTES: usize = 32 * (FRAME_HEADER_BYTES + 3);

/// A direct link reads a message in the cycle that wrote it, and an
/// asynchronous link reads it one cycle later. Both are done when the second
/// cycle after the write starts.
const DELIVERY_CYCLES: usize = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PushError {
    TooLarge,
    Full,
}

#[derive(Clone, Copy)]
struct Frame {
    at: usize,
    len: usize,
    due_nanos: u64,
}

pub(super) struct OutputQueue {
    head: AtomicUsize,
    tail: AtomicUsize,
    buf: Box<[AtomicU8]>,
    /// `tail` at the last cancel. The frames before it are cancelled.
    cancelled_to: AtomicUsize,
    /// Cycles the consumer has started.
    cycles: AtomicUsize,
    /// The last cycle that took a message out, or 0 before the first.
    written_in: AtomicUsize,
    dropped_late: AtomicU64,
}

impl OutputQueue {
    pub(super) fn new() -> Self {
        Self {
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            buf: (0..RING_CAP).map(|_| AtomicU8::new(0)).collect(),
            cancelled_to: AtomicUsize::new(0),
            cycles: AtomicUsize::new(0),
            written_in: AtomicUsize::new(0),
            dropped_late: AtomicU64::new(0),
        }
    }

    /// Producer: queue one message.
    pub(super) fn push(&self, due_nanos: u64, bytes: &[u8]) -> Result<(), PushError> {
        if bytes.is_empty() {
            return Ok(());
        }
        if bytes.len() > MAX_FRAME_BYTES {
            return Err(PushError::TooLarge);
        }
        let needed = FRAME_HEADER_BYTES + bytes.len();
        let reserved = if is_emergency_silence(bytes) {
            0
        } else {
            SILENCE_BYTES
        };
        let tail = self.tail.load(Ordering::Relaxed);
        let used = tail.wrapping_sub(self.head.load(Ordering::Acquire));
        if RING_CAP - used < needed + reserved {
            return Err(PushError::Full);
        }
        let header = (bytes.len() as u16)
            .to_le_bytes()
            .into_iter()
            .chain(due_nanos.to_le_bytes());
        for (at, byte) in header.chain(bytes.iter().copied()).enumerate() {
            self.buf[tail.wrapping_add(at) & RING_MASK].store(byte, Ordering::Relaxed);
        }
        self.tail
            .store(tail.wrapping_add(needed), Ordering::Release);
        Ok(())
    }

    /// Producer: drop what is queued, except the messages that end a sound.
    pub(super) fn cancel_queued(&self) {
        self.cancelled_to
            .store(self.tail.load(Ordering::Relaxed), Ordering::Release);
    }

    /// Producer: whether the receiver has had time to read every message.
    pub(super) fn is_delivered(&self) -> bool {
        if self.head.load(Ordering::Acquire) != self.tail.load(Ordering::Relaxed) {
            return false;
        }
        // `head` published this cycle, so an empty queue never shows an
        // older one.
        let written_in = self.written_in.load(Ordering::Relaxed);
        written_in == 0
            || self.cycles.load(Ordering::Acquire).wrapping_sub(written_in) >= DELIVERY_CYCLES
    }

    /// Late messages dropped since the last call.
    pub(super) fn take_dropped_late(&self) -> u64 {
        self.dropped_late.swap(0, Ordering::Relaxed)
    }

    /// Consumer: move the messages of one cycle into `writer`. `scratch`
    /// holds at least [`MAX_FRAME_BYTES`].
    pub(super) fn drain_into(
        &self,
        cycle: Option<&Cycle>,
        now_nanos: u64,
        writer: &mut MidiSequenceWriter<'_>,
        scratch: &mut [u8],
    ) {
        let this_cycle = self.cycles.load(Ordering::Relaxed).wrapping_add(1);
        self.cycles.store(this_cycle, Ordering::Release);
        let mut last_offset = 0;
        while let Some(frame) = self.peek() {
            let payload = &mut scratch[..frame.len];
            for (at, byte) in payload.iter_mut().enumerate() {
                *byte = self.byte(frame.at.wrapping_add(FRAME_HEADER_BYTES + at));
            }
            let late = u128::from(now_nanos.saturating_sub(frame.due_nanos))
                > MAX_QUEUE_LATENESS.as_nanos();
            if (late || self.is_cancelled(&frame)) && !ends_sound(payload) {
                if late {
                    self.dropped_late.fetch_add(1, Ordering::Relaxed);
                }
                self.release(&frame);
                continue;
            }
            let Some(offset) = cycle.map_or(Some(0), |cycle| cycle.output_frame(frame.due_nanos))
            else {
                break;
            };
            let offset = offset.max(last_offset);
            if writer.push_midi(offset, payload) {
                last_offset = offset;
                self.written_in.store(this_cycle, Ordering::Relaxed);
            } else if !writer.is_empty() {
                break;
            }
            // A message too large for an empty buffer can never go out, so
            // it is released as well.
            self.release(&frame);
        }
    }

    fn byte(&self, at: usize) -> u8 {
        self.buf[at & RING_MASK].load(Ordering::Relaxed)
    }

    fn peek(&self) -> Option<Frame> {
        let at = self.head.load(Ordering::Relaxed);
        if at == self.tail.load(Ordering::Acquire) {
            return None;
        }
        let len = u16::from_le_bytes([self.byte(at), self.byte(at.wrapping_add(1))]);
        let due = std::array::from_fn(|index| self.byte(at.wrapping_add(2 + index)));
        Some(Frame {
            at,
            len: usize::from(len),
            due_nanos: u64::from_le_bytes(due),
        })
    }

    fn release(&self, frame: &Frame) {
        self.head.store(
            frame.at.wrapping_add(FRAME_HEADER_BYTES + frame.len),
            Ordering::Release,
        );
    }

    fn is_cancelled(&self, frame: &Frame) -> bool {
        // A cancel point ahead of a queued frame is at most one ring away.
        // One behind the frame wraps to a much larger distance.
        let ahead = self
            .cancelled_to
            .load(Ordering::Acquire)
            .wrapping_sub(frame.at);
        (1..=RING_CAP).contains(&ahead)
    }
}

#[cfg(test)]
mod tests {
    use super::super::pod::for_each_midi_control;
    use super::*;

    const NOTE_ON: [u8; 3] = [0x90, 60, 100];
    const NOTE_OFF: [u8; 3] = [0x80, 60, 0];

    fn drain(
        queue: &OutputQueue,
        cycle: Option<&Cycle>,
        now_nanos: u64,
        bytes: usize,
    ) -> Vec<(u32, Vec<u8>)> {
        let mut storage = vec![0; bytes];
        let mut scratch = [0; MAX_FRAME_BYTES];
        let mut writer = MidiSequenceWriter::new(&mut storage).expect("header fits");
        queue.drain_into(cycle, now_nanos, &mut writer, &mut scratch);
        let len = writer.finish();
        let mut seen = Vec::new();
        for_each_midi_control(&storage[..len], |offset, bytes| {
            seen.push((offset, bytes.to_vec()));
        });
        seen
    }

    fn payloads(queue: &OutputQueue, now_nanos: u64) -> Vec<Vec<u8>> {
        drain(queue, None, now_nanos, 4_096)
            .into_iter()
            .map(|(_, bytes)| bytes)
            .collect()
    }

    fn silence() -> impl Iterator<Item = [u8; 3]> {
        (0..16).flat_map(|channel| [[0xb0 | channel, 123, 0], [0xb0 | channel, 120, 0]])
    }

    #[test]
    fn messages_stay_whole_where_the_ring_and_its_counters_wrap() {
        // `usize::MAX` ends both, in the middle of the second frame.
        let start = usize::MAX - 20;
        let queue = OutputQueue {
            head: start.into(),
            tail: start.into(),
            cancelled_to: start.into(),
            ..OutputQueue::new()
        };
        let sent: Vec<_> = (1..=4).map(|note| vec![0x90, note, 100]).collect();
        for message in &sent {
            queue.push(0, message).expect("space available");
        }
        assert_eq!(payloads(&queue, 0), sent);
        assert!(payloads(&queue, 0).is_empty());
    }

    #[test]
    fn a_full_queue_still_takes_a_whole_silence_that_cancels_its_notes() {
        let queue = OutputQueue::new();
        queue.push(0, &NOTE_OFF).expect("space available");
        while queue.push(0, &NOTE_ON).is_ok() {}
        assert_eq!(queue.push(0, &NOTE_OFF), Err(PushError::Full));

        queue.cancel_queued();
        for message in silence() {
            assert_eq!(queue.push(0, &message), Ok(()));
        }

        let mut expected = vec![NOTE_OFF.to_vec()];
        expected.extend(silence().map(|message| message.to_vec()));
        assert_eq!(payloads(&queue, 0), expected);

        queue.push(0, &NOTE_ON).expect("space available");
        assert_eq!(payloads(&queue, 0), [NOTE_ON.to_vec()]);
    }

    #[test]
    fn a_stalled_queue_drops_late_notes_and_keeps_their_endings() {
        let queue = OutputQueue::new();
        let late = MAX_QUEUE_LATENESS.as_nanos() as u64 + 1;
        queue.push(0, &NOTE_ON).expect("space available");
        queue.push(0, &NOTE_OFF).expect("space available");
        queue.push(late, &NOTE_ON).expect("space available");
        assert_eq!(
            payloads(&queue, late),
            [NOTE_OFF.to_vec(), NOTE_ON.to_vec()]
        );
        assert_eq!(queue.take_dropped_late(), 1);
        assert_eq!(queue.take_dropped_late(), 0);
    }

    #[test]
    fn messages_wait_for_their_own_cycle() {
        let queue = OutputQueue::new();
        let milli = 1_000_000;
        queue.push(995 * milli, &NOTE_ON).expect("space available");
        queue
            .push(1_005 * milli, &NOTE_OFF)
            .expect("space available");
        let first = Cycle::new(1_000 * milli, 480, 1, 48_000).expect("clock");
        let second = Cycle::new(1_010 * milli, 480, 1, 48_000).expect("clock");
        assert_eq!(
            drain(&queue, Some(&first), 1_005 * milli, 256),
            [(240, NOTE_ON.to_vec())]
        );
        assert_eq!(
            drain(&queue, Some(&second), 1_010 * milli, 256),
            [(240, NOTE_OFF.to_vec())]
        );
    }

    #[test]
    fn delivery_waits_for_the_cycles_that_read_the_last_message() {
        let queue = OutputQueue::new();
        assert!(queue.is_delivered());
        queue.push(0, &NOTE_OFF).expect("space available");
        assert!(!queue.is_delivered());
        assert_eq!(payloads(&queue, 0).len(), 1);
        assert!(!queue.is_delivered(), "the receiver has not run yet");
        payloads(&queue, 0);
        assert!(!queue.is_delivered(), "an asynchronous link reads now");
        payloads(&queue, 0);
        assert!(queue.is_delivered());
    }

    #[test]
    fn a_message_larger_than_the_buffer_does_not_block_the_queue() {
        let queue = OutputQueue::new();
        queue.push(0, &[0xf0; 100]).expect("space available");
        queue.push(0, &NOTE_ON).expect("space available");
        assert_eq!(drain(&queue, None, 0, 64), [(0, NOTE_ON.to_vec())]);
        assert_eq!(
            queue.push(0, &[0; MAX_FRAME_BYTES + 1]),
            Err(PushError::TooLarge)
        );
    }

    #[test]
    fn a_producer_and_a_consumer_on_two_threads_keep_every_message_whole() {
        let count: u32 = if cfg!(miri) { 60 } else { 20_000 };
        let queue = OutputQueue::new();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for value in 0..count {
                    let [a, b, c, d] = value.to_le_bytes();
                    while queue.push(0, &[0x90, a, b, c, d]).is_err() {
                        std::thread::yield_now();
                    }
                }
            });
            let mut expected = 0;
            while expected < count {
                for message in payloads(&queue, 0) {
                    let [a, b, c, d] = expected.to_le_bytes();
                    assert_eq!(message, [0x90, a, b, c, d]);
                    expected += 1;
                }
                std::thread::yield_now();
            }
        });
        assert!(payloads(&queue, 0).is_empty());
    }
}
