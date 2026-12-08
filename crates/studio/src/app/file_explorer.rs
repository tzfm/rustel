//! Centered modal File Explorer integration in [`App`].
//!
//! Guarantees:
//! - Strict exclusive input capture while open (`F1`..`F12`, score evaluation,
//!   transport, Vim bindings, live keys, and mouse events never leak to Studio
//!   behind the modal).
//! - Manual-only audio audition (`Space` or `[ ▶ Play (Space) ]` click) routed
//!   through `StudioWorker::try_audition_file`, stopped on cursor move or close.
//! - Hardware mouse Back / Forward side-button support (Logitech G203 /
//!   XButton1/2 / SGR 128/129) alongside full GUI mouse & Neovim keyboard UX.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crossterm::event::{Event, KeyModifiers};
use ratatui::layout::Rect;
use rustel_file_explorer::{
    EntryFilter, ExplorerConfig, ExplorerInput, ExplorerMode, ExplorerMouseButton,
    ExplorerMouseEvent, ExplorerMouseKind, ExplorerOutcome, ExplorerPointerShape, ExplorerState,
    ExtensionOption, FilterPolicy,
};
use rustel_transpiler::Language;

use super::pointer_shape::{SHAPE_DEFAULT, SHAPE_GRABBING, SHAPE_POINTER, SHAPE_TEXT};
use super::*;
use crate::explorer::{StudioPlaceProvider, palette_from_theme, studio_preview_registry};

/// What Studio action owns the currently open File Explorer modal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ExplorerPurpose {
    OpenSet,
    OpenScore,
    SaveScoreAs,
    ImportSample,
    ImportMidi,
    ImportStrudel,
    SetsFolder,
    RecordingsFolder,
    LocalSampleFolder,
    AddSampleSource,
    EditSampleSource(usize),
    VimMappingsPath,
    #[cfg(feature = "vst")]
    AddVstFolder,
    #[cfg(feature = "vst")]
    AddPresetFolder,
}

impl ExplorerPurpose {
    pub(super) fn from_set_prompt(prompt: SetPrompt) -> Option<Self> {
        match prompt {
            SetPrompt::OpenSet => Some(Self::OpenSet),
            SetPrompt::ImportMidi => Some(Self::ImportMidi),
            SetPrompt::ImportStrudel => Some(Self::ImportStrudel),
            SetPrompt::SetsFolder => Some(Self::SetsFolder),
            SetPrompt::RecordingsFolder => Some(Self::RecordingsFolder),
            SetPrompt::LocalSampleFolder => Some(Self::LocalSampleFolder),
            SetPrompt::AddSampleSource => Some(Self::AddSampleSource),
            SetPrompt::EditSampleSource(at) => Some(Self::EditSampleSource(at)),
            SetPrompt::VimMappingsPath => Some(Self::VimMappingsPath),
            #[cfg(feature = "vst")]
            SetPrompt::AddVstFolder => Some(Self::AddVstFolder),
            #[cfg(feature = "vst")]
            SetPrompt::AddPresetFolder => Some(Self::AddPresetFolder),
            SetPrompt::OpenRecent
            | SetPrompt::RenameSet
            | SetPrompt::EditSource
            | SetPrompt::RenameBank
            | SetPrompt::RenameSample
            | SetPrompt::RenameSession
            | SetPrompt::PickBankToRename => None,
        }
    }

    fn over_settings(self) -> bool {
        let base = matches!(
            self,
            Self::SetsFolder
                | Self::RecordingsFolder
                | Self::LocalSampleFolder
                | Self::AddSampleSource
                | Self::EditSampleSource(_)
                | Self::VimMappingsPath
        );
        #[cfg(feature = "vst")]
        let base = base || matches!(self, Self::AddVstFolder | Self::AddPresetFolder);
        base
    }

    fn includes_vst_places(self) -> bool {
        #[cfg(feature = "vst")]
        {
            matches!(self, Self::AddVstFolder | Self::AddPresetFolder)
        }
        #[cfg(not(feature = "vst"))]
        {
            let _ = self;
            false
        }
    }
}

/// Theme fingerprint used to avoid recomputing the contrast-adapted explorer
/// palette every frame unless the active theme actually changed.
#[derive(Clone, Eq, PartialEq)]
struct PaletteCacheKey {
    name: String,
    background: ratatui::style::Color,
    surface: ratatui::style::Color,
    overlay: ratatui::style::Color,
    foreground: ratatui::style::Color,
    accent: ratatui::style::Color,
    selection: ratatui::style::Color,
    ok: ratatui::style::Color,
    warn: ratatui::style::Color,
    error: ratatui::style::Color,
}

impl PaletteCacheKey {
    fn from_theme(theme: &crate::theme::Theme) -> Self {
        Self {
            name: theme.name.clone(),
            background: theme.background,
            surface: theme.surface,
            overlay: theme.overlay,
            foreground: theme.foreground,
            accent: theme.accent,
            selection: theme.selection,
            ok: theme.ok,
            warn: theme.warn,
            error: theme.error,
        }
    }
}

