//! Studio preference types, value ladders, and process-wide display switches.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use crate::editor::EditorKeybindings;
use crate::graphics::RenderingMode;
use crate::reference::Category;
use crate::terminal::CaretShape;
use rustel_transpiler::Language;

use super::{
    BACKDROP_OPACITY_DEFAULT, EDITOR_OPACITY_DEFAULT, INTERFACE_OPACITY_DEFAULT,
    MASTER_LIMITER_DEFAULT_CEILING_DB,
};

static ANIMATION: AtomicBool = AtomicBool::new(true);
static HIGHLIGHTS: AtomicBool = AtomicBool::new(true);
static MINIMAP: AtomicBool = AtomicBool::new(false);
/// The set panel docks at the right, beside the reference column, rather
/// than at the left.
static SET_PANEL_RIGHT: AtomicBool = AtomicBool::new(false);
static MASTER_SCOPE: AtomicBool = AtomicBool::new(true);
static BRACKETS: AtomicBool = AtomicBool::new(true);
/// The highlight fade's ladder index; see [`HighlightFade::LADDER`].
static HIGHLIGHT_FADE: AtomicU8 = AtomicU8::new(0);

/// Whether a composed track is taken as one `$: stack(...)` rather than as
/// one `$:` a voice. Under `cfg(test)` it is thread-local, so a test that
/// flips it never changes what a test on another thread reads.
#[cfg(not(test))]
mod examples_format {
    use std::sync::atomic::{AtomicBool, Ordering};

    static STACK: AtomicBool = AtomicBool::new(false);

    pub fn stack() -> bool {
        STACK.load(Ordering::Relaxed)
    }

    pub fn set_stack(stack: bool) {
        STACK.store(stack, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod examples_format {
    use std::cell::Cell;

    thread_local! {
        static STACK: Cell<bool> = const { Cell::new(false) };
    }

    pub fn stack() -> bool {
        STACK.get()
    }

    pub fn set_stack(stack: bool) {
        STACK.set(stack);
    }
}

pub fn animation() -> bool {
    ANIMATION.load(Ordering::Relaxed)
}
pub fn highlights() -> bool {
    HIGHLIGHTS.load(Ordering::Relaxed)
}
pub fn minimap() -> bool {
    MINIMAP.load(Ordering::Relaxed)
}

/// Whether the set panel docks at the right of the editor.
pub fn set_panel_right() -> bool {
    SET_PANEL_RIGHT.load(Ordering::Relaxed)
}

/// Whether the visuals panel docks at the right of the editor.
pub fn master_scope() -> bool {
    MASTER_SCOPE.load(Ordering::Relaxed)
}
pub fn brackets() -> bool {
    BRACKETS.load(Ordering::Relaxed)
}

/// Whether the examples tab hands over one `$: stack(...)` instead of a
/// voice a line.
pub fn examples_stack() -> bool {
    examples_format::stack()
}
/// How long a sounding mark lingers after its event, in seconds; `None`
/// leaves it to the theme.
pub fn highlight_fade() -> Option<f32> {
    HighlightFade::LADDER
        .get(usize::from(HIGHLIGHT_FADE.load(Ordering::Relaxed)))
        .copied()
        .unwrap_or_default()
        .seconds()
}

/// What the audio out latency row reads: the choice, and - when a stream is
/// open - the frames it holds and their milliseconds.
///
/// The frames are the stream's latency frames
/// ([`rustel_audio::AudioOutputFacts::latency_frames`]): the callback size
/// the host reports, or on a host whose fixed period sits below the size
/// asked for (WASAPI in shared mode) the buffer queued ahead of it. The
/// callback size alone would report 480 frames on Windows when the host
/// grants all 2048 chosen frames. A host that really gives a different
/// size than the choice is still reported.
pub(super) fn output_latency_readout(
    choice: OutputLatency,
    output: Option<&rustel_audio::AudioOutputFacts>,
) -> String {
    let rate = output.map_or(0, |output| output.sample_rate_hz());
    let with_millis = |text: String, frames: u32| {
        if rate == 0 {
            text
        } else {
            let millis = f64::from(frames) * 1000.0 / f64::from(rate);
            format!("{text} \u{b7} {millis:.1} ms")
        }
    };
    match (
        choice.frames(),
        output.map(|output| output.latency_frames()),
    ) {
        (0, None) => choice.label(),
        (0, Some(granted)) => with_millis(format!("automatic \u{b7} {granted} frames"), granted),
        // What was asked for and what the host actually gave, in the
        // fewest words that still say both. It used to read "2048
        // frames \u{b7} asked \u{b7} host gave 1024 \u{b7} 21.3 ms", which is a
        // sentence, and a sentence in a value column pushes the
        // explanation off the right-hand edge of every row on the page.
        (chosen, Some(granted)) if granted != chosen => {
            with_millis(format!("{chosen} asked, {granted} given"), granted)
        }
        (chosen, _) => with_millis(format!("{chosen} frames"), chosen),
    }
}

pub(super) fn wrap_step(index: usize, len: usize, forwards: bool) -> usize {
    if forwards {
        (index + 1) % len
    } else {
        (index + len - 1) % len
    }
}

pub(super) fn step_ladder<T: Copy + PartialEq>(
    ladder: &[T],
    current: T,
    fallback: usize,
    forwards: bool,
) -> T {
    let index = ladder
        .iter()
        .position(|candidate| *candidate == current)
        .unwrap_or(fallback);
    ladder[wrap_step(index, ladder.len(), forwards)]
}

fn parse_ladder<T: Copy + Default>(ladder: &[T], text: &str, key: fn(T) -> &'static str) -> T {
    ladder
        .iter()
        .copied()
        .find(|candidate| key(*candidate) == text)
        .unwrap_or_default()
}

macro_rules! impl_ladder_enum {
    (
        $ty:ident, $const_vis:vis $const_name:ident, fallback: $fallback:expr, trim: $trim:expr, $step_vis:vis step;
        $( $variant:ident => ($label:expr, $key:expr) ),+ $(,)?
    ) => {
        impl $ty {
            $const_vis const $const_name: [Self; 0 $(+ { let _ = Self::$variant; 1 })+] = [
                $(Self::$variant),+
            ];

            pub fn label(self) -> &'static str {
                match self {
                    $(Self::$variant => $label),+
                }
            }

            pub fn key(self) -> &'static str {
                match self {
                    $(Self::$variant => $key),+
                }
            }

            pub fn parse(text: &str) -> Self {
                let text = if $trim { text.trim() } else { text };
                parse_ladder(&Self::$const_name, text, Self::key)
            }

            $step_vis fn step(self, forwards: bool) -> Self {
                step_ladder(&Self::$const_name, self, $fallback, forwards)
            }
        }
    };
}

/// The output buffer size, in frames - the one latency knob every DAW
/// shows: smaller is quicker to the speaker and hungrier on CPU. On macOS
/// and Linux it is the callback size; on Windows the callback stays at the
/// WASAPI device period and this is the buffer queued ahead of it.
///
/// The ladder is what the arrows step through; any size inside the
/// engine's accepted range parses too, so a `96` given with
/// `--buffer-frames` or kept in the preferences file survives without
/// inventing a rung for it. `Automatic` keeps the engine's policy -
/// interactive on real hardware, large on a forwarded sink that underruns
/// smaller.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OutputLatency {
    #[default]
    Automatic,
    Frames32,
    Frames64,
    Frames128,
    Frames256,
    Frames512,
    Frames1024,
    Frames2048,
    /// Any other accepted size, kept exactly as chosen.
    Frames(u32),
}

