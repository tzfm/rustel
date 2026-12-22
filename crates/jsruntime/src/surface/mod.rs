use super::*;

// -- higher-ranked closure coercions ----------------------------------------
//
// `Function::new` needs a closure that is generic over the JS lifetime, but a
// Rust closure written inline infers ONE lifetime and then fails the invariance
// check on `Class<'js, _>`. Passing it through a function whose bound is
// `for<'js>` forces the higher-ranked signature at the definition site. One
// helper per argument shape; each is a no-op at runtime.

pub(super) type NativeResult<'js> =
    rquickjs::Result<rquickjs::Class<'js, NativePatternWrapper<'js>>>;

pub(super) fn hr_rest<F>(f: F) -> F
where
    F: for<'js> Fn(Ctx<'js>, rquickjs::function::Rest<rquickjs::Value<'js>>) -> NativeResult<'js>,
{
    f
}

pub(super) fn hr_this_rest<F>(f: F) -> F
where
    F: for<'js> Fn(
        Ctx<'js>,
        rquickjs::function::This<rquickjs::Class<'js, NativePatternWrapper<'js>>>,
        rquickjs::function::Rest<rquickjs::Value<'js>>,
    ) -> NativeResult<'js>,
{
    f
}

/// One optional argument. Paired with [`set_function_length`] because rquickjs
/// cannot give both the arity and the tolerance this surface needs.
pub(super) fn hr_this_arg<F>(f: F) -> F
where
    F: for<'js> Fn(
        Ctx<'js>,
        rquickjs::function::This<rquickjs::Class<'js, NativePatternWrapper<'js>>>,
        rquickjs::function::Opt<rquickjs::Value<'js>>,
    ) -> NativeResult<'js>,
{
    f
}

/// Set `f.length`, which rquickjs derives from the Rust signature.
///
/// `polyBind`/`stepBind` are `length === 1` - ordinary class methods taking
/// `func` - and calling them with NO argument does not throw:
/// `fmap(undefined)` constructs and fails at query time. rquickjs offers those
/// two properties on different parameter types and no type with both. A
/// required `Value` reports 1 but rejects the zero-argument call outright, so
/// `pure('bd').polyBind()` would throw where Strudel returns no haps;
/// `Opt<Value>` accepts the call but reports 0.
///
/// Use `Opt<Value>` to accept missing arguments, then restore the arity
/// here. `curry` reads `length` to decide when to invoke the function.
pub(super) fn set_function_length(function: &Function<'_>, length: usize) -> rquickjs::Result<()> {
    function.set_length(length)
}

/// No arguments at all, so the installed function reports `length === 0`.
pub(super) fn hr_this_nullary<F>(f: F) -> F
where
    F: for<'js> Fn(
        Ctx<'js>,
        rquickjs::function::This<rquickjs::Class<'js, NativePatternWrapper<'js>>>,
    ) -> NativeResult<'js>,
{
    f
}

pub(super) fn hr_thisval_rest<F>(f: F) -> F
where
    F: for<'js> Fn(
        Ctx<'js>,
        rquickjs::function::This<rquickjs::Value<'js>>,
        rquickjs::function::Rest<rquickjs::Value<'js>>,
    ) -> NativeResult<'js>,
{
    f
}

pub(super) fn hr_this_rest_to_value<F>(f: F) -> F
where
    F: for<'js> Fn(
        Ctx<'js>,
        rquickjs::function::This<rquickjs::Class<'js, NativePatternWrapper<'js>>>,
        rquickjs::function::Rest<rquickjs::Value<'js>>,
    ) -> rquickjs::Result<rquickjs::Value<'js>>,
{
    f
}

/// `other = sequence(other)` - the composer wrappers sequence their rest args.
pub(super) fn sequence_args_bridged<'js>(
    ctx: &Ctx<'js>,
    args: &[rquickjs::Value<'js>],
) -> rquickjs::Result<(Pattern, Vec<Sidecar<'js>>)> {
    let mut patterns = Vec::with_capacity(args.len());
    let mut sidecars = Vec::new();
    for arg in args {
        let (pattern, nested) = reify_list_element_bridged(ctx, arg)?;
        patterns.push(pattern);
        sidecars.extend(nested);
    }
    Ok((sequence_patterns(patterns), sidecars))
}

