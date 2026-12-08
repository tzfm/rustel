//! Core interactive state machine for the centered modal File Explorer.
//!
//! Unifies:
//! - Everyday desktop GUI / mouse UX (hover, single-click, double-click, per-pane
//!   scroll wheel, draggable scrollbar, clickable breadcrumbs/sidebar/preview items,
//!   browser Back/Forward side buttons, click-outside dimmed backdrop with drag guard).
//! - Neovim & TUI power-user ergonomics (`j/k/h/l`, `gg`/`G`, `Ctrl+d/u`, `H`/`L`,
//!   `/` fuzzy filter, `Ctrl+l`/`:` path bar with Tab-completion, `m`/`v` multi-select,
//!   `[`/`]` preview scene/sample stepping, layered `Esc`).
//! - Strict manual-only audio audition (`Space` or `[ ▶ Play ]` button — zero auto-play).

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;

use crate::config::{
    ExplorerConfig, ExplorerMode, ExplorerPalette, ExtensionOption, SortColumn, SortDirection,
    SortSpec,
};
use crate::filter::{ConfirmTarget, DirEntry, EntryFilter, fuzzy_match};
use crate::fs_worker::{FsWorker, WorkerEvent, read_directory_bounded};
use crate::input::{
    ExplorerInput, ExplorerMouseButton, ExplorerMouseEvent, ExplorerMouseKind, ExplorerOutcome,
    ExplorerPointerShape,
};
use crate::layout::{self, ExplorerLayout, HitTarget};
use crate::places::{DiscoveredPlaces, PlaceSection, expand_tilde, home_dir};
use crate::preview::{PreviewDocument, PreviewRegistry};
use crate::text_input::TextInput;

const DOUBLE_CLICK_MS: u64 = 450;
const WHEEL_LINES: usize = 3;
const MAX_HISTORY: usize = 64;

/// Active pane when in [`ExplorerFocus::Navigation`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Pane {
    Sidebar,
    List,
    Preview,
}

/// Active text field when in [`ExplorerFocus::TextEdit`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextField {
    Filter,
    PathBar,
    Filename,
}

/// Explicit sub-focus state — eliminates hidden Vim mode traps.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExplorerFocus {
    Navigation(Pane),
    TextEdit(TextField),
}

/// Pending multi-key chord prefix (`g…` or `Ctrl+w …`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PendingPrefix {
    None,
    G,
    CtrlW,
}

/// Inline modal sub-dialogs (peeled first by `Esc` and backdrop clicks).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum SubDialog {
    #[default]
    None,
    Help,
    ExtensionDropdown,
    NewFolder,
    OverwriteConfirm {
        target: PathBuf,
        /// Defaults to `false` (`[ Cancel ]` focused) so accidental double-Enter never overwrites!
        focus_replace: bool,
    },
}

/// One row currently displayed in the center file list (after filtering + sorting).
#[derive(Clone, Debug)]
pub struct VisibleRow {
    pub entry_index: usize,
    pub match_positions: Vec<usize>,
}

/// Complete state of an open File Explorer modal.
pub struct ExplorerState {
    title: String,
    primary_verb: String,
    mode: ExplorerMode,
    palette: ExplorerPalette,
    unicode_symbols: bool,
    filter: EntryFilter,
    allow_raw_spec: bool,
    default_hint: Option<String>,
    max_dir_entries: usize,
    preview_max_bytes: usize,

    // Navigation & history
    current_dir: PathBuf,
    back_stack: Vec<PathBuf>,
    forward_stack: Vec<PathBuf>,
    pending_highlight: Option<PathBuf>,
    show_hidden: bool,
    sort: SortSpec,

    // Directory entries & derived view
    raw_entries: Vec<DirEntry>,
    visible_rows: Vec<VisibleRow>,
    hidden_by_filter: usize,
    dir_truncated: bool,
    dir_loading: bool,
    current_dir_is_set: bool,
    dir_error: Option<String>,
    dir_gen: u64,

    // Sidebar places
    places: DiscoveredPlaces,
    sidebar_selected: usize,
    sidebar_scroll: usize,
    follow_sidebar_selection: bool,
    sidebar_visible: bool,
    sidebar_drawer_open: bool,

    // List selection, scroll & multi-select
    list_selected: usize,
    list_scroll: usize,
    follow_list_selection: bool,
    marked_paths: BTreeSet<PathBuf>,
    visual_anchor: Option<usize>,

    // Preview pane
    preview_visible: bool,
    preview_drawer_open: bool,
    preview_doc: PreviewDocument,
    preview_path: Option<PathBuf>,
    preview_sub_index: usize,
    preview_items_scroll: usize,
    preview_body_scroll: usize,
    preview_gen: u64,
    auditioning_path: Option<PathBuf>,

    // Inputs & sub-dialogs
    focus: ExplorerFocus,
    pending_prefix: PendingPrefix,
    filter_input: TextInput,
    path_input: TextInput,
    path_completions: Vec<String>,
    path_completion_idx: Option<usize>,
    filename_input: TextInput,
    mkdir_input: TextInput,
    sub_dialog: SubDialog,
    status_hint: Option<String>,
    error_message: Option<String>,

    // Mouse state
    hovered: Option<HitTarget>,
    pressed_target: Option<HitTarget>,
    dragging_scrollbar: bool,
    dragging_input: Option<TextField>,
    last_click: Option<(HitTarget, u64)>,

    // Background worker (None in deterministic synchronous test mode)
    worker: Option<FsWorker>,
    sync_previews: Arc<PreviewRegistry>,
}

impl ExplorerState {
    /// Open a live File Explorer backed by the dual-lane background worker threads.
    pub fn open(config: ExplorerConfig) -> Self {
        let worker = FsWorker::spawn(Arc::clone(&config.previews));
        let app_places = config.app_places.clone();
        let include_os = config.include_os_places;
        let mut state = Self::init_common(config, Some(worker));
        if let Some(w) = &state.worker {
            w.request_places(app_places, include_os);
        }
        state.reload_current_dir();
        state
    }

    /// Open a synchronous, thread-free File Explorer for deterministic unit/Miri tests.
    pub fn open_sync(config: ExplorerConfig) -> Self {
        let places =
            crate::places::collect_places(config.app_places.as_deref(), config.include_os_places);
        let mut state = Self::init_common(config, None);
        state.places = places;
        state.reload_current_dir();
        state
    }

    fn init_common(config: ExplorerConfig, worker: Option<FsWorker>) -> Self {
        let initial_dir = if config.initial_dir.is_dir() {
            config.initial_dir
        } else {
            home_dir().unwrap_or_else(|| PathBuf::from("."))
        };

        let mut filename_input = TextInput::default();
        let mut path_input = TextInput::new(
            config
                .initial_raw_spec
                .clone()
                .unwrap_or_else(|| initial_dir.display().to_string()),
        );
        let focus = if let ExplorerMode::SaveAs { default_name, .. } = &config.mode {
            filename_input = TextInput::new(default_name.clone());
            filename_input.select_stem();
            ExplorerFocus::TextEdit(TextField::Filename)
        } else if config.initial_raw_spec.is_some() {
            path_input.select_all();
            ExplorerFocus::TextEdit(TextField::PathBar)
        } else {
            ExplorerFocus::Navigation(Pane::List)
        };

        // Pre-populate immediate app places so frame 0 renders non-empty before worker finishes.
        let initial_places = config
            .app_places
            .as_deref()
            .map(|p| DiscoveredPlaces {
                env_label: crate::places::detected_environment(),
                items: p.places(),
            })
            .unwrap_or_default();

        Self {
            title: config.title,
            primary_verb: config.primary_verb,
            mode: config.mode,
            palette: config.palette,
            unicode_symbols: config.unicode_symbols,
            filter: config.filter,
            allow_raw_spec: config.allow_raw_spec,
            default_hint: config.hint,
            max_dir_entries: config.max_dir_entries,
            preview_max_bytes: config.preview_max_bytes,
            current_dir: initial_dir,
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            pending_highlight: config.initial_highlight,
            show_hidden: false,
            sort: SortSpec::default(),
            raw_entries: Vec::new(),
            visible_rows: Vec::new(),
            hidden_by_filter: 0,
            dir_truncated: false,
            dir_loading: false,
            current_dir_is_set: false,
            dir_error: None,
            dir_gen: 0,
            places: initial_places,
            sidebar_selected: 0,
            sidebar_scroll: 0,
            follow_sidebar_selection: true,
            sidebar_visible: true,
            sidebar_drawer_open: false,
            list_selected: 0,
            list_scroll: 0,
            follow_list_selection: true,
            marked_paths: BTreeSet::new(),
            visual_anchor: None,
            preview_visible: true,
            preview_drawer_open: false,
            preview_doc: PreviewDocument::default(),
            preview_path: None,
            preview_sub_index: 0,
            preview_items_scroll: 0,
            preview_body_scroll: 0,
            preview_gen: 0,
            auditioning_path: None,
            focus,
            pending_prefix: PendingPrefix::None,
            filter_input: TextInput::default(),
            path_input,
            path_completions: Vec::new(),
            path_completion_idx: None,
            filename_input,
            mkdir_input: TextInput::default(),
            sub_dialog: SubDialog::None,
            status_hint: None,
            error_message: None,
            hovered: None,
            pressed_target: None,
            dragging_scrollbar: false,
            dragging_input: None,
            last_click: None,
            worker,
            sync_previews: config.previews,
        }
    }

    // -----------------------------------------------------------------------
    // Read-only accessors for layout, rendering, and host integration
    // -----------------------------------------------------------------------

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn mode(&self) -> &ExplorerMode {
        &self.mode
    }

    pub fn palette(&self) -> &ExplorerPalette {
        &self.palette
    }

    pub fn set_palette(&mut self, palette: ExplorerPalette) {
        self.palette = palette;
    }

    pub fn unicode_symbols(&self) -> bool {
        self.unicode_symbols
    }

    pub fn set_unicode_symbols(&mut self, unicode: bool) {
        if self.unicode_symbols != unicode {
            self.unicode_symbols = unicode;
            self.request_preview_for_selection(false);
        }
    }

    pub fn current_dir(&self) -> &Path {
        &self.current_dir
    }

    pub fn focus(&self) -> ExplorerFocus {
        self.focus
    }

    pub fn sub_dialog(&self) -> &SubDialog {
        &self.sub_dialog
    }

    pub fn pending_prefix(&self) -> PendingPrefix {
        self.pending_prefix
    }

    pub fn sort(&self) -> SortSpec {
        self.sort
    }

    pub fn show_hidden(&self) -> bool {
        self.show_hidden
    }

    pub fn sidebar_visible(&self) -> bool {
        self.sidebar_visible
    }

    pub fn sidebar_drawer_open(&self) -> bool {
        self.sidebar_drawer_open
    }

    pub fn preview_visible(&self) -> bool {
        self.preview_visible
    }

    pub fn preview_drawer_open(&self) -> bool {
        self.preview_drawer_open
    }

    pub fn places(&self) -> &DiscoveredPlaces {
        &self.places
    }

    pub fn sidebar_selected(&self) -> usize {
        self.sidebar_selected
    }

    pub fn sidebar_scroll(&self) -> usize {
        self.sidebar_scroll
    }

    pub fn visible_rows(&self) -> &[VisibleRow] {
        &self.visible_rows
    }

    pub fn visible_row_count(&self) -> usize {
        self.visible_rows.len()
    }

    pub fn entry_at_visible(&self, vis_idx: usize) -> Option<&DirEntry> {
        let row = self.visible_rows.get(vis_idx)?;
        self.raw_entries.get(row.entry_index)
    }

    pub fn selected_entry(&self) -> Option<&DirEntry> {
        self.entry_at_visible(self.list_selected)
    }

    pub fn list_selected(&self) -> usize {
        self.list_selected
    }

    pub fn list_scroll(&self) -> usize {
        self.list_scroll
    }

    pub fn is_marked(&self, path: &Path) -> bool {
        self.marked_paths.contains(path)
    }

    pub fn marked_count(&self) -> usize {
        self.marked_paths.len()
    }

    pub fn in_visual_range(&self, vis_idx: usize) -> bool {
        let Some(anchor) = self.visual_anchor else {
            return false;
        };
        let lo = anchor.min(self.list_selected);
        let hi = anchor.max(self.list_selected);
        vis_idx >= lo && vis_idx <= hi
    }

    pub fn preview_doc(&self) -> &PreviewDocument {
        &self.preview_doc
    }

    pub fn preview_sub_index(&self) -> usize {
        self.preview_sub_index
    }

    pub fn preview_items_scroll(&self) -> usize {
        self.preview_items_scroll
    }

    pub fn preview_body_scroll(&self) -> usize {
        self.preview_body_scroll
    }

    pub fn auditioning_path(&self) -> Option<&Path> {
        self.auditioning_path.as_deref()
    }

    pub fn set_auditioning_path(&mut self, path: Option<PathBuf>) {
        self.auditioning_path = path;
    }

    pub fn hovered(&self) -> Option<HitTarget> {
        self.hovered
    }

    pub fn can_go_back(&self) -> bool {
        !self.back_stack.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward_stack.is_empty()
    }

    pub fn can_go_up(&self) -> bool {
        self.current_dir.parent().is_some()
    }

    pub fn is_editing_path(&self) -> bool {
        self.focus == ExplorerFocus::TextEdit(TextField::PathBar)
    }

    pub fn is_text_input_focused(&self) -> bool {
        matches!(self.focus, ExplorerFocus::TextEdit(_))
            || matches!(self.sub_dialog, SubDialog::NewFolder)
    }

    /// Return the selected text (or full field text if nothing selected) of the
    /// currently focused text field for host clipboard copy (`Ctrl+C`).
    pub fn copy_active_text(&self) -> Option<String> {
        let input = if matches!(self.sub_dialog, SubDialog::NewFolder) {
            &self.mkdir_input
        } else {
            match self.focus {
                ExplorerFocus::TextEdit(TextField::Filter) => &self.filter_input,
                ExplorerFocus::TextEdit(TextField::PathBar) => &self.path_input,
                ExplorerFocus::TextEdit(TextField::Filename) => &self.filename_input,
                ExplorerFocus::Navigation(_) => return None,
            }
        };
        if let Some(sel) = input.selected_text() {
            Some(sel.to_owned())
        } else if !input.is_empty() {
            Some(input.text().to_owned())
        } else {
            None
        }
    }

    /// Cut the selected text (or full field text if nothing selected) of the
    /// currently focused text field for host clipboard cut (`Ctrl+X`).
    pub fn cut_active_text(&mut self) -> Option<String> {
        let is_filter = !matches!(self.sub_dialog, SubDialog::NewFolder)
            && self.focus == ExplorerFocus::TextEdit(TextField::Filter);
        let input = if matches!(self.sub_dialog, SubDialog::NewFolder) {
            &mut self.mkdir_input
        } else {
            match self.focus {
                ExplorerFocus::TextEdit(TextField::Filter) => &mut self.filter_input,
                ExplorerFocus::TextEdit(TextField::PathBar) => &mut self.path_input,
                ExplorerFocus::TextEdit(TextField::Filename) => &mut self.filename_input,
                ExplorerFocus::Navigation(_) => return None,
            }
        };
        let cut = if let Some(sel) = input.selected_text().map(str::to_owned) {
            input.delete_selection();
            Some(sel)
        } else if !input.is_empty() {
            let all = input.text().to_owned();
            input.clear();
            Some(all)
        } else {
            None
        };
        if cut.is_some() && is_filter {
            self.rebuild_visible_rows();
            self.request_preview_for_selection(true);
        }
        cut
    }

