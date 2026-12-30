//! Source blanking, string-literal extraction, mini-notation word extraction, and plugin/MIDI checks.

use std::collections::HashSet;
use std::sync::OnceLock;

use crate::samples::SampleLibrary;
use rustel_transpiler::Language;

#[cfg(feature = "vst")]
use super::closest;
use super::scan;
use super::{Diagnostic, Level, LintContext, MAX_DIAGNOSTICS, lint, lint_with};
/// What [`code_only`] blanked over a stretch of source, for a caller that
/// has to tell a reader which of the two it was: see [`blanked_at`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Blanked {
    /// A `//`, or a `/* */`.
    Comment,
    /// A quoted string, which in a score is usually mini-notation, or a
    /// regex literal, whose body is pattern text just the same.
    Text,
}

/// One stretch [`scan_blanked`] found, told apart as finely as its readers
/// need: [`code_only`] blanks all three alike, [`blanked_at`] tells comment
/// from text, and [`string_literals`] wants the strings - and not the
/// regexes, which blank the same but are never mini-notation.
enum Lexeme {
    /// A `//`, or a `/* */`.
    Comment,
    /// A quoted string, with the text between its quotes.
    String(Literal),
    /// A regex literal, delimiters and flags included.
    Regex,
}

/// The words a `/` right after one of them opens a regex rather than
/// divides: each takes an expression next, and a regex is one. `=>` needs
/// no entry of its own - it ends with `>`, and `>` is an operator below.
const REGEX_WORDS: &[&[u8]] = &[
    b"return", b"typeof", b"case", b"in", b"of", b"new", b"delete", b"void", b"do", b"else",
    b"yield", b"await",
];

/// Estimate whether `/` opens a regex from the preceding code byte or word.
/// This is a lexical heuristic, not a JavaScript parser: operators and words
/// that take expressions allow a regex; unrecognized contexts use division
/// so the scanner does not hide code by treating it as regex text.
fn regex_may_start(source: &str, prev: Option<(usize, u8)>) -> bool {
    let bytes = source.as_bytes();
    let Some((at, byte)) = prev else {
        // Nothing but whitespace and comments before it, or nothing at
        // all: an expression can start here, and so can a regex.
        return true;
    };
    match byte {
        b'(' | b',' | b'=' | b':' | b'[' | b'!' | b'&' | b'|' | b'?' | b'{' | b'}' | b';'
        | b'+' | b'-' | b'*' | b'%' | b'~' | b'^' | b'<' | b'>' => {
            // `a++ / 2 / 3` divides - the `++` belongs to `a`, and the
            // slash follows `a`'s value - while a single `+` or `-` is an
            // operator a regex can be the right-hand side of: `a + /re/`.
            !(matches!(byte, b'+' | b'-') && at >= 2 && bytes[at - 2] == byte)
        }
        b'a'..=b'z' | b'A'..=b'Z' => {
            // The whole word, walking back over whatever continues a
            // JavaScript name, a non-ASCII letter included: `için / 2`
            // divides, and is not `in`.
            let mut start = at;
            while start > 0 && scan::continues_name(bytes[start - 1]) {
                start -= 1;
            }
            let word = &bytes[start..at];
            // `obj.return / 2` divides: after a dot the word is a
            // property, and a property is a value.
            REGEX_WORDS.contains(&word) && scan::dot_before(source, start).is_none()
        }
        // The end of a value: an identifier, a number, a quote, `)`, `]`,
        // `.` - what follows the slash is its right-hand side.
        _ => false,
    }
}

/// The end of the regex literal that opens at `start`, past the closing `/`
/// and its flags, or `None` when no regex opens there.
///
/// A JavaScript regex cannot hold a raw newline, so the search stops at
/// one: a `/` with no unescaped closing `/` on its line is a division, and
/// a search into a later line would blank real code. A `/` inside a `[...]`
/// class is a character and does not close the regex. A class that the
/// line ends inside is covered by the same newline rule.
fn regex_literal_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut index = start + 1;
    let mut in_class = false;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => {
                index += 1;
                if index >= bytes.len() || bytes[index] == b'\n' {
                    return None;
                }
            }
            b'\n' => return None,
            b'[' => in_class = true,
            b']' => in_class = false,
            b'/' if !in_class => {
                index += 1;
                while index < bytes.len() && bytes[index].is_ascii_alphanumeric() {
                    index += 1;
                }
                return Some(index);
            }
            _ => {}
        }
        index += 1;
    }
    None
}

/// Visit the strings, regex literals and comments recognized in `source`.
/// [`code_only`], [`blanked_at`] and [`string_literals`] share this scanner
/// so they agree about delimiters inside text, such as the quote in `/"/`.
fn scan_blanked(source: &str, mut visit: impl FnMut(usize, usize, Lexeme)) {
    let bytes = source.as_bytes();
    // The last byte of code the scan passed, and the offset just past it,
    // for the regex-or-division call at each `/`. Comments do not update
    // it: `a // c\n/ 2` divides by what stands before the comment.
    let mut prev: Option<(usize, u8)> = None;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                let start = index;
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
                visit(start, index, Lexeme::Comment);
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                let start = index;
                index += 2;
                while index + 1 < bytes.len() && !(bytes[index] == b'*' && bytes[index + 1] == b'/')
                {
                    index += 1;
                }
                index = (index + 2).min(bytes.len());
                visit(start, index, Lexeme::Comment);
            }
            b'/' if regex_may_start(source, prev) => {
                // Blank a regex literal whole, delimiters and flags
                // included, as a string's quotes are. A quote inside one is
                // pattern text; left in place, it would read as the start
                // of a string and mis-pair the real quotes after it. A `/`
                // whose line ends before it closes is not a regex: it stays
                // a division.
                match regex_literal_end(bytes, index) {
                    Some(end) => {
                        visit(index, end, Lexeme::Regex);
                        prev = Some((end, bytes[end - 1]));
                        index = end;
                    }
                    None => {
                        prev = Some((index + 1, b'/'));
                        index += 1;
                    }
                }
            }
            quote @ (b'"' | b'\'' | b'`') => {
                let start = index;
                index += 1;
                if quote == b'`' {
                    index += rustel_transpiler::scan_template(&bytes[index..], |_| {});
                }
                while index < bytes.len() && bytes[index] != quote {
                    if bytes[index] == b'\\' {
                        index += 1;
                    }
                    if index < bytes.len() && bytes[index] == b'\n' {
                        break;
                    }
                    index += 1;
                }
                // The text stops at the closing quote, or - never closed -
                // at the newline or the end of source it ran to.
                let content_end = index.min(bytes.len());
                let open = bytes.get(content_end) != Some(&quote);
                index = (index + 1).min(bytes.len());
                visit(
                    start,
                    index,
                    Lexeme::String(Literal {
                        content: start + 1..content_end,
                        open,
                    }),
                );
                prev = Some((index, bytes[index - 1]));
            }
            byte => {
                if !byte.is_ascii_whitespace() {
                    prev = Some((index + 1, byte));
                }
                index += 1;
            }
        }
    }
}