/// `sequence(...patterns)` of already reified patterns: silence for none,
/// the one pattern itself, or one cycle of all of them.
pub(crate) fn sequence_patterns(mut patterns: Vec<Pattern>) -> Pattern {
    match patterns.len() {
        0 => rustel_core::silence(),
        1 => patterns.pop().expect("one sequence argument"),
        _ => rustel_core::fastcat(patterns),
    }
}

/// Registered methods whose method body takes a route of its own: device
/// and orchestra routes, scale arrays, and indexed transformers. A callback
/// is never compiled against them.
pub(crate) const SPECIAL_REGISTERED_METHODS: &[&str] = &[
    "midi",
    "serial",
    "osc",
    "superdirt",
    "csound",
    "xen",
    "echoWith",
    "echowith",
    "stutWith",
    "stutwith",
];

/// Outputs with a default for each argument: `.osc()` is `.osc(57120)`. An
/// argument left out is an answer here, not a sequence of nothing.
const DEFAULTED_OUTPUTS: &[&str] = &["midi", "serial", "osc", "superdirt", "csound", "scsynth"];

/// Whether a registered method with `expected` inputs takes its `given`
/// arguments as one sequence: `.fast(2, 4)` is `.fast(sequence(2, 4))`.
pub(crate) fn sequences_registered_arguments(expected: usize, given: usize) -> bool {
    expected == 1 && given != 1
}

/// The leading patterns a registered method hands its registration, or
/// `None` where the method throws for the number of arguments.
pub(crate) fn registered_method_arguments(
    registration: &rustel_core::register::Registration,
    given: Vec<Pattern>,
) -> Option<Vec<Pattern>> {
    let expected = registration.arity.saturating_sub(1);
    if sequences_registered_arguments(expected, given.len()) {
        // A sequence of nothing is silence, so the method refuses it.
        (!given.is_empty()).then(|| vec![sequence_patterns(given)])
    } else {
        (given.len() == expected).then_some(given)
    }
}

/// How a control method reads its arguments.
#[derive(Clone)]
pub(crate) enum ControlArguments<T> {
    /// A compound control's names, one argument each: `limit(-6, "hard")`.
    Positional(Vec<T>),
    /// One value for the control, or none to name the receiver's values.
    Single(Option<T>),
}

/// Split a control method's arguments as the method reads them. Reading
/// stops at the first undefined argument, and a leading undefined argument
/// is no value.
pub(crate) fn control_arguments<T>(
    spec: &rustel_core::controls::ControlSpec,
    given: Vec<T>,
    is_undefined: impl Fn(&T) -> bool,
) -> ControlArguments<T> {
    let mut given = given.into_iter();
    let first = given.next().filter(|value| !is_undefined(value));
    let rest: Vec<T> = given.take_while(|value| !is_undefined(value)).collect();
    if !rest.is_empty() && spec.names.len() > 1 {
        ControlArguments::Positional(first.into_iter().chain(rest).collect())
    } else {
        ControlArguments::Single(first)
    }
}

/// What a control method builds from its reified arguments. The receiver
/// moves in, so a receiver that no other handle holds takes a constant
/// control where it is.
pub(crate) fn apply_control_method(
    spec: &rustel_core::controls::ControlSpec,
    receiver: Pattern,
    arguments: ControlArguments<Pattern>,
) -> Pattern {
    match arguments {
        ControlArguments::Positional(parts) => spec.apply_positional(&receiver, &parts),
        ControlArguments::Single(value) => spec.apply_to(receiver, value),
    }
}

/// The distortion shortcuts such as `diode`, each named for its algorithm.
pub(crate) const DISTORTIONS: [&str; 8] = [
    "soft",
    "hard",
    "cubic",
    "diode",
    "asym",
    "fold",
    "sinefold",
    "chebyshev",
];

/// What `receiver.diode(amount, volume)` builds, for any algorithm of
/// [`DISTORTIONS`]: `distort` with the algorithm after the amount (or an
/// `amount:volume` pair), then `volume`, when given, as `distortvol` on each
/// event, so a signal there is sampled per event.
pub(crate) fn distort_with_algorithm(
    receiver: Pattern,
    amount: Pattern,
    volume: Option<Pattern>,
    algorithm: &'static str,
) -> Pattern {
    let amount = amount.fmap(
        move |value| match rustel_core::materialize_js_value(value) {
            Value::List(values) => {
                let mut out = values.to_vec();
                out.push(Value::Str(algorithm.into()));
                Value::list(out)
            }
            value => Value::list(vec![value, Value::F64(1.0), Value::Str(algorithm.into())]),
        },
    );
    let controls = control_registry();
    let distorted = controls
        .get("distort")
        .expect("distort control")
        .apply(&receiver, Some(amount));
    match volume {
        Some(volume) => controls
            .get("distortvol")
            .expect("distortvol control")
            .apply(&distorted, Some(volume)),
        None => distorted,
    }
}