impl OutputLatency {
    pub const LADDER: [Self; 8] = [
        Self::Automatic,
        Self::Frames32,
        Self::Frames64,
        Self::Frames128,
        Self::Frames256,
        Self::Frames512,
        Self::Frames1024,
        Self::Frames2048,
    ];

    /// The engine's bounds: a size outside them, from the preferences file,
    /// reads as automatic here instead of failing the device open.
    pub const MIN_FRAMES: u32 = rustel_audio::AudioBufferPreference::MIN_FRAMES;
    pub const MAX_FRAMES: u32 = rustel_audio::AudioBufferPreference::MAX_FRAMES;

    pub fn parse(text: &str) -> Self {
        if let Ok(frames) = text.trim().parse::<u32>() {
            return Self::from_frames(frames);
        }
        Self::LADDER
            .iter()
            .copied()
            .find(|latency| latency.key() == text)
            .unwrap_or_default()
    }

    /// The rung for a frame count when the ladder has one, the exact size
    /// otherwise, and `Automatic` for a size the engine would refuse.
    ///
    /// A kept `128` used to read back as `Frames(128)`, which is not
    /// `Frames128`: the arrows could not find it on the ladder and stepped
    /// from the ladder's end instead, so a restart broke the row.
    pub fn from_frames(frames: u32) -> Self {
        if frames == 0 {
            return Self::Automatic;
        }
        if !(Self::MIN_FRAMES..=Self::MAX_FRAMES).contains(&frames) {
            return Self::Automatic;
        }
        Self::LADDER
            .iter()
            .copied()
            .find(|rung| rung.frames() == frames)
            .unwrap_or(Self::Frames(frames))
    }

    /// The name the preferences file keeps: `auto`, a ladder rung's
    /// frames, or the exact number for an off-ladder size.
    pub fn key(self) -> String {
        match self {
            Self::Automatic => "auto".to_owned(),
            Self::Frames32 => "32".to_owned(),
            Self::Frames64 => "64".to_owned(),
            Self::Frames128 => "128".to_owned(),
            Self::Frames256 => "256".to_owned(),
            Self::Frames512 => "512".to_owned(),
            Self::Frames1024 => "1024".to_owned(),
            Self::Frames2048 => "2048".to_owned(),
            Self::Frames(frames) => frames.to_string(),
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Automatic => "automatic".to_owned(),
            other => format!("{} frames", other.frames()),
        }
    }

    /// The buffer size in frames, or 0 for the automatic policy.
    pub fn frames(self) -> u32 {
        match self {
            Self::Automatic => 0,
            Self::Frames32 => 32,
            Self::Frames64 => 64,
            Self::Frames128 => 128,
            Self::Frames256 => 256,
            Self::Frames512 => 512,
            Self::Frames1024 => 1024,
            Self::Frames2048 => 2048,
            Self::Frames(frames) => frames,
        }
    }

    pub(super) fn step(self, forwards: bool) -> Self {
        // An off-ladder size (`--buffer-frames 96`, or one kept in the
        // preferences file) steps to the nearest rung in the direction
        // asked. Looking it up on the ladder found nothing, and the arrows
        // jumped to automatic's neighbours from wherever the size was.
        if let Self::Frames(frames) = self {
            let rungs = Self::LADDER[1..].iter().copied();
            let nearest = if forwards {
                rungs.clone().find(|rung| rung.frames() > frames)
            } else {
                rungs.clone().rev().find(|rung| rung.frames() < frames)
            };
            return nearest.unwrap_or(if forwards {
                Self::Automatic
            } else {
                Self::LADDER[Self::LADDER.len() - 1]
            });
        }
        step_ladder(&Self::LADDER, self, 0, forwards)
    }
}

/// Which evaluation outcomes flash the score.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum EvaluationFlashMode {
    /// Every evaluation flashes as it is submitted; failures add two quick
    /// pulses.
    #[default]
    Full,
    /// Only a successful evaluation flashes, once its result is in.
    OnSuccess,
    /// No evaluation flashes.
    Off,
}

impl_ladder_enum! {
    EvaluationFlashMode, pub(super) LADDER, fallback: 0, trim: false, pub(super) step;
    Full => ("full", "full"),
    OnSuccess => ("on success", "on-success"),
    Off => ("off", "off"),
}

/// How the evaluation acknowledgement moves over the code it ran. The
/// flash itself is a different row: this one shapes what the flash looks
/// like while it is there.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum EvalAnimation {
    /// On at once, off at once, the way a terminal always has.
    #[default]
    Normal,
    /// Fades in and out, quickly.
    FadeFast,
    /// Fades in and out.
    FadeMedium,
    /// Fades in and out, slowly.
    FadeSlow,
    /// A soft edge sweeps left to right, revealing the code as it fades.
    Swipe,
    /// A hard hit that evaporates.
    Zap,
    /// Dims through four chunky rungs, the way old hardware stepped.
    Steps,
    /// Lines shatter into fast bands of blocks and flips, like signal on
    /// a bad cable.
    Glitch,
    /// A band of light sweeps along each line.
    Wave,
    /// A 2D radial acoustic wavefront expands from the center of the code
    /// with a sub-pixel Braille crest and damped harmonic wake.
    Shockwave,
    /// A diagonal optical caustic splits code with RGB chromatic
    /// dispersion and a trailing spectral rainbow.
    Prism,
    /// Characters briefly tumble through cryptographic and musical glyphs
    /// before snapping back into source with an accent lock-in spark.
    Decipher,
    /// Code cools from white-hot forge light through molten orange and
    /// crimson embers while tiny Braille sparks rise through the gaps.
    Thermal,
    /// Alternating lines recoil horizontally on a damped spring with
    /// directional motion-blur trails before snapping back into place.
    Elastic,
}

impl_ladder_enum! {
    EvalAnimation, pub(super) LADDER, fallback: 0, trim: false, pub(super) step;
    Normal => ("normal", "normal"),
    FadeFast => ("fade fast", "fade-fast"),
    FadeMedium => ("fade medium", "fade-medium"),
    FadeSlow => ("fade slow", "fade-slow"),
    Swipe => ("swipe", "swipe"),
    Zap => ("zap", "zap"),
    Steps => ("steps", "steps"),
    Glitch => ("glitch", "glitch"),
    Wave => ("wave", "wave"),
    Shockwave => ("shockwave", "shockwave"),
    Prism => ("prism", "prism"),
    Decipher => ("decipher", "decipher"),
    Thermal => ("thermal", "thermal"),
    Elastic => ("elastic", "elastic"),
}

