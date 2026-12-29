//! Screen regions and layout geometry for Studio.
//!
//! The calculation is pure: a frame size and the requested docks produce
//! the regions used by both rendering and pointer hit testing.

use ratatui::layout::Rect;

use super::super::{collab_panel, knobs_panel, outline_panel, scenes, set_panel, viz_panel};

/// Narrowest source pane that still gets a minimap.
const MINIMAP_MIN_EDITOR_WIDTH: u16 = 64;
/// Shortest terminal that gets a scene strip between header and source.
const SCENES_MIN_HEIGHT: u16 = 9;
/// Shortest terminal that gets a rule under the scene strip.
///
/// Drawn in a split, and only where the panes start directly under the
/// strip. The chips are tabs and a pane's title is not, but in a split
/// each pane wears one and the two rows read as a stack of tabs saying
/// different things. A dim line ends the tabs and lets the panes begin;
/// with one pane there is one title and nothing to confuse it with, and
/// with a band docked across the top - the mixer, a visuals panel - that
/// panel's own edge already ends the tabs and a second line would be one
/// rule too many. Either way the row goes back to the source.
const SCENES_RULE_MIN_HEIGHT: u16 = SCENES_MIN_HEIGHT + 2;
/// Shortest terminal that gets a menu bar.
///
/// Six is the first height where taking a row still leaves the score two: at
/// five the footer has just grown to two rows and is the worst place to take
/// another, and below that every degraded layout stays exactly as it is today.
const MENU_MIN_HEIGHT: u16 = 6;

/// Narrowest editor pane worth keeping beside the reference column; below
/// this the reference overlays the rightmost pane instead.
pub(super) const PANE_MIN_WIDTH_BESIDE_REFERENCE: u16 = 50;

/// Panes the grid lays out at most: as many as a set holds scenes.
pub const MAX_PANES: usize = scenes::MAX_SCENES;

/// Shortest row of a two-row grid: a title and five rows of score.
const PANE_MIN_HEIGHT: u16 = 6;

/// A pane's weight in its row before anything was resized.
const EVEN_WIDTH: u32 = 1000;

/// The top row's share of the height before anything was resized, in
/// thousandths.
const EVEN_TOP: u16 = 500;

/// The fewest columns and rows a resize leaves a pane.
const RESIZE_MIN_COLUMNS: u16 = 12;
const RESIZE_MIN_ROWS: u16 = 3;

/// The vertical rule and one cell to grab on either side.
const PANE_DIVIDER_WIDTH: u16 = 3;

/// How the panes share their room: each pane's weight in its row, and the
/// top row's share of the height in thousandths. Equal weights are an even
/// grid.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PaneShares {
    widths: [u32; MAX_PANES],
    top: u16,
}

impl Default for PaneShares {
    fn default() -> Self {
        Self::EVEN
    }
}

impl PaneShares {
    pub const EVEN: Self = Self {
        widths: [EVEN_WIDTH; MAX_PANES],
        top: EVEN_TOP,
    };

    /// Shares as a set file keeps them: a weight for each of `count` panes
    /// and the top row's share. Anything that does not describe `count`
    /// panes reads as even.
    pub fn from_parts(count: usize, widths: &[u32], top: u16) -> Self {
        let mut shares = Self::EVEN;
        if count > MAX_PANES
            || widths.len() != count
            || widths.contains(&0)
            || !(1..1000).contains(&top)
        {
            return shares;
        }
        shares.widths[..count].copy_from_slice(widths);
        shares.top = top;
        shares
    }

    /// The weights of the first `count` panes.
    pub fn widths(&self, count: usize) -> &[u32] {
        &self.widths[..count.min(MAX_PANES)]
    }

    /// The top row's share of the height, in thousandths.
    pub fn top(&self) -> u16 {
        self.top
    }

    /// Move the border between `left` and `right`, neighbours in a row
    /// whose two panes span `span` columns, so `left` keeps `left_columns`
    /// of them. Each keeps at least [`RESIZE_MIN_COLUMNS`] where the span
    /// has room. Returns whether the border moved.
    pub fn move_column_border(
        &mut self,
        left: usize,
        right: usize,
        span: u16,
        left_columns: u16,
    ) -> bool {
        if span == 0 || left >= MAX_PANES || right >= MAX_PANES || left == right {
            return false;
        }
        let total = u64::from(self.widths[left]) + u64::from(self.widths[right]);
        if total < 2 {
            return false;
        }
        let least = RESIZE_MIN_COLUMNS.min(span / 2);
        let left_columns = left_columns.clamp(least, span - least);
        // Keep both weights in 1..=u32::MAX when two large weights sum past u32::MAX.
        let low = total.saturating_sub(u64::from(u32::MAX)).max(1);
        let high = u64::from(u32::MAX).min(total - 1);
        // Layout rounds the edge up. Round its inverse down so moving
        // back and forth restores the same column.
        let weight = (total * u64::from(left_columns) / u64::from(span)).clamp(low, high) as u32;
        let moved = self.widths[left] != weight;
        self.widths[right] = (total - u64::from(weight)) as u32;
        self.widths[left] = weight;
        moved
    }

    /// Move the border between the rows, in a room `span` rows tall, so the
    /// top row keeps `top_rows` of them. Each row keeps at least
    /// [`RESIZE_MIN_ROWS`] where the room allows. Returns whether it moved.
    pub fn move_row_border(&mut self, span: u16, top_rows: u16) -> bool {
        if span == 0 {
            return false;
        }
        let least = RESIZE_MIN_ROWS.min(span / 2);
        let top_rows = top_rows.clamp(least, span - least);
        let top = ((u32::from(top_rows) * 1000 + u32::from(span) / 2) / u32::from(span))
            .clamp(1, 999) as u16;
        let moved = self.top != top;
        self.top = top;
        moved
    }
}

/// What the layout reads about the editor's panes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PaneGrid {
    /// Panes in the grid, in order: the top row left to right, then the
    /// bottom row.
    pub count: usize,
    /// A docked grid may put the row break after any pane, including the last.
    pub row_break: Option<usize>,
    /// The pane with the caret. It is always on screen.
    pub focused: usize,
    /// The focused pane takes the whole room and the others wait.
    pub zoomed: bool,
    pub shares: PaneShares,
}

impl PaneGrid {
    /// `count` panes sharing the room evenly, the caret in the first.
    pub fn even(count: usize) -> Self {
        Self {
            count,
            row_break: None,
            focused: 0,
            zoomed: false,
            shares: PaneShares::EVEN,
        }
    }

