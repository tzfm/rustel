//! VST3 plugins in the Studio: the plugin folders of the Settings sheet, the
//! plugin list of the reference column, the word lists a completion opens
//! in a plugin call, and the plugin rows of the memory breakdown.
//!
//! The process has one plugin host. The program that runs the Studio starts
//! the host and its plugin scan in the background. With no such start, the
//! host starts when one of the two vst tabs shows, when a completion opens
//! in a plugin call, or when a score names a plugin, and before this the
//! Studio reads no plugin folder. The memory breakdown reads a started host
//! and starts none.

use rustel_runtime::lint::scan;
use rustel_runtime::vst::{self, PluginInfo, Status, canonical};

use super::args::{members, parameter_edit};
use super::sets::shorten_home;
use super::*;
use crate::memory::PluginMemory;
use crate::reference::{PluginRow, PluginWords, VstSection, VstTab, key_words, rank_names};

/// How often the reference column reads the plugin list while its vst tab
/// shows.
const PLUGIN_REFRESH: Duration = Duration::from_millis(1_000);

/// A plugin loads on the plugin thread, and the list tells the column the
/// end of the load. While a plugin loads, the column reads the list 10 times
/// a second.
const PLUGIN_LOADING_REFRESH: Duration = Duration::from_millis(100);

/// The plugin rows of the memory breakdown: each plugin of the host in its
/// load, loaded, or failed. The facts come in the order of their use, as a
/// narrow column cuts the end. A loaded plugin with the fault of a copy says
/// the fault last.
fn plugin_memory(plugins: &[PluginInfo]) -> Vec<PluginMemory> {
    plugins
        .iter()
        .filter(|plugin| plugin.status != Status::Found)
        .map(|plugin| {
            let name = &plugin.name;
            let label = match &plugin.status {
                Status::Ready => {
                    // A plugin with no latency shows none.
                    let latency = plugin
                        .latency
                        .filter(|frames| *frames > 0)
                        .map(|frames| format!(" · latency {frames} samples"))
                        .unwrap_or_default();
                    let fault = plugin
                        .fault
                        .as_ref()
                        .map(|fault| format!(" · {fault}"))
                        .unwrap_or_default();
                    format!(
                        "{name} · {} running · {} ms{latency}{fault}",
                        plugin.running,
                        plugin.load_time.as_millis()
                    )
                }
                Status::Failed(reason) => format!("{name} · failed: {reason}"),
                Status::Found | Status::Loading => format!("{name} · loading"),
            };
            let loaded = plugin.status == Status::Ready;
            PluginMemory {
                label,
                loaded,
                idle: loaded && plugin.running == 0 && plugin.fault.is_none(),
            }
        })
        .collect()
}

/// A plugin name or a preset name as a word list writes the name into a
/// string of the score. A quote or a backslash would end or change the
/// string. The host finds a name with no punctuation too.
fn in_a_string(name: String) -> String {
    name.replace(['"', '\'', '`', '\\'], "")
}

/// The words of a word list of a plugin call, and the text beside each
/// word, as the host has them now. The host starts on first use. A key
/// list and a preset list ask for the load of their plugin, and have the
/// words of the plugin after the load. No call waits.
fn plugin_words(words: &PluginWords) -> (Vec<String>, Vec<String>) {
    let host = vst::host();
    let loaded = |name: &str| match host.resolve(name, false) {
        vst::Resolved::Ready(_, plugin) => Some(plugin),
        _ => None,
    };
    match words {
        // A load or a test tells an instrument from an effect, so a bundle
        // with none of the two yet is in the 2 lists. A bundle that failed
        // has no plugin to name.
        PluginWords::Names { instrument } => {
            let listed = host.plugins().into_iter().filter(|plugin| {
                !matches!(plugin.status, Status::Failed(_))
                    && (plugin.categories.is_empty() || plugin.instrument == *instrument)
            });
            (
                listed.map(|plugin| in_a_string(plugin.name)).collect(),
                Vec::new(),
            )
        }
        PluginWords::Keys(name) => match loaded(name) {
            Some(plugin) => key_words(plugin.params(), plugin.midi_ccs()),
            None => key_words(&[], &[]),
        },
        // The preset folder has the name of the plugin, not the name the
        // score wrote.
        PluginWords::Presets(name) => {
            let presets = loaded(name).and_then(|plugin| host.presets(plugin.name()));
            let presets = presets.unwrap_or_default().into_iter().map(in_a_string);
            (presets.collect(), Vec::new())
        }
    }
}

/// True when `named`, the plugin name of a call, names the plugin that the
/// list shows as `plugin`. The host also finds a plugin by a part of its
/// name or by its bundle name, so `.vst("fixture")` is a call of Rustel
/// Fixture. The call starts no host.
fn names_plugin(named: &str, plugin: &str) -> bool {
    canonical(named) == canonical(plugin)
        || vst::started()
            .and_then(|host| host.found_name(named))
            .is_some_and(|found| found == plugin)
}

/// The nearest plugin call, including a caret on its name or inside a
/// nested parameter value. A string or a comment opens no call.
fn plugin_call(source: &str, caret: usize) -> Option<(String, usize)> {
    let code = rustel_runtime::lint::code_only(source);
    let typed = scan::name_ending_at(&code, caret);
    let name = scan::name_starting_at(&code, typed.start);
    let on_call = matches!(code.get(name.clone()), Some("vst" | "vsti"))
        .then(|| name.end + code[name.end..].len() - code[name.end..].trim_start().len())
        .filter(|open| code.as_bytes().get(*open) == Some(&b'('));
    on_call
        .into_iter()
        .chain(scan::open_parens(&code, caret))
        .find_map(|open| {
            let name = scan::name_before(&code, open)?;
            if !matches!(&code[name], "vst" | "vsti") {
                return None;
            }
            let name = rustel_runtime::sounds::string_argument(&source[open + 1..])?;
            (!name.trim().is_empty()).then(|| (name.into_owned(), open))
        })
}

/// What a word of a plugin call written as words stands for, as Mondo and
/// Tidal write the call: `vst ott depth 0.6 preset "Dark Bass"`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum WordPlace {
    Name,
    /// A parameter key of the named plugin.
    Key(String),
    /// The word after `preset`: a preset of the named plugin.
    Preset(String),
    /// The value of a parameter.
    Value,
}

/// The word of a plugin call written as words that the caret is in, or
/// the place of the next word when the caret follows a space.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PluginWord {
    /// `vst` or `vsti`.
    pub(super) call: &'static str,
    pub(super) place: WordPlace,
    /// The text of the word, inside its quotes.
    pub(super) text: Range<usize>,
    /// The word with its quotes.
    pub(super) whole: Range<usize>,
    /// Another word follows this one in the call.
    pub(super) followed: bool,
}

impl PluginWord {
    pub(super) fn quoted(&self) -> bool {
        self.text != self.whole
    }
}

/// A word of a line of Mondo or Tidal: its place with any quotes, and
/// whether it is in quotes.
struct Token {
    whole: Range<usize>,
    quoted: bool,
    /// A quoted word has its closing quote.
    closed: bool,
}

impl Token {
    /// The text inside the quotes. An open string runs to the end of the
    /// line.
    fn text(&self) -> Range<usize> {
        if !self.quoted {
            return self.whole.clone();
        }
        self.whole.start + 1..self.whole.end - usize::from(self.closed)
    }
}

/// Reads the plugin call written as words that the caret is in, on the
/// caret's line. A call starts after a `#`, a `$`, a `,`, a `|` or an open
/// bracket, and in Tidal after an operator, a `.` or `in`. A bracket group,
/// as `[0.2 0.8]`, is one word, with any operator glued to it, as
/// `[0.2 0.8]!2`. `angle` is Mondo: `<` and `>` are brackets, and `*`,
/// `+` or `~` are part of a value.
fn plugin_word(source: &str, caret: usize, angle: bool) -> Option<PluginWord> {
    let start = source[..caret].rfind('\n').map_or(0, |at| at + 1);
    let end = source[caret..]
        .find('\n')
        .map_or(source.len(), |at| caret + at);
    let line = &source[start..end];
    let bytes = line.as_bytes();
    let caret = caret - start;
    let opens = |byte: u8| matches!(byte, b'(' | b'[' | b'{') || (angle && byte == b'<');
    let closes = |byte: u8| matches!(byte, b')' | b']' | b'}') || (angle && byte == b'>');
    let breaks = |byte: u8| b"#$,|".contains(&byte) || (!angle && b"+*/&~=;<>".contains(&byte));
    let ends_call = |word: &str| word == "." || (!angle && matches!(word, "in" | "let"));
    // The words since the start of each open call, innermost last.
    let mut calls: Vec<Vec<Token>> = vec![Vec::new()];
    let word_byte = |byte: u8| {
        !(byte.is_ascii_whitespace()
            || matches!(byte, b'"' | b'\'')
            || opens(byte)
            || closes(byte)
            || breaks(byte))
    };
    let comment = if angle { "//" } else { "--" };
    let mut at = 0;
    let mut current = None;
    while at < bytes.len() {
        let byte = bytes[at];
        // The rest of the line is a comment, which holds no call.
        if line[at..].starts_with(comment) {
            if at < caret {
                return None;
            }
            break;
        }
        // Past the caret with no word around it: a new word starts there.
        if at > caret || (at == caret && !word_byte(byte)) {
            break;
        }
        if byte.is_ascii_whitespace() {
            at += 1;
            continue;
        }
        let token = if matches!(byte, b'"' | b'\'') {
            let mut close = at + 1;
            while close < bytes.len() && bytes[close] != byte {
                close += 1 + usize::from(bytes[close] == b'\\');
            }
            Token {
                whole: at..(close + 1).min(bytes.len()),
                quoted: true,
                closed: close < bytes.len(),
            }
        } else if opens(byte) {
            // A group glued to a word or a group before it is part of it.
            let glued = at > 0 && (word_byte(bytes[at - 1]) || closes(bytes[at - 1]));
            if glued {
                calls.push(Vec::new());
                at += 1;
                continue;
            }
            calls.last_mut().expect("a call").push(Token {
                whole: at..at + 1,
                quoted: false,
                closed: false,
            });
            calls.push(Vec::new());
            at += 1;
            continue;
        } else if closes(byte) {
            // A bracket opened on a line above ends the call too.
            if calls.len() > 1 {
                calls.pop();
            } else {
                calls[0].clear();
            }
            at += 1;
            continue;
        } else if breaks(byte) {
            *calls.last_mut().expect("a call") = Vec::new();
            at += 1;
            continue;
        } else {
            // A Tidal name may hold a `'`, as `fx'`.
            let mut close = at;
            while close < bytes.len()
                && (word_byte(bytes[close]) || (!angle && bytes[close] == b'\''))
            {
                close += 1;
            }
            // A `.` on its own composes two functions in Tidal.
            if ends_call(&line[at..close]) {
                *calls.last_mut().expect("a call") = Vec::new();
                at = close;
                continue;
            }
            // A word glued to a group, as `!2` in `[0.2 0.8]!2`, is part
            // of that value, and no list completes it.
            if at > 0 && closes(bytes[at - 1]) {
                if close >= caret {
                    return None;
                }
                at = close;
                continue;
            }
            Token {
                whole: at..close,
                quoted: false,
                closed: false,
            }
        };
        at = token.whole.end;
        let inside = if token.quoted {
            token.whole.start < caret && caret <= token.text().end
        } else {
            token.whole.start <= caret && caret <= token.whole.end
        };
        if inside {
            current = Some(token);
            break;
        }
        calls.last_mut().expect("a call").push(token);
    }
    let current = match current {
        Some(current) => current,
        // A new word follows a space or opens the line, never another word.
        None if caret == 0 || bytes[caret - 1].is_ascii_whitespace() => Token {
            whole: caret..caret,
            quoted: false,
            closed: false,
        },
        None => return None,
    };
    let words = calls.pop()?;
    let (head, args) = words.split_first()?;
    let call = match &line[head.whole.clone()] {
        "vst" if !head.quoted => "vst",
        "vsti" if !head.quoted => "vsti",
        _ => return None,
    };
    let word = |token: &Token| line[token.text()].trim();
    let name = args.first().map(word).filter(|name| !name.is_empty());
    let place = match args.len() {
        0 => WordPlace::Name,
        index if index % 2 == 1 => WordPlace::Key(name?.to_owned()),
        index if word(&args[index - 1]) == "preset" => WordPlace::Preset(name?.to_owned()),
        _ => WordPlace::Value,
    };
    // A value follows unless the call ends there: at the end of the line,
    // a comment, an operator, a closing bracket, or a word that ends it.
    let rest = line[current.whole.end..].trim_start();
    let followed = rest
        .bytes()
        .next()
        .is_some_and(|byte| !breaks(byte) && !closes(byte))
        && !rest.starts_with(comment)
        && !rest.split_ascii_whitespace().next().is_some_and(ends_call);
    let text = current.text();
    Some(PluginWord {
        call,
        place,
        text: start + text.start..start + text.end,
        whole: start + current.whole.start..start + current.whole.end,
        followed,
    })
}