/// How the beat line under the header moves. The line is a thin strip the
/// width of the screen that keeps the studio's pulse visible from across
/// the room: it follows the same clock the header's beat dot reads and the
/// theme's own colours, whatever they are.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BeatLineStyle {
    /// No strip at all.
    #[default]
    Off,
    /// The whole line breathes on each beat, brightest on the downbeat.
    Pulse,
    /// A bright segment travels the line once per cycle.
    Travel,
    /// A wave of block heights rolls along the line, swelling on the beat.
    Wave,
}

impl_ladder_enum! {
    BeatLineStyle, pub(super) LADDER, fallback: 0, trim: false, pub(super) step;
    Off => ("off", "off"),
    Pulse => ("pulse", "pulse"),
    Travel => ("travel", "travel"),
    Wave => ("wave", "wave"),
}

/// When the editor marks what the syntax checker finds.
///
/// Whatever the mode, an update runs the check itself and refuses a score
/// with an error, and the refusal is said in the footer and written to the
/// log: an error that stops a score playing is never kept quiet.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SyntaxCheck {
    /// Checked a pause after typing stops, and marked where it is.
    #[default]
    Full,
    /// Not checked while typing; an update that is refused marks where,
    /// until the text is edited again.
    OnUpdate,
    /// Never marked in the editor; the footer and the log still say.
    Off,
}

impl_ladder_enum! {
    SyntaxCheck, pub(super) LADDER, fallback: 0, trim: false, pub(super) step;
    Full => ("full", "full"),
    OnUpdate => ("on update", "on-update"),
    Off => ("off", "off"),
}

/// What the studio does when another program saves the open score's file.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ExternalChanges {
    /// The file is read when it is opened, and never watched.
    #[default]
    Off,
    /// The editor takes the saved text.
    Sync,
    /// The editor takes the saved text, and the score plays it.
    SyncAndEvaluate,
}

impl_ladder_enum! {
    ExternalChanges, pub(super) LADDER, fallback: 0, trim: false, pub(super) step;
    Off => ("off", "off"),
    Sync => ("sync", "sync"),
    SyncAndEvaluate => ("sync & eval", "sync-eval"),
}

/// How long a sounding mark lingers after its event ends.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HighlightFade {
    /// Whatever the theme says; the built-in themes let go over 0.3 s.
    #[default]
    Theme,
    Off,
    Short,
    Medium,
    Long,
    Slow,
    Slower,
    Slowest,
}

impl_ladder_enum! {
    HighlightFade, pub(super) LADDER, fallback: 0, trim: false, pub(super) step;
    Theme => ("theme's own", "theme"),
    Off => ("off", "off"),
    Short => ("150 ms", "150ms"),
    Medium => ("300 ms", "300ms"),
    Long => ("600 ms", "600ms"),
    Slow => ("1 s", "1s"),
    Slower => ("2 s", "2s"),
    Slowest => ("3 s", "3s"),
}

impl HighlightFade {
    /// Seconds, or `None` for the theme's own.
    pub fn seconds(self) -> Option<f32> {
        match self {
            Self::Theme => None,
            Self::Off => Some(0.0),
            Self::Short => Some(0.15),
            Self::Medium => Some(0.3),
            Self::Long => Some(0.6),
            Self::Slow => Some(1.0),
            Self::Slower => Some(2.0),
            Self::Slowest => Some(3.0),
        }
    }

    fn ladder_index(self) -> u8 {
        Self::LADDER
            .iter()
            .position(|candidate| *candidate == self)
            .unwrap_or(0) as u8
    }
}

/// How much process and machine detail the header draws, from nothing to
/// everything the studio can measure about itself.
///
/// The header competes for width with the transport, the scene strip and
/// the set's name, so what it shows by default is deliberately small: the
/// question "is this stuck" only needs rustel's own CPU, its memory, and
/// the frame clock. The questions past that - "is it me or is the machine
/// busy elsewhere", "is the engine keeping up with its deadline" - are for
/// a tuning session rather than a glance mid-set, so they wait for this
/// setting instead of a wider terminal.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MetricDetail {
    /// No process or machine counters in the header at all - a
    /// performance screen that would rather say nothing about the
    /// machine running it than something.
    None,
    /// rustel's own CPU share, resident memory, and the frame clock. This
    /// is enough to tell "stuck" from "working". It says nothing about the
    /// rest of the machine.
    Basic,
    /// Basic, plus the whole machine's CPU beside rustel's own: the
    /// number that answers "is it me or is the laptop busy elsewhere",
    /// sampled on the same rate-limited tick as the process reading so it
    /// costs nothing extra to keep around.
    ///
    /// The default, because the question it answers is the one asked
    /// during a set - a studio that reports only its own share leaves a
    /// player watching a low number while the machine underneath them is
    /// pinned, and nothing on the screen says so. Anyone who wants the
    /// quieter header has a setting; nobody has to find one to learn
    /// their laptop is busy.
    #[default]
    Advanced,
    /// Everything the header can show: Advanced, plus real-time engine
    /// pressure - DSP and scheduler load, active voices, cover time -
    /// the deadline detail a tuning session wants and a glance during a
    /// set does not.
    Full,
}

impl_ladder_enum! {
    MetricDetail, pub(super) LADDER, fallback: 0, trim: false, pub(super) step;
    None => ("none", "none"),
    Basic => ("basic", "basic"),
    Advanced => ("advanced", "advanced"),
    Full => ("full", "full"),
}

impl MetricDetail {
    /// Whether the header draws rustel's own process counters and the
    /// frame clock at all.
    pub fn shows_process(self) -> bool {
        !matches!(self, Self::None)
    }

    /// Whether the header adds the machine-wide CPU beside rustel's own.
    pub fn shows_machine(self) -> bool {
        matches!(self, Self::Advanced | Self::Full)
    }

    /// Whether the header adds real-time engine pressure.
    pub fn shows_pressure(self) -> bool {
        matches!(self, Self::Full)
    }
}

/// How much decoded PCM the sample browser may keep that the sounding
/// score does not name.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PreviewBudget {
    Small,
    #[default]
    Medium,
    Standard,
    Large,
    Huge,
    Unlimited,
}

impl_ladder_enum! {
    PreviewBudget, pub(super) LADDER, fallback: 1, trim: false, pub(super) step;
    Small => ("32 MiB", "32mib"),
    Medium => ("64 MiB", "64mib"),
    Standard => ("128 MiB", "128mib"),
    Large => ("256 MiB", "256mib"),
    Huge => ("512 MiB", "512mib"),
    Unlimited => ("no cap", "off"),
}

impl PreviewBudget {
    /// Bytes, or zero for no ceiling.
    pub fn bytes(self) -> usize {
        match self {
            Self::Small => 32 * 1024 * 1024,
            Self::Medium => 64 * 1024 * 1024,
            Self::Standard => 128 * 1024 * 1024,
            Self::Large => 256 * 1024 * 1024,
            Self::Huge => 512 * 1024 * 1024,
            Self::Unlimited => 0,
        }
    }
}