    /// Panes in the top row of a grid of `count`: two panes stand side by
    /// side, more stand in two rows with the larger half on top.
    pub(crate) fn top_row(&self, count: usize) -> usize {
        if let Some(at) = self.row_break
            && count == self.count
            && (1..=count).contains(&at)
        {
            return at;
        }
        if count <= 2 { count } else { count.div_ceil(2) }
    }

    /// The columns of panes the docks leave room for: the top row's, at
    /// most two, so a large grid does not push every dock off the screen.
    fn columns_kept(&self) -> u16 {
        if self.zoomed {
            1
        } else {
            let count = self.count.clamp(1, MAX_PANES);
            let top = self.top_row(count);
            top.max(count - top).min(2) as u16
        }
    }
}

/// Where the panes stand in the room they share.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PaneAreas {
    /// Each pane's rectangle, in pane order. Empty for a pane off screen.
    pub areas: [Rect; MAX_PANES],
    /// Panes off screen: zoomed away, or with no room.
    pub hidden: usize,
}

/// A way the caret moves from one pane to another.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Toward {
    Left,
    Down,
    Up,
    Right,
}

impl PaneAreas {
    /// The pane on screen next to `from` in the direction `toward`: the
    /// nearest one on that side that shares rows with it (or columns, up
    /// and down), the one whose middle is closest to `from`'s first.
    pub fn toward(&self, from: usize, toward: Toward) -> Option<usize> {
        let here = *self.areas.get(from).filter(|area| !area.is_empty())?;
        let middle = |start: u16, length: u16| u32::from(start) * 2 + u32::from(length);
        self.areas
            .iter()
            .enumerate()
            .filter(|&(index, area)| index != from && !area.is_empty())
            .filter_map(|(index, area)| {
                let across_rows = area.y < here.bottom() && here.y < area.bottom();
                let across_columns = area.x < here.right() && here.x < area.right();
                let (gap, offset) = match toward {
                    Toward::Left if across_rows && area.right() <= here.x => (
                        here.x - area.right(),
                        middle(area.y, area.height).abs_diff(middle(here.y, here.height)),
                    ),
                    Toward::Right if across_rows && area.x >= here.right() => (
                        area.x - here.right(),
                        middle(area.y, area.height).abs_diff(middle(here.y, here.height)),
                    ),
                    Toward::Up if across_columns && area.bottom() <= here.y => (
                        here.y - area.bottom(),
                        middle(area.x, area.width).abs_diff(middle(here.x, here.width)),
                    ),
                    Toward::Down if across_columns && area.y >= here.bottom() => (
                        area.y - here.bottom(),
                        middle(area.x, area.width).abs_diff(middle(here.x, here.width)),
                    ),
                    _ => return None,
                };
                Some(((gap, offset), index))
            })
            .min()
            .map(|(_, index)| index)
    }
}

/// Lay the panes of `grid` out in `body`, the room they share.
///
/// One pane takes all of it. Two stand side by side. More stand in two
/// rows, the top row holding the larger half, and a bottom row with fewer
/// panes stretches them across the whole width:
///
/// ```text
///  3 panes        4 panes        5 panes
/// +-----+-----+  +-----+-----+  +---+---+---+
/// |  0  |  1  |  |  0  |  1  |  | 0 | 1 | 2 |
/// +-----+-----+  +-----+-----+  +---+-+-+---+
/// |     2     |  |  2  |  3  |  |  3  |  4  |
/// +-----------+  +-----+-----+  +-----+-----+
/// ```
///
/// A column narrower than [`PANE_MIN_WIDTH`], or a row of two shorter than
/// [`PANE_MIN_HEIGHT`], does not fit. The grid then shows as many panes as
/// fit, evenly, in pages, and the focused pane's page is the one on screen.
/// A zoomed pane takes the whole body.
pub fn pane_areas(body: Rect, grid: PaneGrid) -> PaneAreas {
    let count = grid.count.clamp(1, MAX_PANES);
    let focused = grid.focused.min(count - 1);
    let mut laid = PaneAreas {
        hidden: count - 1,
        ..PaneAreas::default()
    };
    if grid.zoomed {
        laid.areas[focused] = body;
        return laid;
    }
    let fits = |shown: usize| {
        let top = grid.top_row(shown);
        top.max(shown - top) as u16 * PANE_MIN_WIDTH <= body.width
            && (shown == top || body.height >= 2 * PANE_MIN_HEIGHT)
    };
    let shown = (1..=count).rev().find(|&shown| fits(shown)).unwrap_or(1);
    let first = (focused / shown * shown).min(count - shown);
    let shares = if shown == count {
        grid.shares
    } else {
        PaneShares::EVEN
    };
    let top = grid.top_row(shown);
    let top_height = if shown > top {
        let min_row = RESIZE_MIN_ROWS.min(body.height / 2);
        let raw = ((u32::from(body.height) * u32::from(shares.top) + 500) / 1000) as u16;
        raw.clamp(min_row, body.height.saturating_sub(min_row))
    } else {
        body.height
    };
    let rows = [
        (0..top, body.y, top_height),
        (
            top..shown,
            body.y.saturating_add(top_height),
            body.height.saturating_sub(top_height),
        ),
    ];
    for (panes, y, height) in rows {
        let row_count = panes.len();
        if row_count == 0 {
            continue;
        }
        let weights = &shares.widths[first + panes.start..first + panes.end];
        let total: u64 = weights.iter().map(|&weight| u64::from(weight)).sum();
        // Rounded up, so an odd column goes to the pane on the left.
        let edge = |before: u64| {
            body.x
                + (u64::from(body.width) * before)
                    .div_ceil(total.max(1))
                    .min(u64::from(body.width)) as u16
        };
        let mut col_widths = [0u16; MAX_PANES];
        let mut before = 0u64;
        for (slot, &weight) in col_widths[..row_count].iter_mut().zip(weights) {
            let left = edge(before);
            before += u64::from(weight);
            *slot = edge(before) - left;
        }
        // Keep every visible pane in the row at least min_col wide after a shrink.
        let min_col = if body.width >= row_count as u16 {
            RESIZE_MIN_COLUMNS.min(body.width / row_count as u16).max(1)
        } else {
            0
        };
        let mut deficit = 0u16;
        for width in &mut col_widths[..row_count] {
            if *width < min_col {
                deficit += min_col - *width;
                *width = min_col;
            }
        }
        if deficit > 0 {
            let total_surplus: u32 = col_widths[..row_count]
                .iter()
                .map(|&width| u32::from(width.saturating_sub(min_col)))
                .sum();
            let mut deducted = 0u16;
            for width in &mut col_widths[..row_count] {
                let surplus = width.saturating_sub(min_col);
                if surplus > 0
                    && let Some(cut) =
                        (u32::from(deficit) * u32::from(surplus)).checked_div(total_surplus)
                {
                    let cut = cut as u16;
                    *width -= cut;
                    deducted += cut;
                }
            }
            let mut remaining = deficit.saturating_sub(deducted);
            while remaining > 0 {
                let mut trimmed = false;
                for width in col_widths[..row_count].iter_mut().rev() {
                    if remaining == 0 {
                        break;
                    }
                    if *width > min_col {
                        *width -= 1;
                        remaining -= 1;
                        trimmed = true;
                    }
                }
                if !trimmed {
                    break;
                }
            }
        }
        let mut x = body.x;
        for (pane, &width) in panes.zip(&col_widths[..row_count]) {
            laid.areas[first + pane] = Rect::new(x, y, width, height);
            x = x.saturating_add(width);
        }
    }
    laid.hidden = count - shown;
    laid
}

