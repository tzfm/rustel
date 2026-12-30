//! Offline interleaved PCM render helper.

mod multichannel;

pub use multichannel::{ExtraChannels, Interleaved, output_count, route_width};

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use crate::backend::{AudioBackend, OnsetEvent};

/// The frames of one block. A render asks the backend for whole blocks, also
/// where it ends inside one: a room convolves whole blocks, so a short last
/// block would lose its reverb.
const BLOCK: usize = 128;

/// Buffer size for WAV file writes so each 128-frame block does not trigger
/// an OS write syscall.
const WAV_WRITE_BUFFER_BYTES: usize = 256 * 1024;

/// Render `frames` of stereo interleaved `f32` PCM at `sample_rate` using
/// `backend` and the supplied onset list.
///
/// The list is admitted as the output reaches it, in onset order, so a
/// render longer than the backend's pending-event ceiling still sounds
/// every event instead of silently dropping the ones past it.
pub fn render_pcm(
    backend: &mut dyn AudioBackend,
    sample_rate: u32,
    frames: usize,
    events: &[OnsetEvent],
) -> Result<Vec<f32>, String> {
    let mut queued = events.to_vec();
    queued.sort_by_key(|event| event.onset_frame);
    render_pcm_events(backend, sample_rate, frames, queued)
}

/// Render events in onset order as the output reaches them. The iterator may
/// prepare instrument data without retaining every note for the whole render.
pub fn render_pcm_events(
    backend: &mut dyn AudioBackend,
    sample_rate: u32,
    frames: usize,
    events: impl IntoIterator<Item = OnsetEvent>,
) -> Result<Vec<f32>, String> {
    render_pcm_events_until(backend, sample_rate, frames, events, || false)
}

/// [`render_pcm_events`] that reads `stop` before each block. Once `stop`
/// gives true, the render ends with [`RENDER_CANCELLED`].
pub fn render_pcm_events_until(
    backend: &mut dyn AudioBackend,
    sample_rate: u32,
    frames: usize,
    events: impl IntoIterator<Item = OnsetEvent>,
    stop: impl Fn() -> bool,
) -> Result<Vec<f32>, String> {
    backend.init(sample_rate)?;
    backend.reset();
    let mut events = events.into_iter().peekable();
    let mut pcm = vec![0.0f32; frames * 2];
    let mut block = [0.0f32; BLOCK * 2];
    for (index, kept) in pcm.chunks_mut(BLOCK * 2).enumerate() {
        if stop() {
            return Err(RENDER_CANCELLED.to_owned());
        }
        let admit_before = (index * BLOCK)
            .saturating_add((sample_rate as usize / 10).max(1))
            .saturating_add(2 * BLOCK) as u64;
        while events
            .peek()
            .is_some_and(|event| event.onset_frame < admit_before)
        {
            let event = events.next().expect("peeked event");
            backend.prepare_note(&event)?;
            backend.note(event);
        }
        backend.process_block(&mut block, BLOCK);
        kept.copy_from_slice(&block[..kept.len()]);
    }
    Ok(pcm)
}

/// Stream a deterministic 16-bit stereo WAV without holding its PCM body in
/// memory. The backend is processed in 128-frame blocks.
pub fn write_pcm16_wav(
    path: impl AsRef<Path>,
    backend: &mut dyn AudioBackend,
    sample_rate: u32,
    frames: usize,
    events: &[OnsetEvent],
) -> Result<usize, String> {
    write_pcm16_wav_reporting(path, backend, sample_rate, frames, events, None, None, None)
}

/// The error a cancelled render returns, so a caller can tell "the artist
/// stopped this" from "the render failed".
pub const RENDER_CANCELLED: &str = "render cancelled";

/// The error of an export that ends before its writer makes its file. No
/// audio exists to keep, so the export writes no file.
pub const RENDER_ENDED_BEFORE_AUDIO: &str = "the export ended before its first frame";

/// Stop a bounce when the music has finished, rather than when the clock runs
/// out.
///
/// Most scores are not `arrange`d, so their length is not written down
/// anywhere - the only way to know a set has ended is that it went quiet and
/// stayed quiet. `hold_frames` is what separates "ended" from "a bar of
/// silence the artist wrote on purpose", so it is a separate dial from the
/// threshold and defaults generously.
#[derive(Clone, Copy, Debug)]
pub struct SilenceStop {
    /// Peak below this counts as silence, in linear amplitude.
    pub floor: f32,
    /// How long it has to stay there before the render stops.
    pub hold_frames: usize,
    /// Silence before this frame is the music's own - a rest, a breakdown -
    /// and never ends the render: the length asked for is played out,
    /// and only the tail after it is cut when it has faded. Zero listens
    /// from the first sound, the way a bounce with no length does.
    pub after_frames: usize,
}

/// How a rendered sample is stored in the WAV.
///
/// The engine computes in `f32` throughout; this selects only the stored
/// format. 16-bit PCM is the export format, but it clamps at ±1.0. A
/// browser's `OfflineAudioContext` returns unclamped floats, so a parity
/// comparison against a 16-bit file measures the file format and not the
/// engine. A hard-panned drum lost 2.15 dB to this clamping alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WavSampleFormat {
    /// Signed 16-bit PCM. The export format; clamps at full scale.
    Pcm16,
    /// 32-bit IEEE float, `WAVE_FORMAT_IEEE_FLOAT`. Stores what the engine
    /// actually computed, over 0 dBFS included.
    Float32,
}

impl WavSampleFormat {
    const fn bytes_per_sample(self) -> u16 {
        match self {
            Self::Pcm16 => 2,
            Self::Float32 => 4,
        }
    }

    /// The `wFormatTag` a RIFF `fmt ` chunk carries.
    const fn wave_format_tag(self) -> u16 {
        match self {
            Self::Pcm16 => 1,
            Self::Float32 => 3,
        }
    }

    const fn bits(self) -> u16 {
        self.bytes_per_sample() * 8
    }
}

/// 16-bit PCM, the long-standing behaviour. See [`write_wav_reporting`].
#[allow(clippy::too_many_arguments)]
pub fn write_pcm16_wav_reporting(
    path: impl AsRef<Path>,
    backend: &mut dyn AudioBackend,
    sample_rate: u32,
    frames: usize,
    events: &[OnsetEvent],
    progress: Option<&mut dyn FnMut(usize, usize)>,
    cancelled: Option<&std::sync::atomic::AtomicBool>,
    stop_when_silent: Option<SilenceStop>,
) -> Result<usize, String> {
    write_wav_reporting(
        path,
        backend,
        sample_rate,
        frames,
        events,
        progress,
        cancelled,
        stop_when_silent,
        WavSampleFormat::Pcm16,
    )
}

/// [`write_wav_controlled`] with a progress callback and a cancel flag. The
/// callback receives `(frames written, frames total)` about every two
/// seconds. A cancelled render finalises the partial file and returns
/// [`RENDER_CANCELLED`].
#[allow(clippy::too_many_arguments)]
pub fn write_wav_reporting(
    path: impl AsRef<Path>,
    backend: &mut dyn AudioBackend,
    sample_rate: u32,
    frames: usize,
    events: &[OnsetEvent],
    mut progress: Option<&mut dyn FnMut(usize, usize)>,
    cancelled: Option<&std::sync::atomic::AtomicBool>,
    stop_when_silent: Option<SilenceStop>,
    format: WavSampleFormat,
) -> Result<usize, String> {
    let mut spoke_at = std::time::Instant::now();
    let mut tick_count = 0u64;
    let has_progress = progress.is_some();
    let mut observer = |tick: RenderTick<'_>| {
        tick_count += 1;
        if (tick_count & 63) == 0 && spoke_at.elapsed() >= std::time::Duration::from_secs(2) {
            spoke_at = std::time::Instant::now();
            if let Some(report) = progress.as_deref_mut() {
                report(tick.frames_written, tick.frames_total);
            }
        }
    };
    write_wav_controlled(
        path,
        backend,
        sample_rate,
        frames,
        events,
        RenderControl {
            observer: has_progress.then_some(&mut observer as &mut dyn FnMut(RenderTick<'_>)),
            cancelled,
            finish: None,
            stop_when_silent,
            limiter: None,
            fader: None,
        },
        format,
    )
}

/// One block of a render, as it is written: for a progress bar, a scope.
#[derive(Clone, Copy, Debug)]
pub struct RenderTick<'a> {
    /// Frames on disk once this block is, this block included.
    pub frames_written: usize,
    pub frames_total: usize,
    /// The interleaved block as it goes to the file. Stereo unless exporting multiple channels.
    pub block: &'a [f32],
}

/// Master limiting for a file export, using the same processor as live output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderLimiter {
    pub settings: crate::LimiterSettings,
    pub makeup: bool,
}