/// The most one sound may hold.
///
/// A guard against a file that is not music - a folder holding a disk
/// image, a URL that never ends - rather than a memory policy, so its rungs
/// are generous. What actually bounds resident audio is the preview budget
/// beside it, and what a score names is never dropped.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SampleCeiling {
    Tight,
    Modest,
    #[default]
    Roomy,
    Wide,
    Vast,
}

impl_ladder_enum! {
    SampleCeiling, pub(super) LADDER, fallback: 2, trim: false, pub(super) step;
    Tight => ("64 MiB", "64mib"),
    Modest => ("128 MiB", "128mib"),
    Roomy => ("256 MiB", "256mib"),
    Wide => ("512 MiB", "512mib"),
    Vast => ("1 GiB", "1gib"),
}

impl SampleCeiling {
    pub fn bytes(self) -> usize {
        match self {
            Self::Tight => 64 * 1024 * 1024,
            Self::Modest => 128 * 1024 * 1024,
            Self::Roomy => rustel_audio::DEFAULT_SAMPLE_PCM_BYTES,
            Self::Wide => 512 * 1024 * 1024,
            Self::Vast => rustel_audio::MAX_SAMPLE_PCM_BYTES,
        }
    }

    /// Roughly how long a sound this holds, said in the units a musician
    /// counts in: 48 kHz float stereo, which is what a modern take is.
    pub fn minutes(self) -> f32 {
        const BYTES_A_SECOND: f32 = 48_000.0 * 2.0 * 4.0;
        self.bytes() as f32 / BYTES_A_SECOND / 60.0
    }
}

/// The most one video file may hold.
///
/// A video's picture is most of its bytes and its sound little, so the file
/// has a ceiling apart from the sound's. The whole file stays in memory
/// while it decodes, which is what the top rung guards.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum VideoCeiling {
    Small,
    #[default]
    Standard,
    Large,
    Huge,
    Vast,
}

impl_ladder_enum! {
    VideoCeiling, pub(super) LADDER, fallback: 1, trim: false, pub(super) step;
    Small => ("128 MiB", "128mib"),
    Standard => ("256 MiB", "256mib"),
    Large => ("512 MiB", "512mib"),
    Huge => ("1 GiB", "1gib"),
    Vast => ("2 GiB", "2gib"),
}

impl VideoCeiling {
    pub fn bytes(self) -> usize {
        match self {
            Self::Small => 128 * 1024 * 1024,
            Self::Standard => rustel_runtime::DEFAULT_VIDEO_FILE_BYTES,
            Self::Large => 512 * 1024 * 1024,
            Self::Huge => 1024 * 1024 * 1024,
            Self::Vast => rustel_runtime::MAX_VIDEO_FILE_BYTES,
        }
    }
}

/// How long after the last sample preview unused decoded PCM is dropped.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum UnusedSampleIdle {
    Quick,
    #[default]
    Standard,
    Slow,
    Long,
    Never,
}

impl_ladder_enum! {
    UnusedSampleIdle, pub(super) LADDER, fallback: 1, trim: false, pub(super) step;
    Quick => ("15 s", "15s"),
    Standard => ("30 s", "30s"),
    Slow => ("1 min", "1min"),
    Long => ("5 min", "5min"),
    Never => ("never", "off"),
}

impl UnusedSampleIdle {
    /// Idle pause, or zero to never drop by time.
    pub fn duration(self) -> std::time::Duration {
        match self {
            Self::Quick => std::time::Duration::from_secs(15),
            Self::Standard => std::time::Duration::from_secs(30),
            Self::Slow => std::time::Duration::from_secs(60),
            Self::Long => std::time::Duration::from_secs(300),
            Self::Never => std::time::Duration::ZERO,
        }
    }
}

/// How often the screen is repainted while something is moving.
///
/// Sixty a second is what a meter riding a sound wants, and on a machine
/// with cores to spare it costs nothing worth counting. It is also, while
/// a set plays, the single biggest thing the studio asks of the
/// processor: the screen is repainted at that rate whether or not
/// anything on it is a visualizer - measured on one machine, the drawing
/// took more of a core than thirty lanes of sounding DSP did. A player
/// who wants those cycles for the sound can have them here.
///
/// Nothing about the audio changes with it. The score is scheduled on the
/// engine's own thread and the mix is rendered in the device's callback,
/// neither of which is paced by this; what slows is how often a meter, a
/// highlight or a scope catches up with them. Typing is not paced by it
/// either: a keystroke paints at once, playing or stopped.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FrameRate {
    Quadruple,
    Double,
    #[default]
    Smooth,
    Half,
    Quarter,
    Thrift,
}

impl_ladder_enum! {
    FrameRate, pub(super) LADDER, fallback: 0, trim: false, pub(super) step;
    Quadruple => ("240 fps", "240"),
    Double => ("120 fps", "120"),
    Smooth => ("60 fps \u{b7} smooth", "60"),
    Half => ("30 fps", "30"),
    Quarter => ("15 fps", "15"),
    Thrift => ("8 fps \u{b7} thrifty", "8"),
}

impl FrameRate {
    /// How long one frame is allowed to take.
    ///
    /// The two rungs above 60 are asked for rather than promised: a frame
    /// is a screenful of escape codes down a pipe, and past the glass's
    /// own refresh the terminal is the thing that cannot keep up. They
    /// are here because a fast terminal on a fast display can, and the
    /// studio should not be the one saying no.
    pub fn interval(self) -> std::time::Duration {
        match self {
            Self::Quadruple => std::time::Duration::from_micros(4_167),
            Self::Double => std::time::Duration::from_micros(8_333),
            Self::Smooth => std::time::Duration::from_micros(16_667),
            Self::Half => std::time::Duration::from_micros(33_333),
            Self::Quarter => std::time::Duration::from_micros(66_667),
            Self::Thrift => std::time::Duration::from_micros(125_000),
        }
    }
}

/// When a launch - a pad, an update - takes effect.
///
/// Off by default, so a launch sounds at once: a wait before the first
/// sound looks like a missed key press. The line options are one row of
/// the sheet away, and the countdown chip shows the wait when one is on.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Quantise {
    #[default]
    Off,
    /// A quarter cycle.
    Beat,
    Cycle,
    /// Every this many cycles.
    Phrase(u8),
}

impl Quantise {
    pub fn label(self) -> String {
        match self {
            Self::Off => "off · immediate".to_owned(),
            Self::Beat => "beat".to_owned(),
            Self::Cycle => "cycle".to_owned(),
            Self::Phrase(cycles) => format!("{cycles} cycles"),
        }
    }

    pub fn key(self) -> String {
        match self {
            Self::Off => "off".to_owned(),
            Self::Beat => "beat".to_owned(),
            Self::Cycle => "cycle".to_owned(),
            Self::Phrase(cycles) => cycles.to_string(),
        }
    }

