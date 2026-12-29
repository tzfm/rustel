//! A tab and a pane title carry the same score. Only the strip can reorder
//! tabs. A cancelled drag keeps drawing its chip after the pointer lets go.

use super::super::{
    App, BindAction, Command, Event, Instant, KeyCode, KeyEventKind, MouseButton, MouseEventKind,
    Pointer, Rect, SceneId, SceneStripMode, keyboard::transport_key, view, within,
};
use super::{DockTarget, slide_progress};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Origin {
    Strip,
    Title,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) struct TabGrab {
    pub(super) source: SceneId,
    origin: Origin,
    press: (u16, u16),
    home: Rect,
    pub(super) at: Option<(u16, u16)>,
}

impl TabGrab {
    fn moved(self, x: u16, y: u16) -> bool {
        if self.origin == Origin::Strip {
            return y != self.press.1 || self.press.0.abs_diff(x) >= 2;
        }
        u32::from(self.press.0.abs_diff(x)) + u32::from(self.press.1.abs_diff(y)) >= 2
    }

    fn reorders(self, app: &App, x: u16, y: u16) -> bool {
        self.origin == Origin::Strip && app.on_tab_row(x, y)
    }

    fn undocks(self, app: &App) -> bool {
        let Some((x, y)) = self.at else {
            return false;
        };
        self.origin == Origin::Title
            && app.on_tab_row(x, y)
            && app.strip_mode == SceneStripMode::Idle
            && app.tab_counter_at(x, y).is_none()
            && !app.dock_blocked_at(x, y)
    }

    pub(super) fn target(self, app: &App, x: u16, y: u16) -> Option<DockTarget> {
        app.dock_target_at(x, y)
            .filter(|target| self.origin == Origin::Strip || target.scene != self.source)
    }
}

pub(in crate::app) struct TabReturn {
    grab: TabGrab,
    pub(super) started: Instant,
    pub(super) slide: Option<view::TabSlide>,
}

impl App {
    fn on_tab_row(&self, x: u16, y: u16) -> bool {
        y == self.regions.scenes.y && within(self.regions.scenes, x, y)
    }

    pub(in crate::app) fn undocking_pane(&self) -> bool {
        matches!(self.pointer, Some(Pointer::Tab(grab)) if grab.undocks(self))
    }

    pub(in crate::app) fn press_tab(&mut self, x: u16, y: u16) {
        if self.replay_view.is_some() {
            return;
        }
        let Some((index, hit)) = self.scene_chip_at(x, y) else {
            if let Some(step) = self.tab_counter_at(x, y) {
                self.scroll_tabs(step);
            }
            return;
        };
        if self.strip_mode != SceneStripMode::Idle {
            self.select_scene(index);
            return;
        }
        // Selection waits for release so the current editor stays a drop target.
        self.tab_slide = None;
        self.pointer = Some(Pointer::Tab(TabGrab {
            source: self.scenes.scenes()[index].id,
            origin: Origin::Strip,
            press: (x, y),
            home: hit,
            at: None,
        }));
    }

    pub(in crate::app) fn grab_pane_title(&mut self, pane: usize, x: u16, y: u16) {
        self.tab_slide = None;
        self.pointer = Some(Pointer::Tab(TabGrab {
            source: self.panes[pane].scene,
            origin: Origin::Title,
            press: (x, y),
            home: self.regions.panes[pane].title,
            at: None,
        }));
    }

    fn tab_slot(&self, from: usize, x: u16) -> Option<usize> {
        let count = self.scenes.score_count();
        if from >= count {
            return None;
        }
        self.strip_layout()
            .drop_index(from, x)
            .map(|i| i.min(count - 1))
    }

    pub(in crate::app) fn drag_tab(&mut self, mut grab: TabGrab, x: u16, y: u16) {
        let Some(from) = self.scenes.index_of(grab.source) else {
            self.end_pointer_gesture();
            return;
        };
        if grab.at.is_none() && !grab.moved(x, y) {
            return;
        }
        grab.at = Some((x, y));
        let to = if grab.undocks(self) {
            // The title returns to its own slot, even over another tab.
            self.tab_slide = None;
            None
        } else if grab.reorders(self, x, y) {
            self.tab_slot(from, x)
        } else {
            // With no insertion slot, every trailing chip slides over the gap.
            self.strip_layout()
                .hits
                .iter()
                .rposition(|hit| !hit.is_empty())
        };
        if let Some(to) = to {
            self.slide_tab(from, to, Some(x));
        }
        self.pointer = Some(Pointer::Tab(grab));
        self.dirty_frame = true;
    }