/// One editor pane: an optional title row, the source text and its minimap.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PaneRegion {
    /// The whole pane. Empty for a pane off screen.
    pub area: Rect,
    /// Name row above the source; empty with one pane.
    pub title: Rect,
    /// Source text, excluding the minimap column.
    pub editor: Rect,
    /// The unwrapped editor's horizontal scrollbar, reserved below its text.
    pub horizontal_scrollbar: Rect,
    /// Minimap/scrollbar column on the right of the source pane.
    pub minimap: Rect,
    /// The replay timeline over the text, when the pane shows a tape;
    /// empty otherwise. `editor` already excludes it.
    pub timeline: Rect,
    /// The vertical track. A neighbouring pane or dock shares its rule
    /// with this scrollbar. Only a free edge takes a cell from the editor.
    pub scrollbar: Rect,
}

impl PaneRegion {
    /// The first pane in each row starts flush with the body. Each other
    /// pane leaves its divider clear of text and timelines.
    fn in_body(area: Rect, body: Rect) -> Self {
        let mut editor = area;
        if area.x > body.x && area.width > PANE_DIVIDER_WIDTH {
            editor.x += PANE_DIVIDER_WIDTH;
            editor.width -= PANE_DIVIDER_WIDTH;
        }
        Self {
            area,
            editor,
            ..Self::default()
        }
    }

    pub(crate) fn for_area(
        area: Rect,
        body: Rect,
        frame_right: u16,
        pane_count: usize,
        minimap: bool,
        zen: bool,
    ) -> Self {
        let mut pane = Self::in_body(area, body);
        if zen {
            return pane;
        }
        let room = pane.editor;
        if room.is_empty() {
            return pane;
        }
        // The lower title is also the row grip. Keep it within reach
        // after a drag all the way down to the minimum height.
        let title_height = u16::from(pane_count > 1 && (room.height >= 4 || room.y > body.y));
        let source = Rect::new(
            room.x,
            room.y.saturating_add(title_height),
            room.width,
            room.height.saturating_sub(title_height),
        );
        let minimap_width = if pane.area.width >= MINIMAP_MIN_EDITOR_WIDTH && minimap {
            (pane.area.width / 10).clamp(6, 14)
        } else {
            0
        };
        let scrollbar = !minimap && area.width >= SCROLLBAR_MIN_EDITOR_WIDTH;
        let reserved = u16::from(scrollbar && source.right() == frame_right);
        pane.title = Rect::new(room.x, room.y, room.width, title_height);
        pane.editor = Rect::new(
            source.x,
            source.y,
            source
                .width
                .saturating_sub(minimap_width)
                .saturating_sub(reserved),
            source.height,
        );
        pane.minimap = Rect::new(
            source.right().saturating_sub(minimap_width),
            source.y,
            minimap_width,
            source.height,
        );
        let track =
            if scrollbar && body.right().saturating_sub(source.right()) >= PANE_DIVIDER_WIDTH {
                source.right() + PANE_DIVIDER_WIDTH / 2
            } else {
                source.right().saturating_sub(reserved)
            };
        pane.scrollbar = Rect::new(track, source.y, u16::from(scrollbar), source.height);
        pane
    }

    /// The same full-height strip serves drawing and pointer hits.
    pub(crate) fn divider(&self) -> Rect {
        Rect::new(
            self.area.x,
            self.area.y,
            self.editor.x.saturating_sub(self.area.x),
            self.area.height,
        )
    }

