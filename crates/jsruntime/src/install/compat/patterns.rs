use super::{bindings::*, *};
use rquickjs::{
    FromJs,
    function::{Rest, This},
};
use rustel_core::{
    ops::PatOps,
    register::{CombinatorFn, DeclaredIn, FunctionArgument, JoinKind, Registration, time, timed},
    value::FunctionRef,
};
use std::{cell::Cell, sync::Arc};

fn number(args: &[Value], index: usize) -> f64 {
    args.get(index)
        .and_then(|value| rustel_core::util::parse_numeral(value).ok())
        .unwrap_or(f64::NAN)
}

fn function(args: &[Value], index: usize) -> Option<&FunctionRef> {
    args.get(index).and_then(Value::as_function)
}

const fn param(
    name: &'static str,
    r#type: &'static str,
    description: &'static str,
) -> rustel_core::reference::ReferenceParam {
    rustel_core::reference::ReferenceParam {
        name,
        r#type,
        description,
    }
}

const CHUNK_PARAMS: &[rustel_core::reference::ReferenceParam] = &[
    param(
        "n",
        "number | Pattern",
        "number of parts to divide the pattern into",
    ),
    param("func", "function", "function to apply to each part in turn"),
];

const FUNC_PARAM: &[rustel_core::reference::ReferenceParam] =
    &[param("func", "Function", "the function to apply")];

