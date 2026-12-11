//! Dedicated shared-session details panel: protocol and connection state,
//! join link, dialect subset, quick actions, participant list, and a live
//! chat-like presence and activity feed.
//!
//! Opens when a shared session is attached, and shows each person with the
//! pane their caret is in.

use std::collections::VecDeque;

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    widgets::Widget,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::collab::{CollabDialect, CollabStatus};
use super::theme::Theme;

/// Preferred width of the docked session column (rule and margins included).
pub const COLLAB_PANEL_WIDTH: u16 = 38;
/// Narrowest width at which the docked session column still draws cleanly.
pub const COLLAB_PANEL_MIN_WIDTH: u16 = 24;
/// Shortest height at which the column draws.
pub const COLLAB_PANEL_HEIGHT: u16 = 8;
/// Maximum activity entries kept per shared session (bounded ring).
pub const MAX_ACTIVITY_ENTRIES: usize = 100;

/// One interactive action offered in the collab panel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CollabAction {
    CopyLink,
    CopySessionName,
    LeaveSession,
}

impl CollabAction {
    pub const ALL: [Self; 3] = [Self::CopyLink, Self::CopySessionName, Self::LeaveSession];

    pub const fn label(self) -> &'static str {
        match self {
            Self::CopyLink => "Copy link",
            Self::CopySessionName => "Copy session name",
            Self::LeaveSession => "Leave session",
        }
    }
}

/// One participant in the shared session.
#[derive(Clone, Debug, PartialEq)]
pub struct CollabPerson {
    pub name: String,
    pub colour: Color,
    pub you: bool,
    /// The pane their caret is in, when Studio can place it.
    pub pane: Option<String>,
}

/// One event line in the chat-like presence and activity feed.
#[derive(Clone, Debug, PartialEq)]
pub struct ActivityEntry {
    /// Compact `HH:MM` wall-clock timestamp.
    pub stamp: String,
    /// Prefix glyph (`●`, `○`, `▶`, `·`).
    pub icon: &'static str,
    /// Peer or status colour; `None` falls back to theme muted/foreground.
    pub colour: Option<Color>,
    /// Event summary, e.g. `alice joined`, `bob left`, `alice ran the score`.
    pub text: String,
}

/// Mutable UI state of the docked session panel.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CollabPanel {
    /// Highlighted quick-action row (`0..CollabAction::ALL.len()`).
    pub selected: usize,
    /// Lines scrolled up from the newest entry of the activity feed (`0` = live tail).
    pub activity_scroll: usize,
}

impl CollabPanel {
    pub fn selected_action(&self) -> CollabAction {
        CollabAction::ALL[self.selected.min(CollabAction::ALL.len() - 1)]
    }

    pub fn move_action(&mut self, delta: isize) {
        let len = CollabAction::ALL.len() as isize;
        self.selected = ((self.selected as isize + delta).rem_euclid(len)) as usize;
    }

    pub fn select_action(&mut self, action: CollabAction) {
        if let Some(index) = CollabAction::ALL.iter().position(|item| *item == action) {
            self.selected = index;
        }
    }

    /// Scroll the activity feed up (`delta > 0`) or down toward the latest
    /// entry (`delta < 0`).
    pub fn scroll_activity(&mut self, delta: isize, max_scroll: usize) {
        self.activity_scroll = self
            .activity_scroll
            .saturating_add_signed(delta)
            .min(max_scroll);
    }

    pub fn jump_activity_top(&mut self, max_scroll: usize) {
        self.activity_scroll = max_scroll;
    }

    pub fn jump_activity_bottom(&mut self) {
        self.activity_scroll = 0;
    }
}

/// Read-only snapshot rendered by [`CollabPanelView`].
pub struct CollabPanelData<'a> {
    /// The name of the server entry the session joined through.
    pub server: &'a str,
    pub status: &'a CollabStatus,
    pub link: &'a str,
    pub dialect: CollabDialect,
    pub details: Vec<(&'static str, String)>,
    pub people: Vec<CollabPerson>,
    pub activity: &'a VecDeque<ActivityEntry>,
}

