//! `register()` - the extension mechanism.
//!
//! One function implements aliasing, currying, patternification and `_steps`
//! propagation for ~138 built-ins plus every user `register()` call. Keeping
//! those rules in one abstraction prevents individual combinators from
//! implementing subtly different registration behavior.
//!
//! Two rules are semantically observable, not optimisations:
//!   * the pure-argument fast path merges source locations, so it changes
//!     `context`, not just speed;
//!   * the pattern argument is last in the free-function form but is the
//!     receiver in the method form.

use crate::ops::PatOps;
use crate::purity::PurePattern;
use crate::{Pattern, Value};
use rustel_fraction::Fraction;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

// The registered surface, split by family: each file owns its calls.
// Entry order inside default_registry follows the original table.
mod degrade;
mod envelope;
mod euclid;
mod io;
mod math;
mod stepwise;
mod structure;
mod time;
mod tonal;
mod xen;

/// Which layer declared a registration.
///
/// Installation order decides shadowing, and the later declaration wins:
/// controls SHADOW same-named pattern combinators (`density` is the
/// control, not `fast`'s alias), and the late combinator declarations
/// shadow the controls in turn (`ds` is the envelope shorthand, not
/// `delaysync`'s alias). Recording the site lets the host reproduce that
/// ordering instead of guessing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DeclaredIn {
    /// An extension registration, installed before the built-in layers.
    /// A built-in registration with an overlapping name replaces it.
    Extension(Origin),
    /// The pattern layer, installed after extensions and before controls.
    /// A control with the same name overrides it.
    PatternModule,
    /// The controls layer, below the control declarations - installed last,
    /// so it overrides a control of the same name.
    ControlsModule,
}

/// Whose extension a name is.
///
/// Core records an opaque, stable label; it deliberately does not enumerate
/// extension authors. The statically linked extension crate owns those names
/// and their registrations, so adding an extension does not require editing
/// the core registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Origin(&'static str);

impl Origin {
    /// Declare one credited extension origin.
    pub const fn new(label: &'static str) -> Self {
        Self(label)
    }

    /// The grouping key, lower case. The reference title-cases it for display
    /// so that one spelling here cannot split a group in two.
    pub const fn label(self) -> &'static str {
        self.0
    }
}

impl DeclaredIn {
    /// True for a registration declared by an extension.
    pub fn is_extension(self) -> bool {
        matches!(self, DeclaredIn::Extension(_))
    }

    /// Whose extension it is, for a name that is one.
    pub fn origin(self) -> Option<Origin> {
        match self {
            DeclaredIn::Extension(origin) => Some(origin),
            _ => None,
        }
    }
}

/// Which join the patternified general path uses. `register()` defaults to
/// `innerJoin`; `stepRegister` defaults to `stepJoin`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinKind {
    Inner,
    /// Keep a fixed grid even when the pulse count or rotation varies.
    Euclid,
    Outer,
    Mix,
    /// `stepRegister`'s default. `expand`/`extend` are declared with it, so
    /// a PATTERNED argument slices the cycle at hap boundaries and
    /// `stepcat`s the pieces instead of taking the inner hap's whole;
    /// routing them through `innerJoin` produced half the haps.
    Step,
}

/// A registered combinator's behaviour, independent of how it is called.
///
/// `args` excludes the pattern; `pat` is always the final operand.
///
/// The variant is the purity proof. There is no boolean flag, because a flag
/// can mark an impure body as pure (see the purity tests).
#[derive(Clone)]
pub enum CombinatorFn {
    /// Provably introduces no JavaScript. Built only via [`native_combinator!`],
    /// which generates both typed views from a single body expression, so the
    /// `PurePattern`-typed view cannot disagree with the `Pattern`-typed one.
    Native(NativeCombinator),
    /// Native combinator taking a trailing pattern transformer directly by
    /// reference (`Option<&FunctionRef>`), avoiding `Arc<FunctionRef>` boxing
    /// on unpatternified native calls.
    NativeTransformer(DirectTransformer),
    /// A native body whose leading arguments remain patterns instead of being
    /// sampled into scalar values. Extensions use this for structural
    /// application; the generic host still installs it like any registration.
    NativePatterned(NativePatternedCombinator),
    /// May materialise anything, including JS. Always classified impure.
    Dynamic(AnyBody),
}

/// Direct function-pointer pair for built-in transformer combinators,
/// generated from a single body expression via `native_transformer!`.
#[derive(Clone, Copy)]
pub struct DirectTransformer {
    pub(crate) fn_idx: usize,
    pub(crate) pure: fn(&[Value], Option<&crate::value::FunctionRef>, PurePattern) -> PurePattern,
    pub(crate) any: fn(&[Value], Option<&crate::value::FunctionRef>, Pattern) -> Pattern,
}

macro_rules! native_transformer {
    ($fn_idx:expr, |$args:ident, $func:ident, $pat:ident| $body:expr) => {
        $crate::register::CombinatorFn::NativeTransformer($crate::register::DirectTransformer {
            fn_idx: $fn_idx,
            pure: |$args: &[$crate::Value],
                   $func: ::std::option::Option<&$crate::value::FunctionRef>,
                   $pat: $crate::purity::PurePattern| $body,
            any: |$args: &[$crate::Value],
                  $func: ::std::option::Option<&$crate::value::FunctionRef>,
                  $pat: $crate::Pattern| $body,
        })
    };
}
pub(super) use native_transformer;

/// Two views of one body. The `pure` view's signature is the proof: a
/// `PurePattern` can only be built from a pattern already classified pure, so
/// a body that typechecks against it cannot return a JS-backed pattern.
/// The `PurePattern`-typed view. Its signature is the purity proof.
pub type PureBody = Arc<dyn Fn(&[Value], PurePattern) -> PurePattern + Send + Sync>;
/// The `Pattern`-typed view of the SAME body, for impure operands.
pub type AnyBody = Arc<dyn Fn(&[Value], Pattern) -> Pattern + Send + Sync>;
/// A statically pure body that consumes leading arguments as patterns.
pub type PurePatternedBody = Arc<dyn Fn(&[PurePattern], PurePattern) -> PurePattern + Send + Sync>;
/// An arbitrary-pattern view of the same patterned body.
pub type AnyPatternedBody = Arc<dyn Fn(&[Pattern], Pattern) -> Pattern + Send + Sync>;

#[derive(Clone)]
pub struct NativeCombinator {
    pub(crate) pure: PureBody,
    pub(crate) any: AnyBody,
}

#[derive(Clone)]
pub struct NativePatternedCombinator {
    pure: PurePatternedBody,
    any: AnyPatternedBody,
}

/// Builds a [`CombinatorFn::Native`] from ONE body expression.
///
/// The same tokens are instantiated against `PurePattern` and `Pattern`, which
/// both expose the purity-preserving combinator set. Writing a body that
/// touches JavaScript fails to compile against `PurePattern`; writing two
/// different bodies is impossible because the macro accepts only one.
#[macro_export]
macro_rules! native_combinator {
    (|$args:ident, $pat:ident| $body:expr) => {
        $crate::register::CombinatorFn::Native($crate::register::NativeCombinator::new(
            ::std::sync::Arc::new(
                |$args: &[$crate::Value], $pat: $crate::purity::PurePattern| $body,
            ),
            ::std::sync::Arc::new(|$args: &[$crate::Value], $pat: $crate::Pattern| $body),
        ))
    };
}

/// Builds a native combinator whose leading arguments stay as patterns.
///
/// One body is instantiated for both typed views, so the `PurePattern` form
/// proves that the pure route cannot introduce a JavaScript callback.
#[macro_export]
macro_rules! native_patterned_combinator {
    (|$args:ident, $pat:ident| $body:expr) => {
        $crate::register::CombinatorFn::NativePatterned(
            $crate::register::NativePatternedCombinator::new(
                ::std::sync::Arc::new(
                    |$args: &[$crate::purity::PurePattern], $pat: $crate::purity::PurePattern| {
                        $body
                    },
                ),
                ::std::sync::Arc::new(|$args: &[$crate::Pattern], $pat: $crate::Pattern| $body),
            ),
        )
    };
}