    pub fn contains(&self, x: u16, y: u16) -> bool {
        [
            self.title,
            self.editor,
            self.horizontal_scrollbar,
            self.minimap,
            self.timeline,
            self.scrollbar,
        ]
        .iter()
        .any(|rect| !rect.is_empty() && rect.contains((x, y).into()))
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StudioRegions {
    /// The menu bar's own row, above everything. Empty on a terminal too
    /// short to spare it, when the menu-bar setting is off, and in zen mode.
    pub menu: Rect,
    /// The rustel PLAYING tempo line. Empty when the header setting is off,
    /// on a terminal too short to spare it, and in zen mode. Not the menu
    /// bar, and not the scene tabs.
    pub header: Rect,
    /// The scene strip, one row under the header.
    pub scenes: Rect,
    /// The editor panes, in pane order. A pane off screen has an empty
    /// region.
    pub panes: [PaneRegion; MAX_PANES],
    pub pane_count: usize,
    /// The room the panes share, which [`pane_areas`] divides.
    pub pane_body: Rect,
    /// Panes off screen: zoomed away, or with no room.
    pub hidden_panes: usize,
    /// The set panel's column, when it is docked at either edge.
    pub sidebar: Rect,
    /// Temporarily yield to the reference, without falling back to a sheet.
    pub sidebar_hidden: bool,
    /// Which edge the column is at.
    pub sidebar_side: Side,
    /// The visuals docks' room, when there is any: a column down a side
    /// or a band across the top or the bottom, by the edge asked for.
    pub viz: [Rect; viz_panel::DOCKS],
    pub viz_edge: [viz_panel::Edge; viz_panel::DOCKS],
    /// The mixer panel's band, when it is open: outermost of the bands,
    /// along the top or the bottom.
    pub mixer: Rect,
    /// The sticky log's room, when it is docked rather than a sheet: a
    /// band along the top or the bottom, carved at the same outermost
    /// tier as the mixer - inside it on a shared edge - so the two
    /// fixtures never draw over each other.
    pub log: Rect,
    /// The memory breakdown's room, while it is open: a band along the
    /// top or the bottom, carved at the fixtures' tier right after the
    /// log - inside the desk and the log on a shared edge, and the first
    /// of the three to give up rows. In zen, a band laid over the score.
    pub memory: Rect,
    /// The reference column, when it is open.
    pub reference: Rect,
    /// True when the reference sits over the rightmost pane rather than
    /// beside it, because the terminal is too narrow for both.
    pub reference_overlays: bool,
    /// The knobs column, a rail for each numeric parameter of the call at
    /// the caret, when it is open and the panes keep their least. Empty in
    /// zen, where the column refuses to open.
    pub knobs: Rect,
    /// The score outline column, when it is open and the panes keep their
    /// least. Empty in zen.
    pub outline: Rect,
    /// The shared-session details column, when the active scene is in a
    /// shared session and the panel is open. Empty in zen.
    pub collab: Rect,
    /// The notice rows, the status line and, while the footer setting is
    /// on, the meter, orbits and device chips. Empty in zen.
    pub footer: Rect,
}

impl StudioRegions {
    /// A partial grid does not show the shares a drag would change.
    pub(crate) fn can_resize_panes(&self) -> bool {
        self.pane_count > 1 && self.hidden_panes == 0
    }

    /// Hovering a lower title reveals its height grip.
    pub(crate) fn row_border(&self, pane: &PaneRegion) -> Rect {
        if self.can_resize_panes() && pane.area.y > self.pane_body.y {
            pane.title
        } else {
            Rect::default()
        }
    }

    /// The right end of a lower title starts a row resize. The rest can
    /// move its pane, while hovering anywhere on the title reveals this grip.
    pub(crate) fn row_resize_handle(&self, pane: &PaneRegion) -> Rect {
        let title = self.row_border(pane);
        if title.width < 4 {
            Rect::default()
        } else {
            Rect::new(title.right() - 4, title.y, 4, 1)
        }
    }

    /// Leave the close mark and the row grip clear even when both are hidden.
    pub(crate) fn pane_title_text_width(&self, pane: &PaneRegion) -> u16 {
        pane.title
            .width
            .saturating_sub(self.row_resize_handle(pane).width + 2)
    }

    /// The pane a point falls in, if any.
    pub fn pane_at(&self, x: u16, y: u16) -> Option<usize> {
        (0..self.pane_count).find(|&index| self.panes[index].contains(x, y))
    }
}

/// Which of the ordinary chrome rows the layout should carve: the menu bar,
/// the header, the beat line under it, the footer's meter and chip row.
/// Zen hides all of them regardless of the other four, which are the
/// player's lasting display preferences - leaving zen restores exactly
/// these, not the factory defaults.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChromeLayout {
    pub zen: bool,
    pub menu: bool,
    pub header: bool,
    /// The beat line's own row under the header, which the header's
    /// setting gates: no header, nothing for the line to sit under.
    pub beat_line: bool,
    pub footer: bool,
}

impl ChromeLayout {
    /// Every chrome row shown, with zen on top when set.
    pub fn shown(zen: bool) -> Self {
        Self {
            zen,
            menu: true,
            header: true,
            beat_line: false,
            footer: true,
        }
    }

    pub fn from_settings(settings: &super::super::settings::UiSettings) -> Self {
        Self {
            zen: settings.zen,
            menu: settings.show_menu,
            header: settings.show_header,
            beat_line: settings.beat_line != super::super::settings::BeatLineStyle::Off,
            footer: settings.show_footer,
        }
    }
}

/// The menu bar's row for a terminal this size, without computing the rest
/// of the layout.
///
/// A pure function of the frame, and the single source of the threshold, so
/// that hit-testing, key routing and painting cannot disagree about whether
/// there is a bar. `regions` calls it too. It does not read
/// `StudioRegions`, which is refreshed only inside a draw. A gate on that
/// field means "no menu" before the first frame and in every test that
/// never draws.
pub fn menu_row(area: Rect, chrome: ChromeLayout) -> Rect {
    if chrome.zen || !chrome.menu || area.height < MENU_MIN_HEIGHT || area.width == 0 {
        return Rect::default();
    }
    Rect::new(area.x, area.y, area.width, 1)
}

/// The narrowest pane. Beside the docked set panel, narrower than this
/// and the panel comes up as a sheet instead. In a grid, a pane that would
/// be narrower than this waits off screen.
const PANE_MIN_WIDTH: u16 = 40;

/// Which edge of the editor the set panel docks at.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Side {
    Left,
    #[default]
    Right,
}

/// Rows a band leaves the body at least, or it yields.
const BAND_MIN_BODY_HEIGHT: u16 = 8;

/// The mixer's band in zen: laid across the whole frame rather than
/// carved from a shrunk body, so it overlays the editor instead of taking
/// room from it - a popup, not a dock. The same floor `mixer_panel::parts`
/// itself draws under: shorter than this there is nothing to lay a strip
/// or a fader row in, so an empty rect answers "no room" the way a docked
/// mixer's own gate does.
fn zen_popup_band(area: Rect, dock: viz_panel::Dock) -> Rect {
    use viz_panel::Edge;
    if area.height < 5 || area.width == 0 {
        return Rect::default();
    }
    let height = dock.extent.min(area.height);
    match dock.edge {
        Edge::Top => Rect::new(area.x, area.y, area.width, height),
        _ => Rect::new(
            area.x,
            area.bottom().saturating_sub(height),
            area.width,
            height,
        ),
    }
}

/// The rows a fixture's band - the docked log's, the memory breakdown's -
/// gets out of a body `body_height` rows tall, having asked for `asked`:
/// all of it while the panes keep their least, and less when they would
/// not, down to the least a band is drawn at. `None` below that: no band
/// at all.
///
/// Shrunk rather than refused because what it holds scrolls: a log given
/// eleven rows of the thirteen it asked for is still the log, where a band
/// of widgets laid out for its height is not, and the visuals docks and the
/// mixer keep their all-or-nothing gate.
fn fixture_rows(body_height: u16, asked: u16) -> Option<u16> {
    let spare = body_height.saturating_sub(BAND_MIN_BODY_HEIGHT);
    let least = asked.min(viz_panel::BAND_MIN_HEIGHT);
    (asked > 0 && spare >= least).then(|| asked.min(spare))
}

/// A band `rows` tall taken off `body` along the top or the bottom, the
/// whole width; `body` keeps the rest.
fn carve_band(body: &mut Rect, edge: viz_panel::Edge, rows: u16) -> Rect {
    let rows = rows.min(body.height);
    let band = match edge {
        viz_panel::Edge::Top => {
            let band = Rect::new(body.x, body.y, body.width, rows);
            body.y = body.y.saturating_add(rows);
            band
        }
        _ => Rect::new(body.x, body.bottom().saturating_sub(rows), body.width, rows),
    };
    body.height = body.height.saturating_sub(rows);
    band
}

