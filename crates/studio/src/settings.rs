//! Studio settings and the settings sheet.
//!
//! `schema` defines the preference types, value ladders, and process-wide
//! display switches; `model` holds view projections and row geometry; `view`
//! draws the sheet; this module owns sheet state and navigation.

mod model;
mod schema;
#[cfg(test)]
mod tests;
mod view;

#[cfg(test)]
use view::render_keybind_rows;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::Widget;
use unicode_width::UnicodeWidthStr;

use rustel_runtime::{
    CapabilityRegistry, CapabilityReportContext, CapabilityReportV1, CapabilitySafetyFacts,
    EnginePressureSnapshot,
};

use super::devices::draw_border;
use super::editor::{EditorKeybindings, KeyboardCapabilities};
use super::engine::StudioDeviceInfo;
use super::graphics::{RenderingMode, Tier};
use super::keybinds::BindAction;
use super::prebake::{PrebakeRow, PrebakeScope};
use super::reference::Category;
use super::terminal::TerminalFeatures;
use super::theme::Theme;

#[cfg(feature = "vst")]
pub(super) use model::plugins_found;
#[cfg(feature = "vst")]
use model::vst_lines;
pub use model::{
    CollabPage, CollabServerRow, KeybindRow, MAPPING_COLUMNS, PermissionRow, PrecacheKind,
    PrecacheProgress, SettingsSheetView, SlotGrid, SlotView, SourceCacheProgress, SourceRow,
    format_cache_bytes, source_cache_state,
};
use model::{
    GroupRule, SLOT_HEIGHT, SourceLine, SourceSection, about_content_height, about_report,
    collab_lines, keybinds_footer_hint, source_lines, terminal_checklist, wrap_words,
};
#[cfg(feature = "vst")]
pub use model::{VstFilter, VstFilterState, VstFolder, VstPage, VstScanned};
pub(super) use schema::step_port;
pub use schema::{
    BeatLineStyle, EvalAnimation, EvaluationFlashMode, ExternalChanges, FormatSettings, FrameRate,
    HighlightFade, LoadMode, MAPPING_SLOTS, MappingSource, MetricDetail, OutputLatency,
    PreviewBudget, Quantise, SampleCeiling, SliderCc, StickAxis, SyntaxCheck, Takeover,
    TypingPause, UiSettings, UnusedSampleIdle, VideoCeiling, animation, brackets, examples_stack,
    highlight_fade, highlights, master_scope, minimap, set_panel_right,
};
use schema::{output_latency_readout, step_ladder, wrap_step};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Row {
    Rendering,
    /// How often the screen is repainted while something moves.
    FrameRate,
    ShowFullPaths,
    Quantise,
    /// Whether a score edit applies itself once typing pauses.
    AutoEvaluate,
    /// How long typing must pause before it does.
    TypingPause,
    /// What happens when another program saves the open score's file.
    ExternalChanges,
    /// Whether an update renames the score's file from its `@title` and `@lang` fields.
    SyncNameFromMetadata,
    /// How a start or an edit meets sounds still loading.
    LoadMode,
    Animation,
    Highlights,
    EvaluationFlash,
    /// How long a sounding mark lingers after its event.
    HighlightFade,
    /// How much process and machine detail the header draws.
    MetricDetail,
    /// The output buffer size - the one latency knob, like a DAW's
    /// buffer selector: 32, 128, 256 and the rest of the ladder.
    OutputLatency,
    MaxPolyphony,
    PianoSound,
    PianoVolume,
    /// Whether a set starts with a brickwall on the output. One switch,
    /// on the first page: a set given one of its own on the desk keeps
    /// that instead, and how the studio's own sounds is on the General page.
    MasterLimiter,
    /// The character that default works with, on the General page.
    MasterLimiterCharacter,
    /// The ceiling that default holds, in dBFS, on the General page.
    MasterLimiterCeiling,
    /// Whether that ceiling is brought back up to full scale.
    MasterLimiterMakeup,
    Minimap,
    ShowScrollbars,
    LineNumbers,
    Wrap,
    MasterScope,
    Brackets,
    CaretShape,
    /// When the editor marks the checker's findings: as they are typed,
    /// on an update, or never.
    SyntaxCheck,
    /// The language of a new scene.
    DefaultLanguage,
    FormatIndent,
    FormatLineWidth,
    FormatChainStyle,
    FormatLaneSpacing,
    FormatOnSave,
    SliderSmoothing,
    FrequencySliderLog,
    #[cfg(feature = "hydra")]
    BackdropSmoothing,
    #[cfg(feature = "hydra")]
    HydraWebcam,
    BackdropStrength,
    InterfaceOpacity,
    EditorOpacity,
    ShowMenu,
    ShowHeader,
    ShowFooter,
    Zen,
    /// The set panel's side of the screen.
    SetPanelSide,
    /// The mixer panel's edge: the bottom, or the top.
    MixerEdge,
    /// The first visuals dock's edge of the screen.
    VizEdgeOne,
    /// The second's.
    VizEdgeTwo,
    /// Where new sets are made; Enter chooses a folder.
    SetsFolder,
    /// Where finished audio takes are written; Enter chooses a folder.
    RecordingsFolder,
    /// Opens the setup every set runs, kept beside the settings.
    GlobalPrebake,
    /// Opens this set's own setup, kept inside its project file.
    LocalPrebake,
    /// A finished recording has its leading and trailing silence cut
    /// before it is saved.
    TrimRecordings,
    PreviewBudget,
    SampleCeiling,
    VideoCeiling,
    UnusedSampleIdle,
    PrecacheSources,
    /// Enter downloads every remote pack onto disk - defaults and user URLs.
    CacheDefaults,
    /// Enter refetches every remote pack's list - defaults and user URLs.
    RefreshSources,
    /// Not a setting: how much the sample cache holds, and Enter to empty it.
    SampleCache,
    /// How the evaluation flash moves over the code it ran.
    EvaluationAnimation,
    /// How the beat line under the header moves.
    BeatLine,
    /// Whether the reference and the suggestions list this category.
    ReferenceCategory(Category),
}

/// Enough visual effect to be present, little enough to read code over.
pub const BACKDROP_OPACITY_DEFAULT: u8 = 55;
/// Mostly solid to the eye, with enough of the sketch coming through the
/// chrome that the picture reads as one wash across the screen rather than
/// a rectangle inside a frame. The surface opacities are on a perceptual
/// scale (see `backdrop_strength`), so fifty here is about a fifth of the
/// picture's light.
pub const INTERFACE_OPACITY_DEFAULT: u8 = 50;
/// A quarter solid, perceptually: with visuals opacity at its default this
/// leaves the code area the picture it has always shown, while the chrome
/// around it stays the calmer surface.
pub const EDITOR_OPACITY_DEFAULT: u8 = 25;
/// How far one press moves either of them. Zero is reachable, because turning
/// the backdrop off without editing the score is a reasonable thing to want
/// mid-set.
const OPACITY_STEP: u8 = 5;

/// The ceiling a limiter turned on starts at, wherever it was turned on
/// from: a decibel of headroom under full scale, which catches the peaks a
/// set overshoots on without audibly working on anything else.
pub const MASTER_LIMITER_DEFAULT_CEILING_DB: f32 = -1.0;

/// The lowest ceiling worth offering, and the floor the desk's strip reads
/// as "off". A limiter working thirty decibels down is not a limiter.
pub const MASTER_LIMITER_FLOOR_DB: f32 = -24.0;

/// `off`, or a ceiling and a character: `-1.0:transparent`.
///
/// Written out even when off, so a file that has been through a studio
/// says so - otherwise "absent" and "the player turned it off" look the
/// same, and a later default could quietly turn it back on.
pub fn write_master_limiter(settings: Option<rustel_audio::LimiterSettings>) -> String {
    settings.map_or_else(
        || "off".to_owned(),
        |settings| format!("{:.1}:{}", settings.threshold_db, settings.character.key()),
    )
}

/// The other direction. Anything that does not parse is off: a limiter is
/// opted into, so a line nobody can read is not an invitation to turn it
/// on behind the player's back.
pub fn parse_master_limiter(text: &str) -> Option<rustel_audio::LimiterSettings> {
    let (ceiling, character) = text.split_once(':')?;
    Some(rustel_audio::LimiterSettings {
        // The same range the desk's strip offers. Without a floor here a
        // hand-edited `-100:warm` reads as on, the sheet and the strip say
        // -100, and the processor runs at the -60 it clamps to - three
        // numbers for one ceiling.
        threshold_db: ceiling
            .trim()
            .parse::<f32>()
            .ok()
            .filter(|db| db.is_finite() && (MASTER_LIMITER_FLOOR_DB..=0.0).contains(db))?,
        character: rustel_audio::LimiterCharacter::parse(character.trim())?,
    })
}

/// How far one press moves the limiter's ceiling. A tenth is the grain
/// the desk's strip and the file both keep, so the two agree about every
/// value the sheet can reach.
const LIMITER_CEILING_STEP_DB: f32 = 0.5;

/// A ceiling from somewhere that could have said anything - a file, a
/// hand edit - brought into the range the sheet and the desk both offer.
/// A number that is not a number at all falls back to the default rather
/// than to an end of the range, either of which would be a choice nobody
/// made.
pub fn clamp_limiter_ceiling(threshold_db: f32) -> f32 {
    if threshold_db.is_finite() {
        threshold_db.clamp(MASTER_LIMITER_FLOOR_DB, 0.0)
    } else {
        MASTER_LIMITER_DEFAULT_CEILING_DB
    }
}

/// Move the ceiling one step up toward full scale or down toward the floor.
/// The step stops at both ends and does not wrap: a wrap from the floor to
/// full scale would remove the limiter's protection in one press.
fn step_limiter_ceiling(threshold_db: f32, forwards: bool) -> f32 {
    let moved = if forwards {
        threshold_db + LIMITER_CEILING_STEP_DB
    } else {
        threshold_db - LIMITER_CEILING_STEP_DB
    };
    // Back through the same tenth the file keeps, so what the sheet shows
    // is what a reopen reads.
    let moved = (moved * 10.0).round() / 10.0;
    moved.clamp(MASTER_LIMITER_FLOOR_DB, 0.0)
}

/// Each character in turn, round the ladder.
///
/// Off is not a stop on it: whether there is a limiter at all is the
/// switch on the first page, and a mode row that could also turn the
/// thing off would be two controls for one state with nothing to say
/// which of them last had the answer.
fn step_limiter_character(
    current: rustel_audio::LimiterCharacter,
    forwards: bool,
) -> rustel_audio::LimiterCharacter {
    step_ladder(&rustel_audio::LimiterCharacter::ALL, current, 0, forwards)
}

/// One press of the arrows, on a percentage row: the opacities, all of
/// them nought-to-a-hundred knobs.
fn step_opacity(opacity: u8, forwards: bool) -> u8 {
    if forwards {
        opacity.saturating_add(OPACITY_STEP)
    } else {
        opacity.saturating_sub(OPACITY_STEP)
    }
    .min(100)
}

/// The first page: what a musician reaches for during a set, most often
/// first - the clock, the controllers, the editor, the set - and nothing
/// that needs the manual. The machine rows follow at the end: set once and
/// left, they are still settings, just not ones anybody screens through.
const ROWS: &[Row] = &[
    Row::Quantise,
    Row::MasterLimiter,
    Row::AutoEvaluate,
    Row::TypingPause,
    Row::ExternalChanges,
    Row::SyntaxCheck,
    Row::DefaultLanguage,
    Row::SetsFolder,
    Row::RecordingsFolder,
    Row::GlobalPrebake,
    Row::LocalPrebake,
    Row::TrimRecordings,
    Row::SyncNameFromMetadata,
    Row::ShowFullPaths,
    Row::LoadMode,
    Row::OutputLatency,
    Row::MaxPolyphony,
    Row::PianoSound,
    Row::PianoVolume,
    Row::MasterLimiterCharacter,
    Row::MasterLimiterCeiling,
    Row::MasterLimiterMakeup,
    Row::SliderSmoothing,
    Row::FrequencySliderLog,
    Row::SampleCeiling,
    Row::VideoCeiling,
    Row::PreviewBudget,
    Row::UnusedSampleIdle,
    Row::FormatIndent,
    Row::FormatLineWidth,
    Row::FormatChainStyle,
    Row::FormatLaneSpacing,
    Row::FormatOnSave,
];

