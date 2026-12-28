//! Tab and pane-title gestures. Hold the identity of a scene, never a borrowed editor
//! or a strip index that an incoming collaboration event can invalidate.

use super::{
    App, Buffer, Duration, Event, Focus, Instant, KeyCode, KeyEventKind, KeyModifiers, Pointer,
    Rect, SceneId, SceneStripMode, panes::DockTarget, view, within,
};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::Widget;
use view::Toward;

/// A few frames at Studio's normal rate. The event loop paces the slide.
const SLIDE: Duration = Duration::from_millis(130);
const PANE_SWAP_SLIDE: Duration = Duration::from_millis(180);

#[derive(Clone, Copy)]
pub(super) struct PaneSwapSlide {
    source: SceneId,
    target: SceneId,
    source_at: usize,
    target_at: usize,
    from: Rect,
    to: Rect,
    body: Rect,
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
        let layout = view::scene_strip_layout(self.regions.scenes, &self.scene_chips());
        let Some(index) = layout.hits.iter().position(|&hit| within(hit, x, y)) else {
            return;
        };
        if self.replay_view.is_some() {
            return;
        }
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
            offset: x - layout.hits[index].x,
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
        if target.edge.is_none() {
            self.swap_panes(grab.source, target.scene);
        } else {
            self.dock_tab(grab.source, target);
        }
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
            (now.saturating_duration_since(started).as_secs_f32() / SLIDE.as_secs_f32()).min(1.0)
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
                self.swap_panes(self.panes[from].scene, self.panes[to].scene);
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
        self.pane_swap_slide = None;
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
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if matches!(self.pointer, Some(Pointer::Tab(_) | Pointer::PaneTitle(_))) {
                    self.end_pointer_gesture();
                    return key.code == KeyCode::Esc;
                }
                let Some(mode) = self.pane_keys else {
                    return false;
                };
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
                        self.swap_panes(source, target);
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

    pub(super) fn paint_pane_gesture(&self, buffer: &mut Buffer) {
        let body = self.regions.pane_body;
        if body.is_empty() {
            return;
        }
        self.paint_pane_swap_slide(buffer);
        if let Some(PaneKeys::Swap { source, target }) = self.pane_keys {
            self.paint_pane_swap_preview(buffer, source, target);
            return;
        }
        let keys = self.pane_keys.is_some();
        let (source, target) = match (&self.pointer, self.pane_keys) {
            (
                Some(Pointer::Tab(TabGrab {
                    source,
                    dock: Some(target),
                    ..
                })),
                _,
            ) => (*source, *target),
            (
                Some(Pointer::PaneTitle(PaneGrab {
                    source,
                    dock: Some(target),
                    ..
                })),
                _,
            ) => (*source, *target),
            (_, Some(PaneKeys::Dock { source, target })) => (source, target),
            (_, Some(PaneKeys::Resize)) => {
                self.pane_hint(
                    buffer,
                    &["Resize pane", "arrows or hjkl", "Enter or Esc ends"],
                );
                return;
            }
            (_, Some(PaneKeys::Swap { .. })) => return,
            _ => return,
        };
        let preview = match self.dock_preview(source, target) {
            Ok(preview) => preview,
            Err(message) => {
                self.pane_hint(buffer, &[message, "Tab changes pane", "Esc cancels"]);
                return;
            }
        };
        let label = match target.edge {
            Some(Toward::Left) => "Dock left",
            Some(Toward::Right) => "Dock right",
            Some(Toward::Up) => "Dock above",
            Some(Toward::Down) => "Dock below",
            None if self.panes.shows(source) && source != target.scene => "Swap panes",
            None => "Dock here",
        };
        let name = self
            .scenes
            .get(source)
            .map(|scene| scene.name())
            .unwrap_or_default();
        let label = format!(" {label} · {} ", crate::terminal::safe_text(&name));
        self.paint_dock_target(buffer, preview.area, preview.pane, &label);
        if keys {
            self.pane_hint(
                buffer,
                &[
                    "arrows or hjkl",
                    "Tab pane",
                    "Enter dock",
                    "Esc cancel",
                    "Space center",
                ],
            );
        }
    }

    /// One preview for a dragged tab, keyboard docking, and a pane swap.
    fn paint_dock_target(&self, buffer: &mut Buffer, area: Rect, pane: usize, label: &str) {
        let colour = self.theme.pane_colour(pane);
        let tint = crate::theme::wash(self.theme.surface, colour, 0.30);
        // A style patch leaves old score glyphs and graphics in place. A
        // proposed pane needs a complete surface so its edge reads at once.
        view::clear_overlay(buffer, area, Style::default().bg(tint));
        view::draw_border(buffer, area, Style::default().fg(colour).bg(tint));
        Line::styled(
            view::ellipsize(label, area.width),
            Style::default().bg(colour).fg(self.theme.fill_text()),
        )
        .centered()
        .render(
            Rect::new(area.x, area.y + area.height / 2, area.width, 1),
            buffer,
        );
    }

