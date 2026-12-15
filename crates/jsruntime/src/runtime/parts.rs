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
    playing: Table,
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

/// The graph that plays `table`. Each hap names its part: see
/// [`Pattern::with_score_part`].
fn stack_of(table: &Table) -> Pattern {
    let mut tagged = table
        .iter()
        .map(|(part, graph)| graph.with_score_part(*part));
    match table.len() {
        0 => rustel_core::silence(),
        1 => tagged.next().expect("one part"),
        _ => rustel_core::stack(tagged.collect()),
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
        // graphs are shared handles.
        let mut table = self.parts.borrow().playing.clone();
        let playing = table.len();
        let at = table.binary_search_by_key(&key, |(part, _)| *part);
        apply(&mut table, at, graph.map(|graph| (key, graph)));
        let stack = stack_of(&table);
        self.parts.borrow_mut().staged = Some(table);
        // A runtime with no realm holds no wrapper of any part.
        if self.realm.get().is_none() {
            self.publish_native(stack);
            return Ok(false);
        }
        with_ctx_running_no_script(self, |ctx| -> rquickjs::Result<bool> {
            let active = host_active(&ctx)?;
            let own = if from_slot {
                wrapper_of(active.get(0))
            } else {
                None
            };
            let in_play = host_parts(&ctx)?.get::<rquickjs::Value>(0)?.into_array();
            let mut wrappers: Vec<_> = (0..playing)
                .map(|index| {
                    in_play
                        .as_ref()
                        .and_then(|in_play| wrapper_of(in_play.get(index)))
                })
                .collect();
            apply(&mut wrappers, at, joins.then_some(own));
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
            let sidecars: Vec<Sidecar> = wrappers
                .iter()
                .flatten()
                .map(|wrapper| Sidecar::of(&wrapper.borrow()))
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
    }

    /// The install of the staged part went in play: its table and wrappers
    /// are the parts in play.
    pub fn commit_part(&self) {
        let Some(table) = self.parts.borrow_mut().staged.take() else {
            return;
        };
        self.parts.borrow_mut().playing = table;
        if self.realm.get().is_none() {
            return;
        }
        with_ctx_running_no_script(self, |ctx| {
            let (Ok(in_play), Ok(staged)) = (host_parts(&ctx), host_part_candidate(&ctx)) else {
                return;
            };
            // Each write replaces an element that exists, so it allocates
            // nothing and cannot be refused.
            let wrappers = staged
                .get::<rquickjs::Value>(0)
                .unwrap_or_else(|_| rquickjs::Value::new_undefined(ctx.clone()));
            let _ = in_play.set(0, wrappers);
            let _ = staged.as_object().set("length", 0);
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
        });
    }

    /// Whether a stack of parts plays in the active slot.
    pub fn plays_parts(&self) -> bool {
        !self.parts.borrow().playing.is_empty()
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