/// Refuse JavaScript callbacks at a registered combinator boundary unless the
/// registration explicitly declares that it consumes a pattern transformer.
///
/// One-input methods deliberately sequence several scalar arguments, so an
/// ordinary arity check cannot reject `.fast(2, 4)`. A function must not enter
/// that scalar sequence, though: reifying it as a pattern makes malformed calls
/// such as `.ply(2, callback)` look valid until query time (or even produce
/// plausible output).
pub(crate) fn reject_unexpected_registered_functions(
    ctx: &Ctx<'_>,
    name: &str,
    takes_function: bool,
    args: &[rquickjs::Value<'_>],
) -> rquickjs::Result<()> {
    if !takes_function && args.iter().any(rquickjs::Value::is_function) {
        return Err(throw_type_error(
            ctx,
            &format!("Invalid argument: .{name}() does not accept a function"),
        ));
    }
    Ok(())
}

pub(super) fn compose_call<'js>(
    ctx: Ctx<'js>,
    this: &rquickjs::Value<'js>,
    args: &[rquickjs::Value<'js>],
    op: rustel_core::compose::ComposeOp,
    how: rustel_core::compose::Alignment,
) -> rquickjs::Result<rquickjs::Class<'js, NativePatternWrapper<'js>>> {
    if args.is_empty() {
        // Composing with a sequence of nothing empties the pattern: a bare
        // `.add()` mid-chain takes the track out of the set silently.
        return Err(refuse_empty_call(&ctx, &format!(".{}", op.name()), 1));
    }
    let (receiver, receiver_sidecar) = reify_bridged(&ctx, this)?;
    let (other, nested) = sequence_args_bridged(&ctx, args)?;
    let pattern = rustel_core::compose::compose(&receiver, &other, op, how);
    // Both operands' cells, including cells owned by a configured parser's
    // returned wrapper: `s("bd").every(2, f).add(dynamicString)` must keep
    // every callback reachable through the resulting graph.
    let mut sidecars = vec![receiver_sidecar];
    sidecars.extend(nested);
    derive_wrapper(ctx, pattern, &sidecars)
}

/// Install one direct raw composer (`_set`, `_keep`, `_keepif`, `_eqt`, `_net`,
/// `_and`, `_or`) before its public getter.
///
/// Each composer gets its own JavaScript IIFE so ECMAScript identity,
/// truthiness, and reflection shape (`function (value) { return this.fmap(...); }`)
/// stay inside a dedicated lexical closure without routing through native
/// value coercion.
pub(super) fn install_raw_composer<'js>(
    ctx: &Ctx<'js>,
    proto: &rquickjs::Object<'js>,
    name: &str,
    op_expr: &str,
) -> Result<(), String> {
    let source = format!(
        "(function () {{\n\
           \"use strict\";\n\
           const op = {op_expr};\n\
           return function (value) {{\n\
             return this.fmap((x) => op(x, value));\n\
           }};\n\
         }})()"
    );
    let func: rquickjs::Function = ctx
        .eval(source)
        .map_err(|error| describe_js_error(ctx, error))?;
    proto.set(name, func).map_err(|error| error.to_string())
}

/// Install one composer as a prototype **getter** returning a callable object.
///
/// ```js
/// Object.defineProperty(Pattern.prototype, what, { get: function () {
///   const wrapper = (...other) => pat[what][DEFAULT_ALIGNMENT](...other);
///   for (const how of ALIGNMENTS) wrapper[how.toLowerCase()] = …;
///   return wrapper;
/// }});
/// ```
/// The getter is not a detail: `pat.add` must be callable *and* carry the
/// alignment methods, and it must close over `pat`. QuickJS cannot express
/// "callable object with properties" from Rust directly, so the callable is
/// built in JS from a Rust-provided table - the bodies are still native.
/// The JavaScript helpers that every combinator and composer install uses.
///
/// Each is the same source for every install, so one realm compiles each
/// once. A helper closes over nothing and is never exposed: every call still
/// makes fresh functions, so what a score sees does not change.
pub(super) struct InstallHelpers<'js> {
    /// Makes the curried free function of a combinator.
    curry: rquickjs::Function<'js>,
    /// Makes the getter of a composer.
    composer: rquickjs::Function<'js>,
    /// Defines a configurable getter property.
    define_getter: rquickjs::Function<'js>,
}