/// Which of the two, if either, covers a byte offset.
pub fn blanked_at(source: &str, at: usize) -> Option<Blanked> {
    let mut found = None;
    scan_blanked(source, |start, end, lexeme| {
        if (start..end).contains(&at) {
            found = Some(match lexeme {
                Lexeme::Comment => Blanked::Comment,
                Lexeme::String(_) | Lexeme::Regex => Blanked::Text,
            });
        }
    });
    found
}

/// The code at the caret inside a KabelSalat tag or string call. A template
/// expression runs in the surrounding Strudel score. Include the position
/// before a closing quote or brace so completion works while typing.
pub fn kabelsalat_body_at(source: &str, at: usize) -> Option<(Language, std::ops::Range<usize>)> {
    if !source.contains("kabelsalat") {
        return None;
    }
    let mut body = None;
    scan_blanked(source, |_, _, lexeme| {
        if let Lexeme::String(literal) = lexeme
            && (literal.content.start..=literal.content.end).contains(&at)
        {
            body = Some(literal.content);
        }
    });
    let body = body?;
    let quote = body.start - 1;
    let code = code_only(&source[..quote]);
    let delimiter = source.as_bytes()[quote];
    if inline_language(&code, quote, delimiter) != Some("kabelsalat") {
        return None;
    }
    if delimiter == b'`' {
        let mut substitution = None;
        rustel_transpiler::scan_template(&source.as_bytes()[body.clone()], |range| {
            if (range.start..=range.end).contains(&(at - body.start)) {
                substitution = Some(body.start + range.start..body.start + range.end);
            }
        });
        if let Some(expression) = substitution {
            return Some((Language::Strudel, expression));
        }
    }
    Some((Language::KabelSalat, body))
}

pub(super) fn inline_language(code: &str, quote: usize, delimiter: u8) -> Option<&str> {
    if delimiter == b'`'
        && let Some(tag) = template_tag_before(code, quote)
    {
        return rustel_transpiler::BUILTIN_LANGUAGES
            .contains(&tag)
            .then_some(tag);
    }
    (callee_before(code, quote) == Some("kabelsalat")).then_some("kabelsalat")
}

/// The bank names that `aliasBank(bank, alias)` and
/// `aliasBank(bank, [alias, ...])` give, read from their quoted arguments.
/// `None` when a call has another form, as its names are known only when it
/// runs.
pub(super) fn literal_bank_aliases(source: &str) -> Option<Vec<String>> {
    fn quoted(text: &str) -> Option<(String, &str)> {
        let text = text.trim_start();
        let quote = text.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
        let body = &text[1..];
        let end = crate::sounds::string_end(body, quote);
        let after = body[end..].strip_prefix(quote)?;
        Some((crate::sounds::js_string_value(&body[..end])?, after))
    }
    const CALL: &str = "aliasBank(";
    let code = code_only(source);
    let mut names = Vec::new();
    for (at, _) in code.match_indices(CALL) {
        let (_, rest) = quoted(&source[at + CALL.len()..])?;
        let mut rest = rest.trim_start().strip_prefix(',')?.trim_start();
        if let Some(list) = rest.strip_prefix('[') {
            rest = list;
            loop {
                rest = rest.trim_start();
                if let Some(after) = rest.strip_prefix(']') {
                    rest = after;
                    break;
                }
                let (name, after) = quoted(rest)?;
                names.push(name);
                let after = after.trim_start();
                if let Some(after) = after.strip_prefix(',') {
                    rest = after;
                    continue;
                }
                rest = after.strip_prefix(']')?;
                break;
            }
        } else {
            let (name, after) = quoted(rest)?;
            names.push(name);
            rest = after;
        }
        rest.trim_start().strip_prefix(')')?;
    }
    Some(names)
}

/// `source` with every string, regex literal and comment blanked to
/// spaces, so positions still line up but only code is left to read.
pub fn code_only(source: &str) -> String {
    let mut code = source.as_bytes().to_vec();
    scan_blanked(source, |from, to, _| {
        for byte in &mut code[from..to] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    });
    // Each recognized span covers complete characters, preserving UTF-8.
    String::from_utf8(code).unwrap_or_else(|_| source.to_owned())
}

/// The reason an update should be refused, or `None` when the score is
/// clean: the first finding, with its line, in the words the engine would
/// have used.
pub fn rejection(
    source: &str,
    language: Language,
    library: Option<&SampleLibrary>,
) -> Option<String> {
    rejection_of(source, &lint(source, language, library))
}

/// [`rejection`] knowing what a setup already defined.
pub fn rejection_with(
    source: &str,
    language: Language,
    library: Option<&SampleLibrary>,
    context: &LintContext,
) -> Option<String> {
    rejection_of(source, &lint_with(source, language, library, context))
}

/// The same answer from findings already in hand, so a caller that wants
/// both the underlines and the reason checks once rather than twice.
pub fn rejection_of(source: &str, diagnostics: &[Diagnostic]) -> Option<String> {
    // A note is not a reason to refuse a save: the score plays, and refusing
    // it mid-set would take the sound away over a portability remark.
    let first = diagnostics.iter().find(|d| d.level != Level::Note)?;
    let end = source.floor_char_boundary(first.from.min(source.len()));
    let line = source[..end].bytes().filter(|byte| *byte == b'\n').count() + 1;
    Some(format!("line {line}: {}", first.message))
}

/// The name of the call a string at `quote` is the first argument of:
/// `scale` for `.scale("C:major")`, `None` for anything else.
pub fn callee_before(source: &str, quote: usize) -> Option<&str> {
    let paren = scan::space_before(source, quote).checked_sub(1)?;
    if source.as_bytes()[paren] != b'(' {
        return None;
    }
    scan::name_before(source, paren).map(|name| &source[name])
}

/// Whether `method` reads its receiver's words as indexes or keys into its
/// own arguments, as `s("<a b>".pick({a: "bd"}))` does. Such words are not
/// sounds, notes or chords. The set is every name of the reference entries
/// tagged `selectors`.
pub(super) fn rebinds_words(method: &str) -> bool {
    static SELECTORS: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SELECTORS
        .get_or_init(|| {
            declared_entries()
                .filter(|entry| entry.tags.contains(&"selectors"))
                .flat_map(entry_names)
                .collect()
        })
        .contains(method)
}

