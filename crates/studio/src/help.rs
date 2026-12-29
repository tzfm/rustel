//! Contextual keyboard help, kept orthogonal to the studio's panel stack.
//!
//! Help is an overlay rather than a [`super::view::PanelKind`]: opening it
//! never moves the caret, changes panel focus, dismisses a nested sheet, or
//! lets a click reach whatever it covers.  The small context card stays put
//! while the complete shortcut list beneath it scrolls.  Text wider than its
//! column wraps, and the list scrolls by drawn line.

use crossterm::event::KeyCode;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::Widget;
use unicode_width::UnicodeWidthStr;

use super::editor::{EditorKeybindings, KeyboardCapabilities};
use super::keybinds::{BindAction, KeyCombo, Keybinds};
use super::theme::Theme;
use super::view::{ellipsize, wrap_text};

/// What owns the keyboard underneath the help overlay.
///
/// Theme-editor substates are separate because their keys really are
/// different: plain `s` saves from the form, but types JSON on the code tab.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HelpContext {
    #[default]
    Editor,
    SceneRename,
    SceneLearn,
    Slider,
    /// A replay's timeline has the keyboard.
    Timeline,
    ThemePicker,
    ThemeEditorForm,
    ThemeEditorEntry,
    ThemeEditorCode,
    ThemeEditorColor,
    ThemeEditorSave,
    Reference,
    Settings,
    SettingsAbout,
    SettingsSources,
    SettingsPermissions,
    SettingsCollab,
    #[cfg(feature = "vst")]
    SettingsVst,
    Log,
    Jobs,
    Export,
    Devices,
    Set,
    Viz,
    /// The mixer panel along the top or the bottom.
    Mixer,
    /// The memory breakdown, docked along the top or the bottom.
    Memory,
    /// The knobs column beside the score.
    Knobs,
    /// The score outline beside the score.
    Outline,
    /// The shared-session details column beside the score.
    Collab,
}

