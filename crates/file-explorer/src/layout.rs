//! Single-source-of-truth responsive layout and mouse hit-test map.
//!
//! Both [`crate::render`] and [`crate::state::ExplorerState`] call [`compute`]
//! so visual positions, hover highlights, OSC 22 pointer shapes, and mouse clicks
//! never drift apart.

use ratatui::layout::Rect;
use unicode_width::UnicodeWidthStr;

use crate::config::SortColumn;
use crate::input::ExplorerPointerShape;
use crate::state::{ExplorerState, SubDialog};

/// Responsive layout tier based on the modal's inner width.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LayoutTier {
    /// `>= 100` cols: Sidebar + File List + Preview side-by-side.
    Wide,
    /// `72..100` cols: File List + Preview (Sidebar toggleable via `b` / chip).
    Medium,
    /// `< 72` cols: File List alone (Sidebar & Preview toggleable via `b` / `p` / chips).
    Narrow,
}

/// Every interactive mouse hit target inside or outside the explorer modal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HitTarget {
    /// Dimmed area outside the modal frame (click-down here closes modal).
    Backdrop,
    /// Top-right `[ ? ]` keyboard shortcuts button.
    HelpButton,
    /// Top-right `[ × ]` dismiss button.
    CloseButton,
    /// History Back `[←]`.
    NavBack,
    /// History Forward `[→]`.
    NavForward,
    /// Parent directory `[↑]`.
    NavUp,
    /// Clickable breadcrumb ancestor segment (`0..breadcrumbs.len()`).
    BreadcrumbSegment(usize),
    /// Empty space on the path bar — clicking switches to editable Path Bar (`Ctrl+L`).
    PathBarInput,
    /// Filter / search text box (`/` or `Ctrl+F`).
    SearchInput,
    /// Clear `[×]` button inside the search box.
    SearchClear,
    /// Filter type pill (toggles Dim/Hide or Show All when unlocked).
    FilterBadge,
    /// Toggle dotfiles `[.]`.
    ToggleHidden,
    /// Toggle sidebar visibility `[Sidebar]`.
    ToggleSidebar,
    /// Toggle preview visibility `[Preview]`.
    TogglePreview,
    /// Sidebar place row (index into visible sidebar rows, `place_idx`).
    SidebarRow(usize),
    /// File-list column header for sorting.
    SortHeader(SortColumn),
    /// File-list row (index into `state.visible_rows()`).
    FileListRow(usize),
    /// File-list vertical scrollbar track/thumb.
    FileListScrollbar,
    /// Clickable scene / sample row inside the preview pane (`0..doc.items.len()`).
    PreviewItemRow(usize),
    /// Manual audio audition `[ ▶ Play (Space) ]` / `[ ■ Stop (Space) ]` button.
    PreviewAudioToggle,
    /// Scrollable preview body area.
    PreviewBody,
    /// Save As filename text box.
    SaveFilenameInput,
    /// Save As extension picker button.
    SaveExtensionPicker,
    /// Save As extension dropdown option (`0..extensions.len()`).
    SaveExtensionOption(usize),
    /// `[ + New Folder ]` button.
    NewFolderButton,
    /// Inline New Folder name input.
    NewFolderInput,
    /// Inline New Folder `[ Create ]` / `[ Cancel ]` buttons.
    NewFolderConfirm,
    NewFolderCancel,
    /// Inline Overwrite Confirmation `[ Cancel ]` / `[ Replace ]` buttons.
    OverwriteCancel,
    OverwriteConfirm,
    /// Footer `[ Cancel ]` button.
    CancelButton,
    /// Optional secondary action button (e.g. `[ Import Folder "909" ]` beside `[ Import File ]`).
    SecondaryActionButton,
    /// Primary CTA button (e.g. `[ Open Set "club-night" ]`, `[ Import File ]`, `[ Save ]`).
    PrimaryActionButton,
    /// Empty-state inline action buttons.
    EmptyClearFilter,
    EmptyShowAll,
    EmptyGoUp,
    EmptyGoBack,
    /// Inline Keyboard Shortcuts Help `[ Close ]` button.
    HelpClose,
    /// Non-button surface inside an open inline sub-dialog or dropdown (blocks click-through).
    SubDialogBody,
}

