//! Configuration, modes, item classification, sorting, and theme-adaptive palette.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ratatui::style::Color;

use crate::filter::EntryFilter;
use crate::places::PlaceProvider;
use crate::preview::PreviewRegistry;

/// One selectable file format in [`ExplorerMode::SaveAs`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtensionOption {
    /// Extension with leading dot (e.g. `".strudel"`).
    pub ext: String,
    /// Short human label (e.g. `"Strudel (.strudel)"`).
    pub label: String,
}

impl ExtensionOption {
    pub fn new(ext: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            ext: ext.into(),
            label: label.into(),
        }
    }
}

/// What the explorer is choosing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExplorerMode {
    /// Pick one matching file (scores, MIDI, Strudel JSON exports, config files).
    OpenFile,
    /// Pick a Rustel Set folder (folders containing `rustel-set.json` open directly
    /// on `Enter`/double-click; `l`/`→` still browses inside). Also accepts Strudel
    /// `.json` exports or lone score files when permitted by the filter.
    OpenSet,
    /// Choose a directory + filename to save to.
    SaveAs {
        default_name: String,
        extensions: Vec<ExtensionOption>,
        selected_extension: usize,
        confirm_overwrite: bool,
    },
    /// Import one audio sample, multiple marked files/folders, or a whole sample folder.
    ImportSample,
    /// Pick one directory (e.g. Sets root, Recordings, VST3, Presets, Local Samples).
    SelectFolder,
}

impl ExplorerMode {
    pub fn allows_multi_select(&self) -> bool {
        matches!(self, Self::ImportSample)
    }

    pub fn is_save_as(&self) -> bool {
        matches!(self, Self::SaveAs { .. })
    }
}

/// Visual item category for distinct theme-adaptive badges and color coding.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(usize)]
pub enum ExplorerItemKind {
    SetFolder = 0,
    Dir = 1,
    ScoreStrudel = 2,
    ScoreTidal = 3,
    ScoreMondo = 4,
    ScoreMini = 5,
    ScoreSuperCollider = 6,
    ScoreCsound = 7,
    Audio = 8,
    Midi = 9,
    SoundFont = 10,
    Vst3 = 11,
    VstPreset = 12,
    Generic = 13,
}

impl ExplorerItemKind {
    pub const COUNT: usize = 14;

    pub const ALL: [Self; Self::COUNT] = [
        Self::SetFolder,
        Self::Dir,
        Self::ScoreStrudel,
        Self::ScoreTidal,
        Self::ScoreMondo,
        Self::ScoreMini,
        Self::ScoreSuperCollider,
        Self::ScoreCsound,
        Self::Audio,
        Self::Midi,
        Self::SoundFont,
        Self::Vst3,
        Self::VstPreset,
        Self::Generic,
    ];

