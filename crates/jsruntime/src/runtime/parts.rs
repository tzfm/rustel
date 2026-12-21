//! Score parts: texts that evaluate apart and play together as one stack.
//!
//! The parts table keeps the build of the last good text of each part: its
//! graph, and in the realm the wrapper that keeps the callbacks of that graph
//! alive while other parts evaluate. The active slot plays the stack of every
//! part, in key order.
//!
//! One install changes one part. The staged table and its wrappers are made
//! in full before the probe, so the commit only swaps them in:
//!
//! ```text
//! evaluate the text   active slot: the build of the text
//! stage_part          active slot: the stack     staged: table + wrappers
//! commit_part         in play: the staged table and wrappers
//! discard_part        staged goes, the caller restores the last good stack
//! ```

use super::*;

/// What a part plays after an install: see [`JsRuntime::stage_part`].
pub enum PartBuild {
    /// The build that the evaluation of the part put in the active slot.
    /// Its wrapper there, when it has one, keeps its callbacks alive.
    Active(Pattern),
    /// A build with no callback and no place in the active slot: a
    /// mini-notation score, or the silence of a text with no pattern.
    Detached(Pattern),
    /// Nothing: the part leaves the stack.
    Removed,
}

/// The graph of each part, in key order. The wrapper of entry `i`, when its
/// build has one, is at index `i` of the array that goes with the table.
type Table = Vec<(u64, Pattern)>;

/// The parts in play and the table that one install stages.
#[derive(Default)]
pub(super) struct Parts {
    pub(super) playing: Table,
    staged: Option<Table>,
}

/// Put `change` at `at`, the place of its key in an ordered table: an entry
/// replaces or joins, and `None` removes the entry.
fn apply<T>(entries: &mut Vec<T>, at: Result<usize, usize>, change: Option<T>) {
    match (at, change) {
        (Ok(index), Some(entry)) => entries[index] = entry,
        (Err(index), Some(entry)) => entries.insert(index, entry),
        (Ok(index), None) => {
            entries.remove(index);
        }
        (Err(_), None) => {}
    }
}

/// The graph that plays `table`. Each entry already names its part: see
/// [`Pattern::with_score_part`].
fn stack_of(table: &Table) -> Pattern {
    match table.as_slice() {
        [] => rustel_core::silence(),
        [(_, graph)] => graph.clone(),
        entries => rustel_core::stack(entries.iter().map(|(_, graph)| graph.clone()).collect()),
    }
}

fn wrapper_of<'js>(
    value: rquickjs::Result<rquickjs::Value<'js>>,
) -> Option<rquickjs::Class<'js, NativePatternWrapper<'js>>> {
    rquickjs::Class::<NativePatternWrapper>::from_value(&value.ok()?).ok()
}

