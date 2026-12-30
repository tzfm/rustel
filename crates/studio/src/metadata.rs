//! Score metadata: the `@key value` fields of a score's leading comments,
//! the way Strudel songs carry their title and author. The fields are read
//! off the file when the panel lists it, never stored beside it: the file is
//! the one owner of what it says about itself.

use std::fs::File;
use std::io::Read;
use std::ops::Range;
use std::path::Path;

use rustel_transpiler::Language;

/// How much of a file the scan reads. Leading comments run to a few hundred
/// bytes; anything past this is code.
const HEAD_BYTES: u64 = 8 * 1024;

/// The `@key value` fields of one score, in file order. Repeated keys stay
/// repeated: a song may list several `@tag` lines.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScoreMeta {
    fields: Vec<(String, String)>,
}

impl ScoreMeta {
    /// The fields of a score's text in `language`, read from that language's
    /// comments.
    pub fn parse(text: &str, language: Language) -> Self {
        Self::parse_in(text, Comments::of(language))
    }

    fn parse_in(text: &str, comments: Comments) -> Self {
        let mut fields = Vec::new();
        for line in leading_comment_text(text, comments).lines() {
            let line = comment_line(line, comments);
            let Some(rest) = line.strip_prefix('@') else {
                continue;
            };
            let (key, value) = match rest.find(char::is_whitespace) {
                Some(at) => (&rest[..at], rest[at..].trim()),
                None => (rest, ""),
            };
            if !key.is_empty() {
                fields.push((key.to_string(), value.to_string()));
            }
        }
        Self { fields }
    }

    /// The fields of a score on disk, read off its head in the language of
    /// its extension. A file that cannot be read has no fields.
    pub fn read(path: &Path) -> Self {
        let mut bytes = Vec::new();
        let read = File::open(path)
            .and_then(|mut file| (&mut file).take(HEAD_BYTES).read_to_end(&mut bytes));
        match read {
            Ok(_) => Self::parse(
                &String::from_utf8_lossy(&bytes),
                crate::scenes::scene_language(path).unwrap_or_default(),
            ),
            Err(_) => Self::default(),
        }
    }

    /// Every field, key and value, in file order.
    pub fn fields(&self) -> &[(String, String)] {
        &self.fields
    }

    /// The value of the first field with this key, lowercased or as written.
    pub fn first(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(field, _)| field == key)
            .map(|(_, value)| value.as_str())
    }
}

/// The language a score's `@lang` field names. The field is read in any
/// language's comments, so a score can name the language it moves to.
pub fn declared_language(text: &str) -> Option<Language> {
    ScoreMeta::parse_in(text, Comments::ANY)
        .first("lang")?
        .parse()
        .ok()
}

/// The edit that brings a score's `@lang` field in line with `language`:
/// the byte range to replace and its new text. The value is rewritten, and a
/// line comment takes the language's own marker. A field the language cannot
/// hold, such as any field in Mini or one in a block comment outside
/// Strudel, loses its line. `None` when there is no field or it matches.
pub fn lang_field_edit(text: &str, language: Language) -> Option<(Range<usize>, String)> {
    let span = field_span(text, "lang", Comments::ANY)?;
    let comments = Comments::of(language);
    let name = language.extension();
    // A field with no value has no space after its name to write one at.
    let space = if text[..span.value.start].ends_with(char::is_whitespace) {
        ""
    } else {
        " "
    };
    let (range, replacement) = match (span.marker, comments.lines.first()) {
        (Some(marker), Some(own)) => (
            marker.start..span.value.end,
            format!("{own}{}{space}{name}", &text[marker.end..span.value.start]),
        ),
        (None, _) if comments.blocks => (span.value, format!("{space}{name}")),
        _ => (span.line, String::new()),
    };
    (text[range.clone()] != replacement).then_some((range, replacement))
}

/// The comments a score's fields may sit in.
#[derive(Clone, Copy)]
struct Comments {
    /// The markers that open a comment to the end of its line.
    lines: &'static [&'static str],
    /// Whether `/* */` blocks are comments.
    blocks: bool,
}

impl Comments {
    /// Every language's comments together.
    const ANY: Self = Self {
        lines: &["//", "--"],
        blocks: true,
    };

    fn of(language: Language) -> Self {
        let (lines, blocks): (&'static [&'static str], bool) = match language {
            Language::Strudel | Language::KabelSalat => (&["//"], true),
            Language::Mondo => (&["//"], false),
            Language::Tidal => (&["--"], false),
            Language::Mini => (&[], false),
            #[cfg(feature = "supercollider")]
            Language::SuperCollider => (&["//"], true),
        };
        Self { lines, blocks }
    }

    /// The line comment marker that `text` starts with.
    fn line_marker(self, text: &str) -> Option<&'static str> {
        self.lines
            .iter()
            .copied()
            .find(|marker| text.starts_with(marker))
    }
}

