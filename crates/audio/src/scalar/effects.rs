use super::*;

impl Default for OrbitDelayBlock {
    fn default() -> Self {
        Self {
            input: [[0.0; crate::reverb::REVERB_BLOCK]; 2],
            time_mod: [0.0; crate::reverb::REVERB_BLOCK],
            feedback_mod: [0.0; crate::reverb::REVERB_BLOCK],
            modulated: false,
        }
    }
}

impl OrbitDelayBlock {
    #[inline]
    pub(super) fn clear(&mut self, frames: usize) {
        self.input[0][..frames].fill(0.0);
        self.input[1][..frames].fill(0.0);
        if self.modulated {
            self.time_mod.fill(0.0);
            self.feedback_mod.fill(0.0);
            self.modulated = false;
        }
    }
}

/// Split a delay-line buffer into non-overlapping `(write_slice, fb_slice)`
/// of length `chunk` when `[write..write+chunk)` and `[fb..fb+chunk)` are
/// strictly disjoint.
#[inline]
fn split_disjoint_delay(
    line: &mut [f32],
    write: usize,
    fb_idx: usize,
    chunk: usize,
) -> (&mut [f32], &[f32]) {
    if write < fb_idx {
        let (first, second) = line.split_at_mut(fb_idx);
        (&mut first[write..write + chunk], &second[..chunk])
    } else {
        let (first, second) = line.split_at_mut(write);
        (&mut second[..chunk], &first[fb_idx..fb_idx + chunk])
    }
}

/// Split a delay-line buffer into non-overlapping `(write_slice, fb_pair_slice)`
/// where `fb_pair_slice` covers `fb_older..fb_older + chunk + 1` for adjacent
/// fractional interpolation.
#[inline]
fn split_disjoint_delay_pair(
    line: &mut [f32],
    write: usize,
    fb_older: usize,
    chunk: usize,
) -> (&mut [f32], &[f32]) {
    if write < fb_older {
        let (first, second) = line.split_at_mut(fb_older);
        (&mut first[write..write + chunk], &second[..chunk + 1])
    } else {
        let (first, second) = line.split_at_mut(write);
        (&mut second[..chunk], &first[fb_older..fb_older + chunk + 1])
    }
}

/// Flush subnormals to zero on targets without hardware FTZ+DAZ.
#[inline(always)]
fn flush_denormal_f64(value: f64) -> f64 {
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    {
        value
    }
    #[cfg(not(all(target_arch = "x86_64", not(miri))))]
    {
        if (value.to_bits() & 0x7ff0_0000_0000_0000) == 0 {
            0.0
        } else {
            value
        }
    }
}

/// Flush subnormals to zero on targets without hardware FTZ+DAZ.
#[inline(always)]
fn flush_denormal_f32(value: f32) -> f32 {
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    {
        value
    }
    #[cfg(not(all(target_arch = "x86_64", not(miri))))]
    {
        if (value.to_bits() & 0x7f80_0000) == 0 {
            0.0
        } else {
            value
        }
    }
}

/// What a feedback line is allowed to remember.
///
/// A delay line is the one place in the graph where a single bad sample is
/// permanent: the write is `input + feedback * delayed`, so once a `NaN`
/// lands in the buffer it reads back as `NaN`, and `NaN * feedback` is `NaN`
/// however far below one the feedback is clamped. The line never decays, the
/// orbit never sounds again, and taking the offending score back out changes
/// nothing - the state that is broken is not in the score.
///
/// So nothing but a real number is stored. Whatever produced it is a bug
/// worth fixing at the source; this is what keeps that bug an audible glitch
/// rather than the end of the set.
#[inline]
fn storable(sample: f32) -> f32 {
    if sample.is_finite() { sample } else { 0.0 }
}

impl OrbitDelay {
    pub(super) const SILENCE_FLOOR: f32 = 0.000_001;

    /// Whether the line can still give a sample other than zero with no
    /// more sends: it is routed and holds energy.
    pub(super) fn rings(&self) -> bool {
        self.active && self.energized != 0
    }

    /// DelayNode linearly interpolates an a-rate delay between adjacent
    /// samples. A node in a feedback cycle cannot read inside the current
    /// quantum, so the effective delay is at least 128 frames.
    #[inline]
    pub(super) fn read(line: &[f32], write: usize, delay_frames: f32) -> f32 {
        let len = line.len();
        if len == 0 {
            return 0.0;
        }
        // A sample rate under 16 kHz gives a line shorter than the
        // 128-frame quantum; the floor yields to the line's own end so the
        // clamp stays a range.
        let ceiling = (len - 1) as f32;
        let floor = 128.0_f32.min(ceiling);
        let delay_frames = delay_frames.clamp(floor, ceiling);
        let whole = delay_frames.floor() as usize;
        let fraction = delay_frames - whole as f32;
        let newer = (write + len - whole) % len;
        let older = (newer + len - 1) % len;
        line[older] * fraction + line[newer] * (1.0 - fraction)
    }

    #[inline]
    pub(super) fn store(&mut self, left: f32, right: f32) {
        let left = storable(left);
        let right = storable(right);
        for (old, new) in [
            (self.left[self.write], left),
            (self.right[self.write], right),
        ] {
            self.energized = self
                .energized
                .saturating_sub(usize::from(old.abs() > Self::SILENCE_FLOOR))
                .saturating_add(usize::from(new.abs() > Self::SILENCE_FLOOR));
        }
        self.left[self.write] = left;
        self.right[self.write] = right;
        self.write = (self.write + 1) % self.left.len();
    }

    /// A silent line of one second at `sample_rate`, made off the callback
    /// for the room of a chain. Each sample is written here, so the callback
    /// finds the pages of the line in memory: a zeroed allocation leaves a
    /// page to its first write. The opaque zero keeps the compiler from
    /// making the writes a zeroed allocation again.
    pub(super) fn line(sample_rate: u32) -> Self {
        let zero = std::hint::black_box(0.0);
        let frames = sample_rate as usize;
        Self {
            left: std::iter::repeat_n(zero, frames).collect(),
            right: std::iter::repeat_n(zero, frames).collect(),
            ..Self::default()
        }
    }

    /// The size of the samples of a line at `sample_rate`, in bytes.
    pub(crate) fn line_bytes(sample_rate: u32) -> usize {
        2 * sample_rate as usize * std::mem::size_of::<f32>()
    }