/// The compatibility shims' documentation, carried beside their
/// registrations: Documentation text from the Strudel project
/// (AGPL-3.0-or-later), https://strudel.cc.
const PLY_WITH: rustel_core::reference::ReferenceEntry = rustel_core::reference::ReferenceEntry {
    name: "plyWith",
    synonyms: &["plywith"],
    summary: "The plyWith function repeats each event the given number of times, applying the given function to each event.",
    description: "The plyWith function repeats each event the given number of times, applying the given function to each event.",
    params: &[
        rustel_core::reference::ReferenceParam {
            name: "factor",
            r#type: "number | Pattern",
            description: "how many times to repeat",
        },
        rustel_core::reference::ReferenceParam {
            name: "func",
            r#type: "function",
            description: "function to apply, given the pattern",
        },
    ],
    examples: &["\"<0 [2 4]>\"\n.plyWith(4, (p) => p.add(2))\n.scale(\"C:minor\").note()"],
    tags: &["temporal"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
};

const PLY_FOR_EACH: rustel_core::reference::ReferenceEntry =
    rustel_core::reference::ReferenceEntry {
        name: "plyForEach",
        synonyms: &["plyforeach"],
        summary: "The plyForEach function repeats each event the given number of times, applying the given function to each event.",
        description: "The plyForEach function repeats each event the given number of times, applying the given function to each event.\nThis version of ply uses the iteration index as an argument to the function, similar to echoWith.",
        params: &[
            rustel_core::reference::ReferenceParam {
                name: "factor",
                r#type: "number | Pattern",
                description: "how many times to repeat",
            },
            rustel_core::reference::ReferenceParam {
                name: "func",
                r#type: "function",
                description: "function to apply, given the pattern and the iteration index",
            },
        ],
        examples: &[
            "\"<0 [2 4]>\"\n.plyForEach(4, (p,n) => p.add(n*2))\n.scale(\"C:minor\").note()",
        ],
        tags: &["temporal"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    };

const LOOP_AT: rustel_core::reference::ReferenceEntry = rustel_core::reference::ReferenceEntry {
    name: "loopAt",
    synonyms: &["loopat"],
    summary: "Makes the sample fit the given number of cycles by changing the speed.",
    description: "Makes the sample fit the given number of cycles by changing the speed.",
    params: &[param(
        "factor",
        "number | Pattern",
        "number of cycles to fit the sample into",
    )],
    examples: &[
        "samples({ rhodes: 'https://cdn.freesound.org/previews/132/132051_316502-lq.mp3' })\ns(\"rhodes\").loopAt(2)",
    ],
    tags: &["samples", "pitch"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
};

const FIT: rustel_core::reference::ReferenceEntry = rustel_core::reference::ReferenceEntry {
    name: "fit",
    synonyms: &[],
    summary: "Makes the sample fit its event duration.",
    description: "Makes the sample fit its event duration. Good for rhythmical loops like drum breaks.\nSimilar to `loopAt`.",
    params: &[],
    examples: &[
        "samples({ rhodes: 'https://cdn.freesound.org/previews/132/132051_316502-lq.mp3' })\ns(\"rhodes/2\").fit()",
    ],
    tags: &["samples", "pitch"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
};

const CHUNK_INTO: rustel_core::reference::ReferenceEntry = rustel_core::reference::ReferenceEntry {
    name: "chunkInto",
    synonyms: &["chunkinto"],
    summary: "Like `chunk`, but the function is applied to a looped subcycle of the source pattern.",
    description: "Like `chunk`, but the function is applied to a looped subcycle of the source pattern.",
    params: CHUNK_PARAMS,
    examples: &["sound(\"bd sd ht lt bd - cp lt\").chunkInto(4, hurry(2))\n  .bank(\"tr909\")"],
    tags: &["temporal"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
};

const CHUNK_BACK_INTO: rustel_core::reference::ReferenceEntry =
    rustel_core::reference::ReferenceEntry {
        name: "chunkBackInto",
        synonyms: &["chunkbackinto"],
        summary: "Like `chunkInto`, but moves backwards through the chunks.",
        description: "Like `chunkInto`, but moves backwards through the chunks.",
        params: CHUNK_PARAMS,
        examples: &[
            "sound(\"bd sd ht lt bd - cp lt\").chunkBackInto(4, hurry(2))\n  .bank(\"tr909\")",
        ],
        tags: &["temporal"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    };

const HSL_REF: rustel_core::reference::ReferenceEntry = rustel_core::reference::ReferenceEntry {
    name: "hsl",
    synonyms: &[],
    summary: "Sets the pattern's color from hue, saturation, and lightness (0 to 1).",
    description: "Sets the pattern's color to `hsl(<h>turn,<s*100>%,<l*100>%)`.",
    params: &[
        rustel_core::reference::ReferenceParam {
            name: "h",
            r#type: "number | Pattern",
            description: "hue in turns (0 to 1)",
        },
        rustel_core::reference::ReferenceParam {
            name: "s",
            r#type: "number | Pattern",
            description: "saturation (0 to 1)",
        },
        rustel_core::reference::ReferenceParam {
            name: "l",
            r#type: "number | Pattern",
            description: "lightness (0 to 1)",
        },
    ],
    examples: &["note(\"c3 e3 g3 b3\").hsl(\"0 0.25 0.5 0.75\", 0.9, 0.6)._pianoroll()"],
    tags: &["visualization"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
};

const HSLA_REF: rustel_core::reference::ReferenceEntry = rustel_core::reference::ReferenceEntry {
    name: "hsla",
    synonyms: &[],
    summary: "Sets the pattern's color from hue, saturation, lightness, and alpha (0 to 1).",
    description: "Sets the pattern's color to `hsla(<h>turn,<s*100>%,<l*100>%,<a>)`.",
    params: &[
        rustel_core::reference::ReferenceParam {
            name: "h",
            r#type: "number | Pattern",
            description: "hue in turns (0 to 1)",
        },
        rustel_core::reference::ReferenceParam {
            name: "s",
            r#type: "number | Pattern",
            description: "saturation (0 to 1)",
        },
        rustel_core::reference::ReferenceParam {
            name: "l",
            r#type: "number | Pattern",
            description: "lightness (0 to 1)",
        },
        rustel_core::reference::ReferenceParam {
            name: "a",
            r#type: "number | Pattern",
            description: "alpha (0 to 1)",
        },
    ],
    examples: &["note(\"c3 e3 g3 b3\").hsla(\"0 0.25 0.5 0.75\", 0.9, 0.6, 0.8)._pianoroll()"],
    tags: &["visualization"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
};

const COMPRESS_SPAN: rustel_core::reference::ReferenceEntry =
    rustel_core::reference::ReferenceEntry {
        name: "compressSpan",
        synonyms: &["compressspan"],
        summary: "Compresses each cycle into the given TimeSpan.",
        description: "Equivalent to `compress(span.begin, span.end)`.",
        params: &[param(
            "span",
            "TimeSpan",
            "part of the cycle to compress into",
        )],
        examples: &[],
        tags: &["temporal"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    };

const FOCUS_SPAN: rustel_core::reference::ReferenceEntry = rustel_core::reference::ReferenceEntry {
    name: "focusSpan",
    synonyms: &["focusspan"],
    summary: "Focuses each cycle into the given TimeSpan.",
    description: "Equivalent to `focus(span.begin, span.end)`.",
    params: &[param("span", "TimeSpan", "part of the cycle to focus on")],
    examples: &[],
    tags: &["temporal"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
};

const ZOOM_ARC: rustel_core::reference::ReferenceEntry = rustel_core::reference::ReferenceEntry {
    name: "zoomArc",
    synonyms: &["zoomarc"],
    summary: "Zooms into the given TimeSpan of each cycle.",
    description: "Equivalent to `zoom(span.begin, span.end)`.",
    params: &[param("span", "TimeSpan", "part of the cycle to play")],
    examples: &[],
    tags: &["temporal"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
};

const RESCALE_REF: rustel_core::reference::ReferenceEntry =
    rustel_core::reference::ReferenceEntry {
        name: "rescale",
        synonyms: &[],
        summary: "Scales `x`, `y`, `w`, and `h` pattern controls by a factor.",
        description: "Equivalent to `pat.mul(x(f).w(f).y(f).h(f))`.",
        params: &[param("f", "number | Pattern", "scale factor")],
        examples: &[],
        tags: &["visualization"],
        no_autocomplete: true,
        deprecated: false,
        origin: "rustel",
    };

const MOVE_XY_REF: rustel_core::reference::ReferenceEntry =
    rustel_core::reference::ReferenceEntry {
        name: "moveXY",
        synonyms: &[],
        summary: "Offsets `x` and `y` pattern controls.",
        description: "Equivalent to `pat.add(x(dx).y(dy))`.",
        params: &[
            param("dx", "number | Pattern", "amount to add to `x`"),
            param("dy", "number | Pattern", "amount to add to `y`"),
        ],
        examples: &[],
        tags: &["visualization"],
        no_autocomplete: true,
        deprecated: false,
        origin: "rustel",
    };

const ZOOM_IN_REF: rustel_core::reference::ReferenceEntry =
    rustel_core::reference::ReferenceEntry {
        name: "zoomIn",
        synonyms: &[],
        summary: "Scales and recenters `x`, `y`, `w`, and `h` pattern controls.",
        description: "Rescales by `f` and shifts `x` and `y` by `(1 - f) / 2`.",
        params: &[param("f", "number | Pattern", "scale factor")],
        examples: &[],
        tags: &["visualization"],
        no_autocomplete: true,
        deprecated: false,
        origin: "rustel",
    };

const fn pattern_helper_ref(
    name: &'static str,
    summary: &'static str,
    description: &'static str,
    params: &'static [rustel_core::reference::ReferenceParam],
    tags: &'static [&'static str],
    no_autocomplete: bool,
) -> rustel_core::reference::ReferenceEntry {
    rustel_core::reference::ReferenceEntry {
        name,
        synonyms: &[],
        summary,
        description,
        params,
        examples: &[],
        tags,
        no_autocomplete,
        deprecated: false,
        origin: "rustel",
    }
}

pub(in crate::install) const REFERENCE_ENTRIES: &[rustel_core::reference::ReferenceEntry] = &[
    PLY_WITH,
    PLY_FOR_EACH,
    LOOP_AT,
    FIT,
    CHUNK_INTO,
    CHUNK_BACK_INTO,
    HSL_REF,
    HSLA_REF,
    COMPRESS_SPAN,
    FOCUS_SPAN,
    ZOOM_ARC,
    RESCALE_REF,
    MOVE_XY_REF,
    ZOOM_IN_REF,
    pattern_helper_ref(
        "appRight",
        "Applies a pattern of functions to a pattern of values, keeping the right structure.",
        "Applies each function hap from the left pattern to intersecting value haps on the right, preserving the right pattern's whole spans.",
        &[param("pat_val", "Pattern", "")],
        &["internals"],
        true,
    ),
    pattern_helper_ref(
        "appWhole",
        "Applies a pattern of functions to a pattern of values with a custom whole-combining function.",
        "Combines intersecting function and value haps using `wholeFunc(wholeA, wholeB)` to build each output hap's whole span.",
        &[
            param("wholeFunc", "Function", "combines the two whole spans"),
            param("pat_val", "Pattern", ""),
        ],
        &["internals"],
        true,
    ),
    pattern_helper_ref(
        "asNumber",
        "Converts each event value to a JavaScript number.",
        "Maps each hap value through `Number(value)`.",
        &[],
        &["values"],
        false,
    ),
    pattern_helper_ref(
        "bindWhole",
        "Monadic bind with a custom whole-combining function.",
        "Maps each event value to a pattern and joins the inner haps using `wholeFunc(outerWhole, innerWhole)`.",
        &[
            param("wholeFunc", "Function", "combines the two whole spans"),
            param("func", "Function", "returns a pattern for each value"),
        ],
        &["internals"],
        true,
    ),
    pattern_helper_ref(
        "defragmentHaps",
        "Merges adjacent hap fragments that share the same whole span and value.",
        "Combines split parts of identical discrete haps back into single contiguous haps.",
        &[],
        &["internals"],
        true,
    ),
    pattern_helper_ref(
        "discreteOnly",
        "Removes continuous (whole-less) haps from a pattern.",
        "Filters a pattern to keep only discrete events that carry a `whole` timespan.",
        &[],
        &["internals"],
        true,
    ),
    pattern_helper_ref(
        "firstCycle",
        "Queries the pattern over its first cycle (0 to 1).",
        "Returns the array of haps in cycle `[0, 1)`. Pass `true` to keep source context metadata.",
        &[param("withContext", "boolean", "keep the source context")],
        &["internals"],
        true,
    ),
    pattern_helper_ref(
        "firstNCycles",
        "Queries the first n cycles.",
        "Returns the events from cycle 0 up to n. Pass true to keep the source locations.",
        &[
            param("n", "number", "number of cycles"),
            param("withContext", "boolean", "keep the source context"),
        ],
        &["internals"],
        true,
    ),
    pattern_helper_ref(
        "firstCycleValues",
        "Array of event values in the pattern's first cycle.",
        "Getter returning `this.firstCycle().map((hap) => hap.value)`.",
        &[],
        &["internals"],
        true,
    ),
    pattern_helper_ref(
        "onsetsOnly",
        "Keeps only haps that contain their onset.",
        "Filters a pattern to keep only haps where `hap.hasOnset()` is true (`whole.begin == part.begin`).",
        &[],
        &["internals"],
        true,
    ),
    pattern_helper_ref(
        "showFirstCycle",
        "Human-readable summary lines for the pattern's first cycle.",
        "Getter returning formatted `value: begin - end` strings for each hap in cycle `[0, 1)`.",
        &[],
        &["internals"],
        true,
    ),
    pattern_helper_ref(
        "stripContext",
        "Clears context metadata from every hap in the pattern.",
        "Removes source locations and other context fields from each event.",
        &[],
        &["internals"],
        true,
    ),
    pattern_helper_ref(
        "withContext",
        "Transforms each hap's context object with a function.",
        "Applies `func(context)` to every hap produced by the pattern.",
        FUNC_PARAM,
        &["internals"],
        true,
    ),
    pattern_helper_ref(
        "withHapSpan",
        "Transforms every hap's `whole` and `part` timespans with a function.",
        "Maps each event's timespans via `hap.withSpan(func)`.",
        FUNC_PARAM,
        &["internals"],
        true,
    ),
    pattern_helper_ref(
        "withHapTime",
        "Transforms every hap's timespan endpoints with a time function.",
        "Applies `func` to the `begin` and `end` of each event's `whole` and `part` spans.",
        FUNC_PARAM,
        &["internals"],
        true,
    ),
    pattern_helper_ref(
        "withLoc",
        "Attaches a source span `[start, end]` to every hap's context.",
        "Adds `{ start, end }` to each event's `context.locations` for editor highlighting.",
        &[
            param("start", "number", "first character of the span"),
            param("end", "number", "end of the span"),
        ],
        &["internals"],
        true,
    ),
    pattern_helper_ref(
        "withQuerySpanMaybe",
        "Transforms each incoming query timespan, returning no events if the callback returns nullish.",
        "Replaces the query span with `func(span)` before querying, or yields an empty result when `func` returns null/undefined.",
        FUNC_PARAM,
        &["internals"],
        true,
    ),
    pattern_helper_ref(
        "withQueryTime",
        "Transforms each incoming query timespan's endpoints with a time function.",
        "Maps the query span's `begin` and `end` through `func` before querying.",
        FUNC_PARAM,
        &["internals"],
        true,
    ),
    pattern_helper_ref(
        "withState",
        "Transforms the query `State` object before querying the pattern.",
        "Queries the underlying pattern with `func(state)`.",
        FUNC_PARAM,
        &["internals"],
        true,
    ),
    pattern_helper_ref(
        "setContext",
        "Replaces each hap's context object with the given context.",
        "Equivalent to `withContext(() => context)`.",
        &[param("context", "Object", "")],
        &["internals"],
        true,
    ),
    pattern_helper_ref(
        "bjorklund",
        "Returns a Euclidean rhythm array of 0s and 1s.",
        "Distributes `pulses` evenly across `steps` using the Bjorklund algorithm. Negative pulses invert the result.",
        &[
            param("pulses", "number", "number of ones"),
            param("steps", "number", "length of the array"),
            param("rotation", "number", "optional offset in steps"),
        ],
        &["rhythm"],
        false,
    ),
    pattern_helper_ref(
        "isPattern",
        "Returns true when the given value is a Pattern.",
        "Checks whether a value is a Pattern instance.",
        &[param("value", "*", "")],
        &["internals"],
        true,
    ),
    pattern_helper_ref(
        "slowcatPrime",
        "Concatenates patterns one cycle at a time without slowing them down.",
        "Switches between patterns each cycle while keeping each pattern's own cycle clock advancing.",
        &[param("pats", "...any", "the patterns to concatenate")],
        &["combiners"],
        false,
    ),
    pattern_helper_ref(
        "createParam",
        "Creates a custom control parameter function and installs it on Pattern.prototype.",
        "Returns a control function `fn(value, pat)` and installs `.name(value)` on `Pattern.prototype`.",
        &[param("name", "string", "name of the control")],
        &["internals"],
        false,
    ),
    pattern_helper_ref(
        "createParams",
        "Creates several custom control parameters and returns them in an object.",
        "Calls `createParam` for each given name and returns an object mapping each name to its control function.",
        &[param("names", "...string", "names of the controls")],
        &["internals"],
        false,
    ),
];

fn format_css_number(value: f64) -> String {
    if value.is_nan() {
        "NaN".to_owned()
    } else if value.is_infinite() {
        if value.is_sign_positive() {
            "Infinity".to_owned()
        } else {
            "-Infinity".to_owned()
        }
    } else {
        // `+ 0.0` normalizes `-0` to `0`, matching JavaScript template strings.
        format!("{}", value + 0.0)
    }
}

fn fraction_field(value: &Value) -> Option<Fraction> {
    let materialized = rustel_core::materialize_js_value(value);
    if let Some(frac) = rustel_core::register::value_to_fraction(&materialized) {
        return Some(frac);
    }
    let object = materialized.as_object()?;
    let n = object.get("n")?.as_f64()?;
    let d = object.get("d")?.as_f64()?;
    let s = object.get("s")?.as_f64()?;
    if !n.is_finite() || !d.is_finite() || !s.is_finite() || d == 0.0 {
        return None;
    }
    if n.fract() != 0.0 || d.fract() != 0.0 || s.fract() != 0.0 {
        return None;
    }
    let num = (s as i128).checked_mul(n as i128)?;
    Fraction::checked_new(num, d as i128)
}

fn span_arg(args: &[Value], index: usize) -> Option<rustel_core::TimeSpan> {
    let value = args.get(index)?;
    let materialized = rustel_core::materialize_js_value(value);
    let object = materialized.as_object()?;
    let begin = fraction_field(object.get("begin")?)?;
    let end = fraction_field(object.get("end")?)?;
    Some(rustel_core::TimeSpan::new(begin, end))
}

fn apply_color_css<P: PatOps>(pat: P, css: String) -> P {
    let color = rustel_core::controls::default_control_registry()
        .get("color")
        .expect("color control");
    let value = P::pat_pure(Value::Str(css.into()));
    let alignment = rustel_core::compose::default_alignment();
    if alignment == rustel_core::compose::Alignment::In {
        match pat.set_constant_control(color, &value) {
            Ok(set) => return set,
            Err(back) => {
                let named = value.map_control(color, false);
                return rustel_core::compose::compose(
                    &back,
                    &named,
                    rustel_core::compose::ComposeOp::Set,
                    alignment,
                );
            }
        }
    }
    let named = value.map_control(color, false);
    rustel_core::compose::compose(
        &pat,
        &named,
        rustel_core::compose::ComposeOp::Set,
        alignment,
    )
}

fn pure_like<P: PatOps>(_sample: &P, value: Value) -> P {
    P::pat_pure(value)
}

fn query_error_like<P: PatOps>(_sample: &P, message: &str) -> P {
    P::pat_query_error(message.into())
}

fn registration(
    names: &[&str],
    reference: rustel_core::reference::ReferenceEntry,
    arity: usize,
    function_argument: FunctionArgument,
    func: CombinatorFn,
) -> Registration {
    // The arity counts the pattern itself.
    debug_assert_eq!(
        reference.params.len() + 1,
        arity,
        "`{}` documents other arguments than it reads",
        reference.name
    );
    Registration {
        names: names.iter().map(|name| Arc::from(*name)).collect(),
        reference,
        declared_in: DeclaredIn::PatternModule,
        function_argument,
        arity,
        patternify: true,
        preserve_steps: false,
        join: JoinKind::Inner,
        func,
    }
}

#[derive(Trace, JsLifetime)]
struct NativeLogMapper<'js> {
    formatter: Option<rquickjs::Value<'js>>,
    #[qjs(skip_trace)]
    values_only: bool,
}

fn call_method<'js>(
    ctx: &Ctx<'js>,
    receiver: rquickjs::Value<'js>,
    name: &str,
    values: impl IntoIterator<Item = rquickjs::Value<'js>>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let object = receiver
        .as_object()
        .ok_or_else(|| rquickjs::Exception::throw_type(ctx, "receiver is not an object"))?;
    let function: Function = object.get(name)?;
    crate::js_util::call_with_this(&function, receiver, values)
}

fn default_log_value<'js>(ctx: &Ctx<'js>, value: rquickjs::Value<'js>) -> rquickjs::Result<String> {
    if value.is_null() || !value.is_object() || value.is_function() {
        return Ok(rquickjs::Coerced::<String>::from_js(ctx, value)?.0);
    }
    let object = value.as_object().expect("object value");
    let mut parts = Vec::new();
    for property in object.props::<String, rquickjs::Value>() {
        let (key, value) = property?;
        let value = rquickjs::Coerced::<String>::from_js(ctx, value)?.0;
        parts.push(format!("{key}:{value}"));
    }
    Ok(parts.join(" "))
}

impl_callable_js_class!(NativeLogMapper<'js>, "NativeLogMapper", |this, params| {
    let (formatter, values_only) = {
        let state = this.borrow();
        (state.formatter.clone(), state.values_only)
    };
    let hap = params
        .arg(0)
        .unwrap_or_else(|| rquickjs::Value::new_undefined(params.ctx().clone()));
    let hap_object = hap
        .as_object()
        .ok_or_else(|| rquickjs::Exception::throw_type(params.ctx(), "hap is not an object"))?;
    let value: rquickjs::Value = hap_object.get("value")?;
    // An update of `groupmod` is no note, as for `print()`.
    if let Some(controls) = value.as_object()
        && controls
            .get::<_, Option<rquickjs::Coerced<String>>>("dough")?
            .is_some_and(|kind| kind.0 == "update_group")
    {
        return Ok(hap);
    }
    let line = match formatter {
        Some(formatter) => {
            let formatter = formatter.into_function().ok_or_else(|| {
                rquickjs::Exception::throw_type(params.ctx(), "func is not a function")
            })?;
            let input = if values_only { value } else { hap.clone() };
            let output: rquickjs::Value = formatter.call((input,))?;
            rquickjs::Coerced::<String>::from_js(params.ctx(), output)?.0
        }
        None if values_only => {
            format!("[hap] {}", default_log_value(params.ctx(), value)?)
        }
        None => {
            let shown = call_method(
                params.ctx(),
                hap.clone(),
                "showWhole",
                [rquickjs::Value::new_bool(params.ctx().clone(), true)],
            )?;
            format!(
                "[hap] {}",
                rquickjs::Coerced::<String>::from_js(params.ctx(), shown)?.0
            )
        }
    };

    let context: rquickjs::Object = hap_object.get("context")?;
    // A second `.log()` in a chain adds its line after the first.
    let line = match context.get::<_, Option<rquickjs::Coerced<String>>>("logLine")? {
        Some(earlier) => format!("{}\n{line}", earlier.0),
        None => line,
    };
    let next = rquickjs::Object::new(params.ctx().clone())?;
    for property in context.props::<String, rquickjs::Value>() {
        let (key, value) = property?;
        next.set(key, value)?;
    }
    next.set("logLine", line)?;
    call_method(params.ctx(), hap, "setContext", [next.into_value()])
});

fn log_pattern<'js>(
    ctx: Ctx<'js>,
    This(pattern): This<rquickjs::Value<'js>>,
    args: Rest<rquickjs::Value<'js>>,
    values_only: bool,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let formatter = args
        .0
        .first()
        .filter(|value| !value.is_undefined())
        .cloned();
    let mapper = rquickjs::Class::instance(
        ctx.clone(),
        NativeLogMapper {
            formatter,
            values_only,
        },
    )?
    .into_value()
    .into_function()
    .expect("a callable class is a function");
    mapper.set_name("")?;
    mapper.set_length(1)?;
    mapper.set_constructor(false);
    call_method(&ctx, pattern, "withHap", [mapper.into_value()])
}

/// A whole number of digits from `options[name]`. A missing option or one
/// that is not a finite number gives `default`; a negative number gives 0.
fn print_digits<'js>(
    options: Option<&rquickjs::Object<'js>>,
    name: &str,
    default: u32,
) -> rquickjs::Result<u32> {
    let Some(options) = options else {
        return Ok(default);
    };
    let value: rquickjs::Value = options.get(name)?;
    Ok(value
        .as_number()
        .filter(|digits| digits.is_finite())
        // `as` truncates and saturates: -2.5 is 0, 2.5 is 2.
        .map_or(default, |digits| digits as u32))
}

/// `pattern.print({ round, padding })`. `calls` is
/// [`JsBridge::print_calls`], the N of the `print(line:N)` label.
fn print_pattern<'js>(
    ctx: Ctx<'js>,
    this: rquickjs::function::This<rquickjs::Class<'js, NativePatternWrapper<'js>>>,
    args: rquickjs::function::Rest<rquickjs::Value<'js>>,
    calls: &Cell<u32>,
) -> NativeResult<'js> {
    let options = args.0.first().and_then(rquickjs::Value::as_object);
    let round = print_digits(options, "round", rustel_core::PrintFormat::DEFAULT_ROUND)?;
    let padding = print_digits(
        options,
        "padding",
        rustel_core::PrintFormat::DEFAULT_PADDING,
    )?;
    let call = calls.get().saturating_add(1);
    calls.set(call);
    let format = rustel_core::PrintFormat::new(call, round, padding);
    let (pattern, sidecar) = {
        let wrapper = this.0.borrow();
        (wrapper.pattern.print(format), Sidecar::of(&wrapper))
    };
    derive_wrapper(ctx, pattern, &[sidecar])
}

fn collect<'js>(
    ctx: Ctx<'js>,
    this: rquickjs::function::This<rquickjs::Class<'js, NativePatternWrapper<'js>>>,
) -> NativeResult<'js> {
    let (pattern, sidecar) = {
        let wrapper = this.0.borrow();
        (wrapper.pattern.collect(), Sidecar::of(&wrapper))
    };
    derive_wrapper(ctx, pattern, &[sidecar])
}