/// Geometry of the docked panel, shared by rendering and pointer hit-testing.
#[derive(Clone, Debug)]
pub struct CollabParts {
    pub rule: Rect,
    pub title: Rect,
    pub close: Rect,
    pub body: Rect,
    pub link: Rect,
    pub hint: Rect,
    pub actions: [Option<Rect>; CollabAction::ALL.len()],
    pub activity_header_y: Option<u16>,
    pub activity: Rect,
}

/// Compute the panel's sub-rectangles for `area` and `data`.
pub fn parts(area: Rect, data: &CollabPanelData<'_>) -> Option<CollabParts> {
    if area.height < COLLAB_PANEL_HEIGHT || area.width < COLLAB_PANEL_MIN_WIDTH {
        return None;
    }
    let inner_x = area.x + 2;
    let inner_w = area.width.saturating_sub(3);
    let title = Rect::new(inner_x, area.y, inner_w, 1);
    let close = Rect::new(title.right().saturating_sub(1), title.y, 1, 1);
    let body = Rect::new(inner_x, area.y + 1, inner_w, area.height.saturating_sub(3));
    let hint = Rect::new(inner_x, area.bottom().saturating_sub(2), inner_w, 2);

    let mut y = body.y;
    let bottom = body.bottom();
    let width = usize::from(body.width);

    // 1. Session details: dialect/details, wrapped link (protocol + status sit on the title row).
    if y < bottom {
        y += 1; // dialect + extra details
    }
    let url_width = width.saturating_sub(1).max(1);
    let link_start_y = y;
    let link_lines = wrap_url(data.link, url_width).len().max(1);
    y = y.saturating_add(link_lines as u16).min(bottom);
    let link = Rect::new(
        body.x,
        link_start_y,
        url_width.min(usize::from(body.width)) as u16,
        y.saturating_sub(link_start_y),
    );

    // Subtle spacer before actions when room allows.
    if y.saturating_add(CollabAction::ALL.len() as u16 + 1) <= bottom {
        y += 1;
    }

    // 2. Quick actions.
    let mut actions = [None; CollabAction::ALL.len()];
    for slot in &mut actions {
        if y < bottom {
            *slot = Some(Rect::new(body.x, y, body.width, 1));
            y += 1;
        }
    }

    // 3. Users section.
    if y.saturating_add(2) <= bottom {
        y += 1; // spacer
        y += 1; // ── Users (N) ──
        let available_after_header = bottom.saturating_sub(y);
        // Keep at least 3 rows for Activity (header + 2 lines) when height permits.
        let reserve_activity = if available_after_header > 4 { 3 } else { 0 };
        let user_budget = usize::from(available_after_header.saturating_sub(reserve_activity));
        let user_rows = data.people.len().min(user_budget);
        y = y.saturating_add(user_rows as u16).min(bottom);
    }

    // 4. Activity section: only shown when both its header and at least one
    // feed row fit cleanly below the previous section without overlapping it.
    let (activity_header_y, activity) = if y.saturating_add(3) <= bottom {
        let header_y = y + 1; // spacer row at `y`
        let feed_y = header_y + 1;
        (
            Some(header_y),
            Rect::new(body.x, feed_y, body.width, bottom.saturating_sub(feed_y)),
        )
    } else if y.saturating_add(2) <= bottom {
        let header_y = y;
        let feed_y = header_y + 1;
        (
            Some(header_y),
            Rect::new(body.x, feed_y, body.width, bottom.saturating_sub(feed_y)),
        )
    } else {
        (None, Rect::default())
    };

    Some(CollabParts {
        rule: Rect::new(area.x, area.y, 1, area.height),
        title,
        close,
        body,
        link,
        hint,
        actions,
        activity_header_y,
        activity,
    })
}