    /// Adds the output of the line to `left` and `right`, a frame for each
    /// frame of its block, and stores the sends of the block with the
    /// feedback.
    pub(super) fn run_block(&mut self, left: &mut [f32], right: &mut [f32], sample_rate: u32) {
        const FEEDBACK_QUANTUM: usize = 128;
        let frames = left.len().min(right.len());
        let len = self.left.len();
        if frames == 0 || len == 0 {
            return;
        }
        let (const_time_mod, const_fb_mod) = if !self.block.modulated {
            (Some(0.0f32), Some(0.0f32))
        } else {
            let tm0 = self.block.time_mod[0];
            let fm0 = self.block.feedback_mod[0];
            let same_tm = self.block.time_mod[..frames]
                .iter()
                .all(|&m| m.to_bits() == tm0.to_bits());
            let same_fm = self.block.feedback_mod[..frames]
                .iter()
                .all(|&m| m.to_bits() == fm0.to_bits());
            (same_tm.then_some(tm0), same_fm.then_some(fm0))
        };
        if let (Some(tm0), Some(fm0)) = (const_time_mod, const_fb_mod) {
            let ceiling = (len - 1) as f32;
            let floor = 128.0_f32.min(ceiling);
            let delay_frames = self.time_frames as f32 + tm0 * sample_rate as f32;
            let d_out = delay_frames.clamp(floor, ceiling);
            let d_fb = (delay_frames + FEEDBACK_QUANTUM as f32).clamp(floor, ceiling);
            if d_out.is_finite() && d_fb.is_finite() {
                let feedback = (self.feedback + fm0).clamp(-1.0, 1.0);
                if d_out.fract() == 0.0 && d_fb.fract() == 0.0 {
                    let out_whole = d_out as usize;
                    let fb_whole = d_fb as usize;
                    let mut write = self.write;
                    let mut out_idx = (write + len - out_whole) % len;
                    let mut fb_idx = (write + len - fb_whole) % len;
                    let mut energized = self.energized;
                    let line_l = &mut self.left;
                    let line_r = &mut self.right;
                    let in_l = &self.block.input[0];
                    let in_r = &self.block.input[1];
                    if frames <= crate::reverb::REVERB_BLOCK
                        && len >= 2 * frames
                        && out_whole >= frames
                        && out_whole <= len - frames
                        && fb_whole >= frames
                        && fb_whole <= len - frames
                    {
                        let mut done = 0usize;
                        while done < frames {
                            let rem = frames - done;
                            let chunk = rem.min(len - write).min(len - out_idx).min(len - fb_idx);
                            for ((dst, &src), (dst_r, &src_r)) in left[done..done + chunk]
                                .iter_mut()
                                .zip(&line_l[out_idx..out_idx + chunk])
                                .zip(
                                    right[done..done + chunk]
                                        .iter_mut()
                                        .zip(&line_r[out_idx..out_idx + chunk]),
                                )
                            {
                                *dst += src;
                                *dst_r += src_r;
                            }
                            let (wr_l, fb_l) = split_disjoint_delay(line_l, write, fb_idx, chunk);
                            let (wr_r, fb_r) = split_disjoint_delay(line_r, write, fb_idx, chunk);
                            let in_l_slice = &in_l[done..done + chunk];
                            let in_r_slice = &in_r[done..done + chunk];
                            let mut old_e = 0usize;
                            let mut new_e = 0usize;
                            for k in 0..chunk {
                                let ol = wr_l[k];
                                let or = wr_r[k];
                                let nl = storable(in_l_slice[k] + feedback * fb_l[k]);
                                let nr = storable(in_r_slice[k] + feedback * fb_r[k]);
                                wr_l[k] = nl;
                                wr_r[k] = nr;
                                old_e += usize::from(ol.abs() > Self::SILENCE_FLOOR)
                                    + usize::from(or.abs() > Self::SILENCE_FLOOR);
                                new_e += usize::from(nl.abs() > Self::SILENCE_FLOOR)
                                    + usize::from(nr.abs() > Self::SILENCE_FLOOR);
                            }
                            energized = energized.saturating_sub(old_e).saturating_add(new_e);
                            done += chunk;
                            write += chunk;
                            if write == len {
                                write = 0;
                            }
                            out_idx += chunk;
                            if out_idx == len {
                                out_idx = 0;
                            }
                            fb_idx += chunk;
                            if fb_idx == len {
                                fb_idx = 0;
                            }
                        }
                        self.write = write;
                        self.energized = energized;
                        return;
                    }
                    for i in 0..frames {
                        left[i] += line_l[out_idx];
                        right[i] += line_r[out_idx];
                        let new_l = storable(in_l[i] + feedback * line_l[fb_idx]);
                        let new_r = storable(in_r[i] + feedback * line_r[fb_idx]);
                        let old_l = line_l[write];
                        let old_r = line_r[write];
                        energized = energized
                            .saturating_sub(usize::from(old_l.abs() > Self::SILENCE_FLOOR))
                            .saturating_add(usize::from(new_l.abs() > Self::SILENCE_FLOOR))
                            .saturating_sub(usize::from(old_r.abs() > Self::SILENCE_FLOOR))
                            .saturating_add(usize::from(new_r.abs() > Self::SILENCE_FLOOR));
                        line_l[write] = new_l;
                        line_r[write] = new_r;
                        write += 1;
                        if write == len {
                            write = 0;
                        }
                        out_idx += 1;
                        if out_idx == len {
                            out_idx = 0;
                        }
                        fb_idx += 1;
                        if fb_idx == len {
                            fb_idx = 0;
                        }
                    }
                    self.write = write;
                    self.energized = energized;
                    return;
                }
                let out_whole = d_out.floor() as usize;
                let out_frac = d_out - out_whole as f32;
                let out_inv_frac = 1.0 - out_frac;
                let fb_whole = d_fb.floor() as usize;
                let fb_frac = d_fb - fb_whole as f32;
                let fb_inv_frac = 1.0 - fb_frac;
                let mut write = self.write;
                let mut out_newer = (write + len - out_whole) % len;
                let mut out_older = (out_newer + len - 1) % len;
                let mut fb_newer = (write + len - fb_whole) % len;
                let mut fb_older = (fb_newer + len - 1) % len;
                let mut energized = self.energized;
                let line_l = &mut self.left;
                let line_r = &mut self.right;
                let in_l = &self.block.input[0];
                let in_r = &self.block.input[1];
                let disjoint = frames <= crate::reverb::REVERB_BLOCK
                    && len > 2 * frames
                    && out_whole >= frames
                    && out_whole < len - frames
                    && fb_whole >= frames
                    && fb_whole < len - frames;
                let mut done = 0usize;
                while done < frames {
                    let rem = frames - done;
                    let chunk = rem
                        .min(len - write)
                        .min(len - out_newer)
                        .min(len - out_older)
                        .min(len - fb_newer)
                        .min(len - fb_older);
                    if disjoint && fb_older + 1 == fb_newer {
                        let dst_l = &mut left[done..done + chunk];
                        let dst_r = &mut right[done..done + chunk];
                        let out_l_old = &line_l[out_older..out_older + chunk];
                        let out_l_new = &line_l[out_newer..out_newer + chunk];
                        let out_r_old = &line_r[out_older..out_older + chunk];
                        let out_r_new = &line_r[out_newer..out_newer + chunk];
                        for k in 0..chunk {
                            dst_l[k] += out_l_old[k] * out_frac + out_l_new[k] * out_inv_frac;
                            dst_r[k] += out_r_old[k] * out_frac + out_r_new[k] * out_inv_frac;
                        }
                        let (wr_l, fb_l_pair) =
                            split_disjoint_delay_pair(line_l, write, fb_older, chunk);
                        let (wr_r, fb_r_pair) =
                            split_disjoint_delay_pair(line_r, write, fb_older, chunk);
                        let in_l_slice = &in_l[done..done + chunk];
                        let in_r_slice = &in_r[done..done + chunk];
                        let mut old_e = 0usize;
                        let mut new_e = 0usize;
                        for k in 0..chunk {
                            let ol = wr_l[k];
                            let or = wr_r[k];
                            let fb_l = fb_l_pair[k] * fb_frac + fb_l_pair[k + 1] * fb_inv_frac;
                            let fb_r = fb_r_pair[k] * fb_frac + fb_r_pair[k + 1] * fb_inv_frac;
                            let nl = storable(in_l_slice[k] + feedback * fb_l);
                            let nr = storable(in_r_slice[k] + feedback * fb_r);
                            wr_l[k] = nl;
                            wr_r[k] = nr;
                            old_e += usize::from(ol.abs() > Self::SILENCE_FLOOR)
                                + usize::from(or.abs() > Self::SILENCE_FLOOR);
                            new_e += usize::from(nl.abs() > Self::SILENCE_FLOOR)
                                + usize::from(nr.abs() > Self::SILENCE_FLOOR);
                        }
                        energized = energized.saturating_sub(old_e).saturating_add(new_e);
                    } else {
                        for k in 0..chunk {
                            let i = done + k;
                            left[i] += line_l[out_older + k] * out_frac
                                + line_l[out_newer + k] * out_inv_frac;
                            right[i] += line_r[out_older + k] * out_frac
                                + line_r[out_newer + k] * out_inv_frac;
                            let fb_l =
                                line_l[fb_older + k] * fb_frac + line_l[fb_newer + k] * fb_inv_frac;
                            let fb_r =
                                line_r[fb_older + k] * fb_frac + line_r[fb_newer + k] * fb_inv_frac;
                            let new_l = storable(in_l[i] + feedback * fb_l);
                            let new_r = storable(in_r[i] + feedback * fb_r);
                            let old_l = line_l[write + k];
                            let old_r = line_r[write + k];
                            energized = energized
                                .saturating_sub(usize::from(old_l.abs() > Self::SILENCE_FLOOR))
                                .saturating_add(usize::from(new_l.abs() > Self::SILENCE_FLOOR))
                                .saturating_sub(usize::from(old_r.abs() > Self::SILENCE_FLOOR))
                                .saturating_add(usize::from(new_r.abs() > Self::SILENCE_FLOOR));
                            line_l[write + k] = new_l;
                            line_r[write + k] = new_r;
                        }
                    }
                    done += chunk;
                    write += chunk;
                    if write == len {
                        write = 0;
                    }
                    out_newer += chunk;
                    if out_newer == len {
                        out_newer = 0;
                    }
                    out_older += chunk;
                    if out_older == len {
                        out_older = 0;
                    }
                    fb_newer += chunk;
                    if fb_newer == len {
                        fb_newer = 0;
                    }
                    fb_older += chunk;
                    if fb_older == len {
                        fb_older = 0;
                    }
                }
                self.write = write;
                self.energized = energized;
                return;
            }
        }
        for (i, (left, right)) in left.iter_mut().zip(right.iter_mut()).enumerate() {
            // WebAudio cycles carry an implicit render-quantum (128
            // frames) of extra latency on the FEEDBACK edge, so the n-th
            // echo lands at n·time + (n−1)·128 frames. The line stores
            // the delay INPUT stream: out(t) = in(t−D), and the feedback
            // term re-injects out delayed by one quantum
            // (in(t−D−128)·feedback).
            let delay_frames =
                self.time_frames as f32 + self.block.time_mod[i] * sample_rate as f32;
            let out_left = Self::read(&self.left, self.write, delay_frames);
            let out_right = Self::read(&self.right, self.write, delay_frames);
            *left += out_left;
            *right += out_right;

            let feedback_left = Self::read(
                &self.left,
                self.write,
                delay_frames + FEEDBACK_QUANTUM as f32,
            );
            let feedback_right = Self::read(
                &self.right,
                self.write,
                delay_frames + FEEDBACK_QUANTUM as f32,
            );
            // Each voice adds its modulator sum. A feedback above 1
            // makes the delay line grow without limit.
            let feedback = (self.feedback + self.block.feedback_mod[i]).clamp(-1.0, 1.0);
            let input = [self.block.input[0][i], self.block.input[1][i]];
            self.store(
                input[0] + feedback * feedback_left,
                input[1] + feedback * feedback_right,
            );
        }
    }
}

