//! Studio integration for `rustel-file-explorer`:
//! - Theme-adaptive [`ExplorerPalette`] with guaranteed WCAG contrast across all
//!   built-in, randomized, monochrome, and terminal-ANSI themes.
//! - Open-closed [`PreviewProvider`] implementations for every Rustel asset type
//!   (sets with syntax-highlighted scenes, scores, audio samples with bounded WAV
//!   waveforms and manual audition actions, sample pack folders, MIDI, SoundFonts,
//!   VST3 bundles/presets, and Strudel pattern exports).
//! - [`StudioPlaceProvider`] exposing Studio's own pinned places at the top of
//!   the sidebar.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use rustel_file_explorer::{
    BadgeTone, ExplorerItemKind, ExplorerPalette, PlaceIcon, PlaceItem, PlaceProvider,
    PlaceSection, PreviewAudioAction, PreviewBadge, PreviewContext, PreviewDocument,
    PreviewProvider, PreviewRegistry, PreviewSelectableItem, WaveformPreview,
};
use rustel_runtime::samples::{is_sample_audio, local_file_facts};
use rustel_transpiler::Language;
use unicode_segmentation::UnicodeSegmentation;

use crate::metadata::ScoreMeta;
use crate::scenes::{SET_FILE_NAME, SetManifest};
use crate::syntax::{self, Token};
use crate::theme::{
    Theme, contrast_ratio, ensure_contrast_hsl, hsl, is_light_ground, mix, to_hsl, true_rgb,
};

const TEXT_FLOOR: f32 = 4.5;
const UI_FLOOR: f32 = 3.0;

// ---------------------------------------------------------------------------
// Theme -> ExplorerPalette contrast adaptation
// ---------------------------------------------------------------------------

