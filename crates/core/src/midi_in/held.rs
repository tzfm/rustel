//! Held notes for continuous instruments. The onset ring remains independent.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const VOICES: usize = 16;

/// Each fork size has its own first-free allocation order. When full, a new
/// press replaces voice zero. A mono instrument and a chord can share a port.
/// Allocate on the host only for ports that need held notes.
pub(super) struct HeldNotes {
    channels: Box<[Channel]>,
}

struct Channel {
    // Pack the groups of 1, 2, ..., 16 voices into one table.
    slots: [AtomicU64; VOICES * (VOICES + 1) / 2],
}

impl Default for HeldNotes {
    fn default() -> Self {
        Self {
            channels: (0..=16)
                .map(|_| Channel {
                    slots: std::array::from_fn(|_| AtomicU64::new(0)),
                })
                .collect(),
        }
    }
}

impl Channel {
    fn group(&self, width: usize) -> &[AtomicU64] {
        let start = width * (width - 1) / 2;
        &self.slots[start..start + width]
    }
}

impl HeldNotes {
    fn groups(&self, channel: u8) -> impl Iterator<Item = &[AtomicU64]> {
        [0, usize::from(channel)]
            .into_iter()
            .filter_map(|index| self.channels.get(index))
            .flat_map(|row| (1..=VOICES).map(|width| row.group(width)))
    }

    pub(super) fn press(&self, channel: u8, note: u8, velocity: u8, sequence: u64) {
        // One atomic snapshot per voice. Zero means the key is up.
        let value =
            sequence << 24 | u64::from(channel) << 16 | u64::from(note) << 8 | u64::from(velocity);
        for group in self.groups(channel) {
            let free = group.iter().find(|slot| slot.load(Relaxed) == 0);
            free.unwrap_or(&group[0]).store(value, Relaxed);
        }
    }

    pub(super) fn release(&self, channel: u8, note: Option<u8>) {
        for group in self.groups(channel) {
            for slot in group {
                let word = slot.load(Relaxed);
                if (word >> 16) as u8 == channel && note.is_none_or(|n| n == (word >> 8) as u8) {
                    slot.store(0, Relaxed);
                    if note.is_some() {
                        break;
                    }
                }
            }
        }
    }

    pub(super) fn clear(&self) {
        for row in &self.channels {
            for slot in &row.slots {
                slot.store(0, Relaxed);
            }
        }
    }

    pub(super) fn read(&self, channel: u8, voice: usize, voices: usize) -> Option<(u8, u8, u64)> {
        if !(1..=VOICES).contains(&voices) {
            return None;
        }
        let row = self.channels.get(usize::from(channel))?;
        let word = row.group(voices).get(voice)?.load(Relaxed);
        (word != 0).then_some(((word >> 8) as u8, word as u8, word >> 24))
    }
}