/// A reverb an offline render makes at a note: with the custom impulse
/// response of `wanted` when its sound is decoded, else the generated one.
pub(super) fn inline_reverb(
    sample_rate: u32,
    wanted: crate::reverb::ReverbParams,
    bank: &SampleBank,
    dispatch: DspDispatch,
) -> crate::reverb::OrbitReverb {
    match wanted.ir {
        Some(params_ir) => match bank.get(params_ir.sample) {
            Some(decoded) => crate::reverb::OrbitReverb::generate_custom_with_dispatch(
                sample_rate,
                wanted,
                decoded,
                dispatch,
            ),
            None => crate::reverb::OrbitReverb::generate_with_dispatch(
                sample_rate,
                crate::reverb::ReverbParams { ir: None, ..wanted },
                dispatch,
            ),
        },
        None => crate::reverb::OrbitReverb::generate_with_dispatch(sample_rate, wanted, dispatch),
    }
}

/// How much an offline render keeps of the responses no reverb uses, as
/// the live producer does.
const INLINE_UNUSED_RESPONSE_BYTES: usize = 64 << 20;

/// The reverb responses an offline render has made, by the params asked for,
/// so an orbit whose room changes back to a size it had takes that response
/// again instead of making it anew: a stack of three sizes made one each
/// note. The oldest unused go past the budget.
#[derive(Default)]
pub(super) struct InlineResponses(
    Vec<(crate::reverb::ReverbParams, crate::reverb::ReverbResponse)>,
);

impl InlineResponses {
    /// A new reverb for `wanted`, from a response made before when there is
    /// one: see [`inline_reverb`].
    pub(super) fn reverb(
        &mut self,
        sample_rate: u32,
        wanted: crate::reverb::ReverbParams,
        bank: &SampleBank,
        dispatch: DspDispatch,
    ) -> crate::reverb::OrbitReverb {
        if let Some(at) = self.0.iter().position(|(params, _)| *params == wanted) {
            let known = self.0.remove(at);
            let reverb = known.1.reverb();
            self.0.push(known);
            return reverb;
        }
        let reverb = inline_reverb(sample_rate, wanted, bank, dispatch);
        self.0.push((wanted, reverb.response()));
        let mut unused: usize = self
            .0
            .iter()
            .filter(|(_, known)| !known.in_use())
            .map(|(_, known)| known.approx_bytes())
            .sum();
        self.0.retain(|(_, known)| {
            if unused <= INLINE_UNUSED_RESPONSE_BYTES || known.in_use() {
                return true;
            }
            unused -= known.approx_bytes();
            false
        });
        reverb
    }
}

impl FxDelayLine {
    pub(super) fn new(sample_rate: u32) -> Self {
        // The line is fixed at a 1-second maximum, and `delaytime` is
        // clamped to that at resolve.
        let frames = sample_rate.max(1) as usize + 1;
        Self {
            left: vec![0.0; frames],
            right: vec![0.0; frames],
            write: 0,
        }
    }

    pub(super) fn reset(&mut self) {
        self.left.fill(0.0);
        self.right.fill(0.0);
        self.write = 0;
    }
}

#[allow(clippy::vec_box)]
pub(super) fn reserve_fx_reverb_returns(
    pool: &mut Vec<Box<crate::reverb::OrbitReverb>>,
    inline_count: usize,
) {
    let target = MAX_INSTALLED_FX_REVERBS
        .checked_add(inline_count)
        .expect("FX reverb return capacity overflow");
    if pool.capacity() < target {
        pool.reserve(target - pool.len());
    }
}

impl NotchState {
    #[inline]
    pub(super) fn process(&mut self, c: &NotchCoefs, x: f32) -> f32 {
        let y = c.b0 * x + c.b1 * self.x1 + c.b2 * self.x2 - c.a1 * self.y1 - c.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        let y = flush_denormal_f32(y);
        self.y1 = y;
        y
    }
}

/// Bandpass coefficients (linear Q): alpha = sin(w0)/(2Q). Vowel formants
/// always land in the well-defined range, but keep the edges.
pub(super) fn bandpass_coefs(frequency_hz: f32, q: f32, sample_rate: f32) -> NotchCoefs {
    let f = (frequency_hz / (sample_rate * 0.5)).clamp(0.0, 1.0);
    if f > 0.0 && f < 1.0 {
        if q <= 0.0 {
            return NotchCoefs {
                b0: 1.0,
                b1: 0.0,
                b2: 0.0,
                a1: 0.0,
                a2: 0.0,
            };
        }
        let w0 = std::f32::consts::PI * f;
        let alpha = w0.sin() / (2.0 * q);
        let cos_w0 = w0.cos();
        let a0 = 1.0 + alpha;
        return NotchCoefs {
            b0: alpha / a0,
            b1: 0.0,
            b2: -alpha / a0,
            a1: -2.0 * cos_w0 / a0,
            a2: (1.0 - alpha) / a0,
        };
    }
    NotchCoefs {
        b0: 0.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
    }
}

