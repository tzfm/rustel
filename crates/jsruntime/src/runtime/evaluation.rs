use super::*;
use crate::install::native_surface::gain_curve;

mod voicing_surface;

struct PendingJobGuard {
    runtime: *mut rquickjs::qjs::JSRuntime,
    enabled: bool,
}

impl PendingJobGuard {
    fn new(ctx: &Ctx<'_>, enabled: bool) -> Self {
        // SAFETY: a live Ctx always has a live owning runtime.
        let runtime = unsafe { rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
        Self { runtime, enabled }
    }
}

impl Drop for PendingJobGuard {
    fn drop(&mut self) {
        if self.enabled {
            // SAFETY: this guard is created and dropped entirely inside the
            // `with_ctx` lock that owns `runtime`.
            unsafe {
                js_discard_pending_jobs(self.runtime);
            }
        }
    }
}

enum JobPumpStop<'js, E> {
    Interrupted(E),
    BudgetExceeded,
    MissingContext,
    WrongContext,
    Exception(rquickjs::Value<'js>),
    UnexpectedStatus(i32),
}

fn pump_pending_jobs<'js, E>(
    ctx: &Ctx<'js>,
    runtime: *mut rquickjs::qjs::JSRuntime,
    mut check_interrupt: impl FnMut() -> Option<E>,
) -> Result<(), JobPumpStop<'js, E>> {
    let mut jobs = 0usize;
    loop {
        if let Some(error) = check_interrupt() {
            return Err(JobPumpStop::Interrupted(error));
        }
        // Refuse before executing job limit + 1. Exactly MAX_PREBAKE_JOBS jobs
        // are permitted.
        if jobs == MAX_PREBAKE_JOBS {
            // SAFETY: `runtime` owns the locked `ctx` for this whole call.
            if unsafe { rquickjs::qjs::JS_IsJobPending(runtime) } {
                return Err(JobPumpStop::BudgetExceeded);
            }
            return Ok(());
        }
        let mut job_ctx = std::ptr::null_mut();
        // SAFETY: the runtime lock, heap boundary, callback host and
        // BridgeFrame remain live for this entire loop. Unlike rquickjs's bool
        // helper, this preserves the -1 exception result so it can be consumed
        // now.
        let status = unsafe { rquickjs::qjs::JS_ExecutePendingJob(runtime, &mut job_ctx) };
        match status {
            0 => return Ok(()),
            1 => jobs += 1,
            -1 => {
                let Some(job_ctx) = std::ptr::NonNull::new(job_ctx) else {
                    return Err(JobPumpStop::MissingContext);
                };
                // SAFETY: JS_ExecutePendingJob returned a live context
                // belonging to the locked runtime. Duplicate it only long
                // enough to retrieve/free the pending exception.
                let job_ctx = unsafe { Ctx::from_raw(job_ctx) };
                let caught = job_ctx.catch();
                if job_ctx.as_raw() != ctx.as_raw() {
                    return Err(JobPumpStop::WrongContext);
                }
                if let Some(error) = check_interrupt() {
                    return Err(JobPumpStop::Interrupted(error));
                }
                return Err(JobPumpStop::Exception(caught));
            }
            other => return Err(JobPumpStop::UnexpectedStatus(other)),
        }
    }
}

