//! Grapheme-accurate single-line text field with selection, word jumps, paste,
//! and mouse click/drag support.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Single-line editable text box shared by Filter (`/`), Path Bar (`Ctrl+L`),
/// Save As Filename, and New Folder inputs.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TextInput {
    text: String,
    /// Caret position as a UTF-8 byte offset on a grapheme boundary.
    caret: usize,
    /// Selection anchor byte offset (if `Some(a)` and `a != caret`, range is selected).
    anchor: Option<usize>,
    /// Horizontal scroll offset in display columns.
    scroll_cols: usize,
}

impl TextInput {
    pub fn new(text: impl Into<String>) -> Self {
        let text = sanitize_single_line(&text.into());
        let caret = text.len();
        Self {
            text,
            caret,
            anchor: None,
            scroll_cols: 0,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn caret(&self) -> usize {
        self.caret
    }

    pub fn set_text(&mut self, text: impl Into<String>) {
        self.text = sanitize_single_line(&text.into());
        self.caret = self.text.len();
        self.anchor = None;
        self.scroll_cols = 0;
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.caret = 0;
        self.anchor = None;
        self.scroll_cols = 0;
    }

    pub fn select_all(&mut self) {
        if self.text.is_empty() {
            self.anchor = None;
            self.caret = 0;
        } else {
            self.anchor = Some(0);
            self.caret = self.text.len();
        }
    }

    /// Select only the filename stem (up to the last `.` if not a leading dot),
    /// matching Explorer/Finder Save As UX.
    pub fn select_stem(&mut self) {
        let stem_end = match self.text.rfind('.') {
            Some(dot) if dot > 0 => dot,
            _ => self.text.len(),
        };
        if stem_end == 0 {
            self.anchor = None;
            self.caret = 0;
        } else {
            self.anchor = Some(0);
            self.caret = stem_end;
        }
    }

    pub fn move_end_of_stem(&mut self) {
        let stem_end = match self.text.rfind('.') {
            Some(dot) if dot > 0 => dot,
            _ => self.text.len(),
        };
        self.anchor = None;
        self.caret = stem_end;
    }

    pub fn selection_range(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        if anchor == self.caret {
            None
        } else if anchor < self.caret {
            Some((anchor, self.caret))
        } else {
            Some((self.caret, anchor))
        }
    }

    pub fn selected_text(&self) -> Option<&str> {
        let (a, b) = self.selection_range()?;
        self.text.get(a..b)
    }

    pub fn clear_selection(&mut self) {
        self.anchor = None;
    }

    pub fn insert_str(&mut self, raw: &str) {
        let clean = sanitize_single_line(raw);
        self.delete_selection();
        self.text.insert_str(self.caret, &clean);
        self.caret += clean.len();
    }

    pub fn insert_char(&mut self, ch: char) {
        if ch.is_control() {
            return;
        }
        self.delete_selection();
        self.text.insert(self.caret, ch);
        self.caret += ch.len_utf8();
    }

    pub fn delete_selection(&mut self) -> bool {
        let Some((a, b)) = self.selection_range() else {
            return false;
        };
        self.text.replace_range(a..b, "");
        self.caret = a;
        self.anchor = None;
        true
    }

    pub fn backspace(&mut self) -> bool {
        if self.delete_selection() {
            return true;
        }
        let prev = self.prev_grapheme(self.caret);
        if prev == self.caret {
            return false;
        }
        self.text.replace_range(prev..self.caret, "");
        self.caret = prev;
        true
    }

    pub fn delete(&mut self) -> bool {
        if self.delete_selection() {
            return true;
        }
        let next = self.next_grapheme(self.caret);
        if next == self.caret {
            return false;
        }
        self.text.replace_range(self.caret..next, "");
        true
    }

    pub fn delete_word_backward(&mut self) -> bool {
        if self.delete_selection() {
            return true;
        }
        let prev = self.prev_word(self.caret);
        if prev == self.caret {
            return false;
        }
        self.text.replace_range(prev..self.caret, "");
        self.caret = prev;
        true
    }

    pub fn kill_to_start(&mut self) -> bool {
        if self.caret == 0 && self.anchor.is_none() {
            return false;
        }
        self.text.replace_range(0..self.caret, "");
        self.caret = 0;
        self.anchor = None;
        true
    }

    pub fn kill_to_end(&mut self) -> bool {
        if self.caret >= self.text.len() && self.anchor.is_none() {
            return false;
        }
        self.text.truncate(self.caret);
        self.anchor = None;
        true
    }

    pub fn move_left(&mut self, extend: bool) {
        if !extend && let Some((a, _)) = self.selection_range() {
            self.caret = a;
            self.anchor = None;
            return;
        }
        if extend && self.anchor.is_none() {
            self.anchor = Some(self.caret);
        }
        self.caret = self.prev_grapheme(self.caret);
        if !extend {
            self.anchor = None;
        }
    }

    pub fn move_right(&mut self, extend: bool) {
        if !extend && let Some((_, b)) = self.selection_range() {
            self.caret = b;
            self.anchor = None;
            return;
        }
        if extend && self.anchor.is_none() {
            self.anchor = Some(self.caret);
        }
        self.caret = self.next_grapheme(self.caret);
        if !extend {
            self.anchor = None;
        }
    }

    pub fn move_word_left(&mut self, extend: bool) {
        if extend && self.anchor.is_none() {
            self.anchor = Some(self.caret);
        }
        self.caret = self.prev_word(self.caret);
        if !extend {
            self.anchor = None;
        }
    }

    pub fn move_word_right(&mut self, extend: bool) {
        if extend && self.anchor.is_none() {
            self.anchor = Some(self.caret);
        }
        self.caret = self.next_word(self.caret);
        if !extend {
            self.anchor = None;
        }
    }

    pub fn move_home(&mut self, extend: bool) {
        if extend && self.anchor.is_none() {
            self.anchor = Some(self.caret);
        }
        self.caret = 0;
        if !extend {
            self.anchor = None;
        }
    }

    pub fn move_end(&mut self, extend: bool) {
        if extend && self.anchor.is_none() {
            self.anchor = Some(self.caret);
        }
        self.caret = self.text.len();
        if !extend {
            self.anchor = None;
        }
    }

    /// Place caret at a visual column relative to the start of the rendered field.
    pub fn click_at(&mut self, rel_col: usize, extend: bool) {
        let target_col = self.scroll_cols.saturating_add(rel_col);
        let byte = self.byte_at_col(target_col);
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(self.caret);
            }
            self.caret = byte;
        } else {
            self.caret = byte;
            self.anchor = None;
        }
    }

