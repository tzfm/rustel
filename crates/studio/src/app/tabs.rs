//! Tab and pane-title gestures. Hold the identity of a scene, never a borrowed editor
//! or a strip index that an incoming collaboration event can invalidate.

use super::{
    App, Duration, Event, Focus, Instant, KeyCode, KeyEventKind, KeyModifiers, Panes, Pointer,
    Rect, SceneId, SceneStripMode, panes::DockTarget, view, within,
};
use view::Toward;

/// A few frames at Studio's normal rate. The event loop paces the slide.
const SLIDE: Duration = Duration::from_millis(130);

pub(super) struct PaneSlide {
    started: Option<Instant>,
    paths: Vec<PanePath>,
}

struct PanePath {
    scene: SceneId,
    from: Rect,
    to: Rect,
}

impl PanePath {
    fn area(&self, progress: f32) -> Rect {
        let cell = |a, b| view::slide_cell(a, b, progress);
        let x = cell(self.from.x, self.to.x);
        let y = cell(self.from.y, self.to.y);
        Rect::new(
            x,
            y,
            cell(self.from.right(), self.to.right()) - x,
            cell(self.from.bottom(), self.to.bottom()) - y,
        )
    }
}

impl PaneSlide {
    fn matches(&self, panes: &Panes, regions: &view::StudioRegions) -> bool {
        self.paths.len() == panes.len()
            && self
                .paths
                .iter()
                .enumerate()
                .all(|(i, path)| path.scene == panes[i].scene && path.to == regions.panes[i].area)
    }

    fn progress(&self, now: Instant) -> f32 {
        self.started.map_or(1.0, |at| slide_progress(at, now))
    }
}

