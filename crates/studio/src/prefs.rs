//! What the studio remembers between sessions: `studio.json` in Rustel's
//! config folder, beside the user themes. One small file, read
//! once at start and written when a choice is made, so a set opens the way
//! it was left.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::bounded_file::{self, MAX_DOCUMENT_BYTES};

pub const PREFS_FILE_NAME: &str = "studio.json";
/// The folder new sets are made in, beside the preferences.
pub const SETS_DIRECTORY_NAME: &str = "sets";

/// The preferences file this thread reads and writes.
///
/// Production uses one name. The test build uses one name per thread: the
/// suite runs many `App`s at once, and `flush_prefs` saves whenever a panel
/// moves or a widget is added. With one shared file, a test can read the
/// widgets that another test wrote.
///
/// An `App` touches preferences only from the thread that owns it, so one
/// name per thread keeps each test's file private without a lock.
#[cfg(not(test))]
fn prefs_file_name() -> std::borrow::Cow<'static, str> {
    std::borrow::Cow::Borrowed(PREFS_FILE_NAME)
}

#[cfg(test)]
fn prefs_file_name() -> std::borrow::Cow<'static, str> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    thread_local! {
        static NAME: String = format!(
            "studio-test-{}.json",
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
    }
    std::borrow::Cow::Owned(NAME.with(String::clone))
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct StudioPrefs {
    /// Advanced rendering override; absent means Automatic. The obsolete
    /// `graphics` key stays ignored so stale pixel settings do not reappear.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendering: Option<String>,
    /// Shortcut conflict profile override; absent means automatic detection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor_keybindings: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vim_mappings_path: Option<String>,
    /// Whether j k h l move lists while Vim editor keys are on. Absent
    /// means on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vim_list_navigation: Option<bool>,
    /// Whether Vim yanks and deletes also fill the system clipboard.
    /// Absent means off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vim_clipboard: Option<bool>,
    /// How often the screen repaints while a set plays: `60`, `30`, `15`
    /// or `8`. Absent is sixty, which is what a machine with cores to
    /// spare should have.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_rate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_full_paths: Option<bool>,
    /// The theme chosen in the picker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// `off`, `beat`, `cycle`, or a number of cycles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quantise: Option<String>,
    /// Whether a score edit applies itself once typing pauses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_evaluate: Option<bool>,
    /// How long typing must pause first: `250ms`, `500ms`, `1s` or `2s`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typing_pause: Option<String>,
    /// What another program's save of the open score does: `off`, `sync`
    /// or `sync-eval`. Absent is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_changes: Option<String>,
    /// Whether an update renames the score's file from its `@title` and
    /// `@lang` fields. Absent is on. Read under its old name too.
    #[serde(
        default,
        alias = "sync_name_from_title",
        skip_serializing_if = "Option::is_none"
    )]
    pub sync_name_from_metadata: Option<bool>,
    /// `wait` or `async`. `strudel-like` still reads as async.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock_out: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock_in: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi_offset_ms: Option<i32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub midi_port_offsets_ms: BTreeMap<String, i32>,
    /// The MIDI destinations this machine is allowed to open, by port name.
    /// A port not named here is never opened, and a score that asks for it
    /// is told so rather than playing into nothing.
    ///
    /// ABSENT and present-but-empty mean different things, which is why this
    /// is an `Option` around a list that is usually shorter than the list of
    /// ports. Absent is a studio that predates the switch: every port on the
    /// machine at that first launch is taken as enabled, because a set that
    /// was playing last week must not open silent this week. Empty is
    /// somebody having turned everything off, and is honoured.
    ///
    /// A port that appears LATER - something just plugged in - is off until
    /// it is ticked. That is the half of "off by default" worth having: a
    /// device you have only now connected does not start receiving a set
    /// already in progress.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi_out_enabled: Option<Vec<String>>,
    /// The MIDI sources this machine is allowed to open, on the same terms
    /// as [`Self::midi_out_enabled`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi_in_enabled: Option<Vec<String>>,
    /// The destinations that are off and equal to an enabled one but for the
    /// ALSA address, so that the enabled one's tick never moves to them.
    /// Absent in preferences from before ticks followed an address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi_out_off: Option<Vec<String>>,
    /// The sources, on the same terms as [`Self::midi_out_off`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi_in_off: Option<Vec<String>>,
    /// The audio input `s("in")` plays.
    ///
    /// Remembered where the audio OUTPUT deliberately is not: an output falls
    /// back to the host default and still makes sound, while a missing input
    /// leaves a score that listens silently silent, with nothing on screen to
    /// say why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_input: Option<String>,
    /// The mixer's input fader, in tenths of a decibel (the prefs compare
    /// as equal, and a float does not): a microphone that needs a boost
    /// needs it every time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_gain_tenths_db: Option<i32>,
    /// The output buffer size: `auto`, or a size in frames. Whoever tuned
    /// the output latency once wants it every launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_latency: Option<String>,
    /// Default voice limit; absent retains the existing 128-voice policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_polyphony: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub piano_sound: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub piano_volume: Option<u16>,
    /// The master limiter: `off`, or a ceiling and a character as
    /// `-1.0:transparent`. Absent is off, which is the default - it is
    /// latency on everything that plays, so it is opted into rather than
    /// out of, and whoever opted in wants it every launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub master_limiter: Option<String>,
    /// Where that limiter holds, in tenths of a dB. Its own line because
    /// it outlives being switched off: a player who set -6 and then turned
    /// the limiter off to hear something wants -6 back at the next launch,
    /// not the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub master_limiter_ceiling_tenths_db: Option<i16>,
    /// How that limiter works, by its key. Its own line for the same
    /// reason as the ceiling: the line above says `off` while the limiter
    /// is off, and a character has to survive that to come back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub master_limiter_mode: Option<String>,
    /// Whether that ceiling is brought back up to full scale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub master_limiter_makeup: Option<bool>,
    /// The mixer panel (F4) is open, along the top or the bottom, and how
    /// many rows tall it was made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mixer_panel: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mixer_top: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mixer_rows: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub animation: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlights: Option<bool>,
    /// Which evaluation outcomes flash: full, on-success, or off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluation_flash: Option<String>,
    /// How the evaluation flash moves over the code it ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluation_animation: Option<String>,
    /// A finished recording has its leading and trailing silence cut before
    /// it is saved. On by default: the silence around a take is the count-in
    /// and the wait for the next one, not part of the performance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim_recordings: Option<bool>,
    /// How long a sounding mark lingers after its event: theme, off,
    /// 150ms, 300ms, 600ms or 1s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight_fade: Option<String>,
    /// How much process and machine detail the header draws: none,
    /// basic, advanced or full. Absent is basic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metric_detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimap: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_scrollbars: Option<bool>,
    /// The set panel docks at the right rather than the left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_panel_right: Option<bool>,
    /// The set browser's preferred width, in terminal columns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_panel_width: Option<u16>,
    /// The visuals docks: each its edge, whether it was open, and its
    /// widgets - the studio's own, the same in every set and every launch.
    #[serde(default = "super::viz_panel::DockPrefs::defaults")]
    pub visuals: [super::viz_panel::DockPrefs; super::viz_panel::DOCKS],
    /// The first dock's keeping before the docks had a record each,
    /// read once to carry it over and never written again.
    #[serde(default, skip_serializing)]
    pub viz_panel_right: Option<bool>,
    #[serde(default, skip_serializing)]
    pub viz_panel: Option<bool>,
    #[serde(default, skip_serializing)]
    pub widgets: Vec<super::viz_panel::WidgetSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_numbers: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrap: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub master_scope: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brackets: Option<bool>,
    /// DECSCUSR caret shape. Absent keeps the historical steady bar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caret_shape: Option<String>,
    /// When the editor marks the syntax checker's findings: `full`,
    /// `on-update` or `off`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub syntax_check_mode: Option<String>,
    /// The language of a new scene, by its file extension: `strudel`,
    /// `mini`, `mondo` or `tidal`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_language: Option<String>,
    /// Score formatting rules editable in `studio.json` (and basic behavior
    /// switches in Settings > General > Formatting).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<FormatPrefs>,
    /// The log panel opens showing the running commentary too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_verbose: Option<bool>,
    /// ⇧F9: the log is docked furniture - like the mixer panel - rather
    /// than a sheet, and comes back that way at the next launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_sticky: Option<bool>,
    /// Which edge the sticky log docks at: `top` or `bottom`. A file from
    /// when the log could be a column may say `left` or `right`; it still
    /// reads, and the log comes back along the bottom.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_edge: Option<super::viz_panel::Edge>,
    /// The rows the sticky log's band was made with `-` and `+`. Absent,
    /// it takes a third of the terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_height: Option<u16>,
    /// The memory breakdown is docked, and comes back docked at the next
    /// launch. `memory_edge` is `top` or `bottom`; absent is the bottom.
    /// `memory_height` is the height in rows once `-` or `+` set it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_docked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_edge: Option<super::viz_panel::Edge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_height: Option<u16>,
    /// The examples tab hands over one `$: stack(...)` rather than a voice
    /// a line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(alias = "generator_stack")]
    pub examples_stack: Option<bool>,
    /// The browser's lists of things to hear play each row the cursor
    /// lands on: the samples, chords and scales tabs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_preview: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backdrop_smoothing: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slider_smoothing: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frequency_slider_log: Option<bool>,
    /// The bounds a knob's form set for it, keyed by the call and the
    /// parameter: `set:cutoff` for an object entry, `ring:#0` for the
    /// first positional argument. Text rather than numbers, so the file
    /// keeps what the form wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knob_ranges: Option<std::collections::BTreeMap<String, KnobRange>>,
    /// The parameters chosen for a plugin's knobs panel: plugin name →
    /// the keys the score writes. The same plugin shows the same rails
    /// in every set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vst_knobs: Option<std::collections::BTreeMap<String, Vec<String>>>,
    /// The knobs column is open, and comes back open at the next launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knobs_panel: Option<bool>,
    /// The twelve mapping slots, in order: the MIDI knob (`cc74/ch2`) or
    /// the gamepad axis (`x1`) that drives each one, `off` for a slot
    /// nobody has bound. Slot `n` drives the `n`th slider of whatever
    /// score is playing, so the list is global and outlives the set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mappings: Option<Vec<String>>,
    /// What each slot does with its controller's position: `scaled`,
    /// `jump`, `relative`. Same order and length as `mappings`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover: Option<Vec<String>>,
    /// Explicit consent for score-requested Hydra webcam capture. Kept even
    /// by builds without Hydra so temporarily using a lean binary does not
    /// erase the operator's choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hydra_webcam: Option<bool>,
    /// The folder the last export was written to: where the next one
    /// starts. Absent until an export has happened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_directory: Option<String>,
    /// Where new sets are made: absent, `sets/` beside this file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sets_directory: Option<String>,
    /// Where finished audio takes are written: absent, `recordings/` beside
    /// this file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recordings_directory: Option<String>,
    /// The set open when the studio last wrote its preferences: what a
    /// bare `rustel studio` opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_set: Option<String>,
    /// The sets opened lately, newest first, for File > Open recent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_sets: Vec<String>,
    /// The name last confirmed for a shared room, offered the next time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collab_name: Option<String>,
    /// Legacy single-platform choice kept for reading older `studio.json` files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collab_platform: Option<String>,
    /// Legacy single-server choice kept for reading older `studio.json` files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collab_server: Option<String>,
    /// Configured collaboration servers (0 to many). `None` means not yet
    /// customised and resolves to [`default_collab_server`];
    /// `Some(vec![])` means the user explicitly removed every server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collab_servers: Option<Vec<CollabServerPref>>,
    /// Whether the set panel was open, so it comes back open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_panel: Option<bool>,
    /// The three opacities, and the one place their `Option` carries meaning.
    ///
    /// **Present means the reader chose this**, so it outlives a restart and
    /// no theme may overwrite it again. **Absent means follow the theme**, so
    /// the next theme applied gets to suggest. Applying a theme clears them;
    /// touching the setting writes them. Without that distinction the file
    /// cannot tell "85 because this theme asked" from "85 because the reader
    /// chose it", and a theme would either overwrite the reader's tuning on
    /// every launch or be frozen out by their first nudge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backdrop_opacity: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface_opacity: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor_opacity: Option<u8>,
    /// How the beat line under the header moves: off, pulse, travel or
    /// wave.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beat_line: Option<String>,
    /// The File / Edit menu bar along the top. Absent is shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_menu: Option<bool>,
    /// The rustel PLAYING tempo line. Absent is shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_header: Option<bool>,
    /// The footer's meter, orbits and device chips. Absent is shown. Off
    /// still keeps the notices and the status line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_footer: Option<bool>,
    /// Folders and packs the player imported, which every set sees.
    /// Order is precedence within the layer: a later row wins a name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sample_sources: Vec<SampleSourcePref>,
    /// Folders with VST3 plugins the player added. The plugin host reads
    /// them before the standard folders of the system.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vst_folders: Vec<String>,
    /// Folders with `.vstpreset` files the player added, in any folder
    /// structure: the header of each file says its plugin.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preset_folders: Vec<String>,
    /// Whether an imported source is fetched into the cache in the
    /// background rather than on the first note that needs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precache_sources: Option<bool>,
    /// The reference categories the player hides, by tag.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reference_hidden: Vec<String>,
    /// The origins the player trusts for `import('https://...')` in a
    /// score, such as `https://glossing.dev`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub import_origins: Vec<String>,
    /// The sources the player allows for a score's `samples()`, images and
    /// videos, as `--allow-sample-origin` allows one: a domain, or an
    /// address. The trusted origins of an older studio read as addresses.
    #[serde(
        default,
        alias = "sample_origins",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub allowed_sources: Vec<String>,
    /// The folder `samples('local:')` and relative Hydra paths read, as
    /// `--allow-local-samples` does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_sample_root: Option<String>,
    /// The `ws://` addresses the player allows for `websocket(url)`, as
    /// `--allow-websocket` does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub websocket_addresses: Vec<String>,
    /// What an imported bank was renamed to, by the name it arrived under.
    /// An overlay: the files are untouched, and removing the entry brings
    /// the old name back.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub sample_renames: std::collections::BTreeMap<String, String>,
    /// Aliases keyed first by source, then by the bank's original name.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub sample_source_renames:
        std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    /// Ceiling on decoded PCM the sounding score does not name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_budget: Option<String>,
    /// The most one sound may hold, by rung key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_ceiling: Option<String>,
    /// The most one video file may hold, by rung key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_ceiling: Option<String>,
    /// After this long without a sample preview, unused decoded PCM is dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unused_sample_idle: Option<String>,
    /// The learnt keyboard shortcuts, as Settings ▸ Keybinds keeps them.
    /// Only OVERRIDES are here; an action absent from the list keeps the
    /// studio's own chord, so a new default ships to everyone who has not
    /// re-bound it. An untouched table writes nothing at all, the way an
    /// unset option is absent rather than empty.
    #[serde(
        default,
        skip_serializing_if = "super::keybinds::KeybindPrefs::is_empty"
    )]
    pub keybinds: super::keybinds::KeybindPrefs,
    /// The keys this build does not know, as the file has them: the keys
    /// of a newer build. A save writes them back, so the newer build finds
    /// its settings again.
    #[serde(flatten)]
    pub(crate) other_keys: OtherKeys,
    /// The values of known keys that did not read: see [`Unread`].
    #[serde(skip)]
    pub(crate) unread: Unread,
}

