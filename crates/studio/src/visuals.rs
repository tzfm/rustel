//! Cell-native visual feedback for the terminal studio.
//!
//! Renderers write directly into Ratatui's buffer.  There are no child
//! terminals, progress bars, floating windows or subprocesses hidden behind
//! these views: the piano roll and scope are part of the same frame as the
//! source editor.
//!
//! Piano-roll notes use a block grid. Scopes, spectrum bars, spirals and
//! pitch wheels use a Braille grid for finer movement within each cell. Colour
//! and shape come from the active [`Theme`] and from the option object the
//! score wrote inside its `_visual(...)` call.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::time::Instant;

use ratatui::style::Color;

use rustel_runtime::ui_analysis::{UI_SPECTRUM_BINS, UiAudioAnalysisFrame, UiAudioAnalysisSet};
use rustel_runtime::ui_events::{
    UiAudioMetadata, UiEventBatch, UiEventValidationError, UiLayout, UiLayoutEnvelope,
    UiScheduledEvent, UiTraceBatchRequest, UiVisual,
};
#[cfg(feature = "video")]
use rustel_runtime::video::VideoThumbnails;

use super::engine::StudioSnapshot;
use super::theme::{Theme, VisualOptions, hsv, luminance, mix, parse_color, true_rgb, wash};

const MAX_TIMELINE_EVENTS: usize = 2_048;
const HISTORY_SECONDS: f64 = 8.0;

#[derive(Clone, Debug)]
struct ClockAnchor {
    generation: u64,
    wall: Instant,
    device_time: f64,
    cycle: f64,
    cps: f64,
}

impl ClockAnchor {
    fn at(&self, wall: Instant) -> (f64, f64) {
        let elapsed = wall.saturating_duration_since(self.wall).as_secs_f64();
        (self.device_time + elapsed, self.cycle + elapsed * self.cps)
    }
}

/// One event on the visual timeline with its effective duration in cycles.
#[derive(Clone, Debug)]
struct TimelineEvent {
    event: UiScheduledEvent,
    /// Effective duration in cycles (`duration` and `clip`/`legato`),
    /// captured with the batch's tempo so later tempo changes do not rescale
    /// bars already on screen.
    duration_cycles: f64,
}

impl TimelineEvent {
    fn new(event: UiScheduledEvent, cps: f64) -> Self {
        let duration_cycles = if event.duration_seconds.is_finite()
            && event.duration_seconds >= 0.0
            && cps.is_finite()
            && cps > 0.0
        {
            event.duration_seconds * cps
        } else {
            f64::NAN
        };
        Self {
            event,
            duration_cycles,
        }
    }
}

/// Revision-gated visual state owned entirely by the UI thread.
#[derive(Debug, Default)]
pub struct VisualState {
    layout: Option<UiLayout>,
    /// The text of the score of `layout`, when the studio knows it: see
    /// [`Self::install_layout_of`].
    layout_source: Option<std::sync::Arc<str>>,
    running: bool,
    events: VecDeque<TimelineEvent>,
    onset_ids: HashSet<u64>,
    /// What the engine has looked ahead to but not queued yet: the notes a
    /// painter shows coming, replaced wholesale by every preview batch and
    /// retired one by one as the real traces arrive. Never a source
    /// highlight, never "sounding".
    previews: Vec<TimelineEvent>,
    /// The identities of the real events on the timeline, so a preview of
    /// an onset that has since really been queued is not drawn twice.
    real_keys: HashSet<OnsetKey>,
    clock: Option<ClockAnchor>,
    /// When playback stopped, while it is stopped: the clock holds there
    /// so the picture stays where it was.
    frozen_at: Option<Instant>,
    audio: Option<UiAudioAnalysisFrame>,
    /// The mix's newest frames as left and right, oldest first; empty
    /// until the device gives a stereo picture.
    sides: Vec<(f32, f32)>,
    visual_audio: BTreeMap<u8, UiAudioAnalysisFrame>,
    /// The audition tap's latest frame. The browser's, not the score's:
    /// it lands whatever generation or state the score is in, so the
    /// preview scope works on a stopped set too.
    audition_audio: Option<UiAudioAnalysisFrame>,
    /// The video clips the layout's painters name, keyed by the sound the
    /// score spells. A clip is asked for until it lands here with a strip
    /// or a reason it has none.
    #[cfg(feature = "video")]
    videos: BTreeMap<String, VideoEntry>,
    /// The frame each video painter drew last, by its slot. It stays on
    /// screen while the painter has nothing newer to draw: between an
    /// edit and the new score's first events, while its clip is asked
    /// for again, and when the set stops. Kept by the draw, which sees the
    /// state only through a shared borrow.
    #[cfg(feature = "video")]
    held_videos: std::cell::RefCell<BTreeMap<Option<u8>, HeldFrame>>,
    /// The place each named feed showed last, for the dock's widget and
    /// the detached window to hold the same way.
    #[cfg(feature = "video")]
    held_feeds: std::cell::RefCell<BTreeMap<String, f64>>,
    /// The spectrogram's memory: one column per audio frame, per tap
    /// (`None` is the master), newest last. strudel.cc's spectrum scrolls
    /// the last frames across the canvas; a terminal keeps them here.
    spectrograms: BTreeMap<Option<u8>, VecDeque<[f32; SPECTROGRAM_BANDS]>>,
    /// The analyser's memory per tap: each band's level after its decay,
    /// and the peak it is holding. Updated per audio frame, not per draw,
    /// so the fall is the same speed on every terminal.
    analysers: BTreeMap<Option<u8>, AnalyserBands>,
    /// The sample rate of the frames, for the analyser's frequency marks.
    audio_sample_rate: u32,
    audio_sequence: u64,
    dropped: u64,
}

