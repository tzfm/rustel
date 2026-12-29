//! Dock a tab by scene identity. Preview and release use the same proposed
//! grid. Editors, play state and the current layout stay put during a drag.

use super::{App, Pane, Panes, Rect, SceneId, view, within};
use view::Toward;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) struct DockTarget {
    pub(in crate::app) scene: SceneId,
    pub(in crate::app) edge: Option<Toward>,
}

impl Panes {
    fn visible_layout(
        &self,
        regions: &view::StudioRegions,
    ) -> impl Iterator<Item = (SceneId, Rect)> {
        self.iter()
            .zip(&regions.panes)
            .filter_map(|(pane, region)| {
                (!region.area.is_empty()).then_some((pane.scene, region.area))
            })
    }
}

impl App {
    pub(in crate::app) fn dock_blocked_at(&self, x: u16, y: u16) -> bool {
        if self.replay_view.is_some()
            || self.menu.is_some()
            || self.help.is_some()
            || self.panel.is_some()
            || self.set_prompt.is_some()
            || self.smart_action.is_some()
            || self.replay_edit.is_some()
            || self.precision_slider_view().is_some()
            || self
                .viz_docks
                .iter()
                .flatten()
                .any(super::super::VizPanel::asking)
        {
            return true;
        }
        let mut covers = Vec::new();
        self.add_sheet_rects(&mut covers);
        within(self.regions.reference, x, y)
            || within(self.regions.sidebar, x, y)
            || covers.into_iter().any(|rect| within(rect, x, y))
    }

    pub(in crate::app) fn dock_target_at(&self, x: u16, y: u16) -> Option<DockTarget> {
        if !within(self.regions.pane_body, x, y) || self.dock_blocked_at(x, y) {
            return None;
        }
        let (index, pane) = self
            .regions
            .panes
            .iter()
            .take(self.panes.len())
            .enumerate()
            .find(|(_, pane)| within(pane.area, x, y))?;
        let area = pane.area;
        // The nearest outer quarter wins. Compare fractions of the pane so
        // the top and bottom of a wide editor are as easy to hit as its sides.
        let edges = [
            (x - area.x, area.width, Toward::Left),
            (area.right() - x - 1, area.width, Toward::Right),
            (y - area.y, area.height, Toward::Up),
            (area.bottom() - y - 1, area.height, Toward::Down),
        ];
        let edge = edges
            .into_iter()
            .filter(|&(distance, span, _)| distance.saturating_mul(4) < span)
            .min_by_key(|&(distance, span, _)| u32::from(distance) * 65536 / u32::from(span))
            .map(|(_, _, direction)| direction);
        Some(DockTarget {
            scene: self.panes[index].scene,
            edge,
        })
    }

    /// Give the remaining scores the vacated space without touching an editor,
    /// the playing scene or the grid used for hit testing.
    pub(in crate::app) fn layout_without(
        &self,
        source: SceneId,
    ) -> Option<(Panes, view::StudioRegions)> {
        let from = self.panes.position(source)?;
        if self.panes.len() == 1 {
            return None;
        }
        let mut panes = Panes {
            list: self.panes.iter().map(|p| Pane::on(p.scene)).collect(),
            focused: self.panes.focused(),
            playing: self.panes.playing(),
            zoomed: false,
            cap: self.panes.cap,
            shares: self.panes.shares,
            row_break: self.panes.row_break,
        };
        panes.remove(from);
        let top = self.panes.grid().top_row(self.panes.len());
        let top = top - usize::from(from < top);
        panes.row_break = Some(if top == 0 { panes.len() } else { top });
        let regions = self.regions_for(self.frame, panes.grid());
        Some((panes, regions))
    }

