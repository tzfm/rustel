//! Vim's unnamed register across scenes.
//!
//! Each score's editor keeps a register for its own put rules. This is the
//! register every scene shares: a yank or delete lands here, and a put
//! takes it back, so a yank in one scene puts in another. With the Vim
//! system clipboard setting on, a yank also goes to the system clipboard,
//! and a newer copy from another app is what `p` puts.

use std::borrow::Cow;

use super::super::*;

/// The newest yank or delete from any scene.
#[derive(Debug, Default)]
pub(in crate::app) struct VimRegister {
    text: String,
    linewise: bool,
}

impl VimRegister {
    /// What a put reads: a newer copy on the system clipboard, when the
    /// setting shares it, or else the newest yank.
    fn for_put<'a>(&'a self, clipboard: Option<&mut Box<dyn Clipboard>>) -> (Cow<'a, str>, bool) {
        let copied = clipboard
            .and_then(|clipboard| clipboard.get_text().ok())
            .filter(|text| !text.is_empty() && *text != self.text);
        match copied {
            Some(text) => {
                let linewise = crate::editor::Editor::copied_text_is_linewise(&text);
                (Cow::Owned(text), linewise)
            }
            None => (Cow::Borrowed(&self.text), self.linewise),
        }
    }
}

/// Keep the scene's newest yank or delete for every scene.
pub(super) fn keep_yank(app: &mut App) {
    let editor = app.editor();
    // The shared copy outlives this scene's editor.
    let text = editor.vim_register().unwrap_or_default().to_owned();
    let linewise = editor.vim_register_is_linewise();
    if app.ui_settings.vim_clipboard {
        // The clipboard takes its own copy.
        let _ = app.clipboard.set_text(text.clone());
    }
    app.vim_register = VimRegister { text, linewise };
}

/// Give the scene's editor the register a put reads.
pub(super) fn load_for_put(app: &mut App) {
    let clipboard = app.ui_settings.vim_clipboard.then_some(&mut app.clipboard);
    let (text, linewise) = app.vim_register.for_put(clipboard);
    let editor = &mut app.scenes.current_mut().editor;
    if editor.vim_register().unwrap_or_default() != text
        || editor.vim_register_is_linewise() != linewise
    {
        // The editor keeps its own copy for its put rules.
        editor.set_vim_register(text.into_owned(), linewise);
    }
}

/// The text `p` puts in a search box or form, if any.
pub(super) fn text_for_put(app: &mut App) -> Option<String> {
    let clipboard = app.ui_settings.vim_clipboard.then_some(&mut app.clipboard);
    // The prompt edit needs the app, so the text is copied out.
    let (text, _) = app.vim_register.for_put(clipboard);
    (!text.is_empty()).then(|| text.into_owned())
}