/// A key and its default value as a plugin call written as words takes
/// them: `depth 0.5` in Mondo, `"depth" 0.5` in Tidal. Mondo quotes a key
/// that is no word. A key with its value already after it goes alone.
fn word_key_text(key: &str, value: &str, tidal: bool, followed: bool) -> String {
    let word = key.starts_with(|char: char| char.is_ascii_alphabetic() || char == '_')
        && key
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || char == '_');
    let key = if tidal || !word {
        format!("{key:?}")
    } else {
        key.to_owned()
    };
    if followed {
        key
    } else {
        format!("{key} {value}")
    }
}

/// The row a letter jumps to on the vst page: the next plugin that begins
/// with it, from `at` and around the list. The row `at` itself counts as
/// visited, so the same letter again goes to the next of its plugins.
/// `None` when no plugin begins with the letter.
fn jump_row(names: &[&str], at: usize, letter: char) -> Option<usize> {
    (at + 1..at + 1 + names.len())
        .find(|row| {
            names[row % names.len()]
                .chars()
                .next()
                .is_some_and(|first| first.eq_ignore_ascii_case(&letter))
        })
        .map(|row| row % names.len())
}

/// The plugins a filter of the vst page keeps, by their place in the full
/// list the scan found: every plugin while no filter holds, and the names
/// the text ranks otherwise - the ranking the preset search reads, so a
/// name with a typing error still has a row.
fn shown_plugins(filter: &settings::VstFilter, names: &[String]) -> Vec<usize> {
    match filter {
        settings::VstFilter::Off => (0..names.len()).collect(),
        settings::VstFilter::Typing(text) | settings::VstFilter::Set(text) if text.is_empty() => {
            (0..names.len()).collect()
        }
        settings::VstFilter::Typing(text) | settings::VstFilter::Set(text) => {
            rank_names(text, names)
        }
    }
}

/// The names of every plugin the scan found, in the order the page lists
/// them.
fn plugin_names() -> Vec<String> {
    vst::host()
        .plugins()
        .iter()
        .map(|plugin| plugin.name.clone())
        .collect()
}

impl App {
    /// The word list of a plugin call, searched for `query`.
    pub(super) fn plugin_words_panel(&self, words: PluginWords, query: &str) -> ReferencePanel {
        let (names, details) = plugin_words(&words);
        ReferencePanel::plugin_words_for(&self.reference, words, names, details, query)
    }

    /// The plugin of the `.vst()` or `.vsti()` call the caret is in, and the
    /// offset of the bracket of the call. The plugin is the first argument
    /// of the call, when the argument is a quoted string.
    pub(super) fn plugin_call_at_caret(&self) -> Option<(String, usize)> {
        plugin_call(
            &self.editor().source(),
            self.editor().primary_selection().head.0,
        )
    }

    /// The word of a Mondo or Tidal plugin call at the caret.
    pub(super) fn plugin_word_at_caret(&self) -> Option<PluginWord> {
        let angle = match self.scenes.current().language() {
            Language::Mondo => true,
            Language::Tidal => false,
            _ => return None,
        };
        plugin_word(&self.editor().source(), self.name_caret().0, angle)
    }

    /// Anywhere else in a named plugin call, open its parameters directly:
    /// the plugin of the call opens with the tab in its parameters, so one
    /// Enter picks from them. A plugin still loading fills the view when
    /// the load lands. Name and preset strings keep their more specific
    /// completion lists.
    pub(super) fn open_plugin_parameters(&mut self) -> bool {
        let Some((name, _)) = self.plugin_call_at_caret() else {
            return false;
        };
        let mut panel = ReferencePanel::browse(&self.reference);
        panel.select_tab(Tab::Vst);
        panel.vst.open_named(name);
        panel.vst.show_section(VstSection::Params);
        self.reference_anchor = None;
        self.set_reference_panel(Some(panel));
        self.sync_plugins();
        self.install_catalogue();
        self.status = "plugin parameters - Enter adds the choice to this call".into();
        self.focus_panel(PanelKind::Reference);
        self.invalidate_maps();
        self.dirty_frame = true;
        true
    }

    /// The pick of a plugin name wrote the call: the panel stays open, in
    /// the presets of the plugin, so the next Enter picks one for the call.
    /// A plugin the read of the preset folders holds no preset for goes to
    /// its parameters, where Enter picks one of them.
    pub(super) fn open_plugin_presets(&mut self, name: String) {
        let mut panel = ReferencePanel::browse(&self.reference);
        panel.select_tab(Tab::Vst);
        panel.vst.open_named(name);
        panel.vst.show_picked_presets();
        self.reference_anchor = None;
        self.set_reference_panel(Some(panel));
        self.status = "plugin presets - Enter picks one for this call".into();
        self.sync_plugins();
        self.install_catalogue();
        self.focus_panel(PanelKind::Reference);
        self.invalidate_maps();
        self.dirty_frame = true;
    }

    /// The pick of a plugin name wrote the name into a call the reader had
    /// opened and not closed: `.vst("OTT` with no `)`. The pick closes the
    /// call after the name, so a reader who picks no parameter does not
    /// have to type the bracket, and a parameter a later Enter picks lands
    /// inside a closed call. A string still open, as after `.vst("`, gets
    /// its quote at the end of the name too. A call already closed, or
    /// with more arguments typed, stays as it is.
    pub(super) fn close_picked_plugin_call(&mut self) -> Result<(), RuntimeError> {
        let Some((_, open)) = self.plugin_call_at_caret() else {
            return Ok(());
        };
        let source = self.editor().source();
        let code = rustel_runtime::lint::code_only(&source);
        if members(&code, open, false).is_some() {
            return Ok(());
        }
        // The name argument, read as the call reads it: a plain string
        // ends on its own line, so a quote on a line below is not its end.
        // A comma after a closed name says more arguments are typed.
        let rest = &source[open + 1..];
        let quote = open + 1 + (rest.len() - rest.trim_start().len());
        let Some(&opening) = source
            .as_bytes()
            .get(quote)
            .filter(|&byte| matches!(byte, b'"' | b'\'' | b'`'))
        else {
            return Ok(());
        };
        let end = quote
            + 1
            + rustel_runtime::sounds::string_end(&source[quote + 1..], char::from(opening));
        // The pick leaves the caret in the name, or after the quote it wrote
        // to close the name, as a name lookup reads the caret.
        let caret = self.name_caret().0;
        if !(quote < caret && caret <= end + 1) {
            return Ok(());
        }
        // A quote on a line below the name closes another string.
        let closed = source.as_bytes().get(end) == Some(&opening)
            && !source[caret.min(end)..end].contains('\n');
        let (at, text) = if closed {
            if code[end + 1..].trim_start().starts_with(',') {
                return Ok(());
            }
            (end + 1, ")".to_owned())
        } else if caret <= end {
            // The name is what the pick wrote, up to the caret.
            (caret, format!("{})", char::from(opening)))
        } else {
            return Ok(());
        };
        // The caret goes before the bracket: after the quote this wrote.
        let inside = at + text.len() - 1;
        self.dispatch_editor(Command::ReplaceRange {
            from: ByteOffset(at),
            to: ByteOffset(at),
            text,
        })?;
        let _ = self
            .scenes
            .current_mut()
            .editor
            .set_selection(crate::editor::Selection::caret(ByteOffset(inside)));
        Ok(())
    }

    /// Where the options object with `pair` goes in the plugin call that
    /// opens at `open`, and the text that closes the call, when the call is
    /// still open and holds only its name: `.vsti("Diva"` or `.vsti("Diva",`
    /// with nothing after it on the line. A call closed, with more typed, or
    /// with a name still open, gets none.
    fn options_closing_open_call(&self, open: usize, pair: &str) -> Option<(usize, String)> {
        let source = self.editor().source();
        let code = rustel_runtime::lint::code_only(&source);
        if members(&code, open, false).is_some() {
            return None;
        }
        let rest = &source[open + 1..];
        let quote = open + 1 + (rest.len() - rest.trim_start().len());
        let &opening = source
            .as_bytes()
            .get(quote)
            .filter(|&byte| matches!(byte, b'"' | b'\'' | b'`'))?;
        let end = quote
            + 1
            + rustel_runtime::sounds::string_end(&source[quote + 1..], char::from(opening));
        // A plain string ends on its own line: a quote on a line below
        // closes another string.
        let closed = source.as_bytes().get(end) == Some(&opening)
            && (opening == b'`' || !source[quote..end].contains('\n'));
        if !closed {
            return None;
        }
        let line = source[end + 1..].split('\n').next().unwrap_or_default();
        let (comma, after) = match line.trim_start().strip_prefix(',') {
            Some(after) => (true, after),
            None => (false, line),
        };
        if !after.trim().is_empty() {
            return None;
        }
        Some(if comma {
            let comma = end + 1 + line.find(',')?;
            let gap = if after.is_empty() { " " } else { "" };
            (comma + 1 + after.len(), format!("{gap}{{{pair}}})"))
        } else {
            (end + 1, format!(", {{{pair}}})"))
        })
    }

