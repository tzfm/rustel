use std::fmt;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClipboardError(pub String);

impl fmt::Display for ClipboardError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ClipboardError {}

/// Text-only clipboard seam.  Tests never touch the desktop clipboard, and a
/// terminal running over SSH can retain an in-process fallback even when no
/// X11/Wayland/Win32 pasteboard is available.
pub trait Clipboard {
    fn get_text(&mut self) -> Result<String, ClipboardError>;
    fn set_text(&mut self, text: String) -> Result<(), ClipboardError>;
    /// The copy the terminal should take, once: a copy made where no desktop
    /// clipboard exists, such as over SSH or in a browser VM.
    fn take_terminal_copy(&mut self) -> Option<&str> {
        None
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MemoryClipboard {
    text: Option<String>,
}

impl MemoryClipboard {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: Some(text.into()),
        }
    }

    pub fn contents(&self) -> Option<&str> {
        self.text.as_deref()
    }
}

impl Clipboard for MemoryClipboard {
    fn get_text(&mut self) -> Result<String, ClipboardError> {
        self.text
            .clone()
            .ok_or_else(|| ClipboardError("clipboard contains no text".into()))
    }

    fn set_text(&mut self, text: String) -> Result<(), ClipboardError> {
        self.text = Some(text);
        Ok(())
    }
}

/// System clipboard with an always-available process-local fallback.
///
/// The arboard handle deliberately lives for the whole UI session: on Linux
/// the process that owns clipboard text may need to remain alive to serve it.
pub struct PlatformClipboard {
    system: Option<arboard::Clipboard>,
    fallback: MemoryClipboard,
    terminal_copy_pending: bool,
}

impl fmt::Debug for PlatformClipboard {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PlatformClipboard")
            .field("system_available", &self.system.is_some())
            .field("fallback", &self.fallback)
            .finish()
    }
}

impl Default for PlatformClipboard {
    fn default() -> Self {
        Self::new()
    }
}

impl PlatformClipboard {
    pub fn new() -> Self {
        Self {
            system: arboard::Clipboard::new().ok(),
            fallback: MemoryClipboard::default(),
            terminal_copy_pending: false,
        }
    }

    pub fn system_available(&self) -> bool {
        self.system.is_some()
    }
}

impl Clipboard for PlatformClipboard {
    fn get_text(&mut self) -> Result<String, ClipboardError> {
        if let Some(system) = &mut self.system {
            match system.get_text() {
                Ok(text) => {
                    self.fallback.set_text(text.clone())?;
                    return Ok(text);
                }
                // A busy clipboard is worth a patient retry - Windows
                // clipboard opens fail while another process holds it. A
                // terminal that reports no clipboard at all is not:
                // fall through to the process-local fallback.
                Err(arboard::Error::ClipboardOccupied) => {
                    let mut text = None;
                    for attempt in 0..5 {
                        match system.get_text() {
                            Ok(found) => {
                                text = Some(found);
                                break;
                            }
                            Err(arboard::Error::ClipboardOccupied) if attempt < 4 => {
                                std::thread::sleep(std::time::Duration::from_millis(
                                    25 * (attempt as u64 + 1),
                                ));
                            }
                            Err(_) => break,
                        }
                    }
                    if let Some(found) = text {
                        self.fallback.set_text(found.clone())?;
                        return Ok(found);
                    }
                }
                _ => {}
            }
        }
        self.fallback.get_text()
    }

    fn set_text(&mut self, text: String) -> Result<(), ClipboardError> {
        if self.system.is_none() {
            self.terminal_copy_pending = true;
            return self.fallback.set_text(text);
        }
        // The in-process copy always lands: the ordinary editor operation
        // remains useful in a headless terminal even when the desktop
        // clipboard is unavailable or temporarily busy.
        self.fallback.set_text(text.clone())?;
        if let Some(system) = &mut self.system {
            // A busy clipboard is worth a patient retry: Windows clipboard
            // opens fail while another process holds it, for example a
            // clipboard manager or another job on a shared runner, and one
            // immediate retry is not enough. A few short waits, about a
            // quarter second in all, are. Anything still busy, or any other
            // error, is reported, so the status line never says "copied"
            // when the OS clipboard did not change.
            let mut busy: Option<arboard::Error> = None;
            for attempt in 0..5 {
                match system.set_text(text.clone()) {
                    Ok(()) => {
                        busy = None;
                        break;
                    }
                    Err(error @ arboard::Error::ClipboardOccupied) => {
                        busy = Some(error);
                        if attempt < 4 {
                            std::thread::sleep(std::time::Duration::from_millis(
                                25 * (attempt as u64 + 1),
                            ));
                        }
                    }
                    Err(other) => return Err(ClipboardError(other.to_string())),
                }
            }
            if let Some(error) = busy {
                return Err(ClipboardError(format!("the clipboard is busy ({error})")));
            }
        }
        Ok(())
    }

    fn take_terminal_copy(&mut self) -> Option<&str> {
        if !std::mem::take(&mut self.terminal_copy_pending) {
            return None;
        }
        self.fallback.contents()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_without_a_desktop_clipboard_goes_to_the_terminal_once() {
        let mut clipboard = PlatformClipboard {
            system: None,
            fallback: MemoryClipboard::default(),
            terminal_copy_pending: false,
        };
        assert_eq!(clipboard.take_terminal_copy(), None);
        clipboard.set_text("note(\"c3\")".into()).unwrap();
        assert_eq!(clipboard.take_terminal_copy(), Some("note(\"c3\")"));
        assert_eq!(clipboard.take_terminal_copy(), None);
        assert_eq!(clipboard.get_text().unwrap(), "note(\"c3\")");
    }
}