impl HelpContext {
    fn title(self) -> &'static str {
        match self {
            Self::Editor => "editor",
            Self::SceneRename => "scene rename",
            Self::SceneLearn => "scene pad learn",
            Self::Slider => "live slider",
            Self::Timeline => "timeline",
            Self::ThemePicker => "theme picker",
            Self::ThemeEditorForm => "theme editor · form",
            Self::ThemeEditorEntry => "theme editor · value",
            Self::ThemeEditorCode => "theme editor · JSON",
            Self::ThemeEditorColor => "theme editor · colour",
            Self::ThemeEditorSave => "theme editor · save",
            Self::Reference => "reference",
            Self::Settings => "settings",
            Self::SettingsAbout => "settings · about",
            Self::SettingsSources => "settings · samples",
            Self::SettingsPermissions => "settings · permissions",
            Self::SettingsCollab => "settings · collaboration",
            #[cfg(feature = "vst")]
            Self::SettingsVst => "settings · vst",
            Self::Log => "log",
            Self::Jobs => "background jobs",
            Self::Export => "export",
            Self::Devices => "devices",
            Self::Set => "set panel",
            Self::Viz => "visuals panel",
            Self::Mixer => "mixer",
            Self::Memory => "memory breakdown",
            Self::Knobs => "knobs",
            Self::Outline => "score outline",
            Self::Collab => "collab panel",
        }
    }

    /// A summary names a panel chord as `{timeline}`, `{rename}` or
    /// `{show}`. The sheet fills in the chord the table holds.
    fn summary(self, keybinds: &Keybinds) -> &'static str {
        match self {
            Self::Editor if keybinds.editor_keybindings() == EditorKeybindings::Vim => {
                "Built-in Vim bindings. Custom mappings can override these keys."
            }
            Self::Editor => "Type normally; this is a modeless source editor.",
            Self::SceneRename => "The scene name is being edited; the score stays untouched.",
            Self::SceneLearn => "The current scene is waiting for a MIDI pad press.",
            Self::Slider => {
                "An armed slider owns the arrows, and in Vim's Normal the letters, until Esc."
            }
            Self::Timeline => {
                "{timeline} focuses the tape timeline; its arrows choose the block shown in the editor."
            }
            Self::ThemePicker => {
                "Moving the selection previews each theme immediately; on the chance row \
                 ←/→ rolls a new one, and ^E opens the roll on screen in the editor."
            }
            Self::ThemeEditorForm => "Every change applies live; nothing is kept until saved.",
            Self::ThemeEditorEntry => "A theme field is being typed; commit or cancel the value.",
            Self::ThemeEditorCode => "Edit the theme JSON with the normal editor keymap.",
            Self::ThemeEditorColor => "The colour under the painter is applied live.",
            Self::ThemeEditorSave => "Name the theme, then save it or save and keep it.",
            Self::Reference => "Search, browse, preview, and insert from the reference column.",
            Self::Settings => "Settings change live and are remembered when they change.",
            Self::SettingsAbout => "This page describes the terminal and runtime capabilities.",
            Self::SettingsSources => {
                "Fetch imports, cache all remote packs, refresh their lists, and clear the cache; then your folders and the studio's packs. r aliases a bank on a user import; c caches a remote pack."
            }
            Self::SettingsPermissions => {
                "The origins a score imports scripts from with await import('https://...'), and the native orchestra switch. Each row reads on or off. The studio keeps origin trusts; the orchestra switch lasts one run."
            }
            Self::SettingsCollab => {
                "Your display name and the collaboration servers Studio offers when you host or join a shared session. A session you host uses its server's subset, strudel or rustel."
            }
            #[cfg(feature = "vst")]
            Self::SettingsVst => {
                "The folders with your VST3 plugins, then the standard folders of the system. The plugin host reads all of them. Rescan after you install a plugin. A plugin that breaks on another thread stays on the audio thread with its audio thread only switch on. Space on a plugin row turns its switch on or off."
            }
            Self::Log => {
                "The newest studio messages are at the bottom of the log. v shows the running commentary underneath them."
            }
            Self::Jobs => {
                "Background work - sample downloads, exports, cache clears - with a name and how far each has got. The header chip spins while anything is running."
            }
            Self::Export => "Choose a length and format for the focused scene's render.",
            Self::Devices => "Select audio input/output hardware or copy a MIDI port call.",
            Self::Set => {
                "The set's folder: its scores, numbered when open on the strip, and under \
                 the sessions fold the tapes recorded from it. {rename} renames a tape; {show} reveals its file."
            }
            Self::Viz => {
                "Widgets that move with the music, in two docks - a column down a side or a \
                 band across the top or the bottom, each - kept with the preferences for \
                 every set: the set's name as ANSI art, a scope, an analyser, a vectorscope, \
                 the events, each in its own styles and colourings."
            }
            Self::Mixer => {
                "The desk: a strip each for the audio input, the orbits the score names, \
                 the master and this set's limiter if it has one, meters up the strips and \
                 faders on the input and the master, with the MIDI ports and the gamepads \
                 beside them. It stays while you edit."
            }
            Self::Memory => {
                "Where the header's mem goes: the parts that add up to it, each against \
                 the limit that holds it, docked along the bottom or the top beside the \
                 score. It stays while you work, and the settings sheet stands clear of it."
            }
            Self::Knobs => {
                "The numbers of the call under the caret, as sliders. The arrows write \
                 the score as they move, and the far left takes an optional entry out. \
                 Press Enter to type an exact value. A plugin keeps the knobs you add to \
                 it, and its presets sit under the rails: → opens them, Enter takes one."
            }
            Self::Outline => {
                "The score as a tree of its statements and calls. Red parts run native, \
                 purple parts need the script engine, in the theme's colours. It reads \
                 the score again when the text changes, and only while it is open."
            }
            Self::Collab => {
                "The shared session in the Collab panel: server, status, join link, subset, \
                 quick actions, everyone in the session with their pane, and a live activity feed."
            }
        }
    }

    /// The three most useful bindings for the surface underneath.  Keeping a
    /// fixed number makes the scroll viewport stable as the context changes.
    fn bindings(self) -> [(&'static str, &'static str); 3] {
        match self {
            Self::Editor => [
                ("^S / F5", "save and play the current scene"),
                ("^G / F8", "stop all sound"),
                ("^F / ^D", "argument values / function docs"),
            ],
            Self::SceneRename => [
                ("type · Backspace", "edit the scene name"),
                ("Enter", "accept the new name"),
                ("Esc", "cancel and keep the old name"),
            ],
            Self::SceneLearn => [
                ("MIDI pad", "bind that pad to the current scene"),
                ("Esc", "cancel learning"),
                ("^⇧L", "forget the scene's existing pad"),
            ],
            Self::Timeline => [
                (
                    "← / → · Home / End",
                    "choose a block; its code goes in the editor",
                ),
                (
                    "Enter",
                    "play the chosen block; the bar under the strip pans it",
                ),
                (
                    "T · Delete · Esc · ^W",
                    "exact duration / delete block / back to the text / close the tape",
                ),
            ],
            Self::Slider => [
                (
                    "←/→ · ↑/↓ (h/l · k/j)",
                    "step armed slider (held accelerates) / previous or next",
                ),
                ("Enter / Esc", "expand for exact entry / let go"),
                (
                    "drag · ⇧/Alt · wheel",
                    "set / fine (tenth) / nudge · map controllers in mixer",
                ),
            ],
            Self::Viz => [
                (
                    "Tab · Up/Down · ←/→ · Space",
                    "choose a widget / its kind / its style / its colour",
                ),
                (
                    "a · Delete · Enter · j",
                    "add / remove / artwork text / artwork alignment",
                ),
                (
                    "e · +/- · Esc",
                    "move the dock to the next edge / size it / back to the score",
                ),
            ],
            Self::Memory => [
                ("e", "the top or the bottom"),
                ("- / +", "a row shorter / taller"),
                ("Esc · click ×", "back to the score, docked / hide it"),
            ],
            Self::Mixer => [
                ("←/→ · Enter", "choose a strip / the next one"),
                ("↑/↓ · 0", "the strip's fader a decibel / back to unity"),
                (
                    "e · +/- · Esc · F4",
                    "top or bottom / taller or shorter / back to the score / hide",
                ),
            ],
            Self::Knobs => [
                ("↑/↓ · ←/→", "choose a knob / move it, Shift for one step"),
                (
                    "Enter · a · r · ⌫",
                    "type a value / add a knob / suggested knobs back / take a knob out",
                ),
                (
                    "Home · End · f · Esc",
                    "bottom or off / top / fine drag lock / back to the score",
                ),
            ],
            Self::Outline => [
                ("↑/↓ · PgUp/PgDn", "choose a node"),
                ("Enter · click", "put the caret on the node"),
                ("Esc", "back to the score"),
            ],
            Self::Collab => [
                (
                    "↑/↓ · Enter",
                    "choose / run Copy link, Copy session name, or Leave",
                ),
                ("PgUp/PgDn · wheel", "scroll the activity feed"),
                ("Esc · click ×", "hide the collab panel"),
            ],
            Self::Set => [
                (
                    "Up/Down · Enter · 1-9",
                    "choose a score / open it / open the strip's score",
                ),
                (
                    "Space · n · /",
                    "fold sessions / start a new tape / filter by name and @fields",
                ),
                (
                    "Delete · Esc · ^B",
                    "delete (Enter confirms) / back to the score / hide the panel",
                ),
            ],
            Self::ThemePicker => [
                ("type · Backspace", "filter themes by name"),
                ("Left/Right · Up/Down", "preview the previous / next theme"),
                (
                    "Enter/Esc · ^N/E/D",
                    "keep/back · new/edit/delete (delete twice)",
                ),
            ],
            Self::ThemeEditorForm => [
                ("Up/Down · PgUp/PgDn", "choose a theme field"),
                ("Left/Right · Enter", "step a value / edit or paint it"),
                ("s · Tab · Esc", "save / edit JSON / back to the themes"),
            ],
            Self::ThemeEditorEntry => [
                ("type · Backspace", "edit this field's value"),
                ("Enter", "apply the value"),
                ("Esc", "discard this field edit"),
            ],
            Self::ThemeEditorCode => [
                ("editor keys", "edit and select the theme JSON"),
                (
                    "Tab / Esc",
                    "parse and return to the form / back to the themes",
                ),
                ("s on the Form tab", "open the save sheet"),
            ],
            Self::ThemeEditorColor => [
                ("arrow keys", "move through the colour grid and apply live"),
                ("#rrggbb · Backspace", "type an exact colour"),
                ("Enter / Esc", "keep this colour / restore the old one"),
            ],
            Self::ThemeEditorSave => [
                ("type · Backspace", "edit the theme name"),
                ("Tab / Left / Right", "choose save or save & keep"),
                (
                    "Enter / Esc",
                    "save / back - or discard, when Esc raised the sheet",
                ),
            ],
            Self::Reference => [
                ("type · Backspace", "search the current tab"),
                (
                    "arrows · PgUp/PgDn · Tab",
                    "navigate, fold/open, change tab",
                ),
                (
                    "Alt+A · Enter · Space · Esc",
                    "auto preview · use · preview · go back/close",
                ),
            ],
            Self::Settings => [
                ("Up / Down", "choose a setting"),
                ("Left / Right / Space", "change the selected setting live"),
                (
                    "Tab · Enter · Esc",
                    "pages · open webcam preview / close · close",
                ),
            ],
            Self::SettingsAbout => [
                ("Tab / BackTab", "return to settings"),
                ("Esc", "close settings"),
                ("editor keys", "unclaimed keys still belong to the score"),
            ],
            Self::SettingsSources => [
                ("a / +", "import a folder, a URL, or github:user/repo"),
                (
                    "Space · Enter · r · d",
                    "on/off · refetch · alias a bank · remove",
                ),
                (
                    "c · Tab · Esc",
                    "cache this remote pack · other pages · close",
                ),
            ],
            Self::SettingsPermissions => [
                (
                    "Enter · ←/→ · Space",
                    "permit a refused origin · turn a row on or off",
                ),
                (
                    "d · Delete",
                    "remove a trusted origin, or dismiss a refused one",
                ),
                ("Tab · Esc", "other pages · close"),
            ],
            Self::SettingsCollab => [
                ("Enter · ←/→ · Space", "edit name or server · toggle subset"),
                (
                    "a / + · Del / Backspace",
                    "add a server · clear name or remove server",
                ),
                ("Tab · Esc", "other pages · close"),
            ],
            #[cfg(feature = "vst")]
            Self::SettingsVst => [
                ("a / +", "add a folder with VST3 plugins"),
                ("Enter · d", "do the selected action · remove the folder"),
                (
                    "Space · Tab · Esc",
                    "turn audio thread only on or off · other pages · close",
                ),
            ],
            Self::Log => [
                (
                    "Up/Down · PgUp/PgDn · Home/End",
                    "scroll / oldest messages / follow newest",
                ),
                (
                    "e · -/+",
                    "docked: the top or the bottom / shorter or taller",
                ),
                (
                    "v · Esc / F9",
                    "the running commentary too / close / toggle",
                ),
            ],
            Self::Jobs => [
                ("Esc", "close the list"),
                ("click the header chip", "opens this list while jobs run"),
                ("click elsewhere", "closes the list"),
            ],
            Self::Export => [
                ("Tab/Up/Down", "move between export fields"),
                ("Left/Right · type", "change a choice or numeric value"),
                ("Enter / Esc", "start rendering / close"),
            ],
            Self::Devices => [
                ("Up / Down", "choose a device or port"),
                ("Tab/BackTab · Left/Right", "switch device families"),
                ("Enter / Esc", "use the selection / close"),
            ],
        }
    }

    fn live_bindings(self, keybinds: &Keybinds) -> [(String, &'static str); 3] {
        let mut rows = self
            .bindings()
            .map(|(keys, action)| (keys.to_owned(), action));
        let hint = |action| shortcut_with_alias(keybinds, action);
        let append = |prefix: &str, action| join_hints([prefix.to_owned(), hint(action)], " · ");
        match self {
            Self::Editor if keybinds.editor_keybindings() == EditorKeybindings::Vim => {
                rows = [
                    ("i · Esc".to_owned(), "Insert mode / Normal mode"),
                    (
                        "hjkl · dd".to_owned(),
                        "move / delete a line in Normal mode",
                    ),
                    (":42 Enter".to_owned(), "go to line 42 in Normal mode"),
                ];
            }
            Self::Editor => {
                rows[0].0 = hint(BindAction::Evaluate);
                rows[1].0 = hint(BindAction::Stop);
                // Two actions on one row, in the order of the two texts. A
                // chord that is alone on the row keeps only its own text.
                let values = shortcut_hint(keybinds, BindAction::Reference);
                let docs = shortcut_hint(keybinds, BindAction::Docs);
                rows[2].1 = match (values.is_empty(), docs.is_empty()) {
                    (false, true) => "argument values",
                    (true, false) => "function docs",
                    _ => rows[2].1,
                };
                rows[2].0 = join_hints([values, docs], " / ");
            }
            Self::SceneLearn => rows[2].0 = hint(BindAction::ForgetPad),
            Self::Timeline => rows[2].0 = append("T · Delete · Esc", BindAction::CloseScene),
            Self::Mixer => rows[2].0 = append("e · +/- · Esc", BindAction::Mixer),
            Self::Set => rows[2].0 = append("Delete · Esc", BindAction::SetPanel),
            Self::Log => rows[2].0 = append("v · Esc", BindAction::Log),
            Self::Memory => rows[2].0 = append("Esc · click ×", BindAction::Memory),
            _ => {}
        }
        rows
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct HelpRow {
    keys: String,
    action: &'static str,
}

impl HelpRow {
    fn new(keys: impl Into<String>, action: &'static str) -> Self {
        Self {
            keys: super::keybinds::shortcut_label(&keys.into()).into_owned(),
            action,
        }
    }
}

/// Every shortcut promise comes from the effective dispatch table.
fn shortcut_hint(keybinds: &Keybinds, action: BindAction) -> String {
    keybinds.hint(action)
}

fn shortcut_with_alias(keybinds: &Keybinds, action: BindAction) -> String {
    let mut hints = vec![shortcut_hint(keybinds, action)];
    if let Some(alias) = keybinds.advertised_alias(action) {
        hints.push(alias.hint());
    }
    join_hints(hints, " / ")
}

/// The learned chord when the action has one, else the menu path that
/// reaches it. A shipped-unbound action still reads as reachable.
fn shortcut_or_menu(keybinds: &Keybinds, action: BindAction, menu: &str) -> String {
    let shortcut = shortcut_with_alias(keybinds, action);
    if shortcut.is_empty() {
        menu.to_owned()
    } else {
        shortcut
    }
}

fn join_hints(hints: impl IntoIterator<Item = String>, separator: &str) -> String {
    hints
        .into_iter()
        .filter(|hint| !hint.is_empty())
        .collect::<Vec<_>>()
        .join(separator)
}

/// The complete studio-wide list. Context-only keys stay in the pinned card;
/// this list is the map back to features from anywhere in the studio.
fn shortcut_rows_with_keybinds(
    capabilities: KeyboardCapabilities,
    keybinds: &Keybinds,
) -> Vec<HelpRow> {
    let hint = |action: BindAction| shortcut_hint(keybinds, action);
    let arrow_chords = |shift| {
        [KeyCode::Left, KeyCode::Right, KeyCode::Up, KeyCode::Down]
            .into_iter()
            .all(|code| keybinds.pane_chord_available(code, shift))
    };
    let resize_keys = arrow_chords(false);
    let scene_switch = |split| {
        join_hints(
            [
                super::menu::scene_shortcut_hint(
                    keybinds,
                    capabilities,
                    BindAction::PreviousScene,
                    split,
                ),
                super::menu::scene_shortcut_hint(
                    keybinds,
                    capabilities,
                    BindAction::NextScene,
                    split,
                ),
            ],
            " · ",
        )
    };
    let rows = vec![
        HelpRow::new(
            hint(BindAction::MenuBar),
            "open the menu bar; Help opens keyboard reference",
        ),
        HelpRow::new(
            shortcut_with_alias(keybinds, BindAction::Evaluate),
            "save and play the current scene",
        ),
        HelpRow::new(
            hint(BindAction::RewindEvaluate),
            "rewind update: play it from its own cycle zero, once",
        ),
        HelpRow::new(
            shortcut_with_alias(keybinds, BindAction::Stop),
            "stop all sound",
        ),
        HelpRow::new(
            hint(BindAction::FirstError),
            "jump to the first blocking error; otherwise reveal the editor cursor",
        ),
        HelpRow::new(hint(BindAction::Undo), "undo"),
        HelpRow::new(shortcut_with_alias(keybinds, BindAction::Redo), "redo"),
        HelpRow::new(
            hint(BindAction::ToggleComment),
            "comment or uncomment lines",
        ),
        HelpRow::new(
            hint(BindAction::Find),
            "find text: a regular expression; Enter next, Esc closes",
        ),
        HelpRow::new(hint(BindAction::Docs), "docs for the function at the caret"),
        HelpRow::new(
            shortcut_with_alias(keybinds, BindAction::Reference),
            "values for the argument at the caret; elsewhere the reference",
        ),
        HelpRow::new(hint(BindAction::Devices), "open devices"),
        #[cfg(feature = "remote-control")]
        HelpRow::new(
            "F1, O, R",
            "remote control: Enter enables/disables, R reveals, C copies",
        ),
        HelpRow::new(
            hint(BindAction::PianoMode),
            "piano mode: audition notes and chords",
        ),
        HelpRow::new(hint(BindAction::Settings), "open settings"),
        HelpRow::new(
            shortcut_or_menu(
                keybinds,
                BindAction::OpenGlobalPrebake,
                "Options > Global prebake",
            ),
            "open the global prebake",
        ),
        HelpRow::new(
            shortcut_or_menu(
                keybinds,
                BindAction::OpenLocalPrebake,
                "Options > Local prebake",
            ),
            "open the local prebake",
        ),
        HelpRow::new(hint(BindAction::ThemePicker), "open the theme picker"),
        HelpRow::new(hint(BindAction::SetPanel), "show or hide the set panel"),
        HelpRow::new(hint(BindAction::OpenSet), "open another set"),
        HelpRow::new(
            "n in set panel",
            "start a new session tape; keep scores and playback",
        ),
        HelpRow::new(
            "/ in set panel",
            "filter the scores by name or @field; Enter keeps, Esc restores",
        ),
        HelpRow::new(
            shortcut_with_alias(keybinds, BindAction::Log),
            "open the studio log",
        ),
        HelpRow::new(hint(BindAction::Export), "export the focused scene"),
        HelpRow::new(
            "Transport \u{25b8} Reveal last export or take",
            "show the last export or take in the file manager",
        ),
        HelpRow::new(
            format!("File \u{25b8} {}", super::menu::show_set_label()),
            "show the set's folder in the file manager",
        ),
        HelpRow::new(hint(BindAction::RecordTake), "start or finish a WAV take"),
        HelpRow::new(scene_switch(false), "one pane: previous / next scene"),
        HelpRow::new(
            scene_switch(true),
            "split: cycle the focused pane, skipping the scenes of other panes",
        ),
        HelpRow::new("Alt+1-9", "open the strip's numbered score"),
        HelpRow::new(
            "Ctrl+Shift+1-9",
            "the same, where Option types the digit's character",
        ),
        HelpRow::new(hint(BindAction::NewScene), "new scene"),
        HelpRow::new(
            shortcut_with_alias(keybinds, BindAction::DuplicateScene),
            "duplicate the current scene",
        ),
        HelpRow::new(
            {
                let rename = hint(BindAction::RenameScene);
                if rename.is_empty() {
                    "Scene > Rename scene".to_owned()
                } else {
                    rename
                }
            },
            "rename the current scene",
        ),
        HelpRow::new(
            {
                let save = hint(BindAction::SaveScene);
                if save.is_empty() {
                    "Scene > Save, or :w".to_owned()
                } else {
                    save
                }
            },
            "save the current scene, keep what plays",
        ),
        HelpRow::new(
            hint(BindAction::CloseScene),
            "write and close the current scene",
        ),
        HelpRow::new("MIDI pad / Scene menu", "launch a scene on its cycle line"),
        HelpRow::new(
            hint(BindAction::LearnPad),
            "learn a MIDI pad for this scene",
        ),
        HelpRow::new(hint(BindAction::ForgetPad), "forget this scene's pad"),
        HelpRow::new(
            hint(BindAction::SceneRewind),
            "rewind on play: this scene always starts at its own cycle zero \u{21ba}",
        ),
        HelpRow::new(
            hint(BindAction::Split),
            if keybinds.editor_keybindings() == EditorKeybindings::Vim {
                "split or close the focused pane. Shift+H closes it in the View menu"
            } else {
                "split the editor; in a split, close the focused pane"
            },
        ),
        HelpRow::new(
            hint(BindAction::HopPane),
            "split: the caret to the next pane",
        ),
        HelpRow::new(
            shortcut_or_menu(keybinds, BindAction::OpenPane, "View > Add pane"),
            "show the next hidden scene or create a scene",
        ),
        HelpRow::new(
            shortcut_or_menu(keybinds, BindAction::ZoomPane, "View > Full-size pane"),
            "split: the focused pane fills the room, or every pane comes back",
        ),
        HelpRow::new(
            shortcut_or_menu(keybinds, BindAction::ResizePane, "View > Resize pane"),
            "arrows or hjkl resize. Drag a divider or lower title's end",
        ),
        HelpRow::new(
            if resize_keys {
                "Ctrl+Alt+arrows"
            } else {
                "View > Resize pane"
            },
            if !resize_keys {
                "the terminal can take resize keys. Use arrows or hjkl in Resize pane"
            } else if !arrow_chords(true) {
                "resize. The terminal can take Shift with these keys. Use Arrange panes to swap"
            } else {
                "when the terminal sends them, resize. Add Shift to swap"
            },
        ),
        HelpRow::new(
            shortcut_or_menu(keybinds, BindAction::SwapPane, "View > Arrange panes"),
            "Tab or arrows choose a pane. Enter swaps, d docks",
        ),
        HelpRow::new(
            shortcut_or_menu(
                keybinds,
                BindAction::DockTab,
                if capabilities.enhanced && keybinds.pane_chord_available(KeyCode::Enter, false) {
                    "Ctrl+Alt+Enter"
                } else {
                    "Arrange panes, then d"
                },
            ),
            "Tab picks a pane, arrows pick a side, Space picks the center, Enter docks",
        ),
        HelpRow::new(
            shortcut_or_menu(keybinds, BindAction::MoveTabLeft, "Scene > Move tab left"),
            "move the tab one place left",
        ),
        HelpRow::new(
            shortcut_or_menu(keybinds, BindAction::MoveTabRight, "Scene > Move tab right"),
            "move the tab one place right",
        ),
        HelpRow::new(
            hint(BindAction::FocusPanels),
            "switch focus between visible panels",
        ),
        HelpRow::new(
            shortcut_with_alias(keybinds, BindAction::Mixer),
            "show or hide the mixer",
        ),
        HelpRow::new(
            hint(BindAction::VisualsOne),
            "show or hide the first visuals dock",
        ),
        HelpRow::new(
            hint(BindAction::VisualsTwo),
            "show or hide the second visuals dock",
        ),
        HelpRow::new(hint(BindAction::Wrap), "word wrap on or off"),
        HelpRow::new(
            format!(
                "{}/{}",
                keybinds.hint(BindAction::MasterUp),
                keybinds.hint(BindAction::MasterDown)
            ),
            "raise / lower master volume",
        ),
        HelpRow::new(
            "Alt+Up/Down",
            "nudge the slider under the caret by its step",
        ),
        HelpRow::new(
            hint(BindAction::ArmSlider),
            "arm the nearest slider for the arrows",
        ),
        HelpRow::new(hint(BindAction::Zen), "toggle zen mode"),
        HelpRow::new(hint(BindAction::SelectAll), "select all score text"),
        HelpRow::new(
            format!(
                "{}/{}/{}",
                keybinds.hint(BindAction::Copy),
                keybinds.hint(BindAction::Cut),
                keybinds.hint(BindAction::Paste)
            ),
            "copy / cut / paste",
        ),
        HelpRow::new(
            shortcut_or_menu(
                keybinds,
                BindAction::CopyWithPrebakes,
                "Edit > Copy with prebakes",
            ),
            "copy the score with its used prebakes",
        ),
        HelpRow::new(
            shortcut_or_menu(keybinds, BindAction::Format, "Edit > Format"),
            "format the score or selection",
        ),
        HelpRow::new("Shift+movement", "extend the text selection"),
        HelpRow::new(
            "Shift+Home/End",
            // Ghostty on Linux scrolls its history with these two keys and
            // sends neither of them to the studio.
            if keybinds.delivers(&KeyCombo {
                code: KeyCode::End,
                control: false,
                shift: true,
            }) {
                "select to the start / end of the line"
            } else {
                "not sent by this terminal - free them in its config"
            },
        ),
        HelpRow::new("Alt+Left/Right", "move by word"),
        HelpRow::new(
            hint(BindAction::Quit),
            "write edited scenes and quit (press it twice)",
        ),
    ];
    rows
}

/// Scroll position for the broad list. No focus or panel state lives here.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HelpState {
    pub scroll: usize,
}

impl HelpState {
    fn move_by(&mut self, delta: isize, layout: &HelpLayout) {
        self.scroll = self
            .scroll
            .saturating_add_signed(delta)
            .min(layout.max_scroll());
    }

    /// Handle a navigation key. Closing is deliberately left to the app so
    /// `Esc` and `F1` have one obvious routing point.
    pub fn scroll_key(&mut self, code: KeyCode, layout: &HelpLayout) -> bool {
        let page = layout.list.height.max(1) as isize;
        match code {
            KeyCode::Up => self.move_by(-1, layout),
            KeyCode::Down => self.move_by(1, layout),
            KeyCode::PageUp => self.move_by(-page, layout),
            KeyCode::PageDown => self.move_by(page, layout),
            KeyCode::Home => self.scroll = 0,
            KeyCode::End => self.scroll = layout.max_scroll(),
            _ => return false,
        }
        true
    }

    pub fn wheel(&mut self, upwards: bool, layout: &HelpLayout) {
        self.move_by(if upwards { -3 } else { 3 }, layout);
    }
}

/// One drawn line of a binding: its part of the key column, then of the
/// action column.
type BindingLine = (String, String);

/// Where the sheet stands and every line it holds, wrapped to its columns.
/// The drawing and the scroll keys share it, so a key stops where the
/// screen does.
pub struct HelpLayout {
    panel: Rect,
    /// How to leave help, then the transport.
    pinned: Vec<BindingLine>,
    /// What has the keyboard under the sheet, and its keys.
    summary: Vec<String>,
    context: Vec<BindingLine>,
    /// The room under the rule, and the list that scrolls in it.
    list: Rect,
    rows: Vec<BindingLine>,
}

impl HelpLayout {
    /// What stands before the summary, and how far its other lines go in.
    const SUMMARY_LABEL: &'static str = "NOW  ";
    /// The card with each of its texts on one line.
    const SHORT_CARD: usize = 6;
    /// The lines the list keeps before the card gives up some of its own.
    const LIST_LINES: usize = 3;

    /// `None` where the frame has no room for the sheet.
    pub fn new(
        available: Rect,
        context: HelpContext,
        capabilities: KeyboardCapabilities,
        keybinds: &Keybinds,
    ) -> Option<Self> {
        let panel = HelpView::geometry(available)?;
        // Inside the border, over the footer line.
        let inner = Rect::new(panel.x + 2, panel.y + 1, panel.width - 4, panel.height - 3);
        let width = usize::from(inner.width);

        let leave = join_hints(
            [
                shortcut_hint(keybinds, BindAction::MenuBar),
                "Esc".to_owned(),
            ],
            " / ",
        );
        let transport = format!(
            "{} · {}",
            shortcut_with_alias(keybinds, BindAction::Evaluate).replace(" / ", "/"),
            shortcut_with_alias(keybinds, BindAction::Stop).replace(" / ", "/")
        );
        let fixed = [
            (leave, "close help and return exactly where you were"),
            (transport, "update and stop stay live while help is open"),
        ];
        let own = context.live_bindings(keybinds);
        // The rule takes a line. A short sheet cuts the card, the summary
        // first, before the list goes.
        let most = (usize::from(inner.height) - 1)
            .saturating_sub(Self::LIST_LINES)
            .max(Self::SHORT_CARD);
        let lines = |rows: &[(String, &str)], most| -> Vec<BindingLine> {
            rows.iter()
                .flat_map(|(keys, action)| binding_lines(keys, action, width, most))
                .collect()
        };
        let mut pinned = lines(&fixed, most);
        let mut bindings = lines(&own, most);
        if pinned.len() + bindings.len() >= most {
            pinned = lines(&fixed, 1);
            bindings = lines(&own, 1);
        }
        let summary = wrap_within(
            &super::keybinds::shortcut_label(context.summary(keybinds))
                .replace("{timeline}", &keybinds.hint(BindAction::FocusTimeline))
                .replace("{rename}", &keybinds.hint(BindAction::RenameFile))
                .replace("{show}", &keybinds.hint(BindAction::ShowFile)),
            width - Self::SUMMARY_LABEL.len(),
            most - pinned.len() - bindings.len(),
        );
        let card = (pinned.len() + summary.len() + bindings.len()) as u16;
        let rows = shortcut_rows_with_keybinds(capabilities, keybinds)
            .iter()
            .flat_map(|row| binding_lines(&row.keys, row.action, width, usize::MAX))
            .collect();
        Some(Self {
            panel,
            pinned,
            summary,
            context: bindings,
            list: Rect::new(
                inner.x,
                inner.y + card + 1,
                inner.width,
                inner.height - card - 1,
            ),
            rows,
        })
    }

    fn max_scroll(&self) -> usize {
        self.rows
            .len()
            .saturating_sub(usize::from(self.list.height))
    }
}

/// Wraps `text` into at most `most` lines. What the last line has no room
/// for ends in an ellipsis.
fn wrap_within(text: &str, width: usize, most: usize) -> Vec<String> {
    let mut lines = wrap_text(text, width);
    if lines.len() > most {
        let rest = lines.split_off(most.saturating_sub(1)).join(" ");
        lines.push(ellipsize(&rest, width as u16));
    }
    lines
}

/// The key column of a sheet `width` cells wide inside.
fn key_width(width: usize) -> usize {
    (width / 3).clamp(10, 24)
}

/// A binding's lines, at most `most` of them. The keys and the action wrap
/// each in its own column.
fn binding_lines(keys: &str, action: &str, width: usize, most: usize) -> Vec<BindingLine> {
    // The reference is the one page whose whole job is naming keys, so a
    // modifier the console cannot draw is a box where the answer should
    // be. Every row and the learn strip alike are spelled through here.
    let keys = super::keybinds::shortcut_label(keys);
    let keys = crate::terminal::safe_text(&keys);
    let key_width = key_width(width);
    let mut keys = wrap_within(&keys, key_width, most);
    let mut actions = wrap_within(action, width - key_width - 1, most);
    let count = keys.len().max(actions.len());
    keys.resize(count, String::new());
    actions.resize(count, String::new());
    keys.into_iter().zip(actions).collect()
}

/// The top-most modal help sheet.
pub struct HelpView<'a> {
    pub state: HelpState,
    pub context: HelpContext,
    pub capabilities: KeyboardCapabilities,
    pub keybinds: &'a Keybinds,
    pub theme: &'a Theme,
}