fn remove_undefineds_method<'js>(
    ctx: Ctx<'js>,
    this: rquickjs::function::This<rquickjs::Class<'js, NativePatternWrapper<'js>>>,
) -> NativeResult<'js> {
    let (pattern, sidecar) = {
        let wrapper = this.0.borrow();
        let filtered = wrapper.pattern.map_haps_native(|hap| {
            (!matches!(
                rustel_core::materialize_js_value(&hap.value),
                Value::Undefined
            ))
            .then(|| hap.clone())
        });
        (filtered, Sidecar::of(&wrapper))
    };
    derive_wrapper(ctx, pattern, &[sidecar])
}

#[derive(Trace, JsLifetime)]
struct ConstantContextMapper<'js> {
    context: rquickjs::Value<'js>,
}

impl_callable_js_class!(
    ConstantContextMapper<'js>,
    "ConstantContextMapper",
    |this, _params| { Ok(this.borrow().context.clone()) }
);

fn set_context_method<'js>(
    ctx: Ctx<'js>,
    This(pattern): This<rquickjs::Value<'js>>,
    args: Rest<rquickjs::Value<'js>>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let context = args
        .0
        .first()
        .cloned()
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    let mapper = rquickjs::Class::instance(ctx.clone(), ConstantContextMapper { context })?
        .into_value()
        .into_function()
        .expect("a callable class is a function");
    mapper.set_name("")?;
    mapper.set_length(1)?;
    mapper.set_constructor(false);
    call_method(&ctx, pattern, "withContext", [mapper.into_value()])
}