    pub fn parse(text: &str) -> Self {
        match text {
            "off" => Self::Off,
            "beat" => Self::Beat,
            // `1` is a cycle by another name - the number a phrase is
            // counted in, with one of them in it.
            "cycle" | "1" => Self::Cycle,
            other => other
                .parse::<u8>()
                .ok()
                .filter(|cycles| *cycles >= 2)
                .map_or_else(Self::default, Self::Phrase),
        }
    }

    /// Cycles per line, `None` for immediate.
    pub fn unit_cycles(self) -> Option<f64> {
        match self {
            Self::Off => None,
            Self::Beat => Some(0.25),
            Self::Cycle => Some(1.0),
            Self::Phrase(cycles) => Some(f64::from(cycles)),
        }
    }

    pub(super) const LADDER: [Quantise; 6] = [
        Quantise::Off,
        Quantise::Beat,
        Quantise::Cycle,
        Quantise::Phrase(2),
        Quantise::Phrase(4),
        Quantise::Phrase(8),
    ];

    pub(super) fn step(self, forwards: bool) -> Self {
        step_ladder(&Self::LADDER, self, 2, forwards)
    }
}

/// How long typing must pause before an auto evaluate applies the text.
///
/// Half a second by default: a burst of keys costs one apply, and a hand
/// still on the keys is still writing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TypingPause {
    Short,
    #[default]
    Medium,
    Long,
    Slow,
}

impl_ladder_enum! {
    TypingPause, pub(super) LADDER, fallback: 0, trim: false, pub(super) step;
    Short => ("250 ms", "250ms"),
    Medium => ("500 ms", "500ms"),
    Long => ("1 s", "1s"),
    Slow => ("2 s", "2s"),
}

impl TypingPause {
    pub fn duration(self) -> std::time::Duration {
        match self {
            Self::Short => std::time::Duration::from_millis(250),
            Self::Medium => std::time::Duration::from_millis(500),
            Self::Long => std::time::Duration::from_secs(1),
            Self::Slow => std::time::Duration::from_secs(2),
        }
    }
}

/// How a start or an edit meets sounds that are still loading.
///
/// Wait by default: a first bar that plays its sounds whole is worth the
/// moment a download takes. Async skips a note that misses its time.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LoadMode {
    /// A start waits for the sounds of its first window and begins on
    /// cycle zero; an edit naming a sound not ready keeps the last score
    /// playing until it is.
    #[default]
    Wait,
    /// Starts and edits land at once, and a note whose sound is still
    /// loading is skipped.
    Async,
}

impl LoadMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Wait => "wait",
            Self::Async => "async",
        }
    }

    pub fn key(self) -> &'static str {
        self.label()
    }

    /// Anything unreadable is the default. `strudel-like` also reads as
    /// async.
    pub fn parse(text: &str) -> Self {
        match text {
            "async" | "strudel-like" => Self::Async,
            _ => Self::Wait,
        }
    }

    pub(super) fn step(self) -> Self {
        match self {
            Self::Wait => Self::Async,
            Self::Async => Self::Wait,
        }
    }
}

/// The next choice on a port row: off, then each port, then off.
///
/// Used by the devices panel's MIDI tab, where the clock ports are chosen
/// now. They lived on this sheet, a page away from the ports they name and
/// from the boxes that decide whether those ports may be opened at all.
pub(crate) fn step_port(
    current: &Option<String>,
    ports: &[String],
    forwards: bool,
) -> Option<String> {
    let index = current
        .as_ref()
        .and_then(|name| ports.iter().position(|port| port == name))
        .map(|index| index + 1)
        .unwrap_or(0);
    let next = wrap_step(index, ports.len() + 1, forwards);
    (next > 0).then(|| ports[next - 1].clone())
}

/// A gamepad axis, as a mapping slot names it: which stick, on whichever
/// pad is plugged in. Held a little it walks the fader that slot drives,
/// held all the way it runs - a stick springs back to the middle, so it
/// pushes rather than pointing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum StickAxis {
    Off,
    /// The left stick, side to side - where a thumb rests on every pad.
    #[default]
    X1,
    Y1,
    X2,
    Y2,
}

impl_ladder_enum! {
    StickAxis, pub ALL, fallback: 0, trim: true, pub step;
    Off => ("off", "off"),
    X1 => ("x1 · left stick ↔", "x1"),
    Y1 => ("y1 · left stick ↕", "y1"),
    X2 => ("x2 · right stick ↔", "x2"),
    Y2 => ("y2 · right stick ↕", "y2"),
}

impl StickAxis {
    /// The axis as the pad numbers it: 0 to 3, or none for off.
    pub fn index(self) -> Option<usize> {
        match self {
            Self::Off => None,
            Self::X1 => Some(0),
            Self::Y1 => Some(1),
            Self::X2 => Some(2),
            Self::Y2 => Some(3),
        }
    }

    pub fn from_index(index: usize) -> Self {
        match index {
            0 => Self::X1,
            1 => Self::Y1,
            2 => Self::X2,
            3 => Self::Y2,
            _ => Self::Off,
        }
    }

    /// Up and down: the page reads down as positive, and a thumb pushed
    /// up should raise a slider, so these run the other way.
    pub fn is_vertical(self) -> bool {
        matches!(self, Self::Y1 | Self::Y2)
    }
}

/// A MIDI control, as a mapping slot names it: a control change number on
/// one channel, or on any. A knob stays where it is put, so it points
/// rather than pushing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SliderCc {
    pub controller: u8,
    pub channel: Option<u8>,
}

impl SliderCc {
    /// The mod wheel, on any channel: the one knob every keyboard has.
    pub const DEFAULT: Self = Self {
        controller: 1,
        channel: None,
    };

    pub fn label(self) -> String {
        match self.channel {
            Some(channel) => format!("cc{} · ch{channel}", self.controller),
            None => format!("cc{} · any channel", self.controller),
        }
    }

    /// The preferences' spelling: `cc74/ch2`, or `cc1` for any channel.
    pub fn key(self) -> String {
        match self.channel {
            Some(channel) => format!("cc{}/ch{channel}", self.controller),
            None => format!("cc{}", self.controller),
        }
    }

    /// `off` is none; anything unreadable is the default.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text == "off" {
            return None;
        }
        let (cc, channel) = text.split_once('/').unwrap_or((text, ""));
        let controller = cc.strip_prefix("cc").and_then(|n| n.parse::<u8>().ok());
        let channel = channel
            .strip_prefix("ch")
            .and_then(|n| n.parse::<u8>().ok());
        Some(controller.map_or(Self::DEFAULT, |controller| Self {
            controller: controller.min(127),
            channel,
        }))
    }

    pub fn matches(self, controller: u8, channel: u8) -> bool {
        self.controller == controller && self.channel.is_none_or(|own| own == channel)
    }

    /// The next control number along, on the same channel, round the end.
    pub fn step(self, forwards: bool) -> Self {
        Self {
            controller: if forwards {
                (self.controller + 1) % 128
            } else {
                (self.controller + 127) % 128
            },
            channel: self.channel,
        }
    }
}

