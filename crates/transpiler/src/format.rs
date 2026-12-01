//! Strudel-aware score formatter.
//!
//! Formats Strudel and JavaScript score sources while preserving every
//! semantic detail that matters to Rustel:
//! - String quote delimiters (`"..."` mini-notation vs `'...'` plain strings
//!   vs `` `...` `` templates) are emitted verbatim from the input source.
//! - Numeric, BigInt, and RegExp literals keep their exact source spelling.
//! - Multi-line template literals without interpolations keep their exact
//!   layout so aligned mini-notation blocks are untouched.
//! - All comments (metadata headers, `// mini-off`/`// mini-on`, inline
//!   notes, and commented-out chain links) are preserved in order.
//! - Scores with syntax errors are refused without modifying the input.
//! - The result is compared with the input before it is returned. See
//!   [`check_meaning`].

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    Argument, ArrayExpression, ArrayExpressionElement, ArrayPattern, ArrowFunctionBody,
    ArrowFunctionExpression, AssignmentExpression, AssignmentPattern, AssignmentTarget,
    AssignmentTargetMaybeDefault, AssignmentTargetProperty, AssignmentTargetRest, BinaryExpression,
    BinaryOperator, BindingPattern, BindingProperty, BindingRestElement, BlockStatement,
    BreakStatement, CallExpression, CatchClause, CatchParameter, ChainElement, Comment,
    ComputedMemberExpression, ConditionalExpression, ContinueStatement, Directive,
    DoWhileStatement, ExportAllDeclaration, ExportDeclaration, ExportDefaultDeclaration,
    ExportDefaultDeclarationKind, ExportFromDeclaration, ExportNamedDeclaration, Expression,
    ForInStatement, ForOfStatement, ForStatement, ForStatementInit, ForStatementLeft,
    FormalParameters, Function, IfStatement, ImportDeclaration, ImportDeclarationSpecifier,
    LabeledStatement, LogicalExpression, ModuleExportName, NewExpression, ObjectExpression,
    ObjectPattern, ObjectProperty, ObjectPropertyKind, ParenthesizedExpression, Program,
    PropertyKey, PropertyKind, ReturnStatement, SequenceExpression, SimpleAssignmentTarget,
    Statement, StaticMemberExpression, SwitchCase, SwitchStatement, TaggedTemplateExpression,
    TemplateLiteral, TryStatement, UnaryExpression, UnaryOperator, UpdateExpression,
    VariableDeclaration, VariableDeclarator, WhileStatement, YieldExpression,
};
use oxc_ast_visit::{VisitMut, walk_mut};
use oxc_parser::{Kind, ParseOptions, Parser, ParserReturn, Token, config::TokensParserConfig};
use oxc_span::{ContentEq, GetSpan, SourceType, Span};

use crate::{
    ParseDiagnostic, RegexLiteralRanges, comment_end_at, has_code_slash, label_has_code,
    scan_statements, skip_trivia, split_trailing_trivia,
};

/// Minimum and maximum clamped indentation width in spaces.
pub const MIN_INDENT_WIDTH: usize = 1;
pub const MAX_INDENT_WIDTH: usize = 8;

/// Minimum and maximum clamped target line width in columns.
pub const MIN_LINE_WIDTH: usize = 40;
pub const MAX_LINE_WIDTH: usize = 200;

/// Default indentation width in spaces.
pub const DEFAULT_INDENT_WIDTH: usize = 2;
/// Default target line width in columns.
pub const DEFAULT_LINE_WIDTH: usize = 80;

/// How chained `.method()` calls are wrapped.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ChainStyle {
    /// Keep short chains on one line; break one `.method()` per line once
    /// the chain exceeds `line_width` or contains comments.
    #[default]
    Auto,
    /// Always break fluent `.method()` chains onto one line per method so
    /// individual controls are easy to comment out.
    Multiline,
    /// Pack chained `.method()` calls onto as few lines as `line_width` allows.
    Compact,
}

impl ChainStyle {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Multiline, Self::Compact];

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "multiline" | "multi-line" | "expanded" => Some(Self::Multiline),
            "compact" | "inline" => Some(Self::Compact),
            _ => None,
        }
    }

    pub const fn key(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Multiline => "multiline",
            Self::Compact => "compact",
        }
    }
}

/// Blank-line policy between top-level lanes (`$:`, `_$:`, `name:`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LaneSpacing {
    /// Place one blank line between top-level lanes.
    #[default]
    One,
    /// Keep top-level lanes directly adjacent with no blank lines.
    None,
    /// Keep whether two adjacent top-level lanes had a blank line (0 or 1).
    Keep,
}

impl LaneSpacing {
    pub const ALL: [Self; 3] = [Self::One, Self::None, Self::Keep];

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "one" | "1" | "on" | "always" => Some(Self::One),
            "none" | "0" | "off" | "tight" => Some(Self::None),
            "keep" | "preserve" => Some(Self::Keep),
            _ => None,
        }
    }

    pub const fn key(self) -> &'static str {
        match self {
            Self::One => "one",
            Self::None => "none",
            Self::Keep => "keep",
        }
    }
}

/// Trailing-comma policy for multiline calls, arrays, and objects.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TrailingCommas {
    /// Emit a trailing comma whenever a call, array, or object breaks across lines.
    #[default]
    Multiline,
    /// Never emit trailing commas.
    None,
}

impl TrailingCommas {
    pub const ALL: [Self; 2] = [Self::Multiline, Self::None];

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "multiline" | "all" | "es5" | "on" => Some(Self::Multiline),
            "none" | "off" => Some(Self::None),
            _ => None,
        }
    }

    pub const fn key(self) -> &'static str {
        match self {
            Self::Multiline => "multiline",
            Self::None => "none",
        }
    }
}

/// Configurable score formatting rules.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FormatOptions {
    pub indent_width: usize,
    pub use_tabs: bool,
    pub line_width: usize,
    pub chain_style: ChainStyle,
    pub blank_lines_between_lanes: LaneSpacing,
    pub trailing_commas: TrailingCommas,
    pub semicolons: bool,
}

impl Default for FormatOptions {
    fn default() -> Self {
        Self {
            indent_width: DEFAULT_INDENT_WIDTH,
            use_tabs: false,
            line_width: DEFAULT_LINE_WIDTH,
            chain_style: ChainStyle::Auto,
            blank_lines_between_lanes: LaneSpacing::One,
            trailing_commas: TrailingCommas::Multiline,
            semicolons: false,
        }
    }
}

impl FormatOptions {
    /// Return a copy with numeric bounds clamped into safe ranges.
    pub fn normalized(self) -> Self {
        Self {
            indent_width: self.indent_width.clamp(MIN_INDENT_WIDTH, MAX_INDENT_WIDTH),
            line_width: self.line_width.clamp(MIN_LINE_WIDTH, MAX_LINE_WIDTH),
            ..self
        }
    }

    /// One indentation step as emitted text.
    pub fn indent_unit(self) -> String {
        let opts = self.normalized();
        if opts.use_tabs {
            "\t".to_owned()
        } else {
            " ".repeat(opts.indent_width)
        }
    }
}

/// A ready-to-apply source edit produced by [`format_selection`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormatEdit {
    /// Exact UTF-8 byte range in the input source to replace.
    pub range: std::ops::Range<usize>,
    /// Formatted replacement text for `range`.
    pub replacement: String,
}

/// Format the score statement root(s) covering `selection` (or the caret's line
/// when `selection` is empty).
///
/// - When `selection` spans the entire non-empty document, formats the whole score.
/// - Otherwise expands `selection` best-effort to the enclosing top-level
///   statement/lane root(s) so untouched lanes elsewhere in the score stay
///   unchanged.
/// - Returns an error when the score has a syntax error anywhere: the edited
///   score could not be compared with the original.
/// - Returns `Ok(None)` when the selected line holds no formattable code.
pub fn format_selection(
    source: &str,
    selection: std::ops::Range<usize>,
    options: &FormatOptions,
) -> Result<Option<FormatEdit>, ParseDiagnostic> {
    crate::check_nesting(source)?;
    if source.trim().is_empty() {
        return Ok(None);
    }
    let options = options.normalized();
    let (sel_start, sel_end) = clamp_range(source, selection);

    // Selecting the entire document (e.g. Select All) formats the whole file.
    if sel_start == 0 && sel_end == source.len() {
        let formatted = format_score(source, &options)?;
        return Ok(Some(FormatEdit {
            range: 0..source.len(),
            replacement: formatted,
        }));
    }

    crate::on_parse_stack(source, move |source| {
        format_selection_here(source, sel_start..sel_end, options)
    })
    .ok_or_else(|| ParseDiagnostic {
        message: "the score could not be formatted".to_owned(),
        offset: None,
    })?
}

fn format_selection_here(
    source: &str,
    selection: std::ops::Range<usize>,
    options: FormatOptions,
) -> Result<Option<FormatEdit>, ParseDiagnostic> {
    let regexes_are_present = has_code_slash(source);
    let roots = top_level_roots(source)?;
    let (line_start, line_end) = selected_line_bounds(source, selection.clone());

    // Find top-level code statement root(s) overlapped by the selection (or the
    // caret's line when there is no selection).
    let touched: Vec<(usize, usize)> = if selection.start < selection.end {
        roots
            .into_iter()
            .filter(|&(start, end)| selection.start < end && start < selection.end)
            .collect()
    } else {
        let caret = selection.start;
        roots
            .into_iter()
            .filter(|&(start, end)| {
                (start <= caret && caret <= end) || (line_start < end && start < line_end)
            })
            .collect()
    };

    if touched.is_empty() {
        return Ok(None);
    }

    let first_start = touched[0].0;
    let last_end = touched[touched.len() - 1].1;
    // Include leading horizontal whitespace on the root's starting line so
    // stray indentation before a top-level statement is cleaned up too.
    let root_line_start = source[..first_start].rfind('\n').map_or(0, |at| at + 1);
    let range_start = if source[root_line_start..first_start]
        .bytes()
        .all(|b| b == b' ' || b == b'\t')
    {
        root_line_start
    } else {
        first_start
    };
    // Extend across trailing horizontal whitespace and same-line comments on
    // the last root's line when no other code follows on that line.
    let mut range_end = last_end;
    let tail_line_end = source[last_end..]
        .find('\n')
        .map_or(source.len(), |at| last_end + at);
    let tail_line_end = if tail_line_end > last_end && source.as_bytes()[tail_line_end - 1] == b'\r'
    {
        tail_line_end - 1
    } else {
        tail_line_end
    };
    let tail = &source[last_end..tail_line_end];
    if !tail.is_empty()
        && !has_unclosed_block_comment(tail)
        && split_trailing_trivia(tail, regexes_are_present)
            .0
            .trim()
            .is_empty()
    {
        range_end = tail_line_end;
    }

    let root_slice = &source[range_start..range_end];

    let keep_last_semicolon =
        source[..last_end].ends_with(';') && needs_semicolon_before_rest(source, last_end);
    let mut formatted = format_text(root_slice, options, keep_last_semicolon)?;
    // The formatted text ends with a `\n`, while `range_end` sits before the
    // line's existing newline (or at EOF).
    if formatted.ends_with('\n') && !root_slice.ends_with('\n') {
        formatted.pop();
    }
    let mut edited = String::with_capacity(source.len() + formatted.len());
    edited.push_str(&source[..range_start]);
    edited.push_str(&formatted);
    edited.push_str(&source[range_end..]);
    check_meaning(source, &edited)?;
    Ok(Some(FormatEdit {
        range: range_start..range_end,
        replacement: formatted,
    }))
}

fn top_level_roots(source: &str) -> Result<Vec<(usize, usize)>, ParseDiagnostic> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, SourceType::mjs()).parse();
    refuse_syntax_errors(&parsed)?;
    Ok(parsed
        .program
        .body
        .iter()
        .filter(|stmt| !matches!(stmt, Statement::EmptyStatement(_)))
        .map(|stmt| {
            let span = stmt.span();
            (span.start as usize, span.end as usize)
        })
        .collect())
}

/// Whether the code after `end` would join the statement that ends there if
/// that statement lost its semicolon.
pub(crate) fn needs_semicolon_before_rest(source: &str, end: usize) -> bool {
    let next = skip_trivia(source.as_bytes(), end);
    match source.as_bytes().get(next) {
        None => false,
        Some(b'(' | b'[' | b'`' | b'+' | b'-' | b'/') => true,
        Some(_) => !source[end..next].contains('\n'),
    }
}

fn has_unclosed_block_comment(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index + 1 < bytes.len() {
        if bytes[index] == b'/' && bytes[index + 1] == b'/' {
            return false;
        }
        if bytes[index] == b'/' && bytes[index + 1] == b'*' {
            index += 2;
            let mut closed = false;
            while index + 1 < bytes.len() {
                if bytes[index] == b'*' && bytes[index + 1] == b'/' {
                    index += 2;
                    closed = true;
                    break;
                }
                index += 1;
            }
            if !closed {
                return true;
            }
            continue;
        }
        index += 1;
    }
    false
}

fn clamp_range(source: &str, range: std::ops::Range<usize>) -> (usize, usize) {
    let mut start = range.start.min(source.len());
    let mut end = range.end.min(source.len());
    if start > end {
        std::mem::swap(&mut start, &mut end);
    }
    while start > 0 && !source.is_char_boundary(start) {
        start -= 1;
    }
    while end < source.len() && !source.is_char_boundary(end) {
        end += 1;
    }
    (start, end)
}

fn selected_line_bounds(source: &str, selection: std::ops::Range<usize>) -> (usize, usize) {
    let start = source[..selection.start].rfind('\n').map_or(0, |at| at + 1);
    let end_anchor = if selection.end > selection.start
        && source.as_bytes().get(selection.end - 1) == Some(&b'\n')
    {
        selection.end - 1
    } else {
        selection.end
    };
    let end = source[end_anchor..]
        .find('\n')
        .map_or(source.len(), |at| end_anchor + at);
    (start, end)
}

/// Format a Rustel/Strudel score according to `options`.
///
/// Returns `Err(ParseDiagnostic)` if the input does not parse cleanly or
/// exceeds the nesting guard; callers should leave the buffer untouched on
/// error.
pub fn format_score(source: &str, options: &FormatOptions) -> Result<String, ParseDiagnostic> {
    crate::check_nesting(source)?;
    if source.trim().is_empty() {
        return Ok(String::new());
    }
    let options = options.normalized();
    crate::on_parse_stack(source, move |source| {
        let formatted = format_text(source, options, false)?;
        check_meaning(source, &formatted)?;
        Ok(formatted)
    })
    .ok_or_else(|| ParseDiagnostic {
        message: "the score could not be formatted".to_owned(),
        offset: None,
    })?
}

/// Format `source`, which is a whole score or whole statements of one.
/// `keep_last_semicolon` is for statements that the rest of the score would
/// join. The result is not compared with `source`: see [`check_meaning`].
fn format_text(
    source: &str,
    options: FormatOptions,
    keep_last_semicolon: bool,
) -> Result<String, ParseDiagnostic> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, SourceType::mjs())
        .with_options(ParseOptions {
            preserve_parens: true,
            ..ParseOptions::default()
        })
        .parse();
    refuse_syntax_errors(&parsed)?;

    let mut formatter = Formatter::new(source, &parsed.program, options);
    formatter.keep_last_semicolon = keep_last_semicolon;
    let doc = formatter.format_program(&parsed.program);
    let mut rendered = render_doc(&doc, options);
    while rendered.ends_with('\n') {
        rendered.pop();
    }
    if !rendered.is_empty() {
        rendered.push('\n');
    }
    Ok(rendered)
}