/// Active modal File Explorer state owned by [`App`].
pub(super) struct ActiveFileExplorer {
    pub(super) purpose: ExplorerPurpose,
    pub(super) state: ExplorerState,
    pub(super) return_focus: Focus,
    palette_key: PaletteCacheKey,
    #[cfg(windows)]
    xbutton_back_down: bool,
    #[cfg(windows)]
    xbutton_fwd_down: bool,
    #[cfg(windows)]
    native_mouse_nav_seen: bool,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn score_extensions() -> Vec<String> {
    vec![
        "strudel".into(),
        "tidal".into(),
        "mondo".into(),
        "mini".into(),
        "scd".into(),
        "csd".into(),
        "js".into(),
    ]
}

fn audio_extensions() -> Vec<String> {
    vec![
        "wav".into(),
        "mp3".into(),
        "ogg".into(),
        "oga".into(),
        "mp4".into(),
        "m4a".into(),
        "m4v".into(),
        "mov".into(),
        "mkv".into(),
        "webm".into(),
        "flac".into(),
        "aif".into(),
        "aiff".into(),
        "opus".into(),
    ]
}

fn save_as_extension_options() -> Vec<ExtensionOption> {
    vec![
        ExtensionOption::new(".strudel", "Strudel (.strudel)"),
        ExtensionOption::new(".tidal", "Tidal (.tidal)"),
        ExtensionOption::new(".mondo", "Mondo (.mondo)"),
        ExtensionOption::new(".mini", "Mini (.mini)"),
        ExtensionOption::new(".scd", "SuperCollider (.scd)"),
    ]
}

fn extension_index_for_language(lang: Language) -> usize {
    match lang {
        Language::Strudel => 0,
        Language::Tidal => 1,
        Language::Mondo => 2,
        Language::Mini => 3,
        #[cfg(feature = "supercollider")]
        Language::SuperCollider => 4,
    }
}

fn folders_only_filter(label: &str) -> EntryFilter {
    EntryFilter {
        predicate: Some(Arc::new(|e| {
            e.is_dir()
                && !e
                    .path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("vst3"))
        })),
        label: Some(label.into()),
        policy: FilterPolicy::Dim,
        locked: true,
        dirs_selectable: true,
        ..EntryFilter::default()
    }
}

impl App {
    pub(super) fn open_score_explorer(&mut self) {
        self.open_file_explorer(ExplorerPurpose::OpenScore);
    }

    pub(super) fn open_save_score_as_explorer(&mut self) {
        self.open_file_explorer(ExplorerPurpose::SaveScoreAs);
    }

    pub(super) fn open_import_sample_explorer(&mut self) {
        self.open_file_explorer(ExplorerPurpose::ImportSample);
    }

    /// Open the centered 3-pane modal File Explorer for `purpose`.
    pub(super) fn open_file_explorer(&mut self, purpose: ExplorerPurpose) {
        // Stand down every competing modal, piano, slider, Vim prefix, or preview audio
        // so opening the centered File Explorer leaves zero stale background state.
        if let Some(panel) = self.set_panel.as_mut() {
            panel.search = None;
            panel.vim_insert = false;
            panel.refilter();
        }
        self.help = None;
        self.close_piano_mode();
        self.armed_slider = None;
        self.slider_precision = None;
        self.smart_action = None;
        self.quit_armed = false;
        self.pointer = None;
        self.score_held_keys.clear();
        let _ = super::vim::interrupt(self);
        self.worker.try_stop_audition();
        crate::terminal::clear_mouse_nav();

        let return_focus = if purpose.over_settings() && self.settings_sheet.is_some() {
            Focus::Panel(PanelKind::Settings)
        } else if let Some(existing) = self.file_explorer.as_ref() {
            existing.return_focus
        } else {
            self.focus
        };

        if purpose.over_settings() && self.settings_sheet.is_some() {
            self.dismiss_dialogs_except(&[PanelKind::Set, PanelKind::Settings]);
        } else {
            self.dismiss_dialogs(Some(PanelKind::Set));
        }
        self.set_prompt = None;
        self.menu = None;

        let sets_root = self.sets_root();
        let recordings_dir = self.recordings_directory();
        let current_set = self.scenes.directory().to_path_buf();
        let local_sample_root = self.prefs.local_sample_root.as_deref().map(PathBuf::from);
        let sample_folders: Vec<PathBuf> = self
            .prefs
            .sample_sources
            .iter()
            .map(|s| PathBuf::from(&s.spec))
            .filter(|p| p.is_dir())
            .collect();
        let recent_sets: Vec<PathBuf> = self
            .prefs
            .recent_sets
            .iter()
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_dir())
            .collect();
        #[cfg(feature = "vst")]
        let vst_folders: Vec<PathBuf> = self
            .prefs
            .vst_folders
            .iter()
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .collect();
        #[cfg(not(feature = "vst"))]
        let vst_folders: Vec<PathBuf> = Vec::new();

        let places = Arc::new(StudioPlaceProvider::build(
            &current_set,
            &sets_root,
            &recordings_dir,
            local_sample_root.as_deref(),
            &sample_folders,
            &recent_sets,
            &vst_folders,
            purpose.includes_vst_places(),
        ));

        let existing_dir = |preferred: PathBuf| -> PathBuf {
            if preferred.is_dir() {
                preferred
            } else if sets_root.is_dir() {
                sets_root.clone()
            } else {
                std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
            }
        };

