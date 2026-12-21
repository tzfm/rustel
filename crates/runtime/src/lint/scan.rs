//! Names, brackets, method chains and function heads in score source.
//! Offsets are the source's own. The name and whitespace helpers read any
//! text; the bracket, chain and function helpers expect text from
//! [`code_only`](super::code_only), where strings, comments and regexes are
//! blank. A name is ASCII letters, digits, `_` and `$`; a JavaScript name may
//! also run on through non-ASCII letters, which [`continues_name`] accepts
//! for the readers that must not split one.
//!
//! Whitespace has two rules here. The plain helpers skip what
//! `u8::is_ascii_whitespace` accepts: space, tab, line feed, form feed and
//! carriage return. The `js_space` helpers skip what `str::trim` skips,
//! Unicode's White_Space, which adds the vertical tab and every non-ASCII
//! space, the no-break space among them. That is JavaScript's whitespace
//! but for U+FEFF, which JavaScript also skips, and U+0085, which it does
//! not. The input-channel check reads a chain as the engine runs it, so it
//! takes the `js_space` rule; every other reader keeps the ASCII one it
//! has always used.

use std::ops::Range;

/// Whether `byte` can be part of a name.
pub fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$')
}

/// Whether `byte` continues a JavaScript name: a name byte, or any byte of
/// a non-ASCII character, which JavaScript may read as a letter. The name
/// helpers here stop before such a character; a reader that must not take
/// the end of a longer name for a whole one checks for it with this.
pub(crate) fn continues_name(byte: u8) -> bool {
    is_name_byte(byte) || !byte.is_ascii()
}

/// The start of the whitespace ending at `at`, or `at` when there is none.
pub fn space_before(text: &str, at: usize) -> usize {
    let bytes = text.as_bytes();
    let mut start = at;
    while start > 0 && bytes[start - 1].is_ascii_whitespace() {
        start -= 1;
    }
    start
}

/// [`space_before`] for JavaScript's whitespace.
pub(crate) fn js_space_before(text: &str, at: usize) -> usize {
    text[..at].trim_end().len()
}

/// The name ending exactly at `end`, or `end..end` when there is none.
pub fn name_ending_at(text: &str, end: usize) -> Range<usize> {
    let bytes = text.as_bytes();
    let mut start = end;
    while start > 0 && is_name_byte(bytes[start - 1]) {
        start -= 1;
    }
    start..end
}

/// The name before `at`, skipping whitespace between them.
pub fn name_before(text: &str, at: usize) -> Option<Range<usize>> {
    let name = name_ending_at(text, space_before(text, at));
    (!name.is_empty()).then_some(name)
}

/// [`name_before`] across JavaScript's whitespace.
pub(crate) fn name_before_js_space(text: &str, at: usize) -> Option<Range<usize>> {
    let name = name_ending_at(text, js_space_before(text, at));
    (!name.is_empty()).then_some(name)
}

/// The name starting exactly at `start`, or an empty range when there is
/// none.
pub fn name_starting_at(text: &str, start: usize) -> Range<usize> {
    let bytes = text.as_bytes();
    let start = start.min(bytes.len());
    let mut end = start;
    while end < bytes.len() && is_name_byte(bytes[end]) {
        end += 1;
    }
    start..end
}

/// The name starting exactly at `start` when it can name a binding: one that
/// does not open with a digit.
pub(crate) fn identifier_at(text: &str, start: usize) -> Option<Range<usize>> {
    let name = name_starting_at(text, start);
    (!name.is_empty() && !text.as_bytes()[name.start].is_ascii_digit()).then_some(name)
}

/// Whether `word` stands at `index` as a whole word, not the start of a
/// longer name.
pub(crate) fn starts_with_word(code: &str, index: usize, word: &str) -> bool {
    let end = index + word.len();
    // `word.len()` is a byte count and the score may hold multi-byte
    // characters, so `end` can land mid-character. `get` answers `None`
    // there, where slicing would panic, and a range that is not whole
    // characters is not the word anyway.
    if code.get(index..end) != Some(word) {
        return false;
    }
    // A non-ASCII letter continues a JavaScript identifier: `functioné` is
    // one name, not the keyword.
    !code
        .as_bytes()
        .get(end)
        .copied()
        .is_some_and(continues_name)
}

/// The `.` before `at`, skipping whitespace, or `None` when anything else
/// stands there.
pub(crate) fn dot_before(text: &str, at: usize) -> Option<usize> {
    let dot = space_before(text, at).checked_sub(1)?;
    (text.as_bytes()[dot] == b'.').then_some(dot)
}