/// Whether `(x, y)` hits the panel's close button `×`.
pub fn close_at(area: Rect, data: &CollabPanelData<'_>, x: u16, y: u16) -> bool {
    parts(area, data).is_some_and(|p| p.close.contains((x, y).into()))
}

/// Whether `(x, y)` hits the clickable session URL in the panel.
pub fn link_at(area: Rect, data: &CollabPanelData<'_>, x: u16, y: u16) -> bool {
    if !data.link.starts_with("http") {
        return false;
    }
    let Some(p) = parts(area, data) else {
        return false;
    };
    if !p.link.contains((x, y).into()) {
        return false;
    }
    let row = usize::from(y.saturating_sub(p.link.y));
    let chunks = wrap_url(data.link, usize::from(p.link.width).max(1));
    let Some(chunk) = chunks.get(row) else {
        return false;
    };
    let col = usize::from(x.saturating_sub(p.link.x));
    col < chunk.width()
}

/// Which quick action `(x, y)` hits, if any.
pub fn action_at(area: Rect, data: &CollabPanelData<'_>, x: u16, y: u16) -> Option<CollabAction> {
    let p = parts(area, data)?;
    for (index, rect) in p.actions.iter().enumerate() {
        if rect.is_some_and(|r| r.contains((x, y).into())) {
            return Some(CollabAction::ALL[index]);
        }
    }
    None
}

/// Maximum valid `activity_scroll` offset for `area` and `data`.
pub fn max_activity_scroll(area: Rect, data: &CollabPanelData<'_>) -> usize {
    let Some(p) = parts(area, data) else {
        return 0;
    };
    let total = wrapped_activity_line_count(data.activity, usize::from(p.activity.width));
    total.saturating_sub(usize::from(p.activity.height))
}

/// Ratatui widget drawing the docked shared-session panel.
pub struct CollabPanelView<'a> {
    pub panel: &'a CollabPanel,
    pub data: &'a CollabPanelData<'a>,
    pub theme: &'a Theme,
    pub focused: bool,
    pub area: Rect,
}

