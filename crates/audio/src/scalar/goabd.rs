//! A sine kick with a reciprocal pitch sweep and an independent amplitude envelope.

use super::lfo_quantum_alive;
use crate::GoaBd;
use std::f32::consts::TAU;

const FLOOR: f32 = 0.0001;
const PEAK: f32 = 0.5;

#[derive(Clone, Debug)]
struct GainPoint {
    frame: f64,
    level: f32,
    ramp: bool,
}

#[derive(Clone, Debug)]
pub(super) struct Kick {
    gain: [GainPoint; 5],
    fade_start: f64,
    stop: f64,
    phase: f32,
    base_hz: f32,
    sweep_hz: f64,
    pitch_end: f32,
    half_time: f64,
    position: f64,
    step: f64,
}

impl Kick {
    pub(super) fn new(c: GoaBd, base_hz: f32, onset: u64, lead: f32, sr: f64) -> Self {
        let begin = (onset as f64 - f64::from(lead)) / sr;
        // Round absolute automation times before making them relative to the hit.
        let frame = |time: f64| (time * sr).round() - onset as f64;
        let set = |time, level| GainPoint {
            frame: frame(time),
            level,
            ramp: false,
        };
        let ramp = |time, level| GainPoint {
            ramp: true,
            ..set(time, level)
        };
        let mut gain = [
            set(begin, FLOOR),
            ramp(begin + c.attack_secs, PEAK),
            set(begin + c.attack_secs + c.hold_secs, PEAK),
            ramp(
                begin + c.release_end_secs - c.release_secs,
                c.sustain.max(FLOOR),
            ),
            ramp(begin + c.release_end_secs, FLOOR),
        ];
        // With no sustain, a long release can put the decay before the hold
        // or even the attack. Preserve insertion order for coincident points.
        gain.sort_by(|a, b| a.frame.total_cmp(&b.frame));
        // The two curve endpoints give the fraction of the sweep time at
        // which the frequency has covered half the distance to the base.
        let curve = f64::from(c.pcurve);
        let half_time = 0.006699687 * (1.0 - curve) + 0.00001884606 * curve;
        // Round each absolute gate once. Adding two rounded times can let
        // the pitch sweep run one extra block.
        let pitch_end = (begin + c.pdecay_secs) as f32;
        let span = f64::from(pitch_end) - f64::from(begin as f32);
        Self {
            gain,
            fade_start: frame(begin + c.stop_secs - 0.01),
            stop: frame(begin + c.stop_secs),
            phase: 0.0,
            base_hz,
            sweep_hz: f64::from(c.start_hz) - f64::from(base_hz),
            pitch_end,
            half_time,
            position: 0.0,
            step: if span > 0.0 { (1.0 / sr) / span } else { 0.0 },
        }
    }

    fn gain(&self, frame: f64) -> f32 {
        for [from, to] in self.gain.array_windows() {
            if frame < to.frame {
                if !to.ramp {
                    return from.level;
                }
                let progress = (frame - from.frame) / (to.frame - from.frame);
                let level = f64::from(from.level);
                return (level * (f64::from(to.level) / level).powf(progress)) as f32;
            }
        }
        0.0
    }

    pub(super) fn sample(&mut self, frame: u64, quantum: i64, sr: f64) -> f32 {
        let frame = frame as f64;
        if frame >= self.stop {
            return 0.0;
        }
        // The oscillator and the two gain stages each round their own output.
        let mut sample = libm::sinf(self.phase) * self.gain(frame);
        if frame > self.fade_start {
            sample *= ((self.stop - frame) / (self.stop - self.fade_start)) as f32;
        }
        // The pitch clock starts on the first open quantum. When the sweep
        // ends the frequency is zero and the oscillator holds its phase.
        if lfo_quantum_alive(quantum, sr, self.pitch_end) {
            let hz = (f64::from(self.base_hz)
                + self.sweep_hz / (1.0 + self.position / self.half_time))
                as f32;
            self.position += self.step;
            let increment = (std::f64::consts::TAU * f64::from(hz) / sr) as f32;
            let next = self.phase + increment;
            if next.is_finite() {
                self.phase = next;
            }
        }
        // A high sweep may advance more than one turn in a frame. The sine
        // oscillator takes one turn off per frame, even after the pitch gate.
        if self.phase > TAU {
            self.phase -= TAU;
        } else if self.phase < -TAU {
            self.phase += TAU;
        }
        sample
    }
}
