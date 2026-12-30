//! Interleave orbit taps before the stereo master. Keep one block in memory.

use super::BLOCK;
use crate::{MAX_ORBITS, OnsetEvent, scalar::Stems};

/// Use a stereo pair for each numbered orbit unless the score names outputs.
/// Orbit zero shares the first pair with the default orbit.
fn orbit_outputs(orbit: u8, channels: Option<[u8; 2]>) -> [u8; 2] {
    channels.unwrap_or_else(|| {
        let right = orbit.max(1).saturating_mul(2);
        [right - 1, right]
    })
}

/// Destinations beyond the first stereo pair alternate left and right.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ExtraChannels {
    masks: [u32; 2],
    highest: u8,
}

impl ExtraChannels {
    /// Retain the requested width before wrapping to the 32 outputs of a WAV.
    pub fn add(&mut self, index: usize, output: u8) {
        if output != 0 {
            self.highest = self.highest.max(output);
            self.masks[index % 2] |= 1 << ((output - 1) % 32);
        }
    }
}

/// The highest destination for a multichannel WAV. Keep at least a stereo pair.
pub fn output_count<K>(controls: &crate::OscillatorControls<K>) -> u8 {
    route_width(controls.orbit, controls.channels, controls.extra_channels)
}

/// Size the file from the score before resolving samples.
pub fn route_width(orbit: u8, channels: Option<[u8; 2]>, extra: ExtraChannels) -> u8 {
    let [left, right] = orbit_outputs(orbit, channels);
    left.max(right).max(extra.highest).clamp(2, 32)
}

/// A block of orbit audio with the destinations of the first note in each orbit.
/// Create one for each export. Route each note before the mixer receives it.
pub struct Interleaved {
    width: usize,
    routes: [Option<[u32; 2]>; MAX_ORBITS],
    samples: Vec<f32>,
}

impl Interleaved {
    /// Reserve one block with the output count limited to 2 through 32.
    pub fn new(width: u16) -> Self {
        let width = usize::from(width.clamp(2, 32));
        Self {
            width,
            routes: [None; MAX_ORBITS],
            samples: vec![0.0; BLOCK * width],
        }
    }

    /// Take the output selection so that the stereo taps retain both channels.
    pub fn route(&mut self, event: &mut OnsetEvent) {
        // Save the first voice's destinations before the stereo mixer wraps
        // them. The mixer then gives us both sides of the unmodified tap.
        let controls = &mut event.controls;
        let orbit = controls.orbit;
        if let Some(route) = self.routes.get_mut(usize::from(orbit)) {
            let pair = orbit_outputs(orbit, controls.channels.take());
            route.get_or_insert_with(|| {
                let mut masks = controls.extra_channels.masks;
                for (mask, output) in masks.iter_mut().zip(pair) {
                    if output > 0 {
                        *mask |= 1 << (usize::from(output - 1) % self.width);
                    }
                }
                masks
            });
        }
    }

    /// Return the interleaved outputs from the last block, up to 128 frames.
    pub fn mix(&mut self, taps: &Stems, frames: usize) -> &mut [f32] {
        let frames = frames.min(BLOCK);
        let block = &mut self.samples[..frames * self.width];
        block.fill(0.0);
        for (orbit, route) in self.routes.iter().enumerate() {
            let Some(route) = route else { continue };
            let stereo = taps.orbit(orbit, frames).as_chunks::<2>().0;
            for (source, &outputs) in route.iter().enumerate() {
                let mut mask = outputs;
                while mask != 0 {
                    let destination = mask.trailing_zeros() as usize % self.width;
                    mask &= mask - 1;
                    for (frame, pair) in block.chunks_exact_mut(self.width).zip(stereo) {
                        frame[destination] += pair[source];
                    }
                }
            }
        }
        block
    }
}