/// What opens a line comment in `language`, which the editor puts in front
/// of a line to comment it. Mini-notation has none.
pub(crate) fn line_comment(language: Language) -> Option<&'static str> {
    Comments::of(language).lines.first().copied()
}

/// Where the first field with this key sits in a score's text: the bytes of
/// its whole line, newline included, of its line comment marker, if it is
/// in one, and of its value.
fn field_span(text: &str, key: &str, comments: Comments) -> Option<FieldSpan> {
    let head = leading_comment_text(text, comments);
    let mut start = 0;
    for line in head.split_inclusive('\n') {
        let end = start + line.len();
        let field = comment_line(line, comments);
        if let Some(rest) = field
            .strip_prefix('@')
            .and_then(|rest| rest.strip_prefix(key))
            && rest.chars().next().is_none_or(char::is_whitespace)
        {
            let value = rest.trim();
            let at = start + (field.as_ptr() as usize - line.as_ptr() as usize) + 1 + key.len();
            let value_start = at + (rest.len() - rest.trim_start().len());
            let indent = line.len() - line.trim_start().len();
            let marker = comments
                .line_marker(line.trim_start())
                .map(|marker| start + indent..start + indent + marker.len());
            return Some(FieldSpan {
                line: start..end,
                marker,
                value: value_start..value_start + value.len(),
            });
        }
        start = end;
    }
    None
}

/// The bytes of one field in a score's text: see [`field_span`].
#[derive(Clone, Debug, Eq, PartialEq)]
struct FieldSpan {
    line: Range<usize>,
    marker: Option<Range<usize>>,
    value: Range<usize>,
}

/// The leading run of the text that is comments: blank lines may sit between
/// them, and the first line that is neither ends the run. When the text ends
/// inside a comment - a last line with no newline, or a block the head cut
/// short - the whole text is the run.
fn leading_comment_text(text: &str, comments: Comments) -> &str {
    let mut end = 0;
    loop {
        let rest = text[end..].trim_start();
        let start = text.len() - rest.len();
        if let Some(marker) = comments.line_marker(rest) {
            match rest[marker.len()..].find('\n') {
                Some(nl) => end = start + marker.len() + nl + 1,
                None => return text,
            }
        } else if let Some(stripped) = rest.strip_prefix("/*")
            && comments.blocks
        {
            match stripped.find("*/") {
                Some(close) => end = start + close + 4,
                None => return text,
            }
        } else {
            return &text[..end];
        }
    }
}