fn refuse_syntax_errors(parsed: &ParserReturn<'_>) -> Result<(), ParseDiagnostic> {
    if let Some(error) = parsed.diagnostics.first() {
        return Err(ParseDiagnostic {
            message: error.message.to_string(),
            offset: error
                .labels
                .iter()
                .find(|label| label.primary())
                .or_else(|| error.labels.first())
                .map(|label| label.offset() as usize),
        });
    }
    if parsed.panicked {
        return Err(ParseDiagnostic {
            message: "the score does not parse".to_owned(),
            offset: None,
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Meaning check
// ---------------------------------------------------------------------------

/// Refuse a formatted score that does not mean what `source` means.
///
/// Equal syntax trees are not enough, because some of the score's meaning is
/// in its text. These must also be equal:
/// - the spelling of each literal, where the quote selects mini-notation, and
///   whether a `mini-off` comment covers it
/// - the text and the order of the comments
/// - the code that the lane scan gives each label
///
/// The two scores are parsed once each and walked in order, so the cost grows
/// with the size of the score.
fn check_meaning(source: &str, formatted: &str) -> Result<(), ParseDiagnostic> {
    let allocator = Allocator::default();
    let mut before = parse_for_check(&allocator, source);
    let mut after = parse_for_check(&allocator, formatted);
    refuse_syntax_errors(&before)?;
    let same = refuse_syntax_errors(&after).is_ok()
        && literals(source, &before) == literals(formatted, &after)
        && comment_texts(source, &before) == comment_texts(formatted, &after)
        && lane_token_counts(source, &before.tokens) == lane_token_counts(formatted, &after.tokens)
        && {
            DropEmptyStatements.visit_program(&mut before.program);
            DropEmptyStatements.visit_program(&mut after.program);
            before.program.content_eq(&after.program)
        };
    if same {
        Ok(())
    } else {
        Err(ParseDiagnostic {
            message: "formatting would change what the score means".to_owned(),
            offset: None,
        })
    }
}

/// Parentheses are left out of the tree. The formatter may drop the ones
/// around a lone arrow parameter, and the tree holds the meaning of the rest.
fn parse_for_check<'a>(allocator: &'a Allocator, source: &'a str) -> ParserReturn<'a> {
    Parser::new(allocator, source, SourceType::mjs())
        .with_options(ParseOptions {
            preserve_parens: false,
            ..ParseOptions::default()
        })
        .with_config(TokensParserConfig)
        .parse()
}

/// Drops the empty statements of each statement list. One that is the body
/// of an `if`, a loop or a label stays.
struct DropEmptyStatements;

impl<'a> VisitMut<'a> for DropEmptyStatements {
    fn visit_statements(&mut self, statements: &mut oxc_allocator::Vec<'a, Statement<'a>>) {
        statements.retain(|stmt| !matches!(stmt, Statement::EmptyStatement(_)));
        walk_mut::walk_statements(self, statements);
    }
}

/// The text of each literal, with whether mini-notation is on there. It is
/// never on in single quotes.
fn literals<'a>(source: &'a str, parsed: &ParserReturn<'_>) -> Vec<(&'a str, bool)> {
    let mut comments = parsed.program.comments.iter().peekable();
    let mut mini = true;
    let mut found = Vec::new();
    for token in &parsed.tokens {
        while let Some(comment) = comments.next_if(|c| c.span.start < token.start()) {
            let text = &source[comment.span.start as usize..comment.span.end as usize];
            let directive = text[2..].trim();
            if directive.starts_with("mini-off") {
                mini = false;
            } else if directive.starts_with("mini-on") {
                mini = true;
            }
        }
        let is_template = matches!(
            token.kind(),
            Kind::NoSubstitutionTemplate
                | Kind::TemplateHead
                | Kind::TemplateMiddle
                | Kind::TemplateTail
        );
        if is_template || token.kind().is_literal() {
            let text = &source[token.start() as usize..token.end() as usize];
            found.push((text, mini && !text.starts_with('\'')));
        }
    }
    found
}

fn comment_texts(source: &str, parsed: &ParserReturn<'_>) -> Vec<String> {
    parsed
        .program
        .comments
        .iter()
        .map(|comment| {
            let text = &source[comment.span.start as usize..comment.span.end as usize];
            text.trim_end().replace("\r\n", "\n")
        })
        .collect()
}

/// The label and the number of tokens of each lane, as the lane scan finds
/// them. Punctuation that the formatter may add or drop does not count.
fn lane_token_counts<'a>(source: &'a str, tokens: &[Token]) -> Vec<(&'a str, usize)> {
    let starts: Vec<usize> = tokens
        .iter()
        .filter(|token| {
            !matches!(
                token.kind(),
                Kind::Semicolon | Kind::Comma | Kind::LParen | Kind::RParen | Kind::Eof
            )
        })
        .map(|token| token.start() as usize)
        .collect();
    let regexes_are_present = !RegexLiteralRanges::parse(source).0.is_empty();
    scan_statements(source, regexes_are_present)
        .iter()
        .filter(|stmt| stmt.colon.is_some() && label_has_code(source, stmt, regexes_are_present))
        .map(|stmt| {
            let first = starts.partition_point(|&start| start < stmt.body_start);
            let end = starts.partition_point(|&start| start < stmt.end);
            (&source[stmt.start..stmt.name_end], end - first)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Wadler-Lindig Doc IR
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum Doc {
    Empty,
    Text(String),
    /// Multi-line verbatim text (template literal or multi-line block comment)
    /// whose interior lines must not be re-indented.
    Raw(String),
    /// A `//` comment. Nothing can follow it on its line, so it breaks each
    /// group that has something after it.
    LineComment(String),
    /// Space when flat, newline + indent when broken.
    Line,
    /// Empty when flat, newline + indent when broken.
    SoftLine,
    /// Always newline + indent; forces enclosing groups to break.
    HardLine,
    /// Always an empty line (`\n\n` + indent); forces enclosing groups to break.
    BlankLine,
    IfBreak {
        broken: Box<Doc>,
        flat: Box<Doc>,
    },
    Indent(Box<Doc>),
    Group(Box<Doc>),
    Concat(Vec<Doc>),
}

impl Doc {
    fn text(value: impl Into<String>) -> Self {
        let value = value.into();
        if value.is_empty() {
            Self::Empty
        } else {
            Self::Text(value)
        }
    }

    fn raw(value: impl Into<String>) -> Self {
        let value = value.into();
        if value.is_empty() {
            Self::Empty
        } else {
            Self::Raw(value)
        }
    }

    fn concat(parts: Vec<Self>) -> Self {
        let mut flat = Vec::with_capacity(parts.len());
        for part in parts {
            match part {
                Self::Empty => {}
                Self::Concat(nested) => flat.extend(nested),
                other => flat.push(other),
            }
        }
        match flat.len() {
            0 => Self::Empty,
            1 => flat.pop().unwrap_or(Self::Empty),
            _ => Self::Concat(flat),
        }
    }

    fn group(inner: Self) -> Self {
        match inner {
            Self::Empty => Self::Empty,
            other => Self::Group(Box::new(other)),
        }
    }

    fn indent(inner: Self) -> Self {
        match inner {
            Self::Empty => Self::Empty,
            other => Self::Indent(Box::new(other)),
        }
    }

    fn if_break(broken: Self, flat: Self) -> Self {
        Self::IfBreak {
            broken: Box::new(broken),
            flat: Box::new(flat),
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Mode {
    Flat,
    Break,
}

fn render_doc(root: &Doc, options: FormatOptions) -> String {
    let indent_unit = options.indent_unit();
    let indent_cols = options.indent_width;
    let max_width = options.line_width;

    let mut out = String::new();
    let mut col: usize = 0;
    let mut pending_indent: usize = 0;
    let mut after_line_comment = false;
    let mut stack: Vec<(usize, Mode, &Doc)> = vec![(0, Mode::Break, root)];

    let flush_indent = |out: &mut String, pending: &mut usize, unit: &str| {
        for _ in 0..*pending {
            out.push_str(unit);
        }
        *pending = 0;
    };

    while let Some((indent, mode, doc)) = stack.pop() {
        if after_line_comment {
            match doc {
                Doc::Text(_) | Doc::Raw(_) | Doc::LineComment(_) => {
                    new_line(&mut out, "\n");
                    pending_indent = indent;
                    col = indent * indent_cols;
                    after_line_comment = false;
                }
                Doc::Line | Doc::SoftLine if mode == Mode::Flat => continue,
                Doc::Line | Doc::SoftLine | Doc::HardLine | Doc::BlankLine => {
                    after_line_comment = false;
                }
                _ => {}
            }
        }
        match doc {
            Doc::Empty => {}
            Doc::LineComment(text) => {
                flush_indent(&mut out, &mut pending_indent, &indent_unit);
                out.push_str(text);
                after_line_comment = true;
            }
            Doc::Text(text) => {
                if !text.is_empty() {
                    flush_indent(&mut out, &mut pending_indent, &indent_unit);
                    out.push_str(text);
                    col += text.chars().count();
                }
            }
            Doc::Raw(raw) => {
                if !raw.is_empty() {
                    flush_indent(&mut out, &mut pending_indent, &indent_unit);
                    out.push_str(raw);
                    if let Some(last) = raw.rsplit('\n').next() {
                        if raw.contains('\n') {
                            col = last.chars().count();
                        } else {
                            col += last.chars().count();
                        }
                    }
                }
            }
            Doc::Line => match mode {
                Mode::Flat => {
                    flush_indent(&mut out, &mut pending_indent, &indent_unit);
                    out.push(' ');
                    col += 1;
                }
                Mode::Break => {
                    new_line(&mut out, "\n");
                    pending_indent = indent;
                    col = indent * indent_cols;
                }
            },
            Doc::SoftLine => match mode {
                Mode::Flat => {}
                Mode::Break => {
                    new_line(&mut out, "\n");
                    pending_indent = indent;
                    col = indent * indent_cols;
                }
            },
            Doc::HardLine => {
                new_line(&mut out, "\n");
                pending_indent = indent;
                col = indent * indent_cols;
            }
            Doc::BlankLine => {
                new_line(&mut out, "\n\n");
                pending_indent = indent;
                col = indent * indent_cols;
            }
            Doc::IfBreak { broken, flat } => match mode {
                Mode::Break => stack.push((indent, mode, broken)),
                Mode::Flat => stack.push((indent, mode, flat)),
            },
            Doc::Indent(inner) => {
                stack.push((indent + 1, mode, inner));
            }
            Doc::Group(inner) => {
                let remaining = max_width.saturating_sub(col) as isize;
                let group_mode = if fits(remaining, &stack, indent, inner) {
                    Mode::Flat
                } else {
                    Mode::Break
                };
                stack.push((indent, group_mode, inner));
            }
            Doc::Concat(parts) => {
                for part in parts.iter().rev() {
                    stack.push((indent, mode, part));
                }
            }
        }
    }

    out
}

/// Start a new line. A separator such as `= ` can end the line before it.
fn new_line(out: &mut String, line_break: &str) {
    out.truncate(out.trim_end_matches(' ').len());
    out.push_str(line_break);
}

/// Check whether `inner` followed by the pending flat-mode continuations in
/// `outer_stack` fits within `remaining` columns without hitting a forced break.
fn fits(
    mut remaining: isize,
    outer_stack: &[(usize, Mode, &Doc)],
    indent: usize,
    inner: &Doc,
) -> bool {
    let mut probe: Vec<(usize, Mode, &Doc)> = Vec::with_capacity(16);
    let mut outer_idx = outer_stack.len();
    probe.push((indent, Mode::Flat, inner));
    let mut after_line_comment = false;

    loop {
        if remaining < 0 {
            return false;
        }
        let next = if let Some(item) = probe.pop() {
            item
        } else if outer_idx > 0 {
            outer_idx -= 1;
            outer_stack[outer_idx]
        } else {
            return true;
        };
        let (item_indent, mode, doc) = next;
        match doc {
            Doc::Empty => {}
            Doc::Text(_) | Doc::Raw(_) | Doc::LineComment(_) if after_line_comment => {
                return false;
            }
            Doc::LineComment(text) => {
                remaining -= text.chars().count() as isize;
                after_line_comment = true;
            }
            Doc::Text(text) => {
                remaining -= text.chars().count() as isize;
            }
            Doc::Raw(raw) => {
                if raw.contains('\n') {
                    return false;
                }
                remaining -= raw.chars().count() as isize;
            }
            Doc::Line => match mode {
                Mode::Flat => remaining -= 1,
                Mode::Break => return true,
            },
            Doc::SoftLine => match mode {
                Mode::Flat => {}
                Mode::Break => return true,
            },
            Doc::HardLine | Doc::BlankLine => {
                // Inside the candidate group (Mode::Flat), a forced line break
                // means the group cannot lay out flat. Once past the candidate
                // group (Mode::Break on outer stack), the line ends here.
                return mode == Mode::Break;
            }
            Doc::IfBreak { broken, flat } => match mode {
                Mode::Break => probe.push((item_indent, mode, broken)),
                Mode::Flat => probe.push((item_indent, mode, flat)),
            },
            Doc::Indent(child) => probe.push((item_indent + 1, mode, child)),
            Doc::Group(child) => probe.push((item_indent, Mode::Flat, child)),
            Doc::Concat(parts) => {
                for part in parts.iter().rev() {
                    probe.push((item_indent, mode, part));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// AST + Comment Formatter
// ---------------------------------------------------------------------------

struct Formatter<'a> {
    source: &'a str,
    comments: &'a [Comment],
    next_comment: usize,
    options: FormatOptions,
    keep_last_semicolon: bool,
    /// Whether the code being formatted is in a lane and outside brackets.
    /// The lane scan ends a lane at a line break there unless the code around
    /// the break says otherwise. A next line that starts with `?`, `:` or
    /// `?.`, or a line that ends with a word operator, does not.
    in_open_lane: bool,
}

impl<'a> Formatter<'a> {
    fn new(source: &'a str, program: &'a Program<'a>, options: FormatOptions) -> Self {
        Self {
            source,
            comments: &program.comments,
            next_comment: 0,
            options,
            keep_last_semicolon: false,
            in_open_lane: false,
        }
    }

    /// Run `format` for code inside brackets.
    fn in_brackets<T>(&mut self, format: impl FnOnce(&mut Self) -> T) -> T {
        let open_lane = std::mem::replace(&mut self.in_open_lane, false);
        let result = format(self);
        self.in_open_lane = open_lane;
        result
    }

    fn slice(&self, span: Span) -> &'a str {
        self.source
            .get(span.start as usize..span.end as usize)
            .unwrap_or("")
    }

    fn raw_slice_doc(&mut self, span: Span) -> Doc {
        let leading = self.take_comments_before(span.start);
        let mut parts = Vec::new();
        self.emit_leading_comments(&leading, span.start, &mut parts);
        self.skip_comments_inside(span.end);
        let text = self.slice(span);
        parts.push(if text.contains('\n') {
            Doc::raw(text)
        } else {
            Doc::text(text)
        });
        Doc::concat(parts)
    }

    fn skip_comments_inside(&mut self, end: u32) {
        while self.next_comment < self.comments.len()
            && self.comments[self.next_comment].span.end <= end
        {
            self.next_comment += 1;
        }
    }

    fn has_comments_between(&self, start: u32, end: u32) -> bool {
        self.comments[self.next_comment..]
            .iter()
            .take_while(|c| c.span.end <= end)
            .any(|c| c.span.start >= start)
    }

    fn take_comments_before(&mut self, limit: u32) -> Vec<&'a Comment> {
        let mut out = Vec::new();
        while self.next_comment < self.comments.len()
            && self.comments[self.next_comment].span.end <= limit
        {
            out.push(&self.comments[self.next_comment]);
            self.next_comment += 1;
        }
        out
    }

    fn take_trailing_comments(&mut self, after: u32, limit: u32) -> Vec<&'a Comment> {
        let mut out = Vec::new();
        let mut anchor = after;
        while self.next_comment < self.comments.len() {
            let comment = &self.comments[self.next_comment];
            if comment.span.end > limit || comment.span.start < after {
                break;
            }
            if !same_line(self.source, anchor, comment.span.start) {
                break;
            }
            self.next_comment += 1;
            out.push(comment);
            anchor = comment.span.end;
            if comment.is_line() || self.slice(comment.span).contains('\n') {
                break;
            }
        }
        out
    }

    fn format_comment(&self, comment: &Comment) -> Doc {
        let text = self.slice(comment.span);
        if comment.is_line() {
            Doc::LineComment(text.trim_end().to_owned())
        } else if text.contains('\n') {
            Doc::raw(text.replace("\r\n", "\n"))
        } else {
            Doc::text(text)
        }
    }

    /// Emit leading comments before an item, keeping blank lines between
    /// separated comment blocks and between the last comment and `target_start`.
    fn emit_leading_comments(
        &self,
        comments: &[&Comment],
        target_start: u32,
        parts: &mut Vec<Doc>,
    ) {
        for (idx, comment) in comments.iter().enumerate() {
            if idx > 0 {
                let prev = comments[idx - 1];
                if has_blank_line_between(self.source, prev.span.end, comment.span.start) {
                    parts.push(Doc::BlankLine);
                } else {
                    parts.push(Doc::HardLine);
                }
            }
            parts.push(self.format_comment(comment));
            if idx + 1 == comments.len() {
                if comment.is_line() || !same_line(self.source, comment.span.end, target_start) {
                    if has_blank_line_between(self.source, comment.span.end, target_start) {
                        parts.push(Doc::BlankLine);
                    } else {
                        parts.push(Doc::HardLine);
                    }
                } else {
                    parts.push(Doc::text(" "));
                }
            }
        }
    }

    /// Emit the comments after an item that ends at `after`, each on the line
    /// it had.
    fn emit_trailing_comments(&self, comments: &[&Comment], after: u32, parts: &mut Vec<Doc>) {
        let mut prev_end = after;
        let mut after_line_comment = false;
        for comment in comments {
            if !after_line_comment && same_line(self.source, prev_end, comment.span.start) {
                parts.push(Doc::text(" "));
            } else {
                parts.push(Doc::HardLine);
            }
            parts.push(self.format_comment(comment));
            prev_end = comment.span.end;
            after_line_comment = comment.is_line();
        }
    }

    /// Whether `comment` can share a line with the code at `next`.
    fn is_inline(&self, comment: &Comment, next: u32) -> bool {
        !comment.is_line() && same_line(self.source, comment.span.start, next)
    }

    /// Whether nothing is before `offset` on its line.
    fn starts_line(&self, offset: u32) -> bool {
        self.source[..offset as usize]
            .trim_end_matches([' ', '\t'])
            .ends_with('\n')
    }

    fn trailing_comma_doc(&self) -> Doc {
        match self.options.trailing_commas {
            TrailingCommas::Multiline => Doc::if_break(Doc::text(","), Doc::Empty),
            TrailingCommas::None => Doc::Empty,
        }
    }

    fn format_program(&mut self, program: &'a Program<'a>) -> Doc {
        let mut parts = Vec::new();
        let stmts: Vec<&'a Statement<'a>> = program
            .body
            .iter()
            .filter(|s| !matches!(s, Statement::EmptyStatement(_)))
            .collect();

        if let Some(hashbang) = &program.hashbang {
            parts.push(Doc::text(self.slice(hashbang.span).trim_end()));
            let end = hashbang.span.end;
            let next = skip_whitespace(self.source, end);
            if has_blank_line_between(self.source, end, next) {
                parts.push(Doc::BlankLine);
            } else {
                parts.push(Doc::HardLine);
            }
        }

        // Emit directives (e.g. `"use strict"`) if any.
        for (idx, directive) in program.directives.iter().enumerate() {
            let leading = self.take_comments_before(directive.span.start);
            self.emit_leading_comments(&leading, directive.span.start, &mut parts);
            parts.push(self.format_directive(
                directive,
                idx + 1 == program.directives.len(),
                stmts.first().copied(),
            ));
            parts.push(Doc::HardLine);
        }

        let mut prev_end: Option<u32> = None;
        let mut prev_is_lane = false;

        for (idx, stmt) in stmts.iter().enumerate() {
            let stmt_span = stmt.span();
            let leading = self.take_comments_before(stmt_span.start);
            let is_lane = matches!(stmt, Statement::LabeledStatement(_));
            let first_start = leading
                .first()
                .map_or(stmt_span.start, |comment| comment.span.start);

            if let Some(prev) = prev_end {
                let want_blank = if prev_is_lane && is_lane {
                    match self.options.blank_lines_between_lanes {
                        LaneSpacing::One => true,
                        LaneSpacing::None => false,
                        LaneSpacing::Keep => has_blank_line_between(self.source, prev, first_start),
                    }
                } else {
                    has_blank_line_between(self.source, prev, first_start)
                };
                if want_blank {
                    parts.push(Doc::BlankLine);
                } else {
                    parts.push(Doc::HardLine);
                }
            }

            self.emit_leading_comments(&leading, stmt_span.start, &mut parts);

            let next_start = stmts
                .get(idx + 1)
                .map_or(self.source.len() as u32, |s| s.span().start);
            let needs_asi_semi = !self.options.semicolons
                && stmts.get(idx + 1).map_or(
                    self.keep_last_semicolon && statement_can_asi_merge(stmt),
                    |next| needs_asi_semicolon(stmt, next),
                );
            parts.push(self.format_statement(stmt, true, needs_asi_semi));

            let trailing = self.take_trailing_comments(stmt_span.end, next_start);
            self.emit_trailing_comments(&trailing, stmt_span.end, &mut parts);

            prev_end = Some(
                trailing
                    .last()
                    .map_or(stmt_span.end, |comment| comment.span.end),
            );
            prev_is_lane = is_lane;
        }

        // Flush any remaining comments at EOF.
        let tail = self.take_comments_before(self.source.len() as u32);
        if !tail.is_empty() {
            if let Some(prev) = prev_end {
                if has_blank_line_between(self.source, prev, tail[0].span.start) {
                    parts.push(Doc::BlankLine);
                } else {
                    parts.push(Doc::HardLine);
                }
            }
            for (idx, comment) in tail.iter().enumerate() {
                if idx > 0 {
                    let prev = tail[idx - 1];
                    if has_blank_line_between(self.source, prev.span.end, comment.span.start) {
                        parts.push(Doc::BlankLine);
                    } else {
                        parts.push(Doc::HardLine);
                    }
                }
                parts.push(self.format_comment(comment));
            }
        }

        Doc::concat(parts)
    }

    fn format_directive(
        &self,
        directive: &Directive<'a>,
        is_last: bool,
        next: Option<&Statement<'a>>,
    ) -> Doc {
        let text = self.slice(directive.expression.span);
        let merges = is_last && next.is_some_and(statement_starts_with_asi_hazard);
        Doc::concat(vec![Doc::text(text), self.semi(merges)])
    }

    fn semi(&self, force_asi: bool) -> Doc {
        if self.options.semicolons || force_asi {
            Doc::text(";")
        } else {
            Doc::Empty
        }
    }

    fn format_statement(
        &mut self,
        stmt: &'a Statement<'a>,
        top_level: bool,
        force_asi: bool,
    ) -> Doc {
        match stmt {
            Statement::ExpressionStatement(expr_stmt) => Doc::concat(vec![
                self.format_expression(&expr_stmt.expression, top_level),
                self.semi(force_asi),
            ]),
            Statement::LabeledStatement(labeled) => {
                self.format_labeled(labeled, top_level, force_asi)
            }
            Statement::VariableDeclaration(decl) => {
                Doc::concat(vec![self.format_var_decl(decl), self.semi(force_asi)])
            }
            Statement::FunctionDeclaration(func) => self.format_function(func),
            Statement::BlockStatement(block) => self.format_block(block),
            Statement::ReturnStatement(ret) => self.format_return(ret, force_asi),
            Statement::IfStatement(if_stmt) => self.format_if(if_stmt, force_asi),
            Statement::ForStatement(for_stmt) => self.format_for(for_stmt, force_asi),
            Statement::ForOfStatement(for_of) => self.format_for_of(for_of, force_asi),
            Statement::ForInStatement(for_in) => self.format_for_in(for_in, force_asi),
            Statement::WhileStatement(while_stmt) => self.format_while(while_stmt, force_asi),
            Statement::DoWhileStatement(do_while) => self.format_do_while(do_while, force_asi),
            Statement::TryStatement(try_stmt) => self.format_try(try_stmt),
            Statement::SwitchStatement(switch_stmt) => self.format_switch(switch_stmt),
            Statement::ThrowStatement(throw_stmt) => Doc::concat(vec![
                Doc::text("throw "),
                self.format_expression(&throw_stmt.argument, false),
                self.semi(force_asi),
            ]),
            Statement::BreakStatement(brk) => self.format_break(brk, force_asi),
            Statement::ContinueStatement(cont) => self.format_continue(cont, force_asi),
            Statement::DebuggerStatement(_) => {
                Doc::concat(vec![Doc::text("debugger"), self.semi(force_asi)])
            }
            // Statement lists leave these out, so this one is a body.
            Statement::EmptyStatement(_) => Doc::text(";"),
            Statement::ImportDeclaration(import) => self.format_import(import, force_asi),
            Statement::ExportDeclaration(export) => self.format_export_decl(export, force_asi),
            Statement::ExportNamedDeclaration(export) => {
                self.format_export_named(export, force_asi)
            }
            Statement::ExportFromDeclaration(export) => self.format_export_from(export, force_asi),
            Statement::ExportDefaultDeclaration(export) => {
                self.format_export_default(export, force_asi)
            }
            Statement::ExportAllDeclaration(export) => self.format_export_all(export, force_asi),
            other => self.raw_slice_doc(other.span()),
        }
    }

    fn format_labeled(
        &mut self,
        labeled: &'a LabeledStatement<'a>,
        top_level: bool,
        force_asi: bool,
    ) -> Doc {
        let mut parts = vec![Doc::text(format!("{}:", labeled.label.name))];
        let body_span = labeled.body.span();
        let between = self.take_comments_before(body_span.start);
        self.in_open_lane = top_level;
        if between.is_empty() {
            parts.push(Doc::text(" "));
            parts.push(self.format_statement(&labeled.body, top_level, force_asi));
        } else {
            let mut inner = Vec::new();
            let first_same_line =
                same_line(self.source, labeled.label.span.end, between[0].span.start);
            if first_same_line {
                parts.push(Doc::text(" "));
                parts.push(self.format_comment(between[0]));
                let rest = &between[1..];
                if between[0].is_line()
                    || !rest.is_empty()
                    || !same_line(self.source, between[0].span.end, body_span.start)
                {
                    inner.push(Doc::HardLine);
                    self.emit_leading_comments(rest, body_span.start, &mut inner);
                    inner.push(self.format_statement(&labeled.body, top_level, force_asi));
                    parts.push(Doc::indent(Doc::concat(inner)));
                } else {
                    parts.push(Doc::text(" "));
                    parts.push(self.format_statement(&labeled.body, top_level, force_asi));
                }
            } else {
                inner.push(Doc::HardLine);
                self.emit_leading_comments(&between, body_span.start, &mut inner);
                inner.push(self.format_statement(&labeled.body, top_level, force_asi));
                parts.push(Doc::indent(Doc::concat(inner)));
            }
        }
        self.in_open_lane = false;
        Doc::concat(parts)
    }

    fn format_var_decl(&mut self, decl: &'a VariableDeclaration<'a>) -> Doc {
        let mut parts = vec![Doc::text(format!("{} ", decl.kind.as_str()))];
        for (idx, declarator) in decl.declarations.iter().enumerate() {
            if idx > 0 {
                parts.push(Doc::text(", "));
            }
            parts.push(self.format_declarator(declarator));
        }
        Doc::concat(parts)
    }

    fn format_declarator(&mut self, declarator: &'a VariableDeclarator<'a>) -> Doc {
        let mut parts = vec![self.format_binding_pattern(&declarator.id)];
        if let Some(init) = &declarator.init {
            parts.push(Doc::text(" = "));
            parts.push(self.format_expression(init, false));
        }
        Doc::concat(parts)
    }

    fn format_block(&mut self, block: &'a BlockStatement<'a>) -> Doc {
        let stmts: Vec<&'a Statement<'a>> = block
            .body
            .iter()
            .filter(|s| !matches!(s, Statement::EmptyStatement(_)))
            .collect();
        let trailing_empty = if stmts.is_empty() {
            self.take_comments_before(block.span.end)
        } else {
            Vec::new()
        };
        if stmts.is_empty() && trailing_empty.is_empty() {
            return Doc::text("{}");
        }
        let mut inner = Vec::new();
        if stmts.is_empty() {
            for (idx, comment) in trailing_empty.iter().enumerate() {
                if idx == 0 {
                    inner.push(Doc::HardLine);
                } else {
                    let prev = trailing_empty[idx - 1];
                    if has_blank_line_between(self.source, prev.span.end, comment.span.start) {
                        inner.push(Doc::BlankLine);
                    } else {
                        inner.push(Doc::HardLine);
                    }
                }
                inner.push(self.format_comment(comment));
            }
        } else {
            let mut prev_end: Option<u32> = None;
            for (idx, stmt) in stmts.iter().enumerate() {
                let span = stmt.span();
                let leading = self.take_comments_before(span.start);
                let first_start = leading
                    .first()
                    .map_or(span.start, |comment| comment.span.start);
                if let Some(prev) = prev_end {
                    if has_blank_line_between(self.source, prev, first_start) {
                        inner.push(Doc::BlankLine);
                    } else {
                        inner.push(Doc::HardLine);
                    }
                } else {
                    inner.push(Doc::HardLine);
                }
                self.emit_leading_comments(&leading, span.start, &mut inner);
                let next_start = stmts
                    .get(idx + 1)
                    .map_or(block.span.end, |s| s.span().start);
                let force_asi = !self.options.semicolons
                    && stmts
                        .get(idx + 1)
                        .is_some_and(|next| needs_asi_semicolon(stmt, next));
                inner.push(self.format_statement(stmt, false, force_asi));
                let trailing = self.take_trailing_comments(span.end, next_start);
                self.emit_trailing_comments(&trailing, span.end, &mut inner);
                prev_end = Some(trailing.last().map_or(span.end, |c| c.span.end));
            }
            let tail = self.take_comments_before(block.span.end);
            if !tail.is_empty() {
                if let Some(prev) = prev_end {
                    if has_blank_line_between(self.source, prev, tail[0].span.start) {
                        inner.push(Doc::BlankLine);
                    } else {
                        inner.push(Doc::HardLine);
                    }
                }
                for (idx, comment) in tail.iter().enumerate() {
                    if idx > 0 {
                        let prev = tail[idx - 1];
                        if has_blank_line_between(self.source, prev.span.end, comment.span.start) {
                            inner.push(Doc::BlankLine);
                        } else {
                            inner.push(Doc::HardLine);
                        }
                    }
                    inner.push(self.format_comment(comment));
                }
            }
        }
        Doc::concat(vec![
            Doc::text("{"),
            Doc::indent(Doc::concat(inner)),
            Doc::HardLine,
            Doc::text("}"),
        ])
    }

    fn format_function(&mut self, func: &'a Function<'a>) -> Doc {
        let mut parts = Vec::new();
        if func.r#async {
            parts.push(Doc::text("async "));
        }
        parts.push(Doc::text("function"));
        if func.generator {
            parts.push(Doc::text("*"));
        }
        if let Some(id) = &func.id {
            parts.push(Doc::text(" "));
            parts.push(Doc::text(id.name.as_str()));
        }
        parts.push(self.format_formal_parameters(&func.params));
        if let Some(body) = &func.body {
            parts.push(Doc::text(" "));
            parts.push(self.format_function_body(body));
        }
        Doc::concat(parts)
    }

    fn format_function_body(&mut self, body: &'a oxc_ast::ast::FunctionBody<'a>) -> Doc {
        self.in_brackets(|formatter| formatter.format_function_body_inside(body))
    }

    fn format_function_body_inside(&mut self, body: &'a oxc_ast::ast::FunctionBody<'a>) -> Doc {
        let stmts: Vec<&'a Statement<'a>> = body
            .statements
            .iter()
            .filter(|s| !matches!(s, Statement::EmptyStatement(_)))
            .collect();
        if stmts.is_empty()
            && body.directives.is_empty()
            && !self.has_comments_between(0, body.span.end)
        {
            return Doc::text("{}");
        }
        let mut inner = Vec::new();
        let mut prev_end: Option<u32> = None;

        for (idx, directive) in body.directives.iter().enumerate() {
            let leading = self.take_comments_before(directive.span.start);
            inner.push(Doc::HardLine);
            self.emit_leading_comments(&leading, directive.span.start, &mut inner);
            inner.push(self.format_directive(
                directive,
                idx + 1 == body.directives.len(),
                stmts.first().copied(),
            ));
            prev_end = Some(directive.span.end);
        }

        if stmts.is_empty() {
            let empty_comments = self.take_comments_before(body.span.end);
            for (idx, comment) in empty_comments.iter().enumerate() {
                if idx == 0 && prev_end.is_none() {
                    inner.push(Doc::HardLine);
                } else {
                    let prev = if idx == 0 {
                        prev_end.unwrap_or(body.span.start)
                    } else {
                        empty_comments[idx - 1].span.end
                    };
                    if has_blank_line_between(self.source, prev, comment.span.start) {
                        inner.push(Doc::BlankLine);
                    } else {
                        inner.push(Doc::HardLine);
                    }
                }
                inner.push(self.format_comment(comment));
            }
        } else {
            for (idx, stmt) in stmts.iter().enumerate() {
                let span = stmt.span();
                let leading = self.take_comments_before(span.start);
                let first_start = leading
                    .first()
                    .map_or(span.start, |comment| comment.span.start);
                if let Some(prev) = prev_end {
                    if has_blank_line_between(self.source, prev, first_start) {
                        inner.push(Doc::BlankLine);
                    } else {
                        inner.push(Doc::HardLine);
                    }
                } else {
                    inner.push(Doc::HardLine);
                }
                self.emit_leading_comments(&leading, span.start, &mut inner);
                let next_start = stmts.get(idx + 1).map_or(body.span.end, |s| s.span().start);
                let force_asi = !self.options.semicolons
                    && stmts
                        .get(idx + 1)
                        .is_some_and(|next| needs_asi_semicolon(stmt, next));
                inner.push(self.format_statement(stmt, false, force_asi));
                let trailing = self.take_trailing_comments(span.end, next_start);
                self.emit_trailing_comments(&trailing, span.end, &mut inner);
                prev_end = Some(trailing.last().map_or(span.end, |c| c.span.end));
            }
            let tail = self.take_comments_before(body.span.end);
            if !tail.is_empty() {
                if let Some(prev) = prev_end {
                    if has_blank_line_between(self.source, prev, tail[0].span.start) {
                        inner.push(Doc::BlankLine);
                    } else {
                        inner.push(Doc::HardLine);
                    }
                }
                for (idx, comment) in tail.iter().enumerate() {
                    if idx > 0 {
                        let prev = tail[idx - 1];
                        if has_blank_line_between(self.source, prev.span.end, comment.span.start) {
                            inner.push(Doc::BlankLine);
                        } else {
                            inner.push(Doc::HardLine);
                        }
                    }
                    inner.push(self.format_comment(comment));
                }
            }
        }

        Doc::concat(vec![
            Doc::text("{"),
            Doc::indent(Doc::concat(inner)),
            Doc::HardLine,
            Doc::text("}"),
        ])
    }

    fn format_formal_parameters(&mut self, params: &'a FormalParameters<'a>) -> Doc {
        self.in_brackets(|formatter| formatter.format_formal_parameters_inside(params))
    }

    fn format_formal_parameters_inside(&mut self, params: &'a FormalParameters<'a>) -> Doc {
        let mut items = Vec::new();
        for param in &params.items {
            let mut pat = self.format_binding_pattern(&param.pattern);
            if let Some(init) = &param.initializer {
                pat = Doc::concat(vec![
                    pat,
                    Doc::text(" = "),
                    self.format_expression(init, false),
                ]);
            }
            items.push(pat);
        }
        if let Some(rest) = &params.rest {
            items.push(self.format_binding_rest(&rest.rest));
        }
        if items.is_empty() {
            return Doc::text("()");
        }
        let mut inner = vec![Doc::SoftLine];
        for (idx, item) in items.into_iter().enumerate() {
            if idx > 0 {
                inner.push(Doc::text(","));
                inner.push(Doc::Line);
            }
            inner.push(item);
        }
        Doc::group(Doc::concat(vec![
            Doc::text("("),
            Doc::indent(Doc::concat(inner)),
            Doc::SoftLine,
            Doc::text(")"),
        ]))
    }

    fn format_return(&mut self, ret: &'a ReturnStatement<'a>, force_asi: bool) -> Doc {
        let Some(arg) = &ret.argument else {
            return Doc::concat(vec![Doc::text("return"), self.semi(force_asi)]);
        };
        // A line break after `return` would end the statement. The comments
        // before `arg` are on its line, so they add none.
        Doc::concat(vec![
            Doc::text("return "),
            self.format_expression(arg, false),
            self.semi(force_asi),
        ])
    }

    fn format_if(&mut self, if_stmt: &'a IfStatement<'a>, force_asi: bool) -> Doc {
        let mut parts = vec![
            Doc::text("if ("),
            self.format_expression(&if_stmt.test, false),
            Doc::text(")"),
        ];
        let Some(alt) = &if_stmt.alternate else {
            self.push_body(&if_stmt.consequent, force_asi, &mut parts);
            return Doc::concat(parts);
        };
        self.push_body(&if_stmt.consequent, false, &mut parts);
        if matches!(if_stmt.consequent, Statement::BlockStatement(_)) {
            parts.push(Doc::text(" else"));
        } else {
            parts.push(Doc::HardLine);
            parts.push(Doc::text("else"));
        }
        if let Statement::IfStatement(nested) = alt {
            parts.push(Doc::text(" "));
            parts.push(self.format_if(nested, force_asi));
        } else {
            self.push_body(alt, force_asi, &mut parts);
        }
        Doc::concat(parts)
    }

    fn format_for(&mut self, for_stmt: &'a ForStatement<'a>, force_asi: bool) -> Doc {
        let mut parts = vec![Doc::text("for (")];
        if let Some(init) = &for_stmt.init {
            match init {
                ForStatementInit::VariableDeclaration(decl) => {
                    parts.push(self.format_var_decl(decl));
                }
                expr => {
                    if let Some(expr) = expr.as_expression() {
                        parts.push(self.format_expression(expr, false));
                    }
                }
            }
        }
        parts.push(Doc::text(";"));
        if let Some(test) = &for_stmt.test {
            parts.push(Doc::text(" "));
            parts.push(self.format_expression(test, false));
        }
        parts.push(Doc::text(";"));
        if let Some(update) = &for_stmt.update {
            parts.push(Doc::text(" "));
            parts.push(self.format_expression(update, false));
        }
        parts.push(Doc::text(")"));
        self.push_body(&for_stmt.body, force_asi, &mut parts);
        Doc::concat(parts)
    }

    fn format_for_of(&mut self, for_of: &'a ForOfStatement<'a>, force_asi: bool) -> Doc {
        let mut parts = vec![Doc::text(if for_of.r#await {
            "for await ("
        } else {
            "for ("
        })];
        parts.push(self.format_for_left(&for_of.left));
        parts.push(Doc::text(" of "));
        parts.push(self.format_expression(&for_of.right, false));
        parts.push(Doc::text(")"));
        self.push_body(&for_of.body, force_asi, &mut parts);
        Doc::concat(parts)
    }

    fn format_for_in(&mut self, for_in: &'a ForInStatement<'a>, force_asi: bool) -> Doc {
        let mut parts = vec![
            Doc::text("for ("),
            self.format_for_left(&for_in.left),
            Doc::text(" in "),
            self.format_expression(&for_in.right, false),
            Doc::text(")"),
        ];
        self.push_body(&for_in.body, force_asi, &mut parts);
        Doc::concat(parts)
    }

    fn format_for_left(&mut self, left: &'a ForStatementLeft<'a>) -> Doc {
        match left {
            ForStatementLeft::VariableDeclaration(decl) => self.format_var_decl(decl),
            other => {
                if let Some(target) = other.as_assignment_target() {
                    self.format_assignment_target(target)
                } else {
                    self.raw_slice_doc(other.span())
                }
            }
        }
    }

    fn format_while(&mut self, while_stmt: &'a WhileStatement<'a>, force_asi: bool) -> Doc {
        let mut parts = vec![
            Doc::text("while ("),
            self.format_expression(&while_stmt.test, false),
            Doc::text(")"),
        ];
        self.push_body(&while_stmt.body, force_asi, &mut parts);
        Doc::concat(parts)
    }

    fn format_do_while(&mut self, do_while: &'a DoWhileStatement<'a>, force_asi: bool) -> Doc {
        let mut parts = vec![Doc::text("do")];
        self.push_body(&do_while.body, false, &mut parts);
        if matches!(do_while.body, Statement::BlockStatement(_)) {
            parts.push(Doc::text(" while ("));
        } else {
            parts.push(Doc::HardLine);
            parts.push(Doc::text("while ("));
        }
        parts.push(self.format_expression(&do_while.test, false));
        parts.push(Doc::text(")"));
        parts.push(self.semi(force_asi));
        Doc::concat(parts)
    }

    /// Emit the body of an `if`, an `else` or a loop.
    fn push_body(&mut self, body: &'a Statement<'a>, force_asi: bool, parts: &mut Vec<Doc>) {
        match body {
            Statement::BlockStatement(block) => {
                parts.push(Doc::text(" "));
                parts.push(self.format_block(block));
            }
            Statement::EmptyStatement(_) => {
                parts.push(Doc::text(";"));
            }
            other => {
                let start = other.span().start;
                let leading = self.take_comments_before(start);
                let mut inner = vec![Doc::HardLine];
                self.emit_leading_comments(&leading, start, &mut inner);
                inner.push(self.format_statement(other, false, force_asi));
                parts.push(Doc::indent(Doc::concat(inner)));
            }
        }
    }

    fn format_try(&mut self, try_stmt: &'a TryStatement<'a>) -> Doc {
        let mut parts = vec![Doc::text("try "), self.format_block(&try_stmt.block)];
        if let Some(handler) = &try_stmt.handler {
            parts.push(self.format_catch(handler));
        }
        if let Some(finalizer) = &try_stmt.finalizer {
            parts.push(Doc::text(" finally "));
            parts.push(self.format_block(finalizer));
        }
        Doc::concat(parts)
    }

    fn format_catch(&mut self, catch: &'a CatchClause<'a>) -> Doc {
        let mut parts = vec![Doc::text(" catch")];
        if let Some(CatchParameter { pattern, .. }) = &catch.param {
            parts.push(Doc::text(" ("));
            parts.push(self.format_binding_pattern(pattern));
            parts.push(Doc::text(")"));
        }
        parts.push(Doc::text(" "));
        parts.push(self.format_block(&catch.body));
        Doc::concat(parts)
    }

    fn format_switch(&mut self, switch: &'a SwitchStatement<'a>) -> Doc {
        let mut inner = Vec::new();
        // Comments are taken in source order, so this is first.
        let discriminant = self.format_expression(&switch.discriminant, false);
        for (idx, case) in switch.cases.iter().enumerate() {
            let end = switch
                .cases
                .get(idx + 1)
                .map_or(switch.span.end, |next| next.span.start);
            let leading = self.take_comments_before(case.span.start);
            inner.push(Doc::HardLine);
            self.emit_leading_comments(&leading, case.span.start, &mut inner);
            inner.push(self.format_switch_case(case, end));
        }
        for comment in self.take_comments_before(switch.span.end) {
            inner.push(Doc::HardLine);
            inner.push(self.format_comment(comment));
        }
        Doc::concat(vec![
            Doc::text("switch ("),
            discriminant,
            Doc::text(") {"),
            Doc::indent(Doc::concat(inner)),
            Doc::HardLine,
            Doc::text("}"),
        ])
    }

    /// `end` is where the next case starts or the `switch` ends.
    fn format_switch_case(&mut self, case: &'a SwitchCase<'a>, end: u32) -> Doc {
        let mut parts = Vec::new();
        if let Some(test) = &case.test {
            parts.push(Doc::text("case "));
            parts.push(self.format_expression(test, false));
            parts.push(Doc::text(":"));
        } else {
            parts.push(Doc::text("default:"));
        }
        let stmts: Vec<&'a Statement<'a>> = case
            .consequent
            .iter()
            .filter(|s| !matches!(s, Statement::EmptyStatement(_)))
            .collect();
        if !stmts.is_empty() {
            let mut body = Vec::new();
            for (idx, stmt) in stmts.iter().enumerate() {
                let next = stmts.get(idx + 1);
                let force_asi = !self.options.semicolons
                    && next.is_some_and(|next| needs_asi_semicolon(stmt, next));
                let span = stmt.span();
                let leading = self.take_comments_before(span.start);
                body.push(Doc::HardLine);
                self.emit_leading_comments(&leading, span.start, &mut body);
                body.push(self.format_statement(stmt, false, force_asi));
                let limit = next.map_or(end, |next| next.span().start);
                let trailing = self.take_trailing_comments(span.end, limit);
                self.emit_trailing_comments(&trailing, span.end, &mut body);
            }
            parts.push(Doc::indent(Doc::concat(body)));
        }
        Doc::concat(parts)
    }

    fn format_break(&mut self, brk: &'a BreakStatement<'a>, force_asi: bool) -> Doc {
        let mut parts = vec![Doc::text("break")];
        if let Some(label) = &brk.label {
            parts.push(Doc::text(" "));
            parts.push(Doc::text(label.name.as_str()));
        }
        parts.push(self.semi(force_asi));
        Doc::concat(parts)
    }

    fn format_continue(&mut self, cont: &'a ContinueStatement<'a>, force_asi: bool) -> Doc {
        let mut parts = vec![Doc::text("continue")];
        if let Some(label) = &cont.label {
            parts.push(Doc::text(" "));
            parts.push(Doc::text(label.name.as_str()));
        }
        parts.push(self.semi(force_asi));
        Doc::concat(parts)
    }

    fn format_import(&mut self, import: &'a ImportDeclaration<'a>, force_asi: bool) -> Doc {
        if import.with_clause.is_some()
            || import.phase.is_some()
            || import.specifiers.as_ref().is_some_and(|s| s.is_empty())
        {
            return self.raw_slice_doc(import.span);
        }
        let mut parts = vec![Doc::text("import ")];
        if let Some(specifiers) = &import.specifiers {
            let mut default_spec = None;
            let mut namespace_spec = None;
            let mut named = Vec::new();
            for spec in specifiers {
                match spec {
                    ImportDeclarationSpecifier::ImportDefaultSpecifier(s) => {
                        default_spec = Some(s.local.name.as_str());
                    }
                    ImportDeclarationSpecifier::ImportNamespaceSpecifier(s) => {
                        namespace_spec = Some(s.local.name.as_str());
                    }
                    ImportDeclarationSpecifier::ImportSpecifier(s) => {
                        named.push(s);
                    }
                }
            }
            let mut clause = Vec::new();
            if let Some(def) = default_spec {
                clause.push(Doc::text(def));
            }
            if let Some(ns) = namespace_spec {
                if !clause.is_empty() {
                    clause.push(Doc::text(", "));
                }
                clause.push(Doc::text(format!("* as {ns}")));
            }
            if !named.is_empty() {
                if !clause.is_empty() {
                    clause.push(Doc::text(", "));
                }
                let mut inner = vec![Doc::Line];
                for (idx, s) in named.iter().enumerate() {
                    if idx > 0 {
                        inner.push(Doc::text(","));
                        inner.push(Doc::Line);
                    }
                    let imported = self.module_export_name(&s.imported);
                    if imported == s.local.name.as_str() {
                        inner.push(Doc::text(s.local.name.as_str()));
                    } else {
                        inner.push(Doc::text(format!("{imported} as {}", s.local.name)));
                    }
                }
                clause.push(Doc::group(Doc::concat(vec![
                    Doc::text("{"),
                    Doc::indent(Doc::concat(inner)),
                    self.trailing_comma_doc(),
                    Doc::Line,
                    Doc::text("}"),
                ])));
            }
            if !clause.is_empty() {
                parts.extend(clause);
                parts.push(Doc::text(" from "));
            }
        }
        parts.push(Doc::text(self.slice(import.source.span)));
        parts.push(self.semi(force_asi));
        Doc::concat(parts)
    }

    fn format_export_decl(&mut self, export: &'a ExportDeclaration<'a>, force_asi: bool) -> Doc {
        let decl_doc = match &export.declaration {
            oxc_ast::ast::Declaration::VariableDeclaration(v) => {
                Doc::concat(vec![self.format_var_decl(v), self.semi(force_asi)])
            }
            oxc_ast::ast::Declaration::FunctionDeclaration(f) => self.format_function(f),
            other => self.raw_slice_doc(other.span()),
        };
        Doc::concat(vec![Doc::text("export "), decl_doc])
    }

    fn format_export_named(
        &mut self,
        export: &'a ExportNamedDeclaration<'a>,
        force_asi: bool,
    ) -> Doc {
        let mut inner = vec![Doc::Line];
        for (idx, spec) in export.specifiers.iter().enumerate() {
            if idx > 0 {
                inner.push(Doc::text(","));
                inner.push(Doc::Line);
            }
            let local = self.module_export_name(&spec.local);
            let exported = self.module_export_name(&spec.exported);
            if local == exported {
                inner.push(Doc::text(local));
            } else {
                inner.push(Doc::text(format!("{local} as {exported}")));
            }
        }
        Doc::concat(vec![
            Doc::text("export "),
            Doc::group(Doc::concat(vec![
                Doc::text("{"),
                Doc::indent(Doc::concat(inner)),
                self.trailing_comma_doc(),
                Doc::Line,
                Doc::text("}"),
            ])),
            self.semi(force_asi),
        ])
    }

    fn format_export_from(
        &mut self,
        export: &'a ExportFromDeclaration<'a>,
        force_asi: bool,
    ) -> Doc {
        if export.with_clause.is_some() {
            return self.raw_slice_doc(export.span);
        }
        let mut inner = vec![Doc::Line];
        for (idx, spec) in export.specifiers.iter().enumerate() {
            if idx > 0 {
                inner.push(Doc::text(","));
                inner.push(Doc::Line);
            }
            let local = self.module_export_name(&spec.local);
            let exported = self.module_export_name(&spec.exported);
            if local == exported {
                inner.push(Doc::text(local));
            } else {
                inner.push(Doc::text(format!("{local} as {exported}")));
            }
        }
        Doc::concat(vec![
            Doc::text("export "),
            Doc::group(Doc::concat(vec![
                Doc::text("{"),
                Doc::indent(Doc::concat(inner)),
                self.trailing_comma_doc(),
                Doc::Line,
                Doc::text("}"),
            ])),
            Doc::text(" from "),
            Doc::text(self.slice(export.source.span)),
            self.semi(force_asi),
        ])
    }

    fn format_export_default(
        &mut self,
        export: &'a ExportDefaultDeclaration<'a>,
        force_asi: bool,
    ) -> Doc {
        match &export.declaration {
            ExportDefaultDeclarationKind::FunctionDeclaration(func) => Doc::concat(vec![
                Doc::text("export default "),
                self.format_function(func),
            ]),
            other => {
                if let Some(expr) = other.as_expression() {
                    Doc::concat(vec![
                        Doc::text("export default "),
                        self.format_expression(expr, false),
                        self.semi(force_asi),
                    ])
                } else {
                    self.raw_slice_doc(export.span)
                }
            }
        }
    }

    fn format_export_all(&mut self, export: &'a ExportAllDeclaration<'a>, force_asi: bool) -> Doc {
        if export.with_clause.is_some() {
            return self.raw_slice_doc(export.span);
        }
        let mut parts = vec![Doc::text("export *")];
        if let Some(exported) = &export.exported {
            parts.push(Doc::text(" as "));
            parts.push(Doc::text(self.module_export_name(exported)));
        }
        parts.push(Doc::text(" from "));
        parts.push(Doc::text(self.slice(export.source.span)));
        parts.push(self.semi(force_asi));
        Doc::concat(parts)
    }

    fn module_export_name(&self, name: &ModuleExportName<'a>) -> &'a str {
        match name {
            ModuleExportName::IdentifierName(id) => id.name.as_str(),
            ModuleExportName::IdentifierReference(id) => id.name.as_str(),
            ModuleExportName::StringLiteral(lit) => self.slice(lit.span),
        }
    }

    // -----------------------------------------------------------------------
    // Expressions
    // -----------------------------------------------------------------------

    fn format_expression(&mut self, expr: &'a Expression<'a>, lane_body: bool) -> Doc {
        let start = expr.span().start;
        let leading = self.take_comments_before(start);
        let Some(first) = leading.first() else {
            return self.format_expression_code(expr, lane_body);
        };
        let mut parts = Vec::new();
        if self.starts_line(first.span.start) && !self.is_inline(first, start) {
            parts.push(Doc::HardLine);
        }
        self.emit_leading_comments(&leading, start, &mut parts);
        parts.push(self.format_expression_code(expr, lane_body));
        Doc::indent(Doc::concat(parts))
    }

    /// Format an expression that already starts its own line when its group
    /// breaks, so a comment before it needs no new line.
    fn format_operand(&mut self, expr: &'a Expression<'a>) -> Doc {
        let start = expr.span().start;
        let leading = self.take_comments_before(start);
        let mut parts = Vec::new();
        self.emit_leading_comments(&leading, start, &mut parts);
        parts.push(self.format_expression_code(expr, false));
        Doc::concat(parts)
    }

    fn format_expression_code(&mut self, expr: &'a Expression<'a>, lane_body: bool) -> Doc {
        // Handle member / method chains as one unit so `ChainStyle` applies cleanly.
        if is_chain_head(expr) {
            return self.format_chain(expr, lane_body);
        }
        self.format_non_chain_expression(expr)
    }

    fn format_non_chain_expression(&mut self, expr: &'a Expression<'a>) -> Doc {
        match expr {
            Expression::Identifier(id) => Doc::text(id.name.as_str()),
            Expression::BooleanLiteral(lit) => Doc::text(if lit.value { "true" } else { "false" }),
            Expression::NullLiteral(_) => Doc::text("null"),
            Expression::NumericLiteral(lit) => Doc::text(self.slice(lit.span)),
            Expression::BigIntLiteral(lit) => Doc::text(self.slice(lit.span)),
            Expression::StringLiteral(lit) => {
                // Critical Strudel rule: keep exact quote delimiters verbatim.
                Doc::text(self.slice(lit.span))
            }
            Expression::RegExpLiteral(lit) => Doc::text(self.slice(lit.span)),
            Expression::TemplateLiteral(tpl) => self.format_template_literal(tpl),
            Expression::TaggedTemplateExpression(tagged) => self.format_tagged_template(tagged),
            Expression::ThisExpression(_) => Doc::text("this"),
            Expression::Super(_) => Doc::text("super"),
            Expression::ParenthesizedExpression(paren) => {
                self.in_brackets(|formatter| formatter.format_parenthesized(paren))
            }
            Expression::CallExpression(call) => self.format_call(call),
            Expression::NewExpression(new_expr) => self.format_new(new_expr),
            Expression::ArrayExpression(arr) => {
                self.in_brackets(|formatter| formatter.format_array(arr))
            }
            Expression::ObjectExpression(obj) => {
                self.in_brackets(|formatter| formatter.format_object(obj))
            }
            Expression::ArrowFunctionExpression(arrow) => self.format_arrow(arrow),
            Expression::FunctionExpression(func) => self.format_function(func),
            Expression::BinaryExpression(bin) => self.format_binary(bin),
            Expression::LogicalExpression(log) => self.format_logical(log),
            Expression::UnaryExpression(unary) => self.format_unary(unary),
            Expression::UpdateExpression(upd) => self.format_update(upd),
            Expression::ConditionalExpression(cond) => self.format_conditional(cond),
            Expression::AssignmentExpression(assign) => self.format_assignment(assign),
            Expression::SequenceExpression(seq) => self.format_sequence(seq),
            Expression::AwaitExpression(aw) => Doc::concat(vec![
                Doc::text("await "),
                self.format_expression(&aw.argument, false),
            ]),
            Expression::YieldExpression(yd) => self.format_yield(yd),
            Expression::ChainExpression(chain) => match &chain.expression {
                ChainElement::CallExpression(call) => self.format_call(call),
                ChainElement::StaticMemberExpression(m) => self.format_static_member_only(m),
                ChainElement::ComputedMemberExpression(m) => self.format_computed_member_only(m),
                other => self.raw_slice_doc(other.span()),
            },
            Expression::StaticMemberExpression(m) => self.format_static_member_only(m),
            Expression::ComputedMemberExpression(m) => self.format_computed_member_only(m),
            other => self.raw_slice_doc(other.span()),
        }
    }

    fn format_parenthesized(&mut self, paren: &'a ParenthesizedExpression<'a>) -> Doc {
        let span = paren.expression.span();
        let leading = self.take_comments_before(span.start);
        let mut inner = Vec::new();
        self.emit_leading_comments(&leading, span.start, &mut inner);
        inner.push(self.format_expression(&paren.expression, false));
        let trailing = self.take_comments_before(paren.span.end);
        self.emit_trailing_comments(&trailing, span.end, &mut inner);
        let on_one_line = leading.iter().all(|c| self.is_inline(c, span.start))
            && trailing
                .iter()
                .all(|c| !c.is_line() && same_line(self.source, span.end, c.span.end));
        let inner = Doc::concat(inner);
        if on_one_line {
            Doc::group(Doc::concat(vec![Doc::text("("), inner, Doc::text(")")]))
        } else {
            Doc::concat(vec![
                Doc::text("("),
                Doc::indent(Doc::concat(vec![Doc::HardLine, inner])),
                Doc::HardLine,
                Doc::text(")"),
            ])
        }
    }

    fn format_static_member_only(&mut self, member: &'a StaticMemberExpression<'a>) -> Doc {
        let dot = if member.optional { "?." } else { "." };
        Doc::concat(vec![
            self.format_expression(&member.object, false),
            Doc::text(dot),
            Doc::text(member.property.name.as_str()),
        ])
    }

    fn format_computed_member_only(&mut self, member: &'a ComputedMemberExpression<'a>) -> Doc {
        let prefix = if member.optional { "?.[" } else { "[" };
        Doc::concat(vec![
            self.format_expression(&member.object, false),
            Doc::text(prefix),
            self.format_expression(&member.expression, false),
            Doc::text("]"),
        ])
    }

    fn format_chain(&mut self, expr: &'a Expression<'a>, lane_body: bool) -> Doc {
        let (root, links) = collect_chain(expr);
        if links.is_empty() {
            return self.format_non_chain_expression(root);
        }

        let call_link_count = links.iter().filter(|link| link.is_call()).count();
        let root_is_call = matches!(
            root,
            Expression::CallExpression(_) | Expression::NewExpression(_)
        );
        // Only treat chains with a call root + method call, or 2+ method calls,
        // as fluent Strudel chains. Plain property reads (`hap.whole.begin`)
        // and single namespace calls (`Math.max(a, b)`) stay unsplit.
        let is_fluent = call_link_count >= 2 || (root_is_call && call_link_count >= 1);
        let root_end = root.span().end;
        let mut root_doc = self.format_non_chain_expression(root);
        // `1.fast()` reads the dot as a decimal point.
        if let Expression::NumericLiteral(number) = root
            && self
                .slice(number.span)
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'_')
        {
            root_doc = Doc::concat(vec![root_doc, Doc::text(" ")]);
        }

        if !is_fluent {
            let mut parts = vec![root_doc];
            let mut prev_end = root_end;
            for link in links {
                let link_start = link.dot_anchor(prev_end);
                let comments = self.take_comments_before(link_start);
                if self.must_stay_on_line(link, prev_end) {
                    self.emit_trailing_comments(&comments, prev_end, &mut parts);
                } else if !comments.is_empty()
                    || (self.in_open_lane && link.starts_with_optional_dot())
                {
                    parts.push(Doc::HardLine);
                    self.emit_leading_comments(&comments, link_start, &mut parts);
                }
                let end = link.span().end;
                parts.push(self.format_chain_link(link));
                prev_end = end;
            }
            return Doc::concat(parts);
        }

        // Determine if Multiline mode should force breaks on this chain.
        // In Multiline mode, always break lane-level fluent chains and chains
        // with 2+ chained method calls.
        let force_multiline = self.options.chain_style == ChainStyle::Multiline
            && (lane_body || call_link_count >= 2);
        let compact = self.options.chain_style == ChainStyle::Compact;

        let mut tail_parts = Vec::new();
        let mut prev_end = root_end;
        let mut has_any_comments = false;

        for (idx, link) in links.iter().enumerate() {
            let link_start = link.dot_anchor(prev_end);
            let comments = self.take_comments_before(link_start);
            let link_has_comments = !comments.is_empty();
            has_any_comments |= link_has_comments;

            // Grab same-line trailing comment attached to the previous link/root
            // before starting this link on the next line.
            let is_call_link = link.is_call();
            let link_doc = self.format_chain_link(*link);

            let mut step = Vec::new();
            if self.must_stay_on_line(*link, prev_end) {
                self.emit_trailing_comments(&comments, prev_end, &mut step);
                step.push(link_doc);
            } else if link_has_comments || (self.in_open_lane && link.starts_with_optional_dot()) {
                // Separate any same-line trailing comment from leading comments on next lines.
                let mut same_line_tail = Vec::new();
                let mut leading_next = Vec::new();
                let mut still_same_line = true;
                for c in comments {
                    if still_same_line && same_line(self.source, prev_end, c.span.start) {
                        same_line_tail.push(c);
                        if c.is_line() || self.slice(c.span).contains('\n') {
                            still_same_line = false;
                        }
                    } else {
                        still_same_line = false;
                        leading_next.push(c);
                    }
                }
                if !same_line_tail.is_empty() {
                    self.emit_trailing_comments(&same_line_tail, prev_end, &mut step);
                }
                step.push(Doc::HardLine);
                self.emit_leading_comments(&leading_next, link_start, &mut step);
                step.push(link_doc);
            } else if is_call_link {
                if force_multiline {
                    step.push(Doc::HardLine);
                    step.push(link_doc);
                } else if compact {
                    // Greedy pack: each link decides independently whether it fits
                    // on the current line.
                    step.push(Doc::group(Doc::concat(vec![Doc::SoftLine, link_doc])));
                } else {
                    step.push(Doc::SoftLine);
                    step.push(link_doc);
                }
            } else {
                // Property access inside a fluent chain (e.g. `.foo` before `.bar()`).
                step.push(link_doc);
            }

            // Capture any trailing comment on the very last link only at statement level,
            // never swallowing comments that belong to an outer call/array/statement.
            if idx + 1 < links.len() {
                prev_end = link.span().end;
            }
            tail_parts.extend(step);
        }

        if compact && !has_any_comments {
            Doc::concat(vec![root_doc, Doc::indent(Doc::concat(tail_parts))])
        } else {
            Doc::group(Doc::concat(vec![
                root_doc,
                Doc::indent(Doc::concat(tail_parts)),
            ]))
        }
    }

    /// Whether a line break before this `?.` link would end the lane.
    fn must_stay_on_line(&self, link: ChainLink<'a>, prev_end: u32) -> bool {
        self.in_open_lane
            && link.starts_with_optional_dot()
            && !self.breaks_before("?.", prev_end, link.dot_anchor(prev_end))
    }

    fn format_chain_link(&mut self, link: ChainLink<'a>) -> Doc {
        match link {
            ChainLink::StaticMethod { member, call } => {
                let dot = if member.optional { "?." } else { "." };
                let opt_call = if call.optional { "?." } else { "" };
                Doc::concat(vec![
                    Doc::text(dot),
                    Doc::text(member.property.name.as_str()),
                    Doc::text(opt_call),
                    self.format_call_arguments(
                        call.callee.span().end,
                        call.span.end,
                        &call.arguments,
                        Some(member.property.name.as_str()),
                    ),
                ])
            }
            ChainLink::ComputedMethod { member, call } => {
                let prefix = if member.optional { "?.[" } else { "[" };
                let opt_call = if call.optional { "?." } else { "" };
                Doc::concat(vec![
                    Doc::text(prefix),
                    self.format_expression(&member.expression, false),
                    Doc::text("]"),
                    Doc::text(opt_call),
                    self.format_call_arguments(
                        call.callee.span().end,
                        call.span.end,
                        &call.arguments,
                        None,
                    ),
                ])
            }
            ChainLink::StaticProp(member) => {
                let dot = if member.optional { "?." } else { "." };
                Doc::concat(vec![
                    Doc::text(dot),
                    Doc::text(member.property.name.as_str()),
                ])
            }
            ChainLink::ComputedProp(member) => {
                let prefix = if member.optional { "?.[" } else { "[" };
                Doc::concat(vec![
                    Doc::text(prefix),
                    self.format_expression(&member.expression, false),
                    Doc::text("]"),
                ])
            }
        }
    }

    fn format_call(&mut self, call: &'a CallExpression<'a>) -> Doc {
        let callee_name = match &call.callee {
            Expression::Identifier(id) => Some(id.name.as_str()),
            _ => None,
        };
        let callee_doc = self.format_expression(&call.callee, false);
        let opt = if call.optional { "?." } else { "" };
        Doc::concat(vec![
            callee_doc,
            Doc::text(opt),
            self.format_call_arguments(
                call.callee.span().end,
                call.span.end,
                &call.arguments,
                callee_name,
            ),
        ])
    }

    fn format_new(&mut self, new_expr: &'a NewExpression<'a>) -> Doc {
        let callee_doc = self.format_expression(&new_expr.callee, false);
        Doc::concat(vec![
            Doc::text("new "),
            callee_doc,
            self.format_call_arguments(
                new_expr.callee.span().end,
                new_expr.span.end,
                &new_expr.arguments,
                None,
            ),
        ])
    }

    fn format_call_arguments(
        &mut self,
        open_search_from: u32,
        call_end: u32,
        arguments: &'a oxc_allocator::Vec<'a, Argument<'a>>,
        callee_name: Option<&str>,
    ) -> Doc {
        self.in_brackets(|formatter| {
            formatter.format_call_arguments_inside(
                open_search_from,
                call_end,
                arguments,
                callee_name,
            )
        })
    }

    fn format_call_arguments_inside(
        &mut self,
        open_search_from: u32,
        call_end: u32,
        arguments: &'a oxc_allocator::Vec<'a, Argument<'a>>,
        callee_name: Option<&str>,
    ) -> Doc {
        if arguments.is_empty() {
            let inside = self.take_comments_before(call_end);
            if inside.is_empty() {
                return Doc::text("()");
            }
            let mut inner = vec![Doc::HardLine];
            for (idx, c) in inside.iter().enumerate() {
                if idx > 0 {
                    inner.push(Doc::HardLine);
                }
                inner.push(self.format_comment(c));
            }
            return Doc::concat(vec![
                Doc::text("("),
                Doc::indent(Doc::concat(inner)),
                Doc::HardLine,
                Doc::text(")"),
            ]);
        }

        // Hug pattern for trailing callback/object/array (e.g. `register('foo', (x) => { ... })`)
        // when there are no stray comments around the arguments and the call is
        // not a multi-line structural Strudel call (`stack`, `arrange`, etc.).
        let is_structural = callee_name.is_some_and(is_structural_strudel_call);
        let original_multiline = self
            .source
            .get(open_search_from as usize..call_end as usize)
            .is_some_and(|s| s.contains('\n'));
        let force_multiline = is_structural && arguments.len() >= 2 && original_multiline;

        let hug_last = !force_multiline
            && !self.has_comments_between(open_search_from, arguments[0].span().start)
            && arguments
                .last()
                .is_some_and(|last| is_huggable_last_arg(last))
            && arguments[..arguments.len() - 1]
                .iter()
                .all(|arg| is_short_arg(arg));

        if hug_last {
            let mut parts = vec![Doc::text("(")];
            for (idx, arg) in arguments.iter().enumerate() {
                if idx > 0 {
                    parts.push(Doc::text(", "));
                }
                parts.push(self.format_argument(arg));
            }
            let tail = self.take_comments_before(call_end);
            if !tail.is_empty() {
                let last_end = arguments.last().map_or(call_end, |arg| arg.span().end);
                self.emit_trailing_comments(&tail, last_end, &mut parts);
                parts.push(Doc::HardLine);
            }
            parts.push(Doc::text(")"));
            return Doc::concat(parts);
        }

        let mut inner = Vec::new();
        inner.push(if force_multiline {
            Doc::HardLine
        } else {
            Doc::SoftLine
        });

        for (idx, arg) in arguments.iter().enumerate() {
            let arg_span = arg.span();
            let leading = self.take_comments_before(arg_span.start);
            if idx > 0 {
                if leading.is_empty() {
                    inner.push(if force_multiline {
                        Doc::HardLine
                    } else {
                        Doc::Line
                    });
                } else {
                    inner.push(Doc::HardLine);
                }
            }
            self.emit_leading_comments(&leading, arg_span.start, &mut inner);
            inner.push(self.format_argument(arg));

            let next_limit = arguments
                .get(idx + 1)
                .map_or(call_end, |next| next.span().start);
            let is_last = idx + 1 == arguments.len();
            if !is_last {
                inner.push(Doc::text(","));
            } else if force_multiline {
                if self.options.trailing_commas == TrailingCommas::Multiline {
                    inner.push(Doc::text(","));
                }
            } else {
                inner.push(self.trailing_comma_doc());
            }

            let trailing = self.take_trailing_comments(arg_span.end, next_limit);
            self.emit_trailing_comments(&trailing, arg_span.end, &mut inner);
        }

        let tail = self.take_comments_before(call_end);
        if !tail.is_empty() {
            inner.push(Doc::HardLine);
            for (idx, comment) in tail.iter().enumerate() {
                if idx > 0 {
                    inner.push(Doc::HardLine);
                }
                inner.push(self.format_comment(comment));
            }
        }

        let close_break = if force_multiline {
            Doc::HardLine
        } else {
            Doc::SoftLine
        };
        Doc::group(Doc::concat(vec![
            Doc::text("("),
            Doc::indent(Doc::concat(inner)),
            close_break,
            Doc::text(")"),
        ]))
    }

    fn format_argument(&mut self, arg: &'a Argument<'a>) -> Doc {
        match arg {
            Argument::SpreadElement(spread) => Doc::concat(vec![
                Doc::text("..."),
                self.format_expression(&spread.argument, false),
            ]),
            other => {
                if let Some(expr) = other.as_expression() {
                    self.format_expression(expr, false)
                } else {
                    self.raw_slice_doc(other.span())
                }
            }
        }
    }

    fn format_array(&mut self, arr: &'a ArrayExpression<'a>) -> Doc {
        if arr.elements.is_empty() {
            let inside = self.take_comments_before(arr.span.end);
            if inside.is_empty() {
                return Doc::text("[]");
            }
            let mut inner = vec![Doc::HardLine];
            for (idx, c) in inside.iter().enumerate() {
                if idx > 0 {
                    inner.push(Doc::HardLine);
                }
                inner.push(self.format_comment(c));
            }
            return Doc::concat(vec![
                Doc::text("["),
                Doc::indent(Doc::concat(inner)),
                Doc::HardLine,
                Doc::text("]"),
            ]);
        }

        let mut inner = vec![Doc::SoftLine];
        let last_idx = arr.elements.len() - 1;
        for (idx, elem) in arr.elements.iter().enumerate() {
            let elem_span = elem.span();
            let leading = self.take_comments_before(elem_span.start);
            if idx > 0 {
                inner.push(if leading.is_empty() {
                    Doc::Line
                } else {
                    Doc::HardLine
                });
            }
            self.emit_leading_comments(&leading, elem_span.start, &mut inner);
            match elem {
                ArrayExpressionElement::Elision(_) => {
                    // Sparse array hole always requires its comma.
                    inner.push(Doc::text(","));
                    continue;
                }
                ArrayExpressionElement::SpreadElement(spread) => {
                    inner.push(Doc::text("..."));
                    inner.push(self.format_expression(&spread.argument, false));
                }
                other => {
                    if let Some(expr) = other.as_expression() {
                        inner.push(self.format_expression(expr, false));
                    } else {
                        inner.push(self.raw_slice_doc(other.span()));
                    }
                }
            }
            let is_last = idx == last_idx;
            if !is_last {
                inner.push(Doc::text(","));
            } else {
                inner.push(self.trailing_comma_doc());
            }
            let next_limit = arr
                .elements
                .get(idx + 1)
                .map_or(arr.span.end, |next| next.span().start);
            let trailing = self.take_trailing_comments(elem_span.end, next_limit);
            self.emit_trailing_comments(&trailing, elem_span.end, &mut inner);
        }

        let tail = self.take_comments_before(arr.span.end);
        if !tail.is_empty() {
            inner.push(Doc::HardLine);
            for (idx, comment) in tail.iter().enumerate() {
                if idx > 0 {
                    inner.push(Doc::HardLine);
                }
                inner.push(self.format_comment(comment));
            }
        }

        Doc::group(Doc::concat(vec![
            Doc::text("["),
            Doc::indent(Doc::concat(inner)),
            Doc::SoftLine,
            Doc::text("]"),
        ]))
    }

    fn format_object(&mut self, obj: &'a ObjectExpression<'a>) -> Doc {
        if obj.properties.is_empty() {
            let inside = self.take_comments_before(obj.span.end);
            if inside.is_empty() {
                return Doc::text("{}");
            }
            let mut inner = vec![Doc::HardLine];
            for (idx, c) in inside.iter().enumerate() {
                if idx > 0 {
                    inner.push(Doc::HardLine);
                }
                inner.push(self.format_comment(c));
            }
            return Doc::concat(vec![
                Doc::text("{"),
                Doc::indent(Doc::concat(inner)),
                Doc::HardLine,
                Doc::text("}"),
            ]);
        }

        let force_multiline = obj.properties.len() >= 2 && self.slice(obj.span).contains('\n');
        let mut inner = vec![if force_multiline {
            Doc::HardLine
        } else {
            Doc::Line
        }];
        let last_idx = obj.properties.len() - 1;
        for (idx, prop) in obj.properties.iter().enumerate() {
            let prop_span = prop.span();
            let leading = self.take_comments_before(prop_span.start);
            if idx > 0 {
                inner.push(if force_multiline || !leading.is_empty() {
                    Doc::HardLine
                } else {
                    Doc::Line
                });
            }
            self.emit_leading_comments(&leading, prop_span.start, &mut inner);
            match prop {
                ObjectPropertyKind::ObjectProperty(p) => {
                    inner.push(self.format_object_property(p));
                }
                ObjectPropertyKind::SpreadProperty(spread) => {
                    inner.push(Doc::text("..."));
                    inner.push(self.format_expression(&spread.argument, false));
                }
            }
            let is_last = idx == last_idx;
            if !is_last {
                inner.push(Doc::text(","));
            } else if force_multiline {
                if self.options.trailing_commas == TrailingCommas::Multiline {
                    inner.push(Doc::text(","));
                }
            } else {
                inner.push(self.trailing_comma_doc());
            }
            let next_limit = obj
                .properties
                .get(idx + 1)
                .map_or(obj.span.end, |next| next.span().start);
            let trailing = self.take_trailing_comments(prop_span.end, next_limit);
            self.emit_trailing_comments(&trailing, prop_span.end, &mut inner);
        }

        let tail = self.take_comments_before(obj.span.end);
        if !tail.is_empty() {
            inner.push(Doc::HardLine);
            for (idx, comment) in tail.iter().enumerate() {
                if idx > 0 {
                    inner.push(Doc::HardLine);
                }
                inner.push(self.format_comment(comment));
            }
        }

        Doc::group(Doc::concat(vec![
            Doc::text("{"),
            Doc::indent(Doc::concat(inner)),
            if force_multiline {
                Doc::HardLine
            } else {
                Doc::Line
            },
            Doc::text("}"),
        ]))
    }

    fn format_object_property(&mut self, prop: &'a ObjectProperty<'a>) -> Doc {
        if prop.shorthand {
            return self.format_expression(&prop.value, false);
        }
        if prop.method
            && let Expression::FunctionExpression(func) = &prop.value
        {
            let mut parts = Vec::new();
            if func.r#async {
                parts.push(Doc::text("async "));
            }
            if func.generator {
                parts.push(Doc::text("*"));
            }
            parts.push(self.format_property_key(&prop.key, prop.computed));
            parts.push(self.format_formal_parameters(&func.params));
            if let Some(body) = &func.body {
                parts.push(Doc::text(" "));
                parts.push(self.format_function_body(body));
            }
            return Doc::concat(parts);
        }
        match prop.kind {
            PropertyKind::Get | PropertyKind::Set => {
                if let Expression::FunctionExpression(func) = &prop.value {
                    let prefix = if prop.kind == PropertyKind::Get {
                        "get "
                    } else {
                        "set "
                    };
                    let mut parts = vec![
                        Doc::text(prefix),
                        self.format_property_key(&prop.key, prop.computed),
                        self.format_formal_parameters(&func.params),
                    ];
                    if let Some(body) = &func.body {
                        parts.push(Doc::text(" "));
                        parts.push(self.format_function_body(body));
                    }
                    return Doc::concat(parts);
                }
            }
            PropertyKind::Init => {}
        }
        Doc::concat(vec![
            self.format_property_key(&prop.key, prop.computed),
            Doc::text(": "),
            self.format_expression(&prop.value, false),
        ])
    }

    fn format_property_key(&mut self, key: &'a PropertyKey<'a>, computed: bool) -> Doc {
        if computed {
            if let Some(expr) = key.as_expression() {
                return Doc::concat(vec![
                    Doc::text("["),
                    self.format_expression(expr, false),
                    Doc::text("]"),
                ]);
            }
            return self.raw_slice_doc(key.span());
        }
        match key {
            PropertyKey::StaticIdentifier(id) => Doc::text(id.name.as_str()),
            PropertyKey::PrivateIdentifier(id) => Doc::text(format!("#{}", id.name)),
            PropertyKey::StringLiteral(lit) => Doc::text(self.slice(lit.span)),
            PropertyKey::NumericLiteral(lit) => Doc::text(self.slice(lit.span)),
            other => {
                if let Some(expr) = other.as_expression() {
                    self.format_expression(expr, false)
                } else {
                    self.raw_slice_doc(other.span())
                }
            }
        }
    }

    fn format_arrow(&mut self, arrow: &'a ArrowFunctionExpression<'a>) -> Doc {
        let mut parts = Vec::new();
        if arrow.r#async {
            parts.push(Doc::text("async "));
        }
        if let Some(name) = lone_parameter(arrow) {
            parts.push(Doc::text(name));
        } else {
            parts.push(self.format_formal_parameters(&arrow.params));
        }
        parts.push(Doc::text(" => "));

        match &arrow.body {
            ArrowFunctionBody::FunctionBody(body) => {
                parts.push(self.format_function_body(body));
            }
            other => {
                if let Some(expr) = other.as_expression() {
                    let needs_parens = matches!(
                        expr,
                        Expression::ObjectExpression(_) | Expression::SequenceExpression(_)
                    );
                    if needs_parens {
                        parts.push(Doc::text("("));
                        parts.push(self.format_expression(expr, false));
                        parts.push(Doc::text(")"));
                    } else {
                        parts.push(self.format_expression(expr, false));
                    }
                } else {
                    parts.push(self.raw_slice_doc(other.span()));
                }
            }
        }
        Doc::concat(parts)
    }

    fn format_template_literal(&mut self, tpl: &'a TemplateLiteral<'a>) -> Doc {
        // Keep interpolation-free templates (such as multi-line Strudel
        // mini-notation blocks) completely verbatim.
        if tpl.expressions.is_empty() {
            return self.raw_slice_doc(tpl.span);
        }
        let mut parts = vec![Doc::text("`")];
        for (idx, quasi) in tpl.quasis.iter().enumerate() {
            let raw = self.slice(quasi.span);
            if raw.contains('\n') {
                parts.push(Doc::raw(raw));
            } else {
                parts.push(Doc::text(raw));
            }
            if let Some(expr) = tpl.expressions.get(idx) {
                parts.push(Doc::text("${"));
                parts.push(self.format_expression(expr, false));
                parts.push(Doc::text("}"));
            }
        }
        parts.push(Doc::text("`"));
        Doc::concat(parts)
    }

    fn format_tagged_template(&mut self, tagged: &'a TaggedTemplateExpression<'a>) -> Doc {
        Doc::concat(vec![
            self.format_expression(&tagged.tag, false),
            self.format_template_literal(&tagged.quasi),
        ])
    }

    fn format_binary(&mut self, bin: &'a BinaryExpression<'a>) -> Doc {
        let is_word = matches!(
            bin.operator,
            BinaryOperator::In | BinaryOperator::Instanceof
        );
        Doc::group(Doc::concat(vec![
            self.format_expression(&bin.left, false),
            Doc::text(" "),
            Doc::text(bin.operator.as_str()),
            Doc::indent(Doc::concat(vec![
                if is_word && self.in_open_lane {
                    Doc::text(" ")
                } else {
                    Doc::Line
                },
                self.format_operand(&bin.right),
            ])),
        ]))
    }

    fn format_logical(&mut self, log: &'a LogicalExpression<'a>) -> Doc {
        Doc::group(Doc::concat(vec![
            self.format_expression(&log.left, false),
            Doc::text(" "),
            Doc::text(log.operator.as_str()),
            Doc::indent(Doc::concat(vec![
                Doc::Line,
                self.format_operand(&log.right),
            ])),
        ]))
    }

    fn format_unary(&mut self, unary: &'a UnaryExpression<'a>) -> Doc {
        let op = unary.operator.as_str();
        let needs_space = matches!(
            unary.operator,
            UnaryOperator::Typeof | UnaryOperator::Void | UnaryOperator::Delete
        ) || matches!(
            (&unary.operator, &unary.argument),
            (UnaryOperator::UnaryNegation, Expression::UnaryExpression(inner))
                if inner.operator == UnaryOperator::UnaryNegation
        ) || matches!(
            (&unary.operator, &unary.argument),
            (UnaryOperator::UnaryPlus, Expression::UnaryExpression(inner))
                if inner.operator == UnaryOperator::UnaryPlus
        ) || matches!(
            (&unary.operator, &unary.argument),
            (UnaryOperator::UnaryNegation, Expression::UpdateExpression(inner))
                if inner.prefix && inner.operator.as_str() == "--"
        ) || matches!(
            (&unary.operator, &unary.argument),
            (UnaryOperator::UnaryPlus, Expression::UpdateExpression(inner))
                if inner.prefix && inner.operator.as_str() == "++"
        );
        Doc::concat(vec![
            Doc::text(op),
            if needs_space {
                Doc::text(" ")
            } else {
                Doc::Empty
            },
            self.format_expression(&unary.argument, false),
        ])
    }

    fn format_update(&mut self, upd: &'a UpdateExpression<'a>) -> Doc {
        let target = self.format_simple_assignment_target(&upd.argument);
        let op = Doc::text(upd.operator.as_str());
        if upd.prefix {
            Doc::concat(vec![op, target])
        } else {
            Doc::concat(vec![target, op])
        }
    }

    fn format_conditional(&mut self, cond: &'a ConditionalExpression<'a>) -> Doc {
        let test = self.format_expression(&cond.test, false);
        let consequent = self.format_operand(&cond.consequent);
        let alternate = self.format_operand(&cond.alternate);
        let (test_end, alternate_start) = (cond.test.span().end, cond.alternate.span().start);
        let (start, end) = (cond.consequent.span().start, cond.consequent.span().end);
        let mut branches = self.format_branch("?", test_end, start, consequent);
        branches.extend(self.format_branch(":", end, alternate_start, alternate));
        Doc::group(Doc::concat(vec![test, Doc::indent(Doc::concat(branches))]))
    }

    /// A branch of a conditional, with the `?` or `:` before it. `prev_end`
    /// and `start` are the ends of the gap that holds `mark`.
    fn format_branch(&self, mark: &str, prev_end: u32, start: u32, branch: Doc) -> Vec<Doc> {
        if !self.in_open_lane {
            vec![Doc::Line, Doc::text(format!("{mark} ")), branch]
        } else if self.breaks_before(mark, prev_end, start) {
            vec![Doc::HardLine, Doc::text(format!("{mark} ")), branch]
        } else {
            vec![Doc::text(format!(" {mark}")), Doc::Line, branch]
        }
    }

    /// Whether the source has a line break between `prev_end` and the `mark`
    /// before `next`. A lane ends at such a break, so the break stays. It does
    /// not end at a break inside a comment.
    fn breaks_before(&self, mark: &str, prev_end: u32, next: u32) -> bool {
        let gap = self.slice(Span::new(prev_end, next)).as_bytes();
        let mut index = 0;
        while index < gap.len() && !gap[index..].starts_with(mark.as_bytes()) {
            if gap[index] == b'\n' {
                return true;
            }
            index = comment_end_at(gap, index).unwrap_or(index + 1);
        }
        false
    }

    fn format_assignment(&mut self, assign: &'a AssignmentExpression<'a>) -> Doc {
        Doc::concat(vec![
            self.format_assignment_target(&assign.left),
            Doc::text(format!(" {} ", assign.operator.as_str())),
            self.format_expression(&assign.right, false),
        ])
    }

    fn format_sequence(&mut self, seq: &'a SequenceExpression<'a>) -> Doc {
        let mut parts = Vec::new();
        for (idx, expr) in seq.expressions.iter().enumerate() {
            if idx > 0 {
                parts.push(Doc::text(", "));
            }
            parts.push(self.format_expression(expr, false));
        }
        Doc::concat(parts)
    }

    fn format_yield(&mut self, yd: &'a YieldExpression<'a>) -> Doc {
        let mut parts = vec![Doc::text(if yd.delegate { "yield*" } else { "yield" })];
        if let Some(arg) = &yd.argument {
            parts.push(Doc::text(" "));
            parts.push(self.format_expression(arg, false));
        }
        Doc::concat(parts)
    }

    // -----------------------------------------------------------------------
    // Patterns & Assignment Targets
    // -----------------------------------------------------------------------

    fn format_binding_pattern(&mut self, pat: &'a BindingPattern<'a>) -> Doc {
        match pat {
            BindingPattern::BindingIdentifier(id) => Doc::text(id.name.as_str()),
            BindingPattern::ArrayPattern(arr) => self.format_array_pattern(arr),
            BindingPattern::ObjectPattern(obj) => self.format_object_pattern(obj),
            BindingPattern::AssignmentPattern(assign) => self.format_assignment_pattern(assign),
        }
    }

    fn format_array_pattern(&mut self, arr: &'a ArrayPattern<'a>) -> Doc {
        let mut parts = vec![Doc::text("[")];
        for (idx, elem) in arr.elements.iter().enumerate() {
            if idx > 0 {
                parts.push(Doc::text(", "));
            }
            if let Some(pat) = elem {
                parts.push(self.format_binding_pattern(pat));
            }
        }
        if let Some(rest) = &arr.rest {
            if !arr.elements.is_empty() {
                parts.push(Doc::text(", "));
            }
            parts.push(self.format_binding_rest(rest));
        }
        parts.push(Doc::text("]"));
        Doc::concat(parts)
    }

    fn format_object_pattern(&mut self, obj: &'a ObjectPattern<'a>) -> Doc {
        if obj.properties.is_empty() && obj.rest.is_none() {
            return Doc::text("{}");
        }
        let mut parts = vec![Doc::text("{ ")];
        for (idx, prop) in obj.properties.iter().enumerate() {
            if idx > 0 {
                parts.push(Doc::text(", "));
            }
            parts.push(self.format_binding_property(prop));
        }
        if let Some(rest) = &obj.rest {
            if !obj.properties.is_empty() {
                parts.push(Doc::text(", "));
            }
            parts.push(self.format_binding_rest(rest));
        }
        parts.push(Doc::text(" }"));
        Doc::concat(parts)
    }

    fn format_binding_property(&mut self, prop: &'a BindingProperty<'a>) -> Doc {
        if prop.shorthand {
            return self.format_binding_pattern(&prop.value);
        }
        Doc::concat(vec![
            self.format_property_key(&prop.key, prop.computed),
            Doc::text(": "),
            self.format_binding_pattern(&prop.value),
        ])
    }

    fn format_assignment_pattern(&mut self, assign: &'a AssignmentPattern<'a>) -> Doc {
        Doc::concat(vec![
            self.format_binding_pattern(&assign.left),
            Doc::text(" = "),
            self.format_expression(&assign.right, false),
        ])
    }

    fn format_binding_rest(&mut self, rest: &'a BindingRestElement<'a>) -> Doc {
        Doc::concat(vec![
            Doc::text("..."),
            self.format_binding_pattern(&rest.argument),
        ])
    }

    fn format_assignment_target(&mut self, target: &'a AssignmentTarget<'a>) -> Doc {
        match target {
            AssignmentTarget::AssignmentTargetIdentifier(id) => Doc::text(id.name.as_str()),
            AssignmentTarget::StaticMemberExpression(m) => self.format_static_member_only(m),
            AssignmentTarget::ComputedMemberExpression(m) => self.format_computed_member_only(m),
            AssignmentTarget::ArrayAssignmentTarget(arr) => {
                let mut parts = vec![Doc::text("[")];
                for (idx, elem) in arr.elements.iter().enumerate() {
                    if idx > 0 {
                        parts.push(Doc::text(", "));
                    }
                    if let Some(item) = elem {
                        parts.push(self.format_assignment_target_maybe_default(item));
                    }
                }
                if let Some(rest) = &arr.rest {
                    if !arr.elements.is_empty() {
                        parts.push(Doc::text(", "));
                    }
                    parts.push(self.format_assignment_target_rest(rest));
                }
                parts.push(Doc::text("]"));
                Doc::concat(parts)
            }
            AssignmentTarget::ObjectAssignmentTarget(obj) => {
                let mut parts = vec![Doc::text("{ ")];
                for (idx, prop) in obj.properties.iter().enumerate() {
                    if idx > 0 {
                        parts.push(Doc::text(", "));
                    }
                    parts.push(self.format_assignment_target_property(prop));
                }
                if let Some(rest) = &obj.rest {
                    if !obj.properties.is_empty() {
                        parts.push(Doc::text(", "));
                    }
                    parts.push(self.format_assignment_target_rest(rest));
                }
                parts.push(Doc::text(" }"));
                Doc::concat(parts)
            }
            other => self.raw_slice_doc(other.span()),
        }
    }

    fn format_simple_assignment_target(&mut self, target: &'a SimpleAssignmentTarget<'a>) -> Doc {
        match target {
            SimpleAssignmentTarget::AssignmentTargetIdentifier(id) => Doc::text(id.name.as_str()),
            SimpleAssignmentTarget::StaticMemberExpression(m) => self.format_static_member_only(m),
            SimpleAssignmentTarget::ComputedMemberExpression(m) => {
                self.format_computed_member_only(m)
            }
            other => self.raw_slice_doc(other.span()),
        }
    }

    fn format_assignment_target_maybe_default(
        &mut self,
        target: &'a AssignmentTargetMaybeDefault<'a>,
    ) -> Doc {
        match target {
            AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(with_default) => {
                Doc::concat(vec![
                    self.format_assignment_target(&with_default.binding),
                    Doc::text(" = "),
                    self.format_expression(&with_default.init, false),
                ])
            }
            other => {
                if let Some(inner) = other.as_assignment_target() {
                    self.format_assignment_target(inner)
                } else {
                    self.raw_slice_doc(other.span())
                }
            }
        }
    }

    fn format_assignment_target_property(&mut self, prop: &'a AssignmentTargetProperty<'a>) -> Doc {
        match prop {
            AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(id) => {
                let mut parts = vec![Doc::text(id.binding.name.as_str())];
                if let Some(init) = &id.init {
                    parts.push(Doc::text(" = "));
                    parts.push(self.format_expression(init, false));
                }
                Doc::concat(parts)
            }
            AssignmentTargetProperty::AssignmentTargetPropertyProperty(prop) => Doc::concat(vec![
                self.format_property_key(&prop.name, prop.computed),
                Doc::text(": "),
                self.format_assignment_target_maybe_default(&prop.binding),
            ]),
        }
    }

    fn format_assignment_target_rest(&mut self, rest: &'a AssignmentTargetRest<'a>) -> Doc {
        Doc::concat(vec![
            Doc::text("..."),
            self.format_assignment_target(&rest.target),
        ])
    }
}

// ---------------------------------------------------------------------------
// Chain Decomposition & Helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum ChainLink<'a> {
    StaticMethod {
        member: &'a StaticMemberExpression<'a>,
        call: &'a CallExpression<'a>,
    },
    ComputedMethod {
        member: &'a ComputedMemberExpression<'a>,
        call: &'a CallExpression<'a>,
    },
    StaticProp(&'a StaticMemberExpression<'a>),
    ComputedProp(&'a ComputedMemberExpression<'a>),
}

impl<'a> ChainLink<'a> {
    fn is_call(self) -> bool {
        matches!(
            self,
            Self::StaticMethod { .. } | Self::ComputedMethod { .. }
        )
    }

    fn starts_with_optional_dot(self) -> bool {
        match self {
            Self::StaticMethod { member, .. } | Self::StaticProp(member) => member.optional,
            Self::ComputedMethod { member, .. } | Self::ComputedProp(member) => member.optional,
        }
    }

    fn span(self) -> Span {
        match self {
            Self::StaticMethod { call, .. } | Self::ComputedMethod { call, .. } => call.span,
            Self::StaticProp(m) => m.span,
            Self::ComputedProp(m) => m.span,
        }
    }

    fn dot_anchor(self, fallback: u32) -> u32 {
        match self {
            Self::StaticMethod { member, .. } | Self::StaticProp(member) => {
                member.property.span.start
            }
            Self::ComputedMethod { member, .. } | Self::ComputedProp(member) => {
                member.expression.span().start.max(fallback)
            }
        }
    }
}

fn is_chain_head(expr: &Expression<'_>) -> bool {
    match expr {
        Expression::StaticMemberExpression(_) | Expression::ComputedMemberExpression(_) => true,
        Expression::CallExpression(call) => matches!(
            call.callee,
            Expression::StaticMemberExpression(_) | Expression::ComputedMemberExpression(_)
        ),
        Expression::ChainExpression(chain) => match &chain.expression {
            ChainElement::StaticMemberExpression(_) | ChainElement::ComputedMemberExpression(_) => {
                true
            }
            ChainElement::CallExpression(call) => matches!(
                call.callee,
                Expression::StaticMemberExpression(_) | Expression::ComputedMemberExpression(_)
            ),
            _ => false,
        },
        _ => false,
    }
}

fn collect_chain<'a>(expr: &'a Expression<'a>) -> (&'a Expression<'a>, Vec<ChainLink<'a>>) {
    let mut links = Vec::new();
    let mut current = match expr {
        Expression::ChainExpression(chain) => match &chain.expression {
            ChainElement::CallExpression(call) => {
                if let Some((next, link)) = peel_call(call) {
                    links.push(link);
                    next
                } else {
                    return (expr, links);
                }
            }
            ChainElement::StaticMemberExpression(member) => {
                links.push(ChainLink::StaticProp(member));
                &member.object
            }
            ChainElement::ComputedMemberExpression(member) => {
                links.push(ChainLink::ComputedProp(member));
                &member.object
            }
            _ => return (expr, links),
        },
        other => other,
    };

    loop {
        match current {
            Expression::CallExpression(call) => {
                if let Some((next, link)) = peel_call(call) {
                    links.push(link);
                    current = next;
                } else {
                    break;
                }
            }
            Expression::StaticMemberExpression(member) => {
                links.push(ChainLink::StaticProp(member));
                current = &member.object;
            }
            Expression::ComputedMemberExpression(member) => {
                links.push(ChainLink::ComputedProp(member));
                current = &member.object;
            }
            _ => break,
        }
    }

    links.reverse();
    (current, links)
}

fn peel_call<'a>(call: &'a CallExpression<'a>) -> Option<(&'a Expression<'a>, ChainLink<'a>)> {
    match &call.callee {
        Expression::StaticMemberExpression(member) => {
            Some((&member.object, ChainLink::StaticMethod { member, call }))
        }
        Expression::ComputedMemberExpression(member) => {
            Some((&member.object, ChainLink::ComputedMethod { member, call }))
        }
        _ => None,
    }
}

fn is_structural_strudel_call(name: &str) -> bool {
    matches!(
        name,
        "stack"
            | "arrange"
            | "cat"
            | "seq"
            | "slowcat"
            | "fastcat"
            | "stepcat"
            | "layer"
            | "polymeter"
            | "polyrhythm"
            | "superimpose"
    )
}

fn is_huggable_last_arg(arg: &Argument<'_>) -> bool {
    let Some(expr) = arg.as_expression() else {
        return false;
    };
    match expr {
        Expression::FunctionExpression(_) => true,
        Expression::ArrowFunctionExpression(arrow) => {
            matches!(arrow.body, ArrowFunctionBody::FunctionBody(_))
        }
        Expression::ObjectExpression(obj) => !obj.properties.is_empty(),
        _ => false,
    }
}

fn is_short_arg(arg: &Argument<'_>) -> bool {
    let Some(expr) = arg.as_expression() else {
        return false;
    };
    matches!(
        expr,
        Expression::Identifier(_)
            | Expression::StringLiteral(_)
            | Expression::NumericLiteral(_)
            | Expression::BooleanLiteral(_)
            | Expression::NullLiteral(_)
    )
}

/// The parameter of an arrow function that needs no parentheses.
fn lone_parameter<'a>(arrow: &ArrowFunctionExpression<'a>) -> Option<&'a str> {
    let [param] = arrow.params.items.as_slice() else {
        return None;
    };
    match &param.pattern {
        BindingPattern::BindingIdentifier(id)
            if param.initializer.is_none() && arrow.params.rest.is_none() =>
        {
            Some(id.name.as_str())
        }
        _ => None,
    }
}