impl<'js> InstallHelpers<'js> {
    pub(super) fn compile(ctx: &Ctx<'js>) -> Result<Self, String> {
        let compile = |source: &str| -> Result<rquickjs::Function<'js>, String> {
            ctx.eval(source).map_err(|e: rquickjs::Error| e.to_string())
        };
        Ok(Self {
            curry: compile(
                r#"(function (raw, arity, name, holdsControls) {
                 const make = (collected) => {
                   const f = (...more) => {
                     const args = collected.concat(more);
                     const complete = args.length >= arity || holdsControls?.(args[args.length - 1]);
                     return complete ? raw(...args) : make(args);
                   };
                   f.__rustel_combinator = { name, args: collected };
                   return f;
                 };
                 return make([]);
               })"#,
            )?,
            composer: compile(
                r#"(function (alignments, defaultApply) {
                 return function () {
                   const pat = this;
                   const wrapper = (...other) => defaultApply.apply(pat, other);
                   for (const how of Object.keys(alignments)) {
                     wrapper[how] = (...other) => alignments[how].apply(pat, other);
                   }
                   return wrapper;
                 };
               })"#,
            )?,
            define_getter: compile(
                r#"(function (target, name, getter) {
                 Object.defineProperty(target, name, { get: getter, configurable: true });
               })"#,
            )?,
        })
    }
}

pub(super) fn install_composer<'js>(
    ctx: &Ctx<'js>,
    helpers: &InstallHelpers<'js>,
    proto: &rquickjs::Object<'js>,
    op: rustel_core::compose::ComposeOp,
    alignments: rquickjs::Object<'js>,
    default_apply: rquickjs::Function<'js>,
) -> Result<(), String> {
    let getter: rquickjs::Function = helpers
        .composer
        .call((alignments, default_apply))
        .map_err(|e: rquickjs::Error| e.to_string())?;
    helpers
        .define_getter
        .call::<_, ()>((proto.clone(), op.name(), getter.clone()))
        .map_err(|e: rquickjs::Error| e.to_string())?;
    record_builtin_method(
        ctx,
        op.name(),
        getter.into_value(),
        BuiltinMethod::Composer(op),
    )
    .map_err(|error| error.to_string())
}