/// One `.FX()` stage: a complete effects chain of its own.
///
/// Stereo rather than per-channel, because `pan` sits in the middle of this
/// chain and needs both channels at once.
///
/// Modulators targeting this stage's `fxi` contribute through `adds`.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_fx_stage(
    left: f32,
    right: f32,
    state: &mut FxStageState,
    t: f32,
    // The hap's end, which is where a filter's envelope is scheduled to.
    hap_duration_secs: f32,
    block_n: f32,
    sample_rate: f32,
    quantum_secs: f64,
    programs: &[Box<crate::assets::PreparedKabelProgram>],
    // The transient shaper's frame-based begin and end gate.
    transient_live: bool,
    // Tremolo and phaser share the gate with f32-rounded begin and end times.
    // See `lfo_quantum_open`.
    lfo_live: bool,
    // What modulators naming this stage's `fxi` contributed this sample.
    adds: &FxStageAdds,
    stretch_scratch: &mut crate::stretch::StretchScratch,
) -> (f32, f32) {
    let stage = &state.controls;
    let stereo = state.filters_right.is_some();
    let mut left = left;
    // A mono source's right channel is a copy. Mirrored here as well as after
    // the filters because stretch and the transient shaper run BEFORE them and
    // are stateful per channel: feeding one of them a stale right channel
    // desynchronises its envelope from the left's.
    let mut right = if stereo { right } else { left };

    if let Some(kabel) = &mut state.kabel {
        (left, right) = kabel.process(left, quantum_secs, f64::from(sample_rate), programs);
    }

    // Stretch and the transient shaper precede the gain stage
    if let (Some(vocoder), Some(factor)) = (state.stretch.as_mut(), stage.stretch) {
        left = vocoder[0].process_with_scratch(left, factor, stretch_scratch);
        if stereo {
            right = vocoder[1].process_with_scratch(right, factor, stretch_scratch);
        }
    }
    if let Some(transient) = state.transient.as_mut() {
        // Outside the gate, leave the shaper's state unchanged and feed
        // silence to the remaining stages.
        if transient_live {
            let (l, r) = transient.process(left, right);
            left = l;
            right = r;
        } else {
            left = 0.0;
            right = 0.0;
        }
    }

    let stage_gain = stage.gain * adds.gain_factor();
    left *= stage_gain;
    right *= stage_gain;

    let filter_adds = [adds.lowpass_hz, adds.highpass_hz, adds.bandpass_hz];
    let filter_q_adds = [adds.lowpass_q, adds.highpass_q, adds.band_q];
    left = state
        .filters
        .process_modulated(left, t, hap_duration_secs, filter_adds, filter_q_adds);
    if let Some(filters_right) = state.filters_right.as_mut() {
        right = filters_right.process_modulated(
            right,
            t,
            hap_duration_secs,
            filter_adds,
            filter_q_adds,
        );
    }

    let worklets = FxWorkletControls {
        vowel: stage.vowel.as_ref(),
        coarse: stage.coarse,
        crush: stage.crush,
        shape: stage.shape,
    };
    let vowel_coefs = state.vowel_coefs;
    if block_n == 0.0 {
        state.mod_hold = adds.hold;
    }
    left = voice_fx_pre_distort(
        left,
        0,
        worklets,
        &vowel_coefs,
        &mut state.vowel_filters,
        &mut state.coarse_hold,
        block_n,
        &state.mod_hold,
    );
    if stereo {
        right = voice_fx_pre_distort(
            right,
            1,
            worklets,
            &vowel_coefs,
            &mut state.vowel_filters,
            &mut state.coarse_hold,
            block_n,
            &state.mod_hold,
        );
    }

    if let Some(distort) = stage.distort {
        let curve = match state.distort_curve {
            Some(curve) if adds.distort == 0.0 => curve,
            _ => distort.curve(distort.shape_with(adds.distort)),
        };
        let scale = if adds.distort_vol == 0.0 {
            1.0
        } else {
            distort.postgain_scale(adds.distort_vol)
        };
        left = curve.apply(left) * scale;
        if stereo {
            right = curve.apply(right) * scale;
        }
    }
    // Everything above is per-channel and a mono source has no right chain, so
    // its right channel is a copy. Everything below can split the two: the
    // pan stage upmixes mono, and after it the channels differ. The copy must
    // happen here. A `(left, left)` copy at the end would discard the pan.
    if !stereo {
        right = left;
    }

    // Tremolo is an amplitude gain shared by both channels: one LFO into one
    // GainNode, not one per channel.
    if let Some(tr) = stage.tremolo {
        let base = tr.gain_floor();
        let gain = if lfo_live {
            let phase = *state
                .tremolo_phase
                .get_or_insert_with(|| lfo_phase0(tr.time_secs, tr.frequency_hz, tr.phase_offset));
            let raw = lfo_waveshape(tr.shape, phase, tr.skew) * tr.depth;
            let next = wrap_phase(phase + f64::from(tr.frequency_hz) / f64::from(sample_rate));
            state.tremolo_phase = Some(next);
            let gain = base + raw.powf(1.5).clamp(0.0, 1.0);
            // A NaN sum gives the gain its default.
            if gain.is_nan() { 1.0 } else { gain }
        } else {
            base
        };
        left *= gain;
        right *= gain;
    }

    if let (Some(compressor), Some(controls)) = (state.compressor.as_mut(), stage.compressor) {
        let (l, r) = compressor.process(left, right, &controls, sample_rate);
        left = l;
        right = r;
    }

    // StereoPanner has two laws, selected by its input's channel count. For
    // a mono input it is `L = in*cos(x), R = in*sin(x)` with
    // `x = (pan+1)*pi/4`, so a centred pan attenuates by 0.707. For a stereo
    // input it is the pass-through law that `stereo_pan` implements, which
    // is the identity at centre. The stereo law on a mono voice is too
    // loud, by sqrt(2) at centre.
    if let Some(pan_x) = stage.pan_x {
        let x = pan_x.clamp(-1.0, 1.0);
        if state.source_is_mono {
            let (lg, rg) = ScalarBackend::channel_gains(Some((x + 1.0) * 0.5));
            right = left * rg;
            left *= lg;
        } else {
            let (l, r) = stereo_pan(left, right, x);
            left = l;
            right = r;
        }
    }

    // Phaser: one notch whose centre is swept by a triangle LFO, the detune
    // clamped to +/- sweep CENTS. `getPhaser` builds its LFO with depth =
    // sweep*2 and passes no phase offset, anchored at the note's begin.
    if let Some(ph) = stage.phaser {
        let lfo_depth = (2.0 * ph.sweep_cents).max(0.0);
        let sweep = lfo_depth * 0.5;
        // Before the gate opens and after it closes the LFO is silent, so
        // the notch sits at its static centre.
        let detune = if lfo_live {
            let phase = *state
                .phaser_phase
                .get_or_insert_with(|| lfo_phase0(ph.time_secs, ph.rate_hz, 0.0));
            let raw = (lfo_waveshape(0, phase, 0.5) - 0.5) * lfo_depth;
            let next = wrap_phase(phase + f64::from(ph.rate_hz) / f64::from(sample_rate));
            state.phaser_phase = Some(next);
            js_clamp(raw, -sweep, sweep)
        } else {
            0.0
        };
        let frequency = (ph.center_hz + 282.0) * (detune / 1200.0).exp2();
        // phaserdepth names the notch's Q, not a wet/dry depth.
        let q = 2.0 - (ph.depth * 2.0).clamp(0.0, 1.9);
        let coefs = notch_coefs(frequency, q, sample_rate);
        left = state.phaser_filters[0].process(&coefs, left);
        right = state.phaser_filters[1].process(&coefs, right);
    }

    // Inline feedback delay, last in the stage. The dry
    // leg is summed with the wet one rather than replaced:
    // `out = signal·dry + delay(signal)·wet`.
    if let (Some(line), Some(delay)) = (state.delay.as_mut(), stage.delay) {
        let frames = delay.time_secs * sample_rate;
        let wet_l = OrbitDelay::read(&line.left, line.write, frames);
        let wet_r = OrbitDelay::read(&line.right, line.write, frames);
        // What goes INTO the line is the signal plus the delayed output fed
        // back, which is the DelayNode -> feedbackGain -> DelayNode cycle.
        line.left[line.write] = storable(left + wet_l * delay.feedback);
        line.right[line.write] = storable(right + wet_r * delay.feedback);
        line.write = (line.write + 1) % line.left.len();
        left = left * stage.dry + wet_l * delay.wet;
        right = right * stage.dry + wet_r * delay.wet;
    }

    // Inline convolution reverb, last in the stage.
    // Fed one frame at a time: the convolver already stages input to its own
    // 128-frame hop and drains a wet FIFO, which is what lets a live host hand
    // it buffers that are not multiples of 128. The cost is that the wet
    // stream runs one hop (<=2.9 ms) late, which for a reverb tail is not
    // audible.
    if let (Some(reverb), Some(room)) = (state.room.as_mut(), stage.room) {
        let mut wet = [0.0f32; 1];
        let mut wet_r = [0.0f32; 1];
        reverb.process_block(&[left], &[right], &mut wet, &mut wet_r);
        left = left * stage.dry + wet[0] * room.wet;
        right = right * stage.dry + wet_r[0] * room.wet;
    }

    (left, right)
}

/// `2^(crush - 1)`, the quantiser's step count. A whole-number crush is an
/// exact power of two, built without the library call.
#[inline]
fn crush_levels(crush: f64) -> f64 {
    let exponent = crush - 1.0;
    let whole = exponent as u64;
    if whole <= 1023 && whole as f64 == exponent {
        f64::from_bits((whole + 1023) << 52)
    } else {
        exponent.exp2()
    }
}

/// Post-filter, pre-distort stages in the FX chain order:
/// vowel -> coarse -> crush -> shape. A modulator add only lands when the
/// matching control is set: an LFO on `crush` with no `crush` in the pattern
/// has no stage to reach and does nothing. `block_n` is the CONTEXT
/// block-local index (abs % 128) - the coarse hold pattern is block-local,
/// so it re-anchors every quantum.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn voice_fx_pre_distort(
    mut sample: f32,
    ch: usize,
    controls: FxWorkletControls,
    vowel_coefs: &[NotchCoefs; 5],
    vowel_filters: &mut [[NotchState; 5]; 2],
    coarse_hold: &mut [f32; 2],
    block_n: f32,
    fx_mod: &FxParamHold,
) -> f32 {
    if let Some(vw) = controls.vowel {
        let mut sum = 0.0;
        for k in 0..5 {
            sum += vowel_filters[ch][k].process(&vowel_coefs[k], sample) * vw.gains[k];
        }
        sample = sum * 8.0;
    }
    if let Some(coarse) = controls.coarse {
        let coarse = (coarse + fx_mod.coarse).max(1.0);
        if block_n % coarse < 1.0 {
            coarse_hold[ch] = sample;
        }
        sample = coarse_hold[ch];
    }
    if let Some(crush) = controls.crush {
        let crush = f64::from(crush + fx_mod.crush).max(1.0);
        if crush < 54.0 {
            let x = crush_levels(crush);
            // Round half-up (floor(x + 0.5)), which differs from f64::round on
            // negative halves.
            sample = ((f64::from(sample) * x + 0.5).floor() / x) as f32;
        }
    }
    if let Some(sh) = controls.shape {
        let s0 = f64::from(sh.shape + fx_mod.shape);
        let s0 = if s0.is_finite() {
            s0.clamp(0.0, 1.0 - 4e-10)
        } else if s0 > 0.0 {
            1.0 - 4e-10
        } else {
            0.0
        };
        let k = (2.0 * s0) / (1.0 - s0);
        let post = f64::from(sh.postgain + fx_mod.shape_vol).clamp(0.001, 1.0);
        let x = f64::from(sample);
        sample = ((1.0 + k) * x / (1.0 + k * x.abs()) * post) as f32;
    }
    sample
}