/// The reference entries of the JavaScript surface, the extensions, the
/// controls and the combinators.
fn declared_entries() -> impl Iterator<Item = rustel_core::reference::ReferenceEntry> {
    #[cfg(feature = "extensions")]
    let extension_entries = rustel_ext::reference_entries();
    #[cfg(not(feature = "extensions"))]
    let extension_entries = std::iter::empty::<&'static rustel_core::reference::ReferenceEntry>();
    let combinators = rustel_core::register::default_registry()
        .reference_entries()
        .copied()
        .collect::<Vec<_>>();
    rustel_jsruntime::reference_entries()
        .copied()
        .chain(extension_entries.copied())
        .chain(rustel_core::controls_generated::reference_entries().copied())
        .chain(combinators)
}

/// An entry's name and synonyms.
fn entry_names(
    entry: rustel_core::reference::ReferenceEntry,
) -> impl Iterator<Item = &'static str> {
    std::iter::once(entry.name).chain(entry.synonyms.iter().copied())
}

/// The method called on a string: `voicing` for `"C^7 Dm7".voicing()`.
/// Mirrors [`callee_before`]. The name must follow the `.` and precede the
/// `(` directly.
pub(crate) fn callee_after(source: &str, after_quote: usize) -> Option<&str> {
    let dot = scan::space_after(source, after_quote);
    if source.as_bytes().get(dot) != Some(&b'.') {
        return None;
    }
    let name = scan::name_starting_at(source, dot + 1);
    (!name.is_empty() && source.as_bytes().get(name.end) == Some(&b'(')).then(|| &source[name])
}

/// A word the engine resolves by name: an atom with every `:tail` the
/// pattern hangs on it, so `<A1 D2>/4:minor` gives `A1:minor` and
/// `D2:minor`. Operands such as the `2` of `C:major*2` are not words. The
/// studio's bank list reads these words too.
#[derive(Clone, Debug, PartialEq)]
pub struct MiniWord {
    pub text: String,
    /// The atom, extended over a tail written directly on it (`D:major`).
    pub(super) from: usize,
    pub(super) to: usize,
    /// A tail hung on a group the atom sits in (`<C D>:major`): where a
    /// fault every atom of the group shares is marked.
    tail: Option<(usize, usize)>,
    /// The first tail is a single atom (`bd:3`, `[bd hh]:3`), not a pattern
    /// (`bd:<0 3>`).
    pub written_index: bool,
    /// The word comes from a range such as `0 .. 3`.
    pub ranged: bool,
}

impl MiniWord {
    /// A text that is one word from its start to its end.
    pub(super) fn whole(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            from: 0,
            to: text.len(),
            tail: None,
            written_index: false,
            ranged: false,
        }
    }
}

#[derive(Clone)]
struct Tail {
    text: String,
    pub(super) from: usize,
    pub(super) to: usize,
    /// Written on the atom itself rather than on a group around it.
    direct: bool,
    /// The tail is a single atom (`:3`), not a pattern (`:<0 3>`).
    alone: bool,
}

/// Whether `ast` is one atom, or atoms joined by `:` and nothing else.
fn atom_chain(ast: &rustel_mini::Ast) -> bool {
    use rustel_mini::Ast;
    match ast {
        Ast::Atom { .. } => true,
        Ast::Tail { pat, element, .. } => atom_chain(pat) && matches!(**element, Ast::Atom { .. }),
        _ => false,
    }
}

/// The hint for `word`, whose sample number `n` no machine in `counted`
/// has: what each plays instead, wrapped as playback wraps it, and how many
/// samples it holds. `None` when some machine plays `n` itself.
pub(super) fn plays_instead(word: &str, n: f64, counted: &[(String, usize)]) -> Option<String> {
    let played = counted
        .iter()
        .map(|(name, variants)| (name, *variants, crate::samples::sound_index(n, *variants)))
        .collect::<Vec<_>>();
    if played.iter().any(|(_, _, index)| *index as f64 == n) {
        return None;
    }
    let plays = played
        .iter()
        .map(|(name, variants, index)| {
            let held = match variants {
                1 => format!("1 sample: {name}:0"),
                _ => format!("{variants} samples: {name}:0 … {name}:{}", variants - 1),
            };
            format!("{name}:{index} (\"{name}\" has {held})")
        })
        .collect::<Vec<_>>();
    Some(format!("{word} plays {}", plays.join(" or ")))
}

/// The `.bank(…)` that decides the machine of the pattern at `at` in
/// `code`: the last bank among [`scan::applied_links`], which says what
/// `head` is. A bank renames the sounds of the pattern it is chained on,
/// never a sibling's.
pub fn applied_bank(code: &str, at: usize, head: Option<usize>) -> Option<scan::Link> {
    scan::applied_links(code, at, head)
        .into_iter()
        .rev()
        .find(|link| {
            rustel_core::controls::canonical_control_name(&code[link.name.clone()]) == Some("bank")
        })
}

/// The call whose words `literal` holds: the enclosing call, or a method
/// chained on the string that reads its words as selectors into its own
/// arguments (`"<a b>".pick({…})`).
pub(super) fn literal_role<'a>(source: &'a str, literal: &Literal) -> Option<&'a str> {
    let chained = callee_after(source, literal.content.end.saturating_add(1));
    match chained {
        Some(method) if rebinds_words(method) => chained,
        _ => callee_before(source, literal.content.start.saturating_sub(1)).or(chained),
    }
}

/// A sound or impulse response named by a score.
#[derive(Clone, Debug, PartialEq)]
pub struct NamedSound {
    /// The name as written, without its index.
    pub name: String,
    /// The variant its `:` picks. Live impulses default to one.
    pub n: f64,
    /// The machines of the `.bank()` it plays through, in whose spelling
    /// (`{bank}_{name}`) the voice looks it up; empty for none.
    pub banks: Vec<String>,
}

impl NamedSound {
    /// Literal impulse responses on live lanes with a positive room send.
    /// Computed controls are resolved by the installed score's window.
    pub fn live_impulses(source: &str) -> Vec<Self> {
        if !source.contains("ir") || !source.contains("room") {
            return Vec::new();
        }
        crate::catch_score_panic(|| sample_words(source, SampleScan::LiveImpulses))
            .unwrap_or_default()
    }

    /// The names the voice looks the sound up by: one for each machine of
    /// its bank, else its own.
    pub fn spellings(&self) -> Vec<String> {
        if self.banks.is_empty() {
            return vec![self.name.clone()];
        }
        self.banks
            .iter()
            .map(|bank| rustel_voice::banked_name(bank, &self.name))
            .collect()
    }
}