const MAX_CUSTOM_PARAM_NAME_BYTES: usize = 128;

fn is_valid_custom_param_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_CUSTOM_PARAM_NAME_BYTES
        && !matches!(
            name,
            "__proto__" | "constructor" | "prototype" | "toString" | "valueOf"
        )
}

fn wrap_custom_param(key: &Arc<str>, pattern: Pattern) -> Pattern {
    let key = Arc::clone(key);
    pattern.fmap(move |value| Value::object([(key.as_ref().to_owned(), value.clone())]))
}

fn apply_custom_param(key: &Arc<str>, receiver: Pattern, value: Option<Pattern>) -> Pattern {
    match value {
        Some(value) => {
            let named = wrap_custom_param(key, value);
            rustel_core::compose::compose(
                &receiver,
                &named,
                rustel_core::compose::ComposeOp::Set,
                rustel_core::compose::default_alignment(),
            )
        }
        None => wrap_custom_param(key, receiver),
    }
}

fn install_custom_param<'js>(ctx: &Ctx<'js>, name: &str) -> rquickjs::Result<Function<'js>> {
    if !is_valid_custom_param_name(name) {
        return Err(throw_type_error(
            ctx,
            &format!("createParam: invalid parameter name '{name}'"),
        ));
    }
    let proto = rquickjs::Class::<NativePatternWrapper>::prototype(ctx)?
        .ok_or_else(|| throw_type_error(ctx, "Pattern has no prototype"))?;
    crate::surface::remember_surface_name(ctx, name)?;

    let key: Arc<str> = Arc::from(name);
    let method_key = Arc::clone(&key);
    let method = Function::new(
        ctx.clone(),
        hr_this_rest(move |ctx, this, args| {
            let (receiver, mut sidecars) = {
                let borrowed = this.0.borrow();
                (borrowed.pattern.clone(), vec![Sidecar::of(&borrowed)])
            };
            let value = match args.0.first() {
                Some(arg) if !arg.is_undefined() => {
                    let (pat, sidecar) = reify_bridged(&ctx, arg)?;
                    sidecars.push(sidecar);
                    Some(pat)
                }
                _ => None,
            };
            let pattern = apply_custom_param(&method_key, receiver, value);
            derive_wrapper(ctx, pattern, &sidecars)
        }),
    )?;
    configure_function(&method, name, 1, false)?;
    proto.prop(
        name,
        rquickjs::object::Property::from(method.clone())
            .writable()
            .configurable(),
    )?;
    let raw_name = format!("_{name}");
    proto.prop(
        raw_name.as_str(),
        rquickjs::object::Property::from(method)
            .writable()
            .configurable(),
    )?;

    let free_key = Arc::clone(&key);
    let free = Function::new(
        ctx.clone(),
        hr_rest(move |ctx, args| {
            let value = args
                .0
                .first()
                .cloned()
                .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
            let pat_arg = args.0.get(1);
            let is_truthy_pat = pat_arg.is_some_and(|p| {
                !(p.is_undefined()
                    || p.is_null()
                    || p.as_bool() == Some(false)
                    || p.as_number().is_some_and(|n| n == 0.0 || n.is_nan())
                    || p.as_string()
                        .is_some_and(|s| s.to_string().ok().is_some_and(|t| t.is_empty())))
            });
            if is_truthy_pat && let Some(pat_arg) = pat_arg {
                let (receiver, pat_sidecar) = reify_bridged(&ctx, pat_arg)?;
                let mut sidecars = vec![pat_sidecar];
                let val = if value.is_undefined() {
                    None
                } else {
                    let (pat, sidecar) = reify_bridged(&ctx, &value)?;
                    sidecars.push(sidecar);
                    Some(pat)
                };
                let pattern = apply_custom_param(&free_key, receiver, val);
                return derive_wrapper(ctx, pattern, &sidecars);
            }
            let (value_pat, sidecar) = reify_bridged(&ctx, &value)?;
            let pattern = wrap_custom_param(&free_key, value_pat);
            derive_wrapper(ctx, pattern, &[sidecar])
        }),
    )?;
    configure_function(&free, name, 2, false)?;
    Ok(free)
}