/// What a controller's position means to the fader it drives.
///
/// A knob that is physically at a quarter turn and a fader that is at
/// four thousand disagree the moment a set is opened, and something has
/// to give. Which answer is right depends on the hardware, and the
/// hardware differs per slot - an encoder on one, a sprung fader on the
/// next - so this is a property of the slot, not of the studio.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Takeover {
    /// The fader moves the way the knob turned, not to where it points:
    /// each turn carries the fader the share of its remaining travel that
    /// the turn covered of the knob's, so the two run out together and the
    /// fader lands on the end exactly as the knob reaches it. Never jumps,
    /// and never feels dead: the default, because it is the only one that
    /// is both.
    #[default]
    Scaled,
    /// The knob's position IS the value. Immediate, and jumps on the
    /// first touch after a set is opened.
    Jump,
    /// The message is a nudge, not a position: 64 is still, and each unit
    /// either side is a notch. For an endless encoder set to relative in
    /// the hardware - where it is the only one that works at all.
    Relative,
}

impl_ladder_enum! {
    Takeover, pub ALL, fallback: 0, trim: true, pub step;
    Scaled => ("scaled - follows the turn, never jumps", "scaled"),
    Jump => ("jump - the knob's position is the value", "jump"),
    Relative => ("relative - an endless encoder's notches", "relative"),
}

impl Takeover {
    /// The word a slot box has room for.
    pub fn chip(self) -> &'static str {
        self.key()
    }
}

/// How many controls a player can assign. Twelve is a bank of knobs on
/// the boxes people actually own, and enough to reach for mid-set without
/// hunting.
pub const MAPPING_SLOTS: usize = 12;

/// What drives one mapping slot.
///
/// There is no factory map, because controllers do not agree: a Maschine's
/// faders are CC 70-77, a Launchkey's are CC 90-93, a nanoKONTROL's are
/// CC 0-7. A slot learns its control instead: press Enter on the slot and
/// move the control.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MappingSource {
    /// A MIDI control change, on one channel or on any.
    Knob(SliderCc),
    /// A gamepad axis, on whichever pad pushes it furthest.
    Stick(StickAxis),
}

impl MappingSource {
    /// What the slot says it is bound to.
    pub fn label(self) -> String {
        match self {
            Self::Knob(knob) => knob.label(),
            Self::Stick(axis) => axis.label().to_owned(),
        }
    }

    /// Short enough for a slot box: `cc74·2`, `x1`.
    pub fn chip(self) -> String {
        match self {
            Self::Knob(knob) => match knob.channel {
                Some(channel) => format!("cc{}\u{00b7}{channel}", knob.controller),
                None => format!("cc{}", knob.controller),
            },
            Self::Stick(axis) => axis.key().to_owned(),
        }
    }

    /// The preferences' spelling: `cc74/ch2`, or `x1`.
    pub fn key(self) -> String {
        match self {
            Self::Knob(knob) => knob.key(),
            Self::Stick(axis) => axis.key().to_owned(),
        }
    }

    /// `off` and anything unreadable is nothing bound. A `cc` spelling is
    /// a knob; an axis name is a stick.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() || text == "off" {
            return None;
        }
        if text.starts_with("cc") {
            return SliderCc::parse(text).map(Self::Knob);
        }
        // Strict, unlike the axis row's own reader: an unreadable slot is
        // nothing bound, not silently the left stick driving a fader.
        StickAxis::ALL
            .into_iter()
            .find(|axis| *axis != StickAxis::Off && axis.key() == text)
            .map(Self::Stick)
    }
}

/// Score formatting settings: the transpiler's [`rustel_runtime::FormatOptions`]
/// plus whether saving a scene formats it automatically.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FormatSettings {
    pub options: rustel_runtime::FormatOptions,
    pub format_on_save: bool,
}

impl FormatSettings {
    pub fn indent_label(self) -> String {
        if self.options.use_tabs {
            "tabs".to_owned()
        } else if self.options.indent_width == 1 {
            "1 space".to_owned()
        } else {
            format!("{} spaces", self.options.indent_width)
        }
    }

    pub fn step_indent(&mut self, forwards: bool) {
        const LADDER: [(bool, usize); 3] = [(false, 2), (false, 4), (true, 2)];
        let current = (self.options.use_tabs, self.options.indent_width);
        let at = LADDER.iter().position(|&item| {
            if item.0 {
                current.0
            } else {
                !current.0 && current.1 == item.1
            }
        });
        let next = match at {
            Some(index) => wrap_step(index, LADDER.len(), forwards),
            None => usize::from(forwards),
        };
        self.options.use_tabs = LADDER[next].0;
        if !LADDER[next].0 {
            self.options.indent_width = LADDER[next].1;
        }
    }

    pub fn step_line_width(&mut self, forwards: bool) {
        const LADDER: [usize; 4] = [60, 80, 100, 120];
        let current = self.options.line_width;
        self.options.line_width = if forwards {
            LADDER
                .into_iter()
                .find(|&width| width > current)
                .unwrap_or(LADDER[0])
        } else {
            LADDER
                .into_iter()
                .rev()
                .find(|&width| width < current)
                .unwrap_or(LADDER[LADDER.len() - 1])
        };
    }

    pub fn step_chain_style(&mut self, forwards: bool) {
        self.options.chain_style = step_ladder(
            &rustel_runtime::ChainStyle::ALL,
            self.options.chain_style,
            0,
            forwards,
        );
    }

    pub fn step_lane_spacing(&mut self, forwards: bool) {
        self.options.blank_lines_between_lanes = step_ladder(
            &rustel_runtime::LaneSpacing::ALL,
            self.options.blank_lines_between_lanes,
            0,
            forwards,
        );
    }
}