/// `minimap`: whether panes wide enough get one; without it a pane keeps
/// a scrollbar instead. `sidebar`: the side the set panel is open on, and
/// so wants its column at when the body is wide enough. `viz`: the same
/// for the visuals panel, which sits outside the set panel when both are
/// on one side, and yields first when the body cannot hold them all.
pub fn regions(
    area: Rect,
    zen: bool,
    pane_count: usize,
    reference_open: bool,
    minimap: bool,
    sidebar: Option<Side>,
    viz: Option<Side>,
) -> StudioRegions {
    use viz_panel::{Dock, Edge, VIZ_WIDTH};
    let column = viz.map(|side| Dock {
        edge: match side {
            Side::Left => Edge::Left,
            Side::Right => Edge::Right,
        },
        extent: VIZ_WIDTH,
    });
    regions_with(
        area,
        zen,
        pane_count,
        reference_open,
        minimap,
        sidebar,
        [column, None],
        None,
        None,
    )
}

/// [`regions`] with the visuals docks as the app asks for them: each an
/// edge and an extent - cells across for a column, rows for a band.
/// Bands are carved first, the whole width, so a band across the top
/// runs over the columns; then the columns in dock order, the first
/// outermost when both share a side.
// One argument a thing on the screen: the layout is the one place they all
// meet, and a struct of eight booleans-and-rects would be the same list
// with a name in front of it.
#[allow(clippy::too_many_arguments)]
pub fn regions_with(
    area: Rect,
    zen: bool,
    pane_count: usize,
    reference_open: bool,
    minimap: bool,
    sidebar: Option<Side>,
    docks: [Option<viz_panel::Dock>; viz_panel::DOCKS],
    mixer: Option<viz_panel::Dock>,
    log: Option<viz_panel::Dock>,
) -> StudioRegions {
    regions_with_footer(
        area,
        ChromeLayout::shown(zen),
        PaneGrid::even(pane_count),
        reference_open,
        minimap,
        sidebar.map(|side| SetSidebar {
            side,
            width: set_panel::SIDEBAR_WIDTH,
        }),
        docks,
        mixer,
        log,
        None,
        false,
        false,
        0,
        false,
    )
}

/// The set browser's requested side and width.
#[derive(Clone, Copy, Debug)]
pub struct SetSidebar {
    pub side: Side,
    pub width: u16,
}

/// The full studio layout: the docked memory breakdown with the other
/// fixtures, and separate rows for visible notices and retained piano notes
/// above the ordinary two-row footer.
#[allow(clippy::too_many_arguments)]
pub fn regions_with_footer(
    area: Rect,
    chrome: ChromeLayout,
    panes: PaneGrid,
    reference_open: bool,
    minimap: bool,
    sidebar: Option<SetSidebar>,
    docks: [Option<viz_panel::Dock>; viz_panel::DOCKS],
    mixer: Option<viz_panel::Dock>,
    log: Option<viz_panel::Dock>,
    memory: Option<viz_panel::Dock>,
    knobs: bool,
    outline: bool,
    notice_rows: u16,
    has_piano_notes: bool,
) -> StudioRegions {
    regions_with_collab(
        area,
        chrome,
        panes,
        reference_open,
        minimap,
        sidebar,
        docks,
        mixer,
        log,
        memory,
        knobs,
        outline,
        false,
        notice_rows,
        has_piano_notes,
    )
}

/// Full studio layout including the shared-session details column.
#[allow(clippy::too_many_arguments)]
pub fn regions_with_collab(
    area: Rect,
    chrome: ChromeLayout,
    panes: PaneGrid,
    reference_open: bool,
    minimap: bool,
    sidebar: Option<SetSidebar>,
    docks: [Option<viz_panel::Dock>; viz_panel::DOCKS],
    mixer: Option<viz_panel::Dock>,
    log: Option<viz_panel::Dock>,
    memory: Option<viz_panel::Dock>,
    knobs: bool,
    outline: bool,
    collab: bool,
    notice_rows: u16,
    has_piano_notes: bool,
) -> StudioRegions {
    let mut docks = docks;
    let mut kept_sidebar = sidebar;
    let layout = |docks, sidebar| {
        layout_regions(
            area,
            chrome,
            panes,
            reference_open,
            minimap,
            sidebar,
            docks,
            mixer,
            log,
            memory,
            knobs,
            outline,
            collab,
            notice_rows,
            has_piano_notes,
        )
    };
    let mut regions = layout(docks, kept_sidebar);
    if !chrome.zen && reference_open {
        // Keep the reference beside readable code. Temporarily give it the
        // space used by secondary columns: visuals first, then the set.
        // Requests remain unchanged, so widening or closing reference restores
        // the user's arrangement automatically. Horizontal bands - the docked
        // log and the memory breakdown are only ever bands - keep their room.
        for index in (0..docks.len()).rev() {
            if regions.reference_overlays && docks[index].is_some_and(|dock| dock.edge.is_column())
            {
                docks[index] = None;
                regions = layout(docks, kept_sidebar);
            }
        }
        if regions.reference_overlays && kept_sidebar.is_some() {
            kept_sidebar = None;
            regions = layout(docks, kept_sidebar);
        }
        regions.sidebar_hidden = sidebar.is_some() && regions.sidebar.is_empty();
        regions.sidebar_side = sidebar.map_or(Side::default(), |panel| panel.side);
    }
    regions
}