    /// The plugin and the range of the key at the caret, when the caret is
    /// where a key goes in the object of a plugin call: after `{` or `,`,
    /// with the start of a key or nothing typed.
    fn plugin_key_at_caret(&self) -> Option<(String, Range<ByteOffset>)> {
        // Mondo and Tidal write a key as a word after the name.
        if let Some(word) = self.plugin_word_at_caret() {
            let WordPlace::Key(plugin) = word.place else {
                return None;
            };
            return Some((
                plugin,
                ByteOffset(word.text.start)..ByteOffset(word.text.end),
            ));
        }
        let (plugin, open) = self.plugin_call_at_caret()?;
        let caret = self.editor().primary_selection().head.0;
        let code = rustel_runtime::lint::code_only(self.editor().source().get(..caret)?);
        // The object is the one bracket open between the call and the
        // caret. A string or a comment at the caret is blank here, and
        // takes no key.
        let mut brackets = Vec::new();
        for byte in code.bytes().skip(open + 1) {
            match byte {
                b'(' | b'[' | b'{' => brackets.push(byte),
                b')' | b']' | b'}' => {
                    brackets.pop();
                }
                _ => {}
            }
        }
        let typed = scan::name_ending_at(&code, caret);
        let before = code[..typed.start].trim_end();
        let key_place = before.ends_with('{') || before.ends_with(',');
        // The key runs to its end after the caret: a choice replaces all
        // of the key.
        let rest = &self.editor().source()[caret..];
        let named = |char: char| char.is_alphanumeric() || char == '_';
        let end = caret + rest.find(|char| !named(char)).unwrap_or(rest.len());
        (brackets == *b"{" && key_place && self.string_completion_at_caret().is_none())
            .then_some((plugin, ByteOffset(typed.start)..ByteOffset(end)))
    }

    /// Ctrl+Space in the object of a plugin call, where a key goes: the
    /// list of the parameter keys of the plugin, and `preset`. Enter fills
    /// the key and its default value. False in each other place.
    pub(super) fn open_plugin_key_completion(&mut self) -> bool {
        let Some((plugin, typed)) = self.plugin_key_at_caret() else {
            return false;
        };
        let word = self
            .editor()
            .document()
            .slice(typed.clone())
            .unwrap_or_default();
        let panel = self.plugin_words_panel(PluginWords::Keys(plugin), &word);
        self.reference_anchor = None;
        self.anchor_reference(&word, typed);
        self.set_reference_panel(Some(panel));
        self.install_catalogue();
        self.status = "completion - Enter puts the chosen name in place".into();
        self.focus_panel(PanelKind::Reference);
        self.invalidate_maps();
        self.dirty_frame = true;
        true
    }

    /// Reads the plugin rows of the memory breakdown. The breakdown starts
    /// no host. This runs when the breakdown opens and 2 times a second
    /// while the breakdown shows, and not for each frame.
    pub(super) fn measure_plugins(&mut self) {
        let plugins = vst::started().map(vst::Host::plugins).unwrap_or_default();
        let measured = plugin_memory(&plugins);
        if measured != self.plugin_memory {
            self.plugin_memory = measured;
            self.dirty_frame = true;
        }
    }

    /// Asks the engine for a new try of each plugin copy of the score in
    /// play that did not start or that faulted, while a row of the plugin
    /// list shows such a fault. No evaluation runs. Starts no host. True when
    /// the engine took the ask.
    pub(super) fn retry_plugin_faults(&self) -> bool {
        let faults = vst::started().is_some_and(|host| {
            let plugins = host.plugins();
            plugins.iter().any(|plugin| plugin.fault.is_some())
        });
        faults && self.worker.try_retry_plugins()
    }

    /// Gives the host the folders the player added. Before the host starts,
    /// this stores the folders and reads no folder.
    pub(super) fn adopt_vst_folders(&self) {
        vst::set_user_folders(self.prefs.vst_folders.iter().map(PathBuf::from).collect());
    }

    /// Gives the host the preset folders the player added, and the host
    /// reads the preset folders again.
    pub(super) fn adopt_preset_folders(&self) {
        vst::set_preset_folders(
            self.prefs
                .preset_folders
                .iter()
                .map(PathBuf::from)
                .collect(),
        );
    }

    /// Tells the sheet how far the cursor of the vst page goes.
    pub(super) fn count_vst_folders(&mut self, sheet: &mut SettingsSheet) {
        sheet.vst_folder_count = self.prefs.vst_folders.len();
        sheet.vst_standard_count = vst::standard_folders().len();
        sheet.vst_preset_folder_count = self.prefs.preset_folders.len();
        sheet.vst_scanned_count = vst::host().plugins().len();
        // The scan may have found or lost plugins since the filter ranked
        // the list: the standing text ranks the list it has now.
        self.mirror_vst_rows(sheet);
    }

    /// The filter of the vst page changed, or the list it ranks did: the
    /// rows past the folders are the plugins its text kept, the cursor
    /// stays on a row that shows, and the open row keeps its place among
    /// them or stands open on none.
    pub(super) fn mirror_vst_rows(&mut self, sheet: &mut SettingsSheet) {
        self.vst_shown = shown_plugins(&self.vst_filter, &plugin_names());
        sheet.vst_filter = match &self.vst_filter {
            settings::VstFilter::Off => settings::VstFilterState::Off,
            settings::VstFilter::Typing(_) => settings::VstFilterState::Typing,
            settings::VstFilter::Set(_) => settings::VstFilterState::Set,
        };
        sheet.vst_shown = self.vst_shown.len();
        sheet.vst_open_listed = self
            .vst_shown
            .iter()
            .position(|&host| sheet.vst_open == Some(host));
        // The cursor is a row of the vst page only while that page is up:
        // the sheet counts its folders on every key of every page, and a
        // clamp against the vst rows would move a cursor walking another
        // page.
        if sheet.shows_vst() {
            let base = settings::VST_CONTROL_COUNT
                + sheet.vst_folder_count
                + sheet.vst_standard_count
                + sheet.vst_preset_folder_count;
            let len = base + self.vst_shown.len();
            sheet.selected = sheet.selected.min(len.saturating_sub(1));
        }
        self.dirty_frame = true;
    }

    /// The plugin a listed row of the settings vst page holds, by its
    /// place in the full scanned list.
    pub(super) fn vst_plugin_at(&self, at: usize) -> Option<usize> {
        if self.vst_filter.is_off() {
            Some(at)
        } else {
            self.vst_shown.get(at).copied()
        }
    }

    /// The vst page as the Settings sheet reads the page. Empty while a
    /// different page shows, so the host starts with the page.
    pub(super) fn vst_page(&self) -> settings::VstPage {
        if !self.settings_sheet.is_some_and(|sheet| sheet.shows_vst()) {
            return settings::VstPage::default();
        }
        let folder = |path: PathBuf, standard| settings::VstFolder {
            path: shorten_home(&path),
            standard,
        };
        let added = self.prefs.vst_folders.iter().map(PathBuf::from);
        let plugins = vst::host().plugins();
        settings::VstPage {
            folders: added
                .map(|path| folder(path, false))
                .chain(
                    vst::standard_folders()
                        .into_iter()
                        .map(|path| folder(path, true)),
                )
                .collect(),
            preset_folders: self
                .prefs
                .preset_folders
                .iter()
                .map(|path| folder(PathBuf::from(path), false))
                .collect(),
            scanned: plugins
                .iter()
                .map(|plugin| settings::VstScanned {
                    name: plugin.name.clone(),
                    state: match &plugin.status {
                        Status::Ready => match &plugin.fault {
                            Some(fault) => format!("ready · {fault}"),
                            None => "ready".to_owned(),
                        },
                        Status::Loading => "loading".to_owned(),
                        Status::Found => "found".to_owned(),
                        Status::Failed(reason) => {
                            let reason = reason.lines().next().unwrap_or_default();
                            format!("failed · {reason}")
                        }
                    },
                    audio_thread: plugin.audio_thread,
                    presets: plugin.presets,
                })
                .collect(),
            plugins: plugins.len(),
            scan: self.plugin_scan.clone(),
            filter: self.vst_filter.echo(self.vst_shown.len()),
            shown: self.vst_shown.clone(),
            open_presets: self.settings_vst_open_presets.clone(),
        }
    }

    /// A preset file dropped on the window: the host copies it into the
    /// preset folder of its plugin, and the status line says where.
    pub(super) fn add_dropped_preset(&mut self, path: &std::path::Path) {
        let file = path.file_name().unwrap_or_default().to_string_lossy();
        let (level, said) = match vst::host().add_preset(path) {
            Ok((plugin, preset)) => (
                LogLevel::Info,
                format!("preset '{preset}' added to {plugin}"),
            ),
            Err(reason) => (LogLevel::Warn, format!("{file}: {reason}")),
        };
        self.log.push(level, "drop", said.clone());
        self.status = said;
    }

    /// The folder the picker gave goes on the list, and the host reads all
    /// folders again. The cursor goes to the new row.
    pub(super) fn add_vst_folder(&mut self, path: &std::path::Path) {
        if !path.is_dir() {
            if let Some((_, picker)) = self.set_prompt.as_mut() {
                picker.error = Some(format!("cannot use {}: not a folder", path.display()));
            }
            return;
        }
        self.close_set_prompt();
        // The folder is kept as a full path: a later start in a different
        // folder reads the same place.
        let path = &std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let label = status_file_path(path, self.ui_settings.show_full_paths);
        let folder = path.to_string_lossy().into_owned();
        let known = self.prefs.vst_folders.iter().position(|at| *at == folder);
        let row = known.unwrap_or(self.prefs.vst_folders.len());
        if known.is_none() {
            self.prefs.vst_folders.push(folder);
            self.save_prefs_soon();
            self.adopt_vst_folders();
        }
        if let Some(sheet) = self.settings_sheet.as_mut() {
            sheet.select(settings::VST_CONTROL_COUNT + row);
        }
        self.status = if known.is_some() {
            format!("{label} is on the list")
        } else {
            format!("{label} added")
        };
        self.dirty_frame = true;
    }