impl HelpView<'_> {
    /// A centred sheet, tall enough to keep the context card visible and to
    /// show at least one broad shortcut below it.
    pub fn geometry(available: Rect) -> Option<Rect> {
        let width = available.width.saturating_sub(2).min(96);
        let height = available.height.saturating_sub(2).min(30);
        if width < 28 || height < 11 {
            return None;
        }
        Some(Rect::new(
            available.x + available.width.saturating_sub(width) / 2,
            available.y + available.height.saturating_sub(height) / 2,
            width,
            height,
        ))
    }
}

/// Draws one line of a binding on row `y`, in the columns of `list`.
fn draw_binding(
    buffer: &mut Buffer,
    list: Rect,
    y: u16,
    (keys, action): &BindingLine,
    style: Style,
    theme: &Theme,
) {
    let key_width = key_width(usize::from(list.width)) as u16;
    buffer.set_stringn(
        list.x,
        y,
        keys,
        usize::from(key_width),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    );
    buffer.set_stringn(
        list.x + key_width + 1,
        y,
        action,
        usize::from(list.width - key_width - 1),
        style,
    );
}

impl Widget for HelpView<'_> {
    fn render(self, available: Rect, buffer: &mut Buffer) {
        let Some(layout) =
            HelpLayout::new(available, self.context, self.capabilities, self.keybinds)
        else {
            return;
        };
        let theme = self.theme;
        let panel = layout.panel;
        super::view::draw_sheet(buffer, panel, theme);

        let title = "keyboard help";
        super::view::draw_sheet_title(buffer, panel, title, theme);
        let context_title = format!(" {} ", self.context.title());
        let context_width = UnicodeWidthStr::width(context_title.as_str()) as u16;
        // The title takes a space each side.
        if panel.width > context_width + UnicodeWidthStr::width(title) as u16 + 7 {
            buffer.set_stringn(
                panel.right().saturating_sub(context_width + 2),
                panel.y,
                &context_title,
                usize::from(context_width),
                Style::default().fg(theme.muted).bg(theme.overlay),
            );
        }

        let list = layout.list;
        let foreground = Style::default().fg(theme.foreground);
        let muted = Style::default().fg(theme.muted);
        let now = Style::default().fg(theme.ok).add_modifier(Modifier::BOLD);
        let mut y = panel.y + 1;
        for line in &layout.pinned {
            draw_binding(buffer, list, y, line, foreground, theme);
            y += 1;
        }
        let label = HelpLayout::SUMMARY_LABEL;
        buffer.set_string(list.x, y, label, now);
        for line in &layout.summary {
            buffer.set_string(list.x + label.len() as u16, y, line, now);
            y += 1;
        }
        for line in &layout.context {
            draw_binding(buffer, list, y, line, muted, theme);
            y += 1;
        }

        let divider_y = list.y - 1;
        for x in list.x..list.right() {
            if let Some(cell) = buffer.cell_mut((x, divider_y)) {
                cell.set_symbol("─")
                    .set_style(Style::default().fg(theme.rule).bg(theme.overlay));
            }
        }
        buffer.set_stringn(
            list.x + 1,
            divider_y,
            " all studio shortcuts ",
            usize::from(list.width.saturating_sub(2)),
            Style::default()
                .fg(theme.foreground)
                .bg(theme.overlay)
                .add_modifier(Modifier::BOLD),
        );

        let first = self.state.scroll.min(layout.max_scroll());
        for (y, line) in (list.y..list.bottom()).zip(&layout.rows[first..]) {
            draw_binding(buffer, list, y, line, foreground, theme);
        }

        let count = layout.rows.len();
        let last = count.min(first + usize::from(list.height));
        let position = format!("{}-{last} / {count}", first + 1);
        let position_width = UnicodeWidthStr::width(position.as_str()) as u16;
        let footer = Rect::new(
            list.x,
            list.y,
            list.width.saturating_sub(position_width + 2),
            panel.bottom() - 1 - list.y,
        );
        super::view::draw_hint_line(
            buffer,
            footer,
            list.bottom(),
            ["Up/Down", "PgUp/PgDn", "Home/End", "wheel"],
            theme,
        );
        if position_width < list.width {
            buffer.set_stringn(
                list.right().saturating_sub(position_width),
                list.bottom(),
                &position,
                usize::from(position_width),
                muted,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(buffer: &Buffer) -> String {
        (buffer.area.y..buffer.area.bottom())
            .map(|y| {
                (buffer.area.x..buffer.area.right())
                    .filter_map(|x| buffer.cell((x, y)))
                    .map(|cell| cell.symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Help names the values chord and the docs chord on two rows, with
    /// Ctrl+Space beside Ctrl+F. Each row follows its own action.
    #[test]
    fn help_names_the_values_chord_and_the_docs_chord_apart() {
        use super::super::keybinds::KeyCombo;
        let keys_for = |binds: &Keybinds, action: &str| {
            shortcut_rows_with_keybinds(KeyboardCapabilities::legacy(), binds)
                .into_iter()
                .find(|row| row.action == action)
                .unwrap_or_else(|| panic!("help contains {action:?}"))
                .keys
        };
        let values = "values for the argument at the caret; elsewhere the reference";
        let docs = "docs for the function at the caret";
        let mut binds = Keybinds::default();
        assert_eq!(keys_for(&binds, values), "^F / ^Space");
        assert_eq!(keys_for(&binds, docs), "^D");
        let editor = HelpContext::Editor.live_bindings(&binds);
        assert_eq!(editor[2].0, "^F / ^D");
        assert_eq!(editor[2].1, "argument values / function docs");

        binds.learn(BindAction::Docs, KeyCombo::parse("f3"));
        assert_eq!(keys_for(&binds, values), "^F / ^Space");
        assert_eq!(keys_for(&binds, docs), "F3");
        assert_eq!(HelpContext::Editor.live_bindings(&binds)[2].0, "^F / F3");
        binds.unbind(BindAction::Docs);
        assert_eq!(
            HelpContext::Editor.live_bindings(&binds)[2],
            ("^F".to_owned(), "argument values")
        );
    }

    #[test]
    fn context_and_transport_guidance_stay_pinned_when_the_list_scrolls() {
        let theme = Theme::built_in_default();
        let keybinds = Keybinds::default();
        let area = Rect::new(0, 0, 90, 20);
        let layout = HelpLayout::new(
            area,
            HelpContext::ThemePicker,
            KeyboardCapabilities::legacy(),
            &keybinds,
        )
        .expect("the sheet fits");
        let mut state = HelpState::default();
        state.scroll_key(KeyCode::End, &layout);
        let mut buffer = Buffer::empty(area);
        HelpView {
            state,
            context: HelpContext::ThemePicker,
            capabilities: KeyboardCapabilities::legacy(),
            keybinds: &keybinds,
            theme: &theme,
        }
        .render(area, &mut buffer);
        let text = text_of(&buffer);

        assert!(text.contains("theme picker"), "{text}");
        assert!(text.contains("Moving the selection previews"), "{text}");
        assert!(text.contains("type · Backspace"), "{text}");
        assert!(text.contains("Left/Right · Up/Down"), "{text}");
        assert!(text.contains("^Enter/F5 · ^./F8"), "{text}");
        assert!(
            !text.contains("Ctrl+") && !text.contains('\u{2318}'),
            "one convention in help too: {text}"
        );
        assert!(text.contains("write edited scenes and quit"), "{text}");
        assert!(
            !text.contains("open the menu bar; Help opens keyboard reference"),
            "the broad list really moved: {text}"
        );
    }

    #[test]
    fn every_supported_scroll_key_clamps_to_the_list() {
        let layout = HelpLayout::new(
            Rect::new(0, 0, 80, 18),
            HelpContext::Editor,
            KeyboardCapabilities::legacy(),
            &Keybinds::default(),
        )
        .expect("the sheet fits");
        let mut state = HelpState::default();
        assert!(state.scroll_key(KeyCode::Down, &layout));
        assert_eq!(state.scroll, 1);
        assert!(state.scroll_key(KeyCode::PageDown, &layout));
        assert!(state.scroll > 1);
        assert!(state.scroll_key(KeyCode::End, &layout));
        let end = state.scroll;
        state.wheel(false, &layout);
        assert_eq!(state.scroll, end);
        state.wheel(true, &layout);
        assert!(state.scroll < end);
        assert!(state.scroll_key(KeyCode::Home, &layout));
        assert_eq!(state.scroll, 0);
        assert!(!state.scroll_key(KeyCode::Char('x'), &layout));
    }

    /// What a column has no room for goes on in the next line, so a terminal
    /// of 80 columns shows every key, action and summary whole.
    #[test]
    fn no_text_of_the_sheet_is_cut_at_the_usual_sizes() {
        let theme = Theme::built_in_default();
        let keybinds = Keybinds::default();
        let capabilities = KeyboardCapabilities::legacy();
        for (area, context) in [
            (Rect::new(0, 0, 80, 24), HelpContext::Viz),
            (Rect::new(0, 0, 80, 24), HelpContext::SettingsPermissions),
            (Rect::new(0, 0, 150, 40), HelpContext::Knobs),
        ] {
            let panel = HelpView::geometry(area).expect("the sheet fits");
            // The keys, the actions and the summary, each read down its own
            // column at every place the list scrolls to.
            let mut read = [String::new(), String::new(), String::new()];
            for scroll in 0..90 {
                let mut buffer = Buffer::empty(area);
                HelpView {
                    state: HelpState { scroll },
                    context,
                    capabilities,
                    keybinds: &keybinds,
                    theme: &theme,
                }
                .render(area, &mut buffer);
                let right = panel.right() - 2;
                for (column, (from, to)) in read.iter_mut().zip([
                    (panel.x + 2, panel.x + 26),
                    (panel.x + 27, right),
                    (panel.x + 7, right),
                ]) {
                    let strip = Rect::new(from, panel.y, to - from, panel.height);
                    let mut lines = Buffer::empty(strip);
                    for at in strip.positions() {
                        lines[at] = buffer[at].clone();
                    }
                    for word in text_of(&lines).split_whitespace() {
                        column.push_str(word);
                        column.push(' ');
                    }
                }
            }
            let [keys, actions, summary] = read;
            assert!(summary.contains(context.summary(&keybinds)), "{summary}");
            let own = context.live_bindings(&keybinds);
            let list = shortcut_rows_with_keybinds(capabilities, &keybinds);
            for (chord, action) in own
                .into_iter()
                .chain(list.into_iter().map(|row| (row.keys, row.action)))
            {
                let chord = crate::terminal::safe_text(&chord).into_owned();
                assert!(keys.contains(&chord), "{area}: {chord:?} is cut");
                assert!(actions.contains(action), "{area}: {action:?} is cut");
            }
        }
    }

    #[test]
    fn shortcut_help_says_when_the_terminal_does_not_send_shift_home_and_end() {
        use super::super::keybinds::Reach;
        use super::super::terminal::conflicts::{ForceDesktopForTest, ForcePlatformForTest};

        let _platform = ForcePlatformForTest::set("linux");
        let _desktop = ForceDesktopForTest::set("");
        for (terminal, sent) in [("kitty", true), ("Ghostty", false)] {
            let mut keybinds = Keybinds::default();
            keybinds.set_reach(Reach {
                enhanced: true,
                terminal: terminal.to_owned(),
            });
            let rows = shortcut_rows_with_keybinds(KeyboardCapabilities::enhanced(), &keybinds);
            let row = rows
                .iter()
                .find(|row| row.keys.ends_with("Home/End"))
                .expect("help has the row");
            assert_eq!(row.action.starts_with("select"), sent, "{terminal}");
        }
    }

    #[test]
    fn context_cards_retire_rebound_and_unbound_chords() {
        use super::super::keybinds::{KeyCombo, Reach};
        let mut binds = Keybinds::default();
        binds.set_reach(Reach {
            enhanced: false,
            terminal: "conhost".to_owned(),
        });
        assert_eq!(HelpContext::SceneLearn.live_bindings(&binds)[2].0, "⇧F8");
        binds.learn(
            BindAction::Evaluate,
            Some(KeyCombo::parse("ctrl+y").unwrap()),
        );
        binds.unbind(BindAction::Stop);
        binds.unbind(BindAction::Reference);
        assert_eq!(
            HelpContext::Editor.live_bindings(&binds)[2],
            ("^D".to_owned(), "function docs")
        );
        binds.unbind(BindAction::Docs);
        let editor = HelpContext::Editor.live_bindings(&binds);
        assert_eq!(editor[0].0, "^Y");
        assert_eq!(editor[1].0, "");
        assert_eq!(editor[2].0, "");
        binds.unbind(BindAction::Mixer);
        assert_eq!(
            HelpContext::Mixer.live_bindings(&binds)[2].0,
            "e · +/- · Esc"
        );
        binds.unbind(BindAction::CloseScene);
        assert_eq!(
            HelpContext::Timeline.live_bindings(&binds)[2].0,
            "T · Delete · Esc"
        );
    }
}
