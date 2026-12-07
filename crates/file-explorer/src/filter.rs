//! Directory entry model, caller-enforced file filters, and fuzzy matching.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use crate::config::{ExplorerItemKind, ExplorerMode};

/// Low-level filesystem kind for a directory entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryKind {
    Dir,
    File,
    SymlinkDir,
    SymlinkFile,
    BrokenSymlink,
}

impl EntryKind {
    pub const fn is_dir(self) -> bool {
        matches!(self, Self::Dir | Self::SymlinkDir)
    }
}

/// One row in a directory listing.
#[derive(Clone, Debug)]
pub struct DirEntry {
    pub name: String,
    pub path: PathBuf,
    pub kind: EntryKind,
    pub item_kind: ExplorerItemKind,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub is_hidden: bool,
    /// True when this directory contains `rustel-set.json` (or matched a Set classifier).
    pub is_set_folder: bool,
    /// Whether this entry satisfies the active [`EntryFilter`].
    pub matches_filter: bool,
    /// Optional custom badge overriding `item_kind.badge()`.
    pub custom_badge: Option<&'static str>,
}

impl DirEntry {
    pub fn is_dir(&self) -> bool {
        self.kind.is_dir()
    }

    pub fn badge(&self) -> &'static str {
        self.custom_badge.unwrap_or_else(|| self.item_kind.badge())
    }
}

/// How non-matching files are rendered in the center list.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FilterPolicy {
    /// Hide non-matching files (directories always remain visible for navigation).
    #[default]
    Hide,
    /// Show non-matching files dimmed for context (great for Add Folder / VST3 / Audio).
    Dim,
}

impl FilterPolicy {
    pub const fn toggle(self) -> Self {
        match self {
            Self::Hide => Self::Dim,
            Self::Dim => Self::Hide,
        }
    }
}

/// Target passed to a caller's confirmation validator before closing the modal.
#[derive(Clone, Debug)]
pub struct ConfirmTarget<'a> {
    pub paths: &'a [PathBuf],
    pub is_dir: bool,
    pub mode: &'a ExplorerMode,
}

pub type EntryPredicate = Arc<dyn Fn(&DirEntry) -> bool + Send + Sync>;
pub type BadgeClassifier = Arc<dyn Fn(&DirEntry) -> Option<&'static str> + Send + Sync>;
pub type ConfirmValidator = Arc<dyn Fn(&ConfirmTarget<'_>) -> Result<(), String> + Send + Sync>;

/// Caller-enforced filter policy for the file list and confirmation.
#[derive(Clone, Default)]
pub struct EntryFilter {
    /// Allowed lowercase extensions without leading dot (empty = allow any extension).
    pub extensions: Vec<String>,
    /// Allowed exact filenames (case-insensitive; empty = allow any name).
    pub file_names: Vec<String>,
    /// Optional custom predicate run in addition to extension/file_name rules.
    pub predicate: Option<EntryPredicate>,
    /// Optional badge classifier (e.g. marking folders or Strudel export JSONs).
    pub badge_for: Option<BadgeClassifier>,
    /// Optional confirmation validator; returning `Err(msg)` displays an inline error
    /// and keeps the explorer open so the user can correct their choice.
    pub validate_confirm: Option<ConfirmValidator>,
    /// Dim vs Hide non-matching files.
    pub policy: FilterPolicy,
    /// Short badge label shown in the top toolbar (e.g. `"Scores"`, `"Audio"`, `"Rustel Sets"`).
    pub label: Option<String>,
    /// When true, the user cannot toggle off the filter to `All Files`.
    pub locked: bool,
    /// Whether directories themselves are considered selectable matches (for `SelectFolder` / `OpenSet` / `ImportSample`).
    pub dirs_selectable: bool,
    /// When true, the user has temporarily enabled "Show All Files" (only allowed when `!locked`).
    pub show_all_override: bool,
}

impl EntryFilter {
    /// Match files having any of the given lowercase extensions (no leading dot).
    pub fn extensions(label: impl Into<String>, exts: &[&str]) -> Self {
        Self {
            extensions: exts.iter().map(|s| s.to_ascii_lowercase()).collect(),
            label: Some(label.into()),
            ..Self::default()
        }
    }

    /// Match only a specific filename (case-insensitive).
    pub fn file_name(label: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            file_names: vec![name.into().to_ascii_lowercase()],
            label: Some(label.into()),
            ..Self::default()
        }
    }

    pub fn with_policy(mut self, policy: FilterPolicy) -> Self {
        self.policy = policy;
        self
    }

    pub fn locked(mut self, locked: bool) -> Self {
        self.locked = locked;
        self
    }

    pub fn dirs_selectable(mut self, yes: bool) -> Self {
        self.dirs_selectable = yes;
        self
    }

    pub fn with_predicate(mut self, predicate: EntryPredicate) -> Self {
        self.predicate = Some(predicate);
        self
    }

    pub fn with_badge(mut self, badge_for: BadgeClassifier) -> Self {
        self.badge_for = Some(badge_for);
        self
    }

    pub fn with_validator(mut self, validator: ConfirmValidator) -> Self {
        self.validate_confirm = Some(validator);
        self
    }

    /// Returns whether this entry matches the configured file filter.
    /// Directories always remain browsable; `matches_entry` controls dimming/hiding
    /// of files and whether an item is selectable.
    pub fn matches_entry(&self, entry: &DirEntry) -> bool {
        if self.show_all_override && !self.locked {
            return true;
        }
        if entry.is_dir() {
            if let Some(pred) = &self.predicate {
                return pred(entry);
            }
            return true;
        }
        if !self.file_names.is_empty() {
            let lower = entry.name.to_ascii_lowercase();
            if !self.file_names.iter().any(|n| n == &lower) {
                return false;
            }
        }
        if !self.extensions.is_empty() {
            let ext = entry
                .path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase);
            let Some(ext) = ext else {
                return false;
            };
            if !self.extensions.iter().any(|allowed| allowed == &ext) {
                return false;
            }
        }
        if let Some(pred) = &self.predicate {
            return pred(entry);
        }
        true
    }

    /// Whether a file entry should be displayed at all in the file list.
    pub fn should_show(&self, entry: &DirEntry) -> bool {
        if entry.is_dir() || entry.matches_filter {
            return true;
        }
        matches!(self.policy, FilterPolicy::Dim)
    }

    /// Run caller confirmation validation if installed.
    pub fn validate(&self, target: &ConfirmTarget<'_>) -> Result<(), String> {
        if let Some(validator) = &self.validate_confirm {
            validator(target)?;
        }
        Ok(())
    }
}