/// [`dot_before`] across JavaScript's whitespace.
pub(crate) fn dot_before_js_space(text: &str, at: usize) -> Option<usize> {
    let dot = js_space_before(text, at).checked_sub(1)?;
    (text.as_bytes()[dot] == b'.').then_some(dot)
}

/// The end of the whitespace starting at `at`, or `at` when there is none.
pub(crate) fn space_after(text: &str, at: usize) -> usize {
    let bytes = text.as_bytes();
    let mut end = at;
    while bytes.get(end).is_some_and(u8::is_ascii_whitespace) {
        end += 1;
    }
    end
}

/// [`space_after`] for JavaScript's whitespace.
pub(crate) fn js_space_after(text: &str, at: usize) -> usize {
    text.get(at..)
        .map_or(at, |rest| at + rest.len() - rest.trim_start().len())
}

/// The call a `.` at `dot` opens: its name, and its `(`. Whitespace may
/// stand on either side of the name. `None` when `dot` holds no `.` or no
/// named call follows it.
pub(crate) fn method_at(code: &str, dot: usize) -> Option<(Range<usize>, usize)> {
    method_across(code, dot, space_after)
}

/// [`method_at`] across JavaScript's whitespace.
pub(crate) fn method_at_js_space(code: &str, dot: usize) -> Option<(Range<usize>, usize)> {
    method_across(code, dot, js_space_after)
}

/// [`method_at`], skipping whitespace with `skip`.
fn method_across(
    code: &str,
    dot: usize,
    skip: fn(&str, usize) -> usize,
) -> Option<(Range<usize>, usize)> {
    let bytes = code.as_bytes();
    if bytes.get(dot) != Some(&b'.') {
        return None;
    }
    let name = name_starting_at(code, skip(code, dot + 1));
    let open = skip(code, name.end);
    (!name.is_empty() && bytes.get(open) == Some(&b'(')).then_some((name, open))
}

/// Each `(` still open at `at`, innermost first. Only round brackets count.
pub fn open_parens(code: &str, at: usize) -> impl Iterator<Item = usize> + '_ {
    let bytes = code.as_bytes();
    let mut depth = 0usize;
    (0..at.min(bytes.len()))
        .rev()
        .filter(move |&index| match bytes[index] {
            b')' => {
                depth += 1;
                false
            }
            b'(' if depth == 0 => true,
            b'(' => {
                depth -= 1;
                false
            }
            _ => false,
        })
}

/// The `(` matching the `)` at `close`.
pub(crate) fn opening_paren(code: &str, close: usize) -> Option<usize> {
    open_parens(code, close).next()
}

/// The index of the `)` closing the `(` at `open`, skipping what strings
/// hold; `None` when the text runs out first. Quotes are read here, so
/// unblanked source works as well as `code_only` text.
pub(crate) fn matching_paren(source: &str, open: usize) -> Option<usize> {
    matching_pair(source, open, b'(', b')')
}

/// [`matching_paren`] for any pair of brackets.
pub(crate) fn matching_pair(source: &str, open: usize, open_ch: u8, close_ch: u8) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut index = open;
    while index < bytes.len() {
        let byte = bytes[index];
        match quote {
            Some(open_quote) => {
                if byte == b'\\' {
                    // Step over the escaped byte as well as the backslash: a
                    // quote a backslash protects does not close the string,
                    // and a closer inside it does not close the pair.
                    index += 2;
                    continue;
                }
                if byte == open_quote {
                    quote = None;
                }
            }
            None => {
                if byte == b'"' || byte == b'\'' || byte == b'`' {
                    quote = Some(byte);
                } else if byte == open_ch {
                    depth += 1;
                } else if byte == close_ch {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some(index);
                    }
                }
            }
        }
        index += 1;
    }
    None
}

#[derive(Clone, Copy, Debug)]
struct ParenNode {
    open: usize,
    close: Option<usize>,
    parent: Option<usize>,
}

/// Precomputed round-bracket nesting for `code_only` text, built in one linear
/// pass so repeated queries avoid rescanning from byte zero.
pub(crate) struct ParenIndex {
    nodes: Vec<ParenNode>,
    /// Strictly increasing `(pos, top_node)` transitions recorded just after
    /// each `(` or matched `)`.
    events: Vec<(usize, Option<usize>)>,
}