/// The appearance page: everything about how the studio looks - the chrome,
/// the editor's marks, where the panels dock, how the terminal draws.
/// Nothing here changes what the studio does, only how it reads.
const APPEARANCE_ROWS: &[Row] = &[
    Row::ShowMenu,
    Row::ShowHeader,
    Row::ShowFooter,
    Row::BeatLine,
    Row::Animation,
    Row::MasterScope,
    Row::MetricDetail,
    Row::BackdropStrength,
    Row::InterfaceOpacity,
    Row::EditorOpacity,
    Row::Zen,
    #[cfg(feature = "hydra")]
    Row::HydraWebcam,
    Row::Highlights,
    Row::HighlightFade,
    Row::EvaluationFlash,
    Row::EvaluationAnimation,
    Row::Minimap,
    Row::ShowScrollbars,
    Row::LineNumbers,
    Row::Wrap,
    Row::Brackets,
    Row::CaretShape,
    Row::SetPanelSide,
    Row::MixerEdge,
    Row::VizEdgeOne,
    Row::VizEdgeTwo,
    Row::Rendering,
    Row::FrameRate,
    #[cfg(feature = "hydra")]
    Row::BackdropSmoothing,
];

/// The reference page: which kinds of entry the reference column and the
/// editor's suggestions offer.
const REFERENCE_ROWS: &[Row] = &[
    Row::ReferenceCategory(Category::Osc),
    Row::ReferenceCategory(Category::Serial),
    Row::ReferenceCategory(Category::FmMatrix),
    Row::ReferenceCategory(Category::Bind),
    Row::ReferenceCategory(Category::Internals),
    Row::ReferenceCategory(Category::Kabelsalat),
    Row::ReferenceCategory(Category::Hydra),
];

/// Cache controls at the top of the Sources page, before imports and
/// shipped packs.
const SOURCES_CONTROLS: &[Row] = &[
    Row::PrecacheSources,
    Row::CacheDefaults,
    Row::RefreshSources,
    Row::SampleCache,
];

/// How many selectable rows precede the imports on Sources.
pub(super) const SOURCE_CONTROL_COUNT: usize = SOURCES_CONTROLS.len();

/// The actions at the top of the vst page, before the folders: the label
/// and the explanation of each.
#[cfg(feature = "vst")]
const VST_CONTROLS: [(&str, &str); 4] = [
    (
        "add folder",
        "opens a prompt for a folder with VST3 plugins",
    ),
    (
        "add preset folder",
        "opens a prompt for a folder with .vstpreset files, any structure",
    ),
    (
        "scan",
        "reads every folder, tests new or changed plugins, and reads the preset folders",
    ),
    (
        "rescan",
        "empties the scan cache and tests each plugin again",
    ),
];
#[cfg(feature = "vst")]
pub(super) const VST_CONTROL_COUNT: usize = VST_CONTROLS.len();
#[cfg(feature = "vst")]
const VST_ADD_ROW: usize = 0;
#[cfg(feature = "vst")]
const VST_PRESET_ADD_ROW: usize = 1;
#[cfg(feature = "vst")]
const VST_SCAN_ROW: usize = 2;
#[cfg(feature = "vst")]
const VST_RESCAN_ROW: usize = 3;

/// The terminal profile belongs with the bindings it determines.
pub(super) const TERMINAL_PROFILE_ROW: usize = 0;
pub(super) const EDITOR_KEYBINDINGS_ROW: usize = 1;
pub(super) const KEYBIND_ACTION_START: usize = 2;
/// The final keybind row is an action, after every binding.
pub(super) const RESET_KEYBINDS_ROW: usize = KEYBIND_ACTION_START + BindAction::ALL.len();
pub(super) const VIM_MAPPINGS_PATH_ROW: usize = RESET_KEYBINDS_ROW + 1;
pub(super) const LIST_NAVIGATION_ROW: usize = VIM_MAPPINGS_PATH_ROW + 1;
pub(super) const VIM_CLIPBOARD_ROW: usize = LIST_NAVIGATION_ROW + 1;

pub(super) fn keybind_count(settings: &UiSettings) -> usize {
    if settings.editor_keybindings == EditorKeybindings::Vim {
        VIM_CLIPBOARD_ROW + 1
    } else {
        RESET_KEYBINDS_ROW + 1
    }
}

/// A keybinds row that holds a setting, not a shortcut: the rows above the
/// shortcuts and the Vim rows after the reset.
pub(super) fn keybind_value_row(row: usize) -> bool {
    !(KEYBIND_ACTION_START..=RESET_KEYBINDS_ROW).contains(&row)
}

pub(super) fn keybind_action_at(row: usize) -> Option<BindAction> {
    row.checked_sub(KEYBIND_ACTION_START)
        .and_then(|index| BindAction::ALL.get(index).copied())
}

pub(super) fn normalize_max_polyphony(value: usize) -> usize {
    if value == 0 {
        rustel_audio::MAX_POLYPHONY
    } else {
        value.min(rustel_audio::MAX_CONFIGURABLE_POLYPHONY)
    }
}

fn step_max_polyphony(current: usize, forwards: bool) -> usize {
    const LADDER: [usize; 5] = [32, 64, 128, 192, 256];
    let current = normalize_max_polyphony(current);
    if forwards {
        LADDER
            .into_iter()
            .find(|value| *value > current)
            .unwrap_or(current)
    } else {
        LADDER
            .into_iter()
            .rev()
            .find(|value| *value < current)
            .unwrap_or(current)
    }
}

fn max_polyphony_readout(default: usize, score_override: Option<usize>) -> String {
    if let Some(score) = score_override {
        format!("{default} (score {score})")
    } else if default == rustel_audio::MAX_POLYPHONY {
        format!("{default} (default)")
    } else {
        default.to_string()
    }
}

fn step_terminal_profile(current: Option<&str>, forwards: bool) -> Option<String> {
    let profiles: Vec<_> = super::terminal::conflicts::known().collect();
    let at = current
        .and_then(|current| {
            profiles
                .iter()
                .position(|name| name.eq_ignore_ascii_case(current))
        })
        .map_or(0, |at| at + 1);
    let next = wrap_step(at, profiles.len() + 1, forwards);
    next.checked_sub(1).map(|at| profiles[at].to_owned())
}

pub(super) fn terminal_profile_label(settings: &UiSettings, features: &TerminalFeatures) -> String {
    settings
        .terminal_profile
        .as_deref()
        .map(|profile| super::terminal::conflicts::effective_profile(&features.name, Some(profile)))
        .unwrap_or_else(|| {
            if features.name.is_empty() {
                "automatic".to_owned()
            } else {
                format!("automatic ({})", features.name)
            }
        })
}

/// The Terminal row's value. A profile pinned over another detected emulator
/// names both, because the pinned list then decides which keys Studio avoids
/// in this terminal.
pub(super) fn terminal_row_label(settings: &UiSettings, features: &TerminalFeatures) -> String {
    let profile = terminal_profile_label(settings, features);
    match super::terminal::conflicts::pinned_over(
        &features.name,
        settings.terminal_profile.as_deref(),
    ) {
        Some(detected) => format!("{profile} (this terminal: {detected})"),
        None => profile,
    }
}