impl NativeCombinator {
    pub fn new(pure: PureBody, any: AnyBody) -> Self {
        Self { pure, any }
    }
}

impl NativePatternedCombinator {
    pub fn new(pure: PurePatternedBody, any: AnyPatternedBody) -> Self {
        Self { pure, any }
    }

    fn apply(&self, args: &[Pattern], pat: Pattern) -> Pattern {
        if pat.is_pure()
            && let Some(pure_args) = args
                .iter()
                .map(Pattern::as_pure_pattern)
                .collect::<Option<Vec<_>>>()
        {
            return (self.pure)(&pure_args, crate::purity::PurePattern::assert_pure(pat)).0;
        }
        (self.any)(args, pat)
    }
}

impl CombinatorFn {
    /// Apply to an arbitrary operand.
    ///
    /// A native body applied to an impure operand still yields an impure
    /// result, because `Pattern`'s own construction rules propagate the
    /// operand's impurity - no special case is needed.
    ///
    /// `pure_view` is the caller's verdict that every argument may enter the
    /// pure view. See [`Registration::admits_pure_view`].
    fn apply(&self, args: &[Value], pat: Pattern, pure_view: bool) -> Pattern {
        match self {
            // Use the pure view when the operand is pure and the arguments
            // admit it. Move `pat` directly so `Arc::get_mut` succeeds for
            // uniquely-owned combinator receivers, and skip callback retention
            // allocation when no argument is a `Value::Function`.
            CombinatorFn::Native(n) => {
                let out = if pure_view && pat.is_pure() {
                    (n.pure)(args, crate::purity::PurePattern::assert_pure(pat)).0
                } else {
                    (n.any)(args, pat)
                };
                if args
                    .iter()
                    .any(|v| matches!(v, Value::Function(f) if f.has_retained_callbacks()))
                {
                    let callbacks = args
                        .iter()
                        .filter_map(|value| match value {
                            Value::Function(function) if function.has_retained_callbacks() => {
                                Some(function.retained_callbacks())
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .concat();
                    out.retaining_callbacks(callbacks)
                } else {
                    out
                }
            }
            CombinatorFn::NativeTransformer(d) => {
                let func = arg_function(args, d.fn_idx);
                let out = if pure_view && pat.is_pure() {
                    (d.pure)(args, func, crate::purity::PurePattern::assert_pure(pat)).0
                } else {
                    (d.any)(args, func, pat)
                };
                if let Some(f) = func
                    && f.has_retained_callbacks()
                {
                    out.retaining_callbacks(f.retained_callbacks())
                } else {
                    out
                }
            }
            CombinatorFn::NativePatterned(n) => {
                let args = args.iter().cloned().map(crate::pure).collect::<Vec<_>>();
                n.apply(&args, pat)
            }
            CombinatorFn::Dynamic(f) => f(args, pat),
        }
    }
}

/// Registration record. Names are **owned**, not `&'static`, because user code
/// calls `register()` at runtime and in prebake scripts.
#[derive(Clone)]
pub struct Registration {
    pub names: Vec<Arc<str>>,
    /// The reference entry a musician reads about the combinator, owned by
    /// the registration so a combinator cannot exist without its
    /// documentation.
    pub reference: crate::reference::ReferenceEntry,
    /// The declaration layer, which decides precedence against a same-named
    /// control. See [`DeclaredIn`].
    pub declared_in: DeclaredIn,
    /// What a leading function argument is to the body, if the body takes
    /// one. See [`FunctionArgument`].
    pub function_argument: FunctionArgument,
    /// The arity, INCLUDING the trailing pattern.
    pub arity: usize,
    pub patternify: bool,
    pub preserve_steps: bool,
    pub join: JoinKind,
    pub func: CombinatorFn,
}

/// What a leading function argument is to a registration's body.
///
/// The general path cannot see argument values at construction time, so it
/// cannot tell a native function from a JavaScript one. A registration that
/// takes a function in any role takes the opaque dynamic constructor there,
/// which is conservative: a false-impure costs latency, a false-pure costs
/// correctness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FunctionArgument {
    /// The body takes no function.
    None,
    /// A pattern transformer, as in `every(4, rev)`: the last argument before
    /// the pattern. The body applies it to patterns, through its pure view
    /// when the body runs in its own.
    Transformer,
    /// A predicate the body asks about each hap or time, as in `filter`. A
    /// predicate has no pure view, so the body's pure view cannot run it.
    Predicate,
    /// A callback that selects a source step by index and step count.
    Step,
}

/// The place of a registration's transformer among its leading arguments, and
/// what its reference says about the call.
#[derive(Clone, Copy)]
struct TransformerPlace {
    index: usize,
    name: &'static str,
    synonyms: &'static [&'static str],
    params: &'static [crate::reference::ReferenceParam],
}

impl TransformerPlace {
    /// Refuses a value that can never be a function. The pattern unchanged
    /// would hide the wrong argument. A missing argument stays the identity.
    fn refusal(self, args: &[Value]) -> Option<Pattern> {
        match args.get(self.index) {
            None | Some(Value::Undefined | Value::Function(_)) => None,
            Some(_) => Some(crate::query_error_pattern(self.message())),
        }
    }

    /// How to write the call, with each alias that is more than another case:
    /// `firstOf (every) takes a function, as .firstOf(n, x => x.fast(2))`.
    fn message(self) -> String {
        let mut names = vec![self.name];
        for alias in self.synonyms {
            if !names.iter().any(|name| name.eq_ignore_ascii_case(alias)) {
                names.push(alias);
            }
        }
        let aliases = match &names[1..] {
            [] => String::new(),
            aliases => format!(" ({})", aliases.join(", ")),
        };
        let name = self.name;
        let before: String = match self.params.get(..self.index) {
            Some(before) => before
                .iter()
                .map(|param| format!("{}, ", param.name))
                .collect(),
            // An entry without its parameters has no names for them.
            None => "…, ".repeat(self.index),
        };
        format!("{name}{aliases} takes a function, as .{name}({before}x => x.fast(2))")
    }
}

/// Whether one argument value may enter a native body's pure view.
///
/// A function in a transformer role needs only a pure view of its own, which
/// a lowered JavaScript callback has. Any other value must carry no
/// JavaScript at all, because the body may keep it in the graph it builds or
/// ask it about each hap.
fn admits_pure_view(function_argument: FunctionArgument, value: &Value) -> bool {
    match value {
        Value::Function(function) if function_argument == FunctionArgument::Transformer => {
            function.is_native()
        }
        value => !value.has_js_function(),
    }
}

/// The argument values of one application of a patterned call, each at its
/// position. `riding` holds the values of the chain, `chain` of them, and
/// `constants` holds each constant at its position, with `None` where the
/// next value of the chain goes. With no constants, every argument rides.
pub(crate) fn argument_values(
    riding: &Value,
    chain: usize,
    constants: &[Option<Value>],
) -> Vec<Value> {
    let riding = match riding {
        Value::List(values) => values.to_vec(),
        single => vec![single.clone()],
    };
    debug_assert_eq!(riding.len(), chain);
    if constants.is_empty() {
        return riding;
    }
    let mut riding = riding.into_iter();
    constants
        .iter()
        .map(|constant| match constant {
            Some(value) => value.clone(),
            None => riding.next().unwrap_or(Value::Null),
        })
        .collect()
}

impl Registration {
    /// Whether a leading argument is a function, in any role.
    pub fn takes_function(&self) -> bool {
        self.function_argument != FunctionArgument::None
    }