/// How a render is watched, processed and ended.
#[derive(Default)]
pub struct RenderControl<'o, 'f> {
    /// Called for every block written.
    pub observer: Option<&'o mut (dyn FnMut(RenderTick<'_>) + 'o)>,
    /// Abandon: the partial file is finalised and [`RENDER_CANCELLED`]
    /// is returned.
    pub cancelled: Option<&'f std::sync::atomic::AtomicBool>,
    /// End early and keep the file: the next tenth of a second fades to
    /// silence so the cut does not click, then the file is finalised and
    /// returned as a success - the artist decided the tail was long enough.
    pub finish: Option<&'f std::sync::atomic::AtomicBool>,
    pub stop_when_silent: Option<SilenceStop>,
    /// Applied before observing, detecting silence and encoding. Its lookahead
    /// is compensated so the file keeps its original timing and length.
    pub limiter: Option<RenderLimiter>,
    /// The master fader ahead of the limiter, as live: a gain from each frame
    /// on, ramped over 10 ms as the live fader is.
    pub fader: Option<&'f [(usize, f32)]>,
}

/// [`write_pcm16_wav`] under a [`RenderControl`].
pub fn write_pcm16_wav_controlled(
    path: impl AsRef<Path>,
    backend: &mut dyn AudioBackend,
    sample_rate: u32,
    frames: usize,
    events: &[OnsetEvent],
    control: RenderControl<'_, '_>,
) -> Result<usize, String> {
    write_wav_controlled(
        path,
        backend,
        sample_rate,
        frames,
        events,
        control,
        WavSampleFormat::Pcm16,
    )
}

/// The render loop everything above funnels into: a [`RenderControl`] decides
/// how it is watched and ended, a [`WavSampleFormat`] decides what lands in
/// the file.
pub fn write_wav_controlled(
    path: impl AsRef<Path>,
    backend: &mut dyn AudioBackend,
    sample_rate: u32,
    frames: usize,
    events: &[OnsetEvent],
    control: RenderControl<'_, '_>,
    format: WavSampleFormat,
) -> Result<usize, String> {
    let mut queued = events.to_vec();
    queued.sort_by_key(|event| event.onset_frame);
    write_wav_events_controlled(path, backend, sample_rate, frames, queued, control, format)
}

/// Stream a WAV from events in onset order. The iterator is read within the
/// scheduler lookahead window, so native score queues stay bounded.
pub fn write_wav_events_controlled(
    path: impl AsRef<Path>,
    backend: &mut dyn AudioBackend,
    sample_rate: u32,
    frames: usize,
    events: impl IntoIterator<Item = OnsetEvent>,
    control: RenderControl<'_, '_>,
    format: WavSampleFormat,
) -> Result<usize, String> {
    write_render_wav_events(
        path.as_ref(),
        backend,
        sample_rate,
        frames,
        events,
        control,
        format,
        Tracks::Stereo,
    )
}

/// The gain of a fader timeline at `frame`: each step takes over from the
/// one before over 10 ms, as the live fader ramps. Unity before the first.
fn fader_gain(steps: &[(usize, f32)], frame: usize, sample_rate: u32) -> f32 {
    let ramp = (sample_rate as usize / 100).max(1);
    let at = steps.partition_point(|(from, _)| *from <= frame);
    let Some(&(from, gain)) = at.checked_sub(1).and_then(|index| steps.get(index)) else {
        return 1.0;
    };
    let before = at
        .checked_sub(2)
        .and_then(|index| steps.get(index))
        .map_or(gain, |(_, gain)| *gain);
    let progress = ((frame - from) as f32 / ramp as f32).min(1.0);
    before + (gain - before) * progress
}

/// Stream a stems bounce beside `path`: [`stems_folder`] holds a `main.wav`
/// with what [`write_wav_events_controlled`] would have written, plus one
/// stereo WAV a sounding orbit, named by its orbit number. The stems tap every
/// orbit after its delay, reverb, filter, duck and fader, before the
/// limiter, so mastering stays in the DAW and the stems sum back to the
/// unmastered main. Orbits that never sound leave no file. A backend
/// without taps, or a folder that already exists, is refused before
/// anything is rendered.
pub fn write_stems_wav_events_controlled(
    path: impl AsRef<Path>,
    backend: &mut dyn AudioBackend,
    sample_rate: u32,
    frames: usize,
    events: impl IntoIterator<Item = OnsetEvent>,
    control: RenderControl<'_, '_>,
    format: WavSampleFormat,
) -> Result<usize, String> {
    if backend.stems().is_none() {
        return Err(format!(
            "{} keeps no orbit taps, so it cannot render stems",
            backend.name()
        ));
    }
    // The loop runs this check for the main file; running it here keeps an
    // absurd length from leaving a folder behind.
    wav_data_bytes(frames, 2, format.bytes_per_sample())?;
    let path = path.as_ref();
    check_stems_folder(path)?;
    let folder = stems_folder(path);
    std::fs::create_dir(&folder)
        .map_err(|error| format!("cannot create {}: {error}", folder.display()))?;
    let mut tracks = match StemTracks::create(&folder, sample_rate, frames, format) {
        Ok(tracks) => tracks,
        Err(error) => {
            let _ = std::fs::remove_dir(&folder);
            return Err(error);
        }
    };
    let rendered = write_render_wav_events(
        &folder.join("main.wav"),
        backend,
        sample_rate,
        frames,
        events,
        control,
        format,
        Tracks::Stems(&mut tracks),
    );
    if rendered.is_err() {
        // Dropping the tracks removes what never sounded; an empty folder
        // left behind would refuse the retry.
        drop(tracks);
        let _ = std::fs::remove_dir(&folder);
    }
    rendered
}

/// The folder a stems bounce beside `path` writes into: the file's stem plus
/// ` stems`, a sibling of the file.
pub fn stems_folder(path: &Path) -> PathBuf {
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("render");
    path.with_file_name(format!("{stem} stems"))
}

/// Refuse a stems bounce beside `path` when its [`stems_folder`] exists. A
/// bounce writes into a new folder only, so it never mixes its stems with
/// the stems of another bounce.
pub fn check_stems_folder(path: &Path) -> Result<(), String> {
    let folder = stems_folder(path);
    if folder.exists() {
        return Err(format!(
            "cannot write stems into {}: it already exists",
            folder.display()
        ));
    }
    Ok(())
}

/// One orbit's WAV in a stems bounce. Every orbit gets a file up front, and
/// the drop removes the ones that never sounded, whatever ended the bounce.
struct StemTracks {
    files: Vec<(PathBuf, BufWriter<File>)>,
    /// Copied from the backend's taps every block, so the cleanup at the
    /// end knows what sounded even when the bounce was interrupted.
    sounded: [bool; crate::scalar::MAX_ORBITS],
    /// Each orbit's tap, interleaved stereo and oldest first, held back by
    /// the main file's limiter lookahead so a stem keeps the main's frames.
    delays: Vec<std::collections::VecDeque<f32>>,
}

impl StemTracks {
    /// Open one WAV per orbit under `folder`, each with the bounce's header.
    fn create(
        folder: &Path,
        sample_rate: u32,
        frames: usize,
        format: WavSampleFormat,
    ) -> Result<Self, String> {
        let mut files = Vec::with_capacity(crate::scalar::MAX_ORBITS);
        for orbit in 0..crate::scalar::MAX_ORBITS {
            let path = folder.join(format!("{orbit}.wav"));
            let file = File::create(&path)
                .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
            let mut writer = BufWriter::with_capacity(WAV_WRITE_BUFFER_BYTES, file);
            write_wav_header(&mut writer, sample_rate, frames, 2, format)?;
            files.push((path, writer));
        }
        Ok(Self {
            files,
            sounded: [false; crate::scalar::MAX_ORBITS],
            delays: Vec::new(),
        })
    }

    /// Hold every stem back by `frames` of silence, the lookahead the
    /// limiter adds to the main file before the render discards it.
    fn hold_back(&mut self, frames: usize) {
        self.delays = (0..self.files.len())
            .map(|_| std::iter::repeat_n(0.0, frames * 2).collect())
            .collect();
    }

    /// Flush every sounding stem writer so buffered frames reach disk.
    fn flush(&mut self) -> Result<(), String> {
        for (index, (_, writer)) in self.files.iter_mut().enumerate() {
            if self.sounded[index] {
                writer.flush().map_err(|error| error.to_string())?;
            }
        }
        Ok(())
    }

    /// Patch every sounding stem's header to the frames the main file kept.
    fn finalise(&mut self, frames_written: usize, bytes_per_sample: u16) -> Result<(), String> {
        for (index, (_, writer)) in self.files.iter_mut().enumerate() {
            if self.sounded[index] {
                finalise_partial_wav(writer, frames_written, 2, bytes_per_sample)?;
            }
        }
        Ok(())
    }
}