impl TransientState {
    /// `timeToCoeff(t) = 1 - exp(-1/(sr·t))`.
    pub(super) fn new(controls: crate::backend::TransientControls, sample_rate: f32) -> Self {
        let coeff = |t: f32| 1.0 - (-1.0 / (sample_rate * t)).exp();
        // Only attack and sustain are passed; the rest are the
        // processor's own defaults, already clamped there.
        Self {
            attack_env: [0.0; 2],
            sustain_env: [0.0; 2],
            avg_gain: 1.0,
            attack_coeff: coeff(0.003),
            sustain_coeff: coeff(0.08),
            gain_coeff: coeff(0.2),
            attack_amt: controls.attack.clamp(-1.0, 1.0),
            sustain_amt: controls.sustain.clamp(-1.0, 1.0),
            scaling: 0.5 + 5.0 * 0.1_f32.clamp(0.0, 1.0),
            mix: 1.0,
        }
    }

    /// One channel. `avg_gain` is shaper state rather than per-channel, so
    /// it is threaded through instead of read from `self`: channel 1
    /// continues from where channel 0 left it.
    fn process_channel(&mut self, ch: usize, sample: f32, avg_gain: &mut f32) -> f32 {
        let x = sample.abs();
        let att = lerp(self.attack_env[ch], x, self.attack_coeff);
        let sus = lerp(self.sustain_env[ch], x, self.sustain_coeff);
        self.attack_env[ch] = att;
        self.sustain_env[ch] = sus;
        let peakiness = js_clamp(self.scaling * (att - sus) / (sus + 1e-6), -1.5, 1.5);
        let att_scale = peakiness.max(0.0);
        let sus_scale = (-peakiness).max(0.0);
        let attack_gain = if att_scale != 0.0 && self.attack_amt != 0.0 {
            db_to_lin(self.attack_amt * att_scale * 18.0)
        } else {
            1.0
        };
        let sustain_gain = if sus_scale != 0.0 && self.sustain_amt != 0.0 {
            db_to_lin(self.sustain_amt * sus_scale * 36.0)
        } else {
            1.0
        };
        let gain = js_clamp(attack_gain * sustain_gain, 0.0, 8.0);
        *avg_gain = lerp(*avg_gain, gain, self.gain_coeff);
        let makeup = if *avg_gain > 1e-3 {
            1.0 / *avg_gain
        } else {
            1.0
        };
        let wet = sample * gain * makeup;
        let y = lerp(sample, wet, self.mix);
        y / (1.0 + y.abs())
    }

    pub(super) fn process(&mut self, left: f32, right: f32) -> (f32, f32) {
        let mut avg_gain = self.avg_gain;
        let l = self.process_channel(0, left, &mut avg_gain);
        let r = self.process_channel(1, right, &mut avg_gain);
        self.avg_gain = avg_gain;
        (l, r)
    }

    /// A source that has not been upmixed yet reaches the shaper as ONE
    /// channel and runs exactly one follower - not the stereo pair with a
    /// duplicated signal.
    pub(super) fn process_mono(&mut self, sample: f32) -> f32 {
        let mut avg_gain = self.avg_gain;
        let out = self.process_channel(0, sample, &mut avg_gain);
        self.avg_gain = avg_gain;
        out
    }
}

#[inline]
fn lerp(a: f32, b: f32, n: f32) -> f32 {
    n * (b - a) + a
}

#[inline]
fn db_to_lin(db: f32) -> f32 {
    10.0f32.powf(db / 20.0)
}

/// Fixed resonance factor `0.5^(8 * 0.1 + 1) = 0.5^1.8` for the per-orbit DJF.
const DJF_RESONANCE: f64 = 0.287_174_588_749_258_7;

impl DjfState {
    #[inline]
    pub(super) fn process_stereo_block(
        &mut self,
        left: &mut [f32],
        right: &mut [f32],
        sample_rate: f64,
    ) {
        let value = (self.value + self.modulation).clamp(0.0, 1.0);
        let (hipass, v) = if value > 0.51 {
            (true, (value - 0.5) * 2.0)
        } else if value < 0.49 {
            (false, value * 2.0)
        } else {
            return;
        };
        let cutoff = f64::from(v * 11.0)
            .powi(4)
            .clamp(0.0, sample_rate * 0.5 - 1.0);
        let c = (2.0 * (cutoff * std::f64::consts::PI / sample_rate).sin()).clamp(0.0, 1.14);
        let mrc = 1.0 - DJF_RESONANCE * c;
        let (mut s0_l, mut s1_l) = (self.s[0][0], self.s[0][1]);
        let (mut s0_r, mut s1_r) = (self.s[1][0], self.s[1][1]);
        if hipass {
            for (l, r) in left.iter_mut().zip(right.iter_mut()) {
                let xl = f64::from(*l);
                s0_l = flush_denormal_f64(mrc * s0_l - c * s1_l + c * xl);
                s1_l = flush_denormal_f64(mrc * s1_l + c * s0_l);
                *l = (xl - s1_l) as f32;

                let xr = f64::from(*r);
                s0_r = flush_denormal_f64(mrc * s0_r - c * s1_r + c * xr);
                s1_r = flush_denormal_f64(mrc * s1_r + c * s0_r);
                *r = (xr - s1_r) as f32;
            }
        } else {
            for (l, r) in left.iter_mut().zip(right.iter_mut()) {
                let xl = f64::from(*l);
                s0_l = flush_denormal_f64(mrc * s0_l - c * s1_l + c * xl);
                s1_l = flush_denormal_f64(mrc * s1_l + c * s0_l);
                *l = s1_l as f32;

                let xr = f64::from(*r);
                s0_r = flush_denormal_f64(mrc * s0_r - c * s1_r + c * xr);
                s1_r = flush_denormal_f64(mrc * s1_r + c * s0_r);
                *r = s1_r as f32;
            }
        }
        self.s[0] = [s0_l, s1_l];
        self.s[1] = [s0_r, s1_r];
    }
}

fn compressor_db_to_lin(db: f32) -> f32 {
    10.0f32.powf(0.05 * db)
}

fn compressor_lin_to_db(x: f32) -> f32 {
    // `log10f(0)` is -inf - deliberately let through and caught with
    // `finite_or` at each use site.
    20.0 * x.log10()
}

fn finite_or(x: f32, default: f32) -> f32 {
    if x.is_finite() { x } else { default }
}

impl CompressorState {
    /// A pool entry before any voice has leased it. The contents are
    /// irrelevant: every lease overwrites with [`Self::new`].
    pub(super) fn cold() -> Self {
        Self {
            ring: [[0.0; 2]; COMPRESSOR_RING_FRAMES],
            read: 0,
            write: 0,
            delay_frames: 0,
            frame: 0,
            detector_average: 0.0,
            compressor_gain: 1.0,
            db_max_attack_diff: -1.0,
            envelope_rate: 1.0,
            scaled_desired_gain: 1.0,
            cached_params: (f32::NAN, f32::NAN, f32::NAN),
            k: 5.0,
            linear_threshold: 0.0,
            knee_threshold: 0.0,
            db_knee_threshold: 0.0,
            db_yknee_threshold: 0.0,
            slope: 1.0,
            linear_post_gain: 1.0,
            cached_sr: 0.0,
            sat_release_rate_floor: 0.0,
        }
    }

    pub(super) fn new(
        sample_rate: f32,
        c: &crate::backend::CompressorControls,
        onset_frame: u64,
    ) -> Self {
        let mut state = Self::cold();
        state.delay_frames = ((sample_rate * 0.006) as usize).min(COMPRESSOR_RING_FRAMES - 1);
        state.write = state.delay_frames;
        state.update_static_curve(c);
        state.preroll(onset_frame, c, sample_rate);
        state
    }

    /// `KneeCurve`: linear up to the threshold, then 1st-derivative matched
    /// and asymptotically approaching `linear_threshold + 1/k`.
    fn knee_curve(&self, x: f32, k: f32) -> f32 {
        if x < self.linear_threshold {
            return x;
        }
        self.linear_threshold + (1.0 - f64::from(-k * (x - self.linear_threshold)).exp() as f32) / k
    }