/// The values of known keys that did not read: a value in a form of an
/// older or a newer build. Each setting of these keys has its default.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Unread {
    /// The values as the file has them.
    written: serde_json::Map<String, serde_json::Value>,
    /// What this build writes for each of these keys while the setting
    /// stays as the read left it. An absent key writes nothing.
    untouched: serde_json::Map<String, serde_json::Value>,
}

/// The keys that builds before this one wrote and that no build reads now.
/// A key of this list leaves the file at the next save. Each other key
/// that this build does not know stays in the file.
const RETIRED_KEYS: &[&str] = &[
    "graphics",
    "slider_cc",
    "slider_cc_push",
    "slider_stick",
    "syntax_check",
    "webcam_preview_braille",
];

/// The old names of keys that a field reads under its new name. Only an
/// older build writes an old name, so an old name that does not read is
/// not written back: the field writes its new name.
const RENAMED_KEYS: &[&str] = &["generator_stack", "sample_origins"];

/// The keys of a preferences file that no field of [`StudioPrefs`] reads,
/// with no retired key among them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub(crate) struct OtherKeys(serde_json::Map<String, serde_json::Value>);

impl<'de> Deserialize<'de> for OtherKeys {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut keys = serde_json::Map::deserialize(deserializer)?;
        keys.retain(|key, _| !RETIRED_KEYS.contains(&key.as_str()));
        Ok(Self(keys))
    }
}

/// Read a preferences file key by key. A key whose value does not read
/// keeps its default, and the other keys keep their values: one setting
/// that another build wrote in another form does not take all the others
/// with it. `None` when the text is not a JSON object.
fn read_prefs(text: &str) -> Option<StudioPrefs> {
    let serde_json::Value::Object(file) = serde_json::from_str(text).ok()? else {
        return None;
    };
    if let Ok(prefs) = serde_json::from_value(serde_json::Value::Object(file.clone())) {
        return Some(prefs);
    }
    let mut read = serde_json::Map::new();
    let mut unread = serde_json::Map::new();
    for (key, value) in file {
        let mut tried = read.clone();
        tried.insert(key.clone(), value.clone());
        if serde_json::from_value::<StudioPrefs>(serde_json::Value::Object(tried.clone())).is_ok() {
            read = tried;
        } else {
            unread.insert(key, value);
        }
    }
    let mut prefs: StudioPrefs = serde_json::from_value(serde_json::Value::Object(read)).ok()?;
    // The studio writes its settings into the preferences before each
    // save, so what it writes for an untouched setting is the setting
    // after that round.
    let mut untouched = prefs.clone();
    untouched.set_ui_settings(&untouched.ui_settings());
    let untouched = serde_json::to_value(untouched).unwrap_or_default();
    prefs.unread = Unread {
        untouched: unread
            .keys()
            .filter_map(|key| Some((key.clone(), untouched.get(key)?.clone())))
            .collect(),
        written: unread,
    };
    Some(prefs)
}

/// One imported sample source, as `studio.json` keeps it.
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct SampleSourcePref {
    /// A folder path, a URL, or any spelling a score could write -
    /// `github:user/repo`.
    pub spec: String,
    /// Off keeps the row and drops its sounds, so a pack you want back
    /// next week does not have to be found again.
    #[serde(default = "yes")]
    pub enabled: bool,
}

/// The name of the server a fresh install offers: Flok's public relay, with
/// the subset that the Strudel web page plays.
pub const DEFAULT_COLLAB_SERVER_NAME: &str = "Flok";

/// The address of the server a fresh install offers.
pub const DEFAULT_COLLAB_SERVER_URL: &str = "wss://flok.cc";

/// The server a fresh install offers, as a settings entry.
pub fn default_collab_server() -> CollabServerPref {
    CollabServerPref {
        name: DEFAULT_COLLAB_SERVER_NAME.to_owned(),
        protocol: super::collab::PROTOCOLS[0].id().to_owned(),
        server: DEFAULT_COLLAB_SERVER_URL.to_owned(),
        dialect: super::collab::CollabDialect::Strudel,
    }
}

/// One configured collaboration server, as `studio.json` keeps it.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct CollabServerPref {
    /// User-visible server label (e.g. `"Flok"`, `"Studio Jam"`).
    /// Falls back to the server address when blank.
    #[serde(default)]
    pub name: String,
    /// Protocol id from [`crate::collab::PROTOCOLS`], e.g. `"relay"`.
    /// Older files call it `platform`.
    #[serde(alias = "platform")]
    pub protocol: String,
    /// Server address, e.g. `"wss://flok.cc"`.
    pub server: String,
    /// Dialect subset enforced when joining via this entry.
    #[serde(default)]
    pub dialect: super::collab::CollabDialect,
}

impl CollabServerPref {
    /// Label shown in Settings, pickers, and menus.
    pub fn display_name(&self) -> &str {
        let trimmed = self.name.trim();
        if trimmed.is_empty() {
            self.server.trim()
        } else {
            trimmed
        }
    }
}

/// Normalize a collaboration server URL for duplicate checks: trim whitespace
/// and trailing slashes, and fold the scheme and host to lowercase.
pub fn normalize_collab_server_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let (authority, tail) = match rest.find('/') {
            Some(slash) => (&rest[..slash], &rest[slash..]),
            None => (rest, ""),
        };
        format!(
            "{}://{}{}",
            scheme.to_ascii_lowercase(),
            authority.to_ascii_lowercase(),
            tail
        )
    } else {
        trimmed.to_ascii_lowercase()
    }
}

/// Add `aliases` to the source `into`. An alias already set there wins.
fn merge_aliases(
    renames: &mut std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    into: String,
    aliases: std::collections::BTreeMap<String, String>,
) {
    let kept = renames.entry(into).or_default();
    for (bank, alias) in aliases {
        kept.entry(bank).or_insert(alias);
    }
}

fn yes() -> bool {
    true
}

/// `path` made absolute, with `.` and `..` read off by name and without
/// the verbatim `\\?\` prefix `canonicalize` gives on Windows.
fn comparable_path(path: &std::path::Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let text = absolute.to_string_lossy();
    let mut resolved = PathBuf::new();
    for part in
        std::path::Path::new(rustel_runtime::samples::without_verbatim_prefix(&text).as_ref())
            .components()
    {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                resolved.pop();
            }
            part => resolved.push(part),
        }
    }
    resolved
}

/// Whether two file names name one entry: on Windows without case, as its
/// file system compares them.
pub(super) fn same_file_name(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

/// The names of `path` below `folder`, when `path` is `folder` or lies
/// inside it. Both are compared as [`comparable_path`] spells them, name
/// by name as [`same_file_name`] compares them.
pub(super) fn names_below(folder: &std::path::Path, path: &std::path::Path) -> Option<Vec<String>> {
    let names = |path: &std::path::Path| -> Vec<String> {
        comparable_path(path)
            .to_string_lossy()
            .split(std::path::is_separator)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let (folder, path) = (names(folder), names(path));
    (!folder.is_empty()
        && path.len() >= folder.len()
        && folder.iter().zip(&path).all(|(a, b)| same_file_name(a, b)))
    .then(|| path[folder.len()..].to_vec())
}

/// The most sets Open recent offers.
pub const RECENT_SETS: usize = 8;

/// One remembered bound of a knob, as its form wrote it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct KnobRange {
    pub min: String,
    pub max: String,
    pub step: String,
}

/// Score formatting rules stored under `"format"` in `studio.json`.
///
/// Every field is optional so users can override just the rules they care about
/// in `studio.json`, while Studio preserves all rules on save.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct FormatPrefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub indent_width: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_tabs: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_width: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain_style: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_lane_spacing",
        skip_serializing_if = "Option::is_none"
    )]
    pub blank_lines_between_lanes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trailing_commas: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semicolons: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_on_save: Option<bool>,
}

fn deserialize_lane_spacing<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
        Str(String),
        Int(u64),
    }
    Ok(
        Option::<Raw>::deserialize(deserializer)?.map(|raw| match raw {
            Raw::Str(text) => text,
            Raw::Int(0) => "none".to_owned(),
            Raw::Int(1) => "one".to_owned(),
            Raw::Int(other) => other.to_string(),
        }),
    )
}

impl FormatPrefs {
    pub fn to_settings(&self) -> super::settings::FormatSettings {
        let mut options = rustel_runtime::FormatOptions::default();
        if let Some(width) = self.indent_width {
            options.indent_width = width;
        }
        if let Some(use_tabs) = self.use_tabs {
            options.use_tabs = use_tabs;
        }
        if let Some(line_width) = self.line_width {
            options.line_width = line_width;
        }
        if let Some(style) = self
            .chain_style
            .as_deref()
            .and_then(rustel_runtime::ChainStyle::parse)
        {
            options.chain_style = style;
        }
        if let Some(spacing) = self
            .blank_lines_between_lanes
            .as_deref()
            .and_then(rustel_runtime::LaneSpacing::parse)
        {
            options.blank_lines_between_lanes = spacing;
        }
        if let Some(commas) = self
            .trailing_commas
            .as_deref()
            .and_then(rustel_runtime::TrailingCommas::parse)
        {
            options.trailing_commas = commas;
        }
        if let Some(semicolons) = self.semicolons {
            options.semicolons = semicolons;
        }
        super::settings::FormatSettings {
            options: options.normalized(),
            format_on_save: self.format_on_save.unwrap_or(false),
        }
    }

    pub fn from_settings(settings: super::settings::FormatSettings) -> Self {
        let options = settings.options.normalized();
        Self {
            indent_width: Some(options.indent_width),
            use_tabs: Some(options.use_tabs),
            line_width: Some(options.line_width),
            chain_style: Some(options.chain_style.key().to_owned()),
            blank_lines_between_lanes: Some(options.blank_lines_between_lanes.key().to_owned()),
            trailing_commas: Some(options.trailing_commas.key().to_owned()),
            semicolons: Some(options.semicolons),
            format_on_save: Some(settings.format_on_save),
        }
    }
}

impl Default for StudioPrefs {
    fn default() -> Self {
        // What an empty file reads as: every key unset, and the docks in
        // their starting shape - so a missing file and an empty one agree.
        // Deserialize from an empty JSON object value so `StudioPrefs` shares
        // its `Value` deserializer instead of instantiating a second `str` one.
        serde_json::from_value(serde_json::Value::Object(serde_json::Map::new()))
            .expect("an empty preferences file reads")
    }
}

impl StudioPrefs {
    /// Remember `directory` as the set open now and the newest of the
    /// recent ones; a set already on the list moves to the front.
    pub fn remember_set(&mut self, directory: &std::path::Path) {
        let entry = directory.to_string_lossy().into_owned();
        self.recent_sets.retain(|recent| *recent != entry);
        self.recent_sets.insert(0, entry.clone());
        self.recent_sets.truncate(RECENT_SETS);
        self.last_set = Some(entry);
    }

    /// Take a set off the recent list: it is gone from the disk.
    pub fn forget_set(&mut self, directory: &std::path::Path) {
        let entry = directory.to_string_lossy().into_owned();
        self.recent_sets.retain(|recent| *recent != entry);
        if self.last_set.as_deref() == Some(entry.as_str()) {
            self.last_set = None;
        }
    }

    /// Where new sets are made: the folder chosen in the settings, or
    /// `sets/` in the config folder.
    pub fn sets_directory(&self) -> Option<PathBuf> {
        match self.sets_directory.as_deref().map(str::trim) {
            Some(chosen) if !chosen.is_empty() => Some(PathBuf::from(chosen)),
            _ => super::config::directory().map(|directory| directory.join(SETS_DIRECTORY_NAME)),
        }
    }

    /// Where audio takes are written: the folder chosen in Settings, or
    /// `recordings/` in the config folder.
    pub fn recordings_directory(&self) -> Option<PathBuf> {
        match self.recordings_directory.as_deref().map(str::trim) {
            Some(chosen) if !chosen.is_empty() => Some(PathBuf::from(chosen)),
            _ => super::config::directory().map(|directory| {
                directory.join(rustel_runtime::product::RECORDINGS_DIRECTORY_NAME)
            }),
        }
    }

    /// The settings as saved, with the theme answering for anything the
    /// reader has not chosen.
    pub fn ui_settings_for(&self, theme: &super::theme::Theme) -> super::settings::UiSettings {
        let suggested = theme.opacities();
        let mut settings = self.ui_settings();
        settings.backdrop_opacity = self
            .backdrop_opacity
            .map_or(suggested.backdrop, |o| o.min(100));
        settings.interface_opacity = self
            .interface_opacity
            .map_or(suggested.interface, |o| o.min(100));
        settings.editor_opacity = self.editor_opacity.map_or(suggested.editor, |o| o.min(100));
        settings
    }

