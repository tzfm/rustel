//! Dock a tab by scene identity. Preview and release use the same proposed
//! grid. Editors, play state and the current layout stay put during a drag.

use super::{App, Pane, Rect, SceneId, view, within};
use view::Toward;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) struct DockTarget {
    pub(in crate::app) scene: SceneId,
    pub(in crate::app) edge: Option<Toward>,
}

struct Placement {
    scenes: Vec<SceneId>,
    grid: view::PaneGrid,
    area: Rect,
}

/// The proposed pane's exact region and colour slot in the resulting grid.
pub(in crate::app) struct DockPreview {
    pub(in crate::app) area: Rect,
    pub(in crate::app) pane: usize,
}

impl App {
    pub(in crate::app) fn dock_target_at(&self, x: u16, y: u16) -> Option<DockTarget> {
        if self.menu.is_some()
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
            return None;
        }
        if !within(self.regions.pane_body, x, y) {
            return None;
        }
        let mut covers = Vec::new();
        self.add_sheet_rects(&mut covers);
        if within(self.regions.reference, x, y)
            || within(self.regions.sidebar, x, y)
            || covers.into_iter().any(|rect| within(rect, x, y))
        {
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

    fn placement(&self, source: SceneId, target: DockTarget) -> Result<Placement, &'static str> {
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
                    let other = self
                        .scene_visits
                        .iter()
                        .copied()
                        .chain(self.scenes.scenes().iter().map(|s| s.id))
                        .find(|&id| !self.panes.shows(id) && self.scenes.get(id).is_some())
                        .ok_or("open a second tab to split this pane")?;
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
        Ok(Placement { scenes, grid, area })
    }

    pub(in crate::app) fn dock_preview(
        &self,
        source: SceneId,
        target: DockTarget,
    ) -> Result<DockPreview, &'static str> {
        self.placement(source, target).map(|placement| DockPreview {
            area: placement.area,
            pane: placement.grid.focused,
        })
    }

    pub(in crate::app) fn dock_tab(&mut self, source: SceneId, target: DockTarget) {
        match self.placement(source, target) {
            Ok(Placement { scenes, grid, .. }) => {
                let playing = self.panes.playing().map(|i| self.panes[i].scene);
                self.panes.list = scenes.into_iter().map(Pane::on).collect();
                self.panes.playing = playing.and_then(|id| self.panes.position(id));
                self.panes.row_break = grid.row_break;
                self.panes.shares = grid.shares;
                self.panes.zoomed = grid.zoomed;
                self.focus_pane(grid.focused);
                self.sync_reference_compat();
                self.save_manifest_soon();
                self.status = format!(
                    "{} in pane {}",
                    self.scenes.current().name(),
                    grid.focused + 1
                );
            }
            Err(reason) => self.status = reason.into(),
        }
        self.dirty_frame = true;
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
    use crate::app::tests::support::app_over;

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