    pub fn filter_query(&self) -> &str {
        self.filter_input.text()
    }

    pub fn filter_input(&self) -> &TextInput {
        &self.filter_input
    }

    pub(crate) fn filter_input_mut(&mut self) -> &mut TextInput {
        &mut self.filter_input
    }

    pub fn path_input(&self) -> &TextInput {
        &self.path_input
    }

    pub(crate) fn path_input_mut(&mut self) -> &mut TextInput {
        &mut self.path_input
    }

    pub fn filename_input(&self) -> &TextInput {
        &self.filename_input
    }

    pub(crate) fn filename_input_mut(&mut self) -> &mut TextInput {
        &mut self.filename_input
    }

    pub fn mkdir_input(&self) -> &TextInput {
        &self.mkdir_input
    }

    pub(crate) fn mkdir_input_mut(&mut self) -> &mut TextInput {
        &mut self.mkdir_input
    }

    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    pub fn set_error(&mut self, msg: impl Into<String>) {
        self.error_message = Some(msg.into());
    }

    pub fn dir_error(&self) -> Option<&str> {
        self.dir_error.as_deref()
    }

    pub fn dir_truncated(&self) -> bool {
        self.dir_truncated
    }

    pub fn dir_loading(&self) -> bool {
        self.dir_loading
    }

    pub fn hidden_by_filter_count(&self) -> usize {
        self.hidden_by_filter
    }

    pub fn filter_locked(&self) -> bool {
        self.filter.locked
    }

    pub fn filter_chip_label(&self) -> String {
        if self.filter.show_all_override && !self.filter.locked {
            "All Files".to_owned()
        } else if let Some(lbl) = &self.filter.label {
            if self.filter.locked {
                format!("{lbl} *")
            } else if self.unicode_symbols {
                format!("{lbl} ▾")
            } else {
                format!("{lbl} v")
            }
        } else {
            "All Files".to_owned()
        }
    }

    pub fn save_extensions(&self) -> &[ExtensionOption] {
        match &self.mode {
            ExplorerMode::SaveAs { extensions, .. } => extensions,
            _ => &[],
        }
    }

    pub fn selected_extension(&self) -> Option<&ExtensionOption> {
        match &self.mode {
            ExplorerMode::SaveAs {
                extensions,
                selected_extension,
                ..
            } => extensions.get(*selected_extension),
            _ => None,
        }
    }

    pub fn status_line(&self) -> String {
        let raw = self.status_line_raw();
        if self.unicode_symbols {
            raw
        } else {
            sanitize_ascii_hint(&raw)
        }
    }

    fn status_line_raw(&self) -> String {
        if let Some(hint) = &self.status_hint {
            return hint.clone();
        }
        if let Some(tooltip) = self.hovered.and_then(|t| self.hover_tooltip(t)) {
            return tooltip.to_owned();
        }
        match self.focus {
            ExplorerFocus::TextEdit(TextField::Filter) => {
                return "Type to filter · ↑↓ move · Enter keep · Esc list".to_owned();
            }
            ExplorerFocus::TextEdit(TextField::PathBar) => {
                return "Enter go · Tab complete · Esc cancel".to_owned();
            }
            ExplorerFocus::TextEdit(TextField::Filename) => {
                if self.save_extensions().len() > 1 {
                    return "Enter save · F4/Ctrl+E format · Ctrl+N folder · Tab panes · Esc list"
                        .to_owned();
                }
                return "Enter save · Ctrl+N folder · Tab panes · Esc list".to_owned();
            }
            ExplorerFocus::Navigation(_) => {}
        }
        if let Some(default_hint) = &self.default_hint {
            return default_hint.clone();
        }
        let mut parts = vec!["↑↓/jk move", "/ filter", "Ctrl+L path"];
        if self.preview_doc.audio_action.is_some() {
            parts.push("Space play");
        }
        if !self.preview_doc.items.is_empty() {
            parts.push("[/] preview");
        }
        if self.mode.allows_multi_select() {
            parts.push("m mark");
        }
        parts.push("? keys");
        parts.push("Esc close");
        parts.join(" · ")
    }