    /// `d` on a folder the player added.
    pub(super) fn remove_vst_folder(&mut self, at: usize) {
        if at >= self.prefs.vst_folders.len() {
            return;
        }
        let gone = PathBuf::from(self.prefs.vst_folders.remove(at));
        self.save_prefs_soon();
        self.adopt_vst_folders();
        self.status = format!(
            "{} removed",
            status_file_path(&gone, self.ui_settings.show_full_paths)
        );
    }

    /// The folder the picker gave goes on the list, and the host reads the
    /// preset folders again. The cursor goes to the new row.
    pub(super) fn add_preset_folder(&mut self, path: &std::path::Path) {
        if !path.is_dir() {
            if let Some((_, picker)) = self.set_prompt.as_mut() {
                picker.error = Some(format!("cannot use {}: not a folder", path.display()));
            }
            return;
        }
        self.close_set_prompt();
        let path = &std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let label = status_file_path(path, self.ui_settings.show_full_paths);
        let folder = path.to_string_lossy().into_owned();
        let known = self
            .prefs
            .preset_folders
            .iter()
            .position(|at| *at == folder);
        let row = known.unwrap_or(self.prefs.preset_folders.len());
        if known.is_none() {
            self.prefs.preset_folders.push(folder);
            self.save_prefs_soon();
            self.adopt_preset_folders();
        }
        if let Some(sheet) = self.settings_sheet.as_mut() {
            // The page counts one row more, and the cursor lands on it:
            // the keys of the page reach the new row.
            sheet.vst_preset_folder_count = self.prefs.preset_folders.len();
            sheet.select(
                settings::VST_CONTROL_COUNT
                    + self.prefs.vst_folders.len()
                    + sheet.vst_standard_count
                    + row,
            );
        }
        self.status = if known.is_some() {
            format!("{label} is on the list")
        } else {
            format!("{label} added")
        };
        self.dirty_frame = true;
    }

    /// `d` on a preset folder the player added.
    pub(super) fn remove_preset_folder(&mut self, at: usize) {
        if at >= self.prefs.preset_folders.len() {
            return;
        }
        let gone = PathBuf::from(self.prefs.preset_folders.remove(at));
        self.save_prefs_soon();
        self.adopt_preset_folders();
        self.status = format!(
            "{} removed",
            status_file_path(&gone, self.ui_settings.show_full_paths)
        );
    }

    /// Enter on a plugin row: the row opens its presets, the names of the
    /// `.vstpreset` files the folders hold for the plugin. The names come
    /// with the read of the folders: see [`Self::poll_plugins`].
    pub(super) fn toggle_vst_presets(&mut self, sheet: &mut SettingsSheet, at: usize) {
        // The row the cursor holds is its place among the plugins the
        // filter kept; the open row is the plugin itself.
        let Some(row) = self.vst_plugin_at(at) else {
            return;
        };
        if sheet.vst_open == Some(row) {
            sheet.vst_open = None;
            sheet.vst_open_listed = None;
            sheet.vst_presets_due = false;
        } else {
            sheet.vst_open = Some(row);
            sheet.vst_open_listed = Some(at);
            sheet.vst_presets_due = true;
        }
        sheet.vst_open_count = 0;
        self.settings_vst_open_presets.clear();
        self.dirty_frame = true;
    }

    /// A letter on the vst page: the cursor goes to the next plugin whose
    /// name begins with it, from the row the cursor holds and around the
    /// list, so `s` reaches Serum and then the rest of the s's. The names
    /// come from the host - while a filter stands, the ones it kept.
    pub(super) fn jump_vst_plugin(&mut self, sheet: &mut SettingsSheet, letter: char) {
        let plugins = vst::host().plugins();
        let names: Vec<&str> = if self.vst_filter.is_off() {
            plugins.iter().map(|plugin| plugin.name.as_str()).collect()
        } else {
            self.vst_shown
                .iter()
                .filter_map(|host| plugins.get(*host).map(|plugin| plugin.name.as_str()))
                .collect()
        };
        let Some(last) = names.len().checked_sub(1) else {
            return;
        };
        let base = settings::VST_CONTROL_COUNT
            + sheet.vst_folder_count
            + sheet.vst_standard_count
            + sheet.vst_preset_folder_count;
        let at = sheet.selected.saturating_sub(base).min(last);
        match jump_row(&names, at, letter) {
            Some(row) => sheet.select(base + row),
            None => {
                self.status = format!("no plugin begins with '{}'", letter.to_ascii_lowercase())
            }
        }
        self.dirty_frame = true;
    }

    /// What the status line says while the host reads the plugin folders.
    /// The end of the read retires it: see [`Self::poll_plugins`].
    const READING_THE_FOLDERS: &str = "reading the plugin folders";

    /// Enter on the scan row. A plugin with an answer in the scan cache
    /// for the files it has now gets no new test, a failed plugin too.
    pub(super) fn scan_vst(&mut self) {
        vst::scan();
        self.status = Self::READING_THE_FOLDERS.to_owned();
    }

    /// Enter on the rescan row. The scan cache is empty after, so each
    /// plugin gets a new test, a failed plugin too. The host reads the
    /// folders on its own thread, and the page shows the count at the end
    /// of the read.
    pub(super) fn rescan_vst(&mut self) {
        vst::rescan();
        self.status = Self::READING_THE_FOLDERS.to_owned();
    }

    /// Space on a plugin row: the switch `audio thread only` of the plugin.
    /// The runtime keeps the switch in the user settings, so `rustel play`
    /// follows it too. A copy that loads after the change follows it. A row
    /// before the load or the test of its plugin takes no switch.
    pub(super) fn toggle_audio_thread(&mut self, at: usize) {
        let plugins = vst::host().plugins();
        let Some(plugin) = plugins.get(at) else {
            return;
        };
        // Before its load or its test, a row has the name of its bundle.
        // The test gives the row the name of the plugin, and a switch saved
        // under the bundle name then names no plugin.
        if plugin.status != Status::Ready && plugin.categories.is_empty() {
            self.status = format!(
                "{} · no switch before the load or the test of the plugin",
                plugin.name
            );
            return;
        }
        self.status = match vst::toggle_audio_thread_only(&plugin.name) {
            Ok(Some(on)) => {
                let state = if on { "on" } else { "off" };
                let name = &plugin.name;
                format!("{name} · audio thread only {state} · for the copies that load from now")
            }
            Ok(None) => format!(
                "{} saved · {} decides while it is set",
                plugin.name,
                vst::AUDIO_THREAD_ENV
            ),
            Err(error) => {
                let said = format!("{}: {error}", plugin.name);
                self.log.push(LogLevel::Warn, "vst", said.clone());
                said
            }
        };
    }

    /// The plugins the reference column shows now: the open plugin of the
    /// vst tab, and the plugin of a key list or a preset list. The engine
    /// keeps them loaded: the column asks the host for the load of a shown
    /// plugin, so an unload starts the load again.
    pub(super) fn plugins_shown(&self) -> Vec<String> {
        let Some(panel) = &self.reference_panel else {
            return Vec::new();
        };
        let listed = match panel.plugin_words() {
            Some(PluginWords::Keys(name) | PluginWords::Presets(name)) => Some(name.clone()),
            _ => None,
        };
        let open = (panel.tab == Tab::Vst)
            .then(|| panel.vst.open_plugin())
            .flatten()
            .map(|plugin| plugin.name.clone());
        listed.into_iter().chain(open).collect()
    }