fn create_param_global<'js>(
    ctx: Ctx<'js>,
    args: Rest<rquickjs::Value<'js>>,
) -> rquickjs::Result<Function<'js>> {
    let Some(name_val) = args.0.first().and_then(rquickjs::Value::as_string) else {
        return Err(throw_type_error(
            &ctx,
            "createParam expects a string parameter name",
        ));
    };
    let name = name_val.to_string()?;
    install_custom_param(&ctx, &name)
}

fn create_params_global<'js>(
    ctx: Ctx<'js>,
    args: Rest<rquickjs::Value<'js>>,
) -> rquickjs::Result<rquickjs::Object<'js>> {
    let out = rquickjs::Object::new(ctx.clone())?;
    for arg in &args.0 {
        let Some(name_val) = arg.as_string() else {
            return Err(throw_type_error(
                &ctx,
                "createParams expects string parameter names",
            ));
        };
        let name = name_val.to_string()?;
        let param_fn = install_custom_param(&ctx, &name)?;
        out.set(name.as_str(), param_fn)?;
    }
    Ok(out)
}

fn unjoin<'js>(
    ctx: Ctx<'js>,
    this: rquickjs::function::This<rquickjs::Class<'js, NativePatternWrapper<'js>>>,
    args: rquickjs::function::Rest<rquickjs::Value<'js>>,
    flatten: bool,
) -> NativeResult<'js> {
    let (receiver, mut sidecars) = {
        let wrapper = this.0.borrow();
        (wrapper.pattern.clone(), vec![Sidecar::of(&wrapper)])
    };
    let pieces_value = args
        .0
        .first()
        .cloned()
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    let (pieces, sidecar) = reify_bridged(&ctx, &pieces_value)?;
    sidecars.push(sidecar);
    let transform = match args.0.get(1) {
        None => None,
        Some(value) if value.is_undefined() => None,
        Some(value) => {
            let Some(callable) = value.as_function() else {
                let pattern = rustel_core::query_error_pattern("func is not a function");
                return derive_wrapper(ctx, pattern, &sidecars);
            };
            let (id, sidecar) = bridge_callable(&ctx, callable.clone())?;
            sidecars.push(sidecar);
            Some(FunctionRef::js(id))
        }
    };
    let pattern = rustel_core::unjoin(receiver, pieces, transform.as_ref());
    derive_wrapper(
        ctx,
        if flatten {
            pattern.inner_join()
        } else {
            pattern
        },
        &sidecars,
    )
}

fn schedule_hook_method<'js>(
    ctx: Ctx<'js>,
    this: rquickjs::function::This<rquickjs::Class<'js, NativePatternWrapper<'js>>>,
    args: rquickjs::function::Rest<rquickjs::Value<'js>>,
    kind: rustel_core::ScheduleHookKind,
) -> NativeResult<'js> {
    let (receiver, mut sidecars) = {
        let wrapper = this.0.borrow();
        (wrapper.pattern.clone(), vec![Sidecar::of(&wrapper)])
    };
    let Some(function) = args.0.first().and_then(rquickjs::Value::as_function) else {
        return derive_wrapper(ctx, receiver, &sidecars);
    };
    let dominant = match kind {
        rustel_core::ScheduleHookKind::TriggerTime => false,
        rustel_core::ScheduleHookKind::Schedule | rustel_core::ScheduleHookKind::Trigger => args
            .0
            .get(1)
            .and_then(rquickjs::Value::as_bool)
            .unwrap_or(false),
    };
    let (id, sidecar) = bridge_callable(&ctx, function.clone())?;
    sidecars.push(sidecar);
    let hook = rustel_core::ScheduleHook {
        callback: id,
        kind,
        dominant,
    };
    derive_wrapper(ctx, receiver.with_schedule_hook(hook), &sidecars)
}

fn key_down_now<'js>(
    ctx: Ctx<'js>,
    args: rquickjs::function::Rest<rquickjs::Value<'js>>,
    settings: &rustel_core::settings::RuntimeSettings,
) -> rquickjs::Result<bool> {
    let Some(first) = args.0.first() else {
        return Ok(false);
    };
    let (value, _) = materialize_js_value(&ctx, first)?;
    Ok(settings.with(|| rustel_core::settings::is_key_chord_down(&value)))
}

const DEFAULT_MQTT_HOST: &str = "mqtt://127.0.0.1:1883";
const DEFAULT_ROBOT_ADDRESS: &str = "ws://192.168.8.248:9001/mqtt";

fn optional_mqtt_string<'js>(
    ctx: &Ctx<'js>,
    value: Option<&rquickjs::Value<'js>>,
) -> rquickjs::Result<Option<String>> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_undefined() || value.is_null() {
        return Ok(None);
    }
    Ok(Some(
        rquickjs::Coerced::<String>::from_js(ctx, value.clone())?.0,
    ))
}