/// Compute a subtle fill tint over `ground` that hits `target_contrast`
/// uniformly across dark, mid-tone, monochrome, and light RGB themes.
fn adaptive_subtle_fill(ground: Color, tint: Color, target_contrast: f32) -> Option<Color> {
    true_rgb(ground)?;
    true_rgb(tint)?;
    let endpoint = ensure_contrast_hsl(tint, ground, UI_FLOOR);
    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    for _ in 0..12 {
        let mid = (lo + hi) * 0.5;
        if contrast_ratio(mix(ground, endpoint, mid), ground) < target_contrast {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Some(mix(ground, endpoint, hi))
}

/// Choose readable ink on a solid fill background, preferring `preferred_a`
/// when it already clears `floor`, else picking whichever of `preferred_a` /
/// `preferred_b` has higher contrast and nudging via HSL until `>= floor`.
fn contrast_on_fill(fill_bg: Color, preferred_a: Color, preferred_b: Color, floor: f32) -> Color {
    if true_rgb(fill_bg).is_none() {
        return preferred_a;
    }
    if true_rgb(preferred_a).is_some() && contrast_ratio(preferred_a, fill_bg) >= floor {
        return preferred_a;
    }
    let chosen = match (true_rgb(preferred_a), true_rgb(preferred_b)) {
        (Some(_), Some(_)) => {
            if contrast_ratio(preferred_a, fill_bg) >= contrast_ratio(preferred_b, fill_bg) {
                preferred_a
            } else {
                preferred_b
            }
        }
        (Some(_), None) => preferred_a,
        (None, Some(_)) => preferred_b,
        (None, None) => {
            if is_light_ground(fill_bg) {
                Color::Black
            } else {
                Color::White
            }
        }
    };
    ensure_contrast_hsl(chosen, fill_bg, floor)
}

fn rotate_hue_rgb(color: Color, degrees: f64) -> Color {
    let Some(rgb) = true_rgb(color) else {
        return color;
    };
    let (h, s, l) = to_hsl(rgb);
    if s <= 0.01 {
        return color;
    }
    hsl(h + degrees, s, l)
}

fn raw_badge_colors(theme: &Theme, is_rgb: bool) -> [Color; ExplorerItemKind::COUNT] {
    let strudel = theme.syntax.keyword.unwrap_or(theme.syntax.punctuation);
    let tidal = theme
        .syntax
        .function
        .unwrap_or_else(|| theme.pane_colour(1));
    let mondo = if theme
        .syntax
        .keyword
        .is_some_and(|kw| kw != theme.syntax.punctuation)
    {
        theme.syntax.punctuation
    } else if is_rgb {
        rotate_hue_rgb(theme.syntax.punctuation, 35.0)
    } else {
        theme.syntax.punctuation
    };
    let csound = if theme.syntax.string != theme.mini {
        theme.syntax.string
    } else {
        theme.meter.mid
    };
    let soundfont = if is_rgb {
        if let Some(rgb) = true_rgb(theme.event_inactive) {
            let (_, sat, _) = to_hsl(rgb);
            if sat >= 0.20 {
                theme.event_inactive
            } else {
                rotate_hue_rgb(theme.accent, 90.0)
            }
        } else {
            rotate_hue_rgb(theme.accent, 90.0)
        }
    } else {
        theme.mini
    };
    let vst = if is_rgb {
        mix(theme.warn, theme.error, 0.45)
    } else {
        theme.syntax.keyword.unwrap_or(theme.warn)
    };

    [
        theme.accent,        // SetFolder
        theme.accent,        // Dir
        strudel,             // ScoreStrudel
        tidal,               // ScoreTidal
        mondo,               // ScoreMondo
        theme.mini,          // ScoreMini
        theme.syntax.number, // ScoreSuperCollider
        csound,              // ScoreCsound
        theme.ok,            // Audio
        theme.event,         // Midi
        soundfont,           // SoundFont
        vst,                 // Vst3
        vst,                 // VstPreset
        theme.muted,         // Generic
    ]
}

fn adapt_badges(
    raw: &[Color; ExplorerItemKind::COUNT],
    bg: Color,
    is_rgb: bool,
) -> [Color; ExplorerItemKind::COUNT] {
    let mut out = *raw;
    if is_rgb {
        for slot in &mut out {
            *slot = ensure_contrast_hsl(*slot, bg, UI_FLOOR);
        }
    }
    out
}

/// Derive a complete, contrast-verified [`ExplorerPalette`] from any Studio [`Theme`].
///
/// Works with zero new theme JSON keys across all RGB themes (dark, light,
/// solarized, pastel, monochrome, randomized) and terminal-owned ANSI themes
/// (`Color::Reset` / `Color::Indexed`).
pub fn palette_from_theme(theme: &Theme) -> ExplorerPalette {
    let is_rgb = true_rgb(theme.overlay).is_some() && true_rgb(theme.background).is_some();

    let raw_badges = raw_badge_colors(theme, is_rgb);

    if !is_rgb {
        let list_bg = theme.overlay;
        let side_bg = theme.overlay;
        let fill_ink = theme.fill_text();
        return ExplorerPalette {
            is_rgb: false,
            backdrop_scrim: theme.background,
            list_bg,
            side_bg,
            text: theme.foreground,
            side_text: theme.foreground,
            muted: theme.muted,
            side_muted: theme.muted,
            modal_border: theme.accent,
            modal_title: theme.accent,
            pane_divider: theme.rule,
            focused_divider: theme.accent,
            focused_header_bg: list_bg,
            focused_header_fg: theme.accent,
            unfocused_header_fg: theme.muted,
            toolbar_btn_bg: side_bg,
            toolbar_btn_fg: theme.foreground,
            toolbar_btn_hover_bg: side_bg,
            toolbar_btn_hover_fg: theme.accent,
            toolbar_btn_disabled_fg: theme.muted,
            breadcrumb_parent: theme.muted,
            breadcrumb_sep: theme.rule,
            breadcrumb_active: theme.foreground,
            breadcrumb_hover_fg: theme.accent,
            input_bg: theme.background,
            input_text: theme.foreground,
            input_prompt: theme.accent,
            input_placeholder: theme.muted,
            input_border_active: theme.accent,
            input_border_inactive: theme.rule,
            input_selection_bg: theme.selection,
            input_selection_fg: theme.selection_text,
            input_caret_bg: theme.caret(),
            input_caret_fg: fill_ink,
            cta_bg: theme.accent,
            cta_fg: fill_ink,
            cta_warn_bg: theme.warn,
            cta_warn_fg: fill_ink,
            cta_disabled_bg: list_bg,
            cta_disabled_fg: theme.muted,
            cancel_bg: list_bg,
            cancel_fg: theme.foreground,
            selected_bg: theme.selection,
            selected_fg: theme.selection_text,
            selected_muted: theme.muted,
            unfocused_selected_bg: list_bg,
            unfocused_selected_fg: theme.accent,
            hover_bg: list_bg,
            hover_fg: theme.foreground,
            marked_bg: list_bg,
            marked_fg: theme.foreground,
            marked_glyph: theme.warn,
            marked_glyph_on_selected: theme.warn,
            preview_active_bg: list_bg,
            preview_active_fg: theme.foreground,
            preview_active_glyph: theme.ok,
            waveform_fg: theme.meter.low,
            waveform_active_fg: theme.accent,
            waveform_peak_fg: theme.meter.high,
            waveform_playhead: theme.playhead,
            set_badge_bg: theme.accent,
            set_badge_fg: fill_ink,
            set_badge_selected_bg: theme.accent,
            set_badge_selected_fg: fill_ink,
            set_name_fg: theme.accent,
            non_matching_fg: theme.muted,
            match_highlight_list: theme.warn,
            match_highlight_selected: theme.warn,
            error_bg: list_bg,
            error_fg: theme.error,
            warn_bg: list_bg,
            warn_fg: theme.warn,
            badges_on_list: raw_badges,
            badges_on_selected: raw_badges,
            badges_on_hover: raw_badges,
        };
    }

    let list_bg = theme.overlay;
    let side_bg = if true_rgb(theme.surface).is_some() {
        mix(theme.overlay, theme.surface, 0.55)
    } else {
        list_bg
    };
    let backdrop_scrim = if is_light_ground(theme.background) {
        mix(theme.background, theme.foreground, 0.22)
    } else {
        mix(theme.background, Color::Rgb(0, 0, 0), 0.55)
    };

    let text = ensure_contrast_hsl(theme.foreground, list_bg, TEXT_FLOOR);
    let side_text = ensure_contrast_hsl(theme.foreground, side_bg, TEXT_FLOOR);
    let muted = ensure_contrast_hsl(theme.muted, list_bg, UI_FLOOR);
    let side_muted = ensure_contrast_hsl(theme.muted, side_bg, UI_FLOOR);

    let modal_border = ensure_contrast_hsl(theme.accent, list_bg, UI_FLOOR);
    let modal_title = ensure_contrast_hsl(theme.accent, list_bg, TEXT_FLOOR);
    let pane_divider = ensure_contrast_hsl(theme.rule, list_bg, UI_FLOOR);
    let focused_divider =
        ensure_contrast_hsl(mix(theme.rule, theme.accent, 0.55), list_bg, UI_FLOOR);

    let focused_header_bg = adaptive_subtle_fill(list_bg, theme.accent, 1.25).unwrap_or(list_bg);
    let focused_header_fg = ensure_contrast_hsl(theme.accent, focused_header_bg, TEXT_FLOOR);
    let unfocused_header_fg = side_muted;

    let toolbar_btn_bg = adaptive_subtle_fill(side_bg, theme.foreground, 1.15).unwrap_or(side_bg);
    let toolbar_btn_fg = ensure_contrast_hsl(theme.foreground, toolbar_btn_bg, TEXT_FLOOR);
    let toolbar_btn_hover_bg = adaptive_subtle_fill(side_bg, theme.accent, 1.30).unwrap_or(side_bg);
    let toolbar_btn_hover_fg = ensure_contrast_hsl(theme.accent, toolbar_btn_hover_bg, TEXT_FLOOR);
    let toolbar_btn_disabled_fg = side_muted;

    let hover_bg = adaptive_subtle_fill(list_bg, theme.accent, 1.18).unwrap_or(list_bg);
    let hover_fg = ensure_contrast_hsl(theme.foreground, hover_bg, TEXT_FLOOR);

    let breadcrumb_parent = side_muted;
    let breadcrumb_sep = ensure_contrast_hsl(theme.rule, side_bg, UI_FLOOR);
    let breadcrumb_active = side_text;
    let breadcrumb_hover_fg = ensure_contrast_hsl(theme.accent, hover_bg, TEXT_FLOOR);

    let input_bg = if contrast_ratio(theme.background, list_bg) >= 1.12 {
        theme.background
    } else {
        adaptive_subtle_fill(list_bg, theme.foreground, 1.14).unwrap_or(theme.surface)
    };
    let input_text = ensure_contrast_hsl(theme.foreground, input_bg, TEXT_FLOOR);
    let input_prompt = ensure_contrast_hsl(theme.accent, input_bg, TEXT_FLOOR);
    let input_placeholder = ensure_contrast_hsl(theme.muted, input_bg, UI_FLOOR);
    let input_border_active = modal_border;
    let input_border_inactive = pane_divider;
    let input_selection_bg = if true_rgb(theme.selection).is_some()
        && contrast_ratio(theme.selection, input_bg) >= 1.35
    {
        theme.selection
    } else {
        adaptive_subtle_fill(input_bg, theme.accent, 1.50).unwrap_or(theme.selection)
    };
    let input_selection_fg = contrast_on_fill(
        input_selection_bg,
        theme.selection_text,
        theme.foreground,
        TEXT_FLOOR,
    );
    let input_caret_bg = ensure_contrast_hsl(theme.caret(), input_bg, TEXT_FLOOR);
    let input_caret_fg = contrast_on_fill(input_caret_bg, input_bg, theme.foreground, TEXT_FLOOR);

    let cta_bg = ensure_contrast_hsl(theme.accent, list_bg, UI_FLOOR);
    let cta_fg = contrast_on_fill(cta_bg, theme.fill_text(), theme.foreground, TEXT_FLOOR);
    let cta_warn_bg = ensure_contrast_hsl(theme.warn, list_bg, UI_FLOOR);
    let cta_warn_fg =
        contrast_on_fill(cta_warn_bg, theme.fill_text(), theme.foreground, TEXT_FLOOR);
    let cta_disabled_bg = adaptive_subtle_fill(list_bg, theme.muted, 1.15).unwrap_or(list_bg);
    let cta_disabled_fg = ensure_contrast_hsl(theme.muted, cta_disabled_bg, UI_FLOOR);
    let cancel_bg = adaptive_subtle_fill(list_bg, theme.foreground, 1.15).unwrap_or(list_bg);
    let cancel_fg = ensure_contrast_hsl(theme.foreground, cancel_bg, TEXT_FLOOR);

    // Guarantee focused selection is strictly stronger than hover AND clears >= 1.35:1 on list_bg.
    let hover_sep = contrast_ratio(hover_bg, list_bg);
    let min_sel_sep = (hover_sep + 0.12).max(1.35);
    let selected_bg = if true_rgb(theme.selection).is_some()
        && contrast_ratio(theme.selection, list_bg) >= min_sel_sep
    {
        theme.selection
    } else {
        adaptive_subtle_fill(list_bg, theme.accent, min_sel_sep.max(1.50))
            .unwrap_or(theme.selection)
    };
    let selected_fg = contrast_on_fill(
        selected_bg,
        theme.selection_text,
        theme.foreground,
        TEXT_FLOOR,
    );
    let selected_muted = ensure_contrast_hsl(theme.muted, selected_bg, UI_FLOOR);

    let unfocused_selected_bg =
        adaptive_subtle_fill(list_bg, theme.foreground, 1.28).unwrap_or(list_bg);
    let unfocused_selected_fg =
        ensure_contrast_hsl(theme.foreground, unfocused_selected_bg, TEXT_FLOOR);

    let marked_bg = adaptive_subtle_fill(list_bg, theme.warn, 1.22).unwrap_or(list_bg);
    let marked_fg = ensure_contrast_hsl(theme.foreground, marked_bg, TEXT_FLOOR);
    let marked_glyph = ensure_contrast_hsl(theme.warn, marked_bg, UI_FLOOR);
    let marked_glyph_on_selected = ensure_contrast_hsl(theme.warn, selected_bg, UI_FLOOR);

    let preview_active_bg = adaptive_subtle_fill(list_bg, theme.ok, 1.20).unwrap_or(list_bg);
    let preview_active_fg = ensure_contrast_hsl(theme.foreground, preview_active_bg, TEXT_FLOOR);
    let preview_active_glyph = ensure_contrast_hsl(theme.ok, preview_active_bg, UI_FLOOR);

    let waveform_fg = ensure_contrast_hsl(theme.meter.low, side_bg, UI_FLOOR);
    let waveform_active_fg = ensure_contrast_hsl(theme.accent, side_bg, UI_FLOOR);
    let waveform_peak_fg = ensure_contrast_hsl(theme.meter.high, side_bg, UI_FLOOR);
    let waveform_playhead = ensure_contrast_hsl(theme.playhead, side_bg, UI_FLOOR);

    let set_badge_bg = cta_bg;
    let set_badge_fg = cta_fg;
    let (set_badge_selected_bg, set_badge_selected_fg) =
        if contrast_ratio(set_badge_bg, selected_bg) >= 1.50 {
            (set_badge_bg, set_badge_fg)
        } else {
            // Invert the pill on selected rows when accent == selection (e.g. mono).
            let bg = selected_fg;
            let fg = contrast_on_fill(bg, selected_bg, theme.background, TEXT_FLOOR);
            (bg, fg)
        };
    let set_name_fg = ensure_contrast_hsl(theme.accent, list_bg, TEXT_FLOOR);

    let non_matching_fg = muted;
    let match_highlight_list = ensure_contrast_hsl(theme.warn, list_bg, TEXT_FLOOR);
    let match_highlight_selected = ensure_contrast_hsl(theme.warn, selected_bg, TEXT_FLOOR);

    let error_bg = adaptive_subtle_fill(list_bg, theme.error, 1.20).unwrap_or(list_bg);
    let error_fg = ensure_contrast_hsl(theme.error, error_bg, TEXT_FLOOR);
    let warn_bg = adaptive_subtle_fill(list_bg, theme.warn, 1.20).unwrap_or(list_bg);
    let warn_fg = ensure_contrast_hsl(theme.warn, warn_bg, TEXT_FLOOR);

    let badges_on_list = adapt_badges(&raw_badges, list_bg, true);
    let badges_on_selected = adapt_badges(&raw_badges, selected_bg, true);
    let badges_on_hover = adapt_badges(&raw_badges, hover_bg, true);

    ExplorerPalette {
        is_rgb: true,
        backdrop_scrim,
        list_bg,
        side_bg,
        text,
        side_text,
        muted,
        side_muted,
        modal_border,
        modal_title,
        pane_divider,
        focused_divider,
        focused_header_bg,
        focused_header_fg,
        unfocused_header_fg,
        toolbar_btn_bg,
        toolbar_btn_fg,
        toolbar_btn_hover_bg,
        toolbar_btn_hover_fg,
        toolbar_btn_disabled_fg,
        breadcrumb_parent,
        breadcrumb_sep,
        breadcrumb_active,
        breadcrumb_hover_fg,
        input_bg,
        input_text,
        input_prompt,
        input_placeholder,
        input_border_active,
        input_border_inactive,
        input_selection_bg,
        input_selection_fg,
        input_caret_bg,
        input_caret_fg,
        cta_bg,
        cta_fg,
        cta_warn_bg,
        cta_warn_fg,
        cta_disabled_bg,
        cta_disabled_fg,
        cancel_bg,
        cancel_fg,
        selected_bg,
        selected_fg,
        selected_muted,
        unfocused_selected_bg,
        unfocused_selected_fg,
        hover_bg,
        hover_fg,
        marked_bg,
        marked_fg,
        marked_glyph,
        marked_glyph_on_selected,
        preview_active_bg,
        preview_active_fg,
        preview_active_glyph,
        waveform_fg,
        waveform_active_fg,
        waveform_peak_fg,
        waveform_playhead,
        set_badge_bg,
        set_badge_fg,
        set_badge_selected_bg,
        set_badge_selected_fg,
        set_name_fg,
        non_matching_fg,
        match_highlight_list,
        match_highlight_selected,
        error_bg,
        error_fg,
        warn_bg,
        warn_fg,
        badges_on_list,
        badges_on_selected,
        badges_on_hover,
    }
}

// ---------------------------------------------------------------------------
// Studio Pinned Sidebar Places
// ---------------------------------------------------------------------------

/// Contributes Rustel Studio's own pinned destinations at the top of the
/// explorer sidebar (`Current Set`, `Sets`, `Samples`, `Recordings`, VST3
/// roots, and recent sets).
pub struct StudioPlaceProvider {
    pub items: Vec<PlaceItem>,
}

impl StudioPlaceProvider {
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        current_set: &Path,
        sets_root: &Path,
        recordings_dir: &Path,
        local_sample_root: Option<&Path>,
        sample_sources: &[PathBuf],
        recent_sets: &[PathBuf],
        vst_folders: &[PathBuf],
        include_vst: bool,
    ) -> Self {
        let mut items = Vec::new();
        if current_set.is_dir() {
            items.push(PlaceItem::new(
                "Current Set",
                current_set.to_path_buf(),
                PlaceSection::PinnedApp,
                PlaceIcon::Set,
            ));
        }
        if sets_root.is_dir() {
            items.push(PlaceItem::new(
                "Sets",
                sets_root.to_path_buf(),
                PlaceSection::PinnedApp,
                PlaceIcon::Set,
            ));
        }
        if let Some(local) = local_sample_root
            && local.is_dir()
        {
            items.push(PlaceItem::new(
                "Samples",
                local.to_path_buf(),
                PlaceSection::PinnedApp,
                PlaceIcon::Audio,
            ));
        }
        for folder in sample_sources.iter().take(3) {
            if folder.is_dir() {
                let label = folder
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "Samples".to_owned());
                items.push(PlaceItem::new(
                    label,
                    folder.clone(),
                    PlaceSection::PinnedApp,
                    PlaceIcon::Audio,
                ));
            }
        }
        if recordings_dir.is_dir() {
            items.push(PlaceItem::new(
                "Recordings",
                recordings_dir.to_path_buf(),
                PlaceSection::PinnedApp,
                PlaceIcon::Audio,
            ));
        }
        if include_vst {
            for folder in vst_folders.iter().take(2) {
                if folder.is_dir() {
                    let label = folder
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "VST3".to_owned());
                    items.push(PlaceItem::new(
                        format!("VST3: {label}"),
                        folder.clone(),
                        PlaceSection::PinnedApp,
                        PlaceIcon::Plugin,
                    ));
                }
            }
            for sys in system_vst3_dirs() {
                if sys.is_dir() {
                    items.push(PlaceItem::new(
                        "System VST3",
                        sys,
                        PlaceSection::PinnedApp,
                        PlaceIcon::Plugin,
                    ));
                    break;
                }
            }
        }
        for recent in recent_sets.iter().take(3) {
            if recent.is_dir() && recent != current_set {
                let label = recent
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "Recent".to_owned());
                items.push(PlaceItem::new(
                    format!("Recent: {label}"),
                    recent.clone(),
                    PlaceSection::PinnedApp,
                    PlaceIcon::Recent,
                ));
            }
        }
        Self { items }
    }
}

