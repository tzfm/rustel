//! `timeStretch` - a sample rendered longer or shorter, with its pitch kept.
//!
//! Distinct from [`crate::stretch`], which is a phase vocoder that shifts a
//! running voice's pitch and leaves its duration alone. This module changes a
//! decoded sample's duration and leaves its pitch alone, and it runs on the
//! producer side, over a whole buffer: a stretched sample is a new immutable
//! body installed in a bank slot like any other, and the voice that plays it
//! reads it at rate 1.
//!
//! Working a whole buffer at once is what keeps the render deterministic. The
//! result is a pure function of the decoded PCM and the ratio, so the same
//! sound and ratio render identically on every run, and no vocoder state has
//! to keep step with a voice's 128-frame render quantum.
//!
//! The stretcher is Signalsmith Stretch, a phase vocoder with a spectral
//! envelope estimate. Its output agrees with other stretchers on loudness and
//! pitch but not on phase - two vocoders cannot agree on a waveform - so a
//! comparison between engines belongs on envelopes and dominant frequency,
//! never on the samples themselves.

use std::ops::Range;

use crate::sample::{DecodedSample, sample_pcm_ceiling};

/// The shortest duration a stretch may ask for: a sixteenth of the source.
pub const MIN_RATIO: f32 = 0.0625;

/// The longest duration a stretch may ask for: sixteen times the source.
pub const MAX_RATIO: f32 = 16.0;

/// How many steps of a ratio the derived-sample table keys on.
///
/// A ratio carries whatever fraction the score computed, and each distinct one
/// costs a bank slot and a whole render. Rounding to a ten-thousandth keeps
/// `1.25` and `1.2500001` the same sound while staying finer than any audible
/// difference: a ten-thousandth of nine seconds is 0.9 ms.
const RATIO_STEPS: f64 = 10_000.0;

/// How many steps of a region boundary the derived-sample table keys on.
///
/// A boundary carries whatever fraction the score computed - a frame count
/// divided by a frame count, most often - and two spellings of the same region
/// must not cost two bank slots. A millionth of a four-minute file is 0.24 ms.
const REGION_STEPS: f64 = 1_000_000.0;

/// The part of an end that decides where the sound goes on.
const END_SECS: f64 = 0.02;

/// How far that place can move to fit the end: one period of 40 Hz.
const FIT_SECS: f64 = 0.025;

/// The part of a sample a stretch renders, as fractions of the source: from
/// `0` up to, but not including, `1`.
///
/// A score names the region of the audio file it plays, and the stretcher
/// renders exactly that region, so a body derived from `[a, b]` of one file is
/// the same sound as a body derived from a file cut to `[a, b]`.
pub type Region = (f64, f64);

/// The whole of a sample.
pub const WHOLE: Region = (0.0, 1.0);

/// The ratio `ratio` settles on, or why it cannot be stretched.
///
/// The rounding and the range check live here so that a caller keying a cache
/// on the result and the renderer applying it agree on one ratio.
pub fn settled_ratio(ratio: f64) -> Result<f32, String> {
    if !ratio.is_finite() || ratio <= 0.0 {
        return Err(format!("timeStretch: {ratio} is not a positive ratio"));
    }
    let settled = (ratio * RATIO_STEPS).round() / RATIO_STEPS;
    if settled > f64::from(MAX_RATIO) {
        return Err(format!("timeStretch: {ratio} exceeds {MAX_RATIO}"));
    }
    Ok((settled as f32).max(MIN_RATIO))
}

/// The region `region` settles on, or why it names no part of a sample.
///
/// The rounding and the range check live here so that a caller keying a cache
/// on the result and the renderer cutting the source agree on one region.
pub fn settled_region(region: Region) -> Result<Region, String> {
    let (begin, end) = region;
    if !begin.is_finite() || !end.is_finite() {
        return Err(format!(
            "timeStretch: the region {begin} to {end} is not a position in a sample"
        ));
    }
    if !(0.0..=1.0).contains(&begin) || !(0.0..=1.0).contains(&end) {
        return Err(format!(
            "timeStretch: the region {begin} to {end} lies outside the sample, whose positions run from 0 to 1"
        ));
    }
    let settled = |bound: f64| (bound * REGION_STEPS).round() / REGION_STEPS;
    let (begin, end) = (settled(begin), settled(end));
    if end <= begin {
        return Err(format!("timeStretch: the region {begin} to {end} is empty"));
    }
    Ok((begin, end))
}