    /// The text of a row of the vst tab, as the text goes in at the caret.
    /// The text is no spelling of the word the column opened on, so the
    /// anchor goes. Enter on the row of the plugin the call at the caret
    /// names writes nothing: the name stays as written, and the cursor
    /// goes under the row, to the rows of the halves of the plugin, where
    /// the next Enter opens one of them.
    pub(super) fn plugin_text_at_caret(&mut self, text: String) -> Option<String> {
        self.reference_anchor = None;
        let keys = self.reference_panel.as_ref().is_some_and(|panel| {
            panel.tab == Tab::Reference
                && matches!(panel.plugin_words(), Some(PluginWords::Keys(_)))
        });
        if keys && let Some((plugin, typed)) = self.plugin_key_at_caret() {
            let (params, midi_ccs) = match vst::host().resolve(&plugin, false) {
                vst::Resolved::Ready(_, plugin) => {
                    (plugin.params().to_vec(), plugin.midi_ccs().to_vec())
                }
                _ => (Vec::new(), Vec::new()),
            };
            if let Some(word) = self.plugin_word_at_caret() {
                let (key, value) = VstTab::key_default(&params, &midi_ccs, &text)?;
                let tidal = self.scenes.current().language() == Language::Tidal;
                let replacement = word_key_text(&key, &value, tidal, word.followed);
                let range = ByteOffset(word.whole.start)..ByteOffset(word.whole.end);
                let typed = self.editor().source()[word.whole].to_owned();
                self.anchor_reference(&typed, range);
                return Some(replacement);
            }
            let text = VstTab::key_text(&params, &midi_ccs, &text)?;
            let (_, open) = self.plugin_call_at_caret()?;
            let source = self.editor().source();
            let typed = typed.start.0..typed.end.0;
            let (range, replacement) = parameter_edit(&source, open, &text, Some(typed))?;
            let word = source[range.clone()].to_owned();
            self.anchor_reference(&word, ByteOffset(range.start)..ByteOffset(range.end));
            return Some(replacement);
        }
        // What the cursor holds, what the open plugin is, and what the call
        // at the caret names: read once, before the cursor moves.
        let panel = self
            .reference_panel
            .as_ref()
            .filter(|panel| panel.tab == Tab::Vst);
        let row = panel.and_then(|panel| panel.vst.row(panel.vst.selected));
        let open_plugin = panel
            .and_then(|panel| panel.vst.open_plugin())
            .map(|plugin| {
                (
                    plugin.name.clone(),
                    plugin.instrument,
                    // A bundle with no load and no test yet has no kind, and
                    // a score writes no call before the kind is known.
                    plugin.status == Status::Ready || !plugin.categories.is_empty(),
                )
            });
        let selected =
            row.and_then(|row| match row {
                PluginRow::Plugin(index) => panel
                    .and_then(|panel| panel.vst.plugins().get(index))
                    .map(|plugin| {
                        (
                            plugin.name.clone(),
                            plugin.instrument,
                            plugin.status == Status::Ready || !plugin.categories.is_empty(),
                        )
                    }),
                _ => None,
            });
        // Mondo and Tidal write a plugin call as words.
        let tidal = match self.scenes.current().language() {
            Language::Mondo => Some(false),
            Language::Tidal => Some(true),
            _ => None,
        };
        if let Some(tidal) = tidal {
            let pair = panel.and_then(|panel| panel.vst.row_pair());
            return self.plugin_words_text(selected, open_plugin, pair, tidal);
        }
        let selected = selected.map(|(name, ..)| name);
        let preset = row.and_then(|row| match row {
            PluginRow::Preset(index) => panel
                .and_then(|panel| panel.vst.presets().get(index))
                .cloned(),
            _ => None,
        });
        let call = self.plugin_call_at_caret();
        let same = call.as_ref().is_some_and(|(named, _)| {
            open_plugin
                .as_ref()
                .is_some_and(|(name, _, _)| names_plugin(named, name))
        });
        // The row of the plugin the call at the caret already names: the
        // plugin of the row opens, and the cursor dives under the row.
        // Nothing goes in, also while the plugin loads and has no row
        // under it yet.
        if let (Some(selected), Some((named, _))) = (&selected, &call)
            && names_plugin(named, selected)
        {
            if let Some(panel) = self.reference_panel.as_mut() {
                panel.vst.expand();
                panel.vst.select_under();
            }
            self.dirty_frame = true;
            return None;
        }
        // A parameter or a preset of the open plugin, with the caret in the
        // call of that plugin: the object of the call takes it, so Enter on
        // a preset of the call's plugin changes only the preset.
        if same
            && matches!(row, Some(PluginRow::Param(_) | PluginRow::Preset(_)))
            && let Some((_, open)) = &call
        {
            // A call still being typed, with only the name in it: the pick
            // goes in after the name as its options object and closes the
            // call, as a picked name closes a call left open.
            if let Some((at, ending)) = self.options_closing_open_call(*open, &text) {
                let _ = self
                    .editor_mut()
                    .set_selection(crate::editor::Selection::caret(ByteOffset(at)));
                return Some(ending);
            }
            let Some((range, kept)) = parameter_edit(&self.editor().source(), *open, &text, None)
            else {
                self.status =
                    "plugin parameters need a closed call with a literal options object".into();
                self.dirty_frame = true;
                return None;
            };
            // A preset row picks a whole value: when the call holds a
            // preset already, the picked one takes its place.
            let replace = preset.is_some() && kept == self.editor().source()[range.clone()];
            let replacement = if replace { text.clone() } else { kept };
            let word = self.editor().source()[range.clone()].to_owned();
            self.anchor_reference(&word, ByteOffset(range.start)..ByteOffset(range.end));
            return Some(replacement);
        }
        // A preset with the caret anywhere else: the whole call, preset and
        // all, so one pick writes a runnable score. The kind of the plugin
        // is the callee, and `default` is what a call with no preset plays.
        let text = if let (Some(preset), false) = (preset.as_ref(), same) {
            let Some((name, instrument, known)) = &open_plugin else {
                return None;
            };
            if !known {
                self.status = "the plugin loads: its kind comes with the load".into();
                self.dirty_frame = true;
                return None;
            }
            let callee = if *instrument { "vsti" } else { "vst" };
            if preset.eq_ignore_ascii_case("default") {
                format!(".{callee}({name:?})")
            } else {
                format!(".{callee}({name:?}, {{preset: {preset:?}}})")
            }
        } else {
            text
        };
        let Some(link) = text.strip_prefix('.') else {
            return Some(text);
        };
        let source = self.editor().source();
        let selection = self.editor().primary_selection();
        let end = selection.ordered().end;
        // The call takes the place of a selection, but not of the name of
        // another call, as Find selects it: there the caret is on that call.
        let caret = if !selection.is_empty() && source[end.0..].trim_start().starts_with('(') {
            let _ = self
                .editor_mut()
                .set_selection(crate::editor::Selection::caret(end));
            end.0
        } else {
            selection.head.0
        };
        // A `.` that opens a link takes the call without its own dot, and
        // the link that follows needs one. A decimal point, as in
        // `gain(.|09)` or `0.|5`, opens no link.
        if source[..caret].ends_with('.') && !is_decimal_point(&source, caret - 1) {
            let followed = !scan::name_starting_at(&source, end.0).is_empty();
            return Some(format!("{link}{}", if followed { "." } else { "" }));
        }
        // A plugin call opened with no name yet takes the name, not a
        // second call inside it.
        if let Some((callee, _, 0)) = self.enclosing_call_argument_at_caret()
            && matches!(callee.as_str(), "vst" | "vsti")
            && let Some(name) = open_plugin.as_ref().map(|(name, _, _)| name)
        {
            let source = self.editor().source();
            let open = source[..caret].rfind('(')?;
            if source[open + 1..caret].trim().is_empty() {
                return Some(format!("{name:?}"));
            }
        }
        match self.link_place_at_caret() {
            LinkPlace::Here => {}
            LinkPlace::After(at) => {
                let _ = self
                    .editor_mut()
                    .set_selection(crate::editor::Selection::caret(ByteOffset(at)));
            }
            LinkPlace::Open(callee) => {
                self.status = format!("close the {callee}( call first: the plugin goes after it");
                self.dirty_frame = true;
                return None;
            }
        }
        Some(text)
    }

    /// The vst tab's pick in a Mondo or Tidal score, which writes a plugin
    /// call as words: `vsti "serum 2" preset "Lead"`. With the caret in a
    /// call of the open plugin, a parameter or a preset goes in at the word
    /// under the caret, and the row of the plugin the call names opens.
    /// Anywhere else the pick is a whole call, joined to the line with `#`.
    fn plugin_words_text(
        &mut self,
        selected: Option<(String, bool, bool)>,
        open_plugin: Option<(String, bool, bool)>,
        pair: Option<(String, String)>,
        tidal: bool,
    ) -> Option<String> {
        let source = self.editor().source();
        let word = self.plugin_word_at_caret();
        let named = word.as_ref().and_then(|word| match &word.place {
            WordPlace::Name => Some(source[word.text.clone()].trim().to_owned()),
            WordPlace::Key(name) | WordPlace::Preset(name) => Some(name.clone()),
            WordPlace::Value => None,
        });
        let in_call_of = |plugin: &Option<(String, bool, bool)>| {
            named
                .as_ref()
                .zip(plugin.as_ref())
                .is_some_and(|(named, (name, ..))| names_plugin(named, name))
        };
        if in_call_of(&selected) {
            if let Some(panel) = self.reference_panel.as_mut() {
                panel.vst.expand();
                panel.vst.select_under();
            }
            self.dirty_frame = true;
            return None;
        }
        if let (true, Some(word), Some((key, value))) = (in_call_of(&open_plugin), &word, &pair) {
            let fresh = word.whole.is_empty();
            let replacement = match &word.place {
                // The word after `preset`: the pick takes its place.
                WordPlace::Preset(_) if key == "preset" => value.clone(),
                // Where the next word goes: the pair, and a space before a
                // word that follows.
                WordPlace::Key(_) if fresh => {
                    let pair = word_key_text(key, value, tidal, false);
                    if word.followed {
                        format!("{pair} ")
                    } else {
                        pair
                    }
                }
                // On a key: the key, and its value unless one follows.
                WordPlace::Key(_) if key != "preset" => {
                    word_key_text(key, value, tidal, word.followed)
                }
                _ => {
                    self.status = "put the caret after a value of the call, or outside it".into();
                    self.dirty_frame = true;
                    return None;
                }
            };
            let typed = source[word.whole.clone()].to_owned();
            self.anchor_reference(
                &typed,
                ByteOffset(word.whole.start)..ByteOffset(word.whole.end),
            );
            return Some(replacement);
        }
        // A call never goes inside another call.
        if word.is_some() {
            self.status = "put the caret after a value of the call, or outside it".into();
            self.dirty_frame = true;
            return None;
        }
        // Anywhere else: the whole call, with the pick, so one pick writes a
        // runnable score. `default` is what a call with no preset plays.
        let plugin = if pair.is_some() {
            open_plugin
        } else {
            selected
        };
        let (name, instrument, known) = plugin?;
        if !known {
            self.status = "the plugin loads: its kind comes with the load".into();
            self.dirty_frame = true;
            return None;
        }
        let callee = if instrument { "vsti" } else { "vst" };
        let mut call = format!("{callee} {name:?}");
        if let Some((key, value)) = pair
            .filter(|(key, value)| key != "preset" || !value.eq_ignore_ascii_case("\"default\""))
        {
            call.push(' ');
            call.push_str(&word_key_text(&key, &value, tidal, false));
        }
        let caret = self.editor().primary_selection().head.0;
        let spaced = source[..caret].ends_with(char::is_whitespace) || caret == 0;
        let space = if spaced { "" } else { " " };
        Some(if source[..caret].trim_end().ends_with('#') {
            format!("{space}{call}")
        } else {
            format!("{space}# {call}")
        })
    }

    /// The turn loop reads the plugin list for the vst tab at
    /// [`PLUGIN_REFRESH`], or at [`PLUGIN_LOADING_REFRESH`] while the list
    /// has a plugin in its load. A word list of a plugin call reads the
    /// host at the fast rate: its words come with the end of a load.
    pub(super) fn poll_plugins(&mut self, now: Instant) {
        // The host reads the plugin folders on its own thread. The end of
        // a read changes the plugin count of the Settings page.
        let scanning = vst::scanning();
        if scanning != self.plugins_scanning {
            // The read of the folders ended: the line that said it runs
            // says the count now, when no other word came in between.
            if self.plugins_scanning && self.status == Self::READING_THE_FOLDERS {
                self.status = settings::plugins_found(vst::host().plugins().len());
            }
            self.plugins_scanning = scanning;
            self.dirty_frame = true;
        }
        // The vst page of the Settings sheet ends in a row for every
        // plugin the scan found, so its cursor needs the new count as the
        // list grows. The page redraws from the host either way.
        if self
            .settings_sheet
            .as_ref()
            .is_some_and(|sheet| sheet.shows_vst())
        {
            let count = vst::host().plugins().len();
            // The count the filter ranked changed with it: the rows it
            // keeps are the ones the list holds now.
            let shown = shown_plugins(&self.vst_filter, &plugin_names());
            if let Some(sheet) = self.settings_sheet.as_mut() {
                self.dirty_frame |= sheet.vst_scanned_count != count;
                sheet.vst_scanned_count = count;
                sheet.vst_shown = shown.len();
                sheet.vst_open_listed = sheet
                    .vst_open
                    .and_then(|open| shown.iter().position(|&host| open == host));
                // The host reads the preset folders on its own thread. An
                // open plugin row asks again on each poll until the names
                // of its presets are here, and asks once more when a read
                // changes the count the row holds.
                if let Some(open) = sheet.vst_open
                    && let Some(plugin) = vst::host().plugins().get(open)
                {
                    sheet.vst_presets_due |= plugin.presets != sheet.vst_open_count;
                    if sheet.vst_presets_due
                        && let Some(presets) = vst::host().presets(&plugin.name)
                    {
                        self.settings_vst_open_presets = presets;
                        sheet.vst_open_count = self.settings_vst_open_presets.len();
                        sheet.vst_presets_due = false;
                        self.dirty_frame = true;
                    }
                }
            }
            self.vst_shown = shown;
        }
        // The watch of the preset folders read them again when a file came
        // in or went out: the open plugin of the vst tab takes the
        // presets of that read, and the count line moves with it.
        let version = vst::host().presets_version();
        if version != self.plugin_presets_version {
            self.plugin_presets_version = version;
            if self
                .reference_panel
                .as_mut()
                .is_some_and(|panel| panel.vst.presets_stale())
            {
                self.dirty_frame = true;
            }
        }
        // The list of background jobs has a row for the scan, a row for
        // each load, and a row for the read of the preset folders. A test
        // of the scan gives the list new names.
        let (loads, scan, reading) = (vst::loads(), vst::scan_progress(), vst::presets_reading());
        if loads != self.plugin_loads
            || scan != self.plugin_scan
            || reading != self.plugin_presets_reading
        {
            self.plugin_loads = loads;
            self.plugin_scan = scan;
            self.plugin_presets_reading = reading;
            self.dirty_frame = true;
        }
        let loading = scanning
            || reading
            || self
                .reference_panel
                .as_ref()
                .is_some_and(|panel| panel.vst.loading() || panel.plugin_words().is_some());
        let refresh = if loading {
            PLUGIN_LOADING_REFRESH
        } else {
            PLUGIN_REFRESH
        };
        if now.duration_since(self.plugins_polled_at) >= refresh {
            self.sync_plugins();
        }
    }