impl Drop for StemTracks {
    fn drop(&mut self) {
        for index in (0..self.files.len()).rev() {
            if !self.sounded[index] {
                // Close before removing: Windows refuses to unlink an open
                // file.
                let (path, file) = self.files.remove(index);
                #[cfg_attr(target_arch = "wasm32", allow(clippy::drop_non_drop))]
                drop(file);
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

enum Tracks<'a> {
    Stereo,
    Stems(&'a mut StemTracks),
    Multichannel(u16),
}

/// Write orbit taps to one WAV with 2 to 32 channels, before the stereo limiter.
/// Each orbit uses its first voice's outputs. Larger destinations wrap.
#[allow(clippy::too_many_arguments)]
pub fn write_multichannel_wav_events_controlled(
    path: &Path,
    backend: &mut dyn AudioBackend,
    sample_rate: u32,
    frames: usize,
    events: impl IntoIterator<Item = OnsetEvent>,
    control: RenderControl<'_, '_>,
    format: WavSampleFormat,
    channels: u16,
) -> Result<usize, String> {
    if !(2..=32).contains(&channels) || backend.stems().is_none() {
        return Err("multichannel WAV needs orbit taps and 2 to 32 outputs".into());
    }
    write_render_wav_events(
        path,
        backend,
        sample_rate,
        frames,
        events,
        control,
        format,
        Tracks::Multichannel(channels),
    )
}

/// The render loop every writer above funnels into, with the orbit stems a
/// bounce keeps beside the main file, when it has any.
#[allow(clippy::too_many_arguments)]
fn write_render_wav_events(
    path: &Path,
    backend: &mut dyn AudioBackend,
    sample_rate: u32,
    frames: usize,
    events: impl IntoIterator<Item = OnsetEvent>,
    control: RenderControl<'_, '_>,
    format: WavSampleFormat,
    tracks: Tracks<'_>,
) -> Result<usize, String> {
    let mut events = events.into_iter();
    write_render_wav_events_inner(
        path,
        backend,
        sample_rate,
        frames,
        &mut events,
        control,
        format,
        tracks,
    )
}

#[allow(clippy::too_many_arguments)]
fn write_render_wav_events_inner(
    path: &Path,
    backend: &mut dyn AudioBackend,
    sample_rate: u32,
    frames: usize,
    events: &mut dyn Iterator<Item = OnsetEvent>,
    control: RenderControl<'_, '_>,
    format: WavSampleFormat,
    tracks: Tracks<'_>,
) -> Result<usize, String> {
    const CHANNELS: u16 = 2;
    let (mut stems, mut multi, channels) = match tracks {
        Tracks::Stereo => (None, None, CHANNELS),
        Tracks::Stems(files) => (Some(files), None, CHANNELS),
        Tracks::Multichannel(n) => (None, Some(Interleaved::new(n)), n),
    };
    let RenderControl {
        mut observer,
        cancelled,
        finish,
        stop_when_silent,
        limiter,
        fader,
    } = control;
    let mut limiter = limiter.filter(|_| multi.is_none()).map(|config| {
        let processor = crate::Limiter::new(
            sample_rate,
            config.settings.threshold_db,
            config.settings.character,
        );
        let makeup = if config.makeup {
            crate::meter::db_to_linear(processor.threshold_db()).recip()
        } else {
            1.0
        };
        (processor, makeup)
    });
    let latency = limiter
        .as_ref()
        .map_or(0, |(processor, _)| processor.latency_frames());
    let mut skip = latency;
    if let Some(tracks) = stems.as_deref_mut() {
        tracks.hold_back(latency);
    }
    // A tenth of a second: long enough not to click, short enough that a
    // stop is a stop.
    let fade_frames = (sample_rate as usize / 10).max(1);
    let mut fade_from: Option<usize> = None;
    let bytes_per_sample = format.bytes_per_sample();

    let data_bytes = wav_data_bytes(frames, channels, bytes_per_sample)?;

    backend.init(sample_rate)?;
    // The file starts at this backend frame. The backend renders up to
    // frames + preroll.
    let preroll = backend.preroll_frames();
    let rendered_frames = frames
        .checked_add(preroll)
        .ok_or_else(|| "PCM byte count overflowed".to_string())?;
    // Feed events as the render reaches them, not all at once. The backend's
    // pending queue is bounded (MAX_PENDING_EVENTS) because a live producer
    // must not grow it without limit. An offline render that queues every
    // onset up front exceeds that bound, and the backend drops the rest
    // without an error.
    let mut queued = events.into_iter().peekable();
    // Admit one scheduler lead plus one block so nothing is handed to the
    // backend late. Most sources remain pending until their onset. SBD
    // intentionally becomes active during this window: its connected
    // WaveShaper has a tiny zero-input output before the oscillator starts,
    // and handing it over only one block early erases that onset prehistory
    // from streamed WAVs.
    let scheduler_lookahead = (sample_rate as usize / 10).max(1);
    let mut admit = |backend: &mut dyn AudioBackend,
                     input_offset: usize,
                     mut multi: Option<&mut Interleaved>| {
        let admit_before = input_offset
            .saturating_add(scheduler_lookahead)
            .saturating_add(2 * BLOCK) as u64;
        while queued
            .peek()
            .is_some_and(|event| event.onset_frame < admit_before)
        {
            let mut event = queued.next().expect("peeked event");
            if let Some(out) = multi.as_deref_mut() {
                out.route(&mut event);
            }
            backend.prepare_note(&event)?;
            backend.note(event);
        }
        Ok::<(), String>(())
    };

    let mut pcm = [0.0f32; BLOCK * CHANNELS as usize];
    // The pre-roll renders before the file exists. Its output and its taps
    // go nowhere: no limiter, observer, silence test, file or stem.
    let mut input_offset = 0usize;
    while input_offset < preroll {
        admit(backend, input_offset, multi.as_mut())?;
        let count = (preroll - input_offset).min(BLOCK);
        backend.process_block(&mut pcm[..count * CHANNELS as usize], count);
        input_offset += count;
        // Read after each block, the last one too, so a cancel or a finish
        // in the pre-roll makes no file.
        if cancelled.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(RENDER_CANCELLED.to_owned());
        }
        if finish.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(RENDER_ENDED_BEFORE_AUDIO.to_owned());
        }
    }

    // The error names the file: "No such file or directory" alone sends a
    // person hunting for which path it was.
    let raw_file =
        File::create(path).map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    let mut file = BufWriter::with_capacity(WAV_WRITE_BUFFER_BYTES, raw_file);
    write_wav_header(&mut file, sample_rate, frames, channels, format)?;

    // Silence only ends a render once the music has actually started: a score
    // that fades in, or opens on a rest, would otherwise stop before its first
    // note.
    let mut heard_sound = false;
    let mut silent_frames = 0usize;
    let mut stem_pcm = [0.0f32; BLOCK * CHANNELS as usize];
    let mut encoded = vec![0u8; BLOCK * usize::from(channels) * usize::from(bytes_per_sample)];
    let mut offset = 0usize;
    while offset < frames {
        // Checked per block, not per progress tick: a 2 s reporting interval
        // would make Ctrl-C feel ignored for exactly as long.
        if cancelled.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            finalise_partial_wav(&mut file, offset, channels, bytes_per_sample)?;
            if let Some(stems) = stems.as_deref_mut() {
                stems.finalise(offset, bytes_per_sample)?;
            }
            return Err(RENDER_CANCELLED.to_owned());
        }
        admit(backend, input_offset, multi.as_mut())?;
        let input_count = (frames - offset + skip).min(BLOCK);
        let render_count = input_count.min(rendered_frames.saturating_sub(input_offset));
        if render_count > 0 {
            backend.process_block(&mut pcm, BLOCK);
        }
        // Flush delayed frames with silence, without keeping music beyond the
        // requested end.
        pcm[render_count * CHANNELS as usize..input_count * CHANNELS as usize].fill(0.0);
        input_offset += input_count;
        let pcm = if let Some(out) = &mut multi {
            out.mix(backend.stems().expect("checked orbit taps"), input_count)
        } else {
            &mut pcm[..input_count * CHANNELS as usize]
        };
        if let Some(steps) = fader {
            // Steps count file frames, which start after the pre-roll.
            let first = input_offset - input_count - preroll;
            for (index, frame) in pcm.chunks_exact_mut(usize::from(channels)).enumerate() {
                let gain = fader_gain(steps, first + index, sample_rate);
                for sample in frame {
                    *sample *= gain;
                }
            }
        }
        if let Some((processor, makeup)) = &mut limiter {
            processor.process_stereo(pcm);
            if *makeup != 1.0 {
                for sample in pcm.iter_mut() {
                    *sample *= *makeup;
                }
            }
        }
        let discarded = skip.min(input_count);
        skip -= discarded;
        let count = input_count - discarded;
        // A bounce with stems writes every orbit beside the main file. Each
        // stem takes the delay the limiter gives the main, then the same
        // discard, so every file starts on the same frame. The taps span
        // what the block rendered, and the flushed tail is silence.
        if let Some(tracks) = stems.as_deref_mut() {
            let taps = backend
                .stems()
                .expect("a stems render is refused on a backend with no taps");
            tracks.sounded = *taps.sounded();
            for (orbit, delay) in tracks.delays.iter_mut().enumerate() {
                let tap = if render_count > 0 {
                    taps.orbit(orbit, render_count)
                } else {
                    &[]
                };
                delay.extend(tap);
                delay.extend(std::iter::repeat_n(
                    0.0,
                    input_count * CHANNELS as usize - tap.len(),
                ));
                delay.drain(..discarded * CHANNELS as usize);
            }
        }
        if count == 0 {
            continue;
        }
        if discarded > 0 {
            pcm.copy_within(
                discarded * CHANNELS as usize..input_count * CHANNELS as usize,
                0,
            );
        }
        if fade_from.is_none()
            && finish.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed))
        {
            if offset == 0 {
                // No frame is in the file yet: the export ends with none.
                #[cfg_attr(target_arch = "wasm32", allow(clippy::drop_non_drop))]
                drop(file);
                let _ = std::fs::remove_file(path);
                if let Some(tracks) = stems.as_deref_mut() {
                    tracks.sounded = [false; crate::scalar::MAX_ORBITS];
                }
                return Err(RENDER_ENDED_BEFORE_AUDIO.to_owned());
            }
            fade_from = Some(offset);
        }
        let block = &mut pcm[..count * usize::from(channels)];
        let mut finished_at: Option<usize> = None;
        if let Some(from) = fade_from {
            for (frame, samples) in block.chunks_exact_mut(usize::from(channels)).enumerate() {
                let position = (offset + frame).saturating_sub(from);
                let gain = fade_gain(position, fade_frames);
                for sample in samples {
                    *sample *= gain;
                }
                if position + 1 >= fade_frames && finished_at.is_none() {
                    finished_at = Some(offset + frame + 1);
                }
            }
        }
        if let Some(stop) = stop_when_silent {
            let peak = block
                .iter()
                .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
            if peak >= stop.floor {
                heard_sound = true;
                silent_frames = 0;
            } else if offset + count <= stop.after_frames {
                // A rest inside the length is the music's; nothing to end.
                silent_frames = 0;
            } else if heard_sound {
                silent_frames += count;
                if silent_frames >= stop.hold_frames {
                    // End the file where the silence began, not after the hold
                    // interval used to confirm it.
                    let keep = (offset + count).saturating_sub(silent_frames);
                    finalise_partial_wav(&mut file, keep, channels, bytes_per_sample)?;
                    if let Some(stems) = stems.as_deref_mut() {
                        stems.finalise(keep, bytes_per_sample)?;
                    }
                    return Ok(keep * usize::from(channels) * bytes_per_sample as usize);
                }
            }
        }
        // The writer owns the only loop that knows how far along it is, so
        // it is the only place that can say.
        if let Some(observer) = observer.as_deref_mut() {
            observer(RenderTick {
                frames_written: offset + count,
                frames_total: frames,
                block,
            });
        }
        let width = usize::from(bytes_per_sample);
        encode_samples(block, &mut encoded, format);
        file.write_all(&encoded[..block.len() * width])
            .map_err(|error| error.to_string())?;
        // The stems take the main file's finish fade, so all files land the
        // same length.
        if let Some(tracks) = stems.as_deref_mut() {
            for ((_, stem), delay) in tracks.files.iter_mut().zip(&mut tracks.delays) {
                for (slot, sample) in stem_pcm
                    .iter_mut()
                    .zip(delay.drain(..count * CHANNELS as usize))
                {
                    *slot = sample;
                }
                if let Some(from) = fade_from {
                    for frame in 0..count {
                        let position = (offset + frame).saturating_sub(from);
                        let gain = fade_gain(position, fade_frames);
                        stem_pcm[frame * 2] *= gain;
                        stem_pcm[frame * 2 + 1] *= gain;
                    }
                }
                encode_samples(&stem_pcm[..count * CHANNELS as usize], &mut encoded, format);
                stem.write_all(&encoded[..count * CHANNELS as usize * width])
                    .map_err(|error| error.to_string())?;
            }
        }
        offset += count;
        if let Some(keep) = finished_at {
            // The fade has run its course: the file ends here, a success.
            finalise_partial_wav(&mut file, keep, channels, bytes_per_sample)?;
            if let Some(stems) = stems.as_deref_mut() {
                stems.finalise(keep, bytes_per_sample)?;
            }
            return Ok(keep * usize::from(channels) * bytes_per_sample as usize);
        }
    }
    file.flush().map_err(|error| error.to_string())?;
    if let Some(stems) = stems {
        stems.flush()?;
    }
    Ok(data_bytes as usize)
}