#[allow(clippy::too_many_arguments)]
fn layout_regions(
    area: Rect,
    chrome: ChromeLayout,
    grid: PaneGrid,
    reference_open: bool,
    minimap: bool,
    sidebar: Option<SetSidebar>,
    docks: [Option<viz_panel::Dock>; viz_panel::DOCKS],
    mixer: Option<viz_panel::Dock>,
    log: Option<viz_panel::Dock>,
    memory: Option<viz_panel::Dock>,
    knobs: bool,
    outline: bool,
    collab: bool,
    notice_rows: u16,
    has_piano_notes: bool,
) -> StudioRegions {
    use viz_panel::Edge;
    let pane_count = grid.count.clamp(1, MAX_PANES);
    if chrome.zen {
        // Zen mode shows the source with no menu, header, scene strip,
        // footer, minimap or docked sidebar/viz column. The pane grid still
        // works, because ^E is not chrome: it shows scores side by side.
        // The panes share the frame as they share the body outside zen.
        // Zen adds no titles.
        let laid = pane_areas(area, grid);
        let mut regions = StudioRegions {
            panes: laid.areas.map(|room| PaneRegion::in_body(room, area)),
            pane_count,
            pane_body: area,
            hidden_panes: laid.hidden,
            ..StudioRegions::default()
        };
        // The reference is still a tool the score can summon in zen. Keep
        // the editor at full size and paint the browser over its right edge,
        // just as the narrow normal layout does, so Ctrl+D never focuses an
        // invisible zero-sized panel.
        if reference_open && area.width >= 24 {
            let width = ((u32::from(area.width) * 38 / 100) as u16)
                .clamp(36, 72)
                .min(area.width);
            regions.reference = Rect::new(
                area.right().saturating_sub(width),
                area.y,
                width,
                area.height,
            );
            regions.reference_overlays = true;
        }
        regions.sidebar_side = sidebar.map_or(Side::default(), |panel| panel.side);
        // The sidebar column is left empty on purpose: `SetPanel` already
        // reads an empty sidebar as "draw the sheet form instead", which is
        // exactly what a popup with no docked room of its own should do.
        //
        // The mixer has no sheet form, only a band along an edge. Zen lays
        // that band across the whole frame and does not carve it from a
        // pane. The editor keeps its room and the desk paints over it, as
        // every other zen popup does.
        if let Some(dock) = mixer {
            regions.mixer = zen_popup_band(area, dock);
        }
        // The memory breakdown is a popup band over the score too, because
        // zen has no docked panels. On an edge it shares with the desk it
        // stacks inside the desk, as it does outside zen.
        if let Some(dock) = memory {
            let mut room = area;
            if !regions.mixer.is_empty() && mixer.is_some_and(|desk| desk.edge == dock.edge.band())
            {
                carve_band(&mut room, dock.edge.band(), regions.mixer.height);
            }
            regions.memory = zen_popup_band(
                room,
                viz_panel::Dock {
                    edge: dock.edge.band(),
                    ..dock
                },
            );
        }
        return regions;
    }
    let menu = menu_row(area, chrome);
    let menu_height = menu.height;
    // The beat line is the header's second row: it keeps its room whether
    // the transport runs or rests, so the panes never shift under a beat,
    // and it yields its row back on a terminal too short to spare one.
    let header_height = u16::from(chrome.header && area.height >= 3)
        + u16::from(chrome.header && chrome.beat_line && area.height >= 8);
    let chips_height = u16::from(area.height >= SCENES_MIN_HEIGHT);
    // The footer setting takes only the meter and chip row: the notices,
    // retained piano notes and the status line keep theirs.
    let footer_height = if area.height >= 5 {
        1 + u16::from(chrome.footer) + notice_rows.min(2) + u16::from(has_piano_notes)
    } else {
        1
    }
    .min(
        area.height
            .saturating_sub(menu_height + header_height + chips_height),
    );
    // Whether anything is going to be laid across the top of the body,
    // between the strip and the panes. Measured against the body the
    // strip would leave WITHOUT its rule, which is the larger of the two:
    // a band that does not fit in that one does not fit in either, so the
    // answer cannot change under its own weight.
    let banded_top = {
        let without_rule = area
            .height
            .saturating_sub(menu_height)
            .saturating_sub(header_height)
            .saturating_sub(chips_height)
            .saturating_sub(footer_height);
        let lands = |dock: Option<viz_panel::Dock>| {
            dock.is_some_and(|dock| {
                matches!(dock.edge, Edge::Top) && without_rule >= dock.extent + BAND_MIN_BODY_HEIGHT
            })
        };
        // A fixture's band shrinks to fit, so it lands wherever its least
        // does.
        let fixture_lands = |dock: Option<viz_panel::Dock>| {
            dock.is_some_and(|dock| {
                matches!(dock.edge.band(), Edge::Top)
                    && fixture_rows(without_rule, dock.extent).is_some()
            })
        };
        lands(mixer)
            || fixture_lands(log)
            || fixture_lands(memory)
            || docks.iter().copied().any(lands)
    };
    let scenes_height = chips_height
        + u16::from(pane_count > 1 && !banded_top && area.height >= SCENES_RULE_MIN_HEIGHT);
    let chrome_top = area.y.saturating_add(menu_height);
    let scenes = Rect::new(
        area.x,
        chrome_top.saturating_add(header_height),
        area.width,
        scenes_height,
    );
    let body_y = scenes.bottom();
    let body_height = area
        .height
        .saturating_sub(menu_height)
        .saturating_sub(header_height)
        .saturating_sub(scenes_height)
        .saturating_sub(footer_height);
    let footer = Rect::new(
        area.x,
        body_y.saturating_add(body_height),
        area.width,
        footer_height,
    );
    let header = Rect::new(area.x, chrome_top, area.width, header_height);
    let mut body = Rect::new(area.x, body_y, area.width, body_height);

    // The docks take the edges: a band the whole width across the top or
    // the bottom, a column down a side - the first dock outermost - with
    // the set panel inside the columns when it shares their side, the
    // set panel at the left the way an editor's file tree is, or at the
    // right by the setting, and the reference column inside them all,
    // taking its room from the panes and never covering a panel. The
    // panes keep a minimum: the visuals yield first, being the ornament;
    // the set panel next, becoming a sheet.
    let least = PANE_MIN_WIDTH * grid.columns_kept();
    // The mixer's band goes first, outermost: the desk is a fixture along
    // the bottom (or the top), and the reference, standing the stage's
    // full height, stops at it rather than covering the strips.
    let mut mixer_area = Rect::default();
    if let Some(dock) = mixer
        && !dock.edge.is_column()
        && body.height >= dock.extent + BAND_MIN_BODY_HEIGHT
    {
        let height = dock.extent;
        mixer_area = match dock.edge {
            Edge::Top => {
                let band = Rect::new(body.x, body.y, body.width, height);
                body.y = body.y.saturating_add(height);
                band
            }
            _ => Rect::new(
                body.x,
                body.bottom().saturating_sub(height),
                body.width,
                height,
            ),
        };
        body.height = body.height.saturating_sub(height);
    }
    // A sticky log carves right after the mixer, at the same outermost
    // tier: two application-wide fixtures, neither of which is ornament
    // the way a visuals dock is, so the reference stops at this one too
    // rather than standing over it. On the same edge it stacks inside the
    // desk. Always a band, and shrunk to leave the panes their least
    // rather than dropped (`fixture_rows`).
    let mut log_area = Rect::default();
    if let Some(dock) = log
        && let Some(rows) = fixture_rows(body.height, dock.extent)
    {
        log_area = carve_band(&mut body, dock.edge.band(), rows);
    }
    // The memory breakdown last of the three, innermost: the desk and the
    // log are what a set is played and watched through, the breakdown is
    // looked at now and then, so on a shared edge it is the one nearest
    // the score and, the room running short, the first to shrink.
    let mut memory_area = Rect::default();
    if let Some(dock) = memory
        && let Some(rows) = fixture_rows(body.height, dock.extent)
    {
        memory_area = carve_band(&mut body, dock.edge.band(), rows);
    }
    // The reference stands the stage's full height, over a band, so a
    // band across the bottom never cuts it short.
    let stage = body;
    let mut viz_area = [Rect::default(); viz_panel::DOCKS];
    let viz_edge = docks.map(|dock| dock.map_or(Edge::Right, |dock| dock.edge));
    for (index, dock) in docks.iter().enumerate() {
        let Some(dock) = dock else { continue };
        if dock.edge.is_column() || body.height < dock.extent + BAND_MIN_BODY_HEIGHT {
            continue;
        }
        let height = dock.extent;
        viz_area[index] = match dock.edge {
            Edge::Top => {
                let band = Rect::new(body.x, body.y, body.width, height);
                body.y = body.y.saturating_add(height);
                band
            }
            _ => Rect::new(
                body.x,
                body.bottom().saturating_sub(height),
                body.width,
                height,
            ),
        };
        body.height = body.height.saturating_sub(height);
    }
    for (index, dock) in docks.iter().enumerate() {
        let Some(dock) = dock else { continue };
        if !dock.edge.is_column()
            || body.width < dock.extent + sidebar.map_or(0, |panel| panel.width) + least
        {
            continue;
        }
        let width = dock.extent;
        viz_area[index] = match dock.edge {
            Edge::Left => {
                let column = Rect::new(body.x, body.y, width, body.height);
                body.x = body.x.saturating_add(width);
                column
            }
            _ => Rect::new(
                body.right().saturating_sub(width),
                body.y,
                width,
                body.height,
            ),
        };
        body.width = body.width.saturating_sub(width);
    }
    let mut sidebar_area = Rect::default();
    if let Some(panel) = sidebar
        && body.width >= set_panel::SIDEBAR_MIN_WIDTH + least
    {
        let width = panel.width.min(body.width.saturating_sub(least));
        match panel.side {
            Side::Left => {
                sidebar_area = Rect::new(body.x, body.y, width, body.height);
                body.x = body.x.saturating_add(width);
            }
            Side::Right => {
                sidebar_area = Rect::new(
                    body.right().saturating_sub(width),
                    body.y,
                    width,
                    body.height,
                );
            }
        }
        body.width = body.width.saturating_sub(width);
    }

    // The reference is a column on the right. When the panes beside it
    // would be too narrow to write in, it sits over the rightmost pane
    // instead and Esc gives the pane back.
    let mut reference = Rect::default();
    let mut reference_overlays = false;
    if reference_open && body.width >= 24 {
        let want = ((u32::from(body.width) * 38 / 100) as u16)
            .clamp(36, 72)
            .min(body.width);
        reference = Rect::new(
            body.right().saturating_sub(want),
            stage.y,
            want,
            stage.height,
        );
        if body.width.saturating_sub(want) >= PANE_MIN_WIDTH_BESIDE_REFERENCE * grid.columns_kept()
        {
            body.width = body.width.saturating_sub(want);
        } else {
            reference_overlays = true;
        }
    }

    // The shared-session details column sits on the right while the active
    // scene is in a shared session. Shrinks gracefully down to its minimum
    // width before yielding to keep the score readable.
    let mut collab_area = Rect::default();
    if collab
        && !reference_overlays
        && body.width >= collab_panel::COLLAB_PANEL_MIN_WIDTH + least
        && body.height >= collab_panel::COLLAB_PANEL_HEIGHT
    {
        let width = collab_panel::COLLAB_PANEL_WIDTH.min(body.width.saturating_sub(least));
        collab_area = Rect::new(
            body.right().saturating_sub(width),
            body.y,
            width,
            body.height,
        );
        body.width = body.width.saturating_sub(width);
    }

    // The score outline stands outside the knobs: it reads the whole
    // score, not the call at the caret. It waits for room the same way.
    let mut outline_area = Rect::default();
    if outline
        && !reference_overlays
        && body.width >= outline_panel::OUTLINE_WIDTH + least
        && body.height >= outline_panel::OUTLINE_HEIGHT
    {
        let width = outline_panel::OUTLINE_WIDTH;
        outline_area = Rect::new(
            body.right().saturating_sub(width),
            body.y,
            width,
            body.height,
        );
        body.width = body.width.saturating_sub(width);
    }

    // The knobs column hugs the score, inside every other column: the
    // rails are for the call under the caret, and everything between
    // them and the score is one more thing the eye crosses. It is the
    // first thing to go when the room runs short - a rail can wait for a
    // wider terminal, the panes cannot - and a reference sitting over
    // the score hides this edge, so it waits too.
    let mut knobs_area = Rect::default();
    if knobs
        && !reference_overlays
        && body.width >= knobs_panel::KNOBS_WIDTH + least
        && body.height >= knobs_panel::KNOBS_HEIGHT
    {
        let width = knobs_panel::KNOBS_WIDTH;
        knobs_area = Rect::new(
            body.right().saturating_sub(width),
            body.y,
            width,
            body.height,
        );
        body.width = body.width.saturating_sub(width);
    }

    let laid = pane_areas(body, grid);
    let panes = laid.areas.map(|room| {
        PaneRegion::for_area(room, body, area.right(), pane_count, minimap, chrome.zen)
    });
    StudioRegions {
        menu,
        header,
        scenes,
        panes,
        pane_count,
        pane_body: body,
        hidden_panes: laid.hidden,
        sidebar: sidebar_area,
        sidebar_hidden: false,
        sidebar_side: sidebar.map_or(Side::default(), |panel| panel.side),
        viz: viz_area,
        viz_edge,
        mixer: mixer_area,
        log: log_area,
        memory: memory_area,
        reference,
        reference_overlays,
        knobs: knobs_area,
        outline: outline_area,
        collab: collab_area,
        footer,
    }
}

