//! Ratatui renderer for the centered modal File Explorer with dimmed backdrop,
//! theme-adaptive item badges, hover highlights, waveforms, and sub-dialogs.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::config::{ExplorerItemKind, ExplorerPalette};
use crate::layout::{self, ExplorerLayout, HitTarget};
use crate::preview::BadgeTone;
use crate::preview::builtins::format_bytes;
use crate::state::{ExplorerFocus, ExplorerState, Pane, SubDialog, TextField};
use crate::text_input::TextInput;

const WAVE_BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// Render the centered File Explorer modal (including dimmed backdrop) into `buf`.
///
/// Returns `(modal_rect, optional_cursor_position)` so the host can place the
/// terminal hardware caret inside active text fields and exclude Kitty/Hydra
/// graphics from drawing over `modal_rect`.
pub fn render(
    state: &mut ExplorerState,
    frame: Rect,
    buf: &mut Buffer,
) -> (Rect, Option<(u16, u16)>) {
    let layout = layout::compute(frame, state);
    state.ensure_list_selection_visible(layout.list_rows.height as usize);
    if let Some(sb_list) = layout.sidebar_list {
        state.ensure_sidebar_selection_visible(sb_list.height as usize);
    }
    // Recompute once if scroll shifted list or sidebar rows.
    let layout = layout::compute(frame, state);
    let p = *state.palette();

    // 1. Dim everything outside the modal so exclusive focus is visually unmistakable.
    dim_backdrop(frame, layout.modal, &p, buf);

    // 2. Paint opaque modal fill + outer active accent rounded border + title + `[ × ]`.
    fill_rect(layout.modal, Style::default().fg(p.text).bg(p.list_bg), buf);
    draw_modal_frame(&layout, state, &p, buf);

    // 3. Top nav bar (`[←] [→] [↑]`, breadcrumbs / editable PathBar, Search, chips).
    let mut cursor = draw_nav_bar(&layout, state, &p, buf);

    // Horizontal divider below nav bar
    if layout.body.y > layout.nav_bar.y + 1 {
        draw_hline(
            layout.nav_bar.x,
            layout.nav_bar.y + 1,
            layout.nav_bar.width,
            p.pane_divider,
            p.list_bg,
            buf,
        );
    }

    // 4. Body panes (Sidebar | List | Preview) with vertical dividers.
    if let Some(sb) = layout.sidebar {
        draw_sidebar(&layout, sb, state, &p, buf);
        if sb.x + sb.width < layout.list_pane.x {
            let div_x = sb.x + sb.width;
            let focused = matches!(
                state.focus(),
                ExplorerFocus::Navigation(Pane::Sidebar | Pane::List)
            );
            draw_vline(
                div_x,
                layout.body.y,
                layout.body.height,
                if focused {
                    p.focused_divider
                } else {
                    p.pane_divider
                },
                p.list_bg,
                buf,
            );
        }
    }

    if layout.list_pane.width > 0 && layout.list_pane.height > 0 {
        draw_file_list(&layout, state, &p, buf);
    }

    if let Some(pp) = layout.preview_pane {
        if pp.x > layout.list_pane.x + layout.list_pane.width {
            let div_x = pp.x - 1;
            let focused = matches!(
                state.focus(),
                ExplorerFocus::Navigation(Pane::List | Pane::Preview)
            );
            draw_vline(
                div_x,
                layout.body.y,
                layout.body.height,
                if focused {
                    p.focused_divider
                } else {
                    p.pane_divider
                },
                p.list_bg,
                buf,
            );
        }
        draw_preview_pane(&layout, pp, state, &p, buf);
    }

    // 5. Optional inline error bar.
    if let Some(ab) = layout.alert_bar
        && let Some(err) = state.error_message()
    {
        fill_rect(ab, Style::default().fg(p.error_fg).bg(p.error_bg), buf);
        put_str(
            ab.x + 1,
            ab.y,
            &format!("✗ {err}"),
            ab.width.saturating_sub(2),
            Style::default()
                .fg(p.error_fg)
                .bg(p.error_bg)
                .add_modifier(Modifier::BOLD),
            buf,
        );
    }

    // 6. Optional Save As bar.
    if let Some(sb) = layout.save_bar
        && let Some(c) = draw_save_bar(&layout, sb, state, &p, buf)
    {
        cursor = Some(c);
    }

    // Horizontal divider above footer
    let footer_div_y = layout
        .alert_bar
        .map(|r| r.y)
        .or_else(|| layout.save_bar.map(|r| r.y))
        .unwrap_or(layout.footer.y)
        .saturating_sub(1);
    if footer_div_y >= layout.body.y + layout.body.height && footer_div_y < layout.footer.y {
        draw_hline(
            layout.footer.x,
            footer_div_y,
            layout.footer.width,
            p.pane_divider,
            p.list_bg,
            buf,
        );
    }

    // 7. Footer status + dynamic target-named CTA buttons.
    draw_footer(&layout, state, &p, buf);

    // 8. Inline modal overlays (Extension dropdown, Overwrite Confirm, New Folder).
    if let Some(c) = draw_sub_dialogs(&layout, state, &p, buf) {
        cursor = Some(c);
    }

    (layout.modal, cursor)
}

fn dim_backdrop(frame: Rect, modal: Rect, p: &ExplorerPalette, buf: &mut Buffer) {
    let scrim = p.backdrop_scrim;
    for y in frame.y..frame.y + frame.height {
        for x in frame.x..frame.x + frame.width {
            if layout::rect_contains(modal, x, y) {
                continue;
            }
            let Some(cell) = buf.cell_mut((x, y)) else {
                continue;
            };
            if p.is_rgb {
                cell.fg = blend_rgb(cell.fg, scrim, 0.60);
                cell.bg = blend_rgb(cell.bg, scrim, 0.55);
                cell.modifier
                    .remove(Modifier::BOLD | Modifier::REVERSED | Modifier::UNDERLINED);
            } else {
                cell.fg = p.muted;
                cell.modifier
                    .remove(Modifier::BOLD | Modifier::REVERSED | Modifier::UNDERLINED);
                cell.modifier.insert(Modifier::DIM);
            }
        }
    }

    // Subtle 1-cell drop shadow along right & bottom outer edges of modal on RGB themes.
    if p.is_rgb {
        let shadow_bg = blend_rgb(scrim, Color::Rgb(0, 0, 0), 0.5);
        let rx = modal.x + modal.width;
        if rx < frame.x + frame.width {
            for y in (modal.y + 1)..(modal.y + modal.height + 1).min(frame.y + frame.height) {
                if let Some(cell) = buf.cell_mut((rx, y)) {
                    cell.bg = shadow_bg;
                }
            }
        }
        let by = modal.y + modal.height;
        if by < frame.y + frame.height {
            for x in (modal.x + 1)..(modal.x + modal.width + 1).min(frame.x + frame.width) {
                if let Some(cell) = buf.cell_mut((x, by)) {
                    cell.bg = shadow_bg;
                }
            }
        }
    }
}