    /// Forget the reader's opacity choices, so the theme's suggestion is what
    /// answers next. Called when a theme is applied.
    pub fn follow_theme_opacity(&mut self) {
        self.backdrop_opacity = None;
        self.interface_opacity = None;
        self.editor_opacity = None;
    }

    /// Built-in default collaboration server list: [`default_collab_server`].
    pub fn default_collab_servers() -> Vec<CollabServerPref> {
        vec![default_collab_server()]
    }

    /// Configured collaboration servers: the saved list when customised
    /// (including an explicitly emptied 0-entry list), else a legacy
    /// single-server migration, else [`default_collab_server`].
    pub fn collab_servers(&self) -> Vec<CollabServerPref> {
        if let Some(servers) = &self.collab_servers {
            return servers.clone();
        }
        if self.collab_platform.is_some() || self.collab_server.is_some() {
            let protocol = super::collab::protocol(self.collab_platform.as_deref().unwrap_or(""));
            return vec![CollabServerPref {
                protocol: protocol.id().to_owned(),
                server: self.legacy_collab_server().to_owned(),
                ..default_collab_server()
            }];
        }
        Self::default_collab_servers()
    }

    /// When exactly one collaboration server is configured, borrow its display
    /// name for the Scene menu heading (`Collab (<name>)`).
    pub fn single_collab_server_name(&self) -> Option<&str> {
        if let Some(servers) = &self.collab_servers {
            return match servers.as_slice() {
                [only] => Some(only.display_name()),
                _ => None,
            };
        }
        Some(DEFAULT_COLLAB_SERVER_NAME)
    }

    /// The server of the legacy single-server choice, else the default's.
    fn legacy_collab_server(&self) -> &str {
        self.collab_server
            .as_deref()
            .map(str::trim)
            .filter(|server| !server.is_empty())
            .unwrap_or(DEFAULT_COLLAB_SERVER_URL)
    }

    /// Whether another server entry already uses `name` (case-insensitive).
    pub fn collab_server_name_taken(&self, name: &str, exclude: Option<usize>) -> bool {
        let needle = name.trim();
        self.collab_servers()
            .iter()
            .enumerate()
            .any(|(idx, entry)| {
                exclude != Some(idx) && entry.display_name().eq_ignore_ascii_case(needle)
            })
    }

    /// Whether another server entry on `protocol` already uses `server`.
    pub fn collab_server_url_taken(
        &self,
        protocol: &str,
        server: &str,
        exclude: Option<usize>,
    ) -> bool {
        let needle = normalize_collab_server_url(server);
        self.collab_servers()
            .iter()
            .enumerate()
            .any(|(idx, entry)| {
                exclude != Some(idx)
                    && entry.protocol == protocol
                    && normalize_collab_server_url(&entry.server) == needle
            })
    }

    fn ensure_collab_servers_mut(&mut self) -> &mut Vec<CollabServerPref> {
        if self.collab_servers.is_none() {
            let current = self.collab_servers();
            self.collab_servers = Some(current);
            self.collab_platform = None;
            self.collab_server = None;
        }
        self.collab_servers
            .as_mut()
            .expect("collab_servers initialized above")
    }

    /// Append a configured collaboration server.
    pub fn add_collab_server(&mut self, entry: CollabServerPref) {
        self.ensure_collab_servers_mut().push(entry);
    }

    /// Update the display name of entry `index`. Returns whether it existed.
    pub fn rename_collab_server(&mut self, index: usize, name: String) -> bool {
        let servers = self.ensure_collab_servers_mut();
        if let Some(entry) = servers.get_mut(index) {
            entry.name = name;
            true
        } else {
            false
        }
    }

    /// Update the server URL of entry `index`. Returns whether it existed.
    pub fn edit_collab_server(&mut self, index: usize, server: String) -> bool {
        let servers = self.ensure_collab_servers_mut();
        if let Some(entry) = servers.get_mut(index) {
            entry.server = server;
            true
        } else {
            false
        }
    }

    /// Toggle the dialect subset of entry `index` (`strudel` <-> `rustel`).
    pub fn toggle_collab_server_dialect(
        &mut self,
        index: usize,
    ) -> Option<super::collab::CollabDialect> {
        let entry = self.ensure_collab_servers_mut().get_mut(index)?;
        entry.dialect = entry.dialect.toggle();
        Some(entry.dialect)
    }

    /// Remove entry `index` (down to 0 entries).
    pub fn remove_collab_server(&mut self, index: usize) -> Option<CollabServerPref> {
        let servers = self.ensure_collab_servers_mut();
        (index < servers.len()).then(|| servers.remove(index))
    }

    /// Restore the built-in default collaboration servers.
    pub fn reset_collab_servers(&mut self) {
        self.collab_servers = None;
        self.collab_platform = None;
        self.collab_server = None;
    }

    /// Replace the imported sources, keeping their order.
    pub fn set_sample_sources(&mut self, sources: Vec<SampleSourcePref>) {
        self.sample_sources = sources;
    }

    /// Remove enabled local children already owned by a broader enabled
    /// source. Returns whether the saved list changed.
    pub fn deduplicate_sample_sources(&mut self) -> bool {
        let before = self.sample_sources.clone();
        let (sources, ownership) = rustel_runtime::samples::deduplicated_global_sources_with_owners(
            &self.global_sources(),
        );
        // Later source rows used to win name collisions. Migrate them first;
        // an alias already set directly on the surviving parent wins all.
        for (child, parent) in ownership.into_iter().rev() {
            if let Some(child_aliases) = self.sample_source_renames.remove(&child) {
                merge_aliases(&mut self.sample_source_renames, parent, child_aliases);
            }
        }
        self.sample_sources = sources
            .into_iter()
            .map(|source| SampleSourcePref {
                spec: source.spec,
                enabled: source.enabled,
            })
            .collect();
        self.sample_sources != before
    }

    /// Point every local source at or inside `from` at the same place
    /// inside `to`, bank aliases and all, once that folder has moved.
    /// Returns whether a source changed.
    pub fn follow_moved_folder(&mut self, from: &std::path::Path, to: &std::path::Path) -> bool {
        let mut changed = false;
        for source in &mut self.sample_sources {
            let spec = source.spec.trim();
            let Some(folder) = rustel_runtime::samples::folder_of_spec(spec) else {
                continue;
            };
            let Some(below) = names_below(from, std::path::Path::new(&folder)) else {
                continue;
            };
            let mut moved = comparable_path(to);
            moved.extend(below);
            // Spelled the way it was: a `local:` source stays one.
            let spelling = spec.strip_suffix(folder.as_str()).unwrap_or_default();
            let moved = format!("{spelling}{}", moved.display());
            if let Some(aliases) = self.sample_source_renames.remove(&source.spec) {
                merge_aliases(&mut self.sample_source_renames, moved.clone(), aliases);
            }
            source.spec = moved;
            changed = true;
        }
        changed
    }

    /// Point the source at `at` at `spec` and return whether it changed.
    /// Its bank aliases follow it, and an alias already set on `spec` wins.
    /// They also stay on the old source while another row still names it.
    pub fn change_sample_source(&mut self, at: usize, spec: String) -> bool {
        let Some(source) = self.sample_sources.get_mut(at) else {
            return false;
        };
        if source.spec == spec {
            return false;
        }
        let old = std::mem::replace(&mut source.spec, spec);
        let spec = &self.sample_sources[at].spec;
        let shared = self.sample_sources.iter().any(|source| source.spec == old);
        // Cloned only when the old row's aliases must stay too.
        let aliases = if shared {
            self.sample_source_renames.get(&old).cloned()
        } else {
            self.sample_source_renames.remove(&old)
        };
        if let Some(aliases) = aliases {
            merge_aliases(&mut self.sample_source_renames, spec.clone(), aliases);
        }
        true
    }

    /// Whether pointing row `at` at `spec` would fold one row into
    /// another: the same source, or one folder inside the other, however
    /// it is spelled. The fold itself is `deduplicate_sample_sources`.
    pub fn edit_folds_sources(&self, at: usize, spec: &str) -> bool {
        let same = self
            .sample_sources
            .iter()
            .enumerate()
            .any(|(row, source)| row != at && source.spec.trim() == spec.trim());
        let dropped = |sources: &[rustel_runtime::samples::GlobalSource]| {
            let (kept, _) =
                rustel_runtime::samples::deduplicated_global_sources_with_owners(sources);
            sources.len() - kept.len()
        };
        let now = self.global_sources();
        let mut trial = now.clone();
        let Some(row) = trial.get_mut(at) else {
            return false;
        };
        row.spec = spec.to_owned();
        // An off row folds in too, once it is turned back on.
        row.enabled = true;
        same || dropped(&trial) > dropped(&now)
    }

    /// Drop the source at `at` with its bank aliases. The aliases stay
    /// while another row still names the same source.
    pub fn remove_sample_source(&mut self, at: usize) -> Option<SampleSourcePref> {
        if at >= self.sample_sources.len() {
            return None;
        }
        let gone = self.sample_sources.remove(at);
        if !self
            .sample_sources
            .iter()
            .any(|source| source.spec == gone.spec)
        {
            self.sample_source_renames.remove(&gone.spec);
        }
        Some(gone)
    }

    /// Drop every local source inside a set folder under the sets folder
    /// when that set folder is gone, bank aliases and all, and return
    /// their specs. Nothing goes while the sets folder itself is not
    /// there, as on a drive that is unplugged.
    pub fn forget_sources_in_gone_sets(&mut self) -> Vec<String> {
        let Some(sets) = self.sets_directory().filter(|sets| sets.is_dir()) else {
            return Vec::new();
        };
        let gone: Vec<String> = self
            .sample_sources
            .iter()
            .filter(|source| {
                rustel_runtime::samples::folder_of_spec(&source.spec)
                    .and_then(|folder| names_below(&sets, std::path::Path::new(&folder)))
                    .and_then(|below| below.into_iter().next())
                    .is_some_and(|set| matches!(sets.join(set).try_exists(), Ok(false)))
            })
            .map(|source| source.spec.clone())
            .collect();
        self.sample_sources
            .retain(|source| !gone.contains(&source.spec));
        for spec in &gone {
            self.sample_source_renames.remove(spec);
        }
        gone
    }

    /// The renames as the library takes them.
    pub fn bank_renames(&self) -> std::collections::HashMap<String, String> {
        self.sample_renames
            .iter()
            .map(|(from, to)| (from.clone(), to.clone()))
            .collect()
    }

    pub fn source_bank_renames(&self) -> std::collections::HashMap<(String, String), String> {
        self.sample_source_renames
            .iter()
            .flat_map(|(source, aliases)| {
                aliases
                    .iter()
                    .map(|(from, to)| ((source.clone(), from.clone()), to.clone()))
            })
            .collect()
    }

    /// The permissions page's grants for samples and media, as the engine
    /// takes them.
    pub fn sample_grants(&self) -> super::engine::SampleGrants {
        super::engine::SampleGrants {
            sources: self.allowed_sources.clone(),
            local_root: self.local_sample_root.as_ref().map(PathBuf::from),
        }
    }

    /// The imported sources as the library takes them.
    pub fn global_sources(&self) -> Vec<rustel_runtime::samples::GlobalSource> {
        self.sample_sources
            .iter()
            .map(|source| rustel_runtime::samples::GlobalSource {
                spec: source.spec.clone(),
                enabled: source.enabled,
            })
            .collect()
    }