impl JsRuntime {
    /// Stage `build` as part `key` and put the stack of every part, with
    /// that change, in the active slot, where the probe and the commit of
    /// the install read it. True when the stack is a wrapper of the realm,
    /// whose callbacks the query host answers.
    pub fn stage_part(&self, key: u64, build: PartBuild) -> Result<bool, QueryError> {
        // The memo describes the build of one text in the active slot. The
        // stack takes its place, so a later text must not reuse it.
        let _ = self.native_memo.take();
        let (graph, from_slot) = match build {
            PartBuild::Active(graph) => (Some(graph), true),
            PartBuild::Detached(graph) => (Some(graph), false),
            PartBuild::Removed => (None, false),
        };
        let joins = graph.is_some();
        // The staged table is a copy of the table in play with one change,
        // so a failed install leaves the table in play as it was. Its
        // graphs are shared handles tagged once with their part key.
        let mut table = self.parts.borrow().playing.clone();
        let playing = table.len();
        let at = table.binary_search_by_key(&key, |(part, _)| *part);
        apply(
            &mut table,
            at,
            graph.map(|graph| (key, graph.with_score_part(key))),
        );
        let stack = stack_of(&table);
        self.parts.borrow_mut().staged = Some(table);
        // A runtime with no realm holds no wrapper or slider of any part.
        if self.realm.get().is_none() {
            self.publish_native(stack);
            return Ok(false);
        }
        let has_native_active = self.native_active.borrow().is_some();
        self.with_heap_boundary(|| {
            with_ctx_running_no_script(self, |ctx| -> rquickjs::Result<bool> {
                let active = host_active(&ctx)?;
                let own = if from_slot {
                    wrapper_of(active.get(0))
                        .filter(|wrapper| !Sidecar::of(&wrapper.borrow()).is_empty())
                } else {
                    None
                };
                let own_sliders = if from_slot && !has_native_active {
                    let sets = host_slider_sets(&ctx)?;
                    let values: rquickjs::Value = sets.get(1)?;
                    let bindings: rquickjs::Value = sets.get(4)?;
                    if values.is_object() && bindings.is_object() {
                        let pair = rquickjs::Array::new(ctx.clone())?;
                        pair.as_object().set_prototype(None)?;
                        pair.set(0, values)?;
                        pair.set(1, bindings)?;
                        Some(pair)
                    } else {
                        None
                    }
                } else {
                    None
                };
                let in_play = host_parts(&ctx)?.get::<rquickjs::Value>(0)?.into_array();
                let mut wrappers: Vec<_> = (0..playing)
                    .map(|index| {
                        in_play
                            .as_ref()
                            .and_then(|in_play| wrapper_of(in_play.get(index)))
                            .filter(|wrapper| !Sidecar::of(&wrapper.borrow()).is_empty())
                    })
                    .collect();
                apply(&mut wrappers, at, joins.then_some(own));
                let in_play_sliders = host_part_sliders(&ctx)?
                    .get::<rquickjs::Value>(0)?
                    .into_array();
                let mut sliders: Vec<_> = (0..playing)
                    .map(|index| {
                        in_play_sliders.as_ref().and_then(|in_play| {
                            in_play.get::<rquickjs::Value>(index).ok()?.into_array()
                        })
                    })
                    .collect();
                apply(&mut sliders, at, joins.then_some(own_sliders));
                // Host storage that score code never sees: with no prototype, no
                // indexed setter of a score can observe the writes.
                let staged = rquickjs::Array::new(ctx.clone())?;
                staged.as_object().set_prototype(None)?;
                for (index, wrapper) in wrappers.iter().enumerate() {
                    if let Some(wrapper) = wrapper {
                        staged.set(index, wrapper.clone())?;
                    }
                }
                host_part_candidate(&ctx)?.set(0, staged)?;
                let staged_sliders = rquickjs::Array::new(ctx.clone())?;
                staged_sliders.as_object().set_prototype(None)?;
                for (index, pair) in sliders.iter().enumerate() {
                    if let Some(pair) = pair {
                        staged_sliders.set(index, pair.clone())?;
                    }
                }
                host_part_sliders_candidate(&ctx)?.set(0, staged_sliders)?;
                let sidecars: Vec<Sidecar> = wrappers
                    .iter()
                    .flatten()
                    .map(|wrapper| Sidecar::of(&wrapper.borrow()))
                    .filter(|sidecar| !sidecar.is_empty())
                    .collect();
                if sidecars.is_empty() {
                    self.publish_native(stack);
                    return Ok(false);
                }
                active.set(0, derive_wrapper(ctx.clone(), stack, &sidecars)?)?;
                self.set_native_active(None);
                Ok(true)
            })
            .map_err(|error| QueryError::Message(error.to_string()))
        })
    }

