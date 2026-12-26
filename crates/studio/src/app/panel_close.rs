//! A close mark shared by the docked panels. Its title row owns the hover;
//! each panel still owns the action that puts it away.

use super::*;

const CLOSE_FADE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PanelCloseTarget {
    kind: PanelKind,
    viz: Option<usize>,
    title: Rect,
    mark: (u16, u16),
    hit: Rect,
}

impl PanelCloseTarget {
    fn new(kind: PanelKind, viz: Option<usize>, title: Rect, mark_x: u16) -> Option<Self> {
        if title.is_empty() || title.width < 5 || !title.contains((mark_x, title.y).into()) {
            return None;
        }
        let hit_x = mark_x.saturating_sub(1).max(title.x);
        Some(Self {
            kind,
            viz,
            title,
            mark: (mark_x, title.y),
            hit: Rect::new(hit_x, title.y, mark_x - hit_x + 1, 1),
        })
    }

    fn at_end(kind: PanelKind, viz: Option<usize>, title: Rect) -> Option<Self> {
        Self::new(kind, viz, title, title.right().saturating_sub(1))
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
        self.help.is_none()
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
                PanelCloseTarget::new(kind, None, title, area.right().saturating_sub(3))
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
                PanelCloseTarget::new(kind, None, parts.title, parts.close.x)
            }
            _ => None,
        }
    }

    fn dock_close_at(&self, x: u16, y: u16) -> Option<PanelCloseTarget> {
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
        None
    }

    pub(super) fn track_dock_close_hover(&mut self, x: u16, y: u16, now: Instant) {
        let over = self.dock_close_at(x, y);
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
        if !self.dock_close_available()
            || self.dock_close_target(hover.target.kind, hover.target.viz) != Some(hover.target)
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
        let Some(target) = self.dock_close_at(x, y) else {
            return false;
        };
        if !target.hit.contains((x, y).into()) {
            return false;
        }
        if let Some(index) = target.viz {
            self.viz_focus = index;
        }
        self.panel_close_hover = None;
        match target.kind {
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

    pub(super) fn dock_close_hit(&self, x: u16, y: u16) -> bool {
        self.dock_close_at(x, y)
            .is_some_and(|target| target.hit.contains((x, y).into()))
    }

    pub(super) fn paint_dock_close(&self, buffer: &mut Buffer, now: Instant) {
        let Some(hover) = self.panel_close_hover else {
            return;
        };
        if !self.dock_close_available()
            || self.dock_close_target(hover.target.kind, hover.target.viz) != Some(hover.target)
        {
            return;
        }
        let strength = hover.strength(now);
        if strength <= 0.0 {
            return;
        }
        if let Some(cell) = buffer.cell_mut(hover.target.mark) {
            let foreground = super::super::theme::mix(cell.bg, self.theme.muted, strength);
            cell.set_symbol("×").set_fg(foreground);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::support::app_over;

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
