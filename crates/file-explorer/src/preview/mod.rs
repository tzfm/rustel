//! Open-closed preview provider trait and priority-ordered registry.
//!
//! Adding a preview for a new file type (scores, Rustel sets, audio waveforms,
//! MIDI files, SoundFonts, VST3 plugins, etc.) only requires implementing
//! [`PreviewProvider`] and registering it in [`PreviewRegistry`] — zero changes
//! to the explorer UI or state machine.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use ratatui::text::Line;

use crate::config::ExplorerPalette;

pub mod builtins;

/// Visual tone for a preview header badge.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BadgeTone {
    Accent,
    Ok,
    Warn,
    Muted,
}

/// Compact pill displayed in the preview pane header (e.g., `RUSTEL SET`, `STRUDEL`, `MIDI`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewBadge {
    pub label: String,
    pub tone: BadgeTone,
}

impl PreviewBadge {
    pub fn new(label: impl Into<String>, tone: BadgeTone) -> Self {
        Self {
            label: label.into(),
            tone,
        }
    }
}

/// Manual audio audition target exposed by an audio file or sample-folder preview.
///
/// The explorer **never** triggers playback automatically; it emits
/// [`crate::input::ExplorerOutcome::AuditionToggle`] only when the user
/// explicitly presses `Space` or clicks `[ ▶ Play (Space) ]`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewAudioAction {
    pub path: PathBuf,
    pub summary: String,
}

/// One selectable sub-item inside a folder/set preview (for example, scenes
/// inside a Rustel Set or audio samples inside a sample pack folder).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewSelectableItem {
    pub label: String,
    pub detail: String,
    pub path: PathBuf,
    /// Optional short badge (e.g. `STR`, `TDL`, `WAV`).
    pub badge: Option<String>,
}

/// Compact peak envelope resampled to the preview pane width at render time.
#[derive(Clone, Debug, PartialEq)]
pub struct WaveformPreview {
    /// Normalized peak amplitudes in `0.0..=1.0`.
    pub peaks: Vec<f32>,
    /// Optional caption under the waveform (e.g. `"Peak: -1.2 dBFS"`).
    pub caption: Option<String>,
}

/// Structured preview document rendered inside the explorer's right pane.
#[derive(Clone, Debug, Default)]
pub struct PreviewDocument {
    /// Primary heading (filename or set name).
    pub title: String,
    /// Header badges (`RUSTEL SET`, `WAV`, `STRUDEL`, etc.).
    pub badges: Vec<PreviewBadge>,
    /// Key-value summary rows (e.g. `("Format", "48 kHz · 24-bit · Stereo")`).
    pub metadata: Vec<(String, String)>,
    /// Optional manual audio audition action (`[ ▶ Play (Space) ]`).
    pub audio_action: Option<PreviewAudioAction>,
    /// Optional selectable sub-items (scenes in a Set or samples in a Folder),
    /// cycled via `[` / `]` or clicked directly with the mouse.
    pub items_header: Option<String>,
    pub items: Vec<PreviewSelectableItem>,
    pub active_item: usize,
    /// Optional waveform strip rendered above the body.
    pub waveform: Option<WaveformPreview>,
    /// Optional section label above the body (e.g. `"01-intro.strudel (42 lines)"`).
    pub body_header: Option<String>,
    /// Scrollable styled body lines (syntax-highlighted code, track list, folder glance, etc.).
    pub body: Vec<Line<'static>>,
    /// Optional footer hint (e.g. `"Snippet: s(\"bd\").bank(\"909-kit\")"`).
    pub action_hint: Option<String>,
    /// True when the underlying file was truncated at `max_bytes`.
    pub truncated: bool,
}

/// Read-only context supplied to [`PreviewProvider::load`] on the preview worker thread.
pub struct PreviewContext<'a> {
    pub path: &'a Path,
    pub is_dir: bool,
    pub is_set_folder: bool,
    pub file_size: Option<u64>,
    pub max_bytes: usize,
    /// Currently selected sub-item index (cycled by `[` / `]` or mouse click in Preview).
    pub selected_sub_item: usize,
    /// Active explorer palette (so syntax/styled providers harmonize with the active theme).
    pub palette: ExplorerPalette,
    /// When `false` (legacy consoles like Windows `conhost.exe`), emit pure 7-bit ASCII
    /// separators, gutters, and hints instead of Unicode glyphs.
    pub unicode_symbols: bool,
    /// Cooperative cancellation flag set whenever the user moves to another entry.
    pub cancelled: &'a AtomicBool,
}

impl PreviewContext<'_> {
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Open-closed extension point for file and folder previews.
pub trait PreviewProvider: Send + Sync {
    /// Diagnostic provider name.
    fn name(&self) -> &'static str;
    /// Higher priority runs first (domain providers: `100+`; built-ins: `10` / `0`).
    fn priority(&self) -> i32;
    /// Cheap eligibility check (must do zero heavy I/O).
    fn supports(&self, path: &Path, is_dir: bool, is_set_folder: bool) -> bool;
    /// Build a bounded preview document on the background worker thread.
    /// Return `None` to fall through to the next matching provider.
    fn load(&self, ctx: &PreviewContext<'_>) -> Option<PreviewDocument>;
}

/// Priority-ordered registry of [`PreviewProvider`] implementations.
#[derive(Default)]
pub struct PreviewRegistry {
    providers: Vec<Arc<dyn PreviewProvider>>,
}

impl PreviewRegistry {
    pub fn new() -> Self {
        Self {
            providers: Vec::new(),
        }
    }

    /// Registry pre-populated with generic built-in directory, text, and binary fallback providers.
    pub fn with_builtins() -> Self {
        let mut reg = Self::new();
        reg.register(Arc::new(builtins::DirectoryPreviewProvider));
        reg.register(Arc::new(builtins::PlainTextPreviewProvider));
        reg.register(Arc::new(builtins::BinaryFallbackProvider));
        reg
    }

    /// Register a new preview provider (sorted descending by priority).
    pub fn register(&mut self, provider: Arc<dyn PreviewProvider>) {
        self.providers.push(provider);
        self.providers
            .sort_by_key(|p| std::cmp::Reverse(p.priority()));
    }

    /// Load the first matching preview document for `ctx`.
    pub fn load(&self, ctx: &PreviewContext<'_>) -> PreviewDocument {
        for provider in &self.providers {
            if ctx.is_cancelled() {
                return PreviewDocument::default();
            }
            if provider.supports(ctx.path, ctx.is_dir, ctx.is_set_folder)
                && let Some(doc) = provider.load(ctx)
            {
                return doc;
            }
        }
        PreviewDocument {
            title: ctx
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_owned(),
            ..PreviewDocument::default()
        }
    }
}