    /// Reads the plugin list into the reference column while its vst tab
    /// shows, and asks the host to load the open plugin. A word list of a
    /// plugin call gets its words again. No call waits for a load. The
    /// frame is stale only after a change.
    pub(super) fn sync_plugins(&mut self) {
        let Some(panel) = self.reference_panel.as_mut() else {
            return;
        };
        if panel.tab == Tab::Reference
            && let Some(words) = panel.plugin_words()
        {
            self.plugins_polled_at = Instant::now();
            let (names, details) = plugin_words(words);
            self.dirty_frame |= panel.set_plugin_words(&self.reference, names, details);
            return;
        }
        if panel.tab != Tab::Vst {
            return;
        }
        self.plugins_polled_at = Instant::now();
        let host = vst::host();
        // The tab opens the plugin that the host finds for the name of the
        // call, so the tab shows the plugin that the score plays: a part of
        // a name or a bundle name finds a plugin with another name.
        if let Some(found) = panel
            .vst
            .plugin_to_load()
            .and_then(|name| host.found_name(name))
            .filter(|found| panel.vst.open_name() != Some(found.as_str()))
        {
            panel.vst.open_named(found);
        }
        if let Some(name) = panel.vst.plugin_to_load() {
            host.resolve(name, false);
        }
        let mut changed = panel.vst.set_plugins(host.plugins());
        // The count line says where the read of the folders is.
        changed |= panel
            .vst
            .set_scan(vst::scan_progress().map(|scan| (scan.read, scan.bundles)));
        changed |= panel.vst.set_presets_reading(host.presets_reading());
        // The host reads the preset folder on its own thread. The tab asks
        // again on the next read of the list until the names are here.
        let mut picked_params = false;
        if let Some(presets) = panel.vst.presets_due().and_then(|name| host.presets(name)) {
            let before = panel.vst.inside();
            panel.vst.set_presets(presets);
            // A pick that found no preset moved to the parameters: the
            // status line says what Enter picks now.
            picked_params = before == Some(VstSection::Presets)
                && panel.vst.inside() == Some(VstSection::Params);
            changed = true;
        }
        if picked_params {
            self.status = "plugin parameters - Enter adds the choice to this call".into();
        }
        self.dirty_frame |= changed;
    }
}