/// One line of a comment with its markers taken off, ready for a field.
fn comment_line(line: &str, comments: Comments) -> &str {
    let line = line.trim();
    if let Some(marker) = comments.line_marker(line) {
        return line[marker.len()..].trim();
    }
    let line = line.strip_prefix("/*").unwrap_or(line);
    let line = line.strip_prefix('*').unwrap_or(line);
    line.strip_suffix("*/").unwrap_or(line).trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each language reads its fields from its own comments.
    #[test]
    fn fields_are_read_from_the_languages_own_comments() {
        let title = |text, language| {
            ScoreMeta::parse(text, language)
                .first("title")
                .map(str::to_owned)
        };
        let tidal = "-- @title night\nd1 $ s \"bd\"\n";
        assert_eq!(title(tidal, Language::Tidal).as_deref(), Some("night"));
        assert_eq!(title(tidal, Language::Strudel), None);
        let block = "/* @title night */\ns [bd]\n";
        assert_eq!(title(block, Language::Strudel).as_deref(), Some("night"));
        assert_eq!(title(block, Language::Mondo), None);
    }

    /// `@lang` is read in any language's comments, and rewritten in the
    /// comment of the language it is brought in line with.
    #[test]
    fn the_lang_field_is_read_in_any_comment_and_rewritten_in_its_own() {
        assert_eq!(
            declared_language("-- @lang tidal\n$: s(\"bd\")\n"),
            Some(Language::Tidal)
        );
        assert_eq!(declared_language("$: s(\"bd\") // @lang mondo"), None);
        let edit = |text: &str, language| {
            let (range, replacement) = lang_field_edit(text, language)?;
            let mut text = text.to_owned();
            text.replace_range(range, &replacement);
            Some(text)
        };
        let mondo = "// @language x\n  // @lang mondo\ns [bd]\n";
        assert_eq!(
            edit(mondo, Language::Tidal).as_deref(),
            Some("// @language x\n  -- @lang tidal\ns [bd]\n")
        );
        assert_eq!(edit(mondo, Language::Mondo), None);
        assert_eq!(
            edit("// @lang\ns [bd]\n", Language::Mondo).as_deref(),
            Some("// @lang mondo\ns [bd]\n")
        );
        assert_eq!(
            edit("/*\n  @lang mondo\n*/\n", Language::Strudel).as_deref(),
            Some("/*\n  @lang strudel\n*/\n")
        );
    }

    #[test]
    fn block_header_reads_its_fields_in_order() {
        let score = "\
/*
  @title distortedguitar
  @by froos
  @origin KabelSalat examples
  @duration 8
  SPDX-License-Identifier: AGPL-3.0-or-later
*/
saw(55).out();
";
        let meta = ScoreMeta::parse(score, Language::Strudel);
        assert_eq!(
            meta.fields(),
            &[
                ("title".to_string(), "distortedguitar".to_string()),
                ("by".to_string(), "froos".to_string()),
                ("origin".to_string(), "KabelSalat examples".to_string()),
                ("duration".to_string(), "8".to_string()),
            ]
        );
        assert_eq!(meta.first("title"), Some("distortedguitar"));
        assert_eq!(meta.first("by"), Some("froos"));
        assert_eq!(meta.first("license"), None);
    }

    #[test]
    fn line_comments_and_blanks_between_them_stay_in_the_run() {
        let score = "\
// @title night drive

// @tag drums, bass
// @by someone
$: s(\"bd sd\")
";
        let meta = ScoreMeta::parse(score, Language::Strudel);
        assert_eq!(meta.first("title"), Some("night drive"));
        assert_eq!(meta.first("tag"), Some("drums, bass"));
        assert_eq!(meta.first("by"), Some("someone"));
    }

    #[test]
    fn code_first_leaves_no_fields() {
        let meta = ScoreMeta::parse("$: s(\"bd\") // @tag hidden\n", Language::Strudel);
        assert!(meta.fields().is_empty());
    }

    #[test]
    fn one_line_block_and_starred_lines_work() {
        let score = "\
/**
 * @title starred
 */
$: s(\"bd\")
";
        let meta = ScoreMeta::parse(score, Language::Strudel);
        assert_eq!(meta.first("title"), Some("starred"));
        let one_line = ScoreMeta::parse("/* @title single */\n$: s(\"bd\")\n", Language::Strudel);
        assert_eq!(one_line.first("title"), Some("single"));
    }

    #[test]
    fn a_run_that_reaches_the_end_keeps_its_earlier_fields() {
        // The last line comment has no newline after it.
        let meta = ScoreMeta::parse("// @title night drive\n// @by me", Language::Strudel);
        assert_eq!(meta.first("title"), Some("night drive"));
        assert_eq!(meta.first("by"), Some("me"));
        // The head is cut inside a block that follows a line comment.
        let meta = ScoreMeta::parse("// @title cut\n/*\n@by mid-way thro", Language::Strudel);
        assert_eq!(meta.first("title"), Some("cut"));
        assert_eq!(meta.first("by"), Some("mid-way thro"));
    }

    #[test]
    fn bare_markers_and_empty_keys_give_no_fields() {
        let meta = ScoreMeta::parse(
            "//\n// @\n// @  spaced\n/* */\n$: s(\"bd\")\n",
            Language::Strudel,
        );
        assert!(meta.fields().is_empty());
    }

    #[test]
    fn repeated_keys_stay_repeated() {
        let meta = ScoreMeta::parse(
            "// @tag drums\n// @tag bass\n$: s(\"bd\")\n",
            Language::Strudel,
        );
        assert_eq!(
            meta.fields(),
            &[
                ("tag".to_string(), "drums".to_string()),
                ("tag".to_string(), "bass".to_string()),
            ]
        );
    }

    #[test]
    fn read_takes_the_fields_off_disk() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("song.strudel");
        std::fs::write(
            &path,
            "/*\n@title on disk\n@by the author\n*/\n$: s(\"bd\")\n",
        )
        .unwrap();
        let meta = ScoreMeta::read(&path);
        assert_eq!(meta.first("title"), Some("on disk"));
        assert_eq!(meta.first("by"), Some("the author"));
    }

    #[test]
    fn a_missing_file_has_no_fields() {
        let meta = ScoreMeta::read(Path::new("/no/such/score.strudel"));
        assert!(meta.fields().is_empty());
    }
}