/// How many times a video painter asks the library for a clip before it
/// says the picture never arrived. A clip downloads and decodes behind
/// its sound, so a first play can outlast a few polls.
#[cfg(feature = "video")]
const VIDEO_ASK_LIMIT: u8 = 100;

/// One named clip's picture, as a painter finds it.
#[cfg(feature = "video")]
#[derive(Clone, Debug)]
pub enum VideoEntry {
    /// Asked this many times; the library has no strip and no refusal yet.
    Asking(u8),
    /// The decoded strip.
    Ready(std::sync::Arc<VideoThumbnails>),
    /// Why there is no strip.
    Failed(String),
    /// A sound with no picture, which no painter shows or lists.
    NotVideo,
    /// A bank the note picks from, with its keys as MIDI numbers. No
    /// painter shows or lists it: each key is a clip of its own.
    ByNote(Vec<f64>),
}

/// Which events the video painters show.
#[cfg(feature = "video")]
#[derive(Clone, Copy, Debug)]
enum VideoLanes {
    /// The lanes whose events carry these painter bits.
    Tagged(u64),
    /// Every event: a painter of the whole stack is there.
    Every,
}

#[cfg(feature = "video")]
impl VideoLanes {
    fn holds(self, event: &UiScheduledEvent) -> bool {
        match self {
            Self::Tagged(bits) => event.ui_visuals & bits != 0,
            Self::Every => true,
        }
    }
}

/// The frame a video painter drew last: its clip and the place in it.
#[cfg(feature = "video")]
#[derive(Clone, Debug)]
struct HeldFrame {
    name: String,
    strip: std::sync::Arc<VideoThumbnails>,
    position: f32,
}

#[cfg(feature = "video")]
impl PartialEq for VideoEntry {
    fn eq(&self, other: &Self) -> bool {
        use std::sync::Arc;
        match (self, other) {
            (Self::Asking(asks), Self::Asking(other_asks)) => asks == other_asks,
            (Self::Ready(strip), Self::Ready(other_strip)) => Arc::ptr_eq(strip, other_strip),
            (Self::Failed(message), Self::Failed(other)) => message == other,
            (Self::NotVideo, Self::NotVideo) => true,
            (Self::ByNote(keys), Self::ByNote(other_keys)) => keys == other_keys,
            _ => false,
        }
    }
}

/// The sound an event's chain carries, as the voice looks it up: the
/// `s:name` token with the `bank:` prefix. A name with a space in it stops
/// at the space, the way the chain text does. The painter then says no
/// clip answered to it.
#[cfg(feature = "video")]
fn event_sound(event: &UiScheduledEvent) -> Option<String> {
    let value = event.value.as_deref()?;
    let token = |wanted: &str| {
        value.split_whitespace().find_map(|token| {
            let (key, spelled) = token.split_once(':')?;
            (key == wanted).then_some(spelled)
        })
    };
    let sound = token("s")?;
    Some(match token("bank") {
        Some(bank) if !sound.is_empty() => rustel_voice::banked_name(bank, sound),
        _ => sound.to_owned(),
    })
}

/// The clip an event's sound names: [`event_sound`] with the `n:` pick
/// the same sound resolves with, spelled the way the library spells a
/// numbered variant.
#[cfg(feature = "video")]
fn event_clip_name(event: &UiScheduledEvent) -> Option<String> {
    let sound = event_sound(event)?;
    // The pick the voice plays: `n(2)` in a bank of files is the third
    // one, the same as spelling `name:2`.
    if let Some(pick) = event_chain_number(event, "n")
        && pick.fract() == 0.0
    {
        return Some(format!("{sound}:{}", pick as i64));
    }
    Some(sound)
}

/// The note a sample voice picks its file by: the pitch the score wrote,
/// else the voice's default for the sound. The trace carries that pitch
/// as an `f32` frequency. A thousandth of a semitone gives the note back
/// as written, so a note halfway between two keys picks the key the voice
/// picks.
#[cfg(feature = "video")]
fn event_sample_midi(event: &UiScheduledEvent) -> f64 {
    match event.frequency_hz {
        Some(hertz) => {
            let midi = 69.0 + 12.0 * (f64::from(hertz) / 440.0).log2();
            (midi * 1000.0).round() / 1000.0
        }
        None => rustel_voice::sample_default_midi(event_sound(event).as_deref().unwrap_or("")),
    }
}

/// One `key:number` link of an event's chain, as the number the control
/// holds.
#[cfg(feature = "video")]
fn event_chain_number(event: &UiScheduledEvent, key: &str) -> Option<f64> {
    event
        .value
        .as_deref()?
        .split_whitespace()
        .find_map(|token| {
            let (spelled_key, value) = token.split_once(':')?;
            (spelled_key == key)
                .then(|| value.parse::<f64>().ok())
                .flatten()
                .filter(|number| number.is_finite())
        })
}

/// Where a clip's sound is inside it, in seconds, on a clip `duration`
/// long: the walk the voice resolved for the event, from where it starts
/// at the rate it plays, wrapped in its loop or held where its slice or
/// the clip ends, and counted from the clip's end when reversed. The
/// scalar render walks a sample voice the same way. An event no voice
/// took, such as a preview, walks the clip from its start at one second
/// a second.
#[cfg(feature = "video")]
fn clip_position(event: &UiScheduledEvent, now: f64, duration: f64) -> f64 {
    let walk = event.sample.unwrap_or(rustel_scheduler::TraceSampleWalk {
        rate: 1.0,
        begin: 0.0,
        end: None,
        reversed: false,
        loop_secs: None,
        nudge_secs: 0.0,
    });
    let elapsed = if now.is_finite() {
        (now - event.target_time - f64::from(walk.nudge_secs)).max(0.0)
    } else {
        0.0
    };
    let walked = f64::from(walk.begin) * duration + elapsed * f64::from(walk.rate);
    let walked = match walk.loop_secs {
        Some((start, end)) if end > start => {
            let (start, end) = (f64::from(start), f64::from(end));
            if walked >= end {
                start + (walked - end).rem_euclid(end - start)
            } else {
                walked
            }
        }
        Some(_) => walked,
        None => walked.min(f64::from(walk.end.unwrap_or(1.0)) * duration),
    }
    .clamp(0.0, duration);
    if walk.reversed {
        duration - walked
    } else {
        walked
    }
}