impl PlaceProvider for StudioPlaceProvider {
    fn places(&self) -> Vec<PlaceItem> {
        self.items.clone()
    }
}

fn system_vst3_dirs() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut out = Vec::new();
        if let Some(common) = std::env::var_os("COMMONPROGRAMFILES") {
            out.push(PathBuf::from(common).join("VST3"));
        }
        out.push(PathBuf::from(r"C:\Program Files\Common Files\VST3"));
        out
    }
    #[cfg(target_os = "macos")]
    {
        let mut out = Vec::new();
        if let Some(home) = rustel_file_explorer::home_dir() {
            out.push(home.join("Library/Audio/Plug-Ins/VST3"));
        }
        out.push(PathBuf::from("/Library/Audio/Plug-Ins/VST3"));
        out
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let mut out = Vec::new();
        if let Some(home) = rustel_file_explorer::home_dir() {
            out.push(home.join(".vst3"));
        }
        out.push(PathBuf::from("/usr/lib/vst3"));
        out.push(PathBuf::from("/usr/local/lib/vst3"));
        out
    }
}

// ---------------------------------------------------------------------------
// Open-Closed Studio Preview Providers
// ---------------------------------------------------------------------------

/// Build a [`PreviewRegistry`] pre-loaded with all Studio-domain preview
/// providers plus generic directory/text/binary fallbacks.
pub fn studio_preview_registry(theme: &Theme) -> Arc<PreviewRegistry> {
    let syntax_theme = Arc::new(theme.clone());
    let mut reg = PreviewRegistry::with_builtins();
    reg.register(Arc::new(SetFolderPreviewProvider {
        theme: Arc::clone(&syntax_theme),
    }));
    reg.register(Arc::new(ScorePreviewProvider {
        theme: Arc::clone(&syntax_theme),
    }));
    reg.register(Arc::new(AudioSamplePreviewProvider));
    reg.register(Arc::new(SampleFolderPreviewProvider));
    reg.register(Arc::new(MidiPreviewProvider {
        theme: Arc::clone(&syntax_theme),
    }));
    reg.register(Arc::new(SoundFontPreviewProvider));
    reg.register(Arc::new(Vst3PreviewProvider));
    reg.register(Arc::new(StrudelExportPreviewProvider {
        theme: syntax_theme,
    }));
    Arc::new(reg)
}

fn highlight_score_lines(
    source: &str,
    language: Language,
    theme: &Theme,
    bg: Color,
    is_rgb: bool,
    unicode_symbols: bool,
    max_lines: usize,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let total_lines = source.lines().count();
    let gutter_width = total_lines.min(max_lines).max(1).to_string().len().max(2);
    let gutter_bar = if unicode_symbols { "│" } else { "|" };
    let gutter_fg = if is_rgb {
        ensure_contrast_hsl(theme.muted, bg, UI_FLOOR)
    } else {
        theme.muted
    };

    for (idx, raw_line) in source.lines().take(max_lines).enumerate() {
        let clean = raw_line.replace('\t', "  ");
        let clusters: Vec<&str> = clean.graphemes(true).collect();
        let tokens = syntax::classify_for_language(language, clusters.iter().copied());
        let mut spans = Vec::new();
        spans.push(Span::styled(
            format!("{:>width$} {gutter_bar} ", idx + 1, width = gutter_width),
            Style::default().fg(gutter_fg),
        ));
        let mut i = 0usize;
        while i < clusters.len() {
            let tok = tokens[i];
            let mut j = i + 1;
            while j < clusters.len() && tokens[j] == tok {
                j += 1;
            }
            let run: String = clusters[i..j].concat();
            let raw_fg = tok.color(theme);
            let fg = if is_rgb {
                let floor = if tok == Token::Comment {
                    UI_FLOOR
                } else {
                    TEXT_FLOOR
                };
                ensure_contrast_hsl(raw_fg, bg, floor)
            } else {
                raw_fg
            };
            let mut style = Style::default().fg(fg);
            if matches!(tok, Token::Keyword) {
                style = style.add_modifier(Modifier::BOLD);
            }
            spans.push(Span::styled(run, style));
            i = j;
        }
        lines.push(Line::from(spans));
    }
    if total_lines > max_lines {
        let ellipsis = if unicode_symbols { "…" } else { "..." };
        lines.push(Line::from(Span::styled(
            format!("{ellipsis} {} more line(s)", total_lines - max_lines),
            Style::default().fg(gutter_fg),
        )));
    }
    lines
}

fn read_bounded_utf8(path: &Path, max_bytes: usize) -> Option<(String, bool)> {
    let mut file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let truncated = meta.len() > max_bytes as u64;
    let mut buf = Vec::with_capacity((meta.len() as usize).min(max_bytes));
    file.by_ref()
        .take(max_bytes as u64)
        .read_to_end(&mut buf)
        .ok()?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    Some((text, truncated))
}

fn language_short_badge(lang: Language) -> &'static str {
    match lang {
        Language::Strudel => "STR",
        Language::Tidal => "TDL",
        Language::Mondo => "MND",
        Language::Mini => "MIN",
        #[cfg(feature = "supercollider")]
        Language::SuperCollider => "SCD",
    }
}

fn language_display_name(lang: Language) -> &'static str {
    match lang {
        Language::Strudel => "STRUDEL",
        Language::Tidal => "TIDAL",
        Language::Mondo => "MONDO",
        Language::Mini => "MINI",
        #[cfg(feature = "supercollider")]
        Language::SuperCollider => "SUPERCOLLIDER",
    }
}

fn detect_tempo_hint(source: &str) -> Option<String> {
    for line in source.lines().take(60) {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("setcpm(")
            && let Some(end) = rest.find(')')
        {
            let expr = rest[..end].trim();
            if !expr.is_empty() && expr.len() <= 24 {
                return Some(format!("{expr} cpm"));
            }
        }
        if let Some(rest) = trimmed.strip_prefix("setcps(")
            && let Some(end) = rest.find(')')
        {
            let expr = rest[..end].trim();
            if !expr.is_empty() && expr.len() <= 24 {
                return Some(format!("{expr} cps"));
            }
        }
    }
    None
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn format_duration(secs: f64, unicode_symbols: bool) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return if unicode_symbols { "—" } else { "-" }.to_owned();
    }
    if secs < 10.0 {
        format!("{secs:.2}s")
    } else if secs < 60.0 {
        format!("{secs:.1}s")
    } else {
        let mins = (secs / 60.0).floor() as u64;
        let rem = secs - (mins as f64) * 60.0;
        format!("{mins}:{rem:04.1}")
    }
}