    /// `Saturate`: the knee curve below the knee threshold, constant ratio
    /// above it.
    fn saturate(&self, x: f32) -> f32 {
        if x < self.knee_threshold {
            return self.knee_curve(x, self.k);
        }
        let db_x = compressor_lin_to_db(x);
        let db_y = self.db_yknee_threshold + self.slope * (db_x - self.db_knee_threshold);
        compressor_db_to_lin(db_y)
    }

    /// `KAtSlope`: bisect for the knee sharpness whose slope in dB/dB at the
    /// knee's end matches `1/ratio`. Fifteen geometric-mean steps, verbatim.
    fn k_at_slope(&self, desired_slope: f32) -> f32 {
        let db_x = self.cached_params.0 + self.cached_params.1;
        let x = compressor_db_to_lin(db_x);
        let (mut x2, mut db_x2) = (1.0f32, 0.0f32);
        if x >= self.linear_threshold {
            x2 = x * 1.001;
            db_x2 = compressor_lin_to_db(x2);
        }
        let mut min_k = 0.1f32;
        let mut max_k = 10_000.0f32;
        let mut k = 5.0f32;
        let mut slope = 1.0f32;
        for _ in 0..15 {
            if x >= self.linear_threshold {
                let db_y = compressor_lin_to_db(self.knee_curve(x, k));
                let db_y2 = compressor_lin_to_db(self.knee_curve(x2, k));
                slope = (db_y2 - db_y) / (db_x2 - db_x);
            }
            if slope < desired_slope {
                max_k = k;
            } else {
                min_k = k;
            }
            k = (min_k * max_k).sqrt();
        }
        k
    }

    /// `UpdateStaticCurveParameters` + the makeup gain derived from it.
    fn update_static_curve(&mut self, c: &crate::backend::CompressorControls) {
        let params = (c.threshold_db, c.knee_db, c.ratio);
        if params == self.cached_params {
            return;
        }
        self.cached_params = params;
        self.linear_threshold = compressor_db_to_lin(c.threshold_db);
        self.slope = 1.0 / c.ratio;
        self.k = self.k_at_slope(self.slope);
        self.db_knee_threshold = c.threshold_db + c.knee_db;
        self.knee_threshold = compressor_db_to_lin(self.db_knee_threshold);
        self.db_yknee_threshold =
            compressor_lin_to_db(self.knee_curve(self.knee_threshold, self.k));
        // Makeup gain with the perceptual 0.6 power - empirical, keep it.
        self.linear_post_gain = (1.0 / self.saturate(1.0)).powf(0.6);
    }

    /// The per-division envelope update, run at every 32nd frame.
    fn division(&mut self, c: &crate::backend::CompressorControls, sample_rate: f32) {
        self.detector_average = finite_or(self.detector_average, 1.0);
        let desired_gain = self.detector_average;
        // Pre-warp so the `sin` warp in `process` lands on the desired gain.
        let scaled = desired_gain.asin() / std::f32::consts::FRAC_PI_2;
        self.scaled_desired_gain = scaled;
        let is_releasing = scaled > self.compressor_gain;
        let db_compression_diff = if scaled == 0.0 {
            if is_releasing { -1.0 } else { 1.0 }
        } else {
            compressor_lin_to_db(self.compressor_gain / scaled)
        };
        if is_releasing {
            self.db_max_attack_diff = -1.0;
            let diff = finite_or(db_compression_diff, -1.0);
            // Adaptive release - deeper compression releases faster. The
            // polynomial passes through the four release-zone fractions of
            // `release_frames` at x = 0..3, x spanning -12 -> 0 dB.
            let x = (diff.clamp(-12.0, 0.0) + 12.0) * 0.25;
            let release_frames = sample_rate * c.release_secs;
            let c0 = release_frames * COMPRESSOR_RELEASE_COEFFS[0];
            let c1 = release_frames * COMPRESSOR_RELEASE_COEFFS[1];
            let c2 = release_frames * COMPRESSOR_RELEASE_COEFFS[2];
            let c3 = release_frames * COMPRESSOR_RELEASE_COEFFS[3];
            let c4 = release_frames * COMPRESSOR_RELEASE_COEFFS[4];
            let x2 = x * x;
            let calc_release_frames = c0 + c1 * x + c2 * x2 + c3 * x2 * x + c4 * x2 * x2;
            const DB_SPACING: f32 = 5.0;
            self.envelope_rate = compressor_db_to_lin(DB_SPACING / calc_release_frames);
        } else {
            let diff = finite_or(db_compression_diff, 1.0);
            // Attack keeps using the largest difference seen this attack.
            if self.db_max_attack_diff == -1.0 || self.db_max_attack_diff < diff {
                self.db_max_attack_diff = diff;
            }
            let eff_atten_diff = self.db_max_attack_diff.max(0.5);
            let x = 0.25 / eff_atten_diff;
            let attack_frames = c.attack_secs.max(0.001) * sample_rate;
            self.envelope_rate = 1.0 - x.powf(1.0 / attack_frames);
        }
    }

    /// Replay `frames` of the silence the compressor processed between graph
    /// build and the note's onset.
    ///
    /// Frame-by-frame in f32, not closed forms. The iteration stalls an ulp
    /// or two short of its limits once the per-frame step drops below f32
    /// resolution. `asin` is steep near 1, so the difference between the
    /// stall value and an exact 1.0 is audible through the makeup gain as a
    /// small transient on every prerolled onset. The stall also ends the
    /// loop: a division that changes nothing is a true fixed point of the
    /// iteration, and the rest of the wait is a counter update.
    fn preroll(&mut self, frames: u64, c: &crate::backend::CompressorControls, sample_rate: f32) {
        if frames == 0 {
            return;
        }
        // Silence keeps the detector's inputs constant: attenuation is 1, its
        // dB floor is the 2 dB minimum, so the release rate is fixed.
        let sat_release_frames = COMPRESSOR_SAT_RELEASE_SECS * sample_rate;
        let detector_rate = compressor_db_to_lin(2.0 / sat_release_frames) - 1.0;
        let mut done = 0u64;
        while done < frames {
            let before = (
                self.detector_average.to_bits(),
                self.compressor_gain.to_bits(),
                self.db_max_attack_diff.to_bits(),
            );
            self.division(c, sample_rate);
            let span = (frames - done).min(32);
            for _ in 0..span {
                // attenuation 1 > detector while the detector is below 1.
                if self.detector_average < 1.0 {
                    self.detector_average += (1.0 - self.detector_average) * detector_rate;
                }
                self.detector_average = finite_or(self.detector_average.min(1.0), 1.0);
                if self.envelope_rate < 1.0 {
                    self.compressor_gain +=
                        (self.scaled_desired_gain - self.compressor_gain) * self.envelope_rate;
                } else {
                    self.compressor_gain = (self.compressor_gain * self.envelope_rate).min(1.0);
                }
            }
            done += span;
            self.frame += span;
            let after = (
                self.detector_average.to_bits(),
                self.compressor_gain.to_bits(),
                self.db_max_attack_diff.to_bits(),
            );
            if span == 32 && after == before {
                self.frame += frames - done;
                break;
            }
        }
    }