    /// Classify an entry by extension and directory flags.
    pub fn classify(path: &Path, is_dir: bool, is_set_folder: bool) -> Self {
        if is_dir {
            if is_set_folder {
                return Self::SetFolder;
            }
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("vst3"))
            {
                return Self::Vst3;
            }
            return Self::Dir;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return Self::Generic;
        };
        if ext.eq_ignore_ascii_case("strudel") || ext.eq_ignore_ascii_case("js") {
            Self::ScoreStrudel
        } else if ext.eq_ignore_ascii_case("tidal") {
            Self::ScoreTidal
        } else if ext.eq_ignore_ascii_case("mondo") {
            Self::ScoreMondo
        } else if ext.eq_ignore_ascii_case("mini") {
            Self::ScoreMini
        } else if ext.eq_ignore_ascii_case("scd") {
            Self::ScoreSuperCollider
        } else if ext.eq_ignore_ascii_case("csd") {
            Self::ScoreCsound
        } else if matches!(
            ext.to_ascii_lowercase().as_str(),
            "wav" | "flac" | "ogg" | "oga" | "mp3" | "aif" | "aiff" | "m4a" | "opus" | "webm"
        ) {
            Self::Audio
        } else if ext.eq_ignore_ascii_case("mid") || ext.eq_ignore_ascii_case("midi") {
            Self::Midi
        } else if ext.eq_ignore_ascii_case("sf2") || ext.eq_ignore_ascii_case("sfz") {
            Self::SoundFont
        } else if ext.eq_ignore_ascii_case("vst3") {
            Self::Vst3
        } else if ext.eq_ignore_ascii_case("vstpreset") {
            Self::VstPreset
        } else {
            Self::Generic
        }
    }

    /// Fixed-width 5-column badge label for quick scanning in monochrome & color alike.
    pub const fn badge(self) -> &'static str {
        match self {
            Self::SetFolder => " SET ",
            Self::Dir => "[DIR]",
            Self::ScoreStrudel => "[STR]",
            Self::ScoreTidal => "[TDL]",
            Self::ScoreMondo => "[MND]",
            Self::ScoreMini => "[MIN]",
            Self::ScoreSuperCollider => "[SCD]",
            Self::ScoreCsound => "[CSD]",
            Self::Audio => "[AUD]",
            Self::Midi => "[MID]",
            Self::SoundFont => "[SF2]",
            Self::Vst3 => "[VST]",
            Self::VstPreset => "[PRS]",
            Self::Generic => "[   ]",
        }
    }

    /// Short human type name shown in the Type column.
    pub const fn type_label(self) -> &'static str {
        match self {
            Self::SetFolder => "Set",
            Self::Dir => "Folder",
            Self::ScoreStrudel => "Strudel",
            Self::ScoreTidal => "Tidal",
            Self::ScoreMondo => "Mondo",
            Self::ScoreMini => "Mini",
            Self::ScoreSuperCollider => "SC",
            Self::ScoreCsound => "Csound",
            Self::Audio => "Audio",
            Self::Midi => "MIDI",
            Self::SoundFont => "SF2",
            Self::Vst3 => "VST3",
            Self::VstPreset => "Preset",
            Self::Generic => "File",
        }
    }

    pub const fn is_audio(self) -> bool {
        matches!(self, Self::Audio)
    }

    pub const fn is_score(self) -> bool {
        matches!(
            self,
            Self::ScoreStrudel
                | Self::ScoreTidal
                | Self::ScoreMondo
                | Self::ScoreMini
                | Self::ScoreSuperCollider
                | Self::ScoreCsound
        )
    }
}

/// Column by which file-list entries are ordered (directories always stay grouped first).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SortColumn {
    #[default]
    Name,
    Type,
    Size,
    Modified,
}

impl SortColumn {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Type => "Type",
            Self::Size => "Size",
            Self::Modified => "Modified",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SortDirection {
    #[default]
    Asc,
    Desc,
}

impl SortDirection {
    pub const fn flip(self) -> Self {
        match self {
            Self::Asc => Self::Desc,
            Self::Desc => Self::Asc,
        }
    }

    pub const fn arrow(self) -> &'static str {
        self.arrow_for(true)
    }