    pub(in crate::app) fn release_tab(&mut self, mut grab: TabGrab, x: u16, y: u16) {
        self.dirty_frame = true;
        let Some(from) = self.scenes.index_of(grab.source) else {
            self.tab_slide = None;
            return;
        };
        if grab.at.is_none() && !grab.moved(x, y) {
            self.tab_slide = None;
            if grab.reorders(self, x, y) {
                self.select_scene(from);
            }
            return;
        }
        grab.at = Some((x, y));
        let placed = if grab.undocks(self) {
            self.undock_pane(grab.source)
        } else if grab.reorders(self, x, y) {
            self.tab_slot(from, x)
                .is_some_and(|to| to != from && self.reorder_tab(from, to))
        } else {
            grab.target(self, x, y)
                .is_some_and(|target| self.dock_tab(grab.source, target))
        };
        if placed {
            self.tab_slide = None;
        } else {
            self.return_tab(grab);
        }
    }

    fn cancel_tab_drag(&mut self, grab: TabGrab) {
        self.pointer = None;
        self.return_tab(grab);
        self.end_pointer_gesture();
    }

    fn return_tab(&mut self, grab: TabGrab) {
        self.dirty_frame = true;
        if !self.ui_settings.animation || grab.at.is_none() || grab.undocks(self) {
            self.tab_slide = None;
            return;
        }
        let started = Instant::now();
        let slide = self.tab_slide_frame(started);
        self.tab_slide = None;
        self.tab_return = Some(TabReturn {
            grab,
            started,
            slide,
        });
    }

    pub(super) fn detached_scene(&self) -> Option<SceneId> {
        let Some(Pointer::Tab(grab)) = self.pointer else {
            return None;
        };
        let (x, y) = grab.at?;
        // Stay zoomed until the title reaches the tab row.
        if self.panes.zoomed() && !grab.undocks(self) {
            return None;
        }
        (!grab.reorders(self, x, y)).then_some(grab.source)
    }

    pub(in crate::app) fn lifted_tab(&self, now: Instant) -> Option<view::LiftedTab> {
        let (grab, progress) = match (&self.pointer, &self.tab_return) {
            (Some(Pointer::Tab(grab)), _) => (grab, 0.0),
            (_, Some(back)) if self.ui_settings.animation => {
                (&back.grab, slide_progress(back.started, now))
            }
            _ => return None,
        };
        if progress >= 1.0 {
            return None;
        }
        Some(view::LiftedTab {
            index: self.scenes.index_of(grab.source)?,
            pointer: grab.at?,
            offset: grab.press.0.saturating_sub(grab.home.x),
            home: (grab.home.x, grab.home.y),
            progress,
        })
    }

    /// Keep releases and the transport stop key live. Nothing else should
    /// edit the score, change focus or steal the mouse before button-up.
    pub(in crate::app) fn tab_drag_event(&mut self, event: &Event) -> bool {
        if self.tab_return.is_some()
            && matches!(event, Event::Key(key) if key.kind == KeyEventKind::Press)
        {
            self.tab_return = None;
            self.dirty_frame = true;
        }
        let Some(Pointer::Tab(grab)) = self.pointer else {
            return false;
        };
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if key.code == KeyCode::Esc {
                    self.cancel_tab_drag(grab);
                    return true;
                }
                !matches!(
                    transport_key(key, self.capabilities, &self.keybinds),
                    Some(Command::Stop)
                ) && self.keybinds.browser_spelling(key) != Some(BindAction::Stop)
            }
            Event::Paste(_) => true,
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::Down(MouseButton::Left)
                | MouseEventKind::Drag(MouseButton::Left)
                | MouseEventKind::Up(MouseButton::Left) => false,
                MouseEventKind::Moved => {
                    // The button came up outside the terminal.
                    self.cancel_tab_drag(grab);
                    false
                }
                _ => true,
            },
            _ => false,
        }
    }
}