    /// Whether two registrations are the same record: the same names, shape
    /// and body. Two clones of one registration are the same definition; two
    /// registrations registered apart are not, whatever their names say. The
    /// reference entry documents the record and takes no part.
    pub fn same_definition(&self, other: &Self) -> bool {
        self.names == other.names
            && self.declared_in == other.declared_in
            && self.function_argument == other.function_argument
            && self.arity == other.arity
            && self.patternify == other.patternify
            && self.preserve_steps == other.preserve_steps
            && self.join == other.join
            && match (&self.func, &other.func) {
                (CombinatorFn::Native(a), CombinatorFn::Native(b)) => {
                    Arc::ptr_eq(&a.pure, &b.pure) && Arc::ptr_eq(&a.any, &b.any)
                }
                (CombinatorFn::NativeTransformer(a), CombinatorFn::NativeTransformer(b)) => {
                    a.fn_idx == b.fn_idx
                        && std::ptr::fn_addr_eq(a.pure, b.pure)
                        && std::ptr::fn_addr_eq(a.any, b.any)
                }
                (CombinatorFn::NativePatterned(a), CombinatorFn::NativePatterned(b)) => {
                    Arc::ptr_eq(&a.pure, &b.pure) && Arc::ptr_eq(&a.any, &b.any)
                }
                (CombinatorFn::Dynamic(a), CombinatorFn::Dynamic(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }

    /// Whether these argument values may enter the body's pure view. Only a
    /// registration that takes a transformer gives a function argument that
    /// role.
    pub fn admits_pure_view(&self, args: &[Value]) -> bool {
        args.iter()
            .all(|value| admits_pure_view(self.function_argument, value))
    }

    /// The place of the transformer, for a body that takes one.
    fn transformer(&self) -> Option<TransformerPlace> {
        (self.function_argument == FunctionArgument::Transformer).then(|| TransformerPlace {
            index: self.arity.saturating_sub(2),
            name: self.reference.name,
            synonyms: self.reference.synonyms,
            params: self.reference.params,
        })
    }

    /// Applies the body to argument values.
    fn apply(&self, args: &[Value], pat: Pattern) -> Pattern {
        self.transformer()
            .and_then(|place| place.refusal(args))
            .unwrap_or_else(|| self.func.apply(args, pat, self.admits_pure_view(args)))
    }

    /// Whether [`Self::call`] with these leading arguments keeps a pure
    /// operand pure.
    ///
    /// The body must be native and every argument pure. A registration that
    /// takes a function also needs every argument constant: a patterned
    /// argument chooses the function per hap, through the opaque dynamic
    /// constructor.
    pub fn preserves_purity_with(&self, args: &[Pattern]) -> bool {
        matches!(
            self.func,
            CombinatorFn::Native(_) | CombinatorFn::NativeTransformer(_)
        ) && args.iter().all(Pattern::is_pure)
            && (!self.takes_function() || args.iter().all(|arg| arg.as_pure().is_some()))
    }

    /// Whether [`Self::call_unpatternified`] with these plain values keeps a
    /// pure operand pure (matching [`Self::preserves_purity_with`] on `pure(v)`).
    pub fn preserves_purity_with_values(&self, args: &[Value]) -> bool {
        matches!(
            self.func,
            CombinatorFn::Native(_) | CombinatorFn::NativeTransformer(_)
        ) && args.iter().all(|v| match v {
            Value::Function(f) => f.is_native(),
            other => other.is_data(0),
        })
    }

    /// The patternified entry point.
    ///
    /// `args` are the leading arguments as *patterns* (already `reify`d).
    pub fn call(&self, args: &[Pattern], pat: Pattern) -> Pattern {
        let preserved_steps = self.preserve_steps.then(|| pat.steps()).flatten();
        let result = if let CombinatorFn::NativePatterned(body) = &self.func {
            body.apply(args, pat)
        } else if self.arity == 1 || args.is_empty() {
            self.apply(&[], pat)
        } else if !self.patternify {
            // Non-patternified: leading args must be pure values. A non-pure
            // one keeps its position as Null. Dropping it would shift every
            // later argument one place left, and the body could not tell "no
            // argument" from "an argument that is not a literal".
            if args.len() <= 4 {
                let mut vals: [Value; 4] = std::array::from_fn(|_| Value::Null);
                for (slot, p) in vals[..args.len()].iter_mut().zip(args) {
                    if let Some(v) = p.as_pure() {
                        *slot = v;
                    }
                }
                self.apply(&vals[..args.len()], pat)
            } else {
                let vals: Vec<Value> = args
                    .iter()
                    .map(|p| p.as_pure().unwrap_or(Value::Null))
                    .collect();
                self.apply(&vals, pat)
            }
        } else if args.len() > self.arity.saturating_sub(1) {
            // Over-applied call: with more leading arguments than the arity
            // allows, the curry chain ends up applying a Pattern as if it
            // were a function, and the query fails with this exact error.
            // `echoWith(..., fast(2))` reaches it; absorbing the extra
            // argument instead would produce plausible-but-wrong haps. The
            // count explains it, without strudel's internal name.
            crate::query_error_pattern(format!(
                "{}() takes {} inputs and a pattern but got {} inputs",
                self.reference.name,
                self.arity.saturating_sub(1),
                args.len()
            ))
        } else if args.len() <= 4 {
            // ---- stack fast path for 1..=4 pure leading args --------------
            let mut pures: [Value; 4] = std::array::from_fn(|_| Value::Undefined);
            let mut locs: [(usize, usize); 4] = [(0, 0); 4];
            let mut locs_len = 0usize;
            let mut all_pure_small = true;
            for (i, a) in args.iter().enumerate() {
                if let Some(v) = a.as_pure() {
                    pures[i] = v;
                    if let Some(loc) = a.pure_loc() {
                        locs[locs_len] = loc;
                        locs_len += 1;
                    }
                } else {
                    all_pure_small = false;
                    break;
                }
            }
            if all_pure_small {
                let out = self.apply(&pures[..args.len()], pat);
                if locs_len == 0 {
                    out
                } else {
                    out.with_added_context_owned(&locs[..locs_len])
                }
            } else {
                self.call_patternified_general(args, pat)
            }
        } else if let Some(pures) = all_pure(args) {
            // ---- fast path ---------------------------------------------
            // All leading args pure. Not merely an optimisation: it also
            // concatenates the pure args' source locations onto the result's
            // context.
            let locs: Vec<(usize, usize)> =
                args.iter().flat_map(|p| p.pure_loc().into_iter()).collect();
            let out = self.apply(&pures, pat);
            if locs.is_empty() {
                out
            } else {
                out.with_added_context_owned(&locs)
            }
        } else {
            self.call_patternified_general(args, pat)
        };

        if self.preserve_steps {
            result.with_steps(preserved_steps)
        } else {
            result
        }
    }

    fn call_patternified_general(&self, args: &[Pattern], pat: Pattern) -> Pattern {
        // ---- general path ------------------------------------------
        // Build up a partial-application chain: `left.fmap` produces a
        // pattern of "functions", each subsequent `appLeft` supplies the
        // next argument, and the join flattens the resulting
        // pattern-of-patterns. This is where the combinator body runs *at
        // query time* - the reason querying can never be real-time
        // itself.
        let func = self.func.clone();
        let pat_for_fn = pat.clone();
        let function_argument = self.function_argument;
        let transformer = self.transformer();

        // A constant function argument rides outside the chain:
        // collecting it per whole only duplicates one value, and the
        // collected node carries the function's per-bridge identity into
        // the graph, where two builds of one score cannot agree. The
        // closure splices each constant back into its argument position.
        let mut constants: Vec<Option<Value>> = if self.takes_function() {
            args.iter()
                .map(|arg| match arg.as_pure() {
                    Some(value @ Value::Function(_)) => Some(value),
                    _ => None,
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut chain: Vec<Pattern> = args
            .iter()
            .zip(constants.iter())
            .filter(|(_, constant)| constant.is_none())
            .map(|(arg, _)| arg.clone())
            .collect();
        if chain.is_empty() {
            // An all-constant call cannot reach the general path; keep
            // the whole chain all the same.
            constants.clear();
            chain = args.to_vec();
        }

        let n_chain = chain.len();
        let retained = if constants
            .iter()
            .any(|c| matches!(c, Some(Value::Function(f)) if f.has_retained_callbacks()))
        {
            constants
                .iter()
                .filter_map(|constant| match constant {
                    Some(Value::Function(function)) if function.has_retained_callbacks() => {
                        Some(function.retained_callbacks())
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
                .concat()
        } else {
            Vec::new()
        };

        // Which constructor is used is decided by the combinator's TYPE,
        // not by a flag. A `Native` body applied to a pure operand is
        // provably pure, so purity can be inherited soundly; anything else
        // goes through the dynamic constructor and is impure. A transformer
        // that rides the chain goes there too, where each value is checked.
        let pure_view = !self.takes_function()
            || (constants
                .iter()
                .flatten()
                .all(|constant| admits_pure_view(function_argument, constant))
                && chain.iter().all(crate::sequence::is_data)
                && transformer
                    .is_none_or(|place| !matches!(constants.get(place.index), Some(None))));
        let build_collected = || {
            let mut acc: Pattern = chain[0].fmap_collect();
            for a in &chain[1..] {
                acc = acc.app_left_collect(a.clone());
            }
            acc
        };
        let inner = match (&self.func, pat.as_pure_pattern()) {
            // Native body + pure operand: a single dynamic argument rides
            // directly without wrapping every hap value in a one-element
            // `Value::List`.
            (CombinatorFn::Native(n), Some(pure_operand)) if pure_view => {
                let acc = if n_chain == 1 {
                    chain[0].clone()
                } else {
                    build_collected()
                };
                acc.fmap_to_pure_pattern_with_operand(
                    &pure_operand,
                    n.pure.clone(),
                    n_chain,
                    constants,
                )
            }
            (CombinatorFn::NativeTransformer(d), Some(pure_operand)) if pure_view => {
                let d = *d;
                let acc = if n_chain == 1 {
                    chain[0].clone()
                } else {
                    build_collected()
                };
                acc.fmap_to_pure_pattern_with_operand(
                    &pure_operand,
                    Arc::new(move |args: &[Value], pat: PurePattern| {
                        (d.pure)(args, arg_function(args, d.fn_idx), pat)
                    }),
                    n_chain,
                    constants,
                )
            }
            // Anything else is an opaque closure -> always impure.
            _ => build_collected().fmap_to_pattern(move |riding: &Value| {
                let values = argument_values(riding, n_chain, &constants);
                if let Some(refused) = transformer.and_then(|place| place.refusal(&values)) {
                    return refused;
                }
                let pure_view = values
                    .iter()
                    .all(|value| admits_pure_view(function_argument, value));
                func.apply(&values, pat_for_fn.clone(), pure_view)
            }),
        };
        let inner = inner.retaining_callbacks(retained);
        match self.join {
            JoinKind::Inner => inner.inner_join(),
            JoinKind::Euclid => {
                let steps = args
                    .get(1)
                    .and_then(Pattern::as_pure)
                    .and_then(|v| crate::util::parse_numeral(&v).ok())
                    .and_then(|n| Fraction::from_f64(n.abs()));
                inner.inner_join().with_steps(steps)
            }
            JoinKind::Outer => inner.outer_join(),
            JoinKind::Mix => inner.mix_join(),
            JoinKind::Step => inner.step_join(),
        }
    }

    /// The unpatternified `_name` form, calling `func` directly.
    pub fn call_unpatternified(&self, args: &[Value], pat: Pattern) -> Pattern {
        let preserved_steps = self.preserve_steps.then(|| pat.steps()).flatten();
        let result = self.apply(args, pat);
        if self.preserve_steps {
            result.with_steps(preserved_steps)
        } else {
            result
        }
    }

    /// Unpatternified call passing a trailing transformer by reference,
    /// skipping `Arc<FunctionRef>` boxing for built-in `NativeTransformer`
    /// combinators.
    pub fn call_with_transformer(
        &self,
        leading: &[Value],
        func: &crate::value::FunctionRef,
        pat: Pattern,
    ) -> Pattern {
        if let CombinatorFn::NativeTransformer(d) = self.func {
            let preserved_steps = self.preserve_steps.then(|| pat.steps()).flatten();
            let pure_view = func.is_native() && leading.iter().all(|v| !v.has_js_function());
            let out = if pure_view && pat.is_pure() {
                (d.pure)(
                    leading,
                    Some(func),
                    crate::purity::PurePattern::assert_pure(pat),
                )
                .0
            } else {
                (d.any)(leading, Some(func), pat)
            };
            let result = if func.has_retained_callbacks() {
                out.retaining_callbacks(func.retained_callbacks())
            } else {
                out
            };
            return if self.preserve_steps {
                result.with_steps(preserved_steps)
            } else {
                result
            };
        }
        if leading.len() < 4 {
            let mut args = [const { Value::Undefined }; 4];
            for (slot, val) in args.iter_mut().zip(leading) {
                *slot = val.clone();
            }
            args[leading.len()] = Value::function(func.clone());
            self.call_unpatternified(&args[..leading.len() + 1], pat)
        } else {
            let mut vec = Vec::with_capacity(leading.len() + 1);
            vec.extend_from_slice(leading);
            vec.push(Value::function(func.clone()));
            self.call_unpatternified(&vec, pat)
        }
    }

    /// Whether this registration dispatches through a pattern-level native
    /// combinator that inspects its argument patterns directly.
    #[inline]
    pub fn is_native_patterned(&self) -> bool {
        matches!(self.func, CombinatorFn::NativePatterned(_))
    }
}

fn all_pure(args: &[Pattern]) -> Option<Vec<Value>> {
    let mut out = Vec::with_capacity(args.len());
    for a in args {
        out.push(a.as_pure()?);
    }
    Some(out)
}

/// The registry. Maps every name **and alias** to its registration.
#[derive(Default, Clone)]
pub struct Registry {
    entries: Vec<Registration>,
    /// The first entry that holds each name, made at the first lookup after
    /// a registration.
    first: OnceLock<HashMap<Arc<str>, usize>>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, reg: Registration) {
        // Remove overlapping extension registrations before adding a built-in.
        // `get` returns the first match, and extensions are installed first.
        if !reg.declared_in.is_extension() {
            self.entries.retain(|entry| {
                !entry.declared_in.is_extension()
                    || !entry.names.iter().any(|n| reg.names.contains(n))
            });
        }
        self.entries.push(reg);
        self.first.take();
    }

    pub fn get(&self, name: &str) -> Option<&Registration> {
        let first = self.first.get_or_init(|| {
            let mut first = HashMap::new();
            for (index, entry) in self.entries.iter().enumerate() {
                for name in &entry.names {
                    // The key shares the allocation of the name.
                    first.entry(Arc::clone(name)).or_insert(index);
                }
            }
            first
        });
        first.get(name).map(|index| &self.entries[*index])
    }

    /// Every registered name, aliases included - the acceptance checklist.
    pub fn names(&self) -> Vec<&str> {
        self.entries
            .iter()
            .flat_map(|r| r.names.iter().map(|n| &**n))
            .collect()
    }

    /// Every registration's reference entry, in registration order: the
    /// documentation lives where the combinator does.
    pub fn reference_entries(&self) -> impl Iterator<Item = &crate::reference::ReferenceEntry> {
        self.entries.iter().map(|r| &r.reference)
    }

    /// The registrations' entries the reference shows, in registration order.
    ///
    /// Unsupported features keep their entries to explain Rustel's limits.
    /// [`COMBINATORS_REFERENCE_HIDDEN`] affects documentation only; every
    /// combinator remains registered.
    pub fn visible_reference_entries(
        &self,
    ) -> impl Iterator<Item = &crate::reference::ReferenceEntry> {
        self.entries
            .iter()
            .map(|r| &r.reference)
            .filter(|entry| !COMBINATORS_REFERENCE_HIDDEN.contains(&entry.name))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Convenience constructor for a default `register(names, func)` entry.
pub fn registration(
    names: &[&str],
    reference: crate::reference::ReferenceEntry,
    arity: usize,
    func: CombinatorFn,
) -> Registration {
    Registration {
        names: names.iter().map(|n| Arc::from(*n)).collect(),
        reference,
        declared_in: DeclaredIn::PatternModule,
        function_argument: FunctionArgument::None,
        arity,
        patternify: true,
        preserve_steps: false,
        join: JoinKind::Inner,
        func,
    }
}

// ---------------------------------------------------------------------------
// The first registered combinator: `fast` / `density`.
// ---------------------------------------------------------------------------

/// Upstream's entry for the first registered combinator, carried beside it:
/// Documentation text from the Strudel project (AGPL-3.0-or-later),
/// https://strudel.cc.
const FAST: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "fast",
    // Not `density`: the control of that name shadows this registration.
    synonyms: &[],
    summary: "Speed up a pattern by the given factor.",
    description: "Speed up a pattern by the given factor. Used by \"*\" in mini notation.",
    params: &[crate::reference::ReferenceParam {
        name: "factor",
        r#type: "number | Pattern",
        description: "speed up factor",
    }],
    examples: &["s(\"bd hh sd hh\").fast(2) // s(\"[bd hh sd hh]*2\")"],
    tags: &["temporal"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

/// `fast`/`density` - the first registered combinator; step-preserving.
pub fn register_fast(reg: &mut Registry) {
    reg.register(Registration {
        names: vec![Arc::from("fast"), Arc::from("density")],
        reference: FAST,
        declared_in: DeclaredIn::PatternModule,
        function_argument: FunctionArgument::None,
        arity: 2,
        patternify: true,
        preserve_steps: true,
        join: JoinKind::Inner,
        func: crate::native_combinator!(|args, pat| {
            // A MISSING argument and an UNCONVERTIBLE one are different
            // failures and must not share a default. `fast()` with no factor is
            // the identity; `fast(1e300)` is a factor that does not exist in
            // this crate's `i128` rationals, and answering "the pattern,
            // unchanged" would be a silent wrong answer to a question that has
            // no answer. A number out of range is refused with a message.
            match args.first() {
                None => pat,
                Some(Value::F64(factor))
                    if !factor.is_nan() && Fraction::from_f64(*factor).is_none() =>
                {
                    PatOps::pat_query_limit(crate::QueryLimit::NativeFraction { operation: "fast" })
                }
                Some(_) => timed("fast", || Ok(pat.fast_owned(arg_time(args, 0)?))),
            }
        }),
    });
}

/// Values reaching a numeric combinator may be numbers or numeric strings
/// (mini-notation atoms are strings).
pub fn value_to_fraction(v: &Value) -> Option<Fraction> {
    match v {
        // `Fraction(number)` is a Farey search, NOT a decimal expansion - see
        // `Fraction::from_f64`. Reading `1/3` as `3333333333333333/1e16`
        // changes event boundaries.
        Value::F64(f) => Fraction::from_f64(*f),
        // `Fraction(string)` accepts rational forms such as "3/4" as well as
        // decimals. Using Fraction's parser also keeps Display round-trippable
        // instead of maintaining a second, narrower grammar here.
        Value::Str(s) => s.parse().ok(),
        Value::Bool(value) => Some(Fraction::int(i128::from(*value))),
        Value::Null => Some(Fraction::ZERO),
        // `Fraction([n, d])`
        Value::List(parts) => {
            let numerator = value_to_fraction(parts.first()?)?;
            match parts.get(1) {
                Some(denominator) => numerator.checked_div(value_to_fraction(denominator)?),
                None => Some(numerator),
            }
        }
        Value::Undefined
        | Value::Object(_)
        | Value::Function(_)
        | Value::Pattern(_)
        | Value::Haps(_)
        | Value::JsValue(_) => None,
    }
}

// ---------------------------------------------------------------------------
// The registered surface.
//
// Every entry below is a `register(names, body, patternify, preserveSteps)`
// record whose body delegates to `combinators.rs`, so one implementation
// serves both purity views.
// ---------------------------------------------------------------------------

/// `register(names, func, true, preserve_steps)` - the default form.
pub(super) fn add(
    r: &mut Registry,
    names: &[&str],
    reference: crate::reference::ReferenceEntry,
    arity: usize,
    preserve_steps: bool,
    func: CombinatorFn,
) {
    add_in(
        r,
        DeclaredIn::PatternModule,
        names,
        reference,
        arity,
        preserve_steps,
        func,
    );
}

/// `register(...)` with an explicit declaration site.
pub fn add_in(
    r: &mut Registry,
    declared_in: DeclaredIn,
    names: &[&str],
    reference: crate::reference::ReferenceEntry,
    arity: usize,
    preserve_steps: bool,
    func: CombinatorFn,
) {
    add_full(
        r,
        declared_in,
        names,
        reference,
        arity,
        preserve_steps,
        FunctionArgument::None,
        func,
    );
}

/// `register(...)` for a combinator that consumes a pattern TRANSFORMER.
pub(super) fn add_fn(
    r: &mut Registry,
    names: &[&str],
    reference: crate::reference::ReferenceEntry,
    arity: usize,
    preserve_steps: bool,
    func: CombinatorFn,
) {
    add_fn_in(
        r,
        DeclaredIn::PatternModule,
        names,
        reference,
        arity,
        preserve_steps,
        func,
    );
}

/// `add_fn` with an explicit declaration site, for extensions.
pub fn add_fn_in(
    r: &mut Registry,
    declared_in: DeclaredIn,
    names: &[&str],
    reference: crate::reference::ReferenceEntry,
    arity: usize,
    preserve_steps: bool,
    func: CombinatorFn,
) {
    add_full(
        r,
        declared_in,
        names,
        reference,
        arity,
        preserve_steps,
        FunctionArgument::Transformer,
        func,
    );
}

/// `register(...)` for a combinator that consumes a PREDICATE, as `filter`
/// does.
pub(super) fn add_predicate_fn(
    r: &mut Registry,
    names: &[&str],
    reference: crate::reference::ReferenceEntry,
    arity: usize,
    preserve_steps: bool,
    func: CombinatorFn,
) {
    add_full(
        r,
        DeclaredIn::PatternModule,
        names,
        reference,
        arity,
        preserve_steps,
        FunctionArgument::Predicate,
        func,
    );
}

#[allow(clippy::too_many_arguments)]
fn add_full(
    r: &mut Registry,
    declared_in: DeclaredIn,
    names: &[&str],
    reference: crate::reference::ReferenceEntry,
    arity: usize,
    preserve_steps: bool,
    function_argument: FunctionArgument,
    func: CombinatorFn,
) {
    r.register(Registration {
        names: names.iter().map(|n| Arc::from(*n)).collect(),
        reference,
        declared_in,
        function_argument,
        arity,
        patternify: true,
        preserve_steps,
        join: JoinKind::Inner,
        func,
    });
}

/// `stepRegister(names, func, …)` - same as `add`, but the patternified
/// general path joins with `stepJoin` rather than `innerJoin`.
pub(super) fn add_step(
    r: &mut Registry,
    names: &[&str],
    reference: crate::reference::ReferenceEntry,
    arity: usize,
    preserve_steps: bool,
    func: CombinatorFn,
) {
    add_joined(
        r,
        names,
        reference,
        arity,
        preserve_steps,
        JoinKind::Step,
        func,
    );
}

fn add_joined(
    r: &mut Registry,
    names: &[&str],
    reference: crate::reference::ReferenceEntry,
    arity: usize,
    preserve_steps: bool,
    join: JoinKind,
    func: CombinatorFn,
) {
    r.register(Registration {
        names: names.iter().map(|n| Arc::from(*n)).collect(),
        reference,
        declared_in: DeclaredIn::PatternModule,
        function_argument: FunctionArgument::None,
        arity,
        patternify: true,
        preserve_steps,
        join,
        func,
    });
}

/// `register(names, func, false, preserve_steps)` - leading arguments are NOT
/// patternified, so they arrive as plain values.
pub(super) fn add_unpatternified(
    r: &mut Registry,
    names: &[&str],
    reference: crate::reference::ReferenceEntry,
    arity: usize,
    preserve_steps: bool,
    func: CombinatorFn,
) {
    r.register(Registration {
        names: names.iter().map(|n| Arc::from(*n)).collect(),
        reference,
        declared_in: DeclaredIn::PatternModule,
        function_argument: FunctionArgument::None,
        arity,
        patternify: false,
        preserve_steps,
        join: JoinKind::Inner,
        func,
    });
}

/// An argument that is a time. A missing or undefined one is zero.
///
/// # Errors
/// Says why the value is no time. [`timed`] makes it the error of a function.
pub fn time(value: Option<&Value>) -> Result<Fraction, String> {
    match value {
        None | Some(Value::Undefined) => Ok(Fraction::ZERO),
        Some(value) => value_to_fraction(value).ok_or_else(|| match value {
            Value::F64(number) if !number.is_nan() => format!("{value} is out of range"),
            _ => format!("\"{value}\" is not a number"),
        }),
    }
}

/// Positional argument as a [`time`].
pub(super) fn arg_time(args: &[Value], index: usize) -> Result<Fraction, String> {
    time(args.get(index))
}

/// Positional argument as a whole count: a fraction loses its rest.
pub(super) fn arg_count(args: &[Value], index: usize) -> Result<i64, String> {
    arg_time(args, index)?;
    Ok(arg_number(args, index) as i64)
}

/// The pattern that `body` makes. When a [`time`] in it is no number, the
/// error of the function `name`.
pub fn timed<P: PatOps>(name: &str, body: impl FnOnce() -> Result<P, String>) -> P {
    body().unwrap_or_else(|message| P::pat_query_error(format!("{name}: {message}").into()))
}

/// The amount of shrink or grow. Zero repeats the whole receiver, so a pair or
/// a number out of range must not turn into it.
pub(super) fn stepwise_amount(args: &[Value], index: usize) -> Result<Fraction, &'static str> {
    let Some(value) = args.get(index) else {
        return Ok(Fraction::ZERO);
    };
    match value {
        Value::Undefined | Value::Null => Ok(Fraction::ZERO),
        Value::F64(value) if value.is_infinite() => {
            Err("The number Infinity cannot be converted to a BigInt because it is not an integer")
        }
        Value::F64(value) if value.is_nan() => Err("Invalid argument"),
        _ => value_to_fraction(value).ok_or("Invalid argument"),
    }
}

pub(super) fn stepwise_input_refusal<P: PatOps>(operation: &'static str) -> P {
    P::pat_query_limit(crate::mark_stepwise_refusal(
        crate::QueryLimit::NativeFraction { operation },
    ))
}

/// Positional argument as a LITERAL string, with no mini-notation parsing.
///
/// Numbers stringify, so a port index reaches the same place a port name does.
pub(super) fn arg_text(args: &[Value], index: usize) -> String {
    match args.get(index) {
        Some(Value::Str(text)) => text.to_string(),
        Some(Value::F64(number)) => {
            if number.fract() == 0.0 && number.is_finite() {
                format!("{}", *number as i64)
            } else {
                format!("{number}")
            }
        }
        // A bare `.midi()` means the first port.
        None => "0".to_string(),
        // An argument that did not arrive as a literal. A port name with a
        // space is parsed as mini-notation on the way in, so
        // "IAC Driver Bus 1" arrives as four events, not a name. A fallback
        // to "0" would send the set to the first device without a warning.
        // The sentinel matches no device, so the MIDI path reports it and
        // the audio continues.
        Some(_) => crate::UNREADABLE_MIDI_PORT.to_string(),
    }
}

/// Positional argument as a pattern transformer, if it is one.
pub(super) fn arg_function(args: &[Value], index: usize) -> Option<&crate::value::FunctionRef> {
    args.get(index).and_then(Value::as_function)
}

/// Positional argument as an f64 via `parseNumeral`.
pub(super) fn arg_number(args: &[Value], index: usize) -> f64 {
    args.get(index)
        .and_then(|v| crate::util::parse_numeral(v).ok())
        .unwrap_or(f64::NAN)
}

/// The combinator entries the studio's reference does not show.
///
/// Only calls that do nothing in both Rustel and Strudel belong here.
/// Unsupported Rustel features remain visible with their limitations.
pub const COMBINATORS_REFERENCE_HIDDEN: &[&str] = &[];

/// A registry containing the built-in combinators, without extensions.
pub fn default_registry() -> Registry {
    let mut r = Registry::new();
    register_fast(&mut r);

    time::register(&mut r);
    tonal::register(&mut r);
    xen::register(&mut r);
    structure::register(&mut r);
    math::register(&mut r);
    stepwise::register(&mut r);
    euclid::register(&mut r);
    degrade::register(&mut r);
    io::register(&mut r);
    envelope::register(&mut r);

    r
}

/// Install the built-in combinators after any extensions in a host registry.
/// Registering built-ins last removes extensions with overlapping names.
pub fn install_default_registry(registry: &mut Registry) {
    for registration in default_registry().entries {
        registry.register(registration);
    }
}

// Re-exported for tests that need to build haps directly.
pub use crate::TimeSpan as _TimeSpanReexport;

#[cfg(test)]
mod numeric_string_tests {
    use super::{default_registry, value_to_fraction};
    use crate::combinators::{MAX_ECHO_COPIES, MAX_ITER_PARTS};
    use crate::value::FunctionRef;
    use crate::{QueryLimit, State, TimeSpan, Value, pure};
    use rustel_fraction::{Fraction, MAX_FRACTION_SOURCE_BYTES};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn decimal_string_overflow_is_refused_not_panicked_or_wrapped() {
        assert_eq!(
            value_to_fraction(&Value::Str("-0.5".into())),
            Some(Fraction::new(-1, 2))
        );
        assert_eq!(
            value_to_fraction(&Value::Str(
                "0.111111111111111111111111111111111111111".into()
            )),
            None
        );
        assert_eq!(
            value_to_fraction(&Value::Str("3/4".into())),
            Some(Fraction::new(3, 4))
        );
        assert_eq!(
            value_to_fraction(&Value::Str(".5".into())),
            Some(Fraction::new(1, 2))
        );
        assert_eq!(
            value_to_fraction(&Value::Str("0.(3)".into())),
            Some(Fraction::new(1, 3))
        );
        assert_eq!(value_to_fraction(&Value::Str(" 3/4".into())), None);
        assert_eq!(
            value_to_fraction(&Value::Str(
                "9".repeat(MAX_FRACTION_SOURCE_BYTES + 1).into()
            )),
            None
        );
    }

    #[test]
    fn a_word_for_a_number_is_the_error_of_its_function() {
        let registry = default_registry();
        let word = pure(Value::Str("bogus".into()));
        let cycle = State::new(TimeSpan::new(Fraction::ZERO, Fraction::ONE));
        for name in [
            "fast", "slow", "early", "zoom", "ply", "drop", "chop", "euclid", "bjork",
        ] {
            let _ = crate::take_query_error();
            let function = registry
                .get(name)
                .unwrap_or_else(|| panic!("missing {name}"));
            let words = vec![word.clone(); function.arity - 1];
            let pattern = function.call(&words, pure(Value::Str("a".into())));
            assert!(pattern.query(&cycle).is_empty(), "{name}");
            assert_eq!(
                crate::take_query_error(),
                Some(format!("{name}: \"bogus\" is not a number"))
            );
        }
    }

    #[test]
    fn construction_fanout_is_refused_before_transformer_callbacks() {
        let registry = default_registry();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let transformer = FunctionRef::registered(
            "countedConstructionTransform",
            Arc::new(move |pattern| {
                counted.fetch_add(1, Ordering::SeqCst);
                pattern.rev()
            }),
            true,
        );
        let callback = pure(Value::Function(std::sync::Arc::new(transformer)));
        let count = pure(Value::F64((MAX_ITER_PARTS + 1) as f64));
        let receiver = pure(Value::Str("a".into()));
        let cases = [
            ("iter", "iter", vec![count.clone()]),
            ("chunk", "chunk", vec![count.clone(), callback.clone()]),
            ("applyN", "applyN", vec![count.clone(), callback.clone()]),
            ("firstOf", "firstOf", vec![count.clone(), callback.clone()]),
            ("lastOf", "lastOf", vec![count.clone(), callback.clone()]),
        ];

        for (name, operation, args) in cases {
            let pattern = registry
                .get(name)
                .unwrap_or_else(|| panic!("missing {name}"))
                .call(&args, receiver.clone());
            assert!(
                matches!(
                    pattern.try_query_arc_sorted(Fraction::ZERO, Fraction::ONE),
                    Err(QueryLimit::IterParts {
                        operation: actual_operation,
                        parts,
                        limit,
                    }) if actual_operation == operation
                        && parts == MAX_ITER_PARTS + 1
                        && limit == MAX_ITER_PARTS
                ),
                "{name} did not surface its typed construction limit"
            );
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "oversized construction must be refused before user callbacks run"
        );
    }

    #[test]
    fn registered_euclid_family_surfaces_the_native_limit_at_query_time() {
        let registry = default_registry();
        let value = |number| pure(Value::F64(number));
        let receiver = || pure(Value::Str("a".into()));
        let cases = [
            ("euclid", vec![value(3.0), value(16_385.0)]),
            ("euclidRot", vec![value(3.0), value(16_385.0), value(0.0)]),
            (
                "bjork",
                vec![pure(Value::list(vec![
                    Value::F64(3.0),
                    Value::F64(16_385.0),
                ]))],
            ),
            ("euclidLegato", vec![value(3.0), value(16_385.0)]),
            (
                "euclidLegatoRot",
                vec![value(3.0), value(16_385.0), value(0.0)],
            ),
        ];

        for (name, args) in cases {
            let pattern = registry
                .get(name)
                .unwrap_or_else(|| panic!("missing {name}"))
                .call(&args, receiver());
            assert!(
                matches!(
                    pattern.try_query_arc_sorted(Fraction::ZERO, Fraction::ONE),
                    Err(QueryLimit::EuclidSteps {
                        steps: 16_385,
                        limit: 16_384
                    })
                ),
                "{name} silently laundered the native limit"
            );
        }
    }

    #[test]
    fn registered_echo_refuses_unbounded_copy_counts_before_any_callback() {
        let registry = default_registry();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let transformer = FunctionRef::registered(
            "countedIdentity",
            Arc::new(move |pattern| {
                counted.fetch_add(1, Ordering::SeqCst);
                pattern
            }),
            true,
        );
        let callback = pure(Value::Function(std::sync::Arc::new(transformer)));
        let receiver = pure(Value::Str("a".into()));
        let echo_with = registry.get("echoWith").expect("registered echoWith");

        let cases = [
            ((MAX_ECHO_COPIES + 1) as f64, MAX_ECHO_COPIES + 1),
            (f64::INFINITY, i64::MAX as u64),
        ];
        for (number, copies) in cases {
            let pattern = echo_with.call(
                &[
                    pure(Value::F64(number)),
                    pure(Value::F64(0.125)),
                    callback.clone(),
                ],
                receiver.clone(),
            );
            assert!(
                matches!(
                    pattern.try_query_arc_sorted(Fraction::ZERO, Fraction::ONE),
                    Err(QueryLimit::EchoCopies {
                        copies: actual,
                        limit: MAX_ECHO_COPIES,
                    }) if actual == copies
                ),
                "echoWith({number}, ...) silently laundered its construction limit"
            );
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "the finite construction guard must run before the indexed callback batch"
        );
    }

    #[test]
    fn registered_echo_accepts_the_exact_copy_limit() {
        let registry = default_registry();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let transformer = FunctionRef::registered(
            "countedIdentity",
            Arc::new(move |pattern| {
                counted.fetch_add(1, Ordering::SeqCst);
                pattern
            }),
            true,
        );
        let pattern = registry.get("echoWith").expect("registered echoWith").call(
            &[
                pure(Value::F64(MAX_ECHO_COPIES as f64)),
                pure(Value::F64(0.0)),
                pure(Value::Function(std::sync::Arc::new(transformer))),
            ],
            pure(Value::Str("a".into())),
        );

        assert_eq!(
            calls.load(Ordering::SeqCst),
            MAX_ECHO_COPIES as usize,
            "the exact documented copy limit must be accepted"
        );
        assert!(
            pattern
                .try_query_arc_sorted(Fraction::ZERO, Fraction::ZERO)
                .is_ok(),
            "the accepted boundary must not carry a latent resource refusal"
        );
    }
}

#[cfg(test)]
mod purity_rule_tests {
    use super::default_registry;
    use crate::callback_ir::PatternTransformProgram;
    use crate::value::FunctionRef;
    use crate::{Value, pure};
    use std::sync::Arc;

    fn lowered() -> Value {
        Value::Function(std::sync::Arc::new(FunctionRef::lowered_js(
            1,
            PatternTransformProgram::new([]).unwrap(),
        )))
    }

    #[test]
    fn only_a_transformer_role_admits_a_lowered_callback_into_the_pure_view() {
        let registry = default_registry();
        let sometimes = registry.get("sometimes").expect("registered sometimes");
        let fast = registry.get("fast").expect("registered fast");
        assert!(sometimes.admits_pure_view(&[lowered()]));
        assert!(sometimes.admits_pure_view(&[Value::F64(0.5), lowered()]));
        assert!(
            !sometimes
                .admits_pure_view(&[Value::Function(std::sync::Arc::new(FunctionRef::js(1)))])
        );
        assert!(!sometimes.admits_pure_view(&[Value::list(vec![lowered()])]));
        assert!(!fast.admits_pure_view(&[lowered()]));
        assert!(fast.admits_pure_view(&[Value::F64(2.0)]));
    }

    #[test]
    fn a_predicate_role_keeps_a_lowered_callback_out_of_the_pure_view() {
        let registry = default_registry();
        for name in ["filter", "filterWhen"] {
            let registration = registry.get(name).expect("registered predicate");
            assert_eq!(
                registration.function_argument,
                super::FunctionArgument::Predicate
            );
            assert!(registration.takes_function(), "{name}");
            assert!(!registration.admits_pure_view(&[lowered()]), "{name}");
        }
        // Applied to a pure receiver, the predicate stays a script callback,
        // so the graph is impure and asks it about each hap.
        let filter = registry.get("filter").expect("registered filter");
        let receiver = crate::fastcat(vec![pure(Value::F64(1.0)), pure(Value::F64(2.0))]);
        let filtered = filter.call(&[pure(lowered())], receiver);
        assert!(!filtered.is_pure());
    }

    #[test]
    fn purity_is_preserved_only_for_native_bodies_with_pure_constant_transformers() {
        let registry = default_registry();
        let fast = registry.get("fast").expect("registered fast");
        let every = registry.get("every").expect("registered every");
        let rev = pure(Value::Function(std::sync::Arc::new(
            FunctionRef::registered("rev", Arc::new(|pattern| pattern.rev()), true),
        )));
        let patterned = crate::fastcat(vec![pure(Value::F64(2.0)), pure(Value::F64(4.0))]);
        assert!(fast.preserves_purity_with(&[pure(Value::F64(2.0))]));
        assert!(fast.preserves_purity_with(std::slice::from_ref(&patterned)));
        assert!(every.preserves_purity_with(&[pure(Value::F64(2.0)), rev.clone()]));
        assert!(!every.preserves_purity_with(&[patterned, rev]));
        assert!(!every.preserves_purity_with(&[pure(Value::F64(2.0)), pure(lowered())]));
        let receiver = pure(Value::Str("a".into()));
        let every_two = every.call(
            &[
                pure(Value::F64(2.0)),
                pure(Value::Function(std::sync::Arc::new(
                    FunctionRef::registered("rev", Arc::new(|pattern| pattern.rev()), true),
                ))),
            ],
            receiver,
        );
        assert!(every_two.is_pure());
    }

    #[test]
    fn a_patterned_call_with_a_constant_native_transformer_keeps_a_pure_operand_pure() {
        use rustel_fraction::Fraction;
        let registry = default_registry();
        let every = registry.get("every").expect("registered every");
        let rev = || {
            pure(Value::Function(std::sync::Arc::new(
                FunctionRef::registered("rev", Arc::new(|pattern| pattern.rev()), true),
            )))
        };
        // Two counts, one a cycle: data that the graph holds.
        let counts = || {
            let step = |index: i128, count: f64| {
                crate::SequenceStep::new(
                    Fraction::new(index, 2),
                    Fraction::new(index + 1, 2),
                    Value::F64(count),
                    crate::Locations::new(),
                )
            };
            crate::sequence(vec![crate::SequenceLayer {
                period: Fraction::int(2),
                steps: vec![step(0, 2.0), step(1, 3.0)],
            }])
            .expect("steps in order")
        };
        let receiver = || {
            crate::fastcat(
                ["a", "b", "c"]
                    .map(|name| pure(Value::Str(name.into())))
                    .to_vec(),
            )
        };
        let kept = every.call(&[counts(), rev()], receiver());
        assert!(kept.is_pure() && kept.is_cacheable());
        // Counts behind a time map are not data that the graph holds, and a
        // function of the script has no pure view: each call takes the
        // dynamic constructor.
        let behind_a_map = every.call(&[counts().with_query_time(|time| time), rev()], receiver());
        assert!(!behind_a_map.is_pure());
        let script = pure(Value::Function(std::sync::Arc::new(FunctionRef::js(1))));
        assert!(!every.call(&[counts(), script], receiver()).is_pure());
        // Both constructors build the same patterns.
        for (begin, end) in [(0, 6), (1, 2), (-3, 5), (2, 2)] {
            let (begin, end) = (Fraction::int(begin), Fraction::int(end));
            assert_eq!(
                format!("{:?}", kept.query_arc(begin, end)),
                format!("{:?}", behind_a_map.query_arc(begin, end)),
            );
        }
    }
}

#[cfg(test)]
mod transformer_tests {
    use super::{FunctionArgument, Registration, default_registry};
    use crate::{Pattern, QueryArcOutcome, State, TimeSpan, Value, fastcat, pure};
    use rustel_fraction::Fraction;

    /// The number of haps in a cycle of a call with `transformer` last and a
    /// 2 in each other place, or the error of the query.
    fn ask(registration: &Registration, transformer: Pattern) -> Result<usize, String> {
        let mut args = vec![pure(Value::F64(2.0)); registration.arity - 2];
        args.push(transformer);
        let cycle = State::new(TimeSpan::new(Fraction::ZERO, Fraction::ONE));
        match registration
            .call(&args, pure(Value::Str("a".into())))
            .query_arc_outcome(&cycle)
            .expect("no resource refusal")
        {
            QueryArcOutcome::Haps(haps) => Ok(haps.len()),
            QueryArcOutcome::Thrown(message) => Err(message),
        }
    }

    #[test]
    fn a_transformer_that_is_no_function_is_refused_by_the_name_of_the_call() {
        let registry = default_registry();
        let word = || pure(Value::Str("rev".into()));
        for registration in &registry.entries {
            if registration.function_argument != FunctionArgument::Transformer {
                continue;
            }
            let name = registration.reference.name;
            for wrong in [
                pure(Value::F64(123.0)),
                word(),
                fastcat(vec![word(), pure(Value::Null)]),
            ] {
                let error = ask(registration, wrong).expect_err(name);
                assert!(
                    error.starts_with(name) && error.contains("takes a function"),
                    "{name}: {error}"
                );
            }
        }
        // `every` is an alias, and the message says it too.
        let every = registry.get("every").expect("registered every");
        assert!(ask(every, word()).is_err_and(|error| error.contains("every")));
        // A missing transformer leaves the pattern as it is.
        assert_eq!(ask(every, pure(Value::Undefined)), Ok(1));
    }
}

/// The reference a musician reads must match the registration a score calls.
#[cfg(test)]
mod reference_honesty_tests {
    use super::{COMBINATORS_REFERENCE_HIDDEN, default_registry};
    use crate::{Value, pure};
    use rustel_fraction::Fraction;

    /// A patternified combinator's arity counts the pattern receiver as its
    /// last argument, so its entry documents exactly `arity - 1` arguments.
    /// The handful that do not are argued beside their name, and the guard
    /// fails both when a new deviation appears and when an argued one stops
    /// deviating.
    #[cfg(feature = "reference-text")]
    #[test]
    fn every_combinator_documents_the_arguments_it_reads() {
        let registry = default_registry();
        let mut deviating: Vec<&str> = registry
            .entries
            .iter()
            .filter(|reg| reg.reference.params.len() != reg.arity.saturating_sub(1))
            .map(|reg| reg.reference.name)
            .collect();
        deviating.sort_unstable();
        // adsr: one `attack:decay:sustain:release` argument, documented as
        // the four envelope components it encodes. midi and sysex: the
        // message plus the device it is sent to.
        let mut argued: Vec<&str> = vec!["adsr", "midi", "sysex"];
        argued.sort_unstable();
        assert_eq!(
            deviating, argued,
            "a combinator's documented params must match the arguments it reads"
        );
    }

    /// A combinator called with no arguments curries or substitutes its
    /// documented default; it never panics. Swept over the whole registry so
    /// a new combinator cannot regress this.
    #[test]
    fn a_bare_call_of_every_combinator_yields_a_pattern_and_never_panics() {
        let registry = default_registry();
        let mut panicked: Vec<&str> = Vec::new();
        for reg in &registry.entries {
            let name = reg.reference.name;
            let receiver = pure(Value::Str("a".into()));
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let pattern = reg.call(&[], receiver);
                let _ = pattern.try_query_arc_sorted(Fraction::ZERO, Fraction::ONE);
            }));
            if outcome.is_err() {
                panicked.push(name);
            }
        }
        assert!(
            panicked.is_empty(),
            "bare calls panicked: {}",
            panicked.join(", ")
        );
    }

    #[test]
    fn the_combinator_hidden_list_and_the_entries_agree() {
        let registry = default_registry();
        let documented: std::collections::BTreeSet<&str> = registry
            .reference_entries()
            .map(|entry| entry.name)
            .collect();
        for hidden in COMBINATORS_REFERENCE_HIDDEN {
            assert!(
                documented.contains(*hidden),
                "`{hidden}` is hidden from the reference but no combinator registers it"
            );
        }
    }

    #[cfg(feature = "reference-text")]
    #[test]
    fn keyboard_calls_are_documented() {
        let registry = default_registry();
        for name in ["whenKey", "keyDown"] {
            let entry = registry
                .visible_reference_entries()
                .find(|entry| entry.name == name)
                .unwrap_or_else(|| panic!("`{name}` needs a reference entry"));
            assert!(
                !entry.examples.is_empty(),
                "`{name}` must document at least one example"
            );
        }
    }
}

#[cfg(test)]
mod lookup_tests {
    use super::{Registration, default_registry};
    use std::sync::Arc;

    /// `registration` under `name` alone.
    fn named(registration: &Registration, name: &str) -> Registration {
        Registration {
            names: vec![Arc::from(name)],
            ..registration.clone()
        }
    }

    #[test]
    fn a_name_registered_after_a_lookup_is_found() {
        let mut registry = default_registry();
        let fast = registry.get("fast").expect("fast").clone();
        registry.register(named(&fast, "quick"));
        let quick = registry.get("quick").expect("the name registered last");
        assert_eq!(quick.names, [Arc::from("quick")]);
        assert!(registry.get("fast").is_some());
    }

    #[test]
    fn the_first_registration_of_a_name_answers() {
        let mut registry = default_registry();
        let fast = registry.get("fast").expect("fast").clone();
        let slow = registry.get("slow").expect("slow").clone();
        registry.register(named(&slow, "fast"));
        let held = registry.get("fast").expect("fast");
        assert!(held.same_definition(&fast));
    }
}