    pub fn ui_settings(&self) -> super::settings::UiSettings {
        let defaults = super::settings::UiSettings::default();
        super::settings::UiSettings {
            terminal_profile: self
                .terminal_profile
                .as_deref()
                .and_then(super::terminal::conflicts::canonical_profile)
                .map(str::to_owned),
            editor_keybindings: self
                .editor_keybindings
                .as_deref()
                .and_then(super::editor::EditorKeybindings::from_key)
                .unwrap_or(defaults.editor_keybindings),
            vim_mappings_path: self.vim_mappings_path.clone(),
            vim_list_navigation: self
                .vim_list_navigation
                .unwrap_or(defaults.vim_list_navigation),
            vim_clipboard: self.vim_clipboard.unwrap_or(defaults.vim_clipboard),
            show_full_paths: self.show_full_paths.unwrap_or(defaults.show_full_paths),
            rendering: self
                .rendering
                .as_deref()
                .map(super::graphics::RenderingMode::parse)
                .unwrap_or_default(),
            frame_rate: self
                .frame_rate
                .as_deref()
                .map(super::settings::FrameRate::parse)
                .unwrap_or(defaults.frame_rate),
            quantise: self
                .quantise
                .as_deref()
                .map(super::settings::Quantise::parse)
                .unwrap_or(defaults.quantise),
            auto_evaluate: self.auto_evaluate.unwrap_or(defaults.auto_evaluate),
            typing_pause: self
                .typing_pause
                .as_deref()
                .map(super::settings::TypingPause::parse)
                .unwrap_or(defaults.typing_pause),
            external_changes: self
                .external_changes
                .as_deref()
                .map(super::settings::ExternalChanges::parse)
                .unwrap_or(defaults.external_changes),
            sync_name_from_metadata: self
                .sync_name_from_metadata
                .unwrap_or(defaults.sync_name_from_metadata),
            load_mode: self
                .load_mode
                .as_deref()
                .map(super::settings::LoadMode::parse)
                .unwrap_or(defaults.load_mode),
            clock_out: self.clock_out.clone(),
            clock_in: self.clock_in.clone(),
            midi_offsets: rustel_runtime::midi_bridge::MidiOffsets {
                global_ms: self.midi_offset_ms.unwrap_or(0),
                per_port_ms: self.midi_port_offsets_ms.clone(),
            }
            .clamped(),
            animation: self.animation.unwrap_or(defaults.animation),
            highlights: self.highlights.unwrap_or(defaults.highlights),
            evaluation_flash: self
                .evaluation_flash
                .as_deref()
                .map(super::settings::EvaluationFlashMode::parse)
                .unwrap_or(defaults.evaluation_flash),
            evaluation_animation: self
                .evaluation_animation
                .as_deref()
                .map(super::settings::EvalAnimation::parse)
                .unwrap_or(defaults.evaluation_animation),
            trim_recordings: self.trim_recordings.unwrap_or(defaults.trim_recordings),
            output_latency: self
                .output_latency
                .as_deref()
                .map(super::settings::OutputLatency::parse)
                .unwrap_or(defaults.output_latency),
            piano_sound: self
                .piano_sound
                .as_deref()
                .map(super::PianoSound::parse)
                .unwrap_or(defaults.piano_sound),
            piano_volume: self
                .piano_volume
                .unwrap_or(defaults.piano_volume)
                .min(super::piano::MAX_PIANO_VOLUME),
            max_polyphony: self
                .max_polyphony
                .map(super::settings::normalize_max_polyphony)
                .unwrap_or(defaults.max_polyphony),
            master_limiter_on: self
                .master_limiter
                .as_deref()
                .map_or(defaults.master_limiter_on, |text| {
                    super::settings::parse_master_limiter(text).is_some()
                }),
            // The character its own line, then what the older single line
            // held: a preferences file written before the mode moved to
            // Advanced still says `-1.0:warm`, and that player's warm is
            // not to be traded for the default on the way past.
            master_limiter_character: self
                .master_limiter_mode
                .as_deref()
                .and_then(|text| rustel_audio::LimiterCharacter::parse(text.trim()))
                .or_else(|| {
                    self.master_limiter
                        .as_deref()
                        .and_then(super::settings::parse_master_limiter)
                        .map(|held| held.character)
                })
                .unwrap_or(defaults.master_limiter_character),
            // The ceiling is its own line because it outlives being
            // switched off: a player who set -6 and then turned the
            // limiter off to hear something wants -6 back at the next
            // launch, not the default.
            master_limiter_makeup: self
                .master_limiter_makeup
                .unwrap_or(defaults.master_limiter_makeup),
            master_limiter_ceiling_db: self
                .master_limiter_ceiling_tenths_db
                .map_or(defaults.master_limiter_ceiling_db, |tenths| {
                    super::settings::clamp_limiter_ceiling(f32::from(tenths) / 10.0)
                }),
            highlight_fade: self
                .highlight_fade
                .as_deref()
                .map(super::settings::HighlightFade::parse)
                .unwrap_or(defaults.highlight_fade),
            metric_detail: self
                .metric_detail
                .as_deref()
                .map(super::settings::MetricDetail::parse)
                .unwrap_or(defaults.metric_detail),
            minimap: self.minimap.unwrap_or(defaults.minimap),
            show_scrollbars: self.show_scrollbars.unwrap_or(defaults.show_scrollbars),
            set_panel_right: self.set_panel_right.unwrap_or(defaults.set_panel_right),
            mixer_top: self.mixer_top.unwrap_or(defaults.mixer_top),
            viz_edges: [self.visuals[0].edge, self.visuals[1].edge],
            line_numbers: self.line_numbers.unwrap_or(defaults.line_numbers),
            wrap: self.wrap.unwrap_or(defaults.wrap),
            master_scope: self.master_scope.unwrap_or(defaults.master_scope),
            brackets: self.brackets.unwrap_or(defaults.brackets),
            caret_shape: self
                .caret_shape
                .as_deref()
                .and_then(super::terminal::CaretShape::parse)
                .unwrap_or(defaults.caret_shape),
            syntax_check: self
                .syntax_check_mode
                .as_deref()
                .map(super::settings::SyntaxCheck::parse)
                .unwrap_or(defaults.syntax_check),
            default_language: self
                .default_language
                .as_deref()
                .and_then(|extension| super::scenes::parse_scene_language(extension).ok())
                .unwrap_or(defaults.default_language),
            format: self
                .format
                .as_ref()
                .map_or(defaults.format, FormatPrefs::to_settings),
            log_verbose: self.log_verbose.unwrap_or(defaults.log_verbose),
            examples_stack: self.examples_stack.unwrap_or(defaults.examples_stack),
            auto_preview: self.auto_preview.unwrap_or(defaults.auto_preview),
            slider_smoothing: self.slider_smoothing.unwrap_or(defaults.slider_smoothing),
            frequency_slider_log: self
                .frequency_slider_log
                .unwrap_or(defaults.frequency_slider_log),
            mappings: {
                let saved = self.mappings.as_deref().unwrap_or_default();
                std::array::from_fn(|slot| {
                    saved
                        .get(slot)
                        .and_then(|text| super::settings::MappingSource::parse(text))
                })
            },
            takeover: {
                let saved = self.takeover.as_deref().unwrap_or_default();
                std::array::from_fn(|slot| {
                    saved
                        .get(slot)
                        .map_or_else(super::settings::Takeover::default, |text| {
                            super::settings::Takeover::parse(text)
                        })
                })
            },
            backdrop_smoothing: self
                .backdrop_smoothing
                .unwrap_or(defaults.backdrop_smoothing),
            #[cfg(feature = "hydra")]
            hydra_webcam: self.hydra_webcam.unwrap_or(defaults.hydra_webcam),
            // Capped on the way in: the file is editable by hand, and a
            // value past 100 would make the sheet's arrows useless until it
            // was stepped back into range.
            backdrop_opacity: self
                .backdrop_opacity
                .map_or(defaults.backdrop_opacity, |opacity| opacity.min(100)),
            interface_opacity: self
                .interface_opacity
                .map_or(defaults.interface_opacity, |opacity| opacity.min(100)),
            editor_opacity: self
                .editor_opacity
                .map_or(defaults.editor_opacity, |opacity| opacity.min(100)),
            beat_line: self
                .beat_line
                .as_deref()
                .map(super::settings::BeatLineStyle::parse)
                .unwrap_or(defaults.beat_line),
            // Deliberately not remembered: the studio always opens with its
            // stage up.
            zen: defaults.zen,
            show_menu: self.show_menu.unwrap_or(defaults.show_menu),
            show_header: self.show_header.unwrap_or(defaults.show_header),
            show_footer: self.show_footer.unwrap_or(defaults.show_footer),
            precache_sources: self.precache_sources.unwrap_or(defaults.precache_sources),
            reference_hidden: super::reference::Category::ALL
                .into_iter()
                .filter(|category| {
                    self.reference_hidden
                        .iter()
                        .any(|tag| tag == category.tag())
                })
                .collect(),
            sample_ceiling: self
                .sample_ceiling
                .as_deref()
                .map(super::settings::SampleCeiling::parse)
                .unwrap_or(defaults.sample_ceiling),
            video_ceiling: self
                .video_ceiling
                .as_deref()
                .map(super::settings::VideoCeiling::parse)
                .unwrap_or(defaults.video_ceiling),
            preview_budget: self
                .preview_budget
                .as_deref()
                .map(super::settings::PreviewBudget::parse)
                .unwrap_or(defaults.preview_budget),
            unused_sample_idle: self
                .unused_sample_idle
                .as_deref()
                .map(super::settings::UnusedSampleIdle::parse)
                .unwrap_or(defaults.unused_sample_idle),
        }
    }

    pub fn set_ui_settings(&mut self, settings: &super::settings::UiSettings) {
        self.show_full_paths = Some(settings.show_full_paths);
        self.rendering = Some(settings.rendering.key().to_owned());
        self.terminal_profile = settings
            .terminal_profile
            .as_deref()
            .and_then(super::terminal::conflicts::canonical_profile)
            .map(str::to_owned);
        self.editor_keybindings = Some(settings.editor_keybindings.key().to_owned());
        self.vim_mappings_path = settings.vim_mappings_path.clone();
        self.vim_list_navigation = Some(settings.vim_list_navigation);
        self.vim_clipboard = Some(settings.vim_clipboard);
        self.frame_rate = Some(settings.frame_rate.key().to_owned());
        self.clock_out = settings.clock_out.clone();
        self.clock_in = settings.clock_in.clone();
        let offsets = settings.midi_offsets.clamped();
        self.midi_offset_ms = (offsets.global_ms != 0).then_some(offsets.global_ms);
        self.midi_port_offsets_ms = offsets.per_port_ms;
        self.quantise = Some(settings.quantise.key());
        self.auto_evaluate = Some(settings.auto_evaluate);
        self.typing_pause = Some(settings.typing_pause.key().to_owned());
        self.external_changes = Some(settings.external_changes.key().to_owned());
        self.sync_name_from_metadata = Some(settings.sync_name_from_metadata);
        self.load_mode = Some(settings.load_mode.key().to_owned());
        self.animation = Some(settings.animation);
        self.highlights = Some(settings.highlights);
        self.evaluation_flash = Some(settings.evaluation_flash.key().to_owned());
        self.evaluation_animation = Some(settings.evaluation_animation.key().to_owned());
        self.trim_recordings = Some(settings.trim_recordings);
        self.highlight_fade = Some(settings.highlight_fade.key().to_owned());
        self.metric_detail = Some(settings.metric_detail.key().to_owned());
        self.max_polyphony = Some(super::settings::normalize_max_polyphony(
            settings.max_polyphony,
        ));
        // A size this build refuses (outside the engine's bounds, or not a
        // number) reads as automatic, but is kept word for word while the
        // setting still says automatic, as an unreadable limiter is below:
        // writing "auto" over a hand-edited 20000 on the next save would
        // lose the only copy of what somebody typed.
        let unreadable = self.output_latency.as_deref().filter(|text| {
            let text = text.trim();
            text != "auto"
                && text != "0"
                && super::settings::OutputLatency::parse(text)
                    == super::settings::OutputLatency::Automatic
        });
        self.piano_sound = Some(settings.piano_sound.key().to_owned());
        self.piano_volume = Some(settings.piano_volume.min(super::piano::MAX_PIANO_VOLUME));
        self.output_latency = match (unreadable, settings.output_latency) {
            (Some(text), super::settings::OutputLatency::Automatic) => Some(text.to_owned()),
            (_, chosen) => Some(chosen.key()),
        };
        // A limiter this build cannot read is kept word for word, the way a
        // set file keeps it (`SetLimiter::Unreadable`): the preferences file
        // is the only copy, and `ui_settings` resolves unreadable to off, so
        // writing back what the settings now say would replace a newer
        // rustel's `-1.0:gluey` - or a line a sync client cut in half - with
        // `off` on any path that persists, and persisting is not rare. Only a
        // real choice overwrites it.
        let unreadable = self.master_limiter.as_deref().filter(|text| {
            text.trim() != super::scenes::OFF_LIMITER
                && super::settings::parse_master_limiter(text).is_none()
        });
        self.master_limiter = match (unreadable, settings.master_limiter()) {
            (Some(text), None) => Some(text.to_owned()),
            (_, chosen) => Some(super::settings::write_master_limiter(chosen)),
        };
        self.master_limiter_ceiling_tenths_db =
            Some((settings.master_limiter_ceiling_db * 10.0).round() as i16);
        self.master_limiter_mode = Some(settings.master_limiter_character.key().to_owned());
        self.master_limiter_makeup = Some(settings.master_limiter_makeup);
        self.minimap = Some(settings.minimap);
        self.show_scrollbars = Some(settings.show_scrollbars);
        self.set_panel_right = Some(settings.set_panel_right);
        self.mixer_top = Some(settings.mixer_top);
        for (dock, edge) in self.visuals.iter_mut().zip(settings.viz_edges) {
            dock.edge = edge;
        }
        self.line_numbers = Some(settings.line_numbers);
        self.wrap = Some(settings.wrap);
        self.master_scope = Some(settings.master_scope);
        self.brackets = Some(settings.brackets);
        self.caret_shape = Some(settings.caret_shape.key().to_owned());
        self.syntax_check_mode = Some(settings.syntax_check.key().to_owned());
        self.default_language = Some(settings.default_language.extension().to_owned());
        if self.format.is_some() || settings.format != super::settings::FormatSettings::default() {
            self.format = Some(FormatPrefs::from_settings(settings.format));
        }
        self.log_verbose = Some(settings.log_verbose);
        self.examples_stack = Some(settings.examples_stack);
        self.auto_preview = Some(settings.auto_preview);
        self.backdrop_smoothing = Some(settings.backdrop_smoothing);
        self.slider_smoothing = Some(settings.slider_smoothing);
        self.frequency_slider_log = Some(settings.frequency_slider_log);
        // Always the full twelve, in order: a shorter list would make
        // the slot a mapping sits in depend on how many came before it.
        self.mappings = Some(
            settings
                .mappings
                .iter()
                .map(|source| {
                    source.map_or_else(|| "off".to_owned(), super::settings::MappingSource::key)
                })
                .collect(),
        );
        self.takeover = Some(
            settings
                .takeover
                .iter()
                .map(|mode| mode.key().to_owned())
                .collect(),
        );
        #[cfg(feature = "hydra")]
        {
            self.hydra_webcam = Some(settings.hydra_webcam);
        }
        self.preview_budget = Some(settings.preview_budget.key().to_owned());
        self.sample_ceiling = Some(settings.sample_ceiling.key().to_owned());
        self.video_ceiling = Some(settings.video_ceiling.key().to_owned());
        self.unused_sample_idle = Some(settings.unused_sample_idle.key().to_owned());
        self.precache_sources = Some(settings.precache_sources);
        self.reference_hidden = settings
            .hidden_categories()
            .map(|category| category.tag().to_owned())
            .collect();
        self.show_menu = Some(settings.show_menu);
        self.show_header = Some(settings.show_header);
        self.show_footer = Some(settings.show_footer);
        self.beat_line = Some(settings.beat_line.key().to_owned());
        // `sample_sources` is NOT written here. The sheet edits the rows in
        // place, through `set_sample_sources`, because a source is a thing
        // you added rather than a switch you flipped: rebuilding the list
        // out of a settings snapshot would lose the order the rows are in,
        // which is their precedence.
        // The three opacities are deliberately NOT written here. Their
        // presence means "the reader chose this", and saving any other
        // setting is not the reader choosing an opacity - it would freeze
        // every theme's suggestion the first time someone toggled the
        // minimap. `claim_opacities` is how they are claimed.
    }