        let mut config = match purpose {
            ExplorerPurpose::OpenSet => {
                let mut exts = score_extensions();
                exts.push("json".into());
                let mut cfg = ExplorerConfig::new(
                    "Open Rustel Set",
                    "Open Set",
                    ExplorerMode::OpenSet,
                    existing_dir(sets_root.clone()),
                );
                cfg.filter = EntryFilter {
                    extensions: exts,
                    label: Some("Sets & Scores".into()),
                    policy: FilterPolicy::Dim,
                    locked: false,
                    dirs_selectable: true,
                    ..EntryFilter::default()
                };
                cfg.hint = Some(
                    "Enter opens Set · l/→ browses inside · / filter · Ctrl+L path · Esc closes"
                        .into(),
                );
                cfg
            }
            ExplorerPurpose::OpenScore => {
                let mut cfg = ExplorerConfig::new(
                    "Open Score",
                    "Open Score",
                    ExplorerMode::OpenFile,
                    existing_dir(current_set.clone()),
                );
                cfg.filter = EntryFilter {
                    extensions: score_extensions(),
                    label: Some("Scores".into()),
                    policy: FilterPolicy::Dim,
                    locked: false,
                    ..EntryFilter::default()
                };
                cfg.hint = Some("Enter opens score as tab · / filter · Esc closes".into());
                cfg
            }
            ExplorerPurpose::SaveScoreAs => {
                let current_scene = self.scenes.current();
                let default_name = current_scene.name();
                let selected_extension = extension_index_for_language(current_scene.language());
                let mut cfg = ExplorerConfig::new(
                    "Save Score As",
                    "Save",
                    ExplorerMode::SaveAs {
                        default_name,
                        extensions: save_as_extension_options(),
                        selected_extension,
                        confirm_overwrite: true,
                    },
                    existing_dir(current_set.clone()),
                );
                cfg.filter = EntryFilter {
                    extensions: score_extensions(),
                    label: Some("Scores".into()),
                    policy: FilterPolicy::Dim,
                    locked: false,
                    ..EntryFilter::default()
                };
                cfg.hint = Some(
                    "Type filename · F4 format · Tab panes · Ctrl+N folder · Enter saves · ? keys"
                        .into(),
                );
                cfg
            }
            ExplorerPurpose::ImportSample => {
                let start = local_sample_root
                    .clone()
                    .or_else(|| sample_folders.first().cloned())
                    .unwrap_or_else(|| sets_root.clone());
                let mut cfg = ExplorerConfig::new(
                    "Import Sample or Folder",
                    "Import",
                    ExplorerMode::ImportSample,
                    existing_dir(start),
                );
                cfg.filter = EntryFilter {
                    extensions: audio_extensions(),
                    label: Some("Audio & Folders".into()),
                    policy: FilterPolicy::Dim,
                    locked: false,
                    dirs_selectable: true,
                    ..EntryFilter::default()
                };
                cfg.hint = Some(
                    "Space previews audio · m marks · Ctrl+Enter/o imports folder · Esc closes"
                        .into(),
                );
                cfg
            }
            ExplorerPurpose::ImportMidi => {
                let mut cfg = ExplorerConfig::new(
                    "Import MIDI File",
                    "Import MIDI",
                    ExplorerMode::OpenFile,
                    existing_dir(sets_root.clone()),
                );
                cfg.filter = EntryFilter {
                    extensions: vec!["mid".into(), "midi".into()],
                    label: Some("MIDI (.mid)".into()),
                    policy: FilterPolicy::Dim,
                    locked: false,
                    ..EntryFilter::default()
                };
                cfg.hint = Some("Enter imports MIDI as new .strudel scene · Esc closes".into());
                cfg
            }
            ExplorerPurpose::ImportStrudel => {
                let mut cfg = ExplorerConfig::new(
                    "Import Strudel Patterns",
                    "Import Patterns",
                    ExplorerMode::OpenFile,
                    existing_dir(sets_root.clone()),
                );
                cfg.filter = EntryFilter {
                    extensions: vec!["json".into()],
                    label: Some("Strudel JSON".into()),
                    policy: FilterPolicy::Dim,
                    locked: false,
                    ..EntryFilter::default()
                };
                cfg.hint = Some("Enter adds patterns into this Set · Esc closes".into());
                cfg
            }
            ExplorerPurpose::SetsFolder => {
                let mut cfg = ExplorerConfig::new(
                    "Choose Sets Folder",
                    "Use Folder",
                    ExplorerMode::SelectFolder,
                    existing_dir(sets_root.clone()),
                );
                cfg.filter = folders_only_filter("Folders");
                cfg.hint = Some(
                    "Enter enters folder · Ctrl+Enter / o / button selects folder · Esc closes"
                        .into(),
                );
                cfg
            }
            ExplorerPurpose::RecordingsFolder => {
                let mut cfg = ExplorerConfig::new(
                    "Choose Recordings Folder",
                    "Use Folder",
                    ExplorerMode::SelectFolder,
                    existing_dir(recordings_dir.clone()),
                );
                cfg.filter = folders_only_filter("Folders");
                cfg
            }
            ExplorerPurpose::LocalSampleFolder => {
                let start = local_sample_root
                    .clone()
                    .unwrap_or_else(|| sets_root.clone());
                let mut cfg = ExplorerConfig::new(
                    "Choose Local Samples Folder",
                    "Use Folder",
                    ExplorerMode::SelectFolder,
                    existing_dir(start),
                );
                cfg.filter = folders_only_filter("Folders");
                cfg
            }
            ExplorerPurpose::AddSampleSource => {
                let start = local_sample_root
                    .clone()
                    .or_else(|| sample_folders.first().cloned())
                    .unwrap_or_else(|| sets_root.clone());
                let mut cfg = ExplorerConfig::new(
                    "Import Sample Source",
                    "Import",
                    ExplorerMode::ImportSample,
                    existing_dir(start),
                );
                cfg.filter = EntryFilter {
                    extensions: audio_extensions(),
                    label: Some("Audio & Folders".into()),
                    policy: FilterPolicy::Dim,
                    locked: false,
                    dirs_selectable: true,
                    ..EntryFilter::default()
                };
                cfg.allow_raw_spec = true;
                cfg.hint = Some(
                    "Browse folders, preview with Space, or press Ctrl+L for URL / github:user/repo"
                        .into(),
                );
                cfg
            }
            ExplorerPurpose::EditSampleSource(at) => {
                let existing_spec = self
                    .prefs
                    .sample_sources
                    .get(at)
                    .map(|s| s.spec.clone())
                    .unwrap_or_default();
                let existing_path = PathBuf::from(&existing_spec);
                let start = if existing_path.is_dir() {
                    existing_path.clone()
                } else {
                    existing_dir(sets_root.clone())
                };
                let mut cfg = ExplorerConfig::new(
                    "Edit Sample Source",
                    "Save Source",
                    ExplorerMode::ImportSample,
                    start,
                );
                cfg.filter = EntryFilter {
                    extensions: audio_extensions(),
                    label: Some("Audio & Folders".into()),
                    policy: FilterPolicy::Dim,
                    locked: false,
                    dirs_selectable: true,
                    ..EntryFilter::default()
                };
                cfg.allow_raw_spec = true;
                if !existing_spec.is_empty() {
                    cfg.initial_raw_spec = Some(existing_spec);
                }
                cfg
            }
            ExplorerPurpose::VimMappingsPath => {
                let current_path = self.prefs.vim_mappings_path.as_deref().map(PathBuf::from);
                let start = current_path
                    .as_ref()
                    .and_then(|p| p.parent().map(Path::to_path_buf))
                    .filter(|p| p.is_dir())
                    .unwrap_or_else(|| existing_dir(sets_root.clone()));
                let mut cfg = ExplorerConfig::new(
                    "Choose Vim Mappings File",
                    "Use File",
                    ExplorerMode::OpenFile,
                    start,
                );
                cfg.initial_highlight = current_path;
                // Vimrc files are often extensionless (`vimrc`, `.vimrc`, `custom-vimrc`)
                // or `.vim` / `.json`, so allow selecting any file.
                cfg.filter = EntryFilter {
                    label: Some("All Files".into()),
                    policy: FilterPolicy::Dim,
                    locked: false,
                    ..EntryFilter::default()
                };
                cfg
            }
            #[cfg(feature = "vst")]
            ExplorerPurpose::AddVstFolder => {
                let mut cfg = ExplorerConfig::new(
                    "Add VST3 Plugin Folder",
                    "Add Folder",
                    ExplorerMode::SelectFolder,
                    existing_dir(
                        vst_folders
                            .first()
                            .cloned()
                            .unwrap_or_else(|| sets_root.clone()),
                    ),
                );
                cfg.filter = folders_only_filter("Folders");
                cfg
            }
            #[cfg(feature = "vst")]
            ExplorerPurpose::AddPresetFolder => {
                let mut cfg = ExplorerConfig::new(
                    "Add VST3 Preset Folder",
                    "Add Folder",
                    ExplorerMode::SelectFolder,
                    existing_dir(sets_root.clone()),
                );
                cfg.filter = folders_only_filter("Folders");
                cfg
            }
        };