impl HitTarget {
    pub fn pointer_shape(self, enabled: bool) -> ExplorerPointerShape {
        if !enabled {
            return ExplorerPointerShape::Default;
        }
        match self {
            Self::Backdrop | Self::PreviewBody | Self::SubDialogBody => {
                ExplorerPointerShape::Default
            }
            Self::PathBarInput
            | Self::SearchInput
            | Self::SaveFilenameInput
            | Self::NewFolderInput => ExplorerPointerShape::Text,
            _ => ExplorerPointerShape::Pointer,
        }
    }
}

/// Clickable rectangular hit region paired with its target.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HitRegion {
    pub rect: Rect,
    pub target: HitTarget,
}

/// Computed breadcrumb segment for rendering and hit-testing.
#[derive(Clone, Debug)]
pub struct BreadcrumbPart {
    pub label: String,
    pub path_index: usize,
    pub rect: Rect,
    pub is_leaf: bool,
}

/// Complete computed geometry for one frame of the File Explorer modal.
#[derive(Clone, Debug)]
pub struct ExplorerLayout {
    pub frame: Rect,
    pub modal: Rect,
    pub tier: LayoutTier,
    pub title_bar: Rect,
    pub nav_bar: Rect,
    pub body: Rect,
    pub sidebar: Option<Rect>,
    pub sidebar_list: Option<Rect>,
    pub list_pane: Rect,
    pub list_header: Rect,
    pub list_rows: Rect,
    pub list_scrollbar: Option<Rect>,
    pub preview_pane: Option<Rect>,
    pub preview_header: Option<Rect>,
    pub preview_items: Option<Rect>,
    pub preview_audio_btn: Option<Rect>,
    pub preview_body: Option<Rect>,
    pub save_bar: Option<Rect>,
    pub save_input: Option<Rect>,
    pub save_ext_btn: Option<Rect>,
    pub save_mkdir_btn: Option<Rect>,
    pub footer: Rect,
    pub alert_bar: Option<Rect>,
    pub sub_dialog_rect: Option<Rect>,
    pub ext_dropdown_rect: Option<Rect>,
    pub breadcrumbs: Vec<BreadcrumbPart>,
    pub path_bar_rect: Rect,
    pub search_box_rect: Rect,
    pub hits: Vec<HitRegion>,
    /// Overlay hits checked FIRST (extension dropdown, overwrite confirm, new folder).
    pub overlay_hits: Vec<HitRegion>,
}

impl ExplorerLayout {
    /// Resolve the topmost [`HitTarget`] at terminal coordinate `(x, y)`.
    pub fn hit_test(&self, x: u16, y: u16) -> HitTarget {
        for region in self.overlay_hits.iter().rev() {
            if rect_contains(region.rect, x, y) {
                return region.target;
            }
        }
        // When an inline sub-dialog or extension dropdown is open, block all hover,
        // cursor-shape, and click-through to targets underneath it.
        if let Some(sub_rect) = self.sub_dialog_rect.or(self.ext_dropdown_rect) {
            return if rect_contains(sub_rect, x, y) {
                HitTarget::SubDialogBody
            } else {
                HitTarget::Backdrop
            };
        }
        if !rect_contains(self.modal, x, y) {
            return HitTarget::Backdrop;
        }
        for region in self.hits.iter().rev() {
            if rect_contains(region.rect, x, y) {
                return region.target;
            }
        }
        // Inside modal chrome (border/blank space): treat as non-dismissing preview/chrome area.
        HitTarget::PreviewBody
    }

    pub fn is_over_sidebar(&self, x: u16, y: u16) -> bool {
        self.sidebar.is_some_and(|r| rect_contains(r, x, y))
    }

    pub fn is_over_list(&self, x: u16, y: u16) -> bool {
        rect_contains(self.list_pane, x, y)
    }

    pub fn is_over_preview(&self, x: u16, y: u16) -> bool {
        self.preview_pane.is_some_and(|r| rect_contains(r, x, y))
    }
}