    /// The install of the staged part went in play: its table and wrappers
    /// are the parts in play.
    pub fn commit_part(&self) {
        let Some(table) = self.parts.borrow_mut().staged.take() else {
            return;
        };
        let playing_len = table.len();
        self.parts.borrow_mut().playing = table;
        if self.realm.get().is_none() {
            return;
        }
        with_ctx_running_no_script(self, |ctx| {
            if let (Ok(in_play), Ok(staged)) = (host_parts(&ctx), host_part_candidate(&ctx)) {
                // Each write replaces an element that exists, so it allocates
                // nothing and cannot be refused.
                let wrappers = staged
                    .get::<rquickjs::Value>(0)
                    .unwrap_or_else(|_| rquickjs::Value::new_undefined(ctx.clone()));
                let _ = in_play.set(0, wrappers);
                let _ = staged.as_object().set("length", 0);
            }
            if let (Ok(in_play), Ok(staged)) =
                (host_part_sliders(&ctx), host_part_sliders_candidate(&ctx))
            {
                let sliders = staged
                    .get::<rquickjs::Value>(0)
                    .unwrap_or_else(|_| rquickjs::Value::new_undefined(ctx.clone()));
                let _ = in_play.set(0, sliders.clone());
                let _ = staged.as_object().set("length", 0);
                // Keep the primary slider slots pointing at a live part when
                // the previously active part left or became native.
                if let Some(array) = sliders.into_array()
                    && let Ok(sets) = host_slider_sets(&ctx)
                    && let Ok(active_values) = sets.get::<rquickjs::Value>(0)
                {
                    let mut active_still_in_play = false;
                    let mut fallback: Option<(rquickjs::Value, rquickjs::Value)> = None;
                    for index in 0..playing_len {
                        let Some(pair) = array
                            .get::<rquickjs::Value>(index)
                            .ok()
                            .and_then(rquickjs::Value::into_array)
                        else {
                            continue;
                        };
                        let (Ok(values), Ok(bindings)) = (
                            pair.get::<rquickjs::Value>(0),
                            pair.get::<rquickjs::Value>(1),
                        ) else {
                            continue;
                        };
                        if crate::js_util::strict_equal(&ctx, &active_values, &values) {
                            active_still_in_play = true;
                            break;
                        }
                        fallback = Some((values, bindings));
                    }
                    if !active_still_in_play && let Some((values, bindings)) = fallback {
                        let _ = sets.set(0, values.clone());
                        let _ = sets.set(1, values);
                        let _ = sets.set(3, bindings.clone());
                        let _ = sets.set(4, bindings);
                    }
                }
            }
        });
    }

    /// The install of the staged part failed: its table and wrappers go.
    /// The caller restores the last good stack to the active slot.
    pub fn discard_part(&self) {
        if self.parts.borrow_mut().staged.take().is_none() || self.realm.get().is_none() {
            return;
        }
        with_ctx_running_no_script(self, |ctx| {
            if let Ok(staged) = host_part_candidate(&ctx) {
                let _ = staged.as_object().set("length", 0);
            }
            if let Ok(staged) = host_part_sliders_candidate(&ctx) {
                let _ = staged.as_object().set("length", 0);
            }
        });
    }

    /// End the parts: the table and the wrappers it kept let go. The active
    /// slot keeps what it plays, and the next part starts a new stack.
    pub fn clear_parts(&self) {
        {
            let mut parts = self.parts.borrow_mut();
            if parts.playing.is_empty() && parts.staged.is_none() {
                return;
            }
            *parts = Parts::default();
        }
        if self.realm.get().is_none() {
            return;
        }
        with_ctx_running_no_script(self, |ctx| {
            if let Ok(in_play) = host_parts(&ctx) {
                let _ = in_play.set(0, rquickjs::Value::new_null(ctx.clone()));
            }
            if let Ok(staged) = host_part_candidate(&ctx) {
                let _ = staged.as_object().set("length", 0);
            }
            if let Ok(in_play) = host_part_sliders(&ctx) {
                let _ = in_play.set(0, rquickjs::Value::new_null(ctx.clone()));
            }
            if let Ok(staged) = host_part_sliders_candidate(&ctx) {
                let _ = staged.as_object().set("length", 0);
            }
        });
    }

    /// Whether a stack of parts plays in the active slot.
    pub fn plays_parts(&self) -> bool {
        !self.parts.borrow().playing.is_empty()
    }

    /// Whether a staged part table still has at least one part.
    pub fn staged_parts_non_empty(&self) -> bool {
        self.parts
            .borrow()
            .staged
            .as_ref()
            .is_some_and(|table| !table.is_empty())
    }

    /// Whether part `key` plays in the stack.
    pub fn plays_part(&self, key: u64) -> bool {
        self.parts
            .borrow()
            .playing
            .binary_search_by_key(&key, |(part, _)| *part)
            .is_ok()
    }
}