fn skip_whitespace(source: &str, start: u32) -> u32 {
    let rest = &source[start as usize..];
    start + (rest.len() - rest.trim_start().len()) as u32
}

fn same_line(source: &str, a: u32, b: u32) -> bool {
    let start = (a as usize).min(source.len());
    let end = (b as usize).min(source.len());
    if start >= end {
        return true;
    }
    !source[start..end].contains('\n')
}

fn has_blank_line_between(source: &str, a: u32, b: u32) -> bool {
    let start = (a as usize).min(source.len());
    let end = (b as usize).min(source.len());
    if start >= end {
        return false;
    }
    source[start..end]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count()
        >= 2
}

/// Whether omitting a semicolon after `prev` would merge with `next` under
/// JavaScript's Automatic Semicolon Insertion rules.
fn needs_asi_semicolon(prev: &Statement<'_>, next: &Statement<'_>) -> bool {
    if !statement_can_asi_merge(prev) {
        return false;
    }
    statement_starts_with_asi_hazard(next)
}

fn statement_can_asi_merge(stmt: &Statement<'_>) -> bool {
    match stmt {
        Statement::ExpressionStatement(_)
        | Statement::VariableDeclaration(_)
        | Statement::ReturnStatement(_)
        | Statement::ThrowStatement(_)
        | Statement::BreakStatement(_)
        | Statement::ContinueStatement(_)
        | Statement::DebuggerStatement(_)
        | Statement::ImportDeclaration(_)
        | Statement::ExportAllDeclaration(_) => true,
        Statement::LabeledStatement(labeled) => statement_can_asi_merge(&labeled.body),
        Statement::IfStatement(if_stmt) => {
            statement_can_asi_merge(if_stmt.alternate.as_ref().unwrap_or(&if_stmt.consequent))
        }
        Statement::ForStatement(for_stmt) => statement_can_asi_merge(&for_stmt.body),
        Statement::ForOfStatement(for_of) => statement_can_asi_merge(&for_of.body),
        Statement::ForInStatement(for_in) => statement_can_asi_merge(&for_in.body),
        Statement::WhileStatement(while_stmt) => statement_can_asi_merge(&while_stmt.body),
        Statement::ExportNamedDeclaration(_) | Statement::ExportFromDeclaration(_) => true,
        Statement::ExportDeclaration(export) => matches!(
            export.declaration,
            oxc_ast::ast::Declaration::VariableDeclaration(_)
        ),
        Statement::ExportDefaultDeclaration(export) => !matches!(
            export.declaration,
            ExportDefaultDeclarationKind::FunctionDeclaration(_)
                | ExportDefaultDeclarationKind::ClassDeclaration(_)
        ),
        _ => false,
    }
}