    /// Record the three opacities as the reader's own, so no theme overwrites
    /// them again and they survive a restart.
    pub fn claim_opacities(&mut self, settings: &super::settings::UiSettings) {
        self.backdrop_opacity = Some(settings.backdrop_opacity);
        self.interface_opacity = Some(settings.interface_opacity);
        self.editor_opacity = Some(settings.editor_opacity);
    }

    /// The learnt shortcuts, restored from the file. The overrides live
    /// beside the other preferences rather than inside `UiSettings`:
    /// every surface reads the table through the app, and the sheet edits
    /// it in place, like the imported sources it sits beside.
    pub fn keybinds(&self) -> super::keybinds::Keybinds {
        let mut binds = super::keybinds::Keybinds::default();
        binds.restore(&self.keybinds);
        binds
    }

    /// Remember the learnt shortcuts as the table now holds them.
    pub fn set_keybinds(&mut self, binds: &super::keybinds::Keybinds) {
        self.keybinds = binds.prefs();
    }
}

/// Where [`StudioPrefs::load`] moved a file that did not read, until the
/// studio reports it.
static KEPT_ASIDE: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Take the new path of a preferences file that did not read.
pub fn take_kept_aside() -> Option<PathBuf> {
    KEPT_ASIDE
        .lock()
        .unwrap_or_else(|slot| slot.into_inner())
        .take()
}

/// Move a preferences file that exists and does not read to
/// `studio.json.bad` (then `.bad 2`, ...). It is the only copy of the
/// player's settings. Returns the new path when the file was moved.
fn keep_unreadable_aside(path: &std::path::Path) -> Option<PathBuf> {
    match bounded_file::read_to_string(path, MAX_DOCUMENT_BYTES) {
        Ok(text) if read_prefs(&text).is_some() => return None,
        Err(bounded_file::ReadError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            return None;
        }
        _ => {}
    }
    let mut candidate = path.with_extension("json.bad");
    let mut suffix = 2u32;
    while candidate.exists() {
        if suffix > 100 {
            return None;
        }
        candidate = path.with_extension(format!("json.bad {suffix}"));
        suffix += 1;
    }
    std::fs::rename(path, &candidate).ok()?;
    Some(candidate)
}

impl StudioPrefs {
    /// Where the file lives: Rustel's config directory plus `studio.json`.
    pub fn path() -> Option<PathBuf> {
        super::config::directory().map(|directory| directory.join(prefs_file_name().as_ref()))
    }

    /// Read the file; a missing one, or one that is not a JSON object, is
    /// the defaults. Such an unreadable file is first moved aside, because
    /// the next save replaces it. See [`take_kept_aside`]. A key that does
    /// not read keeps only its own default: see [`read_prefs`].
    pub fn load() -> Self {
        let path = super::config::read_path(prefs_file_name().as_ref());
        if let Some(kept) = path.as_deref().and_then(keep_unreadable_aside) {
            *KEPT_ASIDE.lock().unwrap_or_else(|slot| slot.into_inner()) = Some(kept);
        }
        Self::load_from(path.as_deref())
    }

    /// The preferences on disk, for a reader that changes nothing: a file
    /// that does not read stays where it is.
    pub fn read_only() -> Self {
        Self::load_from(super::config::read_path(prefs_file_name().as_ref()).as_deref())
    }

    pub fn load_from(path: Option<&std::path::Path>) -> Self {
        let mut prefs: Self = path
            .and_then(|path| bounded_file::read_to_string(path, MAX_DOCUMENT_BYTES).ok())
            .and_then(|text| read_prefs(&text))
            .unwrap_or_default();
        prefs.carry_over_first_dock();
        prefs
    }

    /// A file from before the docks had a record each kept the first
    /// dock's edge, state and widgets under keys of their own; they go
    /// into the first dock's record and are not written back.
    fn carry_over_first_dock(&mut self) {
        use super::viz_panel::Edge;
        let first = &mut self.visuals[0];
        if let Some(open) = self.viz_panel.take() {
            first.open = open;
        }
        if let Some(right) = self.viz_panel_right.take() {
            first.edge = if right { Edge::Right } else { Edge::Left };
        }
        if !self.widgets.is_empty() {
            first.widgets = std::mem::take(&mut self.widgets);
        }
    }

    /// Put each value that did not read back in `file`, as the file had
    /// it, while its setting stays as the read left it: the build that
    /// wrote the value reads it again. A setting changed since then writes
    /// its new value.
    fn with_unread(&self, file: &mut serde_json::Value) {
        let serde_json::Value::Object(file) = file else {
            return;
        };
        for (key, value) in &self.unread.written {
            if !RENAMED_KEYS.contains(&key.as_str())
                && file.get(key) == self.unread.untouched.get(key)
            {
                file.insert(key.clone(), value.clone());
            }
        }
    }

    /// Write the file, creating its folder. Says why when it cannot.
    pub fn save(&self) -> Result<PathBuf, String> {
        let path = Self::path().ok_or_else(|| "no config folder on this system".to_owned())?;
        self.save_to(&path)?;
        Ok(path)
    }

