//! Decoupled input, mouse (including Back/Forward side buttons), pointer shape, and outcomes.

use std::path::PathBuf;

use crossterm::event::{KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

/// Mouse buttons understood by the explorer, extending crossterm with standard
/// browser Back/Forward thumb buttons (`XButton1`/`XButton2`, SGR 8/9).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExplorerMouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

impl From<MouseButton> for ExplorerMouseButton {
    fn from(button: MouseButton) -> Self {
        match button {
            MouseButton::Left => Self::Left,
            MouseButton::Right => Self::Right,
            MouseButton::Middle => Self::Middle,
        }
    }
}

/// Mouse event kind understood by the explorer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExplorerMouseKind {
    Down(ExplorerMouseButton),
    Up(ExplorerMouseButton),
    Drag(ExplorerMouseButton),
    Moved,
    ScrollUp,
    ScrollDown,
    ScrollLeft,
    ScrollRight,
}

impl From<MouseEventKind> for ExplorerMouseKind {
    fn from(kind: MouseEventKind) -> Self {
        match kind {
            MouseEventKind::Down(b) => Self::Down(b.into()),
            MouseEventKind::Up(b) => Self::Up(b.into()),
            MouseEventKind::Drag(b) => Self::Drag(b.into()),
            MouseEventKind::Moved => Self::Moved,
            MouseEventKind::ScrollUp => Self::ScrollUp,
            MouseEventKind::ScrollDown => Self::ScrollDown,
            MouseEventKind::ScrollLeft => Self::ScrollLeft,
            MouseEventKind::ScrollRight => Self::ScrollRight,
        }
    }
}

/// One mouse event routed into the explorer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExplorerMouseEvent {
    pub kind: ExplorerMouseKind,
    pub column: u16,
    pub row: u16,
    pub modifiers: KeyModifiers,
}

impl From<MouseEvent> for ExplorerMouseEvent {
    fn from(event: MouseEvent) -> Self {
        Self {
            kind: event.kind.into(),
            column: event.column,
            row: event.row,
            modifiers: event.modifiers,
        }
    }
}

/// Every terminal event the explorer handles.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExplorerInput {
    Key(KeyEvent),
    Mouse(ExplorerMouseEvent),
    Paste(String),
    Resize(u16, u16),
    FocusGained,
    FocusLost,
}

/// Desired mouse cursor shape (maps cleanly to OSC 22 in terminals that support it).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ExplorerPointerShape {
    #[default]
    Default,
    Pointer,
    Text,
    Grabbing,
}

/// Result returned from handling an input event or polling background work.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExplorerOutcome {
    /// Event was consumed; nothing external needs to happen.
    None,
    /// State changed and the screen should be redrawn.
    Dirty,
    /// User canceled/closed the explorer (`Esc`, `[ × ]`, `[ Cancel ]`, or backdrop click).
    Dismissed,
    /// User confirmed one or more filesystem paths (single item or multi-selected batch).
    Confirmed(Vec<PathBuf>),
    /// User confirmed a raw spec (URL or `github:user/repo`) in the Path Bar.
    ConfirmedRaw(String),
    /// User double-clicked / activated a specific sub-item inside the preview pane
    /// (for example, opening a specific scene inside a Rustel Set).
    ConfirmedSubItem { parent: PathBuf, item_path: PathBuf },
    /// User explicitly pressed `Space` or clicked `[ ▶ Play ]` / `[ ■ Stop ]` on an audio item.
    AuditionToggle(PathBuf),
    /// Any active explorer audio audition should stop immediately.
    AuditionStop,
}

impl ExplorerOutcome {
    pub fn is_closing(&self) -> bool {
        matches!(
            self,
            Self::Dismissed
                | Self::Confirmed(_)
                | Self::ConfirmedRaw(_)
                | Self::ConfirmedSubItem { .. }
        )
    }
}