impl ParenIndex {
    pub(crate) fn new(code: &str) -> Self {
        let mut nodes: Vec<ParenNode> = Vec::new();
        let mut events: Vec<(usize, Option<usize>)> = Vec::new();
        let mut top: Option<usize> = None;
        for (index, byte) in code.bytes().enumerate() {
            match byte {
                b'(' => {
                    let id = nodes.len();
                    nodes.push(ParenNode {
                        open: index,
                        close: None,
                        parent: top,
                    });
                    top = Some(id);
                    events.push((index + 1, top));
                }
                b')' => {
                    if let Some(id) = top {
                        nodes[id].close = Some(index);
                        top = nodes[id].parent;
                        events.push((index + 1, top));
                    }
                }
                _ => {}
            }
        }
        Self { nodes, events }
    }

    fn innermost_node_at(&self, at: usize) -> Option<usize> {
        let idx = self.events.partition_point(|&(start, _)| start <= at);
        idx.checked_sub(1).and_then(|i| self.events[i].1)
    }

    /// Each `(` still open at `at`, innermost first.
    pub(crate) fn open_parens(&self, at: usize) -> impl Iterator<Item = usize> + '_ {
        let mut current = self.innermost_node_at(at);
        std::iter::from_fn(move || {
            let id = current?;
            let node = self.nodes[id];
            current = node.parent;
            Some(node.open)
        })
    }

    /// Each `(open, close)` pair still open at `at`, innermost first.
    fn open_nodes(&self, at: usize) -> impl Iterator<Item = (usize, Option<usize>)> + '_ {
        let mut current = self.innermost_node_at(at);
        std::iter::from_fn(move || {
            let id = current?;
            let node = self.nodes[id];
            current = node.parent;
            Some((node.open, node.close))
        })
    }

    /// The `(` matching the `)` at `close`.
    pub(crate) fn opening_paren(&self, close: usize) -> Option<usize> {
        self.open_parens(close).next()
    }

    /// The `)` matching the `(` at `open`.
    pub(crate) fn matching_paren(&self, open: usize) -> Option<usize> {
        let idx = self
            .nodes
            .binary_search_by_key(&open, |node| node.open)
            .ok()?;
        self.nodes[idx].close
    }
}

fn opening_paren_in(code: &str, parens: Option<&ParenIndex>, close: usize) -> Option<usize> {
    parens.map_or_else(|| opening_paren(code, close), |p| p.opening_paren(close))
}

fn matching_paren_in(code: &str, parens: Option<&ParenIndex>, open: usize) -> Option<usize> {
    parens.map_or_else(|| matching_paren(code, open), |p| p.matching_paren(open))
}

/// One call in a method chain: its name, its `(`, and its `)` when closed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Link {
    pub name: Range<usize>,
    pub open: usize,
    pub close: Option<usize>,
}

impl Link {
    /// The call named `name` whose `(` is at `open`, with the `)` that
    /// closes it, if one does.
    fn opened_at(code: &str, parens: Option<&ParenIndex>, name: Range<usize>, open: usize) -> Self {
        Self {
            name,
            open,
            close: matching_paren_in(code, parens, open),
        }
    }
}

/// Each `(` whose brackets hold `at`, innermost first, as the call it opens.
/// A `(` with no name before it groups, and its name is empty.
fn parens_around(code: &str, at: usize) -> impl Iterator<Item = Link> + '_ {
    open_parens(code, at).map(move |open| {
        Link::opened_at(
            code,
            None,
            name_ending_at(code, space_before(code, open)),
            open,
        )
    })
}

fn parens_around_indexed<'a>(
    code: &'a str,
    parens: &'a ParenIndex,
    at: usize,
) -> impl Iterator<Item = Link> + 'a {
    parens.open_nodes(at).map(move |(open, close)| Link {
        name: name_ending_at(code, space_before(code, open)),
        open,
        close,
    })
}

/// The call whose `)` ends the text before `at`, skipping whitespace.
/// `None` when that text ends in anything but a named call.
fn call_before_in(code: &str, parens: Option<&ParenIndex>, at: usize) -> Option<Link> {
    let close = space_before(code, at).checked_sub(1)?;
    if code.as_bytes()[close] != b')' {
        return None;
    }
    let open = opening_paren_in(code, parens, close)?;
    let name = name_before(code, open)?;
    Some(Link {
        name,
        open,
        close: Some(close),
    })
}

/// The call before the `.` that precedes the name starting at `start`.
/// `None` at a chain's head or when the receiver is not a call.
pub fn link_before(code: &str, start: usize) -> Option<Link> {
    call_before_in(code, None, dot_before(code, start)?)
}

pub(crate) fn link_before_indexed(code: &str, parens: &ParenIndex, start: usize) -> Option<Link> {
    call_before_in(code, Some(parens), dot_before(code, start)?)
}

/// The call chained after the `)` at `close`, or `None` when the chain
/// ends there or continues with something other than a call.
fn link_after_in(code: &str, parens: Option<&ParenIndex>, close: usize) -> Option<Link> {
    let (name, open) = method_at(code, space_after(code, close + 1))?;
    Some(Link::opened_at(code, parens, name, open))
}