    #[inline]
    pub(super) fn process(
        &mut self,
        l: f32,
        r: f32,
        c: &crate::backend::CompressorControls,
        sample_rate: f32,
    ) -> (f32, f32) {
        // Params are read once per render quantum; the static curve and
        // envelope refresh at the division boundary.
        if self.frame & 31 == 0 {
            // Division locals are flushed to zero when subnormal; at
            // extreme thresholds the gain genuinely reaches that range.
            if self.detector_average.abs() < f32::MIN_POSITIVE {
                self.detector_average = 0.0;
            }
            if self.compressor_gain.abs() < f32::MIN_POSITIVE {
                self.compressor_gain = 0.0;
            }
            self.update_static_curve(c);
            self.division(c, sample_rate);
        }
        self.frame += 1;

        // The detector runs on the UNDELAYED input while the gain applies to
        // the delayed signal - the pre-delay is lookahead.
        let compressor_input = l.abs().max(r.abs());
        self.ring[self.write] = [l, r];

        let shaped_input = self.saturate(compressor_input);
        let attenuation = if compressor_input <= 1e-4 {
            1.0
        } else {
            shaped_input / compressor_input
        };
        if attenuation > self.detector_average {
            let sat_release_rate = if attenuation >= 0.794_328_3 {
                if self.cached_sr != sample_rate {
                    self.cached_sr = sample_rate;
                    let sat_release_frames = COMPRESSOR_SAT_RELEASE_SECS * sample_rate;
                    self.sat_release_rate_floor =
                        compressor_db_to_lin(2.0 / sat_release_frames) - 1.0;
                }
                self.sat_release_rate_floor
            } else {
                let db_attenuation = (-compressor_lin_to_db(attenuation)).max(2.0);
                let sat_release_frames = COMPRESSOR_SAT_RELEASE_SECS * sample_rate;
                compressor_db_to_lin(db_attenuation / sat_release_frames) - 1.0
            };
            self.detector_average += (attenuation - self.detector_average) * sat_release_rate;
        } else {
            self.detector_average = attenuation;
        }
        self.detector_average = finite_or(self.detector_average.min(1.0), 1.0);

        if self.envelope_rate < 1.0 {
            // Attack - pull the gain down toward the pre-warped target.
            self.compressor_gain +=
                (self.scaled_desired_gain - self.compressor_gain) * self.envelope_rate;
        } else {
            // Release - multiplicative climb back toward 1.
            self.compressor_gain = (self.compressor_gain * self.envelope_rate).min(1.0);
        }

        // Warp the gain to smooth the exponential transition points. In f64
        // on purpose: the reference computes exactly this one in double.
        let gain_f64 = f64::from(self.compressor_gain);
        let post_warp = if (0.0..=2.0).contains(&gain_f64) {
            crate::biquad::sin_cos_pi(0.5 * gain_f64).0 as f32
        } else {
            (std::f64::consts::FRAC_PI_2 * gain_f64).sin() as f32
        };
        let total_gain = self.linear_post_gain * post_warp;

        let delayed = self.ring[self.read];
        self.read = (self.read + 1) & (COMPRESSOR_RING_FRAMES - 1);
        self.write = (self.write + 1) & (COMPRESSOR_RING_FRAMES - 1);
        (delayed[0] * total_gain, delayed[1] * total_gain)
    }
}

/// Notch coefficients: normalized frequency clamped to [0, 1]; at the
/// edges nothing gets notched (pass-through). Q stays > 0 here (the phaser
/// clamps depth so Q ∈ [0.1, 2]).
pub(super) fn notch_coefs(frequency_hz: f32, q: f32, sample_rate: f32) -> NotchCoefs {
    let f = (frequency_hz / (sample_rate * 0.5)).clamp(0.0, 1.0);
    if f <= 0.0 || f >= 1.0 {
        // Frequency pinned to an edge: the z-transform is 1 (pass-through).
        return NotchCoefs {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
        };
    }
    if q <= 0.0 {
        // The response is defined as zero when Q ≤ 0.
        return NotchCoefs {
            b0: 0.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
        };
    }
    let (sin_w0, cos_w0) = crate::biquad::sin_cos_pi(f64::from(f));
    let sin_w0 = sin_w0 as f32;
    let cos_w0 = cos_w0 as f32;
    let alpha = sin_w0 / (2.0 * q);
    let inv_a0 = (1.0 + alpha).recip();
    let b1 = -2.0 * cos_w0 * inv_a0;
    NotchCoefs {
        b0: inv_a0,
        b1,
        b2: inv_a0,
        a1: b1,
        a2: (1.0 - alpha) * inv_a0,
    }
}

impl ScalarBackend {
    pub(super) fn ensure_fx_stage_state_pool(&mut self, capacity: usize) {
        let leased = self
            .voices
            .iter()
            .filter(|voice| voice.fx_stage_state.is_some())
            .count();
        let target = capacity.min(MAX_ACTIVE_VOICES);
        let available = self.fx_stage_state_pool.len().saturating_add(leased);
        self.fx_stage_state_pool
            .extend((available..target).map(|_| Box::new(std::array::from_fn(|_| None))));
    }

    /// Install (or replace) one orbit's reverb, returning the displaced one
    /// for the CALLER to free. Live path: the producer generates and ships
    /// through the device's channel; offline renders generate inline.
    pub fn install_reverb(
        &mut self,
        orbit: usize,
        mut reverb: Box<crate::reverb::OrbitReverb>,
    ) -> Option<Box<crate::reverb::OrbitReverb>> {
        if self.orbit_reverbs.is_empty() {
            self.orbit_reverbs = (0..MAX_ORBITS).map(|_| None).collect();
        }
        let orbit = orbit.min(MAX_ORBITS - 1);
        reverb.set_dispatch(self.dispatch);
        if self.mode == RenderMode::Live {
            reverb.spread_tail_hops(self.frame, orbit);
        }
        self.orbit_reverbs[orbit].replace(reverb)
    }

    /// The reverb an orbit currently has, for producer-side param checks.
    pub fn orbit_reverb_params(&self, orbit: usize) -> Option<crate::reverb::ReverbParams> {
        self.orbit_reverbs
            .get(orbit)?
            .as_ref()
            .map(|reverb| reverb.params())
    }

    pub fn clear_reverb(&mut self, orbit: usize) -> Option<Box<crate::reverb::OrbitReverb>> {
        self.orbit_reverbs.get_mut(orbit)?.take()
    }

    /// Marks this backend as live: the activation synthesises no reverb and
    /// builds no insert or room, and the copies a chain gives up go back to
    /// the producer. It replaces an offline mode, and an init keeps it.
    pub fn forbid_inline_reverb(&mut self) {
        debug_assert_ne!(
            self.mode,
            RenderMode::Offline,
            "an offline render is not live"
        );
        self.mode = RenderMode::Live;
    }

    /// Marks this backend as driven by an offline render, which builds at
    /// activation and waits for inserts that render ahead. It replaces a live
    /// mode, and an init keeps it.
    pub fn render_offline(&mut self) {
        debug_assert_ne!(
            self.mode,
            RenderMode::Live,
            "a live backend renders no offline blocks"
        );
        self.mode = RenderMode::Offline;
    }

    /// Sets the pre-roll of a render: the file starts `frames` into the
    /// clock of the backend, a whole number of 128-frame quanta. The onset
    /// frames of the notes count from the clock, and their times count from
    /// the file. Each clock read and each frame seed of a note takes the
    /// pre-roll off, so a pre-roll changes no sample of the file.
    pub fn set_preroll(&mut self, frames: u64) {
        self.preroll = frames;
    }

    /// Hand a stage reverb, generated off the audio thread, to the pool.
    /// Returns the box when the byte budget refuses it so the CALLER can free
    /// off the audio thread - dropping here would free IR partitions under the
    /// callback deadline.
    pub fn install_fx_reverb(
        &mut self,
        mut reverb: Box<crate::reverb::OrbitReverb>,
    ) -> Option<Box<crate::reverb::OrbitReverb>> {
        let bytes = reverb.approx_bytes();
        if bytes <= MAX_FX_REVERB_BYTES.saturating_sub(self.fx_reverb_bytes) {
            // Init reserves these slots before callback delivery. Pre-init
            // installation is also supported and prepares the same capacity.
            reserve_fx_reverb_returns(&mut self.fx_reverb_pool, self.fx_reverb_inline_count);
            reverb.set_dispatch(self.dispatch);
            self.fx_reverb_bytes += bytes;
            self.fx_reverb_pool.push(reverb);
            None
        } else {
            Some(reverb)
        }
    }

    /// Live installs may retire idle stage reverbs to make room for new
    /// parameters. Leased reverbs stay with their voices until retirement.
    /// The caller returns displaced boxes to the producer for destruction.
    pub fn install_fx_reverb_evicting(
        &mut self,
        reverb: Box<crate::reverb::OrbitReverb>,
        max_retire: usize,
        mut retire: impl FnMut(Box<crate::reverb::OrbitReverb>),
    ) -> Option<Box<crate::reverb::OrbitReverb>> {
        let bytes = reverb.approx_bytes();
        if bytes > MAX_FX_REVERB_BYTES {
            return Some(reverb);
        }
        let mut retired = 0;
        while bytes > MAX_FX_REVERB_BYTES.saturating_sub(self.fx_reverb_bytes)
            && retired < max_retire
            && !self.fx_reverb_pool.is_empty()
        {
            // Pointer movement only. Vec::remove would shift the whole pool
            // under the callback deadline; swap_remove does no allocation.
            let old = self.fx_reverb_pool.swap_remove(0);
            self.fx_reverb_bytes -= old.approx_bytes();
            retire(old);
            retired += 1;
        }
        self.install_fx_reverb(reverb)
    }

    /// Takes the stage reverbs that no voice holds, and gives their bytes
    /// back to the budget. The caller frees them, as with a refused install.
    pub fn take_idle_fx_reverbs(&mut self) -> Vec<Box<crate::reverb::OrbitReverb>> {
        // The pool keeps its places: a voice gives its reverb back under the
        // callback deadline.
        let mut idle = Vec::with_capacity(self.fx_reverb_pool.len());
        idle.append(&mut self.fx_reverb_pool);
        for reverb in &idle {
            self.fx_reverb_bytes -= reverb.approx_bytes();
        }
        idle
    }