/// The links applying to `literal` in `code`, computed once using a prebuilt
/// paren index so callers can inspect both banks and external outputs.
pub(super) fn literal_applied_links(
    code: &str,
    parens: &scan::ParenIndex,
    literal: &Literal,
) -> Vec<scan::Link> {
    let head = (!literal.open).then_some(literal.content.end);
    scan::applied_links_indexed(code, parens, literal.content.start, head)
}

/// Whether the pattern built by `links` sends its notes to an instrument
/// outside this engine's sounds. `.osc()`, `.oscport()` and `.superdirt()`
/// send `s` to SuperDirt verbatim, so `superzow` is the point of an
/// example, not a slip. A Csound
/// instrument reads `s` its own way (Meta reads `pad`, `bow`, `organ`), and
/// a `.vsti()` plays the note with the engine's own sound silent. Only the
/// links of the literal's own chain count, as for its bank: a sibling in a
/// `stack` keeps its own sounds. `code` has its comments blanked, so a
/// commented-out call exempts nothing.
pub(super) fn links_play_elsewhere(code: &str, links: &[scan::Link]) -> bool {
    links.iter().any(|link| {
        matches!(
            &code[link.name.clone()],
            "osc" | "oscport" | "superdirt" | "csound" | "csoundm" | "vsti" | "scsynth"
        )
    })
}

/// Whether a `voicing()` looks up the chord that `links` apply to. A chord
/// in a variable is looked up where the variable is. `rootNotes()` reads the
/// root alone, and a chord that no `voicing()` reads plays nothing.
pub(super) fn chord_is_voiced(code: &str, parens: &scan::ParenIndex, links: &[scan::Link]) -> bool {
    let voiced = |links: &[scan::Link]| {
        links
            .iter()
            .find_map(|link| match &code[link.name.clone()] {
                "voicing" => Some(true),
                "rootNotes" => Some(false),
                _ => None,
            })
    };
    voiced(links).unwrap_or_else(|| {
        let head = links.iter().map(|link| link.name.start).min();
        let Some(variable) = head.and_then(|head| assigned_name(code, head)) else {
            return false;
        };
        code.match_indices(variable).any(|(at, _)| {
            let before = code.as_bytes()[..at].last().copied();
            !before.is_some_and(|byte| byte == b'.' || scan::continues_name(byte))
                && scan::starts_with_word(code, at, variable)
                && voiced(&scan::applied_links_indexed(
                    code,
                    parens,
                    at,
                    Some(at + variable.len() - 1),
                )) == Some(true)
        })
    })
}

/// The name that takes the value at `at`, as `def` in `const def = '...'`.
pub(super) fn assigned_name(code: &str, at: usize) -> Option<&str> {
    let before = code[..at].trim_end().strip_suffix('=')?;
    if before.ends_with(['=', '!', '<', '>']) {
        return None;
    }
    let before = before.trim_end();
    Some(&before[scan::name_ending_at(before, before.len())]).filter(|name| !name.is_empty())
}

/// Whether each dictionary the text picks for its chords is a quoted name,
/// as in `.dict('lefthand')` and `{ dictionary: 'lefthand' }`. A dictionary
/// in a variable, or written as an object, can hold any chord. `code` is the
/// text with comments and strings blank.
pub(super) fn names_its_dictionaries(source: &str, code: &str) -> bool {
    ["dict", "dictionary"].iter().all(|word| {
        code.match_indices(word).all(|(at, _)| {
            let before = code.as_bytes()[..at].last().copied();
            if before.is_some_and(scan::continues_name) || !scan::starts_with_word(code, at, word) {
                return true;
            }
            let given = scan::space_after(code, at + word.len());
            matches!(code.as_bytes().get(given), Some(b'(' | b':'))
                && matches!(
                    source.as_bytes().get(scan::space_after(source, given + 1)),
                    Some(b'"' | b'\'' | b'`')
                )
        })
    })
}