impl Row {
    fn group(self) -> &'static str {
        match self {
            Self::Quantise | Self::MasterLimiter | Self::LoadMode => "Playback",
            Self::AutoEvaluate | Self::TypingPause | Self::ExternalChanges => "Live coding",

            // The one latency knob: what the OUTPUT costs is a
            // machine-level choice, set once like a DAW's buffer size.
            Self::OutputLatency | Self::MaxPolyphony => "Audio out",
            Self::PianoSound | Self::PianoVolume => "Computer piano",

            Self::MasterLimiterCharacter
            | Self::MasterLimiterCeiling
            | Self::MasterLimiterMakeup => "Limiter",

            Self::Animation
            | Self::MasterScope
            | Self::MetricDetail
            | Self::BackdropStrength
            | Self::InterfaceOpacity
            | Self::EditorOpacity
            | Self::ShowMenu
            | Self::ShowHeader
            | Self::ShowFooter
            | Self::Zen => "Look",
            #[cfg(feature = "hydra")]
            Self::HydraWebcam => "Look",
            Self::Highlights
            | Self::HighlightFade
            | Self::EvaluationFlash
            | Self::Minimap
            | Self::ShowScrollbars
            | Self::LineNumbers
            | Self::Wrap
            | Self::Brackets
            | Self::CaretShape
            | Self::SyntaxCheck
            | Self::DefaultLanguage => "Editor",
            Self::FormatIndent
            | Self::FormatLineWidth
            | Self::FormatChainStyle
            | Self::FormatLaneSpacing
            | Self::FormatOnSave => "Formatting",
            Self::SetsFolder
            | Self::RecordingsFolder
            | Self::GlobalPrebake
            | Self::LocalPrebake
            | Self::TrimRecordings
            | Self::SyncNameFromMetadata
            | Self::ShowFullPaths => "Set",
            Self::Rendering | Self::FrameRate => "Rendering",
            #[cfg(feature = "hydra")]
            Self::BackdropSmoothing => "Rendering",
            Self::SliderSmoothing | Self::FrequencySliderLog => "Sliders",
            Self::SetPanelSide | Self::MixerEdge | Self::VizEdgeOne | Self::VizEdgeTwo => "Panels",
            Self::SampleCeiling
            | Self::VideoCeiling
            | Self::PreviewBudget
            | Self::UnusedSampleIdle => "Sample memory",
            Self::EvaluationAnimation => "Editor",
            Self::BeatLine => "Look",
            Self::PrecacheSources
            | Self::CacheDefaults
            | Self::RefreshSources
            | Self::SampleCache => "Sample cache",
            Self::ReferenceCategory(_) => "Listed in the reference",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::ShowFullPaths => "full paths",
            Self::Rendering => "rendering",
            Self::FrameRate => "frame rate",
            Self::Quantise => "launch on",
            Self::AutoEvaluate => "auto evaluate",
            Self::TypingPause => "typing pause",
            Self::ExternalChanges => "watch external changes",
            Self::LoadMode => "load mode",
            Self::Animation => "visualizers",
            Self::Highlights => "highlights",
            Self::HighlightFade => "highlight fade",
            Self::EvaluationFlash => "flashing on evaluation",
            Self::MetricDetail => "metric detail",
            Self::OutputLatency => "audio out latency",
            Self::MaxPolyphony => "max polyphony",
            Self::PianoSound => "piano sound",
            Self::PianoVolume => "piano volume",
            Self::MasterLimiter => "master limiter",
            Self::MasterLimiterCharacter => "default mode",
            Self::MasterLimiterCeiling => "default ceiling",
            Self::MasterLimiterMakeup => "makeup gain",
            Self::Minimap => "minimap",
            Self::ShowScrollbars => "show scrollbars",
            Self::LineNumbers => "line numbers",
            Self::Wrap => "word wrap",
            Self::MasterScope => "master scope",
            Self::Brackets => "bracket match",
            Self::CaretShape => "caret shape",
            Self::SyntaxCheck => "syntax check",
            Self::DefaultLanguage => "default language",
            Self::FormatIndent => "indent",
            Self::FormatLineWidth => "line width",
            Self::FormatChainStyle => "method chains",
            Self::FormatLaneSpacing => "lane spacing",
            Self::FormatOnSave => "format on save",
            Self::SliderSmoothing => "slider smoothing",
            Self::FrequencySliderLog => "frequency travel",

            #[cfg(feature = "hydra")]
            Self::BackdropSmoothing => "hydra smoothing",
            #[cfg(feature = "hydra")]
            Self::HydraWebcam => "Hydra webcam",
            Self::BackdropStrength => "visuals opacity",
            Self::InterfaceOpacity => "ui opacity",
            Self::EditorOpacity => "editor opacity",
            Self::ShowMenu => "menu bar",
            Self::ShowHeader => "header",
            Self::ShowFooter => "footer",
            Self::Zen => "zen mode",
            Self::SetPanelSide => "set panel side",
            Self::MixerEdge => "mixer edge",
            Self::VizEdgeOne => "visuals 1 edge",
            Self::VizEdgeTwo => "visuals 2 edge",
            Self::SetsFolder => "sets folder",
            Self::RecordingsFolder => "recordings folder",
            Self::GlobalPrebake => "global prebake",
            Self::LocalPrebake => "local prebake",
            Self::TrimRecordings => "trim recordings",
            Self::SyncNameFromMetadata => "sync with score metadata",
            Self::SampleCeiling => "biggest sound",
            Self::VideoCeiling => "biggest video",
            Self::PreviewBudget => "preview RAM",
            Self::UnusedSampleIdle => "drop unused",
            Self::PrecacheSources => "fetch imports",
            Self::CacheDefaults => "cache all",
            Self::RefreshSources => "refresh all",
            Self::SampleCache => "clear cache",
            Self::BeatLine => "beat line",
            Self::EvaluationAnimation => "evaluation animation",
            Self::ReferenceCategory(Category::Osc) => "OSC / SuperDirt",
            Self::ReferenceCategory(Category::Serial) => "serial",
            Self::ReferenceCategory(Category::FmMatrix) => "FM routing matrix",
            Self::ReferenceCategory(Category::Bind) => "bind & join",
            Self::ReferenceCategory(Category::Internals) => "pattern internals",
            Self::ReferenceCategory(Category::Kabelsalat) => "KabelSalat",
            Self::ReferenceCategory(Category::Hydra) => "Hydra",
        }
    }

    /// The prebake this row opens, when it opens one. An action row rather
    /// than a switch: there is nothing here to step through.
    fn opens_prebake(self) -> Option<PrebakeScope> {
        match self {
            Self::GlobalPrebake => Some(PrebakeScope::Global),
            Self::LocalPrebake => Some(PrebakeScope::Local),
            _ => None,
        }
    }

    fn explain(self) -> &'static str {
        match self {
            Self::ShowFullPaths => "folder paths in messages, not just filenames",
            Self::Rendering => "how glyphs are drawn \u{b7} Automatic favours speed",
            Self::FrameRate => "repaints a second \u{b7} drawing costs more than sound",
            Self::Quantise => "every play waits for this line · off plays now",
            Self::AutoEvaluate => "a paused edit applies itself while the set plays",
            Self::TypingPause => "how long typing rests before the edit applies",
            Self::ExternalChanges => {
                "sync: the editor takes another program's save \u{b7} sync & eval: and plays it"
            }
            Self::LoadMode => "wait: plays once its sounds load · async: skips late notes",
            Self::Animation => "pianoroll, scope and friends draw",
            Self::Highlights => "sounding events marked in the score",
            Self::HighlightFade => "how long a sounding mark lingers",
            Self::EvaluationFlash => {
                "full: immediate, double on failure · on success: successes only · off: no flashes"
            }
            Self::MetricDetail => "header counters · advanced adds the machine's CPU",
            Self::OutputLatency => "frames \u{b7} raise it if audio crackles; adds latency",
            Self::MasterLimiter => "a brickwall on new sets \u{b7} the mixer changes this set",
            Self::MasterLimiterCharacter => "how a limiter added from here works",
            Self::MasterLimiterCeiling => "how far under full scale a new one holds",
            Self::MasterLimiterMakeup => {
                "lifts the ceiling to full scale: a lower ceiling limits harder and sounds louder"
            }
            Self::Minimap => "the Braille overview at the pane's right edge",
            Self::ShowScrollbars => "scrollbars appear only when the score overflows",
            Self::LineNumbers => "the numbers down the left edge of the score",
            Self::Wrap => "long lines continue on the next row",
            Self::MasterScope => "the small spectrum in the footer",
            Self::Brackets => "the bracket under the caret and its partner",
            Self::CaretShape => "bar, block or underline · steady or blinking",
            Self::SyntaxCheck => "full: as you type · on update: only when refused",
            Self::DefaultLanguage => "the language a new set's first scene is written in",
            Self::FormatIndent => "indentation for Edit > Format · more rules in studio.json",
            Self::FormatLineWidth => "column width before chains and calls wrap",
            Self::FormatChainStyle => {
                "auto: wrap long chains · multiline: one per line · compact: pack"
            }
            Self::FormatLaneSpacing => "blank line between lanes · one, none, or keep",
            Self::FormatOnSave => "format valid scores on update, Save or :w",
            Self::FrequencySliderLog => "low frequencies get more travel on Hz sliders",
            Self::SliderSmoothing => "ramps mouse changes \u{b7} keys stay immediate",
            #[cfg(feature = "hydra")]
            Self::BackdropSmoothing => "steadies the hydra backdrop's cell tiers",
            #[cfg(feature = "hydra")]
            Self::HydraWebcam => "Enter shows the camera before it is switched on",
            Self::BackdropStrength => "how strongly pictures and effects appear",
            Self::InterfaceOpacity => "how solid the header, footer and panels sit",
            Self::EditorOpacity => "how solid the code area sits over it",
            Self::ShowMenu => "File, Edit and the rest of the top row",
            Self::ShowHeader => "the rustel PLAYING tempo line · not the tabs",
            Self::ShowFooter => "meter, orbits and device chips · the status line stays",
            Self::Zen => "score fills the frame · panels float over it · visuals docks close",
            Self::SetPanelSide => "which edge the set panel docks on",
            Self::MixerEdge => "which edge the mixer docks on",
            Self::VizEdgeOne => "where the first visuals dock sits",
            Self::VizEdgeTwo => "where the second visuals dock sits",
            Self::SetsFolder => "where new sets are made · Enter chooses one",
            Self::RecordingsFolder => "where finished takes are saved · Enter chooses one",
            Self::GlobalPrebake => "setup run before every set · Enter opens it",
            Self::LocalPrebake => "this set's own setup · Enter opens it",
            Self::TrimRecordings => "a take's silence is trimmed before it is saved",
            Self::SyncNameFromMetadata => {
                "an update renames the file from the score's @title and @lang fields"
            }
            Self::PianoSound => "instrument played by the F12 keyboard",
            Self::PianoVolume => "F12 volume · 100% is the original level · default 130%",
            Self::MaxPolyphony => {
                "default; scores may override. More voices use more CPU and may cause crackles"
            }
            Self::SampleCeiling => "longer than this is refused as not music",
            Self::VideoCeiling => {
                "a bigger video file is refused · the file stays in memory to decode"
            }
            Self::PreviewBudget => "decoded samples no live tab names",
            Self::UnusedSampleIdle => "idle time before unused samples are dropped",
            Self::PrecacheSources => "download imported sounds to disk now, not on first play",
            Self::CacheDefaults => "Enter caches every remote pack onto disk",
            Self::RefreshSources => "Enter refetches every remote pack's list",
            Self::SampleCache => "Enter twice empties downloaded samples",
            Self::BeatLine => {
                "a strip under the header keeps the beat \u{b7} \u{2190}/\u{2192} walks its looks"
            }
            Self::EvaluationAnimation => {
                "how a run of code flashes \u{b7} fades, zap, steps, glitch, wave"
            }
            Self::ReferenceCategory(Category::Osc) => {
                "osc() and controls only SuperDirt reads · tag:osc lists them anyway"
            }
            Self::ReferenceCategory(Category::Serial) => {
                "serial() output · tag:serial lists it anyway"
            }
            Self::ReferenceCategory(Category::FmMatrix) => {
                "fmi12…fmi88: route one operator into another · tag:fm_matrix lists them anyway"
            }
            Self::ReferenceCategory(Category::Bind) => {
                "bind, join, appLeft: for writing pattern functions · tag:bind lists them anyway"
            }
            Self::ReferenceCategory(Category::Internals) => {
                "withHap, splitQueries and other hap plumbing · tag:internals lists them anyway"
            }
            Self::ReferenceCategory(Category::Kabelsalat) => {
                "K() graphs, nodes and inputs · tag:kabelsalat lists them anyway"
            }
            Self::ReferenceCategory(Category::Hydra) => {
                "Hydra names, offered only in Hydra code · tag:hydra lists them there"
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DisplayRow {
    /// A group's title. `first` opens the box; every later one is the rule
    /// that closes the group above and opens this one in the same row,
    /// which is a row per boundary rather than two.
    Header {
        label: &'static str,
        first: bool,
    },
    Control(usize),
    Footer,
    /// A blank row above a group's rule. One row of air is what tells the
    /// eye where a group ends when the rule between two of them is a
    /// single line rather than two facing borders.
    Gap,
}

fn grouped_rows(rows: &[Row]) -> Vec<DisplayRow> {
    let mut display = Vec::new();
    let mut previous = None;
    for (index, row) in rows.iter().enumerate() {
        let group = row.group();
        if previous != Some(group) {
            if previous.is_some() {
                display.push(DisplayRow::Gap);
            }
            display.push(DisplayRow::Header {
                label: group,
                first: previous.is_none(),
            });
            previous = Some(group);
        }
        display.push(DisplayRow::Control(index));
    }
    if previous.is_some() {
        display.push(DisplayRow::Footer);
    }
    display
}

fn keybind_lines(count: usize) -> Vec<DisplayRow> {
    let mut lines = Vec::with_capacity(count + 1);
    for index in 0..count {
        // The Vim rows come first, under Editor keybindings.
        if index == KEYBIND_ACTION_START {
            lines.extend((VIM_MAPPINGS_PATH_ROW..count).map(DisplayRow::Control));
            lines.push(DisplayRow::Gap);
        }
        if index <= RESET_KEYBINDS_ROW {
            lines.push(DisplayRow::Control(index));
        }
    }
    lines
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SettingsPage {
    #[default]
    Settings,
    /// Everything visual: the chrome, the editor's marks, the panels'
    /// places, and how the terminal draws.
    Appearance,
    /// The twelve mapping slots: which knob or stick drives which fader.
    Mapping,
    /// The learnt shortcuts: Enter on a row, press the chord.
    Keybinds,
    /// The folders and packs the player imported.
    Sources,
    /// The folders the plugin host reads for VST3 plugins.
    #[cfg(feature = "vst")]
    Vst,
    /// Which kinds of entry the reference and the suggestions offer.
    Reference,
    /// What a score may reach: import origins, sample origins, the local
    /// folder, and native orchestras.
    Permissions,
    /// Shared-session display name and configured collaboration servers.
    Collab,
    About,
}

/// The tabs in Tab order: the page, its label, and its padded column.
const TABS: &[(SettingsPage, &str, u16)] = &[
    (SettingsPage::Settings, "general", 2),
    (SettingsPage::Appearance, "appearance", 12),
    (SettingsPage::Mapping, "sliders", 25),
    (SettingsPage::Keybinds, "keybinds", 35),
    (SettingsPage::Sources, "samples", 46),
    #[cfg(feature = "vst")]
    (SettingsPage::Vst, "vst", 56),
    #[cfg(feature = "vst")]
    (SettingsPage::Reference, "reference", 62),
    #[cfg(not(feature = "vst"))]
    (SettingsPage::Reference, "reference", 56),
    #[cfg(feature = "vst")]
    (SettingsPage::Permissions, "permissions", 74),
    #[cfg(not(feature = "vst"))]
    (SettingsPage::Permissions, "permissions", 68),
    #[cfg(feature = "vst")]
    (SettingsPage::Collab, "collab", 88),
    #[cfg(not(feature = "vst"))]
    (SettingsPage::Collab, "collab", 82),
    #[cfg(feature = "vst")]
    (SettingsPage::About, "about", 97),
    #[cfg(not(feature = "vst"))]
    (SettingsPage::About, "about", 91),
];

/// Placed top-bar tabs for a sheet width and active page, plus whether tabs
/// extend off the left or right edge of the strip.
pub(super) struct TabStripLayout {
    pub(super) spans: Vec<(u16, String, SettingsPage)>,
    pub(super) left_overflow: bool,
    pub(super) right_overflow: bool,
}

/// Lay out the top tab strip for `width` keeping `active` visible.
///
/// Wide terminals show every tab with single-space padding; medium widths drop
/// padding to fit every tab whole; narrow widths scroll horizontally around
/// `active` with `‹` / `›` overflow indicators, never drawing a half label.
pub(super) fn tab_layout(width: u16, active: SettingsPage) -> TabStripLayout {
    let (_, label, start) = TABS[TABS.len() - 1];
    if start + label.len() as u16 + 2 < width {
        return TabStripLayout {
            spans: TABS
                .iter()
                .map(|&(page, label, start)| (start, format!(" {label} "), page))
                .collect(),
            left_overflow: false,
            right_overflow: false,
        };
    }

    let right_edge = width.saturating_sub(1);
    let fit_compact = |from: usize, start_x: u16, limit: u16| -> Vec<(u16, String, SettingsPage)> {
        let mut x = start_x;
        let mut out = Vec::new();
        for &(page, label, _) in &TABS[from..] {
            let len = label.len() as u16;
            if x.saturating_add(len) > limit {
                break;
            }
            out.push((x, label.to_owned(), page));
            x = x.saturating_add(len + 1);
        }
        out
    };

    // If every unpadded tab fits without scrolling, draw them all with no markers.
    let all_compact = fit_compact(0, 2, right_edge);
    if all_compact.len() == TABS.len() {
        return TabStripLayout {
            spans: all_compact,
            left_overflow: false,
            right_overflow: false,
        };
    }

    // Narrower than all unpadded tabs: scroll horizontally so `active` stays visible.
    let active_index = TABS
        .iter()
        .position(|&(page, _, _)| page == active)
        .unwrap_or(0);
    let fit_window = |from: usize| -> (Vec<(u16, String, SettingsPage)>, bool) {
        let start_x = if from > 0 { 4 } else { 2 };
        let full = fit_compact(from, start_x, right_edge);
        if from + full.len() == TABS.len() {
            return (full, false);
        }
        // Leave `›` at `width - 2` and a 1-col gap before it (`limit = width - 3`).
        let right_limit = width.saturating_sub(3);
        let clipped = fit_compact(from, start_x, right_limit);
        (clipped, true)
    };

    let mut from = 0;
    loop {
        let (mut spans, right_overflow) = fit_window(from);
        if active_index < from + spans.len() || from >= active_index {
            if spans.is_empty() {
                let (page, label, _) = TABS[active_index];
                let start_x = if from > 0 { 4 } else { 2 };
                spans.push((start_x, label.to_owned(), page));
            }
            return TabStripLayout {
                spans,
                left_overflow: from > 0,
                right_overflow,
            };
        }
        from += 1;
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct SettingsPosition {
    selected: usize,
    first: usize,
    hold_scroll: bool,
}

/// Navigation lasts for this Studio instance, independently of preferences.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct SettingsNavigation {
    page: SettingsPage,
    positions: [SettingsPosition; TABS.len()],
}

impl SettingsNavigation {
    pub fn open(self) -> SettingsSheet {
        let position = self.positions[self.page as usize];
        SettingsSheet {
            selected: position.selected,
            first: position.first,
            hold_scroll: position.hold_scroll,
            page: self.page,
            navigation: self,
            ..SettingsSheet::default()
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SettingsSheet {
    pub selected: usize,
    page: SettingsPage,
    navigation: SettingsNavigation,
    /// How many sources the sources page is showing. The sheet does not
    /// own the list - the preferences do - but it has to know how far the
    /// cursor can go, and passing that to every key would be a parameter
    /// on thirty call sites that have no sources in them.
    pub source_count: usize,
    /// How many shipped packs follow the imports on the sources page. The
    /// cursor walks both lists as one; a row past `source_count` is a pack
    /// the studio ships with, which can be cached but not edited.
    pub default_count: usize,
    /// How many keybind rows the keybinds page is showing, for the same
    /// reason as `source_count`.
    pub keybind_count: usize,
    /// How many rows the permissions page is showing: the origins, the
    /// switches and the local folder.
    pub permissions_count: usize,
    /// How many configured collaboration servers the Collaboration page is showing.
    pub collab_server_count: usize,
    /// How many folders the player added on the vst page, for the same
    /// reason as `source_count`.
    #[cfg(feature = "vst")]
    pub vst_folder_count: usize,
    /// How many standard folders follow them. The cursor walks both lists
    /// as one. A standard folder is read-only.
    #[cfg(feature = "vst")]
    pub vst_standard_count: usize,
    /// How many plugins the scan found follow the folders. The scan adds and
    /// removes the rows. Each row has the switch `audio thread only`.
    #[cfg(feature = "vst")]
    pub vst_scanned_count: usize,
    /// How many preset folders the player added follow the standard folders.
    #[cfg(feature = "vst")]
    pub vst_preset_folder_count: usize,
    /// The scanned row whose presets the page lists under it, by its place
    /// in the scanned list. `None` while no row is open.
    #[cfg(feature = "vst")]
    pub vst_open: Option<usize>,
    /// How many presets the open row lists under it: the page keeps the
    /// names.
    #[cfg(feature = "vst")]
    pub vst_open_count: usize,
    /// The App owes the sheet the presets of the open row: the row opened,
    /// or the host read the preset folders again.
    #[cfg(feature = "vst")]
    pub vst_presets_due: bool,
    /// Where the plugin filter stands. The App owns its text and mirrors
    /// its state here.
    #[cfg(feature = "vst")]
    pub vst_filter: VstFilterState,
    /// How many plugin rows the page lists: every one the scan found, or
    /// the ones the standing filter kept. The App keeps the count.
    #[cfg(feature = "vst")]
    pub vst_shown: usize,
    /// The open plugin row's place among the rows the page lists - `None`
    /// while no row is open, or when the filter dropped the plugin it
    /// holds. The row itself is [`SettingsSheet::vst_open`].
    #[cfg(feature = "vst")]
    pub vst_open_listed: Option<usize>,
    /// The first line of the page drawn, kept from key to key so walking
    /// through the middle of a page leaves it still. The page keeps a margin
    /// of rows around the selection; see [`super::scroll`].
    first: usize,
    /// The selection was last put there by a click. Until a key moves it the
    /// page scrolls only to keep it on screen, not to keep the margin: the
    /// clicked row stays under the pointer.
    pub hold_scroll: bool,
    /// Enter on the sample-cache row asked once: the next Enter empties
    /// it, anything else calls it off - emptying gigabytes is not a
    /// reflexive press.
    pub confirm_clear_cache: bool,
    /// A second Enter on the reset row discards every custom shortcut.
    pub confirm_reset_keybinds: bool,
    /// Enter on Hydra webcam opened the live preview. Scrolling onto the
    /// row alone must not: the camera coming up mid-browse is the nuisance
    /// Enter is here to avoid.
    #[cfg(feature = "hydra")]
    pub webcam_preview: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsAction {
    Nothing,
    Changed,
    Close,
    /// Enter on a prebake row: the sheet hands over to the editor.
    OpenPrebake(PrebakeScope),
    /// Enter on the sets folder row: the sheet hands over to a picker.
    ChooseSetsFolder,
    /// Enter on the recordings folder row: the sheet hands over to a picker.
    ChooseRecordingsFolder,
    /// Collaboration page actions.
    EditCollabName,
    ClearCollabName,
    AddCollabServer,
    EditCollabServer(usize),
    ToggleCollabServerDialect(usize),
    RemoveCollabServer(usize),
    ResetCollabServers,
    EditVimMappingsPath,
    ResetVimMappingsPath,
    /// Enter on the sample cache row: empty it. Armed by a first Enter;
    /// the second Enter is the one that empties.
    ClearSampleCache,
    /// First Enter on the sample cache row: ask again before emptying.
    AskClearSampleCache,
    /// First Enter on the Hydra webcam row: the live picture came up so the
    /// row can be judged by what it shows, but nothing is kept yet.
    #[cfg(feature = "hydra")]
    OpenWebcamPreview,
    /// Enter on the cache-all row: fetch every remote pack onto disk,
    /// defaults and user URLs, skipping what is there already.
    CacheWholeLibrary,
    /// Enter on the refresh-all row: refetch every remote pack's list.
    RefreshAllSources,
    /// `c` on a shipped pack's row: fetch that pack alone onto disk.
    CacheDefaultSource(usize),
    /// `c` on a remote user import: fetch that pack alone onto disk.
    CacheImportSource(usize),
    /// Enter on a mapping slot: wait for a control to move, and make it
    /// this slot's.
    LearnSlot(usize),
    /// Space or Delete on a mapping slot: unbind it.
    ClearSlot(usize),
    /// `t` on a mapping slot: the next way of reading its control.
    StepTakeover(usize, bool),
    /// The sources page: add one, or act on the row the cursor is on.
    AddSource,
    EditSource(usize),
    RemoveSource(usize),
    ToggleSource(usize),
    /// `r` on a user import: alias one of its banks (name clashes).
    RenameSourceBank(usize),
    /// Enter on a source row: fetch what it holds into the cache now.
    RefreshSource(usize),
    /// The vst page: the sheet hands over to a picker for a plugin folder.
    #[cfg(feature = "vst")]
    AddVstFolder,
    /// `d` on a folder the player added: take the folder off the list.
    #[cfg(feature = "vst")]
    RemoveVstFolder(usize),
    /// The vst page: the sheet hands over to a picker for a folder with
    /// `.vstpreset` files, in any folder structure.
    #[cfg(feature = "vst")]
    AddPresetFolder,
    /// `d` on a preset folder the player added: take the folder off the
    /// list, and the host reads the preset folders again.
    #[cfg(feature = "vst")]
    RemovePresetFolder(usize),
    /// Enter on a scanned row: list the presets the folders hold for the
    /// plugin under its row, or close the list.
    #[cfg(feature = "vst")]
    ToggleVstPresets(usize),
    /// Enter on the scan row: read every plugin folder again, and test the
    /// plugins with no answer in the scan cache.
    #[cfg(feature = "vst")]
    ScanVst,
    /// Enter on the rescan row: empty the scan cache, and test each plugin
    /// again.
    #[cfg(feature = "vst")]
    RescanVst,
    /// Space on a plugin row: turn the switch `audio thread only` of the
    /// plugin on or off. The number is the place of the plugin in the list
    /// of plugins.
    #[cfg(feature = "vst")]
    ToggleAudioThread(usize),
    /// A letter on the vst page: jump to the next plugin whose name
    /// begins with it, from the row the cursor holds and around the list.
    #[cfg(feature = "vst")]
    JumpVst(char),
    /// A key of the vst page's plugin filter: the App owns its text and
    /// takes the key to it. The key is the whole press, so Enter, Esc and
    /// Backspace reach the text as letters of their own meaning.
    #[cfg(feature = "vst")]
    FilterVst(crossterm::event::KeyCode),
    /// Enter on a keybind row: wait for a chord, and make it this
    /// action's. The chord itself arrives through the app's learn state.
    LearnKeybind(BindAction),
    /// Delete or Backspace on a keybind row: the studio's own chord
    /// back. Space is not among them - it types spaces, and a reflexive
    /// press on a row must not clear a binding.
    ClearKeybind(BindAction),
    /// Enter on a row: permit it, if it is a refused one.
    PermitRow(usize),
    /// Space on a row: permit a refused one, or turn a permitted one off
    /// where it stands, so it can be turned back on later.
    ToggleRow(usize),
    /// Delete, Backspace or `d` on a row: take it off the page.
    ForgetRow(usize),
    /// `e` on a source row: open it in a prompt, to cut it down to its
    /// domain.
    EditRow(usize),
    /// Ask before replacing all overrides with this terminal's defaults.
    AskResetKeybinds,
    /// The second Enter on the reset row confirmed replacing all overrides.
    ResetKeybinds,
    /// A key the sheet is not holding while the keybinds page is up: it
    /// goes back to the app, which is listening for the chord a learn is
    /// arming. Only the keybinds page produces it.
    Capture,
    /// The sheet has no use for this key; it belongs to the score.
    Ignored,
}

impl SettingsSheet {
    pub(super) const fn shows_settings(self) -> bool {
        matches!(
            self.page,
            SettingsPage::Settings | SettingsPage::Appearance | SettingsPage::Reference
        )
    }

    /// The mapping page: a grid of slot boxes, so its keys are a grid's.
    pub(super) const fn shows_mapping(self) -> bool {
        matches!(self.page, SettingsPage::Mapping)
    }

    /// The keybinds page: a list of actions, so its keys are a list's.
    pub(super) const fn shows_keybinds(self) -> bool {
        matches!(self.page, SettingsPage::Keybinds)
    }

    /// The permissions page: a list of rows.
    pub(super) const fn shows_permissions(self) -> bool {
        matches!(self.page, SettingsPage::Permissions)
    }

    /// The collaboration page: display name, 0-to-many servers, and actions.
    pub(super) const fn shows_collab(self) -> bool {
        matches!(self.page, SettingsPage::Collab)
    }

    /// Key handling for the Collaboration tab:
    /// row 0 = display name, rows 1..=N = servers, row N+1 = + add, row N+2 = reset defaults.
    fn collab_key(&mut self, code: crossterm::event::KeyCode) -> SettingsAction {
        use crossterm::event::KeyCode;
        let servers = self.collab_server_count;
        let add_row = 1 + servers;
        let reset_row = add_row + 1;
        let len = reset_row + 1;
        let at = self.selected.min(len - 1);
        let on_name = at == 0;
        let on_server = at >= 1 && at <= servers;
        match code {
            KeyCode::Up => {
                self.selected = (at + len - 1) % len;
                SettingsAction::Nothing
            }
            KeyCode::Down => {
                self.selected = (at + 1) % len;
                SettingsAction::Nothing
            }
            KeyCode::Char('a' | '+') => SettingsAction::AddCollabServer,
            KeyCode::Enter if on_name => SettingsAction::EditCollabName,
            KeyCode::Backspace | KeyCode::Delete if on_name => SettingsAction::ClearCollabName,
            KeyCode::Enter | KeyCode::Char('e' | 'E') if on_server => {
                SettingsAction::EditCollabServer(at - 1)
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if on_server => {
                SettingsAction::ToggleCollabServerDialect(at - 1)
            }
            KeyCode::Backspace | KeyCode::Delete | KeyCode::Char('d' | 'D') if on_server => {
                SettingsAction::RemoveCollabServer(at - 1)
            }
            KeyCode::Enter if at == add_row => SettingsAction::AddCollabServer,
            KeyCode::Enter if at == reset_row => SettingsAction::ResetCollabServers,
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Char(' ')
            | KeyCode::Backspace
            | KeyCode::Delete => SettingsAction::Nothing,
            _ => SettingsAction::Ignored,
        }
    }

    /// The arrows walk the rows and wrap. Enter allows, Space or either
    /// sideways arrow flips a row where it stands, the way every switch
    /// on the controls pages flips, Delete, Backspace or `d` takes a row
    /// off the page, and `e` edits a source. Esc and Tab stay the sheet's.
    fn permissions_key(&mut self, code: crossterm::event::KeyCode) -> SettingsAction {
        use crossterm::event::KeyCode;
        let len = self.permissions_count;
        if len == 0 {
            return SettingsAction::Ignored;
        }
        let at = self.selected.min(len - 1);
        match code {
            KeyCode::Up => {
                self.select((at + len - 1) % len);
                SettingsAction::Nothing
            }
            KeyCode::Down => {
                self.select((at + 1) % len);
                SettingsAction::Nothing
            }
            KeyCode::Enter => SettingsAction::PermitRow(at),
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') => SettingsAction::ToggleRow(at),
            KeyCode::Delete | KeyCode::Backspace | KeyCode::Char('d' | 'D') => {
                SettingsAction::ForgetRow(at)
            }
            KeyCode::Char('e' | 'E') => SettingsAction::EditRow(at),
            _ => SettingsAction::Ignored,
        }
    }

    /// Arrows walk the grid the way it reads - across, then down - and
    /// Enter learns the slot under the cursor. Space and Delete unbind it.
    /// Esc and Tab stay the sheet's, so the page cannot trap anyone.
    fn mapping_key(&mut self, code: crossterm::event::KeyCode) -> SettingsAction {
        use crossterm::event::KeyCode;
        let columns = usize::from(MAPPING_COLUMNS);
        let at = self.selected.min(MAPPING_SLOTS - 1);
        let step = |at: usize, delta: isize| {
            (at as isize + delta).rem_euclid(MAPPING_SLOTS as isize) as usize
        };
        match code {
            KeyCode::Left => {
                self.selected = step(at, -1);
                SettingsAction::Nothing
            }
            KeyCode::Right => {
                self.selected = step(at, 1);
                SettingsAction::Nothing
            }
            KeyCode::Up => {
                self.selected = step(at, -(columns as isize));
                SettingsAction::Nothing
            }
            KeyCode::Down => {
                self.selected = step(at, columns as isize);
                SettingsAction::Nothing
            }
            KeyCode::Enter => SettingsAction::LearnSlot(at),
            KeyCode::Char(' ') | KeyCode::Delete | KeyCode::Backspace => {
                SettingsAction::ClearSlot(at)
            }
            // What a turn of this slot's control means to its fader. Per
            // slot, because the hardware is: an endless encoder and a
            // sprung fader want opposite answers.
            KeyCode::Char('t' | 'T') => SettingsAction::StepTakeover(at, true),
            KeyCode::Char('r' | 'R') => SettingsAction::StepTakeover(at, false),
            _ => SettingsAction::Ignored,
        }
    }

    /// The sources page: a list you add to, alias and turn off, so its
    /// keys are a list's rather than a switch panel's.
    ///
    /// Tab still pages, and Esc still closes, so the page cannot trap
    /// anyone who wandered onto it.
    fn source_key(
        &mut self,
        code: crossterm::event::KeyCode,
        settings: &mut UiSettings,
    ) -> SettingsAction {
        use crossterm::event::KeyCode;
        // One list to walk: the cache controls, the imports, then the
        // packs the studio ships with. Only the imports are edited.
        let controls = SOURCE_CONTROL_COUNT;
        let imported = self.source_count;
        let len = controls + imported + self.default_count;
        let at = self.selected.min(len.saturating_sub(1));
        let on_control = at < controls;
        let on_import = at >= controls && at < controls + imported;
        let on_pack = at >= controls + imported;
        match code {
            KeyCode::Up if len > 0 => {
                self.confirm_clear_cache = false;
                self.selected = (at + len - 1) % len;
                SettingsAction::Nothing
            }
            KeyCode::Down if len > 0 => {
                self.confirm_clear_cache = false;
                self.selected = (at + 1) % len;
                SettingsAction::Nothing
            }
            // The letters are the ones already on the row's hint, and none
            // of them is a page key: a sources page is not a text field.
            KeyCode::Char('a') | KeyCode::Char('+') => {
                self.confirm_clear_cache = false;
                SettingsAction::AddSource
            }
            KeyCode::Char('c') if on_import => {
                self.confirm_clear_cache = false;
                SettingsAction::CacheImportSource(at - controls)
            }
            KeyCode::Char('e') if on_import => {
                self.confirm_clear_cache = false;
                SettingsAction::EditSource(at - controls)
            }
            KeyCode::Char('c') if on_pack && self.default_count > 0 => {
                self.confirm_clear_cache = false;
                SettingsAction::CacheDefaultSource(at - controls - imported)
            }
            KeyCode::Enter if on_import => {
                self.confirm_clear_cache = false;
                SettingsAction::RefreshSource(at - controls)
            }
            KeyCode::Enter if on_control && SOURCES_CONTROLS[at] == Row::CacheDefaults => {
                self.confirm_clear_cache = false;
                SettingsAction::CacheWholeLibrary
            }
            KeyCode::Enter if on_control && SOURCES_CONTROLS[at] == Row::RefreshSources => {
                self.confirm_clear_cache = false;
                SettingsAction::RefreshAllSources
            }
            KeyCode::Enter if on_control && SOURCES_CONTROLS[at] == Row::SampleCache => {
                if self.confirm_clear_cache {
                    self.confirm_clear_cache = false;
                    SettingsAction::ClearSampleCache
                } else {
                    self.confirm_clear_cache = true;
                    SettingsAction::AskClearSampleCache
                }
            }
            KeyCode::Enter if on_pack || on_control => {
                self.confirm_clear_cache = false;
                SettingsAction::Nothing
            }
            // A switch, so the same keys that change every other one
            // change this: left, right and Space all flip it. The rest
            // of the page is a list, and those arrows walk nothing there.
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ')
                if on_control && SOURCES_CONTROLS[at] == Row::PrecacheSources =>
            {
                self.confirm_clear_cache = false;
                let before = settings.precache_sources;
                settings.precache_sources = !settings.precache_sources;
                if settings.precache_sources != before {
                    SettingsAction::Changed
                } else {
                    SettingsAction::Nothing
                }
            }
            KeyCode::Char('r') if on_import => {
                self.confirm_clear_cache = false;
                SettingsAction::RenameSourceBank(at - controls)
            }
            // A shipped pack is not the player's to remove, turn off,
            // alias or reorder; the key is taken so it cannot fall through
            // to the score, and nothing happens.
            KeyCode::Char('d' | 'e' | ' ' | 'r' | '[' | ']')
            | KeyCode::Delete
            | KeyCode::Backspace
            | KeyCode::Left
            | KeyCode::Right
                if on_pack =>
            {
                self.confirm_clear_cache = false;
                SettingsAction::Nothing
            }
            KeyCode::Char('d') | KeyCode::Delete | KeyCode::Backspace if on_import => {
                self.confirm_clear_cache = false;
                SettingsAction::RemoveSource(at - controls)
            }
            KeyCode::Char(' ') if on_import => {
                self.confirm_clear_cache = false;
                SettingsAction::ToggleSource(at - controls)
            }
            // Order does not settle name clashes; `r` aliases a bank
            // instead. The move keys do nothing here.
            KeyCode::Char('[') | KeyCode::Char(']') | KeyCode::Left | KeyCode::Right
                if on_import =>
            {
                self.confirm_clear_cache = false;
                SettingsAction::Nothing
            }
            _ => SettingsAction::Ignored,
        }
    }

    /// Whether the page's rows are sources rather than settings: they are
    /// a list the player edits, not a fixed set of switches.
    pub(super) const fn shows_sources(self) -> bool {
        matches!(self.page, SettingsPage::Sources)
    }

    /// The vst page: two actions, then a list of plugin folders.
    #[cfg(feature = "vst")]
    pub(super) const fn shows_vst(self) -> bool {
        matches!(self.page, SettingsPage::Vst)
    }

    /// How many plugin rows the vst page lists: the ones the standing
    /// filter kept. The App keeps the count; before it has - a fresh
    /// sheet, or one the App has not mirrored yet - the scan's own count
    /// stands in while no filter holds.
    #[cfg(feature = "vst")]
    pub fn vst_plugins_shown(&self) -> usize {
        if self.vst_shown == 0 && self.vst_filter == VstFilterState::Off {
            self.vst_scanned_count
        } else {
            self.vst_shown
        }
    }

    /// The vst page is a list, as the sources page is: the arrows walk the
    /// actions, the folders the player added, the standard folders, the
    /// preset folders, then the plugins the scan found. Only a folder the
    /// player added is removed. Space on a plugin turns its switch
    /// `audio thread only` on or off, and Enter lists its presets.
    #[cfg(feature = "vst")]
    fn vst_key(&mut self, code: crossterm::event::KeyCode) -> SettingsAction {
        use crossterm::event::KeyCode;
        let added = self.vst_folder_count;
        let folders = VST_CONTROL_COUNT + added + self.vst_standard_count;
        let scanned = folders + self.vst_preset_folder_count;
        // The rows past the folders are the plugins the page lists: every
        // one the scan found, or the ones the standing filter kept.
        let len = scanned + self.vst_plugins_shown();
        let at = self.selected.min(len - 1);
        let on_added = at >= VST_CONTROL_COUNT && at < VST_CONTROL_COUNT + added;
        let on_preset = at >= folders && at < scanned;
        match code {
            // `/` starts a filter of the plugin list, or takes a standing
            // one back up to type.
            KeyCode::Char('/') if !self.vst_filter.is_typing() => SettingsAction::FilterVst(code),
            // While the letters build it, every key the page binds is a
            // letter of it: `a` adds no folder, `d` and Backspace take
            // none off, Space switches no plugin, and `/` types a slash.
            // Enter keeps the filter standing and hands the rows back,
            // and Esc drops it whole - the first Esc ends it, the next
            // closes the sheet as ever.
            KeyCode::Char(_)
            | KeyCode::Enter
            | KeyCode::Backspace
            | KeyCode::Delete
            | KeyCode::Esc
                if self.vst_filter.is_typing() =>
            {
                SettingsAction::FilterVst(code)
            }
            // The arrows end the typing - the filter stands - and move
            // through the rows the standing text kept.
            KeyCode::Up if self.vst_filter.is_typing() => {
                self.selected = (at + len - 1) % len;
                SettingsAction::FilterVst(code)
            }
            KeyCode::Down if self.vst_filter.is_typing() => {
                self.selected = (at + 1) % len;
                SettingsAction::FilterVst(code)
            }
            KeyCode::Char(' ') if at >= scanned => SettingsAction::ToggleAudioThread(at - scanned),
            KeyCode::Up => {
                self.selected = (at + len - 1) % len;
                SettingsAction::Nothing
            }
            KeyCode::Down => {
                self.selected = (at + 1) % len;
                SettingsAction::Nothing
            }
            KeyCode::Char('a' | '+') => SettingsAction::AddVstFolder,
            KeyCode::Enter if at == VST_ADD_ROW => SettingsAction::AddVstFolder,
            KeyCode::Enter if at == VST_PRESET_ADD_ROW => SettingsAction::AddPresetFolder,
            KeyCode::Enter if at == VST_SCAN_ROW => SettingsAction::ScanVst,
            KeyCode::Enter if at == VST_RESCAN_ROW => SettingsAction::RescanVst,
            KeyCode::Enter if at >= scanned => SettingsAction::ToggleVstPresets(at - scanned),
            KeyCode::Char('d') | KeyCode::Delete | KeyCode::Backspace if on_added => {
                SettingsAction::RemoveVstFolder(at - VST_CONTROL_COUNT)
            }
            KeyCode::Char('d') | KeyCode::Delete | KeyCode::Backspace if on_preset => {
                SettingsAction::RemovePresetFolder(at - folders)
            }
            // A letter jumps to the next plugin that begins with it, from
            // the row the cursor holds and around: `s` reaches Serum and
            // the rest of the s's. The arms above took `d` on the rows it
            // removes, and `a` adds a folder everywhere, so `A` reaches
            // the a's.
            KeyCode::Char(letter) if letter.is_alphanumeric() && !matches!(letter, 'a' | '+') => {
                SettingsAction::JumpVst(letter)
            }
            // The page takes the key, so the score does not.
            KeyCode::Enter | KeyCode::Delete | KeyCode::Backspace => SettingsAction::Nothing,
            _ => SettingsAction::Ignored,
        }
    }

    /// The keybinds page is a list of learnable rows. The arrows move the
    /// cursor, Enter arms the learn, and Delete or Backspace restores the
    /// studio's own chord. Space does not clear a binding, because a
    /// reflexive press must not remove one. Every other key returns
    /// `Capture`: while a learn is armed, the chord is the next key the
    /// app sees, so the key must reach the capture path.
    fn keybind_key(
        &mut self,
        code: crossterm::event::KeyCode,
        settings: &mut UiSettings,
    ) -> SettingsAction {
        use crossterm::event::KeyCode;
        let len = self.keybind_count;
        let at = self.selected.min(len.saturating_sub(1));
        // The rows past the learnable table (the panels' Alt chords) are
        // listed to be found, not rebound: they walk like any row, and a
        // learn or a clear has nothing to land on there.
        let action = keybind_action_at(at);
        if code != KeyCode::Enter {
            self.confirm_reset_keybinds = false;
        }
        match code {
            KeyCode::Up | KeyCode::Down if len > 0 => {
                let order: Vec<_> = keybind_lines(len)
                    .into_iter()
                    .filter_map(|line| match line {
                        DisplayRow::Control(row) => Some(row),
                        _ => None,
                    })
                    .collect();
                let position = order.iter().position(|row| *row == at).unwrap_or(0);
                let next = if code == KeyCode::Up {
                    (position + order.len() - 1) % order.len()
                } else {
                    (position + 1) % order.len()
                };
                self.selected = order[next];
                SettingsAction::Nothing
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Enter
                if len > 0 && at == TERMINAL_PROFILE_ROW =>
            {
                settings.terminal_profile = step_terminal_profile(
                    settings.terminal_profile.as_deref(),
                    code != KeyCode::Left,
                );
                SettingsAction::Changed
            }
            KeyCode::Delete | KeyCode::Backspace if len > 0 && at == TERMINAL_PROFILE_ROW => {
                if settings.terminal_profile.take().is_some() {
                    SettingsAction::Changed
                } else {
                    SettingsAction::Nothing
                }
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Enter
                if len > 0 && at == EDITOR_KEYBINDINGS_ROW =>
            {
                settings.editor_keybindings.cycle();
                SettingsAction::Changed
            }
            KeyCode::Delete | KeyCode::Backspace if len > 0 && at == EDITOR_KEYBINDINGS_ROW => {
                if settings.editor_keybindings != EditorKeybindings::Default {
                    settings.editor_keybindings = EditorKeybindings::Default;
                    SettingsAction::Changed
                } else {
                    SettingsAction::Nothing
                }
            }
            KeyCode::Enter if len > 0 && at == RESET_KEYBINDS_ROW => {
                if self.confirm_reset_keybinds {
                    self.confirm_reset_keybinds = false;
                    SettingsAction::ResetKeybinds
                } else {
                    self.confirm_reset_keybinds = true;
                    SettingsAction::AskResetKeybinds
                }
            }
            KeyCode::Enter if at == VIM_MAPPINGS_PATH_ROW && len > at => {
                SettingsAction::EditVimMappingsPath
            }
            KeyCode::Delete | KeyCode::Backspace if at == VIM_MAPPINGS_PATH_ROW && len > at => {
                SettingsAction::ResetVimMappingsPath
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Enter | KeyCode::Char(' ')
                if at == LIST_NAVIGATION_ROW && len > at =>
            {
                settings.vim_list_navigation = !settings.vim_list_navigation;
                SettingsAction::Changed
            }
            KeyCode::Delete | KeyCode::Backspace if at == LIST_NAVIGATION_ROW && len > at => {
                if settings.vim_list_navigation {
                    SettingsAction::Nothing
                } else {
                    settings.vim_list_navigation = true;
                    SettingsAction::Changed
                }
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Enter | KeyCode::Char(' ')
                if at == VIM_CLIPBOARD_ROW && len > at =>
            {
                settings.vim_clipboard = !settings.vim_clipboard;
                SettingsAction::Changed
            }
            KeyCode::Delete | KeyCode::Backspace if at == VIM_CLIPBOARD_ROW && len > at => {
                if settings.vim_clipboard {
                    settings.vim_clipboard = false;
                    SettingsAction::Changed
                } else {
                    SettingsAction::Nothing
                }
            }
            KeyCode::Enter if len > 0 => match action {
                Some(action) => SettingsAction::LearnKeybind(action),
                None => SettingsAction::Nothing,
            },
            KeyCode::Delete | KeyCode::Backspace if len > 0 => match action {
                Some(action) => SettingsAction::ClearKeybind(action),
                None => SettingsAction::Nothing,
            },
            _ => SettingsAction::Capture,
        }
    }

    fn rows(self) -> &'static [Row] {
        match self.page {
            SettingsPage::Settings => ROWS,
            SettingsPage::Appearance => APPEARANCE_ROWS,
            SettingsPage::Reference => REFERENCE_ROWS,
            SettingsPage::Mapping
            | SettingsPage::Keybinds
            | SettingsPage::Sources
            | SettingsPage::Permissions
            | SettingsPage::Collab
            | SettingsPage::About => &[],
            #[cfg(feature = "vst")]
            SettingsPage::Vst => &[],
        }
    }

    #[cfg(feature = "hydra")]
    pub(super) fn webcam_row_selected(self) -> bool {
        // The row is only on the appearance page. The check reads the
        // active page's rows, not every row the sheet knows. The preview is
        // then not requested after a click onto advanced, where the row is
        // not drawn.
        self.shows_settings() && matches!(self.rows().get(self.selected), Some(Row::HydraWebcam))
    }

    /// Live camera thumbnail: Enter on the Hydra webcam row opened it, and
    /// the cursor is still on that row.
    #[cfg(feature = "hydra")]
    pub(super) fn webcam_preview_open(self) -> bool {
        self.webcam_preview && self.webcam_row_selected()
    }

    /// Move the cursor; leaving the webcam row puts its preview away.
    pub(super) fn select(&mut self, at: usize) {
        if self.selected != at {
            self.confirm_reset_keybinds = false;
        }
        self.selected = at;
        #[cfg(feature = "hydra")]
        if !self.webcam_row_selected() {
            self.webcam_preview = false;
        }
    }

    /// Page through the rows that actually fit, including group headings.
    /// The app calls this only after an armed keybinding learn has captured
    /// its key, so PageUp and PageDown can still be learnt as shortcuts.
    pub fn key_in_frame(
        &mut self,
        code: crossterm::event::KeyCode,
        settings: &mut UiSettings,
        features: &TerminalFeatures,
        available: Rect,
    ) -> SettingsAction {
        use crossterm::event::KeyCode;
        let about_arrow =
            self.page == SettingsPage::About && matches!(code, KeyCode::Up | KeyCode::Down);
        if !matches!(
            code,
            KeyCode::PageUp | KeyCode::PageDown | KeyCode::Home | KeyCode::End
        ) && !about_arrow
        {
            return self.key(code, settings, features);
        }
        self.confirm_clear_cache = false;
        self.confirm_reset_keybinds = false;
        self.hold_scroll = false;
        let rows = self
            .geometry_for(available)
            .map(|(_, rows)| rows)
            .unwrap_or_default();
        let shown = usize::from(rows.height).max(1);
        let forwards = matches!(code, KeyCode::PageDown | KeyCode::Down | KeyCode::End);
        let target = |at: usize, last: usize, step: usize| match code {
            KeyCode::Home => 0,
            KeyCode::End => last,
            _ if forwards => at.saturating_add(step).min(last),
            _ => at.saturating_sub(step).min(last),
        };
        if self.page == SettingsPage::About {
            let last = about_content_height(rows.width).saturating_sub(shown);
            self.first = target(
                self.first.min(last),
                last,
                if about_arrow { 1 } else { shown },
            );
            return SettingsAction::Nothing;
        }
        let choices: Vec<(usize, usize)> = match self.page {
            SettingsPage::Settings | SettingsPage::Appearance | SettingsPage::Reference => {
                grouped_rows(self.rows())
                    .iter()
                    .enumerate()
                    .filter_map(|(line, row)| match row {
                        DisplayRow::Control(index) => Some((line, *index)),
                        _ => None,
                    })
                    .collect()
            }
            SettingsPage::Sources => source_lines(self.source_count, self.default_count)
                .iter()
                .enumerate()
                .filter_map(|(line, row)| match row {
                    SourceLine::Control(index) | SourceLine::Row(index) => Some((line, *index)),
                    _ => None,
                })
                .collect(),
            #[cfg(feature = "vst")]
            // The filter's echo line counts as a line wherever it shows;
            // its text is the page's to draw, not this row map's.
            SettingsPage::Vst => vst_lines(
                self.vst_folder_count,
                self.vst_standard_count,
                self.vst_preset_folder_count,
                self.vst_plugins_shown(),
                self.vst_open_listed.map(|open| (open, self.vst_open_count)),
                self.vst_filter != VstFilterState::Off,
            )
            .iter()
            .enumerate()
            .filter_map(|(line, row)| match row {
                SourceLine::Control(index) | SourceLine::Row(index) => Some((line, *index)),
                _ => None,
            })
            .collect(),
            SettingsPage::Keybinds => keybind_lines(self.keybind_count)
                .iter()
                .enumerate()
                .filter_map(|(line, row)| match row {
                    DisplayRow::Control(index) => Some((line, *index)),
                    _ => None,
                })
                .collect(),
            SettingsPage::Permissions => (0..self.permissions_count)
                .map(|index| (index, index))
                .collect(),
            SettingsPage::Collab => collab_lines(self.collab_server_count)
                .iter()
                .enumerate()
                .filter_map(|(line, row)| match row {
                    SourceLine::Control(index) | SourceLine::Row(index) => Some((line, *index)),
                    _ => None,
                })
                .collect(),
            SettingsPage::Mapping => {
                let columns = usize::from(MAPPING_COLUMNS);
                let step = (shown / usize::from(SLOT_HEIGHT)).max(1) * columns;
                self.select(target(
                    self.selected.min(MAPPING_SLOTS - 1),
                    MAPPING_SLOTS - 1,
                    step,
                ));
                self.settle_scroll(available);
                return SettingsAction::Nothing;
            }
            SettingsPage::About => unreachable!(),
        };
        if let (Some(first), Some(last)) = (choices.first(), choices.last()) {
            let at = choices
                .iter()
                .find(|(_, index)| *index == self.selected)
                .map_or(first.0, |(line, _)| *line);
            let line = target(at, last.0, shown);
            let choice = if forwards {
                choices.iter().find(|(at, _)| *at >= line).unwrap_or(last)
            } else {
                choices
                    .iter()
                    .rev()
                    .find(|(at, _)| *at <= line)
                    .unwrap_or(first)
            };
            self.select(choice.1);
        } else {
            self.select(0);
        }
        self.settle_scroll(available);
        SettingsAction::Nothing
    }

    pub fn key(
        &mut self,
        code: crossterm::event::KeyCode,
        settings: &mut UiSettings,
        features: &TerminalFeatures,
    ) -> SettingsAction {
        let before = (self.selected, self.page);
        let action = self.apply_key(code, settings, features);
        if (self.selected, self.page) != before {
            self.confirm_reset_keybinds = false;
        }
        // A key that moved the selection within a page walks it the
        // keyboard's way, margin and all. One that changed the selected
        // setting in place leaves a clicked row where the pointer left it.
        if self.page == before.1 && self.selected != before.0 {
            self.hold_scroll = false;
        }
        action
    }

    fn apply_key(
        &mut self,
        code: crossterm::event::KeyCode,
        settings: &mut UiSettings,
        features: &TerminalFeatures,
    ) -> SettingsAction {
        use crossterm::event::KeyCode;
        let change = |settings: &mut UiSettings, row: Row, forwards: bool| {
            // A switch has two states, so every key that changes it flips
            // it. A second press of the same arrow undoes the first.
            let set_switch = |value: &mut bool| {
                *value = !*value;
            };
            match row {
                Row::ShowFullPaths => set_switch(&mut settings.show_full_paths),
                Row::Rendering => settings.rendering = settings.rendering.step(forwards, features),
                // The ladder itself reads fast first, so its "forwards" is
                // a step down. The arrows read the other way: right speeds
                // the screen up, left slows it down.
                Row::FrameRate => settings.frame_rate = settings.frame_rate.step(!forwards),
                Row::Quantise => settings.quantise = settings.quantise.step(forwards),
                Row::AutoEvaluate => set_switch(&mut settings.auto_evaluate),
                Row::TypingPause => {
                    settings.typing_pause = settings.typing_pause.step(forwards);
                }
                Row::ExternalChanges => {
                    settings.external_changes = settings.external_changes.step(forwards);
                }
                Row::LoadMode => settings.load_mode = settings.load_mode.step(),
                Row::Animation => set_switch(&mut settings.animation),
                Row::Highlights => set_switch(&mut settings.highlights),
                Row::EvaluationFlash => {
                    settings.evaluation_flash = settings.evaluation_flash.step(forwards);
                }
                Row::TrimRecordings => set_switch(&mut settings.trim_recordings),
                Row::SyncNameFromMetadata => set_switch(&mut settings.sync_name_from_metadata),
                Row::HighlightFade => {
                    settings.highlight_fade = settings.highlight_fade.step(forwards);
                }
                Row::MetricDetail => {
                    settings.metric_detail = settings.metric_detail.step(forwards);
                }
                Row::OutputLatency => {
                    settings.output_latency = settings.output_latency.step(forwards);
                }
                Row::PianoSound => settings.piano_sound = settings.piano_sound.step(forwards),
                Row::PianoVolume => {
                    settings.piano_volume = if forwards {
                        settings
                            .piano_volume
                            .saturating_add(10)
                            .min(super::piano::MAX_PIANO_VOLUME)
                    } else {
                        settings.piano_volume.saturating_sub(10)
                    }
                }
                Row::MaxPolyphony => {
                    settings.max_polyphony = step_max_polyphony(settings.max_polyphony, forwards)
                }
                Row::MasterLimiter => set_switch(&mut settings.master_limiter_on),
                Row::MasterLimiterCharacter => {
                    settings.master_limiter_character =
                        step_limiter_character(settings.master_limiter_character, forwards);
                }
                Row::MasterLimiterCeiling => {
                    settings.master_limiter_ceiling_db =
                        step_limiter_ceiling(settings.master_limiter_ceiling_db, forwards);
                }
                Row::MasterLimiterMakeup => set_switch(&mut settings.master_limiter_makeup),
                Row::Minimap => set_switch(&mut settings.minimap),
                Row::ShowScrollbars => set_switch(&mut settings.show_scrollbars),
                Row::LineNumbers => set_switch(&mut settings.line_numbers),
                Row::Wrap => set_switch(&mut settings.wrap),
                Row::MasterScope => set_switch(&mut settings.master_scope),
                Row::Brackets => set_switch(&mut settings.brackets),
                Row::CaretShape => {
                    settings.caret_shape = settings.caret_shape.step(forwards);
                }
                Row::SyntaxCheck => settings.syntax_check = settings.syntax_check.step(forwards),
                Row::DefaultLanguage => {
                    let all = crate::scenes::SCENE_LANGUAGES;
                    let at = all
                        .iter()
                        .position(|language| *language == settings.default_language)
                        .unwrap_or(0);
                    let next = if forwards { at + 1 } else { at + all.len() - 1 };
                    settings.default_language = all[next % all.len()];
                }
                Row::FormatIndent => settings.format.step_indent(forwards),
                Row::FormatLineWidth => settings.format.step_line_width(forwards),
                Row::FormatChainStyle => settings.format.step_chain_style(forwards),
                Row::FormatLaneSpacing => settings.format.step_lane_spacing(forwards),
                Row::FormatOnSave => set_switch(&mut settings.format.format_on_save),
                Row::SliderSmoothing => set_switch(&mut settings.slider_smoothing),
                Row::FrequencySliderLog => set_switch(&mut settings.frequency_slider_log),
                #[cfg(feature = "hydra")]
                Row::BackdropSmoothing => set_switch(&mut settings.backdrop_smoothing),
                #[cfg(feature = "hydra")]
                Row::HydraWebcam => set_switch(&mut settings.hydra_webcam),
                Row::BackdropStrength => {
                    settings.backdrop_opacity = step_opacity(settings.backdrop_opacity, forwards);
                }
                Row::InterfaceOpacity => {
                    settings.interface_opacity = step_opacity(settings.interface_opacity, forwards);
                }
                Row::EditorOpacity => {
                    settings.editor_opacity = step_opacity(settings.editor_opacity, forwards);
                }
                Row::BeatLine => {
                    settings.beat_line = settings.beat_line.step(forwards);
                }
                Row::EvaluationAnimation => {
                    settings.evaluation_animation = settings.evaluation_animation.step(forwards);
                }
                Row::ShowMenu => set_switch(&mut settings.show_menu),
                Row::ShowHeader => set_switch(&mut settings.show_header),
                Row::ShowFooter => set_switch(&mut settings.show_footer),
                Row::Zen => set_switch(&mut settings.zen),
                Row::SetPanelSide => set_switch(&mut settings.set_panel_right),
                Row::MixerEdge => set_switch(&mut settings.mixer_top),
                Row::VizEdgeOne => {
                    settings.viz_edges[0] = settings.viz_edges[0].next(forwards);
                }
                Row::VizEdgeTwo => {
                    settings.viz_edges[1] = settings.viz_edges[1].next(forwards);
                }
                // An action row has nothing to step: Enter opens it.
                Row::GlobalPrebake
                | Row::LocalPrebake
                | Row::SetsFolder
                | Row::RecordingsFolder
                | Row::CacheDefaults
                | Row::RefreshSources
                | Row::SampleCache => {}
                Row::SampleCeiling => {
                    settings.sample_ceiling = settings.sample_ceiling.step(forwards);
                }
                Row::VideoCeiling => {
                    settings.video_ceiling = settings.video_ceiling.step(forwards);
                }
                Row::PreviewBudget => {
                    settings.preview_budget = settings.preview_budget.step(forwards);
                }
                Row::UnusedSampleIdle => {
                    settings.unused_sample_idle = settings.unused_sample_idle.step(forwards);
                }
                Row::PrecacheSources => set_switch(&mut settings.precache_sources),
                Row::ReferenceCategory(category) => {
                    if settings.shows_category(category) {
                        settings.reference_hidden.push(category);
                    } else {
                        settings
                            .reference_hidden
                            .retain(|hidden| *hidden != category);
                    }
                }
            }
        };
        // Esc and Tab are the sheet's whatever page is up: a page that
        // swallowed them would be a page you could not leave.
        if self.shows_sources() && !matches!(code, KeyCode::Esc | KeyCode::Tab | KeyCode::BackTab) {
            return self.source_key(code, settings);
        }
        if self.shows_mapping() && !matches!(code, KeyCode::Esc | KeyCode::Tab | KeyCode::BackTab) {
            return self.mapping_key(code);
        }
        #[cfg(feature = "vst")]
        if self.shows_vst()
            && (!matches!(code, KeyCode::Esc | KeyCode::Tab | KeyCode::BackTab)
                || self.vst_filter.is_typing())
        {
            return self.vst_key(code);
        }
        // The keybinds page keeps Esc and Tab for the sheet - a page you
        // could not leave is a trap - and hands a learn-armed capture its
        // key as `Capture` rather than deciding here: the app knows what
        // is being learnt, the sheet only knows what page is up.
        if self.shows_keybinds() && !matches!(code, KeyCode::Esc | KeyCode::Tab | KeyCode::BackTab)
        {
            return self.keybind_key(code, settings);
        }
        if self.shows_permissions()
            && !matches!(code, KeyCode::Esc | KeyCode::Tab | KeyCode::BackTab)
        {
            return self.permissions_key(code);
        }
        if self.shows_collab() && !matches!(code, KeyCode::Esc | KeyCode::Tab | KeyCode::BackTab) {
            return self.collab_key(code);
        }
        match code {
            KeyCode::Esc => {
                if self.confirm_reset_keybinds {
                    self.confirm_reset_keybinds = false;
                    return SettingsAction::Nothing;
                }
                // The picture is over the page, not the page: Esc puts it
                // away and leaves the sheet standing, with whatever the
                // arrows chose still chosen. The next Esc closes the sheet
                // the way it always did.
                #[cfg(feature = "hydra")]
                if self.webcam_preview_open() {
                    self.webcam_preview = false;
                    return SettingsAction::Nothing;
                }
                SettingsAction::Close
            }
            KeyCode::Enter => {
                let row = self
                    .rows()
                    .get(self.selected)
                    .filter(|_| self.shows_settings());
                match row.and_then(|row| row.opens_prebake()) {
                    Some(scope) => SettingsAction::OpenPrebake(scope),
                    None if row == Some(&Row::SetsFolder) => SettingsAction::ChooseSetsFolder,
                    None if row == Some(&Row::RecordingsFolder) => {
                        SettingsAction::ChooseRecordingsFolder
                    }
                    None if row == Some(&Row::SampleCache) => SettingsAction::ClearSampleCache,
                    #[cfg(feature = "hydra")]
                    None if row == Some(&Row::HydraWebcam) => {
                        // Enter does not change the choice; the arrows do.
                        // Enter opens the camera preview so the player can
                        // judge the row, and a second Enter closes it.
                        if self.webcam_preview {
                            self.webcam_preview = false;
                            SettingsAction::Nothing
                        } else {
                            self.webcam_preview = true;
                            SettingsAction::OpenWebcamPreview
                        }
                    }
                    None => SettingsAction::Close,
                }
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.confirm_clear_cache = false;
                #[cfg(feature = "hydra")]
                {
                    self.webcam_preview = false;
                }
                let at = TABS
                    .iter()
                    .position(|(page, ..)| *page == self.page)
                    .unwrap_or(0);
                let len = TABS.len();
                let (page, ..) = if matches!(code, KeyCode::Tab) {
                    TABS[(at + 1) % len]
                } else {
                    TABS[(at + len - 1) % len]
                };
                self.show_page(page);
                SettingsAction::Nothing
            }
            // The About page reads; it claims nothing but its own paging.
            _ if !self.shows_settings() => SettingsAction::Ignored,
            KeyCode::Up => {
                let len = self.rows().len().max(1);
                self.select((self.selected + len - 1) % len);
                SettingsAction::Nothing
            }
            KeyCode::Down => {
                let len = self.rows().len().max(1);
                self.select((self.selected + 1) % len);
                SettingsAction::Nothing
            }
            KeyCode::Right | KeyCode::Char(' ') | KeyCode::Left
                if self
                    .rows()
                    .get(self.selected)
                    .is_some_and(|row| row.opens_prebake().is_some()) =>
            {
                // Nothing changed, so nothing is remembered and the sheet
                // does not claim it kept a setting.
                SettingsAction::Nothing
            }
            KeyCode::Right | KeyCode::Char(' ') => {
                let Some(&row) = self.rows().get(self.selected) else {
                    return SettingsAction::Nothing;
                };
                let before = settings.clone();
                change(settings, row, true);
                // The preview follows the choice. A camera must not turn on
                // unseen, so the key that turns it on opens the preview. The
                // key that turns it off closes the preview.
                #[cfg(feature = "hydra")]
                if row == Row::HydraWebcam {
                    self.webcam_preview = settings.hydra_webcam;
                }
                if *settings == before {
                    SettingsAction::Nothing
                } else {
                    SettingsAction::Changed
                }
            }
            KeyCode::Left => {
                let Some(&row) = self.rows().get(self.selected) else {
                    return SettingsAction::Nothing;
                };
                let before = settings.clone();
                change(settings, row, false);
                // The preview follows the choice, as it does for Right.
                #[cfg(feature = "hydra")]
                if row == Row::HydraWebcam {
                    self.webcam_preview = settings.hydra_webcam;
                }
                if *settings == before {
                    SettingsAction::Nothing
                } else {
                    SettingsAction::Changed
                }
            }
            _ => SettingsAction::Ignored,
        }
    }

    /// The page a click on the header tabs means for the default first tab.
    pub fn tab_at(available: Rect, x: u16, y: u16) -> Option<SettingsPage> {
        Self::tab_at_for_page(available, SettingsPage::Settings, x, y)
    }

    /// The page a click on this sheet's header tabs means, respecting any
    /// horizontal scroll applied to keep the active tab visible.
    pub fn tab_at_in(&self, available: Rect, x: u16, y: u16) -> Option<SettingsPage> {
        Self::tab_at_for_page(available, self.page, x, y)
    }

    /// The page a click on the header tabs means when `active` is selected.
    pub fn tab_at_for_page(
        available: Rect,
        active: SettingsPage,
        x: u16,
        y: u16,
    ) -> Option<SettingsPage> {
        let (panel, _) = SettingsSheetView::geometry(available)?;
        if y != panel.y {
            return None;
        }
        tab_layout(panel.width, active)
            .spans
            .into_iter()
            .find(|(start, label, _)| {
                x >= panel.x + start && x < panel.x + start + label.len() as u16
            })
            .map(|(_, _, page)| page)
    }

    pub fn show_page(&mut self, page: SettingsPage) {
        if self.page != page {
            self.navigation = self.remembered_navigation();
            let position = self.navigation.positions[page as usize];
            self.selected = position.selected;
            self.first = position.first;
            self.hold_scroll = position.hold_scroll;
            self.confirm_clear_cache = false;
            self.confirm_reset_keybinds = false;
            #[cfg(feature = "hydra")]
            {
                self.webcam_preview = false;
            }
        }
        self.page = page;
    }

    pub(super) fn remembered_navigation(self) -> SettingsNavigation {
        let mut navigation = self.navigation;
        navigation.page = self.page;
        navigation.positions[self.page as usize] = SettingsPosition {
            selected: self.selected,
            first: self.first,
            hold_scroll: self.hold_scroll,
        };
        navigation
    }

    /// The rows a key's move keeps between the selection and an edge, or
    /// none after a click.
    fn scroll_margin(self, shown: usize) -> usize {
        if self.hold_scroll {
            0
        } else {
            super::scroll::margin(shown)
        }
    }

    /// The first row drawn of a page of `total` plain rows, `shown` at a
    /// time: the selection among them, with its margin kept.
    fn first_row(self, shown: usize, total: usize) -> usize {
        super::scroll::follow(
            self.first,
            self.selected,
            shown,
            total,
            self.scroll_margin(shown),
        )
    }

    /// The first display line drawn of a grouped page, `shown` at a time.
    fn first_line(self, shown: usize, display: &[DisplayRow]) -> usize {
        if display.is_empty() {
            return 0;
        }
        let selected_line = display
            .iter()
            .position(|line| *line == DisplayRow::Control(self.selected))
            .unwrap_or(0);
        // The margin counts settings, not lines: a group's title and the
        // blank line above it are not choices, and a margin spent on them
        // would still hide the next group's first settings.
        let margin = self.scroll_margin(shown);
        let is_setting = |line: usize| matches!(display.get(line), Some(DisplayRow::Control(_)));
        let follow = |from: usize| {
            super::scroll::follow_choices(
                from,
                selected_line,
                shown,
                display.len(),
                margin,
                is_setting,
            )
        };
        let first = follow(self.first);
        let header = display[..=selected_line.min(display.len() - 1)]
            .iter()
            .rposition(|line| matches!(line, DisplayRow::Header { .. }))
            .unwrap_or(0);
        // Keep the selected group's label when the page can start at it with
        // the margin still kept both ways - the title then stays put there,
        // since that start is one the margin would not move. Taller groups
        // still scroll every setting into view. Not while a click holds the
        // page: the title coming into view would move the clicked row out
        // from the pointer.
        if !self.hold_scroll && first > header && follow(header) == header {
            header
        } else {
            first
        }
    }

    /// The first line drawn of the sources page, `shown` at a time: the
    /// cursor's choice among the page's rows (cache controls, imports,
    /// shipped packs) with its margin kept, by the same walk the other
    /// pages use. Headers and the gaps between groups are lines, not
    /// choices, and never spend the margin. The walk starts from
    /// `self.first`, not from the selection alone, so the window keeps its
    /// place while the cursor stays clear of the margin.
    fn first_sources(self, shown: usize, imported: usize, shipped: usize) -> usize {
        self.first_choice(shown, &source_lines(imported, shipped))
    }

    /// The same walk over the lines of a page: the sources page or the vst
    /// page.
    fn first_choice(self, shown: usize, lines: &[SourceLine]) -> usize {
        let selected_line = lines
            .iter()
            .position(|line| match line {
                SourceLine::Control(index) | SourceLine::Row(index) => *index == self.selected,
                _ => false,
            })
            .unwrap_or(0);
        let is_choice = |line: usize| {
            matches!(
                lines.get(line),
                Some(SourceLine::Control(_)) | Some(SourceLine::Row(_))
            )
        };
        super::scroll::follow_choices(
            self.first,
            selected_line,
            shown,
            lines.len(),
            self.scroll_margin(shown),
            is_choice,
        )
    }

    /// Keep where the page is scrolled to, for the next key to move from.
    /// The app calls it after every key the sheet takes, with the frame the
    /// sheet is drawn in.
    pub fn settle_scroll(&mut self, available: Rect) {
        let Some((_, rows)) = self.geometry_for(available) else {
            return;
        };
        let shown = usize::from(rows.height).max(1);
        self.first = match self.page {
            SettingsPage::Settings | SettingsPage::Appearance | SettingsPage::Reference => {
                self.first_line(shown, &grouped_rows(self.rows()))
            }
            SettingsPage::Keybinds => self.first_line(shown, &keybind_lines(self.keybind_count)),
            SettingsPage::Permissions => self.first_row(shown, self.permissions_count),
            SettingsPage::Collab => {
                self.first_choice(shown, &collab_lines(self.collab_server_count))
            }
            SettingsPage::Sources => {
                self.first_sources(shown, self.source_count, self.default_count)
            }
            #[cfg(feature = "vst")]
            SettingsPage::Vst => self.first_choice(
                shown,
                &vst_lines(
                    self.vst_folder_count,
                    self.vst_standard_count,
                    self.vst_preset_folder_count,
                    self.vst_plugins_shown(),
                    self.vst_open_listed.map(|open| (open, self.vst_open_count)),
                    self.vst_filter != VstFilterState::Off,
                ),
            ),
            SettingsPage::Mapping => self.mapping_first(rows),
            SettingsPage::About => self
                .first
                .min(about_content_height(rows.width).saturating_sub(shown)),
        };
    }

    fn mapping_first(self, rows: Rect) -> usize {
        let shown = (usize::from(rows.height) / usize::from(SLOT_HEIGHT)).max(1);
        super::scroll::follow(
            self.first,
            self.selected.min(MAPPING_SLOTS - 1) / usize::from(MAPPING_COLUMNS),
            shown,
            MAPPING_SLOTS.div_ceil(usize::from(MAPPING_COLUMNS)),
            0,
        )
    }

    /// The page the sheet is on.
    pub fn page(self) -> SettingsPage {
        self.page
    }

    pub fn row_at_for(self, available: Rect, x: u16, y: u16) -> Option<usize> {
        let (_, rows) = self.geometry_for(available)?;
        if x <= rows.x || x >= rows.right().saturating_sub(1) || y < rows.y || y >= rows.bottom() {
            return None;
        }
        let shown = usize::from(rows.height).max(1);
        let display = grouped_rows(self.rows());
        let first = self.first_line(shown, &display);
        let offset = usize::from(y - rows.y);
        match display.get(first + offset) {
            Some(DisplayRow::Control(index)) => Some(*index),
            _ => None,
        }
    }

    /// Reserve a footer row for the sample drop hint. Reserve a larger
    /// camera thumbnail only while the Hydra webcam preview is open.
    pub fn geometry_for(self, available: Rect) -> Option<(Rect, Rect)> {
        let (panel, rows) = SettingsSheetView::geometry(available)?;
        if self.shows_sources() {
            return Some((
                panel,
                Rect {
                    height: rows.height.saturating_sub(1),
                    ..rows
                },
            ));
        }
        // The permissions page's hint wraps to a second line on a wide terminal,
        // and a cut hint loses either its keys or its warning of what a
        // trusted script does. The list is short; one row of it pays for
        // the whole hint.
        if self.shows_permissions() {
            return Some((
                panel,
                Rect {
                    height: rows.height.saturating_sub(1),
                    ..rows
                },
            ));
        }
        if self.shows_collab() {
            return Some((
                panel,
                Rect {
                    height: rows.height.saturating_sub(1),
                    ..rows
                },
            ));
        }
        // Two footer rows on the vst page: the plugin count and the hint.
        #[cfg(feature = "vst")]
        if self.shows_vst() {
            return Some((
                panel,
                Rect {
                    height: rows.height.saturating_sub(2),
                    ..rows
                },
            ));
        }
        #[cfg(feature = "hydra")]
        if self.webcam_preview_open() {
            let preview_height = (available.width / 10).clamp(4, 16).min(
                panel
                    .height
                    .saturating_sub(SettingsSheetView::MIN_ROWS_SHOWN + 4),
            );
            return Some((
                panel,
                Rect {
                    height: panel.height.saturating_sub(preview_height + 4),
                    ..rows
                },
            ));
        }
        Some((panel, rows))
    }

    /// The mapping slot under a point, while the mapping page is up.
    pub fn slot_at(self, available: Rect, x: u16, y: u16) -> Option<usize> {
        if !self.shows_mapping() {
            return None;
        }
        let (_, rows) = self.geometry_for(available)?;
        SlotGrid::scrolled(rows, self.mapping_first(rows))?.at(x, y)
    }

    fn row_offset_at(self, available: Rect, x: u16, y: u16) -> Option<(usize, usize)> {
        let (_, rows) = self.geometry_for(available)?;
        if x < rows.x || x >= rows.right() || y < rows.y || y >= rows.bottom() {
            return None;
        }
        Some((usize::from(rows.height).max(1), usize::from(y - rows.y)))
    }

    /// The keybind row under a point, while the keybinds page is up: the
    /// action whose Enter or click would learn, found the way the page
    /// draws its rows - same geometry, same scroll.
    pub fn keybind_row_at(self, available: Rect, x: u16, y: u16) -> Option<usize> {
        if !self.shows_keybinds() {
            return None;
        }
        let (shown, offset) = self.row_offset_at(available, x, y)?;
        let lines = keybind_lines(self.keybind_count);
        let first = self.first_line(shown, &lines);
        match lines.get(first + offset) {
            Some(DisplayRow::Control(index)) => Some(*index),
            _ => None,
        }
    }

    /// The row under a point, while the permissions page is up.
    pub fn permission_row_at(self, available: Rect, x: u16, y: u16) -> Option<usize> {
        if !self.shows_permissions() {
            return None;
        }
        let (shown, offset) = self.row_offset_at(available, x, y)?;
        let index = self.first_row(shown, self.permissions_count) + offset;
        (index < self.permissions_count).then_some(index)
    }

    /// The source under a point, while the sources page is up: an import
    /// or a shipped pack, by the index the cursor walks, found the way the
    /// page draws its lines - same rule and hint lines, same scroll. The
    /// rule and the "no imports" line are not rows, and answer nothing.
    /// The same window the page draws: settled, never re-pinned to the
    /// selection, or a click would move the list under the pointer.
    pub fn source_row_at(self, available: Rect, x: u16, y: u16) -> Option<usize> {
        if !self.shows_sources() {
            return None;
        }
        let len = SOURCE_CONTROL_COUNT + self.source_count + self.default_count;
        if len == 0 {
            return None;
        }
        let lines = source_lines(self.source_count, self.default_count);
        self.choice_at(available, x, y, &lines)
    }

    /// The row under a point while the Collaboration page is up.
    pub fn collab_row_at(self, available: Rect, x: u16, y: u16) -> Option<usize> {
        if !self.shows_collab() {
            return None;
        }
        let lines = collab_lines(self.collab_server_count);
        self.choice_at(available, x, y, &lines)
    }

    /// The row under a point, while the vst page is up: an action or a
    /// folder, by the index the cursor walks.
    #[cfg(feature = "vst")]
    pub fn vst_row_at(self, available: Rect, x: u16, y: u16) -> Option<usize> {
        if !self.shows_vst() {
            return None;
        }
        let lines = vst_lines(
            self.vst_folder_count,
            self.vst_standard_count,
            self.vst_preset_folder_count,
            self.vst_plugins_shown(),
            self.vst_open_listed.map(|open| (open, self.vst_open_count)),
            self.vst_filter != VstFilterState::Off,
        );
        self.choice_at(available, x, y, &lines)
    }

    /// The choice on the line under a point, in the window the page draws.
    fn choice_at(self, available: Rect, x: u16, y: u16, lines: &[SourceLine]) -> Option<usize> {
        let (shown, offset) = self.row_offset_at(available, x, y)?;
        let first = self.first_choice(shown, lines);
        match lines.get(first + offset) {
            Some(SourceLine::Control(index)) | Some(SourceLine::Row(index)) => Some(*index),
            _ => None,
        }
    }

    /// The display line at a point, including group borders. For an actual
    /// selectable control use [`Self::row_at_for`], which accounts for scroll.
    pub fn row_at(available: Rect, x: u16, y: u16) -> Option<usize> {
        let (_, rows) = SettingsSheetView::geometry(available)?;
        (x >= rows.x && x < rows.right() && y >= rows.y && y < rows.bottom())
            .then(|| usize::from(y - rows.y))
    }
}
