//! Stack and unstack score lanes from a text selection or caret position.
//!
//! Shares the transpiler's top-level statement scanner ([`crate::scan_statements`])
//! and `oxc_parser` so lane boundaries, muted labels (`_`), anonymous `$` labels,
//! multi-line method chains, and comments follow the exact rules the runtime uses.

use std::ops::Range;

use oxc_allocator::Allocator;
use oxc_ast::ast::{Argument, CallExpression, ChainElement, Expression, Statement};
use oxc_parser::{ParseOptions, Parser};
use oxc_span::{GetSpan, SourceType};

use crate::format::{FormatOptions, LaneSpacing, TrailingCommas};
use crate::{
    RegexLiteralRanges, Scanned, has_code_slash, label_has_code, scan_statements,
    split_trailing_trivia,
};

/// Which stack/unstack refactoring is available for the current selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaneStackKind {
    /// Fold `count` separate lanes into one `stack(...)` lane.
    StackLanes { count: usize },
    /// Extract `selected` voice(s) out of a `total`-voice `stack(...)` lane
    /// into separate lanes while keeping the remaining voices stacked.
    UnstackSelected { selected: usize, total: usize },
    /// Split all `count` voices of a `stack(...)` or `.stack(...)` lane into
    /// separate lanes.
    UnstackAll { count: usize },
}

/// A ready-to-apply source edit that stacks or unstacks score lanes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaneStackAction {
    pub kind: LaneStackKind,
    /// Exact UTF-8 byte range in `source` to replace.
    pub range: Range<usize>,
    /// Replacement source text formatted according to [`FormatOptions`].
    pub replacement: String,
}

/// Fast per-frame check for whether [`lane_stack_actions`] has at least one
/// offer at `selection`.
pub fn has_lane_stack_action(source: &str, selection: Range<usize>) -> bool {
    let (start, end) = clamp_selection(source, selection);
    if start == end && !source.contains("stack(") {
        return false;
    }
    !lane_stack_actions(source, start..end, &FormatOptions::default()).is_empty()
}

/// Inspect `source` at `selection` (`start..end`, empty for a bare caret) and
/// return the available lane stack/unstack edits, most specific first.
pub fn lane_stack_actions(
    source: &str,
    selection: Range<usize>,
    options: &FormatOptions,
) -> Vec<LaneStackAction> {
    if crate::check_nesting(source).is_err() {
        return Vec::new();
    }
    let (sel_start, sel_end) = clamp_selection(source, selection);
    let options = options.normalized();
    let run = move |source: &str| lane_stack_actions_here(source, sel_start..sel_end, options);
    if has_code_slash(source) {
        crate::on_parse_stack(source, run).unwrap_or_default()
    } else {
        run(source)
    }
}