/// The data chunk length of `frames`, checked against the RIFF bound.
fn wav_data_bytes(frames: usize, channels: u16, bytes_per_sample: u16) -> Result<u32, String> {
    let data_bytes = (frames as u64)
        .checked_mul(u64::from(channels))
        .and_then(|value| value.checked_mul(u64::from(bytes_per_sample)))
        .ok_or_else(|| "PCM byte count overflowed".to_string())?;
    // Checked: the addition itself can leave the u64 range before the RIFF
    // bound comparison runs, and the guard must refuse, not unwind.
    if data_bytes
        .checked_add(36)
        .is_none_or(|with_header| with_header > u64::from(u32::MAX))
    {
        return Err(format!(
            "{frames} frames need {data_bytes} PCM bytes, which a RIFF file cannot address"
        ));
    }
    Ok(data_bytes as u32)
}

/// Write the 44 byte RIFF header of `frames` in `format`.
fn write_wav_header(
    writer: &mut impl Write,
    sample_rate: u32,
    frames: usize,
    channels: u16,
    format: WavSampleFormat,
) -> Result<(), String> {
    let bytes_per_sample = format.bytes_per_sample();
    let data_bytes = wav_data_bytes(frames, channels, bytes_per_sample)?;
    let block_align = channels * bytes_per_sample;
    let byte_rate = sample_rate
        .checked_mul(u32::from(block_align))
        .ok_or_else(|| "WAV byte rate overflowed".to_string())?;
    let mut header = [0u8; 44];
    header[0..4].copy_from_slice(b"RIFF");
    header[4..8].copy_from_slice(&(36 + data_bytes).to_le_bytes());
    header[8..16].copy_from_slice(b"WAVEfmt ");
    header[16..20].copy_from_slice(&16u32.to_le_bytes());
    header[20..22].copy_from_slice(&format.wave_format_tag().to_le_bytes());
    header[22..24].copy_from_slice(&channels.to_le_bytes());
    header[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    header[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    header[32..34].copy_from_slice(&block_align.to_le_bytes());
    header[34..36].copy_from_slice(&format.bits().to_le_bytes());
    header[36..40].copy_from_slice(b"data");
    header[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    writer.write_all(&header).map_err(|error| error.to_string())
}

/// Encode interleaved samples into `encoded`, whose chunk width matches the
/// format.
fn encode_samples(samples: &[f32], encoded: &mut [u8], format: WavSampleFormat) {
    match format {
        WavSampleFormat::Pcm16 => {
            #[cfg(all(
                target_arch = "x86_64",
                target_feature = "sse2",
                target_endian = "little"
            ))]
            {
                encode_pcm16_sse2(samples, encoded);
            }
            #[cfg(not(all(
                target_arch = "x86_64",
                target_feature = "sse2",
                target_endian = "little"
            )))]
            {
                encode_pcm16_scalar(samples, encoded);
            }
        }
        // Deliberately NOT clamped: storing what the engine computed
        // is the whole point of this format.
        WavSampleFormat::Float32 => {
            let (chunks, _) = encoded.as_chunks_mut::<4>();
            for (&sample, bytes) in samples.iter().zip(chunks) {
                *bytes = sample.to_le_bytes();
            }
        }
    }
}

/// Scalar half-away-from-zero PCM16 quantization matching `f32::round() as i16`
/// bit-for-bit across `[-32767, 32767]` (including `0.5 - ulp`, `-0.0`, and `NaN`).
#[inline]
fn encode_pcm16_scalar(samples: &[f32], encoded: &mut [u8]) {
    let (chunks, _) = encoded.as_chunks_mut::<2>();
    for (&sample, bytes) in samples.iter().zip(chunks) {
        let scaled = f64::from(sample.clamp(-1.0, 1.0) * f32::from(i16::MAX));
        let quantized = (scaled + 0.5_f64.copysign(scaled)) as i32 as i16;
        *bytes = quantized.to_le_bytes();
    }
}