/// Each `,` from `from` up to `to` that no bracket opened after `from`
/// encloses.
fn top_level_commas(code: &str, from: usize, to: usize) -> impl Iterator<Item = usize> + '_ {
    let mut depth = 0usize;
    code.bytes()
        .enumerate()
        .take(to)
        .skip(from)
        .filter(move |&(_, byte)| {
            match byte {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth = depth.saturating_sub(1),
                b',' => return depth == 0,
                _ => {}
            }
            false
        })
        .map(|(index, _)| index)
}

/// The start of the top-level argument holding `at` in the bracket group
/// opened at `open`: just past the last `,` before `at` that no other
/// bracket encloses, or just past `open`.
pub(crate) fn argument_start(code: &str, open: usize, at: usize) -> usize {
    top_level_commas(code, open + 1, at)
        .last()
        .map_or(open + 1, |comma| comma + 1)
}

/// A function's head: its parameters, and where its body begins.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FunctionHead {
    /// Each parameter as written, trimmed: `x`, `x = 1`, `{ a }`,
    /// `...rest`. `()` has none.
    pub(crate) params: Vec<Range<usize>>,
    /// Just past the `=>` of an arrow, or past the `)` closing a
    /// `function`'s parameters. The body follows after whitespace.
    pub(crate) end: usize,
    /// Whether the head opens with the keyword `function`, whose body is a
    /// block.
    pub(crate) keyword: bool,
}

impl FunctionHead {
    /// The parameters that are plain names. A destructured, defaulted or
    /// rest parameter is left out.
    pub(crate) fn names<'a>(&'a self, code: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.params
            .iter()
            .filter(|param| identifier_at(code, param.start).as_ref() == Some(*param))
            .map(|param| &code[param.clone()])
    }
}

/// The head of the function that opens at `start`, after whitespace:
/// `x =>`, `(x, i) =>` or `function [name](x)`. `None` when no function
/// opens there.
pub(crate) fn function_head(code: &str, start: usize) -> Option<FunctionHead> {
    function_head_in(code, None, start)
}

fn function_head_in(code: &str, parens: Option<&ParenIndex>, start: usize) -> Option<FunctionHead> {
    let bytes = code.as_bytes();
    let at = space_after(code, start);
    let past_arrow = |from: usize| {
        let arrow = space_after(code, from);
        bytes[arrow..].starts_with(b"=>").then_some(arrow + 2)
    };
    let keyword = starts_with_word(code, at, "function");
    let open = if keyword {
        let name = space_after(code, at + "function".len());
        space_after(
            code,
            identifier_at(code, name).map_or(name, |name| name.end),
        )
    } else if bytes.get(at) == Some(&b'(') {
        at
    } else {
        let name = identifier_at(code, at)?;
        let end = past_arrow(name.end)?;
        return Some(FunctionHead {
            params: vec![name],
            end,
            keyword,
        });
    };
    if bytes.get(open) != Some(&b'(') {
        return None;
    }
    let close = matching_paren_in(code, parens, open)?;
    let end = if keyword {
        close + 1
    } else {
        past_arrow(close + 1)?
    };
    let mut params = Vec::new();
    let mut from = open + 1;
    if space_after(code, from) < close {
        for comma in top_level_commas(code, from, close).chain(std::iter::once(close)) {
            let param = space_after(code, from);
            params.push(param..space_before(code, comma).max(param));
            from = comma + 1;
        }
    }
    Some(FunctionHead {
        params,
        end,
        keyword,
    })
}

/// Whether `code` contains `=>` or the keyword `function` as a whole word.
pub fn holds_function(code: &str) -> bool {
    code.contains("=>")
        || code.match_indices("function").any(|(at, _)| {
            !code.as_bytes()[..at]
                .last()
                .copied()
                .is_some_and(continues_name)
                && starts_with_word(code, at, "function")
        })
}

/// Each call that applies to the pattern at `at`, in the order it applies:
/// the chain `at` sits in, then the links chained after each call or group
/// enclosing that chain. A pattern heading a chain of its own, as the string
/// does in `"cp".s()`, passes the index its head ends on as `head`; the links
/// chained after that head, and after each group around it, apply just before
/// the call holding it. `at` also sits in the chain of a call it rests right
/// after: one closed earlier on the same line, or one whose `.` it is typing
/// a name after. An enclosing call's own receiver applies only while the
/// chain inside it hangs off a parameter of a function opening the argument
/// that holds the chain, as in `.off(1/8, x => x.s(…))`.
pub(crate) fn applied_links(code: &str, at: usize, head: Option<usize>) -> Vec<Link> {
    applied_links_inner(code, None, at, head, parens_around(code, at))
}