/// The switches, as remembered.
///
/// `PartialEq` and not `Eq`: the limiter's ceiling is a decibel figure,
/// and the sheet only ever asks whether something changed.
#[derive(Clone, Debug, PartialEq)]
pub struct UiSettings {
    /// Shortcut conflict profile. None follows the detected terminal; an
    /// override changes shortcut defaults without claiming extra capabilities.
    pub terminal_profile: Option<String>,
    pub editor_keybindings: EditorKeybindings,
    pub vim_mappings_path: Option<String>,
    /// Whether plain j k h l move lists and menus while Vim editor keys
    /// are on. The arrows always work.
    pub vim_list_navigation: bool,
    /// Whether Vim yanks and deletes also fill the system clipboard, and
    /// `p` puts a newer copy from it. Off keeps them in Vim's register.
    pub vim_clipboard: bool,
    pub rendering: RenderingMode,
    /// How often the screen is repainted while something moves.
    pub frame_rate: FrameRate,
    /// Show folder paths in file status messages, rather than only filenames.
    pub show_full_paths: bool,
    pub quantise: Quantise,
    /// Whether a score edit applies itself once typing pauses. Off by
    /// default: update is a deliberate press, and a studio that changed
    /// the music on its own while somebody typed would be a surprise the
    /// first time and a nuisance after.
    pub auto_evaluate: bool,
    /// How long typing must pause before it does.
    pub typing_pause: TypingPause,
    /// What the studio does when another program saves the open score's
    /// file. Off by default: reading the file again is opted into.
    pub external_changes: ExternalChanges,
    /// Whether an update renames the score's file from its `@title` and `@lang` fields.
    /// Off by default: a file's name is the player's own arrangement, and
    /// files that moved on their own would be a surprise the first time.
    pub sync_name_from_metadata: bool,
    pub load_mode: LoadMode,
    /// MIDI clock out, by port; none to send none.
    pub clock_out: Option<String>,
    /// MIDI clock in, by port; none to keep the studio's own clock.
    pub clock_in: Option<String>,
    /// Global and per-port MIDI output latency offsets, in milliseconds.
    pub midi_offsets: rustel_runtime::midi_bridge::MidiOffsets,
    pub animation: bool,
    pub highlights: bool,
    pub evaluation_flash: EvaluationFlashMode,
    /// How the evaluation flash moves over the code it ran.
    pub evaluation_animation: EvalAnimation,
    /// A finished recording has its leading and trailing silence cut before
    /// it is saved. On by default: the silence around a take is the count-in
    /// and the wait for the next one, not part of the performance.
    pub trim_recordings: bool,
    /// How long a sounding mark lingers after its event.
    pub highlight_fade: HighlightFade,
    /// How much process and machine detail the header draws.
    pub metric_detail: MetricDetail,
    /// The output buffer size: the one latency knob, in frames, like a
    /// DAW's buffer selector - 32, 128, 256 and the rest.
    pub output_latency: OutputLatency,
    /// Default voice policy, unless the score sets its own limit.
    pub max_polyphony: usize,
    pub piano_sound: crate::PianoSound,
    pub piano_volume: u16,
    /// Whether a set STARTS with a brickwall on the output. Off by
    /// default, because it costs its lookahead in latency on everything
    /// that plays, and without it the output is still clipped at full
    /// scale.
    ///
    /// The studio's default, not a set's: it decides whether a set that
    /// has never said anything opens with a limiter on its desk. A set
    /// given one of its own keeps that, and turning this off afterwards
    /// does not take it away.
    ///
    /// One switch, on the first page, because "do I want a limiter" is
    /// the whole of the question most of the time. How it sounds and
    /// where it holds are on the General page, and on the set's own strip.
    pub master_limiter_on: bool,
    /// How that limiter works when it is switched on.
    ///
    /// Kept whether it is on or off - the same reason as the ceiling
    /// below - and kept as a character rather than an `Option` so the
    /// switch above has exactly one thing to say.
    pub master_limiter_character: rustel_audio::LimiterCharacter,
    /// Where that limiter holds, in dBFS. Kept whether it is on or off, so
    /// turning it off to hear something and on again brings back the
    /// ceiling that was set rather than the default.
    pub master_limiter_ceiling_db: f32,
    /// Bring the ceiling back up to full scale after limiting.
    ///
    /// On, because the alternative is that switching a limiter on makes a
    /// set quieter by exactly the headroom it was given, which reads as
    /// the limiter having broken the volume rather than having changed the
    /// sound. The gain is `1 / ceiling` and nothing else - the limiter has
    /// already promised nothing leaves above the ceiling, so it lands the
    /// ceiling on full scale and cannot pass it.
    pub master_limiter_makeup: bool,
    pub minimap: bool,
    /// Whether overflowing editor panes draw their scrollbars.
    pub show_scrollbars: bool,
    /// The set panel's side: docked at the right, beside the reference
    /// column, rather than at the left.
    pub set_panel_right: bool,
    /// The mixer panel's edge: a band across the top rather than the
    /// bottom.
    pub mixer_top: bool,
    /// The visuals panel's side: the outer edge on the right, or the left.
    /// Where each visuals dock sits: a column down a side, or a band
    /// across the top or the bottom.
    pub viz_edges: [crate::viz_panel::Edge; crate::viz_panel::DOCKS],
    /// The numbers down the left edge of the score.
    pub line_numbers: bool,
    /// Long lines continue on the next row, at each column's width,
    /// instead of running off the edge. On by default in the terminal.
    pub wrap: bool,
    pub master_scope: bool,
    pub brackets: bool,
    /// Shape requested through DECSCUSR when the active theme does not
    /// override it. The long-standing steady bar remains the default.
    pub caret_shape: CaretShape,
    /// When the editor marks what the checker finds: as it is typed, only
    /// where an update was refused, or never. An update refuses a score with
    /// an error the same way in every mode, and says why in the footer and
    /// the log: the setting is the studio's, not the engine's.
    pub syntax_check: SyntaxCheck,
    /// The language a new scene is written in, so its file's extension.
    pub default_language: Language,
    /// Score formatting rules (also editable under `"format"` in `studio.json`).
    pub format: FormatSettings,
    /// The log panel shows the studio's running commentary as well as the
    /// events worth interrupting a set for. Off, so the panel opens on
    /// what happened rather than on everything that happened.
    pub log_verbose: bool,
    /// What the examples tab hands over: one `$:` a voice, or the same
    /// voices folded into a single `$: stack(...)`.
    pub examples_stack: bool,
    /// Whether moving through the browser's lists of things to hear - the
    /// samples, chords and scales tabs - plays each row the cursor lands on.
    /// Off by default: sound on every arrow is opted into.
    pub auto_preview: bool,
    /// Whether Hydra's backdrop averages the pixels it scales down, or picks
    /// one of them. Costs the same either way; it is purely how it looks.
    pub backdrop_smoothing: bool,
    /// Smooth direct gain, cutoff and resonance slider mouse changes in the
    /// audio engine.
    pub slider_smoothing: bool,
    /// Equal distance means equal frequency ratios for direct Hz controls.
    pub frequency_slider_log: bool,
    /// The twelve mapping slots, in order. Slot `n` drives the `n`th
    /// slider of the evaluated score - the `n`th fader on the mixer's
    /// desk - so a mapping outlives the score that was open when it was
    /// made. Nothing is bound until a player learns it.
    pub mappings: [Option<MappingSource>; MAPPING_SLOTS],
    /// What each slot's controller position means to its fader. Per slot,
    /// because the hardware is: an endless encoder on one and a sprung
    /// fader on the next want opposite answers.
    pub takeover: [Takeover; MAPPING_SLOTS],
    /// Explicit permission for score-requested `sN.initCam()` capture. Web
    /// images do not depend on this switch.
    #[cfg(feature = "hydra")]
    pub hydra_webcam: bool,
    /// How strongly score backdrops and native theme effects appear, as a
    /// percentage. The code has to stay readable over either renderer, so it
    /// is a knob rather than a constant. Whole percent, because that is what
    /// the sheet shows and what the preferences file should say.
    pub backdrop_opacity: u8,
    /// How solid everything the interface painted for itself is over the
    /// picture - the header, the footer, the pane separator, the minimap, a
    /// panel, a highlight.
    ///
    /// This value is the opacity of the interface, so it runs the opposite way
    /// to `backdrop_opacity`: a hundred is a solid interface with the picture
    /// strictly behind it, and lower lets the sketch come through the chrome.
    pub interface_opacity: u8,
    /// How solid the code area itself is over the picture. Its own number,
    /// apart from the chrome's: the score is read for minutes at a time
    /// while the header is glanced at, and the two want different amounts
    /// of picture behind them. Runs the interface's way - a hundred is a
    /// solid code area with the picture strictly behind it.
    pub editor_opacity: u8,
    /// How the beat line under the header moves, when it is there at all.
    pub beat_line: BeatLineStyle,
    /// The stage and the status bar hidden: the score fills the frame, open
    /// panels float over it and the visuals docks close. Not written to the
    /// preferences file: opening the studio into a stripped-down window
    /// nobody asked for is not a kindness. Independent of
    /// [`Self::show_menu`], [`Self::show_header`] and [`Self::show_footer`]:
    /// those are the player's lasting chrome, and leaving zen restores them.
    pub zen: bool,
    /// The File / Edit menu bar along the top. On by default; remembered.
    pub show_menu: bool,
    /// The rustel PLAYING tempo line. On by default; remembered. Not the
    /// menu bar, and not the scene tabs.
    pub show_header: bool,
    /// The footer's meter, orbits and device chips. On by default; remembered.
    /// Off still keeps the notices and the status line with the caret's
    /// line:column.
    pub show_footer: bool,
    /// Ceiling on decoded PCM the sounding score does not name.
    pub preview_budget: PreviewBudget,
    /// The most one sound may hold before it is refused as not-music.
    pub sample_ceiling: SampleCeiling,
    /// The most one video file may hold before it is refused.
    pub video_ceiling: VideoCeiling,
    /// After this long without a sample preview, unused decoded PCM is dropped.
    pub unused_sample_idle: UnusedSampleIdle,
    /// Whether an imported source is fetched into the cache in the
    /// background rather than on the first note that needs it.
    pub precache_sources: bool,
    /// The reference categories the browse list and the suggestions hide.
    pub reference_hidden: Vec<Category>,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            terminal_profile: None,
            editor_keybindings: EditorKeybindings::Default,
            vim_mappings_path: None,
            vim_list_navigation: true,
            vim_clipboard: false,
            rendering: RenderingMode::Automatic,
            frame_rate: FrameRate::default(),
            show_full_paths: false,
            quantise: Quantise::Off,
            auto_evaluate: false,
            typing_pause: TypingPause::Medium,
            external_changes: ExternalChanges::Off,
            sync_name_from_metadata: true,
            load_mode: LoadMode::Wait,
            clock_out: None,
            clock_in: None,
            midi_offsets: rustel_runtime::midi_bridge::MidiOffsets::default(),
            animation: true,
            highlights: true,
            evaluation_flash: EvaluationFlashMode::Full,
            evaluation_animation: EvalAnimation::Normal,
            trim_recordings: true,
            highlight_fade: HighlightFade::Theme,
            metric_detail: MetricDetail::Basic,
            master_limiter_on: false,
            output_latency: OutputLatency::Automatic,
            max_polyphony: rustel_audio::MAX_POLYPHONY,
            piano_sound: crate::PianoSound::default(),
            piano_volume: crate::piano::DEFAULT_PIANO_VOLUME,
            master_limiter_character: rustel_audio::LimiterCharacter::default(),
            master_limiter_ceiling_db: MASTER_LIMITER_DEFAULT_CEILING_DB,
            master_limiter_makeup: true,
            minimap: false,
            show_scrollbars: true,
            set_panel_right: true,
            mixer_top: false,
            viz_edges: [crate::viz_panel::Edge::Right, crate::viz_panel::Edge::Top],
            line_numbers: true,
            wrap: true,
            master_scope: true,
            brackets: true,
            caret_shape: CaretShape::default(),
            syntax_check: SyntaxCheck::Full,
            default_language: Language::Strudel,
            format: FormatSettings::default(),
            log_verbose: false,
            examples_stack: false,
            auto_preview: false,
            backdrop_smoothing: false,
            slider_smoothing: false,
            frequency_slider_log: true,
            mappings: [None; MAPPING_SLOTS],
            takeover: [Takeover::default(); MAPPING_SLOTS],
            #[cfg(feature = "hydra")]
            hydra_webcam: false,
            backdrop_opacity: BACKDROP_OPACITY_DEFAULT,
            interface_opacity: INTERFACE_OPACITY_DEFAULT,
            editor_opacity: EDITOR_OPACITY_DEFAULT,
            beat_line: BeatLineStyle::Off,
            zen: false,
            show_menu: true,
            show_header: true,
            show_footer: true,
            preview_budget: PreviewBudget::Medium,
            sample_ceiling: SampleCeiling::default(),
            video_ceiling: VideoCeiling::default(),
            unused_sample_idle: UnusedSampleIdle::Standard,
            precache_sources: false,
            reference_hidden: Vec::new(),
        }
    }
}