    fn hover_tooltip(&self, target: HitTarget) -> Option<&'static str> {
        match target {
            HitTarget::HelpButton => Some("Keyboard shortcuts (?)"),
            HitTarget::NavBack => Some("Go Back (H / Alt+← / Mouse Back)"),
            HitTarget::NavForward => Some("Go Forward (L / Alt+→ / Mouse Forward)"),
            HitTarget::NavUp => Some("Parent Folder (Backspace / h)"),
            HitTarget::ToggleHidden => Some("Toggle hidden dotfiles (.)"),
            HitTarget::ToggleSidebar => Some("Toggle Places sidebar (b)"),
            HitTarget::TogglePreview => Some("Toggle Preview pane (p)"),
            HitTarget::FilterBadge if !self.filter.locked => Some("Toggle All Files (f)"),
            HitTarget::SearchClear => Some("Clear filter (Esc)"),
            HitTarget::SaveExtensionPicker => Some("Change file format (F4 / Ctrl+E / e)"),
            HitTarget::NewFolderButton => Some("Create new folder (Ctrl+N / F7 / n)"),
            HitTarget::PreviewAudioToggle => {
                Some("Manual audio preview (Space) — never auto-plays")
            }
            _ => None,
        }
    }

    /// Breadcrumb `(segment_index, display_label)` list for the current directory.
    pub fn breadcrumb_segments(&self) -> Vec<(usize, String)> {
        let mut segs = Vec::new();
        for (i, comp) in self.current_dir.components().enumerate() {
            let label = match comp {
                Component::Prefix(p) => p.as_os_str().to_string_lossy().into_owned(),
                Component::RootDir => {
                    if cfg!(windows) {
                        continue;
                    }
                    "/".to_owned()
                }
                Component::Normal(s) => s.to_string_lossy().into_owned(),
                Component::CurDir => ".".to_owned(),
                Component::ParentDir => "..".to_owned(),
            };
            segs.push((i, label));
        }
        segs
    }

    /// Reconstruct ancestor path up to breadcrumb `component_index`.
    fn path_for_breadcrumb(&self, component_index: usize) -> PathBuf {
        let mut path = PathBuf::new();
        for (i, comp) in self.current_dir.components().enumerate() {
            path.push(comp.as_os_str());
            if i == component_index {
                // On Windows, a bare `C:` prefix needs trailing `\` to be a valid root directory.
                if matches!(comp, Component::Prefix(_)) {
                    path.push(std::path::MAIN_SEPARATOR_STR);
                }
                break;
            }
        }
        path
    }

    /// Build flattened sidebar visual rows (section headers = `None`, place rows = `Some(place_idx)`).
    pub fn sidebar_visual_rows(&self) -> Vec<Result<PlaceSection, usize>> {
        let mut rows = Vec::new();
        let mut last_section: Option<PlaceSection> = None;
        for (idx, item) in self.places.items.iter().enumerate() {
            if last_section != Some(item.section) {
                rows.push(Ok(item.section));
                last_section = Some(item.section);
            }
            rows.push(Err(idx));
        }
        rows
    }

    pub fn visible_sidebar_place_indices(&self, height: usize) -> Vec<Option<usize>> {
        let rows = self.sidebar_visual_rows();
        rows.into_iter()
            .skip(self.sidebar_scroll)
            .take(height)
            .map(|r| r.err())
            .collect()
    }

    /// Target-named primary CTA label (so normies always know *exactly* what will open/import/save).
    pub fn primary_button_label(&self) -> String {
        let cur_name = dir_display_name(&self.current_dir);
        let u = self.unicode_symbols;
        match &self.mode {
            ExplorerMode::OpenSet => {
                if let Some(entry) = self.selected_entry() {
                    if entry.is_set_folder {
                        return format!("Open Set \"{}\"", truncate_label(&entry.name, 16, u));
                    }
                    if !entry.is_dir() && entry.matches_filter {
                        return format!("Open \"{}\"", truncate_label(&entry.name, 16, u));
                    }
                }
                if self.current_dir_is_set {
                    return format!("Open Set \"{}\"", truncate_label(&cur_name, 16, u));
                }
                self.primary_verb.clone()
            }
            ExplorerMode::OpenFile => {
                if let Some(entry) = self.selected_entry()
                    && !entry.is_dir()
                    && entry.matches_filter
                {
                    return self.primary_verb.clone();
                }
                self.primary_verb.clone()
            }
            ExplorerMode::SaveAs { .. } => self.primary_verb.clone(),
            ExplorerMode::ImportSample => {
                if !self.marked_paths.is_empty() {
                    return format!("Import {} Selected", self.marked_paths.len());
                }
                if let Some(entry) = self.selected_entry() {
                    if entry.is_dir() {
                        return format!("Import Folder \"{}\"", truncate_label(&entry.name, 14, u));
                    }
                    if entry.matches_filter {
                        return "Import File".to_owned();
                    }
                }
                format!("Import Folder \"{}\"", truncate_label(&cur_name, 14, u))
            }
            ExplorerMode::SelectFolder => {
                if let Some(entry) = self.selected_entry()
                    && entry.is_dir()
                    && entry.matches_filter
                {
                    return format!("Use \"{}\"", truncate_label(&entry.name, 16, u));
                }
                format!("Use \"{}\"", truncate_label(&cur_name, 16, u))
            }
        }
    }

    /// Whether the primary CTA button is currently enabled.
    pub fn primary_button_enabled(&self) -> bool {
        match &self.mode {
            ExplorerMode::OpenSet => {
                if let Some(entry) = self.selected_entry()
                    && (entry.is_set_folder || (!entry.is_dir() && entry.matches_filter))
                {
                    return true;
                }
                self.current_dir_is_set || self.allow_raw_spec
            }
            ExplorerMode::OpenFile => self
                .selected_entry()
                .is_some_and(|e| !e.is_dir() && e.matches_filter),
            ExplorerMode::SaveAs { .. } => self.resolve_save_filename().is_ok(),
            ExplorerMode::ImportSample => true,
            ExplorerMode::SelectFolder => true,
        }
    }

    /// Secondary button (shown in `ImportSample` when a single file is highlighted so the user
    /// can STILL click once to import the entire containing sample pack folder!).
    pub fn secondary_button_label(&self) -> Option<String> {
        if matches!(self.mode, ExplorerMode::ImportSample)
            && self.marked_paths.is_empty()
            && self
                .selected_entry()
                .is_some_and(|e| !e.is_dir() && e.matches_filter)
        {
            let name = dir_display_name(&self.current_dir);
            return Some(format!(
                "Import Folder \"{}\"",
                truncate_label(&name, 14, self.unicode_symbols)
            ));
        }
        None
    }

    /// Resolved Save As target filename (auto-appending selected extension without double-appending).
    pub fn resolve_save_filename(&self) -> Result<String, String> {
        let raw = self.filename_input.text().trim();
        if raw.is_empty() {
            return Err("Enter a file name".to_owned());
        }
        if raw.contains('/') || raw.contains('\\') {
            return Err("File name cannot contain path separators".to_owned());
        }
        if cfg!(windows)
            && raw
                .chars()
                .any(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        {
            return Err("File name contains characters Windows does not allow".to_owned());
        }
        let stem_upper = raw.split('.').next().unwrap_or(raw).to_ascii_uppercase();
        if matches!(
            stem_upper.as_str(),
            "CON"
                | "PRN"
                | "AUX"
                | "NUL"
                | "COM1"
                | "COM2"
                | "COM3"
                | "COM4"
                | "COM5"
                | "COM6"
                | "COM7"
                | "COM8"
                | "COM9"
                | "LPT1"
                | "LPT2"
                | "LPT3"
                | "LPT4"
                | "LPT5"
                | "LPT6"
                | "LPT7"
                | "LPT8"
                | "LPT9"
        ) {
            return Err(format!("\"{raw}\" is a reserved device name"));
        }

        if let ExplorerMode::SaveAs {
            extensions,
            selected_extension,
            ..
        } = &self.mode
        {
            // Honor an explicitly typed matching extension without double-appending!
            let lower = raw.to_ascii_lowercase();
            if extensions
                .iter()
                .any(|opt| lower.ends_with(&opt.ext.to_ascii_lowercase()))
            {
                return Ok(raw.to_owned());
            }
            if let Some(active) = extensions.get(*selected_extension) {
                return Ok(format!("{raw}{}", active.ext));
            }
        }
        Ok(raw.to_owned())
    }

    /// Query OSC 22 mouse cursor shape at `(x, y)`.
    pub fn pointer_shape_at(&self, frame: Rect, x: u16, y: u16) -> ExplorerPointerShape {
        if self.dragging_scrollbar {
            return ExplorerPointerShape::Grabbing;
        }
        if self.dragging_input.is_some() {
            return ExplorerPointerShape::Text;
        }
        let layout = layout::compute(frame, self);
        let target = layout.hit_test(x, y);
        let enabled = self.is_target_enabled(target);
        target.pointer_shape(enabled)
    }

    pub fn is_target_enabled(&self, target: HitTarget) -> bool {
        match target {
            HitTarget::NavBack => self.can_go_back(),
            HitTarget::NavForward => self.can_go_forward(),
            HitTarget::NavUp => self.can_go_up(),
            HitTarget::PrimaryActionButton => self.primary_button_enabled(),
            HitTarget::FilterBadge => !self.filter.locked,
            _ => true,
        }
    }

    // -----------------------------------------------------------------------
    // Background worker polling
    // -----------------------------------------------------------------------

    /// Drain completed background directory/places/preview jobs. Returns `true` if redraw needed.
    pub fn poll(&mut self) -> bool {
        let mut dirty = false;
        while let Some(ev) = self.worker.as_ref().and_then(FsWorker::try_recv) {
            match ev {
                WorkerEvent::PlacesLoaded(discovered) => {
                    self.places = discovered;
                    self.sidebar_selected = self
                        .sidebar_selected
                        .min(self.places.items.len().saturating_sub(1));
                    dirty = true;
                }
                WorkerEvent::DirLoaded {
                    generation,
                    path,
                    entries,
                    truncated,
                    dir_is_set,
                    error,
                } => {
                    if generation == self.dir_gen && path == self.current_dir {
                        self.apply_loaded_dir(entries, truncated, dir_is_set, error);
                        dirty = true;
                    }
                }
                WorkerEvent::PreviewLoaded {
                    generation,
                    path,
                    sub_item,
                    document,
                } => {
                    if generation == self.preview_gen {
                        self.preview_path = Some(path);
                        self.preview_sub_index = sub_item;
                        self.preview_doc = *document;
                        dirty = true;
                    }
                }
            }
        }
        dirty
    }

    // -----------------------------------------------------------------------
    // Unified Event Handling (100% Exclusive Modal Capture)
    // -----------------------------------------------------------------------

    /// Handle one terminal event at wall/injected clock `now_ms`.
    pub fn handle_input(
        &mut self,
        input: ExplorerInput,
        frame: Rect,
        now_ms: u64,
    ) -> ExplorerOutcome {
        match input {
            ExplorerInput::Resize(_, _) => ExplorerOutcome::Dirty,
            ExplorerInput::FocusLost => {
                // Never close on Alt-Tab; only clear stale hover & drag state.
                self.hovered = None;
                self.pressed_target = None;
                self.dragging_scrollbar = false;
                self.dragging_input = None;
                ExplorerOutcome::Dirty
            }
            ExplorerInput::FocusGained => {
                // Silently refresh directory in case the user added/renamed files outside Studio.
                self.reload_current_dir();
                ExplorerOutcome::Dirty
            }
            ExplorerInput::Paste(text) => self.handle_paste(&text),
            ExplorerInput::Key(key) => self.handle_key(key, frame),
            ExplorerInput::Mouse(mouse) => self.handle_mouse(mouse, frame, now_ms),
        }
    }

    fn handle_paste(&mut self, text: &str) -> ExplorerOutcome {
        self.error_message = None;
        self.status_hint = None;
        if matches!(self.sub_dialog, SubDialog::NewFolder) {
            self.mkdir_input.insert_str(text);
            return ExplorerOutcome::Dirty;
        }
        match self.focus {
            ExplorerFocus::TextEdit(TextField::Filter) => {
                self.filter_input.insert_str(text);
                self.rebuild_visible_rows();
                self.request_preview_for_selection(true);
                ExplorerOutcome::Dirty
            }
            ExplorerFocus::TextEdit(TextField::PathBar) => {
                self.path_input.insert_str(text);
                self.path_completions.clear();
                self.path_completion_idx = None;
                ExplorerOutcome::Dirty
            }
            ExplorerFocus::TextEdit(TextField::Filename) => {
                self.filename_input.insert_str(text);
                ExplorerOutcome::Dirty
            }
            ExplorerFocus::Navigation(_) => {
                // Drag-and-drop / pasted path teleport!
                let trimmed = text.trim().trim_matches('"').trim_matches('\'');
                let candidate = expand_tilde(trimmed);
                if candidate.is_dir() {
                    self.navigate_to(candidate, true);
                    return ExplorerOutcome::Dirty;
                }
                if candidate.is_file()
                    && let Some(parent) = candidate.parent()
                {
                    self.pending_highlight = Some(candidate.clone());
                    self.navigate_to(parent.to_path_buf(), true);
                    return ExplorerOutcome::Dirty;
                }
                if self.allow_raw_spec && is_raw_sample_spec(trimmed) {
                    self.path_input.set_text(trimmed);
                    self.focus = ExplorerFocus::TextEdit(TextField::PathBar);
                    return ExplorerOutcome::Dirty;
                }
                ExplorerOutcome::None
            }
        }
    }

    // -----------------------------------------------------------------------
    // Keyboard Dispatch
    // -----------------------------------------------------------------------

    fn handle_key(&mut self, key: KeyEvent, frame: Rect) -> ExplorerOutcome {
        // Ignore key releases and standalone modifier keys (Kitty enhanced protocol
        // sends standalone Modifier events between prefix keys like `Ctrl+W` and `l`).
        if key.kind == KeyEventKind::Release || matches!(key.code, KeyCode::Modifier(_)) {
            return ExplorerOutcome::None;
        }
        let is_repeat = key.kind == KeyEventKind::Repeat;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);

        // 1. Inline sub-dialogs take absolute priority.
        if !matches!(self.sub_dialog, SubDialog::None) {
            return self.handle_sub_dialog_key(key);
        }

        // 2. Pending prefix (`g…` or `Ctrl+w …`).
        if self.pending_prefix != PendingPrefix::None {
            let prefix = std::mem::replace(&mut self.pending_prefix, PendingPrefix::None);
            if key.code == KeyCode::Esc {
                self.status_hint = None;
                return ExplorerOutcome::Dirty;
            }
            return self.handle_prefix_key(prefix, key, frame);
        }

        // 3. Global modal shortcuts that work from anywhere (even TextEdit):
        //    Ctrl+L = Edit Path Bar, Ctrl+F = Filter, Alt+Left/Right = Back/Forward.
        if ctrl && !alt {
            match key.code {
                KeyCode::Char(c) if c.eq_ignore_ascii_case(&'l') => {
                    self.enter_path_bar();
                    return ExplorerOutcome::Dirty;
                }
                KeyCode::Char(c) if c.eq_ignore_ascii_case(&'f') => {
                    self.focus = ExplorerFocus::TextEdit(TextField::Filter);
                    self.status_hint = None;
                    return ExplorerOutcome::Dirty;
                }
                KeyCode::Enter => {
                    if !is_repeat {
                        return self.confirm_explicit_highlighted();
                    }
                    return ExplorerOutcome::None;
                }
                KeyCode::Char(c)
                    if c.eq_ignore_ascii_case(&'n')
                        && self.mode.is_save_as()
                        && !matches!(self.focus, ExplorerFocus::TextEdit(TextField::Filter)) =>
                {
                    if !is_repeat {
                        self.open_new_folder_dialog();
                        return ExplorerOutcome::Dirty;
                    }
                    return ExplorerOutcome::None;
                }
                KeyCode::Char(c)
                    if c.eq_ignore_ascii_case(&'e')
                        && self.mode.is_save_as()
                        && self.save_extensions().len() > 1
                        && !matches!(
                            self.focus,
                            ExplorerFocus::TextEdit(TextField::Filter | TextField::PathBar)
                        ) =>
                {
                    if !is_repeat {
                        self.sub_dialog = SubDialog::ExtensionDropdown;
                        return ExplorerOutcome::Dirty;
                    }
                    return ExplorerOutcome::None;
                }
                _ => {}
            }
        }
        if alt && !ctrl {
            match key.code {
                KeyCode::Left => {
                    if !is_repeat && self.go_back() {
                        return self.stop_audition_or_dirty();
                    }
                    return ExplorerOutcome::None;
                }
                KeyCode::Right => {
                    if !is_repeat && self.go_forward() {
                        return self.stop_audition_or_dirty();
                    }
                    return ExplorerOutcome::None;
                }
                KeyCode::Char(c)
                    if c.eq_ignore_ascii_case(&'d')
                        && matches!(self.focus, ExplorerFocus::Navigation(_)) =>
                {
                    self.enter_path_bar();
                    return ExplorerOutcome::Dirty;
                }
                _ => {}
            }
        }
        if key.code == KeyCode::F(7) && self.mode.is_save_as() && !is_repeat {
            self.open_new_folder_dialog();
            return ExplorerOutcome::Dirty;
        }
        if key.code == KeyCode::F(4)
            && !ctrl
            && !alt
            && self.mode.is_save_as()
            && self.save_extensions().len() > 1
            && !is_repeat
        {
            self.sub_dialog = SubDialog::ExtensionDropdown;
            return ExplorerOutcome::Dirty;
        }

        // 4. TextEdit focus branch.
        if let ExplorerFocus::TextEdit(field) = self.focus {
            return self.handle_text_edit_key(field, key, frame);
        }

        // 5. Navigation focus branch.
        let ExplorerFocus::Navigation(pane) = self.focus else {
            return ExplorerOutcome::None;
        };

        // Layered Esc in Navigation mode!
        if key.code == KeyCode::Esc && !ctrl && !alt {
            return self.handle_navigation_esc(frame);
        }

        // Pane switching: Tab / Shift+Tab / Ctrl+w / Ctrl+Left / Ctrl+Right
        if key.code == KeyCode::Tab && !ctrl && !alt {
            if !is_repeat {
                self.cycle_pane(frame, if shift { -1 } else { 1 });
                return ExplorerOutcome::Dirty;
            }
            return ExplorerOutcome::None;
        }
        if key.code == KeyCode::BackTab && !ctrl && !alt {
            if !is_repeat {
                self.cycle_pane(frame, -1);
                return ExplorerOutcome::Dirty;
            }
            return ExplorerOutcome::None;
        }
        if ctrl && !alt && matches!(key.code, KeyCode::Char(c) if c.eq_ignore_ascii_case(&'w')) {
            self.pending_prefix = PendingPrefix::CtrlW;
            self.status_hint = Some("Ctrl+W … (h left · l right · w cycle)".to_owned());
            return ExplorerOutcome::Dirty;
        }
        if ctrl && !alt && key.code == KeyCode::Left {
            self.step_pane(frame, -1);
            return ExplorerOutcome::Dirty;
        }
        if ctrl && !alt && key.code == KeyCode::Right {
            self.step_pane(frame, 1);
            return ExplorerOutcome::Dirty;
        }

        // Manual audio audition (`Space` Press-ONLY; NEVER toggles on Repeat!)
        if key.code == KeyCode::Char(' ') && !ctrl && !alt {
            if is_repeat {
                return ExplorerOutcome::None;
            }
            return self.trigger_manual_audition();
        }

        // Preview scene/sample stepping (`[` / `]`) works from BOTH List and Preview!
        if !ctrl && !alt && matches!(key.code, KeyCode::Char('[') | KeyCode::Char(']')) {
            if !is_repeat {
                let delta = if key.code == KeyCode::Char(']') {
                    1
                } else {
                    -1
                };
                if self.step_preview_sub_item(delta) {
                    return self.stop_audition_or_dirty();
                }
            }
            return ExplorerOutcome::None;
        }

        // Preview body scroll from anywhere in Navigation: Ctrl+j/k or Alt+Down/Up
        if (ctrl && !alt && matches!(key.code, KeyCode::Char(c) if c.eq_ignore_ascii_case(&'j')))
            || (alt && !ctrl && key.code == KeyCode::Down)
        {
            self.scroll_preview_body(3);
            return ExplorerOutcome::Dirty;
        }
        if (ctrl && !alt && matches!(key.code, KeyCode::Char(c) if c.eq_ignore_ascii_case(&'k')))
            || (alt && !ctrl && key.code == KeyCode::Up)
        {
            self.scroll_preview_body(-3);
            return ExplorerOutcome::Dirty;
        }

        // Quick jumps available from any Navigation pane:
        if !ctrl && !alt {
            match key.code {
                KeyCode::Char('/') => {
                    self.focus = ExplorerFocus::TextEdit(TextField::Filter);
                    self.status_hint = None;
                    return ExplorerOutcome::Dirty;
                }
                KeyCode::Char(':') => {
                    self.enter_path_bar();
                    return ExplorerOutcome::Dirty;
                }
                KeyCode::Char('~') => {
                    if let Some(home) = home_dir() {
                        self.navigate_to(home, true);
                        return self.stop_audition_or_dirty();
                    }
                    return ExplorerOutcome::None;
                }
                KeyCode::Char(d @ '1'..='9') => {
                    let idx = (d as usize) - ('1' as usize);
                    if let Some(place) = self.places.items.get(idx).cloned() {
                        self.sidebar_selected = idx;
                        self.follow_sidebar_selection = true;
                        self.sidebar_drawer_open = false;
                        self.preview_drawer_open = false;
                        self.navigate_to(place.path, true);
                        self.focus = ExplorerFocus::Navigation(Pane::List);
                        return self.stop_audition_or_dirty();
                    }
                    return ExplorerOutcome::None;
                }
                KeyCode::Char('.') => {
                    if !is_repeat {
                        self.show_hidden = !self.show_hidden;
                        self.rebuild_visible_rows();
                        self.request_preview_for_selection(true);
                        return self.stop_audition_or_dirty();
                    }
                    return ExplorerOutcome::None;
                }
                KeyCode::Char('f') => {
                    if !is_repeat {
                        self.toggle_all_files_filter();
                        return ExplorerOutcome::Dirty;
                    }
                    return ExplorerOutcome::None;
                }
                KeyCode::Char('?') => {
                    if !is_repeat {
                        self.sub_dialog = SubDialog::Help;
                        return ExplorerOutcome::Dirty;
                    }
                    return ExplorerOutcome::None;
                }
                KeyCode::Char('b') => {
                    if !is_repeat {
                        self.toggle_sidebar(frame);
                        return ExplorerOutcome::Dirty;
                    }
                    return ExplorerOutcome::None;
                }
                KeyCode::Char('p') => {
                    if !is_repeat {
                        self.toggle_preview(frame);
                        return ExplorerOutcome::Dirty;
                    }
                    return ExplorerOutcome::None;
                }
                // Cross-pane history, parent, sort, explicit confirm, and Save As shortcuts:
                KeyCode::Char('H') => {
                    if !is_repeat && self.go_back() {
                        return self.stop_audition_or_dirty();
                    }
                    return ExplorerOutcome::None;
                }
                KeyCode::Char('L') => {
                    if !is_repeat && self.go_forward() {
                        return self.stop_audition_or_dirty();
                    }
                    return ExplorerOutcome::None;
                }
                KeyCode::Backspace => {
                    if !is_repeat && self.go_up() {
                        self.sidebar_drawer_open = false;
                        self.preview_drawer_open = false;
                        self.focus = ExplorerFocus::Navigation(Pane::List);
                        return self.stop_audition_or_dirty();
                    }
                    return ExplorerOutcome::None;
                }
                KeyCode::Char('s') => {
                    if !is_repeat {
                        self.sort = self.sort.cycle();
                        self.rebuild_visible_rows();
                        self.status_hint = Some(format!(
                            "Sorted by {} {}",
                            self.sort.column.label(),
                            self.sort.direction.arrow_for(self.unicode_symbols)
                        ));
                        return ExplorerOutcome::Dirty;
                    }
                    return ExplorerOutcome::None;
                }
                KeyCode::Char('S') => {
                    if !is_repeat {
                        self.sort.direction = self.sort.direction.flip();
                        self.rebuild_visible_rows();
                        self.status_hint = Some(format!(
                            "Sorted by {} {}",
                            self.sort.column.label(),
                            self.sort.direction.arrow_for(self.unicode_symbols)
                        ));
                        return ExplorerOutcome::Dirty;
                    }
                    return ExplorerOutcome::None;
                }
                KeyCode::Char('o') => {
                    if !is_repeat {
                        return self.confirm_explicit_highlighted();
                    }
                    return ExplorerOutcome::None;
                }
                KeyCode::Char('O') => {
                    if !is_repeat {
                        return self.confirm_current_dir();
                    }
                    return ExplorerOutcome::None;
                }
                KeyCode::Char('e')
                    if !is_repeat && self.mode.is_save_as() && self.save_extensions().len() > 1 =>
                {
                    self.sub_dialog = SubDialog::ExtensionDropdown;
                    return ExplorerOutcome::Dirty;
                }
                KeyCode::Char('i') if !is_repeat && self.mode.is_save_as() => {
                    self.filename_input.select_stem();
                    self.focus = ExplorerFocus::TextEdit(TextField::Filename);
                    return ExplorerOutcome::Dirty;
                }
                KeyCode::Char('a') if !is_repeat && self.mode.is_save_as() => {
                    self.filename_input.move_end_of_stem();
                    self.focus = ExplorerFocus::TextEdit(TextField::Filename);
                    return ExplorerOutcome::Dirty;
                }
                KeyCode::Char('n') if !is_repeat && self.mode.is_save_as() => {
                    self.open_new_folder_dialog();
                    return ExplorerOutcome::Dirty;
                }
                _ => {}
            }
        }
        if ctrl && !alt {
            match key.code {
                KeyCode::Char(c) if c.eq_ignore_ascii_case(&'h') => {
                    if !is_repeat {
                        self.show_hidden = !self.show_hidden;
                        self.rebuild_visible_rows();
                        self.request_preview_for_selection(true);
                        return self.stop_audition_or_dirty();
                    }
                    return ExplorerOutcome::None;
                }
                KeyCode::Char(c) if c.eq_ignore_ascii_case(&'r') => {
                    if !is_repeat {
                        self.reload_current_dir();
                        return ExplorerOutcome::Dirty;
                    }
                    return ExplorerOutcome::None;
                }
                KeyCode::Char(c) if !is_repeat && c.eq_ignore_ascii_case(&'o') => {
                    if self.go_back() {
                        return self.stop_audition_or_dirty();
                    }
                    return ExplorerOutcome::None;
                }
                KeyCode::Char(c) if !is_repeat && c.eq_ignore_ascii_case(&'i') => {
                    if self.go_forward() {
                        return self.stop_audition_or_dirty();
                    }
                    return ExplorerOutcome::None;
                }
                _ => {}
            }
        }

        // Per-pane navigation keys
        match pane {
            Pane::Sidebar => self.handle_sidebar_key(key, frame, is_repeat),
            Pane::List => self.handle_list_key(key, frame, is_repeat),
            Pane::Preview => self.handle_preview_key(key, is_repeat),
        }
    }

    fn handle_prefix_key(
        &mut self,
        prefix: PendingPrefix,
        key: KeyEvent,
        frame: Rect,
    ) -> ExplorerOutcome {
        self.status_hint = None;
        match (prefix, key.code) {
            (PendingPrefix::G, KeyCode::Char('g')) => match self.focus {
                ExplorerFocus::Navigation(Pane::Sidebar) => {
                    self.sidebar_selected = 0;
                    self.follow_sidebar_selection = true;
                    ExplorerOutcome::Dirty
                }
                ExplorerFocus::Navigation(Pane::List) => {
                    self.move_list_to(0);
                    self.stop_audition_or_dirty()
                }
                ExplorerFocus::Navigation(Pane::Preview) => {
                    self.preview_body_scroll = 0;
                    ExplorerOutcome::Dirty
                }
                ExplorerFocus::TextEdit(_) => ExplorerOutcome::None,
            },
            (PendingPrefix::CtrlW, KeyCode::Char('h' | 'H') | KeyCode::Left) => {
                self.step_pane(frame, -1);
                ExplorerOutcome::Dirty
            }
            (PendingPrefix::CtrlW, KeyCode::Char('l' | 'L') | KeyCode::Right) => {
                self.step_pane(frame, 1);
                ExplorerOutcome::Dirty
            }
            (PendingPrefix::CtrlW, KeyCode::Char('w' | 'W')) => {
                self.cycle_pane(frame, 1);
                ExplorerOutcome::Dirty
            }
            _ => ExplorerOutcome::Dirty,
        }
    }

    fn handle_sub_dialog_key(&mut self, key: KeyEvent) -> ExplorerOutcome {
        let is_repeat = key.kind == KeyEventKind::Repeat;
        match &mut self.sub_dialog {
            SubDialog::None => ExplorerOutcome::None,
            SubDialog::Help => match key.code {
                KeyCode::Esc
                | KeyCode::Char('?')
                | KeyCode::Char('q')
                | KeyCode::Char(' ')
                | KeyCode::Enter
                    if !is_repeat =>
                {
                    self.sub_dialog = SubDialog::None;
                    ExplorerOutcome::Dirty
                }
                _ => ExplorerOutcome::None,
            },
            SubDialog::ExtensionDropdown => match key.code {
                KeyCode::Esc => {
                    self.sub_dialog = SubDialog::None;
                    ExplorerOutcome::Dirty
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if let ExplorerMode::SaveAs {
                        selected_extension,
                        extensions,
                        ..
                    } = &mut self.mode
                        && !extensions.is_empty()
                    {
                        *selected_extension = selected_extension
                            .checked_sub(1)
                            .unwrap_or(extensions.len() - 1);
                    }
                    ExplorerOutcome::Dirty
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if let ExplorerMode::SaveAs {
                        selected_extension,
                        extensions,
                        ..
                    } = &mut self.mode
                        && !extensions.is_empty()
                    {
                        *selected_extension = (*selected_extension + 1) % extensions.len();
                    }
                    ExplorerOutcome::Dirty
                }
                KeyCode::Home => {
                    if let ExplorerMode::SaveAs {
                        selected_extension, ..
                    } = &mut self.mode
                    {
                        *selected_extension = 0;
                    }
                    ExplorerOutcome::Dirty
                }
                KeyCode::End => {
                    if let ExplorerMode::SaveAs {
                        selected_extension,
                        extensions,
                        ..
                    } = &mut self.mode
                        && !extensions.is_empty()
                    {
                        *selected_extension = extensions.len() - 1;
                    }
                    ExplorerOutcome::Dirty
                }
                KeyCode::Enter | KeyCode::Char(' ') if !is_repeat => {
                    self.sub_dialog = SubDialog::None;
                    self.sync_filename_extension();
                    ExplorerOutcome::Dirty
                }
                _ => ExplorerOutcome::None,
            },
            SubDialog::OverwriteConfirm {
                target,
                focus_replace,
            } => {
                let target_clone = target.clone();
                let replacing = *focus_replace;
                match key.code {
                    KeyCode::Esc | KeyCode::Char('n' | 'N') => {
                        self.sub_dialog = SubDialog::None;
                        ExplorerOutcome::Dirty
                    }
                    KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Tab
                    | KeyCode::BackTab
                    | KeyCode::Char('h')
                    | KeyCode::Char('l') => {
                        *focus_replace = !*focus_replace;
                        ExplorerOutcome::Dirty
                    }
                    KeyCode::Enter | KeyCode::Char(' ') if !is_repeat => {
                        self.sub_dialog = SubDialog::None;
                        if replacing {
                            self.finalize_confirm(vec![target_clone], false)
                        } else {
                            ExplorerOutcome::Dirty
                        }
                    }
                    _ => ExplorerOutcome::None,
                }
            }
            SubDialog::NewFolder => match key.code {
                KeyCode::Esc => {
                    self.sub_dialog = SubDialog::None;
                    ExplorerOutcome::Dirty
                }
                KeyCode::Enter if !is_repeat => self.submit_new_folder(),
                _ => {
                    if self.mkdir_input.handle_key(key) {
                        ExplorerOutcome::Dirty
                    } else {
                        ExplorerOutcome::None
                    }
                }
            },
        }
    }

    fn handle_text_edit_key(
        &mut self,
        field: TextField,
        key: KeyEvent,
        frame: Rect,
    ) -> ExplorerOutcome {
        let is_repeat = key.kind == KeyEventKind::Repeat;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);

        match field {
            TextField::Filter => match key.code {
                KeyCode::Esc => {
                    self.focus = ExplorerFocus::Navigation(Pane::List);
                    self.status_hint = None;
                    ExplorerOutcome::Dirty
                }
                KeyCode::Enter if !is_repeat => {
                    self.focus = ExplorerFocus::Navigation(Pane::List);
                    self.status_hint = None;
                    ExplorerOutcome::Dirty
                }
                KeyCode::Tab | KeyCode::BackTab if !is_repeat => {
                    self.focus = ExplorerFocus::Navigation(Pane::List);
                    ExplorerOutcome::Dirty
                }
                KeyCode::Down => {
                    self.move_list_by(1);
                    self.stop_audition_or_dirty()
                }
                KeyCode::Char(c) if ctrl && !alt && c.eq_ignore_ascii_case(&'n') => {
                    self.move_list_by(1);
                    self.stop_audition_or_dirty()
                }
                KeyCode::Up => {
                    self.move_list_by(-1);
                    self.stop_audition_or_dirty()
                }
                KeyCode::PageDown => {
                    let page = (layout::compute(frame, self).list_rows.height as isize).max(1);
                    self.move_list_by(page);
                    self.stop_audition_or_dirty()
                }
                KeyCode::PageUp => {
                    let page = (layout::compute(frame, self).list_rows.height as isize).max(1);
                    self.move_list_by(-page);
                    self.stop_audition_or_dirty()
                }
                KeyCode::Char(c) if ctrl && !alt && c.eq_ignore_ascii_case(&'p') => {
                    self.move_list_by(-1);
                    self.stop_audition_or_dirty()
                }
                _ => {
                    if self.filter_input.handle_key(key) {
                        self.rebuild_visible_rows();
                        self.request_preview_for_selection(true);
                        self.stop_audition_or_dirty()
                    } else {
                        ExplorerOutcome::None
                    }
                }
            },
            TextField::PathBar => match key.code {
                KeyCode::Esc => {
                    self.path_input
                        .set_text(self.current_dir.display().to_string());
                    self.path_completions.clear();
                    self.path_completion_idx = None;
                    self.error_message = None;
                    self.status_hint = None;
                    self.focus = ExplorerFocus::Navigation(Pane::List);
                    ExplorerOutcome::Dirty
                }
                KeyCode::Tab | KeyCode::BackTab if !is_repeat => {
                    let backwards = key.code == KeyCode::BackTab || shift;
                    self.complete_path_bar(backwards);
                    ExplorerOutcome::Dirty
                }
                KeyCode::Enter if !is_repeat => self.submit_path_bar(),
                _ => {
                    if self.path_input.handle_key(key) {
                        self.path_completions.clear();
                        self.path_completion_idx = None;
                        self.error_message = None;
                        self.status_hint = None;
                        ExplorerOutcome::Dirty
                    } else {
                        ExplorerOutcome::None
                    }
                }
            },
            TextField::Filename => match key.code {
                KeyCode::Esc => {
                    self.focus = ExplorerFocus::Navigation(Pane::List);
                    self.status_hint = Some(
                        "Esc again to close · Click file name or press Tab to edit".to_owned(),
                    );
                    ExplorerOutcome::Dirty
                }
                KeyCode::Up => {
                    self.focus = ExplorerFocus::Navigation(Pane::List);
                    self.status_hint = None;
                    ExplorerOutcome::Dirty
                }
                KeyCode::Down if alt && !ctrl && self.save_extensions().len() > 1 && !is_repeat => {
                    self.sub_dialog = SubDialog::ExtensionDropdown;
                    ExplorerOutcome::Dirty
                }
                KeyCode::Tab | KeyCode::BackTab if !is_repeat => {
                    let dir = if key.code == KeyCode::BackTab || shift {
                        -1
                    } else {
                        1
                    };
                    self.cycle_pane(frame, dir);
                    self.status_hint = None;
                    ExplorerOutcome::Dirty
                }
                KeyCode::Enter if !is_repeat => self.confirm_save_as(),
                _ => {
                    if self.filename_input.handle_key(key) {
                        self.error_message = None;
                        ExplorerOutcome::Dirty
                    } else {
                        ExplorerOutcome::None
                    }
                }
            },
        }
    }

    fn handle_navigation_esc(&mut self, frame: Rect) -> ExplorerOutcome {
        self.error_message = None;
        self.status_hint = None;
        // Layer 1b: Responsive Medium/Narrow drawers close back to List before dismissing modal.
        let tier = layout::compute(frame, self).tier;
        if matches!(
            tier,
            layout::LayoutTier::Medium | layout::LayoutTier::Narrow
        ) && self.sidebar_drawer_open
        {
            self.sidebar_drawer_open = false;
            self.focus = ExplorerFocus::Navigation(Pane::List);
            return ExplorerOutcome::Dirty;
        }
        if matches!(tier, layout::LayoutTier::Narrow) && self.preview_drawer_open {
            self.preview_drawer_open = false;
            self.focus = ExplorerFocus::Navigation(Pane::List);
            return ExplorerOutcome::Dirty;
        }
        // Layer 2: Visual range select
        if self.visual_anchor.take().is_some() {
            return ExplorerOutcome::Dirty;
        }
        // Layer 3: Standing filter (retains multi-marks!)
        if !self.filter_input.is_empty() {
            let keep = self.selected_entry().map(|e| e.path.clone());
            self.filter_input.clear();
            self.rebuild_visible_rows();
            if let Some(path) = keep {
                self.select_path_if_visible(&path);
            }
            self.request_preview_for_selection(true);
            return self.stop_audition_or_dirty();
        }
        // Layer 4: Multi-marks
        if !self.marked_paths.is_empty() {
            let count = self.marked_paths.len();
            self.marked_paths.clear();
            self.status_hint = Some(format!("Cleared {count} selections · Esc again to close"));
            return ExplorerOutcome::Dirty;
        }
        // Layer 5: Dismiss modal cleanly
        self.auditioning_path = None;
        ExplorerOutcome::Dismissed
    }

    fn handle_sidebar_key(
        &mut self,
        key: KeyEvent,
        frame: Rect,
        is_repeat: bool,
    ) -> ExplorerOutcome {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if alt {
            return ExplorerOutcome::None;
        }
        let len = self.places.items.len();
        let page = layout::compute(frame, self)
            .sidebar_list
            .map_or(6, |r| r.height as usize)
            .max(1);
        if ctrl {
            return match key.code {
                KeyCode::Char(c) if c.eq_ignore_ascii_case(&'d') => {
                    if len > 0 {
                        self.sidebar_selected =
                            (self.sidebar_selected + (page / 2).max(1)).min(len - 1);
                        self.follow_sidebar_selection = true;
                    }
                    ExplorerOutcome::Dirty
                }
                KeyCode::Char(c) if c.eq_ignore_ascii_case(&'u') => {
                    self.sidebar_selected = self.sidebar_selected.saturating_sub((page / 2).max(1));
                    self.follow_sidebar_selection = true;
                    ExplorerOutcome::Dirty
                }
                _ => ExplorerOutcome::None,
            };
        }
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => {
                if len > 0 && self.sidebar_selected + 1 < len {
                    self.sidebar_selected += 1;
                    self.follow_sidebar_selection = true;
                }
                ExplorerOutcome::Dirty
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.sidebar_selected = self.sidebar_selected.saturating_sub(1);
                self.follow_sidebar_selection = true;
                ExplorerOutcome::Dirty
            }
            KeyCode::PageDown => {
                if len > 0 {
                    self.sidebar_selected = (self.sidebar_selected + page).min(len - 1);
                    self.follow_sidebar_selection = true;
                }
                ExplorerOutcome::Dirty
            }
            KeyCode::PageUp => {
                self.sidebar_selected = self.sidebar_selected.saturating_sub(page);
                self.follow_sidebar_selection = true;
                ExplorerOutcome::Dirty
            }
            KeyCode::Home => {
                self.sidebar_selected = 0;
                self.follow_sidebar_selection = true;
                ExplorerOutcome::Dirty
            }
            KeyCode::End | KeyCode::Char('G') => {
                if len > 0 {
                    self.sidebar_selected = len - 1;
                    self.follow_sidebar_selection = true;
                }
                ExplorerOutcome::Dirty
            }
            KeyCode::Char('g') if !is_repeat => {
                self.pending_prefix = PendingPrefix::G;
                self.status_hint = Some("g… (gg top)".to_owned());
                ExplorerOutcome::Dirty
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') if !is_repeat => {
                if let Some(place) = self.places.items.get(self.sidebar_selected).cloned() {
                    self.follow_sidebar_selection = true;
                    self.sidebar_drawer_open = false;
                    self.preview_drawer_open = false;
                    self.navigate_to(place.path, true);
                    self.focus = ExplorerFocus::Navigation(Pane::List);
                    return self.stop_audition_or_dirty();
                }
                ExplorerOutcome::None
            }
            _ => ExplorerOutcome::None,
        }
    }

    fn handle_list_key(&mut self, key: KeyEvent, frame: Rect, is_repeat: bool) -> ExplorerOutcome {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let layout = layout::compute(frame, self);
        let page = (layout.list_rows.height as isize).max(1);

        if ctrl && !alt {
            match key.code {
                KeyCode::Char(c) if c.eq_ignore_ascii_case(&'d') => {
                    self.move_list_by((page / 2).max(1));
                    return self.stop_audition_or_dirty();
                }
                KeyCode::Char(c) if c.eq_ignore_ascii_case(&'u') => {
                    self.move_list_by(-((page / 2).max(1)));
                    return self.stop_audition_or_dirty();
                }
                KeyCode::Char(c)
                    if !is_repeat
                        && c.eq_ignore_ascii_case(&'a')
                        && self.mode.allows_multi_select() =>
                {
                    self.toggle_mark_all_visible();
                    return ExplorerOutcome::Dirty;
                }
                _ => return ExplorerOutcome::None,
            }
        }

        if alt {
            return ExplorerOutcome::None;
        }

        match key.code {
            KeyCode::Down | KeyCode::Char('j') => {
                self.move_list_by(1);
                self.stop_audition_or_dirty()
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.move_list_by(-1);
                self.stop_audition_or_dirty()
            }
            KeyCode::PageDown => {
                self.move_list_by(page);
                self.stop_audition_or_dirty()
            }
            KeyCode::PageUp => {
                self.move_list_by(-page);
                self.stop_audition_or_dirty()
            }
            KeyCode::Home => {
                self.move_list_to(0);
                self.stop_audition_or_dirty()
            }
            KeyCode::End | KeyCode::Char('G') => {
                if !self.visible_rows.is_empty() {
                    self.move_list_to(self.visible_rows.len() - 1);
                }
                self.stop_audition_or_dirty()
            }
            KeyCode::Char('g') if !is_repeat => {
                self.pending_prefix = PendingPrefix::G;
                self.status_hint = Some("g… (gg top)".to_owned());
                ExplorerOutcome::Dirty
            }
            // Horizontal tree navigation: `l` / `→` ALWAYS enters a directory (never confirms!).
            KeyCode::Right | KeyCode::Char('l') if !is_repeat => {
                if let Some(entry) = self.selected_entry().cloned()
                    && entry.is_dir()
                {
                    self.navigate_to(entry.path, true);
                    return self.stop_audition_or_dirty();
                }
                ExplorerOutcome::None
            }
            // `h` / `←` / `-` ALWAYS ascends to parent directory (`Backspace` handled globally).
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Char('-') if !is_repeat => {
                if self.go_up() {
                    self.stop_audition_or_dirty()
                } else {
                    ExplorerOutcome::None
                }
            }
            // Primary Enter action (mode-aware, zero ambiguity)
            KeyCode::Enter if !is_repeat => self.handle_list_enter(),
            // Multi-select (`ImportSample` mode)
            KeyCode::Char('m') if !is_repeat => {
                if !self.mode.allows_multi_select() {
                    self.status_hint =
                        Some("Multi-select is only available when importing samples".to_owned());
                    return ExplorerOutcome::Dirty;
                }
                if self.visual_anchor.is_some() {
                    self.commit_visual_range();
                    ExplorerOutcome::Dirty
                } else if self.toggle_mark_selected() {
                    self.stop_audition_or_dirty()
                } else {
                    ExplorerOutcome::Dirty
                }
            }
            KeyCode::Char('v') | KeyCode::Char('V') if !is_repeat => {
                if !self.mode.allows_multi_select() {
                    self.status_hint =
                        Some("Multi-select is only available when importing samples".to_owned());
                    return ExplorerOutcome::Dirty;
                }
                if self.visual_anchor.is_some() {
                    self.commit_visual_range();
                } else if !self.visible_rows.is_empty() {
                    self.visual_anchor = Some(self.list_selected);
                    self.status_hint = Some(
                        "Visual select · j/k extend · m commit · Enter import · Esc cancel"
                            .to_owned(),
                    );
                }
                ExplorerOutcome::Dirty
            }
            KeyCode::Char('u') if !is_repeat => {
                if self.mode.allows_multi_select() && !self.marked_paths.is_empty() {
                    self.marked_paths.clear();
                    self.visual_anchor = None;
                    self.status_hint = Some("Cleared all selections".to_owned());
                    return ExplorerOutcome::Dirty;
                }
                ExplorerOutcome::None
            }
            // Normie-safe hint on unbound printable keys (never bind bare `q`!)
            KeyCode::Char(_) if !is_repeat => {
                self.status_hint = Some(
                    "Press / or Ctrl+F to filter · ↑↓/jk navigate · ? keys · Esc close".to_owned(),
                );
                ExplorerOutcome::Dirty
            }
            _ => ExplorerOutcome::None,
        }
    }

    fn handle_preview_key(&mut self, key: KeyEvent, is_repeat: bool) -> ExplorerOutcome {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if alt {
            return ExplorerOutcome::None;
        }
        if ctrl {
            return match key.code {
                KeyCode::Char(c) if c.eq_ignore_ascii_case(&'d') => {
                    self.scroll_preview_body(10);
                    ExplorerOutcome::Dirty
                }
                KeyCode::Char(c) if c.eq_ignore_ascii_case(&'u') => {
                    self.scroll_preview_body(-10);
                    ExplorerOutcome::Dirty
                }
                _ => ExplorerOutcome::None,
            };
        }
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => {
                self.scroll_preview_body(1);
                ExplorerOutcome::Dirty
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.scroll_preview_body(-1);
                ExplorerOutcome::Dirty
            }
            KeyCode::PageDown => {
                self.scroll_preview_body(10);
                ExplorerOutcome::Dirty
            }
            KeyCode::PageUp => {
                self.scroll_preview_body(-10);
                ExplorerOutcome::Dirty
            }
            KeyCode::Home => {
                self.preview_body_scroll = 0;
                ExplorerOutcome::Dirty
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.preview_body_scroll = self.preview_doc.body.len().saturating_sub(1);
                ExplorerOutcome::Dirty
            }
            KeyCode::Char('g') if !is_repeat => {
                self.pending_prefix = PendingPrefix::G;
                ExplorerOutcome::Dirty
            }
            KeyCode::Left | KeyCode::Char('h') if !is_repeat => {
                self.preview_drawer_open = false;
                self.focus = ExplorerFocus::Navigation(Pane::List);
                ExplorerOutcome::Dirty
            }
            KeyCode::Enter if !is_repeat => {
                if let Some(parent) = self.preview_path.clone()
                    && let Some(item) = self.preview_doc.items.get(self.preview_sub_index).cloned()
                {
                    return ExplorerOutcome::ConfirmedSubItem {
                        parent,
                        item_path: item.path,
                    };
                }
                ExplorerOutcome::None
            }
            _ => ExplorerOutcome::None,
        }
    }

    // -----------------------------------------------------------------------
    // 100% GUI Mouse Parity (including G203 Back/Forward side buttons)
    // -----------------------------------------------------------------------

    fn handle_mouse(
        &mut self,
        mouse: ExplorerMouseEvent,
        frame: Rect,
        now_ms: u64,
    ) -> ExplorerOutcome {
        let layout = layout::compute(frame, self);
        let x = mouse.column;
        let y = mouse.row;
        let shift = mouse.modifiers.contains(KeyModifiers::SHIFT);
        let ctrl = mouse.modifiers.contains(KeyModifiers::CONTROL)
            || mouse.modifiers.contains(KeyModifiers::SUPER);

        match mouse.kind {
            // Hardware Mouse Back / Forward side buttons (Logitech G203 XButton1/2, SGR 8/9)!
            ExplorerMouseKind::Down(ExplorerMouseButton::Back) => {
                if !matches!(self.sub_dialog, SubDialog::None) {
                    return ExplorerOutcome::None;
                }
                if self.go_back() {
                    return self.stop_audition_or_dirty();
                }
                ExplorerOutcome::None
            }
            ExplorerMouseKind::Down(ExplorerMouseButton::Forward) => {
                if !matches!(self.sub_dialog, SubDialog::None) {
                    return ExplorerOutcome::None;
                }
                if self.go_forward() {
                    return self.stop_audition_or_dirty();
                }
                ExplorerOutcome::None
            }
            ExplorerMouseKind::Up(ExplorerMouseButton::Back | ExplorerMouseButton::Forward) => {
                ExplorerOutcome::None
            }

            // Hover highlight tracking (NEVER moves keyboard selection or triggers audio!)
            ExplorerMouseKind::Moved => {
                let target = layout.hit_test(x, y);
                let new_hover = if matches!(target, HitTarget::Backdrop | HitTarget::SubDialogBody)
                    || !self.is_target_enabled(target)
                {
                    None
                } else {
                    Some(target)
                };
                if new_hover != self.hovered {
                    self.hovered = new_hover;
                    return ExplorerOutcome::Dirty;
                }
                ExplorerOutcome::None
            }

            // Hover-based per-pane scroll wheel
            ExplorerMouseKind::ScrollUp | ExplorerMouseKind::ScrollDown => {
                if !matches!(self.sub_dialog, SubDialog::None) {
                    return ExplorerOutcome::None;
                }
                let down = matches!(mouse.kind, ExplorerMouseKind::ScrollDown);
                if layout.is_over_sidebar(x, y) {
                    let max_scroll = self
                        .sidebar_visual_rows()
                        .len()
                        .saturating_sub(layout.sidebar_list.map_or(1, |r| r.height as usize));
                    self.sidebar_scroll = if down {
                        (self.sidebar_scroll + WHEEL_LINES).min(max_scroll)
                    } else {
                        self.sidebar_scroll.saturating_sub(WHEEL_LINES)
                    };
                    self.follow_sidebar_selection = false;
                    return ExplorerOutcome::Dirty;
                }
                if layout.is_over_list(x, y) {
                    let view_h = layout.list_rows.height.max(1) as usize;
                    let max_scroll = self.visible_rows.len().saturating_sub(view_h);
                    self.list_scroll = if down {
                        (self.list_scroll + WHEEL_LINES).min(max_scroll)
                    } else {
                        self.list_scroll.saturating_sub(WHEEL_LINES)
                    };
                    self.follow_list_selection = false;
                    return ExplorerOutcome::Dirty;
                }
                if let Some(items_r) = layout.preview_items
                    && layout::rect_contains(items_r, x, y)
                {
                    let max_scroll = self
                        .preview_doc
                        .items
                        .len()
                        .saturating_sub(items_r.height.max(1) as usize);
                    self.preview_items_scroll = if down {
                        (self.preview_items_scroll + 1).min(max_scroll)
                    } else {
                        self.preview_items_scroll.saturating_sub(1)
                    };
                    return ExplorerOutcome::Dirty;
                }
                if layout.is_over_preview(x, y) {
                    self.scroll_preview_body(if down {
                        WHEEL_LINES as isize
                    } else {
                        -(WHEEL_LINES as isize)
                    });
                    return ExplorerOutcome::Dirty;
                }
                // Wheel over backdrop is swallowed so Studio behind it never scrolls!
                ExplorerOutcome::None
            }

            ExplorerMouseKind::ScrollLeft => {
                if !matches!(self.sub_dialog, SubDialog::None) {
                    return ExplorerOutcome::None;
                }
                if layout::rect_contains(layout.nav_bar, x, y) && self.go_back() {
                    return self.stop_audition_or_dirty();
                }
                ExplorerOutcome::None
            }
            ExplorerMouseKind::ScrollRight => {
                if !matches!(self.sub_dialog, SubDialog::None) {
                    return ExplorerOutcome::None;
                }
                if layout::rect_contains(layout.nav_bar, x, y) && self.go_forward() {
                    return self.stop_audition_or_dirty();
                }
                ExplorerOutcome::None
            }

            ExplorerMouseKind::Down(ExplorerMouseButton::Left) => {
                let target = layout.hit_test(x, y);
                self.pressed_target = Some(target);
                self.error_message = None;
                self.status_hint = None;

                // If an inline sub-dialog is open, clicking outside its box dismisses ONLY the sub-dialog.
                if !matches!(self.sub_dialog, SubDialog::None) {
                    let inside_sub = layout
                        .sub_dialog_rect
                        .or(layout.ext_dropdown_rect)
                        .is_some_and(|r| layout::rect_contains(r, x, y));
                    if !inside_sub {
                        self.sub_dialog = SubDialog::None;
                        self.pressed_target = None;
                        return ExplorerOutcome::Dirty;
                    }
                    if target == HitTarget::NewFolderInput
                        && let Some(r) = layout.sub_dialog_rect
                    {
                        let rel = x.saturating_sub(r.x + 2) as usize;
                        self.mkdir_input.click_at(rel, shift);
                        return ExplorerOutcome::Dirty;
                    }
                    return ExplorerOutcome::Dirty;
                }

                // Immediate press actions for list/sidebar/inputs/scrollbar (standard desktop feel!)
                match target {
                    HitTarget::Backdrop => {
                        // Dismiss immediately on fresh backdrop press (drag-out guard:
                        // only closes because mouse-down itself landed on Backdrop!).
                        self.auditioning_path = None;
                        ExplorerOutcome::Dismissed
                    }
                    HitTarget::FileListScrollbar => {
                        self.dragging_scrollbar = true;
                        self.scroll_from_scrollbar_y(&layout, y);
                        ExplorerOutcome::Dirty
                    }
                    HitTarget::PathBarInput => {
                        let was_editing = self.is_editing_path();
                        self.enter_path_bar();
                        // First click selects the full path (standard browser/Finder UX);
                        // clicking again places the caret or starts a drag selection.
                        if was_editing {
                            let rel = x.saturating_sub(layout.path_bar_rect.x + 1) as usize;
                            if self.is_double_click(target, now_ms) {
                                self.path_input.select_all();
                            } else {
                                self.path_input.click_at(rel, shift);
                            }
                            self.dragging_input = Some(TextField::PathBar);
                        }
                        ExplorerOutcome::Dirty
                    }
                    HitTarget::SearchInput => {
                        let was_focused = self.focus == ExplorerFocus::TextEdit(TextField::Filter);
                        self.focus = ExplorerFocus::TextEdit(TextField::Filter);
                        let rel = x.saturating_sub(layout.search_box_rect.x + 2) as usize;
                        if self.is_double_click(target, now_ms) && was_focused {
                            self.filter_input.select_all();
                        } else {
                            self.filter_input.click_at(rel, shift);
                        }
                        self.dragging_input = Some(TextField::Filter);
                        ExplorerOutcome::Dirty
                    }
                    HitTarget::SaveFilenameInput => {
                        let was_focused =
                            self.focus == ExplorerFocus::TextEdit(TextField::Filename);
                        self.focus = ExplorerFocus::TextEdit(TextField::Filename);
                        if let Some(r) = layout.save_input {
                            let rel = x.saturating_sub(r.x) as usize;
                            if self.is_double_click(target, now_ms) && was_focused {
                                self.filename_input.select_all();
                            } else {
                                self.filename_input.click_at(rel, shift);
                            }
                        }
                        self.dragging_input = Some(TextField::Filename);
                        ExplorerOutcome::Dirty
                    }
                    HitTarget::SidebarRow(place_idx) => {
                        if let Some(place) = self.places.items.get(place_idx).cloned() {
                            self.sidebar_selected = place_idx;
                            self.follow_sidebar_selection = true;
                            self.sidebar_drawer_open = false;
                            self.preview_drawer_open = false;
                            self.navigate_to(place.path, true);
                            self.focus = ExplorerFocus::Navigation(Pane::List);
                            return self.stop_audition_or_dirty();
                        }
                        ExplorerOutcome::None
                    }
                    HitTarget::FileListRow(vis_idx) => {
                        self.focus = ExplorerFocus::Navigation(Pane::List);
                        let is_dbl = self.is_double_click(target, now_ms);
                        let prev_selected = self.list_selected;
                        let target_idx = vis_idx.min(self.visible_rows.len().saturating_sub(1));
                        self.list_selected = target_idx;
                        self.follow_list_selection = true;

                        // Desktop multi-select (`Ctrl/Cmd+Click` toggles, `Shift+Click` ranges).
                        if self.mode.allows_multi_select() && !is_dbl {
                            if ctrl {
                                if let Some(entry) = self.entry_at_visible(target_idx).cloned()
                                    && (entry.is_dir() || entry.matches_filter)
                                {
                                    if !self.marked_paths.remove(&entry.path) {
                                        self.marked_paths.insert(entry.path);
                                    }
                                    self.visual_anchor = None;
                                }
                            } else if shift {
                                let lo = prev_selected.min(target_idx);
                                let hi = prev_selected.max(target_idx);
                                for idx in lo..=hi {
                                    if let Some(entry) = self.entry_at_visible(idx)
                                        && (entry.is_dir() || entry.matches_filter)
                                    {
                                        self.marked_paths.insert(entry.path.clone());
                                    }
                                }
                                self.visual_anchor = None;
                            }
                        }

                        if self.mode.is_save_as()
                            && let Some(entry) = self.selected_entry().cloned()
                            && !entry.is_dir()
                        {
                            self.filename_input.set_text(entry.name.clone());
                            self.sync_extension_from_filename(&entry.name);
                            self.request_preview_for_selection(true);
                            if is_dbl {
                                return self.confirm_save_as();
                            }
                            return self.stop_audition_or_dirty();
                        }
                        self.request_preview_for_selection(true);
                        if is_dbl {
                            return self.handle_list_enter();
                        }
                        self.stop_audition_or_dirty()
                    }
                    HitTarget::PreviewItemRow(item_idx) => {
                        let is_dbl = self.is_double_click(target, now_ms);
                        self.focus = ExplorerFocus::Navigation(Pane::Preview);
                        if item_idx < self.preview_doc.items.len() {
                            if is_dbl
                                && let Some(parent) = self.preview_path.clone()
                                && let Some(item) = self.preview_doc.items.get(item_idx).cloned()
                            {
                                return ExplorerOutcome::ConfirmedSubItem {
                                    parent,
                                    item_path: item.path,
                                };
                            }
                            if item_idx != self.preview_sub_index {
                                self.preview_sub_index = item_idx;
                                self.preview_body_scroll = 0;
                                self.request_preview_for_selection(false);
                                return self.stop_audition_or_dirty();
                            }
                        }
                        ExplorerOutcome::Dirty
                    }
                    _ => ExplorerOutcome::Dirty,
                }
            }

            ExplorerMouseKind::Drag(ExplorerMouseButton::Left) => {
                if self.dragging_scrollbar {
                    self.scroll_from_scrollbar_y(&layout, y);
                    return ExplorerOutcome::Dirty;
                }
                if let Some(field) = self.dragging_input {
                    match field {
                        TextField::Filter => {
                            let rel = x.saturating_sub(layout.search_box_rect.x + 2) as usize;
                            self.filter_input.click_at(rel, true);
                        }
                        TextField::PathBar => {
                            let rel = x.saturating_sub(layout.path_bar_rect.x + 1) as usize;
                            self.path_input.click_at(rel, true);
                        }
                        TextField::Filename => {
                            if let Some(r) = layout.save_input {
                                let rel = x.saturating_sub(r.x) as usize;
                                self.filename_input.click_at(rel, true);
                            }
                        }
                    }
                    return ExplorerOutcome::Dirty;
                }
                ExplorerOutcome::None
            }

            // Buttons activate on mouse-up inside the SAME target (dragging off cancels safely!).
            ExplorerMouseKind::Up(ExplorerMouseButton::Left) => {
                self.dragging_scrollbar = false;
                self.dragging_input = None;
                let pressed = self.pressed_target.take();
                let released = layout.hit_test(x, y);
                if pressed != Some(released) || !self.is_target_enabled(released) {
                    return ExplorerOutcome::None;
                }
                self.activate_button_target(released, frame)
            }

            _ => ExplorerOutcome::None,
        }
    }

    fn activate_button_target(&mut self, target: HitTarget, frame: Rect) -> ExplorerOutcome {
        match target {
            HitTarget::HelpButton => {
                self.sub_dialog = if matches!(self.sub_dialog, SubDialog::Help) {
                    SubDialog::None
                } else {
                    SubDialog::Help
                };
                ExplorerOutcome::Dirty
            }
            HitTarget::HelpClose => {
                self.sub_dialog = SubDialog::None;
                ExplorerOutcome::Dirty
            }
            HitTarget::CloseButton | HitTarget::CancelButton => {
                self.auditioning_path = None;
                ExplorerOutcome::Dismissed
            }
            HitTarget::NavBack => {
                if self.go_back() {
                    self.stop_audition_or_dirty()
                } else {
                    ExplorerOutcome::None
                }
            }
            HitTarget::NavForward => {
                if self.go_forward() {
                    self.stop_audition_or_dirty()
                } else {
                    ExplorerOutcome::None
                }
            }
            HitTarget::NavUp => {
                if self.go_up() {
                    self.stop_audition_or_dirty()
                } else {
                    ExplorerOutcome::None
                }
            }
            HitTarget::BreadcrumbSegment(idx) => {
                let target_path = self.path_for_breadcrumb(idx);
                if target_path != self.current_dir {
                    self.navigate_to(target_path, true);
                    return self.stop_audition_or_dirty();
                }
                ExplorerOutcome::None
            }
            HitTarget::SearchClear => {
                self.filter_input.clear();
                self.rebuild_visible_rows();
                self.request_preview_for_selection(true);
                self.stop_audition_or_dirty()
            }
            HitTarget::FilterBadge => {
                self.toggle_all_files_filter();
                ExplorerOutcome::Dirty
            }
            HitTarget::ToggleHidden => {
                self.show_hidden = !self.show_hidden;
                self.rebuild_visible_rows();
                self.request_preview_for_selection(true);
                self.stop_audition_or_dirty()
            }
            HitTarget::ToggleSidebar => {
                self.toggle_sidebar(frame);
                ExplorerOutcome::Dirty
            }
            HitTarget::TogglePreview => {
                self.toggle_preview(frame);
                ExplorerOutcome::Dirty
            }
            HitTarget::SortHeader(col) => {
                self.sort = self.sort.click_column(col);
                self.rebuild_visible_rows();
                ExplorerOutcome::Dirty
            }
            HitTarget::PreviewAudioToggle => self.trigger_manual_audition(),
            HitTarget::SaveExtensionPicker => {
                self.sub_dialog = if matches!(self.sub_dialog, SubDialog::ExtensionDropdown) {
                    SubDialog::None
                } else {
                    SubDialog::ExtensionDropdown
                };
                ExplorerOutcome::Dirty
            }
            HitTarget::SaveExtensionOption(idx) => {
                if let ExplorerMode::SaveAs {
                    selected_extension,
                    extensions,
                    ..
                } = &mut self.mode
                    && idx < extensions.len()
                {
                    *selected_extension = idx;
                }
                self.sub_dialog = SubDialog::None;
                self.sync_filename_extension();
                ExplorerOutcome::Dirty
            }
            HitTarget::NewFolderButton => {
                self.open_new_folder_dialog();
                ExplorerOutcome::Dirty
            }
            HitTarget::NewFolderConfirm => self.submit_new_folder(),
            HitTarget::NewFolderCancel => {
                self.sub_dialog = SubDialog::None;
                ExplorerOutcome::Dirty
            }
            HitTarget::OverwriteCancel => {
                self.sub_dialog = SubDialog::None;
                ExplorerOutcome::Dirty
            }
            HitTarget::OverwriteConfirm => {
                if let SubDialog::OverwriteConfirm { target, .. } =
                    std::mem::take(&mut self.sub_dialog)
                {
                    return self.finalize_confirm(vec![target], false);
                }
                ExplorerOutcome::Dirty
            }
            HitTarget::PrimaryActionButton => self.confirm_explicit_highlighted(),
            HitTarget::SecondaryActionButton => self.confirm_current_dir(),
            HitTarget::EmptyClearFilter => {
                self.filter_input.clear();
                self.rebuild_visible_rows();
                self.request_preview_for_selection(true);
                ExplorerOutcome::Dirty
            }
            HitTarget::EmptyShowAll => {
                if !self.filter.locked {
                    self.filter.show_all_override = true;
                    self.reapply_filter();
                }
                ExplorerOutcome::Dirty
            }
            HitTarget::EmptyGoUp => {
                if self.go_up() {
                    self.stop_audition_or_dirty()
                } else {
                    ExplorerOutcome::None
                }
            }
            HitTarget::EmptyGoBack => {
                if self.go_back() {
                    self.stop_audition_or_dirty()
                } else {
                    ExplorerOutcome::None
                }
            }
            _ => ExplorerOutcome::None,
        }
    }

    fn is_double_click(&mut self, target: HitTarget, now_ms: u64) -> bool {
        let matched = self.last_click.is_some_and(|(prev, prev_ms)| {
            prev == target && now_ms.saturating_sub(prev_ms) <= DOUBLE_CLICK_MS
        });
        if matched {
            self.last_click = None;
            true
        } else {
            self.last_click = Some((target, now_ms));
            false
        }
    }

    fn scroll_from_scrollbar_y(&mut self, layout: &ExplorerLayout, y: u16) {
        let Some(sb) = layout.list_scrollbar else {
            return;
        };
        if sb.height <= 1 {
            return;
        }
        let view_h = layout.list_rows.height.max(1) as usize;
        let max_scroll = self.visible_rows.len().saturating_sub(view_h);
        let rel = y.saturating_sub(sb.y).min(sb.height - 1) as usize;
        self.list_scroll = (rel * max_scroll) / (sb.height as usize - 1);
        self.follow_list_selection = false;
    }

    // -----------------------------------------------------------------------
    // Mode-Aware Confirmation Logic
    // -----------------------------------------------------------------------

    fn handle_list_enter(&mut self) -> ExplorerOutcome {
        // In ImportSample, if items are marked (or visual range active), Enter imports all!
        if self.mode.allows_multi_select() {
            if self.visual_anchor.is_some() {
                self.commit_visual_range();
            }
            if !self.marked_paths.is_empty() {
                let paths: Vec<PathBuf> = self.marked_paths.iter().cloned().collect();
                let all_dirs = paths.iter().all(|p| p.is_dir());
                return self.finalize_confirm(paths, all_dirs);
            }
        }

        let Some(entry) = self.selected_entry().cloned() else {
            if matches!(self.mode, ExplorerMode::SelectFolder) {
                return self.confirm_current_dir();
            }
            return ExplorerOutcome::None;
        };

        match &self.mode {
            ExplorerMode::OpenFile => {
                if entry.is_dir() {
                    self.navigate_to(entry.path, true);
                    self.stop_audition_or_dirty()
                } else if entry.matches_filter {
                    self.finalize_confirm(vec![entry.path], false)
                } else {
                    self.error_message = Some(format!(
                        "\"{}\" does not match the allowed file type",
                        entry.name
                    ));
                    ExplorerOutcome::Dirty
                }
            }
            ExplorerMode::OpenSet => {
                if entry.is_set_folder {
                    self.finalize_confirm(vec![entry.path], true)
                } else if entry.is_dir() {
                    self.navigate_to(entry.path, true);
                    self.stop_audition_or_dirty()
                } else if entry.matches_filter {
                    self.finalize_confirm(vec![entry.path], false)
                } else {
                    self.error_message =
                        Some("Select a folder marked [SET] or a supported score/export".to_owned());
                    ExplorerOutcome::Dirty
                }
            }
            ExplorerMode::ImportSample => {
                if entry.is_dir() {
                    self.navigate_to(entry.path, true);
                    self.stop_audition_or_dirty()
                } else if entry.matches_filter {
                    self.finalize_confirm(vec![entry.path], false)
                } else {
                    self.error_message = Some(format!(
                        "\"{}\" is not a supported audio sample",
                        entry.name
                    ));
                    ExplorerOutcome::Dirty
                }
            }
            ExplorerMode::SelectFolder => {
                if entry.is_dir() && entry.matches_filter {
                    self.navigate_to(entry.path, true);
                    self.stop_audition_or_dirty()
                } else {
                    self.confirm_current_dir()
                }
            }
            ExplorerMode::SaveAs { .. } => {
                if entry.is_dir() {
                    self.navigate_to(entry.path, true);
                    self.stop_audition_or_dirty()
                } else {
                    self.filename_input.set_text(entry.name);
                    self.filename_input.select_stem();
                    self.focus = ExplorerFocus::TextEdit(TextField::Filename);
                    ExplorerOutcome::Dirty
                }
            }
        }
    }

    /// Explicit confirm (`Ctrl+Enter` / `o` / Primary CTA button).
    fn confirm_explicit_highlighted(&mut self) -> ExplorerOutcome {
        if self.mode.is_save_as() {
            return self.confirm_save_as();
        }
        if self.mode.allows_multi_select() {
            if self.visual_anchor.is_some() {
                self.commit_visual_range();
            }
            if !self.marked_paths.is_empty() {
                let paths: Vec<PathBuf> = self.marked_paths.iter().cloned().collect();
                let all_dirs = paths.iter().all(|p| p.is_dir());
                return self.finalize_confirm(paths, all_dirs);
            }
        }

        if let Some(entry) = self.selected_entry().cloned() {
            match &self.mode {
                ExplorerMode::OpenFile => {
                    if !entry.is_dir() && entry.matches_filter {
                        return self.finalize_confirm(vec![entry.path], false);
                    }
                    self.error_message = Some("Choose a matching file".to_owned());
                    return ExplorerOutcome::Dirty;
                }
                ExplorerMode::OpenSet => {
                    if entry.is_set_folder {
                        return self.finalize_confirm(vec![entry.path], true);
                    }
                    if !entry.is_dir() && entry.matches_filter {
                        return self.finalize_confirm(vec![entry.path], false);
                    }
                    if self.current_dir_is_set {
                        return self.finalize_confirm(vec![self.current_dir.clone()], true);
                    }
                    self.error_message =
                        Some("Select a folder marked [SET] or a supported score/export".to_owned());
                    return ExplorerOutcome::Dirty;
                }
                ExplorerMode::ImportSample => {
                    if entry.is_dir() {
                        return self.finalize_confirm(vec![entry.path], true);
                    }
                    if entry.matches_filter {
                        return self.finalize_confirm(vec![entry.path], false);
                    }
                }
                ExplorerMode::SelectFolder => {
                    if entry.is_dir() && entry.matches_filter {
                        return self.finalize_confirm(vec![entry.path], true);
                    }
                    return self.confirm_current_dir();
                }
                ExplorerMode::SaveAs { .. } => unreachable!(),
            }
        }

        self.confirm_current_dir()
    }

    /// Confirm `self.current_dir` directly (`O` or Secondary CTA button).
    fn confirm_current_dir(&mut self) -> ExplorerOutcome {
        if self.mode.is_save_as() {
            return self.confirm_save_as();
        }
        if matches!(self.mode, ExplorerMode::OpenFile) {
            self.status_hint = Some("Choose a file to open".to_owned());
            return ExplorerOutcome::Dirty;
        }
        self.finalize_confirm(vec![self.current_dir.clone()], true)
    }

    fn confirm_save_as(&mut self) -> ExplorerOutcome {
        let name = match self.resolve_save_filename() {
            Ok(n) => n,
            Err(msg) => {
                self.error_message = Some(msg);
                return ExplorerOutcome::Dirty;
            }
        };
        let target = self.current_dir.join(&name);
        let confirm_overwrite = matches!(
            self.mode,
            ExplorerMode::SaveAs {
                confirm_overwrite: true,
                ..
            }
        );
        if confirm_overwrite && target.exists() {
            self.sub_dialog = SubDialog::OverwriteConfirm {
                target,
                focus_replace: false, // Safe default: Cancel focused!
            };
            return ExplorerOutcome::Dirty;
        }
        self.finalize_confirm(vec![target], false)
    }

    fn finalize_confirm(&mut self, paths: Vec<PathBuf>, is_dir: bool) -> ExplorerOutcome {
        let target = ConfirmTarget {
            paths: &paths,
            is_dir,
            mode: &self.mode,
        };
        if let Err(reason) = self.filter.validate(&target) {
            self.error_message = Some(reason);
            return ExplorerOutcome::Dirty;
        }
        self.auditioning_path = None;
        ExplorerOutcome::Confirmed(paths)
    }

    // -----------------------------------------------------------------------
    // Directory Navigation, History, Filtering & Sorting
    // -----------------------------------------------------------------------

    pub fn navigate_to(&mut self, target: PathBuf, push_history: bool) {
        if push_history && target != self.current_dir {
            self.back_stack.push(self.current_dir.clone());
            if self.back_stack.len() > MAX_HISTORY {
                self.back_stack.remove(0);
            }
            self.forward_stack.clear();
        }
        if target != self.current_dir {
            self.raw_entries.clear();
            self.visible_rows.clear();
            self.preview_path = None;
            self.preview_doc = PreviewDocument::default();
        }
        self.current_dir = target;
        self.path_input
            .set_text(self.current_dir.display().to_string());
        self.filter_input.clear();
        self.visual_anchor = None;
        self.list_selected = 0;
        self.list_scroll = 0;
        self.follow_list_selection = true;
        self.current_dir_is_set = false;
        self.preview_sub_index = 0;
        self.preview_items_scroll = 0;
        self.preview_body_scroll = 0;
        self.error_message = None;
        self.status_hint = None;
        self.reload_current_dir();
    }

    fn go_back(&mut self) -> bool {
        let Some(prev) = self.back_stack.pop() else {
            return false;
        };
        self.forward_stack.push(self.current_dir.clone());
        self.pending_highlight = Some(self.current_dir.clone());
        self.navigate_to(prev, false);
        true
    }

    fn go_forward(&mut self) -> bool {
        let Some(next) = self.forward_stack.pop() else {
            return false;
        };
        self.back_stack.push(self.current_dir.clone());
        self.navigate_to(next, false);
        true
    }

    fn go_up(&mut self) -> bool {
        let Some(parent) = self.current_dir.parent().map(Path::to_path_buf) else {
            return false;
        };
        if parent == self.current_dir {
            return false;
        }
        // Highlight the directory we just exited so the user never loses their place!
        self.pending_highlight = Some(self.current_dir.clone());
        self.navigate_to(parent, true);
        true
    }

    fn reload_current_dir(&mut self) {
        self.dir_gen = self.dir_gen.wrapping_add(1);
        self.dir_error = None;
        if let Some(worker) = &self.worker {
            self.dir_loading = true;
            worker.request_dir(
                self.dir_gen,
                self.current_dir.clone(),
                self.max_dir_entries,
                self.filter.clone(),
            );
        } else {
            let (entries, truncated, dir_is_set, error) =
                read_directory_bounded(&self.current_dir, self.max_dir_entries, &self.filter);
            self.apply_loaded_dir(entries, truncated, dir_is_set, error);
        }
    }

    fn apply_loaded_dir(
        &mut self,
        entries: Vec<DirEntry>,
        truncated: bool,
        dir_is_set: bool,
        error: Option<String>,
    ) {
        let keep_path = self
            .pending_highlight
            .take()
            .or_else(|| self.selected_entry().map(|e| e.path.clone()));
        self.raw_entries = entries;
        self.dir_truncated = truncated;
        self.dir_loading = false;
        self.current_dir_is_set = dir_is_set;
        self.dir_error = error;
        self.rebuild_visible_rows();
        if let Some(path) = keep_path {
            self.select_path_if_visible(&path);
        }
        self.request_preview_for_selection(true);
    }

    fn reapply_filter(&mut self) {
        for entry in &mut self.raw_entries {
            entry.matches_filter = self.filter.matches_entry(entry);
        }
        self.rebuild_visible_rows();
        self.request_preview_for_selection(true);
    }

    fn rebuild_visible_rows(&mut self) {
        let query = self.filter_input.text().trim();
        let mut hidden_by_filter = 0usize;
        let mut scored: Vec<(i32, usize, Vec<usize>)> = Vec::new();

        for (idx, entry) in self.raw_entries.iter().enumerate() {
            if entry.is_hidden && !self.show_hidden {
                continue;
            }
            if !self.filter.should_show(entry) {
                hidden_by_filter += 1;
                continue;
            }
            if query.is_empty() {
                scored.push((0, idx, Vec::new()));
            } else if let Some((score, positions)) = fuzzy_match(query, &entry.name) {
                scored.push((score, idx, positions));
            }
        }

        let sort = self.sort;
        let entries = &self.raw_entries;
        let prefer_sets = matches!(self.mode, ExplorerMode::OpenSet);

        scored.sort_by(|(sa, ia, _), (sb, ib, _)| {
            let a = &entries[*ia];
            let b = &entries[*ib];
            // When actively filtering, rank highest fuzzy score first.
            if !query.is_empty() && sa != sb {
                return sb.cmp(sa);
            }
            // Directories always grouped before files; in OpenSet mode, Set folders float first!
            if prefer_sets && a.is_set_folder != b.is_set_folder {
                return b.is_set_folder.cmp(&a.is_set_folder);
            }
            if a.is_dir() != b.is_dir() {
                return b.is_dir().cmp(&a.is_dir());
            }
            let ord = match sort.column {
                SortColumn::Name => a
                    .name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase()),
                SortColumn::Type => a
                    .item_kind
                    .type_label()
                    .cmp(b.item_kind.type_label())
                    .then_with(|| {
                        a.name
                            .to_ascii_lowercase()
                            .cmp(&b.name.to_ascii_lowercase())
                    }),
                SortColumn::Size => a.size.unwrap_or(0).cmp(&b.size.unwrap_or(0)).then_with(|| {
                    a.name
                        .to_ascii_lowercase()
                        .cmp(&b.name.to_ascii_lowercase())
                }),
                SortColumn::Modified => a.modified.cmp(&b.modified).then_with(|| {
                    a.name
                        .to_ascii_lowercase()
                        .cmp(&b.name.to_ascii_lowercase())
                }),
            };
            match sort.direction {
                SortDirection::Asc => ord,
                SortDirection::Desc => ord.reverse(),
            }
        });

        self.hidden_by_filter = hidden_by_filter;
        self.visible_rows = scored
            .into_iter()
            .map(|(_, entry_index, match_positions)| VisibleRow {
                entry_index,
                match_positions,
            })
            .collect();

        if self.visible_rows.is_empty() {
            self.list_selected = 0;
            self.list_scroll = 0;
        } else {
            self.list_selected = self.list_selected.min(self.visible_rows.len() - 1);
        }
        self.follow_list_selection = true;
    }

    fn select_path_if_visible(&mut self, path: &Path) {
        if let Some(pos) = self.visible_rows.iter().position(|row| {
            self.raw_entries
                .get(row.entry_index)
                .is_some_and(|e| e.path == path)
        }) {
            self.list_selected = pos;
            self.follow_list_selection = true;
        }
    }

    /// Keep `list_scroll` clamped and adjusted to `list_selected` when keyboard-following.
    pub fn ensure_list_selection_visible(&mut self, view_height: usize) {
        let h = view_height.max(1);
        let max_scroll = self.visible_rows.len().saturating_sub(h);
        if !self.follow_list_selection {
            self.list_scroll = self.list_scroll.min(max_scroll);
            return;
        }
        if self.list_selected < self.list_scroll {
            self.list_scroll = self.list_selected;
        } else if self.list_selected >= self.list_scroll + h {
            self.list_scroll = self.list_selected.saturating_sub(h - 1);
        }
        self.list_scroll = self.list_scroll.min(max_scroll);
    }

    /// Keep `sidebar_scroll` clamped and adjusted to `sidebar_selected` when keyboard-following.
    pub fn ensure_sidebar_selection_visible(&mut self, view_height: usize) {
        let h = view_height.max(1);
        let rows = self.sidebar_visual_rows();
        let max_scroll = rows.len().saturating_sub(h);
        if !self.follow_sidebar_selection {
            self.sidebar_scroll = self.sidebar_scroll.min(max_scroll);
            return;
        }
        if let Some(vis_pos) = rows
            .iter()
            .position(|row| *row == Err(self.sidebar_selected))
        {
            if vis_pos < self.sidebar_scroll {
                // If navigating up to the first item of a section, include its section header too.
                let target = if vis_pos > 0 && rows[vis_pos - 1].is_ok() {
                    vis_pos - 1
                } else {
                    vis_pos
                };
                self.sidebar_scroll = target;
            } else if vis_pos >= self.sidebar_scroll + h {
                self.sidebar_scroll = vis_pos.saturating_sub(h - 1);
            }
        }
        self.sidebar_scroll = self.sidebar_scroll.min(max_scroll);
    }

    fn move_list_by(&mut self, delta: isize) {
        if self.visible_rows.is_empty() {
            return;
        }
        let max_idx = (self.visible_rows.len() - 1) as isize;
        let next = (self.list_selected as isize + delta).clamp(0, max_idx) as usize;
        self.move_list_to(next);
    }

    fn move_list_to(&mut self, next: usize) {
        if self.visible_rows.is_empty() {
            return;
        }
        let clamped = next.min(self.visible_rows.len() - 1);
        self.follow_list_selection = true;
        if clamped != self.list_selected {
            self.list_selected = clamped;
            self.request_preview_for_selection(true);
        }
    }

    // -----------------------------------------------------------------------
    // Preview & Manual-Only Audio Audition
    // -----------------------------------------------------------------------

    fn request_preview_for_selection(&mut self, reset_sub: bool) {
        if reset_sub {
            self.preview_sub_index = 0;
            self.preview_items_scroll = 0;
            self.preview_body_scroll = 0;
        }
        let target = if let Some(entry) = self.selected_entry() {
            (
                entry.path.clone(),
                entry.is_dir(),
                entry.is_set_folder,
                entry.size,
            )
        } else {
            (
                self.current_dir.clone(),
                true,
                self.current_dir_is_set,
                None,
            )
        };

        self.preview_gen = self.preview_gen.wrapping_add(1);
        let (path, is_dir, is_set_folder, file_size) = target;
        if let Some(worker) = &self.worker {
            worker.request_preview(
                self.preview_gen,
                path,
                is_dir,
                is_set_folder,
                file_size,
                self.preview_max_bytes,
                self.preview_sub_index,
                self.palette,
                self.unicode_symbols,
            );
        } else {
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let ctx = crate::preview::PreviewContext {
                path: &path,
                is_dir,
                is_set_folder,
                file_size,
                max_bytes: self.preview_max_bytes,
                selected_sub_item: self.preview_sub_index,
                palette: self.palette,
                unicode_symbols: self.unicode_symbols,
                cancelled: &cancel,
            };
            self.preview_doc = self.sync_previews.load(&ctx);
            self.preview_path = Some(path);
        }
    }

    fn step_preview_sub_item(&mut self, delta: isize) -> bool {
        let len = self.preview_doc.items.len();
        if len == 0 {
            return false;
        }
        let next = ((self.preview_sub_index as isize + delta).rem_euclid(len as isize)) as usize;
        self.preview_sub_index = next;
        self.preview_body_scroll = 0;
        if next < self.preview_items_scroll {
            self.preview_items_scroll = next;
        } else if next >= self.preview_items_scroll + 5 {
            self.preview_items_scroll = next.saturating_sub(4);
        }
        self.request_preview_for_selection(false);
        true
    }

    fn scroll_preview_body(&mut self, delta: isize) {
        let max_scroll = self.preview_doc.body.len().saturating_sub(1) as isize;
        self.preview_body_scroll =
            (self.preview_body_scroll as isize + delta).clamp(0, max_scroll) as usize;
    }

    fn trigger_manual_audition(&mut self) -> ExplorerOutcome {
        let Some(action) = self.preview_doc.audio_action.clone() else {
            return ExplorerOutcome::None;
        };
        if self.auditioning_path.as_deref() == Some(action.path.as_path()) {
            self.auditioning_path = None;
            ExplorerOutcome::AuditionStop
        } else {
            self.auditioning_path = Some(action.path.clone());
            ExplorerOutcome::AuditionToggle(action.path)
        }
    }

    fn stop_audition_or_dirty(&mut self) -> ExplorerOutcome {
        if self.auditioning_path.take().is_some() {
            ExplorerOutcome::AuditionStop
        } else {
            ExplorerOutcome::Dirty
        }
    }

    // -----------------------------------------------------------------------
    // Path Bar, Tab-Completion, Multi-Select, SaveAs & New Folder helpers
    // -----------------------------------------------------------------------

    fn enter_path_bar(&mut self) {
        if self.focus != ExplorerFocus::TextEdit(TextField::PathBar) {
            self.path_input
                .set_text(self.current_dir.display().to_string());
            self.path_input.select_all();
            self.path_completions.clear();
            self.path_completion_idx = None;
            self.focus = ExplorerFocus::TextEdit(TextField::PathBar);
        }
    }

    fn submit_path_bar(&mut self) -> ExplorerOutcome {
        let raw = self.path_input.text().trim().to_owned();
        if raw.is_empty() {
            self.focus = ExplorerFocus::Navigation(Pane::List);
            return ExplorerOutcome::Dirty;
        }
        if self.allow_raw_spec && is_raw_sample_spec(&raw) {
            self.auditioning_path = None;
            return ExplorerOutcome::ConfirmedRaw(raw);
        }
        let expanded = expand_tilde(&raw);
        let resolved = if expanded.is_absolute() {
            expanded
        } else {
            self.current_dir.join(expanded)
        };
        if resolved.is_dir() {
            self.focus = ExplorerFocus::Navigation(Pane::List);
            self.navigate_to(resolved, true);
            return self.stop_audition_or_dirty();
        }
        if resolved.is_file()
            && let Some(parent) = resolved.parent()
        {
            if self.mode.is_save_as()
                && let Some(name) = resolved.file_name().and_then(|n| n.to_str())
            {
                self.filename_input.set_text(name.to_owned());
                self.focus = ExplorerFocus::TextEdit(TextField::Filename);
            } else {
                self.pending_highlight = Some(resolved.clone());
                self.focus = ExplorerFocus::Navigation(Pane::List);
            }
            self.navigate_to(parent.to_path_buf(), true);
            return self.stop_audition_or_dirty();
        }
        self.error_message = Some(format!("Cannot find \"{}\"", resolved.display()));
        ExplorerOutcome::Dirty
    }

    fn complete_path_bar(&mut self, backwards: bool) {
        if !self.path_completions.is_empty() {
            let len = self.path_completions.len();
            let next = match self.path_completion_idx {
                Some(i) if backwards => i.checked_sub(1).unwrap_or(len - 1),
                Some(i) => (i + 1) % len,
                None => 0,
            };
            self.path_completion_idx = Some(next);
            self.path_input
                .set_text(self.path_completions[next].clone());
            self.status_hint = Some(format!(
                "Completion {}/{} · Tab next · Shift+Tab prev",
                next + 1,
                len
            ));
            return;
        }

        let raw = self.path_input.text().trim().to_owned();
        let expanded = expand_tilde(&raw);
        let resolved = if expanded.is_absolute() {
            expanded
        } else {
            self.current_dir.join(&expanded)
        };
        let resolved_len = resolved.display().to_string().len();
        let (parent, prefix) = if raw.is_empty() || raw.ends_with('/') || raw.ends_with('\\') {
            (resolved, String::new())
        } else {
            let p = resolved
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| self.current_dir.clone());
            let stem = resolved
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            (p, stem)
        };

        let Ok(read) = std::fs::read_dir(&parent) else {
            return;
        };
        let prefix_lower = prefix.to_ascii_lowercase();
        let mut matches = Vec::new();
        for entry in read.take(8_192).flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.to_ascii_lowercase().starts_with(&prefix_lower) {
                let mut full = parent.join(&name).display().to_string();
                if entry.file_type().ok().is_some_and(|ft| ft.is_dir()) {
                    full.push(std::path::MAIN_SEPARATOR);
                }
                matches.push(full);
                if matches.len() >= 256 {
                    break;
                }
            }
        }
        matches.sort_by_key(|a| a.to_ascii_lowercase());
        if matches.is_empty() {
            return;
        }
        if matches.len() == 1 {
            self.path_input.set_text(matches[0].clone());
            self.status_hint = None;
        } else {
            let lcp = longest_common_prefix(&matches);
            let total = matches.len();
            self.path_completions = matches;
            if lcp.len() > resolved_len {
                self.path_input.set_text(lcp);
                self.path_completion_idx = None;
                self.status_hint = Some(format!("{total} completions · Tab to cycle"));
            } else {
                self.path_completion_idx = Some(0);
                self.path_input.set_text(self.path_completions[0].clone());
                self.status_hint =
                    Some(format!("Completion 1/{total} · Tab next · Shift+Tab prev"));
            }
        }
    }

    fn toggle_mark_selected(&mut self) -> bool {
        let mut moved = false;
        if let Some(entry) = self.selected_entry().cloned() {
            if entry.is_dir() || entry.matches_filter {
                if !self.marked_paths.remove(&entry.path) {
                    self.marked_paths.insert(entry.path);
                }
                // Auto-advance cursor down 1 row for rapid `m m m` tagging!
                if self.list_selected + 1 < self.visible_rows.len() {
                    self.list_selected += 1;
                    self.follow_list_selection = true;
                    self.request_preview_for_selection(true);
                    moved = true;
                }
            } else {
                self.status_hint = Some(format!(
                    "\"{}\" is not a supported audio sample",
                    entry.name
                ));
            }
        }
        moved
    }

    fn commit_visual_range(&mut self) {
        let Some(anchor) = self.visual_anchor.take() else {
            return;
        };
        let lo = anchor.min(self.list_selected);
        let hi = anchor.max(self.list_selected);
        for idx in lo..=hi {
            if let Some(entry) = self.entry_at_visible(idx)
                && (entry.is_dir() || entry.matches_filter)
            {
                self.marked_paths.insert(entry.path.clone());
            }
        }
        self.status_hint = Some(format!("{} items selected", self.marked_paths.len()));
    }

    fn toggle_mark_all_visible(&mut self) {
        let selectable: Vec<PathBuf> = self
            .visible_rows
            .iter()
            .filter_map(|r| self.raw_entries.get(r.entry_index))
            .filter(|e| !e.is_dir() && e.matches_filter)
            .map(|e| e.path.clone())
            .collect();
        if selectable.is_empty() {
            return;
        }
        let all_marked = selectable.iter().all(|p| self.marked_paths.contains(p));
        if all_marked {
            for p in &selectable {
                self.marked_paths.remove(p);
            }
        } else {
            for p in selectable {
                self.marked_paths.insert(p);
            }
        }
    }

    fn sync_extension_from_filename(&mut self, name: &str) {
        if let ExplorerMode::SaveAs {
            extensions,
            selected_extension,
            ..
        } = &mut self.mode
        {
            let lower = name.to_ascii_lowercase();
            if let Some(idx) = extensions
                .iter()
                .position(|opt| lower.ends_with(&opt.ext.to_ascii_lowercase()))
            {
                *selected_extension = idx;
            }
        }
    }

    fn sync_filename_extension(&mut self) {
        let ExplorerMode::SaveAs {
            extensions,
            selected_extension,
            ..
        } = &self.mode
        else {
            return;
        };
        let Some(active) = extensions.get(*selected_extension) else {
            return;
        };
        let current = self.filename_input.text().to_owned();
        let lower = current.to_ascii_lowercase();
        for opt in extensions {
            let ext_lower = opt.ext.to_ascii_lowercase();
            if lower.ends_with(&ext_lower) {
                let stem = &current[..current.len() - opt.ext.len()];
                self.filename_input
                    .set_text(format!("{stem}{}", active.ext));
                self.filename_input.select_stem();
                return;
            }
        }
    }

    fn open_new_folder_dialog(&mut self) {
        self.mkdir_input.clear();
        self.sub_dialog = SubDialog::NewFolder;
    }

    fn submit_new_folder(&mut self) -> ExplorerOutcome {
        let name = self.mkdir_input.text().trim().to_owned();
        if name.is_empty() || name.contains('/') || name.contains('\\') {
            self.error_message = Some("Enter a valid folder name".to_owned());
            return ExplorerOutcome::Dirty;
        }
        let new_path = self.current_dir.join(&name);
        match std::fs::create_dir(&new_path) {
            Ok(()) => {
                self.sub_dialog = SubDialog::None;
                self.navigate_to(new_path, true);
                ExplorerOutcome::Dirty
            }
            Err(err) => {
                self.error_message = Some(format!("Cannot create folder: {err}"));
                ExplorerOutcome::Dirty
            }
        }
    }

    fn visible_panes(&self, frame: Rect) -> Vec<Pane> {
        let layout = layout::compute(frame, self);
        let mut panes = Vec::with_capacity(3);
        if layout.sidebar.is_some() {
            panes.push(Pane::Sidebar);
        }
        if layout.list_pane.width > 0 {
            panes.push(Pane::List);
        }
        if layout.preview_pane.is_some() {
            panes.push(Pane::Preview);
        }
        if panes.is_empty() {
            panes.push(Pane::List);
        }
        panes
    }

    fn ensure_focus_visible(&mut self, frame: Rect) {
        if let ExplorerFocus::Navigation(cur) = self.focus {
            let visible = self.visible_panes(frame);
            if !visible.contains(&cur) {
                let fallback = if visible.contains(&Pane::List) {
                    Pane::List
                } else {
                    visible[0]
                };
                self.focus = ExplorerFocus::Navigation(fallback);
            }
        }
    }

    fn cycle_pane(&mut self, frame: Rect, dir: i8) {
        let mut ring: Vec<ExplorerFocus> = self
            .visible_panes(frame)
            .into_iter()
            .map(ExplorerFocus::Navigation)
            .collect();
        if self.mode.is_save_as() {
            ring.push(ExplorerFocus::TextEdit(TextField::Filename));
        }
        if ring.is_empty() {
            return;
        }
        let cur = ring.iter().position(|f| *f == self.focus).unwrap_or(0);
        let next = ((cur as isize + isize::from(dir)).rem_euclid(ring.len() as isize)) as usize;
        self.focus = ring[next];
    }

    fn step_pane(&mut self, frame: Rect, dir: i8) {
        let visible = self.visible_panes(frame);
        let cur = match self.focus {
            ExplorerFocus::Navigation(p) => visible.iter().position(|x| *x == p).unwrap_or(0),
            ExplorerFocus::TextEdit(_) => {
                visible.iter().position(|x| *x == Pane::List).unwrap_or(0)
            }
        };
        let max_idx = visible.len().saturating_sub(1) as isize;
        let next = (cur as isize + isize::from(dir)).clamp(0, max_idx) as usize;
        self.focus = ExplorerFocus::Navigation(visible[next]);
    }

    fn toggle_all_files_filter(&mut self) {
        if self.filter.locked {
            if let Some(lbl) = &self.filter.label {
                self.status_hint = Some(format!("Filter is locked to {lbl}"));
            }
            return;
        }
        self.filter.show_all_override = !self.filter.show_all_override;
        self.reapply_filter();
        self.status_hint = Some(if self.filter.show_all_override {
            "Showing all files (press f to restore filter)".to_owned()
        } else if let Some(lbl) = &self.filter.label {
            format!("Filter restored: {lbl} (press f for all files)")
        } else {
            "Filter restored".to_owned()
        });
    }

    fn toggle_sidebar(&mut self, frame: Rect) {
        let tier = layout::compute(frame, self).tier;
        match tier {
            layout::LayoutTier::Wide => self.sidebar_visible = !self.sidebar_visible,
            layout::LayoutTier::Medium | layout::LayoutTier::Narrow => {
                self.sidebar_drawer_open = !self.sidebar_drawer_open;
                if self.sidebar_drawer_open {
                    self.preview_drawer_open = false;
                    self.focus = ExplorerFocus::Navigation(Pane::Sidebar);
                }
            }
        }
        self.ensure_focus_visible(frame);
    }

    fn toggle_preview(&mut self, frame: Rect) {
        let tier = layout::compute(frame, self).tier;
        match tier {
            layout::LayoutTier::Wide | layout::LayoutTier::Medium => {
                self.preview_visible = !self.preview_visible;
            }
            layout::LayoutTier::Narrow => {
                self.preview_drawer_open = !self.preview_drawer_open;
                if self.preview_drawer_open {
                    self.sidebar_drawer_open = false;
                    self.focus = ExplorerFocus::Navigation(Pane::Preview);
                }
            }
        }
        self.ensure_focus_visible(frame);
    }
}