impl JsRuntime {
    /// Expose `queryHeld(index, begin, end)` to JavaScript.
    ///
    /// This is what makes reentrancy real rather than theoretical: a callback
    /// invoked *inside* a query can query another pattern, so a second wrapper
    /// is pushed while the first is still live. With a single "currently
    /// querying" slot the inner query would clobber the outer's callback table
    /// and the outer graph would resume against the wrong cells.
    pub fn install_query_binding(&self) -> Result<(), String> {
        let _settings = self.core_settings.bind();
        let me: *const JsRuntime = self;
        with_ctx(self, |ctx| -> Result<(), String> {
            let f = Function::new(ctx.clone(), move |index: usize, b: f64, e: f64| {
                // SAFETY: the binding lives on the runtime's own context, so
                // the runtime outlives every call made through it.
                let rt: &JsRuntime = unsafe { &*me };
                let haps = rt
                    .query(
                        Slot::Held,
                        index,
                        Fraction::new((b * 1_000_000.0) as i128, 1_000_000),
                        Fraction::new((e * 1_000_000.0) as i128, 1_000_000),
                    )
                    .unwrap_or_default();
                haps.iter()
                    .map(|h| h.value.show())
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .map_err(|err| err.to_string())?;
            set_host_global(&ctx, "queryHeld", f).map_err(|err| err.to_string())
        })
    }

    pub fn install_voicings_prebake(&self) -> Result<(), String> {
        let _settings = self.core_settings.bind();
        with_ctx(self, |ctx| voicing_surface::install(&ctx))?;
        self.voicings_installed.set(true);
        Ok(())
    }
    /// Transpile and execute one user setup/prebake file without replacing the
    /// active graph.
    ///
    /// Each call gets a fresh strict-function lexical scope: declarations do
    /// not leak, while deliberate `globalThis`/`window`, `Pattern.prototype`,
    /// and `register` mutations do. Completed JavaScript-heap mutations are
    /// intentionally not rolled back when a later statement throws, matching
    /// one persistent realm. Host effects are different: sample registration
    /// and preload requests leave the runtime only after the whole setup turn
    /// succeeds.
    ///
    /// The source is invoked as a strict async function on the SAME heap, then
    /// every runnable QuickJS job is drained under the same deadline,
    /// cancellation flag, heap boundary, callback host and bridge frame.
    /// Queue quiescence - not merely root-Promise settlement - is the success
    /// boundary, matching the pinned ordering for detached microtasks.
    ///
    /// This supports queued/microtask setup only. If the root Promise remains
    /// pending after the QuickJS queue empties, progress requires a host event
    /// source (for example network or timer I/O) that this boundary does not
    /// provide, so the setup is refused rather than spun or called complete.
    ///
    /// This compatibility API accepts JavaScript-only setup. A source that
    /// calls `samples(...)` or `preload(...)` is refused after evaluation so
    /// its work cannot be silently discarded; use
    /// [`Self::evaluate_prelude_with_effects`] and apply the returned value.
    pub fn evaluate_prelude(
        &self,
        source: &str,
        options: &rustel_transpiler::TranspileOptions,
        budget: std::time::Duration,
    ) -> Result<rustel_transpiler::TranspileOutput, QueryError> {
        let (output, effects) = self.evaluate_prelude_with_effects(source, options, budget)?;
        if !effects.is_empty() {
            return Err(QueryError::Policy(
                "evaluate_prelude cannot discard sample or preload effects; use evaluate_prelude_with_effects"
                    .into(),
            ));
        }
        Ok(output)
    }

    /// Setup evaluation that returns its sample and preload transaction.
    /// Session applies the value once. [`Self::evaluate_prelude`] is limited to
    /// setup that produces no host effects, so a caller cannot accidentally
    /// report success after discarding sample registration or preload work.
    pub fn evaluate_prelude_with_effects(
        &self,
        source: &str,
        options: &rustel_transpiler::TranspileOptions,
        budget: std::time::Duration,
    ) -> Result<(rustel_transpiler::TranspileOutput, ScoreEffects), QueryError> {
        self.evaluate_prelude_inner(source, options, budget, None)
    }

    /// [`evaluate_prelude`](Self::evaluate_prelude) with a caller-owned
    /// cancellation flag. QuickJS's interrupt handler observes the flag while
    /// JavaScript is executing, so cancellation does not wait for the CPU
    /// deadline or for setup to enter the pattern-query machinery. Effectful
    /// callers must use [`Self::evaluate_prelude_with_effects_cancellable`].
    pub fn evaluate_prelude_cancellable(
        &self,
        source: &str,
        options: &rustel_transpiler::TranspileOptions,
        budget: std::time::Duration,
        cancellation: &std::sync::atomic::AtomicBool,
    ) -> Result<rustel_transpiler::TranspileOutput, QueryError> {
        let (output, effects) =
            self.evaluate_prelude_with_effects_cancellable(source, options, budget, cancellation)?;
        if !effects.is_empty() {
            return Err(QueryError::Policy(
                "evaluate_prelude_cancellable cannot discard sample or preload effects; use evaluate_prelude_with_effects_cancellable"
                    .into(),
            ));
        }
        Ok(output)
    }

    /// Cancellable setup evaluation that returns its owned host effects.
    pub fn evaluate_prelude_with_effects_cancellable(
        &self,
        source: &str,
        options: &rustel_transpiler::TranspileOptions,
        budget: std::time::Duration,
        cancellation: &std::sync::atomic::AtomicBool,
    ) -> Result<(rustel_transpiler::TranspileOutput, ScoreEffects), QueryError> {
        self.evaluate_prelude_inner(source, options, budget, Some(cancellation))
    }

    /// Give back every name the last score's `register` took over. A
    /// prelude keeps what it registers as the surface the scores after it
    /// start from, so it must start from the engine's names, not a score's.
    pub fn restore_score_registrations(&self) -> Result<(), QueryError> {
        with_ctx(self, |ctx| restore_registration_surface(&ctx))
            .map_err(|error| QueryError::Message(error.to_string()))
    }

    pub(super) fn evaluate_prelude_inner(
        &self,
        source: &str,
        options: &rustel_transpiler::TranspileOptions,
        budget: std::time::Duration,
        cancellation: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(rustel_transpiler::TranspileOutput, ScoreEffects), QueryError> {
        self.ensure_surface().map_err(QueryError::Message)?;
        let _settings = self.core_settings.bind();
        let effect_policy_owner = EffectPolicyOwner::enter(self);
        let effect_transaction = EffectTransactionOwner::enter(self, EffectPolicy::SETUP)?;

        // A job that predates this turn has ambiguous ownership. Discard it,
        // fail BEFORE applying any new synchronous side effect, and let the
        // caller retry. This also makes raw/legacy queue creation recoverable
        // without silently attributing its job to the next setup file.
        let stale_jobs = self.discard_jobs();
        if stale_jobs > 0 {
            return Err(QueryError::Message(format!(
                "discarded {stale_jobs} queued JavaScript job(s) before prebake setup; retry the setup"
            )));
        }
        if budget.is_zero() {
            return Err(QueryError::Message(
                "prebake evaluation budget must be greater than zero".into(),
            ));
        }
        let mut options = options.clone();
        options.add_return = false;
        options.wrap_async = false;
        options.allow_module_syntax = false;
        options.loaded_imports = self
            .loaded_imports
            .get()
            .map(|loaded| loaded.borrow().keys().cloned().collect())
            .unwrap_or_default();
        let output = rustel_transpiler::transpile(source, &options);
        if !output.diagnostics.is_empty() {
            return Err(QueryError::Message(
                output
                    .diagnostics
                    .iter()
                    .map(|diagnostic| diagnostic.message.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
            ));
        }
        self.record_surface_writes(&output.surface_writes);

        let wrapped = format!(
            "(async function () {{\n\"use strict\";\n{}\n}}).call(globalThis);",
            output.output
        );
        // Two wrapper lines sit above the score's first - the reported
        // line numbers are shifted back down by exactly that.
        const SCORE_WRAPPER_LINES: u32 = 2;
        struct CancellationGuard<'a> {
            slot: std::rc::Rc<Cell<Option<*const std::sync::atomic::AtomicBool>>>,
            previous: Option<*const std::sync::atomic::AtomicBool>,
            _borrow: std::marker::PhantomData<&'a std::sync::atomic::AtomicBool>,
        }
        impl Drop for CancellationGuard<'_> {
            fn drop(&mut self) {
                self.slot.set(self.previous);
            }
        }
        let bridge = self.bridge();
        bridge.cancelled.set(false);
        let previous = bridge
            .cancel_flag
            .replace(cancellation.map(|flag| flag as *const _));
        let _cancellation_guard = CancellationGuard {
            slot: bridge.cancel_flag.clone(),
            previous,
            _borrow: std::marker::PhantomData,
        };
        let evaluation = self.with_heap_boundary(|| {
            let alloc = Rc::clone(self.callback_ids());
            with_ctx(self, |ctx| {
                let pending_job_guard = PendingJobGuard::new(&ctx, true);
                let runtime = pending_job_guard.runtime;
                let frame = BridgeFrame::setup(alloc);
                let _scope = BridgeScope::push(&frame);
                rustel_core::with_callback_host(self, || {
                    self.with_deadline(budget, || {
                        let deadline_error = || {
                            QueryError::Limit(rustel_core::QueryLimit::JsCpuDeadline {
                                millis: budget.as_millis().min(u128::from(u64::MAX)) as u64,
                            })
                        };
                        let interruption = || {
                            if cancellation.is_some_and(|flag| {
                                flag.load(std::sync::atomic::Ordering::Relaxed)
                            }) || bridge.cancelled.get()
                            {
                                bridge.cancelled.set(true);
                                return Some(QueryError::Limit(
                                    rustel_core::QueryLimit::Cancelled,
                                ));
                            }
                            if self.was_interrupted()
                                || bridge
                                    .deadline
                                    .get()
                                    .is_some_and(|at| std::time::Instant::now() >= at)
                            {
                                bridge.interrupted.set(true);
                                return Some(deadline_error());
                            }
                            None
                        };

                        let root = match ctx.eval::<rquickjs::Promise, _>(wrapped.as_str()) {
                            Ok(root) => root,
                            Err(error) => {
                                let caught = matches!(error, rquickjs::Error::Exception)
                                    .then(|| ctx.catch());
                                if let Some(error) = interruption() {
                                    return Err(error);
                                }
                                return Err(QueryError::Message(match caught {
                                    Some(value) => remap_reported_position(
                                        describe_caught_js_value(value),
                                        SCORE_WRAPPER_LINES,
                                        &output.line_map,
                                    ),
                                    None => error.to_string(),
                                }));
                            }
                        };

                        if let Err(stop) = pump_pending_jobs(&ctx, runtime, interruption) {
                            return Err(match stop {
                                JobPumpStop::Interrupted(error) => error,
                                JobPumpStop::BudgetExceeded => QueryError::Limit(
                                    rustel_core::QueryLimit::JsJobBudget {
                                        budget: MAX_PREBAKE_JOBS,
                                    },
                                ),
                                JobPumpStop::MissingContext => QueryError::Message(
                                    "QuickJS job failed without an exception context".into(),
                                ),
                                JobPumpStop::WrongContext => QueryError::Message(
                                    "prebake setup queued work on an unexpected QuickJS context"
                                        .into(),
                                ),
                                JobPumpStop::Exception(caught) => {
                                    QueryError::Message(remap_reported_position(
                                        describe_caught_js_value(caught),
                                        SCORE_WRAPPER_LINES,
                                        &output.line_map,
                                    ))
                                }
                                JobPumpStop::UnexpectedStatus(other) => QueryError::Message(
                                    format!("QuickJS returned unexpected pending-job status {other}"),
                                ),
                            });
                        }

                        if let Some(error) = interruption() {
                            return Err(error);
                        }
                        match root.state() {
                            rquickjs::promise::PromiseState::Resolved => Ok(()),
                            rquickjs::promise::PromiseState::Rejected => {
                                let error = root
                                    .result::<rquickjs::Value>()
                                    .expect("a rejected Promise has a result")
                                    .expect_err("a rejected Promise result is an exception");
                                // The same lines as a synchronous throw: the
                                // wrapper's two lines come off.
                                Err(QueryError::Message(remap_reported_position(
                                    describe_js_error(&ctx, error),
                                    SCORE_WRAPPER_LINES,
                                    &output.line_map,
                                )))
                            }
                            rquickjs::promise::PromiseState::Pending => {
                                Err(QueryError::Message(
                                    "prebake setup is awaiting a deferred host capability, but no QuickJS jobs are runnable"
                                        .into(),
                                ))
                            }
                        }
                    })
                })
            })
        });
        self.check_lowered_surface();
        let policy = effect_policy_owner.policy();
        match evaluation {
            // Resource ownership stays dominant when more than one refusal
            // occurred during the same setup turn.
            Err(QueryError::Limit(limit)) => Err(QueryError::Limit(limit)),
            _ if policy.is_some() => Err(QueryError::Policy(
                policy.expect("checked host-effect policy refusal"),
            )),
            Err(error) => Err(error),
            Ok(()) => {
                // A prelude declares names for the scores that follow it,
                // not for itself: what it registered is the surface they
                // start from, and no score turn gives it back.
                with_ctx(self, |ctx| keep_registration_surface(&ctx))
                    .map_err(|error| QueryError::Message(error.to_string()))?;
                Ok((output, effect_transaction.finish()))
            }
        }
    }

    /// Give each synchronous score its own function scope.
    ///
    /// A function contains `var` declarations as well as `let`, `const`, and
    /// `class`, preventing one score's locals from shadowing globals used by
    /// later scores.
    ///
    /// Invoked plainly rather than through `.call(globalThis)`: a score that
    /// assigns `Function.prototype.call` would otherwise stop every later
    /// evaluation before its body started.
    ///
    /// QuickJS evaluation uses strict mode, so `this` is undefined. The async
    /// wrapper also declares strict mode explicitly.
    ///
    /// The return is `add_final_return_or_undefined`, not `add_final_return`.
    /// `undefined` is how the runtime tells "this score named no pattern" from
    /// "this score produced a value that is not a pattern", so a synthesised
    /// `silence` would make a commented-out score look playable and drop the
    /// message saying it is not.
    fn wrap_score_scope(source: &str) -> String {
        format!(
            "(function () {{\n{}\n}})();",
            rustel_transpiler::add_final_return_or_undefined(source)
        )
    }

    /// Lines [`Self::wrap_score_scope`] holds above the score.
    const SYNC_SCORE_SHIM_LINES: u32 = 1;
    /// Lines [`Self::eval_score_async`]'s wrapper holds above the score.
    const ASYNC_SCORE_SHIM_LINES: u32 = 2;

    /// Read an already-settled score promise without running queued jobs.
    ///
    /// This lets a final `Promise.resolve(s("bd*4"))` return its pattern on the
    /// synchronous path, just as it does through the async score wrapper.
    ///
    /// Only an already-settled promise is read. A PENDING one is left alone so
    /// it still fails the conversion, because resolving it would mean running
    /// jobs, and a score that queues deferred work is refused so that
    /// evaluation stays bounded and atomic.
    fn settle_resolved<'js>(
        ctx: &Ctx<'js>,
        value: rquickjs::Value<'js>,
    ) -> rquickjs::Result<rquickjs::Value<'js>> {
        let Some(object) = value.as_object() else {
            return Ok(value);
        };
        if !object.is_promise() {
            return Ok(value);
        }
        let promise = rquickjs::Promise::from_js(ctx, value.clone())?;
        match promise.state() {
            rquickjs::promise::PromiseState::Resolved => match promise.result() {
                Some(result) => result,
                None => Ok(value),
            },
            // A rejection is rethrown, as the async path does with its own
            // root: the score's error is what a reader needs, not "could not
            // convert a promise".
            rquickjs::promise::PromiseState::Rejected => {
                match promise.result::<rquickjs::Value>() {
                    Some(Err(error)) => Err(error),
                    _ => Ok(value),
                }
            }
            // A PENDING promise keeps its value so the conversion fails as
            // before. Settling it would mean running jobs, and a score that
            // queues deferred work is refused so evaluation stays bounded.
            rquickjs::promise::PromiseState::Pending => Ok(value),
        }
    }