impl UiSettings {
    /// The studio's own limiter, composed from the rows that edit it, or
    /// `None` while the switch is off.
    ///
    /// Three rows rather than one value because the ceiling and the
    /// character have to outlive being switched off: a player who set -6
    /// and then turned the limiter off to hear something wants -6 back,
    /// not the default, and one `Option<LimiterSettings>` has nowhere to
    /// keep it.
    pub fn master_limiter(&self) -> Option<rustel_audio::LimiterSettings> {
        self.master_limiter_on.then(|| self.limiter_default())
    }

    /// The ceiling and character the studio hands out - what a set's own
    /// limiter starts from, whether or not the switch above is on.
    ///
    /// A set being given a limiter from the desk is the player asking for
    /// one now; the switch answers a different question, which is whether
    /// sets come with one already.
    pub fn limiter_default(&self) -> rustel_audio::LimiterSettings {
        rustel_audio::LimiterSettings {
            threshold_db: self.master_limiter_ceiling_db,
            character: self.master_limiter_character,
        }
    }
    /// Whether the reference lists `category`.
    pub fn shows_category(&self, category: Category) -> bool {
        !self.reference_hidden.contains(&category)
    }

    /// The hidden categories, in [`Category::ALL`] order.
    pub fn hidden_categories(&self) -> impl Iterator<Item = Category> + '_ {
        Category::ALL
            .into_iter()
            .filter(|category| !self.shows_category(*category))
    }

    /// Make the switches current; the tier is set by the caller, who knows
    /// the terminal.
    pub fn apply(&self) {
        ANIMATION.store(self.animation, Ordering::Relaxed);
        HIGHLIGHTS.store(self.highlights, Ordering::Relaxed);
        HIGHLIGHT_FADE.store(self.highlight_fade.ladder_index(), Ordering::Relaxed);
        MINIMAP.store(self.minimap, Ordering::Relaxed);
        SET_PANEL_RIGHT.store(self.set_panel_right, Ordering::Relaxed);
        MASTER_SCOPE.store(self.master_scope, Ordering::Relaxed);
        BRACKETS.store(self.brackets, Ordering::Relaxed);
        examples_format::set_stack(self.examples_stack);
    }
}