    pub(crate) fn fx_reverb_resident_bytes(&self) -> usize {
        self.fx_reverb_bytes
    }

    /// Reverb params `.FX()` stages asked for and did not get. Drained by the
    /// producer, which generates them and installs the result.
    pub fn take_wanted_fx_reverbs(&mut self) -> Vec<crate::reverb::ReverbParams> {
        std::mem::take(&mut self.fx_reverb_wanted)
    }

    /// Onsets that played dry because their orbit reverb was not ready.
    pub fn missing_reverb_events(&self) -> u64 {
        self.missing_reverb_events
    }

    /// Notes through effects that sent their room or their delay to their
    /// orbit, because their chain had no room for it: see `ChainRoom`.
    pub fn chain_room_fallbacks(&self) -> u64 {
        self.chain_room_fallbacks
    }

    /// The most memory the rooms of the chains may hold together when this
    /// backend makes them at their notes, as an offline render does:
    /// [`MAX_CHAIN_ROOM_BYTES`] by default. A note whose chain has no room
    /// for its reverb or its delay sends that part to its orbit. A live
    /// output keeps the budget on its producer, which makes the rooms.
    pub fn set_chain_room_budget(&mut self, bytes: usize) {
        self.chain_room_budget = ChainRoomBudget(bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    mod feedback_line_tests {
        use super::{OrbitDelay, storable};

        /// A feedback line must not store a `NaN`. The write is `input +
        /// feedback * delayed`, so a stored non-finite sample never decays.
        #[test]
        fn a_feedback_line_forgets_a_bad_sample_instead_of_circulating_it_forever() {
            assert_eq!(storable(f32::NAN), 0.0);
            assert_eq!(storable(f32::INFINITY), 0.0);
            assert_eq!(storable(f32::NEG_INFINITY), 0.0);
            assert_eq!(storable(-0.75), -0.75, "an ordinary sample is untouched");

            // Run the line the way the mixer does, with one poisoned sample in
            // the middle of an otherwise silent input.
            let frames = 512;
            let mut line = vec![0.0f32; frames];
            let mut write = 0usize;
            let feedback = 0.98;
            let delay_frames = 200.0;
            for frame in 0..4_000 {
                let input = if frame == 10 { f32::NAN } else { 0.0 };
                let delayed = OrbitDelay::read(&line, write, delay_frames);
                line[write] = storable(input + feedback * delayed);
                write = (write + 1) % frames;
            }
            assert!(
                line.iter().all(|sample| sample.is_finite()),
                "the line is still carrying something that is not a number"
            );

            // And it can carry sound again afterwards, which is what "it never
            // plays again" was really about.
            for frame in 0..600 {
                let input = if frame < 64 { 0.5 } else { 0.0 };
                let delayed = OrbitDelay::read(&line, write, delay_frames);
                line[write] = storable(input + feedback * delayed);
                write = (write + 1) % frames;
            }
            assert!(
                line.iter().any(|sample| sample.abs() > 0.1),
                "the line stayed dead after the bad sample"
            );
        }
    }

    mod compressor_tests {
        use crate::backend::CompressorControls;

        #[test]
        fn an_impulse_emerges_exactly_predelay_frames_later() {
            let controls = CompressorControls {
                threshold_db: -20.0,
                ratio: 10.0,
                knee_db: 20.0,
                attack_secs: 0.002,
                release_secs: 0.02,
            };
            for (rate, expected) in [
                (48_000.0_f32, 288_usize),
                (44_100.0, 264),
                (96_000.0, 576),
                // The 0.006 s pre-delay clamps at 1023 frames.
                (176_400.0, 1023),
                (192_000.0, 1023),
            ] {
                let mut state = super::CompressorState::new(rate, &controls, 0);
                assert_eq!(
                    state.delay_frames, expected,
                    "pre-delay at {rate} Hz should be {expected} frames (0.006 s)"
                );
                assert!(
                    !state.delay_frames.is_multiple_of(128),
                    "0.006 s is not a whole number of quanta at {rate} Hz; \
                     landing on one means the rounding came back"
                );
                let mut first = None;
                for frame in 0..(expected + 64) {
                    let input = if frame == 0 { 1.0 } else { 0.0 };
                    let (left, _) = state.process(input, input, &controls, rate);
                    if first.is_none() && left.abs() > 1e-9 {
                        first = Some(frame);
                    }
                }
                assert_eq!(
                    first,
                    Some(expected),
                    "at {rate} Hz the impulse should surface at frame {expected}"
                );
            }
        }
    }

    mod compressor_preroll_tests {
        use crate::backend::CompressorControls;

        /// `new` replays the silence between graph build and the note's onset.
        /// The replay must be bit-identical to processing that silence,
        /// including the f32 stall an ulp short of the limits.
        #[test]
        fn a_prerolled_compressor_matches_one_that_lived_through_the_silence() {
            let rate = 48_000.0_f32;
            let controls = CompressorControls {
                threshold_db: -100.0, // the deep threshold is the sensitive case
                ratio: 10.0,
                knee_db: 10.0,
                attack_secs: 0.002,
                release_secs: 0.02,
            };
            for silence in [32u64, 800, 24_000, 100_000] {
                let mut lived = super::CompressorState::new(rate, &controls, 0);
                for _ in 0..silence {
                    lived.process(0.0, 0.0, &controls, rate);
                }
                let mut prerolled = super::CompressorState::new(rate, &controls, silence);
                // Feed both a burst and compare every output sample.
                for frame in 0..2_000u64 {
                    let x = if frame % 700 < 350 { 0.9 } else { 0.001 };
                    let a = lived.process(x, x, &controls, rate);
                    let b = prerolled.process(x, x, &controls, rate);
                    assert_eq!(
                        a, b,
                        "after {silence} frames of silence, outputs split at frame {frame}"
                    );
                }
            }
        }
    }

    #[test]
    fn notch_kills_center_and_passes_extremes() {
        let sr = 48_000.0;
        let c = notch_coefs(1_000.0, 1.0, sr);
        let peak = |frequency: f32| {
            let mut state = NotchState::default();
            let mut tail = 0.0f32;
            for n in 0..48_000 {
                let x = (std::f32::consts::TAU * frequency * n as f32 / sr).sin();
                let y = state.process(&c, x);
                if n > 40_000 {
                    tail = tail.max(y.abs());
                }
            }
            tail
        };
        let tail = peak(1_000.0);
        assert!(tail < 0.01, "notch leaked {tail} at center");
        let tail = peak(100.0);
        assert!(tail > 0.9, "notch attenuated far-field to {tail}");
        let edge = notch_coefs(0.0, 1.0, sr);
        assert_eq!(edge.b0, 1.0);
        assert_eq!(edge.a1, 0.0);
    }

    #[test]
    fn crush_levels_match_exp2_bit_for_bit() {
        let whole = (1..=1025).map(f64::from);
        for crush in whole.chain([1.5, 4.25, 12.75, 2000.0, f64::INFINITY]) {
            let want = (crush - 1.0).exp2();
            assert_eq!(crush_levels(crush).to_bits(), want.to_bits(), "{crush}");
        }
    }

    #[test]
    fn extreme_crush_and_negative_shape_stay_finite() {
        let vowel_coefs = [NotchCoefs::default(); 5];
        let mut vowel_filters = [[NotchState::default(); 5]; 2];
        let mut coarse_hold = [0.0_f32; 2];
        let hold = FxParamHold::default();
        for crush in [1025.0_f32, f32::INFINITY] {
            let controls = FxWorkletControls {
                vowel: None,
                coarse: None,
                crush: Some(crush),
                shape: None,
            };
            for sample in [0.0_f32, 0.5, -0.75, 1.0] {
                let out = voice_fx_pre_distort(
                    sample,
                    0,
                    controls,
                    &vowel_coefs,
                    &mut vowel_filters,
                    &mut coarse_hold,
                    0.0,
                    &hold,
                );
                assert_eq!(out.to_bits(), sample.to_bits());
            }
        }
        for shape in [-1.0_f32, -2.0, f32::NAN] {
            let controls = FxWorkletControls {
                vowel: None,
                coarse: None,
                crush: None,
                shape: Some(crate::backend::ShapeControls {
                    shape,
                    postgain: 1.0,
                }),
            };
            for sample in [0.0_f32, 0.5, 0.75, 1.0, -1.0] {
                let out = voice_fx_pre_distort(
                    sample,
                    0,
                    controls,
                    &vowel_coefs,
                    &mut vowel_filters,
                    &mut coarse_hold,
                    0.0,
                    &hold,
                );
                assert!(out.is_finite(), "shape={shape} sample={sample} gave {out}");
            }
        }
    }
}