/// Whether `name` is a function this engine does not define: a prebake's,
/// an import's or the score's own. Such a helper decides where a pattern
/// plays, so `ghost(s("supersquare"))` and `s("supersquare").ghost()` may
/// send it to SuperDirt through an `.osc()` this text does not show.
fn is_helper(name: &str, known: &HashSet<String>) -> bool {
    const KEYWORDS: &[&str] = &["if", "for", "while", "switch", "catch", "return", "await"];
    !known.contains(name)
        && !KEYWORDS.contains(&name)
        && !super::catalog::JAVASCRIPT_GLOBALS.contains(&name)
        && !super::catalog::JAVASCRIPT_METHODS.contains(&name)
        && !name.starts_with(|c: char| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// Whether a helper is one of `links`: see [`is_helper`].
pub(super) fn links_reach_a_helper(
    code: &str,
    links: &[scan::Link],
    known: &HashSet<String>,
) -> bool {
    links
        .iter()
        .any(|link| is_helper(&code[link.name.clone()], known))
}

/// The argument lists of the calls to helpers: see [`is_helper`]. One pass
/// over `code`, which has its comments and strings blanked.
pub(crate) fn helper_arguments(code: &str, known: &HashSet<String>) -> Vec<std::ops::Range<usize>> {
    let mut open = Vec::new();
    let mut helpers = Vec::new();
    for (index, byte) in code.bytes().enumerate() {
        match byte {
            b'(' => open.push((
                index,
                scan::name_before(code, index).is_some_and(|name| is_helper(&code[name], known)),
            )),
            b')' => {
                if let Some((from, true)) = open.pop() {
                    helpers.push(from..index);
                }
            }
            _ => {}
        }
    }
    helpers
}

/// Every sound word the live code names, in the order written. A comment,
/// a muted lane (a label starting or ending with `_`), a pattern whose notes
/// another instrument plays and a bank named by anything but a quoted string
/// name nothing here; nor do rests, numbers and the input `in`.
pub fn live_sound_names(source: &str) -> Vec<NamedSound> {
    sample_words(source, SampleScan::LiveSounds)
}

/// Every sample the code names, in the order written: the sounds, and the
/// impulse responses of `ir`, which no bank renames. A muted lane counts,
/// and so do the calls of a Mondo or a Tidal text. The rest is read as in
/// [`live_sound_names`].
pub fn named_samples(source: &str) -> Vec<NamedSound> {
    sample_words(&crate::sounds::with_calls(source), SampleScan::All)
}

enum SampleScan {
    LiveSounds,
    LiveImpulses,
    All,
}

fn positive_room(source: &str, links: &[scan::Link]) -> bool {
    let Some(room) = links
        .iter()
        .rev()
        .find(|link| &source[link.name.clone()] == "room")
    else {
        return false;
    };
    let Some(close) = room.close else {
        return false;
    };
    let argument = source[room.open + 1..close].trim();
    let positive = |value: &str| value.parse::<f64>().is_ok_and(|n| n.is_finite() && n > 0.0);
    if let Some(pattern) = crate::sounds::string_argument(argument) {
        return mini_words_of(&pattern).is_some_and(|words| {
            words
                .iter()
                .any(|word| positive(word.text.split(':').next().unwrap_or_default()))
        });
    }
    argument == "true" || positive(argument)
}

/// Each word of the code that names a sample, in the order written.
fn sample_words(source: &str, scan: SampleScan) -> Vec<NamedSound> {
    let code = code_only(source);
    let parens = scan::ParenIndex::new(&code);
    let lines = LineSpans::new(&code);
    let mut named = Vec::new();
    for literal in string_literals(source) {
        let impulse = match literal_role(source, &literal) {
            Some("s" | "sound") if !matches!(scan, SampleScan::LiveImpulses) => false,
            Some("ir" | "iresponse") if !matches!(scan, SampleScan::LiveSounds) => true,
            _ => continue,
        };
        let links = literal_applied_links(&code, &parens, &literal);
        if links_play_elsewhere(&code, &links)
            || (!matches!(scan, SampleScan::All)
                && in_muted_lane(&code, &parens, &lines, literal.content.start))
            || (matches!(scan, SampleScan::LiveImpulses)
                && (!positive_room(source, &links)
                    || !taken_as_written(source, &code, &literal, b')')))
        {
            continue;
        }
        let (banks, banked_opaquely) = if impulse {
            (Vec::new(), false)
        } else {
            banks_from_links(source, &code, &links)
        };
        let Some(words) = mini_words_of(&source[literal.content.clone()]) else {
            continue;
        };
        if banked_opaquely {
            continue;
        }
        for word in words {
            let mut parts = word.text.split(':');
            let head = parts.next().unwrap_or_default();
            if !is_plain_atom(&word.text) || head == "in" || head.parse::<f64>().is_ok() {
                continue;
            }
            let n = parts
                .next()
                .and_then(|index| index.parse::<f64>().ok())
                .filter(|n| n.is_finite())
                .unwrap_or(if matches!(scan, SampleScan::LiveImpulses) {
                    1.0
                } else {
                    0.0
                });
            named.push(NamedSound {
                name: head.to_owned(),
                n,
                banks: banks.clone(),
            });
        }
    }
    named
}

/// A plugin the live code of a score asks for with a `.vst("…")` or
/// `.vsti("…")` call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NamedPlugin {
    /// The name as written.
    pub name: String,
    /// The place of the name in the text, between its quotes.
    pub name_at: std::ops::Range<usize>,
    /// True for `.vsti()`.
    pub instrument: bool,
    /// The `preset` of the call, when a quoted string gives the name.
    pub preset: Option<String>,
    /// The place of the `preset` name in the text, between its quotes.
    pub preset_at: Option<std::ops::Range<usize>>,
    /// The place of each key of the object of the call, in the text.
    pub keys: Vec<std::ops::Range<usize>>,
    /// The place of each key of the `cc` map of that object, in the text.
    pub cc_keys: Vec<std::ops::Range<usize>>,
}

/// The place of each key in the object of a plugin call: `depth` and
/// `in gain` for `{ depth: 0.5, "in gain": 1 }`. `open` and `close` are the
/// brackets of the call, and `code` is the score with comments and strings
/// blank. A key with no colon and a key in square brackets give no place.
fn object_keys(
    code: &str,
    literals: &[Literal],
    open: usize,
    close: usize,
) -> Vec<std::ops::Range<usize>> {
    let Some(start) = code[open..close].find('{').map(|at| open + at) else {
        return Vec::new();
    };
    let end = scan::matching_pair(code, start, b'{', b'}').map_or(close, |end| end.min(close));
    // The brackets open inside the object before the byte at `at`.
    let depth_at = |at: usize| {
        code[start + 1..at]
            .bytes()
            .fold(0i32, |depth, byte| match byte {
                b'{' | b'(' | b'[' => depth + 1,
                b'}' | b')' | b']' => depth - 1,
                _ => depth,
            })
    };
    let colon_after = |at: usize| code[at.min(end)..end].trim_start().starts_with(':');
    let mut keys = Vec::new();
    for literal in literals {
        let content = &literal.content;
        if content.start > start
            && content.end < end
            && !literal.open
            && depth_at(content.start) == 0
            && colon_after(content.end + 1)
        {
            keys.push(content.clone());
        }
    }
    let bytes = code.as_bytes();
    let mut at = start + 1;
    while at < end {
        let from = at;
        while at < end && scan::continues_name(bytes[at]) {
            at += 1;
        }
        if at == from {
            at += 1;
            continue;
        }
        // A key follows the open bracket or a comma.
        let before = code[start..from].trim_end();
        if (before.ends_with('{') || before.ends_with(','))
            && depth_at(from) == 0
            && colon_after(at)
        {
            keys.push(from..at);
        }
    }
    keys.sort_by_key(|key| key.start);
    keys
}

/// Takes `cc` off the keys of a plugin call when its value is a map, whose
/// keys come back, or is code that can give one.
fn take_cc_keys(
    code: &str,
    literals: &[Literal],
    keys: &mut Vec<std::ops::Range<usize>>,
    source: &str,
    close: usize,
) -> Vec<std::ops::Range<usize>> {
    let Some(cc) = keys.iter().position(|key| &source[key.clone()] == "cc") else {
        return Vec::new();
    };
    let colon = keys[cc].end + code[keys[cc].end..close].find(':').unwrap_or(0);
    let value = scan::space_after(code, colon + 1).min(close);
    let text = literals
        .iter()
        .any(|text| (colon..value).contains(&text.content.start));
    match code.as_bytes().get(value) {
        // A text or a number sets a parameter with the name `cc`.
        _ if text => Vec::new(),
        Some(b'0'..=b'9' | b'.' | b'-') => Vec::new(),
        Some(b'{') => {
            keys.remove(cc);
            object_keys(code, literals, value, close)
        }
        _ => {
            keys.remove(cc);
            Vec::new()
        }
    }
}

/// Reports each key in the object of a plugin call that is no parameter of
/// the plugin. The check loads no plugin: a plugin not yet loaded is not
/// judged. The engine then drops the value of the wrong key, keeps the
/// plugin and gives a warning.
#[cfg(feature = "vst")]
pub(super) fn plugin_key_problems(source: &str, diagnostics: &mut Vec<Diagnostic>) {
    let Some(host) = crate::vst::started() else {
        return;
    };
    for call in live_plugins(source) {
        let Some(plugin) = host.loaded(&call.name) else {
            continue;
        };
        let keys = call.keys.iter();
        let keys = keys.map(|key| (key, std::borrow::Cow::from(&source[key.clone()])));
        // The engine takes `cc: { 1: 0.5 }` as `cc1: 0.5`.
        let controllers = call.cc_keys.iter().map(|key| {
            let word = &source[key.clone()];
            let number = word.parse::<u8>().is_ok_and(|number| number <= 127);
            (
                key,
                if number {
                    format!("cc{word}").into()
                } else {
                    word.into()
                },
            )
        });
        for (key, word) in keys.filter(|(_, word)| word != "preset").chain(controllers) {
            if plugin.param(&word).is_some() {
                continue;
            }
            let mut message = format!("{} has no parameter \"{word}\"", plugin.name());
            let known = plugin.params().iter().map(|param| param.key.as_str());
            if let Some(near) = closest(&word, known) {
                message.push_str(&format!(" - did you mean \"{near}\"?"));
            }
            diagnostics.push(Diagnostic {
                level: Level::Value,
                message,
                from: key.start,
                to: key.end,
            });
        }
    }
}

/// Reports the `preset` of a plugin call whose name no preset file of the
/// plugin has, the way the engine refuses the call. The check loads no
/// plugin and reads no folder: a plugin not yet loaded, and a list the
/// host is still reading, are not judged. A blank name is a place being
/// typed, not a wrong name.
#[cfg(feature = "vst")]
pub(super) fn plugin_preset_problems(source: &str, diagnostics: &mut Vec<Diagnostic>) {
    let Some(host) = crate::vst::started() else {
        return;
    };
    for call in live_plugins(source) {
        let (Some(preset), Some(at)) = (call.preset.as_deref(), call.preset_at.clone()) else {
            continue;
        };
        if preset.trim().is_empty() {
            continue;
        }
        let Some(plugin) = host.loaded(&call.name) else {
            continue;
        };
        let Some(known) = host.presets(plugin.name()) else {
            continue;
        };
        let wanted = crate::vst::canonical(preset);
        if known
            .iter()
            .any(|name| crate::vst::canonical(name) == wanted)
        {
            continue;
        }
        let mut message = format!("{} has no preset \"{preset}\"", plugin.name());
        if let Some(near) = closest(preset, known.iter().map(String::as_str)) {
            message.push_str(&format!(" - did you mean \"{near}\"?"));
        }
        diagnostics.push(Diagnostic {
            level: Level::Value,
            message,
            from: at.start,
            to: at.end,
        });
    }
}

/// Every plugin call of the live code, in the order written. A comment and
/// a muted lane ask for nothing here, as in [`live_sound_names`].
pub fn live_plugins(source: &str) -> Vec<NamedPlugin> {
    let calls = plugin_calls(source).into_iter().filter(|call| !call.muted);
    calls.map(|call| call.plugin).collect()
}

/// A plugin call of the code.
struct PluginCall {
    plugin: NamedPlugin,
    /// The lane of the call has a mute.
    muted: bool,
}

/// Each plugin call of the code, in the order written.
fn plugin_calls(source: &str) -> Vec<PluginCall> {
    let code = code_only(source);
    let parens = scan::ParenIndex::new(&code);
    let lines = LineSpans::new(&code);
    let literals = string_literals(source);
    let mut plugins = Vec::new();
    for literal in &literals {
        let at = literal.content.start;
        // The call is read from the code: a `vst(` in a comment on the
        // line before a text is no call.
        let instrument = match callee_before(&code, at.saturating_sub(1)) {
            Some("vst") => false,
            Some("vsti") => true,
            _ => continue,
        };
        let name = &source[literal.content.clone()];
        if name.trim().is_empty() || !taken_as_written(source, &code, literal, b')') {
            continue;
        }
        // A stage of `.FX()` plays no plugin, so the call asks for none.
        let in_stage =
            |open| scan::name_before(&code, open).is_some_and(|name| &code[name] == "FX");
        if parens.open_parens(at).any(in_stage) {
            continue;
        }
        // The call runs from its open bracket to its close bracket, or to
        // the end of a text still in the works.
        let open = scan::space_before(&code, at - 1) - 1;
        let close = parens.matching_paren(open).unwrap_or(code.len());
        // The key before a value's opening quote is a name or a text:
        // `preset:` or `"preset":`. The text is read from the source, as
        // the code has it blanked.
        let key_before = |text: &str, quote: usize| {
            text[..quote]
                .trim_end()
                .strip_suffix(':')
                .map(str::trim_end)
                .map(str::len)
        };
        let names_preset = |quote: usize| {
            key_before(&code, quote)
                .is_some_and(|end| &code[scan::name_ending_at(&code, end)] == "preset")
                || key_before(source, quote).is_some_and(|end| {
                    literals.iter().any(|word| {
                        word.content.end + 1 == end && &source[word.content.clone()] == "preset"
                    })
                })
        };
        let preset = literals.iter().find(|value| {
            (open..close).contains(&value.content.start)
                && names_preset(value.content.start - 1)
                && taken_as_written(source, &code, value, b'}')
        });
        let mut keys = object_keys(&code, &literals, open, close);
        let cc_keys = take_cc_keys(&code, &literals, &mut keys, source, close);
        let plugin = NamedPlugin {
            name: name.to_owned(),
            name_at: literal.content.clone(),
            instrument,
            preset: preset.map(|value| source[value.content.clone()].to_owned()),
            preset_at: preset.map(|value| value.content.clone()),
            keys,
            cc_keys,
        };
        plugins.push(PluginCall {
            plugin,
            muted: in_muted_lane(&code, &parens, &lines, at),
        });
    }
    plugins
}

/// Whether the code takes `literal` as it is written: no `${}` fills the
/// template, and a `,` or `closer` follows the text. A text the code builds,
/// as `"serum" + " 2"`, gives no name. A text still being typed counts as
/// written. `code` is the score with comments and strings blank.
fn taken_as_written(source: &str, code: &str, literal: &Literal, closer: u8) -> bool {
    let quote = source.as_bytes()[literal.content.start - 1];
    if quote == b'`' && source[literal.content.clone()].contains("${") {
        return false;
    }
    let next = code
        .as_bytes()
        .get(scan::space_after(code, literal.content.end + 1));
    literal.open || next.is_some_and(|byte| *byte == b',' || *byte == closer)
}

/// The enclosing lane's label, after any indent or alone on the line
/// above its statement. Inside a call, the lane is the outermost call's.
/// `code` is the score with comments and strings blank.
fn lane_label<'a>(
    code: &'a str,
    parens: &scan::ParenIndex,
    lines: &LineSpans,
    at: usize,
) -> Option<&'a str> {
    let at = parens.open_parens(at).last().unwrap_or(at);
    let statement = lines.statement_around(code, at).start;
    let statement = code[statement..at]
        .rfind(';')
        .map_or(statement, |offset| statement + offset + 1);
    let above = code[..statement].trim_end();
    let head = if above.ends_with(':') {
        above.rfind('\n').map_or(0, |line| line + 1)
    } else {
        statement
    };
    let label_at = code.len() - code[head..].trim_start().len();
    let label = &code[scan::name_starting_at(code, label_at)];
    let colon = code[label_at + label.len()..].trim_start();
    (colon.starts_with(':') && !colon.starts_with("::") && !label.is_empty()).then_some(label)
}