/// The bit the display sets on a preview's onset id, so a preview is told
/// from a real event wherever one is looked at. The scheduler's ids count
/// up from zero and never reach it.
const PREVIEW_ONSET_FLAG: u64 = 1 << 63;

/// Whether an event on the timeline is a preview rather than a trace of
/// something queued to sound.
fn is_preview(event: &UiScheduledEvent) -> bool {
    event.onset_id & PREVIEW_ONSET_FLAG != 0
}

/// What makes an onset the same onset whether it arrived as a preview or,
/// later, as the real trace: its span, its value and where it was written.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct OnsetKey {
    whole_begin: String,
    whole_end: String,
    value: Option<String>,
    context: Vec<(usize, usize)>,
    score_part: Option<u64>,
}

impl OnsetKey {
    fn of(event: &UiScheduledEvent) -> Self {
        Self {
            whole_begin: event.whole_begin.clone(),
            whole_end: event.whole_end.clone(),
            value: event.value.clone(),
            context: event.context.clone(),
            score_part: event.score_part,
        }
    }
}

/// Rows of frequency a spectrogram column carries, log-spaced from the
/// lowest bin to Nyquist the way strudel.cc's canvas places them.
pub const SPECTROGRAM_BANDS: usize = 64;
/// Columns kept per tap: enough audio frames to fill the widest pane at
/// one column a frame.
const SPECTROGRAM_COLUMNS: usize = 1024;

/// How far a band falls between audio frames once the sound has gone,
/// in dB - a bar drops from the top to nothing in about a second and a
/// half at the studio's thirty frames a second.
const ANALYSER_DECAY_DB_PER_FRAME: f32 = 2.0;
/// Frames a peak mark stays put before it starts to fall.
const ANALYSER_PEAK_HOLD_FRAMES: u8 = 15;
/// How far a released peak mark falls per frame, in dB.
const ANALYSER_PEAK_FALL_DB_PER_FRAME: f32 = 1.0;

/// The analyser's memory for one tap, in dB per linear FFT bin.
#[derive(Clone, Debug)]
pub struct AnalyserBands {
    pub levels: [f32; UI_SPECTRUM_BINS],
    pub peaks: [f32; UI_SPECTRUM_BINS],
    hold: [u8; UI_SPECTRUM_BINS],
}

impl Default for AnalyserBands {
    fn default() -> Self {
        Self {
            levels: [-120.0; UI_SPECTRUM_BINS],
            peaks: [-120.0; UI_SPECTRUM_BINS],
            hold: [0; UI_SPECTRUM_BINS],
        }
    }
}

impl AnalyserBands {
    /// Take a new frame in: a band rises at once to a louder reading and
    /// falls a fixed amount from a quieter one; its peak holds a moment,
    /// then follows.
    fn feed(&mut self, column: &[f32; UI_SPECTRUM_BINS]) {
        let bands = self
            .levels
            .iter_mut()
            .zip(self.peaks.iter_mut())
            .zip(self.hold.iter_mut().zip(column.iter()));
        for ((level, peak), (hold, &fresh)) in bands {
            *level = fresh.max(*level - ANALYSER_DECAY_DB_PER_FRAME);
            if *level >= *peak {
                *peak = *level;
                *hold = ANALYSER_PEAK_HOLD_FRAMES;
            } else if *hold > 0 {
                *hold -= 1;
            } else {
                *peak = (*peak - ANALYSER_PEAK_FALL_DB_PER_FRAME).max(*level);
            }
        }
    }
}

impl AnalyserBands {
    /// The bands of a single frame, with no history behind them. For a
    /// reader that holds one frame and keeps no decay state, such as the
    /// footer's small spectrum.
    pub fn of(frame: &UiAudioAnalysisFrame) -> Self {
        let mut bands = Self::default();
        bands.feed(&frame.spectrum);
        bands
    }
}

/// Pool linear bins into a logarithmic display column.
pub(super) fn spectrum_level(bins: &[f32], column: usize, columns: usize) -> f32 {
    if bins.is_empty() || columns == 0 || column >= columns {
        return -120.0;
    }
    let edge = |position: usize| {
        if position == columns {
            bins.len()
        } else {
            (((bins.len() + 1) as f32).powf(position as f32 / columns as f32) - 1.0).floor()
                as usize
        }
    };
    let first = edge(column).min(bins.len() - 1);
    let last = edge(column + 1).max(first + 1).min(bins.len());
    bins[first..last].iter().copied().fold(-120.0, f32::max)
}

fn spectrogram_column(frame: &UiAudioAnalysisFrame) -> [f32; SPECTROGRAM_BANDS] {
    std::array::from_fn(|band| spectrum_level(&frame.spectrum, band, SPECTROGRAM_BANDS))
}