impl Widget for CollabPanelView<'_> {
    fn render(self, _: Rect, buffer: &mut Buffer) {
        let theme = self.theme;
        let Some(p) = parts(self.area, self.data) else {
            return;
        };
        super::view::clear_overlay(
            buffer,
            self.area,
            Style::default().bg(theme.background).fg(theme.foreground),
        );
        let rule_style = Style::default().fg(theme.rule);
        for y in p.rule.y..p.rule.bottom() {
            buffer.set_stringn(p.rule.x, y, "│", 1, rule_style);
        }

        // Title row: protocol + connection status + clickable close control.
        let (dot_color, status_text) = match self.data.status {
            CollabStatus::Connected => (theme.ok, "connected"),
            CollabStatus::Connecting => (theme.warn, "connecting…"),
            CollabStatus::Reconnecting(_) => (theme.warn, "reconnecting…"),
        };
        buffer.set_stringn(p.title.x, p.title.y, "●", 1, Style::default().fg(dot_color));
        let title_style = Style::default()
            .fg(if self.focused {
                theme.accent
            } else {
                theme.foreground
            })
            .add_modifier(Modifier::BOLD);
        let header = format!(" {} · {status_text}", self.data.server);
        buffer.set_stringn(
            p.title.x + 1,
            p.title.y,
            &header,
            usize::from(p.title.width.saturating_sub(3)),
            title_style,
        );
        buffer.set_stringn(
            p.close.x,
            p.close.y,
            "×",
            1,
            Style::default().fg(theme.muted),
        );

        let body = p.body;
        let width = usize::from(body.width);
        let bottom = body.bottom();
        let muted = Style::default().fg(theme.muted);
        let fg = Style::default().fg(theme.foreground);

        let mut y = body.y;

        // 1. Dialect subset + extra protocol details.
        if y < bottom {
            let mut meta = vec![format!("subset: {}", self.data.dialect.label())];
            for (key, value) in &self.data.details {
                meta.push(format!("{key} {value}"));
            }
            let meta_line = super::view::ellipsize(&meta.join(" · "), body.width);
            buffer.set_stringn(body.x, y, &meta_line, width, muted);
            y += 1;
        }

        // Wrapped session URL with a 1-column right margin so no character
        // ever clips against the panel edge; web links render underlined as
        // directly clickable.
        let url_width = width.saturating_sub(1).max(1);
        let url_style = if self.data.link.starts_with("http") {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::UNDERLINED)
        } else {
            Style::default().fg(theme.accent)
        };
        for chunk in wrap_url(self.data.link, url_width) {
            if y >= bottom {
                break;
            }
            buffer.set_stringn(body.x, y, &chunk, url_width, url_style);
            y += 1;
        }

        // 2. Quick actions.
        for (index, rect) in p.actions.iter().enumerate() {
            let Some(rect) = *rect else {
                continue;
            };
            let action = CollabAction::ALL[index];
            let selected = self.focused && index == self.panel.selected;
            let prefix = if selected {
                format!("{} ", super::terminal::symbol("▸"))
            } else {
                "  ".to_owned()
            };
            let label = format!("{prefix}{}", action.label());
            let style = if selected {
                Style::default()
                    .fg(theme.selection_text)
                    .bg(theme.selection)
                    .add_modifier(Modifier::BOLD)
            } else if action == CollabAction::LeaveSession {
                Style::default().fg(theme.warn)
            } else {
                fg
            };
            if selected {
                super::view::clear_overlay(buffer, rect, style);
            }
            buffer.set_stringn(rect.x, rect.y, &label, usize::from(rect.width), style);
            y = rect.bottom();
        }

        // 3. Users list.
        if y.saturating_add(2) <= bottom {
            y += 1; // spacer
            draw_section_rule(
                buffer,
                body.x,
                y,
                body.width,
                &format!("Users ({})", self.data.people.len()),
                theme,
            );
            y += 1;
            let users_bottom = match p.activity_header_y {
                Some(header_y) => header_y.saturating_sub(1).max(y),
                None => bottom,
            };
            let user_budget = usize::from(users_bottom.saturating_sub(y));
            let total_users = self.data.people.len();
            let overflow = total_users > user_budget && user_budget > 0;
            let shown_users = if overflow {
                user_budget - 1
            } else {
                total_users.min(user_budget)
            };
            for person in self.data.people.iter().take(shown_users) {
                if y >= users_bottom {
                    break;
                }
                buffer.set_stringn(body.x, y, "●", 1, Style::default().fg(person.colour));
                let suffix = if person.you { " (you)" } else { "" };
                let pane = person
                    .pane
                    .as_deref()
                    .map(|pane| format!(" · pane {pane}"))
                    .unwrap_or_default();
                let text = super::view::ellipsize(
                    &format!(" {}{suffix}{pane}", person.name),
                    body.width.saturating_sub(1),
                );
                let style = if person.you {
                    Style::default()
                        .fg(theme.foreground)
                        .add_modifier(Modifier::BOLD)
                } else {
                    fg
                };
                buffer.set_stringn(body.x + 1, y, &text, width.saturating_sub(1), style);
                y += 1;
            }
            if overflow && y < users_bottom {
                let extra = total_users - shown_users;
                buffer.set_stringn(body.x, y, format!("  +{extra} more"), width, muted);
            }
        }

        // 4. Activity feed.
        if let Some(header_y) = p.activity_header_y
            && !p.activity.is_empty()
        {
            draw_section_rule(buffer, body.x, header_y, body.width, "Activity", theme);
            let feed = p.activity;
            let feed_width = usize::from(feed.width);
            let feed_height = usize::from(feed.height);
            if self.data.activity.is_empty() {
                buffer.set_stringn(feed.x, feed.y, "no activity yet", feed_width, muted);
            } else {
                let lines = layout_activity_lines(self.data.activity, feed_width);
                let total = lines.len();
                let max_scroll = total.saturating_sub(feed_height);
                let scroll = self.panel.activity_scroll.min(max_scroll);
                let end = total.saturating_sub(scroll);
                let start = end.saturating_sub(feed_height);
                for (offset, line) in lines[start..end].iter().enumerate() {
                    let row_y = feed.y + offset as u16;
                    let mut x = feed.x;
                    let mut rem = feed_width;
                    if !line.stamp.is_empty() && rem > line.stamp.width() + 1 {
                        buffer.set_stringn(x, row_y, &line.stamp, rem, muted);
                        let adv = line.stamp.width() + 1;
                        x = x.saturating_add(adv as u16);
                        rem = rem.saturating_sub(adv);
                    }
                    if !line.icon.is_empty() && rem > 1 {
                        let icon_style = Style::default().fg(line.colour.unwrap_or(theme.muted));
                        buffer.set_stringn(x, row_y, line.icon, rem, icon_style);
                        let adv = line.icon.width() + 1;
                        x = x.saturating_add(adv as u16);
                        rem = rem.saturating_sub(adv);
                    } else if line.indent > 0 && rem > line.indent {
                        x = x.saturating_add(line.indent as u16);
                        rem = rem.saturating_sub(line.indent);
                    }
                    let text_style = match line.colour {
                        Some(colour)
                            if line.icon == "●" || line.icon == "○" || line.icon == "▶" =>
                        {
                            Style::default().fg(colour)
                        }
                        _ => fg,
                    };
                    buffer.set_stringn(x, row_y, &line.text, rem, text_style);
                }
            }
        }

        // Footer hints when focused.
        if self.focused {
            let hints: [&[&str]; 2] = [
                &["↑/↓ action", "Enter runs"],
                &["PgUp/PgDn feed", "Esc closes"],
            ];
            for (row, hint) in hints.into_iter().enumerate() {
                super::view::draw_hint_line(buffer, p.hint, p.hint.y + row as u16, hint, theme);
            }
        }
    }
}