    pub(in crate::app) fn placement(
        &self,
        source: SceneId,
        target: DockTarget,
    ) -> Result<Option<(Panes, view::StudioRegions)>, &'static str> {
        let gone = "tab or pane closed";
        if self.replay_view.is_some() || self.scenes.get(source).is_none() {
            return Err(gone);
        }
        let at = self.panes.position(target.scene).ok_or(gone)?;
        let mut scenes = self.panes.scenes();
        let mut grid = self.panes.grid();
        let old_shares = grid.shares;
        let from = self.panes.position(source);
        let mut kept_shares = false;
        if let Some(edge) = target.edge {
            let mut top = grid.top_row(scenes.len());
            let mut at = at;
            if let Some(from) = from {
                if from == at {
                    // A keyboard user first selected this tab. Bring the
                    // previous score back alongside it, just as an edge
                    // drop from the strip would have done.
                    let Some(other) = self
                        .scene_visits
                        .iter()
                        .copied()
                        .chain(self.scenes.scenes().iter().map(|s| s.id))
                        .find(|&id| !self.panes.shows(id) && self.scenes.get(id).is_some())
                    else {
                        return Ok(None);
                    };
                    scenes[at] = other;
                } else {
                    scenes.remove(from);
                    top -= usize::from(from < top);
                    if top == 0 {
                        top = scenes.len();
                    }
                    at -= usize::from(from < at);
                }
            }
            if scenes.len() >= self.panes.cap {
                return Err("pane limit reached");
            }
            top = place_at_edge(&mut scenes, top, at, source, edge);
            grid = view::PaneGrid::even(scenes.len());
            if from.is_some() && scenes.len() == self.panes.len() {
                grid.shares = old_shares;
                kept_shares = true;
            }
            grid.row_break = Some(top);
        } else if let Some(from) = from {
            scenes.swap(from, at);
        } else {
            scenes[at] = source;
        }
        grid.focused = scenes.iter().position(|&id| id == source).ok_or(gone)?;
        let mut regions = self.regions_for(self.frame, grid);
        if kept_shares && regions.hidden_panes > 0 {
            grid.shares = view::PaneShares::EVEN;
            regions = self.regions_for(self.frame, grid);
        }
        let area = regions.panes[grid.focused].area;
        if area.is_empty() || (target.edge.is_some() && regions.hidden_panes > 0) {
            return Err("no room to dock here");
        }
        let playing = self.panes.playing().map(|i| self.panes[i].scene);
        let panes = Panes {
            playing: playing.and_then(|id| scenes.iter().position(|&scene| scene == id)),
            list: scenes.into_iter().map(Pane::on).collect(),
            row_break: grid.row_break,
            focused: grid.focused,
            shares: grid.shares,
            zoomed: grid.zoomed,
            cap: self.panes.cap,
        };
        // Compare what is on screen. A hidden swap or an explicit row
        // break at the default edge must not move focus or save a new grid.
        if panes
            .visible_layout(&regions)
            .eq(self.panes.visible_layout(&self.regions))
        {
            return Ok(None);
        }
        Ok(Some((panes, regions)))
    }

    fn apply_dock(&mut self, panes: Panes, regions: view::StudioRegions) {
        self.panes = panes;
        self.dock_viewports(&regions);
        self.status.clear();
        self.focus_pane(self.panes.focused());
        self.save_manifest_soon();
    }

    pub(in crate::app) fn undock_pane(&mut self, source: SceneId) -> bool {
        let Some((panes, regions)) = self.layout_without(source) else {
            return false;
        };
        self.pane_landing = None;
        self.apply_dock(panes, regions);
        true
    }

    pub(in crate::app) fn dock_tab(&mut self, source: SceneId, target: DockTarget) -> bool {
        self.dirty_frame = true;
        match self.placement(source, target) {
            Ok(Some((panes, regions))) => {
                self.pane_landing = self
                    .ui_settings
                    .animation
                    .then(|| (source, std::time::Instant::now()));
                self.apply_dock(panes, regions);
                true
            }
            Ok(None) => false,
            Err(reason) => {
                self.status = reason.into();
                false
            }
        }
    }
}

