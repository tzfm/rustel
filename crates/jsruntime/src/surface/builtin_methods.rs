//! The built-in Pattern methods a callback can be compiled against.
//!
//! Installation records each method it puts on the Pattern prototype,
//! together with what the method does natively. The seal keeps a name only
//! when its prototype slot still holds the recorded object after every
//! installation layer has run, and keeps the slots in a private root. A proof
//! compares the slot the prototype holds now with that private record. A tag
//! on the method itself would be an ordinary property that score code can
//! copy or forge, so it would prove nothing.

use super::*;
use rustel_core::callback_ir::PatternTransformInstruction;
use rustel_core::compose::{Alignment, ComposeOp};
use rustel_core::controls::ControlSpec;
use rustel_core::register::Registration;
use rustel_core::value::FunctionRef;

/// The global the transpiler calls for every mini-notation literal.
pub(crate) const MINI_CALLEE: &str = "m";

/// The intrinsics that every built-in method reads when it shapes its
/// arguments, as the holder each one lives on and its name there.
const INTRINSICS: [(Option<&str>, &str); 3] = [
    (None, "Object"),
    (None, "Array"),
    (Some("Array"), "isArray"),
];

/// What one built-in method does with its receiver and arguments. A
/// registration and a control are those of the native tables, which live as
/// long as the process.
#[derive(Clone, Copy)]
pub(crate) enum BuiltinMethod {
    /// A registered combinator, installed by `install_combinator`.
    Registered(&'static Registration),
    /// A control setter.
    Control(&'static ControlSpec),
    /// A composition shortcut such as `struct`, or a bare alignment.
    Shortcut { op: ComposeOp, how: Alignment },
    /// A composer accessor such as `add`, called with the default alignment.
    Composer(ComposeOp),
    /// `pick` or one of its kin, given one lookup of patterns by key.
    Pick {
        index: rustel_core::PickIndexMode,
        join: rustel_core::JoinMode,
    },
    /// A visual such as `pianoroll`, given the widget id and the slot the
    /// transpiler writes for it.
    Visual,
    /// `layer` or `superimpose`, given transformers: a stack of what each
    /// one makes of the receiver, with or without the receiver itself.
    Layer { keep_original: bool },
    /// A distortion shortcut such as `diode`, given its algorithm: an
    /// amount and an optional volume.
    Distort(&'static str),
    /// `.bite(n, i)`: slice a pattern into `n` pieces and index them by `i`.
    Bite,
    /// `.hush()`: silence a pattern.
    Hush,
}

impl BuiltinMethod {
    fn is_accessor(&self) -> bool {
        matches!(self, Self::Composer(_))
    }

    /// What `receiver.name(...arguments)` builds for up to 4 arguments without
    /// allocating a `Vec<Pattern>` on the heap.
    pub(crate) fn apply_small(
        &self,
        receiver: Pattern,
        arguments: &mut [Option<Pattern>],
    ) -> Option<Pattern> {
        Some(match self {
            Self::Registered(registration) => {
                let expected = registration.arity.saturating_sub(1);
                if arguments.len() != expected {
                    if expected == 1 && !arguments.is_empty() {
                        let pats: Vec<Pattern> =
                            arguments.iter_mut().filter_map(Option::take).collect();
                        let seq = sequence_patterns(pats);
                        return Some(registration.call(std::slice::from_ref(&seq), receiver));
                    }
                    return None;
                }
                match arguments {
                    [] => registration.call(&[], receiver),
                    [a] => registration.call(std::slice::from_ref(a.as_ref()?), receiver),
                    [a, b] => {
                        let slice = [a.take()?, b.take()?];
                        registration.call(&slice, receiver)
                    }
                    [a, b, c] => {
                        let slice = [a.take()?, b.take()?, c.take()?];
                        registration.call(&slice, receiver)
                    }
                    [a, b, c, d] => {
                        let slice = [a.take()?, b.take()?, c.take()?, d.take()?];
                        registration.call(&slice, receiver)
                    }
                    _ => {
                        let pats: Vec<Pattern> =
                            arguments.iter_mut().filter_map(Option::take).collect();
                        registration.call(&pats, receiver)
                    }
                }
            }
            Self::Control(spec) => match arguments {
                [] => spec.apply_to(receiver, None),
                [first] => spec.apply_to(receiver, first.take()),
                [first, ..] if spec.names.len() <= 1 => spec.apply_to(receiver, first.take()),
                [a, b] => {
                    let slice = [a.take()?, b.take()?];
                    spec.apply_positional(&receiver, &slice)
                }
                [a, b, c] => {
                    let slice = [a.take()?, b.take()?, c.take()?];
                    spec.apply_positional(&receiver, &slice)
                }
                [a, b, c, d] => {
                    let slice = [a.take()?, b.take()?, c.take()?, d.take()?];
                    spec.apply_positional(&receiver, &slice)
                }
                _ => {
                    let pats: Vec<Pattern> =
                        arguments.iter_mut().filter_map(Option::take).collect();
                    spec.apply_positional(&receiver, &pats)
                }
            },
            Self::Shortcut { op, how } => match arguments {
                [] => return None,
                [other] => {
                    rustel_core::compose::compose_owned(receiver, other.as_ref()?, *op, *how)
                }
                _ => {
                    let pats: Vec<Pattern> =
                        arguments.iter_mut().filter_map(Option::take).collect();
                    let other = sequence_patterns(pats);
                    rustel_core::compose::compose_owned(receiver, &other, *op, *how)
                }
            },
            Self::Composer(op) => match arguments {
                [] => return None,
                [other] => rustel_core::compose::compose_owned(
                    receiver,
                    other.as_ref()?,
                    *op,
                    rustel_core::compose::default_alignment(),
                ),
                _ => {
                    let pats: Vec<Pattern> =
                        arguments.iter_mut().filter_map(Option::take).collect();
                    let other = sequence_patterns(pats);
                    rustel_core::compose::compose_owned(
                        receiver,
                        &other,
                        *op,
                        rustel_core::compose::default_alignment(),
                    )
                }
            },
            Self::Distort(algorithm) => match arguments {
                [amount] => distort_with_algorithm(receiver, amount.take()?, None, algorithm),
                [amount, volume] => {
                    distort_with_algorithm(receiver, amount.take()?, volume.take(), algorithm)
                }
                _ => return None,
            },
            Self::Bite => match arguments {
                [] => return None,
                [npat] => rustel_core::combinators::bite(
                    &receiver,
                    npat.as_ref()?,
                    &rustel_core::silence(),
                ),
                [npat, ipat, ..] => {
                    rustel_core::combinators::bite(&receiver, npat.as_ref()?, ipat.as_ref()?)
                }
            },
            Self::Hush => rustel_core::silence(),
            Self::Pick { .. } | Self::Visual | Self::Layer { .. } => return None,
        })
    }

    /// What `receiver.name(...arguments)` builds, as the method builds it.
    /// `None` where the JavaScript method throws for these arguments, and
    /// for a method whose arguments are not patterns.
    pub(crate) fn apply(&self, receiver: Pattern, arguments: crate::MethodArgs) -> Option<Pattern> {
        use crate::MethodArgs;
        Some(match self {
            Self::Registered(registration) => {
                let expected = registration.arity.saturating_sub(1);
                if crate::surface::sequences_registered_arguments(expected, arguments.len()) {
                    let arg = match arguments {
                        MethodArgs::Zero => return None,
                        MethodArgs::One(a) => a,
                        other => sequence_patterns(other.into_vec()),
                    };
                    registration.call(std::slice::from_ref(&arg), receiver)
                } else if arguments.len() == expected {
                    registration.call(arguments.as_slice(), receiver)
                } else {
                    return None;
                }
            }
            Self::Control(spec) => {
                let args = match arguments {
                    MethodArgs::Zero => ControlArguments::Single(None),
                    MethodArgs::One(a) => ControlArguments::Single(Some(a)),
                    other => control_arguments(spec, other.into_vec(), |_| false),
                };
                apply_control_method(spec, receiver, args)
            }
            Self::Shortcut { op, how } => {
                let other = match arguments {
                    MethodArgs::Zero => return None,
                    MethodArgs::One(a) => a,
                    other => sequence_patterns(other.into_vec()),
                };
                rustel_core::compose::compose_owned(receiver, &other, *op, *how)
            }
            // The accessor reads the default alignment when it is called.
            Self::Composer(op) => {
                let other = match arguments {
                    MethodArgs::Zero => return None,
                    MethodArgs::One(a) => a,
                    other => sequence_patterns(other.into_vec()),
                };
                rustel_core::compose::compose_owned(
                    receiver,
                    &other,
                    *op,
                    rustel_core::compose::default_alignment(),
                )
            }
            Self::Distort(algorithm) => distort_arguments(receiver, arguments, algorithm)?,
            Self::Bite => match arguments {
                MethodArgs::Zero => return None,
                MethodArgs::One(npat) => {
                    rustel_core::combinators::bite(&receiver, &npat, &rustel_core::silence())
                }
                MethodArgs::Two([npat, ipat]) => {
                    rustel_core::combinators::bite(&receiver, &npat, &ipat)
                }
                MethodArgs::Many(args) => {
                    rustel_core::combinators::bite(&receiver, &args[0], &args[1])
                }
            },
            Self::Hush => rustel_core::silence(),
            Self::Pick { .. } | Self::Visual | Self::Layer { .. } => return None,
        })
    }

    /// The step of a callback program that builds what
    /// `receiver.name(...arguments)` builds. `None` as for
    /// [`Self::transformer_args`].
    ///
    /// A registered method whose function slot a transformer fills is its
    /// own step: the registration applies the argument patterns exactly as
    /// its method call does, so the program builds the graph the call
    /// builds.
    pub(crate) fn step(
        &self,
        name: &str,
        arguments: Vec<Pattern>,
        holds_transformer: bool,
    ) -> Option<PatternTransformInstruction> {
        self.step_args(
            name,
            crate::MethodArgs::from_vec(arguments),
            holds_transformer,
        )
    }

    pub(crate) fn step_args(
        &self,
        name: &str,
        arguments: crate::MethodArgs,
        holds_transformer: bool,
    ) -> Option<PatternTransformInstruction> {
        Some(match self {
            Self::Registered(registration) if holds_transformer => {
                PatternTransformInstruction::ApplyRegistered {
                    arguments: registered_method_arguments(registration, arguments.into_vec())?,
                    // A program owns the registration of each of its steps.
                    registration: Box::new(Registration::clone(registration)),
                }
            }
            _ => PatternTransformInstruction::Apply(self.transformer_args(name, arguments)?),
        })
    }

    /// The native transformer that builds what `receiver.name(...arguments)`
    /// builds. `None` where the JavaScript method throws for these arguments,
    /// and for a method whose arguments are not patterns.
    ///
    /// Each transformer calls the same native operation as the method, with
    /// the same arguments, so both build the same nodes, contexts and steps.
    /// A transformer claims to keep a pure receiver pure only when every
    /// argument pattern is pure. A mini-notation argument such as
    /// `"x(<3 5>,8)"` is not, and a program refuses such a transformer.
    pub(crate) fn transformer_args(
        &self,
        name: &str,
        arguments: crate::MethodArgs,
    ) -> Option<FunctionRef> {
        use crate::{MethodArgs, bound_registered_transformer_args};
        match self {
            Self::Registered(registration) => {
                let expected = registration.arity.saturating_sub(1);
                let args =
                    if crate::surface::sequences_registered_arguments(expected, arguments.len()) {
                        match arguments {
                            MethodArgs::Zero => return None,
                            MethodArgs::One(a) => MethodArgs::One(a),
                            MethodArgs::Two([a, b]) => {
                                MethodArgs::One(sequence_patterns(vec![a, b]))
                            }
                            MethodArgs::Many(v) => MethodArgs::One(sequence_patterns(v)),
                        }
                    } else if arguments.len() == expected {
                        arguments
                    } else {
                        return None;
                    };
                Some(bound_registered_transformer_args(name, registration, args))
            }
            Self::Control(spec) => {
                let spec = *spec;
                let provable_pure = arguments.as_slice().iter().all(Pattern::is_pure);
                let arguments = match arguments {
                    MethodArgs::Zero => ControlArguments::Single(None),
                    MethodArgs::One(a) => ControlArguments::Single(Some(a)),
                    other => control_arguments(spec, other.into_vec(), |_| false),
                };
                Some(FunctionRef::registered(
                    name,
                    std::sync::Arc::new(move |pattern| {
                        apply_control_method(spec, pattern, arguments.clone())
                    }),
                    provable_pure,
                ))
            }
            Self::Shortcut { op, how } => {
                let (op, how) = (*op, *how);
                let other = match arguments {
                    MethodArgs::Zero => return None,
                    MethodArgs::One(a) => a,
                    other => sequence_patterns(other.into_vec()),
                };
                let provable_pure = other.is_pure();
                Some(FunctionRef::compose(
                    name,
                    other,
                    op,
                    Some(how),
                    provable_pure,
                ))
            }
            Self::Composer(op) => {
                let op = *op;
                let other = match arguments {
                    MethodArgs::Zero => return None,
                    MethodArgs::One(a) => a,
                    other => sequence_patterns(other.into_vec()),
                };
                let provable_pure = other.is_pure();
                // The accessor reads the default alignment when it is called.
                Some(FunctionRef::compose(name, other, op, None, provable_pure))
            }
            Self::Distort(algorithm) => {
                let algorithm = *algorithm;
                let provable_pure = arguments.as_slice().iter().all(Pattern::is_pure);
                let (amount, volume) = match arguments {
                    MethodArgs::One(amount) => (amount, None),
                    MethodArgs::Two([amount, volume]) => (amount, Some(volume)),
                    MethodArgs::Zero | MethodArgs::Many(_) => return None,
                };
                Some(FunctionRef::registered(
                    name,
                    std::sync::Arc::new(move |pattern| {
                        distort_with_algorithm(pattern, amount.clone(), volume.clone(), algorithm)
                    }),
                    provable_pure,
                ))
            }
            Self::Bite => {
                let provable_pure = arguments.as_slice().iter().all(Pattern::is_pure);
                let (npat, ipat) = match arguments {
                    MethodArgs::Zero => return None,
                    MethodArgs::One(npat) => (npat, rustel_core::silence()),
                    MethodArgs::Two([npat, ipat]) => (npat, ipat),
                    MethodArgs::Many(mut args) => {
                        let ipat = args.remove(1);
                        let npat = args.remove(0);
                        (npat, ipat)
                    }
                };
                Some(FunctionRef::registered(
                    name,
                    std::sync::Arc::new(move |pattern| {
                        rustel_core::combinators::bite(&pattern, &npat, &ipat)
                    }),
                    provable_pure,
                ))
            }
            Self::Hush => Some(FunctionRef::registered(
                name,
                std::sync::Arc::new(|_| rustel_core::silence()),
                true,
            )),
            Self::Pick { .. } | Self::Visual | Self::Layer { .. } => None,
        }
    }
}

/// What a distortion shortcut builds from one or two arguments. `None` for
/// any other count, which the script tier owns.
fn distort_arguments(
    receiver: Pattern,
    arguments: crate::MethodArgs,
    algorithm: &'static str,
) -> Option<Pattern> {
    use crate::MethodArgs;
    Some(match arguments {
        MethodArgs::One(amount) => distort_with_algorithm(receiver, amount, None, algorithm),
        MethodArgs::Two([amount, volume]) => {
            distort_with_algorithm(receiver, amount, Some(volume), algorithm)
        }
        MethodArgs::Zero | MethodArgs::Many(_) => return None,
    })
}

/// A global that a score can use without JavaScript.
#[derive(Clone)]
pub(crate) enum BuiltinGlobal {
    /// A free control such as `s`, applied to one value. Carries its static
    /// spec directly so native calls skip a second control-registry lookup.
    Control(&'static ControlSpec),
    /// A list constructor such as `stack` or `cat`.
    List(ListKind),
    /// A tempo setter, in cycles per second or per minute.
    Tempo { per_minute: bool },
    /// A signal such as `sine`: a pattern held as a value, not called.
    Signal(Pattern),
    /// `silence` (`gap(1)`): a silent pattern with 1 step.
    Silence,
    /// `nothing` (`gap(0)`): a silent pattern with 0 steps.
    Nothing,
    /// A registered curried combinator such as `rev` or `fast`.
    Combinator(&'static Registration),
    /// `all(fn)`: transform the final stacked score.
    All,
    /// `each(fn)`: transform every playing lane before stacking.
    Each,
    /// `hush()`: clear collected lanes and transforms, returning `silence`.
    Hush,
    /// `pure(value)`: wrap a single value or pattern as a constant pattern.
    Pure,
    /// `mini(...args)`: parse raw strings as mini-notation or return a pattern.
    Mini,
    /// `irand(n)`: integer random signal in `0..n`.
    Irand,
    /// `run(n)`: integer sequence `0..n` across one cycle.
    Run,
    /// `stepcat` / `timecat`: weighted stepwise concatenation.
    StepCat,
    /// `polymeter` / `pm`: step-aligned polymetric stack.
    Polymeter,
    /// `arrange([cycles, pat], ...)`: multi-cycle section arrangement.
    Arrange,
    /// `choose`, `chooseOut`, `chooseIn`, `chooseCycles`, `randcat`.
    Choose { cycles: bool, inner: bool },
    /// `wchoose`, `wchooseCycles`, `wrandcat`.
    WChoose { cycles: bool },
}

/// What a list constructor builds of its patterns.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ListKind {
    Stack,
    SlowCat,
    FastCat,
}

/// The built-in methods and globals recorded by installation.
#[derive(Default)]
pub(crate) struct BuiltinMethods {
    methods: BTreeMap<Box<str>, BuiltinMethod>,
    globals: BTreeMap<Box<str>, BuiltinGlobal>,
    sealed: bool,
}

/// Whether a prototype slot named `name` can be recorded as `method`. The
/// wrapper's own `polyJoin` and `query` fields shadow those slots, and a raw
/// `_name` method takes its arguments unshaped. A visual's `_name` is the
/// inline form of the same visual.
fn recordable(name: &str, method: &BuiltinMethod) -> bool {
    !matches!(name, "polyJoin" | "query")
        && (!name.starts_with('_') || matches!(method, BuiltinMethod::Visual))
}

/// The private record of recorded slots, by name.
fn builtin_slots<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<rquickjs::Object<'js>> {
    let stack = host_stack(ctx)?;
    let existing: rquickjs::Value = stack.as_object().get(BUILTIN_SLOTS)?;
    if let Some(slots) = existing.into_object() {
        return Ok(slots);
    }
    let slots = rquickjs::Object::new(ctx.clone())?;
    slots.set_prototype(None)?;
    stack.as_object().set(BUILTIN_SLOTS, slots.clone())?;
    Ok(slots)
}

/// Record that installation put `slot` on the Pattern prototype as `name`.
/// A later record of the same name replaces this one, as the later
/// installation replaces the slot.
pub(crate) fn record_builtin_method<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    slot: rquickjs::Value<'js>,
    method: BuiltinMethod,
) -> rquickjs::Result<()> {
    if !recordable(name, &method) {
        return Ok(());
    }
    let methods = host_builtin_methods(ctx)?;
    if methods.borrow().sealed {
        return Ok(());
    }
    builtin_slots(ctx)?.set(name, slot)?;
    methods.borrow_mut().methods.insert(name.into(), method);
    Ok(())
}

/// Record `alias` as the recorded method `canonical`, when `slot` is that
/// method's recorded slot.
pub(crate) fn record_builtin_alias<'js>(
    ctx: &Ctx<'js>,
    alias: &str,
    canonical: &str,
    slot: rquickjs::Value<'js>,
) -> rquickjs::Result<()> {
    let method = host_builtin_methods(ctx)?
        .borrow()
        .methods
        .get(canonical)
        .cloned();
    let Some(method) = method else {
        return Ok(());
    };
    let recorded: rquickjs::Value = builtin_slots(ctx)?.get(canonical)?;
    if recorded != slot {
        return Ok(());
    }
    record_builtin_method(ctx, alias, slot, method)
}

/// The private record of recorded global slots, by name.
fn global_slots<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<rquickjs::Object<'js>> {
    let stack = host_stack(ctx)?;
    let existing: rquickjs::Value = stack.as_object().get(BUILTIN_GLOBAL_SLOTS)?;
    if let Some(slots) = existing.into_object() {
        return Ok(slots);
    }
    let slots = rquickjs::Object::new(ctx.clone())?;
    slots.set_prototype(None)?;
    stack.as_object().set(BUILTIN_GLOBAL_SLOTS, slots.clone())?;
    Ok(slots)
}