/// Install one registered combinator as both a prototype method and a free
/// function, exactly as `register()` does.
pub(super) fn install_combinator<'js>(
    ctx: &Ctx<'js>,
    helpers: &InstallHelpers<'js>,
    proto: &rquickjs::Object<'js>,
    globals: &rquickjs::Object<'js>,
    name: &str,
    registration: &'static rustel_core::register::Registration,
) -> Result<(), String> {
    let arity = registration.arity;
    let indexed_transformer = matches!(name, "echoWith" | "echowith" | "stutWith" | "stutwith");
    let method_name: std::sync::Arc<str> = std::sync::Arc::from(name);
    let defaulted = DEFAULTED_OUTPUTS.contains(&name);
    let compilable = !SPECIAL_REGISTERED_METHODS.contains(&name)
        && matches!(
            registration.func,
            rustel_core::register::CombinatorFn::Native(_)
                | rustel_core::register::CombinatorFn::NativeTransformer(_)
        );
    let builtin = compilable.then_some(BuiltinMethod::Registered(registration));
    let method_indexed_transformer = indexed_transformer;
    let method = Function::new(
        ctx.clone(),
        hr_this_rest(move |ctx, this, args| {
            let (receiver, mut sidecars) = {
                let borrowed = this.0.borrow();
                (borrowed.pattern.clone(), vec![Sidecar::of(&borrowed)])
            };
            // Registered-method arity rule: an arity-2 method sequences
            // several arguments, so `.fast(1, 2)` is
            // `.fast(sequence(1, 2))`. Any other arity mismatch throws.
            // Dropping the extra arguments would make
            // `.scale('C:major', 'C:minor')` play only the first and would
            // hide typos.
            let expected = registration.arity.saturating_sub(1);
            let midi = method_name.as_ref() == "midi";
            let serial = method_name.as_ref() == "serial";
            let superdirt = method_name.as_ref() == "superdirt";
            if superdirt && args.0.len() > 2 {
                return Err(throw_type_error(
                    &ctx,
                    ".superdirt() accepts at most oscPort and busPort",
                ));
            }
            if midi && args.0.len() > 2 {
                return Err(throw_type_error(
                    &ctx,
                    ".midi() accepts at most a port and an options object",
                ));
            }
            if serial && args.0.len() > 4 {
                return Err(throw_type_error(
                    &ctx,
                    ".serial() accepts at most baud, sendcrc, singlecharids, and port.",
                ));
            }
            if serial
                && let Some(port) = args.0.get(3)
                && !(port.is_string() || port.is_undefined())
            {
                return Err(throw_type_error(
                    &ctx,
                    ".serial() needs its port in SINGLE quotes - .serial(38400, 0, 0, '/dev/ttyUSB0'). Double quotes are parsed as mini-notation before .serial() sees it, so the name never arrives.",
                ));
            }
            if midi
                && let Some(port) = args.0.first()
                && !(port.is_string() || port.is_number() || port.is_undefined())
            {
                // The message names the fix. The player wrote a literal
                // string, but `"Pilote IAC Bus 1"` arrives parsed as
                // mini-notation into four words, and the name cannot be
                // recovered from that. So this refuses instead of guessing.
                // `midin` and `midikeys` refuse the same way.
                return Err(throw_type_error(
                    &ctx,
                    ".midi() needs a port name in SINGLE quotes - .midi('IAC Bus 1') - or an index, .midi(0). Double quotes are parsed as mini-notation before .midi() sees them, so the name never arrives. `rustel devices` lists what is plugged in.",
                ));
            }
            if midi
                && let Some(options) = args.0.get(1)
                && !options.is_undefined()
                && (options.as_object().is_none()
                    || options.is_array()
                    || options.is_function()
                    || unwrap_pattern(options).is_some())
            {
                return Err(throw_type_error(
                    &ctx,
                    ".midi() options must be a plain object",
                ));
            }
            reject_unexpected_registered_functions(
                &ctx,
                method_name.as_ref(),
                registration.takes_function(),
                &args.0,
            )?;
            if method_name.as_ref() == "xen"
                && args.0.len() == 1
                && let Some(array) = args.0[0].as_array()
            {
                let (pattern, nested) = reify_xen_array(&ctx, array, &receiver)?;
                sidecars.extend(nested);
                publish_owner_cells(&sidecars)?;
                return derive_wrapper(ctx, pattern, &sidecars);
            }
            let bare = defaulted && args.0.is_empty();
            let (arg_pats, arg_sidecars) = if midi || serial || superdirt || bare {
                // The native body selects the default of an argument left out.
                reify_registered_args(&ctx, &args.0, method_indexed_transformer)?
            } else if sequences_registered_arguments(expected, args.0.len()) {
                // Several arguments to a one-input method are a sequence:
                // `.fast(2, 4)` is `.fast("2 4")`. No arguments is not: a
                // sequence of nothing is silence, and silence through the
                // body silences the whole chain with no error in the score.
                // So an empty call is refused like any other wrong count.
                if args.0.is_empty() {
                    return Err(throw_type_error(
                        &ctx,
                        &format!(".{method_name}() expects {expected} inputs but got 0."),
                    ));
                }
                let (pattern, nested) = sequence_args_bridged(&ctx, &args.0)?;
                (vec![pattern], nested)
            } else {
                let (patterns, nested) =
                    reify_registered_args(&ctx, &args.0, method_indexed_transformer)?;
                if patterns.len() != expected {
                    return Err(throw_type_error(
                        &ctx,
                        &format!(
                            ".{method_name}() expects {expected} inputs but got {}.",
                            patterns.len()
                        ),
                    ));
                }
                (patterns, nested)
            };
            sidecars.extend(arg_sidecars);
            // The body may apply a transformer EAGERLY and hand it this
            // receiver; the callback can keep what it is given.
            publish_owner_cells(&sidecars)?;
            let pattern = registration.call(&arg_pats, receiver);
            rethrow_eager_callback_exception(&ctx)?;
            derive_wrapper(ctx, pattern, &sidecars)
        }),
    )
    .map_err(|e| e.to_string())?;
    proto.set(name, method.clone()).map_err(|e| e.to_string())?;
    if let Some(builtin) = builtin {
        record_builtin_method(ctx, name, method.into_value(), builtin)
            .map_err(|error| error.to_string())?;
    }

    // MIDI output is a custom prototype method, not a registered
    // free export. Exposing a generated `midi(...)` bypassed the raw-port
    // refusal above and could silently route malformed calls to device zero.
    if matches!(name, "midi" | "serial") {
        globals.remove(name).map_err(|e| e.to_string())?;
        return Ok(());
    }

    // Free-function form: the PATTERN IS THE LAST ARGUMENT.
    let xen_array = name == "xen";
    let free = Function::new(
        ctx.clone(),
        hr_rest(move |ctx, args| {
            if xen_array
                && args.0.len() == 2
                && let Some(array) = args.0[0].as_array()
            {
                let (receiver, owner) = reify_bridged(&ctx, &args.0[1])?;
                let (pattern, mut sidecars) = reify_xen_array(&ctx, array, &receiver)?;
                sidecars.push(owner);
                publish_owner_cells(&sidecars)?;
                return derive_wrapper(ctx, pattern, &sidecars);
            }
            let (mut pats, sidecars) = reify_registered_args(&ctx, &args.0, indexed_transformer)?;
            let receiver = pats.pop().unwrap_or_else(rustel_core::silence);
            publish_owner_cells(&sidecars)?;
            let pattern = registration.call(&pats, receiver);
            rethrow_eager_callback_exception(&ctx)?;
            derive_wrapper(ctx, pattern, &sidecars)
        }),
    )
    .map_err(|e| e.to_string())?;
    // The free form is CURRIED - `rustelScope[name] =
    // curry(pfunc, null, arity)` - so `fast(2)` is a transformer awaiting a
    // pattern, not a call with the factor mistaken for one. The curry wrapper
    // is built in JavaScript because it must produce a real callable that also
    // carries properties; the body it calls is still the native one.
    //
    // An output with a default for each argument has all it needs as soon as
    // it gets its pattern: `superdirt(57120, pat)`, or `# superdirt 57120`.
    let holds_controls = defaulted
        .then(|| {
            Function::new(ctx.clone(), |value: rquickjs::Value<'js>| {
                crate::install::holds_controls(&value)
            })
        })
        .transpose()
        .map_err(|e| e.to_string())?;
    let raw_name = format!("__rustel_raw_{name}");
    globals
        .set(raw_name.as_str(), free)
        .map_err(|e| e.to_string())?;
    let raw: rquickjs::Value = globals.get(raw_name.as_str()).map_err(|e| e.to_string())?;
    let curried: rquickjs::Value = helpers
        .curry
        .call((raw, arity, name, holds_controls))
        .map_err(|e: rquickjs::Error| e.to_string())?;
    globals
        .set(name, curried.clone())
        .map_err(|e| e.to_string())?;
    if compilable && !matches!(name, "vst" | "vsti") {
        record_builtin_global(ctx, name, curried, BuiltinGlobal::Combinator(registration))
            .map_err(|error| error.to_string())?;
    }
    globals
        .remove(raw_name.as_str())
        .map_err(|e| e.to_string())?;
    Ok(())
}

mod array_guard;
mod builtin_methods;
pub(crate) mod effects;
pub(crate) mod patterns;
mod setup;

pub(crate) use array_guard::*;
pub(crate) use builtin_methods::*;
pub(crate) use effects::*;
pub(crate) use patterns::*;
pub(crate) use setup::*;

/// Whether the native tier knows `name` as a method of a pattern. A call
/// it knows can still go to the script engine for its arguments.
pub fn native_method(name: &str) -> bool {
    ListedNames.method(name).is_some()
}

/// Whether the native tier knows `name` as a global function or value.
pub fn native_global(name: &str) -> bool {
    ListedNames.global(name).is_some()
}

/// Whether the native tier can take `node`. A call is native when the
/// score binds its name or the native tier lists it.
pub fn outline_node_is_native(node: &rustel_transpiler::OutlineNode) -> bool {
    match &node.form {
        rustel_transpiler::OutlineForm::Read => true,
        rustel_transpiler::OutlineForm::Script => false,
        rustel_transpiler::OutlineForm::Call { bound: true, .. } => true,
        rustel_transpiler::OutlineForm::Call { name, .. } => native_global(name),
        rustel_transpiler::OutlineForm::Method { name } => native_method(name),
    }
}
