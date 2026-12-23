//! What the Mondo and Tidal evaluators share.
//!
//! A JavaScript score tells a text from mini-notation by its quotes. Mondo and
//! Tidal have no such quotes, so the call decides how it reads an argument.
//! The parameter types of the reference entries say it, for each call and in
//! both languages. A new call needs its entry and nothing here.

use std::collections::HashMap;
use std::sync::OnceLock;

use rustel_core::reference::{ReferenceEntry, ReferenceParam};

use super::pattern_bindings::{LITERAL_STRING_CONTROLS, OLD_STEP_NAMES};
use super::*;

/// How a call reads one argument. The default is a pattern.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Reading {
    /// The call takes the value itself, not a pattern of it.
    pub(super) value: bool,
    /// A string is one text, not mini-notation.
    pub(super) text: bool,
    /// Each string of a list is one text, not mini-notation.
    pub(super) texts: bool,
    /// The words `true` and `false` are flags.
    pub(super) flag: bool,
    /// The argument is a number and never a list.
    pub(super) number: bool,
    /// The type names a number, a text or other data, and may also name
    /// `Pattern`. A pattern of notes is no such argument.
    pub(super) data: bool,
}

impl Reading {
    /// What a parameter type says, such as `number | Pattern` or
    /// `string | string[]`. A word that is no JavaScript type, such as `scale`
    /// or `midiout`, names a list of texts that the studio completes.
    fn declared(written: &str) -> Self {
        let mut reading = Self {
            value: true,
            ..Self::default()
        };
        let mut list = false;
        for alternative in alternatives(written.trim_start_matches("...")) {
            let mut data = true;
            if let Some(items) = alternative.strip_suffix("[]") {
                reading.texts |= Self::declared(items.trim_matches(['(', ')'])).text;
                list = true;
            } else {
                match alternative.split([' ', ',']).next().unwrap_or_default() {
                    "Pattern" | "pattern" | "any" | "value" | "*" => {
                        reading.value = false;
                        data = false;
                    }
                    "function" | "Function" => data = false,
                    "number" | "integer" => reading.number = true,
                    "boolean" | "bool" => reading.flag = true,
                    "array" | "Array" => list = true,
                    "object" | "Object" | "TimeSpan" | "Fraction" | "Hap" => {}
                    _ => reading.text = true,
                }
            }
            reading.data |= data;
        }
        reading.text &= reading.value;
        reading.number &= !list;
        reading
    }
}

/// The alternatives of a type: the parts between its `|`, where a `|` in
/// parentheses belongs to a list item.
fn alternatives(written: &str) -> impl Iterator<Item = &str> {
    let mut depth = 0_usize;
    written
        .split(move |c| {
            match c {
                '(' => depth += 1,
                ')' => depth = depth.saturating_sub(1),
                _ => {}
            }
            c == '|' && depth == 0
        })
        .map(str::trim)
}

/// The entry of a call that is neither a control nor a combinator. Those two
/// have registries that say how they read their arguments.
fn entry(name: &str) -> Option<&'static ReferenceEntry> {
    static ENTRIES: OnceLock<HashMap<&'static str, &'static ReferenceEntry>> = OnceLock::new();
    let entries = ENTRIES.get_or_init(|| {
        #[cfg(feature = "extensions")]
        let documented = reference_entries().chain(rustel_ext::reference_entries());
        #[cfg(not(feature = "extensions"))]
        let documented = reference_entries();
        let mut entries = HashMap::new();
        for entry in documented {
            for name in std::iter::once(entry.name).chain(entry.synonyms.iter().copied()) {
                // `diode` is a control and a function of two arguments.
                let control =
                    control_registry().get(name).is_some() && !DISTORTIONS.contains(&name);
                if registry().get(name).is_none() && !control {
                    entries.entry(name).or_insert(entry);
                }
            }
        }
        for (old, name) in OLD_STEP_NAMES {
            if let Some(&entry) = entries.get(name) {
                entries.entry(old).or_insert(entry);
            }
        }
        entries
    });
    entries.get(name).copied()
}

/// The arguments among documented parameters. A dotted name is a field of an
/// object argument.
fn positional(
    parameters: &'static [ReferenceParam],
) -> impl Iterator<Item = &'static ReferenceParam> {
    parameters
        .iter()
        .filter(|parameter| !parameter.name.trim_start_matches("...").contains('.'))
}

/// Whether a parameter takes all the arguments from its place on.
fn repeats(parameter: &ReferenceParam) -> bool {
    parameter.name.starts_with("...") || parameter.r#type.starts_with("...")
}