    fn swap_panes(&mut self, source: SceneId, target: SceneId) {
        let (Some(from), Some(to)) = (self.panes.position(source), self.panes.position(target))
        else {
            self.status = "pane is gone".into();
            self.dirty_frame = true;
            return;
        };
        if from == to {
            self.status = "choose another pane".into();
            self.dirty_frame = true;
            return;
        }
        let laid = self.unzoomed_panes();
        self.panes.swap(from, to);
        self.focus_pane(self.panes.focused());
        self.save_manifest_soon();
        if self.ui_settings.animation {
            self.pane_swap_slide = Some((
                Instant::now(),
                PaneSwapSlide {
                    source,
                    target,
                    source_at: to,
                    target_at: from,
                    from: laid.areas[from],
                    to: laid.areas[to],
                    body: self.regions.pane_body,
                },
            ));
        }
        self.status = format!("pane {} swapped with pane {}", from + 1, to + 1);
        self.dirty_frame = true;
    }

    fn paint_pane_swap_preview(&self, buffer: &mut Buffer, source: SceneId, target: SceneId) {
        let (Some(from), Some(to)) = (self.panes.position(source), self.panes.position(target))
        else {
            return;
        };
        let laid = self.unzoomed_panes();
        let (source_area, target_area) = (laid.areas[from], laid.areas[to]);
        if source_area.is_empty() || target_area.is_empty() {
            return;
        }
        view::draw_border(buffer, source_area, Style::default().fg(self.theme.muted));
        let label = format!(" Swap with pane {} ", to + 1);
        self.paint_dock_target(buffer, target_area, to, &label);
        self.pane_hint(
            buffer,
            &[
                "arrows or hjkl",
                "Tab pane",
                "Enter swap",
                "d dock",
                "Esc cancel",
            ],
        );
    }

    fn paint_pane_swap_slide(&self, buffer: &mut Buffer) {
        let Some((started, slide)) = self.pane_swap_slide else {
            return;
        };
        if !self.ui_settings.animation
            || slide.body != self.regions.pane_body
            || self.panes.position(slide.source) != Some(slide.source_at)
            || self.panes.position(slide.target) != Some(slide.target_at)
        {
            return;
        }
        let progress = (Instant::now()
            .saturating_duration_since(started)
            .as_secs_f32()
            / PANE_SWAP_SLIDE.as_secs_f32())
        .min(1.0);
        if progress >= 1.0 {
            return;
        }
        let colour = crate::theme::mix(self.theme.rule, self.theme.accent, 1.0 - progress);
        let style = Style::default().fg(colour);
        view::draw_border(buffer, slide_rect(slide.from, slide.to, progress), style);
        view::draw_border(buffer, slide_rect(slide.to, slide.from, progress), style);
    }

    pub(super) fn advance_pane_swap_slide(&mut self, now: Instant) -> bool {
        let Some((started, slide)) = self.pane_swap_slide else {
            return false;
        };
        if !self.ui_settings.animation
            || slide.body != self.regions.pane_body
            || self.panes.position(slide.source) != Some(slide.source_at)
            || self.panes.position(slide.target) != Some(slide.target_at)
            || now.saturating_duration_since(started) >= PANE_SWAP_SLIDE
        {
            self.pane_swap_slide = None;
            self.dirty_frame = true;
            false
        } else {
            true
        }
    }

    fn pane_hint(&self, buffer: &mut Buffer, segments: &[&str]) {
        let mut line = self.regions.pane_body;
        line.y = line.bottom() - 1;
        line.height = 1;
        view::clear_overlay(buffer, line, Style::default().bg(self.theme.surface));
        view::draw_hint_line(buffer, line, line.y, segments.iter().copied(), &self.theme);
    }
}

