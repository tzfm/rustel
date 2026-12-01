//! Sample-clock transitions for live gain and continuous score controls.
//!
//! The UI commits the exact number immediately. Only the sounding gain,
//! low-pass cutoff, low-pass resonance and direct FM route index move
//! through a short ramp. Note timing and pattern values never do.
//!
//! ```text
//! slider move --> LiveControlUpdate --> control ring --> audio callback
//!                                                          |
//!                 new voice: starts at the target <--------+
//!                 sounding voice: Ramp (5 ms exact, 35 ms smoothed)
//! ```

/// Glide of a smoothed slider move, in seconds.
pub const SLIDER_SMOOTHING_SECS: f32 = 0.035;

/// Transition of an exact update, in seconds. A sounding voice never steps:
/// a step in gain, cutoff or resonance is a click, and the steps of one drag
/// are heard as distortion.
pub const SLIDER_DECLICK_SECS: f32 = 0.005;

/// A plain-data message on the device's single-producer control ring.
#[derive(Clone, Copy, Debug)]
pub struct LiveControlUpdate {
    pub binding: u64,
    pub value: f32,
    pub smooth: bool,
}

/// Binding of a ramp that only a [`GroupUpdate`](crate::backend::GroupUpdate)
/// moves. No slider has this token.
pub(crate) const GROUP_BINDING: u64 = u64::MAX;

/// Time constant of each of the two stages of a [`Glide`], in seconds. Half
/// of a change is done after 3.4 ms, and 99 % after 14 ms.
const GLIDE_STAGE_SECS: f32 = 0.002;

/// A move with no corner, which keeps its speed when it gets a new target.
/// A straight ramp clicks where it starts, most of all on a cutoff.
///
/// ```text
/// target --> stage 1 --> stage 2 --> value
/// ```
#[derive(Clone, Copy, Debug)]
struct Glide {
    stages: [f32; 2],
    coefficient: f32,
    /// Moves in octaves, as a cutoff is heard, and not in Hz.
    octaves: bool,
}

impl Glide {
    /// The lowest cutoff the octave scale holds, in Hz.
    const MIN_HZ: f32 = 1.0;

    fn scaled(value: f32, octaves: bool) -> f32 {
        if octaves {
            value.max(Self::MIN_HZ).log2()
        } else {
            value
        }
    }

    /// The next value, or `None` on arrival at `target`.
    fn next(&mut self, target: f32) -> Option<f32> {
        let target = Self::scaled(target, self.octaves);
        self.stages[0] += self.coefficient * (target - self.stages[0]);
        self.stages[1] += self.coefficient * (self.stages[0] - self.stages[1]);
        // An `f32` stage stalls closer to its target than this.
        let near = (2.0 * f32::EPSILON / self.coefficient).max(1e-5) * target.abs().max(1.0);
        if self.stages.iter().all(|at| (target - at).abs() <= near) {
            None
        } else if self.octaves {
            Some(self.stages[1].exp2())
        } else {
            Some(self.stages[1])
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Ramp {
    pub binding: u64,
    /// Moves the value in place of the straight ramp.
    glide: Option<Glide>,
    value: f32,
    target: f32,
    step: f32,
    remaining: u32,
}

impl Ramp {
    pub fn new(binding: u64, value: f32) -> Self {
        Self {
            binding,
            value,
            target: value,
            ..Self::default()
        }
    }

    /// Continue a matching live fade when a note retriggers.
    pub fn continue_from(&mut self, previous: Self) {
        if self.binding != 0
            && self.binding == previous.binding
            && self.target == previous.target
            && previous.remaining != 0
        {
            *self = previous;
        }
    }

    /// Starts at the value of `previous` and moves to the target of this
    /// ramp in [`SLIDER_DECLICK_SECS`]: a change at a note start is then no
    /// step. With the target of `previous`, this ramp goes on as `previous`.
    pub fn declick_from(&mut self, previous: Self, sample_rate: u32) {
        if previous.target == self.target {
            (self.value, self.step, self.remaining) =
                (previous.value, previous.step, previous.remaining);
            return;
        }
        self.value = previous.value;
        self.remaining = (SLIDER_DECLICK_SECS * sample_rate as f32).round().max(1.0) as u32;
        let count = self.remaining as f32;
        self.step = self.target / count - self.value / count;
    }

    /// True while the value moves to the target.
    pub fn is_moving(&self) -> bool {
        self.remaining != 0 || self.glide.is_some()
    }

    pub fn retarget(&mut self, update: LiveControlUpdate, sample_rate: u32) {
        if self.binding == 0 || self.binding != update.binding {
            return;
        }
        let secs = if update.smooth {
            SLIDER_SMOOTHING_SECS
        } else {
            SLIDER_DECLICK_SECS
        };
        self.set_target(update.value, (secs * sample_rate as f32).round() as u32);
    }

    /// Glides to `value`, in octaves for a cutoff.
    pub fn glide_to(&mut self, value: f32, octaves: bool, sample_rate: u32) {
        // At 0 Hz a low-pass stops a constant signal in one frame, so a
        // cutoff stops at the lowest one it can glide to.
        let value = if octaves {
            value.max(Glide::MIN_HZ)
        } else {
            value
        };
        if !value.is_finite() || value == self.target {
            return;
        }
        self.target = value;
        self.remaining = 0;
        let at = Glide::scaled(self.value, octaves);
        self.glide.get_or_insert(Glide {
            stages: [at; 2],
            coefficient: 1.0 - (-1.0 / (GLIDE_STAGE_SECS * sample_rate as f32)).exp(),
            octaves,
        });
    }

    pub fn is_gliding(&self) -> bool {
        self.glide.is_some()
    }

    pub fn target(&self) -> f32 {
        self.target
    }

    pub fn set_target(&mut self, value: f32, frames: u32) {
        self.glide = None;
        self.target = value;
        self.remaining = frames.max(1);
        let count = self.remaining as f32;
        self.step = self.target / count - self.value / count;
    }

    #[inline]
    pub fn next(&mut self) -> f32 {
        if let Some(glide) = &mut self.glide {
            if let Some(value) = glide.next(self.target) {
                self.value = value;
            } else {
                self.value = self.target;
                self.glide = None;
            }
        } else if self.remaining != 0 {
            self.remaining -= 1;
            if self.remaining == 0 {
                self.value = self.target;
            } else {
                self.value = if self.step >= 0.0 {
                    (self.value + self.step).min(self.target)
                } else {
                    (self.value + self.step).max(self.target)
                };
            }
        }
        self.value
    }
}
