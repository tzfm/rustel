//! Built-in generic preview providers (Directory, Plain Text, and Binary Fallback).

use std::io::Read;
use std::path::Path;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::{BadgeTone, PreviewBadge, PreviewContext, PreviewDocument, PreviewProvider};
use crate::config::ExplorerItemKind;

const MAX_DIR_PREVIEW_ITEMS: usize = 40;
const MAX_TEXT_PREVIEW_LINES: usize = 200;

/// Built-in folder contents preview (priority 10).
pub struct DirectoryPreviewProvider;

impl PreviewProvider for DirectoryPreviewProvider {
    fn name(&self) -> &'static str {
        "builtin-directory"
    }

    fn priority(&self) -> i32 {
        10
    }

    fn supports(&self, _path: &Path, is_dir: bool, _is_set_folder: bool) -> bool {
        is_dir
    }

    fn load(&self, ctx: &PreviewContext<'_>) -> Option<PreviewDocument> {
        let title = ctx
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_owned)
            .unwrap_or_else(|| ctx.path.display().to_string());

        let read = match std::fs::read_dir(ctx.path) {
            Ok(r) => r,
            Err(err) => {
                return Some(PreviewDocument {
                    title,
                    badges: vec![PreviewBadge::new("FOLDER", BadgeTone::Accent)],
                    body: vec![Line::styled(
                        format!("Preview unavailable: {err}"),
                        Style::default().fg(ctx.palette.error_fg),
                    )],
                    ..PreviewDocument::default()
                });
            }
        };

        let mut dirs = Vec::new();
        let mut files = Vec::new();
        let mut total_dirs = 0usize;
        let mut total_files = 0usize;

        for entry in read.take(500).flatten() {
            if ctx.is_cancelled() {
                return None;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let is_dir = entry.file_type().ok().is_some_and(|ft| ft.is_dir());
            if is_dir {
                total_dirs += 1;
                if dirs.len() < MAX_DIR_PREVIEW_ITEMS {
                    dirs.push(name);
                }
            } else {
                total_files += 1;
                if files.len() < MAX_DIR_PREVIEW_ITEMS {
                    files.push((name, entry.path()));
                }
            }
        }

        dirs.sort_by_key(|a| a.to_ascii_lowercase());
        files.sort_by_key(|(a, _)| a.to_ascii_lowercase());

        let mut body = Vec::new();
        for d in dirs.iter().take(MAX_DIR_PREVIEW_ITEMS) {
            let badge_fg = ctx
                .palette
                .badge_fg_on(ExplorerItemKind::Dir, ctx.palette.side_bg);
            body.push(Line::from(vec![
                Span::styled(
                    "[DIR] ",
                    Style::default().fg(badge_fg).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{d}/"),
                    Style::default()
                        .fg(ctx.palette.side_text)
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
        }
        let remaining = MAX_DIR_PREVIEW_ITEMS.saturating_sub(body.len());
        for (name, path) in files.iter().take(remaining) {
            let kind = ExplorerItemKind::classify(path, false, false);
            let badge_fg = ctx.palette.badge_fg_on(kind, ctx.palette.side_bg);
            body.push(Line::from(vec![
                Span::styled(format!("{} ", kind.badge()), Style::default().fg(badge_fg)),
                Span::styled(name.clone(), Style::default().fg(ctx.palette.side_text)),
            ]));
        }
        let shown = body.len();
        let total = total_dirs + total_files;
        if total > shown {
            let ellipsis = if ctx.unicode_symbols { "…" } else { "..." };
            body.push(Line::styled(
                format!("{ellipsis} +{} more items", total - shown),
                Style::default().fg(ctx.palette.side_muted),
            ));
        }
        if body.is_empty() {
            body.push(Line::styled(
                "(empty folder)",
                Style::default().fg(ctx.palette.side_muted),
            ));
        }

        let sep = if ctx.unicode_symbols { "·" } else { "|" };
        Some(PreviewDocument {
            title,
            badges: vec![PreviewBadge::new("FOLDER", BadgeTone::Accent)],
            metadata: vec![(
                "Contents".to_owned(),
                format!("{total_dirs} folders {sep} {total_files} files"),
            )],
            body_header: Some("Contents".to_owned()),
            body,
            ..PreviewDocument::default()
        })
    }
}

/// Built-in UTF-8 plain text preview (priority 10).
pub struct PlainTextPreviewProvider;

impl PreviewProvider for PlainTextPreviewProvider {
    fn name(&self) -> &'static str {
        "builtin-text"
    }

    fn priority(&self) -> i32 {
        10
    }

    fn supports(&self, path: &Path, is_dir: bool, _is_set_folder: bool) -> bool {
        if is_dir {
            return false;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return true;
        };
        !matches!(
            ext.to_ascii_lowercase().as_str(),
            "wav"
                | "mp3"
                | "ogg"
                | "oga"
                | "flac"
                | "aif"
                | "aiff"
                | "m4a"
                | "mid"
                | "midi"
                | "sf2"
                | "vst3"
                | "vstpreset"
                | "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "webp"
                | "zip"
                | "tar"
                | "gz"
                | "7z"
                | "exe"
                | "dll"
                | "so"
                | "dylib"
                | "pdf"
        )
    }

    fn load(&self, ctx: &PreviewContext<'_>) -> Option<PreviewDocument> {
        let title = ctx
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_owned();

        let file = match std::fs::File::open(ctx.path) {
            Ok(f) => f,
            Err(err) => {
                return Some(PreviewDocument {
                    title,
                    body: vec![Line::styled(
                        format!("Preview unavailable: {err}"),
                        Style::default().fg(ctx.palette.error_fg),
                    )],
                    ..PreviewDocument::default()
                });
            }
        };

        let limit = ctx.max_bytes.max(1);
        let mut buf = Vec::with_capacity(limit.min(8192));
        if file.take((limit + 1) as u64).read_to_end(&mut buf).is_err() {
            return None;
        }
        if ctx.is_cancelled() {
            return None;
        }
        let truncated = buf.len() > limit;
        if truncated {
            buf.truncate(limit);
        }

        // Heuristic binary check: NUL byte in first 512 bytes -> let BinaryFallback handle it.
        if buf.iter().take(512).any(|&b| b == 0) {
            return None;
        }

        // When truncation splits a multi-byte UTF-8 sequence, trim the trailing
        // incomplete bytes rather than misclassifying valid UTF-8 as binary.
        let text = match std::str::from_utf8(&buf) {
            Ok(s) => s,
            Err(err) if truncated && err.error_len().is_none() => {
                std::str::from_utf8(&buf[..err.valid_up_to()]).ok()?
            }
            Err(_) => return None,
        };

        let gutter_bar = if ctx.unicode_symbols { "│" } else { "|" };
        let mut body = Vec::new();
        let mut total_lines = 0usize;
        for (idx, line) in text.lines().enumerate() {
            total_lines = idx + 1;
            if idx < MAX_TEXT_PREVIEW_LINES {
                let clean: String = line
                    .chars()
                    .map(|c| if c == '\t' || c.is_control() { ' ' } else { c })
                    .collect();
                body.push(Line::from(vec![
                    Span::styled(
                        format!("{:>3} {gutter_bar} ", idx + 1),
                        Style::default().fg(ctx.palette.side_muted),
                    ),
                    Span::styled(clean, Style::default().fg(ctx.palette.side_text)),
                ]));
            }
        }
        if total_lines > MAX_TEXT_PREVIEW_LINES || truncated {
            let msg = if ctx.unicode_symbols {
                "… (preview truncated)"
            } else {
                "... (preview truncated)"
            };
            body.push(Line::styled(
                msg,
                Style::default().fg(ctx.palette.side_muted),
            ));
        }

        let mut metadata = Vec::new();
        if let Some(size) = ctx.file_size {
            metadata.push(("Size".to_owned(), format_bytes(size)));
        }
        metadata.push((
            "Lines".to_owned(),
            format!("{total_lines}{}", if truncated { "+" } else { "" }),
        ));

        let ext_badge = ctx
            .path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_uppercase())
            .unwrap_or_else(|| "TEXT".to_owned());

        Some(PreviewDocument {
            title,
            badges: vec![PreviewBadge::new(ext_badge, BadgeTone::Muted)],
            metadata,
            body_header: Some("Preview".to_owned()),
            body,
            truncated,
            ..PreviewDocument::default()
        })
    }
}

/// Built-in binary metadata fallback (priority 0).
pub struct BinaryFallbackProvider;

impl PreviewProvider for BinaryFallbackProvider {
    fn name(&self) -> &'static str {
        "builtin-binary"
    }

    fn priority(&self) -> i32 {
        0
    }

    fn supports(&self, _path: &Path, is_dir: bool, _is_set_folder: bool) -> bool {
        !is_dir
    }

    fn load(&self, ctx: &PreviewContext<'_>) -> Option<PreviewDocument> {
        let title = ctx
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_owned();
        let kind = ExplorerItemKind::classify(ctx.path, false, false);
        let mut metadata = Vec::new();
        if let Some(size) = ctx.file_size {
            metadata.push(("Size".to_owned(), format_bytes(size)));
        }
        metadata.push(("Type".to_owned(), kind.type_label().to_owned()));
        Some(PreviewDocument {
            title,
            badges: vec![PreviewBadge::new(
                kind.type_label().to_ascii_uppercase(),
                BadgeTone::Muted,
            )],
            metadata,
            body: vec![Line::styled(
                if ctx.unicode_symbols {
                    "Binary file — no text preview"
                } else {
                    "Binary file - no text preview"
                },
                Style::default().fg(ctx.palette.side_muted),
            )],
            ..PreviewDocument::default()
        })
    }
}

/// Format a byte count concisely for list rows and preview metadata.
pub fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.0} KB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
    }
}