        config.app_places = Some(places);
        config.include_os_places = true;
        config.palette = palette_from_theme(&self.theme);
        config.unicode_symbols = crate::terminal::symbols_enabled() && self.features.symbols;
        config.previews = studio_preview_registry(&self.theme);

        let status = match purpose {
            ExplorerPurpose::OpenSet => {
                "file explorer: open set · Enter opens Set · l/→ enters folder · / filter · Esc closes"
            }
            ExplorerPurpose::OpenScore => {
                "file explorer: open score · Enter opens as tab · / filter · Esc closes"
            }
            ExplorerPurpose::SaveScoreAs => {
                "file explorer: save score as · type name · Enter saves · Esc closes"
            }
            ExplorerPurpose::ImportSample => {
                "file explorer: import sample or folder · Space previews · m marks · Esc closes"
            }
            ExplorerPurpose::ImportMidi => {
                "file explorer: import MIDI · Enter imports as scene · Esc closes"
            }
            ExplorerPurpose::ImportStrudel => {
                "file explorer: import Strudel patterns · Enter imports · Esc closes"
            }
            ExplorerPurpose::SetsFolder => "file explorer: choose sets folder · Esc closes",
            ExplorerPurpose::RecordingsFolder => {
                "file explorer: choose recordings folder · Esc closes"
            }
            ExplorerPurpose::LocalSampleFolder => {
                "local samples folder · file explorer · Esc closes"
            }
            ExplorerPurpose::AddSampleSource => {
                "file explorer: import samples (folder, file, or Ctrl+L for URL) · Esc closes"
            }
            ExplorerPurpose::EditSampleSource(_) => {
                "file explorer: edit sample source · Esc closes"
            }
            ExplorerPurpose::VimMappingsPath => {
                "file explorer: choose Vim mappings file · Esc closes"
            }
            #[cfg(feature = "vst")]
            ExplorerPurpose::AddVstFolder => "file explorer: add VST3 plugin folder · Esc closes",
            #[cfg(feature = "vst")]
            ExplorerPurpose::AddPresetFolder => {
                "file explorer: add VST3 preset folder · Esc closes"
            }
        };

        #[cfg(windows)]
        let (init_back_down, init_fwd_down) = if self.poll_os_mouse_nav {
            windows_xbutton_state()
        } else {
            (false, false)
        };