/// Record that installation put `slot` on the globals as `name`. A later
/// record of the same name replaces this one, as the later installation
/// replaces the slot.
pub(crate) fn record_builtin_global<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    slot: rquickjs::Value<'js>,
    global: BuiltinGlobal,
) -> rquickjs::Result<()> {
    let methods = host_builtin_methods(ctx)?;
    if methods.borrow().sealed {
        return Ok(());
    }
    global_slots(ctx)?.set(name, slot)?;
    methods.borrow_mut().globals.insert(name.into(), global);
    Ok(())
}

/// The global `name`, while it is still the slot installation recorded for
/// it: an own data property of the globals.
pub(crate) fn prove_builtin_global(ctx: &Ctx<'_>, name: &str) -> Option<BuiltinGlobal> {
    let methods = host_builtin_methods(ctx).ok()?;
    let methods = methods.borrow();
    if !methods.sealed {
        return None;
    }
    let global = methods.globals.get(name)?;
    let slot: rquickjs::Value = global_slots(ctx).ok()?.get(name).ok()?;
    (!slot.is_undefined() && holds(ctx, &ctx.globals(), name, false, &slot).ok()?)
        .then(|| global.clone())
}

/// What a fresh installation proves, one name a line: `method` or
/// `global`, the name, then what the name does, by its kind and the native
/// table that holds it. A test writes this file from an installed realm and
/// checks it against one, so the list cannot drift from the installation.
const NATIVE_INVENTORY: &str = include_str!("../../assets/native-inventory.txt");