/// Cells the scrollbar needs a pane to keep before it takes one of them.
const SCROLLBAR_MIN_EDITOR_WIDTH: u16 = 20;

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(laid: &PaneAreas) -> Vec<Rect> {
        laid.areas
            .iter()
            .copied()
            .filter(|area| !area.is_empty())
            .collect()
    }

    #[test]
    fn panes_stand_in_two_rows_with_a_short_bottom_row_stretched() {
        let body = Rect::new(0, 0, 240, 40);
        let laid = pane_areas(body, PaneGrid::even(2));
        assert_eq!(
            shown(&laid),
            [Rect::new(0, 0, 120, 40), Rect::new(120, 0, 120, 40)],
            "two panes stand side by side"
        );
        let laid = pane_areas(body, PaneGrid::even(3));
        assert_eq!(
            shown(&laid),
            [
                Rect::new(0, 0, 120, 20),
                Rect::new(120, 0, 120, 20),
                Rect::new(0, 20, 240, 20),
            ]
        );
        let laid = pane_areas(body, PaneGrid::even(5));
        assert_eq!(
            shown(&laid),
            [
                Rect::new(0, 0, 80, 20),
                Rect::new(80, 0, 80, 20),
                Rect::new(160, 0, 80, 20),
                Rect::new(0, 20, 120, 20),
                Rect::new(120, 20, 120, 20),
            ]
        );
        let laid = pane_areas(Rect::new(0, 0, 320, 40), PaneGrid::even(8));
        assert_eq!(laid.hidden, 0);
        assert!(shown(&laid).iter().all(|area| area.width == 80));
    }

    #[test]
    fn panes_without_room_wait_off_screen_and_the_focused_page_shows() {
        let body = Rect::new(0, 0, 100, 40);
        let grid = |focused| PaneGrid {
            focused,
            ..PaneGrid::even(6)
        };
        // Two columns of 40 fit in 100, so four panes show, in pages.
        let first = pane_areas(body, grid(1));
        assert_eq!(first.hidden, 2);
        assert!((0..4).all(|pane| !first.areas[pane].is_empty()));
        let last = pane_areas(body, grid(5));
        assert!((2..6).all(|pane| !last.areas[pane].is_empty()));
        assert!(last.areas[0].is_empty() && last.areas[1].is_empty());

        // Too short for two rows: one row of what fits across.
        let flat = pane_areas(Rect::new(0, 0, 100, 8), grid(0));
        assert_eq!(shown(&flat).len(), 2);

        let zoomed = pane_areas(
            body,
            PaneGrid {
                zoomed: true,
                ..grid(3)
            },
        );
        assert_eq!(shown(&zoomed), [body]);
        assert_eq!(zoomed.areas[3], body);
        assert_eq!(zoomed.hidden, 5);
    }

    #[test]
    fn a_moved_border_changes_only_its_two_panes() {
        let body = Rect::new(0, 0, 240, 40);
        let mut grid = PaneGrid::even(4);
        assert!(grid.shares.move_column_border(0, 1, 240, 150));
        assert!(grid.shares.move_row_border(40, 30));
        let laid = pane_areas(body, grid);
        assert_eq!(laid.areas[0], Rect::new(0, 0, 150, 30));
        assert_eq!(laid.areas[1], Rect::new(150, 0, 90, 30));
        assert_eq!(laid.areas[2], Rect::new(0, 30, 120, 10));
        assert_eq!(laid.areas[3], Rect::new(120, 30, 120, 10));
        // A border stops short of closing a pane.
        grid.shares.move_column_border(0, 1, 240, 239);
        assert_eq!(pane_areas(body, grid).areas[1].width, RESIZE_MIN_COLUMNS);
    }

    #[test]
    fn shrinking_a_resized_grid_never_collapses_a_pane_to_zero() {
        let small = Rect::new(0, 0, 4 * PANE_MIN_WIDTH, 2 * PANE_MIN_HEIGHT);
        for target_row in [RESIZE_MIN_ROWS, 1000 - RESIZE_MIN_ROWS] {
            let mut grid = PaneGrid::even(8);
            assert!(grid.shares.move_row_border(1000, target_row));
            assert!(
                grid.shares
                    .move_column_border(0, 1, 2000, RESIZE_MIN_COLUMNS)
            );
            assert!(
                grid.shares
                    .move_column_border(2, 3, 2000, 2000 - RESIZE_MIN_COLUMNS)
            );
            assert!(
                grid.shares
                    .move_column_border(4, 5, 2000, RESIZE_MIN_COLUMNS)
            );
            assert!(
                grid.shares
                    .move_column_border(6, 7, 2000, 2000 - RESIZE_MIN_COLUMNS)
            );
            let laid = pane_areas(small, grid);
            assert_eq!(laid.hidden, 0);
            for (pane, area) in laid.areas.iter().copied().enumerate().take(8) {
                assert!(
                    area.width >= RESIZE_MIN_COLUMNS && area.height >= RESIZE_MIN_ROWS,
                    "pane {pane} collapsed: {area:?}"
                );
            }
            let top_width: u16 = laid.areas[..4].iter().map(|area| area.width).sum();
            let bottom_width: u16 = laid.areas[4..8].iter().map(|area| area.width).sum();
            assert_eq!(top_width, small.width);
            assert_eq!(bottom_width, small.width);
            assert_eq!(laid.areas[0].height + laid.areas[4].height, small.height);
        }

        let extreme = PaneGrid {
            shares: PaneShares::from_parts(8, &[1, 100_000, 1, 1, 100_000, 1, 1, 1], 1),
            ..PaneGrid::even(8)
        };
        let laid = pane_areas(small, extreme);
        assert_eq!(laid.hidden, 0);
        for (pane, area) in laid.areas.iter().copied().enumerate().take(8) {
            assert!(
                area.width >= RESIZE_MIN_COLUMNS && area.height >= RESIZE_MIN_ROWS,
                "pane {pane} collapsed under extreme weights: {area:?}"
            );
        }
        assert_eq!(
            laid.areas[..4].iter().map(|area| area.width).sum::<u16>(),
            small.width
        );
        assert_eq!(
            laid.areas[4..8].iter().map(|area| area.width).sum::<u16>(),
            small.width
        );
    }

    #[test]
    fn a_border_returns_to_its_column_after_opposite_steps() {
        let mut grid = PaneGrid::even(2);
        let body = Rect::new(0, 0, 156, 40);
        for width in [74, 78, 82, 78] {
            grid.shares.move_column_border(0, 1, body.width, width);
            assert_eq!(pane_areas(body, grid).areas[0].width, width);
        }
    }

    #[test]
    fn move_column_border_keeps_both_weights_within_u32_when_sum_exceeds_u32_max() {
        let initial = u32::MAX - 10;
        let expected_total = u64::from(initial) * 2;
        let mut shares = PaneShares::from_parts(2, &[initial, initial], EVEN_TOP);

        assert!(shares.move_column_border(0, 1, 200, RESIZE_MIN_COLUMNS));
        assert_eq!(
            u64::from(shares.widths(2)[0]) + u64::from(shares.widths(2)[1]),
            expected_total
        );
        assert_eq!(shares.widths(2)[1], u32::MAX);

        assert!(shares.move_column_border(0, 1, 200, 200 - RESIZE_MIN_COLUMNS));
        assert_eq!(
            u64::from(shares.widths(2)[0]) + u64::from(shares.widths(2)[1]),
            expected_total
        );
        assert_eq!(shares.widths(2)[0], u32::MAX);
    }
}