struct ActivityRenderLine {
    stamp: String,
    icon: &'static str,
    colour: Option<Color>,
    indent: usize,
    text: String,
}

fn wrapped_activity_line_count(entries: &VecDeque<ActivityEntry>, width: usize) -> usize {
    if width == 0 {
        return 0;
    }
    layout_activity_lines(entries, width).len()
}

fn layout_activity_lines(
    entries: &VecDeque<ActivityEntry>,
    width: usize,
) -> Vec<ActivityRenderLine> {
    let mut lines = Vec::new();
    if width == 0 {
        return lines;
    }
    for entry in entries {
        let show_stamp = !entry.stamp.is_empty() && width >= 22;
        let stamp_w = if show_stamp {
            entry.stamp.width() + 1
        } else {
            0
        };
        let icon_w = if entry.icon.is_empty() {
            0
        } else {
            entry.icon.width() + 1
        };
        let prefix_w = stamp_w + icon_w;
        let text_w = width.saturating_sub(prefix_w).max(6);
        let wrapped = wrap_text(&entry.text, text_w);
        if wrapped.is_empty() {
            lines.push(ActivityRenderLine {
                stamp: if show_stamp {
                    entry.stamp.clone()
                } else {
                    String::new()
                },
                icon: entry.icon,
                colour: entry.colour,
                indent: 0,
                text: String::new(),
            });
            continue;
        }
        for (idx, chunk) in wrapped.into_iter().enumerate() {
            if idx == 0 {
                lines.push(ActivityRenderLine {
                    stamp: if show_stamp {
                        entry.stamp.clone()
                    } else {
                        String::new()
                    },
                    icon: entry.icon,
                    colour: entry.colour,
                    indent: 0,
                    text: chunk,
                });
            } else {
                lines.push(ActivityRenderLine {
                    stamp: String::new(),
                    icon: "",
                    colour: entry.colour,
                    indent: prefix_w.min(width.saturating_sub(4)),
                    text: chunk,
                });
            }
        }
    }
    lines
}