/// The inventory asset by name: what a realm with no surface yet would
/// prove once installed. A lookup searches the lines of the asset, which
/// are in order, and reads the native tables, so the list holds no copy of
/// either. A score calls the same few names many times, and the next score
/// calls them again, so each thread keeps what it found for a name.
pub(crate) struct ListedNames;

use rustel_core::value::name_tag;

#[inline(always)]
fn tag_slot(tag: u64, mask: usize) -> usize {
    ((tag.wrapping_mul(0x9e37_79b9_7f4a_7c15)) >> 32) as usize & mask
}

/// Static flat open-addressed lookup tables pre-populated once from
/// [`NATIVE_INVENTORY`], avoiding `HashMap` fallback and `memcmp` on all
/// short (`<= 7`-byte) method and global names.
struct StaticNames {
    methods: Box<[(u64, &'static str, Option<BuiltinMethod>)]>,
    methods_mask: usize,
    globals: Box<[(u64, &'static str, Option<BuiltinGlobal>)]>,
    globals_mask: usize,
}

fn static_names() -> &'static StaticNames {
    static NAMES: std::sync::OnceLock<StaticNames> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        let mut method_list = Vec::with_capacity(1_400);
        let mut global_list = Vec::with_capacity(1_024);
        for line in NATIVE_INVENTORY.lines() {
            let Some(((section, name), listing)) = inventory_entry(line.trim_end_matches('\r'))
            else {
                continue;
            };
            match section {
                "method" => {
                    if let Some(method) = BuiltinMethod::listed(listing) {
                        method_list.push((name, method));
                    }
                }
                "global" => {
                    if let Some(global) = BuiltinGlobal::listed(name, listing) {
                        global_list.push((name, global));
                    }
                }
                _ => {}
            }
        }
        let m_len = (method_list.len().saturating_mul(2).max(16)).next_power_of_two();
        let m_mask = m_len - 1;
        let mut methods: Vec<(u64, &'static str, Option<BuiltinMethod>)> =
            vec![(0, "", None); m_len];
        for (name, method) in method_list {
            let tag = name_tag(name);
            let mut slot = tag_slot(tag, m_mask);
            loop {
                if methods[slot].0 == 0 || (methods[slot].0 == tag && methods[slot].1 == name) {
                    methods[slot] = (tag, name, Some(method));
                    break;
                }
                slot = (slot + 1) & m_mask;
            }
        }
        let g_len = (global_list.len().saturating_mul(2).max(16)).next_power_of_two();
        let g_mask = g_len - 1;
        let mut globals: Vec<(u64, &'static str, Option<BuiltinGlobal>)> =
            vec![(0, "", None); g_len];
        for (name, global) in global_list {
            let tag = name_tag(name);
            let mut slot = tag_slot(tag, g_mask);
            loop {
                if globals[slot].0 == 0 || (globals[slot].0 == tag && globals[slot].1 == name) {
                    globals[slot] = (tag, name, Some(global));
                    break;
                }
                slot = (slot + 1) & g_mask;
            }
        }
        StaticNames {
            methods: methods.into_boxed_slice(),
            methods_mask: m_mask,
            globals: globals.into_boxed_slice(),
            globals_mask: g_mask,
        }
    })
}

impl ListedNames {
    #[inline]
    pub(crate) fn method(&self, name: &str) -> Option<BuiltinMethod> {
        let names = static_names();
        let tag = name_tag(name);
        let mask = names.methods_mask;
        let mut slot = tag_slot(tag, mask);
        loop {
            let &(entry_tag, entry_name, method) = &names.methods[slot];
            if entry_tag == 0 {
                return None;
            }
            if entry_tag == tag && ((tag >> 56) != 0xff || entry_name == name) {
                return method;
            }
            slot = (slot + 1) & mask;
        }
    }

    #[inline]
    pub(crate) fn global(&self, name: &str) -> Option<BuiltinGlobal> {
        let names = static_names();
        let tag = name_tag(name);
        let mask = names.globals_mask;
        let mut slot = tag_slot(tag, mask);
        loop {
            let (entry_tag, entry_name, global) = &names.globals[slot];
            if *entry_tag == 0 {
                return None;
            }
            if *entry_tag == tag && ((tag >> 56) != 0xff || *entry_name == name) {
                return global.clone();
            }
            slot = (slot + 1) & mask;
        }
    }

    #[inline]
    pub(crate) fn is_signal(&self, name: &str) -> bool {
        let names = static_names();
        let tag = name_tag(name);
        let mask = names.globals_mask;
        let mut slot = tag_slot(tag, mask);
        loop {
            let (entry_tag, entry_name, global) = &names.globals[slot];
            if *entry_tag == 0 {
                return false;
            }
            if *entry_tag == tag && ((tag >> 56) != 0xff || *entry_name == name) {
                return matches!(global, Some(BuiltinGlobal::Signal(_)));
            }
            slot = (slot + 1) & mask;
        }
    }
}

/// The section and the name of a line of the inventory, and what the line
/// lists for the name.
fn inventory_entry(line: &str) -> Option<((&str, &str), &str)> {
    let mut words = line.splitn(3, ' ');
    Some(((words.next()?, words.next()?), words.next()?))
}

impl BuiltinMethod {
    /// This method as the inventory lists it: its kind, then what holds it
    /// in the native tables. `None` for a registration no registry holds.
    #[cfg(test)]
    fn listing(&self) -> Option<String> {
        Some(match self {
            Self::Registered(registration) => {
                let name = registry().names().into_iter().find(|name| {
                    registry()
                        .get(name)
                        .is_some_and(|held| held.same_definition(registration))
                })?;
                format!("registered {name}")
            }
            Self::Control(spec) => format!("control {}", spec.name()),
            Self::Shortcut { op, how } => format!("shortcut {} {}", op.name(), how.name()),
            Self::Composer(op) => format!("composer {}", op.name()),
            Self::Pick { index, join } => format!("pick {index:?} {join:?}"),
            Self::Visual => "visual".into(),
            Self::Layer { keep_original } => {
                format!("layer {}", if *keep_original { "over" } else { "alone" })
            }
            Self::Distort(algorithm) => format!("distort {algorithm}"),
            Self::Bite => "bite".into(),
            Self::Hush => "hush".into(),
        })
    }

    /// The method a listing names, read from the native tables of this
    /// build. `None` when this build holds no such entry.
    fn listed(listing: &str) -> Option<Self> {
        use rustel_core::{JoinMode, PickIndexMode};
        let mut words = listing.split(' ');
        Some(match (words.next()?, words.next(), words.next()) {
            ("registered", Some(name), None) => Self::Registered(registry().get(name)?),
            ("control", Some(name), None) => Self::Control(control_registry().get(name)?),
            ("shortcut", Some(op), Some(how)) => Self::Shortcut {
                op: ComposeOp::from_name(op)?,
                how: Alignment::from_name(how)?,
            },
            ("composer", Some(op), None) => Self::Composer(ComposeOp::from_name(op)?),
            ("pick", Some(index), Some(join)) => Self::Pick {
                index: match index {
                    "Clamp" => PickIndexMode::Clamp,
                    "Remainder" => PickIndexMode::Remainder,
                    "Modulo" => PickIndexMode::Modulo,
                    _ => return None,
                },
                join: match join {
                    "Inner" => JoinMode::Inner,
                    "Outer" => JoinMode::Outer,
                    "Mix" => JoinMode::Mix,
                    "Squeeze" => JoinMode::Squeeze,
                    "Reset" => JoinMode::Reset,
                    "Restart" => JoinMode::Restart,
                    _ => return None,
                },
            },
            ("visual", None, None) => Self::Visual,
            ("layer", Some("over"), None) => Self::Layer {
                keep_original: true,
            },
            ("layer", Some("alone"), None) => Self::Layer {
                keep_original: false,
            },
            ("distort", Some(algorithm), None) => {
                Self::Distort(DISTORTIONS.into_iter().find(|known| *known == algorithm)?)
            }
            ("bite", None, None) => Self::Bite,
            ("hush", None, None) => Self::Hush,
            _ => return None,
        })
    }
}

impl BuiltinGlobal {
    /// This global as the inventory lists it.
    #[cfg(test)]
    fn listing(&self) -> Option<String> {
        Some(match self {
            Self::Control(_) => "control".into(),
            Self::List(kind) => format!("list {kind:?}"),
            Self::Tempo { per_minute: true } => "tempo minute".into(),
            Self::Tempo { per_minute: false } => "tempo second".into(),
            Self::Signal(_) => "signal".into(),
            Self::Silence => "silence".into(),
            Self::Nothing => "nothing".into(),
            Self::Combinator(registration) => {
                let name = registry().names().into_iter().find(|name| {
                    registry()
                        .get(name)
                        .is_some_and(|held| held.same_definition(registration))
                })?;
                format!("combinator {name}")
            }
            Self::All => "all".into(),
            Self::Each => "each".into(),
            Self::Hush => "hush".into(),
            Self::Pure => "pure".into(),
            Self::Mini => "mini".into(),
            Self::Irand => "irand".into(),
            Self::Run => "run".into(),
            Self::StepCat => "stepcat".into(),
            Self::Polymeter => "polymeter".into(),
            Self::Arrange => "arrange".into(),
            Self::Choose {
                cycles: true,
                inner: true,
            } => "choose cycles".into(),
            Self::Choose {
                cycles: false,
                inner: false,
            } => "choose out".into(),
            Self::Choose {
                cycles: false,
                inner: true,
            } => "choose in".into(),
            Self::Choose {
                cycles: true,
                inner: false,
            } => return None,
            Self::WChoose { cycles: true } => "wchoose cycles".into(),
            Self::WChoose { cycles: false } => "wchoose out".into(),
        })
    }

    /// The global `name` that a listing describes, read from the native
    /// tables of this build.
    fn listed(name: &str, listing: &str) -> Option<Self> {
        if let Some(reg_name) = listing.strip_prefix("combinator ") {
            return Some(Self::Combinator(registry().get(reg_name)?));
        }
        Some(match listing {
            "control" => Self::Control(control_registry().get(name)?),
            "list Stack" => Self::List(ListKind::Stack),
            "list SlowCat" => Self::List(ListKind::SlowCat),
            "list FastCat" => Self::List(ListKind::FastCat),
            "tempo minute" => Self::Tempo { per_minute: true },
            "tempo second" => Self::Tempo { per_minute: false },
            "signal" => {
                // Built once: a signal read by two scores is one pattern.
                static SIGNALS: std::sync::OnceLock<Vec<(&'static str, Pattern)>> =
                    std::sync::OnceLock::new();
                let signals = SIGNALS.get_or_init(rustel_core::signal::signals);
                let (_, pattern) = signals.iter().find(|(signal, _)| *signal == name)?;
                Self::Signal(pattern.clone())
            }
            "silence" => Self::Silence,
            "nothing" => Self::Nothing,
            "all" => Self::All,
            "each" => Self::Each,
            "hush" => Self::Hush,
            "pure" => Self::Pure,
            "mini" => Self::Mini,
            "irand" => Self::Irand,
            "run" => Self::Run,
            "stepcat" => Self::StepCat,
            "polymeter" => Self::Polymeter,
            "arrange" => Self::Arrange,
            "choose cycles" => Self::Choose {
                cycles: true,
                inner: true,
            },
            "choose out" => Self::Choose {
                cycles: false,
                inner: false,
            },
            "choose in" => Self::Choose {
                cycles: false,
                inner: true,
            },
            "wchoose cycles" => Self::WChoose { cycles: true },
            "wchoose out" => Self::WChoose { cycles: false },
            _ => return None,
        })
    }
}

/// What `ctx`, fully installed and before any score, proves: the text of
/// the inventory asset.
#[cfg(test)]
fn proven_inventory(ctx: &Ctx<'_>) -> String {
    let methods = host_builtin_methods(ctx).expect("the inventory");
    let methods = methods.borrow();
    let mut lines = Vec::new();
    for name in methods.methods.keys() {
        if let Some(method) = prove_builtin_method(ctx, name) {
            let listing = method
                .listing()
                .expect("a registry holds each registration");
            lines.push(format!("method {name} {listing}\n"));
        }
    }
    for name in methods.globals.keys() {
        if let Some(global) = prove_builtin_global(ctx, name) {
            let listing = global.listing().expect("a registry holds each global");
            lines.push(format!("global {name} {listing}\n"));
        }
    }
    lines.sort();
    lines.concat()
}

/// Record the lane method `p` that installation put on the prototype.
pub(crate) fn record_lane_method<'js>(
    ctx: &Ctx<'js>,
    slot: rquickjs::Value<'js>,
) -> rquickjs::Result<()> {
    host_stack(ctx)?.as_object().set(BUILTIN_LANE_METHOD, slot)
}

/// Whether the prototype's `p` is still the sealed lane method.
pub(crate) fn prove_lane_method(ctx: &Ctx<'_>) -> bool {
    let sealed = host_builtin_methods(ctx).is_ok_and(|methods| methods.borrow().sealed);
    let Some(slot) = host_stack(ctx).ok().and_then(|stack| {
        stack
            .as_object()
            .get::<_, rquickjs::Value>(BUILTIN_LANE_METHOD)
            .ok()
    }) else {
        return false;
    };
    let Some(proto) = rquickjs::Class::<NativePatternWrapper>::prototype(ctx)
        .ok()
        .flatten()
    else {
        return false;
    };
    sealed && !slot.is_undefined() && holds(ctx, &proto, "p", false, &slot).unwrap_or(false)
}

/// Record the global `m` that installation defined.
pub(crate) fn record_mini_callee<'js>(
    ctx: &Ctx<'js>,
    function: &Function<'js>,
) -> rquickjs::Result<()> {
    host_stack(ctx)?
        .as_object()
        .set(BUILTIN_MINI_CALLEE, function.clone())
}

/// Whether the own property `name` of `object` is the recorded slot: the
/// same object, as the same kind of property, with no setter.
fn holds<'js>(
    ctx: &Ctx<'js>,
    object: &rquickjs::Object<'js>,
    name: &str,
    accessor: bool,
    slot: &rquickjs::Value<'js>,
) -> rquickjs::Result<bool> {
    let Some(property) = own_property(ctx, object, name)? else {
        return Ok(false);
    };
    Ok(if accessor {
        property.is_accessor() && property.getter == *slot && property.setter.is_undefined()
    } else {
        !property.is_accessor() && property.value == *slot
    })
}

/// Finish the inventory once every installation layer has run.
///
/// A name stays only while its slot is the object recorded last for it, so
/// a method or global that a later layer replaced drops out. The gate opens
/// with the seal.
pub(crate) fn seal_builtin_methods<'js>(
    ctx: &Ctx<'js>,
    proto: &rquickjs::Object<'js>,
    globals: &rquickjs::Object<'js>,
) -> rquickjs::Result<()> {
    let slots = builtin_slots(ctx)?;
    let methods = host_builtin_methods(ctx)?;
    let mut methods = methods.borrow_mut();
    let mut replaced = Vec::new();
    for (name, method) in &methods.methods {
        let slot: rquickjs::Value = slots.get(&**name)?;
        if !holds(ctx, proto, name, method.is_accessor(), &slot)? {
            replaced.push(name.clone());
        }
    }
    for name in replaced {
        methods.methods.remove(&name);
        slots.remove(&*name)?;
    }
    let slots = global_slots(ctx)?;
    let mut replaced = Vec::new();
    for name in methods.globals.keys() {
        let slot: rquickjs::Value = slots.get(&**name)?;
        if !holds(ctx, globals, name, false, &slot)? {
            replaced.push(name.clone());
        }
    }
    for name in replaced {
        methods.globals.remove(&name);
        slots.remove(&*name)?;
    }
    let stack = host_stack(ctx)?;
    let mini: rquickjs::Value = stack.as_object().get(BUILTIN_MINI_CALLEE)?;
    if mini.is_undefined() || !holds(ctx, globals, MINI_CALLEE, false, &mini)? {
        stack.as_object().remove(BUILTIN_MINI_CALLEE)?;
    }
    let intrinsics = rquickjs::Object::new(ctx.clone())?;
    intrinsics.set_prototype(None)?;
    for (holder, name) in INTRINSICS {
        let value: rquickjs::Value = match holder {
            Some(holder) => match globals.get::<_, rquickjs::Value>(holder)?.into_object() {
                Some(holder) => holder.get(name)?,
                None => rquickjs::Value::new_undefined(ctx.clone()),
            },
            None => globals.get(name)?,
        };
        intrinsics.set(name, value)?;
    }
    stack.as_object().set(BUILTIN_INTRINSICS, intrinsics)?;
    methods.sealed = true;
    drop(methods);
    host_callback_ir(ctx)?.gate.borrow_mut().seal();
    Ok(())
}