fn dir_display_name(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned)
        .unwrap_or_else(|| path.display().to_string())
}

fn truncate_label(s: &str, max_chars: usize, unicode: bool) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        s.to_owned()
    } else if unicode {
        let mut out: String = chars[..max_chars.saturating_sub(1)].iter().collect();
        out.push('…');
        out
    } else if max_chars >= 4 {
        let mut out: String = chars[..max_chars.saturating_sub(3)].iter().collect();
        out.push_str("...");
        out
    } else {
        let mut out: String = chars[..max_chars.saturating_sub(1)].iter().collect();
        out.push('~');
        out
    }
}

fn sanitize_ascii_hint(text: &str) -> String {
    let normalized = text.replace("↑↓", "Up/Dn");
    let mut out = String::with_capacity(normalized.len());
    for ch in normalized.chars() {
        match ch {
            '·' => out.push('|'),
            '→' => out.push_str("->"),
            '←' => out.push_str("<-"),
            '↑' => out.push('^'),
            '↓' => out.push('v'),
            '…' => out.push_str("..."),
            '—' | '–' => out.push('-'),
            '▸' | '▶' | '›' => out.push('>'),
            '▾' | '▼' => out.push('v'),
            '▲' => out.push('^'),
            '×' => out.push('x'),
            '●' => out.push('*'),
            '■' => out.push('#'),
            '✗' | '⚠' => out.push('!'),
            c if c.is_ascii() => out.push(c),
            _ => out.push('?'),
        }
    }
    out
}

fn is_raw_sample_spec(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("github:")
        || lower.starts_with("gitlab:")
        || lower.starts_with("codeberg:")
}

fn longest_common_prefix(items: &[String]) -> String {
    let Some(first) = items.first() else {
        return String::new();
    };
    let mut prefix: Vec<char> = first.chars().collect();
    for item in &items[1..] {
        let mut shared = 0usize;
        for (a, b) in prefix.iter().zip(item.chars()) {
            if a.eq_ignore_ascii_case(&b) {
                shared += 1;
            } else {
                break;
            }
        }
        prefix.truncate(shared);
    }
    prefix.into_iter().collect()
}