// 1. Rustel Set Folder Preview (priority 120)
struct SetFolderPreviewProvider {
    theme: Arc<Theme>,
}

impl PreviewProvider for SetFolderPreviewProvider {
    fn name(&self) -> &'static str {
        "rustel-set"
    }

    fn priority(&self) -> i32 {
        120
    }

    fn supports(&self, _path: &Path, is_dir: bool, is_set_folder: bool) -> bool {
        is_dir && is_set_folder
    }

    fn load(&self, ctx: &PreviewContext<'_>) -> Option<PreviewDocument> {
        let manifest = SetManifest::load(ctx.path);
        let title = ctx
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| ctx.path.display().to_string());

        let mut seen = std::collections::HashSet::new();
        let mut scene_items = Vec::new();
        if let Some(manifest) = &manifest {
            for entry in &manifest.scenes {
                let p = ctx.path.join(&entry.file);
                if p.is_file() {
                    let lang = Language::of_path(&p).unwrap_or_default();
                    let mut detail_parts = Vec::new();
                    if let Some(pad) = entry.pad {
                        detail_parts.push(format!("pad {}", pad.label()));
                    }
                    if entry.rewind {
                        detail_parts.push("rewind".to_owned());
                    }
                    seen.insert(entry.file.clone());
                    let sep = if ctx.unicode_symbols { " · " } else { " | " };
                    scene_items.push(PreviewSelectableItem {
                        label: entry.file.clone(),
                        detail: detail_parts.join(sep),
                        path: p,
                        badge: Some(language_short_badge(lang).to_owned()),
                    });
                }
            }
        }

        let mut sample_count = 0usize;
        let mut take_count = 0usize;
        if let Ok(read) = std::fs::read_dir(ctx.path) {
            let mut extra_scores = Vec::new();
            for entry in read.take(512).flatten() {
                if ctx.is_cancelled() {
                    return None;
                }
                let p = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if p.is_file() {
                    if Language::of_path(&p).is_some() && !seen.contains(&name) {
                        extra_scores.push((name, p));
                    } else if is_sample_audio(&p) {
                        sample_count += 1;
                    }
                } else if p.is_dir() && name.eq_ignore_ascii_case("sessions") {
                    if let Ok(sess) = std::fs::read_dir(&p) {
                        take_count = sess
                            .take(256)
                            .flatten()
                            .filter(|e| {
                                e.path()
                                    .extension()
                                    .is_some_and(|x| x.eq_ignore_ascii_case("rustel-session"))
                            })
                            .count();
                    }
                } else if p.is_dir()
                    && !name.eq_ignore_ascii_case("exports")
                    && !name.starts_with('.')
                    && let Ok(sub) = std::fs::read_dir(&p)
                {
                    sample_count += sub
                        .take(128)
                        .flatten()
                        .filter(|e| e.path().is_file() && is_sample_audio(&e.path()))
                        .count();
                }
            }
            extra_scores.sort_by_key(|a| a.0.to_lowercase());
            for (name, p) in extra_scores {
                let lang = Language::of_path(&p).unwrap_or_default();
                scene_items.push(PreviewSelectableItem {
                    label: name,
                    detail: String::new(),
                    path: p,
                    badge: Some(language_short_badge(lang).to_owned()),
                });
            }
        }

        let mut metadata = vec![("Scenes".to_owned(), scene_items.len().to_string())];
        if sample_count > 0 {
            metadata.push(("Local samples".to_owned(), sample_count.to_string()));
        }
        if take_count > 0 {
            metadata.push(("Session takes".to_owned(), take_count.to_string()));
        }
        if let Some(m) = &manifest {
            if m.prebake.as_ref().is_some_and(|s| !s.trim().is_empty()) {
                metadata.push(("Prebake".to_owned(), "included".to_owned()));
            }
            if let Some(limiter) = &m.limiter {
                metadata.push(("Limiter".to_owned(), limiter.clone()));
            }
        }

        let active_item = if scene_items.is_empty() {
            0
        } else {
            ctx.selected_sub_item.min(scene_items.len() - 1)
        };

        let mut body = Vec::new();
        let mut body_header = None;
        let mut truncated = false;
        if let Some(active) = scene_items.get(active_item)
            && let Some((text, trunc)) = read_bounded_utf8(&active.path, ctx.max_bytes)
        {
            truncated = trunc;
            let lang = Language::of_path(&active.path).unwrap_or_default();
            let line_count = text.lines().count();
            body_header = Some(format!("{} ({} lines)", active.label, line_count));
            body = highlight_score_lines(
                &text,
                lang,
                &self.theme,
                ctx.palette.side_bg,
                ctx.palette.is_rgb,
                ctx.unicode_symbols,
                80,
            );
        }

        let sep = if ctx.unicode_symbols { "·" } else { "|" };
        let hint = if ctx.unicode_symbols {
            "Enter opens Set · l / → browses files inside"
        } else {
            "Enter opens Set | l / Right browses files inside"
        };
        Some(PreviewDocument {
            title,
            badges: vec![PreviewBadge::new("RUSTEL SET", BadgeTone::Accent)],
            metadata,
            audio_action: None,
            items_header: (!scene_items.is_empty())
                .then(|| format!("Scenes ({}) {sep} [ / ] or click", scene_items.len())),
            items: scene_items,
            active_item,
            waveform: None,
            body_header,
            body,
            action_hint: Some(hint.to_owned()),
            truncated,
        })
    }
}

// 2. Score Preview (priority 110)
struct ScorePreviewProvider {
    theme: Arc<Theme>,
}

impl PreviewProvider for ScorePreviewProvider {
    fn name(&self) -> &'static str {
        "rustel-score"
    }

    fn priority(&self) -> i32 {
        110
    }

    fn supports(&self, path: &Path, is_dir: bool, _is_set_folder: bool) -> bool {
        !is_dir
            && (Language::of_path(path).is_some()
                || path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("csd")))
    }

    fn load(&self, ctx: &PreviewContext<'_>) -> Option<PreviewDocument> {
        let is_csound = ctx
            .path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("csd"));
        let lang = Language::of_path(ctx.path).unwrap_or(Language::Strudel);
        let (text, truncated) = read_bounded_utf8(ctx.path, ctx.max_bytes)?;
        let meta = ScoreMeta::parse(&text, lang);
        let title = ctx
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| ctx.path.display().to_string());
        let line_count = text.lines().count();

        let mut metadata = Vec::new();
        if let Some(song_title) = meta.first("title")
            && !song_title.is_empty()
        {
            metadata.push(("Title".to_owned(), song_title.to_owned()));
        }
        if let Some(by) = meta.first("by")
            && !by.is_empty()
        {
            metadata.push(("Author".to_owned(), by.to_owned()));
        }
        if let Some(tempo) = detect_tempo_hint(&text) {
            metadata.push(("Tempo".to_owned(), tempo));
        }
        let size_str = ctx
            .file_size
            .map(format_bytes)
            .unwrap_or_else(|| format_bytes(text.len() as u64));
        let sep = if ctx.unicode_symbols { "·" } else { "|" };
        metadata.push((
            "Size".to_owned(),
            format!("{line_count} lines {sep} {size_str}"),
        ));

        let body = highlight_score_lines(
            &text,
            lang,
            &self.theme,
            ctx.palette.side_bg,
            ctx.palette.is_rgb,
            ctx.unicode_symbols,
            100,
        );

        let badge = if is_csound {
            "CSOUND"
        } else {
            language_display_name(lang)
        };

        Some(PreviewDocument {
            title,
            badges: vec![PreviewBadge::new(badge, BadgeTone::Accent)],
            metadata,
            audio_action: None,
            items_header: None,
            items: Vec::new(),
            active_item: 0,
            waveform: None,
            body_header: Some("Source Preview".to_owned()),
            body,
            action_hint: None,
            truncated,
        })
    }
}

// 3. Audio Sample Preview (priority 110)
struct AudioSamplePreviewProvider;

impl PreviewProvider for AudioSamplePreviewProvider {
    fn name(&self) -> &'static str {
        "rustel-audio"
    }

    fn priority(&self) -> i32 {
        110
    }

    fn supports(&self, path: &Path, is_dir: bool, _is_set_folder: bool) -> bool {
        !is_dir && ExplorerItemKind::classify(path, false, false).is_audio()
    }

    fn load(&self, ctx: &PreviewContext<'_>) -> Option<PreviewDocument> {
        let title = ctx
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| ctx.path.display().to_string());
        let ext = ctx
            .path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("AUDIO")
            .to_ascii_uppercase();
        let facts = local_file_facts(ctx.path);
        let mut metadata = Vec::new();
        if let Some(sound) = &facts.sound {
            let mut fmt_parts = Vec::new();
            if let Some(codec) = sound.codec {
                fmt_parts.push(codec.to_owned());
            }
            if let Some(rate) = sound.rate {
                fmt_parts.push(format!("{:.1} kHz", f64::from(rate) / 1000.0));
            }
            if let Some(bits) = sound.bits {
                fmt_parts.push(format!("{bits}-bit"));
            }
            if let Some(ch) = sound.channels {
                fmt_parts.push(match ch {
                    1 => "Mono".to_owned(),
                    2 => "Stereo".to_owned(),
                    n => format!("{n} ch"),
                });
            }
            let sep = if ctx.unicode_symbols { " · " } else { " | " };
            if !fmt_parts.is_empty() {
                metadata.push(("Format".to_owned(), fmt_parts.join(sep)));
            }
            if let Some(secs) = sound.seconds {
                metadata.push((
                    "Duration".to_owned(),
                    format_duration(secs, ctx.unicode_symbols),
                ));
            }
        }
        if let Some(bytes) = facts.bytes.or(ctx.file_size) {
            metadata.push(("Size".to_owned(), format_bytes(bytes)));
        }

        let waveform = if ext == "WAV" {
            extract_wav_waveform(ctx.path, 48, ctx.cancelled)
        } else {
            None
        };

        let playable = is_sample_audio(ctx.path);
        let audio_action = playable.then(|| PreviewAudioAction {
            path: ctx.path.to_path_buf(),
            summary: title.clone(),
        });

        let stem = ctx
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "sample".to_owned());
        let parent_bank = ctx
            .path
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned());

        let mut body = Vec::new();
        if let Some(bank) = &parent_bank {
            body.push(Line::from(Span::styled(
                format!("Bank folder: {bank}"),
                Style::default().fg(ctx.palette.side_muted),
            )));
            body.push(Line::from(Span::styled(
                format!("Usage: s(\"{bank}\") // or {stem}"),
                Style::default().fg(ctx.palette.side_text),
            )));
        }

        Some(PreviewDocument {
            title,
            badges: vec![PreviewBadge::new(ext, BadgeTone::Ok)],
            metadata,
            audio_action,
            items_header: None,
            items: Vec::new(),
            active_item: 0,
            waveform,
            body_header: (!body.is_empty()).then(|| "Sample Info".to_owned()),
            body,
            action_hint: Some(if playable {
                if ctx.unicode_symbols {
                    "Space or click [ ▶ Play ] to audition".to_owned()
                } else {
                    "Space or click [ > Play ] to audition".to_owned()
                }
            } else {
                "Header inspected (format not supported for live audition)".to_owned()
            }),
            truncated: false,
        })
    }
}