/// How the library call `name` reads its argument at `index`. The pattern
/// that a call acts on comes after its parameters, and is a pattern.
pub(super) fn reading<'js>(ctx: &Ctx<'js>, name: &str, index: usize) -> rquickjs::Result<Reading> {
    // A function that the score registers under the name takes patterns.
    let registered = crate::surface::registered_function(ctx, name)?;
    if !registered.is_undefined()
        && !js_util::strict_equal(ctx, &registered, &ctx.globals().get(name)?)
    {
        return Ok(Reading::default());
    }
    Ok(documented_reading(name, index))
}

fn documented_reading(name: &str, index: usize) -> Reading {
    if LITERAL_STRING_CONTROLS.contains(&name) {
        return Reading {
            text: index == 0,
            ..Reading::default()
        };
    }
    let (parameters, patterned) = match (registry().get(name), entry(name)) {
        (Some(registration), _) => (registration.reference.params, registration.patternify),
        (None, Some(entry)) => (entry.params, false),
        (None, None) => return Reading::default(),
    };
    let mut last = None;
    let declared = positional(parameters)
        .inspect(|parameter| last = Some(*parameter))
        .nth(index);
    let Some(parameter) = declared.or(last.filter(|parameter| repeats(parameter))) else {
        return Reading::default();
    };
    let declared = Reading::declared(parameter.r#type);
    Reading {
        // A combinator makes a pattern of data, and takes a function as it is.
        value: declared.value && !(patterned && declared.data),
        text: declared.text && !patterned,
        ..declared
    }
}

/// How many arguments the library call `name` declares, without the pattern
/// it acts on. Nothing when no entry names it.
pub(super) fn declared_arguments(name: &str) -> Option<usize> {
    if let Some(registration) = registry().get(name) {
        return Some(registration.arity.saturating_sub(1));
    }
    let parameters = entry(name)?.params;
    Some(if positional(parameters).any(repeats) {
        usize::MAX
    } else {
        positional(parameters).count()
    })
}

/// Whether the library function `name` joins any number of patterns, as
/// `stack(a, b)`. `superimpose` takes functions, and then its pattern.
pub(super) fn joins_patterns(name: &str) -> bool {
    entry(name).is_some_and(|entry| match entry.params {
        [only] => repeats(only) && !Reading::declared(only.r#type).value,
        _ => false,
    })
}

/// How many cycles of a pattern to search for its first event.
const FIRST_CYCLES: u32 = 16;

/// The value of the first event of a pattern, or nothing when the first
/// cycles are empty.
pub(super) fn first_value<'js>(
    pattern: &rquickjs::Value<'js>,
) -> rquickjs::Result<Option<rquickjs::Value<'js>>> {
    let ctx = pattern.ctx();
    for cycle in 0..FIRST_CYCLES {
        let [begin, end] =
            [cycle, cycle + 1].map(|at| rquickjs::Value::new_number(ctx.clone(), f64::from(at)));
        let controls = rquickjs::Object::new(ctx.clone())?.into_value();
        let events = repl::run_query(ctx, pattern.clone(), begin, end, controls)?;
        let events: rquickjs::Array = events.get()?;
        if let Some(event) = events.get::<rquickjs::Value>(0)?.as_object() {
            return event.get("value").map(Some);
        }
    }
    Ok(None)
}

/// Whether `value` is a set of controls, as `{ s: 'bd' }`.
pub(super) fn is_controls(value: &rquickjs::Value<'_>) -> bool {
    value.is_object() && !value.is_array() && !value.is_function() && !value.is_string()
}

/// Whether `value` is a pattern whose first note is a set of controls, as
/// `s bd` makes, rather than a number or a text. A pattern with no note in
/// its first cycles counts as one: a value is not all rests.
pub(crate) fn holds_controls(value: &rquickjs::Value<'_>) -> rquickjs::Result<bool> {
    Ok(unwrap_pattern(value).is_some()
        && first_value(value)?.is_none_or(|first| is_controls(&first)))
}

/// The value inside a pattern that never changes. Any other value stays as it
/// is, and so do controls: they are what a call acts on, not its argument.
pub(super) fn constant<'js>(value: rquickjs::Value<'js>) -> rquickjs::Result<rquickjs::Value<'js>> {
    if !unwrap_pattern(&value).is_some_and(|(pattern, _)| pattern.as_pure().is_some()) {
        return Ok(value);
    }
    let held = first_value(&value)?.filter(|held| !is_controls(held));
    Ok(held.unwrap_or(value))
}