fn draw_section_rule(buffer: &mut Buffer, x: u16, y: u16, width: u16, label: &str, theme: &Theme) {
    let w = usize::from(width);
    if w == 0 {
        return;
    }
    let header = format!("── {label} ");
    let used = header.width();
    let tail = "─".repeat(w.saturating_sub(used));
    let full = format!("{header}{tail}");
    buffer.set_stringn(x, y, &full, w, Style::default().fg(theme.muted));
}

/// Hard-wrap a URL across lines of at most `width` display columns so no
/// character of the room address is lost.
fn wrap_url(url: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    if url.is_empty() {
        return vec![String::new()];
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_w = 0usize;
    for ch in url.chars() {
        let ch_w = ch.width().unwrap_or(0);
        if current_w + ch_w > width && !current.is_empty() {
            lines.push(std::mem::take(&mut current));
            current_w = 0;
        }
        current.push(ch);
        current_w += ch_w;
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Word-wrap `text` into lines of at most `width` display columns, falling back
/// to hard-wrapping words longer than `width`.
fn wrap_text(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_w = 0usize;
    for word in text.split_whitespace() {
        let word_w = word.width();
        if current.is_empty() {
            if word_w <= width {
                current.push_str(word);
                current_w = word_w;
            } else {
                let mut chunks = wrap_url(word, width).into_iter().peekable();
                while let Some(chunk) = chunks.next() {
                    if chunks.peek().is_some() {
                        lines.push(chunk);
                    } else {
                        current_w = chunk.width();
                        current = chunk;
                    }
                }
            }
        } else if current_w + 1 + word_w <= width {
            current.push(' ');
            current.push_str(word);
            current_w += 1 + word_w;
        } else {
            lines.push(std::mem::take(&mut current));
            current_w = 0;
            if word_w <= width {
                current.push_str(word);
                current_w = word_w;
            } else {
                let mut chunks = wrap_url(word, width).into_iter().peekable();
                while let Some(chunk) = chunks.next() {
                    if chunks.peek().is_some() {
                        lines.push(chunk);
                    } else {
                        current_w = chunk.width();
                        current = chunk;
                    }
                }
            }
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Format current local wall-clock time as `HH:MM` for the activity feed,
/// falling back to UTC if local time is unavailable.
pub fn current_hhmm() -> String {
    #[cfg(unix)]
    {
        if let Some((hour, minute)) = local_hhmm_unix() {
            return format!("{hour:02}:{minute:02}");
        }
    }
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    let minutes_today = (seconds / 60) % (24 * 60);
    format!("{:02}:{:02}", minutes_today / 60, minutes_today % 60)
}

#[cfg(unix)]
fn local_hhmm_unix() -> Option<(i32, i32)> {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    let t = libc::time_t::try_from(secs).ok()?;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ptr = unsafe { libc::localtime_r(&t, &mut tm) };
    if ptr.is_null() {
        return None;
    }
    Some((tm.tm_hour, tm.tm_min))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_data<'a>(activity: &'a VecDeque<ActivityEntry>) -> CollabPanelData<'a> {
        CollabPanelData {
            server: "Flok",
            status: &CollabStatus::Connected,
            link: "https://flok.cc/s/rustel-jam",
            dialect: CollabDialect::Strudel,
            details: vec![("pane", "1".into())],
            people: vec![
                CollabPerson {
                    name: "sam".into(),
                    colour: Color::Rgb(0x30, 0xbc, 0xed),
                    you: true,
                    pane: Some("1".into()),
                },
                CollabPerson {
                    name: "alice".into(),
                    colour: Color::Rgb(0xee, 0x63, 0x52),
                    you: false,
                    pane: None,
                },
            ],
            activity,
        }
    }

    fn buffer_text(buffer: &Buffer) -> String {
        let mut out = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                out.push_str(buffer.cell((x, y)).expect("cell").symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn renders_session_details_actions_users_and_activity_feed() {
        let mut activity = VecDeque::new();
        activity.push_back(ActivityEntry {
            stamp: "12:00".into(),
            icon: "●",
            colour: Some(Color::Rgb(0xee, 0x63, 0x52)),
            text: "alice joined".into(),
        });
        activity.push_back(ActivityEntry {
            stamp: "12:01".into(),
            icon: "▶",
            colour: Some(Color::Rgb(0xee, 0x63, 0x52)),
            text: "alice ran the score".into(),
        });
        let data = sample_data(&activity);
        let panel = CollabPanel::default();
        let theme = Theme::built_in_default();
        let area = Rect::new(0, 0, COLLAB_PANEL_WIDTH, 24);
        let mut buf = Buffer::empty(area);
        CollabPanelView {
            panel: &panel,
            data: &data,
            theme: &theme,
            focused: true,
            area,
        }
        .render(area, &mut buf);
        let text = buffer_text(&buf);
        assert!(text.contains("Flok · connected"), "{text}");
        assert!(text.contains("subset: strudel · pane 1"), "{text}");
        assert!(text.contains("https://flok.cc/s/rustel-jam"), "{text}");
        assert!(text.contains("Copy link"), "{text}");
        assert!(text.contains("Copy session name"), "{text}");
        assert!(!text.contains("Open in browser"), "{text}");
        assert!(text.contains("Leave session"), "{text}");
        assert!(text.contains("Users (2)"), "{text}");
        let p = parts(area, &data).expect("parts");
        assert!(
            buf.cell((p.link.x, p.link.y))
                .expect("link cell")
                .modifier
                .contains(Modifier::UNDERLINED),
            "web URL must render underlined"
        );
        assert!(text.contains("sam (you)"), "{text}");
        assert!(text.contains("alice"), "{text}");
        assert!(text.contains("Activity"), "{text}");
        assert!(text.contains("alice joined"), "{text}");
        assert!(text.contains("alice ran the score"), "{text}");
    }

    #[test]
    fn long_url_wraps_cleanly_without_clipping_at_panel_edge() {
        let activity = VecDeque::new();
        let mut data = sample_data(&activity);
        data.link = "https://flok.cc/s/rustel-a101489a";
        let panel = CollabPanel::default();
        let theme = Theme::built_in_default();
        // Even at a narrower docked width where the URL exceeds inner width,
        // every character renders across wrapped lines without touching the edge.
        let area = Rect::new(0, 0, 32, 24);
        let mut buf = Buffer::empty(area);
        CollabPanelView {
            panel: &panel,
            data: &data,
            theme: &theme,
            focused: false,
            area,
        }
        .render(area, &mut buf);
        let p = parts(area, &data).expect("parts");
        let text = buffer_text(&buf);
        let compact: String = text
            .lines()
            .skip(usize::from(p.link.y))
            .take(usize::from(p.link.height))
            .map(|line| line.trim_start_matches('│').trim())
            .collect();
        assert_eq!(compact, "https://flok.cc/s/rustel-a101489a");
        // Rightmost column inside the panel stays clear of the URL text.
        for y in p.link.y..p.link.bottom() {
            assert_eq!(buf.cell((area.right() - 1, y)).unwrap().symbol(), " ");
        }
    }

    #[test]
    fn hit_testing_matches_close_link_and_action_rows() {
        let activity = VecDeque::new();
        let data = sample_data(&activity);
        let area = Rect::new(10, 2, COLLAB_PANEL_WIDTH, 24);
        let p = parts(area, &data).expect("parts");
        assert!(close_at(area, &data, p.close.x, p.close.y));
        assert!(link_at(area, &data, p.link.x, p.link.y));
        assert!(
            !link_at(area, &data, p.link.right() - 1, p.link.y),
            "trailing blank space past the URL must not hit link_at"
        );
        for (idx, action) in CollabAction::ALL.iter().enumerate() {
            let r = p.actions[idx].expect("action rect");
            assert_eq!(action_at(area, &data, r.x + 1, r.y), Some(*action));
        }
    }
}