// 4. Sample Pack Folder Preview (priority 105)
struct SampleFolderPreviewProvider;

impl PreviewProvider for SampleFolderPreviewProvider {
    fn name(&self) -> &'static str {
        "rustel-sample-folder"
    }

    fn priority(&self) -> i32 {
        105
    }

    fn supports(&self, _path: &Path, is_dir: bool, is_set_folder: bool) -> bool {
        is_dir && !is_set_folder
    }

    fn load(&self, ctx: &PreviewContext<'_>) -> Option<PreviewDocument> {
        let read = std::fs::read_dir(ctx.path).ok()?;
        let mut audio_files: Vec<(String, PathBuf, u64)> = Vec::new();
        let mut sub_banks = 0usize;
        let mut total_bytes = 0u64;

        for entry in read.take(300).flatten() {
            if ctx.is_cancelled() {
                return None;
            }
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            if p.is_file() && ExplorerItemKind::classify(&p, false, false).is_audio() {
                let sz = entry.metadata().map(|m| m.len()).unwrap_or(0);
                total_bytes = total_bytes.saturating_add(sz);
                audio_files.push((name, p, sz));
            } else if p.is_dir()
                && sub_banks < 16
                && let Ok(sub) = std::fs::read_dir(&p)
            {
                let mut found_in_sub = false;
                for se in sub.take(32).flatten() {
                    let sp = se.path();
                    if sp.is_file() && ExplorerItemKind::classify(&sp, false, false).is_audio() {
                        found_in_sub = true;
                        let sz = se.metadata().map(|m| m.len()).unwrap_or(0);
                        total_bytes = total_bytes.saturating_add(sz);
                        if audio_files.len() < 40 {
                            let rel = format!("{name}/{}", se.file_name().to_string_lossy());
                            audio_files.push((rel, sp, sz));
                        }
                    }
                }
                if found_in_sub {
                    sub_banks += 1;
                }
            }
        }

        if audio_files.is_empty() {
            return None;
        }
        audio_files.sort_by_key(|a| a.0.to_lowercase());
        let total_audio = audio_files.len();
        audio_files.truncate(40);

        let title = ctx
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| ctx.path.display().to_string());

        let items: Vec<PreviewSelectableItem> = audio_files
            .iter()
            .map(|(label, path, sz)| {
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("AUD")
                    .to_ascii_uppercase();
                PreviewSelectableItem {
                    label: label.clone(),
                    detail: format_bytes(*sz),
                    path: path.clone(),
                    badge: Some(ext),
                }
            })
            .collect();

        let active_item = ctx.selected_sub_item.min(items.len().saturating_sub(1));
        let active_path = items.get(active_item).map(|it| &it.path);
        let waveform = active_path
            .filter(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("wav"))
            })
            .and_then(|p| extract_wav_waveform(p, 48, ctx.cancelled));
        let audio_action = active_path
            .filter(|p| is_sample_audio(p))
            .map(|p| PreviewAudioAction {
                path: p.clone(),
                summary: items[active_item].label.clone(),
            });

        let mut metadata = vec![
            ("Audio files".to_owned(), total_audio.to_string()),
            ("Total size".to_owned(), format_bytes(total_bytes)),
        ];
        if sub_banks > 0 {
            metadata.push(("Sub-banks".to_owned(), sub_banks.to_string()));
        }

        let bank_name = title.to_ascii_lowercase().replace(' ', "-");
        let body = vec![Line::from(Span::styled(
            format!("s(\"{bank_name}\")  // or .bank(\"{bank_name}\")"),
            Style::default().fg(ctx.palette.side_text),
        ))];

        let sep = if ctx.unicode_symbols { "·" } else { "|" };
        Some(PreviewDocument {
            title,
            badges: vec![PreviewBadge::new("SAMPLE PACK", BadgeTone::Ok)],
            metadata,
            audio_action,
            items_header: Some(format!("Samples ({}) {sep} [ / ] or click", items.len())),
            items,
            active_item,
            waveform,
            body_header: Some("Strudel Snippet".to_owned()),
            body,
            action_hint: Some(format!(
                "Space previews selected sample {sep} never auto-plays"
            )),
            truncated: false,
        })
    }
}

// 5. MIDI Preview (priority 110)
struct MidiPreviewProvider {
    theme: Arc<Theme>,
}

impl PreviewProvider for MidiPreviewProvider {
    fn name(&self) -> &'static str {
        "rustel-midi"
    }

    fn priority(&self) -> i32 {
        110
    }

    fn supports(&self, path: &Path, is_dir: bool, _is_set_folder: bool) -> bool {
        !is_dir
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("mid") || e.eq_ignore_ascii_case("midi"))
    }

    fn load(&self, ctx: &PreviewContext<'_>) -> Option<PreviewDocument> {
        let title = ctx
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| ctx.path.display().to_string());
        let opts = rustel_smf::ImportOptions {
            max_source_bytes: 32 * 1024,
            ..rustel_smf::ImportOptions::default()
        };
        match rustel_smf::import_smf_file(ctx.path, &opts) {
            Ok(imported) => {
                let notes: usize = imported.report.lanes.iter().map(|l| l.notes).sum();
                let mut metadata = vec![
                    ("Bars".to_owned(), imported.report.bars.to_string()),
                    ("Tracks".to_owned(), imported.report.lanes.len().to_string()),
                    ("Notes".to_owned(), notes.to_string()),
                ];
                if let Some(sz) = ctx.file_size {
                    metadata.push(("Size".to_owned(), format_bytes(sz)));
                }
                let body = highlight_score_lines(
                    &imported.source,
                    Language::Strudel,
                    &self.theme,
                    ctx.palette.side_bg,
                    ctx.palette.is_rgb,
                    ctx.unicode_symbols,
                    48,
                );
                Some(PreviewDocument {
                    title,
                    badges: vec![PreviewBadge::new("MIDI", BadgeTone::Warn)],
                    metadata,
                    audio_action: None,
                    items_header: None,
                    items: Vec::new(),
                    active_item: 0,
                    waveform: None,
                    body_header: Some("Imported Strudel Preview".to_owned()),
                    body,
                    action_hint: Some("Imports as a new .strudel scene in this Set".to_owned()),
                    truncated: false,
                })
            }
            Err(err) => Some(PreviewDocument {
                title,
                badges: vec![PreviewBadge::new("MIDI", BadgeTone::Warn)],
                metadata: vec![("Parse".to_owned(), err.to_string())],
                ..PreviewDocument::default()
            }),
        }
    }
}

// 6. SoundFont Preview (priority 105)
struct SoundFontPreviewProvider;

impl PreviewProvider for SoundFontPreviewProvider {
    fn name(&self) -> &'static str {
        "rustel-soundfont"
    }

    fn priority(&self) -> i32 {
        105
    }

    fn supports(&self, path: &Path, is_dir: bool, _is_set_folder: bool) -> bool {
        !is_dir
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("sf2") || e.eq_ignore_ascii_case("sfz"))
    }

    fn load(&self, ctx: &PreviewContext<'_>) -> Option<PreviewDocument> {
        let title = ctx
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| ctx.path.display().to_string());
        let is_sfz = ctx
            .path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("sfz"));
        let mut metadata = Vec::new();
        if let Some(sz) = ctx.file_size {
            metadata.push(("Size".to_owned(), format_bytes(sz)));
        }
        let mut body = Vec::new();
        if is_sfz {
            if let Some((text, _)) = read_bounded_utf8(ctx.path, 32 * 1024) {
                let regions = text.matches("<region>").count();
                let groups = text.matches("<group>").count();
                metadata.push(("Regions".to_owned(), regions.to_string()));
                if groups > 0 {
                    metadata.push(("Groups".to_owned(), groups.to_string()));
                }
                for line in text.lines().take(24) {
                    body.push(Line::from(Span::styled(
                        line.to_owned(),
                        Style::default().fg(ctx.palette.side_text),
                    )));
                }
            }
        } else if let Ok(mut file) = File::open(ctx.path) {
            let mut head = [0u8; 512];
            if let Ok(n) = file.read(&mut head)
                && n >= 12
                && &head[0..4] == b"RIFF"
                && &head[8..12] == b"sfbk"
            {
                metadata.push(("Container".to_owned(), "RIFF SoundFont 2".to_owned()));
                if let Some(pos) = head[..n].windows(4).position(|w| w == b"INAM")
                    && pos + 8 <= n
                {
                    let len = u32::from_le_bytes([
                        head[pos + 4],
                        head[pos + 5],
                        head[pos + 6],
                        head[pos + 7],
                    ]) as usize;
                    let end = (pos + 8 + len).min(n);
                    let raw = &head[pos + 8..end];
                    let bank = String::from_utf8_lossy(raw)
                        .trim_end_matches('\0')
                        .trim()
                        .to_owned();
                    if !bank.is_empty() {
                        metadata.push(("Bank".to_owned(), bank));
                    }
                }
            }
        }

        Some(PreviewDocument {
            title,
            badges: vec![PreviewBadge::new(
                if is_sfz { "SFZ" } else { "SOUNDFONT" },
                BadgeTone::Accent,
            )],
            metadata,
            audio_action: None,
            items_header: None,
            items: Vec::new(),
            active_item: 0,
            waveform: None,
            body_header: (!body.is_empty()).then(|| "SFZ Definition".to_owned()),
            body,
            action_hint: None,
            truncated: false,
        })
    }
}