/// [`applied_links`] backed by a precomputed [`ParenIndex`].
pub(crate) fn applied_links_indexed(
    code: &str,
    parens: &ParenIndex,
    at: usize,
    head: Option<usize>,
) -> Vec<Link> {
    applied_links_inner(
        code,
        Some(parens),
        at,
        head,
        parens_around_indexed(code, parens, at),
    )
}

fn applied_links_inner(
    code: &str,
    parens: Option<&ParenIndex>,
    at: usize,
    head: Option<usize>,
    mut around: impl Iterator<Item = Link>,
) -> Vec<Link> {
    let mut own = links_after_in(code, parens, head);
    let direct = match resting_call_in(code, parens, at) {
        Some(call) => call,
        None => loop {
            let Some(paren) = around.next() else {
                return own;
            };
            if !paren.name.is_empty() {
                break paren;
            }
            own.extend(links_after_in(code, parens, paren.close));
        },
    };
    let mut inherited = Vec::new();
    let mut wrapping = Vec::new();
    let mut inherits = true;
    let mut inner = direct.name.start;
    for paren in around {
        if !paren.name.is_empty() {
            inherits = inherits && hands_on_receiver_in(code, parens, &paren, inner);
            if inherits {
                inherited.push(links_before_in(code, parens, paren.name.start));
            }
            inner = paren.name.start;
        }
        wrapping.extend(links_after_in(code, parens, paren.close));
    }
    let mut applied: Vec<Link> = inherited.into_iter().rev().flatten().collect();
    applied.extend(links_before_in(code, parens, direct.name.start));
    applied.extend(own);
    let close = direct.close;
    applied.push(direct);
    applied.extend(links_after_in(code, parens, close));
    applied.extend(wrapping);
    applied
}

/// Whether the receiver of the enclosing `call` reaches the chain holding the
/// link whose name starts at `link`: that chain hangs off a bare name, and
/// the argument of `call` holding the chain opens with a function taking
/// that name as a parameter, as `x` does in `.off(1/8, x => x.s(…))`.
fn hands_on_receiver_in(code: &str, parens: Option<&ParenIndex>, call: &Link, link: usize) -> bool {
    let head = links_before_in(code, parens, link)
        .first()
        .map_or(link, |first| first.name.start);
    let Some(receiver) = bare_receiver(code, head) else {
        return false;
    };
    let start = argument_start(code, call.open, receiver.start);
    function_head_in(code, parens, start).is_some_and(|function| {
        function
            .names(code)
            .any(|name| name == &code[receiver.clone()])
    })
}

/// The name a chain head starting at `head` hangs off, as `x` in `x.s(…)`.
/// `None` for a head with no `.` before it, one hung off a property or
/// anything but a name, or a name running on from a non-ASCII character,
/// which the name scan cannot read whole.
fn bare_receiver(code: &str, head: usize) -> Option<Range<usize>> {
    let name = name_before(code, dot_before(code, head)?)?;
    let whole = !code.as_bytes()[..name.start]
        .last()
        .copied()
        .is_some_and(continues_name);
    (whole && dot_before(code, name.start).is_none()).then_some(name)
}

/// The call `at` rests after: the one before a `.` it is typing a name
/// after, or one ending on the same line.
fn resting_call_in(code: &str, parens: Option<&ParenIndex>, at: usize) -> Option<Link> {
    let typed = name_ending_at(code, at).start;
    if let Some(link) = dot_before(code, typed).and_then(|dot| call_before_in(code, parens, dot)) {
        return Some(link);
    }
    let call = call_before_in(code, parens, typed)?;
    let close = call.close?;
    (!code[close..typed].contains('\n')).then_some(call)
}

/// The links chained before the one whose name starts at `start`, head
/// first.
fn links_before_in(code: &str, parens: Option<&ParenIndex>, start: usize) -> Vec<Link> {
    let mut links = Vec::new();
    let mut from = start;
    while let Some(before) =
        dot_before(code, from).and_then(|dot| call_before_in(code, parens, dot))
    {
        from = before.name.start;
        links.push(before);
    }
    links.reverse();
    links
}

/// The links chained after the `)` at `close`, in order.
fn links_after_in(code: &str, parens: Option<&ParenIndex>, mut close: Option<usize>) -> Vec<Link> {
    let mut links = Vec::new();
    while let Some(after) = close.and_then(|close| link_after_in(code, parens, close)) {
        close = after.close;
        links.push(after);
    }
    links
}