/// Whether the `.` at `dot` belongs to a number: a digit follows it, or
/// the name before it is a numeral. `p1.` opens a link, `0.` and `.09` do not.
fn is_decimal_point(source: &str, dot: usize) -> bool {
    let bytes = source.as_bytes();
    let before = scan::name_ending_at(source, dot);
    bytes.get(dot + 1).is_some_and(u8::is_ascii_digit)
        || bytes
            .get(before.start)
            .is_some_and(|first| before.end > before.start && first.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{self, MemoryFigures};

    /// The word at `|` of a plugin call written as words, and whether a
    /// value follows it. A comment, or a bracket that ends the call, gives
    /// no call.
    #[test]
    fn a_plugin_call_in_words_ends_where_its_code_ends() {
        let place = |marked: &str, angle: bool| {
            let caret = marked.find('|').expect("caret");
            plugin_word(&marked.replace('|', ""), caret, angle)
                .map(|word| (word.place, word.followed))
        };
        let key = |followed| Some((WordPlace::Key("ott".into()), followed));
        assert_eq!(place("s bd # vst ott de| 0.6", true), key(true));
        for marked in [
            "s bd # vst ott gain ~ de|",
            "s bd # vst ott gain 0.5*2 de|",
            "s bd # vst ott gain [0.2 0.8]!2 de|",
        ] {
            assert_eq!(place(marked, true), key(false), "{marked}");
        }
        for marked in [
            "let k = 0.5 in vst \"ott\" \"de|\"",
            "fx' = s \"bd\" # vst \"ott\" \"de|\"",
            "let fx = vst \"ott\" \"de|\" in s \"bd\" # fx",
        ] {
            assert_eq!(place(marked, false), key(false), "{marked}");
        }
        assert_eq!(place("s bd # vst ott de| // a note", true), key(false));
        assert_eq!(
            place("d1 $ vst \"ott\" \"de|\" . fast 2", false),
            key(false)
        );
        assert_eq!(place("d1 $ vst \"ott\" \"de\\\"|", false), key(false));
        assert_eq!(place("// s bd # vst ott de|", true), None);
        assert_eq!(place("-- # vst \"ott\" |", false), None);
        assert_eq!(place("  # vst \"ott\") s \"bd\" |", false), None);
        assert_eq!(
            place("note c3 # vsti dexed preset da|", true),
            Some((WordPlace::Preset("dexed".into()), false))
        );
    }

    #[test]
    fn a_letter_reaches_the_next_of_its_plugins() {
        let names = ["Serum", "Surge", "Vital"];
        // The row the cursor holds counts as visited: the same letter
        // again goes on, and around the end of the list.
        assert_eq!(jump_row(&names, 0, 's'), Some(1));
        assert_eq!(jump_row(&names, 1, 's'), Some(0));
        assert_eq!(jump_row(&names, 2, 's'), Some(0));
        assert_eq!(jump_row(&names, 1, 'V'), Some(2));
        // A letter no plugin begins with reaches none.
        assert_eq!(jump_row(&names, 1, 'z'), None);
    }

    /// The filter keeps the plugins its text ranks, by their place in the
    /// full list: every plugin while no filter holds or its text is
    /// empty, and otherwise the names its letters reach - a part of a
    /// name is enough, upper case and spaces aside, and the shortest name
    /// leads, with a name a typing error still reaches behind them.
    #[test]
    fn a_filter_keeps_the_plugins_its_text_ranks() {
        let names: Vec<String> = ["Serum", "Surge XT", "Vital"]
            .iter()
            .map(|name| name.to_string())
            .collect();
        let all = vec![0, 1, 2];
        assert_eq!(shown_plugins(&settings::VstFilter::Off, &names), all);
        assert_eq!(
            shown_plugins(&settings::VstFilter::Typing(String::new()), &names),
            all
        );
        // A part of a name is enough, spaces aside, and the shortest
        // name leads.
        assert_eq!(
            shown_plugins(&settings::VstFilter::Typing("e".into()), &names),
            vec![0, 1],
            "e reaches serum and surge xt, the shorter first"
        );
        assert_eq!(
            shown_plugins(&settings::VstFilter::Set("sur".into()), &names),
            vec![1]
        );
        assert_eq!(
            shown_plugins(&settings::VstFilter::Set("vi".into()), &names),
            vec![2]
        );
        assert_eq!(
            shown_plugins(&settings::VstFilter::Set("zz".into()), &names),
            Vec::<usize>::new()
        );
    }

    /// The open row of a filtered list opens the plugin it holds, by its
    /// place in the full list, and the row the sheet lists it under is
    /// the place among the kept.
    #[cfg(feature = "vst")]
    #[test]
    fn an_open_row_of_the_filtered_list_opens_its_plugin() {
        let directory = tempfile::tempdir().expect("tempdir");
        let mut app = crate::app::tests::support::app_over(directory.path());
        let mut sheet = SettingsSheet::default();
        // The filter kept the third of three plugins.
        app.vst_filter = settings::VstFilter::Set("vi".into());
        app.vst_shown = vec![2];

        app.toggle_vst_presets(&mut sheet, 0);

        assert_eq!(sheet.vst_open, Some(2), "the plugin the row holds");
        assert_eq!(sheet.vst_open_listed, Some(0), "the row the player sees");
        // The same row again closes it.
        app.toggle_vst_presets(&mut sheet, 0);
        assert_eq!(sheet.vst_open, None);
        assert_eq!(sheet.vst_open_listed, None);
    }

    /// The pick of a plugin name closes the call the reader had left open:
    /// `.vst("OTT` gains its `)`, with the caret before the bracket, so a
    /// choice of the open panel lands inside the call. A call already
    /// closed stays, a string still open stays, and a call with more
    /// arguments typed stays: the bracket is not the pick's to place there.
    #[test]
    fn the_pick_of_a_plugin_name_closes_the_call_left_open() {
        fn app_with(source: &str) -> App {
            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, _) = crate::app::tests::support::plain_app(directory.path(), "");
            let end = app.editor().source().len();
            app.dispatch_editor(Command::ReplaceRange {
                from: ByteOffset(0),
                to: ByteOffset(end),
                text: source.to_owned(),
            })
            .expect("the score");
            app.editor_mut()
                .set_selection(crate::editor::Selection::caret(ByteOffset(source.len())))
                .expect("the caret");
            app
        }

        // The call open after its name string: the bracket goes in after
        // the closing quote.
        let mut app = app_with("$: s(\"bd\").vst(\"OTT\"");
        app.close_picked_plugin_call().expect("the close");
        assert_eq!(app.editor().source(), "$: s(\"bd\").vst(\"OTT\")");
        assert_eq!(
            app.editor().primary_selection().head.0,
            app.editor().source().len() - 1,
            "the caret stands before the bracket"
        );
        // The call now closed: a second pick closes nothing.
        app.close_picked_plugin_call().expect("the close");
        assert_eq!(app.editor().source(), "$: s(\"bd\").vst(\"OTT\")");

        // A string still open after the name: its quote and the bracket go
        // in after the name, and the caret stands before the bracket.
        let mut app = app_with("$: s(\"bd\").vst(\"OTT");
        app.close_picked_plugin_call().expect("the close");
        assert_eq!(app.editor().source(), "$: s(\"bd\").vst(\"OTT\")");
        assert_eq!(
            app.editor().primary_selection().head.0,
            app.editor().source().len() - 1
        );

        // More arguments typed leave the bracket to the reader.
        let source = "$: s(\"bd\").vst(\"OTT\", ";
        let mut app = app_with(source);
        app.close_picked_plugin_call().expect("the close");
        assert_eq!(app.editor().source(), source);
    }

    #[test]
    fn a_plugin_call_contains_its_name_and_nested_values() {
        let source = "s('bd').vst ('Kickstart 2').vsti(\"Synth\", {cutoff: saw.range(.1, .5)})";
        for (needle, expected) in [
            ("vs", "Kickstart 2"),
            ("Kick", "Kickstart 2"),
            ("vsti", "Synth"),
            ("Synth", "Synth"),
            ("cutoff", "Synth"),
            (".1", "Synth"),
            (".5)", "Synth"),
        ] {
            let at = source.find(needle).expect(needle);
            let (name, _) = plugin_call(source, at + needle.len()).expect(needle);
            assert_eq!(name, expected, "{needle}");
        }
        assert!(
            plugin_call(source, source.len()).is_none(),
            "after the call is a new link"
        );
        assert!(plugin_call("s('vst(\"fake\")')", 10).is_none());
        assert!(plugin_call("// vst('fake')", 9).is_none());
    }

    /// The memory breakdown has one row for each plugin the host loaded, and
    /// no row for a plugin the host only found. A plugin is in the Studio
    /// process and has no figure of its own. A plugin with a copy is above
    /// one with none. A row shows the latency of the copies of its plugin
    /// when the latency is above 0. A copy that did not start gives the row
    /// of its plugin the fault, and a new scan takes the fault away. An
    /// unload takes the rows away.
    #[test]
    fn a_loaded_plugin_is_a_row_of_the_memory_breakdown() {
        let folder = tempfile::tempdir().unwrap();
        rustel_vst3_fixture::install(folder.path());
        // A host of its own reads this folder only: no plugin of the
        // machine, and no other test changes its list.
        let host = vst::Host::new();
        // The default preset of the effect delays its output by 1024 frames:
        // 0.25 of 4096.
        let presets = tempfile::tempdir().unwrap();
        let effect_presets = presets.path().join(rustel_vst3_fixture::NAME);
        std::fs::create_dir_all(&effect_presets).unwrap();
        let delay = rustel_vst3_fixture::preset_with_delay(1.0, 0.0, 0.25);
        std::fs::write(effect_presets.join("default.vstpreset"), delay).unwrap();
        host.set_preset_folder(presets.path().to_path_buf());
        host.scan(&[folder.path().to_path_buf()]);
        host.wait_idle();
        assert!(plugin_memory(&host.plugins()).is_empty());

        host.resolve(rustel_vst3_fixture::NAME, true);
        let labels = || {
            let rows = memory::rows(&MemoryFigures {
                plugins: plugin_memory(&host.plugins()),
                ..MemoryFigures::default()
            });
            let section = rows.iter().position(|row| row.label == "plugins");
            let [heading, first, second, ..] = &rows[section.expect("a plugin section")..] else {
                panic!("2 plugin rows under the heading: {rows:#?}");
            };
            assert_eq!(heading.value, "2 loaded in process");
            [first.label.clone(), second.label.clone()]
        };
        let [effect, tone] = labels();
        let facts = "Rustel Fixture · 0 running · ";
        assert!(effect.starts_with(facts), "{effect}");
        let facts = "Rustel Fixture Tone · 0 running · ";
        assert!(tone.starts_with(facts), "{tone}");
        // No copy ran, so the row has no latency.
        assert!(effect.ends_with(" ms"), "{effect}");

        // The copy of the instrument has a latency of 0, and its row shows
        // none. The copy of the effect plays the default preset, and its row
        // shows the delay as the latency.
        let rate = 48_000;
        let slot = rustel_audio::InsertSlot::instrument(1);
        host.prepare(rustel_vst3_fixture::TONE_NAME, None, true, rate, slot);
        host.wait_idle();
        let [tone, effect] = labels();
        let facts = "Rustel Fixture Tone · 1 running · ";
        assert!(tone.starts_with(facts), "{tone}");
        assert!(tone.ends_with(" ms"), "{tone}");
        assert!(effect.starts_with("Rustel Fixture · 0 running"), "{effect}");
        let slot = rustel_audio::InsertSlot::effect(1, 0);
        host.prepare(rustel_vst3_fixture::NAME, None, false, rate, slot);
        host.wait_idle();
        let [effect, _] = labels();
        let facts = "Rustel Fixture · 1 running · ";
        assert!(effect.starts_with(facts), "{effect}");
        let latency = " ms · latency 1024 samples";
        assert!(effect.ends_with(latency), "{effect}");

        // A copy that did not start gives the row of its plugin the fault,
        // and a new scan takes the fault away with the failed build.
        let mut other = rustel_vst3_fixture::preset(1.0, 0.0);
        other[8] = b'0';
        std::fs::write(effect_presets.join("Other Plugin.vstpreset"), other).unwrap();
        host.set_preset_folders(Vec::new());
        host.wait_idle();
        let slot = rustel_audio::InsertSlot::effect(2, 0);
        let other = Some("Other Plugin");
        host.prepare(rustel_vst3_fixture::NAME, other, false, rate, slot);
        host.wait_idle();
        let effect = || plugin_memory(&host.plugins())[0].label.clone();
        let fault = " ms · latency 1024 samples · a copy did not start: the preset is for a \
                     different plugin";
        assert!(effect().ends_with(fault), "{}", effect());
        host.scan(&[folder.path().to_path_buf()]);
        host.wait_idle();
        assert!(effect().ends_with(latency), "{}", effect());

        host.unload_unused(&[]);
        host.wait_idle();
        assert!(plugin_memory(&host.plugins()).is_empty());
    }

    /// The vst tab with one instrument open, over a score. The panel holds
    /// its own copy of the plugin list, so no host reads happen here.
    fn vst_app(source: &str, caret: usize) -> App {
        let directory = tempfile::tempdir().expect("temp dir");
        let (mut app, _) = crate::app::tests::support::plain_app(directory.path(), source);
        let mut panel = ReferencePanel::browse(&app.reference);
        panel.select_tab(Tab::Vst);
        let param = rustel_runtime::vst::ParamInfo {
            id: 0,
            name: "Volume".into(),
            key: "volume".into(),
            group: String::new(),
            units: String::new(),
            default: 0.5,
            steps: 0,
            default_text: "0.5".into(),
            role: Default::default(),
        };
        let plugin = PluginInfo {
            name: "Serum 2".into(),
            bundle: "/plugins/Serum 2.vst3".into(),
            vendor: String::new(),
            categories: "Synth".into(),
            status: Status::Ready,
            params: vec![param].into(),
            midi_ccs: std::sync::Arc::default(),
            instrument: true,
            running: 0,
            load_time: std::time::Duration::ZERO,
            audio_thread: false,
            latency: None,
            presets: 2,
            fault: None,
        };
        panel.vst.set_plugins(vec![plugin]);
        panel.vst.open_named("Serum 2".into());
        panel.vst.set_presets(vec!["Default".into(), "Lead".into()]);
        app.set_reference_panel(Some(panel));
        app.editor_mut()
            .set_selection(crate::editor::Selection::caret(ByteOffset(caret)))
            .expect("the caret");
        app
    }

    #[test]
    fn enter_on_the_plugin_the_call_names_goes_under_the_row() {
        let source = "$: n(\"c\").vsti(\"Serum 2\", {preset: \"Init\"})\n";
        let caret = source.find("Serum 2").expect("the name") + 3;
        let mut app = vst_app(source, caret);
        let before = app.editor().source().to_owned();
        let panel = app.reference_panel.as_ref().expect("the vst tab");
        assert_eq!(
            panel.vst.row(panel.vst.selected),
            Some(PluginRow::Plugin(0))
        );
        // Enter on the row of the plugin the call names: nothing goes in,
        // the panel stays, and the cursor goes under the row, to the rows
        // of the halves of the plugin.
        assert_eq!(app.plugin_text_at_caret(".vsti(\"Serum 2\")".into()), None);
        let panel = app.reference_panel.as_ref().expect("the panel stays");
        assert_eq!(
            panel.vst.row(panel.vst.selected),
            Some(PluginRow::Section(VstSection::Presets))
        );
        assert_eq!(app.editor().source(), before);
    }

    /// The row of the plugin the call names, with no plugin open or with
    /// another plugin open: Enter opens the plugin of the row, the cursor
    /// goes under its row, and nothing goes in.
    #[test]
    fn enter_on_the_plugin_the_call_names_opens_it_and_writes_nothing() {
        let source = "$: n(\"c\").vsti(\"Serum 2\", {preset: \"Init\"})\n";
        let caret = source.find("Serum 2").expect("the name") + 3;
        let mut app = vst_app(source, caret);
        let before = app.editor().source().to_owned();
        let panel = app.reference_panel.as_mut().expect("the vst tab");
        let serum = panel.vst.plugins()[0].clone();
        let vital = PluginInfo {
            name: "Vital".into(),
            bundle: "/plugins/Vital.vst3".into(),
            ..serum.clone()
        };
        panel.vst.set_plugins(vec![serum, vital]);
        // ← on the row of the open plugin closes it.
        assert!(panel.vst.collapse());
        assert_eq!(panel.vst.open_name(), None);
        let call = ".vsti(\"Serum 2\")";
        assert_eq!(
            app.plugin_text_at_caret(call.into()),
            None,
            "no plugin open"
        );
        let panel = app.reference_panel.as_mut().expect("the panel stays");
        assert_eq!(panel.vst.open_name(), Some("Serum 2"));
        assert_eq!(
            panel.vst.row(panel.vst.selected),
            Some(PluginRow::Section(VstSection::Presets))
        );

        // → on the row of Vital opens Vital, and the cursor goes back to
        // the row of Serum 2.
        assert_eq!(panel.vst.row(3), Some(PluginRow::Plugin(1)));
        panel.vst.selected = 3;
        assert!(panel.vst.expand());
        assert_eq!(panel.vst.open_name(), Some("Vital"));
        panel.vst.selected = 0;
        assert_eq!(
            app.plugin_text_at_caret(call.into()),
            None,
            "another plugin open"
        );
        let panel = app.reference_panel.as_ref().expect("the panel stays");
        assert_eq!(panel.vst.open_name(), Some("Serum 2"));
        assert_eq!(
            panel.vst.row(panel.vst.selected),
            Some(PluginRow::Section(VstSection::Presets))
        );
        assert_eq!(app.editor().source(), before);
    }

    #[test]
    fn enter_on_a_preset_of_the_call_changes_only_the_preset() {
        let source = "$: n(\"c\").vsti(\"Serum 2\", {preset: \"Init\"})\n";
        let caret = source.find("Serum 2").expect("the name") + 3;
        let mut app = vst_app(source, caret);
        let before = app.editor().source().to_owned();
        let panel = app.reference_panel.as_mut().expect("the vst tab");
        panel.vst.show_section(VstSection::Presets);
        // The view of the presets holds the two presets of the plugin; the
        // cursor goes to `Lead`.
        panel.vst.selected = 1;
        assert_eq!(panel.vst.row(1), Some(PluginRow::Preset(1)));
        let said = app.plugin_text_at_caret("preset: \"Lead\"".into());
        assert_eq!(said.as_deref(), Some("preset: \"Lead\""));
        // The pair the call holds is the anchor the pick replaces.
        let anchor = app.reference_anchor.as_ref().expect("the anchor");
        assert_eq!(anchor.word, "preset: \"Init\"");
        assert_eq!(app.editor().source(), before);
    }

    #[test]
    fn enter_on_a_preset_anywhere_else_writes_the_whole_call() {
        let source = "$: n(\"c\")\n";
        let mut app = vst_app(source, source.len() - 1);
        {
            let panel = app.reference_panel.as_mut().expect("the vst tab");
            panel.vst.show_section(VstSection::Presets);
            panel.vst.selected = 1;
        }
        assert_eq!(
            app.plugin_text_at_caret("preset: \"Lead\"".into())
                .as_deref(),
            Some(".vsti(\"Serum 2\", {preset: \"Lead\"})")
        );
        // `Default` is what a call with no preset plays: none goes in.
        app.reference_panel
            .as_mut()
            .expect("the vst tab")
            .vst
            .selected = 0;
        assert_eq!(
            app.plugin_text_at_caret("preset: \"Default\"".into())
                .as_deref(),
            Some(".vsti(\"Serum 2\")")
        );
    }

    /// Mondo and Tidal write a plugin call as words: a preset is the whole
    /// call joined to the line with `#`, and where the next word of a call
    /// of the plugin goes, the preset alone. The row of the plugin the call
    /// names writes nothing and goes under the row.
    #[test]
    fn the_vst_tab_writes_words_in_mondo_and_tidal() {
        for (language, line, whole, pair) in [
            (
                Language::Tidal,
                "d1 $ note \"c3\"",
                " # vsti \"Serum 2\" \"preset\" \"Lead\"",
                "\"preset\" \"Lead\"",
            ),
            (
                Language::Mondo,
                "note c3",
                " # vsti \"Serum 2\" preset \"Lead\"",
                "preset \"Lead\"",
            ),
        ] {
            let app_at = |source: &str, caret: usize| {
                let mut app = vst_app(&format!("{source}\n"), caret);
                app.scenes
                    .set_current_language(language)
                    .expect("the language");
                app
            };
            let pick = |source: String| {
                let mut app = app_at(&source, source.len());
                let panel = app.reference_panel.as_mut().expect("the vst tab");
                panel.vst.show_section(VstSection::Presets);
                panel.vst.selected = 1;
                app.plugin_text_at_caret("preset: \"Lead\"".into())
            };
            assert_eq!(
                pick(line.to_owned()).as_deref(),
                Some(whole),
                "{language:?}"
            );
            let call = format!("{line} # vsti \"Serum 2\" ");
            assert_eq!(pick(call.clone()).as_deref(), Some(pair), "{language:?}");

            let mut app = app_at(&call, call.find("Serum").expect("the name") + 2);
            let panel = app.reference_panel.as_ref().expect("the vst tab");
            assert_eq!(
                panel.vst.row(panel.vst.selected),
                Some(PluginRow::Plugin(0))
            );
            assert_eq!(
                app.plugin_text_at_caret(String::new()),
                None,
                "{language:?}"
            );
            let panel = app.reference_panel.as_ref().expect("the panel stays");
            assert_eq!(
                panel.vst.row(panel.vst.selected),
                Some(PluginRow::Section(VstSection::Presets)),
                "{language:?}"
            );
        }
    }

    /// Enter on a preset with the caret in a call of the plugin that holds
    /// only its name so far writes the options object and closes the call.
    #[test]
    fn a_preset_picked_in_a_call_left_open_closes_it() {
        // The score after the pick goes in where the caret was put.
        let pick = |marked: &str| {
            let caret = marked.find('|').expect("the caret");
            let mut app = vst_app(&format!("{}\n", marked.replace('|', "")), caret);
            let panel = app.reference_panel.as_mut().expect("the vst tab");
            panel.vst.show_section(VstSection::Presets);
            panel.vst.selected = 1;
            let text = app.plugin_text_at_caret("preset: \"Lead\"".into())?;
            let mut source = app.editor().source().to_owned();
            source.insert_str(app.editor().primary_selection().head.0, &text);
            // The first line: the fixture's own lines follow.
            source.lines().next().map(str::to_owned)
        };
        let lead = "$: n(\"c\").vsti(\"Serum 2\", {preset: \"Lead\"})";
        for marked in [
            "$: n(\"c\").vsti(\"Serum 2\"|",
            "$: n(\"c\").vsti(\"Serum 2\",|",
            "$: n(\"c\").vsti(\"Serum 2\"|,",
            "$: n(\"c\").vsti(\"Serum 2\", |",
            "$: n(\"c\").vsti(\"Ser|um 2\"",
            "$: n(\"c\").vs|ti(\"Serum 2\"",
        ] {
            assert_eq!(pick(marked).as_deref(), Some(lead), "{marked}");
        }
        // A call that holds more than its name, or a name still open, is
        // not guessed at.
        for marked in [
            "$: n(\"c\").vsti(\"Serum 2\", {gain: 1|",
            "$: n(\"c\").vsti(\"Serum 2\"|, {gain: 1",
            "$: n(\"c\").vsti(\"Serum 2\n$: s(\"|",
        ] {
            assert_eq!(pick(marked), None, "{marked}");
        }
    }

    /// A plugin call picked with the caret in another call's arguments
    /// goes after that call, never inside it. An empty plugin call takes
    /// the name. A call with no `)` yet says so and writes nothing.
    #[test]
    fn a_picked_plugin_call_never_nests_in_a_call() {
        let call = ".vsti(\"Serum 2\")";
        let pick = |marked: &str| {
            let caret = marked.find('|').expect("the caret");
            let mut app = vst_app(&marked.replace('|', ""), caret);
            let text = app.plugin_text_at_caret(call.into());
            let at = app.editor().primary_selection().head.0;
            (text, at, app.status.clone())
        };

        let closed = "$: n(\"c\").vst(\"OTT\", { gain: 1| })\n";
        let (text, at, _) = pick(closed);
        assert_eq!(text.as_deref(), Some(call));
        assert_eq!(at, closed.find(" })").expect("the end") + 2, "after the )");

        let (text, _, _) = pick("$: n(\"c\").vsti(|");
        assert_eq!(text.as_deref(), Some("\"Serum 2\""), "the name only");

        let (text, _, status) = pick("$: n(\"c\").vst(\"OTT\", { gain: 1 |");
        assert_eq!(text, None);
        assert!(status.starts_with("close the vst( call first"), "{status}");

        let at_name = "$: n(\"c\").gain|(0.2)\n";
        let (text, at, _) = pick(at_name);
        assert_eq!(text.as_deref(), Some(call));
        assert_eq!(at, at_name.find(")\n").expect("the end"), "after the )");

        let free = "$: n(\"c\"|)\n";
        let (text, at, _) = pick(free);
        assert_eq!(text.as_deref(), Some(call));
        assert_eq!(at, free.find(")\n").expect("the end"), "after s's )");

        let defined = "function f(x) { return n(\"c\"|) }\n";
        let (text, at, _) = pick(defined);
        assert_eq!(text.as_deref(), Some(call));
        assert_eq!(
            at,
            defined.find(") }").expect("n's end"),
            "after n's ), not f's"
        );

        let operator = "$: x instanceof (n(\"c\"|))\n";
        let (text, at, _) = pick(operator);
        assert_eq!(text.as_deref(), Some(call));
        assert_eq!(
            at,
            operator.find("))").expect("n's end"),
            "after n's ), not the brackets'"
        );

        let split = "$: n(\"c\").gain|\n  (0.2)\n";
        let (text, at, _) = pick(split);
        assert_eq!(text.as_deref(), Some(call));
        assert_eq!(at, split.find(")\n").expect("the end"), "across the line");

        let (text, at, _) = pick("$: n(\"c\").|\n");
        assert_eq!(text.as_deref(), Some("vsti(\"Serum 2\")"));
        assert_eq!(at, "$: n(\"c\").".len());

        // In front of a link the call brings the dot of that link. On the
        // name of a call, also a selected one, it goes after that call.
        let (text, at, _) = pick("$: n(\"c\").|gain(0.2)\n");
        assert_eq!(text.as_deref(), Some("vsti(\"Serum 2\")."));
        assert_eq!(at, "$: n(\"c\").".len());
        let named = "$: n(\"c\").ga|in(0.2)\n";
        let (text, at, _) = pick(named);
        assert_eq!(text.as_deref(), Some(call));
        assert_eq!(at, named.find(")\n").expect("the end"), "after the )");
        let source = "$: n(\"c\").gain(0.2)\n";
        let mut app = vst_app(source, 0);
        let name = source.find("gain").expect("gain");
        let found = crate::editor::Selection::range(ByteOffset(name + 4), ByteOffset(name));
        app.editor_mut().set_selection(found).expect("a selection");
        assert_eq!(app.plugin_text_at_caret(call.into()).as_deref(), Some(call));
        assert_eq!(
            app.editor().primary_selection(),
            crate::editor::Selection::caret(ByteOffset(source.len() - 1))
        );

        let (text, _, _) = pick("$: p1.|\n");
        assert_eq!(
            text.as_deref(),
            Some("vsti(\"Serum 2\")"),
            "a name ending in a digit"
        );

        let decimal = "$: n(\"c\").gain(.|09)\n";
        let (text, at, _) = pick(decimal);
        assert_eq!(text.as_deref(), Some(call), "a decimal point opens no link");
        assert_eq!(at, decimal.find(")\n").expect("the end"), "after the )");
    }
}