/// Whether a condition holds. A number, a text and a flag count by their
/// value, also as a pattern that never changes. Any other pattern holds when
/// it has events: the score reads a condition once, when it is built.
pub(super) fn holds<'js>(ctx: &Ctx<'js>, value: rquickjs::Value<'js>) -> rquickjs::Result<bool> {
    let value = constant(value)?;
    if unwrap_pattern(&value).is_some() {
        return Ok(first_value(&value)?.is_some());
    }
    // Mondo and mini-notation have no flags, so `false` is a text there.
    if text_of(&value).as_deref() == Some("false") {
        return Ok(false);
    }
    Ok(rquickjs::Coerced::<bool>::from_js(ctx, value)?.0)
}

/// Calls of score functions that may be in progress at once.
const MAX_CALL_DEPTH: usize = 128;

thread_local! {
    /// Calls of score functions in progress on this thread. A call evaluates
    /// its body from depth 0, so this count is what bounds recursion through
    /// calls, as `let f x = f x`.
    static CALLS: Cell<usize> = const { Cell::new(0) };
}

/// One call of a function that the score defines, counted until it is
/// dropped.
pub(super) struct ScoreCall;

impl ScoreCall {
    pub(super) fn enter(ctx: &Ctx<'_>, language: &str) -> rquickjs::Result<Self> {
        let calls = CALLS.get();
        if calls >= MAX_CALL_DEPTH {
            return Err(rquickjs::Exception::throw_range(
                ctx,
                &format!("{language}: evaluation depth exceeded"),
            ));
        }
        CALLS.set(calls + 1);
        Ok(Self)
    }
}

impl Drop for ScoreCall {
    fn drop(&mut self) {
        CALLS.set(CALLS.get() - 1);
    }
}

/// An empty scope: an object with no prototype.
pub(super) fn new_scope<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<rquickjs::Object<'js>> {
    let scope = rquickjs::Object::new(ctx.clone())?;
    scope.set_prototype(None)?;
    Ok(scope)
}

/// A scope inside `parent`: it holds the same names, and new ones stay in it.
pub(super) fn clone_scope<'js>(
    ctx: &Ctx<'js>,
    parent: &rquickjs::Object<'js>,
) -> rquickjs::Result<rquickjs::Object<'js>> {
    let child = new_scope(ctx)?;
    for entry in parent.props::<String, rquickjs::Value>() {
        let (key, value) = entry?;
        child.set(key.as_str(), value)?;
    }
    Ok(child)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_parameter_type_says_how_a_call_reads_its_argument() {
        const PATTERN: Reading = Reading {
            value: false,
            text: false,
            texts: false,
            flag: false,
            number: false,
            data: false,
        };
        const VALUE: Reading = Reading {
            value: true,
            data: true,
            ..PATTERN
        };
        for (written, expected) in [
            ("Pattern", PATTERN),
            (
                "string | Pattern",
                Reading {
                    data: true,
                    ..PATTERN
                },
            ),
            ("...any", PATTERN),
            (
                "function",
                Reading {
                    data: false,
                    ..VALUE
                },
            ),
            (
                "boolean",
                Reading {
                    flag: true,
                    ..VALUE
                },
            ),
            (
                "number",
                Reading {
                    number: true,
                    ..VALUE
                },
            ),
            (
                "number | Pattern",
                Reading {
                    number: true,
                    data: true,
                    ..PATTERN
                },
            ),
            ("number | number[]", VALUE),
            (
                "string",
                Reading {
                    text: true,
                    ..VALUE
                },
            ),
            (
                "midiout | number",
                Reading {
                    text: true,
                    number: true,
                    ..VALUE
                },
            ),
            (
                "string | string[]",
                Reading {
                    text: true,
                    texts: true,
                    ..VALUE
                },
            ),
            (
                "(string | number)[]",
                Reading {
                    texts: true,
                    ..VALUE
                },
            ),
            (
                "tuning | (number | string | Pattern)[]",
                Reading {
                    text: true,
                    ..VALUE
                },
            ),
        ] {
            assert_eq!(Reading::declared(written), expected, "{written}");
        }
    }

    /// A combinator and a control make a pattern of each number and text,
    /// whatever their entries say, except where the registration or the
    /// control says that the argument is configuration or code.
    #[test]
    fn a_combinator_or_a_control_reads_patterns() {
        for name in ["fast", "transpose", "every", "gain", "color", "cps"] {
            let read = documented_reading(name, 0);
            assert!(!read.value && !read.text, "{name}: {read:?}");
        }
        for name in ["midi", "osc", "superdirt", "serial", "samples", "pure"] {
            assert!(documented_reading(name, 0).value, "{name}");
        }
        assert!(documented_reading("every", 1).value);
        assert!(documented_reading("bbexpr", 0).text);
        // The arguments after the source of a worklet are its inputs.
        assert!(documented_reading("worklet", 0).text);
        assert!(!documented_reading("worklet", 3).value);
    }
}