/// Fast ASCII-case-insensitive fuzzy subsequence matcher returning `(score, matched_char_indices)`.
///
/// Prefers exact prefix matches, word-boundary hits (after `_`, `-`, `.`, `/`, space),
/// and tight consecutive runs.
pub fn fuzzy_match(query: &str, candidate: &str) -> Option<(i32, Vec<usize>)> {
    let query = query.trim();
    if query.is_empty() {
        return Some((0, Vec::new()));
    }
    let q_chars: Vec<char> = query.chars().map(|c| c.to_ascii_lowercase()).collect();
    let c_chars: Vec<char> = candidate.chars().collect();
    let c_lower: Vec<char> = c_chars.iter().map(|c| c.to_ascii_lowercase()).collect();

    // Fast path: contiguous case-insensitive substring match scores highest.
    if q_chars.len() <= c_lower.len() {
        for start in 0..=(c_lower.len() - q_chars.len()) {
            if c_lower[start..start + q_chars.len()] == q_chars[..] {
                let mut score = 200i32 - (start as i32 * 2);
                if start == 0 {
                    score += 80;
                } else if is_boundary(c_chars[start - 1]) {
                    score += 40;
                }
                if q_chars.len() == c_lower.len() {
                    score += 100;
                }
                let positions = (start..start + q_chars.len()).collect();
                return Some((score, positions));
            }
        }
    }

    // Fallback: greedy subsequence match with boundary & adjacency bonuses.
    let mut positions = Vec::with_capacity(q_chars.len());
    let mut qi = 0usize;
    let mut score = 0i32;
    let mut last_match: Option<usize> = None;

    for (ci, &ch) in c_lower.iter().enumerate() {
        if ch == q_chars[qi] {
            positions.push(ci);
            if ci == 0 {
                score += 25;
            } else if is_boundary(c_chars[ci - 1]) {
                score += 18;
            }
            if let Some(prev) = last_match {
                if ci == prev + 1 {
                    score += 15;
                } else {
                    score -= ((ci - prev - 1) as i32).min(12);
                }
            }
            last_match = Some(ci);
            qi += 1;
            if qi == q_chars.len() {
                break;
            }
        }
    }

    if qi == q_chars.len() {
        score -= (c_chars.len() as i32 - q_chars.len() as i32).min(40);
        Some((score, positions))
    } else {
        None
    }
}

fn is_boundary(ch: char) -> bool {
    matches!(ch, '_' | '-' | '.' | ' ' | '/' | '\\')
}