    pub fn save_to(&self, path: &std::path::Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
        let mut file = serde_json::to_value(self).map_err(|error| error.to_string())?;
        self.with_unread(&mut file);
        let text = serde_json::to_string_pretty(&file).map_err(|error| error.to_string())?;
        // Written through a temporary and renamed, never truncated in place.
        // `fs::write` opens with truncate, so a kill or a power loss between
        // that and the last byte left a short file - and a short file does not
        // parse, and an unparsed file is silently the defaults. Every
        // preference would go, including the webcam consent this file exists
        // to remember.
        super::save::atomic_write(path, &(text + "\n"))
            .map(|_| ())
            .map_err(|error| format!("cannot write {}: {error}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    mod migration {
        //! Preferences files written by older builds.

        use super::super::{PREFS_FILE_NAME, StudioPrefs};
        use crate::settings::UiSettings;

        /// A file of another build: a value in a form this build does not
        /// take, as the `auto_evaluate` of an older build or a dock widget
        /// of a newer one, and a key this build does not know. Each other
        /// setting reads and nothing is moved aside. A save, which writes
        /// the settings of the studio first, gives the other build its
        /// values back. A setting changed here writes its new value.
        #[test]
        fn a_file_of_another_build_keeps_every_setting() {
            let directory = tempfile::tempdir().expect("temp dir");
            let path = directory.path().join(PREFS_FILE_NAME);
            let visuals = serde_json::json!([
                {"edge": "right", "open": true, "widgets": [{"kind": "hologram"}]},
                {"edge": "left", "open": false, "widgets": []}
            ]);
            let file = serde_json::json!({
                "theme": "mono",
                "auto_evaluate": "immediate",
                "visuals": visuals,
                "wrap": true,
                "a_newer_setting": {"on": true},
                "sample_origins": [5]
            });
            std::fs::write(&path, file.to_string()).expect("write");
            let saved = || -> serde_json::Value {
                serde_json::from_str(&std::fs::read_to_string(&path).expect("read"))
                    .expect("the saved file")
            };

            assert_eq!(super::super::keep_unreadable_aside(&path), None);
            let mut prefs = StudioPrefs::load_from(Some(&path));
            assert_eq!(prefs.theme.as_deref(), Some("mono"));
            assert_eq!(prefs.wrap, Some(true));
            let settings = prefs.ui_settings();
            let default = UiSettings::default().auto_evaluate;
            assert_eq!(
                settings.auto_evaluate, default,
                "the setting has its default"
            );
            prefs.set_ui_settings(&settings);
            prefs.save_to(&path).expect("save");
            for key in [
                "theme",
                "auto_evaluate",
                "visuals",
                "wrap",
                "a_newer_setting",
            ] {
                assert_eq!(saved()[key], file[key], "{key} as the other build wrote it");
            }
            assert_eq!(saved().get("sample_origins"), None, "an old name goes");

            let mut prefs = StudioPrefs::load_from(Some(&path));
            let settings = UiSettings {
                auto_evaluate: !default,
                ..prefs.ui_settings()
            };
            prefs.set_ui_settings(&settings);
            prefs.save_to(&path).expect("save");
            assert_eq!(saved()["auto_evaluate"], serde_json::json!(!default));
            assert_eq!(saved()["visuals"], visuals);
        }
    }
    mod source_folders {
        //! Sample sources that name folders the studio itself moves.

        use std::path::Path;

        use super::super::{SampleSourcePref, StudioPrefs};

        fn with_sources(specs: &[String]) -> StudioPrefs {
            StudioPrefs {
                sample_sources: specs
                    .iter()
                    .map(|spec| SampleSourcePref {
                        spec: spec.clone(),
                        enabled: true,
                    })
                    .collect(),
                ..StudioPrefs::default()
            }
        }

        fn specs(prefs: &StudioPrefs) -> Vec<&str> {
            prefs
                .sample_sources
                .iter()
                .map(|source| source.spec.as_str())
                .collect()
        }

        /// A folder moved from `monday` to `tuesday` takes the sources inside it
        /// along, bank aliases and `local:` spelling included, and leaves alone a
        /// sibling whose name merely starts the same way.
        #[test]
        fn sources_inside_a_moved_folder_follow_it() {
            let root = std::env::temp_dir().join("rustel-moved-folder");
            let monday = root.join("monday");
            let tuesday = root.join("tuesday");
            let takes = monday.join("takes").display().to_string();
            let local = format!("local:{}", monday.join("kit").display());
            let sibling = root.join("monday two").display().to_string();
            let trailing = format!("{}{}", monday.display(), std::path::MAIN_SEPARATOR);
            let mut prefs = with_sources(&[
                takes.clone(),
                local,
                sibling.clone(),
                trailing,
                "github:tidalcycles/dirt-samples".to_owned(),
            ]);
            prefs
                .sample_source_renames
                .entry(takes)
                .or_default()
                .insert("takes".into(), "mine".into());

            assert!(prefs.follow_moved_folder(&monday, &tuesday));

            let moved_takes = tuesday.join("takes").display().to_string();
            let moved_kit = format!("local:{}", tuesday.join("kit").display());
            let moved_whole = tuesday.display().to_string();
            assert_eq!(
                specs(&prefs),
                [
                    moved_takes.as_str(),
                    moved_kit.as_str(),
                    sibling.as_str(),
                    moved_whole.as_str(),
                    "github:tidalcycles/dirt-samples",
                ]
            );
            assert_eq!(
                prefs.sample_source_renames[&moved_takes]["takes"], "mine",
                "the alias moved with its source"
            );
            assert_eq!(prefs.sample_source_renames.len(), 1);
            assert!(
                !prefs.follow_moved_folder(&monday, &tuesday),
                "nothing is left to move"
            );
        }

        /// A set opened by a relative path (`rustel studio monday/`) is renamed by
        /// that path, while its sources are absolute: the two still meet.
        #[test]
        fn a_folder_moved_by_a_relative_path_carries_absolute_sources() {
            let here = std::env::current_dir().expect("working directory");
            let source = here.join("monday").join("takes").display().to_string();
            let mut prefs = with_sources(std::slice::from_ref(&source));

            assert!(prefs.follow_moved_folder(Path::new("monday/"), Path::new("./tuesday")));

            assert_eq!(
                specs(&prefs),
                [here.join("tuesday").join("takes").display().to_string()]
            );
        }

        /// Windows spells one folder several ways: any case, and the verbatim
        /// `\\?\` form `canonicalize` gives. Each is the same folder.
        #[cfg(windows)]
        #[test]
        fn windows_spellings_of_a_moved_folder_are_one_folder() {
            let mut prefs = with_sources(&[
                r"C:\Users\Me\.rustel\sets\2026-09-11 b\takes".to_owned(),
                r"c:\users\me\.RUSTEL\sets\2026-09-11 B\kit\".to_owned(),
            ]);

            assert!(prefs.follow_moved_folder(
                Path::new(r"\\?\C:\Users\me\.rustel\sets\2026-09-11 b"),
                Path::new(r"C:\Users\me\.rustel\sets\live"),
            ));

            let live = std::path::PathBuf::from(r"C:\Users\me\.rustel\sets\live");
            assert_eq!(
                specs(&prefs),
                [
                    live.join("takes").display().to_string(),
                    live.join("kit").display().to_string(),
                ]
            );
        }

        /// An edited source keeps its bank aliases under the new spec. The
        /// old spec keeps them only while another row still names it.
        #[test]
        fn editing_a_source_moves_its_aliases() {
            let (a, b, c) = (
                "/kits/a".to_string(),
                "/kits/b".to_string(),
                "/kits/c".to_string(),
            );
            let mut prefs = with_sources(&[a.clone(), a.clone()]);
            prefs
                .sample_source_renames
                .entry(a.clone())
                .or_default()
                .insert("kick".into(), "boom".into());

            assert!(prefs.change_sample_source(0, b.clone()));
            assert_eq!(specs(&prefs), [b.as_str(), a.as_str()]);
            assert_eq!(prefs.sample_source_renames[&b]["kick"], "boom");
            assert!(
                prefs.sample_source_renames.contains_key(&a),
                "a row still names it"
            );

            assert!(prefs.change_sample_source(1, c.clone()));
            assert!(!prefs.sample_source_renames.contains_key(&a));
            assert_eq!(prefs.sample_source_renames[&c]["kick"], "boom");
            assert!(
                !prefs.change_sample_source(1, c),
                "the same spec is no change"
            );
            assert!(!prefs.change_sample_source(2, a));
        }

        /// A removed source takes its bank aliases with it, unless another
        /// row still names the same source.
        #[test]
        fn removing_a_source_drops_its_aliases() {
            let (a, b) = (
                "https://example.com/a.json".to_string(),
                "/kits/b".to_string(),
            );
            let mut prefs = with_sources(&[a.clone(), b.clone(), a.clone()]);
            for spec in [&a, &b] {
                prefs
                    .sample_source_renames
                    .entry(spec.clone())
                    .or_default()
                    .insert("kick".into(), "boom".into());
            }

            assert_eq!(
                prefs.remove_sample_source(1).map(|gone| gone.spec),
                Some(b.clone())
            );
            assert!(!prefs.sample_source_renames.contains_key(&b));
            assert!(prefs.remove_sample_source(5).is_none());

            prefs.remove_sample_source(0);
            assert!(
                prefs.sample_source_renames.contains_key(&a),
                "a row still names it"
            );
            prefs.remove_sample_source(0);
            assert!(prefs.sample_source_renames.is_empty());
            assert!(prefs.sample_sources.is_empty());
        }

        /// Sources inside a set folder that is gone from the sets folder are
        /// dropped with their aliases; the rest stay. While the sets folder itself
        /// is not there, as on an unplugged drive, nothing is dropped.
        #[test]
        fn sources_inside_a_gone_set_are_forgotten_unless_the_sets_folder_is_gone() {
            let home = tempfile::tempdir().expect("temp dir");
            let sets = home.path().join("sets");
            let here = sets.join("tuesday");
            std::fs::create_dir_all(&here).expect("a set that is there");
            let gone = sets.join("monday").join("sessions").display().to_string();
            let whole = sets.join("sunday").display().to_string();
            let kept = here.join("kit").display().to_string();
            let outside = home.path().join("elsewhere").display().to_string();
            let mut prefs =
                with_sources(&[gone.clone(), kept.clone(), whole.clone(), outside.clone()]);
            prefs.sets_directory = Some(sets.display().to_string());
            prefs
                .sample_source_renames
                .entry(gone.clone())
                .or_default()
                .insert("sessions".into(), "old".into());

            assert_eq!(prefs.forget_sources_in_gone_sets(), [gone, whole]);
            assert_eq!(specs(&prefs), [kept.as_str(), outside.as_str()]);
            assert!(prefs.sample_source_renames.is_empty());

            let mut unplugged = with_sources(std::slice::from_ref(&kept));
            unplugged.sets_directory = Some(home.path().join("unplugged").display().to_string());
            assert!(unplugged.forget_sources_in_gone_sets().is_empty());
            assert_eq!(specs(&unplugged), [kept.as_str()]);
        }
    }

    #[test]
    fn piano_preferences_default_bound_and_round_trip() {
        use crate::PianoSound;
        for (json, sound, volume) in [
            (r#"{}"#, PianoSound::Triangle, 130),
            (
                r#"{"piano_sound":"piano","piano_volume":120}"#,
                PianoSound::Triangle,
                120,
            ),
            (
                r#"{"piano_sound":"sine","piano_volume":70}"#,
                PianoSound::Sine,
                70,
            ),
            (
                r#"{"piano_sound":"triangle","piano_volume":90}"#,
                PianoSound::Triangle,
                90,
            ),
            (
                r#"{"piano_sound":"square","piano_volume":0}"#,
                PianoSound::Square,
                0,
            ),
            (
                r#"{"piano_sound":"unknown","piano_volume":999}"#,
                PianoSound::Triangle,
                200,
            ),
        ] {
            let mut prefs: StudioPrefs = serde_json::from_str(json).unwrap();
            let settings = prefs.ui_settings();
            assert_eq!(
                (settings.piano_sound, settings.piano_volume),
                (sound, volume)
            );
            prefs.set_ui_settings(&settings);
            let saved = serde_json::to_string(&prefs).unwrap();
            let loaded: StudioPrefs = serde_json::from_str(&saved).unwrap();
            assert_eq!(
                (
                    loaded.ui_settings().piano_sound,
                    loaded.ui_settings().piano_volume
                ),
                (sound, volume)
            );
        }
    }

    #[test]
    fn polyphony_preferences_default_bound_and_round_trip() {
        for (json, expected) in [
            (r#"{}"#, 128),
            (r#"{"max_polyphony":0}"#, 128),
            (r#"{"max_polyphony":96}"#, 96),
            (r#"{"max_polyphony":256}"#, 256),
            (r#"{"max_polyphony":999999}"#, 256),
        ] {
            let mut prefs: StudioPrefs = serde_json::from_str(json).unwrap();
            let settings = prefs.ui_settings();
            assert_eq!(settings.max_polyphony, expected, "{json}");
            prefs.set_ui_settings(&settings);
            let saved = serde_json::to_string(&prefs).unwrap();
            let loaded: StudioPrefs = serde_json::from_str(&saved).unwrap();
            assert_eq!(loaded.ui_settings().max_polyphony, expected, "{saved}");
        }
    }

    use super::*;
    use rustel_transpiler::Language;

    #[test]
    fn an_oversized_preferences_file_uses_defaults() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join(PREFS_FILE_NAME);
        // Valid JSON, refused for its length alone.
        let mut text = String::from(r#"{"theme":"night"}"#);
        text.push_str(&" ".repeat(MAX_DOCUMENT_BYTES as usize));
        std::fs::write(&path, text).expect("prefs file");

        assert_eq!(
            StudioPrefs::load_from(Some(&path)),
            StudioPrefs::load_from(None)
        );
    }

    #[test]
    fn a_file_that_does_not_parse_is_kept_aside_and_a_good_one_is_left() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join(PREFS_FILE_NAME);
        assert_eq!(super::keep_unreadable_aside(&path), None, "no file");

        std::fs::write(&path, r#"{"theme":"night"}"#).expect("prefs file");
        assert_eq!(super::keep_unreadable_aside(&path), None);
        assert!(path.exists());

        for kept in ["studio.json.bad", "studio.json.bad 2"] {
            std::fs::write(&path, r#"{"theme":"night",}"#).expect("broken prefs file");
            let kept = directory.path().join(kept);
            assert_eq!(super::keep_unreadable_aside(&path), Some(kept.clone()));
            assert!(!path.exists() && kept.exists());
        }
    }

    #[test]
    fn parent_source_inherits_aliases_when_child_row_is_collapsed() {
        let directory = tempfile::tempdir().expect("sample root");
        let parent = directory.path().join("samples");
        let child = parent.join("drums");
        let later_child = parent.join("percussion");
        std::fs::create_dir_all(&child).expect("nested sample folders");
        std::fs::create_dir_all(&later_child).expect("second nested sample folder");
        let parent = parent.to_string_lossy().into_owned();
        let child = child.to_string_lossy().into_owned();
        let later_child = later_child.to_string_lossy().into_owned();
        let mut prefs = StudioPrefs {
            sample_sources: vec![
                SampleSourcePref {
                    spec: child.clone(),
                    enabled: true,
                },
                SampleSourcePref {
                    spec: parent.clone(),
                    enabled: true,
                },
                SampleSourcePref {
                    spec: later_child.clone(),
                    enabled: true,
                },
            ],
            ..StudioPrefs::default()
        };
        prefs
            .sample_source_renames
            .entry(child.clone())
            .or_default()
            .extend([
                ("kick".into(), "deep-kick".into()),
                ("clash".into(), "earlier-child".into()),
                ("shared".into(), "child-name".into()),
            ]);
        prefs
            .sample_source_renames
            .entry(later_child.clone())
            .or_default()
            .insert("clash".into(), "later-child".into());
        prefs
            .sample_source_renames
            .entry(parent.clone())
            .or_default()
            .insert("shared".into(), "parent-name".into());

        assert!(prefs.deduplicate_sample_sources());
        assert_eq!(
            prefs.sample_sources,
            vec![SampleSourcePref {
                spec: parent.clone(),
                enabled: true,
            }]
        );
        assert!(!prefs.sample_source_renames.contains_key(&child));
        assert!(!prefs.sample_source_renames.contains_key(&later_child));
        let aliases = &prefs.sample_source_renames[&parent];
        assert_eq!(aliases["kick"], "deep-kick");
        assert_eq!(aliases["clash"], "later-child");
        assert_eq!(aliases["shared"], "parent-name");
    }

    /// The mixer panel comes back the way it was left: open or not, along
    /// which edge, and how tall.
    #[test]
    fn the_mixer_panel_is_remembered() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join(PREFS_FILE_NAME);
        let mut prefs = StudioPrefs::default();
        assert_eq!(prefs.mixer_panel, None);
        assert!(
            !prefs.ui_settings().mixer_top,
            "along the bottom by default"
        );
        prefs.mixer_panel = Some(true);
        prefs.mixer_rows = Some(20);
        let mut settings = prefs.ui_settings();
        settings.mixer_top = true;
        prefs.set_ui_settings(&settings);
        prefs.save_to(&path).expect("saved");
        let restored = StudioPrefs::load_from(Some(&path));
        assert_eq!(restored.mixer_panel, Some(true));
        assert_eq!(restored.mixer_top, Some(true));
        assert_eq!(restored.mixer_rows, Some(20));
        assert!(restored.ui_settings().mixer_top);
    }

    /// The twelve mapping slots survive a restart, in order and with
    /// their channels: an unbound slot is written too, or the slot a
    /// mapping sits in would depend on how many came before it.
    #[test]
    fn the_mapping_slots_are_remembered() {
        use super::super::settings::{MAPPING_SLOTS, MappingSource, SliderCc, StickAxis};
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join(PREFS_FILE_NAME);
        let mut prefs = StudioPrefs::default();
        let defaults = prefs.ui_settings();
        assert_eq!(
            defaults.mappings, [None; MAPPING_SLOTS],
            "nothing is bound until a player learns it: there is no CC map \
         every controller agrees on"
        );
        let mut settings = defaults.clone();
        settings.mappings[0] = Some(MappingSource::Knob(SliderCc {
            controller: 74,
            channel: Some(2),
        }));
        settings.mappings[2] = Some(MappingSource::Knob(SliderCc {
            controller: 90,
            channel: None,
        }));
        settings.mappings[11] = Some(MappingSource::Stick(StickAxis::Y2));
        prefs.set_ui_settings(&settings);
        prefs.save_to(&path).expect("saved");
        let restored = StudioPrefs::load_from(Some(&path));
        let saved = restored.mappings.clone().expect("written");
        assert_eq!(saved.len(), MAPPING_SLOTS);
        assert_eq!(saved[0], "cc74/ch2");
        assert_eq!(saved[1], "off");
        assert_eq!(saved[2], "cc90");
        assert_eq!(saved[11], "y2");
        assert_eq!(restored.ui_settings().mappings, settings.mappings);
        // A short or missing list is simply unbound slots, not a panic.
        let stubby = StudioPrefs {
            mappings: Some(vec!["cc7".to_owned()]),
            ..StudioPrefs::default()
        };
        let settings = stubby.ui_settings();
        assert_eq!(
            settings.mappings[0],
            Some(MappingSource::Knob(SliderCc {
                controller: 7,
                channel: None
            }))
        );
        assert_eq!(settings.mappings[1], None);
    }

    /// A terminal profile round-trips by name, and an unset one writes no
    /// key. An unknown name reads as no profile.
    #[test]
    fn terminal_profile_defaults_round_trip_and_recover_from_unknown_names() {
        let mut prefs = StudioPrefs::default();
        assert!(prefs.ui_settings().terminal_profile.is_none());
        assert!(
            serde_json::to_value(&prefs)
                .unwrap()
                .get("terminal_profile")
                .is_none()
        );
        for name in super::super::terminal::conflicts::known() {
            let mut settings = prefs.ui_settings();
            settings.terminal_profile = Some(name.to_ascii_lowercase());
            prefs.set_ui_settings(&settings);
            let json = serde_json::to_string(&prefs).unwrap();
            let restored: StudioPrefs = serde_json::from_str(&json).unwrap();
            assert_eq!(
                restored.ui_settings().terminal_profile.as_deref(),
                Some(name)
            );
        }
        let unknown: StudioPrefs =
            serde_json::from_str(r#"{"terminal_profile":"removed-terminal"}"#).unwrap();
        assert!(unknown.ui_settings().terminal_profile.is_none());
        let mut settings = prefs.ui_settings();
        settings.terminal_profile = None;
        prefs.set_ui_settings(&settings);
        assert!(
            serde_json::to_value(&prefs)
                .unwrap()
                .get("terminal_profile")
                .is_none()
        );
    }

    #[test]
    fn keybinds_round_trip_and_an_untouched_table_writes_nothing() {
        let mut prefs = StudioPrefs::default();
        let json = serde_json::to_value(&prefs).expect("serialize");
        assert!(
            json.get("keybinds").is_none(),
            "an untouched table is absent, not empty: {json}"
        );

        let mut binds = prefs.keybinds();
        binds.learn(
            super::super::keybinds::BindAction::Undo,
            super::super::keybinds::KeyCombo::parse("ctrl+shift+q"),
        );
        prefs.set_keybinds(&binds);
        let restored: StudioPrefs =
            serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
        assert_eq!(
            restored
                .keybinds()
                .binding(super::super::keybinds::BindAction::Undo)
                .expect("the learnt chord reads back")
                .key(),
            "ctrl+shift+q"
        );

        binds.learn(super::super::keybinds::BindAction::Undo, None);
        prefs.set_keybinds(&binds);
        assert!(prefs.keybinds.is_empty());
        let json = serde_json::to_value(&prefs).expect("serialize");
        assert!(json.get("keybinds").is_none(), "{json}");
    }

    #[test]
    fn legacy_graphics_override_is_ignored_and_not_written_back() {
        let mut prefs: StudioPrefs = serde_json::from_str(
            r#"{
            "graphics": "pixels",
            "animation": false,
            "highlights": true,
            "interface_opacity": 42
        }"#,
        )
        .expect("legacy preferences still load");

        let settings = prefs.ui_settings();
        assert_eq!(
            settings.rendering,
            super::super::graphics::RenderingMode::Automatic
        );
        assert!(!settings.animation);
        assert!(settings.highlights);
        assert_eq!(settings.interface_opacity, 42);

        prefs.set_ui_settings(&settings);
        let encoded = serde_json::to_value(&prefs).expect("preferences serialize");
        assert!(encoded.get("graphics").is_none());
        assert_eq!(
            encoded.get("animation"),
            Some(&serde_json::Value::Bool(false))
        );
        assert_eq!(
            encoded.get("interface_opacity"),
            Some(&serde_json::json!(42))
        );
    }

    /// Trimming a recording is on for a file that never mentioned it, and a
    /// player's choice to turn it off is the one found at the next launch.
    #[test]
    fn trim_recordings_defaults_on_and_remembers_off() {
        let legacy: StudioPrefs = serde_json::from_str("{}").unwrap();
        assert!(
            legacy.ui_settings().trim_recordings,
            "on unless told otherwise"
        );
        for enabled in [false, true] {
            let settings = super::super::settings::UiSettings {
                trim_recordings: enabled,
                ..legacy.ui_settings()
            };
            let mut prefs = StudioPrefs::default();
            prefs.set_ui_settings(&settings);
            let restored: StudioPrefs =
                serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
            assert_eq!(restored.ui_settings().trim_recordings, enabled);
        }
    }

    #[test]
    fn scrollbars_default_on_and_remember_off() {
        let legacy: StudioPrefs = serde_json::from_str("{}").unwrap();
        assert!(legacy.ui_settings().show_scrollbars);
        for enabled in [false, true] {
            let settings = super::super::settings::UiSettings {
                show_scrollbars: enabled,
                ..legacy.ui_settings()
            };
            let mut prefs = StudioPrefs::default();
            prefs.set_ui_settings(&settings);
            let restored: StudioPrefs =
                serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
            assert_eq!(restored.ui_settings().show_scrollbars, enabled);
        }
    }

    #[test]
    fn auto_preview_defaults_off_and_is_remembered() {
        let legacy: StudioPrefs = serde_json::from_str("{}").unwrap();
        assert!(
            !legacy.ui_settings().auto_preview,
            "sound on every arrow is opted into"
        );
        for enabled in [true, false] {
            let settings = super::super::settings::UiSettings {
                auto_preview: enabled,
                ..legacy.ui_settings()
            };
            let mut prefs = StudioPrefs::default();
            prefs.set_ui_settings(&settings);
            let restored: StudioPrefs =
                serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
            assert_eq!(restored.ui_settings().auto_preview, enabled);
        }
    }

    #[test]
    fn frequency_slider_travel_defaults_to_log_and_remembers_linear() {
        let legacy: StudioPrefs = serde_json::from_str("{}").unwrap();
        assert!(legacy.ui_settings().frequency_slider_log);
        for enabled in [false, true] {
            let settings = super::super::settings::UiSettings {
                frequency_slider_log: enabled,
                ..legacy.ui_settings()
            };
            let mut prefs = StudioPrefs::default();
            prefs.set_ui_settings(&settings);
            let restored: StudioPrefs =
                serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
            assert_eq!(restored.ui_settings().frequency_slider_log, enabled);
        }
    }

    /// The syntax check is full for a file that never mentioned it, and a
    /// player's chosen mode is the one found at the next launch.
    #[test]
    fn syntax_check_defaults_full_and_remembers_each_mode() {
        use super::super::settings::SyntaxCheck;
        let legacy: StudioPrefs = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.ui_settings().syntax_check, SyntaxCheck::Full);
        for mode in [SyntaxCheck::Off, SyntaxCheck::OnUpdate, SyntaxCheck::Full] {
            let settings = super::super::settings::UiSettings {
                syntax_check: mode,
                ..legacy.ui_settings()
            };
            let mut prefs = StudioPrefs::default();
            prefs.set_ui_settings(&settings);
            assert_eq!(prefs.syntax_check_mode.as_deref(), Some(mode.key()));
            let restored: StudioPrefs =
                serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
            assert_eq!(restored.ui_settings().syntax_check, mode);
        }
        // A file written by the two-way switch this replaced still loads.
        let switch: StudioPrefs = serde_json::from_str(r#"{"syntax_check": false}"#).unwrap();
        assert_eq!(switch.ui_settings().syntax_check, SyntaxCheck::Full);
    }

    #[test]
    fn vim_list_navigation_defaults_on_and_remembers_off() {
        let legacy: StudioPrefs = serde_json::from_str("{}").unwrap();
        assert!(
            legacy.ui_settings().vim_list_navigation,
            "an old preferences file means list keys on"
        );
        for value in [false, true] {
            let settings = super::super::settings::UiSettings {
                vim_list_navigation: value,
                ..legacy.ui_settings()
            };
            let mut prefs = StudioPrefs::default();
            prefs.set_ui_settings(&settings);
            let restored: StudioPrefs =
                serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
            assert_eq!(restored.ui_settings().vim_list_navigation, value);
        }
    }

    #[test]
    fn default_language_is_remembered_by_its_extension() {
        for json in [
            "{}",
            r#"{"default_language":"js"}"#,
            r#"{"default_language":"mini"}"#,
        ] {
            let prefs: StudioPrefs = serde_json::from_str(json).unwrap();
            assert_eq!(prefs.ui_settings().default_language, Language::Strudel);
        }
        let settings = super::super::settings::UiSettings {
            default_language: Language::Mondo,
            ..Default::default()
        };
        let mut prefs = StudioPrefs::default();
        prefs.set_ui_settings(&settings);
        let encoded = serde_json::to_value(&prefs).unwrap();
        assert_eq!(encoded["default_language"], "mondo");
        let restored: StudioPrefs = serde_json::from_value(encoded).unwrap();
        assert_eq!(restored.ui_settings().default_language, Language::Mondo);
    }

    #[test]
    fn sync_name_from_metadata_defaults_on_and_remembers_off() {
        for json in ["{}", r#"{"sync_name_from_metadata":null}"#] {
            let prefs: StudioPrefs = serde_json::from_str(json).unwrap();
            assert!(prefs.ui_settings().sync_name_from_metadata);
        }
        // A file saved under the old name keeps its choice.
        let prefs: StudioPrefs = serde_json::from_str(r#"{"sync_name_from_title":false}"#).unwrap();
        assert!(!prefs.ui_settings().sync_name_from_metadata);
        let settings = super::super::settings::UiSettings {
            sync_name_from_metadata: false,
            ..Default::default()
        };
        let mut prefs = StudioPrefs::default();
        prefs.set_ui_settings(&settings);
        let encoded = serde_json::to_value(&prefs).unwrap();
        assert_eq!(encoded["sync_name_from_metadata"], false);
        let restored: StudioPrefs = serde_json::from_value(encoded).unwrap();
        assert!(!restored.ui_settings().sync_name_from_metadata);
    }

    #[test]
    fn evaluation_flash_defaults_full_and_remembers_each_mode() {
        use super::super::settings::EvaluationFlashMode;

        for json in ["{}", r#"{"evaluation_flash":"unknown"}"#] {
            let prefs: StudioPrefs = serde_json::from_str(json).unwrap();
            assert_eq!(
                prefs.ui_settings().evaluation_flash,
                EvaluationFlashMode::Full
            );
        }
        for (mode, key) in [
            (EvaluationFlashMode::Full, "full"),
            (EvaluationFlashMode::OnSuccess, "on-success"),
            (EvaluationFlashMode::Off, "off"),
        ] {
            let settings = super::super::settings::UiSettings {
                evaluation_flash: mode,
                ..Default::default()
            };
            let mut prefs = StudioPrefs::default();
            prefs.set_ui_settings(&settings);
            let encoded = serde_json::to_value(&prefs).unwrap();
            assert_eq!(encoded["evaluation_flash"], key);
            let restored: StudioPrefs = serde_json::from_value(encoded).unwrap();
            assert_eq!(restored.ui_settings().evaluation_flash, mode);
        }
    }

    /// The evaluation animation survives the file the same way, and an
    /// unreadable spelling is the look the studio always had.
    #[test]
    fn evaluation_animation_defaults_normal_and_remembers_each_look() {
        use super::super::settings::EvalAnimation;

        for json in ["{}", r#"{"evaluation_animation":"unknown"}"#] {
            let prefs: StudioPrefs = serde_json::from_str(json).unwrap();
            assert_eq!(
                prefs.ui_settings().evaluation_animation,
                EvalAnimation::Normal
            );
        }
        for (mode, key) in [
            (EvalAnimation::Normal, "normal"),
            (EvalAnimation::FadeFast, "fade-fast"),
            (EvalAnimation::FadeMedium, "fade-medium"),
            (EvalAnimation::FadeSlow, "fade-slow"),
            (EvalAnimation::Swipe, "swipe"),
            (EvalAnimation::Zap, "zap"),
            (EvalAnimation::Steps, "steps"),
            (EvalAnimation::Glitch, "glitch"),
            (EvalAnimation::Wave, "wave"),
            (EvalAnimation::Shockwave, "shockwave"),
            (EvalAnimation::Prism, "prism"),
            (EvalAnimation::Decipher, "decipher"),
            (EvalAnimation::Thermal, "thermal"),
            (EvalAnimation::Elastic, "elastic"),
        ] {
            let settings = super::super::settings::UiSettings {
                evaluation_animation: mode,
                ..Default::default()
            };
            let mut prefs = StudioPrefs::default();
            prefs.set_ui_settings(&settings);
            let encoded = serde_json::to_value(&prefs).unwrap();
            assert_eq!(encoded["evaluation_animation"], key);
            let restored: StudioPrefs = serde_json::from_value(encoded).unwrap();
            assert_eq!(restored.ui_settings().evaluation_animation, mode);
        }
    }

    /// The master limiter survives the file. An explicit `off` is written
    /// and kept, so it stays off if the default changes.
    #[test]
    fn the_master_limiter_survives_the_file_including_off() {
        use super::super::settings::UiSettings;

        assert_eq!(
            StudioPrefs::default().ui_settings().master_limiter(),
            None,
            "a file that has never seen a studio opens undelayed"
        );

        let round = |limiter: Option<rustel_audio::LimiterSettings>| {
            let settings = UiSettings {
                master_limiter_on: limiter.is_some(),
                master_limiter_character: limiter
                    .map_or(UiSettings::default().master_limiter_character, |held| {
                        held.character
                    }),
                master_limiter_ceiling_db: limiter
                    .map_or(UiSettings::default().master_limiter_ceiling_db, |held| {
                        held.threshold_db
                    }),
                ..UiSettings::default()
            };
            let mut prefs = StudioPrefs::default();
            prefs.set_ui_settings(&settings);
            let json = serde_json::to_string(&prefs).expect("write");
            let restored: StudioPrefs = serde_json::from_str(&json).expect("read");
            (restored.ui_settings().master_limiter(), json)
        };

        let (back, json) = round(None);
        assert_eq!(back, None);
        assert!(json.contains("\"master_limiter\":\"off\""), "{json}");

        for character in rustel_audio::LimiterCharacter::ALL {
            for threshold_db in [-0.5f32, -1.0, -6.0, -24.0] {
                let limiter = Some(rustel_audio::LimiterSettings {
                    threshold_db,
                    character,
                });
                let (back, _) = round(limiter);
                assert_eq!(back, limiter, "{} at {threshold_db}", character.key());
            }
        }

        // The ceiling survives a restart with the limiter OFF. It is the
        // whole reason it is a line of its own: a player who set -6 and
        // then switched off to hear something wants -6 back, not -1.
        let settings = UiSettings {
            master_limiter_on: false,
            master_limiter_character: rustel_audio::LimiterCharacter::Warm,
            master_limiter_ceiling_db: -6.0,
            ..UiSettings::default()
        };
        let mut prefs = StudioPrefs::default();
        prefs.set_ui_settings(&settings);
        let restored: StudioPrefs =
            serde_json::from_str(&serde_json::to_string(&prefs).expect("write")).expect("read");
        assert_eq!(restored.ui_settings().master_limiter(), None, "still off");
        assert!(
            (restored.ui_settings().master_limiter_ceiling_db + 6.0).abs() < 1e-6,
            "and still -6: {}",
            restored.ui_settings().master_limiter_ceiling_db
        );
        // And so does the character, for the same reason: switching off to
        // hear something and on again gives back the limiter that was
        // there, not the default one.
        assert_eq!(
            restored.ui_settings().master_limiter_character,
            rustel_audio::LimiterCharacter::Warm,
            "the mode outlives the switch"
        );

        // A ceiling from outside the range the sheet and the desk offer is
        // brought into it rather than believed.
        for (tenths, expected) in [(-400i16, -24.0f32), (60, 0.0), (-65, -6.5)] {
            let prefs = StudioPrefs {
                master_limiter_ceiling_tenths_db: Some(tenths),
                ..StudioPrefs::default()
            };
            assert!(
                (prefs.ui_settings().master_limiter_ceiling_db - expected).abs() < 1e-6,
                "{tenths} tenths became {}",
                prefs.ui_settings().master_limiter_ceiling_db
            );
        }

        // A line nobody can read is off, not on: the limiter is opted into,
        // so a corrupt file does not quietly start delaying the output.
        for nonsense in [
            "",
            "on",
            "yes:transparent",
            "-3.0:brickwall",
            "-3.0",
            "3.0:warm",
        ] {
            let prefs = StudioPrefs {
                master_limiter: Some(nonsense.to_owned()),
                ..StudioPrefs::default()
            };
            assert_eq!(
                prefs.ui_settings().master_limiter(),
                None,
                "{nonsense:?} is not an invitation to turn it on"
            );
        }
    }

    /// A kept off-ladder output size reads back as itself and is written
    /// back as itself; a size this build refuses plays as automatic but is
    /// not overwritten with "auto" until somebody chooses a size.
    #[test]
    fn an_output_latency_this_build_refuses_survives_a_persist() {
        let mut prefs: StudioPrefs =
            serde_json::from_str(r#"{"output_latency":"96"}"#).expect("prefs");
        let settings = prefs.ui_settings();
        assert_eq!(
            settings.output_latency,
            super::super::settings::OutputLatency::Frames(96)
        );
        prefs.set_ui_settings(&settings);
        assert_eq!(prefs.output_latency.as_deref(), Some("96"));

        let mut prefs: StudioPrefs =
            serde_json::from_str(r#"{"output_latency":"20000"}"#).expect("prefs");
        let mut settings = prefs.ui_settings();
        assert_eq!(
            settings.output_latency,
            super::super::settings::OutputLatency::Automatic
        );
        prefs.set_ui_settings(&settings);
        let written = serde_json::to_string(&prefs).expect("serialise");
        assert!(written.contains("20000"), "{written}");

        settings.output_latency = super::super::settings::OutputLatency::Frames256;
        prefs.set_ui_settings(&settings);
        assert_eq!(
            prefs.output_latency.as_deref(),
            Some("256"),
            "a choice wins"
        );
    }

    #[test]
    fn a_limiter_this_build_cannot_read_survives_a_persist() {
        // `set_ui_settings` must keep an unreadable limiter line unchanged. A
        // write-back from the settings would replace it with `off`.
        for unreadable in ["-1.0:gluey", "-3.0:brickwall", "-3.0", ""] {
            let mut prefs = StudioPrefs {
                master_limiter: Some(unreadable.to_owned()),
                ..StudioPrefs::default()
            };
            let settings = prefs.ui_settings();
            assert_eq!(
                settings.master_limiter(),
                None,
                "{unreadable:?} plays as off"
            );
            prefs.set_ui_settings(&settings);
            assert_eq!(
                prefs.master_limiter.as_deref(),
                Some(unreadable),
                "{unreadable:?} comes back word for word"
            );
            assert_eq!(
                prefs.ui_settings().master_limiter(),
                None,
                "{unreadable:?} still reads as off, not as a guess"
            );
        }

        // `off` is not unreadable - it is the one word this build writes
        // itself - so it is not mistaken for a line worth preserving.
        let mut prefs = StudioPrefs {
            master_limiter: Some(super::super::scenes::OFF_LIMITER.to_owned()),
            ..StudioPrefs::default()
        };
        let settings = prefs.ui_settings();
        prefs.set_ui_settings(&settings);
        assert_eq!(prefs.master_limiter.as_deref(), Some("off"));

        // A real choice does overwrite it: the player picked a character, so
        // the unreadable line has been replaced by an opinion rather than
        // quietly kept behind one.
        let mut prefs = StudioPrefs {
            master_limiter: Some("-1.0:gluey".to_owned()),
            ..StudioPrefs::default()
        };
        let mut settings = prefs.ui_settings();
        settings.master_limiter_on = true;
        settings.master_limiter_character = rustel_audio::LimiterCharacter::Warm;
        prefs.set_ui_settings(&settings);
        let written = prefs.master_limiter.clone().expect("written");
        assert!(
            written.ends_with(":warm"),
            "the chosen character replaces the unreadable line: {written:?}"
        );
        assert_eq!(
            super::super::settings::parse_master_limiter(&written).map(|held| held.character.key()),
            Some("warm"),
            "and what replaced it reads back"
        );
    }

    #[test]
    fn rendering_and_path_privacy_roundtrip_without_reviving_legacy_graphics() {
        use super::super::graphics::RenderingMode;
        assert_eq!(
            StudioPrefs::default().ui_settings().rendering,
            RenderingMode::Automatic
        );
        assert!(!StudioPrefs::default().ui_settings().show_full_paths);
        for rendering in [
            RenderingMode::Automatic,
            RenderingMode::Cells,
            RenderingMode::Fine,
            RenderingMode::Kitty,
        ] {
            let settings = super::super::settings::UiSettings {
                rendering,
                show_full_paths: true,
                slider_smoothing: true,
                ..super::super::settings::UiSettings::default()
            };
            let mut prefs = StudioPrefs::default();
            prefs.set_ui_settings(&settings);
            let json = serde_json::to_string(&prefs).unwrap();
            let restored: StudioPrefs = serde_json::from_str(&json).unwrap();
            assert_eq!(restored.ui_settings().rendering, rendering);
            assert!(restored.ui_settings().show_full_paths);
            assert!(restored.ui_settings().slider_smoothing);
        }
        // A file written before a row existed opens on its default rather
        // than on nothing.
        let older: StudioPrefs = serde_json::from_str(r#"{"animation":true}"#).unwrap();
        assert_eq!(
            older.ui_settings().output_latency,
            super::super::settings::OutputLatency::Automatic
        );

        let unknown: StudioPrefs =
            serde_json::from_str(r#"{"rendering":"future-backend"}"#).unwrap();
        assert_eq!(unknown.ui_settings().rendering, RenderingMode::Automatic);
    }

    /// A studio nobody has opened the settings sheet in keeps a
    /// `studio.json` with no `metric_detail` line at all, and reads back
    /// on the same header it always drew; a player who did choose a level
    /// gets that level back, whichever one it was.
    #[test]
    fn metric_detail_round_trips_and_an_untouched_setting_writes_nothing() {
        use super::super::settings::MetricDetail;

        let prefs = StudioPrefs::default();
        let json = serde_json::to_value(&prefs).expect("serialize");
        assert!(
            json.get("metric_detail").is_none(),
            "an untouched setting is absent, not the default spelled out: {json}"
        );
        assert_eq!(prefs.ui_settings().metric_detail, MetricDetail::Basic);

        for level in [
            MetricDetail::None,
            MetricDetail::Basic,
            MetricDetail::Advanced,
            MetricDetail::Full,
        ] {
            let settings = super::super::settings::UiSettings {
                metric_detail: level,
                ..super::super::settings::UiSettings::default()
            };
            let mut prefs = StudioPrefs::default();
            prefs.set_ui_settings(&settings);
            let restored: StudioPrefs =
                serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
            assert_eq!(restored.ui_settings().metric_detail, level);
        }

        let unknown: StudioPrefs =
            serde_json::from_str(r#"{"metric_detail":"unheard-of"}"#).unwrap();
        assert_eq!(
            unknown.ui_settings().metric_detail,
            MetricDetail::default(),
            "a name nobody wrote is the default, whatever the default is"
        );
    }

    #[test]
    fn chrome_visibility_round_trips_and_an_untouched_setting_writes_nothing() {
        let prefs = StudioPrefs::default();
        let json = serde_json::to_value(&prefs).expect("serialize");
        for key in ["show_menu", "show_header", "show_footer"] {
            assert!(
                json.get(key).is_none(),
                "an untouched setting is absent, not the default spelled out: {json}"
            );
        }
        let settings = prefs.ui_settings();
        assert!(settings.show_menu && settings.show_header && settings.show_footer);

        for (menu, header, footer) in [
            (false, true, true),
            (true, false, true),
            (true, true, false),
            (false, false, false),
        ] {
            let settings = super::super::settings::UiSettings {
                show_menu: menu,
                show_header: header,
                show_footer: footer,
                ..super::super::settings::UiSettings::default()
            };
            let mut prefs = StudioPrefs::default();
            prefs.set_ui_settings(&settings);
            let restored: StudioPrefs =
                serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
            let loaded = restored.ui_settings();
            assert_eq!(loaded.show_menu, menu);
            assert_eq!(loaded.show_header, header);
            assert_eq!(loaded.show_footer, footer);
            assert!(!loaded.zen, "zen is still not remembered");
        }

        let absent: StudioPrefs = serde_json::from_str(r#"{}"#).unwrap();
        let defaults = absent.ui_settings();
        assert!(defaults.show_menu && defaults.show_header && defaults.show_footer);
    }

    #[cfg(feature = "hydra")]
    #[test]
    fn hydra_webcam_consent_is_explicit_and_persisted() {
        let mut settings = super::super::settings::UiSettings::default();
        assert!(!settings.hydra_webcam);
        settings.hydra_webcam = true;
        let mut prefs = StudioPrefs::default();
        prefs.set_ui_settings(&settings);
        assert_eq!(prefs.hydra_webcam, Some(true));
        assert!(prefs.ui_settings().hydra_webcam);

        let encoded = serde_json::to_string(&prefs).unwrap();
        let decoded: StudioPrefs = serde_json::from_str(&encoded).unwrap();
        assert!(decoded.ui_settings().hydra_webcam);
        assert!(!StudioPrefs::default().ui_settings().hydra_webcam);
    }

    /// The set open now is the last set and the newest of the recent
    /// ones, a set opened again moves to the front, the list stays short,
    /// and a set deleted from the disk is forgotten.
    #[test]
    fn recent_sets_are_a_short_list_newest_first() {
        let mut prefs = StudioPrefs::default();
        for name in ["a", "b", "c"] {
            prefs.remember_set(std::path::Path::new(name));
        }
        assert_eq!(prefs.last_set.as_deref(), Some("c"));
        assert_eq!(prefs.recent_sets, ["c", "b", "a"]);
        prefs.remember_set(std::path::Path::new("a"));
        assert_eq!(prefs.recent_sets, ["a", "c", "b"]);
        for number in 0..RECENT_SETS {
            prefs.remember_set(std::path::Path::new(&format!("set {number}")));
        }
        assert_eq!(prefs.recent_sets.len(), RECENT_SETS);
        assert!(!prefs.recent_sets.iter().any(|recent| recent == "b"));
        let newest = prefs.last_set.clone().unwrap();
        prefs.forget_set(std::path::Path::new(&newest));
        assert!(prefs.last_set.is_none());
        assert!(!prefs.recent_sets.contains(&newest));
        assert_eq!(
            prefs.sets_directory(),
            super::super::config::directory().map(|directory| directory.join(SETS_DIRECTORY_NAME))
        );
        prefs.sets_directory = Some("/tmp/my sets".into());
        assert_eq!(prefs.sets_directory(), Some(PathBuf::from("/tmp/my sets")));
        assert_eq!(
            prefs.recordings_directory(),
            super::super::config::directory()
                .map(|directory| directory.join(rustel_runtime::product::RECORDINGS_DIRECTORY_NAME))
        );
        prefs.recordings_directory = Some("/tmp/my recordings".into());
        assert_eq!(
            prefs.recordings_directory(),
            Some(PathBuf::from("/tmp/my recordings"))
        );
    }

    /// The load mode is kept: wait unless async was chosen, and an
    /// unreadable value reads as wait. `strudel-like` also reads as async.
    #[test]
    fn the_load_mode_is_kept_and_waits_by_default() {
        use crate::settings::LoadMode;
        let mut prefs = StudioPrefs::default();
        assert_eq!(prefs.ui_settings().load_mode, LoadMode::Wait);
        let mut settings = prefs.ui_settings();
        settings.load_mode = LoadMode::Async;
        prefs.set_ui_settings(&settings);
        let text = serde_json::to_string(&prefs).expect("prefs write");
        assert!(text.contains(r#""load_mode":"async""#), "{text}");
        let reread: StudioPrefs = serde_json::from_str(&text).expect("prefs read");
        assert_eq!(reread.ui_settings().load_mode, LoadMode::Async);
        let old_name: StudioPrefs =
            serde_json::from_str(r#"{"load_mode":"strudel-like"}"#).expect("old key");
        assert_eq!(old_name.ui_settings().load_mode, LoadMode::Async);
        let unreadable: StudioPrefs =
            serde_json::from_str(r#"{"load_mode":"sometimes"}"#).expect("prefs read");
        assert_eq!(unreadable.ui_settings().load_mode, LoadMode::Wait);
    }

    #[test]
    fn format_rules_round_trip_and_preserve_custom_studio_json_values() {
        use rustel_runtime::{ChainStyle, LaneSpacing, TrailingCommas};

        let raw = r#"{
            "format": {
                "indent_width": 3,
                "use_tabs": false,
                "line_width": 96,
                "chain_style": "multiline",
                "blank_lines_between_lanes": 0,
                "trailing_commas": "none",
                "semicolons": true,
                "format_on_save": true
            }
        }"#;
        let mut prefs: StudioPrefs = serde_json::from_str(raw).expect("format prefs parse");
        let mut settings = prefs.ui_settings();
        assert_eq!(settings.format.options.indent_width, 3);
        assert!(!settings.format.options.use_tabs);
        assert_eq!(settings.format.options.line_width, 96);
        assert_eq!(settings.format.options.chain_style, ChainStyle::Multiline);
        assert_eq!(
            settings.format.options.blank_lines_between_lanes,
            LaneSpacing::None
        );
        assert_eq!(
            settings.format.options.trailing_commas,
            TrailingCommas::None
        );
        assert!(settings.format.options.semicolons);
        assert!(settings.format.format_on_save);
        assert_eq!(settings.format.indent_label(), "3 spaces");

        // Changing one Settings UI control preserves all hand-edited studio.json rules.
        settings.format.step_chain_style(true);
        assert_eq!(settings.format.options.chain_style, ChainStyle::Compact);
        prefs.set_ui_settings(&settings);
        let encoded = serde_json::to_string(&prefs).expect("serialize");
        let restored: StudioPrefs = serde_json::from_str(&encoded).expect("deserialize");
        let back = restored.ui_settings();
        assert_eq!(back.format.options.indent_width, 3);
        assert_eq!(back.format.options.line_width, 96);
        assert_eq!(back.format.options.chain_style, ChainStyle::Compact);
        assert_eq!(back.format.options.trailing_commas, TrailingCommas::None);
        assert!(back.format.options.semicolons);
        assert!(back.format.format_on_save);
    }

    #[test]
    fn midi_offsets_round_trip_and_clamp() {
        let mut prefs = StudioPrefs::default();
        assert!(
            !serde_json::to_string(&prefs)
                .unwrap()
                .contains("midi_offset")
        );

        let mut settings = prefs.ui_settings();
        settings.midi_offsets.global_ms = -12;
        settings
            .midi_offsets
            .per_port_ms
            .insert("Synth".into(), -20);
        settings.midi_offsets.per_port_ms.insert("Zero".into(), 0);
        prefs.set_ui_settings(&settings);

        let decoded: StudioPrefs =
            serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
        assert_eq!(decoded.ui_settings().midi_offsets, settings.midi_offsets);

        let extreme: StudioPrefs =
            serde_json::from_str(r#"{"midi_offset_ms":-999,"midi_port_offsets_ms":{"S":999}}"#)
                .unwrap();
        let loaded = extreme.ui_settings().midi_offsets;
        assert_eq!(
            loaded.global_ms,
            rustel_runtime::midi_bridge::MIN_MIDI_OFFSET_MS
        );
        assert_eq!(
            loaded.effective_ms("S"),
            rustel_runtime::midi_bridge::MAX_MIDI_OFFSET_MS
        );
    }

    /// A server saved before the protocol had its name still loads.
    #[test]
    fn a_server_saved_with_the_old_platform_key_loads() {
        let server: CollabServerPref = serde_json::from_str(
            r#"{"name":"Flok","platform":"relay","server":"wss://flok.cc","dialect":"strudel"}"#,
        )
        .expect("an old entry");
        assert_eq!(server.protocol, "relay");
    }
}