fn slide_progress(started: Instant, now: Instant) -> f32 {
    (now.saturating_duration_since(started).as_secs_f32() / SLIDE.as_secs_f32()).min(1.0)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct TabGrab {
    source: SceneId,
    press: u16,
    offset: u16,
    dragging: bool,
    dock: Option<DockTarget>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PaneGrab {
    source: SceneId,
    press: (u16, u16),
    dragging: bool,
    dock: Option<DockTarget>,
}

impl PaneGrab {
    pub(super) fn new(source: SceneId, x: u16, y: u16) -> Self {
        Self {
            source,
            press: (x, y),
            dragging: false,
            dock: None,
        }
    }

    fn moved(self, x: u16, y: u16) -> bool {
        u32::from(self.press.0.abs_diff(x)) + u32::from(self.press.1.abs_diff(y)) >= 2
    }
}

#[derive(Clone, Copy)]
pub(super) enum PaneKeys {
    Dock { source: SceneId, target: DockTarget },
    Resize,
    Swap { source: SceneId, target: SceneId },
}

impl App {
    pub(super) fn press_tab(&mut self, x: u16, y: u16) {
        if self.replay_view.is_some() {
            return;
        }
        let Some((index, hit)) = self.scene_chip_at(x, y) else {
            return;
        };
        if self.strip_mode != SceneStripMode::Idle {
            self.select_scene(index);
            return;
        }
        self.tab_slide = None;
        // A click selects on release. Until then the old pane must stay
        // available as the target of a split.
        self.pointer = Some(Pointer::Tab(TabGrab {
            source: self.scenes.scenes()[index].id,
            press: x,
            offset: x - hit.x,
            dragging: false,
            dock: None,
        }));
    }

    fn tab_slot(&self, from: usize, x: u16) -> Option<usize> {
        let count = self.scenes.score_count();
        if from >= count {
            return None;
        }
        view::scene_strip_layout(self.regions.scenes, &self.scene_chips())
            .drop_index(from, x)
            .map(|i| i.min(count - 1))
    }

    pub(super) fn drag_tab(&mut self, mut grab: TabGrab, x: u16, y: u16) {
        let Some(from) = self.scenes.index_of(grab.source) else {
            self.end_pointer_gesture();
            return;
        };
        let on_strip = within(self.regions.scenes, x, y);
        if !grab.dragging && on_strip && grab.press.abs_diff(x) < 2 {
            return;
        }
        grab.dragging = true;
        grab.dock = self.dock_target_at(x, y);
        if on_strip && let Some(to) = self.tab_slot(from, x) {
            self.slide_tab(from, to, Some(x.saturating_sub(grab.offset)));
        } else {
            self.tab_slide = None;
        }
        self.pointer = Some(Pointer::Tab(grab));
        self.dirty_frame = true;
    }

    pub(super) fn release_tab(&mut self, grab: TabGrab, x: u16, y: u16) {
        self.tab_slide = None;
        self.dirty_frame = true;
        let Some(from) = self.scenes.index_of(grab.source) else {
            return;
        };
        if within(self.regions.scenes, x, y) {
            if !grab.dragging && grab.press.abs_diff(x) < 2 {
                self.select_scene(from);
            } else if let Some(to) = self.tab_slot(from, x) {
                self.reorder_tab(from, to);
            }
        } else if let Some(target) = self.dock_target_at(x, y) {
            self.dock_tab(grab.source, target);
        }
    }

    pub(super) fn drag_pane_title(&mut self, mut grab: PaneGrab, x: u16, y: u16) {
        if !self.panes.shows(grab.source) {
            self.end_pointer_gesture();
            return;
        }
        if !grab.dragging && !grab.moved(x, y) {
            return;
        }
        grab.dragging = true;
        grab.dock = self
            .dock_target_at(x, y)
            .filter(|target| target.scene != grab.source);
        self.pointer = Some(Pointer::PaneTitle(grab));
        self.dirty_frame = true;
    }

    pub(super) fn release_pane_title(&mut self, grab: PaneGrab, x: u16, y: u16) {
        if !grab.dragging && !grab.moved(x, y) {
            return;
        }
        self.dirty_frame = true;
        let Some(target) = self
            .dock_target_at(x, y)
            .filter(|target| target.scene != grab.source)
        else {
            return;
        };
        self.dock_tab(grab.source, target);
    }

    pub(super) fn can_step_tab(&self, step: isize) -> bool {
        self.replay_view.is_none()
            && self.scenes.current().is_score()
            && self
                .scenes
                .current_index()
                .checked_add_signed(step)
                .is_some_and(|to| to < self.scenes.score_count())
    }

    pub(super) fn step_tab(&mut self, step: isize) {
        let from = self.scenes.current_index();
        let to = from.saturating_add_signed(step);
        if self.reorder_tab(from, to) && self.ui_settings.animation {
            self.slide_tab(from, to, None);
        }
    }

    fn reorder_tab(&mut self, from: usize, to: usize) -> bool {
        let moved = self.replay_view.is_none() && self.scenes.move_tab(from, to);
        if moved {
            self.refresh_set_panel(None);
            self.save_manifest_soon();
            self.status = format!("{} · tab {}", self.scenes.scenes()[to].name(), to + 1);
        } else {
            self.status = "tab stays here".into();
        }
        self.dirty_frame = true;
        moved
    }

    fn slide_tab(&mut self, from: usize, to: usize, grab_x: Option<u16>) {
        let mut previous = from;
        if let Some((_, slide)) = &mut self.tab_slide
            && grab_x.is_some()
            && slide.from == from
        {
            if slide.to == to {
                slide.grab_x = grab_x;
                return;
            }
            previous = slide.to;
        }
        self.tab_slide = Some((
            Instant::now(),
            view::TabSlide {
                from,
                previous,
                to,
                grab_x,
                progress: 0.0,
            },
        ));
    }

    pub(super) fn tab_slide_frame(&self, now: Instant) -> Option<view::TabSlide> {
        let (started, mut slide) = self.tab_slide?;
        slide.progress = if self.ui_settings.animation {
            slide_progress(started, now)
        } else {
            1.0
        };
        Some(slide)
    }

    pub(super) fn advance_tab_slide(&mut self, now: Instant) -> bool {
        let Some(slide) = self.tab_slide_frame(now) else {
            return false;
        };
        if slide.progress < 1.0 {
            return true;
        }
        if slide.grab_x.is_none() {
            self.tab_slide = None;
            self.dirty_frame = true;
        } else if let Some((_, held)) = &mut self.tab_slide
            && held.progress < 1.0
        {
            held.progress = 1.0;
            self.dirty_frame = true;
        }
        false
    }

    pub(super) fn begin_docking(&mut self) {
        if self.replay_view.is_some() || self.scenes.len() < 2 {
            self.status = "open a second tab to dock".into();
        } else {
            let source = self.scenes.current().id;
            let target = if self.panes.len() == self.scenes.len() {
                let next = (self.panes.focused() + 1) % self.panes.len();
                DockTarget {
                    scene: self.panes[next].scene,
                    edge: None,
                }
            } else {
                DockTarget {
                    scene: source,
                    edge: Some(Toward::Right),
                }
            };
            self.begin_pane_keys(PaneKeys::Dock { source, target });
        }
        self.dirty_frame = true;
    }

    pub(super) fn begin_pane_resize(&mut self) {
        if let Some(reason) = self.pane_resize_refusal(&self.unzoomed_panes()) {
            self.status = reason;
        } else {
            self.begin_pane_keys(PaneKeys::Resize);
        }
        self.dirty_frame = true;
    }

    pub(super) fn begin_pane_swap(&mut self) {
        if let Some(reason) = self.pane_swap_refusal() {
            self.status = reason.into();
        } else {
            let source = self.panes[self.panes.focused()].scene;
            let target = self.panes[(self.panes.focused() + 1) % self.panes.len()].scene;
            self.begin_pane_keys(PaneKeys::Swap { source, target });
        }
        self.dirty_frame = true;
    }

    pub(super) fn swap_pane_toward(&mut self, direction: Toward) {
        if let Some(reason) = self.pane_swap_refusal() {
            self.status = reason.into();
        } else {
            let from = self.panes.focused();
            if let Some(to) = self.unzoomed_panes().toward(from, direction) {
                self.dock_tab(
                    self.panes[from].scene,
                    DockTarget {
                        scene: self.panes[to].scene,
                        edge: None,
                    },
                );
            } else {
                self.status = "no pane in that direction".into();
            }
        }
        self.dirty_frame = true;
    }

    fn pane_swap_refusal(&self) -> Option<&'static str> {
        if self.replay_view.is_some() {
            Some("leave replay to swap panes")
        } else if self.panes.len() < 2 {
            Some("open another pane to swap")
        } else if self.panes.zoomed() {
            Some("show every pane to swap")
        } else if self.unzoomed_panes().hidden > 0 {
            Some("widen the terminal to swap panes")
        } else {
            None
        }
    }

    fn begin_pane_keys(&mut self, mode: PaneKeys) {
        self.end_pointer_gesture();
        self.disarm_slider();
        self.focus = Focus::Editor;
        self.pane_slide = None;
        self.pane_keys = Some(mode);
    }

    pub(super) fn cancel_pane_keys(&mut self) {
        if self.pane_keys.take().is_some() {
            self.dirty_frame = true;
        }
    }

    /// A pane gesture gets plain movement keys before the Vim editor.
    /// Global chords still reach the transport and menus.
    pub(super) fn pane_gesture_event(&mut self, event: &Event) -> bool {
        use super::BindAction;
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if matches!(key.code, KeyCode::Modifier(_)) {
                    return false;
                }
                if matches!(self.pointer, Some(Pointer::Tab(_) | Pointer::PaneTitle(_))) {
                    self.end_pointer_gesture();
                    return key.code == KeyCode::Esc;
                }
                let Some(mode) = self.pane_keys else {
                    return false;
                };
                if key.kind == KeyEventKind::Repeat
                    && (super::keyboard::pane_dock_chord(key)
                        || (!key.modifiers.contains(KeyModifiers::ALT)
                            && matches!(
                                self.keybinds.override_action_for(key),
                                Some(
                                    BindAction::ResizePane
                                        | BindAction::SwapPane
                                        | BindAction::DockTab
                                )
                            )))
                {
                    return true;
                }
                if key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER | KeyModifiers::ALT)
                    || matches!(key.code, KeyCode::F(_))
                    || self.find_global_chord(key)
                {
                    self.cancel_pane_keys();
                    return false;
                }
                self.pane_key(mode, key.code);
                true
            }
            Event::Resize(..) | Event::FocusLost | Event::Paste(_) => {
                self.cancel_pane_keys();
                if matches!(self.pointer, Some(Pointer::Tab(_) | Pointer::PaneTitle(_))) {
                    self.end_pointer_gesture();
                }
                false
            }
            _ => false,
        }
    }

    fn pane_key(&mut self, mode: PaneKeys, code: KeyCode) {
        let direction = match code {
            KeyCode::Left | KeyCode::Char('h') => Some(Toward::Left),
            KeyCode::Right | KeyCode::Char('l') => Some(Toward::Right),
            KeyCode::Down | KeyCode::Char('j') => Some(Toward::Down),
            KeyCode::Up | KeyCode::Char('k') => Some(Toward::Up),
            KeyCode::Esc => return self.cancel_pane_keys(),
            _ => None,
        };
        self.dirty_frame = true;
        match mode {
            PaneKeys::Resize => match direction {
                Some(Toward::Left | Toward::Right) => {
                    self.resize_pane_width(direction == Some(Toward::Right));
                }
                Some(Toward::Up | Toward::Down) => {
                    self.resize_pane_height(direction == Some(Toward::Up));
                }
                None if code == KeyCode::Enter => self.cancel_pane_keys(),
                _ => {}
            },
            PaneKeys::Dock { source, mut target } => {
                match code {
                    KeyCode::Enter => {
                        self.cancel_pane_keys();
                        self.dock_tab(source, target);
                        return;
                    }
                    KeyCode::Tab | KeyCode::BackTab => {
                        let index = self
                            .panes
                            .position(target.scene)
                            .unwrap_or(self.panes.focused());
                        let len = self.panes.len();
                        let step = if code == KeyCode::Tab { 1 } else { len - 1 };
                        target.scene = self.panes[(index + step) % len].scene;
                    }
                    KeyCode::Char(' ') => target.edge = None,
                    _ if direction.is_some() => target.edge = direction,
                    _ => {}
                }
                self.pane_keys = Some(PaneKeys::Dock { source, target });
            }
            PaneKeys::Swap { source, mut target } => {
                match code {
                    KeyCode::Char('d') => {
                        self.pane_keys = Some(PaneKeys::Dock {
                            source,
                            target: DockTarget {
                                scene: target,
                                edge: Some(Toward::Right),
                            },
                        });
                        return;
                    }
                    KeyCode::Enter => {
                        self.cancel_pane_keys();
                        self.dock_tab(
                            source,
                            DockTarget {
                                scene: target,
                                edge: None,
                            },
                        );
                        return;
                    }
                    KeyCode::Tab | KeyCode::BackTab => {
                        let at = self.panes.position(target).unwrap_or(self.panes.focused());
                        let step = if code == KeyCode::Tab {
                            1
                        } else {
                            self.panes.len() - 1
                        };
                        let mut next = (at + step) % self.panes.len();
                        if self.panes[next].scene == source {
                            next = (next + step) % self.panes.len();
                        }
                        target = self.panes[next].scene;
                    }
                    _ => {
                        if let Some(direction) = direction
                            && let Some(at) = self.panes.position(target)
                            && let Some(next) = self.unzoomed_panes().toward(at, direction)
                            && self.panes[next].scene != source
                        {
                            target = self.panes[next].scene;
                        }
                    }
                }
                self.pane_keys = Some(PaneKeys::Swap { source, target });
            }
        }
    }

    fn pane_target(&self) -> Option<(SceneId, DockTarget)> {
        match (&self.pointer, self.pane_keys) {
            (Some(Pointer::Tab(grab)), _) => Some((grab.source, grab.dock?)),
            (Some(Pointer::PaneTitle(grab)), _) => Some((grab.source, grab.dock?)),
            (_, Some(PaneKeys::Dock { source, target })) => Some((source, target)),
            (_, Some(PaneKeys::Swap { source, target })) => Some((
                source,
                DockTarget {
                    scene: target,
                    edge: None,
                },
            )),
            _ => None,
        }
    }

    /// The pointer keeps hitting the original grid. Only the drawing uses
    /// the proposed pane order, so crossing a moving edge cannot undo a drag.
    pub(super) fn pane_preview(&mut self, now: Instant) -> Option<(Panes, view::StudioRegions)> {
        let (source, target) = self.pane_target()?;
        let (panes, regions) = self.placement(source, target).ok()??;
        self.slide_panes_to(&panes, &regions, now);
        Some((panes, regions))
    }

    /// A new direction starts at each score's current position. Confirming
    /// a preview keeps the same paths, even halfway through a slide.
    pub(super) fn slide_panes_to(
        &mut self,
        panes: &Panes,
        regions: &view::StudioRegions,
        now: Instant,
    ) {
        if !self.ui_settings.animation {
            self.pane_slide = None;
            return;
        }
        if self
            .pane_slide
            .as_ref()
            .is_some_and(|slide| slide.matches(panes, regions))
        {
            return;
        }
        let paths: Vec<_> = panes
            .iter()
            .enumerate()
            .map(|(i, pane)| {
                let to = regions.panes[i].area;
                let from = self
                    .pane_slide
                    .as_ref()
                    .and_then(|slide| {
                        let path = slide.paths.iter().find(|path| path.scene == pane.scene)?;
                        Some(path.area(slide.progress(now)))
                    })
                    .or_else(|| {
                        self.panes
                            .position(pane.scene)
                            .map(|old| self.regions.panes[old].area)
                    })
                    .filter(|area| !area.is_empty())
                    .unwrap_or(to);
                PanePath {
                    scene: pane.scene,
                    from,
                    to,
                }
            })
            .collect();
        let moving = paths.iter().any(|path| path.from != path.to);
        self.pane_slide = moving.then_some(PaneSlide {
            started: Some(now),
            paths,
        });
    }

    pub(super) fn slide_pane_regions(
        &mut self,
        preview: Option<&Panes>,
        regions: &mut view::StudioRegions,
        now: Instant,
    ) -> bool {
        let Some(slide) = &self.pane_slide else {
            return false;
        };
        let panes = preview.unwrap_or(&self.panes);
        if !self.ui_settings.animation || !slide.matches(panes, regions) {
            self.pane_slide = None;
            return false;
        }
        let progress = slide.progress(now);
        if progress >= 1.0 {
            if preview.is_none() {
                self.pane_slide = None;
            }
            return false;
        }
        for (region, path) in regions.panes.iter_mut().zip(&slide.paths) {
            if path.from != path.to && !path.to.is_empty() {
                *region = view::PaneRegion::for_area(
                    path.area(progress).intersection(regions.pane_body),
                    regions.pane_body,
                    panes.len(),
                    self.ui_settings.minimap,
                    self.ui_settings.zen,
                );
            }
        }
        true
    }

    pub(super) fn advance_pane_slide(&mut self, now: Instant) -> bool {
        let Some(slide) = &mut self.pane_slide else {
            return false;
        };
        if slide.started.is_some() {
            if self.ui_settings.animation && slide.progress(now) < 1.0 {
                return true;
            }
            slide.started = None;
            self.dirty_frame = true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::support::app_over;
    use crate::app::{Buffer, KeyEvent, MouseButton, MouseEvent, MouseEventKind, Rect, SceneSet};

    fn paint_buffer(app: &mut App) -> Buffer {
        paint_at(app, Instant::now())
    }

    fn paint_at(app: &mut App, now: Instant) -> Buffer {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 40)).unwrap();
        terminal
            .draw(|frame| app.paint_into(frame, now).unwrap())
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn text_in(buffer: &Buffer, area: Rect) -> String {
        (area.y..area.bottom())
            .flat_map(|y| (area.x..area.right()).map(move |x| buffer[(x, y)].symbol()))
            .collect()
    }

    fn paint(app: &mut App) -> String {
        paint_buffer(app)
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect()
    }

    fn key(app: &mut App, code: KeyCode) {
        app.handle_terminal_event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)))
            .unwrap();
    }

    fn mouse(app: &mut App, kind: MouseEventKind, x: u16, y: u16) {
        app.handle_mouse(MouseEvent::new(kind, x, y, KeyModifiers::NONE))
            .unwrap();
    }

    fn grab(app: &mut App, index: usize) -> Rect {
        let chip = view::scene_strip_hits(app.regions.scenes, &app.scene_chips())[index];
        mouse(app, MouseEventKind::Down(MouseButton::Left), chip.x, chip.y);
        chip
    }

    fn four_panes(app: &mut App) {
        for _ in 0..3 {
            app.new_scene(false);
        }
        app.select_scene(0);
        paint(app);
        for _ in 0..3 {
            app.open_pane();
            paint(app);
        }
        assert_eq!(app.panes.len(), 4);
    }

    #[test]
    fn a_hovered_tab_can_be_selected_and_dragged_from_its_last_cell() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_over(dir.path());
        let first = app.scenes.current().id;
        app.new_scene(false);
        let before = paint_buffer(&mut app);
        let hits = view::scene_strip_hits(app.regions.scenes, &app.scene_chips());
        let (x, y) = (hits[0].right() - 1, hits[0].y);
        mouse(&mut app, MouseEventKind::Moved, x, y);
        let hovered = paint_buffer(&mut app);
        for column in hits[0].x..hits[1].right() {
            assert_eq!(before[(column, y)], hovered[(column, y)]);
        }
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            mouse(&mut app, kind, x, y);
        }
        assert_eq!(app.scenes.current().id, first);

        mouse(&mut app, MouseEventKind::Moved, x, y);
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
        for kind in [
            MouseEventKind::Drag(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            mouse(&mut app, kind, hits[1].right() - 1, y);
        }
        assert_eq!(app.scenes.index_of(first), Some(1));
    }

    #[test]
    fn a_lower_title_closes_only_its_pane_and_keeps_its_resize_grip() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_over(dir.path());
        four_panes(&mut app);
        let current = app.scenes.current().id;
        let scene = app.panes[2].scene;
        let title = app.regions.panes[2].title;
        mouse(&mut app, MouseEventKind::Moved, title.x, title.y);
        let frame = paint_buffer(&mut app);
        let x = (title.x..title.right())
            .find(|&x| frame[(x, title.y)].symbol() == "×")
            .unwrap();
        assert_eq!(app.pointer_shape_at(x, title.y), "pointer");
        assert_eq!(
            app.pointer_shape_at(title.right() - 2, title.y),
            "ns-resize"
        );
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            x,
            title.y,
        );
        mouse(
            &mut app,
            MouseEventKind::Up(MouseButton::Left),
            title.x,
            title.y,
        );
        assert_eq!(app.panes.len(), 4, "releasing away cancels");
        mouse(&mut app, MouseEventKind::Moved, x, title.y);
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            x,
            title.y,
        );
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x, title.y);
        assert_eq!(app.panes.len(), 3);
        assert!(!app.panes.shows(scene));
        assert!(app.scenes.get(scene).is_some());
        assert_eq!(app.scenes.current().id, current);
    }

    #[test]
    fn dragging_across_tabs_commits_only_on_drop_and_keeps_the_playing_scene() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_over(dir.path());
        let first = app.scenes.current().id;
        app.new_scene(false);
        app.new_scene(false);
        let current = app.scenes.current().id;
        app.panes.mark_playing_scene(current);
        paint(&mut app);
        let last = view::scene_strip_hits(app.regions.scenes, &app.scene_chips())[2];
        for cancel in [true, false] {
            grab(&mut app, 0);
            mouse(
                &mut app,
                MouseEventKind::Drag(MouseButton::Left),
                last.right() - 1,
                last.y,
            );
            assert_eq!(app.scenes.index_of(first), Some(0));
            if cancel {
                key(&mut app, KeyCode::Esc);
            }
            mouse(
                &mut app,
                MouseEventKind::Up(MouseButton::Left),
                last.right() - 1,
                last.y,
            );
            assert_eq!(app.scenes.index_of(first), Some(if cancel { 0 } else { 2 }));
            assert_eq!(app.scenes.current().id, current);
            assert_eq!(app.panes[app.panes.playing().unwrap()].scene, current);
        }
        app.flush_manifest();
        let reopened = SceneSet::open(dir.path(), "first").unwrap();
        assert_eq!(reopened.scenes()[2].name(), "first");
    }

    #[test]
    fn an_edge_drop_matches_the_preview_and_reopens_in_the_same_row() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_over(dir.path());
        let first = app.scenes.current().id;
        app.new_scene(false);
        let second = app.scenes.current().id;
        paint(&mut app);
        let body = app.regions.pane_body;
        let (x, y) = (body.x + body.width / 2, body.bottom() - 1);
        grab(&mut app, 0);
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x, y);
        app.ui_settings.animation = false;
        let preview = paint_buffer(&mut app);
        assert_eq!(app.panes.scenes(), [second]);
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x, y);
        assert_eq!(app.panes.scenes(), [second, first]);
        assert_eq!(app.scenes.current().id, first);
        app.flush_manifest();
        app.scenes = SceneSet::open(dir.path(), "first").unwrap();
        app.restore_panes();
        paint(&mut app);
        assert_eq!(app.panes.focused(), 1);
        let bottom = app.regions.panes[1].editor;
        assert!(text_in(&preview, bottom).contains("$:"));
        assert!(!text_in(&preview, app.regions.panes[0].editor).contains("$:"));
        assert_eq!(
            app.regions.panes[1].area.y,
            app.regions.panes[0].area.bottom()
        );
    }

    #[test]
    fn the_dragged_score_replaces_the_target_until_escape() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_over(dir.path());
        app.new_scene(false);
        app.scenes.current_mut().editor = crate::editor::Editor::new("// underlay\n").unwrap();
        let before = paint_buffer(&mut app);
        let area = app.regions.panes[0].editor;
        let (x, y) = (area.x + area.width / 2, area.y + area.height / 2);
        grab(&mut app, 0);
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x, y);
        let preview = paint_buffer(&mut app);
        let text = text_in(&preview, area);
        assert!(text.contains("$:"));
        assert!(!text.contains("underlay") && !text.contains("Dock here"));
        assert_ne!(before[(x, y)].bg, preview[(x, y)].bg);
        key(&mut app, KeyCode::Esc);
        assert_eq!(
            text_in(&paint_buffer(&mut app), area),
            text_in(&before, area)
        );
    }

    #[test]
    fn an_unchanged_edge_or_center_does_not_preview_or_rearrange_the_grid() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_over(dir.path());
        four_panes(&mut app);
        app.focus_pane(0);
        let before = paint_buffer(&mut app);
        let grid = app.panes.grid();
        let left = app.regions.panes[0].area;
        let right = app.regions.panes[1].area;
        let y = left.y + left.height / 2;
        let status = app.status.clone();
        for x in [left.x + left.width / 2, left.x + 1, right.x + 1] {
            grab(&mut app, 0);
            mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x, y);
            let frame = paint_buffer(&mut app);
            for row in left.y..left.bottom() {
                for col in left.x..right.right() {
                    assert_eq!(frame[(col, row)], before[(col, row)]);
                }
            }
            mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x, y);
            assert_eq!(app.panes.grid(), grid);
            assert_eq!(app.status, status);
        }
        app.toggle_pane_zoom();
        let zoomed = paint_buffer(&mut app);
        let order = app.panes.scenes();
        app.begin_docking();
        let frame = paint_buffer(&mut app);
        assert_eq!(frame[(left.x + 8, y)], zoomed[(left.x + 8, y)]);
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.panes.scenes(), order);
    }

    #[test]
    fn keyboard_swaps_slide_the_score_and_retarget_without_a_jump() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_over(dir.path());
        four_panes(&mut app);
        app.ui_settings.animation = true;
        app.focus_pane(0);
        let score = |buffer: Buffer| {
            let position = buffer
                .content
                .iter()
                .position(|c| c.symbol() == "$")
                .unwrap();
            buffer.pos_of(position)
        };
        let (x, y) = score(paint_buffer(&mut app));
        app.begin_pane_swap();
        let now = Instant::now();
        paint_at(&mut app, now);
        let middle = now + SLIDE / 3;
        let (across, row) = score(paint_at(&mut app, middle));
        assert_eq!(row, y);
        assert!(x < across && across < app.regions.panes[1].editor.x);
        key(&mut app, KeyCode::Tab);
        assert_eq!(score(paint_at(&mut app, middle)), (across, row));
        let end = score(paint_at(&mut app, middle + SLIDE));
        assert_eq!(end.0, x);
        assert!(end.1 > y);
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.panes.focused(), 2);
        assert_eq!(score(paint_at(&mut app, middle + SLIDE)), end);
    }

    #[test]
    fn arrange_panes_can_dock_without_a_modified_enter_key() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = app_over(directory.path());
        let first = app.scenes.current().id;
        app.new_scene(false);
        let second = app.scenes.current().id;
        app.select_scene(0);
        paint(&mut app);
        app.open_pane();
        paint(&mut app);
        app.focus_pane(0);

        app.dispatch_menu_action(crate::menu::MenuAction::SwapPane)
            .unwrap();
        app.ui_settings.animation = false;
        let destination = app.regions.panes[1].editor;
        assert!(text_in(&paint_buffer(&mut app), destination).contains("$:"));
        key(&mut app, KeyCode::Char('d'));
        assert!(matches!(
            app.pane_keys,
            Some(PaneKeys::Dock {
                source,
                target: DockTarget {
                    scene,
                    edge: Some(Toward::Right)
                }
            }) if source == first && scene == second
        ));
        assert!(text_in(&paint_buffer(&mut app), destination).contains("$:"));
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.panes.scenes(), [second, first]);
        assert_eq!(app.panes[app.panes.focused()].scene, first);
    }

    #[test]
    fn a_pane_title_click_focuses_and_its_end_grip_resizes_the_row() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = app_over(directory.path());
        four_panes(&mut app);
        let title = app.regions.panes[2].title;
        let (body_x, grip_x) = (title.x + 2, title.right() - 2);
        assert_eq!(app.pointer_shape_at(body_x, title.y), "grab");
        assert_eq!(app.pointer_shape_at(grip_x, title.y), "ns-resize");

        mouse(&mut app, MouseEventKind::Moved, body_x, title.y);
        let buffer = paint_buffer(&mut app);
        assert_eq!(
            buffer[(grip_x, title.y)].symbol(),
            crate::terminal::symbol("▼")
        );

        let before = app.panes.scenes();
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            body_x,
            title.y,
        );
        mouse(
            &mut app,
            MouseEventKind::Up(MouseButton::Left),
            body_x,
            title.y,
        );
        assert_eq!(app.panes.focused(), 2);
        assert_eq!(app.panes.scenes(), before);

        let top_height = app.regions.panes[0].area.height;
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            grip_x,
            title.y,
        );
        mouse(
            &mut app,
            MouseEventKind::Drag(MouseButton::Left),
            grip_x,
            title.y - 4,
        );
        mouse(
            &mut app,
            MouseEventKind::Up(MouseButton::Left),
            grip_x,
            title.y - 4,
        );
        paint(&mut app);
        assert_eq!(app.regions.panes[0].area.height, top_height - 4);
        assert_eq!(app.panes.scenes(), before);
    }

    #[test]
    fn dragging_an_existing_pane_previews_and_swaps_without_losing_its_scene() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = app_over(directory.path());
        four_panes(&mut app);
        let before = app.panes.scenes();
        app.panes.mark_playing_scene(before[1]);
        let grid = app.panes.grid();
        let title = app.regions.panes[0].title;
        let target = app.regions.panes[3].area;
        let (x, y) = (target.x + target.width / 2, target.y + target.height / 2);

        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            title.x + 2,
            title.y,
        );
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x, y);
        app.ui_settings.animation = false;
        assert!(text_in(&paint_buffer(&mut app), target).contains("$:"));
        assert_eq!(app.panes.scenes(), before);
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x, y);
        assert_eq!(app.panes[3].scene, before[0]);
        assert_eq!(app.panes[0].scene, before[3]);
        assert_eq!(app.panes.focused(), 3);
        assert_eq!(app.scenes.current().id, before[0]);
        assert_eq!(app.panes[app.panes.playing().unwrap()].scene, before[1]);
        assert_eq!(app.panes.grid().shares, grid.shares);
        assert_eq!(app.panes.grid().row_break, grid.row_break);

        let moved = app.panes.scenes();
        paint(&mut app);
        let title = app.regions.panes[3].title;
        let target = app.regions.panes[0].area;
        let (x, y) = (target.x + target.width / 2, target.y + target.height / 2);
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            title.x + 2,
            title.y,
        );
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x, y);
        assert!(text_in(&paint_buffer(&mut app), target).contains("$:"));
        key(&mut app, KeyCode::Esc);
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x, y);
        assert_eq!(app.panes.scenes(), moved);
        assert!(app.pointer.is_none());
    }

    #[test]
    fn dragging_an_existing_pane_to_an_edge_docks_the_same_scene() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = app_over(directory.path());
        four_panes(&mut app);
        let source = app.panes[0].scene;
        let other = app.panes[3].scene;
        let title = app.regions.panes[0].title;
        let target = app.regions.panes[3].area;
        let (x, y) = (target.x + 1, target.y + target.height / 2);
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            title.x + 2,
            title.y,
        );
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x, y);
        app.ui_settings.animation = false;
        let preview = paint_buffer(&mut app);
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x, y);
        assert_eq!(app.panes.len(), 4);
        assert!(app.panes.position(source).unwrap() < app.panes.position(other).unwrap());
        assert_eq!(app.panes[app.panes.focused()].scene, source);
        paint(&mut app);
        assert!(text_in(&preview, app.regions.panes[app.panes.focused()].editor).contains("$:"));
    }

    #[test]
    fn vim_moves_and_docks_a_tab_without_typing_into_the_score() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_over(dir.path());
        let first = app.scenes.current().id;
        app.new_scene(false);
        let second = app.scenes.current().id;
        app.ui_settings.editor_keybindings = crate::editor::EditorKeybindings::Vim;
        app.vim_config.set_mappings_for_test(
            crate::vim_config::VimMappings::parse_with_defaults("").unwrap(),
        );
        let chord = |app: &mut App, letter: char| {
            app.handle_terminal_event(Event::Key(KeyEvent::new(
                KeyCode::Char('w'),
                KeyModifiers::CONTROL,
            )))
            .unwrap();
            let modifiers = if letter.is_ascii_uppercase() {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            };
            app.handle_terminal_event(Event::Key(KeyEvent::new(KeyCode::Char(letter), modifiers)))
                .unwrap();
        };
        paint(&mut app);
        chord(&mut app, 'H');
        assert_eq!(app.scenes.index_of(second), Some(0));
        chord(&mut app, 'd');
        key(&mut app, KeyCode::Char('h'));
        app.ui_settings.animation = false;
        let preview = paint_buffer(&mut app);
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.panes.scenes(), [second, first]);
        paint(&mut app);
        assert!(text_in(&preview, app.regions.panes[1].editor).contains("$:"));
        let width = app.regions.panes[0].area.width;
        chord(&mut app, 'r');
        key(&mut app, KeyCode::Char('l'));
        key(&mut app, KeyCode::Esc);
        paint(&mut app);
        assert!(app.regions.panes[0].area.width > width);
        chord(&mut app, 'd');
        key(&mut app, KeyCode::Char(' '));
        assert!(text_in(&paint_buffer(&mut app), app.regions.panes[0].editor).contains("$:"));
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.panes.scenes(), [first, second]);
        assert_eq!(app.scenes.current().editor.source(), "");
    }
}