fn lane_stack_actions_here(
    source: &str,
    selection: Range<usize>,
    options: FormatOptions,
) -> Vec<LaneStackAction> {
    let regexes_are_present = !RegexLiteralRanges::parse(source).0.is_empty();
    let statements = scan_statements(source, regexes_are_present);
    if statements.is_empty() {
        return Vec::new();
    }
    let is_lane =
        |stmt: &Scanned| stmt.colon.is_some() && label_has_code(source, stmt, regexes_are_present);
    let is_comment_only = |stmt: &Scanned| {
        stmt.colon.is_none()
            && split_trailing_trivia(&source[stmt.start..stmt.end], regexes_are_present)
                .0
                .trim()
                .is_empty()
    };
    let end_with_semi = |stmt: &Scanned| -> usize {
        if source.as_bytes().get(stmt.end) == Some(&b';') {
            stmt.end + 1
        } else {
            stmt.end
        }
    };

    if selection.start < selection.end {
        // Non-empty selection: find code statements strictly overlapping the
        // band so linewise selections ending on a trailing `\n` never grab the
        // next line, and standalone comment lines between lanes are preserved.
        let touched: Vec<&Scanned> = statements
            .iter()
            .filter(|stmt| {
                !is_comment_only(stmt)
                    && selection.start < end_with_semi(stmt)
                    && stmt.start < selection.end
            })
            .collect();
        if touched.len() >= 2 && touched.iter().all(|stmt| is_lane(stmt)) {
            if let Some(action) = build_stack_action(source, &touched, regexes_are_present, options)
            {
                return vec![action];
            }
            return Vec::new();
        }
        if touched.len() == 1 && is_lane(touched[0]) {
            return build_unstack_actions(
                source,
                touched[0],
                selection,
                regexes_are_present,
                options,
            );
        }
        return Vec::new();
    }

    // Empty selection (caret): offer unstacking when the caret sits on a
    // `stack(...)` or `.stack(...)` lane.
    let caret = selection.start;
    let target = statements.iter().find(|stmt| {
        if !is_lane(stmt) {
            return false;
        }
        let end = end_with_semi(stmt);
        if stmt.start <= caret && caret <= end {
            return true;
        }
        // Also match when the caret rests on trailing whitespace of the lane's
        // final line right after `end`.
        caret > end
            && source
                .get(end..caret)
                .is_some_and(|gap| !gap.contains('\n') && gap.trim().is_empty())
    });
    match target {
        Some(stmt) => build_unstack_actions(source, stmt, selection, regexes_are_present, options),
        None => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Stacking multiple lanes into one `stack(...)`
// ---------------------------------------------------------------------------

fn build_stack_action(
    source: &str,
    lanes: &[&Scanned],
    regexes_are_present: bool,
    options: FormatOptions,
) -> Option<LaneStackAction> {
    if lanes.len() < 2 {
        return None;
    }
    let first = lanes.first()?;
    let last = lanes.last()?;
    let range_start = first.start;
    let range_end = statement_end_with_semi(source, last);

    let labels: Vec<&str> = lanes
        .iter()
        .map(|stmt| &source[stmt.start..stmt.name_end])
        .collect();
    let all_muted = labels.iter().all(|label| is_muted_label(label));
    let result_label = choose_stacked_label(&labels, all_muted);

    let indent = options.indent_unit();
    let trailing_comma = options.trailing_commas == TrailingCommas::Multiline;

    // Identify the index of the last uncommented voice so trailing-comma rules
    // stay exact even when muted lanes sit at the end of a mixed selection.
    let last_active_idx = if all_muted {
        Some(lanes.len() - 1)
    } else {
        labels.iter().rposition(|label| !is_muted_label(label))
    };

    let mut lines: Vec<String> = Vec::new();
    let mut prev_end = range_start;

    for (idx, stmt) in lanes.iter().enumerate() {
        // Preserve any standalone comments sitting between consecutive lanes.
        if idx > 0 {
            let between = &source[prev_end..stmt.start];
            for comment_line in between.lines() {
                let trimmed = comment_line.trim();
                if !trimmed.is_empty() {
                    lines.push(format!("{indent}{trimmed}"));
                }
            }
        }

        let raw_body = &source[stmt.body_start..stmt.end];
        let (code_part, trivia_part) = split_trailing_trivia(raw_body, regexes_are_present);
        let code_clean = code_part.trim().trim_end_matches(';').trim_end();
        let trailing_comment = extract_trailing_comment(trivia_part);

        let comment_out = !all_muted && is_muted_label(labels[idx]);
        let dedented = dedent_body(code_clean);

        if comment_out {
            // Keep muted lanes silent inside an active `stack(...)` by
            // commenting their lines out rather than unmuting them. Include a
            // comma inside the comment so uncommenting the line yields valid JS.
            let body_lines: Vec<&str> = dedented.lines().collect();
            let comment_comma = if idx + 1 < lanes.len() || trailing_comma {
                ","
            } else {
                ""
            };
            for (line_idx, line) in body_lines.iter().enumerate() {
                let is_last_line = line_idx + 1 == body_lines.len();
                let comma = if is_last_line { comment_comma } else { "" };
                let suffix = if is_last_line {
                    if let Some(comment) = trailing_comment {
                        format!(" {comment}")
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                };
                if line.is_empty() {
                    lines.push(format!("{indent}//"));
                } else {
                    lines.push(format!("{indent}// {line}{comma}{suffix}"));
                }
            }
        } else {
            let need_comma = match last_active_idx {
                Some(last_idx) if idx < last_idx => true,
                Some(last_idx) if idx == last_idx => trailing_comma,
                _ => false,
            };
            let body_lines: Vec<&str> = dedented.lines().collect();
            for (line_idx, line) in body_lines.iter().enumerate() {
                let mut out_line = if line.is_empty() {
                    String::new()
                } else {
                    format!("{indent}{line}")
                };
                if line_idx + 1 == body_lines.len() {
                    if need_comma {
                        out_line.push(',');
                    }
                    if let Some(comment) = trailing_comment {
                        out_line.push(' ');
                        out_line.push_str(comment);
                    }
                }
                lines.push(out_line);
            }
        }

        prev_end = statement_end_with_semi(source, stmt);
    }

    let semi = if options.semicolons { ";" } else { "" };
    let replacement = format!("{result_label}: stack(\n{}\n){semi}", lines.join("\n"));
    if !parses_cleanly(&replacement) {
        return None;
    }

    Some(LaneStackAction {
        kind: LaneStackKind::StackLanes { count: lanes.len() },
        range: range_start..range_end,
        replacement,
    })
}

fn choose_stacked_label(labels: &[&str], all_muted: bool) -> String {
    let relevant = labels
        .iter()
        .copied()
        .filter(|label| all_muted || !is_muted_label(label));
    let mut named: Option<&str> = None;
    let mut distinct_named = false;
    for label in relevant {
        let bare = label.trim_matches('_');
        if bare == "$" || bare.is_empty() {
            continue;
        }
        match named {
            None => named = Some(label),
            Some(prev) if prev.trim_matches('_') == bare => {}
            Some(_) => {
                distinct_named = true;
                break;
            }
        }
    }
    if !distinct_named && let Some(chosen) = named {
        if all_muted && !is_muted_label(chosen) {
            return format!("_{chosen}");
        }
        return chosen.to_owned();
    }
    if all_muted {
        "_$".to_owned()
    } else {
        "$".to_owned()
    }
}

// ---------------------------------------------------------------------------
// Unstacking a `stack(...)` or `.stack(...)` lane
// ---------------------------------------------------------------------------

struct ExtractedVoice {
    /// Byte span of the voice expression relative to `body_code`.
    span: Range<usize>,
    /// Whether attaching a trailing `.method()` requires wrapping this voice in `(...)`.
    needs_parens_for_member: bool,
    /// Leading comments that sit before this voice inside `stack(...)`.
    leading_comments: Vec<String>,
    /// Trailing same-line comment sitting after this voice inside `stack(...)`.
    trailing_comment: Option<String>,
}

struct StackDecomposition {
    /// Byte offset inside `body_code` where the `stack(...)` arguments start
    /// (just after `(`), used to detect partial argument selection.
    args_open_offset: usize,
    /// Voices in source order.
    voices: Vec<ExtractedVoice>,
    /// Trailing method/member chain text after the stack call (empty if none).
    tail_chain: String,
    /// Dangling comments after the last voice inside `stack(...)`.
    dangling_comments: Vec<String>,
}

fn build_unstack_actions(
    source: &str,
    stmt: &Scanned,
    selection: Range<usize>,
    regexes_are_present: bool,
    options: FormatOptions,
) -> Vec<LaneStackAction> {
    let range_start = stmt.start;
    let range_end = statement_end_with_semi(source, stmt);
    let orig_label = &source[stmt.start..stmt.name_end];
    let raw_body = &source[stmt.body_start..stmt.end];
    let (code_part, trivia_part) = split_trailing_trivia(raw_body, regexes_are_present);
    let code_trimmed = code_part.trim_end().trim_end_matches(';').trim_end();
    let lane_trailing_comment = extract_trailing_comment(trivia_part);

    let Some(decomp) = decompose_stack_body(code_trimmed, options) else {
        return Vec::new();
    };
    if decomp.voices.is_empty() {
        return Vec::new();
    }

    let body_base = stmt.body_start;
    let lane_sep = match options.blank_lines_between_lanes {
        LaneSpacing::One => "\n\n",
        LaneSpacing::None | LaneSpacing::Keep => "\n",
    };
    let semi = if options.semicolons { ";" } else { "" };
    let unstacked_label = safe_unstacked_label(orig_label, decomp.voices.len());

    let mut actions = Vec::new();

    // Check for partial selection of a subset of voices inside `stack(a, b, c, ...)`.
    if selection.start < selection.end && decomp.voices.len() >= 3 {
        let abs_args_open = body_base + decomp.args_open_offset;
        if selection.start >= abs_args_open {
            let selected_indices: Vec<usize> = decomp
                .voices
                .iter()
                .enumerate()
                .filter(|(_, voice)| {
                    let v_start = body_base + voice.span.start;
                    let v_end = body_base + voice.span.end;
                    selection.start < v_end && v_start < selection.end
                })
                .map(|(idx, _)| idx)
                .collect();
            let remaining_count = decomp.voices.len().saturating_sub(selected_indices.len());
            // Only offer partial extraction when at least 2 voices remain stacked;
            // otherwise extracting leaves 1 voice and is identical to UnstackAll.
            if !selected_indices.is_empty() && remaining_count >= 2 {
                let remaining_indices: Vec<usize> = (0..decomp.voices.len())
                    .filter(|idx| !selected_indices.contains(idx))
                    .collect();
                let stacked_part = format_remaining_stack(
                    orig_label,
                    code_trimmed,
                    &decomp,
                    &remaining_indices,
                    lane_trailing_comment,
                    options,
                );
                let extracted_label = safe_unstacked_label(orig_label, 2);
                let mut blocks = vec![stacked_part];
                for &idx in &selected_indices {
                    blocks.push(format_voice_as_lane(
                        &extracted_label,
                        code_trimmed,
                        &decomp.voices[idx],
                        &decomp.tail_chain,
                        semi,
                    ));
                }
                let replacement = blocks.join(lane_sep);
                if parses_cleanly(&replacement) {
                    actions.push(LaneStackAction {
                        kind: LaneStackKind::UnstackSelected {
                            selected: selected_indices.len(),
                            total: decomp.voices.len(),
                        },
                        range: range_start..range_end,
                        replacement,
                    });
                }
            }
        }
    }

    // Full unstack of all voices into separate lanes.
    let mut blocks: Vec<String> = Vec::with_capacity(decomp.voices.len());
    for (idx, voice) in decomp.voices.iter().enumerate() {
        let mut block = format_voice_as_lane(
            &unstacked_label,
            code_trimmed,
            voice,
            &decomp.tail_chain,
            semi,
        );
        if idx + 1 == decomp.voices.len() {
            if let Some(comment) = lane_trailing_comment
                && !block.lines().last().is_some_and(|l| l.contains("//"))
            {
                block.push(' ');
                block.push_str(comment);
            }
            for comment in &decomp.dangling_comments {
                block.push('\n');
                block.push_str(comment);
            }
        }
        blocks.push(block);
    }
    let replacement = blocks.join(lane_sep);
    if parses_cleanly(&replacement) {
        actions.push(LaneStackAction {
            kind: LaneStackKind::UnstackAll {
                count: decomp.voices.len(),
            },
            range: range_start..range_end,
            replacement,
        });
    }

    actions
}

fn decompose_stack_body(body_code: &str, options: FormatOptions) -> Option<StackDecomposition> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, body_code, SourceType::mjs())
        .with_options(ParseOptions {
            preserve_parens: true,
            ..ParseOptions::default()
        })
        .parse();
    if parsed.panicked || !parsed.diagnostics.is_empty() || parsed.program.body.len() != 1 {
        return None;
    }
    let Statement::ExpressionStatement(expr_stmt) = &parsed.program.body[0] else {
        return None;
    };

    // Peel outer method/member calls to find the underlying `stack(...)` or `.stack(...)`.
    let mut current = &expr_stmt.expression;
    let mut stack_call: Option<(&CallExpression<'_>, bool)> = None;
    loop {
        match current {
            Expression::ParenthesizedExpression(paren) => {
                current = &paren.expression;
            }
            Expression::ChainExpression(chain) => match &chain.expression {
                ChainElement::CallExpression(call) => {
                    if let Some(found) = classify_stack_call(call) {
                        stack_call = Some(found);
                        break;
                    }
                    match &call.callee {
                        Expression::StaticMemberExpression(m) => current = &m.object,
                        Expression::ComputedMemberExpression(m) => current = &m.object,
                        _ => break,
                    }
                }
                ChainElement::StaticMemberExpression(m) => current = &m.object,
                ChainElement::ComputedMemberExpression(m) => current = &m.object,
                _ => break,
            },
            Expression::CallExpression(call) => {
                if let Some(found) = classify_stack_call(call) {
                    stack_call = Some(found);
                    break;
                }
                match &call.callee {
                    Expression::StaticMemberExpression(m) => current = &m.object,
                    Expression::ComputedMemberExpression(m) => current = &m.object,
                    _ => break,
                }
            }
            Expression::StaticMemberExpression(m) => current = &m.object,
            Expression::ComputedMemberExpression(m) => current = &m.object,
            _ => break,
        }
    }

    let (call, is_method) = stack_call?;
    if call.arguments.is_empty()
        || call
            .arguments
            .iter()
            .any(|arg| matches!(arg, Argument::SpreadElement(_)))
    {
        return None;
    }

    let call_end = call.span.end as usize;
    let raw_tail = body_code.get(call_end..)?.trim_end();
    // Handle `(...)` wrapping around the stack call itself, e.g. `(stack(a, b)).gain(.8)`.
    let tail_after_paren = raw_tail.strip_prefix(')').unwrap_or(raw_tail);
    let tail_chain = normalize_tail_chain(tail_after_paren, options);

    let comments = &parsed.program.comments;
    let mut raw_voices: Vec<(Range<usize>, bool)> = Vec::new();
    let args_open_offset = if is_method {
        let Expression::StaticMemberExpression(member) = &call.callee else {
            return None;
        };
        let obj_span = member.object.span();
        raw_voices.push((
            obj_span.start as usize..obj_span.end as usize,
            needs_parens_for_member(&member.object),
        ));
        member.object.span().start as usize
    } else {
        body_code
            .get(call.callee.span().end as usize..call.span.end as usize)
            .and_then(|s| s.find('('))
            .map_or(call.callee.span().end as usize, |i| {
                call.callee.span().end as usize + i + 1
            })
    };

    for arg in &call.arguments {
        let expr = arg.as_expression()?;
        let span = expr.span();
        raw_voices.push((
            span.start as usize..span.end as usize,
            needs_parens_for_member(expr),
        ));
    }

    // Attach comments inside `stack(...)` to the voices they belong to.
    let mut comment_cursor = 0usize;
    while comment_cursor < comments.len()
        && (comments[comment_cursor].span.end as usize) <= args_open_offset
    {
        comment_cursor += 1;
    }

    let mut voices = Vec::with_capacity(raw_voices.len());
    for (idx, (span, needs_parens)) in raw_voices.iter().enumerate() {
        let mut leading = Vec::new();
        while comment_cursor < comments.len()
            && (comments[comment_cursor].span.end as usize) <= span.start
        {
            let c = &comments[comment_cursor];
            leading.push(
                body_code[c.span.start as usize..c.span.end as usize]
                    .trim()
                    .to_owned(),
            );
            comment_cursor += 1;
        }
        // Advance past any comments that live inside the voice expression itself.
        while comment_cursor < comments.len()
            && (comments[comment_cursor].span.end as usize) <= span.end
        {
            comment_cursor += 1;
        }
        let next_start = raw_voices
            .get(idx + 1)
            .map_or(call_end, |(next_span, _)| next_span.start);
        let mut trailing = None;
        if comment_cursor < comments.len() {
            let c = &comments[comment_cursor];
            let c_start = c.span.start as usize;
            let c_end = c.span.end as usize;
            if c_start >= span.end
                && c_end <= next_start
                && !body_code[span.end..c_start].contains('\n')
            {
                trailing = Some(body_code[c_start..c_end].trim().to_owned());
                comment_cursor += 1;
            }
        }
        voices.push(ExtractedVoice {
            span: span.clone(),
            needs_parens_for_member: *needs_parens,
            leading_comments: leading,
            trailing_comment: trailing,
        });
    }

    let mut dangling_comments = Vec::new();
    while comment_cursor < comments.len()
        && (comments[comment_cursor].span.end as usize) <= call_end
    {
        let c = &comments[comment_cursor];
        dangling_comments.push(
            body_code[c.span.start as usize..c.span.end as usize]
                .trim()
                .to_owned(),
        );
        comment_cursor += 1;
    }

    Some(StackDecomposition {
        args_open_offset,
        voices,
        tail_chain,
        dangling_comments,
    })
}

fn classify_stack_call<'a>(call: &'a CallExpression<'a>) -> Option<(&'a CallExpression<'a>, bool)> {
    match &call.callee {
        Expression::Identifier(id) if id.name == "stack" => Some((call, false)),
        Expression::StaticMemberExpression(member) if member.property.name == "stack" => {
            Some((call, true))
        }
        _ => None,
    }
}

fn format_voice_as_lane(
    label: &str,
    body_code: &str,
    voice: &ExtractedVoice,
    tail_chain: &str,
    semi: &str,
) -> String {
    let mut out = String::new();
    for comment in &voice.leading_comments {
        out.push_str(comment);
        out.push('\n');
    }
    let raw_voice = body_code[voice.span.clone()].trim();
    let dedented = dedent_body(raw_voice);
    out.push_str(label);
    out.push_str(": ");
    if !tail_chain.is_empty() && voice.needs_parens_for_member {
        out.push('(');
        out.push_str(&dedented);
        out.push(')');
    } else {
        out.push_str(&dedented);
    }
    out.push_str(tail_chain);
    out.push_str(semi);
    if let Some(comment) = &voice.trailing_comment {
        out.push(' ');
        out.push_str(comment);
    }
    out
}

fn format_remaining_stack(
    orig_label: &str,
    body_code: &str,
    decomp: &StackDecomposition,
    remaining_indices: &[usize],
    lane_trailing_comment: Option<&str>,
    options: FormatOptions,
) -> String {
    let indent = options.indent_unit();
    let trailing_comma = options.trailing_commas == TrailingCommas::Multiline;
    let semi = if options.semicolons { ";" } else { "" };

    let mut lines = Vec::new();
    for (pos, &idx) in remaining_indices.iter().enumerate() {
        let voice = &decomp.voices[idx];
        for comment in &voice.leading_comments {
            lines.push(format!("{indent}{comment}"));
        }
        let dedented = dedent_body(body_code[voice.span.clone()].trim());
        let body_lines: Vec<&str> = dedented.lines().collect();
        let need_comma = pos + 1 < remaining_indices.len() || trailing_comma;
        for (line_idx, line) in body_lines.iter().enumerate() {
            let mut out_line = if line.is_empty() {
                String::new()
            } else {
                format!("{indent}{line}")
            };
            if line_idx + 1 == body_lines.len() {
                if need_comma {
                    out_line.push(',');
                }
                if let Some(comment) = &voice.trailing_comment {
                    out_line.push(' ');
                    out_line.push_str(comment);
                }
            }
            lines.push(out_line);
        }
    }
    for comment in &decomp.dangling_comments {
        lines.push(format!("{indent}{comment}"));
    }
    let mut out = format!(
        "{orig_label}: stack(\n{}\n){}{semi}",
        lines.join("\n"),
        decomp.tail_chain
    );
    if let Some(comment) = lane_trailing_comment {
        out.push(' ');
        out.push_str(comment);
    }
    out
}

/// Safe label for unstacked lanes following `crates/jsruntime/src/install/repl/lanes.rs`:
/// - Labels containing `$` (`$:`, `_$:`, `$drums:`, `_$drums:`) receive unique
///   suffixes at runtime, so keeping them preserves every voice.
/// - Non-`$` named labels (`drums:`, `_drums:`) overwrite earlier lanes with the
///   same name, so when splitting into 2+ lanes we emit `$` (or `_$` when muted).
fn safe_unstacked_label(orig_label: &str, count: usize) -> String {
    if count <= 1 || orig_label.contains('$') {
        return orig_label.to_owned();
    }
    if is_muted_label(orig_label) {
        "_$".to_owned()
    } else {
        "$".to_owned()
    }
}

fn is_muted_label(label: &str) -> bool {
    label.starts_with('_') || label.ends_with('_')
}

fn statement_end_with_semi(source: &str, stmt: &Scanned) -> usize {
    if source.as_bytes().get(stmt.end) == Some(&b';') {
        stmt.end + 1
    } else {
        stmt.end
    }
}

fn extract_trailing_comment(trivia: &str) -> Option<&str> {
    let trimmed = trivia.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// Strip common leading indentation from continuation lines of a multi-line
/// expression while preserving relative indentation inside the expression.
fn dedent_body(code: &str) -> String {
    let lines: Vec<&str> = code.lines().collect();
    if lines.len() <= 1 {
        return code.trim().to_owned();
    }
    // Continuation lines (from line 1 onward) often carry outer `stack(...)`
    // indentation; remove the minimum common prefix so nested chains keep their
    // own indentation relative to line 0.
    let min_indent = lines[1..]
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start_matches([' ', '\t']).len())
        .min()
        .unwrap_or(0);

    // If continuation lines are indented by a single indent step relative to
    // line 0 (for example `$: s("bd")\n  .gain(.8)`), keep that step intact
    // when it is only 1 level deep, and only strip extra outer stack indent
    // when continuation lines start deeper than line 0's own continuation.
    let first_line_trimmed = lines[0].trim();
    // Detect whether line 1 starts with a method chain dot (`.foo`) that was
    // indented inside `stack(...)` by 2 levels (`    .gain`) vs 1 level (`  .gain`).
    let strip = if lines[1..]
        .iter()
        .find(|line| !line.trim().is_empty())
        .is_some_and(|line| line.trim_start().starts_with('.'))
    {
        // Keep one indent level (`2` spaces or `1` tab) if continuation was
        // indented deeper, so `$: s("bd")\n  .gain(.8)` keeps its hanging dot.
        let first_cont = lines[1..]
            .iter()
            .find(|line| !line.trim().is_empty())
            .copied()
            .unwrap_or("");
        if first_cont.starts_with("\t\t") {
            min_indent.saturating_sub(1)
        } else if min_indent >= 4 {
            min_indent - 2
        } else {
            0
        }
    } else {
        min_indent
    };

    let mut out = String::with_capacity(code.len());
    out.push_str(first_line_trimmed);
    for line in &lines[1..] {
        out.push('\n');
        if line.trim().is_empty() {
            continue;
        }
        let drop = strip.min(line.len() - line.trim_start_matches([' ', '\t']).len());
        out.push_str(&line[drop..]);
    }
    out
}

fn normalize_tail_chain(tail: &str, options: FormatOptions) -> String {
    if tail.trim().is_empty() {
        return String::new();
    }
    if !tail.contains('\n') {
        return tail.trim_start().to_owned();
    }
    let indent = options.indent_unit();
    let mut out = String::new();
    for (idx, line) in tail.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if idx == 0 && !tail.starts_with('\n') && !tail.starts_with("\r\n") {
            out.push_str(trimmed);
        } else {
            out.push('\n');
            out.push_str(&indent);
            out.push_str(trimmed);
        }
    }
    out
}