/// The slot in the new score of each painter of the old score that the new
/// score kept, by its slot in the old score. A slot counts the painters
/// before it, so a painter added or deleted above moves the slots below. The
/// text both scores share at their start and at their end did not change. A
/// painter whose call ends in that text is the same painter, at the same
/// place or moved by the length of the edit. A painter whose call ends inside
/// the edit went, and one the edit wrote is new.
fn kept_painters(old: (&str, &[UiVisual]), new: (&str, &[UiVisual])) -> BTreeMap<u8, u8> {
    let (old_text, new_text) = (old.0.as_bytes(), new.0.as_bytes());
    let front = old_text
        .iter()
        .zip(new_text)
        .take_while(|(a, b)| a == b)
        .count();
    let back = old_text[front..]
        .iter()
        .rev()
        .zip(new_text[front..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    // Where a byte of the old text is in the new one, if the edit kept it.
    let place = |at: usize| {
        if at < front {
            Some(at)
        } else if at >= old_text.len() - back && at < old_text.len() {
            Some(at + new_text.len() - old_text.len())
        } else {
            None
        }
    };
    old.1
        .iter()
        .filter_map(|painter| {
            let end = place(painter.to.checked_sub(1)?)? + 1;
            let kept = new
                .1
                .iter()
                .find(|now| now.kind == painter.kind && now.to == end)?;
            Some((painter.slot?, kept.slot?))
        })
        .collect()
}

/// Moves each ring of a tap to the slot its painter has in the new score,
/// and drops the rings of painters that went. The master's ring stays.
fn follow_painters<T>(rings: &mut BTreeMap<Option<u8>, T>, kept: &BTreeMap<u8, u8>) {
    *rings = std::mem::take(rings)
        .into_iter()
        .filter_map(|(tap, ring)| match tap {
            None => Some((None, ring)),
            Some(slot) => kept.get(&slot).map(|slot| (Some(*slot), ring)),
        })
        .collect();
}

impl VisualState {
    /// Installs a layout whose score text the studio does not know. A new
    /// score then keeps the history of the master only: see
    /// [`Self::install_layout_of`].
    pub fn install_layout(&mut self, envelope: UiLayoutEnvelope) {
        self.install(envelope, None);
    }

    /// Installs the layout of the score `source`. A painter the new score
    /// kept takes its own history to its new slot.
    pub fn install_layout_of(&mut self, envelope: UiLayoutEnvelope, source: std::sync::Arc<str>) {
        self.install(envelope, Some(source));
    }

    fn install(&mut self, envelope: UiLayoutEnvelope, source: Option<std::sync::Arc<str>>) {
        let next = &envelope.ui_layout;
        let source_changed = self
            .layout
            .as_ref()
            .is_none_or(|current| current.source_revision != next.source_revision);
        let generation = next.generation;
        // The painters the new score kept, by their slots before and now,
        // when the studio knows both scores.
        let kept = match (&self.layout, &self.layout_source, &source) {
            (Some(layout), Some(old), Some(new)) => {
                Some(kept_painters((old, &layout.visuals), (new, &next.visuals)))
            }
            _ => None,
        };
        self.layout_source = source;
        // A painter the new score dropped lets go of its frame. One it
        // kept holds the frame at its new slot until the new score's events
        // reach it.
        #[cfg(feature = "video")]
        {
            let held = self.held_videos.get_mut();
            if let Some(kept) = &kept {
                follow_painters(held, kept);
            }
            held.retain(|slot, _| {
                next.visuals
                    .iter()
                    .any(|visual| visual.kind == "video" && visual.slot == *slot)
            });
        }
        let kept = kept.unwrap_or_default();
        self.layout = Some(envelope.ui_layout);
        if source_changed {
            self.events.clear();
            self.onset_ids.clear();
            self.previews.clear();
            self.real_keys.clear();
            self.clock = None;
            // The analyser and the spectrogram follow one stream of sound,
            // and an eval does not stop the stream: their memory carries on
            // and the new score's frames merge into it. A kept painter keeps
            // its own ring at its new slot. A painter that went loses its
            // ring, so nothing stays behind for another painter to show.
            follow_painters(&mut self.spectrograms, &kept);
            follow_painters(&mut self.analysers, &kept);
            self.audio = None;
            self.visual_audio.clear();
            self.audio_sequence = 0;
            // The clips the new score names are asked for again; the ones
            // the old score failed to send have their chance back, and a
            // strip that is still wanted comes straight from the library's
            // own table, decoded once.
            #[cfg(feature = "video")]
            self.videos.clear();
        } else {
            // The same score under a new generation - a slider moved, or the
            // output was recycled. The music did not change, so neither should
            // the picture: adopt the timeline and its clock into the new
            // generation rather than blanking the widgets until the next
            // trace batch arrives.
            for entry in self.events.iter_mut().chain(self.previews.iter_mut()) {
                entry.event.generation = generation;
            }
            if let Some(clock) = self.clock.as_mut() {
                clock.generation = generation;
            }
            // The analysers, their decay and peak-hold, and the spectrogram
            // history stay when the score has not changed. A dragged slider
            // re-queries about eight times a second.
        }
    }

    pub fn layout(&self) -> Option<&UiLayout> {
        self.layout.as_ref()
    }

    /// Whether playback is running: false from a stop until the next start.
    pub fn running(&self) -> bool {
        self.running
    }

    /// Whether anything has sounded yet: running now, or stopped after
    /// having run. What tells an empty picture from a held one.
    pub fn sounded(&self) -> bool {
        self.running || self.frozen_at.is_some()
    }

    pub fn start(&mut self) {
        self.running = true;
        self.frozen_at = None;
        // The look-ahead the last set left on the frozen picture is not
        // this set's: the first snapshot brings the real one.
        self.previews.clear();
        self.real_keys.clear();
    }

    /// Stop-time: the picture stays where it was - the scope's last trace,
    /// the roll's last window with what was coming still on it, the
    /// spectrogram's history - the way a canvas on strudel.cc keeps its
    /// last frame when the scheduler stops. The clock freezes so nothing
    /// scrolls on, the marks in the code go out since nothing is sounding,
    /// and the audio sequence starts over for the next set. The previews
    /// stay on the picture; [`Self::start`] is what clears them.
    ///
    /// A canvas that is already stopped does not stop again: the second
    /// word of the engine would reset the audio sequence of the held
    /// picture, and the held frame would take new audio for a moment.
    pub fn stop(&mut self) {
        if !self.running {
            return;
        }
        self.running = false;
        // Repeated Stop acknowledgements must retain the first stop time.
        self.frozen_at.get_or_insert_with(Instant::now);
        self.audio_sequence = 0;
    }

    pub fn install_trace_request(
        &mut self,
        request: UiTraceBatchRequest,
    ) -> Result<bool, UiEventValidationError> {
        let batch = UiEventBatch::from_owned_traces(
            request.device_time,
            request.cycle,
            request.cps,
            request.generation,
            request.source_revision,
            request.traces,
            request.dropped,
        )?;
        Ok(match request.preview_from_cycle {
            Some(from) => self.install_preview(batch, from),
            None => self.install_batch(batch),
        })
    }

    /// Whether a batch may land on the timeline: the state is running and
    /// the batch is of the score on screen. An editor must never paint
    /// ranges from source that is not the source on screen.
    fn accepts(&self, batch: &UiEventBatch) -> bool {
        if !self.running {
            return false;
        }
        let Some(layout) = self.layout.as_ref() else {
            return false;
        };
        batch.generation == layout.generation && batch.source_revision == layout.source_revision
    }

    /// The engine's look ahead of the audio: the haps it has not queued yet,
    /// for the painters to show coming. A batch says what there is from
    /// `from_cycle` on, so it replaces the previews from there and leaves
    /// the ones behind it - a redraw's look behind the playhead, standing
    /// in for a trace that was never queued here - until they age out. An
    /// onset that has since really been queued is left out: the real trace
    /// stands for it. Returns false for a stale generation/revision.
    pub fn install_preview(&mut self, batch: UiEventBatch, from_cycle: f64) -> bool {
        if !self.accepts(&batch) {
            return false;
        }
        let cps = batch.cps;
        self.clock = Some(ClockAnchor {
            generation: batch.generation,
            wall: Instant::now(),
            device_time: batch.device_time,
            cycle: batch.cycle,
            cps,
        });
        self.previews
            .retain(|entry| onset_cycle(&entry.event).is_some_and(|cycle| cycle < from_cycle));
        let keys = &self.real_keys;
        self.previews.extend(
            batch
                .events
                .into_iter()
                .filter(|event| !keys.contains(&OnsetKey::of(event)))
                .map(|mut event| {
                    event.onset_id |= PREVIEW_ONSET_FLAG;
                    TimelineEvent::new(event, cps)
                }),
        );
        true
    }

    /// Returns false for a stale generation/revision.  An editor must never
    /// paint ranges from source that is not the source on screen.
    pub fn install_batch(&mut self, batch: UiEventBatch) -> bool {
        if !self.accepts(&batch) {
            return false;
        }
        let cps = batch.cps;
        self.clock = Some(ClockAnchor {
            generation: batch.generation,
            wall: Instant::now(),
            device_time: batch.device_time,
            cycle: batch.cycle,
            cps,
        });
        self.dropped = self.dropped.saturating_add(batch.dropped);
        for event in batch.events {
            if self.onset_ids.insert(event.onset_id) {
                self.real_keys.insert(OnsetKey::of(&event));
                self.events.push_back(TimelineEvent::new(event, cps));
            }
        }
        while self.events.len() > MAX_TIMELINE_EVENTS {
            self.evict_front();
        }
        self.prune();
        // The real trace of a previewed onset has arrived: the preview has
        // done its job.
        let keys = &self.real_keys;
        self.previews
            .retain(|preview| !keys.contains(&OnsetKey::of(&preview.event)));
        true
    }

    /// Drop the oldest real event from the timeline.
    fn evict_front(&mut self) {
        if let Some(entry) = self.events.pop_front() {
            self.onset_ids.remove(&entry.event.onset_id);
            self.real_keys.remove(&OnsetKey::of(&entry.event));
        }
    }

    /// Install the engine's clock even when the current score emitted no
    /// onsets. A snapshot is authoritative only after the staged session and
    /// the audio device agree on the audible generation and source revision.
    pub fn install_snapshot_clock(&mut self, snapshot: &StudioSnapshot) -> bool {
        self.install_snapshot_clock_at(snapshot, Instant::now())
    }

    fn install_snapshot_clock_at(&mut self, snapshot: &StudioSnapshot, wall: Instant) -> bool {
        if !self.running
            || !snapshot.playing
            || snapshot.audible_generation != Some(snapshot.session_generation)
            || !snapshot.device_time.is_finite()
            || !snapshot.cycle.is_finite()
            || !snapshot.cps.is_finite()
            || snapshot.cps <= 0.0
        {
            return false;
        }
        let Some(layout) = self.layout.as_ref() else {
            return false;
        };
        if layout.generation != snapshot.session_generation
            || snapshot.source_revision.as_deref() != Some(layout.source_revision.as_str())
        {
            return false;
        }
        self.clock = Some(ClockAnchor {
            generation: snapshot.session_generation,
            wall,
            device_time: snapshot.device_time,
            cycle: snapshot.cycle,
            cps: snapshot.cps,
        });
        self.prune_at(wall);
        true
    }

    pub fn install_audio(
        &mut self,
        metadata: UiAudioMetadata,
        analysis: UiAudioAnalysisSet,
    ) -> bool {
        if let Some((_, frame)) = analysis
            .visuals
            .iter()
            .find(|(slot, _)| *slot == super::engine::AUDITION_UI_VISUAL_SLOT)
        {
            self.audition_audio = Some(frame.clone());
        }
        if !self.running
            || self
                .layout
                .as_ref()
                .is_none_or(|layout| layout.generation != metadata.generation)
            || metadata.sequence <= self.audio_sequence
        {
            return false;
        }
        self.audio_sequence = metadata.sequence;
        self.audio_sample_rate = metadata.sample_rate;
        let mut remember = |tap: Option<u8>, frame: &UiAudioAnalysisFrame| {
            let column = spectrogram_column(frame);
            self.analysers.entry(tap).or_default().feed(&frame.spectrum);
            // Room for exactly the history kept, and the oldest column
            // out before the newest goes in: pushing first made a full ring
            // double to twice the columns it would ever hold, for every tap.
            let ring = self
                .spectrograms
                .entry(tap)
                .or_insert_with(|| VecDeque::with_capacity(SPECTROGRAM_COLUMNS));
            while ring.len() >= SPECTROGRAM_COLUMNS {
                ring.pop_front();
            }
            ring.push_back(column);
        };
        remember(None, &analysis.master);
        for (slot, frame) in &analysis.visuals {
            remember(Some(*slot), frame);
        }
        self.sides = analysis.sides;
        self.audio = Some(analysis.master);
        for (slot, frame) in analysis.visuals {
            self.visual_audio.insert(slot, frame);
        }
        true
    }

    /// The spectrogram columns a tap has accumulated, oldest first.
    pub fn spectrogram(&self, slot: Option<u8>) -> Option<&VecDeque<[f32; SPECTROGRAM_BANDS]>> {
        self.spectrograms.get(&slot)
    }

    /// What the spectrograms' histories hold: the room each tap's ring
    /// has taken, which stays until the tap goes.
    pub fn history_bytes(&self) -> usize {
        self.spectrograms
            .values()
            .map(|ring| ring.capacity() * std::mem::size_of::<[f32; SPECTROGRAM_BANDS]>())
            .sum()
    }

    /// The analyser's bands for a tap, after decay and peak hold.
    pub fn analyser(&self, slot: Option<u8>) -> Option<&AnalyserBands> {
        self.analysers.get(&slot)
    }

    /// The sample rate of the audio frames, or 48 kHz before the first.
    pub fn audio_sample_rate(&self) -> u32 {
        if self.audio_sample_rate == 0 {
            48_000
        } else {
            self.audio_sample_rate
        }
    }

    pub fn current_clock(&self) -> Option<(f64, f64, f64)> {
        self.clock_at(Instant::now())
    }

    /// The transport clock, allowed to keep moving while the visual canvas
    /// is held at its stop frame. During a graceful stop no new events are
    /// scheduled, but audible voices and effects are still draining; the
    /// header uses this clock until the engine reports fully stopped.
    pub fn current_transport_clock(&self) -> Option<(f64, f64, f64)> {
        self.transport_clock_at(Instant::now())
    }

    fn transport_clock_at(&self, wall: Instant) -> Option<(f64, f64, f64)> {
        let layout = self.layout.as_ref()?;
        self.clock
            .as_ref()
            .filter(|anchor| anchor.generation == layout.generation)
            .map(|anchor| {
                let (device_time, cycle) = anchor.at(wall);
                (device_time, cycle, anchor.cps)
            })
    }

    fn clock_at(&self, wall: Instant) -> Option<(f64, f64, f64)> {
        // Stopped: the moment it stopped, however long ago.
        let wall = self.frozen_at.map_or(wall, |frozen| frozen.min(wall));
        self.transport_clock_at(wall)
    }

    /// The mix's newest frames as left and right, oldest first, for the
    /// vectorscope; empty with no stereo picture.
    pub fn sides(&self) -> &[(f32, f32)] {
        &self.sides
    }

    /// An analyser column for the master, fed straight in, so a widget
    /// test has bands to draw without a device.
    #[cfg(test)]
    pub(crate) fn install_analyser_for_tests(&mut self, bins: [f32; UI_SPECTRUM_BINS]) {
        self.analysers.entry(None).or_default().feed(&bins);
        let column = std::array::from_fn(|band| spectrum_level(&bins, band, SPECTROGRAM_BANDS));
        self.spectrograms.entry(None).or_default().push_back(column);
    }

    pub fn audio(&self) -> Option<&UiAudioAnalysisFrame> {
        self.audio.as_ref()
    }

    pub fn audio_for(&self, slot: Option<u8>) -> Option<&UiAudioAnalysisFrame> {
        match slot {
            Some(slot) => self.visual_audio.get(&slot),
            None => self.audio(),
        }
    }

    /// The preview's own audio, from the reserved audition slot: what the
    /// samples browser is sounding, with none of the score in it.
    pub fn audition_audio(&self) -> Option<&UiAudioAnalysisFrame> {
        self.audition_audio.as_ref()
    }

    /// The strip a video painter's sound decoded, or why it has none.
    #[cfg(feature = "video")]
    pub fn video_for(&self, name: &str) -> Option<&VideoEntry> {
        self.videos.get(name)
    }

    /// The clip an event shows: its sound, and in a bank the note picks
    /// from, the key its note picks, spelled `name note:key` the way the
    /// library asks for it. `None` for an event with no sound, or a bank
    /// with no keys.
    #[cfg(feature = "video")]
    fn clip_name(&self, event: &UiScheduledEvent) -> Option<String> {
        let name = event_clip_name(event)?;
        let Some(VideoEntry::ByNote(keys)) = self.videos.get(&name) else {
            return Some(name);
        };
        let key = keys[rustel_runtime::samples::closest_note_key(
            keys.iter().copied(),
            event_sample_midi(event),
        )?];
        Some(format!("{name} note:{key}"))
    }

    /// The set's video clips by name, sorted: what the dock's video
    /// widget steps through with ←/→. Only the clips the video painters
    /// asked for are listed, so the widget shows the sounds of a lane
    /// with `_video()` or `video()` and no other. A sound of that lane
    /// with no picture is no clip.
    #[cfg(feature = "video")]
    pub fn video_feeds(&self) -> Vec<String> {
        let mut feeds: Vec<String> = self
            .videos
            .iter()
            .filter(|(_, entry)| !matches!(entry, VideoEntry::NotVideo | VideoEntry::ByNote(_)))
            .map(|(name, _)| name.clone())
            .collect();
        feeds.sort();
        feeds
    }

    /// The strip a named feed is showing and the position inside it, in
    /// seconds, for the dock's video widget and the detached window: the
    /// event sounding now for that clip, else the last that sounded, else
    /// the next to come, else the place it showed last.
    #[cfg(feature = "video")]
    pub fn video_feed_frame(&self, feed: &str) -> Option<(f64, std::sync::Arc<VideoThumbnails>)> {
        let strip = match self.videos.get(feed) {
            Some(VideoEntry::Ready(strip)) => std::sync::Arc::clone(strip),
            _ => return None,
        };
        let (now, _, _) = self.current_clock().unwrap_or((f64::NAN, 0.0, 0.0));
        let lanes = self.video_lanes();
        let mut active = None;
        let mut past = None;
        let mut future = None;
        for event in self.events() {
            if !lanes.is_some_and(|lanes| lanes.holds(event))
                || self.clip_name(event).as_deref() != Some(feed)
            {
                continue;
            }
            let end = event.target_time + event.duration_seconds.max(0.035);
            if !now.is_finite() {
                future.get_or_insert(event);
            } else if event.target_time <= now && now <= end {
                let newer = active
                    .is_none_or(|held: &UiScheduledEvent| held.target_time < event.target_time);
                if newer {
                    active = Some(event);
                }
            } else if event.target_time <= now {
                let later =
                    past.is_none_or(|held: &UiScheduledEvent| held.target_time < event.target_time);
                if later {
                    past = Some(event);
                }
            } else {
                let sooner = future
                    .is_none_or(|held: &UiScheduledEvent| held.target_time > event.target_time);
                if sooner {
                    future = Some(event);
                }
            }
        }
        let mut held = self.held_feeds.borrow_mut();
        let position = match active.or(past).or(future) {
            Some(event) => {
                let position = clip_position(event, now, f64::from(strip.duration()));
                held.insert(feed.to_owned(), position);
                position
            }
            // With no event of its own, the clip holds the place it showed
            // last, or shows its poster: the first frame is what a docked
            // widget or a window has before the score reaches it.
            None => held.get(feed).copied().unwrap_or(0.0),
        };
        Some((position, strip))
    }

    /// Remember a clip's decoded strip, or why it has none. Returns
    /// whether anything changed, so the caller knows to repaint.
    #[cfg(feature = "video")]
    pub fn install_video(&mut self, name: &str, entry: VideoEntry) -> bool {
        if self.videos.get(name) == Some(&entry) {
            return false;
        }
        self.videos.insert(name.to_owned(), entry);
        true
    }

    /// Drop every clip's refusal, so the next poll asks for it again: a
    /// setting that refused it has changed.
    #[cfg(feature = "video")]
    pub fn forget_failed_videos(&mut self) {
        self.videos
            .retain(|_, entry| !matches!(entry, VideoEntry::Failed(_)));
    }

    /// Count one ask for a clip the library has no answer for yet. A clip
    /// whose bank is still on its way answers `None` a while longer. Past
    /// [`VIDEO_ASK_LIMIT`] asks the painter says so and stops asking. An
    /// ask the library answers `decoding` does not count: a decode always
    /// ends in a strip or a refusal, and a long clip decodes for minutes.
    /// Returns whether the asking ran out, so the caller repaints.
    #[cfg(feature = "video")]
    pub fn note_video_ask(&mut self, name: &str, decoding: bool) -> bool {
        let next = match self.videos.get(name) {
            Some(VideoEntry::Asking(_)) if decoding => None,
            None if decoding => Some(VideoEntry::Asking(0)),
            Some(VideoEntry::Asking(asks)) if *asks >= VIDEO_ASK_LIMIT => {
                Some(VideoEntry::Failed("the picture did not arrive".to_owned()))
            }
            Some(VideoEntry::Asking(asks)) => Some(VideoEntry::Asking(asks + 1)),
            Some(_) => None,
            None => Some(VideoEntry::Asking(1)),
        };
        match next {
            Some(next) => {
                let ran_out = matches!(next, VideoEntry::Failed(_));
                self.videos.insert(name.to_owned(), next);
                ran_out
            }
            None => false,
        }
    }

    /// The lanes the video painters show, or `None` with no video
    /// painter. `_video()` and `video()` each tag their own lane's events.
    #[cfg(feature = "video")]
    fn video_lanes(&self) -> Option<VideoLanes> {
        let mut lanes = None;
        for visual in &self.layout.as_ref()?.visuals {
            if visual.kind == "video" {
                lanes = Some(match (lanes, visual.slot) {
                    // A painter of the whole stack tags no event.
                    (_, None) | (Some(VideoLanes::Every), _) => VideoLanes::Every,
                    (Some(VideoLanes::Tagged(bits)), Some(slot)) => {
                        VideoLanes::Tagged(bits | 1_u64 << slot)
                    }
                    (None, Some(slot)) => VideoLanes::Tagged(1_u64 << slot),
                });
            }
        }
        lanes
    }

    /// The sounds a video painter's lane names and no strip is held for:
    /// what the next library ask is for. A stopped set keeps its strips,
    /// so this names nothing once every clip has landed.
    #[cfg(feature = "video")]
    pub fn video_names_to_ask(&self) -> Vec<String> {
        let Some(lanes) = self.video_lanes() else {
            return Vec::new();
        };
        let mut names: Vec<String> = Vec::new();
        let mut push = |event: &UiScheduledEvent| {
            let Some(name) = self.clip_name(event) else {
                return;
            };
            if !lanes.holds(event) {
                return;
            }
            if matches!(
                self.videos.get(name.as_str()),
                None | Some(VideoEntry::Asking(..=VIDEO_ASK_LIMIT))
            ) && !names.contains(&name)
            {
                names.push(name);
            }
        };
        for entry in self.events.iter().chain(self.previews.iter()) {
            push(&entry.event);
        }
        names
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Source ranges of every event sounding right now. The fallback colour
    /// is used for events whose pattern named no colour of its own.
    pub fn active_marks(&self, fallback: Color) -> Vec<SourceMark> {
        self.fading_marks(fallback, 0.0)
    }

    /// The theme name of the most recently triggered event with a
    /// `.theme(...)` annotation, held across rests while playback is running
    /// so patterned themes do not flicker back between notes.
    pub fn active_theme(&self) -> Option<&str> {
        if !self.running {
            return None;
        }
        let (now, _, _) = self.current_clock()?;
        let layout = self.layout.as_ref()?;
        self.events
            .iter()
            .filter_map(|entry| {
                let event = &entry.event;
                let theme = event.theme.as_deref()?;
                (event.generation == layout.generation && event.target_time <= now)
                    .then_some((event.target_time, theme))
            })
            .max_by(|(a, _), (b, _)| a.total_cmp(b))
            .map(|(_, theme)| theme)
    }

    /// The sounding events' ranges, and for `fade` seconds after each
    /// event ends its range still, at a strength easing from one to
    /// nothing: a mark that lets go rather than blinks off.
    pub fn fading_marks(&self, fallback: Color, fade: f64) -> Vec<SourceMark> {
        self.fading_part_marks(fallback, fade)
            .into_iter()
            .map(|(_, mark)| mark)
            .collect()
    }

    /// Like [`Self::fading_marks`], paired with the event's `score_part` id
    /// so multi-pane stacks route each mark to its originating scene.
    pub fn fading_part_marks(&self, fallback: Color, fade: f64) -> Vec<(Option<u64>, SourceMark)> {
        // Nothing sounds while stopped, so nothing is marked as sounding.
        if !self.running {
            return Vec::new();
        }
        let fade = if fade.is_finite() { fade.max(0.0) } else { 0.0 };
        let Some((now, _, _)) = self.current_clock() else {
            return Vec::new();
        };
        let Some(layout) = self.layout.as_ref() else {
            return Vec::new();
        };
        self.events
            .iter()
            .filter_map(|entry| {
                let event = &entry.event;
                let end = event.target_time + event.duration_seconds.max(0.035);
                if event.generation != layout.generation || event.target_time > now {
                    return None;
                }
                let strength = if now < end {
                    1.0
                } else if now < end + fade {
                    (1.0 - (now - end) / fade) as f32
                } else {
                    return None;
                };
                Some((event, strength))
            })
            .flat_map(|(event, strength)| {
                let color = event
                    .color
                    .as_deref()
                    .and_then(parse_color)
                    .unwrap_or(fallback);
                let part = event.score_part;
                event.context.iter().map(move |&(from, to)| {
                    (
                        part,
                        SourceMark {
                            from,
                            to,
                            color,
                            onset_id: event.onset_id,
                            strength,
                        },
                    )
                })
            })
            .collect()
    }

    /// Everything on the timeline: the traces of what has been queued to
    /// sound, then the previews of what is coming.
    pub fn events(&self) -> impl Iterator<Item = &UiScheduledEvent> {
        self.timeline_events().map(|entry| &entry.event)
    }

    /// The notes. A `groupmod` update only marks its source.
    fn timeline_events(&self) -> impl Iterator<Item = &TimelineEvent> {
        self.events
            .iter()
            .chain(self.previews.iter())
            .filter(|entry| !entry.event.group_update)
    }

    fn prune(&mut self) {
        self.prune_at(Instant::now());
    }

    fn prune_at(&mut self, wall: Instant) {
        let Some((now, _, _)) = self.clock_at(wall) else {
            return;
        };
        while self.events.front().is_some_and(|entry| {
            entry.event.target_time + entry.event.duration_seconds + HISTORY_SECONDS < now
        }) {
            self.evict_front();
        }
        self.previews.retain(|entry| {
            entry.event.target_time + entry.event.duration_seconds + HISTORY_SECONDS >= now
        });
    }
}

/// The cycle an event starts on.
fn onset_cycle(event: &UiScheduledEvent) -> Option<f64> {
    parse_fraction(&event.whole_begin).or_else(|| parse_fraction(&event.part_begin))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SourceMark {
    pub from: usize,
    pub to: usize,
    pub color: Color,
    pub onset_id: u64,
    /// One while the event sounds, easing to nothing through the fade
    /// after it.
    pub strength: f32,
}

mod audio;
mod canvas;
mod painter;
mod roll;
#[cfg(test)]
mod tests;

#[cfg(feature = "video")]
pub(crate) use audio::paint_video_frame;
pub use audio::{MasterScope, note_name};
pub(super) use audio::{
    SPECTROGRAM_FLOOR_DB, SpectrogramGrid, SpectrogramRamp, rising_zero_crossing, spectrum_color,
};
pub(super) use canvas::BRAILLE_BITS;
pub use canvas::{BlockGrid, BrailleGrid, Canvas, Raster, sextant};
#[cfg(test)]
pub(super) use painter::PAINTER_TERMINAL;
pub(super) use painter::{
    REFERENCE_ENTRIES, painter_terminal_entry, painter_terminal_number, painter_terminal_option,
};
pub use roll::{VisualRequest, render};

use audio::parse_fraction;
#[cfg(test)]
use audio::{
    FIT_HEADROOM, FIT_MOST, brighten, decibel_amplitude, dim, falling_crossing, fit_scale,
};
#[cfg(test)]
use roll::{Lane, placed_events};