fn statement_starts_with_asi_hazard(stmt: &Statement<'_>) -> bool {
    let Statement::ExpressionStatement(expr_stmt) = stmt else {
        return false;
    };
    expression_starts_with_asi_hazard(&expr_stmt.expression)
}

fn expression_starts_with_asi_hazard(expr: &Expression<'_>) -> bool {
    match expr {
        Expression::ParenthesizedExpression(_)
        | Expression::ArrayExpression(_)
        | Expression::TemplateLiteral(_)
        | Expression::RegExpLiteral(_) => true,
        Expression::UnaryExpression(u) => {
            matches!(
                u.operator,
                UnaryOperator::UnaryPlus | UnaryOperator::UnaryNegation
            )
        }
        Expression::UpdateExpression(u) => {
            u.prefix
                || match &u.argument {
                    SimpleAssignmentTarget::StaticMemberExpression(m) => {
                        expression_starts_with_asi_hazard(&m.object)
                    }
                    SimpleAssignmentTarget::ComputedMemberExpression(m) => {
                        expression_starts_with_asi_hazard(&m.object)
                    }
                    _ => false,
                }
        }
        Expression::ArrowFunctionExpression(arrow) => {
            !arrow.r#async && lone_parameter(arrow).is_none()
        }
        Expression::CallExpression(c) => expression_starts_with_asi_hazard(&c.callee),
        Expression::StaticMemberExpression(m) => expression_starts_with_asi_hazard(&m.object),
        Expression::ComputedMemberExpression(m) => expression_starts_with_asi_hazard(&m.object),
        Expression::TaggedTemplateExpression(t) => expression_starts_with_asi_hazard(&t.tag),
        Expression::BinaryExpression(b) => expression_starts_with_asi_hazard(&b.left),
        Expression::LogicalExpression(l) => expression_starts_with_asi_hazard(&l.left),
        Expression::ConditionalExpression(c) => expression_starts_with_asi_hazard(&c.test),
        Expression::SequenceExpression(s) => s
            .expressions
            .first()
            .is_some_and(expression_starts_with_asi_hazard),
        Expression::AssignmentExpression(a) => match &a.left {
            AssignmentTarget::ArrayAssignmentTarget(_) => true,
            AssignmentTarget::StaticMemberExpression(m) => {
                expression_starts_with_asi_hazard(&m.object)
            }
            AssignmentTarget::ComputedMemberExpression(m) => {
                expression_starts_with_asi_hazard(&m.object)
            }
            _ => false,
        },
        Expression::ChainExpression(c) => match &c.expression {
            ChainElement::CallExpression(call) => expression_starts_with_asi_hazard(&call.callee),
            ChainElement::StaticMemberExpression(m) => expression_starts_with_asi_hazard(&m.object),
            ChainElement::ComputedMemberExpression(m) => {
                expression_starts_with_asi_hazard(&m.object)
            }
            _ => false,
        },
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_strudel_quote_semantics_and_numbers() {
        let score =
            "register('myFn', x => x.gain(.5))\n$: s(\"bd*4\").bank('RolandTR909').lpf(1200)\n";
        let formatted = format_score(score, &FormatOptions::default()).expect("formats");
        assert!(formatted.contains("'myFn'"), "{formatted}");
        assert!(formatted.contains("s(\"bd*4\")"), "{formatted}");
        assert!(formatted.contains(".bank('RolandTR909')"), "{formatted}");
        assert!(formatted.contains(".gain(.5)"), "{formatted}");
        assert_eq!(
            format_score(&formatted, &FormatOptions::default()).expect("idempotent"),
            formatted
        );
    }

    #[test]
    fn wraps_long_chains_in_auto_and_breaks_chains_in_multiline() {
        let score = "$: s(\"bd*4\").gain(.8).lpf(1200)\n";
        let auto = format_score(score, &FormatOptions::default()).expect("auto");
        assert_eq!(auto, "$: s(\"bd*4\").gain(.8).lpf(1200)\n");

        let multiline = format_score(
            score,
            &FormatOptions {
                chain_style: ChainStyle::Multiline,
                ..FormatOptions::default()
            },
        )
        .expect("multiline");
        assert_eq!(multiline, "$: s(\"bd*4\")\n  .gain(.8)\n  .lpf(1200)\n");

        // Property reads and Math calls stay intact in multiline mode.
        let math = "const x = Math.max(1, 2)\n$: s(\"bd\").gain(x)\n";
        let formatted_math = format_score(
            math,
            &FormatOptions {
                chain_style: ChainStyle::Multiline,
                ..FormatOptions::default()
            },
        )
        .expect("math");
        assert!(
            formatted_math.contains("Math.max(1, 2)"),
            "{formatted_math}"
        );
        assert!(
            formatted_math.contains("$: s(\"bd\")\n  .gain(x)"),
            "{formatted_math}"
        );
    }

    #[test]
    fn lane_spacing_options_control_blank_lines_between_lanes() {
        let score = "$: s(\"bd\")\n$: s(\"hh\")\n";
        let one = format_score(score, &FormatOptions::default()).expect("one");
        assert_eq!(one, "$: s(\"bd\")\n\n$: s(\"hh\")\n");

        let none = format_score(
            "$: s(\"bd\")\n\n$: s(\"hh\")\n",
            &FormatOptions {
                blank_lines_between_lanes: LaneSpacing::None,
                ..FormatOptions::default()
            },
        )
        .expect("none");
        assert_eq!(none, "$: s(\"bd\")\n$: s(\"hh\")\n");

        let keep = format_score(
            "$: s(\"bd\")\n$: s(\"sd\")\n\n$: s(\"hh\")\n",
            &FormatOptions {
                blank_lines_between_lanes: LaneSpacing::Keep,
                ..FormatOptions::default()
            },
        )
        .expect("keep");
        assert_eq!(keep, "$: s(\"bd\")\n$: s(\"sd\")\n\n$: s(\"hh\")\n");
    }

    #[test]
    fn preserves_comments_headers_and_chain_comments() {
        let score = "// @title night drive\n// @by test\n\nsetcpm(120/4)\n\n$: s(\"bd*4\")\n  // keep it punchy\n  .gain(.8) // kick\n  .lpf(1200)\n";
        let formatted = format_score(score, &FormatOptions::default()).expect("formats");
        assert!(
            formatted.contains("// @title night drive\n// @by test\n\nsetcpm(120 / 4)"),
            "{formatted}"
        );
        assert!(formatted.contains("// keep it punchy"), "{formatted}");
        assert!(formatted.contains(".gain(.8) // kick"), "{formatted}");
        assert_eq!(
            format_score(&formatted, &FormatOptions::default()).expect("idempotent"),
            formatted
        );
    }

    #[test]
    fn guards_asi_hazards_when_semicolons_disabled() {
        let score = "const a = 1;\n(a + 2)\nconst b = 3;\n[1, 2].map(x => x)\n";
        let formatted = format_score(score, &FormatOptions::default()).expect("formats");
        assert!(formatted.contains("const a = 1;\n(a + 2)"), "{formatted}");
        assert!(formatted.contains("const b = 3;\n[1, 2]"), "{formatted}");
        assert_eq!(
            format_score(&formatted, &FormatOptions::default()).expect("idempotent"),
            formatted
        );
    }

    #[test]
    fn preserves_multiline_stack_and_supports_tabs_and_trailing_commas() {
        let score = "$: stack(\n  s(\"bd\"),\n  s(\"hh\")\n)\n";
        let tabs = format_score(
            score,
            &FormatOptions {
                use_tabs: true,
                trailing_commas: TrailingCommas::Multiline,
                ..FormatOptions::default()
            },
        )
        .expect("tabs");
        assert_eq!(tabs, "$: stack(\n\ts(\"bd\"),\n\ts(\"hh\"),\n)\n");

        let no_comma = format_score(
            score,
            &FormatOptions {
                trailing_commas: TrailingCommas::None,
                ..FormatOptions::default()
            },
        )
        .expect("no comma");
        assert_eq!(no_comma, "$: stack(\n  s(\"bd\"),\n  s(\"hh\")\n)\n");
    }

    #[test]
    fn refuses_syntax_errors() {
        assert!(format_score("$: s(\"bd\"", &FormatOptions::default()).is_err());
    }

    #[test]
    fn preserves_multiline_template_mini_notation_verbatim() {
        let score = "$: note(`\n  c3  e3  g3\n  d3  f3  a3\n`).s(\"piano\")\n";
        let formatted = format_score(score, &FormatOptions::default()).expect("formats");
        assert!(
            formatted.contains("`\n  c3  e3  g3\n  d3  f3  a3\n`"),
            "{formatted}"
        );
        assert_eq!(
            format_score(&formatted, &FormatOptions::default()).expect("idempotent"),
            formatted
        );
    }

    #[test]
    fn format_selection_formats_only_enclosing_root() {
        let source =
            "$: s(\"bd\").gain( 1 )\n$: s(\"hh\")\n  .gain(.4).lpf(1200)\n$: s(\"cp\").gain( 1 )\n";
        let multiline = FormatOptions {
            chain_style: ChainStyle::Multiline,
            ..FormatOptions::default()
        };
        assert_eq!(
            select(source, ".lpf", &multiline).expect("formats lane 2"),
            "$: s(\"bd\").gain( 1 )\n$: s(\"hh\")\n  .gain(.4)\n  .lpf(1200)\n$: s(\"cp\").gain( 1 )\n"
        );
    }

    /// Format with the caret at `needle` and return the edited score.
    fn select(
        source: &str,
        needle: &str,
        options: &FormatOptions,
    ) -> Result<String, ParseDiagnostic> {
        let caret = source.find(needle).expect("needle");
        let mut out = source.to_owned();
        if let Some(edit) = format_selection(source, caret..caret, options)? {
            out.replace_range(edit.range, &edit.replacement);
        }
        Ok(out)
    }

    /// Check each `(source, formatted)` pair, and that formatting again
    /// changes nothing.
    fn check_cases(cases: &[(&str, &str)]) {
        let options = FormatOptions::default();
        for &(source, expected) in cases {
            assert_eq!(
                format_score(source, &options).as_deref(),
                Ok(expected),
                "{source:?}"
            );
            assert_eq!(
                format_score(expected, &options).as_deref(),
                Ok(expected),
                "{source:?} again"
            );
        }
    }

    #[test]
    fn line_comments_never_take_the_code_after_them() {
        check_cases(&[
            (
                "const n = [\n  'c3', // root\n  'e3', // third\n  'g3'\n]\n",
                "const n = [\n  'c3', // root\n  'e3', // third\n  'g3',\n]\n",
            ),
            (
                "$: note(\"c e\", // x\n  1).s(\"saw\")\n",
                "$: note(\n  \"c e\", // x\n  1,\n)\n  .s(\"saw\")\n",
            ),
            ("f(1 // x\n, 2)\n", "f(\n  1, // x\n  2,\n)\n"),
            ("f(1, 2 // last\n)\n", "f(\n  1,\n  2, // last\n)\n"),
            (
                "foo({ a: 1 } // x\n/* y\nz */)\n",
                "foo({ a: 1 } // x\n/* y\nz */\n)\n",
            ),
            (
                "foo(() => { a() } // x\n// y\n)\n",
                "foo(() => {\n  a()\n} // x\n// y\n)\n",
            ),
        ]);
    }

    #[test]
    fn line_breaks_do_not_end_a_lane_early() {
        check_cases(&[
            (
                "const fast = true\n$: fast ? s(\"bd*4, hh*8\").gain(.8).room(.5) : s(\"bd*2, hh*4\").gain(.4).room(.2)\n$: s(\"cp\").lpf( 1 )\n",
                "const fast = true\n$: fast ? s(\"bd*4, hh*8\").gain(.8).room(.5) : s(\"bd*2, hh*4\").gain(.4).room(.2)\n\n$: s(\"cp\").lpf(1)\n",
            ),
            (
                "$: fastEnough ? s(\"bd*4, hh*8\").gain(.8).room(.5) : s(\"bd*2, hh*4\").gain(.4).room(.2)\n",
                "$: fastEnough ?\n  s(\"bd*4, hh*8\").gain(.8).room(.5) :\n  s(\"bd*2, hh*4\").gain(.4).room(.2)\n",
            ),
            // Inside brackets and outside lanes the operator starts the line.
            (
                "const pattern = fastEnough ? s(\"bd*4, hh*8\").gain(.8).room(.5) : s(\"bd*2\").gain(.4)\n",
                "const pattern = fastEnough\n  ? s(\"bd*4, hh*8\").gain(.8).room(.5)\n  : s(\"bd*2\").gain(.4)\n",
            ),
            (
                "$: s(\"bd, hh, cp, oh, sd, rim, lt, mt\")?.gain(.8)?.room(.5)?.lpf(1200)?.hpf( 200)\n",
                "$: s(\"bd, hh, cp, oh, sd, rim, lt, mt\")?.gain(.8)?.room(.5)?.lpf(1200)?.hpf(200)\n",
            ),
            // A lane does not end at a line break inside a comment.
            (
                "$: s(\"a\") /* x\ny */ ?.gain( 1)\n",
                "$: s(\n  \"a\",\n) /* x\ny */?.gain(1)\n",
            ),
            // These lanes already end at the line break.
            (
                "$: t\n? s( \"bd\") : s(\"hh\")\n",
                "$: t\n  ? s(\"bd\") :\n  s(\"hh\")\n",
            ),
            (
                "$: s(\"bd\")\n?.gain( .8 )\n",
                "$: s(\"bd\")\n  ?.gain(.8)\n",
            ),
        ]);
    }

    #[test]
    fn semicolons_stay_where_the_next_statement_would_join() {
        check_cases(&[
            (
                "if (x) foo();\n[1,2].forEach(f)\n",
                "if (x)\n  foo();\n[1, 2].forEach(f)\n",
            ),
            (
                "if (x) { a() } else b();\n(c)\n",
                "if (x) {\n  a()\n} else\n  b();\n(c)\n",
            ),
            (
                "for (const a of b) g(a);\n(function(){ h() })()\n",
                "for (const a of b)\n  g(a);\n(function() {\n  h()\n})()\n",
            ),
            (
                "while (a) for (;;) b();\n`c`.d()\n",
                "while (a)\n  for (;;)\n    b();\n`c`.d()\n",
            ),
            (
                "'use strict';\n[1,2].forEach(f)\n",
                "'use strict';\n[1, 2].forEach(f)\n",
            ),
            (
                "function f() { 'use strict'; (a)() }\n",
                "function f() {\n  'use strict';\n  (a)()\n}\n",
            ),
            ("foo;\n[a][0]++\n", "foo;\n[a][0]++\n"),
            ("a;\n(x, y) => x\n", "a;\n(x, y) => x\n"),
            ("a;\n(x) => x\n", "a\nx => x\n"),
            ("do x(); while (y)\nz()\n", "do\n  x()\nwhile (y)\nz()\n"),
        ]);
    }

    #[test]
    fn a_formatted_selection_does_not_join_the_code_after_it() {
        let options = FormatOptions::default();
        for (source, needle, expected) in [
            (
                "const a =  b;\n[1,2].forEach(f)\n",
                "const",
                "const a = b;\n[1,2].forEach(f)\n",
            ),
            (
                "setcpm(120 ); // tempo\n\n// next\n(function(){})()\n",
                "setcpm",
                "setcpm(120); // tempo\n\n// next\n(function(){})()\n",
            ),
            ("const a =  b;\nc()\n", "const", "const a = b\nc()\n"),
        ] {
            let edited = select(source, needle, &options).expect("formats");
            assert_eq!(edited, expected, "{source:?}");
            assert_eq!(select(&edited, needle, &options), Ok(edited), "{source:?}");
        }

        let source = "a( ); b()\n";
        let edit = format_selection(source, 0..3, &options)
            .expect("formats")
            .expect("edit");
        assert_eq!((edit.range, edit.replacement.as_str()), (0..5, "a();"));
    }

    #[test]
    fn empty_statement_bodies_stay() {
        check_cases(&[
            ("if (a);\nfoo()\n", "if (a);\nfoo()\n"),
            ("if (a); else b()\n", "if (a);\nelse\n  b()\n"),
            ("if (a) b(); else;\nc()\n", "if (a)\n  b()\nelse;\nc()\n"),
            ("drums: ;\n$: s(\"bd\")\n", "drums: ;\n\n$: s(\"bd\")\n"),
            ("a();;\nb()\n", "a()\nb()\n"),
        ]);
    }

    #[test]
    fn comments_inside_expressions_stay_with_their_operand() {
        check_cases(&[
            (
                "const drums =\n  // `bd hh`\n  `bd sd`\n$: s(drums)\n",
                "const drums =\n  // `bd hh`\n  `bd sd`\n$: s(drums)\n",
            ),
            (
                "x = cond // qq\n ? `a` : `b`\n",
                "x = cond\n  ? // qq\n  `a`\n  : `b`\n",
            ),
            (
                "x = { a // qq\n : `q` }\n",
                "x = {\n  a: // qq\n    `q`,\n}\n",
            ),
            ("x = /* c */ class {}\n", "x = /* c */ class {}\n"),
            (
                "const x = /* mini-off */ \"a b\" /* mini-on */\n$: s(\"bd\").label(x)\n",
                "const x = /* mini-off */ \"a b\" /* mini-on */\n$: s(\"bd\").label(x)\n",
            ),
            (
                "const f = () => {\n  return /* c */ x\n}\n",
                "const f = () => {\n  return /* c */ x\n}\n",
            ),
            (
                "const f = x => (\n  // double\n  x.fast(2) // end\n)\n",
                "const f = x => (\n  // double\n  x.fast(2) // end\n)\n",
            ),
            (
                "switch (a) { case 1: // one\n b() // two\n }\n",
                "switch (a) {\n  case 1:\n    // one\n    b() // two\n}\n",
            ),
        ]);
    }

    #[test]
    fn numbers_imports_and_the_first_line_stay() {
        check_cases(&[
            ("1  .fast(2)\n", "1 .fast(2)\n"),
            ("1..fast( 2)\n", "1..fast(2)\n"),
            (
                "import x from 'y' with { type: 'json' }\na( )\n",
                "import x from 'y' with { type: 'json' }\na()\n",
            ),
            (
                "#!/usr/bin/env rustel\n$: s( \"bd\")\n",
                "#!/usr/bin/env rustel\n$: s(\"bd\")\n",
            ),
        ]);
    }

    #[test]
    fn a_selection_in_a_broken_score_is_left_unchanged() {
        for (source, needle) in [
            ("$: note(`\nbd*4\n`).s(\"piano\"\n", "bd*4"),
            ("$: s(`\nbd(3,8)\n`).gain(1\n", "bd(3"),
            ("$: s(\"bd\").gain( 1 )\n$: s(\"broken\"\n", "gain"),
        ] {
            assert!(
                select(source, needle, &FormatOptions::default()).is_err(),
                "{source:?}"
            );
        }
    }

    #[test]
    fn the_meaning_check_allows_layout_and_refuses_changes() {
        for (source, same) in [
            ("a();\n(x) => x;", "a()\nx => x"),
            ("f(1, 2)", "f(\n  1,\n  2,\n)"),
            ("new Foo", "new Foo()"),
            ("f(1) /* a\r\nb */", "f(1)\n/* a\nb */\n"),
            ("$: s(\"bd\") .gain(1);", "$: s(\"bd\")\n  .gain(1)\n"),
            (
                "import /* mini-off */ 'a' // mini-on",
                "import 'a' /* mini-off */ // mini-on",
            ),
            ("x = a / b / /c'/g", "x =\n  a / b / /c'/g"),
        ] {
            assert_eq!(
                check_meaning(source, same),
                Ok(()),
                "{source:?} -> {same:?}"
            );
        }
        for (what, source, changed) in [
            ("syntax error", "f(1, // x\n2)", "f(1, // x 2)"),
            ("joined statements", "a;\n[b].c()", "a\n[b].c()"),
            ("lost comment", "// x\na()", "a()"),
            ("joined comments", "a() // x\n// y", "a() // x // y"),
            ("comment order", "a() // x\n// y", "a() // y\n// x"),
            ("quote", "f(\"a b\")", "f('a b')"),
            ("template text", "f(`a  b`)", "f(`a b`)"),
            ("number spelling", "f(.5)", "f(0.5)"),
            (
                "mini-off scope",
                "x = /* mini-off */ \"a b\"",
                "x = \"a b\" /* mini-off */",
            ),
            (
                "lane end at `?.`",
                "$: s(\"bd\")?.gain(1)",
                "$: s(\"bd\")\n?.gain(1)",
            ),
            (
                "lane end at `?`",
                "$: a ? s(\"b\") : c",
                "$: a\n? s(\"b\")\n: c",
            ),
            ("body", "if (a);\nb()", "if (a)\nb()"),
            ("first line", "#!rustel\na()", "a()"),
        ] {
            assert!(check_meaning(source, changed).is_err(), "{what}");
        }
    }

    #[test]
    fn format_selection_handles_multi_lane_selection_blank_line_and_select_all() {
        let source = "$: s(\"a\")\n$: s(\"b\").gain(1)\n$: s(\"c\").gain(2)\n$: s(\"d\")\n";
        let start = source.find("$: s(\"b\")").unwrap();
        let end = source.find("$: s(\"d\")").unwrap();
        let edit = format_selection(source, start..end, &FormatOptions::default())
            .expect("multi-lane")
            .expect("edit");
        let mut out = source.to_owned();
        out.replace_range(edit.range, &edit.replacement);
        assert_eq!(
            out,
            "$: s(\"a\")\n$: s(\"b\").gain(1)\n\n$: s(\"c\").gain(2)\n$: s(\"d\")\n"
        );

        // Blank line returns None.
        let with_blank = "$: s(\"a\")\n\n$: s(\"b\")\n";
        let blank_at = with_blank.find("\n\n").unwrap() + 1;
        assert_eq!(
            format_selection(with_blank, blank_at..blank_at, &FormatOptions::default())
                .expect("blank"),
            None
        );

        // Full selection formats whole file.
        let full = format_selection(source, 0..source.len(), &FormatOptions::default())
            .expect("full")
            .expect("edit");
        assert_eq!(full.range, 0..source.len());
        assert_eq!(
            full.replacement,
            "$: s(\"a\")\n\n$: s(\"b\").gain(1)\n\n$: s(\"c\").gain(2)\n\n$: s(\"d\")\n"
        );
    }

    #[test]
    fn format_selection_handles_multiline_js_root_and_inline_comment() {
        let source = "const a = 1\n  +   2 // sum\n$: s(\"bd\").gain( .8 )\n";
        let caret = source.find("+   2").unwrap();
        let edit = format_selection(source, caret..caret, &FormatOptions::default())
            .expect("formats const root")
            .expect("edit");
        let mut out = source.to_owned();
        out.replace_range(edit.range, &edit.replacement);
        assert_eq!(out, "const a = 1 + 2 // sum\n$: s(\"bd\").gain( .8 )\n");
    }
}