/// The built-in method the Pattern prototype holds as `name` now, if it is
/// still the sealed one.
pub(crate) fn prove_builtin_method(ctx: &Ctx<'_>, name: &str) -> Option<BuiltinMethod> {
    let methods = host_builtin_methods(ctx).ok()?;
    let methods = methods.borrow();
    if !methods.sealed {
        return None;
    }
    let method = methods.methods.get(name)?;
    let slot: rquickjs::Value = builtin_slots(ctx).ok()?.get(name).ok()?;
    let proto = rquickjs::Class::<NativePatternWrapper>::prototype(ctx).ok()??;
    holds(ctx, &proto, name, method.is_accessor(), &slot)
        .ok()?
        .then_some(*method)
}

/// Whether the global `m` is still the sealed mini-notation callee.
pub(crate) fn prove_mini_callee(ctx: &Ctx<'_>) -> bool {
    let sealed = host_builtin_methods(ctx).is_ok_and(|methods| methods.borrow().sealed);
    let Ok(stack) = host_stack(ctx) else {
        return false;
    };
    let Ok(mini) = stack
        .as_object()
        .get::<_, rquickjs::Value>(BUILTIN_MINI_CALLEE)
    else {
        return false;
    };
    sealed
        && !mini.is_undefined()
        && holds(ctx, &ctx.globals(), MINI_CALLEE, false, &mini).unwrap_or(false)
}