fn slide_rect(from: Rect, to: Rect, progress: f32) -> Rect {
    let cell =
        |a: u16, b: u16| (f32::from(a) + (f32::from(b) - f32::from(a)) * progress).round() as u16;
    Rect::new(
        cell(from.x, to.x),
        cell(from.y, to.y),
        cell(from.width, to.width),
        cell(from.height, to.height),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::support::app_over;
    use crate::app::{KeyEvent, MouseButton, MouseEvent, MouseEventKind, Rect, SceneSet};

    fn paint_buffer(app: &mut App) -> Buffer {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 40)).unwrap();
        terminal
            .draw(|frame| app.paint_into(frame, Instant::now()).unwrap())
            .unwrap();
        terminal.backend().buffer().clone()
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
    fn hovering_a_tab_keeps_the_strip_still_and_closes_only_that_tab() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_over(dir.path());
        app.new_scene(false);
        let before = paint_buffer(&mut app);
        let hits = view::scene_strip_hits(app.regions.scenes, &app.scene_chips());
        let first = hits[0];
        let mark = (first.right() - 1, first.y);
        assert_eq!(before[mark].symbol(), " ");
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            mouse(&mut app, kind, mark.0, mark.1);
        }
        assert_eq!(app.scenes.current_index(), 0, "a tap without hover selects");
        key(&mut app, KeyCode::Char('z'));
        app.select_scene(1);
        let current = app.scenes.current().id;
        let before = paint_buffer(&mut app);
        let hits = view::scene_strip_hits(app.regions.scenes, &app.scene_chips());
        let mark = (hits[0].right() - 1, hits[0].y);
        mouse(&mut app, MouseEventKind::Moved, first.x, first.y);
        let hovered = paint_buffer(&mut app);
        assert_eq!(hovered[mark].symbol(), "×");
        for x in first.x..hits[1].right() {
            if x != mark.0 {
                assert_eq!(before[(x, first.y)], hovered[(x, first.y)]);
            }
        }
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            mark.0,
            mark.1,
        );
        mouse(
            &mut app,
            MouseEventKind::Up(MouseButton::Left),
            mark.0,
            mark.1,
        );
        assert_eq!(app.scenes.score_count(), 1);
        assert_eq!(app.scenes.current().id, current);
        assert!(
            std::fs::read_to_string(dir.path().join("first.strudel"))
                .unwrap()
                .contains('z')
        );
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
        assert!(paint(&mut app).contains("Dock below"));
        assert_eq!(app.panes.scenes(), [second]);
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x, y);
        assert_eq!(app.panes.scenes(), [second, first]);
        assert_eq!(app.scenes.current().id, first);
        app.flush_manifest();
        app.scenes = SceneSet::open(dir.path(), "first").unwrap();
        app.restore_panes();
        paint(&mut app);
        assert_eq!(app.panes.focused(), 1);
        assert_eq!(
            app.regions.panes[1].area.y,
            app.regions.panes[0].area.bottom()
        );
    }

    #[test]
    fn dragged_tabs_and_pane_swaps_show_the_destination_colour() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_over(dir.path());
        let first = app.scenes.current().id;
        app.new_scene(false);
        app.scenes.current_mut().editor = crate::editor::Editor::new("// underlay\n").unwrap();
        assert!(paint(&mut app).contains("underlay"));

        let body = app.regions.pane_body;
        let (x, y) = (body.x + body.width / 2, body.y + body.height / 2);
        grab(&mut app, 0);
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x, y);
        let preview = app
            .dock_preview(first, app.dock_target_at(x, y).unwrap())
            .unwrap();
        let buffer = paint_buffer(&mut app);
        let colour = app.theme.pane_colour(preview.pane);
        assert_eq!(buffer[(preview.area.x, preview.area.y)].fg, colour);
        assert_eq!(
            buffer[(preview.area.x + 2, preview.area.y + 1)].bg,
            crate::theme::wash(app.theme.surface, colour, 0.30)
        );
        let text: String = buffer
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert!(text.contains("Dock here"));
        assert!(!text.contains("underlay"));
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x, y);

        app.select_scene(1);
        app.open_pane();
        paint(&mut app);
        assert_eq!(app.panes.len(), 2);
        app.begin_pane_swap();
        let Some(PaneKeys::Swap { target, .. }) = app.pane_keys else {
            panic!("swap preview opened");
        };
        let pane = app.panes.position(target).unwrap();
        let area = app.unzoomed_panes().areas[pane];
        let buffer = paint_buffer(&mut app);
        assert_eq!(buffer[(area.x, area.y)].fg, app.theme.pane_colour(pane));
        let text: String = buffer
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert!(text.contains("Swap with pane"));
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
        assert!(paint(&mut app).contains("d dock"));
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
        assert!(paint(&mut app).contains("Dock right"));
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
        assert!(paint(&mut app).contains("Swap panes"));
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
        assert!(paint(&mut app).contains("Swap panes"));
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
        assert!(paint(&mut app).contains("Dock left"));
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x, y);
        assert_eq!(app.panes.len(), 4);
        assert!(app.panes.position(source).unwrap() < app.panes.position(other).unwrap());
        assert_eq!(app.panes[app.panes.focused()].scene, source);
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
        assert!(paint(&mut app).contains("Dock left"));
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.panes.scenes(), [second, first]);
        paint(&mut app);
        let width = app.regions.panes[0].area.width;
        chord(&mut app, 'r');
        key(&mut app, KeyCode::Char('l'));
        key(&mut app, KeyCode::Esc);
        paint(&mut app);
        assert!(app.regions.panes[0].area.width > width);
        chord(&mut app, 'd');
        key(&mut app, KeyCode::Char(' '));
        assert!(paint(&mut app).contains("Swap panes"));
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.panes.scenes(), [first, second]);
        assert_eq!(app.scenes.current().editor.source(), "");
    }
}