struct StretchPlan {
    region: Range<usize>,
    frames: usize,
}

fn stretch_plan(source: &DecodedSample, region: Region, ratio: f32) -> Result<StretchPlan, String> {
    let (begin, end) = settled_region(region)?;
    let frames = source.frames() as f64;
    let region = (begin * frames).round() as usize..(end * frames).round() as usize;
    if region.is_empty() {
        return Err(format!(
            "timeStretch: the region {begin} to {end} of {} frames holds no frames",
            source.frames()
        ));
    }
    if !ratio.is_finite() || ratio <= 0.0 || ratio > MAX_RATIO {
        return Err(format!("timeStretch: {ratio} is not a supported ratio"));
    }
    let frames = (region.len() as f64 * f64::from(ratio.max(MIN_RATIO)))
        .round()
        .max(1.0);
    if frames > f64::from(u32::MAX) {
        return Err(format!(
            "timeStretch: {frames} frames is not a playable length"
        ));
    }
    Ok(StretchPlan {
        region,
        frames: frames as usize,
    })
}

/// Render the selected region at the given duration ratio. Round to the
/// nearest frame. A one-frame output keeps the strongest frame of the region.
pub fn stretched_region(
    source: &DecodedSample,
    region: Region,
    ratio: f32,
) -> Result<DecodedSample, String> {
    let StretchPlan { region, frames } = stretch_plan(source, region, ratio)?;
    let keep_pcm = ratio == 1.0 || (region.len() == 1 && frames == 1);
    if keep_pcm && region.len() == source.frames() {
        return Ok(source.clone()); // Share the unchanged PCM.
    }
    let channels = usize::from(source.channels());
    let input = &source.pcm()[region.start * channels..region.end * channels];
    let samples = frames.saturating_mul(channels);
    if samples.saturating_mul(size_of::<f32>()) > sample_pcm_ceiling() {
        return Err("timeStretch: the output exceeds the sample size limit".to_owned());
    }
    if keep_pcm {
        // A cut needs its own body so it can outlive a larger source.
        return DecodedSample::from_parts(source.sample_rate(), source.channels(), input.to_vec());
    }
    let output = if region.len() == 1 || frames == 1 {
        // A single frame has no pitch to stretch. Keep the transient in both channels.
        let peak = |frame: &[f32]| frame.iter().map(|s| s.abs()).fold(0.0, f32::max);
        let transient = input
            .chunks_exact(channels)
            .max_by(|a, b| peak(a).total_cmp(&peak(b)))
            .unwrap_or(&input[..channels]);
        let mut output = vec![0.0; samples];
        output[..channels].copy_from_slice(transient);
        output
    } else {
        rendered(input, source.channels(), source.sample_rate(), frames)
    };
    DecodedSample::from_parts(source.sample_rate(), source.channels(), output)
}

/// Stretch the interleaved `input` to `frames` frames.
///
/// The first and last output of a phase vocoder needs the sound on both sides
/// of it. With silence there, a tone that starts at its full level comes out
/// too loud or fades in. So the stretcher gets some more sound at each end,
/// see [`beyond`], and what it makes of the sound before the start is dropped.
fn rendered(input: &[f32], channels: u16, sample_rate: u32, frames: usize) -> Vec<f32> {
    let width = usize::from(channels);
    let length = input.len() / width;
    let playback_rate = length as f64 / frames as f64;
    let mut stretcher =
        signalsmith_stretch::Stretch::preset_default(u32::from(channels), sample_rate);
    if length < stretcher.output_seek_length(playback_rate) {
        let block = length.min(frames);
        stretcher.configure(u32::from(channels), block, (block / 4).max(1));
    }
    stretcher.set_transpose_factor(1.0, None);
    // The output follows this far behind the input.
    let latency = stretcher.output_seek_length(playback_rate);
    let lead = (latency as f64 / playback_rate).round() as usize;
    let mut output = vec![0.0; (frames + lead) * width];
    let (body, rest) = output.split_at_mut(frames * width);
    stretcher.output_seek(&beyond(End::Start, input, width, sample_rate, latency));
    stretcher.process(input, body);
    stretcher.process(
        &beyond(End::Finish, input, width, sample_rate, latency),
        rest,
    );
    output.drain(..lead * width);
    output
}