        self.file_explorer = Some(ActiveFileExplorer {
            purpose,
            state: ExplorerState::open(config),
            return_focus,
            palette_key: PaletteCacheKey::from_theme(&self.theme),
            #[cfg(windows)]
            xbutton_back_down: init_back_down,
            #[cfg(windows)]
            xbutton_fwd_down: init_fwd_down,
            #[cfg(windows)]
            native_mouse_nav_seen: false,
        });
        self.status = status.into();
        self.dirty_frame = true;
    }

    /// Close the modal File Explorer, stop any preview audio, and restore focus.
    pub(super) fn close_file_explorer(&mut self, cancelled: bool) {
        let Some(closed) = self.file_explorer.take() else {
            return;
        };
        self.worker.try_stop_audition();
        crate::terminal::clear_mouse_nav();
        self.focus = closed.return_focus;
        if let Focus::Panel(kind) = closed.return_focus {
            self.raise(kind);
        }
        self.settle_focus();
        if cancelled {
            self.status = match closed.purpose {
                ExplorerPurpose::ImportSample
                | ExplorerPurpose::ImportMidi
                | ExplorerPurpose::ImportStrudel
                | ExplorerPurpose::AddSampleSource
                | ExplorerPurpose::EditSampleSource(_) => "import cancelled",
                ExplorerPurpose::SaveScoreAs => "save cancelled",
                _ => "file explorer closed",
            }
            .into();
        }
        self.dirty_frame = true;
    }

    /// Report an inline error onto whichever modal/prompt is currently open.
    pub(super) fn report_dialog_error(&mut self, message: String) {
        if let Some(explorer) = self.file_explorer.as_mut() {
            explorer.state.set_error(message);
            self.dirty_frame = true;
        } else if let Some((_, picker)) = self.set_prompt.as_mut() {
            picker.error = Some(message);
            self.dirty_frame = true;
        }
    }

    pub(super) fn file_explorer_open(&self) -> bool {
        self.file_explorer.is_some()
    }

    #[cfg(test)]
    pub(super) fn settle_file_explorer(&mut self) {
        for _ in 0..200 {
            self.pump_file_explorer();
            let loading = self
                .file_explorer
                .as_ref()
                .is_some_and(|e| e.state.dir_loading());
            if !loading {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub(super) fn file_explorer_text_focused(&self) -> bool {
        self.file_explorer
            .as_ref()
            .is_some_and(|e| e.state.is_text_input_focused())
    }

    pub(super) fn file_explorer_modal_rect(&self) -> Option<Rect> {
        self.file_explorer
            .as_ref()
            .map(|e| rustel_file_explorer::layout::compute(self.frame, &e.state).modal)
    }

    pub(super) fn file_explorer_pointer_shape(&self, x: u16, y: u16) -> Option<&'static str> {
        let explorer = self.file_explorer.as_ref()?;
        Some(match explorer.state.pointer_shape_at(self.frame, x, y) {
            ExplorerPointerShape::Default => SHAPE_DEFAULT,
            ExplorerPointerShape::Pointer => SHAPE_POINTER,
            ExplorerPointerShape::Text => SHAPE_TEXT,
            ExplorerPointerShape::Grabbing => SHAPE_GRABBING,
        })
    }

    /// Exclusive top-priority event interception for the centered modal File Explorer.
    ///
    /// Returns `Ok(true)` when the event was consumed (ALL `Key`, `Mouse`, and
    /// `Paste` events while open). Only `Resize`, `FocusLost`, and `FocusGained`
    /// pass through so Studio tracks terminal geometry and focus cleanly.
    pub(super) fn file_explorer_event(&mut self, event: &Event) -> Result<bool, RuntimeError> {
        match event {
            Event::FocusLost => {
                self.terminal_focused = false;
                if let Some(explorer) = self.file_explorer.as_mut() {
                    let _ =
                        explorer
                            .state
                            .handle_input(ExplorerInput::FocusLost, self.frame, now_ms());
                    self.dirty_frame = true;
                }
                return Ok(false);
            }
            Event::FocusGained => {
                self.terminal_focused = true;
                #[cfg(windows)]
                if self.poll_os_mouse_nav
                    && let Some(explorer) = self.file_explorer.as_mut()
                {
                    let (back_down, fwd_down) = windows_xbutton_state();
                    explorer.xbutton_back_down = back_down;
                    explorer.xbutton_fwd_down = fwd_down;
                }
                if let Some(explorer) = self.file_explorer.as_mut() {
                    let _ = explorer.state.handle_input(
                        ExplorerInput::FocusGained,
                        self.frame,
                        now_ms(),
                    );
                    self.dirty_frame = true;
                }
                return Ok(false);
            }
            Event::Resize(_, _) => return Ok(false),
            _ => {}
        }

        if self.file_explorer.is_none() {
            crate::terminal::clear_mouse_nav();
            return Ok(false);
        }

        // Handle desktop clipboard shortcuts (`Ctrl+C`/`Ctrl+X`/`Ctrl+V`) inside
        // the modal so focused text fields and pasted paths work identically in
        // terminals that forward Ctrl+C/X/V as key events.
        if let Event::Key(key) | Event::KeyWithText { key, .. } = event
            && key.kind == crossterm::event::KeyEventKind::Press
            && (key.modifiers == KeyModifiers::CONTROL || key.modifiers == KeyModifiers::SUPER)
            && let crossterm::event::KeyCode::Char(c) = key.code
        {
            match c.to_ascii_lowercase() {
                'c' if self.file_explorer_text_focused() => {
                    if let Some(text) = self
                        .file_explorer
                        .as_ref()
                        .and_then(|e| e.state.copy_active_text())
                    {
                        let _ = self.clipboard.set_text(text);
                        self.dirty_frame = true;
                        return Ok(true);
                    }
                }
                'x' if self.file_explorer_text_focused() => {
                    if let Some(text) = self
                        .file_explorer
                        .as_mut()
                        .and_then(|e| e.state.cut_active_text())
                    {
                        let _ = self.clipboard.set_text(text);
                        self.dirty_frame = true;
                        return Ok(true);
                    }
                }
                'v' => {
                    if let Ok(text) = self.clipboard.get_text()
                        && !text.is_empty()
                    {
                        let outcome = if let Some(explorer) = self.file_explorer.as_mut() {
                            explorer.state.handle_input(
                                ExplorerInput::Paste(text),
                                self.frame,
                                now_ms(),
                            )
                        } else {
                            return Ok(false);
                        };
                        self.handle_explorer_outcome(outcome);
                        return Ok(true);
                    }
                }
                _ => {}
            }
        }

        let input = match event {
            Event::Key(key) => ExplorerInput::Key(*key),
            Event::KeyWithText { key, .. } => ExplorerInput::Key(*key),
            Event::Mouse(mouse) => ExplorerInput::Mouse(ExplorerMouseEvent::from(*mouse)),
            Event::Paste(text) => ExplorerInput::Paste(text.clone()),
            Event::FocusLost | Event::FocusGained | Event::Resize(_, _) => unreachable!(),
        };

        let outcome = if let Some(explorer) = self.file_explorer.as_mut() {
            explorer.state.handle_input(input, self.frame, now_ms())
        } else {
            return Ok(false);
        };
        self.handle_explorer_outcome(outcome);
        Ok(true)
    }

    /// Poll background worker completions and hardware mouse Back/Forward buttons.
    pub(super) fn pump_file_explorer(&mut self) {
        if self.file_explorer.is_none() {
            crate::terminal::clear_mouse_nav();
            return;
        }
        if let Some(explorer) = self.file_explorer.as_mut()
            && explorer.state.poll()
        {
            self.dirty_frame = true;
        }

        // Drain hardware mouse nav side buttons decoded by terminal input or test harness.
        while let Some(forward) = crate::terminal::take_mouse_nav() {
            #[cfg(windows)]
            if let Some(explorer) = self.file_explorer.as_mut() {
                explorer.native_mouse_nav_seen = true;
                if forward {
                    explorer.xbutton_fwd_down = true;
                } else {
                    explorer.xbutton_back_down = true;
                }
            }
            self.deliver_explorer_mouse_nav(forward);
        }

        // Windows focus-gated XButton1/XButton2 fallback for ConPTY/Windows Terminal
        // where ConPTY strips mouse side buttons before console input arrives.
        // Skipped once native terminal mouse-nav input has been observed to prevent double-firing.
        #[cfg(windows)]
        if self.poll_os_mouse_nav
            && self.terminal_focused
            && self
                .file_explorer
                .as_ref()
                .is_some_and(|e| !e.native_mouse_nav_seen)
        {
            self.poll_windows_mouse_nav_buttons();
        }
    }

    pub(super) fn deliver_explorer_mouse_nav(&mut self, forward: bool) {
        let Some(explorer) = self.file_explorer.as_mut() else {
            return;
        };
        let btn = if forward {
            ExplorerMouseButton::Forward
        } else {
            ExplorerMouseButton::Back
        };
        let outcome = explorer.state.handle_input(
            ExplorerInput::Mouse(ExplorerMouseEvent {
                kind: ExplorerMouseKind::Down(btn),
                column: 0,
                row: 0,
                modifiers: KeyModifiers::NONE,
            }),
            self.frame,
            now_ms(),
        );
        self.handle_explorer_outcome(outcome);
    }

    #[cfg(windows)]
    fn poll_windows_mouse_nav_buttons(&mut self) {
        let (back_now, fwd_now) = windows_xbutton_state();
        if !windows_console_is_foreground_if_visible() {
            if let Some(explorer) = self.file_explorer.as_mut() {
                explorer.xbutton_back_down = back_now;
                explorer.xbutton_fwd_down = fwd_now;
            }
            return;
        }
        let (back_edge, fwd_edge) = {
            let Some(explorer) = self.file_explorer.as_mut() else {
                return;
            };
            let back_edge = back_now && !explorer.xbutton_back_down;
            let fwd_edge = fwd_now && !explorer.xbutton_fwd_down;
            explorer.xbutton_back_down = back_now;
            explorer.xbutton_fwd_down = fwd_now;
            (back_edge, fwd_edge)
        };
        if back_edge {
            self.deliver_explorer_mouse_nav(false);
        }
        if fwd_edge {
            self.deliver_explorer_mouse_nav(true);
        }
    }

    fn handle_explorer_outcome(&mut self, outcome: ExplorerOutcome) {
        match outcome {
            ExplorerOutcome::None => {}
            ExplorerOutcome::Dirty => {
                self.dirty_frame = true;
            }
            ExplorerOutcome::Dismissed => {
                self.close_file_explorer(true);
            }
            ExplorerOutcome::AuditionToggle(path) => {
                self.worker.try_audition_file(&path, self.preview_gain);
                if let Some(explorer) = self.file_explorer.as_mut() {
                    explorer.state.set_auditioning_path(Some(path));
                }
                self.dirty_frame = true;
            }
            ExplorerOutcome::AuditionStop => {
                self.worker.try_stop_audition();
                if let Some(explorer) = self.file_explorer.as_mut() {
                    explorer.state.set_auditioning_path(None);
                }
                self.dirty_frame = true;
            }
            ExplorerOutcome::Confirmed(paths) => {
                self.worker.try_stop_audition();
                if let Some(explorer) = self.file_explorer.as_mut() {
                    explorer.state.set_auditioning_path(None);
                }
                let Some(purpose) = self.file_explorer.as_ref().map(|e| e.purpose) else {
                    return;
                };
                self.confirm_explorer_paths(purpose, paths);
                self.dirty_frame = true;
            }
            ExplorerOutcome::ConfirmedSubItem { parent, item_path } => {
                self.worker.try_stop_audition();
                if let Some(explorer) = self.file_explorer.as_mut() {
                    explorer.state.set_auditioning_path(None);
                }
                let Some(purpose) = self.file_explorer.as_ref().map(|e| e.purpose) else {
                    return;
                };
                match purpose {
                    ExplorerPurpose::OpenSet => {
                        self.open_set_at(&parent);
                        if item_path.is_file() && Language::of_path(&item_path).is_some() {
                            self.open_dropped_score(&item_path);
                        }
                    }
                    ExplorerPurpose::ImportSample => {
                        self.import_explorer_samples(&[item_path]);
                    }
                    _ => self.confirm_explorer_paths(purpose, vec![item_path]),
                }
                self.dirty_frame = true;
            }
            ExplorerOutcome::ConfirmedRaw(spec) => {
                self.worker.try_stop_audition();
                let Some(purpose) = self.file_explorer.as_ref().map(|e| e.purpose) else {
                    return;
                };
                self.confirm_explorer_raw_spec(purpose, spec);
                self.dirty_frame = true;
            }
        }
    }

    fn confirm_explorer_paths(&mut self, purpose: ExplorerPurpose, paths: Vec<PathBuf>) {
        let Some(first) = paths.first().cloned() else {
            return;
        };
        match purpose {
            ExplorerPurpose::OpenSet => {
                self.open_set_at(&first);
            }
            ExplorerPurpose::OpenScore => {
                if !first.is_file() {
                    self.report_dialog_error(format!("{} is not a file", first.display()));
                    return;
                }
                self.close_file_explorer(false);
                self.open_dropped_score(&first);
            }
            ExplorerPurpose::SaveScoreAs => {
                self.save_current_score_as(&first);
            }
            ExplorerPurpose::ImportSample => {
                self.import_explorer_samples(&paths);
            }
            ExplorerPurpose::ImportMidi => {
                if self.import_dropped_midi(&first) {
                    self.close_file_explorer(false);
                } else {
                    let msg = self.status.clone();
                    self.report_dialog_error(msg);
                }
            }
            ExplorerPurpose::ImportStrudel => {
                self.import_strudel_into_current(&first);
            }
            ExplorerPurpose::SetsFolder => {
                self.choose_sets_folder(&first);
            }
            ExplorerPurpose::RecordingsFolder => {
                self.choose_recordings_folder(&first);
            }
            ExplorerPurpose::LocalSampleFolder => {
                self.choose_local_sample_folder(&first);
            }
            ExplorerPurpose::AddSampleSource => {
                let specs: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
                self.close_file_explorer(false);
                match specs.as_slice() {
                    [only] => self.add_sample_source(only),
                    many => {
                        self.add_sample_sources(many);
                    }
                }
            }
            ExplorerPurpose::EditSampleSource(at) => {
                let spec = super::sample_import::normalized_sample_source(&first.to_string_lossy());
                self.close_file_explorer(false);
                if self.refuse_set_output_source(&spec) {
                    return;
                }
                if self.prefs.edit_folds_sources(at, &spec) {
                    self.status = format!("{spec} overlaps another sample source");
                    return;
                }
                if self.prefs.change_sample_source(at, spec.clone()) {
                    self.save_prefs_soon();
                    self.adopt_global_sources();
                    self.status = format!("sample source changed to {spec}");
                }
            }
            ExplorerPurpose::VimMappingsPath => {
                if first.is_absolute() {
                    self.close_file_explorer(false);
                    self.set_vim_mappings_path(Some(first.to_string_lossy().into_owned()));
                } else {
                    self.report_dialog_error("enter a full file path".into());
                }
            }
            #[cfg(feature = "vst")]
            ExplorerPurpose::AddVstFolder => {
                self.add_vst_folder(&first);
            }
            #[cfg(feature = "vst")]
            ExplorerPurpose::AddPresetFolder => {
                self.add_preset_folder(&first);
            }
        }
    }

    fn confirm_explorer_raw_spec(&mut self, purpose: ExplorerPurpose, spec: String) {
        let spec = spec.trim().to_owned();
        if spec.is_empty() {
            return;
        }
        match purpose {
            ExplorerPurpose::AddSampleSource => {
                self.close_file_explorer(false);
                self.add_sample_source(&spec);
            }
            ExplorerPurpose::EditSampleSource(at) => {
                let spec = super::sample_import::normalized_sample_source(&spec);
                self.close_file_explorer(false);
                if self.refuse_set_output_source(&spec) {
                    return;
                }
                if self.prefs.edit_folds_sources(at, &spec) {
                    self.status = format!("{spec} overlaps another sample source");
                    return;
                }
                if self.prefs.change_sample_source(at, spec.clone()) {
                    self.save_prefs_soon();
                    self.adopt_global_sources();
                    self.status = format!("sample source changed to {spec}");
                }
            }
            _ => {
                self.confirm_explorer_paths(purpose, vec![PathBuf::from(spec)]);
            }
        }
    }

    /// Write the active score to `dest` (`File > Save score as…`).
    fn save_current_score_as(&mut self, dest: &Path) {
        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
            && let Err(err) = std::fs::create_dir_all(parent)
        {
            self.report_dialog_error(format!("cannot create folder: {err}"));
            return;
        }
        let source = self.scenes.current().editor.source();
        if let Err(err) = std::fs::write(dest, source.as_bytes()) {
            self.report_dialog_error(format!("could not save {}: {err}", dest.display()));
            return;
        }
        self.close_file_explorer(false);
        self.remember_status_file(dest.to_path_buf());
        if dest.parent() == Some(self.scenes.directory()) && Language::of_path(dest).is_some() {
            self.open_dropped_score(dest);
        }
        self.refresh_set_panel(Some(dest.to_path_buf()));
        self.status = format!(
            "saved {}",
            status_file_path(dest, self.ui_settings.show_full_paths)
        );
        self.log.push(LogLevel::Info, "file", self.status.clone());
    }

    /// Import one or more audio files (copied into the current set so they play
    /// immediately as `s("<stem>")`) and/or sample folders (registered as global
    /// sample sources).
    fn import_explorer_samples(&mut self, paths: &[PathBuf]) {
        let mut folders: Vec<String> = Vec::new();
        let mut files: Vec<PathBuf> = Vec::new();
        for p in paths {
            if p.is_dir() {
                folders.push(p.display().to_string());
            } else if p.is_file() && rustel_runtime::samples::is_sample_audio(p) {
                files.push(p.clone());
            }
        }
        if folders.is_empty() && files.is_empty() {
            self.report_dialog_error("select an audio file or a sample folder to import".into());
            return;
        }

        let mut copied_names: Vec<String> = Vec::new();
        let set_dir = self.scenes.directory().to_path_buf();
        for src in &files {
            let Some(file_name) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            let dest = unique_sample_dest(&set_dir, &file_name);
            if let Err(err) = std::fs::copy(src, &dest) {
                self.report_dialog_error(format!("could not copy {file_name}: {err}"));
                return;
            }
            let stem = dest
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or(file_name);
            copied_names.push(stem);
        }

        self.close_file_explorer(false);

        if !copied_names.is_empty() {
            self.adopt_set_samples();
            self.refresh_set_panel(None);
        }

        match folders.as_slice() {
            [] => {}
            [only] => self.add_sample_source(only),
            many => {
                self.add_sample_sources(many);
            }
        }

        if !copied_names.is_empty() && folders.is_empty() {
            self.status = if copied_names.len() == 1 {
                format!(
                    "imported {} into {} - play with s(\"{}\")",
                    copied_names[0],
                    self.scenes.name(),
                    copied_names[0]
                )
            } else {
                format!(
                    "imported {} audio file(s) into {}",
                    copied_names.len(),
                    self.scenes.name()
                )
            };
            self.log
                .push(LogLevel::Info, "samples", self.status.clone());
        } else if !copied_names.is_empty() && !folders.is_empty() {
            self.status = format!(
                "imported {} file(s) and {} folder(s)",
                copied_names.len(),
                folders.len()
            );
            self.log
                .push(LogLevel::Info, "samples", self.status.clone());
        }
    }

    /// Paint the centered File Explorer modal over everything else and mask
    /// underlying Kitty/Sixel/Hydra pixel pictures.
    pub(super) fn paint_file_explorer(&mut self, frame: &mut ratatui::Frame<'_>) {
        let Some(explorer) = self.file_explorer.as_mut() else {
            return;
        };
        let current_key = PaletteCacheKey::from_theme(&self.theme);
        if explorer.palette_key != current_key {
            explorer.state.set_palette(palette_from_theme(&self.theme));
            explorer.palette_key = current_key;
        }
        let unicode = crate::terminal::symbols_enabled() && self.features.symbols;
        explorer.state.set_unicode_symbols(unicode);
        let area = frame.area();
        let (modal_rect, cursor) =
            rustel_file_explorer::render(&mut explorer.state, area, frame.buffer_mut());
        crate::graphics::cover_images(modal_rect);
        if let Some((cx, cy)) = cursor {
            frame.set_cursor_position((cx, cy));
        }
    }
}

#[cfg(windows)]
fn windows_xbutton_state() -> (bool, bool) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_BROWSER_BACK, VK_BROWSER_FORWARD, VK_XBUTTON1, VK_XBUTTON2,
    };
    let down = |vk: u16| unsafe { (GetAsyncKeyState(i32::from(vk)) as u16 & 0x8000) != 0 };
    (
        down(VK_XBUTTON1) || down(VK_BROWSER_BACK),
        down(VK_XBUTTON2) || down(VK_BROWSER_FORWARD),
    )
}

/// On classic visible `conhost.exe` consoles (which may not deliver DECSET 1004
/// FocusLost), verify our console window is actually the OS foreground window.
/// On ConPTY/Windows Terminal, `GetConsoleWindow()` is hidden or null and focus
/// is already tracked by `self.terminal_focused`.
#[cfg(windows)]
fn windows_console_is_foreground_if_visible() -> bool {
    use windows_sys::Win32::System::Console::GetConsoleWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GA_ROOTOWNER, GetAncestor, GetForegroundWindow, IsWindowVisible,
    };
    unsafe {
        let console = GetConsoleWindow();
        if console.is_null() || IsWindowVisible(console) == 0 {
            return true;
        }
        let fg = GetForegroundWindow();
        if fg.is_null() {
            return false;
        }
        let console_root = GetAncestor(console, GA_ROOTOWNER);
        let fg_root = GetAncestor(fg, GA_ROOTOWNER);
        fg == console || (!console_root.is_null() && fg_root == console_root)
    }
}

fn unique_sample_dest(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(file_name);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| file_name.to_owned());
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for n in 2..=999 {
        let next = dir.join(format!("{stem}_{n}{ext}"));
        if !next.exists() {
            return next;
        }
    }
    candidate
}