/// Whether the enclosing lane starts or ends with `_`, which mutes it.
fn in_muted_lane(code: &str, parens: &scan::ParenIndex, lines: &LineSpans, at: usize) -> bool {
    lane_label(code, parens, lines, at)
        .is_some_and(|label| label.starts_with('_') || label.ends_with('_'))
}

/// The machines of the bank applying to `links`, and whether that bank names
/// its machine by anything but a quoted string, which leaves the words to the
/// score. An empty `.bank()` names none.
pub(super) fn banks_from_links(
    source: &str,
    code: &str,
    links: &[scan::Link],
) -> (Vec<String>, bool) {
    let Some(bank) = links.iter().rev().find(|link| {
        rustel_core::controls::canonical_control_name(&code[link.name.clone()]) == Some("bank")
    }) else {
        return (Vec::new(), false);
    };
    match source
        .as_bytes()
        .get(scan::space_after(source, bank.open + 1))
    {
        Some(b'"' | b'\'') => (
            crate::sounds::string_argument(&source[bank.open + 1..])
                .map(|pattern| crate::sounds::bank_pattern_machines(&pattern))
                .unwrap_or_default(),
            false,
        ),
        Some(b')') => (Vec::new(), false),
        _ => (Vec::new(), true),
    }
}

/// Precomputed line byte ranges (excluding trailing `\n`) so repeated
/// [`statement_around`] lookups avoid re-splitting the entire source.
struct LineSpans {
    lines: Vec<(usize, usize)>,
}