fn needs_parens_for_member(expr: &Expression<'_>) -> bool {
    matches!(
        expr,
        Expression::ArrowFunctionExpression(_)
            | Expression::AssignmentExpression(_)
            | Expression::BinaryExpression(_)
            | Expression::ConditionalExpression(_)
            | Expression::LogicalExpression(_)
            | Expression::SequenceExpression(_)
            | Expression::UnaryExpression(_)
            | Expression::UpdateExpression(_)
            | Expression::AwaitExpression(_)
            | Expression::YieldExpression(_)
    )
}

fn clamp_selection(source: &str, selection: Range<usize>) -> (usize, usize) {
    let mut start = selection.start.min(source.len());
    let mut end = selection.end.min(source.len());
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

fn parses_cleanly(source: &str) -> bool {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, SourceType::mjs()).parse();
    !parsed.panicked && parsed.diagnostics.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(source: &str, action: &LaneStackAction) -> String {
        let mut out = source.to_owned();
        out.replace_range(action.range.clone(), &action.replacement);
        out
    }

    #[test]
    fn stacks_selected_lanes_and_unstacks_back() {
        let source =
            "setcpm(120/4)\n$: s(\"bd*4\").gain(1)\n$: s(\"hh*8\").gain(.4)\n$: s(\"cp\")\n";
        let start = source.find("$: s(\"bd").unwrap();
        let end = source.find(".gain(.4)").unwrap() + ".gain(.4)".len();

        let actions = lane_stack_actions(source, start..end, &FormatOptions::default());
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].kind, LaneStackKind::StackLanes { count: 2 });

        let stacked = apply(source, &actions[0]);
        assert_eq!(
            stacked,
            "setcpm(120/4)\n$: stack(\n  s(\"bd*4\").gain(1),\n  s(\"hh*8\").gain(.4),\n)\n$: s(\"cp\")\n"
        );

        // Caret inside `stack(...)` offers unstacking back into lanes.
        let caret = stacked.find("stack(").unwrap() + 2;
        let unstack = lane_stack_actions(
            &stacked,
            caret..caret,
            &FormatOptions {
                blank_lines_between_lanes: LaneSpacing::None,
                ..FormatOptions::default()
            },
        );
        assert_eq!(unstack.len(), 1);
        assert_eq!(unstack[0].kind, LaneStackKind::UnstackAll { count: 2 });
        assert_eq!(apply(&stacked, &unstack[0]), source);
    }

    #[test]
    fn linewise_selection_ending_on_newline_does_not_grab_next_lane() {
        let source = "$: s(\"bd\")\n$: s(\"sd\")\n$: s(\"hh\")\n";
        // Vim `Vj` on lines 1..2 ends right after `\n` of line 2 (at byte offset of line 3).
        let end = source.find("$: s(\"hh\")").unwrap();
        let actions = lane_stack_actions(source, 0..end, &FormatOptions::default());
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].kind, LaneStackKind::StackLanes { count: 2 });
        let stacked = apply(source, &actions[0]);
        assert_eq!(
            stacked,
            "$: stack(\n  s(\"bd\"),\n  s(\"sd\"),\n)\n$: s(\"hh\")\n"
        );
    }

    #[test]
    fn refuses_stacking_when_non_lane_statement_is_selected() {
        let source = "setcpm(120)\n$: s(\"bd\")\n$: s(\"hh\")\n";
        let actions = lane_stack_actions(source, 0..source.len(), &FormatOptions::default());
        assert!(actions.is_empty());
    }

    #[test]
    fn preserves_muted_lanes_when_all_muted_or_mixed() {
        let all_muted = "_$: s(\"bd\")\n_$: s(\"hh\")\n";
        let actions = lane_stack_actions(all_muted, 0..all_muted.len(), &FormatOptions::default());
        assert_eq!(actions.len(), 1);
        assert_eq!(
            apply(all_muted, &actions[0]),
            "_$: stack(\n  s(\"bd\"),\n  s(\"hh\"),\n)\n"
        );

        let mixed = "$: s(\"bd\")\n_$: s(\"hh\")\n$: s(\"cp\")\n";
        let actions = lane_stack_actions(mixed, 0..mixed.len(), &FormatOptions::default());
        assert_eq!(actions.len(), 1);
        assert_eq!(
            apply(mixed, &actions[0]),
            "$: stack(\n  s(\"bd\"),\n  // s(\"hh\"),\n  s(\"cp\"),\n)\n"
        );
    }

    #[test]
    fn unstacks_with_trailing_chain_and_safe_named_labels() {
        let named = "drums: stack(s(\"bd\"), s(\"hh\")).bank(\"RolandTR909\").gain(.8)\n";
        let caret = named.find("stack").unwrap();
        let actions = lane_stack_actions(
            named,
            caret..caret,
            &FormatOptions {
                blank_lines_between_lanes: LaneSpacing::None,
                ..FormatOptions::default()
            },
        );
        assert_eq!(actions.len(), 1);
        assert_eq!(
            apply(named, &actions[0]),
            "$: s(\"bd\").bank(\"RolandTR909\").gain(.8)\n$: s(\"hh\").bank(\"RolandTR909\").gain(.8)\n"
        );

        // `$drums:` contains `$` so each unstacked lane keeps `$drums:` safely.
        let dollar_named = "$drums: stack(s(\"bd\"), s(\"hh\"))\n";
        let actions = lane_stack_actions(
            dollar_named,
            0..0,
            &FormatOptions {
                blank_lines_between_lanes: LaneSpacing::None,
                ..FormatOptions::default()
            },
        );
        assert_eq!(
            apply(dollar_named, &actions[0]),
            "$drums: s(\"bd\")\n$drums: s(\"hh\")\n"
        );

        // Muted named stack unstacks into muted `_$:` lanes so audio stays silent.
        let muted = "_drums: stack(s(\"bd\"), s(\"hh\"))\n";
        let actions = lane_stack_actions(
            muted,
            0..0,
            &FormatOptions {
                blank_lines_between_lanes: LaneSpacing::None,
                ..FormatOptions::default()
            },
        );
        assert_eq!(apply(muted, &actions[0]), "_$: s(\"bd\")\n_$: s(\"hh\")\n");
    }

    #[test]
    fn partial_selection_inside_three_voice_stack_offers_extract_and_unstack_all() {
        let source = "$: stack(\n  s(\"bd\"),\n  s(\"sd\"),\n  s(\"hh\"),\n).bank(\"tr909\")\n";
        let start = source.find("s(\"sd\")").unwrap();
        let end = start + "s(\"sd\")".len();
        let actions = lane_stack_actions(
            source,
            start..end,
            &FormatOptions {
                blank_lines_between_lanes: LaneSpacing::One,
                ..FormatOptions::default()
            },
        );
        assert_eq!(actions.len(), 2);
        assert_eq!(
            actions[0].kind,
            LaneStackKind::UnstackSelected {
                selected: 1,
                total: 3,
            }
        );
        assert_eq!(actions[1].kind, LaneStackKind::UnstackAll { count: 3 });

        assert_eq!(
            apply(source, &actions[0]),
            "$: stack(\n  s(\"bd\"),\n  s(\"hh\"),\n).bank(\"tr909\")\n\n$: s(\"sd\").bank(\"tr909\")\n"
        );
        assert_eq!(
            apply(source, &actions[1]),
            "$: s(\"bd\").bank(\"tr909\")\n\n$: s(\"sd\").bank(\"tr909\")\n\n$: s(\"hh\").bank(\"tr909\")\n"
        );
    }

    #[test]
    fn unstacks_method_form_dot_stack() {
        let source = "$: s(\"bd\").stack(s(\"hh\"), s(\"cp\")).gain(.7)\n";
        let caret = source.find(".stack").unwrap() + 2;
        let actions = lane_stack_actions(
            source,
            caret..caret,
            &FormatOptions {
                blank_lines_between_lanes: LaneSpacing::None,
                ..FormatOptions::default()
            },
        );
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].kind, LaneStackKind::UnstackAll { count: 3 });
        assert_eq!(
            apply(source, &actions[0]),
            "$: s(\"bd\").gain(.7)\n$: s(\"hh\").gain(.7)\n$: s(\"cp\").gain(.7)\n"
        );
    }

    #[test]
    fn respects_format_options_indent_and_trailing_commas() {
        let source = "$: s(\"bd\")\n$: s(\"hh\")\n";
        let opts = FormatOptions {
            use_tabs: true,
            trailing_commas: TrailingCommas::None,
            ..FormatOptions::default()
        };
        let actions = lane_stack_actions(source, 0..source.len(), &opts);
        assert_eq!(
            apply(source, &actions[0]),
            "$: stack(\n\ts(\"bd\"),\n\ts(\"hh\")\n)\n"
        );
    }

    #[test]
    fn preserves_comments_when_stacking_and_unstacking() {
        let source = "$: s(\"bd\") // kick\n// top layer\n$: s(\"hh\")\n";
        let actions = lane_stack_actions(source, 0..source.len(), &FormatOptions::default());
        let stacked = apply(source, &actions[0]);
        assert_eq!(
            stacked,
            "$: stack(\n  s(\"bd\"), // kick\n  // top layer\n  s(\"hh\"),\n)\n"
        );

        let unstack = lane_stack_actions(
            &stacked,
            0..0,
            &FormatOptions {
                blank_lines_between_lanes: LaneSpacing::None,
                ..FormatOptions::default()
            },
        );
        assert_eq!(apply(&stacked, &unstack[0]), source);
    }
}