pub fn rect_contains(r: Rect, x: u16, y: u16) -> bool {
    r.width > 0 && r.height > 0 && x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

/// Compute the full centered modal geometry and hit map for `frame` and `state`.
pub fn compute(frame: Rect, state: &ExplorerState) -> ExplorerLayout {
    let modal = centered_modal_rect(frame);
    let inner = Rect::new(
        modal.x.saturating_add(1),
        modal.y.saturating_add(1),
        modal.width.saturating_sub(2),
        modal.height.saturating_sub(2),
    );

    let tier = if modal.width >= 100 {
        LayoutTier::Wide
    } else if modal.width >= 72 {
        LayoutTier::Medium
    } else {
        LayoutTier::Narrow
    };

    let mut hits = Vec::with_capacity(64);
    let mut overlay_hits = Vec::with_capacity(16);

    // Top border doubles as title bar + `[ ? ]` help + `[ × ]` close button.
    let title_bar = Rect::new(modal.x, modal.y, modal.width, 1);
    if modal.width >= 10 {
        let close_w = 5u16;
        let close_x = modal.x + modal.width.saturating_sub(close_w + 1);
        hits.push(HitRegion {
            rect: Rect::new(close_x, modal.y, close_w, 1),
            target: HitTarget::CloseButton,
        });
        if modal.width >= 26 {
            let help_w = 5u16;
            let help_x = close_x.saturating_sub(help_w + 1);
            hits.push(HitRegion {
                rect: Rect::new(help_x, modal.y, help_w, 1),
                target: HitTarget::HelpButton,
            });
        }
    }

    // Reserve rows inside `inner`:
    //   row 0: nav bar (<- -> ^ breadcrumbs / path bar | search | filter chips)
    //   row 1: horizontal divider
    //   middle: body panes
    //   bottom: [alert_bar?], [save_bar?], divider, footer bar (1 row)
    let nav_bar = Rect::new(inner.x, inner.y, inner.width, u16::from(inner.height >= 1));
    let has_save_bar = state.mode().is_save_as();
    let has_alert = state.error_message().is_some();

    let footer_rows = 1u16;
    let save_rows = u16::from(has_save_bar);
    let alert_rows = u16::from(has_alert);
    let chrome_top = if inner.height >= 4 { 2u16 } else { 1u16 };
    let chrome_bottom = footer_rows + save_rows + alert_rows + u16::from(inner.height >= 6);

    let body_y = inner.y.saturating_add(chrome_top);
    let body_h = inner.height.saturating_sub(chrome_top + chrome_bottom);
    let body = Rect::new(inner.x, body_y, inner.width, body_h);

    let mut cur_bottom_y = inner.y + inner.height;
    cur_bottom_y = cur_bottom_y.saturating_sub(footer_rows);
    let footer = Rect::new(inner.x, cur_bottom_y, inner.width, footer_rows);

    let save_bar = if has_save_bar && cur_bottom_y > body_y + body_h {
        cur_bottom_y = cur_bottom_y.saturating_sub(save_rows);
        Some(Rect::new(inner.x, cur_bottom_y, inner.width, 1))
    } else {
        None
    };

    let alert_bar = if has_alert && cur_bottom_y > body_y + body_h {
        cur_bottom_y = cur_bottom_y.saturating_sub(alert_rows);
        Some(Rect::new(inner.x, cur_bottom_y, inner.width, 1))
    } else {
        None
    };

    // --- Nav bar layout: `[←][→][↑]` + Path/Breadcrumbs + Search + Chips ---
    let mut nx = nav_bar.x;
    let ny = nav_bar.y;
    let nav_end = nav_bar.x + nav_bar.width;

    if nav_bar.width >= 15 {
        for (w, target) in [
            (3u16, HitTarget::NavBack),
            (3u16, HitTarget::NavForward),
            (3u16, HitTarget::NavUp),
        ] {
            hits.push(HitRegion {
                rect: Rect::new(nx, ny, w, 1),
                target,
            });
            nx = nx.saturating_add(w + 1);
        }
    }

    // Right-anchored chips on nav bar: [Hidden] [Filter] [Sidebar/Preview toggles on Med/Narrow]
    let mut right_x = nav_end;
    let mut push_right_chip = |width: u16, target: HitTarget| {
        if right_x.saturating_sub(nx) >= width + 10 {
            right_x = right_x.saturating_sub(width);
            hits.push(HitRegion {
                rect: Rect::new(right_x, ny, width, 1),
                target,
            });
            right_x = right_x.saturating_sub(1);
        }
    };

    if matches!(tier, LayoutTier::Medium | LayoutTier::Narrow) {
        push_right_chip(5, HitTarget::ToggleSidebar);
    }
    if matches!(tier, LayoutTier::Narrow) {
        push_right_chip(5, HitTarget::TogglePreview);
    }
    push_right_chip(3, HitTarget::ToggleHidden);

    let filter_label = state.filter_chip_label();
    let filter_w = (filter_label.width() as u16 + 2).clamp(6, 22);
    push_right_chip(filter_w, HitTarget::FilterBadge);

    // Search box right of path bar
    let avail_mid = right_x.saturating_sub(nx);
    let search_w = if avail_mid >= 42 {
        22u16
    } else if avail_mid >= 28 {
        14u16
    } else {
        0u16
    };
    let search_box_rect = if search_w > 0 {
        right_x = right_x.saturating_sub(search_w);
        let r = Rect::new(right_x, ny, search_w, 1);
        if !state.filter_query().is_empty() && search_w >= 6 {
            hits.push(HitRegion {
                rect: Rect::new(r.x, r.y, r.width - 2, 1),
                target: HitTarget::SearchInput,
            });
            hits.push(HitRegion {
                rect: Rect::new(r.x + r.width - 2, r.y, 2, 1),
                target: HitTarget::SearchClear,
            });
        } else {
            hits.push(HitRegion {
                rect: r,
                target: HitTarget::SearchInput,
            });
        }
        right_x = right_x.saturating_sub(1);
        r
    } else {
        Rect::new(right_x, ny, 0, 0)
    };

    let path_bar_rect = Rect::new(nx, ny, right_x.saturating_sub(nx), 1);
    hits.push(HitRegion {
        rect: path_bar_rect,
        target: HitTarget::PathBarInput,
    });

    // Compute clickable breadcrumb segments inside `path_bar_rect` when not editing PathBar.
    let mut breadcrumbs = Vec::new();
    if !state.is_editing_path() && path_bar_rect.width >= 4 {
        let segs = state.breadcrumb_segments();
        // Pack from right (leaf) to left so the deepest directories always stay visible.
        let max_w = path_bar_rect.width as usize;
        let mut chosen: Vec<(usize, String, bool)> = Vec::new();
        let mut used = 0usize;
        for (rev_i, (idx, label)) in segs.iter().enumerate().rev() {
            let is_leaf = rev_i == 0;
            let sep_w = if chosen.is_empty() { 0 } else { 3 }; // " › "
            let lbl_w = label.width().max(1);
            if used + sep_w + lbl_w <= max_w || chosen.is_empty() {
                used += sep_w + lbl_w;
                chosen.push((*idx, label.clone(), is_leaf));
            } else {
                break;
            }
        }
        chosen.reverse();
        let mut bx = path_bar_rect.x;
        if chosen.len() < segs.len() && bx + 4 < path_bar_rect.x + path_bar_rect.width {
            bx = bx.saturating_add(4); // room for "… › "
        }
        for (i, (path_index, label, is_leaf)) in chosen.into_iter().enumerate() {
            if i > 0 {
                bx = bx.saturating_add(3);
            }
            let rem = (path_bar_rect.x + path_bar_rect.width).saturating_sub(bx);
            if rem == 0 {
                break;
            }
            let w = (label.width() as u16).min(rem);
            let r = Rect::new(bx, ny, w, 1);
            hits.push(HitRegion {
                rect: r,
                target: HitTarget::BreadcrumbSegment(path_index),
            });
            breadcrumbs.push(BreadcrumbPart {
                label,
                path_index,
                rect: r,
                is_leaf,
            });
            bx = bx.saturating_add(w);
        }
    }

    // --- Body Panes (Wide / Medium / Narrow) ---
    let show_sidebar = match tier {
        LayoutTier::Wide => state.sidebar_visible(),
        LayoutTier::Medium => state.sidebar_drawer_open(),
        LayoutTier::Narrow => state.sidebar_drawer_open(),
    };
    let show_preview = match tier {
        LayoutTier::Wide => state.preview_visible(),
        LayoutTier::Medium => !show_sidebar && state.preview_visible(),
        LayoutTier::Narrow => !show_sidebar && state.preview_drawer_open(),
    };

    let (sidebar, list_pane, preview_pane) = if body.width == 0 || body.height == 0 {
        (None, body, None)
    } else if show_sidebar && show_preview {
        let sb_w = ((body.width as u32 * 20) / 100).clamp(18, 26) as u16;
        let rem = body.width.saturating_sub(sb_w + 2); // two 1-col vertical dividers
        let list_w = (rem / 2).max(24).min(rem);
        let prev_w = rem.saturating_sub(list_w);
        (
            Some(Rect::new(body.x, body.y, sb_w, body.height)),
            Rect::new(body.x + sb_w + 1, body.y, list_w, body.height),
            Some(Rect::new(
                body.x + sb_w + 1 + list_w + 1,
                body.y,
                prev_w,
                body.height,
            )),
        )
    } else if show_sidebar {
        let sb_w = if matches!(tier, LayoutTier::Narrow) {
            body.width.min(26)
        } else {
            ((body.width as u32 * 24) / 100).clamp(18, 24) as u16
        };
        let list_x = body.x + sb_w + 1;
        let list_w = body.width.saturating_sub(sb_w + 1);
        (
            Some(Rect::new(body.x, body.y, sb_w, body.height)),
            Rect::new(list_x, body.y, list_w, body.height),
            None,
        )
    } else if show_preview {
        if matches!(tier, LayoutTier::Narrow) {
            (None, Rect::new(body.x, body.y, 0, 0), Some(body))
        } else {
            let list_w = ((body.width as u32 * 55) / 100).max(28) as u16;
            let list_w = list_w.min(body.width.saturating_sub(2));
            let prev_w = body.width.saturating_sub(list_w + 1);
            (
                None,
                Rect::new(body.x, body.y, list_w, body.height),
                Some(Rect::new(body.x + list_w + 1, body.y, prev_w, body.height)),
            )
        }
    } else {
        (None, body, None)
    };

    // Sidebar row hit targets
    let sidebar_list = sidebar.map(|sb| {
        let list_rect = Rect::new(sb.x, sb.y + 1, sb.width, sb.height.saturating_sub(1));
        for (row_offset, maybe_place_idx) in state
            .visible_sidebar_place_indices(list_rect.height as usize)
            .into_iter()
            .enumerate()
        {
            if let Some(place_idx) = maybe_place_idx {
                hits.push(HitRegion {
                    rect: Rect::new(
                        list_rect.x,
                        list_rect.y + row_offset as u16,
                        list_rect.width,
                        1,
                    ),
                    target: HitTarget::SidebarRow(place_idx),
                });
            }
        }
        list_rect
    });

    // Center List pane header, sort column hits, rows, scrollbar, or empty-state buttons
    let list_header = Rect::new(
        list_pane.x,
        list_pane.y,
        list_pane.width,
        u16::from(list_pane.height >= 1 && list_pane.width > 0),
    );
    let list_rows_h = list_pane.height.saturating_sub(1);
    let needs_scrollbar = state.visible_row_count() > list_rows_h as usize && list_pane.width >= 12;
    let rows_w = list_pane.width.saturating_sub(u16::from(needs_scrollbar));
    let list_rows = Rect::new(list_pane.x, list_pane.y + 1, rows_w, list_rows_h);
    let list_scrollbar = if needs_scrollbar && list_rows_h > 0 {
        let r = Rect::new(list_pane.x + rows_w, list_pane.y + 1, 1, list_rows_h);
        hits.push(HitRegion {
            rect: r,
            target: HitTarget::FileListScrollbar,
        });
        Some(r)
    } else {
        None
    };

    if list_header.width >= 12 && list_header.height == 1 {
        let size_w = if list_header.width >= 38 { 8u16 } else { 0 };
        let type_w = if list_header.width >= 48 { 8u16 } else { 0 };
        let name_w = rows_w.saturating_sub(size_w + type_w);
        hits.push(HitRegion {
            rect: Rect::new(list_header.x, list_header.y, name_w, 1),
            target: HitTarget::SortHeader(SortColumn::Name),
        });
        let mut cx = list_header.x + name_w;
        if type_w > 0 {
            hits.push(HitRegion {
                rect: Rect::new(cx, list_header.y, type_w, 1),
                target: HitTarget::SortHeader(SortColumn::Type),
            });
            cx += type_w;
        }
        if size_w > 0 {
            hits.push(HitRegion {
                rect: Rect::new(cx, list_header.y, size_w, 1),
                target: HitTarget::SortHeader(SortColumn::Size),
            });
        }
    }

    let row_count = state.visible_row_count();
    let scroll = state.list_scroll();
    for vis in 0..list_rows.height as usize {
        let idx = scroll + vis;
        if idx >= row_count {
            break;
        }
        hits.push(HitRegion {
            rect: Rect::new(list_rows.x, list_rows.y + vis as u16, list_rows.width, 1),
            target: HitTarget::FileListRow(idx),
        });
    }

    // Empty or error state inline action buttons inside `list_rows`
    if row_count == 0 && list_rows.height >= 4 && list_rows.width >= 24 {
        let btn_y = list_rows.y + (list_rows.height / 2).min(list_rows.height.saturating_sub(1));
        let mut bx = list_rows.x + 2;
        if state.dir_error().is_some() {
            if state.can_go_back() {
                hits.push(HitRegion {
                    rect: Rect::new(bx, btn_y, 13, 1),
                    target: HitTarget::EmptyGoBack,
                });
                bx += 15;
            }
            hits.push(HitRegion {
                rect: Rect::new(bx, btn_y, 11, 1),
                target: HitTarget::EmptyGoUp,
            });
        } else if !state.filter_query().is_empty() {
            hits.push(HitRegion {
                rect: Rect::new(bx, btn_y, 16, 1),
                target: HitTarget::EmptyClearFilter,
            });
        } else if state.hidden_by_filter_count() > 0 && !state.filter_locked() {
            hits.push(HitRegion {
                rect: Rect::new(bx, btn_y, 18, 1),
                target: HitTarget::EmptyShowAll,
            });
        } else {
            hits.push(HitRegion {
                rect: Rect::new(bx, btn_y, 11, 1),
                target: HitTarget::EmptyGoUp,
            });
        }
    }

    // --- Right Preview Pane sub-regions ---
    let mut preview_header = None;
    let mut preview_items = None;
    let mut preview_audio_btn = None;
    let mut preview_body = None;

    if let Some(pp) = preview_pane
        && pp.width >= 8
        && pp.height >= 3
    {
        let doc = state.preview_doc();
        let mut py = pp.y;
        let pend = pp.y + pp.height;

        // Pane title row
        preview_header = Some(Rect::new(pp.x, py, pp.width, 1));
        py += 1;

        // Metadata summary rows (title + badges + metadata)
        let meta_rows = 2u16 + (doc.metadata.len().min(3) as u16);
        py = (py + meta_rows).min(pend);

        // Optional manual audio audition button row (`[ ▶ Play (Space) ]` = 18 display cols)
        if doc.audio_action.is_some() && py < pend {
            let btn_w = 18u16.min(pp.width.saturating_sub(2));
            let btn = Rect::new(pp.x + 1, py, btn_w, 1);
            hits.push(HitRegion {
                rect: btn,
                target: HitTarget::PreviewAudioToggle,
            });
            preview_audio_btn = Some(btn);
            py += 1;
        }

        // Optional waveform strip (2 rows)
        if doc.waveform.is_some() && py + 2 <= pend {
            py += 2;
        }

        // Optional selectable sub-items list (Set scenes or Sample folder items)
        if !doc.items.is_empty() && py + 2 <= pend {
            let header_h = u16::from(doc.items_header.is_some());
            py += header_h;
            let max_items = ((pend - py) / 2).clamp(2, 6) as usize;
            let shown = doc.items.len().min(max_items);
            let items_rect = Rect::new(pp.x, py, pp.width, shown as u16);
            let start = state.preview_items_scroll();
            for row in 0..shown {
                let idx = start + row;
                if idx < doc.items.len() {
                    hits.push(HitRegion {
                        rect: Rect::new(pp.x, py + row as u16, pp.width, 1),
                        target: HitTarget::PreviewItemRow(idx),
                    });
                }
            }
            preview_items = Some(items_rect);
            py += shown as u16;
            if py < pend {
                py += 1; // divider before body
            }
        }

        if py < pend {
            let body_r = Rect::new(pp.x, py, pp.width, pend - py);
            hits.push(HitRegion {
                rect: body_r,
                target: HitTarget::PreviewBody,
            });
            preview_body = Some(body_r);
        }
    }

    // --- Save As Bar ---
    let mut save_input = None;
    let mut save_ext_btn = None;
    let mut save_mkdir_btn = None;

    if let Some(sb) = save_bar
        && sb.width >= 20
    {
        let label_w = 11u16; // " File name: "
        let mkdir_w = 14u16; // "[ + New Dir ]"
        let ext_w = if state.save_extensions().len() > 1 {
            14u16
        } else {
            0
        };
        let mut rx = sb.x + sb.width;
        if rx > sb.x + label_w + mkdir_w + 8 {
            rx -= mkdir_w;
            let r = Rect::new(rx, sb.y, mkdir_w, 1);
            hits.push(HitRegion {
                rect: r,
                target: HitTarget::NewFolderButton,
            });
            save_mkdir_btn = Some(r);
            rx = rx.saturating_sub(1);
        }
        if ext_w > 0 && rx > sb.x + label_w + ext_w + 8 {
            rx -= ext_w;
            let r = Rect::new(rx, sb.y, ext_w, 1);
            hits.push(HitRegion {
                rect: r,
                target: HitTarget::SaveExtensionPicker,
            });
            save_ext_btn = Some(r);
            rx = rx.saturating_sub(1);
        }
        let inp_x = sb.x + label_w;
        let inp_w = rx.saturating_sub(inp_x);
        if inp_w >= 4 {
            let r = Rect::new(inp_x, sb.y, inp_w, 1);
            hits.push(HitRegion {
                rect: r,
                target: HitTarget::SaveFilenameInput,
            });
            save_input = Some(r);
        }
    }

    // --- Footer CTA Buttons (right-aligned) ---
    let mut fx = footer.x + footer.width;
    let fy = footer.y;

    let primary_label = state.primary_button_label();
    let primary_w = (primary_label.width() as u16 + 4).min(footer.width.saturating_sub(2));
    if primary_w > 0 && fx >= footer.x + primary_w {
        fx -= primary_w;
        hits.push(HitRegion {
            rect: Rect::new(fx, fy, primary_w, 1),
            target: HitTarget::PrimaryActionButton,
        });
        fx = fx.saturating_sub(1);
    }

    if let Some(sec_label) = state.secondary_button_label() {
        let sec_w = sec_label.width() as u16 + 4;
        if fx >= footer.x + sec_w + 12 {
            fx -= sec_w;
            hits.push(HitRegion {
                rect: Rect::new(fx, fy, sec_w, 1),
                target: HitTarget::SecondaryActionButton,
            });
            fx = fx.saturating_sub(1);
        }
    }

    let cancel_w = 10u16; // "[ Cancel ]"
    if fx >= footer.x + cancel_w {
        fx -= cancel_w;
        hits.push(HitRegion {
            rect: Rect::new(fx, fy, cancel_w, 1),
            target: HitTarget::CancelButton,
        });
    }

    // --- Overlays: Save As extension dropdown, Overwrite Confirm, New Folder ---
    let mut ext_dropdown_rect = None;
    let mut sub_dialog_rect = None;

    match state.sub_dialog() {
        SubDialog::ExtensionDropdown => {
            if let Some(btn) = save_ext_btn {
                let count = state.save_extensions().len() as u16;
                if count > 0 {
                    let h = (count + 2).min(modal.height.saturating_sub(4));
                    let w = btn.width.max(22).min(modal.width.saturating_sub(2));
                    let x = btn.x.min(modal.x + modal.width.saturating_sub(w + 1));
                    let y = btn.y.saturating_sub(h);
                    let drop = Rect::new(x, y, w, h);
                    ext_dropdown_rect = Some(drop);
                    for i in 0..count.min(h.saturating_sub(2)) {
                        overlay_hits.push(HitRegion {
                            rect: Rect::new(
                                drop.x + 1,
                                drop.y + 1 + i,
                                drop.width.saturating_sub(2),
                                1,
                            ),
                            target: HitTarget::SaveExtensionOption(i as usize),
                        });
                    }
                }
            }
        }
        SubDialog::OverwriteConfirm { .. } => {
            let w = 52u16.min(modal.width.saturating_sub(4)).max(26);
            let h = 6u16.min(modal.height.saturating_sub(2)).max(4);
            let x = modal.x + (modal.width.saturating_sub(w)) / 2;
            let y = modal.y + (modal.height.saturating_sub(h)) / 2;
            let r = Rect::new(x, y, w, h);
            sub_dialog_rect = Some(r);
            let btn_y = r.y + r.height.saturating_sub(2);
            let rep_w = 11u16; // "[ Replace ]"
            let can_w = 10u16; // "[ Cancel ]"
            let rep_x = r.x + r.width.saturating_sub(rep_w + 2);
            let can_x = rep_x.saturating_sub(can_w + 2);
            overlay_hits.push(HitRegion {
                rect: Rect::new(can_x, btn_y, can_w, 1),
                target: HitTarget::OverwriteCancel,
            });
            overlay_hits.push(HitRegion {
                rect: Rect::new(rep_x, btn_y, rep_w, 1),
                target: HitTarget::OverwriteConfirm,
            });
        }
        SubDialog::NewFolder => {
            let w = 48u16.min(modal.width.saturating_sub(4)).max(26);
            let h = 6u16.min(modal.height.saturating_sub(2)).max(4);
            let x = modal.x + (modal.width.saturating_sub(w)) / 2;
            let y = modal.y + (modal.height.saturating_sub(h)) / 2;
            let r = Rect::new(x, y, w, h);
            sub_dialog_rect = Some(r);
            overlay_hits.push(HitRegion {
                rect: Rect::new(r.x + 2, r.y + 2, r.width.saturating_sub(4), 1),
                target: HitTarget::NewFolderInput,
            });
            let btn_y = r.y + r.height.saturating_sub(2);
            let ok_w = 10u16; // "[ Create ]"
            let can_w = 10u16;
            let ok_x = r.x + r.width.saturating_sub(ok_w + 2);
            let can_x = ok_x.saturating_sub(can_w + 2);
            overlay_hits.push(HitRegion {
                rect: Rect::new(can_x, btn_y, can_w, 1),
                target: HitTarget::NewFolderCancel,
            });
            overlay_hits.push(HitRegion {
                rect: Rect::new(ok_x, btn_y, ok_w, 1),
                target: HitTarget::NewFolderConfirm,
            });
        }
        SubDialog::Help => {
            let w = 68u16.min(modal.width.saturating_sub(4)).max(28);
            let h = 18u16.min(modal.height.saturating_sub(2)).max(8);
            let x = modal.x + (modal.width.saturating_sub(w)) / 2;
            let y = modal.y + (modal.height.saturating_sub(h)) / 2;
            let r = Rect::new(x, y, w, h);
            sub_dialog_rect = Some(r);
            let close_w = 9u16; // "[ Close ]"
            let btn_y = r.y + r.height.saturating_sub(2);
            let btn_x = r.x + r.width.saturating_sub(close_w + 2);
            overlay_hits.push(HitRegion {
                rect: Rect::new(btn_x, btn_y, close_w, 1),
                target: HitTarget::HelpClose,
            });
        }
        SubDialog::None => {}
    }

    ExplorerLayout {
        frame,
        modal,
        tier,
        title_bar,
        nav_bar,
        body,
        sidebar,
        sidebar_list,
        list_pane,
        list_header,
        list_rows,
        list_scrollbar,
        preview_pane,
        preview_header,
        preview_items,
        preview_audio_btn,
        preview_body,
        save_bar,
        save_input,
        save_ext_btn,
        save_mkdir_btn,
        footer,
        alert_bar,
        sub_dialog_rect,
        ext_dropdown_rect,
        breadcrumbs,
        path_bar_rect,
        search_box_rect,
        hits,
        overlay_hits,
    }
}

/// Centered modal geometry (~90% width × ~86% height, clamped cleanly for small & ultrawide screens).
pub fn centered_modal_rect(frame: Rect) -> Rect {
    if frame.width < 20 || frame.height < 8 {
        return frame;
    }
    let w = ((frame.width as u32 * 90) / 100)
        .clamp(60.min(frame.width as u32), 156)
        .min(frame.width as u32) as u16;
    let h = ((frame.height as u32 * 86) / 100)
        .clamp(16.min(frame.height as u32), 44)
        .min(frame.height as u32) as u16;
    let x = frame.x + (frame.width.saturating_sub(w)) / 2;
    let y = frame.y + (frame.height.saturating_sub(h)) / 2;
    Rect::new(x, y, w, h)
}