// 7. VST3 Plugin / Preset Preview (priority 105)
struct Vst3PreviewProvider;

impl PreviewProvider for Vst3PreviewProvider {
    fn name(&self) -> &'static str {
        "rustel-vst3"
    }

    fn priority(&self) -> i32 {
        105
    }

    fn supports(&self, path: &Path, _is_dir: bool, _is_set_folder: bool) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("vst3") || e.eq_ignore_ascii_case("vstpreset"))
    }

    fn load(&self, ctx: &PreviewContext<'_>) -> Option<PreviewDocument> {
        let title = ctx
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| ctx.path.display().to_string());
        let is_preset = ctx
            .path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("vstpreset"));
        let mut metadata = vec![(
            "Kind".to_owned(),
            if is_preset {
                "VST3 Preset".to_owned()
            } else if ctx.is_dir {
                "VST3 Plugin Bundle".to_owned()
            } else {
                "VST3 Plugin Module".to_owned()
            },
        )];
        if let Some(sz) = ctx.file_size {
            metadata.push(("Size".to_owned(), format_bytes(sz)));
        }
        Some(PreviewDocument {
            title,
            badges: vec![PreviewBadge::new(
                if is_preset { "VST PRESET" } else { "VST3" },
                BadgeTone::Warn,
            )],
            metadata,
            ..PreviewDocument::default()
        })
    }
}

// 8. Strudel Pattern Export JSON Preview (priority 105)
struct StrudelExportPreviewProvider {
    theme: Arc<Theme>,
}

impl PreviewProvider for StrudelExportPreviewProvider {
    fn name(&self) -> &'static str {
        "strudel-export"
    }

    fn priority(&self) -> i32 {
        105
    }

    fn supports(&self, path: &Path, is_dir: bool, _is_set_folder: bool) -> bool {
        !is_dir
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("json"))
            && !path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(SET_FILE_NAME))
    }

    fn load(&self, ctx: &PreviewContext<'_>) -> Option<PreviewDocument> {
        if ctx.is_cancelled() {
            return None;
        }
        let (text, truncated) = read_bounded_utf8(ctx.path, ctx.max_bytes)?;
        if ctx.is_cancelled() {
            return None;
        }
        let value: serde_json::Value = serde_json::from_str(&text).ok()?;
        let object = value.as_object()?;

        let mut patterns: Vec<(String, String)> = Vec::new();
        for (key, val) in object {
            match val {
                serde_json::Value::String(code) if !matches!(key.as_str(), "import" | "export") => {
                    let label = ScoreMeta::parse(code, Language::Strudel)
                        .first("title")
                        .filter(|s| !s.is_empty())
                        .map_or_else(|| key.clone(), str::to_owned);
                    patterns.push((label, code.clone()));
                }
                serde_json::Value::Object(fields) => {
                    if let Some(code) = fields.get("code").and_then(|c| c.as_str()) {
                        let label = ScoreMeta::parse(code, Language::Strudel)
                            .first("title")
                            .filter(|s| !s.is_empty())
                            .map_or_else(|| key.clone(), str::to_owned);
                        patterns.push((label, code.to_owned()));
                    }
                }
                _ => {}
            }
        }
        if patterns.is_empty() {
            return None;
        }

        let title = ctx
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| ctx.path.display().to_string());
        let count = patterns.len();
        let plural = if count == 1 { "pattern" } else { "patterns" };
        let items: Vec<PreviewSelectableItem> = patterns
            .iter()
            .map(|(name, code)| PreviewSelectableItem {
                label: name.clone(),
                detail: format!("{} lines", code.lines().count()),
                path: ctx.path.to_path_buf(),
                badge: Some("STR".to_owned()),
            })
            .collect();
        let active_item = ctx.selected_sub_item.min(items.len().saturating_sub(1));
        let (active_name, active_code) = &patterns[active_item];
        let body = highlight_score_lines(
            active_code,
            Language::Strudel,
            &self.theme,
            ctx.palette.side_bg,
            ctx.palette.is_rgb,
            ctx.unicode_symbols,
            60,
        );

        let sep = if ctx.unicode_symbols { "·" } else { "|" };
        Some(PreviewDocument {
            title,
            badges: vec![PreviewBadge::new("STRUDEL EXPORT", BadgeTone::Accent)],
            metadata: vec![
                (
                    "Summary".to_owned(),
                    format!("Strudel export - {count} {plural}"),
                ),
                ("Patterns".to_owned(), count.to_string()),
            ],
            audio_action: None,
            items_header: Some(format!("Patterns ({count}) {sep} [ / ] or click")),
            items,
            active_item,
            waveform: None,
            body_header: Some(active_name.clone()),
            body,
            action_hint: Some("Imports every pattern as a .strudel scene".to_owned()),
            truncated,
        })
    }
}

// ---------------------------------------------------------------------------
// Bounded WAV peak waveform extraction (no full-file decode)
// ---------------------------------------------------------------------------

const KSDATAFORMAT_SUBTYPE_PCM: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: [u8; 16] = [
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

/// Extract a normalized peak waveform envelope (`buckets` points in `0.0..=1.0`)
/// directly from a WAV `data` chunk using bounded reads (at most 512 KiB of
/// sample windows regardless of file length).
fn extract_wav_waveform(
    path: &Path,
    buckets: usize,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Option<WaveformPreview> {
    use std::sync::atomic::Ordering;

    if buckets == 0 || cancelled.load(Ordering::Relaxed) {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let mut header = [0u8; 12];
    file.read_exact(&mut header).ok()?;
    if &header[0..4] != b"RIFF" || &header[8..12] != b"WAVE" {
        return None;
    }

    let mut audio_format = 0u16;
    let mut channels = 0u16;
    let mut bits_per_sample = 0u16;
    let mut data_offset = None;
    let mut data_size = 0u64;

    let mut pos = 12u64;
    for _ in 0..32 {
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        file.seek(SeekFrom::Start(pos)).ok()?;
        let mut chunk_hdr = [0u8; 8];
        if file.read_exact(&mut chunk_hdr).is_err() {
            break;
        }
        let id = &chunk_hdr[0..4];
        let size = u64::from(u32::from_le_bytes([
            chunk_hdr[4],
            chunk_hdr[5],
            chunk_hdr[6],
            chunk_hdr[7],
        ]));
        if id == b"fmt " && size >= 16 {
            let read_len = (size as usize).min(40);
            let mut fmt = [0u8; 40];
            file.read_exact(&mut fmt[..read_len]).ok()?;
            let raw_format = u16::from_le_bytes([fmt[0], fmt[1]]);
            channels = u16::from_le_bytes([fmt[2], fmt[3]]);
            bits_per_sample = u16::from_le_bytes([fmt[14], fmt[15]]);
            audio_format = if raw_format == 0xFFFE {
                if read_len >= 40 {
                    let sub = &fmt[24..40];
                    if sub == KSDATAFORMAT_SUBTYPE_PCM {
                        1
                    } else if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
                        3
                    } else {
                        0
                    }
                } else {
                    0
                }
            } else {
                raw_format
            };
        } else if id == b"data" {
            data_offset = Some(pos + 8);
            data_size = size;
            break;
        }
        let step = size.checked_add(size & 1)?;
        pos = pos.checked_add(8)?.checked_add(step)?;
    }

    let data_offset = data_offset?;
    let clamped_size = data_size.min(file_len.saturating_sub(data_offset));
    if channels == 0
        || clamped_size == 0
        || bits_per_sample == 0
        || !bits_per_sample.is_multiple_of(8)
    {
        return None;
    }
    let bytes_per_sample = usize::from(bits_per_sample / 8);
    if !matches!((audio_format, bytes_per_sample), (1, 1..=4) | (3, 4)) {
        return None;
    }
    let frame_bytes = u64::try_from(bytes_per_sample.checked_mul(usize::from(channels))?).ok()?;
    let total_frames = clamped_size / frame_bytes;
    if total_frames == 0 {
        return None;
    }

    let buckets_u64 = buckets as u64;
    let frames_per_bucket = (total_frames / buckets_u64).max(1);
    let max_window_frames = 256u64.min(frames_per_bucket);
    let window_bytes = max_window_frames.saturating_mul(frame_bytes).min(8192) as usize;
    let mut buf = vec![0u8; window_bytes.max(bytes_per_sample)];
    let mut peaks = Vec::with_capacity(buckets);
    let mut global_peak = 0.0_f32;

    for b in 0..buckets {
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        let start_frame = ((b as u64).saturating_mul(total_frames)) / buckets_u64;
        let rel_offset = start_frame.saturating_mul(frame_bytes);
        if rel_offset >= clamped_size {
            peaks.push(0.0);
            continue;
        }
        let remaining = (clamped_size - rel_offset) as usize;
        let to_read = buf.len().min(remaining);
        let byte_pos = data_offset.saturating_add(rel_offset);
        if file.seek(SeekFrom::Start(byte_pos)).is_err() {
            peaks.push(0.0);
            continue;
        }
        let Ok(n) = file.read(&mut buf[..to_read]) else {
            peaks.push(0.0);
            continue;
        };
        let mut bucket_peak = 0.0_f32;
        for chunk in buf[..n].chunks_exact(bytes_per_sample) {
            let amp = decode_wav_sample(audio_format, chunk).abs();
            if amp > bucket_peak {
                bucket_peak = amp;
            }
        }
        if bucket_peak > global_peak {
            global_peak = bucket_peak;
        }
        peaks.push(bucket_peak.clamp(0.0, 1.0));
    }

    let caption = if global_peak > 1e-6 {
        let db = 20.0 * global_peak.log10();
        Some(format!("Peak: {db:.1} dBFS"))
    } else {
        Some("Silent".to_owned())
    };
    Some(WaveformPreview { peaks, caption })
}

fn decode_wav_sample(audio_format: u16, bytes: &[u8]) -> f32 {
    match (audio_format, bytes.len()) {
        (1, 1) => (f32::from(bytes[0]) - 128.0) / 128.0,
        (1, 2) => f32::from(i16::from_le_bytes([bytes[0], bytes[1]])) / 32_768.0,
        (1, 3) => {
            let sign = if bytes[2] & 0x80 != 0 { 0xFF } else { 0x00 };
            let val = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], sign]);
            val as f32 / 8_388_608.0
        }
        (1, 4) => {
            let val = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            val as f32 / 2_147_483_648.0
        }
        (3, 4) => {
            let val = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            if val.is_finite() { val } else { 0.0 }
        }
        _ => 0.0,
    }
}