#[derive(Clone, Copy)]
enum End {
    Start,
    Finish,
}

/// `frames` frames of sound beyond one end of the interleaved `input`.
///
/// They come from a place inside the sound whose wave fits this end, so a
/// tone goes on with its phase, wherever the cut is. The level is the one of
/// the end. A sound that dies away from its start gets a quieter one: nothing
/// that loud came before an attack. A short sound repeats up to that place.
fn beyond(end: End, input: &[f32], channels: usize, sample_rate: u32, frames: usize) -> Vec<f32> {
    let length = input.len() / channels;
    // The first of `count` frames that begin `inside` frames from the end.
    let at = |inside: usize, count: usize| match end {
        End::Start => inside,
        End::Finish => length - inside - count,
    };
    let count = |secs: f64| (f64::from(sample_rate) * secs) as usize;
    let window = count(END_SECS).clamp(1, length / 2);
    let part = |inside: usize| &input[at(inside, window) * channels..][..window * channels];
    let last = length - window;
    let first = frames.min(last.saturating_sub(count(FIT_SECS))).max(1);

    let own = part(0);
    let (mut place, mut energy, mut best) = (first, 0.0, 0.0);
    for candidate in first..=last.min(first + count(FIT_SECS)) {
        let other = part(candidate);
        let candidate_energy = dot(other, other);
        let fit = dot(own, other) / candidate_energy.sqrt();
        if fit > best {
            (place, energy, best) = (candidate, candidate_energy, fit);
        }
    }
    let level = (dot(own, own) / energy).sqrt();
    let gain = if best > 0.0 {
        level.min(1.0 / level)
    } else {
        0.0
    };

    let frame = |outside: usize| {
        let from = at(place - 1 - outside % place, 1) * channels;
        input[from..from + channels]
            .iter()
            .map(move |sample| sample * gain)
    };
    match end {
        End::Start => (0..frames).rev().flat_map(frame).collect(),
        End::Finish => (0..frames).flat_map(frame).collect(),
    }
}