/// Baseline SSE2 PCM16 quantization: eight `f32` samples -> 16 little-endian
/// bytes per iteration, bit-identical to [`encode_pcm16_scalar`].
#[cfg(all(
    target_arch = "x86_64",
    target_feature = "sse2",
    target_endian = "little"
))]
#[inline]
fn encode_pcm16_sse2(samples: &[f32], encoded: &mut [u8]) {
    use std::arch::x86_64::{
        _mm_add_pd, _mm_and_pd, _mm_and_ps, _mm_cmpord_ps, _mm_cvtps_pd, _mm_cvttpd_epi32,
        _mm_loadu_ps, _mm_max_ps, _mm_min_ps, _mm_movehl_ps, _mm_mul_ps, _mm_or_pd,
        _mm_packs_epi32, _mm_set1_pd, _mm_set1_ps, _mm_storeu_si128, _mm_unpacklo_epi64,
    };
    let count = samples.len().min(encoded.len() / 2);
    let vectorized = count & !7;
    let mut pos = 0usize;
    // SAFETY: SSE2 is baseline on x86_64 and `pos + 8 <= count` bounds every
    // 4-float load and 16-byte unaligned store.
    unsafe {
        let neg_one = _mm_set1_ps(-1.0);
        let one = _mm_set1_ps(1.0);
        let scale = _mm_set1_ps(f32::from(i16::MAX));
        let half = _mm_set1_pd(0.5);
        let sign_mask = _mm_set1_pd(-0.0);

        macro_rules! quantize4 {
            ($ptr:expr) => {{
                let raw = _mm_loadu_ps($ptr);
                let ordered = _mm_and_ps(raw, _mm_cmpord_ps(raw, raw));
                let clamped = _mm_min_ps(_mm_max_ps(ordered, neg_one), one);
                let scaled = _mm_mul_ps(clamped, scale);
                let lo = _mm_cvtps_pd(scaled);
                let hi = _mm_cvtps_pd(_mm_movehl_ps(scaled, scaled));
                let lo_r = _mm_add_pd(lo, _mm_or_pd(_mm_and_pd(lo, sign_mask), half));
                let hi_r = _mm_add_pd(hi, _mm_or_pd(_mm_and_pd(hi, sign_mask), half));
                _mm_unpacklo_epi64(_mm_cvttpd_epi32(lo_r), _mm_cvttpd_epi32(hi_r))
            }};
        }

        while pos < vectorized {
            let i0 = quantize4!(samples.as_ptr().add(pos));
            let i1 = quantize4!(samples.as_ptr().add(pos + 4));
            let packed = _mm_packs_epi32(i0, i1);
            _mm_storeu_si128(encoded.as_mut_ptr().add(pos * 2).cast(), packed);
            pos += 8;
        }
    }
    encode_pcm16_scalar(&samples[pos..count], &mut encoded[pos * 2..count * 2]);
}

/// The gain of `position` frames into a finish fade: unity at the start,
/// silence after `fade_frames`.
fn fade_gain(position: usize, fade_frames: usize) -> f32 {
    1.0 - (position as f32 / fade_frames as f32).min(1.0)
}

/// Rewrite the two RIFF length fields to describe what was actually written.
///
/// The header is written up front from the requested duration, so a render
/// that stops early leaves a file claiming more audio than it holds - players
/// read past the end and produce noise, or refuse the file outright. Patching
/// both lengths turns an interrupted bounce into a shorter, valid one.
fn finalise_partial_wav(
    writer: &mut BufWriter<File>,
    frames_written: usize,
    channels: u16,
    bytes_per_sample: u16,
) -> Result<(), String> {
    use std::io::{Seek, SeekFrom};

    let data_bytes = (frames_written as u64)
        .saturating_mul(u64::from(channels))
        .saturating_mul(u64::from(bytes_per_sample))
        .min(u64::from(u32::MAX) - 36) as u32;
    writer.flush().map_err(|error| error.to_string())?;
    let file = writer.get_mut();
    file.seek(SeekFrom::Start(4))
        .map_err(|error| error.to_string())?;
    file.write_all(&(36 + data_bytes).to_le_bytes())
        .map_err(|error| error.to_string())?;
    // 4 magic + 4 size + 8 "WAVEfmt " + 4 fmt size + 16 fmt + 4 "data".
    file.seek(SeekFrom::Start(40))
        .map_err(|error| error.to_string())?;
    file.write_all(&data_bytes.to_le_bytes())
        .map_err(|error| error.to_string())?;
    // Truncate rather than leave the frames beyond the header: a player that
    // trusts the file length instead of the chunk size would otherwise replay
    // whatever was already on disk.
    file.set_len(u64::from(data_bytes) + 44)
        .map_err(|error| error.to_string())?;
    file.flush().map_err(|error| error.to_string())
}

#[cfg(test)]
mod riff_limit_tests {
    use super::*;

    /// A frame count whose PCM byte count leaves the u64 range only when
    /// the RIFF header is added must meet the size refusal, before any file
    /// is created or the backend is asked to render.
    #[test]
    fn a_riff_size_that_overflows_only_with_its_header_is_refused() {
        let path = std::env::temp_dir().join("rustel-riff-never-created.wav");
        let _ = std::fs::remove_file(&path);
        struct Never;
        impl AudioBackend for Never {
            fn name(&self) -> &'static str {
                "never"
            }
            #[expect(
                clippy::panic_in_result_fn,
                reason = "this test double must panic when called"
            )]
            fn init(&mut self, _: u32) -> Result<(), String> {
                panic!("the size refusal must come before the backend runs")
            }
            fn reset(&mut self) {}
            fn note(&mut self, _: crate::OnsetEvent) {}
            fn prepare_note(&mut self, _: &crate::OnsetEvent) -> Result<(), String> {
                Ok(())
            }
            fn process_block(&mut self, _: &mut [f32], _: usize) {
                panic!("the size refusal must come before any processing")
            }
        }
        // PCM16: 2 bytes a sample, 2 channels - 4 bytes a frame. 2^62 - 1
        // frames need 2^64 - 4 bytes, which only overflows once the 36
        // header bytes are added.
        let error = write_wav_controlled(
            &path,
            &mut Never,
            48_000,
            (1_u64 << 62) as usize - 1,
            &[],
            RenderControl::default(),
            WavSampleFormat::Pcm16,
        )
        .expect_err("the overflowed RIFF size must be refused");
        assert!(
            error.contains("cannot address"),
            "the refusal names the size: {error}"
        );
        assert!(
            !path.exists(),
            "the refusal comes before any file is created"
        );
        let _ = std::fs::remove_file(&path);
    }
}

#[cfg(test)]
mod silence_stop_tests {
    use super::*;
    use crate::backend::AudioBackend;

    /// A backend that plays a tone for a while, rests, plays again, then stops
    /// for good - the shape of a set with a rest in the middle.
    struct Scripted {
        frame: usize,
        rate: u32,
        /// (from_secs, to_secs) spans that make sound.
        loud: Vec<(f64, f64)>,
    }