fn draw_modal_frame(
    layout: &ExplorerLayout,
    state: &ExplorerState,
    p: &ExplorerPalette,
    buf: &mut Buffer,
) {
    let m = layout.modal;
    if m.width < 2 || m.height < 2 {
        return;
    }
    let border_style = Style::default().fg(p.modal_border).bg(p.list_bg);
    let right = m.x + m.width - 1;
    let bottom = m.y + m.height - 1;

    set_char(m.x, m.y, '╭', border_style, buf);
    set_char(right, m.y, '╮', border_style, buf);
    set_char(m.x, bottom, '╰', border_style, buf);
    set_char(right, bottom, '╯', border_style, buf);

    for x in (m.x + 1)..right {
        set_char(x, m.y, '─', border_style, buf);
        set_char(x, bottom, '─', border_style, buf);
    }
    for y in (m.y + 1)..bottom {
        set_char(m.x, y, '│', border_style, buf);
        set_char(right, y, '│', border_style, buf);
    }

    // Bold title on top border
    let mut title = format!(" {} ", state.title());
    if state.marked_count() > 0 {
        title.push_str(&format!("· ● {} selected ", state.marked_count()));
    }
    put_str(
        m.x + 2,
        m.y,
        &title,
        m.width.saturating_sub(10),
        Style::default()
            .fg(p.modal_title)
            .bg(p.list_bg)
            .add_modifier(Modifier::BOLD),
        buf,
    );

    // Top-right clickable `[ × ]` close button
    if let Some(region) = layout
        .hits
        .iter()
        .find(|h| h.target == HitTarget::CloseButton)
    {
        let hovered = state.hovered() == Some(HitTarget::CloseButton);
        let style = if hovered {
            Style::default()
                .fg(p.error_fg)
                .bg(p.error_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(p.toolbar_btn_fg).bg(p.toolbar_btn_bg)
        };
        put_str(
            region.rect.x,
            region.rect.y,
            "[ × ]",
            region.rect.width,
            style,
            buf,
        );
    }
}

fn draw_nav_bar(
    layout: &ExplorerLayout,
    state: &mut ExplorerState,
    p: &ExplorerPalette,
    buf: &mut Buffer,
) -> Option<(u16, u16)> {
    fill_rect(
        layout.nav_bar,
        Style::default().fg(p.side_text).bg(p.side_bg),
        buf,
    );

    // `[←]` `[→]` `[↑]` buttons
    for (target, label, enabled) in [
        (HitTarget::NavBack, " ← ", state.can_go_back()),
        (HitTarget::NavForward, " → ", state.can_go_forward()),
        (HitTarget::NavUp, " ↑ ", state.can_go_up()),
    ] {
        if let Some(h) = layout.hits.iter().find(|h| h.target == target) {
            let hovered = enabled && state.hovered() == Some(target);
            let style = if !enabled {
                Style::default().fg(p.toolbar_btn_disabled_fg).bg(p.side_bg)
            } else if hovered {
                Style::default()
                    .fg(p.toolbar_btn_hover_fg)
                    .bg(p.toolbar_btn_hover_bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(p.toolbar_btn_fg).bg(p.toolbar_btn_bg)
            };
            put_str(h.rect.x, h.rect.y, label, h.rect.width, style, buf);
        }
    }

    // Path bar (editable PathBar OR clickable breadcrumbs)
    let mut cursor = None;
    let pb = layout.path_bar_rect;
    if pb.width >= 4 {
        if state.is_editing_path() {
            let active_style = Style::default().fg(p.input_text).bg(p.input_bg);
            fill_rect(pb, active_style, buf);
            put_str(
                pb.x,
                pb.y,
                ":",
                1,
                Style::default()
                    .fg(p.input_prompt)
                    .bg(p.input_bg)
                    .add_modifier(Modifier::BOLD),
                buf,
            );
            let inner = Rect::new(pb.x + 1, pb.y, pb.width.saturating_sub(1), 1);
            cursor = draw_text_input(state.path_input_mut(), inner, true, "", p, buf);
        } else {
            let segs = state.breadcrumb_segments();
            if layout.breadcrumbs.len() < segs.len() {
                put_str(
                    pb.x,
                    pb.y,
                    "… › ",
                    4,
                    Style::default().fg(p.breadcrumb_sep).bg(p.side_bg),
                    buf,
                );
            }
            for (i, part) in layout.breadcrumbs.iter().enumerate() {
                if i > 0 && part.rect.x >= 3 {
                    put_str(
                        part.rect.x - 3,
                        part.rect.y,
                        " › ",
                        3,
                        Style::default().fg(p.breadcrumb_sep).bg(p.side_bg),
                        buf,
                    );
                }
                let hovered =
                    state.hovered() == Some(HitTarget::BreadcrumbSegment(part.path_index));
                let style = if hovered {
                    Style::default()
                        .fg(p.breadcrumb_hover_fg)
                        .bg(p.hover_bg)
                        .add_modifier(Modifier::UNDERLINED)
                } else if part.is_leaf {
                    Style::default()
                        .fg(p.breadcrumb_active)
                        .bg(p.side_bg)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(p.breadcrumb_parent).bg(p.side_bg)
                };
                put_str(
                    part.rect.x,
                    part.rect.y,
                    &part.label,
                    part.rect.width,
                    style,
                    buf,
                );
            }
        }
    }

    // Search / Filter box
    let sb = layout.search_box_rect;
    if sb.width >= 6 {
        let focused = state.focus() == ExplorerFocus::TextEdit(TextField::Filter);
        fill_rect(sb, Style::default().fg(p.input_text).bg(p.input_bg), buf);
        let prompt_fg = if focused {
            p.input_prompt
        } else {
            p.input_placeholder
        };
        put_str(
            sb.x,
            sb.y,
            "/ ",
            2,
            Style::default()
                .fg(prompt_fg)
                .bg(p.input_bg)
                .add_modifier(Modifier::BOLD),
            buf,
        );
        let clear_w = if state.filter_query().is_empty() {
            0
        } else {
            2
        };
        let field_r = Rect::new(sb.x + 2, sb.y, sb.width.saturating_sub(2 + clear_w), 1);
        let c = draw_text_input(
            state.filter_input_mut(),
            field_r,
            focused,
            "Filter…",
            p,
            buf,
        );
        if focused {
            cursor = c;
        }
        if clear_w > 0 {
            let hovered = state.hovered() == Some(HitTarget::SearchClear);
            let style = if hovered {
                Style::default()
                    .fg(p.error_fg)
                    .bg(p.error_bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(p.input_placeholder).bg(p.input_bg)
            };
            put_str(sb.x + sb.width - 2, sb.y, "× ", 2, style, buf);
        }
    }

    // Right toolbar chips: Filter, Hidden, Sidebar/Preview drawer toggles
    for h in &layout.hits {
        let (label, active) = match h.target {
            HitTarget::FilterBadge => (
                format!(" {} ", state.filter_chip_label()),
                !state.filter_locked(),
            ),
            HitTarget::ToggleHidden => (" . ".to_owned(), state.show_hidden()),
            HitTarget::ToggleSidebar => (" [S] ".to_owned(), state.sidebar_drawer_open()),
            HitTarget::TogglePreview => (" [P] ".to_owned(), state.preview_drawer_open()),
            _ => continue,
        };
        let hovered = state.hovered() == Some(h.target);
        let style = if hovered {
            Style::default()
                .fg(p.toolbar_btn_hover_fg)
                .bg(p.toolbar_btn_hover_bg)
                .add_modifier(Modifier::BOLD)
        } else if active
            && matches!(
                h.target,
                HitTarget::ToggleHidden | HitTarget::ToggleSidebar | HitTarget::TogglePreview
            )
        {
            Style::default()
                .fg(p.focused_header_fg)
                .bg(p.focused_header_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(p.toolbar_btn_fg).bg(p.toolbar_btn_bg)
        };
        put_str(h.rect.x, h.rect.y, &label, h.rect.width, style, buf);
    }

    cursor
}

fn draw_sidebar(
    _layout: &ExplorerLayout,
    rect: Rect,
    state: &ExplorerState,
    p: &ExplorerPalette,
    buf: &mut Buffer,
) {
    fill_rect(rect, Style::default().fg(p.side_text).bg(p.side_bg), buf);
    let focused = state.focus() == ExplorerFocus::Navigation(Pane::Sidebar);
    draw_pane_header(rect.x, rect.y, rect.width, "PLACES", focused, p, buf);

    let rows = state.sidebar_visual_rows();
    let list_h = rect.height.saturating_sub(1) as usize;
    let env_label = state.places().env_label.as_deref();

    for (vis, row) in rows
        .into_iter()
        .skip(state.sidebar_scroll())
        .take(list_h)
        .enumerate()
    {
        let y = rect.y + 1 + vis as u16;
        match row {
            Ok(section) => {
                let hdr = section.header(env_label);
                put_str(
                    rect.x + 1,
                    y,
                    &hdr,
                    rect.width.saturating_sub(2),
                    Style::default()
                        .fg(p.side_muted)
                        .bg(p.side_bg)
                        .add_modifier(Modifier::BOLD),
                    buf,
                );
            }
            Err(place_idx) => {
                let Some(place) = state.places().items.get(place_idx) else {
                    continue;
                };
                let is_active_dir = place.path == state.current_dir();
                let is_selected = focused && state.sidebar_selected() == place_idx;
                let is_hovered = state.hovered() == Some(HitTarget::SidebarRow(place_idx));

                let (row_bg, row_fg, mods) = if is_selected {
                    (p.selected_bg, p.selected_fg, Modifier::BOLD)
                } else if is_hovered {
                    (p.hover_bg, p.hover_fg, Modifier::empty())
                } else if is_active_dir {
                    (
                        p.unfocused_selected_bg,
                        p.unfocused_selected_fg,
                        Modifier::BOLD,
                    )
                } else {
                    (p.side_bg, p.side_text, Modifier::empty())
                };
                fill_rect(
                    Rect::new(rect.x, y, rect.width, 1),
                    Style::default().fg(row_fg).bg(row_bg),
                    buf,
                );

                let num_hint = if place_idx < 9 {
                    format!("{}", place_idx + 1)
                } else {
                    " ".to_owned()
                };
                let label_space = rect.width.saturating_sub(5);
                put_str(
                    rect.x + 1,
                    y,
                    place.icon.glyph(),
                    2,
                    Style::default().fg(p.modal_border).bg(row_bg),
                    buf,
                );
                put_str(
                    rect.x + 3,
                    y,
                    &place.label,
                    label_space,
                    Style::default().fg(row_fg).bg(row_bg).add_modifier(mods),
                    buf,
                );
                if rect.width >= 10 {
                    put_str(
                        rect.x + rect.width - 2,
                        y,
                        &num_hint,
                        1,
                        Style::default().fg(p.side_muted).bg(row_bg),
                        buf,
                    );
                }
            }
        }
    }
}

fn draw_file_list(
    layout: &ExplorerLayout,
    state: &ExplorerState,
    p: &ExplorerPalette,
    buf: &mut Buffer,
) {
    let focused = state.focus() == ExplorerFocus::Navigation(Pane::List);
    let lp = layout.list_pane;
    fill_rect(lp, Style::default().fg(p.text).bg(p.list_bg), buf);

    // Column sort headers
    let hdr_bg = if focused {
        p.focused_header_bg
    } else {
        p.side_bg
    };
    fill_rect(
        layout.list_header,
        Style::default().fg(p.text).bg(hdr_bg),
        buf,
    );
    for h in &layout.hits {
        let HitTarget::SortHeader(col) = h.target else {
            continue;
        };
        let hovered = state.hovered() == Some(h.target);
        let active = state.sort().column == col;
        let label = if active {
            format!(" {} {}", col.label(), state.sort().direction.arrow())
        } else {
            format!(" {}", col.label())
        };
        let bg = if hovered { p.hover_bg } else { hdr_bg };
        let fg = if active || focused {
            p.focused_header_fg
        } else {
            p.unfocused_header_fg
        };
        let mods = if active || hovered {
            Modifier::BOLD
        } else {
            Modifier::empty()
        };
        put_str(
            h.rect.x,
            h.rect.y,
            &label,
            h.rect.width,
            Style::default().fg(fg).bg(bg).add_modifier(mods),
            buf,
        );
    }

    // Empty or Error state
    let lr = layout.list_rows;
    if state.visible_row_count() == 0 {
        let msg = if state.dir_loading() {
            "Loading folder…".to_owned()
        } else if let Some(err) = state.dir_error() {
            format!("Cannot open folder: {err}")
        } else if !state.filter_query().is_empty() {
            format!("No items match \"{}\"", state.filter_query())
        } else if state.hidden_by_filter_count() > 0 {
            format!(
                "No matching files ({} other files hidden)",
                state.hidden_by_filter_count()
            )
        } else {
            "This folder is empty".to_owned()
        };
        let msg_y = lr.y + lr.height / 3;
        let msg_fg = if state.dir_error().is_some() {
            p.error_fg
        } else {
            p.muted
        };
        put_str(
            lr.x + 2,
            msg_y,
            &msg,
            lr.width.saturating_sub(4),
            Style::default().fg(msg_fg).bg(p.list_bg),
            buf,
        );
        for h in &layout.hits {
            let label = match h.target {
                HitTarget::EmptyClearFilter => "[ Clear Filter ]",
                HitTarget::EmptyShowAll => "[ Show All Files ]",
                HitTarget::EmptyGoUp => "[ ↑ Go Up ]",
                HitTarget::EmptyGoBack => "[ ← Go Back ]",
                _ => continue,
            };
            let hovered = state.hovered() == Some(h.target);
            let style = if hovered {
                Style::default()
                    .fg(p.toolbar_btn_hover_fg)
                    .bg(p.toolbar_btn_hover_bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(p.toolbar_btn_fg).bg(p.toolbar_btn_bg)
            };
            put_str(h.rect.x, h.rect.y, label, h.rect.width, style, buf);
        }
        return;
    }

    // Rows
    let size_w = if lr.width >= 38 { 8u16 } else { 0 };
    let type_w = if lr.width >= 48 { 8u16 } else { 0 };
    let scroll = state.list_scroll();

    for vis in 0..lr.height as usize {
        let idx = scroll + vis;
        let Some(row) = state.visible_rows().get(idx) else {
            break;
        };
        let Some(entry) = state.entry_at_visible(idx) else {
            break;
        };
        let y = lr.y + vis as u16;
        let is_selected = idx == state.list_selected();
        let is_hovered = state.hovered() == Some(HitTarget::FileListRow(idx));
        let is_marked = state.is_marked(&entry.path) || state.in_visual_range(idx);
        let is_auditioning = state.auditioning_path() == Some(entry.path.as_path());
        let is_dimmed = !entry.matches_filter;

        let (row_bg, base_fg, row_mods) = if is_selected && focused {
            (p.selected_bg, p.selected_fg, Modifier::BOLD)
        } else if is_selected {
            (
                p.unfocused_selected_bg,
                p.unfocused_selected_fg,
                Modifier::empty(),
            )
        } else if is_hovered {
            (p.hover_bg, p.hover_fg, Modifier::empty())
        } else if is_auditioning {
            (p.preview_active_bg, p.preview_active_fg, Modifier::BOLD)
        } else if is_marked {
            (p.marked_bg, p.marked_fg, Modifier::BOLD)
        } else if is_dimmed {
            (p.list_bg, p.non_matching_fg, Modifier::empty())
        } else {
            (p.list_bg, p.text, Modifier::empty())
        };

        fill_rect(
            Rect::new(lr.x, y, lr.width, 1),
            Style::default().fg(base_fg).bg(row_bg),
            buf,
        );

        let mut cx = lr.x;
        // Gutter (2 cols): cursor/mark/audition indicator
        let (gutter, gutter_fg) = if is_marked {
            (
                "● ",
                if is_selected && focused {
                    p.marked_glyph_on_selected
                } else {
                    p.marked_glyph
                },
            )
        } else if is_auditioning {
            ("▶ ", p.preview_active_glyph)
        } else if is_selected {
            (
                "▸ ",
                if focused {
                    p.selected_fg
                } else {
                    p.unfocused_selected_fg
                },
            )
        } else {
            ("  ", base_fg)
        };
        put_str(
            cx,
            y,
            gutter,
            2,
            Style::default()
                .fg(gutter_fg)
                .bg(row_bg)
                .add_modifier(Modifier::BOLD),
            buf,
        );
        cx += 2;

        // Item-type badge (5 cols + 1 space)
        let badge = entry.badge();
        if entry.item_kind == ExplorerItemKind::SetFolder {
            let (bg, fg) = if is_selected && focused {
                (p.set_badge_selected_bg, p.set_badge_selected_fg)
            } else {
                (p.set_badge_bg, p.set_badge_fg)
            };
            put_str(
                cx,
                y,
                badge,
                5,
                Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD),
                buf,
            );
        } else {
            let b_fg = if is_dimmed {
                p.non_matching_fg
            } else {
                p.badge_fg_on(entry.item_kind, row_bg)
            };
            put_str(cx, y, badge, 5, Style::default().fg(b_fg).bg(row_bg), buf);
        }
        cx += 6;

        // Name column (with fuzzy match highlight!)
        let name_end = lr.x + lr.width.saturating_sub(type_w + size_w);
        let name_w = name_end.saturating_sub(cx);
        let display_name = if entry.is_dir() {
            format!("{}/", entry.name)
        } else {
            entry.name.clone()
        };
        let name_fg = if is_selected && focused {
            p.selected_fg
        } else if entry.item_kind == ExplorerItemKind::SetFolder {
            p.set_name_fg
        } else {
            base_fg
        };
        let name_mods = if entry.is_dir() && !is_dimmed {
            row_mods | Modifier::BOLD
        } else {
            row_mods
        };
        let hl_fg = if is_selected && focused {
            p.match_highlight_selected
        } else {
            p.match_highlight_list
        };
        draw_highlighted_name(
            cx,
            y,
            name_w,
            &display_name,
            &row.match_positions,
            Style::default()
                .fg(name_fg)
                .bg(row_bg)
                .add_modifier(name_mods),
            Style::default()
                .fg(hl_fg)
                .bg(row_bg)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            buf,
        );

        // Type & Size columns
        let meta_fg = if is_selected && focused {
            p.selected_muted
        } else {
            p.muted
        };
        let mut mx = name_end;
        if type_w > 0 {
            put_str(
                mx,
                y,
                entry.item_kind.type_label(),
                type_w.saturating_sub(1),
                Style::default().fg(meta_fg).bg(row_bg),
                buf,
            );
            mx += type_w;
        }
        if size_w > 0 {
            let size_str = entry.size.map(format_bytes).unwrap_or_default();
            let sw = size_str.width() as u16;
            let sx = mx + size_w.saturating_sub(sw + 1);
            put_str(
                sx,
                y,
                &size_str,
                size_w,
                Style::default().fg(meta_fg).bg(row_bg),
                buf,
            );
        }
    }

    // Vertical scrollbar
    if let Some(sb) = layout.list_scrollbar {
        let total = state.visible_row_count().max(1);
        let view = lr.height.max(1) as usize;
        let thumb_h = ((sb.height as usize * view) / total).clamp(1, sb.height as usize);
        let max_scroll = total.saturating_sub(view).max(1);
        let max_thumb_y = (sb.height as usize).saturating_sub(thumb_h);
        let thumb_y = (state.list_scroll().min(max_scroll) * max_thumb_y) / max_scroll;
        for row in 0..sb.height as usize {
            let is_thumb = row >= thumb_y && row < thumb_y + thumb_h;
            let ch = if is_thumb { '█' } else { '│' };
            let fg = if is_thumb {
                p.focused_divider
            } else {
                p.pane_divider
            };
            set_char(
                sb.x,
                sb.y + row as u16,
                ch,
                Style::default().fg(fg).bg(p.list_bg),
                buf,
            );
        }
    }
}

fn draw_preview_pane(
    layout: &ExplorerLayout,
    pp: Rect,
    state: &ExplorerState,
    p: &ExplorerPalette,
    buf: &mut Buffer,
) {
    fill_rect(pp, Style::default().fg(p.side_text).bg(p.side_bg), buf);
    let focused = state.focus() == ExplorerFocus::Navigation(Pane::Preview);
    draw_pane_header(pp.x, pp.y, pp.width, "PREVIEW", focused, p, buf);

    let doc = state.preview_doc();
    let mut y = pp.y + 1;
    let end_y = pp.y + pp.height;
    let inner_w = pp.width.saturating_sub(2);
    if y >= end_y || inner_w == 0 {
        return;
    }

    // Title
    put_str(
        pp.x + 1,
        y,
        &doc.title,
        inner_w,
        Style::default()
            .fg(p.side_text)
            .bg(p.side_bg)
            .add_modifier(Modifier::BOLD),
        buf,
    );
    y += 1;

    // Badges row
    if y < end_y {
        let mut bx = pp.x + 1;
        for badge in &doc.badges {
            let text = format!(" {} ", badge.label);
            let w = text.width() as u16;
            if bx + w > pp.x + pp.width {
                break;
            }
            let style = match badge.tone {
                BadgeTone::Accent => Style::default()
                    .fg(p.set_badge_fg)
                    .bg(p.set_badge_bg)
                    .add_modifier(Modifier::BOLD),
                BadgeTone::Ok => Style::default()
                    .fg(p.preview_active_glyph)
                    .bg(p.preview_active_bg)
                    .add_modifier(Modifier::BOLD),
                BadgeTone::Warn => Style::default()
                    .fg(p.warn_fg)
                    .bg(p.warn_bg)
                    .add_modifier(Modifier::BOLD),
                BadgeTone::Muted => Style::default().fg(p.side_muted).bg(p.toolbar_btn_bg),
            };
            put_str(bx, y, &text, w, style, buf);
            bx += w + 1;
        }
        y += 1;
    }

    // Metadata key-value rows
    for (k, v) in doc.metadata.iter().take(3) {
        if y >= end_y {
            break;
        }
        let line = format!("{k}: {v}");
        put_str(
            pp.x + 1,
            y,
            &line,
            inner_w,
            Style::default().fg(p.side_muted).bg(p.side_bg),
            buf,
        );
        y += 1;
    }

    // Manual audio audition button (`[ ▶ Play (Space) ]` / `[ ■ Stop (Space) ]`)
    if let Some(btn) = layout.preview_audio_btn
        && let Some(action) = &doc.audio_action
    {
        let playing = state.auditioning_path() == Some(action.path.as_path());
        let hovered = state.hovered() == Some(HitTarget::PreviewAudioToggle);
        let label = if playing {
            "[ ■ Stop (Space) ]"
        } else {
            "[ ▶ Play (Space) ]"
        };
        let style = if playing {
            Style::default()
                .fg(p.preview_active_glyph)
                .bg(p.preview_active_bg)
                .add_modifier(Modifier::BOLD)
        } else if hovered {
            Style::default()
                .fg(p.toolbar_btn_hover_fg)
                .bg(p.toolbar_btn_hover_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
                .fg(p.cta_fg)
                .bg(p.cta_bg)
                .add_modifier(Modifier::BOLD)
        };
        put_str(btn.x, btn.y, label, btn.width, style, buf);
        y = btn.y + 1;
    }

    // Optional ASCII waveform strip
    if let Some(wf) = &doc.waveform
        && y + 2 <= end_y
    {
        let cols = inner_w as usize;
        if cols > 0 && !wf.peaks.is_empty() {
            let playing = doc
                .audio_action
                .as_ref()
                .is_some_and(|a| state.auditioning_path() == Some(a.path.as_path()));
            for col in 0..cols {
                let idx = (col * wf.peaks.len()) / cols;
                let peak = wf.peaks[idx].clamp(0.0, 1.0);
                let level = ((peak * 7.0).round() as usize).min(7);
                let fg = if peak >= 0.85 {
                    p.waveform_peak_fg
                } else if playing {
                    p.waveform_active_fg
                } else {
                    p.waveform_fg
                };
                set_char(
                    pp.x + 1 + col as u16,
                    y,
                    WAVE_BLOCKS[level],
                    Style::default().fg(fg).bg(p.side_bg),
                    buf,
                );
            }
        }
        y += 1;
        if let Some(cap) = &wf.caption {
            put_str(
                pp.x + 1,
                y,
                cap,
                inner_w,
                Style::default().fg(p.side_muted).bg(p.side_bg),
                buf,
            );
        }
    }

    // Optional selectable sub-items list (Set scenes / Sample folder tracks)
    if let Some(items_r) = layout.preview_items {
        if let Some(hdr) = &doc.items_header
            && items_r.y > pp.y
        {
            put_str(
                pp.x + 1,
                items_r.y - 1,
                hdr,
                inner_w,
                Style::default()
                    .fg(p.side_muted)
                    .bg(p.side_bg)
                    .add_modifier(Modifier::BOLD),
                buf,
            );
        }
        let start = state.preview_items_scroll();
        for row in 0..items_r.height as usize {
            let idx = start + row;
            let Some(item) = doc.items.get(idx) else {
                break;
            };
            let iy = items_r.y + row as u16;
            let active = idx == state.preview_sub_index();
            let hovered = state.hovered() == Some(HitTarget::PreviewItemRow(idx));
            let (bg, fg, mods) = if active {
                (p.selected_bg, p.selected_fg, Modifier::BOLD)
            } else if hovered {
                (p.hover_bg, p.hover_fg, Modifier::empty())
            } else {
                (p.side_bg, p.side_text, Modifier::empty())
            };
            fill_rect(
                Rect::new(pp.x, iy, pp.width, 1),
                Style::default().fg(fg).bg(bg),
                buf,
            );
            let prefix = if active { "▸ " } else { "  " };
            let line = if item.detail.is_empty() {
                format!("{prefix}{}", item.label)
            } else {
                format!("{prefix}{}  {}", item.label, item.detail)
            };
            put_str(
                pp.x + 1,
                iy,
                &line,
                inner_w,
                Style::default().fg(fg).bg(bg).add_modifier(mods),
                buf,
            );
        }
        let div_y = items_r.y + items_r.height;
        if div_y < end_y {
            draw_hline(pp.x, div_y, pp.width, p.pane_divider, p.side_bg, buf);
        }
    }

    // Scrollable styled body (syntax-highlighted score, contents, MIDI tracks, etc.)
    if let Some(body_r) = layout.preview_body {
        let mut by = body_r.y;
        if let Some(hdr) = &doc.body_header
            && body_r.height >= 2
        {
            put_str(
                body_r.x + 1,
                by,
                hdr,
                inner_w,
                Style::default()
                    .fg(p.side_muted)
                    .bg(p.side_bg)
                    .add_modifier(Modifier::BOLD),
                buf,
            );
            by += 1;
        }
        let hint_reserved = u16::from(doc.action_hint.is_some());
        let body_end = (body_r.y + body_r.height).saturating_sub(hint_reserved);
        for (i, line) in doc
            .body
            .iter()
            .skip(state.preview_body_scroll())
            .enumerate()
        {
            let ly = by + i as u16;
            if ly >= body_end {
                break;
            }
            let mut lx = body_r.x + 1;
            let limit = body_r.x + body_r.width.saturating_sub(1);
            for span in &line.spans {
                if lx >= limit {
                    break;
                }
                let mut st = span.style;
                if st.bg.is_none() {
                    st = st.bg(p.side_bg);
                }
                if st.fg.is_none() {
                    st = st.fg(p.side_text);
                }
                let rem = limit.saturating_sub(lx);
                let drawn = put_str(lx, ly, &span.content, rem, st, buf);
                lx = lx.saturating_add(drawn);
            }
        }
        if let Some(hint) = &doc.action_hint
            && body_end < body_r.y + body_r.height
        {
            put_str(
                body_r.x + 1,
                body_end,
                hint,
                inner_w,
                Style::default()
                    .fg(p.modal_title)
                    .bg(p.side_bg)
                    .add_modifier(Modifier::BOLD),
                buf,
            );
        }
    }
}

fn draw_save_bar(
    layout: &ExplorerLayout,
    sb: Rect,
    state: &mut ExplorerState,
    p: &ExplorerPalette,
    buf: &mut Buffer,
) -> Option<(u16, u16)> {
    fill_rect(sb, Style::default().fg(p.side_text).bg(p.side_bg), buf);
    put_str(
        sb.x,
        sb.y,
        " File name:",
        11,
        Style::default()
            .fg(p.side_muted)
            .bg(p.side_bg)
            .add_modifier(Modifier::BOLD),
        buf,
    );

    let mut cursor = None;
    if let Some(inp) = layout.save_input {
        let focused = state.focus() == ExplorerFocus::TextEdit(TextField::Filename);
        fill_rect(inp, Style::default().fg(p.input_text).bg(p.input_bg), buf);
        let c = draw_text_input(
            state.filename_input_mut(),
            inp,
            focused,
            "filename…",
            p,
            buf,
        );
        if focused {
            cursor = c;
        }
    }
    if let Some(ext_r) = layout.save_ext_btn
        && let Some(ext) = state.selected_extension()
    {
        let hovered = state.hovered() == Some(HitTarget::SaveExtensionPicker);
        let style = if hovered {
            Style::default()
                .fg(p.toolbar_btn_hover_fg)
                .bg(p.toolbar_btn_hover_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(p.toolbar_btn_fg).bg(p.toolbar_btn_bg)
        };
        put_str(
            ext_r.x,
            ext_r.y,
            &format!("[ {} ▾ ]", ext.ext),
            ext_r.width,
            style,
            buf,
        );
    }
    if let Some(mk) = layout.save_mkdir_btn {
        let hovered = state.hovered() == Some(HitTarget::NewFolderButton);
        let style = if hovered {
            Style::default()
                .fg(p.toolbar_btn_hover_fg)
                .bg(p.toolbar_btn_hover_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(p.toolbar_btn_fg).bg(p.toolbar_btn_bg)
        };
        put_str(mk.x, mk.y, "[ + New Dir ]", mk.width, style, buf);
    }
    cursor
}

fn draw_footer(
    layout: &ExplorerLayout,
    state: &ExplorerState,
    p: &ExplorerPalette,
    buf: &mut Buffer,
) {
    let f = layout.footer;
    fill_rect(f, Style::default().fg(p.side_muted).bg(p.side_bg), buf);

    // Compute leftmost footer button x so status text never overwrites buttons.
    let min_btn_x = layout
        .hits
        .iter()
        .filter(|h| {
            matches!(
                h.target,
                HitTarget::CancelButton
                    | HitTarget::SecondaryActionButton
                    | HitTarget::PrimaryActionButton
            )
        })
        .map(|h| h.rect.x)
        .min()
        .unwrap_or(f.x + f.width);

    let status_w = min_btn_x.saturating_sub(f.x + 2);
    put_str(
        f.x + 1,
        f.y,
        &state.status_line(),
        status_w,
        Style::default().fg(p.side_muted).bg(p.side_bg),
        buf,
    );

    // Buttons
    for h in &layout.hits {
        match h.target {
            HitTarget::CancelButton => {
                let hovered = state.hovered() == Some(HitTarget::CancelButton);
                let style = if hovered {
                    Style::default()
                        .fg(p.cancel_fg)
                        .bg(p.hover_bg)
                        .add_modifier(Modifier::UNDERLINED)
                } else {
                    Style::default().fg(p.cancel_fg).bg(p.cancel_bg)
                };
                put_str(h.rect.x, h.rect.y, "[ Cancel ]", h.rect.width, style, buf);
            }
            HitTarget::SecondaryActionButton => {
                if let Some(label) = state.secondary_button_label() {
                    let hovered = state.hovered() == Some(HitTarget::SecondaryActionButton);
                    let style = if hovered {
                        Style::default()
                            .fg(p.toolbar_btn_hover_fg)
                            .bg(p.toolbar_btn_hover_bg)
                            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
                    } else {
                        Style::default()
                            .fg(p.toolbar_btn_fg)
                            .bg(p.toolbar_btn_bg)
                            .add_modifier(Modifier::BOLD)
                    };
                    put_str(
                        h.rect.x,
                        h.rect.y,
                        &format!("[ {label} ]"),
                        h.rect.width,
                        style,
                        buf,
                    );
                }
            }
            HitTarget::PrimaryActionButton => {
                let enabled = state.primary_button_enabled();
                let hovered = enabled && state.hovered() == Some(HitTarget::PrimaryActionButton);
                let label = format!("[ {} ]", state.primary_button_label());
                let style = if !enabled {
                    Style::default().fg(p.cta_disabled_fg).bg(p.cta_disabled_bg)
                } else if hovered {
                    Style::default()
                        .fg(p.cta_fg)
                        .bg(p.cta_bg)
                        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
                } else {
                    Style::default()
                        .fg(p.cta_fg)
                        .bg(p.cta_bg)
                        .add_modifier(Modifier::BOLD)
                };
                put_str(h.rect.x, h.rect.y, &label, h.rect.width, style, buf);
            }
            _ => {}
        }
    }
}

fn draw_sub_dialogs(
    layout: &ExplorerLayout,
    state: &mut ExplorerState,
    p: &ExplorerPalette,
    buf: &mut Buffer,
) -> Option<(u16, u16)> {
    match state.sub_dialog().clone() {
        SubDialog::None => None,
        SubDialog::ExtensionDropdown => {
            let drop = layout.ext_dropdown_rect?;
            draw_box(drop, " Format ", p.modal_border, p.list_bg, buf);
            for h in &layout.overlay_hits {
                let HitTarget::SaveExtensionOption(idx) = h.target else {
                    continue;
                };
                let Some(opt) = state.save_extensions().get(idx) else {
                    continue;
                };
                let selected = state.selected_extension() == Some(opt);
                let hovered = state.hovered() == Some(h.target);
                let (bg, fg) = if selected {
                    (p.selected_bg, p.selected_fg)
                } else if hovered {
                    (p.hover_bg, p.hover_fg)
                } else {
                    (p.list_bg, p.text)
                };
                fill_rect(h.rect, Style::default().fg(fg).bg(bg), buf);
                put_str(
                    h.rect.x + 1,
                    h.rect.y,
                    &opt.label,
                    h.rect.width.saturating_sub(2),
                    Style::default().fg(fg).bg(bg),
                    buf,
                );
            }
            None
        }
        SubDialog::OverwriteConfirm {
            target,
            focus_replace,
        } => {
            let r = layout.sub_dialog_rect?;
            draw_box(r, " Confirm Overwrite ", p.warn_fg, p.warn_bg, buf);
            let name = target
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file");
            put_str(
                r.x + 2,
                r.y + 2,
                &format!("⚠ \"{name}\" already exists. Replace it?"),
                r.width.saturating_sub(4),
                Style::default()
                    .fg(p.warn_fg)
                    .bg(p.warn_bg)
                    .add_modifier(Modifier::BOLD),
                buf,
            );
            for h in &layout.overlay_hits {
                match h.target {
                    HitTarget::OverwriteCancel => {
                        let active = !focus_replace || state.hovered() == Some(h.target);
                        let style = if active {
                            Style::default()
                                .fg(p.cta_fg)
                                .bg(p.cta_bg)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(p.cancel_fg).bg(p.cancel_bg)
                        };
                        put_str(h.rect.x, h.rect.y, "[ Cancel ]", h.rect.width, style, buf);
                    }
                    HitTarget::OverwriteConfirm => {
                        let active = focus_replace || state.hovered() == Some(h.target);
                        let style = if active {
                            Style::default()
                                .fg(p.cta_warn_fg)
                                .bg(p.cta_warn_bg)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(p.warn_fg).bg(p.cancel_bg)
                        };
                        put_str(h.rect.x, h.rect.y, "[ Replace ]", h.rect.width, style, buf);
                    }
                    _ => {}
                }
            }
            None
        }
        SubDialog::NewFolder => {
            let r = layout.sub_dialog_rect?;
            draw_box(r, " New Folder ", p.modal_border, p.list_bg, buf);
            let inp = Rect::new(r.x + 2, r.y + 2, r.width.saturating_sub(4), 1);
            fill_rect(inp, Style::default().fg(p.input_text).bg(p.input_bg), buf);
            let hovered = state.hovered();
            let cursor =
                draw_text_input(state.mkdir_input_mut(), inp, true, "folder name…", p, buf);
            for h in &layout.overlay_hits {
                match h.target {
                    HitTarget::NewFolderCancel => {
                        let style = if hovered == Some(HitTarget::NewFolderCancel) {
                            Style::default()
                                .fg(p.cancel_fg)
                                .bg(p.hover_bg)
                                .add_modifier(Modifier::UNDERLINED)
                        } else {
                            Style::default().fg(p.cancel_fg).bg(p.cancel_bg)
                        };
                        put_str(h.rect.x, h.rect.y, "[ Cancel ]", h.rect.width, style, buf);
                    }
                    HitTarget::NewFolderConfirm => {
                        let style = if hovered == Some(HitTarget::NewFolderConfirm) {
                            Style::default()
                                .fg(p.cta_fg)
                                .bg(p.cta_bg)
                                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
                        } else {
                            Style::default()
                                .fg(p.cta_fg)
                                .bg(p.cta_bg)
                                .add_modifier(Modifier::BOLD)
                        };
                        put_str(h.rect.x, h.rect.y, "[ Create ]", h.rect.width, style, buf);
                    }
                    _ => {}
                }
            }
            cursor
        }
    }
}

fn draw_pane_header(
    x: u16,
    y: u16,
    width: u16,
    title: &str,
    focused: bool,
    p: &ExplorerPalette,
    buf: &mut Buffer,
) {
    let (bg, fg, label, mods) = if focused {
        (
            p.focused_header_bg,
            p.focused_header_fg,
            format!(" ▸ {title}"),
            Modifier::BOLD,
        )
    } else {
        (
            p.side_bg,
            p.unfocused_header_fg,
            format!("   {title}"),
            Modifier::empty(),
        )
    };
    fill_rect(
        Rect::new(x, y, width, 1),
        Style::default().fg(fg).bg(bg),
        buf,
    );
    put_str(
        x,
        y,
        &label,
        width,
        Style::default().fg(fg).bg(bg).add_modifier(mods),
        buf,
    );
}

fn draw_text_input(
    input: &mut TextInput,
    rect: Rect,
    focused: bool,
    placeholder: &str,
    p: &ExplorerPalette,
    buf: &mut Buffer,
) -> Option<(u16, u16)> {
    if rect.width == 0 || rect.height == 0 {
        return None;
    }
    if input.is_empty() {
        put_str(
            rect.x,
            rect.y,
            placeholder,
            rect.width,
            Style::default().fg(p.input_placeholder).bg(p.input_bg),
            buf,
        );
        return focused.then_some((rect.x, rect.y));
    }

    let (scroll_cols, caret_rel) = input.ensure_visible(rect.width as usize);
    let sel = input.selection_range();

    let mut col = 0usize;
    for (byte_idx, grapheme) in input.text().grapheme_indices(true) {
        let w = grapheme.width().max(1);
        if col + w <= scroll_cols {
            col += w;
            continue;
        }
        let rel_x = col.saturating_sub(scroll_cols);
        if rel_x >= rect.width as usize {
            break;
        }
        let is_selected = focused && sel.is_some_and(|(a, b)| byte_idx >= a && byte_idx < b);
        let style = if is_selected {
            Style::default()
                .fg(p.input_selection_fg)
                .bg(p.input_selection_bg)
        } else {
            Style::default().fg(p.input_text).bg(p.input_bg)
        };
        let rem = rect.width.saturating_sub(rel_x as u16);
        put_str(rect.x + rel_x as u16, rect.y, grapheme, rem, style, buf);
        col += w;
    }

    if focused {
        let cx = rect.x + (caret_rel as u16).min(rect.width.saturating_sub(1));
        if let Some(cell) = buf.cell_mut((cx, rect.y)) {
            if p.is_rgb {
                cell.fg = p.input_caret_fg;
                cell.bg = p.input_caret_bg;
            } else {
                cell.modifier.insert(Modifier::REVERSED);
            }
        }
        Some((cx, rect.y))
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_highlighted_name(
    x: u16,
    y: u16,
    max_w: u16,
    name: &str,
    match_positions: &[usize],
    base_style: Style,
    hl_style: Style,
    buf: &mut Buffer,
) {
    if max_w == 0 {
        return;
    }
    let mut cx = x;
    let end = x + max_w;
    for (char_idx, ch) in name.chars().enumerate() {
        let mut tmp = [0u8; 4];
        let s = ch.encode_utf8(&mut tmp);
        let w = s.width().max(1) as u16;
        if cx + w > end {
            if end > x {
                set_char(end - 1, y, '…', base_style, buf);
            }
            break;
        }
        let style = if match_positions.binary_search(&char_idx).is_ok() {
            hl_style
        } else {
            base_style
        };
        put_str(cx, y, s, w, style, buf);
        cx += w;
    }
}

fn draw_box(r: Rect, title: &str, border_fg: Color, bg: Color, buf: &mut Buffer) {
    if r.width < 2 || r.height < 2 {
        return;
    }
    fill_rect(r, Style::default().fg(border_fg).bg(bg), buf);
    let st = Style::default().fg(border_fg).bg(bg);
    let right = r.x + r.width - 1;
    let bottom = r.y + r.height - 1;
    set_char(r.x, r.y, '╭', st, buf);
    set_char(right, r.y, '╮', st, buf);
    set_char(r.x, bottom, '╰', st, buf);
    set_char(right, bottom, '╯', st, buf);
    for x in (r.x + 1)..right {
        set_char(x, r.y, '─', st, buf);
        set_char(x, bottom, '─', st, buf);
    }
    for y in (r.y + 1)..bottom {
        set_char(r.x, y, '│', st, buf);
        set_char(right, y, '│', st, buf);
    }
    put_str(
        r.x + 2,
        r.y,
        title,
        r.width.saturating_sub(4),
        st.add_modifier(Modifier::BOLD),
        buf,
    );
}

fn fill_rect(r: Rect, style: Style, buf: &mut Buffer) {
    for y in r.y..r.y + r.height {
        for x in r.x..r.x + r.width {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_symbol(" ");
                cell.set_style(style);
            }
        }
    }
}

fn draw_hline(x: u16, y: u16, width: u16, fg: Color, bg: Color, buf: &mut Buffer) {
    let st = Style::default().fg(fg).bg(bg);
    for col in x..x + width {
        set_char(col, y, '─', st, buf);
    }
}

fn draw_vline(x: u16, y: u16, height: u16, fg: Color, bg: Color, buf: &mut Buffer) {
    let st = Style::default().fg(fg).bg(bg);
    for row in y..y + height {
        set_char(x, row, '│', st, buf);
    }
}

fn set_char(x: u16, y: u16, ch: char, style: Style, buf: &mut Buffer) {
    if let Some(cell) = buf.cell_mut((x, y)) {
        let mut tmp = [0u8; 4];
        cell.set_symbol(ch.encode_utf8(&mut tmp));
        cell.set_style(style);
    }
}

fn put_str(x: u16, y: u16, text: &str, max_w: u16, style: Style, buf: &mut Buffer) -> u16 {
    if max_w == 0 {
        return 0;
    }
    let (end_x, _) = buf.set_stringn(x, y, text, max_w as usize, style);
    end_x.saturating_sub(x)
}

fn blend_rgb(left: Color, right: Color, t: f32) -> Color {
    match (left, right) {
        (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) => {
            let mix = |a: u8, b: u8| -> u8 {
                (f32::from(a) + (f32::from(b) - f32::from(a)) * t)
                    .round()
                    .clamp(0.0, 255.0) as u8
            };
            Color::Rgb(mix(r1, r2), mix(g1, g2), mix(b1, b2))
        }
        _ => right,
    }
}