/// The sum of the products, in lanes that the compiler can run at once.
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let (a, a_rest) = a.as_chunks::<8>();
    let (b, b_rest) = b.as_chunks::<8>();
    let mut lanes = [0.0; 8];
    for (a, b) in a.iter().zip(b) {
        for (lane, (a, b)) in lanes.iter_mut().zip(a.iter().zip(b)) {
            *lane += a * b;
        }
    }
    let rest: f32 = a_rest.iter().zip(b_rest).map(|(a, b)| a * b).sum();
    lanes.iter().sum::<f32>() + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stretched(source: &DecodedSample, ratio: f32) -> Result<DecodedSample, String> {
        stretched_region(source, WHOLE, ratio)
    }

    /// A sine at `hz`, mono, `secs` long.
    fn sine(hz: f32, secs: f32) -> DecodedSample {
        let sample_rate = 44_100;
        let frames = (sample_rate as f32 * secs).round() as usize;
        let pcm = (0..frames)
            .map(|frame| {
                (std::f32::consts::TAU * hz * frame as f32 / sample_rate as f32).sin() * 0.5
            })
            .collect();
        DecodedSample::from_parts(sample_rate, 1, pcm).expect("a sine is a sample")
    }

    /// The dominant frequency of `pcm`, counted as rising zero crossings over
    /// the middle half, where the vocoder has settled and the ends are intact.
    fn dominant_hz(pcm: &[f32], sample_rate: u32) -> f32 {
        let middle = &pcm[pcm.len() / 4..pcm.len() * 3 / 4];
        let rising = middle
            .windows(2)
            .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0);
        rising.count() as f32 * sample_rate as f32 / middle.len() as f32
    }

    #[test]
    fn a_stretch_changes_the_length_and_keeps_the_pitch() {
        let source = sine(80.0, 1.0);
        for ratio in [0.5_f32, 0.6575546, 1.5, 2.0] {
            let stretched = stretched(&source, ratio).expect("a sine stretches");
            assert_eq!(stretched.sample_rate(), source.sample_rate());
            assert_eq!(stretched.channels(), source.channels());
            let expected = (source.frames() as f64 * f64::from(ratio)).round();
            assert_eq!(stretched.frames() as f64, expected);
            let measured = dominant_hz(stretched.pcm(), source.sample_rate());
            assert!(
                (measured - 80.0).abs() < 1.0,
                "ratio {ratio} rendered {measured} Hz instead of 80 Hz"
            );
        }
    }

    /// A tone has its full level from the first moment to the last, at each
    /// duration and from each point of its wave.
    #[test]
    fn a_stretch_starts_and_ends_at_the_level_of_the_source() {
        let source = sine(440.0, 0.5);
        // From zero, on the way up and from the top.
        for begin in [0.0, 12.0, 25.0, 75.0] {
            let region = (begin / source.frames() as f64, 1.0);
            for ratio in [0.5_f32, 0.75, 1.5, 2.0] {
                let stretched = stretched_region(&source, region, ratio).expect("a sine stretches");
                // Two periods of the tone.
                for (index, part) in stretched.pcm().as_chunks::<200>().0.iter().enumerate() {
                    let level = rms(part) / rms(source.pcm());
                    assert!(
                        (0.85..1.15).contains(&level),
                        "from {begin}, ratio {ratio}: {level} of the level at frame {}",
                        index * 200
                    );
                }
            }
        }
    }

    /// A hit is as loud at the start of the sample as after a silence.
    #[test]
    fn a_hit_at_the_start_keeps_its_level() {
        let sample_rate = 44_100;
        let hit = (0..sample_rate / 2).map(|frame| {
            let at = frame as f32 / sample_rate as f32;
            let sweep = 55.0 * at + 4.0 * (1.0 - (-at * 60.0).exp());
            (std::f32::consts::TAU * sweep).sin() * (-at * 12.0).exp()
        });
        let hit = DecodedSample::from_parts(sample_rate, 1, hit.collect()).expect("a hit");
        for ratio in [1.5_f32, 2.0] {
            let stretched = stretched(&hit, ratio).expect("a hit stretches");
            let peak = stretched.pcm().iter().fold(0.0_f32, |a, b| a.max(b.abs()));
            assert!(peak < 1.4, "ratio {ratio}: a peak of {peak}");
        }
    }

    #[test]
    fn the_same_source_and_ratio_render_the_same_samples() {
        let source = sine(220.0, 0.5);
        let once = stretched(&source, 0.75).expect("a sine stretches");
        let again = stretched(&source, 0.75).expect("a sine stretches");
        assert_eq!(once.frames(), again.frames());
        assert_eq!(once.pcm(), again.pcm());
    }

    #[test]
    fn a_ratio_of_one_shares_the_source_body() {
        let source = sine(220.0, 0.25);
        let same = stretched(&source, 1.0).expect("a ratio of one is legal");
        assert_eq!(same.frames(), source.frames());
        assert_eq!(same.identity(), source.identity());
    }

    #[test]
    fn halving_a_short_tone_keeps_its_pitch() {
        let source = sine(1_000.0, 0.08);
        let shortened = stretched(&source, 0.5).expect("an 80 ms tone can be shortened");
        assert_eq!(shortened.frames(), 1_764);
        let measured = dominant_hz(shortened.pcm(), shortened.sample_rate());
        assert!((measured - 1_000.0).abs() < 60.0, "rendered {measured} Hz");
        assert!(rms(shortened.pcm()) > 0.1);
        let odd_rate = DecodedSample::from_parts(8_001, 1, vec![0.5; 2_003]).unwrap();
        assert_eq!(stretched(&odd_rate, 0.2).unwrap().frames(), 401);
    }

    /// A four-second motif: eight half-second tones whose levels step from
    /// -30 dB to -3 dB, so a region taken from the wrong place sounds as a
    /// level difference rather than as a phase difference.
    fn motif() -> DecodedSample {
        let sample_rate = 44_100;
        let mut pcm = Vec::with_capacity(4 * sample_rate as usize);
        for (index, hz) in [220.0_f32, 247.0, 262.0, 294.0, 330.0, 349.0, 392.0, 440.0]
            .into_iter()
            .enumerate()
        {
            let level = 0.03 + 0.67 * index as f32 / 7.0;
            let from = (sample_rate as f32 * 0.5 * index as f32).round() as usize;
            let to = (sample_rate as f32 * 0.5 * (index + 1) as f32).round() as usize;
            pcm.extend((from..to).map(|frame| {
                level * (std::f32::consts::TAU * hz * frame as f32 / sample_rate as f32).sin()
            }));
        }
        DecodedSample::from_parts(sample_rate, 1, pcm).expect("a motif is a sample")
    }

    fn rms(pcm: &[f32]) -> f64 {
        (pcm.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / pcm.len() as f64).sqrt()
    }

    #[test]
    fn a_region_renders_the_body_the_same_cut_of_the_file_would() {
        let source = motif();
        // A region that starts and ends inside two different tones, so a
        // boundary taken on the wrong frame changes the level of the edge.
        let region = (0.1875, 0.8125);
        let (from, to) = (33_075, 143_325);
        let cut = DecodedSample::from_parts(
            source.sample_rate(),
            source.channels(),
            source.pcm()[from..to].to_vec(),
        )
        .expect("the region is a sample");
        for ratio in [0.6575546_f32, 1.5] {
            let expected = stretched(&cut, ratio).expect("the cut stretches");
            let rendered = stretched_region(&source, region, ratio).expect("the region stretches");
            assert_eq!(
                rendered.frames(),
                expected.frames(),
                "ratio {ratio} rendered {} frames",
                rendered.frames()
            );
            // The same samples a cut file decodes to, through the same pure
            // render, so the two are the same body rather than a similar one.
            assert_eq!(rendered.pcm(), expected.pcm(), "ratio {ratio}");
        }
    }

    #[test]
    fn a_short_region_can_shrink_and_expand() {
        let source = motif();
        let region = (0.5, 0.5025);
        for (ratio, frames) in [(0.5, 221), (2.0, 882)] {
            let rendered = stretched_region(&source, region, ratio).unwrap();
            assert_eq!(rendered.frames(), frames);
            assert!(rms(rendered.pcm()) > 0.01);
        }
        let click = DecodedSample::from_parts(48_000, 2, vec![0.25, -0.75]).unwrap();
        assert_eq!(stretched(&click, 0.2).unwrap().identity(), click.identity());
        assert_eq!(
            stretched(&click, 2.0).unwrap().pcm(),
            &[0.25, -0.75, 0.0, 0.0]
        );
        let hit =
            DecodedSample::from_parts(48_000, 2, vec![0.0, 0.0, -0.25, 0.75, 0.5, 0.0]).unwrap();
        assert_eq!(stretched(&hit, MIN_RATIO).unwrap().pcm(), &[-0.25, 0.75]);
    }

    #[test]
    fn a_region_outside_the_sample_is_refused() {
        let source = motif();
        for refused in [
            (-0.1, 0.5),
            (0.5, 1.5),
            (0.5, 0.5),
            (0.6, 0.5),
            (f64::NAN, 0.5),
            (0.0, f64::INFINITY),
        ] {
            let rendered = stretched_region(&source, refused, 0.5);
            assert!(
                rendered
                    .as_ref()
                    .is_err_and(|error| error.contains("timeStretch")),
                "{refused:?}: {rendered:?}"
            );
            assert!(settled_region(refused).is_err(), "{refused:?} settled");
        }
    }

    #[test]
    fn a_region_settles_on_a_step() {
        assert_eq!(
            settled_region((0.25, 0.75)).expect("in range"),
            (0.25, 0.75)
        );
        let (begin, end) = settled_region((0.250_000_000_1, 0.75)).expect("in range");
        assert_eq!((begin, end), (0.25, 0.75));
        // A region whose bounds settle together is empty, not a tiny sound.
        assert!(settled_region((0.5, 0.500_000_000_1)).is_err());
    }

    #[test]
    fn a_ratio_settles_on_a_step_and_stays_in_range() {
        assert_eq!(settled_ratio(1.25).expect("in range"), 1.25);
        assert_eq!(settled_ratio(1.250_000_1).expect("in range"), 1.25);
        assert_eq!(settled_ratio(0.0625).expect("the shortest"), MIN_RATIO);
        assert_eq!(settled_ratio(16.0).expect("the longest"), MAX_RATIO);
        for small in [0.0624, f64::MIN_POSITIVE] {
            assert_eq!(settled_ratio(small).expect("positive ratio"), MIN_RATIO);
        }
        for refused in [0.0, -1.0, 16.001, f64::NAN, f64::INFINITY] {
            assert!(settled_ratio(refused).is_err(), "{refused} was accepted");
        }
    }
}