// ---------------------------------------------------------------------------
// Automated WCAG Contrast & Preview Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{RANDOMIZE_THEME, randomize_theme, write_color};
    use std::sync::atomic::AtomicBool;

    fn adversarial_community_themes() -> Vec<Theme> {
        let base = Theme::built_in_default();
        let make = |name: &str, f: fn(&mut Theme)| {
            let mut t = base.clone();
            t.name = name.to_owned();
            f(&mut t);
            t
        };
        vec![
            make("adversarial-midgrey", |t| {
                t.background = Color::Rgb(119, 119, 119);
                t.surface = Color::Rgb(119, 119, 119);
                t.overlay = Color::Rgb(119, 119, 119);
                t.foreground = Color::Rgb(124, 124, 124);
                t.muted = Color::Rgb(115, 115, 115);
                t.rule = Color::Rgb(120, 120, 120);
                t.accent = Color::Rgb(130, 120, 140);
                t.selection = Color::Rgb(119, 119, 119);
                t.selection_text = Color::Rgb(121, 121, 121);
            }),
            make("adversarial-pastel-white", |t| {
                t.background = Color::Rgb(255, 255, 255);
                t.surface = Color::Rgb(252, 252, 252);
                t.overlay = Color::Rgb(255, 255, 255);
                t.foreground = Color::Rgb(180, 180, 180);
                t.accent = Color::Rgb(255, 230, 120);
                t.ok = Color::Rgb(180, 255, 200);
                t.warn = Color::Rgb(255, 240, 150);
                t.error = Color::Rgb(255, 190, 190);
                t.selection = Color::Rgb(250, 250, 250);
                t.selection_text = Color::Rgb(220, 220, 220);
            }),
            make("adversarial-pure-mono", |t| {
                t.background = Color::Rgb(0, 0, 0);
                t.surface = Color::Rgb(0, 0, 0);
                t.overlay = Color::Rgb(0, 0, 0);
                t.foreground = Color::Rgb(255, 255, 255);
                t.accent = Color::Rgb(255, 255, 255);
                t.selection = Color::Rgb(255, 255, 255);
                t.selection_text = Color::Rgb(255, 255, 255);
            }),
        ]
    }

    #[test]
    fn explorer_palette_meets_wcag_contrast_across_all_themes() {
        let built_ins: Vec<Theme> = Theme::built_in_names()
            .filter(|&name| name != RANDOMIZE_THEME)
            .map(|name| Theme::built_in(name).unwrap_or_else(|| panic!("{name} is missing")))
            .collect();

        #[cfg(feature = "themes")]
        assert!(
            built_ins.len() >= 70,
            "expected full built-in catalogue + showroom, got {}",
            built_ins.len()
        );

        let randomized = (0..200_u32).map(|step| {
            let seed = step.wrapping_mul(2_654_435_761) | 1;
            let mut t = randomize_theme(seed);
            t.name = format!("randomize({seed:08x})");
            t
        });

        let mut failures = Vec::new();

        for theme in built_ins
            .into_iter()
            .chain(randomized)
            .chain(adversarial_community_themes())
        {
            let p = palette_from_theme(&theme);
            let measurable = |c: Color| true_rgb(c).is_some();

            // Terminal-palette (`Color::Reset` / `Color::Indexed`) contract:
            // never synthesize RGB colors when theme ground is terminal-owned.
            if !measurable(theme.overlay) || !measurable(theme.background) {
                assert!(
                    !p.is_rgb && !measurable(p.list_bg),
                    "{}: non-RGB theme must keep non-RGB list_bg, got {:?}",
                    theme.name,
                    p.list_bg
                );
                continue;
            }

            let mut check = |role: &str, fg: Color, bg: Color, floor: f32| {
                if !measurable(fg) || !measurable(bg) {
                    return;
                }
                let ratio = contrast_ratio(fg, bg);
                if ratio + 0.005 < floor {
                    failures.push(format!(
                        "{}: {role} is {ratio:.2}:1 (< {floor:.1}:1) [{} on {}]",
                        theme.name,
                        write_color(fg),
                        write_color(bg),
                    ));
                }
            };

            // 1. Primary text, selections, buttons, inputs, alerts (>= 4.5:1)
            for (role, fg, bg) in [
                ("text/list_bg", p.text, p.list_bg),
                ("side_text/side_bg", p.side_text, p.side_bg),
                ("modal_title/list_bg", p.modal_title, p.list_bg),
                ("focused_hdr", p.focused_header_fg, p.focused_header_bg),
                ("toolbar_btn", p.toolbar_btn_fg, p.toolbar_btn_bg),
                (
                    "toolbar_btn_hover",
                    p.toolbar_btn_hover_fg,
                    p.toolbar_btn_hover_bg,
                ),
                ("breadcrumb_active", p.breadcrumb_active, p.side_bg),
                ("breadcrumb_hover", p.breadcrumb_hover_fg, p.hover_bg),
                ("input_text", p.input_text, p.input_bg),
                ("input_prompt", p.input_prompt, p.input_bg),
                (
                    "input_selection",
                    p.input_selection_fg,
                    p.input_selection_bg,
                ),
                ("input_caret", p.input_caret_fg, p.input_caret_bg),
                ("cta_primary", p.cta_fg, p.cta_bg),
                ("cta_overwrite", p.cta_warn_fg, p.cta_warn_bg),
                ("cancel_btn", p.cancel_fg, p.cancel_bg),
                ("selected_focused", p.selected_fg, p.selected_bg),
                (
                    "selected_unfocused",
                    p.unfocused_selected_fg,
                    p.unfocused_selected_bg,
                ),
                ("hovered_row", p.hover_fg, p.hover_bg),
                ("marked_row", p.marked_fg, p.marked_bg),
                (
                    "preview_active_row",
                    p.preview_active_fg,
                    p.preview_active_bg,
                ),
                ("set_badge_text", p.set_badge_fg, p.set_badge_bg),
                (
                    "set_badge_on_sel",
                    p.set_badge_selected_fg,
                    p.set_badge_selected_bg,
                ),
                ("set_name", p.set_name_fg, p.list_bg),
                ("match_hl_list", p.match_highlight_list, p.list_bg),
                ("match_hl_sel", p.match_highlight_selected, p.selected_bg),
                ("error_msg", p.error_fg, p.error_bg),
                ("overwrite_warn", p.warn_fg, p.warn_bg),
            ] {
                check(role, fg, bg, TEXT_FLOOR);
            }

            // 2. Borders, dividers, badges, waveform, secondary metadata (>= 3.0:1)
            for (role, fg, bg) in [
                ("modal_border", p.modal_border, p.list_bg),
                ("pane_divider", p.pane_divider, p.list_bg),
                ("focused_divider", p.focused_divider, p.list_bg),
                ("unfocused_hdr", p.unfocused_header_fg, p.side_bg),
                ("muted/list_bg", p.muted, p.list_bg),
                ("side_muted/side_bg", p.side_muted, p.side_bg),
                ("selected_muted", p.selected_muted, p.selected_bg),
                ("toolbar_btn_disabled", p.toolbar_btn_disabled_fg, p.side_bg),
                ("breadcrumb_parent", p.breadcrumb_parent, p.side_bg),
                ("breadcrumb_sep", p.breadcrumb_sep, p.side_bg),
                ("input_border_active", p.input_border_active, p.list_bg),
                ("input_border_inactive", p.input_border_inactive, p.list_bg),
                ("input_placeholder", p.input_placeholder, p.input_bg),
                ("cta_shape", p.cta_bg, p.list_bg),
                ("cta_warn_shape", p.cta_warn_bg, p.list_bg),
                ("cta_disabled", p.cta_disabled_fg, p.cta_disabled_bg),
                ("set_pill_shape", p.set_badge_bg, p.list_bg),
                ("non_matching_dimmed", p.non_matching_fg, p.list_bg),
                ("marked_glyph", p.marked_glyph, p.marked_bg),
                (
                    "marked_glyph_on_sel",
                    p.marked_glyph_on_selected,
                    p.selected_bg,
                ),
                ("preview_glyph", p.preview_active_glyph, p.preview_active_bg),
                ("waveform_idle", p.waveform_fg, p.side_bg),
                ("waveform_active", p.waveform_active_fg, p.side_bg),
                ("waveform_peak", p.waveform_peak_fg, p.side_bg),
                ("waveform_playhead", p.waveform_playhead, p.side_bg),
            ] {
                check(role, fg, bg, UI_FLOOR);
            }

            // 3. Every item-type badge on list_bg, selected_bg, and hover_bg (>= 3.0:1)
            for kind in ExplorerItemKind::ALL {
                check(
                    &format!("badge({kind:?})/list"),
                    p.badge_fg_on(kind, p.list_bg),
                    p.list_bg,
                    UI_FLOOR,
                );
                check(
                    &format!("badge({kind:?})/sel"),
                    p.badge_fg_on(kind, p.selected_bg),
                    p.selected_bg,
                    UI_FLOOR,
                );
                check(
                    &format!("badge({kind:?})/hover"),
                    p.badge_fg_on(kind, p.hover_bg),
                    p.hover_bg,
                    UI_FLOOR,
                );
            }

            // 4. Surface separation invariants
            check("sep(selected/list)", p.selected_bg, p.list_bg, 1.35);
            check(
                "sep(unfoc_sel/list)",
                p.unfocused_selected_bg,
                p.list_bg,
                1.25,
            );
            check("sep(hover/list)", p.hover_bg, p.list_bg, 1.15);
            check("sep(marked/list)", p.marked_bg, p.list_bg, 1.18);
            check(
                "sep(preview_act/list)",
                p.preview_active_bg,
                p.list_bg,
                1.16,
            );
            check("sep(input/list)", p.input_bg, p.list_bg, 1.10);
            check(
                "sep(set_pill_on_sel)",
                p.set_badge_selected_bg,
                p.selected_bg,
                1.45,
            );
            assert!(
                contrast_ratio(p.selected_bg, p.list_bg) > contrast_ratio(p.hover_bg, p.list_bg),
                "{}: focused selection must stand stronger than hover",
                theme.name,
            );
        }

        assert!(
            failures.is_empty(),
            "ExplorerPalette WCAG contrast failures ({}):\n{}",
            failures.len(),
            failures.join("\n"),
        );
    }

    #[test]
    fn studio_previews_render_sets_scores_audio_and_sample_folders() {
        let dir = tempfile::tempdir().expect("tempdir");
        let set_dir = dir.path().join("club-night");
        std::fs::create_dir_all(&set_dir).expect("set dir");
        std::fs::write(
            set_dir.join(SET_FILE_NAME),
            r#"{"scenes":[{"file":"01-intro.strudel"},{"file":"02-drop.tidal"}]}"#,
        )
        .expect("manifest");
        std::fs::write(
            set_dir.join("01-intro.strudel"),
            "// @title Club Intro\nsetcpm(128)\n$: s(\"bd*4\").gain(0.8)\n",
        )
        .expect("scene 1");
        std::fs::write(set_dir.join("02-drop.tidal"), "d1 $ s \"bd sn\"").expect("scene 2");

        let kit_dir = dir.path().join("909-kit");
        std::fs::create_dir_all(&kit_dir).expect("kit dir");
        let wav_path = kit_dir.join("bd.wav");
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36u32 + 128u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&48_000u32.to_le_bytes());
        wav.extend_from_slice(&96_000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&128u32.to_le_bytes());
        for i in 0..64i16 {
            wav.extend_from_slice(&(i * 400).to_le_bytes());
        }
        std::fs::write(&wav_path, &wav).expect("wav");

        let theme = Theme::built_in_default();
        let palette = palette_from_theme(&theme);
        let reg = studio_preview_registry(&theme);
        let cancel = AtomicBool::new(false);

        // Set preview lists scenes and highlights active scene.
        let set_doc = reg.load(&PreviewContext {
            path: &set_dir,
            is_dir: true,
            is_set_folder: true,
            file_size: None,
            max_bytes: 32 * 1024,
            selected_sub_item: 0,
            palette,
            unicode_symbols: true,
            cancelled: &cancel,
        });
        assert_eq!(set_doc.title, "club-night");
        assert_eq!(set_doc.items.len(), 2);
        assert!(
            set_doc
                .body_header
                .as_deref()
                .is_some_and(|h| h.contains("01-intro.strudel"))
        );
        assert!(set_doc.body.len() >= 3);

        // Selecting sub-item 1 switches highlighted preview to scene 2.
        let set_doc2 = reg.load(&PreviewContext {
            path: &set_dir,
            is_dir: true,
            is_set_folder: true,
            file_size: None,
            max_bytes: 32 * 1024,
            selected_sub_item: 1,
            palette,
            unicode_symbols: true,
            cancelled: &cancel,
        });
        assert!(
            set_doc2
                .body_header
                .as_deref()
                .is_some_and(|h| h.contains("02-drop.tidal"))
        );

        // Audio sample preview extracts facts, waveform, and manual audition target.
        let wav_doc = reg.load(&PreviewContext {
            path: &wav_path,
            is_dir: false,
            is_set_folder: false,
            file_size: Some(wav.len() as u64),
            max_bytes: 32 * 1024,
            selected_sub_item: 0,
            palette,
            unicode_symbols: true,
            cancelled: &cancel,
        });
        assert!(wav_doc.audio_action.is_some());
        assert!(wav_doc.waveform.is_some());

        // Sample pack folder preview exposes auditionable sample list + snippet.
        let kit_doc = reg.load(&PreviewContext {
            path: &kit_dir,
            is_dir: true,
            is_set_folder: false,
            file_size: None,
            max_bytes: 32 * 1024,
            selected_sub_item: 0,
            palette,
            unicode_symbols: true,
            cancelled: &cancel,
        });
        assert_eq!(kit_doc.items.len(), 1);
        assert!(kit_doc.audio_action.is_some());
        assert!(kit_doc.waveform.is_some());
    }

    #[test]
    fn conhost_studio_previews_and_modal_render_zero_tofu_glyphs() {
        use ratatui::{buffer::Buffer, layout::Rect};
        use rustel_file_explorer::{ExplorerConfig, ExplorerMode, ExplorerState, render};
        use std::sync::atomic::AtomicBool;

        let _forced = crate::terminal::ForceSymbolsForTest::set(false);
        assert!(!crate::terminal::symbols_enabled());

        let tmp = tempfile::tempdir().expect("tempdir");
        let set_dir = tmp.path().join("club-night");
        let kit_dir = tmp.path().join("909-kit");
        std::fs::create_dir_all(&set_dir).expect("set dir");
        std::fs::create_dir_all(&kit_dir).expect("kit dir");
        std::fs::write(
            set_dir.join("rustel-set.json"),
            r#"{"scenes":[{"file":"01-intro.strudel","pad":"a1","rewind":true}]}"#,
        )
        .expect("manifest");
        let score_path = set_dir.join("01-intro.strudel");
        std::fs::write(&score_path, "setcpm(128)\n$: s(\"bd*4\")\n").expect("score");

        let wav_path = kit_dir.join("kick.wav");
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36u32 + 128).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&44100u32.to_le_bytes());
        wav.extend_from_slice(&(44100u32 * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&128u32.to_le_bytes());
        for i in 0..64i16 {
            wav.extend_from_slice(&(i * 400).to_le_bytes());
        }
        std::fs::write(&wav_path, &wav).expect("wav");

        let export_path = tmp.path().join("patterns.json");
        std::fs::write(&export_path, r#"[{"name":"groove","code":"s(\"bd cp\")"}]"#)
            .expect("export");

        let theme = Theme::built_in_default();
        let palette = palette_from_theme(&theme);
        let reg = studio_preview_registry(&theme);
        let cancel = AtomicBool::new(false);

        for (label, path, is_dir, is_set, size) in [
            ("set", set_dir.as_path(), true, true, None),
            ("score", score_path.as_path(), false, false, Some(30)),
            (
                "wav",
                wav_path.as_path(),
                false,
                false,
                Some(wav.len() as u64),
            ),
            ("kit", kit_dir.as_path(), true, false, None),
            ("export", export_path.as_path(), false, false, Some(48)),
        ] {
            let doc = reg.load(&PreviewContext {
                path,
                is_dir,
                is_set_folder: is_set,
                file_size: size,
                max_bytes: 32 * 1024,
                selected_sub_item: 0,
                palette,
                unicode_symbols: false,
                cancelled: &cancel,
            });
            for (k, v) in &doc.metadata {
                assert!(
                    k.is_ascii() && v.is_ascii(),
                    "{label}: metadata must be pure ASCII on conhost: {k}={v:?}"
                );
            }
            if let Some(h) = &doc.items_header {
                assert!(h.is_ascii(), "{label}: items_header not ASCII: {h:?}");
            }
            if let Some(h) = &doc.action_hint {
                assert!(h.is_ascii(), "{label}: action_hint not ASCII: {h:?}");
            }
            for line in &doc.body {
                for span in &line.spans {
                    assert!(
                        span.content.is_ascii(),
                        "{label}: preview body span not ASCII: {:?}",
                        span.content
                    );
                }
            }
        }

        // Render full Studio-configured explorer modal in conhost mode and run sanitize_buffer.
        let mut cfg = ExplorerConfig::new(
            "Open Rustel Set",
            "Open Set",
            ExplorerMode::OpenSet,
            tmp.path().to_path_buf(),
        );
        cfg.include_os_places = false;
        cfg.unicode_symbols = crate::terminal::symbols_enabled();
        cfg.palette = palette;
        cfg.previews = reg;
        cfg.app_places = Some(Arc::new(StudioPlaceProvider::build(
            &set_dir,
            tmp.path(),
            tmp.path(),
            Some(&kit_dir),
            std::slice::from_ref(&kit_dir),
            std::slice::from_ref(&set_dir),
            &[],
            false,
        )));
        let mut state = ExplorerState::open_sync(cfg);
        let frame = Rect::new(0, 0, 120, 32);
        let mut buf = Buffer::empty(frame);
        let (modal, _) = render(&mut state, frame, &mut buf);
        crate::terminal::sanitize_buffer(&mut buf);
        for y in modal.y..modal.y + modal.height {
            for x in modal.x..modal.x + modal.width {
                let sym = buf[(x, y)].symbol();
                assert!(
                    sym.chars().all(|c| (' '..='~').contains(&c)),
                    "conhost modal cell ({x},{y}) emitted non-ASCII glyph {sym:?}"
                );
            }
        }
    }
}