    pub const fn arrow_for(self, unicode: bool) -> &'static str {
        if unicode {
            match self {
                Self::Asc => "▲",
                Self::Desc => "▼",
            }
        } else {
            match self {
                Self::Asc => "^",
                Self::Desc => "v",
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SortSpec {
    pub column: SortColumn,
    pub direction: SortDirection,
}

impl SortSpec {
    /// Cycle through ergonomic sort presets:
    /// `Name ↑` → `Name ↓` → `Modified ↓` → `Size ↓` → `Type ↑`.
    pub fn cycle(self) -> Self {
        match (self.column, self.direction) {
            (SortColumn::Name, SortDirection::Asc) => Self {
                column: SortColumn::Name,
                direction: SortDirection::Desc,
            },
            (SortColumn::Name, SortDirection::Desc) => Self {
                column: SortColumn::Modified,
                direction: SortDirection::Desc,
            },
            (SortColumn::Modified, _) => Self {
                column: SortColumn::Size,
                direction: SortDirection::Desc,
            },
            (SortColumn::Size, _) => Self {
                column: SortColumn::Type,
                direction: SortDirection::Asc,
            },
            (SortColumn::Type, _) => Self {
                column: SortColumn::Name,
                direction: SortDirection::Asc,
            },
        }
    }

    pub fn click_column(self, column: SortColumn) -> Self {
        if self.column == column {
            Self {
                column,
                direction: self.direction.flip(),
            }
        } else {
            let direction = match column {
                SortColumn::Modified | SortColumn::Size => SortDirection::Desc,
                SortColumn::Name | SortColumn::Type => SortDirection::Asc,
            };
            Self { column, direction }
        }
    }
}

/// Complete, contrast-adapted color palette for the file explorer modal.
///
/// Built externally from the host theme (e.g. `crates/studio`'s `Theme`) so
/// `rustel-file-explorer` stays completely decoupled from any theme schema.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExplorerPalette {
    /// Whether the palette uses true RGB colors (false for terminal ANSI/Reset themes).
    pub is_rgb: bool,
    /// Scrim target color used when dimming the backdrop behind the modal.
    pub backdrop_scrim: Color,
    /// Center file-list surface background.
    pub list_bg: Color,
    /// Sidebar / Preview / Toolbar surface background.
    pub side_bg: Color,
    /// Primary text on `list_bg` (>= 4.5:1).
    pub text: Color,
    /// Primary text on `side_bg` (>= 4.5:1).
    pub side_text: Color,
    /// Secondary metadata on `list_bg` (>= 3.0:1).
    pub muted: Color,
    /// Secondary metadata on `side_bg` (>= 3.0:1).
    pub side_muted: Color,
    /// Modal outer frame border (>= 3.0:1 on `list_bg`).
    pub modal_border: Color,
    /// Modal bold title on top border (>= 4.5:1 on `list_bg`).
    pub modal_title: Color,
    /// Unfocused pane divider rule (>= 3.0:1 on `list_bg`).
    pub pane_divider: Color,
    /// Focused pane divider accent (>= 3.0:1 on `list_bg`).
    pub focused_divider: Color,
    /// Focused pane header pill bg & fg (>= 4.5:1).
    pub focused_header_bg: Color,
    pub focused_header_fg: Color,
    /// Unfocused pane header text on `side_bg` (>= 3.0:1).
    pub unfocused_header_fg: Color,
    /// Toolbar buttons (`[←]`, `[→]`, `[↑]`, filter chips).
    pub toolbar_btn_bg: Color,
    pub toolbar_btn_fg: Color,
    pub toolbar_btn_hover_bg: Color,
    pub toolbar_btn_hover_fg: Color,
    pub toolbar_btn_disabled_fg: Color,
    /// Breadcrumb bar segments.
    pub breadcrumb_parent: Color,
    pub breadcrumb_sep: Color,
    pub breadcrumb_active: Color,
    pub breadcrumb_hover_fg: Color,
    /// Editable text inputs (`/` filter, `Ctrl+L` path, Save As filename).
    pub input_bg: Color,
    pub input_text: Color,
    pub input_prompt: Color,
    pub input_placeholder: Color,
    pub input_border_active: Color,
    pub input_border_inactive: Color,
    pub input_selection_bg: Color,
    pub input_selection_fg: Color,
    pub input_caret_bg: Color,
    pub input_caret_fg: Color,
    /// Footer CTA buttons.
    pub cta_bg: Color,
    pub cta_fg: Color,
    pub cta_warn_bg: Color,
    pub cta_warn_fg: Color,
    pub cta_disabled_bg: Color,
    pub cta_disabled_fg: Color,
    pub cancel_bg: Color,
    pub cancel_fg: Color,
    /// Selection & hover row states.
    pub selected_bg: Color,
    pub selected_fg: Color,
    pub selected_muted: Color,
    pub unfocused_selected_bg: Color,
    pub unfocused_selected_fg: Color,
    pub hover_bg: Color,
    pub hover_fg: Color,
    /// Multi-selection marks (`[*]`).
    pub marked_bg: Color,
    pub marked_fg: Color,
    pub marked_glyph: Color,
    pub marked_glyph_on_selected: Color,
    /// Active audio preview row & waveform colors.
    pub preview_active_bg: Color,
    pub preview_active_fg: Color,
    pub preview_active_glyph: Color,
    pub waveform_fg: Color,
    pub waveform_active_fg: Color,
    pub waveform_peak_fg: Color,
    pub waveform_playhead: Color,
    /// Solid-filled signature pill for Rustel Sets (` SET `).
    pub set_badge_bg: Color,
    pub set_badge_fg: Color,
    pub set_badge_selected_bg: Color,
    pub set_badge_selected_fg: Color,
    pub set_name_fg: Color,
    /// Non-matching dimmed file rows (when filter policy is `Dim`).
    pub non_matching_fg: Color,
    /// Fuzzy search matched-character highlight.
    pub match_highlight_list: Color,
    pub match_highlight_selected: Color,
    /// Inline error & overwrite warning alerts.
    pub error_bg: Color,
    pub error_fg: Color,
    pub warn_bg: Color,
    pub warn_fg: Color,
    /// Item-type badge foregrounds pre-adapted for `list_bg`, `selected_bg`, and `hover_bg`.
    pub badges_on_list: [Color; ExplorerItemKind::COUNT],
    pub badges_on_selected: [Color; ExplorerItemKind::COUNT],
    pub badges_on_hover: [Color; ExplorerItemKind::COUNT],
}

impl ExplorerPalette {
    pub fn badge_fg_on(&self, kind: ExplorerItemKind, row_bg: Color) -> Color {
        let idx = kind as usize;
        if row_bg == self.selected_bg {
            self.badges_on_selected[idx]
        } else if row_bg == self.hover_bg {
            self.badges_on_hover[idx]
        } else {
            self.badges_on_list[idx]
        }
    }
}

impl Default for ExplorerPalette {
    fn default() -> Self {
        let accent = Color::Rgb(85, 214, 232);
        let ok = Color::Rgb(112, 217, 139);
        let warn = Color::Rgb(255, 202, 40);
        let error = Color::Rgb(255, 118, 128);
        let violet = Color::Rgb(217, 134, 255);
        let indigo = Color::Rgb(126, 118, 245);
        let orchid = Color::Rgb(255, 134, 222);
        let lime = Color::Rgb(200, 224, 106);
        let periwinkle = Color::Rgb(116, 145, 210);
        let copper = Color::Rgb(255, 159, 70);
        let muted = Color::Rgb(140, 150, 168);

        let badges = [
            accent,     // SetFolder
            accent,     // Dir
            violet,     // ScoreStrudel
            indigo,     // ScoreTidal
            orchid,     // ScoreMondo
            ok,         // ScoreMini
            warn,       // ScoreSuperCollider
            lime,       // ScoreCsound
            ok,         // Audio
            warn,       // Midi
            periwinkle, // SoundFont
            copper,     // Vst3
            copper,     // VstPreset
            muted,      // Generic
        ];

        Self {
            is_rgb: true,
            backdrop_scrim: Color::Rgb(8, 10, 14),
            list_bg: Color::Rgb(24, 27, 34),
            side_bg: Color::Rgb(19, 22, 28),
            text: Color::Rgb(232, 236, 244),
            side_text: Color::Rgb(226, 230, 240),
            muted,
            side_muted: Color::Rgb(132, 142, 160),
            modal_border: accent,
            modal_title: accent,
            pane_divider: Color::Rgb(84, 92, 108),
            focused_divider: accent,
            focused_header_bg: Color::Rgb(30, 48, 56),
            focused_header_fg: accent,
            unfocused_header_fg: muted,
            toolbar_btn_bg: Color::Rgb(34, 38, 48),
            toolbar_btn_fg: Color::Rgb(232, 236, 244),
            toolbar_btn_hover_bg: Color::Rgb(34, 58, 68),
            toolbar_btn_hover_fg: accent,
            toolbar_btn_disabled_fg: Color::Rgb(116, 124, 140),
            breadcrumb_parent: Color::Rgb(146, 156, 174),
            breadcrumb_sep: Color::Rgb(106, 114, 130),
            breadcrumb_active: Color::Rgb(240, 244, 250),
            breadcrumb_hover_fg: accent,
            input_bg: Color::Rgb(15, 17, 22),
            input_text: Color::Rgb(240, 244, 250),
            input_prompt: accent,
            input_placeholder: Color::Rgb(126, 136, 154),
            input_border_active: accent,
            input_border_inactive: Color::Rgb(84, 92, 108),
            input_selection_bg: Color::Rgb(46, 74, 96),
            input_selection_fg: Color::Rgb(244, 248, 255),
            input_caret_bg: Color::Rgb(240, 244, 250),
            input_caret_fg: Color::Rgb(15, 17, 22),
            cta_bg: accent,
            cta_fg: Color::Rgb(16, 20, 26),
            cta_warn_bg: warn,
            cta_warn_fg: Color::Rgb(18, 16, 10),
            cta_disabled_bg: Color::Rgb(38, 42, 52),
            cta_disabled_fg: Color::Rgb(136, 144, 160),
            cancel_bg: Color::Rgb(38, 42, 52),
            cancel_fg: Color::Rgb(232, 236, 244),
            selected_bg: Color::Rgb(40, 62, 78),
            selected_fg: Color::Rgb(244, 248, 255),
            selected_muted: Color::Rgb(176, 192, 210),
            unfocused_selected_bg: Color::Rgb(38, 43, 54),
            unfocused_selected_fg: Color::Rgb(232, 236, 244),
            hover_bg: Color::Rgb(31, 38, 48),
            hover_fg: Color::Rgb(236, 240, 248),
            marked_bg: Color::Rgb(46, 44, 34),
            marked_fg: Color::Rgb(242, 244, 248),
            marked_glyph: warn,
            marked_glyph_on_selected: warn,
            preview_active_bg: Color::Rgb(30, 48, 38),
            preview_active_fg: Color::Rgb(238, 248, 242),
            preview_active_glyph: ok,
            waveform_fg: ok,
            waveform_active_fg: accent,
            waveform_peak_fg: warn,
            waveform_playhead: Color::Rgb(245, 248, 255),
            set_badge_bg: accent,
            set_badge_fg: Color::Rgb(16, 20, 26),
            set_badge_selected_bg: accent,
            set_badge_selected_fg: Color::Rgb(16, 20, 26),
            set_name_fg: accent,
            non_matching_fg: Color::Rgb(126, 134, 150),
            match_highlight_list: warn,
            match_highlight_selected: warn,
            error_bg: Color::Rgb(56, 28, 32),
            error_fg: error,
            warn_bg: Color::Rgb(52, 44, 24),
            warn_fg: warn,
            badges_on_list: badges,
            badges_on_selected: badges,
            badges_on_hover: badges,
        }
    }
}

/// Complete configuration passed when opening a file explorer modal.
pub struct ExplorerConfig {
    /// Title drawn in the modal header (e.g. `"Open Rustel Set"`).
    pub title: String,
    /// Primary verb used on the CTA button (e.g. `"Open Set"`, `"Import"`, `"Save"`).
    pub primary_verb: String,
    /// Mode controlling `Enter`/double-click behavior and extra bars.
    pub mode: ExplorerMode,
    /// Starting directory.
    pub initial_dir: PathBuf,
    /// Optional entry path to pre-highlight once `initial_dir` loads.
    pub initial_highlight: Option<PathBuf>,
    /// File/folder filter policy.
    pub filter: EntryFilter,
    /// Optional app-specific sidebar places (placed at top of Sidebar).
    pub app_places: Option<Arc<dyn PlaceProvider>>,
    /// Include OS sidebar places (Quick Access / Finder Favorites / GTK / KDE / Drives).
    pub include_os_places: bool,
    /// Open-closed preview provider registry.
    pub previews: Arc<PreviewRegistry>,
    /// Whether the Path Bar also accepts raw URLs or `github:user/repo` specs
    /// (used for Sample Sources where a user can type a URL or browse a folder).
    pub allow_raw_spec: bool,
    /// Optional raw spec prefilled in the Path Bar when editing an existing URL/source.
    pub initial_raw_spec: Option<String>,
    /// Optional subtitle hint shown in the footer when idle.
    pub hint: Option<String>,
    /// Directory listing entry cap (default `5_000`).
    pub max_dir_entries: usize,
    /// Maximum preview bytes read from disk (default `65_536`).
    pub preview_max_bytes: usize,
    /// Active theme-adapted palette.
    pub palette: ExplorerPalette,
    /// When `true` (default), draw Unicode borders, arrows, waveform blocks, and icons.
    /// Set to `false` on legacy consoles (such as Windows `conhost.exe`) to render
    /// pure 7-bit ASCII chrome with zero missing-glyph tofu boxes.
    pub unicode_symbols: bool,
}

impl ExplorerConfig {
    pub fn new(
        title: impl Into<String>,
        primary_verb: impl Into<String>,
        mode: ExplorerMode,
        initial_dir: PathBuf,
    ) -> Self {
        Self {
            title: title.into(),
            primary_verb: primary_verb.into(),
            mode,
            initial_dir,
            initial_highlight: None,
            filter: EntryFilter::default(),
            app_places: None,
            include_os_places: true,
            previews: Arc::new(PreviewRegistry::with_builtins()),
            allow_raw_spec: false,
            initial_raw_spec: None,
            hint: None,
            max_dir_entries: 5_000,
            preview_max_bytes: 64 * 1024,
            palette: ExplorerPalette::default(),
            unicode_symbols: true,
        }
    }
}
