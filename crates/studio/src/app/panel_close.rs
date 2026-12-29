//! Tabs, editor panes and docked panels share a hover and close mark.
//! Each surface still owns the action that puts it away.

use super::*;

const CLOSE_FADE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CloseItem {
    Dock(PanelKind, Option<usize>),
    Tab(SceneId),
    Pane(SceneId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PanelCloseTarget {
    item: CloseItem,
    title: Rect,
    mark: (u16, u16),
    hit: Rect,
}

impl PanelCloseTarget {
    fn new(item: CloseItem, title: Rect, mark_x: u16) -> Option<Self> {
        if title.width < 5 || !title.contains((mark_x, title.y).into()) {
            return None;
        }
        let hit_x = match item {
            CloseItem::Tab(_) => mark_x,
            _ => mark_x.saturating_sub(1).max(title.x),
        };
        Some(Self {
            item,
            title,
            mark: (mark_x, title.y),
            hit: Rect::new(hit_x, title.y, mark_x - hit_x + 1, 1),
        })
    }

    fn at_end(kind: PanelKind, viz: Option<usize>, title: Rect) -> Option<Self> {
        Self::new(
            CloseItem::Dock(kind, viz),
            title,
            title.right().saturating_sub(1),
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PanelCloseHover {
    target: PanelCloseTarget,
    left_at: Option<Instant>,
}

impl PanelCloseHover {
    fn strength(self, now: Instant) -> f32 {
        self.left_at.map_or(1.0, |left_at| {
            1.0 - (now.saturating_duration_since(left_at).as_secs_f32() / CLOSE_FADE.as_secs_f32())
                .min(1.0)
        })
    }
}

impl App {
    /// A sheet owns its cells even when a dock happens to lie beneath it.
    fn dock_close_available(&self) -> bool {
        self.tab_return.is_none()
            && !matches!(self.pointer, Some(Pointer::Tab(_)))
            && self.help.is_none()
            && self.menu.is_none()
            && self.panel.is_none()
            && self.jobs_panel.is_none()
            && self.export_sheet.is_none()
            && self.settings_sheet.is_none()
            && self.theme_picker.is_none()
            && self.theme_editor.is_none()
            && self.set_prompt.is_none()
            && !self.viz_docks.iter().flatten().any(VizPanel::asking)
            && !self.log_panel.as_ref().is_some_and(|panel| !panel.sticky)
    }

    /// Use the exact sub-rectangles the panel painters use for their titles.
    fn dock_close_target(&self, kind: PanelKind, viz: Option<usize>) -> Option<PanelCloseTarget> {
        match kind {
            PanelKind::Reference => {
                let area = self.regions.reference;
                if self.reference_panel.is_none() || area.width < 12 || area.height < 4 {
                    return None;
                }
                let inner = inner_area(area);
                PanelCloseTarget::at_end(kind, None, Rect::new(inner.x, inner.y, inner.width, 1))
            }
            PanelKind::Log => {
                let area = self.regions.log;
                if !self.log_is_docked() || area.is_empty() {
                    return None;
                }
                let (sheet, _) = LogPanelView::geometry(area, self.log_extent())?;
                let title = Rect::new(sheet.x + 2, sheet.y, sheet.width.saturating_sub(4), 1);
                PanelCloseTarget::at_end(kind, None, title)
            }
            PanelKind::Set => {
                let panel = self.set_panel.as_ref()?;
                if self.regions.sidebar_hidden {
                    return None;
                }
                let parts = SetPanel::docked_parts(self.regions.sidebar, panel.on_right)?;
                PanelCloseTarget::at_end(kind, None, parts.title)
            }
            PanelKind::Viz => {
                let index = viz?;
                let panel = self.viz_docks.get(index)?.as_ref()?;
                let parts = VizPanel::parts(self.regions.viz[index], panel.edge)?;
                let title = if parts.title.is_empty() {
                    parts.hint
                } else {
                    parts.title
                };
                PanelCloseTarget::at_end(kind, Some(index), title)
            }
            PanelKind::Mixer => {
                let panel = self.mixer_panel?;
                let parts = super::super::mixer_panel::parts(self.regions.mixer, panel.edge)?;
                let title = Rect::new(
                    parts.rule.x + 2,
                    parts.rule.y,
                    parts.rule.width.saturating_sub(3),
                    1,
                );
                PanelCloseTarget::at_end(kind, None, title)
            }
            PanelKind::Memory => {
                self.memory_dock?;
                let area = self.regions.memory;
                if area.width < 8 || area.height < 3 {
                    return None;
                }
                let title = Rect::new(area.x + 2, area.y, area.width.saturating_sub(3), 1);
                PanelCloseTarget::new(
                    CloseItem::Dock(kind, None),
                    title,
                    area.right().saturating_sub(3),
                )
            }
            PanelKind::Knobs => {
                self.knobs_panel.as_ref()?;
                let title = super::super::knobs_panel::parts(self.regions.knobs)?.title;
                PanelCloseTarget::at_end(kind, None, title)
            }
            PanelKind::Outline => {
                self.outline_panel.as_ref()?;
                let title = super::super::outline_panel::parts(self.regions.outline)?.title;
                PanelCloseTarget::at_end(kind, None, title)
            }
            PanelKind::Collab => {
                if !self.collab_panel_visible() {
                    return None;
                }
                let data = self.collab_panel_data()?;
                let parts = super::super::collab_panel::parts(self.regions.collab, &data)?;
                PanelCloseTarget::new(CloseItem::Dock(kind, None), parts.title, parts.close.x)
            }
            _ => None,
        }
    }

    fn score_close_at(&self, x: u16, y: u16) -> Option<PanelCloseTarget> {
        if self.strip_mode != SceneStripMode::Idle
            || self.pane_keys.is_some()
            || !matches!(self.pointer, None | Some(Pointer::Close(_)))
            || self.reference_panel.is_some() && within(self.regions.reference, x, y)
            || self
                .set_panel
                .as_ref()
                .is_some_and(|panel| panel.contains(self.regions.sidebar, self.frame, x, y))
        {
            return None;
        }
        if let Some((index, tab)) = self.scene_chip_at(x, y) {
            let id = self.scenes.scenes().get(index)?.id;
            if self.tab_slide.is_some()
                || self
                    .scene_capabilities(id)
                    .allows(LocalOnly::CloseScene)
                    .is_err()
            {
                return None;
            }
            return PanelCloseTarget::new(CloseItem::Tab(id), tab, tab.right() - 2);
        }
        if self.panes.len() < 2 || self.panes.len() != self.regions.pane_count {
            return None;
        }
        let index = self.pane_at(x, y)?;
        let pane = &self.regions.panes[index];
        let width = self.regions.pane_title_text_width(pane);
        if width == 0 || !within(pane.title, x, y) {
            return None;
        }
        PanelCloseTarget::new(
            CloseItem::Pane(self.panes[index].scene),
            pane.title,
            pane.title.x + width + 1,
        )
    }

    fn close_at(&self, x: u16, y: u16) -> Option<PanelCloseTarget> {
        if !self.dock_close_available() {
            return None;
        }
        if self.reference_on_top() && within(self.regions.reference, x, y) {
            return self
                .dock_close_target(PanelKind::Reference, None)
                .filter(|target| target.title.contains((x, y).into()));
        }
        for kind in [
            PanelKind::Reference,
            PanelKind::Log,
            PanelKind::Memory,
            PanelKind::Set,
            PanelKind::Mixer,
            PanelKind::Knobs,
            PanelKind::Outline,
            PanelKind::Collab,
        ] {
            if let Some(target) = self.dock_close_target(kind, None)
                && target.title.contains((x, y).into())
            {
                return Some(target);
            }
        }
        for index in 0..DOCKS {
            if let Some(target) = self.dock_close_target(PanelKind::Viz, Some(index))
                && target.title.contains((x, y).into())
            {
                return Some(target);
            }
        }
        self.score_close_at(x, y)
    }

    fn close_target_is_current(&self, target: PanelCloseTarget) -> bool {
        self.dock_close_available()
            && match target.item {
                CloseItem::Dock(kind, viz) => self.dock_close_target(kind, viz),
                CloseItem::Tab(_) | CloseItem::Pane(_) => {
                    self.score_close_at(target.mark.0, target.mark.1)
                }
            } == Some(target)
    }

    pub(super) fn track_dock_close_hover(&mut self, x: u16, y: u16, now: Instant) {
        let over = self.close_at(x, y);
        if !self.ui_settings.animation && over.is_none() {
            self.dirty_frame |= self.panel_close_hover.take().is_some();
            return;
        }
        match (self.panel_close_hover.as_mut(), over) {
            (Some(hover), Some(target)) if hover.target == target => {
                if hover.left_at.take().is_some() {
                    self.dirty_frame = true;
                }
            }
            (_, Some(target)) => {
                self.panel_close_hover = Some(PanelCloseHover {
                    target,
                    left_at: None,
                });
                self.dirty_frame = true;
            }
            (Some(hover), None) if hover.left_at.is_none() => {
                hover.left_at = Some(now);
                self.dirty_frame = true;
            }
            _ => {}
        }
    }

    pub(super) fn advance_dock_close_hover(&mut self, now: Instant) -> bool {
        let Some(hover) = self.panel_close_hover else {
            return false;
        };
        if !self.close_target_is_current(hover.target)
            || (!self.ui_settings.animation && hover.left_at.is_some())
            || hover.strength(now) <= 0.0
        {
            self.panel_close_hover = None;
            self.dirty_frame = true;
            return false;
        }
        hover.left_at.is_some()
    }

    pub(super) fn click_dock_close(&mut self, x: u16, y: u16) -> bool {
        let Some(target) = self.close_at(x, y) else {
            return false;
        };
        if !target.hit.contains((x, y).into()) {
            return false;
        }
        let CloseItem::Dock(kind, viz) = target.item else {
            // A first tap with no preceding hover still selects or drags.
            if !self
                .panel_close_hover
                .is_some_and(|hover| hover.left_at.is_none() && hover.target == target)
            {
                return false;
            }
            self.pointer = Some(Pointer::Close(target));
            return true;
        };
        if let Some(index) = viz {
            self.viz_focus = index;
        }
        self.panel_close_hover = None;
        match kind {
            // These switches also keep the user's dock choice for restart.
            PanelKind::Set => self.toggle_set_panel(),
            PanelKind::Log => {
                self.focus_panel(PanelKind::Log);
                self.toggle_log_panel();
            }
            kind => self.close_panel(kind),
        }
        self.pointer = Some(Pointer::Panel);
        true
    }

    pub(super) fn release_close(&mut self, target: PanelCloseTarget, x: u16, y: u16) {
        self.panel_close_hover = None;
        self.dirty_frame = true;
        if !within(target.hit, x, y) || !self.close_target_is_current(target) {
            return;
        }
        match target.item {
            CloseItem::Tab(id) => self.close_tab(id),
            CloseItem::Pane(id) => {
                if let Some(index) = self.panes.position(id) {
                    self.close_pane_at(index);
                }
            }
            CloseItem::Dock(..) => {}
        }
    }

    pub(super) fn dock_close_hit(&self, x: u16, y: u16) -> bool {
        self.close_at(x, y)
            .is_some_and(|target| target.hit.contains((x, y).into()))
    }

    pub(super) fn paint_dock_close(&self, buffer: &mut Buffer, now: Instant) {
        let Some(hover) = self.panel_close_hover else {
            return;
        };
        if !self.close_target_is_current(hover.target) {
            return;
        }
        let strength = hover.strength(now);
        if strength <= 0.0 {
            return;
        }
        if let Some(cell) = buffer.cell_mut(hover.target.mark) {
            let ink = match hover.target.item {
                CloseItem::Tab(_) => cell.fg,
                _ => self.theme.muted,
            };
            let foreground = super::super::theme::mix(cell.bg, ink, strength);
            cell.set_symbol("×").set_fg(foreground);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::support::{app_over, mouse, press};

    #[test]
    fn a_tap_selects_but_the_hover_mark_saves_and_closes_the_named_tab() {
        let directory = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(directory.path());
        app.new_scene(false);
        app.features.pixel_mouse = false;
        app.frame = Rect::new(0, 0, 120, 30);
        app.regions = view::regions(app.frame, false, 1, false, false, None, None);
        let first = |app: &App| view::scene_strip_hits(app.regions.scenes, &app.scene_chips())[0];
        let click = |app: &mut App| {
            let tab = first(app);
            for kind in [
                MouseEventKind::Down(MouseButton::Left),
                MouseEventKind::Up(MouseButton::Left),
            ] {
                mouse(app, kind, tab.right() - 2, tab.y);
            }
        };
        click(&mut app);
        assert_eq!(app.scenes.current_index(), 0);
        press(&mut app, KeyCode::Char('z'), KeyModifiers::NONE);
        app.select_scene(1);
        let current = app.scenes.current().id;
        let tab = first(&app);
        mouse(&mut app, MouseEventKind::Moved, tab.x, tab.y);
        let mut buffer = Buffer::empty(app.frame);
        app.paint_dock_close(&mut buffer, Instant::now());
        assert_eq!(buffer[(tab.right() - 2, tab.y)].symbol(), "×");
        click(&mut app);
        assert_eq!(app.scenes.score_count(), 1);
        assert_eq!(app.scenes.current().id, current);
        let saved = std::fs::read_to_string(directory.path().join("first.strudel")).unwrap();
        assert!(saved.contains('z'));
    }

    #[test]
    fn a_docked_title_shows_its_close_mark_only_on_hover_and_click_closes_it() {
        let directory = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(directory.path());
        app.open_set_panel(false);
        app.regions.sidebar = Rect::new(0, 0, 30, 12);
        app.regions.sidebar_side = view::Side::Left;
        let target = app
            .dock_close_target(PanelKind::Set, None)
            .expect("docked title");
        let now = Instant::now();
        let mut frame = Buffer::empty(Rect::new(0, 0, 30, 12));
        app.paint_dock_close(&mut frame, now);
        assert_ne!(frame.cell(target.mark).expect("title cell").symbol(), "×");

        app.track_dock_close_hover(target.title.x, target.title.y, now);
        app.paint_dock_close(&mut frame, now);
        assert_eq!(frame.cell(target.mark).expect("title cell").symbol(), "×");

        app.track_dock_close_hover(50, 50, now);
        assert!(app.advance_dock_close_hover(now + Duration::from_secs(1)));
        let mut fading = Buffer::empty(Rect::new(0, 0, 30, 12));
        app.paint_dock_close(&mut fading, now + Duration::from_secs(1));
        assert_eq!(fading.cell(target.mark).expect("title cell").symbol(), "×");
        assert!(!app.advance_dock_close_hover(now + CLOSE_FADE));
        let mut gone = Buffer::empty(Rect::new(0, 0, 30, 12));
        app.paint_dock_close(&mut gone, now + CLOSE_FADE);
        assert_ne!(gone.cell(target.mark).expect("title cell").symbol(), "×");

        app.track_dock_close_hover(target.mark.0, target.mark.1, now);
        assert!(app.click_dock_close(target.mark.0, target.mark.1));
        assert!(app.set_panel.is_none());
    }
}