/// Whether the intrinsics that argument shaping reads are still the sealed
/// ones, each an own data property of its holder.
pub(crate) fn prove_surface_intrinsics(ctx: &Ctx<'_>) -> bool {
    let sealed = host_builtin_methods(ctx).is_ok_and(|methods| methods.borrow().sealed);
    let Some(recorded) = host_stack(ctx).ok().and_then(|stack| {
        stack
            .as_object()
            .get::<_, rquickjs::Value>(BUILTIN_INTRINSICS)
            .ok()?
            .into_object()
    }) else {
        return false;
    };
    let globals = ctx.globals();
    sealed
        && INTRINSICS.into_iter().all(|(holder, name)| {
            let Ok(slot) = recorded.get::<_, rquickjs::Value>(name) else {
                return false;
            };
            let holder = match holder {
                None => Some(globals.clone()),
                Some(holder) => recorded
                    .get::<_, rquickjs::Value>(holder)
                    .ok()
                    .and_then(rquickjs::Value::into_object),
            };
            !slot.is_undefined()
                && holder
                    .is_some_and(|holder| holds(ctx, &holder, name, false, &slot).unwrap_or(false))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Set `RUSTEL_WRITE_INVENTORY` to write the asset from this realm,
    /// in a build with every feature.
    #[test]
    fn the_inventory_asset_lists_what_a_fresh_installation_proves() {
        let runtime = JsRuntime::new().expect("runtime");
        runtime.ensure_surface().expect("the whole surface");
        let proven = with_ctx(&runtime, |ctx| {
            assert!(prove_mini_callee(&ctx) && prove_lane_method(&ctx));
            assert!(prove_surface_intrinsics(&ctx));
            proven_inventory(&ctx)
        });
        if std::env::var_os("RUSTEL_WRITE_INVENTORY").is_some() {
            let asset = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/native-inventory.txt");
            std::fs::write(asset, &proven).expect("write the inventory asset");
        }
        // A lookup searches the lines, so they are in the order of section
        // and name, each name once.
        let entries: Vec<_> = NATIVE_INVENTORY
            .lines()
            .map(|line| {
                inventory_entry(line)
                    .expect("a section, a name and a listing")
                    .0
            })
            .collect();
        assert!(entries.windows(2).all(|pair| pair[0] < pair[1]));
        // Every entry this build can read is one the realm proves, with the
        // same meaning. A build with fewer features reads fewer entries.
        let listed = ListedNames;
        for line in NATIVE_INVENTORY.lines() {
            let mut words = line.splitn(3, ' ');
            let (section, name) = (words.next().expect("section"), words.next().expect("name"));
            let readable = match section {
                "method" => listed.method(name).is_some(),
                _ => listed.global(name).is_some(),
            };
            assert!(
                !readable || proven.lines().any(|proven| proven == line),
                "the realm does not prove `{line}`"
            );
        }
        // With every feature, the asset is the whole of what it proves.
        #[cfg(all(feature = "extensions", feature = "hydra"))]
        assert_eq!(
            proven, NATIVE_INVENTORY,
            "run this test with RUSTEL_WRITE_INVENTORY=1 to write the asset again"
        );
    }
}
