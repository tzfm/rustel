/*
ops.rs - the combinator surface shared by `Pattern` and `PurePattern`
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! One trait, two implementations, and the reason `native_combinator!` works.
//!
//! `native_combinator!` instantiates a single combinator body **twice**: once
//! with the operand typed `PurePattern`, once with it typed `Pattern`. For that
//! to compile, every operation a body uses must exist on both types with the
//! same name and a compatible signature. A constructor (`pure`, `stack`,
//! `fastcat`) is harder to share, because its return type differs between the
//! two views.
//!
//! `PatOps` gives both views one surface:
//!
//! * associated constructors (`pat_pure`, `pat_stack`, …) return `Self`, so a
//!   body like `pat.squeeze_bind(|v| Self::pat_pure(v.clone()).fast(n))` type-checks
//!   under either instantiation;
//! * the bind family takes `Fn(&Value) -> Self`, which is exactly the
//!   purity proof - under the `PurePattern` instantiation the closure *cannot*
//!   return a JS-backed pattern, because it cannot construct a `PurePattern`
//!   around one.
//!
//! Every `PurePattern` implementation goes through `assert_pure`, so if a
//! purity rule inside `rustel-core` were ever broken the panic fires here
//! rather than a false-pure pattern escaping to the tight-lookahead path.

use crate::purity::PurePattern;
use crate::{Combine, Hap, Pattern, Value};
use rustel_fraction::Fraction;

/// The purity-parametric combinator surface.
///
/// Implemented by `Pattern` (may contain JavaScript) and `PurePattern`
/// (provably may not). A native combinator body written against this trait is
/// valid for both, which is what makes one body two typed views.
pub trait PatOps: Clone + Sized + Send + Sync + 'static {
    // -- constructors ------------------------------------------------------
    fn pat_pure(value: Value) -> Self;
    fn pat_pulse(rate: Fraction) -> Self {
        Self::pat_pure(Value::Bool(true)).fast(rate)
    }
    fn pat_silence() -> Self;
    /// A value as a pattern: a pattern value as itself, any other value as
    /// one event per cycle, as a method argument reads it.
    fn pat_reify(value: Value) -> Self;
    fn pat_query_error(message: std::sync::Arc<str>) -> Self;
    fn pat_query_limit(limit: crate::QueryLimit) -> Self;
    fn pat_stack(pats: Vec<Self>) -> Self;
    fn pat_stack_opt(pats: &mut [Option<Self>]) -> Self {
        Self::pat_stack(pats.iter_mut().filter_map(Option::take).collect())
    }
    fn pat_off(&self, time: Fraction, f: Option<&crate::value::FunctionRef>) -> Self {
        let mut pair = [
            Some(self.clone()),
            Some(crate::combinators::call_owned(self.late(time), f)),
        ];
        Self::pat_stack_opt(&mut pair)
    }
    fn pat_slowcat(pats: Vec<Self>) -> Self;
    fn pat_slowcat_prime(pats: Vec<Self>) -> Self;
    fn pat_fastcat(pats: Vec<Self>) -> Self;
    fn pat_iter(&self, times: Fraction, parts: u64, back: bool) -> Self;
    fn pat_segment(&self, rate: Fraction) -> Self;
    fn pat_randrun(n: usize) -> Self;
    fn pat_irand_segment(n: usize) -> Self;

    // -- metadata ----------------------------------------------------------
    /// `_steps`.
    fn pat_steps(&self) -> Option<Fraction>;
    /// `setSteps`.
    fn set_steps(&self, steps: Option<Fraction>) -> Self;

    // -- time --------------------------------------------------------------
    fn fast(&self, factor: Fraction) -> Self;
    fn fast_owned(self, factor: Fraction) -> Self
    where
        Self: Sized,
    {
        self.fast(factor)
    }
    /// The speed change itself, with no zero check or step update. Only
    /// [`crate::combinators::checked_fast`] calls it.
    #[doc(hidden)]
    fn fast_node(&self, factor: Fraction, operation: &'static str) -> Self;
    fn slow(&self, factor: Fraction) -> Self;
    fn slow_owned(self, factor: Fraction) -> Self
    where
        Self: Sized,
    {
        self.slow(factor)
    }
    fn early(&self, t: Fraction) -> Self;
    fn late(&self, t: Fraction) -> Self;
    fn fast_gap(&self, factor: Fraction) -> Self;
    fn compress(&self, b: Fraction, e: Fraction) -> Self;
    fn focus(&self, b: Fraction, e: Fraction) -> Self;
    fn repeat_cycles(&self, count: Fraction) -> Self;
    fn loop_at(&self, factor: Fraction) -> Self;
    fn cpm(&self, cpm: Fraction) -> Self;
    fn split_queries(&self) -> Self;
    /// `isobite`: the onsets of each cycle, valued by their position.
    fn cycle_onset_indices(&self) -> Self;
    /// `isobite`: one hap per cycle, valued by its onset count.
    fn cycle_onset_count(&self) -> Self;
    fn with_query_time(&self, f: impl Fn(Fraction) -> Fraction + Send + Sync + 'static) -> Self;
    fn with_hap_time(&self, f: impl Fn(Fraction) -> Fraction + Send + Sync + 'static) -> Self;
    fn with_query_span(
        &self,
        f: impl Fn(&crate::TimeSpan) -> crate::TimeSpan + Send + Sync + 'static,
    ) -> Self;
    fn with_hap_span(
        &self,
        f: impl Fn(&crate::TimeSpan) -> crate::TimeSpan + Send + Sync + 'static,
    ) -> Self;
    fn rev(&self) -> Self;
    fn revv(&self) -> Self;
    fn zoom(&self, s: Fraction, e: Fraction) -> Self;

    // -- values ------------------------------------------------------------
    fn fmap(&self, f: impl Fn(&Value) -> Value + Send + Sync + 'static) -> Self;
    fn map_control(&self, spec: &crate::controls::ControlSpec, unnamed_only: bool) -> Self;
    /// This pattern with the control of `spec` set to the constant `value`,
    /// where the `set` of that control folds into this pattern with no
    /// pattern between. `Err` gives the pattern back as it was. See
    /// [`crate::Pattern::set_constant_control`].
    fn set_constant_control(
        self,
        spec: &crate::controls::ControlSpec,
        value: &Self,
    ) -> Result<Self, Self>;
    fn filter_values(&self, predicate: impl Fn(&Value) -> bool + Send + Sync + 'static) -> Self;
    /// [`Self::filter_values`] with an already-built predicate, for a
    /// combinator that interned one by what it reads.
    fn filter_values_with(&self, predicate: crate::ValuePredicate) -> Self;
    fn filter_haps(&self, predicate: impl Fn(&Hap) -> bool + Send + Sync + 'static) -> Self;
    fn filter_haps_function(&self, function: Option<&crate::value::FunctionRef>) -> Self;
    fn filter_when_function(&self, function: Option<&crate::value::FunctionRef>) -> Self;
    /// Native `withHaps` with per-hap drop (tonal `scale`'s shape).
    fn map_haps_native(&self, f: impl Fn(&Hap) -> Option<Hap> + Send + Sync + 'static) -> Self;
    /// [`Self::map_haps_native`] for a body that captures nothing: one
    /// closure object per body for the whole process.
    fn map_haps_native_static(&self, body: fn(&Hap) -> Option<Hap>) -> Self;
    /// Internal pitch-only rewrite: named gain, cutoff and resonance controls must not be transformed.
    #[doc(hidden)]
    fn map_pitch_haps_native(
        &self,
        f: impl Fn(&Hap) -> Option<Hap> + Send + Sync + 'static,
    ) -> Self {
        self.map_haps_native(f)
    }
    /// Internal pitch-only rewrite interned by the name it reads: one
    /// closure object per name for the whole process.
    #[doc(hidden)]
    ///
    /// `make` gives the rewrite of a hap, and the note that the rewrite
    /// makes of a note or a step that a hap holds alone.
    fn map_pitch_haps_native_interned<F, G>(
        &self,
        key: &str,
        make: impl FnOnce() -> (F, G, Option<std::sync::Arc<str>>),
    ) -> Self
    where
        F: Fn(&Hap) -> Option<Hap> + Send + Sync + 'static,
        G: Fn(&crate::Value) -> Option<crate::Value> + Send + Sync + 'static,
    {
        let _ = key;
        self.map_pitch_haps_native(make().0)
    }
    /// Owned variant of [`Self::map_pitch_haps_native_interned`] that can
    /// mutate uniquely-owned pattern nodes in place.
    fn map_pitch_haps_native_interned_owned<F, G>(
        self,
        key: &str,
        make: impl FnOnce() -> (F, G, Option<std::sync::Arc<str>>),
    ) -> Self
    where
        F: Fn(&Hap) -> Option<Hap> + Send + Sync + 'static,
        G: Fn(&crate::Value) -> Option<crate::Value> + Send + Sync + 'static,
    {
        self.map_pitch_haps_native_interned(key, make)
    }
    fn fit(&self) -> Self;
    /// One hap → N haps sharing its span (`voicing()`'s shape).
    fn expand_haps_native(&self, f: impl Fn(&Hap) -> Vec<Hap> + Send + Sync + 'static) -> Self;
    /// Internal voicing expansion, preserving unchanged named audio controls.
    #[doc(hidden)]
    fn expand_pitch_haps_native(
        &self,
        f: impl Fn(&Hap) -> Vec<Hap> + Send + Sync + 'static,
    ) -> Self {
        self.expand_haps_native(f)
    }
    /// Internal voicing expansion for a body that captures nothing: one
    /// closure object per body for the whole process, writing directly onto `out`.
    #[doc(hidden)]
    fn expand_pitch_haps_native_static(&self, body: fn(&Hap, &mut Vec<Hap>)) -> Self {
        self.expand_pitch_haps_native(move |hap| {
            let mut out = Vec::new();
            body(hap, &mut out);
            out
        })
    }
    /// `tag(name)` - mark haps for a later `hasTag` filter.
    fn tag(&self, name: std::sync::Arc<str>) -> Self;
    /// `seed(n)` - constant-form withSeed.
    fn with_rand_seed(&self, seed: f64) -> Self;
    /// Declare that this pattern's answer may change between identical
    /// queries - see [`crate::purity::Purity::volatile`]. What a body that
    /// reads mutable host state at query time calls on its result.
    fn mark_volatile(&self) -> Self;
    /// Select between `self` and `transformed` at query time based on held keys.
    fn pat_when_key(&self, chord: Vec<String>, transformed: Self) -> Self;
    /// Declare that this pattern reads the default voicing dictionary - see
    /// [`crate::purity::Purity::host_voicings`].
    fn mark_host_voicings(&self) -> Self;
    fn discrete_only(&self) -> Self;
    fn onsets_only(&self) -> Self;
    fn remove_undefineds(&self) -> Self;
    fn degrade_by_seeded(&self, amount: f64, seed: u32) -> Self;
    #[doc(hidden)]
    fn degrade_by_rand(&self, amount: f64, inverted: bool) -> Self;

    // -- application -------------------------------------------------------
    fn app_left_with(
        &self,
        other: Self,
        combine: impl Fn(&Value, &Value) -> Value + Send + Sync + 'static,
    ) -> Self;
    fn app_left_with_lookup(
        &self,
        other: Self,
        combine: impl Fn(&Value, &Value) -> Value + Send + Sync + 'static,
        lookup_flow: crate::LookupFlow,
    ) -> Self;
    fn app_right_with(
        &self,
        other: Self,
        combine: impl Fn(&Value, &Value) -> Value + Send + Sync + 'static,
    ) -> Self;
    fn app_right_with_lookup(
        &self,
        other: Self,
        combine: impl Fn(&Value, &Value) -> Value + Send + Sync + 'static,
        lookup_flow: crate::LookupFlow,
    ) -> Self;
    fn app_both_with(
        &self,
        other: Self,
        combine: impl Fn(&Value, &Value) -> Value + Send + Sync + 'static,
    ) -> Self;
    fn app_both_with_lookup(
        &self,
        other: Self,
        combine: impl Fn(&Value, &Value) -> Value + Send + Sync + 'static,
        lookup_flow: crate::LookupFlow,
    ) -> Self;
    /// `app_*_with_lookup` with an already-built combine, for a combinator
    /// that interned one by what it reads. See [`crate::interned_closure`].
    fn app_left_interned(
        &self,
        other: Self,
        combine: crate::CombineFn,
        lookup_flow: crate::LookupFlow,
    ) -> Self;
    /// [`Self::app_left_interned`] at `appRight` alignment.
    fn app_right_interned(
        &self,
        other: Self,
        combine: crate::CombineFn,
        lookup_flow: crate::LookupFlow,
    ) -> Self;
    /// [`Self::app_left_interned`] at `appBoth` alignment.
    fn app_both_interned(
        &self,
        other: Self,
        combine: crate::CombineFn,
        lookup_flow: crate::LookupFlow,
    ) -> Self;
    /// This pattern with each of `numbers` composed `in` in turn, as
    /// [`crate::compose::compose`] composes a `pure` of each, in one node
    /// with no pattern of a number. `None` when the pattern takes no run of
    /// numbers so: the caller then composes each.
    fn met_numbers(&self, numbers: &[(crate::compose::ComposeOp, f64)]) -> Option<Self>;
    /// This pattern with each step `count` times in its time, in one
    /// sequence. `None` when the pattern is no sequence of whole steps of
    /// data: the caller then joins a pattern for each hap.
    fn plied(&self, count: usize) -> Option<Self>;
    /// `app_*_with_lookup` of [`crate::compose::compose_op`] for `op`.
    fn app_left_composed(
        &self,
        other: Self,
        op: crate::compose::ComposeOp,
        lookup_flow: crate::LookupFlow,
    ) -> Self;
    fn app_right_composed(
        &self,
        other: Self,
        op: crate::compose::ComposeOp,
        lookup_flow: crate::LookupFlow,
    ) -> Self;
    fn app_both_composed(
        &self,
        other: Self,
        op: crate::compose::ComposeOp,
        lookup_flow: crate::LookupFlow,
    ) -> Self;

    // -- joins -------------------------------------------------------------
    fn inner_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self;
    fn outer_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self;
    fn mix_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self;
    fn squeeze_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self;
    fn reset_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self;
    fn restart_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self;
    fn poly_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self;

    /// Apply a transformer carried as a [`Value`] - `every(4, rev)`.
    ///
    /// Under the `PurePattern` instantiation this REQUIRES a native function.
    /// A JS function reaching it is a classification bug, not a user error, and
    /// panics rather than silently producing a false-pure pattern; see
    /// `Registration::function_argument`, which keeps it unreachable.
    fn apply_fn(&self, f: &crate::value::FunctionRef) -> Self;

    /// Owned variant of [`Self::apply_fn`], moving `self` into `f` without
    /// bumping reference counts so `Arc::get_mut` fast paths remain available.
    fn apply_fn_owned(self, f: &crate::value::FunctionRef) -> Self {
        self.apply_fn(f)
    }

    /// Apply one indexed transformer to a complete `echoWith` batch.
    ///
    /// The associated form makes the two-phase JavaScript boundary explicit:
    /// the host receives every delayed pattern before `stack` consumes any
    /// callback result.
    fn apply_fn_indexed_batch(
        patterns: Vec<(Self, i64)>,
        f: &crate::value::FunctionRef,
    ) -> Vec<Self>;

    /// Query with the `sortHapsByPart` ordering the snapshots use.
    fn pat_query_arc(&self, begin: Fraction, end: Fraction) -> Vec<Hap>;

    // -- purity view -------------------------------------------------------
    //
    // A generic body that reaches a bind gets an IMPURE result under the
    // `Pattern` instantiation, because `Pattern`'s bind must use the opaque
    // dynamic constructor. These two let such a body re-enter the pure
    // instantiation when its operands actually are pure, so `compose` and
    // friends do not classify every ordinary pattern impure.

    /// The pure view of this pattern, if it has one.
    fn as_pure_view(&self) -> Option<PurePattern>;
    /// Re-wrap a pure result in this view. Widening is always sound.
    fn from_pure_view(pure: PurePattern) -> Self;
}

impl PatOps for Pattern {
    fn pat_pure(value: Value) -> Self {
        crate::pure(value)
    }
    fn pat_reify(value: Value) -> Self {
        match value {
            Value::Pattern(pattern) => pattern.pattern().clone(),
            value => crate::pure(value),
        }
    }
    fn pat_pulse(rate: Fraction) -> Self {
        if rate.denom() == 1
            && !crate::sequence::builds_each_node()
            && let Some(slot) = match rate.numer() {
                1 => Some(0),
                2 => Some(1),
                4 => Some(2),
                8 => Some(3),
                16 => Some(4),
                32 => Some(5),
                64 => Some(6),
                _ => None,
            }
        {
            static PULSES: [std::sync::OnceLock<Pattern>; 7] =
                [const { std::sync::OnceLock::new() }; 7];
            return PULSES[slot]
                .get_or_init(|| crate::pure(Value::Bool(true)).fast(rate))
                .clone();
        }
        crate::pure(Value::Bool(true)).fast(rate)
    }
    fn pat_silence() -> Self {
        crate::silence()
    }
    fn pat_query_error(message: std::sync::Arc<str>) -> Self {
        crate::query_error_pattern(message)
    }
    fn pat_query_limit(limit: crate::QueryLimit) -> Self {
        crate::query_limit_pattern(limit)
    }
    fn pat_stack(pats: Vec<Self>) -> Self {
        crate::stack(pats)
    }
    fn pat_stack_opt(pats: &mut [Option<Self>]) -> Self {
        crate::stack_slice(pats)
    }
    fn pat_off(&self, time: Fraction, f: Option<&crate::value::FunctionRef>) -> Self {
        if let Some(folded) = crate::sequence::off_shifted(self, time, f) {
            return folded;
        }
        let mut pair = [
            Some(self.clone()),
            Some(crate::combinators::call_owned(self.late(time), f)),
        ];
        Self::pat_stack_opt(&mut pair)
    }
    fn pat_slowcat(pats: Vec<Self>) -> Self {
        crate::slowcat(pats)
    }
    fn pat_slowcat_prime(pats: Vec<Self>) -> Self {
        crate::slowcat_prime(pats)
    }
    fn pat_fastcat(pats: Vec<Self>) -> Self {
        crate::fastcat(pats)
    }
    fn pat_iter(&self, times: Fraction, parts: u64, back: bool) -> Self {
        Pattern::pat_iter(self, times, parts, back)
    }
    fn pat_segment(&self, rate: Fraction) -> Self {
        Pattern::pat_segment(self, rate)
    }
    fn pat_randrun(n: usize) -> Self {
        crate::signal::randrun(n)
    }
    fn pat_irand_segment(n: usize) -> Self {
        crate::combinators::segment(
            &crate::signal::irand_value(Value::F64(n as f64)),
            Fraction::from(n as i64),
        )
    }

    fn pat_steps(&self) -> Option<Fraction> {
        self.steps()
    }
    fn set_steps(&self, steps: Option<Fraction>) -> Self {
        self.clone().with_steps(steps)
    }

    fn fast(&self, factor: Fraction) -> Self {
        Pattern::fast(self, factor)
    }
    fn fast_owned(self, factor: Fraction) -> Self {
        Pattern::fast_owned(self, factor)
    }
    fn fast_node(&self, factor: Fraction, operation: &'static str) -> Self {
        Pattern::fast_node(self, factor, operation)
    }
    fn slow(&self, factor: Fraction) -> Self {
        Pattern::slow(self, factor)
    }
    fn slow_owned(self, factor: Fraction) -> Self {
        Pattern::slow_owned(self, factor)
    }
    fn early(&self, t: Fraction) -> Self {
        Pattern::early(self, t)
    }
    fn late(&self, t: Fraction) -> Self {
        Pattern::late(self, t)
    }
    fn fast_gap(&self, factor: Fraction) -> Self {
        Pattern::fast_gap(self, factor)
    }
    fn compress(&self, b: Fraction, e: Fraction) -> Self {
        Pattern::compress(self, b, e)
    }
    fn focus(&self, b: Fraction, e: Fraction) -> Self {
        Pattern::focus(self, b, e)
    }
    fn repeat_cycles(&self, count: Fraction) -> Self {
        Pattern::repeat_cycles(self, count)
    }
    fn loop_at(&self, factor: Fraction) -> Self {
        Pattern::loop_at(self, factor)
    }
    fn cpm(&self, cpm: Fraction) -> Self {
        Pattern::cpm(self, cpm)
    }
    fn split_queries(&self) -> Self {
        Pattern::split_queries(self)
    }
    fn cycle_onset_indices(&self) -> Self {
        Pattern::cycle_onset_indices(self)
    }
    fn cycle_onset_count(&self) -> Self {
        Pattern::cycle_onset_count(self)
    }
    fn with_query_time(&self, f: impl Fn(Fraction) -> Fraction + Send + Sync + 'static) -> Self {
        Pattern::with_query_time(self, f)
    }
    fn with_hap_time(&self, f: impl Fn(Fraction) -> Fraction + Send + Sync + 'static) -> Self {
        Pattern::with_hap_time(self, f)
    }
    fn with_query_span(
        &self,
        f: impl Fn(&crate::TimeSpan) -> crate::TimeSpan + Send + Sync + 'static,
    ) -> Self {
        Pattern::with_query_span(self, f)
    }
    fn with_hap_span(
        &self,
        f: impl Fn(&crate::TimeSpan) -> crate::TimeSpan + Send + Sync + 'static,
    ) -> Self {
        Pattern::with_hap_span(self, f)
    }
    fn rev(&self) -> Self {
        Pattern::rev(self)
    }
    fn revv(&self) -> Self {
        Pattern::revv(self)
    }
    fn zoom(&self, s: Fraction, e: Fraction) -> Self {
        Pattern::zoom(self, s, e)
    }

    fn fmap(&self, f: impl Fn(&Value) -> Value + Send + Sync + 'static) -> Self {
        Pattern::fmap(self, f)
    }
    fn filter_values(&self, predicate: impl Fn(&Value) -> bool + Send + Sync + 'static) -> Self {
        Pattern::filter_values(self, predicate)
    }
    /// [`Self::filter_values`] with an already-built predicate, for a
    /// combinator that interned one by what it reads.
    fn filter_values_with(&self, predicate: crate::ValuePredicate) -> Self {
        Pattern::filter_values_with(self, predicate)
    }
    fn filter_haps(&self, predicate: impl Fn(&Hap) -> bool + Send + Sync + 'static) -> Self {
        Pattern::filter_haps(self, predicate)
    }
    fn filter_haps_function(&self, function: Option<&crate::value::FunctionRef>) -> Self {
        match function.and_then(crate::value::FunctionRef::callback_id) {
            Some(id) => self.filter_haps_js(id),
            None => crate::query_error_pattern("filter predicate is not a function"),
        }
    }
    fn filter_when_function(&self, function: Option<&crate::value::FunctionRef>) -> Self {
        match function.and_then(crate::value::FunctionRef::callback_id) {
            Some(id) => self.filter_when_js(id),
            None => crate::query_error_pattern("filterWhen predicate is not a function"),
        }
    }
    fn map_haps_native(&self, f: impl Fn(&Hap) -> Option<Hap> + Send + Sync + 'static) -> Self {
        Pattern::map_haps_native(self, f)
    }
    fn map_haps_native_static(&self, body: fn(&Hap) -> Option<Hap>) -> Self {
        Pattern::map_haps_native_static(self, body)
    }
    fn map_pitch_haps_native(
        &self,
        f: impl Fn(&Hap) -> Option<Hap> + Send + Sync + 'static,
    ) -> Self {
        Pattern::map_pitch_haps_native(self, f)
    }
    fn map_pitch_haps_native_interned<F, G>(
        &self,
        key: &str,
        make: impl FnOnce() -> (F, G, Option<std::sync::Arc<str>>),
    ) -> Self
    where
        F: Fn(&Hap) -> Option<Hap> + Send + Sync + 'static,
        G: Fn(&crate::Value) -> Option<crate::Value> + Send + Sync + 'static,
    {
        Pattern::map_pitch_haps_native_interned(self, key, make)
    }
    fn map_pitch_haps_native_interned_owned<F, G>(
        self,
        key: &str,
        make: impl FnOnce() -> (F, G, Option<std::sync::Arc<str>>),
    ) -> Self
    where
        F: Fn(&Hap) -> Option<Hap> + Send + Sync + 'static,
        G: Fn(&crate::Value) -> Option<crate::Value> + Send + Sync + 'static,
    {
        Pattern::map_pitch_haps_native_interned_owned(self, key, make)
    }
    fn expand_pitch_haps_native(
        &self,
        f: impl Fn(&Hap) -> Vec<Hap> + Send + Sync + 'static,
    ) -> Self {
        Pattern::expand_pitch_haps_native(self, f)
    }
    fn expand_pitch_haps_native_static(&self, body: fn(&Hap, &mut Vec<Hap>)) -> Self {
        Pattern::expand_pitch_haps_native_static(self, body)
    }
    fn map_control(&self, spec: &crate::controls::ControlSpec, unnamed_only: bool) -> Self {
        Pattern::map_control(self, spec, unnamed_only)
    }
    fn set_constant_control(
        self,
        spec: &crate::controls::ControlSpec,
        value: &Self,
    ) -> Result<Self, Self> {
        Pattern::set_constant_control(self, spec, value)
    }
    fn fit(&self) -> Self {
        Pattern::fit(self)
    }
    fn expand_haps_native(&self, f: impl Fn(&Hap) -> Vec<Hap> + Send + Sync + 'static) -> Self {
        Pattern::expand_haps_native(self, f)
    }
    fn tag(&self, name: std::sync::Arc<str>) -> Self {
        Pattern::tag(self, name)
    }
    fn with_rand_seed(&self, seed: f64) -> Self {
        Pattern::with_rand_seed(self, seed)
    }
    fn mark_volatile(&self) -> Self {
        Pattern::mark_volatile(self)
    }
    fn pat_when_key(&self, chord: Vec<String>, transformed: Self) -> Self {
        Pattern::when_key_chord(self, chord, transformed)
    }
    fn mark_host_voicings(&self) -> Self {
        Pattern::mark_host_voicings(self)
    }
    fn discrete_only(&self) -> Self {
        Pattern::discrete_only(self)
    }
    fn onsets_only(&self) -> Self {
        Pattern::onsets_only(self)
    }
    fn remove_undefineds(&self) -> Self {
        Pattern::remove_undefineds(self)
    }
    fn degrade_by_seeded(&self, amount: f64, seed: u32) -> Self {
        Pattern::degrade_by_seeded(self, amount, seed)
    }

    fn degrade_by_rand(&self, amount: f64, inverted: bool) -> Self {
        Pattern::degrade_by_rand(self, amount, inverted)
    }

    fn app_left_with(
        &self,
        other: Self,
        combine: impl Fn(&Value, &Value) -> Value + Send + Sync + 'static,
    ) -> Self {
        Pattern::app_left_with(self, other, combine)
    }
    fn app_left_with_lookup(
        &self,
        other: Self,
        combine: impl Fn(&Value, &Value) -> Value + Send + Sync + 'static,
        lookup_flow: crate::LookupFlow,
    ) -> Self {
        Pattern::app_left_with_lookup(self, other, combine, lookup_flow)
    }
    fn app_right_with(
        &self,
        other: Self,
        combine: impl Fn(&Value, &Value) -> Value + Send + Sync + 'static,
    ) -> Self {
        Pattern::app_right_with(self, other, combine)
    }
    fn app_right_with_lookup(
        &self,
        other: Self,
        combine: impl Fn(&Value, &Value) -> Value + Send + Sync + 'static,
        lookup_flow: crate::LookupFlow,
    ) -> Self {
        Pattern::app_right_with_lookup(self, other, combine, lookup_flow)
    }
    fn app_both_with(
        &self,
        other: Self,
        combine: impl Fn(&Value, &Value) -> Value + Send + Sync + 'static,
    ) -> Self {
        Pattern::app_both_with(self, other, combine)
    }
    fn app_both_with_lookup(
        &self,
        other: Self,
        combine: impl Fn(&Value, &Value) -> Value + Send + Sync + 'static,
        lookup_flow: crate::LookupFlow,
    ) -> Self {
        Pattern::app_both_with_lookup(self, other, combine, lookup_flow)
    }
    fn app_left_interned(
        &self,
        other: Self,
        combine: crate::CombineFn,
        lookup_flow: crate::LookupFlow,
    ) -> Self {
        Pattern::app_left_by(self, other, Combine::with(combine), lookup_flow)
    }
    fn app_right_interned(
        &self,
        other: Self,
        combine: crate::CombineFn,
        lookup_flow: crate::LookupFlow,
    ) -> Self {
        Pattern::app_right_by(self, other, Combine::with(combine), lookup_flow)
    }
    fn app_both_interned(
        &self,
        other: Self,
        combine: crate::CombineFn,
        lookup_flow: crate::LookupFlow,
    ) -> Self {
        Pattern::app_both_by(self, other, Combine::with(combine), lookup_flow)
    }
    fn met_numbers(&self, numbers: &[(crate::compose::ComposeOp, f64)]) -> Option<Self> {
        Pattern::met_numbers(self, numbers)
    }
    fn plied(&self, count: usize) -> Option<Self> {
        crate::sequence::plied(self, count)
    }
    fn app_left_composed(
        &self,
        other: Self,
        op: crate::compose::ComposeOp,
        lookup_flow: crate::LookupFlow,
    ) -> Self {
        Pattern::app_left_composed(self, other, op, lookup_flow)
    }
    fn app_right_composed(
        &self,
        other: Self,
        op: crate::compose::ComposeOp,
        lookup_flow: crate::LookupFlow,
    ) -> Self {
        Pattern::app_right_composed(self, other, op, lookup_flow)
    }
    fn app_both_composed(
        &self,
        other: Self,
        op: crate::compose::ComposeOp,
        lookup_flow: crate::LookupFlow,
    ) -> Self {
        Pattern::app_both_composed(self, other, op, lookup_flow)
    }

    fn inner_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self {
        self.fmap_to_pattern(f).inner_join()
    }
    fn outer_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self {
        // `outerBind` carries `_steps` through, `innerBind` does not.
        self.fmap_to_pattern(f).outer_join().with_steps_of(self)
    }
    fn mix_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self {
        self.fmap_to_pattern(f).mix_join()
    }
    fn squeeze_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self {
        self.fmap_to_pattern(f).squeeze_join()
    }
    fn reset_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self {
        self.fmap_to_pattern(f).reset_join()
    }
    fn restart_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self {
        self.fmap_to_pattern(f).restart_join()
    }
    fn poly_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self {
        self.fmap_to_pattern(f).poly_join()
    }

    fn apply_fn(&self, f: &crate::value::FunctionRef) -> Self {
        f.apply(self.clone())
    }

    fn apply_fn_owned(self, f: &crate::value::FunctionRef) -> Self {
        f.apply(self)
    }

    fn apply_fn_indexed_batch(
        patterns: Vec<(Self, i64)>,
        f: &crate::value::FunctionRef,
    ) -> Vec<Self> {
        f.apply_indexed_batch(patterns)
    }

    fn pat_query_arc(&self, begin: Fraction, end: Fraction) -> Vec<Hap> {
        self.query_arc_sorted(begin, end)
    }

    fn as_pure_view(&self) -> Option<PurePattern> {
        self.as_pure_pattern()
    }
    fn from_pure_view(pure: PurePattern) -> Self {
        pure.pattern().clone()
    }
}

/// Every method funnels through `assert_pure`, so the classification claim is
/// re-checked at each step rather than assumed once.
impl PatOps for PurePattern {
    fn pat_pure(value: Value) -> Self {
        PurePattern::assert_pure(crate::pure(value))
    }
    fn pat_reify(value: Value) -> Self {
        // An argument holding a pattern keeps a call off the pure view, so
        // only a pure pattern can arrive here.
        match value {
            Value::Pattern(pattern) if pattern.pattern().is_pure() => {
                PurePattern::assert_pure(pattern.pattern().clone())
            }
            Value::Pattern(_) => {
                Self::pat_query_error("a pattern with callbacks reached a pure pattern".into())
            }
            value => Self::pat_pure(value),
        }
    }
    fn pat_silence() -> Self {
        PurePattern::assert_pure(crate::silence())
    }
    fn pat_query_error(message: std::sync::Arc<str>) -> Self {
        PurePattern::assert_pure(crate::query_error_pattern(message))
    }
    fn pat_query_limit(limit: crate::QueryLimit) -> Self {
        PurePattern::assert_pure(crate::query_limit_pattern(limit))
    }
    fn pat_stack(pats: Vec<Self>) -> Self {
        PurePattern::assert_pure(crate::stack(
            pats.into_iter().map(|p| p.pattern().clone()).collect(),
        ))
    }
    fn pat_stack_opt(pats: &mut [Option<Self>]) -> Self {
        if pats.len() <= 8 {
            let mut inner: [Option<Pattern>; 8] = [const { None }; 8];
            for (slot, pat) in inner.iter_mut().zip(pats.iter_mut()) {
                *slot = pat.take().map(|p| p.0);
            }
            return PurePattern::assert_pure(crate::stack_slice(&mut inner[..pats.len()]));
        }
        PurePattern::assert_pure(crate::stack(
            pats.iter_mut()
                .filter_map(Option::take)
                .map(|p| p.0)
                .collect(),
        ))
    }
    fn pat_off(&self, time: Fraction, f: Option<&crate::value::FunctionRef>) -> Self {
        if let Some(folded) = crate::sequence::off_shifted(&self.0, time, f) {
            return PurePattern::assert_pure(folded);
        }
        let mut pair = [
            Some(self.clone()),
            Some(crate::combinators::call_owned(self.late(time), f)),
        ];
        Self::pat_stack_opt(&mut pair)
    }
    fn pat_slowcat(pats: Vec<Self>) -> Self {
        PurePattern::assert_pure(crate::slowcat(
            pats.into_iter().map(|p| p.pattern().clone()).collect(),
        ))
    }
    fn pat_slowcat_prime(pats: Vec<Self>) -> Self {
        PurePattern::assert_pure(crate::slowcat_prime(
            pats.into_iter().map(|p| p.pattern().clone()).collect(),
        ))
    }
    fn pat_fastcat(pats: Vec<Self>) -> Self {
        PurePattern::assert_pure(crate::fastcat(
            pats.into_iter().map(|p| p.pattern().clone()).collect(),
        ))
    }
    fn pat_iter(&self, times: Fraction, parts: u64, back: bool) -> Self {
        PurePattern::assert_pure(self.pattern().pat_iter(times, parts, back))
    }
    fn pat_segment(&self, rate: Fraction) -> Self {
        PurePattern::assert_pure(self.pattern().pat_segment(rate))
    }
    fn pat_randrun(n: usize) -> Self {
        PurePattern::assert_pure(crate::signal::randrun(n))
    }
    fn pat_irand_segment(n: usize) -> Self {
        PurePattern::assert_pure(crate::combinators::segment(
            &crate::signal::irand_value(Value::F64(n as f64)),
            Fraction::from(n as i64),
        ))
    }

    fn pat_steps(&self) -> Option<Fraction> {
        self.pattern().steps()
    }
    fn set_steps(&self, steps: Option<Fraction>) -> Self {
        PurePattern::with_steps(self, steps)
    }

    fn fast(&self, factor: Fraction) -> Self {
        PurePattern::fast(self, factor)
    }
    fn fast_owned(self, factor: Fraction) -> Self {
        PurePattern::assert_pure(self.0.fast_owned(factor))
    }
    fn fast_node(&self, factor: Fraction, operation: &'static str) -> Self {
        PurePattern::assert_pure(self.pattern().fast_node(factor, operation))
    }
    fn slow(&self, factor: Fraction) -> Self {
        PurePattern::slow(self, factor)
    }
    fn slow_owned(self, factor: Fraction) -> Self {
        PurePattern::assert_pure(self.0.slow_owned(factor))
    }
    fn early(&self, t: Fraction) -> Self {
        PurePattern::early(self, t)
    }
    fn late(&self, t: Fraction) -> Self {
        PurePattern::late(self, t)
    }
    fn fast_gap(&self, factor: Fraction) -> Self {
        PurePattern::fast_gap(self, factor)
    }
    fn compress(&self, b: Fraction, e: Fraction) -> Self {
        PurePattern::compress(self, b, e)
    }
    fn focus(&self, b: Fraction, e: Fraction) -> Self {
        PurePattern::assert_pure(self.pattern().focus(b, e))
    }
    fn repeat_cycles(&self, count: Fraction) -> Self {
        PurePattern::repeat_cycles(self, count)
    }
    fn loop_at(&self, factor: Fraction) -> Self {
        PurePattern::assert_pure(self.pattern().loop_at(factor))
    }
    fn cpm(&self, cpm: Fraction) -> Self {
        PurePattern::assert_pure(self.pattern().cpm(cpm))
    }
    fn split_queries(&self) -> Self {
        PurePattern::split_queries(self)
    }
    fn cycle_onset_indices(&self) -> Self {
        PurePattern::assert_pure(self.pattern().cycle_onset_indices())
    }
    fn cycle_onset_count(&self) -> Self {
        PurePattern::assert_pure(self.pattern().cycle_onset_count())
    }
    fn with_query_time(&self, f: impl Fn(Fraction) -> Fraction + Send + Sync + 'static) -> Self {
        PurePattern::assert_pure(self.pattern().with_query_time(f))
    }
    fn with_hap_time(&self, f: impl Fn(Fraction) -> Fraction + Send + Sync + 'static) -> Self {
        PurePattern::assert_pure(self.pattern().with_hap_time(f))
    }
    fn with_query_span(
        &self,
        f: impl Fn(&crate::TimeSpan) -> crate::TimeSpan + Send + Sync + 'static,
    ) -> Self {
        PurePattern::assert_pure(self.pattern().with_query_span(f))
    }
    fn with_hap_span(
        &self,
        f: impl Fn(&crate::TimeSpan) -> crate::TimeSpan + Send + Sync + 'static,
    ) -> Self {
        PurePattern::assert_pure(self.pattern().with_hap_span(f))
    }
    fn rev(&self) -> Self {
        PurePattern::assert_pure(self.pattern().rev())
    }
    fn revv(&self) -> Self {
        PurePattern::assert_pure(self.pattern().revv())
    }
    fn zoom(&self, s: Fraction, e: Fraction) -> Self {
        PurePattern::assert_pure(self.pattern().zoom(s, e))
    }

    fn fmap(&self, f: impl Fn(&Value) -> Value + Send + Sync + 'static) -> Self {
        PurePattern::fmap(self, f)
    }
    fn filter_values(&self, predicate: impl Fn(&Value) -> bool + Send + Sync + 'static) -> Self {
        PurePattern::assert_pure(self.pattern().filter_values(predicate))
    }
    fn filter_values_with(&self, predicate: crate::ValuePredicate) -> Self {
        PurePattern::assert_pure(self.pattern().filter_values_with(predicate))
    }
    fn filter_haps(&self, predicate: impl Fn(&Hap) -> bool + Send + Sync + 'static) -> Self {
        PurePattern::assert_pure(self.pattern().filter_haps(predicate))
    }
    fn filter_haps_function(&self, _function: Option<&crate::value::FunctionRef>) -> Self {
        PurePattern::assert_pure(crate::query_error_pattern(
            "filter predicate is not a function",
        ))
    }
    fn filter_when_function(&self, _function: Option<&crate::value::FunctionRef>) -> Self {
        PurePattern::assert_pure(crate::query_error_pattern(
            "filterWhen predicate is not a function",
        ))
    }
    fn map_haps_native(&self, f: impl Fn(&Hap) -> Option<Hap> + Send + Sync + 'static) -> Self {
        PurePattern::assert_pure(self.pattern().map_haps_native(f))
    }
    fn map_haps_native_static(&self, body: fn(&Hap) -> Option<Hap>) -> Self {
        PurePattern::assert_pure(self.pattern().map_haps_native_static(body))
    }
    fn map_pitch_haps_native(
        &self,
        f: impl Fn(&Hap) -> Option<Hap> + Send + Sync + 'static,
    ) -> Self {
        PurePattern::assert_pure(self.pattern().map_pitch_haps_native(f))
    }
    fn map_pitch_haps_native_interned<F, G>(
        &self,
        key: &str,
        make: impl FnOnce() -> (F, G, Option<std::sync::Arc<str>>),
    ) -> Self
    where
        F: Fn(&Hap) -> Option<Hap> + Send + Sync + 'static,
        G: Fn(&crate::Value) -> Option<crate::Value> + Send + Sync + 'static,
    {
        PurePattern::assert_pure(self.pattern().map_pitch_haps_native_interned(key, make))
    }
    fn map_pitch_haps_native_interned_owned<F, G>(
        self,
        key: &str,
        make: impl FnOnce() -> (F, G, Option<std::sync::Arc<str>>),
    ) -> Self
    where
        F: Fn(&Hap) -> Option<Hap> + Send + Sync + 'static,
        G: Fn(&crate::Value) -> Option<crate::Value> + Send + Sync + 'static,
    {
        PurePattern::assert_pure(self.0.map_pitch_haps_native_interned_owned(key, make))
    }
    fn expand_pitch_haps_native(
        &self,
        f: impl Fn(&Hap) -> Vec<Hap> + Send + Sync + 'static,
    ) -> Self {
        PurePattern::assert_pure(self.pattern().expand_pitch_haps_native(f))
    }
    fn expand_pitch_haps_native_static(&self, body: fn(&Hap, &mut Vec<Hap>)) -> Self {
        PurePattern::assert_pure(self.pattern().expand_pitch_haps_native_static(body))
    }
    fn map_control(&self, spec: &crate::controls::ControlSpec, unnamed_only: bool) -> Self {
        PurePattern::assert_pure(self.pattern().map_control(spec, unnamed_only))
    }
    fn set_constant_control(
        self,
        spec: &crate::controls::ControlSpec,
        value: &Self,
    ) -> Result<Self, Self> {
        // A set of a data value keeps a pure pattern pure, and a pattern
        // that comes back is the one that went in.
        self.0
            .set_constant_control(spec, value.pattern())
            .map(PurePattern::assert_pure)
            .map_err(PurePattern)
    }
    fn fit(&self) -> Self {
        PurePattern::assert_pure(self.pattern().fit())
    }
    fn expand_haps_native(&self, f: impl Fn(&Hap) -> Vec<Hap> + Send + Sync + 'static) -> Self {
        PurePattern::assert_pure(self.pattern().expand_haps_native(f))
    }
    fn tag(&self, name: std::sync::Arc<str>) -> Self {
        PurePattern::assert_pure(self.pattern().tag(name))
    }
    fn with_rand_seed(&self, seed: f64) -> Self {
        PurePattern::assert_pure(self.pattern().with_rand_seed(seed))
    }
    fn mark_volatile(&self) -> Self {
        PurePattern::assert_pure(self.pattern().mark_volatile())
    }
    fn pat_when_key(&self, chord: Vec<String>, transformed: Self) -> Self {
        PurePattern::assert_pure(
            self.pattern()
                .when_key_chord(chord, transformed.pattern().clone()),
        )
    }
    fn mark_host_voicings(&self) -> Self {
        PurePattern::assert_pure(self.pattern().mark_host_voicings())
    }
    fn discrete_only(&self) -> Self {
        PurePattern::assert_pure(self.pattern().discrete_only())
    }
    fn onsets_only(&self) -> Self {
        PurePattern::assert_pure(self.pattern().onsets_only())
    }
    fn remove_undefineds(&self) -> Self {
        PurePattern::assert_pure(self.pattern().remove_undefineds())
    }
    fn degrade_by_seeded(&self, amount: f64, seed: u32) -> Self {
        PurePattern::assert_pure(self.pattern().degrade_by_seeded(amount, seed))
    }

    fn degrade_by_rand(&self, amount: f64, inverted: bool) -> Self {
        PurePattern::assert_pure(self.pattern().degrade_by_rand(amount, inverted))
    }

    fn app_left_with(
        &self,
        other: Self,
        combine: impl Fn(&Value, &Value) -> Value + Send + Sync + 'static,
    ) -> Self {
        PurePattern::assert_pure(
            self.pattern()
                .app_left_with(other.pattern().clone(), combine),
        )
    }
    fn app_left_with_lookup(
        &self,
        other: Self,
        combine: impl Fn(&Value, &Value) -> Value + Send + Sync + 'static,
        lookup_flow: crate::LookupFlow,
    ) -> Self {
        PurePattern::assert_pure(self.pattern().app_left_with_lookup(
            other.pattern().clone(),
            combine,
            lookup_flow,
        ))
    }
    fn app_right_with(
        &self,
        other: Self,
        combine: impl Fn(&Value, &Value) -> Value + Send + Sync + 'static,
    ) -> Self {
        PurePattern::assert_pure(
            self.pattern()
                .app_right_with(other.pattern().clone(), combine),
        )
    }
    fn app_right_with_lookup(
        &self,
        other: Self,
        combine: impl Fn(&Value, &Value) -> Value + Send + Sync + 'static,
        lookup_flow: crate::LookupFlow,
    ) -> Self {
        PurePattern::assert_pure(self.pattern().app_right_with_lookup(
            other.pattern().clone(),
            combine,
            lookup_flow,
        ))
    }
    fn app_both_with(
        &self,
        other: Self,
        combine: impl Fn(&Value, &Value) -> Value + Send + Sync + 'static,
    ) -> Self {
        PurePattern::assert_pure(
            self.pattern()
                .app_both_with(other.pattern().clone(), combine),
        )
    }
    fn app_both_with_lookup(
        &self,
        other: Self,
        combine: impl Fn(&Value, &Value) -> Value + Send + Sync + 'static,
        lookup_flow: crate::LookupFlow,
    ) -> Self {
        PurePattern::assert_pure(self.pattern().app_both_with_lookup(
            other.pattern().clone(),
            combine,
            lookup_flow,
        ))
    }
    fn app_left_interned(
        &self,
        other: Self,
        combine: crate::CombineFn,
        lookup_flow: crate::LookupFlow,
    ) -> Self {
        PurePattern::assert_pure(self.pattern().app_left_by(
            other.pattern().clone(),
            Combine::with(combine),
            lookup_flow,
        ))
    }
    fn app_right_interned(
        &self,
        other: Self,
        combine: crate::CombineFn,
        lookup_flow: crate::LookupFlow,
    ) -> Self {
        PurePattern::assert_pure(self.pattern().app_right_by(
            other.pattern().clone(),
            Combine::with(combine),
            lookup_flow,
        ))
    }
    fn app_both_interned(
        &self,
        other: Self,
        combine: crate::CombineFn,
        lookup_flow: crate::LookupFlow,
    ) -> Self {
        PurePattern::assert_pure(self.pattern().app_both_by(
            other.pattern().clone(),
            Combine::with(combine),
            lookup_flow,
        ))
    }
    fn met_numbers(&self, numbers: &[(crate::compose::ComposeOp, f64)]) -> Option<Self> {
        // Numbers are data, so the run of them is as pure as its receiver.
        self.pattern()
            .met_numbers(numbers)
            .map(PurePattern::assert_pure)
    }
    fn plied(&self, count: usize) -> Option<Self> {
        // Steps of data are as pure as their receiver.
        crate::sequence::plied(self.pattern(), count).map(PurePattern::assert_pure)
    }
    fn app_left_composed(
        &self,
        other: Self,
        op: crate::compose::ComposeOp,
        lookup_flow: crate::LookupFlow,
    ) -> Self {
        PurePattern::assert_pure(self.pattern().app_left_composed(
            other.pattern().clone(),
            op,
            lookup_flow,
        ))
    }
    fn app_right_composed(
        &self,
        other: Self,
        op: crate::compose::ComposeOp,
        lookup_flow: crate::LookupFlow,
    ) -> Self {
        PurePattern::assert_pure(self.pattern().app_right_composed(
            other.pattern().clone(),
            op,
            lookup_flow,
        ))
    }
    fn app_both_composed(
        &self,
        other: Self,
        op: crate::compose::ComposeOp,
        lookup_flow: crate::LookupFlow,
    ) -> Self {
        PurePattern::assert_pure(self.pattern().app_both_composed(
            other.pattern().clone(),
            op,
            lookup_flow,
        ))
    }

    fn inner_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self {
        PurePattern::assert_pure(self.pattern().fmap_to_pure_pattern(f).inner_join())
    }
    fn outer_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self {
        let steps = self.pattern().steps();
        PurePattern::assert_pure(
            self.pattern()
                .fmap_to_pure_pattern(f)
                .outer_join()
                .with_steps(steps),
        )
    }
    fn mix_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self {
        PurePattern::assert_pure(self.pattern().fmap_to_pure_pattern(f).mix_join())
    }
    fn squeeze_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self {
        PurePattern::assert_pure(self.pattern().fmap_to_pure_pattern(f).squeeze_join())
    }
    fn reset_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self {
        PurePattern::assert_pure(self.pattern().fmap_to_pure_pattern(f).reset_join())
    }
    fn restart_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self {
        PurePattern::assert_pure(self.pattern().fmap_to_pure_pattern(f).restart_join())
    }
    fn poly_bind(&self, f: impl Fn(&Value) -> Self + Send + Sync + 'static) -> Self {
        PurePattern::assert_pure(self.pattern().fmap_to_pure_pattern(f).poly_join())
    }

    fn apply_fn(&self, f: &crate::value::FunctionRef) -> Self {
        f.apply_pure(self.clone()).unwrap_or_else(|| {
            // Unreachable: a registration that consumes a function argument
            // declares `function_argument`. Its general path then takes the
            // pure route only with constant functions that have a pure view,
            // and the fast path checks the argument values. Kept as the
            // self-check that keeps that claim honest.
            PurePattern::assert_pure(f.apply(self.pattern().clone()))
        })
    }

    fn apply_fn_owned(self, f: &crate::value::FunctionRef) -> Self {
        if f.is_native() {
            if let Some(pure) = f.apply_pure(self) {
                return pure;
            }
            unreachable!("native function must have a pure view");
        }
        PurePattern::assert_pure(f.apply(self.pattern().clone()))
    }

    fn apply_fn_indexed_batch(
        patterns: Vec<(Self, i64)>,
        f: &crate::value::FunctionRef,
    ) -> Vec<Self> {
        let fallback = patterns.clone();
        f.apply_pure_indexed_batch(patterns).unwrap_or_else(|| {
            // Unreachable for the same representation-level reason as the
            // unary arm above. Keep the assertion as a purity self-check.
            f.apply_indexed_batch(
                fallback
                    .into_iter()
                    .map(|(pattern, index)| (pattern.pattern().clone(), index))
                    .collect(),
            )
            .into_iter()
            .map(PurePattern::assert_pure)
            .collect()
        })
    }

    fn pat_query_arc(&self, begin: Fraction, end: Fraction) -> Vec<Hap> {
        self.pattern().query_arc_sorted(begin, end)
    }

    fn as_pure_view(&self) -> Option<PurePattern> {
        Some(self.clone())
    }
    fn from_pure_view(pure: PurePattern) -> Self {
        pure
    }
}