/// Rows span the editor. A side drop splits the target row. A vertical
/// drop uses the other row, moving the target across if it is at the
/// outside edge. Keep the pair in the same column where possible.
fn place_at_edge(
    scenes: &mut Vec<SceneId>,
    top: usize,
    at: usize,
    source: SceneId,
    edge: Toward,
) -> usize {
    let in_top = at < top;
    match edge {
        Toward::Left | Toward::Right => {
            scenes.insert(at + usize::from(edge == Toward::Right), source);
            top + usize::from(in_top)
        }
        Toward::Up | Toward::Down => {
            let above = edge == Toward::Up;
            if top == scenes.len() {
                if above {
                    scenes.insert(0, source);
                    return 1;
                }
                scenes.push(source);
                return top;
            }
            let across = if above == in_top {
                std::mem::replace(&mut scenes[at], source)
            } else {
                source
            };
            // Pick the column under the target's midpoint even when
            // the two rows have different numbers of panes.
            let bottom = scenes.len() - top;
            let opposite = |column, here, there| (2 * column + 1) * (there + 1) / (2 * here);
            if in_top {
                scenes.insert(top + opposite(at, top, bottom), across);
                top
            } else {
                scenes.insert(opposite(at - top, bottom, top), across);
                top + 1
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::support::{app_over, app_over_score, mouse};
    use crate::app::{MouseButton, MouseEventKind};

    #[test]
    fn docking_across_uneven_rows_keeps_the_scores_aligned() {
        let mut ids = (0..5).map(SceneId).collect::<Vec<_>>();
        let top = place_at_edge(&mut ids, 2, 1, SceneId(5), Toward::Down);
        let mut grid = view::PaneGrid::even(ids.len());
        grid.row_break = Some(top);
        let laid = view::pane_areas(Rect::new(0, 0, 240, 40), grid);
        let area = |scene| laid.areas[ids.iter().position(|id| *id == scene).unwrap()];
        let (above, below) = (area(SceneId(1)), area(SceneId(5)));
        assert_eq!(above.bottom(), below.y);
        assert!(above.x < below.right() && below.x < above.right());
    }

    #[test]
    fn help_over_the_editor_blocks_a_dock_target() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = app_over(directory.path());
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        terminal
            .draw(|frame| app.paint_into(frame, std::time::Instant::now()).unwrap())
            .unwrap();
        let editor = app.regions.panes[0].editor;
        let (x, y) = (editor.x + editor.width / 2, editor.y + editor.height / 2);
        assert!(app.dock_target_at(x, y).is_some());
        app.toggle_help();
        assert!(app.dock_target_at(x, y).is_none());
    }

    #[test]
    fn a_swap_keeps_the_scrolled_score_at_the_previewed_line() {
        let directory = tempfile::tempdir().unwrap();
        let score = format!("// first\n{}// line 25\n", "\n".repeat(23));
        let mut app = app_over_score(directory.path(), &score);
        app.ui_settings.animation = false;
        app.features.pixel_mouse = false;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 40)).unwrap();
        let mut first_row = |app: &mut App, pane: usize| {
            terminal
                .draw(|frame| app.paint_into(frame, std::time::Instant::now()).unwrap())
                .unwrap();
            let area = app.regions.panes[pane].editor;
            let frame = terminal.backend().buffer();
            (area.x..area.right())
                .map(|x| frame[(x, area.y)].symbol())
                .collect::<String>()
        };
        first_row(&mut app, 0);
        app.open_pane();
        first_row(&mut app, 0);
        app.resize_pane_width(true);
        assert!(first_row(&mut app, 0).contains("// first"));
        let left = app.regions.panes[0].editor;
        let right = app.regions.panes[1].editor;
        assert_ne!(left.width, right.width);
        let (x, y) = (left.x + left.width / 2, left.y + left.height / 2);
        for _ in 0..8 {
            mouse(&mut app, MouseEventKind::ScrollDown, x, y);
        }
        assert!(first_row(&mut app, 0).contains("// line 25"));
        assert_eq!(app.panes.focused(), 1);

        let title = app.regions.panes[1].title;
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            title.x + 2,
            title.y,
        );
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x, y);
        assert!(first_row(&mut app, 1).contains("// line 25"));
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x, y);
        assert!(first_row(&mut app, 1).contains("// line 25"));
        assert_eq!(app.panes.focused(), 0);

        // Both sides of a moving divider keep their own scroll positions.
        let before = app.regions.panes[1].area.width;
        app.resize_pane_width(true);
        assert!(first_row(&mut app, 1).contains("// line 25"));
        let edge = app.regions.panes[1].area;
        assert!(edge.width < before);

        app.focus_pane(1);
        let y = edge.y + 4;
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            edge.x + 1,
            y,
        );
        mouse(
            &mut app,
            MouseEventKind::Drag(MouseButton::Left),
            edge.x - 3,
            y,
        );
        assert!(first_row(&mut app, 1).contains("// line 25"));
        mouse(
            &mut app,
            MouseEventKind::Up(MouseButton::Left),
            edge.x - 5,
            y,
        );
        assert!(first_row(&mut app, 1).contains("// line 25"));
        assert_eq!(app.regions.panes[1].area.width, edge.width + 6);
    }

    #[test]
    fn moving_a_visible_pane_keeps_resized_borders() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = app_over(directory.path());
        let source = app.scenes.current().id;
        app.new_scene(false);
        let target = app.scenes.current().id;
        app.select_scene(0);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 40)).unwrap();
        let mut paint = |app: &mut App| {
            terminal
                .draw(|frame| app.paint_into(frame, std::time::Instant::now()).unwrap())
                .unwrap();
        };
        paint(&mut app);
        app.open_pane();
        paint(&mut app);
        app.focus_pane(0);
        app.resize_pane_width(true);
        let width = app.unzoomed_panes().areas[0].width;
        let shares = app.panes.grid().shares;
        assert!(width > app.unzoomed_panes().areas[1].width);

        app.dock_tab(
            source,
            DockTarget {
                scene: target,
                edge: Some(Toward::Right),
            },
        );
        paint(&mut app);
        assert_eq!(app.panes.scenes(), [target, source]);
        assert_eq!(app.panes.grid().shares, shares);
        assert_eq!(app.regions.panes[0].area.width, width);
    }
}