impl LineSpans {
    fn new(source: &str) -> Self {
        let mut lines = Vec::new();
        let mut start = 0;
        for line in source.split_inclusive('\n') {
            lines.push((start, start + line.trim_end_matches('\n').len()));
            start += line.len();
        }
        Self { lines }
    }

    fn statement_around(&self, source: &str, at: usize) -> std::ops::Range<usize> {
        if self.lines.is_empty() {
            return 0..0;
        }
        let text = |index: usize| &source[self.lines[index].0..self.lines[index].1];
        let opens_below = |line: &str| {
            let line = line.trim_end();
            line.ends_with('(')
                || line.ends_with(',')
                || line.ends_with('.')
                || line.ends_with("=>")
        };
        let hangs_above = |line: &str| {
            let line = line.trim_start();
            line.starts_with('.') || line.starts_with(')') || line.starts_with(']')
        };
        let at = at.min(source.len());
        let idx = self.lines.partition_point(|&(_, to)| to < at);
        let mut first = if idx < self.lines.len() && at >= self.lines[idx].0 {
            idx
        } else {
            self.lines.len() - 1
        };
        let mut last = first;
        let written = |index: &usize| !text(*index).trim().is_empty();
        while let Some(above) = (0..first).rev().find(written)
            && (hangs_above(text(first)) || opens_below(text(above)))
        {
            first = above;
        }
        while let Some(below) = (last + 1..self.lines.len()).find(written)
            && (opens_below(text(last)) || hangs_above(text(below)))
        {
            last = below;
        }
        self.lines[first].0..self.lines[last].1
    }
}

/// The lines of the statement a position sits in: its own line, the lines
/// above that it continues (a chain broken after a `.`, a call left open on
/// `(` or `,`) and the lines below that continue it. A blank line, as a
/// comment's line is in [`code_only`] text, sits inside a statement without
/// ending it. Enough to find the `.osc()` a sound string is routed through
/// without parsing the score, and no further, so a route on another `$:`
/// line stays that line's.
pub fn statement_around(source: &str, at: usize) -> std::ops::Range<usize> {
    LineSpans::new(source).statement_around(source, at)
}

/// The words of a mini-notation string, each with its tails, or `None` when
/// the string does not parse.
pub fn mini_words_of(content: &str) -> Option<Vec<MiniWord>> {
    let ast = rustel_mini::parse(content).ok()?;
    let mut words = Vec::new();
    mini_words(content, &ast, &[], &mut words);
    Some(words)
}

/// Every word in `ast` with the tails in `tails` appended, innermost first.
/// Operands - a `*2`, the Euclid numbers, a polymeter's step count - are
/// not words the engine resolves by name and are not visited.
fn mini_words(src: &str, ast: &rustel_mini::Ast, tails: &[Tail], out: &mut Vec<MiniWord>) {
    use rustel_mini::Ast;
    match ast {
        Ast::Atom { span, .. } => {
            let from = span.start;
            // An atom's span carries the whitespace after it.
            let to = from + src[from..span.end].trim_end().len();
            let mut text = src[from..to].to_owned();
            let mut direct_to = to;
            let mut tail: Option<(usize, usize)> = None;
            for suffix in tails {
                text.push(':');
                text.push_str(&suffix.text);
                if suffix.direct && tail.is_none() {
                    direct_to = suffix.to;
                } else {
                    tail = Some((tail.map_or(suffix.from, |(start, _)| start), suffix.to));
                }
            }
            out.push(MiniWord {
                text,
                from,
                to: direct_to,
                tail,
                written_index: tails.first().is_some_and(|tail| tail.alone),
                ranged: false,
            });
        }
        Ast::Silence { .. } => {}
        Ast::Seq { items, .. } => {
            for step in items {
                mini_words(src, &step.ast, tails, out);
            }
        }
        Ast::Alt { lanes, .. } => {
            for step in lanes.iter().flat_map(|lane| lane.items.iter()) {
                mini_words(src, &step.ast, tails, out);
            }
        }
        Ast::Stack { items, .. }
        | Ast::Choose { items, .. }
        | Ast::Feet { items, .. }
        | Ast::Polymeter { items, .. } => {
            for item in items {
                mini_words(src, item, tails, out);
            }
        }
        Ast::Replicated { pat, .. }
        | Ast::Degrade { pat, .. }
        | Ast::Fast { pat, .. }
        | Ast::Slow { pat, .. }
        | Ast::Segment { pat, .. }
        | Ast::Euclid { pat, .. } => mini_words(src, pat, tails, out),
        Ast::Range { start, end, .. } => {
            let from = out.len();
            mini_words(src, start, tails, out);
            mini_words(src, end, tails, out);
            for word in &mut out[from..] {
                word.ranged = true;
            }
        }
        Ast::Tail { pat, element, .. } => {
            let mut hung = Vec::new();
            mini_words(src, element, &[], &mut hung);
            if hung.is_empty() {
                mini_words(src, pat, tails, out);
                return;
            }
            let alone = matches!(**element, Ast::Atom { .. });
            let direct = atom_chain(pat) && alone;
            for word in hung {
                let mut chain = vec![Tail {
                    text: word.text,
                    from: word.from,
                    to: word.to,
                    direct,
                    alone,
                }];
                chain.extend(tails.iter().cloned());
                mini_words(src, pat, &chain, out);
            }
        }
    }
}