#[derive(Clone)]
struct MqttConfig {
    host: String,
    topic: Option<String>,
    username: Option<String>,
    password: Option<String>,
    client: Option<String>,
    latency: f64,
    add_meta: bool,
}

fn attach_mqtt_route(receiver: rustel_core::Pattern, config: MqttConfig) -> rustel_core::Pattern {
    receiver.fmap(move |value: &Value| {
        let mut entries: Vec<(String, Value)> = match value.as_object() {
            Some(map) => map.iter().map(|(k, v)| (k.to_owned(), v.clone())).collect(),
            None => vec![("__mqttRaw".to_owned(), value.clone())],
        };
        let mut set_field = |key: &str, val: Value| {
            if let Some(existing) = entries.iter_mut().find(|(k, _)| k == key) {
                existing.1 = val;
            } else {
                entries.push((key.to_owned(), val));
            }
        };
        set_field("__mqttHost", Value::Str(config.host.clone().into()));
        if let Some(topic) = &config.topic {
            set_field("__mqttTopic", Value::Str(topic.clone().into()));
        }
        if let Some(username) = &config.username {
            set_field("__mqttUser", Value::Str(username.clone().into()));
        }
        if let Some(password) = &config.password {
            set_field("__mqttPass", Value::Str(password.clone().into()));
        }
        if let Some(client) = &config.client {
            set_field("__mqttClient", Value::Str(client.clone().into()));
        }
        if config.latency != 0.0 {
            set_field("__mqttLatency", Value::F64(config.latency));
        }
        set_field("__mqttAddMeta", Value::Bool(config.add_meta));
        Value::object(entries)
    })
}

fn mqtt_method<'js>(
    ctx: Ctx<'js>,
    this: rquickjs::function::This<rquickjs::Class<'js, NativePatternWrapper<'js>>>,
    args: rquickjs::function::Rest<rquickjs::Value<'js>>,
) -> NativeResult<'js> {
    let (receiver, sidecar) = {
        let wrapper = this.0.borrow();
        (wrapper.pattern.clone(), Sidecar::of(&wrapper))
    };
    let username = optional_mqtt_string(&ctx, args.0.first())?.filter(|s| !s.is_empty());
    let password = optional_mqtt_string(&ctx, args.0.get(1))?;
    let topic = optional_mqtt_string(&ctx, args.0.get(2))?.filter(|s| !s.is_empty());
    let host = optional_mqtt_string(&ctx, args.0.get(3))?
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_MQTT_HOST.to_owned());
    let client = optional_mqtt_string(&ctx, args.0.get(4))?.filter(|s| !s.is_empty());
    let latency = args
        .0
        .get(5)
        .and_then(rquickjs::Value::as_number)
        .filter(|value| value.is_finite())
        .unwrap_or(0.0);
    let add_meta = args
        .0
        .get(6)
        .and_then(rquickjs::Value::as_bool)
        .unwrap_or(true);
    let pattern = attach_mqtt_route(
        receiver,
        MqttConfig {
            host,
            topic,
            username,
            password,
            client,
            latency,
            add_meta,
        },
    );
    derive_wrapper(ctx, pattern, &[sidecar])
}

fn robot_method<'js>(
    ctx: Ctx<'js>,
    this: rquickjs::function::This<rquickjs::Class<'js, NativePatternWrapper<'js>>>,
    args: rquickjs::function::Rest<rquickjs::Value<'js>>,
) -> NativeResult<'js> {
    let (receiver, sidecar) = {
        let wrapper = this.0.borrow();
        (wrapper.pattern.clone(), Sidecar::of(&wrapper))
    };
    let robot_id =
        optional_mqtt_string(&ctx, args.0.first())?.unwrap_or_else(|| "undefined".to_owned());
    let host = optional_mqtt_string(&ctx, args.0.get(1))?
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_ROBOT_ADDRESS.to_owned());
    let pattern = attach_mqtt_route(
        receiver,
        MqttConfig {
            host,
            topic: Some(format!("/move/{robot_id}")),
            username: None,
            password: None,
            client: None,
            latency: 0.0,
            add_meta: true,
        },
    );
    derive_wrapper(ctx, pattern, &[sidecar])
}