    /// Update scroll offset so caret stays visible within `visible_cols`, and
    /// return `(scroll_cols, caret_visual_offset)` within `0..=visible_cols`.
    pub fn ensure_visible(&mut self, visible_cols: usize) -> (usize, usize) {
        let width = visible_cols.max(1);
        let caret_col = self.col_of_byte(self.caret);
        if caret_col < self.scroll_cols {
            self.scroll_cols = caret_col;
        } else if caret_col >= self.scroll_cols + width {
            self.scroll_cols = caret_col.saturating_sub(width.saturating_sub(1));
        }
        (self.scroll_cols, caret_col.saturating_sub(self.scroll_cols))
    }

    pub fn scroll_cols(&self) -> usize {
        self.scroll_cols
    }

    /// Handle standard single-line editing keys. Returns `true` if handled.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let super_key = key.modifiers.contains(KeyModifiers::SUPER);
        // Windows and legacy terminals encode European AltGr (`@`, `\`, `[`, `]`, `~`)
        // as `CONTROL | ALT`; allow those printable characters to type normally.
        let altgr = ctrl && alt;
        match key.code {
            KeyCode::Char(c) if ctrl && !alt && !super_key => match c.to_ascii_lowercase() {
                'a' => {
                    self.select_all();
                    true
                }
                'w' => {
                    self.delete_word_backward();
                    true
                }
                'u' => {
                    self.kill_to_start();
                    true
                }
                'k' => {
                    self.kill_to_end();
                    true
                }
                _ => false,
            },
            KeyCode::Backspace if (ctrl || alt) && !altgr => {
                self.delete_word_backward();
                true
            }
            KeyCode::Backspace => {
                self.backspace();
                true
            }
            KeyCode::Delete => {
                self.delete();
                true
            }
            KeyCode::Left if ctrl && !alt => {
                self.move_word_left(shift);
                true
            }
            KeyCode::Right if ctrl && !alt => {
                self.move_word_right(shift);
                true
            }
            KeyCode::Left => {
                self.move_left(shift);
                true
            }
            KeyCode::Right => {
                self.move_right(shift);
                true
            }
            KeyCode::Home => {
                self.move_home(shift);
                true
            }
            KeyCode::End => {
                self.move_end(shift);
                true
            }
            KeyCode::Char(ch) if ((!ctrl && !alt) || altgr) && !super_key => {
                self.insert_char(ch);
                true
            }
            _ => false,
        }
    }

    pub fn col_of_byte(&self, byte: usize) -> usize {
        let clamped = byte.min(self.text.len());
        self.text[..clamped].width()
    }

    fn byte_at_col(&self, target_col: usize) -> usize {
        let mut col = 0usize;
        for (idx, g) in self.text.grapheme_indices(true) {
            let w = g.width().max(1);
            if target_col < col + w.div_ceil(2) {
                return idx;
            }
            col += w;
        }
        self.text.len()
    }

    fn prev_grapheme(&self, byte: usize) -> usize {
        let prefix = &self.text[..byte.min(self.text.len())];
        prefix
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next_grapheme(&self, byte: usize) -> usize {
        let clamped = byte.min(self.text.len());
        let suffix = &self.text[clamped..];
        suffix
            .grapheme_indices(true)
            .next()
            .map_or(self.text.len(), |(_, g)| clamped + g.len())
    }

    fn prev_word(&self, byte: usize) -> usize {
        let mut pos = byte.min(self.text.len());
        while pos > 0 {
            let p = self.prev_grapheme(pos);
            if !is_word_sep(&self.text[p..pos]) {
                break;
            }
            pos = p;
        }
        while pos > 0 {
            let p = self.prev_grapheme(pos);
            if is_word_sep(&self.text[p..pos]) {
                break;
            }
            pos = p;
        }
        pos
    }

    fn next_word(&self, byte: usize) -> usize {
        let mut pos = byte.min(self.text.len());
        let len = self.text.len();
        while pos < len {
            let n = self.next_grapheme(pos);
            if !is_word_sep(&self.text[pos..n]) {
                break;
            }
            pos = n;
        }
        while pos < len {
            let n = self.next_grapheme(pos);
            if is_word_sep(&self.text[pos..n]) {
                break;
            }
            pos = n;
        }
        pos
    }
}

fn is_word_sep(grapheme: &str) -> bool {
    grapheme.chars().all(|c| !c.is_alphanumeric() && c != '_')
}

/// Collapse pasted newlines/tabs into single spaces and drop control characters.
pub fn sanitize_single_line(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut sep = false;
    for ch in raw.chars() {
        if matches!(ch, '\r' | '\n' | '\t' | '\u{2028}' | '\u{2029}') {
            if !sep {
                out.push(' ');
                sep = true;
            }
        } else if !ch.is_control() {
            out.push(ch);
            sep = false;
        }
    }
    out
}