    /// Evaluate a transpiled score as `(async function () {...})()` and pump
    /// the QuickJS job queue until the root promise settles. Failures are
    /// re-thrown onto `ctx` so the caller's exception handling (which expects
    /// a pending exception, as after a plain `ctx.eval`) applies unchanged.
    pub(super) fn eval_score_async<'js>(
        ctx: &Ctx<'js>,
        runtime: *mut rquickjs::qjs::JSRuntime,
        source: &str,
    ) -> rquickjs::Result<rquickjs::Value<'js>> {
        // Plain invocation avoids a score-modified `Function.prototype.call`
        // and keeps `this` undefined, as in the synchronous wrapper. Both
        // wrappers return `undefined` for an empty score so it is consistently
        // reported as naming no pattern.
        let wrapped = format!(
            "(async function () {{\n\"use strict\";\n{}\n}})();",
            rustel_transpiler::add_final_return_or_undefined(source)
        );
        let throw_message = |message: &str| -> rquickjs::Result<rquickjs::Value<'js>> {
            let error = rquickjs::Object::new(ctx.clone())?;
            error.set("message", message)?;
            Err(ctx.throw(error.into_value()))
        };
        let root: rquickjs::Promise = ctx.eval(wrapped.as_str())?;
        if let Err(stop) = pump_pending_jobs(ctx, runtime, || None::<std::convert::Infallible>) {
            return match stop {
                JobPumpStop::Interrupted(never) => match never {},
                JobPumpStop::BudgetExceeded => throw_message(&format!(
                    "score evaluation exceeded the {MAX_PREBAKE_JOBS}-job budget"
                )),
                JobPumpStop::MissingContext => {
                    throw_message("QuickJS job failed without an exception context")
                }
                JobPumpStop::WrongContext => {
                    throw_message("score evaluation queued work on an unexpected QuickJS context")
                }
                JobPumpStop::Exception(caught) => Err(ctx.throw(caught)),
                JobPumpStop::UnexpectedStatus(other) => throw_message(&format!(
                    "QuickJS returned unexpected pending-job status {other}"
                )),
            };
        }
        match root.state() {
            rquickjs::promise::PromiseState::Resolved => match root.result() {
                Some(result) => result,
                None => throw_message("resolved score promise had no result"),
            },
            rquickjs::promise::PromiseState::Rejected => {
                let rejection = root
                    .result::<rquickjs::Value>()
                    .expect("a rejected Promise has a result")
                    .expect_err("a rejected Promise result is an exception");
                match rejection {
                    rquickjs::Error::Exception => Err(rquickjs::Error::Exception),
                    other => Err(other),
                }
            }
            rquickjs::promise::PromiseState::Pending => throw_message(
                "score evaluation is awaiting a deferred host capability, but no QuickJS jobs are runnable",
            ),
        }
    }

    pub(super) fn transpile_score(
        &self,
        source: &str,
        options: &rustel_transpiler::TranspileOptions,
    ) -> Result<rustel_transpiler::TranspileOutput, String> {
        let mut options = options.clone();
        // QuickJS program evaluation already returns its last expression.
        // A bare top-level `return` is only for the async function wrapper.
        options.add_return = false;
        options.allow_module_syntax = false;
        options.loaded_imports = self
            .loaded_imports
            .get()
            .map(|loaded| loaded.borrow().keys().cloned().collect())
            .unwrap_or_default();
        let output = rustel_transpiler::transpile(source, &options);
        if !output.diagnostics.is_empty() {
            return Err(output
                .diagnostics
                .iter()
                .map(|diagnostic| diagnostic.message.as_str())
                .collect::<Vec<_>>()
                .join("\n"));
        }
        let faulty = |slider: &rustel_transpiler::WidgetRecord| {
            let at = slider.from.saturating_sub(options.block_offset);
            Some((at, slider.slider_fault()?))
        };
        if let Some((at, fault)) = output.widgets.iter().find_map(faulty) {
            let breaks = source.bytes().take(at).filter(|byte| *byte == b'\n');
            return Err(format!("{fault} - line {}", breaks.count() + 1));
        }
        Ok(output)
    }

    /// Execute already-transpiled score JavaScript and publish its wrapper as
    /// active only after the complete construction succeeds.
    ///
    /// This is shared by the legacy unbounded API and the product-facing
    /// bounded API below. Keeping the callback host and BridgeFrame here makes
    /// it impossible for the two routes to drift on eager `register()` bodies
    /// or on ownership of callbacks created while the graph is constructed.
    pub(crate) fn execute_score(
        &self,
        source: &str,
        line_map: &rustel_transpiler::LineMap,
        stage_candidate: bool,
    ) -> Result<(), QueryError> {
        // `register()`'s fast path runs combinator bodies EAGERLY, so a user
        // function passed to `every`/`jux`/`sometimesBy` is invoked while the
        // graph is still being constructed. The callback host has to be
        // installed for the whole evaluation, not only for queries, and a
        // bridge frame has to be open so the cell it creates is resolvable
        // before any wrapper owns it.
        //
        // The frame is RAII: it is torn down on success, on a JS exception, on
        // a Rust error and on unwind, so no scratch survives the evaluation.
        //
        // The per-evaluation slots - a recorded ownership refusal and an
        // eager callback's held throw - are cleared on entry and on every
        // exit: one evaluation's leftovers must never be reported by, or
        // thrown into, the next.
        struct EvaluationSlotsGuard;
        impl EvaluationSlotsGuard {
            fn clear() {
                let _ = take_ownership_refusal();
                discard_eager_callback_exception();
            }
        }
        impl Drop for EvaluationSlotsGuard {
            fn drop(&mut self) {
                Self::clear();
            }
        }
        EvaluationSlotsGuard::clear();
        let _evaluation_slots = EvaluationSlotsGuard;
        let awaits = rustel_transpiler::awaits_in_code(source);
        // An error thrown from the score's own code. The reported line is the
        // WRAPPED text's: the shim's lines above the score come off, and the
        // printer's map carries the rest of the way back to the score.
        let shim_lines = if awaits {
            Self::ASYNC_SCORE_SHIM_LINES
        } else {
            Self::SYNC_SCORE_SHIM_LINES
        };
        let score_error = |message: String| {
            QueryError::Message(remap_reported_position(message, shim_lines, line_map))
        };
        let alloc = Rc::clone(self.callback_ids());
        with_ctx(self, |ctx| -> Result<(), QueryError> {
            // The REPL re-injects these exact objects
            // before every score evaluation. Restore every repairable
            // public destination from private roots without invoking a planted
            // accessor. Irreversible descriptors remain public damage, but do
            // not prevent unrelated later scores from running; canonical
            // function identities stay stable for the runtime's lifetime.
            let canonical = host_repl_tempo_surface(&ctx)
                .map_err(|error| QueryError::Message(error.to_string()))?;
            if canonical.len() >= 7 {
                let scope: rquickjs::Object = canonical
                    .get(0)
                    .map_err(|error| QueryError::Message(error.to_string()))?;
                let repair: Function = canonical
                    .get(5)
                    .map_err(|error| QueryError::Message(error.to_string()))?;
                for (index, name) in ["setCps", "setcps", "setCpm", "setcpm"]
                    .into_iter()
                    .enumerate()
                {
                    let setter: rquickjs::Value = canonical
                        .get(index + 1)
                        .map_err(|error| QueryError::Message(error.to_string()))?;
                    repair
                        .call::<_, bool>((ctx.globals(), name, setter.clone()))
                        .map_err(|error| QueryError::Message(describe_js_error(&ctx, error)))?;
                    repair
                        .call::<_, bool>((scope.clone(), name, setter))
                        .map_err(|error| QueryError::Message(describe_js_error(&ctx, error)))?;
                }
                let cps: rquickjs::Value = canonical
                    .get(6)
                    .map_err(|error| QueryError::Message(error.to_string()))?;
                repair
                    .call::<_, bool>((ctx.globals(), "cps", cps.clone()))
                    .map_err(|error| QueryError::Message(describe_js_error(&ctx, error)))?;
                repair
                    .call::<_, bool>((scope, "cps", cps))
                    .map_err(|error| QueryError::Message(describe_js_error(&ctx, error)))?;
            }
            let pending_job_guard = PendingJobGuard::new(&ctx, stage_candidate);
            let runtime = pending_job_guard.runtime;
            let frame = BridgeFrame::evaluation(alloc, self.lane_tagging.get());
            let _scope = BridgeScope::push(&frame);
            rustel_core::with_callback_host(self, || {
                let lane_host =
                    host_stack(&ctx).map_err(|error| QueryError::Message(error.to_string()))?;
                // Named props on the prototype-less host array: not numeric
                // stack slots. `p` and these closures are installed together
                // by `install_semantic_bindings`; skipping when they are
                // absent is the no-bindings path, where `.p` is also missing
                // so `$:` still TypeErrors rather than stacking silently.
                if let Ok(reset) = lane_host.as_object().get::<_, Function>(LANE_RESET) {
                    reset
                        .call::<(), ()>(())
                        .map_err(|error| QueryError::Message(describe_js_error(&ctx, error)))?;
                }
                // Each score counts its `print()` calls from 1.
                self.bridge().print_calls.set(0);
                // Each score starts its timelines again, except while score
                // parts play so other parts keep their live timeline offsets.
                // The score in play keeps its offsets until this score goes
                // in play: see `restore_last_good_active`.
                if !self.plays_parts()
                    && let Some(offsets) = self
                        .timeline_state
                        .get()
                        .map(rustel_core::TimelineState::take)
                    && !offsets.is_empty()
                {
                    self.last_good_timeline.borrow_mut().get_or_insert(offsets);
                }
                gain_curve::begin_score(&ctx)
                    .map_err(|error| QueryError::Message(error.to_string()))?;
                // setDefaultJoin is score-scoped: reset before user code.
                rustel_core::compose::set_default_alignment(rustel_core::compose::Alignment::In);
                // Scores containing `await` (the transpiler awaits bare
                // `samples(...)` calls, for Strudel compatibility) cannot be
                // script evaluations: QuickJS rejects top-level await outside
                // the async form. Those run as an async IIFE whose jobs are
                // pumped to completion here; everything else is wrapped in a
                // plain function, which is what scopes its declarations.
                //
                // The two wrappers stay separate because only the async form
                // pumps the job queue: routing every score through it would
                // silently accept one that queues a microtask, which this
                // engine refuses so evaluation stays bounded and atomic.
                //
                // The dispatch asks the parser whether the score awaits. A
                // byte scanner, even one that skips comments and quotes,
                // answers true for `/await/`, `{ await: 1 }` and `x.await`,
                // and sends a score that never awaits to the job-pumping
                // path. It answers false for `` s(`${await p}`) ``, whose
                // interpolation is code inside a quoted literal.
                let evaluated_result: rquickjs::Result<rquickjs::Value> = if awaits {
                    Self::eval_score_async(&ctx, runtime, source)
                } else {
                    ctx.eval(Self::wrap_score_scope(source))
                        .and_then(|value| Self::settle_resolved(&ctx, value))
                };
                let ownership_refusal = take_ownership_refusal();
                let ownership_refused = ownership_refusal.is_some();
                // The lanes of the score that do not play: see
                // `NativePatternWrapper::shadow`.
                let mut shadow: Option<rquickjs::Class<NativePatternWrapper>> = None;
                let evaluated: rquickjs::Class<NativePatternWrapper> = match evaluated_result {
                    Ok(_) if ownership_refusal.is_some() => ownership_refusal_wrapper(
                        &ctx,
                        ownership_refusal.expect("checked ownership refusal"),
                    )
                    .map_err(|error| QueryError::Message(error.to_string()))?,
                    Ok(evaluated) => {
                        let finished_value = if let Ok(finish) =
                            lane_host.as_object().get::<_, Function>(LANE_FINISH)
                        {
                            // `all(...)` transforms run here, after the
                            // score, and can throw from the score's own lines
                            // (an eager callback rethrown by a method they
                            // call).
                            let finished = finish
                                .call((evaluated,))
                                .map_err(|error| score_error(describe_js_error(&ctx, error)))?;
                            let host = lane_host.as_object();
                            shadow = host
                                .get(LANE_SHADOW)
                                .map_err(|error| QueryError::Message(error.to_string()))?;
                            if shadow.is_some() {
                                host.remove(LANE_SHADOW)
                                    .map_err(|error| QueryError::Message(error.to_string()))?;
                            }
                            finished
                        } else {
                            evaluated
                        };
                        if finished_value.is_undefined()
                            && stage_candidate
                            && self
                                .bridge()
                                .effect_transaction
                                .borrow()
                                .written()
                                .is_some_and(|effects| !effects.csound.is_empty())
                        {
                            // Orchestra definitions commit without a sounding pattern.
                            derive_wrapper(ctx.clone(), rustel_core::silence(), &[])
                                .map_err(|error| QueryError::Message(error.to_string()))?
                        } else {
                            rquickjs::Class::<NativePatternWrapper>::from_js(&ctx, finished_value)
                                .map_err(|error| QueryError::Message(describe_js_error(&ctx, error)))?
                        }
                    }
                    Err(error) => {
                        // A score can enqueue a job and then throw before
                        // returning its Pattern. The job is still unsupported
                        // owned work, so refuse it structurally instead of
                        // laundering it into the ordinary user-error channel.
                        // Cancellation/deadline remains dominant; the outer
                        // bounded boundary translates this sentinel exactly.
                        if stage_candidate && self.bounded_evaluation_interrupted() {
                            return Err(QueryError::Message(
                                "bounded score evaluation was interrupted".into(),
                            ));
                        }
                        if stage_candidate
                            // SAFETY: `runtime` belongs to this live locked context.
                            && unsafe { rquickjs::qjs::JS_IsJobPending(runtime) }
                        {
                            return Err(QueryError::Limit(rustel_core::QueryLimit::JsPendingJobs));
                        }
                        if let Some(limit) = ownership_refusal {
                            ownership_refusal_wrapper(&ctx, limit)
                                .map_err(|error| QueryError::Message(error.to_string()))?
                        } else {
                            return Err(score_error(describe_js_error(&ctx, error)));
                        }
                    }
                };
                if stage_candidate && self.bounded_evaluation_interrupted() {
                    return Err(QueryError::Message(
                        "bounded score evaluation was interrupted".into(),
                    ));
                }
                let evaluated_value = evaluated.clone().into_value();
                let object = evaluated_value.as_object().ok_or_else(|| {
                    QueryError::Message("evaluated Pattern is not an object".into())
                })?;
                let query: rquickjs::Value = object
                    .get("query")
                    .map_err(|error| QueryError::Message(error.to_string()))?;
                let wrapper =
                    match query.as_function() {
                        Some(function) => {
                            let is_own_native = evaluated
                                .borrow()
                                .native_query
                                .as_ref()
                                .is_some_and(|native| {
                                    crate::js_util::strict_equal(&ctx, &query, native)
                                });
                            if is_own_native {
                                evaluated
                            } else if let Some(owner) = function
                                .get::<_, rquickjs::Value>(NATIVE_QUERY_MARKER)
                                .ok()
                                .and_then(|value| {
                                    let owner = value.as_object().and_then(
                                        rquickjs::Class::<NativePatternWrapper>::from_object,
                                    )?;
                                    let valid = owner.borrow().native_query.as_ref().is_some_and(
                                        |native| crate::js_util::strict_equal(&ctx, &query, native),
                                    );
                                    valid.then_some(owner)
                                })
                            {
                                // An ordinary native-to-native own-query copy uses
                                // the copied function's graph, not the wrapper it
                                // was assigned onto. Keep the evaluated wrapper's
                                // step metadata, exactly as `new Pattern(query,
                                // steps)` does, and erase structural `as_pure`
                                // classification with the same identity node used
                                // by native withSteps.
                                let steps = evaluated.borrow().pattern.steps();
                                let (pattern, sidecar) = {
                                    let borrowed = owner.borrow();
                                    (
                                        borrowed
                                            .pattern
                                            .with_query_span(|span| *span)
                                            .with_steps(steps),
                                        Sidecar::of(&borrowed),
                                    )
                                };
                                derive_wrapper(ctx.clone(), pattern, &[sidecar])
                                    .map_err(|error| QueryError::Message(error.to_string()))?
                            } else {
                                let steps = evaluated.borrow().pattern.steps();
                                let (id, sidecar) = bridge_callable(&ctx, function.clone())
                                    .map_err(|error| QueryError::Message(error.to_string()))?;
                                let owner = Sidecar::of(&evaluated.borrow());
                                derive_wrapper(
                                    ctx.clone(),
                                    rustel_core::js_query(id).with_steps(steps),
                                    &[owner, sidecar],
                                )
                                .map_err(|error| QueryError::Message(error.to_string()))?
                            }
                        }
                        None => {
                            let pattern =
                                rustel_core::query_error_pattern("this.query is not a function");
                            derive_wrapper(ctx.clone(), pattern, &[])
                                .map_err(|error| QueryError::Message(error.to_string()))?
                        }
                    };
                if stage_candidate
                    // SAFETY: `runtime` belongs to this live locked context.
                    && unsafe { rquickjs::qjs::JS_IsJobPending(runtime) }
                {
                    return Err(QueryError::Limit(rustel_core::QueryLimit::JsPendingJobs));
                }
                // An eager transformer callback's throw is rethrown by the
                // registered method that invoked it, so the score saw it as an
                // ordinary exception above. One still held here reached the
                // callback through an entry point without that rethrow: the
                // score completed with silence baked in where the throwing
                // branch was, and installing it would pass for success. The
                // typed refusals above keep their type; an ownership refusal
                // already replaced the score with its refusal pattern.
                if !ownership_refused
                    && let Some(message) = take_unthrown_eager_callback_exception(&ctx)
                {
                    return Err(score_error(message));
                }
                let wrapper = crate::install::worklet::finalize(&ctx, wrapper)
                    .map_err(|error| score_error(describe_js_error(&ctx, error)))?;
                // Anything a callback handed back must be owned by the graph
                // that survives, not dropped with the frame.
                let ownership_complete = wrapper.borrow().explicit_ownership_complete;
                let suppressed = frame.suppressed.borrow().clone();
                let harvested: Vec<(CallbackId, rquickjs::Class<CallbackCell>)> =
                    if ownership_complete {
                        Vec::new()
                    } else {
                        frame.harvested.borrow().clone()
                    };
                if !harvested.is_empty() {
                    let mut borrowed = wrapper.borrow_mut();
                    // Reachability-filtered, as in `derive_wrapper`: a cell
                    // belonging to a discarded temporary must not be rooted by
                    // the graph that happens to survive.
                    let opaque = borrowed.pattern.purity().opaque;
                    let reachable_slice = borrowed.pattern.reachable_callbacks();
                    let mut reachable = HashSet::new();
                    reachable
                        .try_reserve(reachable_slice.len())
                        .map_err(|_| QueryError::Limit(rustel_core::QueryLimit::HostMemory))?;
                    reachable.extend(reachable_slice.iter().copied());
                    let mut owned_ids = HashSet::new();
                    owned_ids
                        .try_reserve(borrowed.ids.len().saturating_add(harvested.len()))
                        .map_err(|_| QueryError::Limit(rustel_core::QueryLimit::HostMemory))?;
                    owned_ids.extend(borrowed.ids.iter().copied());
                    for (id, cell) in harvested {
                        let known_reachable = reachable.contains(&id);
                        if (opaque || known_reachable)
                            && (known_reachable
                                || (!excluded_contains(&borrowed.excluded_frame_ids, &id)
                                    && !suppressed.contains(&id)))
                            && owned_ids.insert(id)
                        {
                            borrowed.ids.push(id);
                            borrowed.cells.push(cell);
                        }
                    }
                }
                // Exclusions remain attached to the durable wrapper. A saved
                // owner for one of these globally unique ids may be published
                // only in a later turn; clearing here would let a subsequent
                // opaque composition resurrect the filtered value. Each set
                // is immutable/Rc-shared and capped at the stepwise boundary.
                if stage_candidate && self.bounded_evaluation_interrupted() {
                    return Err(QueryError::Message(
                        "bounded score evaluation was interrupted".into(),
                    ));
                }
                if let Some(policy) = self.bridge().effect_policy_refusal.borrow().clone() {
                    // A nested query can be the first place an out-of-scope
                    // setter is reached, and its public query binding returns
                    // a fallback string. The operation-tree latch still
                    // requires refusal before either the active graph or the
                    // bounded candidate is published.
                    return Err(QueryError::Policy(policy));
                }
                // The plugin names of the calls that ran go with the effects
                // of the score.
                let plugins = frame.take_plugin_names();
                if !plugins.is_empty()
                    && let Some(effects) =
                        self.bridge().effect_transaction.borrow_mut().effects_mut()
                {
                    effects.plugins = plugins;
                }
                // A score with a shadow stages a wrapper of its own that holds
                // it. A value the score returned keeps no shadow: a muted lane
                // returns the one shared silence value.
                let wrapper = match shadow {
                    Some(shadow) => {
                        let mut staged = NativePatternWrapper::clone(&wrapper.borrow());
                        staged.shadow = Some(shadow);
                        new_wrapper(&ctx, staged)
                            .map_err(|error| QueryError::Message(error.to_string()))?
                    }
                    None => wrapper,
                };
                if stage_candidate {
                    host_score_candidate(&ctx)
                        .map_err(|error| QueryError::Message(error.to_string()))?
                        .set(0, wrapper)
                        .map_err(|error| QueryError::Message(error.to_string()))
                } else {
                    let active = host_active(&ctx)
                        .map_err(|error| QueryError::Message(error.to_string()))?;
                    // The graph an edit replaces hands its answer tables to
                    // the one taking over, before the slot is written.
                    if let Ok(previous) = active.get::<rquickjs::Value>(0) {
                        Self::adopt_replaced_tables(&previous, &wrapper.borrow().pattern);
                    }
                    active
                        .set(0, wrapper)
                        .map_err(|error| QueryError::Message(error.to_string()))?;
                    // The wrapper took the place of a native graph in play.
                    self.set_native_active(None);
                    Ok(())
                }
            })
        })
    }

    pub(super) fn clear_staged_score(&self) {
        self.native_staged.borrow_mut().take();
        // A runtime with no realm staged no wrapper. The clear of the root
        // runs no score code.
        if self.realm.get().is_none() {
            return;
        }
        with_ctx_running_no_script(self, |ctx| {
            if let Ok(candidate) = host_score_candidate(&ctx) {
                let _ = candidate.set(0, rquickjs::Value::new_undefined(ctx.clone()));
                let _ = candidate.as_object().set("length", 0);
            }
        });
    }

    /// Put the staged graph of the native tier in play. A wrapper in the
    /// active root goes, so one score is in play.
    pub(super) fn publish_native(&self, pattern: Pattern) {
        if self.realm.get().is_some() {
            with_ctx_running_no_script(self, |ctx| {
                if let Ok(active) = host_active(&ctx) {
                    let _ = active.set(0, rquickjs::Value::new_null(ctx.clone()));
                }
            });
        }
        self.set_native_active(Some(pattern));
    }

    /// Stage a pattern produced by a native non-JavaScript language frontend
    /// without starting QuickJS.
    pub fn stage_native_pattern(&self, pattern: Pattern) -> rustel_core::settings::RuntimeSettings {
        self.clear_staged_score();
        let _ = self.native_memo.take();
        if !self.plays_parts()
            && let Some(offsets) = self
                .timeline_state
                .get()
                .map(rustel_core::TimelineState::take)
            && !offsets.is_empty()
        {
            self.last_good_timeline.borrow_mut().get_or_insert(offsets);
        }
        self.native_left.set(None);
        self.evaluated_natively.set(true);
        self.publish_native(pattern.mark_walked());
        self.core_settings.clone()
    }

    /// Play `pattern`, which reaches no callback of a script, beside the
    /// score in the active slot. The new wrapper there owns the callbacks and
    /// the shadow of the score.
    pub fn stack_on_active(&self, pattern: Pattern) -> Result<(), QueryError> {
        self.with_heap_boundary(|| {
            with_ctx_running_no_script(self, |ctx| -> rquickjs::Result<()> {
                let active = host_active(&ctx)?;
                let score: rquickjs::Class<NativePatternWrapper> = active.get(0)?;
                let mut both = NativePatternWrapper::clone(&score.borrow());
                both.pattern = rustel_core::stack(vec![both.pattern, pattern]);
                active.set(0, new_wrapper(&ctx, both)?)
            })
            .map_err(|error| QueryError::Message(error.to_string()))
        })
    }

    /// Hand the answer tables of the outgoing active graph to the graph that
    /// replaces it. Only the new graph's nodes take over tables that still
    /// answer for them; both wrappers are left exactly as they were.
    ///
    /// The handover runs where the score's own settings scope is still in
    /// force, so a table built under a snapshot the next score already moved
    /// past refuses itself instead of landing stale.
    fn adopt_replaced_tables(previous: &rquickjs::Value<'_>, next: &rustel_core::Pattern) {
        let Some(object) = previous.as_object() else {
            return;
        };
        let Some(wrapper) = rquickjs::Class::<NativePatternWrapper>::from_object(object) else {
            return;
        };
        next.adopt_tables_from(&wrapper.borrow().pattern);
    }

    /// Publish the exact staged JS wrapper, restoring the exact prior wrapper
    /// if publication itself observes a heap refusal, deadline, cancellation,
    /// or QuickJS error. The prior value remains rooted in this Ctx while the
    /// replacement is attempted, so callback sidecars and object identity are
    /// never reconstructed from a bare Rust Pattern.
    pub(super) fn commit_staged_score(&self, millis: u64) -> Result<(), QueryError> {
        let interrupted = || {
            if self.bridge.get().is_some_and(|b| b.cancelled.get()) {
                QueryError::Limit(rustel_core::QueryLimit::Cancelled)
            } else {
                QueryError::Limit(rustel_core::QueryLimit::JsCpuDeadline { millis })
            }
        };
        let staged = self.native_staged.borrow_mut().take();
        if let Some(pattern) = staged {
            if self.bounded_evaluation_interrupted() {
                return Err(interrupted());
            }
            self.publish_native(pattern);
            return Ok(());
        }
        with_ctx(self, |ctx| -> Result<(), QueryError> {
            if self.bounded_evaluation_interrupted() {
                return Err(interrupted());
            }

            let candidate: rquickjs::Value = host_score_candidate(&ctx)
                .map_err(|error| QueryError::Message(error.to_string()))?
                .get(0)
                .map_err(|error| QueryError::Message(error.to_string()))?;
            if candidate.is_undefined() {
                return Err(QueryError::Message(
                    "bounded score evaluation produced no staged wrapper".into(),
                ));
            }
            let active =
                host_active(&ctx).map_err(|error| QueryError::Message(error.to_string()))?;
            let previous: rquickjs::Value = active
                .get(0)
                .map_err(|error| QueryError::Message(error.to_string()))?;

            // The graph an edit replaces hands its answer tables to the one
            // taking over, before the slot is written. A publication that
            // later refuses keeps its tables with the wrapper that owns them.
            if let Some(object) = candidate.as_object()
                && let Some(next) = rquickjs::Class::<NativePatternWrapper>::from_object(object)
            {
                Self::adopt_replaced_tables(&previous, &next.borrow().pattern);
            }

            let _ = alloc::take_heap_exhausted();
            let publication = active.set(0, candidate);
            let interrupted = self.bounded_evaluation_interrupted();
            let heap_exhausted = alloc::take_heap_exhausted();
            if publication.is_ok() && !interrupted && !heap_exhausted {
                // The wrapper took the place of a native graph in play.
                self.set_native_active(None);
                return Ok(());
            }

            // `previous` is the exact JS wrapper, still rooted by this local.
            // Restoring a cloned Rust graph would lose callback cells, JS-owned
            // values, writable query identity, and every other wrapper field.
            let _ = alloc::take_heap_exhausted();
            let restored = active.set(0, previous);
            let restore_exhausted = alloc::take_heap_exhausted();
            if restored.is_err() || restore_exhausted {
                return Err(QueryError::Message(
                    "failed to restore the exact active score after publication refusal".into(),
                ));
            }
            if heap_exhausted {
                Err(QueryError::Limit(rustel_core::QueryLimit::HostMemory))
            } else if self.bridge.get().is_some_and(|b| b.cancelled.get()) {
                Err(QueryError::Limit(rustel_core::QueryLimit::Cancelled))
            } else if self.was_interrupted() {
                Err(QueryError::Limit(rustel_core::QueryLimit::JsCpuDeadline {
                    millis,
                }))
            } else {
                Err(QueryError::Message(
                    publication
                        .expect_err("checked failed publication")
                        .to_string(),
                ))
            }
        })
    }

    /// Transpile and evaluate a score under a typed CPU deadline and
    /// caller-owned cancellation flag.
    ///
    /// Transpilation deliberately happens **before** the QuickJS deadline. A
    /// caller may therefore claim bounded synchronous JavaScript occupancy,
    /// but not bounded parse/transpile or total reload time. Execution then
    /// shares one heap boundary, BridgeFrame, callback host, cancellation
    /// scope, and QuickJS deadline. A deadline or cancellation never publishes
    /// a partially-built active wrapper, while ordinary JavaScript side
    /// effects completed before the interruption remain in the one live heap.
    pub fn evaluate_score_cancellable(
        &self,
        source: &str,
        options: &rustel_transpiler::TranspileOptions,
        budget: std::time::Duration,
        cancellation: &std::sync::atomic::AtomicBool,
    ) -> Result<rustel_transpiler::TranspileOutput, QueryError> {
        let (output, _, settings) = self.evaluate_score_cancellable_inner(
            source,
            None,
            options,
            budget,
            cancellation,
            false,
            None,
        )?;
        self.core_settings.replace_with(&settings);
        Ok(output.expect("a score with no program read is transpiled"))
    }

    /// Bounded score evaluation with atomic host effects.
    ///
    /// Unlike the source-compatible evaluator above, this owns one
    /// sample/preload/tempo transaction. It is returned only after the exact
    /// staged wrapper has published successfully; every error path discards
    /// it. The caller must apply the value with the corresponding scheduler
    /// graph generation.
    pub fn evaluate_score_with_effects_cancellable(
        &self,
        source: &str,
        options: &rustel_transpiler::TranspileOptions,
        budget: std::time::Duration,
        cancellation: &std::sync::atomic::AtomicBool,
    ) -> Result<(rustel_transpiler::TranspileOutput, ScoreEffects), QueryError> {
        let (output, effects, settings) = self.evaluate_score_cancellable_inner(
            source,
            None,
            options,
            budget,
            cancellation,
            true,
            None,
        )?;
        self.core_settings.replace_with(&settings);
        Ok((
            output.expect("a score with no program read is transpiled"),
            effects,
        ))
    }

    /// Evaluate and stage a score without publishing its native module
    /// settings.
    ///
    /// The returned snapshot selects the candidate state for probing and can
    /// be published after acceptance. The private active slot already contains
    /// the candidate wrapper and can still be restored on rejection.
    ///
    /// `program` is the program of `source`, when a reader of the score as
    /// written took it. The native tier evaluates it with no transpile, and
    /// the answer then holds no transpiler output. A program the native tier
    /// does not prove is left, and the text is transpiled.
    #[doc(hidden)]
    pub fn evaluate_score_candidate_with_effects_cancellable(
        &self,
        source: &str,
        program: Option<&rustel_transpiler::ScoreProgram>,
        options: &rustel_transpiler::TranspileOptions,
        budget: std::time::Duration,
        cancellation: &std::sync::atomic::AtomicBool,
    ) -> Result<
        (
            Option<rustel_transpiler::TranspileOutput>,
            ScoreEffects,
            rustel_core::settings::RuntimeSettings,
        ),
        QueryError,
    > {
        self.evaluate_score_cancellable_inner(
            source,
            program,
            options,
            budget,
            cancellation,
            true,
            None,
        )
    }

    /// Stage a candidate from an unpublished settings snapshot without
    /// publishing or mutating the retained seed.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_score_candidate_with_effects_cancellable_seeded(
        &self,
        source: &str,
        program: Option<&rustel_transpiler::ScoreProgram>,
        options: &rustel_transpiler::TranspileOptions,
        budget: std::time::Duration,
        cancellation: &std::sync::atomic::AtomicBool,
        seed: &rustel_core::settings::RuntimeSettings,
    ) -> Result<
        (
            Option<rustel_transpiler::TranspileOutput>,
            ScoreEffects,
            rustel_core::settings::RuntimeSettings,
        ),
        QueryError,
    > {
        self.evaluate_score_cancellable_inner(
            source,
            program,
            options,
            budget,
            cancellation,
            true,
            Some(seed),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn evaluate_score_cancellable_inner(
        &self,
        source: &str,
        program: Option<&rustel_transpiler::ScoreProgram>,
        options: &rustel_transpiler::TranspileOptions,
        budget: std::time::Duration,
        cancellation: &std::sync::atomic::AtomicBool,
        allow_score_effects: bool,
        seed: Option<&rustel_core::settings::RuntimeSettings>,
    ) -> Result<
        (
            Option<rustel_transpiler::TranspileOutput>,
            ScoreEffects,
            rustel_core::settings::RuntimeSettings,
        ),
        QueryError,
    > {
        /// Puts away the room of the literals when the evaluation ends,
        /// however it ends.
        struct LiteralRoom;
        impl Drop for LiteralRoom {
            fn drop(&mut self) {
                crate::surface::rest_mini_room();
            }
        }
        let _literal_room = LiteralRoom;
        // Fast path: when no QuickJS realm has started and no recovery seed
        // overrides settings, a pure native score cannot mutate RuntimeSettings
        // or run host effects beyond tempo. Evaluate directly without
        // snapshotting settings or arming QuickJS interrupt/heap guards.
        let mut tried_native = false;
        if self.realm.get().is_none()
            && seed.is_none()
            && program.is_some()
            && self.native_tier.get()
            && !self.bindings_installed.get()
            && !budget.is_zero()
            && !cancellation.load(std::sync::atomic::Ordering::Relaxed)
        {
            tried_native = true;
            struct PolicyGuard<'a>(&'a JsRuntime, EffectPolicy);
            impl Drop for PolicyGuard<'_> {
                fn drop(&mut self) {
                    self.0.replace_effect_policy(self.1);
                }
            }
            let policy = if allow_score_effects {
                self.score_policy()
            } else {
                EffectPolicy::NONE
            };
            let _policy_guard = PolicyGuard(self, self.replace_effect_policy(policy));
            let native = if let Some(_fast_settings) = self.core_settings.bind_default_query_fast()
            {
                self.native_score(program, Some(source))
            } else {
                self.core_settings
                    .with(|| self.native_score(program, Some(source)))
            };
            if let Some(score) = native {
                if cancellation.load(std::sync::atomic::Ordering::Relaxed) {
                    return Err(QueryError::Limit(rustel_core::QueryLimit::Cancelled));
                }
                self.clear_staged_score();
                if !self.plays_parts()
                    && let Some(offsets) = self
                        .timeline_state
                        .get()
                        .map(rustel_core::TimelineState::take)
                    && !offsets.is_empty()
                {
                    self.last_good_timeline.borrow_mut().get_or_insert(offsets);
                }
                self.evaluated_natively.set(true);
                self.publish_native(score.pattern.mark_walked());
                let effects = ScoreEffects {
                    cps: score.cps,
                    ..ScoreEffects::default()
                };
                return Ok((None, effects, self.core_settings.clone()));
            }
        }
        let candidate_settings = match seed {
            Some(seed) => self.core_settings.detached_from(seed),
            None => self.core_settings.detached_snapshot(),
        };
        let effect_policy_owner = EffectPolicyOwner::enter(self);
        let effect_transaction = EffectTransactionOwner::enter(
            self,
            if allow_score_effects {
                self.score_policy()
            } else {
                EffectPolicy::NONE
            },
        )?;

        // A job predating this score has no attributable owner. Discard it and
        // refuse before this score executes any JavaScript, matching the setup
        // turn's fail-closed ownership rule.
        let stale_jobs = self.discard_jobs();

        // `register()` writes onto the shared Pattern prototype and the score
        // scope, and both outlive the evaluation that wrote them. Give the
        // names back before the NEXT score runs, so deleting a `register`
        // line and playing again means what it says: the engine's name
        // answers again. A name of the score's own stays for later scores.
        // A runtime with no realm ran no score, so no score wrote a name.
        if allow_score_effects && self.realm.get().is_some() {
            with_ctx(self, |ctx| restore_registration_surface(&ctx))
                .map_err(|error| QueryError::Message(error.to_string()))?;
        }

        // The visuals surface borrows six global names - `shape` and `osc`
        // among them - from the moment a score calls `initHydra()`. Give them
        // back before the NEXT score runs, so removing the visuals from a file
        // also removes their hold on the names.
        #[cfg(feature = "hydra")]
        if allow_score_effects
            && self.realm.get().is_some()
            && let Some(chains) = self.hydra_chains.get().cloned()
        {
            with_ctx(self, |ctx| {
                crate::install::restore_hydra_surface(&ctx, &chains)
            })
            .map_err(|error| QueryError::Message(error.to_string()))?;
        }
        if budget.is_zero() {
            return Err(QueryError::Message(
                "score evaluation budget must be greater than zero".into(),
            ));
        }
        if cancellation.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(QueryError::Limit(rustel_core::QueryLimit::Cancelled));
        }
        if stale_jobs > 0 {
            return Err(QueryError::Limit(rustel_core::QueryLimit::JsPendingJobs));
        }

        // A program that a reader of the score took builds first. It runs no
        // script, so it writes nothing on the surface, and a score it builds
        // needs no transpile.
        let mut native = if tried_native {
            None
        } else {
            candidate_settings.with(|| {
                let _published_owner = self.core_settings.bind();
                self.native_score(program, Some(source))
            })
        };
        // This is intentionally outside both the deadline and heap boundary:
        // the Rust transpiler neither executes on the QuickJS heap nor has a
        // cancellable/fuelled parser yet. The API's claim stops at synchronous
        // QuickJS execution.
        let output = match native {
            Some(_) => None,
            None => {
                let output = self
                    .transpile_score(source, options)
                    .map_err(QueryError::Message)?;
                self.record_surface_writes(&output.surface_writes);
                Some(output)
            }
        };

        struct CancellationGuard<'a> {
            slot: std::rc::Rc<Cell<Option<*const std::sync::atomic::AtomicBool>>>,
            previous: Option<*const std::sync::atomic::AtomicBool>,
            _borrow: std::marker::PhantomData<&'a std::sync::atomic::AtomicBool>,
        }
        impl Drop for CancellationGuard<'_> {
            fn drop(&mut self) {
                self.slot.set(self.previous);
            }
        }

        let bridge = self.bridge();
        bridge.cancelled.set(false);
        let previous = bridge
            .cancel_flag
            .replace(Some(cancellation as *const std::sync::atomic::AtomicBool));
        let _cancellation_guard = CancellationGuard {
            slot: bridge.cancel_flag.clone(),
            previous,
            _borrow: std::marker::PhantomData,
        };
        struct StagedScoreGuard<'a>(&'a JsRuntime);
        impl Drop for StagedScoreGuard<'_> {
            fn drop(&mut self) {
                self.0.clear_staged_score();
            }
        }
        self.clear_staged_score();
        self.evaluated_natively.set(false);
        let _staged_score_guard = StagedScoreGuard(self);
        let millis = budget.as_millis().min(u128::from(u64::MAX)) as u64;
        let evaluation = candidate_settings.with(|| {
            self.with_deadline(budget, || {
                let staged = self.with_heap_boundary(|| {
                    // The transpiler reads the program that a reader of the
                    // score took, so a program the native tier left is not
                    // built a second time.
                    if program.is_none()
                        && let Some(output) = &output
                    {
                        let _published_owner = self.core_settings.bind();
                        native = self.native_score(output.program.as_ref(), None);
                    }
                    if let (None, Some(output)) = (&native, &output) {
                        // JavaScript evaluates the score, on the whole surface.
                        // An installation seals the gate, so the score's own
                        // surface writes are recorded again after it.
                        self.ensure_surface().map_err(QueryError::Message)?;
                        self.record_surface_writes(&output.surface_writes);
                    }
                    // Forking the voicing registry reads enumerable properties
                    // from score-controlled objects. A getter can run arbitrary
                    // JavaScript, so candidate setup shares the score deadline.
                    self.begin_slider_candidate().map_err(QueryError::Message)?;
                    self.begin_voicing_candidate()
                        .map_err(QueryError::Message)?;
                    let _published_owner = self.core_settings.bind();
                    match (native.take(), &output) {
                        (Some(score), _) => {
                            let staged = self.stage_native(score);
                            if self.plays_parts() {
                                self.restore_last_good_timeline();
                            }
                            staged
                        }
                        (None, Some(output)) => {
                            self.execute_score(&output.output, &output.line_map, true)
                        }
                        (None, None) => Err(QueryError::Message(
                            "a score with no native graph was not transpiled".into(),
                        )),
                    }
                });
                if bridge.cancelled.get() {
                    Err(QueryError::Limit(rustel_core::QueryLimit::Cancelled))
                } else if self.was_interrupted() {
                    Err(QueryError::Limit(rustel_core::QueryLimit::JsCpuDeadline {
                        millis,
                    }))
                } else {
                    match staged {
                        // Resource ownership remains dominant over a policy latch
                        // raised in the same score turn.
                        Err(QueryError::Limit(limit)) => Err(QueryError::Limit(limit)),
                        staged => {
                            if let Some(policy) = effect_policy_owner.policy() {
                                return Err(QueryError::Policy(policy));
                            }
                            staged?;
                            self.commit_staged_score(millis)
                        }
                    }
                }
            })
        });
        self.check_lowered_surface();
        if let Err(error) = evaluation {
            self.discard_slider_candidate();
            self.discard_voicing_candidate();
            self.restore_last_good_timeline();
            self.restore_last_good_gain_curve();
            return Err(error);
        }
        if let Err(error) = self.commit_score_candidates() {
            self.discard_slider_candidate();
            self.discard_voicing_candidate();
            return Err(QueryError::Message(error));
        }
        Ok((output, effect_transaction.finish(), candidate_settings))
    }

    /// Transpile and evaluate a source expression, installing its native
    /// wrapper as the active graph. Evaluation occurs in the existing heap,
    /// so ordinary JavaScript side effects survive a later throw. Native
    /// module settings are candidate state and publish only with the graph.
    ///
    /// This legacy API intentionally preserves its existing unbounded
    /// semantics. Product callers that execute untrusted source should use
    /// [`Self::evaluate_score_cancellable`].
    pub fn evaluate_score(
        &self,
        source: &str,
        options: &rustel_transpiler::TranspileOptions,
    ) -> Result<rustel_transpiler::TranspileOutput, String> {
        self.ensure_surface()?;
        let candidate_settings = self.core_settings.detached_snapshot();
        let effect_policy_owner = EffectPolicyOwner::enter(self);
        let _effect_transaction =
            EffectTransactionOwner::enter(self, EffectPolicy::NONE).map_err(|e| e.to_string())?;
        let output = self.transpile_score(source, options)?;
        self.record_surface_writes(&output.surface_writes);
        self.begin_slider_candidate()?;
        if let Err(error) = self.begin_voicing_candidate() {
            self.discard_slider_candidate();
            self.discard_voicing_candidate();
            return Err(error);
        }
        let evaluated = candidate_settings.with(|| {
            let _published_owner = self.core_settings.bind();
            self.execute_score(&output.output, &output.line_map, false)
        });
        self.check_lowered_surface();
        let evaluated = evaluated.map_err(|error| error.to_string());
        let policy = effect_policy_owner.policy();
        match (evaluated, policy) {
            (_, Some(policy)) => {
                self.discard_slider_candidate();
                self.discard_voicing_candidate();
                self.restore_last_good_timeline();
                self.restore_last_good_gain_curve();
                Err(policy)
            }
            (Err(error), None) => {
                self.discard_slider_candidate();
                self.discard_voicing_candidate();
                self.restore_last_good_timeline();
                self.restore_last_good_gain_curve();
                Err(error)
            }
            (Ok(()), None) => {
                if let Err(error) = self.commit_score_candidates() {
                    self.discard_slider_candidate();
                    self.discard_voicing_candidate();
                    return Err(error);
                }
                self.core_settings.replace_with(&candidate_settings);
                Ok(output)
            }
        }
    }
}