/// Mark a shared group tail once when all its words fail, otherwise the
/// individual atom. Offsets stay in the original score, including Unicode.
pub(super) fn push_word_diagnostics(
    words: &[MiniWord],
    verdicts: &[Option<String>],
    offset: usize,
    diagnostics: &mut Vec<Diagnostic>,
) {
    if diagnostics.len() >= MAX_DIAGNOSTICS {
        return;
    }
    // A tail hung on a group fails for every atom in it: `<C D>:majorr`
    // is marked once, on the tail. An atom that fails on its own
    // (`<C H>:major`) is marked itself.
    let mut marked_tails: Vec<(usize, usize)> = Vec::new();
    for (index, message) in verdicts.iter().enumerate() {
        let Some(message) = message else {
            continue;
        };
        let word = &words[index];
        let (from, to) = match word.tail {
            Some(tail)
                if words
                    .iter()
                    .zip(verdicts)
                    .filter(|(other, _)| other.tail == Some(tail))
                    .all(|(_, verdict)| verdict.is_some()) =>
            {
                if marked_tails.contains(&tail) {
                    continue;
                }
                marked_tails.push(tail);
                tail
            }
            _ => (word.from, word.to),
        };
        diagnostics.push(Diagnostic {
            level: Level::Value,
            message: message.clone(),
            from: offset + from,
            to: offset + to,
        });
        if diagnostics.len() >= MAX_DIAGNOSTICS {
            break;
        }
    }
}

/// A mini-notation word the engine will resolve as written: no rests, no
/// operator characters the tokenizer let through.
pub(super) fn is_plain_atom(word: &str) -> bool {
    !word.is_empty()
        && word != "~"
        && word != "-"
        && word
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ':' | '#' | '_' | '-' | '.' | '^' | '+'))
}

/// Identifier directly tagging a template literal at `backtick` in `code`.
pub(super) fn template_tag_before(code: &str, backtick: usize) -> Option<&str> {
    let bytes = code.as_bytes();
    let mut end = backtick.min(bytes.len());
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
        start -= 1;
    }
    (start < end).then(|| &code[start..end])
}

/// The source offsets of every `m('…', offset)` call in transpiled output:
/// the opening quote of each string the transpiler treats as mini-notation.
pub(super) fn mini_string_offsets(transpiled: &str) -> Vec<usize> {
    let bytes = transpiled.as_bytes();
    let mut offsets = Vec::new();
    let mut index = 0;
    while let Some(found) = transpiled[index..].find("m('") {
        let call = index + found;
        // `room('0.5', 0)` holds `m('` too: only a call named `m` alone
        // is one the transpiler wrote.
        if call > 0 && (scan::is_name_byte(bytes[call - 1]) || bytes[call - 1] == b'.') {
            index = call + 3;
            continue;
        }
        let mut cursor = call + 3;
        while cursor < bytes.len() && bytes[cursor] != b'\'' {
            if bytes[cursor] == b'\\' {
                cursor += 1;
            }
            cursor += 1;
        }
        cursor += 1;
        let rest = &transpiled[cursor.min(transpiled.len())..];
        if let Some(rest) = rest.strip_prefix(", ") {
            let digits = rest
                .chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>();
            if let Ok(offset) = digits.parse::<usize>()
                && rest[digits.len()..].starts_with(')')
            {
                offsets.push(offset);
            }
        }
        index = cursor.min(transpiled.len());
    }
    offsets
}

pub(super) fn clamp_boundary(source: &str, offset: usize) -> usize {
    let mut at = offset.min(source.len());
    while at > 0 && !source.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// The character a syntax error at `offset` marks. An error at the end of
/// the text marks its last character, so the mark is never empty.
pub(super) fn character_at(source: &str, offset: usize) -> (usize, usize) {
    let from = clamp_boundary(source, offset.min(source.len().saturating_sub(1)));
    (from, next_boundary(source, from))
}

pub(super) fn next_boundary(source: &str, from: usize) -> usize {
    if from >= source.len() {
        return source.len();
    }
    let mut to = from + 1;
    while to < source.len() && !source.is_char_boundary(to) {
        to += 1;
    }
    to
}

pub(crate) struct Literal {
    /// The text between the quotes.
    pub(crate) content: std::ops::Range<usize>,
    /// Never closed: the string runs to the end of its line, or of the
    /// source - the one being typed.
    pub(super) open: bool,
}

/// Collect quoted strings for matching mini-notation diagnostics to source
/// locations. Using [`scan_blanked`] keeps quotes inside comments and
/// recognized regex literals from being mistaken for string boundaries.
pub(crate) fn string_literals(source: &str) -> Vec<Literal> {
    let mut literals = Vec::new();
    scan_blanked(source, |_, _, lexeme| {
        if let Lexeme::String(literal) = lexeme {
            literals.push(literal);
        }
    });
    literals
}

/// A `.midi()` option this engine has no use for, noted where it is
/// written: `latencyMs` shifts strudel.cc's MIDI to meet its audio, and
/// here MIDI is timed from the device clock, so the number does nothing.
pub(super) fn ignored_midi_options(
    code: &str,
    parens: &scan::ParenIndex,
    diagnostics: &mut Vec<Diagnostic>,
) {
    // A comment or a string is not a call, and every peer check here scans
    // the blanks-for-text version for exactly that reason: a lane commented
    // out while troubleshooting should not be noted for an option it no
    // longer uses. `code_only` blanks in place, so the offsets it answers
    // with are the source's own and the spans need no adjusting.
    let mut from = 0;
    while let Some(at) = code[from..].find(".midi(") {
        let open = from + at + ".midi".len();
        let Some(close) = parens.matching_paren(open) else {
            break;
        };
        if let Some(offset) = code[open..close].find("latencyMs") {
            if diagnostics.len() >= MAX_DIAGNOSTICS {
                return;
            }
            diagnostics.push(Diagnostic {
                level: Level::Note,
                message: "midi: latencyMs is ignored here; MIDI is timed from the device clock"
                    .into(),
                from: open + offset,
                to: open + offset + "latencyMs".len(),
            });
        }
        from = close;
    }
}