pub(super) fn install<'js>(
    runtime: &JsRuntime,
    ctx: &Ctx<'js>,
    proto: &rquickjs::Object<'js>,
    globals: &rquickjs::Object<'js>,
) -> Result<(), String> {
    for (name, kind) in [
        ("onSchedule", rustel_core::ScheduleHookKind::Schedule),
        ("onTrigger", rustel_core::ScheduleHookKind::Trigger),
    ] {
        let function = Function::new(ctx.clone(), move |ctx, this, args| {
            schedule_hook_method(ctx, this, args, kind)
        });
        define_method(
            proto,
            name,
            function.map_err(|error| error.to_string())?,
            "",
            1,
        )?;
    }
    let key_settings = runtime.core_settings.clone();
    let key_down_global = Function::new(ctx.clone(), move |ctx, args| {
        key_down_now(ctx, args, &key_settings)
    })
    .map_err(|error| error.to_string())?;
    configure_function(&key_down_global, "_keyDown", 1, false)
        .map_err(|error| error.to_string())?;
    globals
        .set("_keyDown", key_down_global)
        .map_err(|error| error.to_string())?;
    for (name, values_only) in [("log", false), ("logValues", true)] {
        let function = Function::new(ctx.clone(), move |ctx, this, args| {
            log_pattern(ctx, this, args, values_only)
        });
        define_method(
            proto,
            name,
            function.map_err(|error| error.to_string())?,
            "",
            0,
        )?;
    }
    let calls = runtime.bridge().print_calls.clone();
    let print = Function::new(ctx.clone(), move |ctx, this, args| {
        print_pattern(ctx, this, args, &calls)
    });
    define_method(
        proto,
        "print",
        print.map_err(|error| error.to_string())?,
        "",
        0,
    )?;

    let ply_with = registration(
        &["plyWith", "plywith"],
        PLY_WITH,
        3,
        FunctionArgument::Transformer,
        rustel_core::native_combinator!(|args, pat| timed("plyWith", || Ok(
            rustel_core::combinators::ply_with(&pat, time(args.first())?, function(args, 1))
        ))),
    );
    for name in ["plyWith", "plywith"] {
        install_registration(ctx, proto, globals, name, ply_with.clone(), false)?;
    }
    let ply_for_each = registration(
        &["plyForEach", "plyforeach"],
        PLY_FOR_EACH,
        3,
        FunctionArgument::Transformer,
        rustel_core::native_combinator!(|args, pat| timed("plyForEach", || Ok(
            rustel_core::combinators::ply_for_each(&pat, time(args.first())?, function(args, 1))
        ))),
    );
    for name in ["plyForEach", "plyforeach"] {
        install_registration(ctx, proto, globals, name, ply_for_each.clone(), true)?;
    }

    install_pattern_arguments(
        ctx,
        proto,
        globals,
        "slice",
        3,
        Arc::new(|patterns| {
            rustel_core::combinators::slice(&patterns[2], &patterns[0], &patterns[1])
        }),
    )?;
    install_pattern_arguments(
        ctx,
        proto,
        globals,
        "splice",
        3,
        Arc::new(|patterns| {
            rustel_core::combinators::slice(&patterns[2], &patterns[0], &patterns[1]).splice()
        }),
    )?;

    let loop_at = registration(
        &["loopAt", "loopat"],
        LOOP_AT,
        2,
        FunctionArgument::None,
        rustel_core::native_combinator!(|args, pat| timed("loopAt", || Ok(
            pat.loop_at(time(args.first())?)
        ))),
    );
    for name in ["loopAt", "loopat"] {
        install_registration(ctx, proto, globals, name, loop_at.clone(), false)?;
    }
    let fit = registration(
        &["fit"],
        FIT,
        1,
        FunctionArgument::None,
        rustel_core::native_combinator!(|_args, pat| pat.fit()),
    );
    install_registration(ctx, proto, globals, "fit", fit, false)?;

    install_pattern_arguments(
        ctx,
        proto,
        globals,
        "scrub",
        2,
        Arc::new(|patterns| rustel_core::combinators::scrub(&patterns[1], &patterns[0])),
    )?;
    for name in ["groupmod", "gmod"] {
        install_pattern_arguments(
            ctx,
            proto,
            globals,
            name,
            2,
            Arc::new(|patterns| rustel_core::combinators::group_mod(&patterns[1], &patterns[0])),
        )?;
    }
    for name in ["isobite", "cyclestruct", "cycleStruct"] {
        install_pattern_arguments(
            ctx,
            proto,
            globals,
            name,
            2,
            Arc::new(|patterns| rustel_core::combinators::isobite(&patterns[1], &patterns[0])),
        )?;
    }

    define_method(
        proto,
        "onTriggerTime",
        Function::new(ctx.clone(), |ctx, this, args| {
            schedule_hook_method(ctx, this, args, rustel_core::ScheduleHookKind::TriggerTime)
        })
        .map_err(|error| error.to_string())?,
        "",
        1,
    )?;
    define_method(
        proto,
        "mqtt",
        Function::new(ctx.clone(), mqtt_method).map_err(|error| error.to_string())?,
        "",
        0,
    )?;
    define_method(
        proto,
        "robot",
        Function::new(ctx.clone(), robot_method).map_err(|error| error.to_string())?,
        "",
        1,
    )?;
    define_method(
        proto,
        "unjoin",
        Function::new(ctx.clone(), |ctx, this, args| {
            unjoin(ctx, this, args, false)
        })
        .map_err(|error| error.to_string())?,
        "",
        1,
    )?;
    define_method(
        proto,
        "into",
        Function::new(ctx.clone(), |ctx, this, args| unjoin(ctx, this, args, true))
            .map_err(|error| error.to_string())?,
        "",
        2,
    )?;

    let chunk_into = registration(
        &["chunkInto", "chunkinto"],
        CHUNK_INTO,
        3,
        FunctionArgument::Transformer,
        CombinatorFn::Dynamic(Arc::new(|args, pat| {
            rustel_core::chunk_into(pat, number(args, 0), function(args, 1))
        })),
    );
    for name in ["chunkInto", "chunkinto"] {
        install_registration(ctx, proto, globals, name, chunk_into.clone(), false)?;
    }
    let chunk_back_into = registration(
        &["chunkBackInto", "chunkbackinto"],
        CHUNK_BACK_INTO,
        3,
        FunctionArgument::Transformer,
        CombinatorFn::Dynamic(Arc::new(|args, pat| {
            rustel_core::chunk_back_into(pat, number(args, 0), function(args, 1))
        })),
    );
    for name in ["chunkBackInto", "chunkbackinto"] {
        install_registration(ctx, proto, globals, name, chunk_back_into.clone(), false)?;
    }

    let hsl = registration(
        &["hsl"],
        HSL_REF,
        4,
        FunctionArgument::None,
        rustel_core::native_combinator!(|args, pat| {
            let h = format_css_number(number(args, 0));
            let s = format_css_number(number(args, 1) * 100.0);
            let l = format_css_number(number(args, 2) * 100.0);
            apply_color_css(pat, format!("hsl({h}turn,{s}%,{l}%)"))
        }),
    );
    install_registration(ctx, proto, globals, "hsl", hsl, false)?;
    let hsla = registration(
        &["hsla"],
        HSLA_REF,
        5,
        FunctionArgument::None,
        rustel_core::native_combinator!(|args, pat| {
            let h = format_css_number(number(args, 0));
            let s = format_css_number(number(args, 1) * 100.0);
            let l = format_css_number(number(args, 2) * 100.0);
            let a = format_css_number(number(args, 3));
            apply_color_css(pat, format!("hsla({h}turn,{s}%,{l}%,{a})"))
        }),
    );
    install_registration(ctx, proto, globals, "hsla", hsla, false)?;

    let compress_span = registration(
        &["compressSpan", "compressspan"],
        COMPRESS_SPAN,
        2,
        FunctionArgument::None,
        rustel_core::native_combinator!(|args, pat| {
            match span_arg(args, 0) {
                Some(span) => pat.compress(span.begin, span.end),
                None => query_error_like(&pat, "compressSpan expects a TimeSpan"),
            }
        }),
    );
    for name in ["compressSpan", "compressspan"] {
        install_registration(ctx, proto, globals, name, compress_span.clone(), false)?;
    }
    let focus_span = registration(
        &["focusSpan", "focusspan"],
        FOCUS_SPAN,
        2,
        FunctionArgument::None,
        rustel_core::native_combinator!(|args, pat| {
            match span_arg(args, 0) {
                Some(span) => pat.focus(span.begin, span.end),
                None => query_error_like(&pat, "focusSpan expects a TimeSpan"),
            }
        }),
    );
    for name in ["focusSpan", "focusspan"] {
        install_registration(ctx, proto, globals, name, focus_span.clone(), false)?;
    }
    let zoom_arc = registration(
        &["zoomArc", "zoomarc"],
        ZOOM_ARC,
        2,
        FunctionArgument::None,
        rustel_core::native_combinator!(|args, pat| {
            match span_arg(args, 0) {
                Some(span) => pat.zoom(span.begin, span.end),
                None => query_error_like(&pat, "zoomArc expects a TimeSpan"),
            }
        }),
    );
    for name in ["zoomArc", "zoomarc"] {
        install_registration(ctx, proto, globals, name, zoom_arc.clone(), false)?;
    }

    let rescale = registration(
        &["rescale"],
        RESCALE_REF,
        2,
        FunctionArgument::None,
        rustel_core::native_combinator!(|args, pat| {
            let factor = number(args, 0);
            let scale_obj = pure_like(
                &pat,
                Value::object([
                    ("x".into(), Value::F64(factor)),
                    ("y".into(), Value::F64(factor)),
                    ("w".into(), Value::F64(factor)),
                    ("h".into(), Value::F64(factor)),
                ]),
            );
            rustel_core::compose::compose(
                &pat,
                &scale_obj,
                rustel_core::compose::ComposeOp::Mul,
                rustel_core::compose::Alignment::In,
            )
        }),
    );
    install_registration(ctx, proto, globals, "rescale", rescale, false)?;
    let move_xy = registration(
        &["moveXY"],
        MOVE_XY_REF,
        3,
        FunctionArgument::None,
        rustel_core::native_combinator!(|args, pat| {
            let dx = number(args, 0);
            let dy = number(args, 1);
            let offset_obj = pure_like(
                &pat,
                Value::object([("x".into(), Value::F64(dx)), ("y".into(), Value::F64(dy))]),
            );
            rustel_core::compose::compose(
                &pat,
                &offset_obj,
                rustel_core::compose::ComposeOp::Add,
                rustel_core::compose::Alignment::In,
            )
        }),
    );
    install_registration(ctx, proto, globals, "moveXY", move_xy, false)?;
    let zoom_in = registration(
        &["zoomIn"],
        ZOOM_IN_REF,
        2,
        FunctionArgument::None,
        rustel_core::native_combinator!(|args, pat| {
            let factor = number(args, 0);
            let d = (1.0 - factor) / 2.0;
            let scale_obj = pure_like(
                &pat,
                Value::object([
                    ("x".into(), Value::F64(factor)),
                    ("y".into(), Value::F64(factor)),
                    ("w".into(), Value::F64(factor)),
                    ("h".into(), Value::F64(factor)),
                ]),
            );
            let scaled = rustel_core::compose::compose(
                &pat,
                &scale_obj,
                rustel_core::compose::ComposeOp::Mul,
                rustel_core::compose::Alignment::In,
            );
            let offset_obj = pure_like(
                &pat,
                Value::object([("x".into(), Value::F64(d)), ("y".into(), Value::F64(d))]),
            );
            rustel_core::compose::compose(
                &scaled,
                &offset_obj,
                rustel_core::compose::ComposeOp::Add,
                rustel_core::compose::Alignment::In,
            )
        }),
    );
    install_registration(ctx, proto, globals, "zoomIn", zoom_in, false)?;

    install_js_pattern_helpers(ctx, proto)?;

    define_method(
        proto,
        "collect",
        Function::new(ctx.clone(), collect).map_err(|error| error.to_string())?,
        "value",
        0,
    )?;
    define_method(
        proto,
        "removeUndefineds",
        Function::new(ctx.clone(), remove_undefineds_method).map_err(|error| error.to_string())?,
        "removeUndefineds",
        0,
    )?;
    define_method(
        proto,
        "setContext",
        Function::new(ctx.clone(), set_context_method).map_err(|error| error.to_string())?,
        "setContext",
        1,
    )?;

    let create_param =
        Function::new(ctx.clone(), create_param_global).map_err(|error| error.to_string())?;
    configure_function(&create_param, "createParam", 1, false)
        .map_err(|error| error.to_string())?;
    globals
        .set("createParam", create_param)
        .map_err(|error| error.to_string())?;

    let create_params =
        Function::new(ctx.clone(), create_params_global).map_err(|error| error.to_string())?;
    configure_function(&create_params, "createParams", 0, false)
        .map_err(|error| error.to_string())?;
    globals
        .set("createParams", create_params)
        .map_err(|error| error.to_string())?;

    for (name, arity) in [
        ("mask", 2),
        ("struct", 2),
        ("superimpose", 2),
        ("bite", 3),
        ("withValue", 2),
    ] {
        install_method_fallback(ctx, proto, globals, name, arity)?;
    }

    let scope: rquickjs::Object = globals
        .get("rustelScope")
        .map_err(|error| error.to_string())?;
    for name in [
        "slice",
        "splice",
        "loopAt",
        "loopat",
        "fit",
        "scrub",
        "plyWith",
        "plywith",
        "plyForEach",
        "plyforeach",
        "chunkInto",
        "chunkinto",
        "chunkBackInto",
        "chunkbackinto",
        "hsl",
        "hsla",
        "compressSpan",
        "compressspan",
        "focusSpan",
        "focusspan",
        "zoomArc",
        "zoomarc",
        "rescale",
        "moveXY",
        "zoomIn",
        "timeline",
    ] {
        scope.remove(name).map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Install the pure JS-bridged Pattern prototype helpers that match strudel.cc's
/// `Pattern` class (`firstCycle`, `firstCycleValues`, `showFirstCycle`,
/// `defragmentHaps`, `withQueryTime`, `withQuerySpanMaybe`, `withHapSpan`,
/// `withHapTime`, `withContext`, `withState`, `appWhole`, `bindWhole`).
fn install_js_pattern_helpers<'js>(
    ctx: &Ctx<'js>,
    proto: &rquickjs::Object<'js>,
) -> Result<(), String> {
    let installer: Function = ctx
        .eval(
            r#"(function (proto) {
                function def(name, fn) {
                    Object.defineProperty(proto, name, {
                        value: fn,
                        writable: true,
                        configurable: true,
                    });
                }
                def("firstCycle", function firstCycle(withContext = false) {
                    return this.firstNCycles(1, withContext);
                });
                def("firstNCycles", function firstNCycles(n, withContext = false) {
                    const self = withContext ? this : this.stripContext();
                    return self.query(new State(new TimeSpan(Fraction(0), Fraction(n))));
                });
                Object.defineProperty(proto, "firstCycleValues", {
                    get() {
                        return this.firstCycle().map((hap) => hap.value);
                    },
                    configurable: true,
                });
                Object.defineProperty(proto, "showFirstCycle", {
                    get() {
                        return this.firstCycle().map((hap) => {
                            const span = hap.whole || hap.part;
                            return `${hap.value}: ${span.begin.toFraction()} - ${span.end.toFraction()}`;
                        });
                    },
                    configurable: true,
                });
                def("defragmentHaps", function defragmentHaps() {
                    const pat = this.discreteOnly();
                    return pat.withHaps((haps) => {
                        const list = haps.slice();
                        const result = [];
                        for (let i = 0; i < list.length; ++i) {
                            let searching = true;
                            let a = list[i];
                            while (searching) {
                                const aVal = JSON.stringify(a.value);
                                let found = false;
                                for (let j = i + 1; j < list.length; ++j) {
                                    const b = list[j];
                                    if (a.whole && b.whole && a.whole.equals(b.whole)) {
                                        if (a.part.begin.equals(b.part.end) && aVal === JSON.stringify(b.value)) {
                                            a = new Hap(a.whole, new TimeSpan(b.part.begin, a.part.end), a.value, a.combineContext(b));
                                            list.splice(j, 1);
                                            found = true;
                                            break;
                                        } else if (b.part.begin.equals(a.part.end) && aVal === JSON.stringify(b.value)) {
                                            a = new Hap(a.whole, new TimeSpan(a.part.begin, b.part.end), a.value, a.combineContext(b));
                                            list.splice(j, 1);
                                            found = true;
                                            break;
                                        }
                                    }
                                }
                                if (!found) {
                                    searching = false;
                                }
                            }
                            result.push(a);
                        }
                        return result;
                    });
                });
                def("withQueryTime", function withQueryTime(func) {
                    return this.withQuerySpan((span) => span.withTime(func));
                });
                def("withQuerySpanMaybe", function withQuerySpanMaybe(func) {
                    const pat = this;
                    return new Pattern((state) => {
                        const nextSpan = func(state.span);
                        if (!nextSpan) return [];
                        return pat.query(state.setSpan(nextSpan));
                    });
                });
                def("withHapSpan", function withHapSpan(func) {
                    return this.withHap((hap) => hap.withSpan(func));
                });
                def("withHapTime", function withHapTime(func) {
                    return this.withHap((hap) => hap.withSpan((span) => span.withTime(func)));
                });
                def("withContext", function withContext(func) {
                    return this.withHap((hap) => hap.withContext(func));
                });
                def("withState", function withState(func) {
                    const pat = this;
                    return new Pattern((state) => pat.query(func(state)));
                });
                def("appWhole", function appWhole(wholeFunc, patVal) {
                    const patFunc = this;
                    const values = reify(patVal);
                    return new Pattern((state) => {
                        const hapFuncs = patFunc.query(state);
                        const hapVals = values.query(state);
                        const out = [];
                        for (const hf of hapFuncs) {
                            for (const hv of hapVals) {
                                const part = hf.part.intersection(hv.part);
                                if (part === undefined) continue;
                                out.push(new Hap(
                                    wholeFunc(hf.whole, hv.whole),
                                    part,
                                    hf.value(hv.value),
                                    hv.combineContext(hf),
                                ));
                            }
                        }
                        return out;
                    });
                });
                def("bindWhole", function bindWhole(chooseWhole, func) {
                    const patVal = this;
                    return new Pattern((state) => {
                        const out = [];
                        for (const a of patVal.query(state)) {
                            const inner = reify(func(a.value));
                            for (const b of inner.query(state.setSpan(a.part))) {
                                const locations = (a.context?.locations || []).concat(b.context?.locations || []);
                                out.push(new Hap(
                                    chooseWhole(a.whole, b.whole),
                                    b.part,
                                    b.value,
                                    Object.assign({}, a.context, b.context, { locations }),
                                ));
                            }
                        }
                        return out;
                    });
                });
            })"#,
        )
        .map_err(|error| error.to_string())?;
    installer
        .call::<_, ()>((proto.clone(),))
        .map_err(|error| error.to_string())
}