    impl AudioBackend for Scripted {
        fn name(&self) -> &'static str {
            "scripted-test"
        }
        fn init(&mut self, sample_rate: u32) -> Result<(), String> {
            self.rate = sample_rate;
            Ok(())
        }
        fn reset(&mut self) {
            self.frame = 0;
        }
        fn note(&mut self, _event: OnsetEvent) {}
        fn process_block(&mut self, out: &mut [f32], frames: usize) {
            for frame in 0..frames {
                let t = (self.frame + frame) as f64 / f64::from(self.rate);
                let playing = self.loud.iter().any(|(from, to)| t >= *from && t < *to);
                let value = if playing { 0.5 } else { 0.0 };
                out[frame * 2] = value;
                out[frame * 2 + 1] = value;
            }
            self.frame += frames;
        }
    }

    fn rendered_seconds(path: &std::path::Path, rate: u32) -> f64 {
        let bytes = std::fs::read(path).expect("read wav");
        let data = u32::from_le_bytes(bytes[40..44].try_into().expect("data size"));
        assert_eq!(
            data as usize,
            bytes.len() - 44,
            "header must describe the file it is in"
        );
        f64::from(data) / f64::from(rate * 4)
    }

    #[test]
    fn a_bounce_ends_where_the_music_does_not_where_the_clock_does() {
        let rate = 48_000;
        let dir = std::env::temp_dir().join(format!("rustel-silence-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("stop.wav");

        // Sound for 4 s, a 2 s rest, sound again for 4 s, then nothing.
        let mut backend = Scripted {
            frame: 0,
            rate,
            loud: vec![(0.0, 4.0), (6.0, 10.0)],
        };
        // A hold longer than the rest must carry through it to the real end.
        write_pcm16_wav_reporting(
            &path,
            &mut backend,
            rate,
            rate as usize * 60,
            &[],
            None,
            None,
            Some(SilenceStop {
                floor: 0.001,
                hold_frames: rate as usize * 3,
                after_frames: 0,
            }),
        )
        .expect("render");
        let seconds = rendered_seconds(&path, rate);
        assert!(
            (seconds - 10.0).abs() < 0.05,
            "should end at the last sound (10 s), got {seconds}"
        );

        // A hold shorter than the rest stops at the rest.
        backend.reset();
        write_pcm16_wav_reporting(
            &path,
            &mut backend,
            rate,
            rate as usize * 60,
            &[],
            None,
            None,
            Some(SilenceStop {
                floor: 0.001,
                hold_frames: rate as usize,
                after_frames: 0,
            }),
        )
        .expect("render");
        let seconds = rendered_seconds(&path, rate);
        assert!(
            (seconds - 4.0).abs() < 0.05,
            "a one-second hold should stop at the two-second rest, got {seconds}"
        );

        // A score that opens on silence must not end before it begins.
        let mut late = Scripted {
            frame: 0,
            rate,
            loud: vec![(3.0, 5.0)],
        };
        write_pcm16_wav_reporting(
            &path,
            &mut late,
            rate,
            rate as usize * 30,
            &[],
            None,
            None,
            Some(SilenceStop {
                floor: 0.001,
                hold_frames: rate as usize,
                after_frames: 0,
            }),
        )
        .expect("render");
        let seconds = rendered_seconds(&path, rate);
        assert!(
            (seconds - 5.0).abs() < 0.05,
            "leading silence must not end the bounce, got {seconds}"
        );

        // A length with a tail: the two-second rest inside the eight
        // seconds asked for is the music's own and never ends the bounce,
        // however short the hold; the silence after the last sound does.
        backend.reset();
        write_pcm16_wav_reporting(
            &path,
            &mut backend,
            rate,
            rate as usize * 60,
            &[],
            None,
            None,
            Some(SilenceStop {
                floor: 0.001,
                hold_frames: rate as usize,
                after_frames: rate as usize * 8,
            }),
        )
        .expect("render");
        let seconds = rendered_seconds(&path, rate);
        assert!(
            (seconds - 10.0).abs() < 0.05,
            "a rest inside the length is not the end; the tail after it is, got {seconds}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod finish_tests {
    use super::*;

    #[test]
    fn finishing_early_fades_a_tenth_of_a_second_and_keeps_the_file() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = std::env::temp_dir().join(format!("rustel-finish-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("early.wav");
        let mut backend = crate::ScalarBackend::new();
        let finish = AtomicBool::new(false);
        let mut ticks = 0usize;
        let mut observer = |tick: RenderTick<'_>| {
            ticks += 1;
            assert_eq!(tick.frames_total, 48_000);
            if tick.frames_written >= 12_000 {
                finish.store(true, Ordering::Relaxed);
            }
        };
        let bytes = write_pcm16_wav_controlled(
            &path,
            &mut backend,
            48_000,
            48_000,
            &[],
            RenderControl {
                observer: Some(&mut observer),
                cancelled: None,
                finish: Some(&finish),
                stop_when_silent: None,
                limiter: None,
                fader: None,
            },
        )
        .unwrap();
        // Asked to finish at 12 000 frames (plus the block that saw it), it
        // fades for 4 800 more and stops: well short of the second asked for.
        let frames = bytes / 4;
        assert!((12_000..12_000 + 4_800 + 256).contains(&frames), "{frames}");
        assert!(ticks > 90, "{ticks} blocks observed");
        let file = std::fs::read(&path).unwrap();
        assert_eq!(file.len(), 44 + bytes, "header patched to what is there");
        assert_eq!(
            u32::from_le_bytes(file[40..44].try_into().unwrap()) as usize,
            bytes
        );

        // A flag raised in the last block of the pre-roll leaves no file, and
        // so does a finish raised in the first block of the file.
        std::fs::remove_file(&path).unwrap();
        let raised = AtomicBool::new(false);
        let error = write_pcm16_wav_controlled(
            &path,
            &mut Raising(&raised, 128),
            48_000,
            48_000,
            &[],
            RenderControl {
                cancelled: Some(&raised),
                ..RenderControl::default()
            },
        )
        .unwrap_err();
        assert_eq!(error, RENDER_CANCELLED);
        assert!(!path.exists());
        for preroll in [128, 0] {
            let raised = AtomicBool::new(false);
            let error = write_wav_controlled(
                &path,
                &mut Raising(&raised, preroll),
                48_000,
                48_000,
                &[],
                RenderControl {
                    finish: Some(&raised),
                    ..RenderControl::default()
                },
                WavSampleFormat::Float32,
            )
            .unwrap_err();
            assert_eq!(error, RENDER_ENDED_BEFORE_AUDIO, "pre-roll {preroll}");
            assert!(!path.exists(), "pre-roll {preroll}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A backend with a pre-roll of one block that plays 0.5. Each block
    /// raises the flag, so the flag rises in the last block of the
    /// pre-roll.
    /// Raises its flag in every block, after a pre-roll of this many frames.
    struct Raising<'a>(&'a std::sync::atomic::AtomicBool, usize);

    impl AudioBackend for Raising<'_> {
        fn name(&self) -> &'static str {
            "raising-test"
        }
        fn init(&mut self, _: u32) -> Result<(), String> {
            Ok(())
        }
        fn reset(&mut self) {}
        fn note(&mut self, _: OnsetEvent) {}
        fn process_block(&mut self, out: &mut [f32], _: usize) {
            out.fill(0.5);
            self.0.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        fn preroll_frames(&self) -> usize {
            self.1
        }
    }
}

#[cfg(test)]
mod export_limiter_tests {
    use super::*;

    struct Signal {
        pcm: Vec<f32>,
        frames: usize,
        preroll: usize,
    }

    impl AudioBackend for Signal {
        fn name(&self) -> &'static str {
            "export-limiter-test"
        }
        fn init(&mut self, _: u32) -> Result<(), String> {
            Ok(())
        }
        fn reset(&mut self) {
            self.frames = 0;
        }
        fn note(&mut self, _: OnsetEvent) {}
        /// Loud past the end of the signal: a frame kept from there shows.
        fn process_block(&mut self, out: &mut [f32], frames: usize) {
            let rest = &self.pcm[(self.frames * 2).min(self.pcm.len())..];
            let count = rest.len().min(out.len());
            out[..count].copy_from_slice(&rest[..count]);
            out[count..].fill(0.9);
            self.frames += frames;
        }
        fn preroll_frames(&self) -> usize {
            self.preroll
        }
    }

    /// With a pre-roll of 256 frames the backend renders 256 frames more,
    /// and the file and the observer hold the frames after them.
    #[test]
    fn limiting_preserves_the_first_and_last_frames_and_the_requested_length() {
        let dir =
            std::env::temp_dir().join(format!("rustel-export-latency-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bounce.wav");
        for (character, preroll) in crate::LimiterCharacter::ALL
            .into_iter()
            .flat_map(|character| [(character, 0), (character, 256)])
        {
            for frames in [0, 1, 17, 127, 128, 129, 1001] {
                let expected: Vec<f32> = (0..frames * 2)
                    .map(|n| (n % 23 + 1) as f32 / 1000.0)
                    .collect();
                let mut pcm = vec![-0.5; preroll * 2];
                pcm.extend_from_slice(&expected);
                let mut backend = Signal {
                    pcm,
                    frames: 0,
                    preroll,
                };
                let mut observed = Vec::new();
                let mut observe = |tick: RenderTick<'_>| observed.extend_from_slice(tick.block);
                let bytes = write_wav_controlled(
                    &path,
                    &mut backend,
                    48_000,
                    frames,
                    &[],
                    RenderControl {
                        observer: Some(&mut observe),
                        limiter: Some(RenderLimiter {
                            settings: crate::LimiterSettings {
                                threshold_db: -12.0,
                                character,
                            },
                            makeup: false,
                        }),
                        ..RenderControl::default()
                    },
                    WavSampleFormat::Float32,
                )
                .unwrap();
                assert_eq!(
                    backend.frames,
                    (frames + preroll).next_multiple_of(BLOCK),
                    "whole blocks, and none past the end"
                );
                assert_eq!(bytes, frames * 8);
                let wav = std::fs::read(&path).unwrap();
                assert_eq!(wav.len(), 44 + bytes);
                let actual: Vec<f32> = wav[44..]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|sample| f32::from_le_bytes(*sample))
                    .collect();
                assert_eq!(
                    actual, expected,
                    "{character:?}, {frames} frames, pre-roll {preroll}"
                );
                assert_eq!(observed, actual, "the scope sees what is written");
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A fader move lands on its file frame, after a pre-roll too.
    #[test]
    fn a_fader_step_lands_on_its_file_frame_after_a_preroll() {
        let dir = std::env::temp_dir().join(format!("rustel-export-fader-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bounce.wav");
        let (preroll, frames) = (256, 1_000);
        let mut backend = Signal {
            pcm: vec![0.5; (preroll + frames) * 2],
            frames: 0,
            preroll,
        };
        write_wav_controlled(
            &path,
            &mut backend,
            48_000,
            frames,
            &[],
            RenderControl {
                fader: Some(&[(500, 0.0)]),
                ..RenderControl::default()
            },
            WavSampleFormat::Float32,
        )
        .unwrap();
        let wav = std::fs::read(&path).unwrap();
        let left = |frame: usize| {
            let at = 44 + frame * 8;
            f32::from_le_bytes(wav[at..at + 4].try_into().unwrap())
        };
        assert_eq!(left(499), 0.5, "before the step");
        assert_eq!(left(500), 0.0, "from the step on");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod scheduler_lookahead_tests {
    use super::*;

    #[derive(Default)]
    struct AdmissionProbe {
        frame: usize,
        admissions: Vec<(u64, usize)>,
        preroll: usize,
    }

    impl crate::AudioBackend for AdmissionProbe {
        fn name(&self) -> &'static str {
            "admission-probe"
        }

        fn init(&mut self, _sample_rate: u32) -> Result<(), String> {
            Ok(())
        }

        fn reset(&mut self) {
            self.frame = 0;
            self.admissions.clear();
        }

        fn note(&mut self, event: OnsetEvent) {
            self.admissions.push((event.onset_frame, self.frame));
        }

        /// Each block holds its first frame, so 2 renders with the same
        /// blocks give the same samples.
        fn process_block(&mut self, out: &mut [f32], frames: usize) {
            out.fill(self.frame as f32);
            self.frame += frames;
        }

        fn preroll_frames(&self) -> usize {
            self.preroll
        }
    }

    /// With a pre-roll of 256 frames, an event 256 frames later is admitted
    /// one lead early too: the admission counts in the frames of the backend.
    /// The pre-roll admits an event on its first frame before that frame.
    #[test]
    fn streamed_renders_admit_events_at_least_one_scheduler_lead_early() {
        const SAMPLE_RATE: u32 = 48_000;
        let dir =
            std::env::temp_dir().join(format!("rustel-render-lookahead-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("probe.wav");
        for preroll in [0, 256] {
            let onset = u64::from(SAMPLE_RATE) + preroll as u64;
            let first = OnsetEvent::new(0, 440.0, 1.0, 0.1);
            let event = OnsetEvent::new(onset, 440.0, 1.0, 0.1);
            let mut backend = AdmissionProbe {
                preroll,
                ..AdmissionProbe::default()
            };

            write_pcm16_wav(
                &path,
                &mut backend,
                SAMPLE_RATE,
                SAMPLE_RATE as usize + 128,
                &[first, event],
            )
            .expect("render");

            assert_eq!(backend.admissions.len(), 2);
            assert_eq!(backend.admissions[0], (0, 0));
            let (_, admitted_at) = backend.admissions[1];
            assert!(
                admitted_at + SAMPLE_RATE as usize / 10 <= onset as usize,
                "event at {onset} was admitted at {admitted_at}, less than 100 ms early"
            );
        }
        let _ = std::fs::remove_dir_all(dir);

        // The in-memory render reads its stop before each block. A stop
        // that turns true at its third read ends the render after 2 blocks.
        let events = || {
            [
                OnsetEvent::new(0, 440.0, 1.0, 0.1),
                OnsetEvent::new(u64::from(SAMPLE_RATE), 440.0, 1.0, 0.1),
            ]
        };
        let mut stopped = AdmissionProbe::default();
        let reads = std::cell::Cell::new(0);
        let rendered = render_pcm_events_until(
            &mut stopped,
            SAMPLE_RATE,
            SAMPLE_RATE as usize,
            events(),
            || {
                reads.set(reads.get() + 1);
                reads.get() >= 3
            },
        );
        assert_eq!(
            rendered.err().as_deref(),
            Some(RENDER_CANCELLED),
            "a stop ends the render"
        );
        assert_eq!(stopped.frame, 256);
        // A stop that never turns true renders the blocks of
        // render_pcm_events.
        let mut plain = AdmissionProbe::default();
        let expected = render_pcm_events(&mut plain, SAMPLE_RATE, SAMPLE_RATE as usize, events())
            .expect("render");
        let mut until = AdmissionProbe::default();
        let actual = render_pcm_events_until(
            &mut until,
            SAMPLE_RATE,
            SAMPLE_RATE as usize,
            events(),
            || false,
        )
        .expect("render");
        assert_eq!(actual, expected);
        assert_eq!(until.frame, plain.frame);
        assert_eq!(until.admissions, plain.admissions);
    }
}

#[cfg(test)]
mod stems_tests {
    use super::*;
    use crate::backend::{OnsetEvent, OscillatorControls};
    use crate::scalar::ScalarBackend;

    fn note(onset_frame: u64, freq_hz: f32, orbit: u8) -> OnsetEvent {
        OnsetEvent::new(onset_frame, freq_hz, 0.5, 0.3).with_controls(OscillatorControls {
            orbit,
            ..Default::default()
        })
    }

    /// Read the float samples of a WAV this module wrote: a fixed 44 byte
    /// header, then the data chunk.
    fn float_wav(path: &std::path::Path) -> Vec<f32> {
        let bytes = std::fs::read(path).expect("read wav");
        let data = u32::from_le_bytes(bytes[40..44].try_into().expect("data size")) as usize;
        assert_eq!(
            data,
            bytes.len() - 44,
            "header must describe the file it is in"
        );
        bytes[44..]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect()
    }

    fn bounce(path: &std::path::Path) -> Result<usize, String> {
        bounce_with(path, RenderControl::default())
    }

    fn bounce_with(
        path: &std::path::Path,
        control: RenderControl<'_, '_>,
    ) -> Result<usize, String> {
        bounce_after(path, control, 0, None)
    }

    /// A bounce with `preroll` frames before its file, and each note that
    /// much later. An `early` note plays in the pre-roll.
    fn bounce_after(
        path: &std::path::Path,
        control: RenderControl<'_, '_>,
        preroll: u64,
        early: Option<OnsetEvent>,
    ) -> Result<usize, String> {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        let mut backend = ScalarBackend::prepared(48_000, 16).expect("backend");
        backend.capture_stems();
        backend.set_preroll(preroll);
        let notes = [note(preroll, 220.0, 0), note(preroll, 330.0, 1)];
        write_stems_wav_events_controlled(
            path,
            &mut backend,
            48_000,
            48_000 / 2,
            early.into_iter().chain(notes),
            control,
            WavSampleFormat::Float32,
        )
    }

    /// The room plays up to the last frame of a render that ends inside a
    /// block, as a longer render plays it there. The last frames were once
    /// dry, in the file, in its stem and in memory.
    #[test]
    fn a_render_that_ends_inside_a_block_keeps_its_room() {
        let dir = std::env::temp_dir().join(format!("rustel-room-end-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let hit = || {
            OnsetEvent::new(0, 440.0, 0.5, 0.01).with_controls(OscillatorControls {
                orbit: 0,
                reverb: Some(crate::ReverbControls {
                    wet: 1.0,
                    size_secs: 1.0,
                    fade_secs: 0.1,
                    lp_start_hz: 15_000.0,
                    lp_end_hz: 1_000.0,
                    ir: None,
                }),
                ..Default::default()
            })
        };
        let render = |frames: usize| {
            let mut backend = ScalarBackend::prepared(48_000, 16).expect("backend");
            backend.capture_stems();
            let memory = render_pcm_events(&mut backend, 48_000, frames, [hit()]).expect("render");
            let path = dir.join(frames.to_string()).join("bounce.wav");
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            write_stems_wav_events_controlled(
                &path,
                &mut backend,
                48_000,
                frames,
                [hit()],
                RenderControl::default(),
                WavSampleFormat::Float32,
            )
            .expect("stems bounce");
            let files =
                ["main.wav", "0.wav"].map(|file| float_wav(&stems_folder(&path).join(file)));
            (memory, files)
        };
        let end = 40 * BLOCK + 55;
        let (memory, files) = render(end);
        let (longer, longer_files) = render(41 * BLOCK);
        assert!(memory[40 * BLOCK * 2..].iter().any(|sample| *sample != 0.0));
        assert!(memory == longer[..end * 2], "in memory");
        for (file, longer) in files.iter().zip(&longer_files) {
            assert!(*file == longer[..end * 2], "in a file");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The stems are tapped before the limiter, so a limiter on the main
    /// file leaves them as they were: on the main's frames, from the first.
    #[test]
    fn a_limiter_on_the_main_moves_no_stem() {
        let dir = std::env::temp_dir().join(format!("rustel-stems-limiter-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let plain = dir.join("plain").join("bounce.wav");
        let limited = dir.join("limited").join("bounce.wav");

        bounce(&plain).expect("plain bounce");
        bounce_with(
            &limited,
            RenderControl {
                limiter: Some(RenderLimiter {
                    settings: crate::LimiterSettings {
                        threshold_db: -12.0,
                        character: crate::LimiterCharacter::Transparent,
                    },
                    makeup: false,
                }),
                ..RenderControl::default()
            },
        )
        .expect("limited bounce");

        for stem in ["0.wav", "1.wav"] {
            let plain = float_wav(&stems_folder(&plain).join(stem));
            assert!(plain.iter().any(|sample| *sample != 0.0), "{stem} sounds");
            assert_eq!(
                plain,
                float_wav(&stems_folder(&limited).join(stem)),
                "{stem} moved under the limiter"
            );
        }

        // A pre-roll of 256 frames, with each note 256 frames later, gives
        // the same files. A note on orbit 2 that ends in a pre-roll of 4 096
        // frames leaves no stem, so the folder has no 2.wav.
        let shifted = dir.join("shifted").join("bounce.wav");
        bounce_after(&shifted, RenderControl::default(), 256, None).expect("shifted bounce");
        let early = dir.join("early").join("bounce.wav");
        let short = OnsetEvent::new(0, 440.0, 0.5, 0.01).with_controls(OscillatorControls {
            orbit: 2,
            ..Default::default()
        });
        bounce_after(&early, RenderControl::default(), 4_096, Some(short)).expect("early bounce");
        for file in ["main.wav", "0.wav", "1.wav"] {
            let plain = float_wav(&stems_folder(&plain).join(file));
            for bounce in [&shifted, &early] {
                let moved = float_wav(&stems_folder(bounce).join(file));
                assert!(moved == plain, "{file} of {}", bounce.display());
            }
        }
        assert!(!stems_folder(&early).join("2.wav").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The taps hold each orbit's exact contribution to the main mix, added
    /// in orbit order, so the stems sum back to the unmastered main frame
    /// for frame.
    #[test]
    fn the_stems_sum_to_the_unmastered_main_and_only_sounders_get_files() {
        let dir = std::env::temp_dir().join(format!("rustel-stems-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("bounce.wav");

        bounce(&path).expect("stems bounce");

        let folder = stems_folder(&path);
        let mut files: Vec<String> = std::fs::read_dir(&folder)
            .expect("stems folder")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        files.sort();
        assert_eq!(files, ["0.wav", "1.wav", "main.wav"]);
        let main = float_wav(&folder.join("main.wav"));
        let first = float_wav(&folder.join("0.wav"));
        let second = float_wav(&folder.join("1.wav"));
        assert_eq!(main.len(), 48_000);
        assert_eq!(main.len(), first.len());
        assert_eq!(main.len(), second.len());
        for index in 0..main.len() {
            assert_eq!(
                main[index],
                first[index] + second[index],
                "frame {index} must be the sum of its stems"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An instrument that plays 0.125 times its plugin number.
    struct Level(crate::InsertKey);

    impl crate::OrbitInsert for Level {
        fn key(&self) -> crate::InsertKey {
            self.0
        }

        fn set_param(&mut self, _: crate::InsertParam, _: u32) {}

        fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
            let level = 0.125 * self.0.plugin as f32;
            left.fill(level);
            right.fill(level);
        }
    }

    /// An instrument swap splits a block. Each part of the block taps its
    /// own frames, so the stems still sum to the main frame for frame.
    #[test]
    fn an_instrument_swap_inside_a_block_keeps_each_stem_on_its_frames() {
        let dir = std::env::temp_dir().join(format!("rustel-stems-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("bounce.wav");
        let mut backend = ScalarBackend::prepared(48_000, 16).expect("backend");
        backend.render_offline();
        backend.set_insert_provider(std::sync::Arc::new(|key, _, _| {
            Some(Box::new(Level(key)) as Box<dyn crate::OrbitInsert>)
        }));
        backend.capture_stems();
        let swap = |frame, plugin| {
            OnsetEvent::new(frame, 440.0, 1.0, 0.02).with_controls(OscillatorControls {
                orbit: 0,
                instrument: Some(crate::InsertControls::new(crate::InsertKey {
                    plugin,
                    preset: 0,
                })),
                ..Default::default()
            })
        };
        write_stems_wav_events_controlled(
            &path,
            &mut backend,
            48_000,
            1024,
            vec![swap(0, 1), note(0, 330.0, 1), swap(50, 2)],
            RenderControl::default(),
            WavSampleFormat::Float32,
        )
        .expect("stems bounce");

        let folder = stems_folder(&path);
        let main = float_wav(&folder.join("main.wav"));
        let first = float_wav(&folder.join("0.wav"));
        let second = float_wav(&folder.join("1.wav"));
        assert_eq!(main.len(), 1024 * 2);
        for index in 0..main.len() {
            assert_eq!(
                main[index],
                first[index] + second[index],
                "frame {index} must be the sum of its stems"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_existing_stems_folder_is_refused() {
        let dir = std::env::temp_dir().join(format!("rustel-stems-taken-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("bounce.wav");
        std::fs::create_dir_all(stems_folder(&path)).expect("existing folder");

        let error = bounce(&path).expect_err("the taken folder must be refused");
        assert!(
            error.contains("already exists"),
            "the refusal names the folder: {error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_backend_without_taps_cannot_render_stems() {
        let dir = std::env::temp_dir().join(format!("rustel-stems-no-taps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("bounce.wav");
        let mut backend = ScalarBackend::prepared(48_000, 16).expect("backend");

        let error = write_stems_wav_events_controlled(
            &path,
            &mut backend,
            48_000,
            1024,
            std::iter::empty(),
            RenderControl::default(),
            WavSampleFormat::Pcm16,
        )
        .expect_err("a backend without taps must be refused");
        assert!(
            error.contains("keeps no orbit taps"),
            "the refusal names the reason: {error}"
        );
        assert!(
            !path.exists() && !stems_folder(&path).exists(),
            "the refusal leaves nothing behind"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pcm16_encoder_matches_f32_round_across_edge_values() {
        let mut samples = vec![
            0.0f32,
            -0.0,
            1.0,
            -1.0,
            2.5,
            -2.5,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
            0.5 / 32767.0,
            -0.5 / 32767.0,
            f32::from_bits((0.5_f32 / 32767.0).to_bits() - 1),
            -f32::from_bits((0.5_f32 / 32767.0).to_bits() - 1),
            0.33333334,
            -0.7777778,
            0.99998,
            -0.99998,
            0.000015,
            -0.000015,
        ];
        // Non-zero half-ties and 1-ULP neighbors above/below `k + 0.5`.
        for k in [1u32, 2, 17, 1024, 16_384, 32_766] {
            let half = (k as f32 + 0.5) / 32767.0;
            let below = f32::from_bits(half.to_bits() - 1);
            let above = f32::from_bits(half.to_bits() + 1);
            samples.extend_from_slice(&[half, -half, below, -below, above, -above]);
        }

        // Exercise empty, odd, unaligned, and multi-vector lengths on both paths.
        for start in 0..=3 {
            for len in 0..=(samples.len() - start).min(24) {
                let slice = &samples[start..start + len];
                let mut got_dispatch = vec![0u8; len * 2];
                let mut got_scalar = vec![0u8; len * 2];
                encode_samples(slice, &mut got_dispatch, WavSampleFormat::Pcm16);
                encode_pcm16_scalar(slice, &mut got_scalar);
                assert_eq!(got_dispatch, got_scalar, "start={start} len={len}");
                let (pairs, _) = got_dispatch.as_chunks::<2>();
                for (i, (&s, &pair)) in slice.iter().zip(pairs).enumerate() {
                    let want = (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16;
                    let actual = i16::from_le_bytes(pair);
                    assert_eq!(actual, want, "start={start} len={len} sample[{i}]={s:?}");
                }
            }
        }
        // Full slice check covering every constructed sample.
        let mut got_dispatch = vec![0u8; samples.len() * 2];
        let mut got_scalar = vec![0u8; samples.len() * 2];
        encode_samples(&samples, &mut got_dispatch, WavSampleFormat::Pcm16);
        encode_pcm16_scalar(&samples, &mut got_scalar);
        assert_eq!(got_dispatch, got_scalar);
    }
}
