/*
pod.rs - SPA POD sequence encoder and decoder for PipeWire MIDI buffers
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! Pure-Rust SPA POD `SPA_TYPE_Sequence` + `SPA_CONTROL_Midi` reader and
//! writer matching SPA 0.2 binary layout and 8-byte padding rules.

const SPA_TYPE_BYTES: u32 = 9;
const SPA_TYPE_SEQUENCE: u32 = 16;
const SPA_CONTROL_MIDI: u32 = 2;

const SEQUENCE_HEADER_BYTES: usize = 16;
const CONTROL_HEADER_BYTES: usize = 16;

const fn round_up_8(n: usize) -> usize {
    (n + 7) & !7
}

/// Write a `SPA_TYPE_Sequence` header and append `SPA_CONTROL_Midi` events.
pub(super) struct MidiSequenceWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> MidiSequenceWriter<'a> {
    /// Start an empty sequence at byte 0 of `buf`, returning `None` if `buf`
    /// cannot even hold the 16-byte `spa_pod_sequence` header.
    pub(super) fn new(buf: &'a mut [u8]) -> Option<Self> {
        if buf.len() < SEQUENCE_HEADER_BYTES {
            return None;
        }
        // `pod.size` is patched in `finish()`; `pod.type` = SPA_TYPE_Sequence;
        // `body.unit` = 0; `body.pad` = 0.
        buf[0..4].copy_from_slice(&8u32.to_ne_bytes());
        buf[4..8].copy_from_slice(&SPA_TYPE_SEQUENCE.to_ne_bytes());
        buf[8..12].copy_from_slice(&0u32.to_ne_bytes());
        buf[12..16].copy_from_slice(&0u32.to_ne_bytes());
        Some(Self {
            buf,
            pos: SEQUENCE_HEADER_BYTES,
        })
    }

    pub(super) fn is_empty(&self) -> bool {
        self.pos == SEQUENCE_HEADER_BYTES
    }

    /// Append one `SPA_CONTROL_Midi` event at sample `offset`.
    /// Returns `false` if the remaining space cannot fit the padded control.
    pub(super) fn push_midi(&mut self, offset: u32, midi: &[u8]) -> bool {
        if midi.is_empty() {
            return true;
        }
        let Ok(len_u32) = u32::try_from(midi.len()) else {
            return false;
        };
        let padded_payload = round_up_8(midi.len());
        let Some(end) = self
            .pos
            .checked_add(CONTROL_HEADER_BYTES)
            .and_then(|n| n.checked_add(padded_payload))
        else {
            return false;
        };
        if end > self.buf.len() {
            return false;
        }
        let base = self.pos;
        self.buf[base..base + 4].copy_from_slice(&offset.to_ne_bytes());
        self.buf[base + 4..base + 8].copy_from_slice(&SPA_CONTROL_MIDI.to_ne_bytes());
        self.buf[base + 8..base + 12].copy_from_slice(&len_u32.to_ne_bytes());
        self.buf[base + 12..base + 16].copy_from_slice(&SPA_TYPE_BYTES.to_ne_bytes());
        let data_start = base + CONTROL_HEADER_BYTES;
        let data_end = data_start + midi.len();
        self.buf[data_start..data_end].copy_from_slice(midi);
        self.buf[data_end..end].fill(0);
        self.pos = end;
        true
    }

    /// Patch the sequence header's body length and return total written bytes.
    pub(super) fn finish(self) -> usize {
        // `pod.size` excludes the 8-byte outer `spa_pod` header.
        let body_size = (self.pos - 8) as u32;
        self.buf[0..4].copy_from_slice(&body_size.to_ne_bytes());
        self.pos
    }
}

/// Iterate every valid `SPA_CONTROL_Midi` payload inside a `SPA_TYPE_Sequence`
/// buffer slice, calling `on_event(sample_offset, midi_bytes)` for each.
pub(super) fn for_each_midi_control(buf: &[u8], mut on_event: impl FnMut(u32, &[u8])) {
    if buf.len() < SEQUENCE_HEADER_BYTES {
        return;
    }
    let body_size = read_u32_ne(buf, 0) as usize;
    let pod_type = read_u32_ne(buf, 4);
    if pod_type != SPA_TYPE_SEQUENCE || body_size < 8 {
        return;
    }
    let Some(seq_end) = 8usize.checked_add(body_size) else {
        return;
    };
    if seq_end > buf.len() {
        return;
    }
    let mut pos = SEQUENCE_HEADER_BYTES;
    while pos + CONTROL_HEADER_BYTES <= seq_end {
        let offset = read_u32_ne(buf, pos);
        let control_type = read_u32_ne(buf, pos + 4);
        let value_size = read_u32_ne(buf, pos + 8) as usize;
        let value_type = read_u32_ne(buf, pos + 12);
        let Some(payload_end) = pos
            .checked_add(CONTROL_HEADER_BYTES)
            .and_then(|n| n.checked_add(value_size))
        else {
            break;
        };
        if payload_end > seq_end {
            break;
        }
        if control_type == SPA_CONTROL_MIDI && value_type == SPA_TYPE_BYTES && value_size > 0 {
            on_event(offset, &buf[pos + CONTROL_HEADER_BYTES..payload_end]);
        }
        let step = round_up_8(CONTROL_HEADER_BYTES.saturating_add(value_size));
        let Some(next) = pos.checked_add(step) else {
            break;
        };
        pos = next;
    }
}

fn read_u32_ne(buf: &[u8], at: usize) -> u32 {
    u32::from_ne_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_roundtrips_multiple_aligned_and_unaligned_midi_messages() {
        let mut storage = [0xAAu8; 256];
        let mut writer = MidiSequenceWriter::new(&mut storage).expect("header fits");
        assert!(writer.push_midi(0, &[0x90, 60, 114]));
        assert!(writer.push_midi(12, &[0xF8]));
        assert!(writer.push_midi(48, &[0xF0, 0x7E, 0x7F, 0x06, 0x01, 0xF7]));
        assert!(writer.push_midi(64, &[0x80, 60, 0, 0, 0, 0, 0, 0]));
        let total = writer.finish();

        // 16 (seq) + (16+8) + (16+8) + (16+8) + (16+8) = 112 bytes.
        assert_eq!(total, 112);
        assert_eq!(read_u32_ne(&storage, 0), 104);
        assert_eq!(read_u32_ne(&storage, 4), SPA_TYPE_SEQUENCE);

        let mut seen = Vec::new();
        for_each_midi_control(&storage[..total], |offset, bytes| {
            seen.push((offset, bytes.to_vec()));
        });
        assert_eq!(
            seen,
            vec![
                (0, vec![0x90, 60, 114]),
                (12, vec![0xF8]),
                (48, vec![0xF0, 0x7E, 0x7F, 0x06, 0x01, 0xF7]),
                (64, vec![0x80, 60, 0, 0, 0, 0, 0, 0]),
            ]
        );
    }

    #[test]
    fn sequence_writer_rejects_overflow_without_corrupting_prior_events() {
        let mut storage = [0u8; 40];
        let mut writer = MidiSequenceWriter::new(&mut storage).expect("header fits");
        assert!(writer.push_midi(0, &[0x90, 60, 100]));
        assert!(!writer.push_midi(1, &[0x80, 60, 0]));
        let total = writer.finish();
        assert_eq!(total, 40);

        let mut count = 0;
        for_each_midi_control(&storage[..total], |_, bytes| {
            assert_eq!(bytes, &[0x90, 60, 100]);
            count += 1;
        });
        assert_eq!(count, 1);
    }

    #[test]
    fn sequence_reader_ignores_truncated_or_non_sequence_buffers() {
        let mut called = false;
        for_each_midi_control(&[], |_, _| called = true);
        for_each_midi_control(&[0u8; 16], |_, _| called = true);
        let mut bogus = [0u8; 32];
        bogus[0..4].copy_from_slice(&999u32.to_ne_bytes());
        bogus[4..8].copy_from_slice(&SPA_TYPE_SEQUENCE.to_ne_bytes());
        for_each_midi_control(&bogus, |_, _| called = true);
        assert!(!called);
    }
}
