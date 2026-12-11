/*
context_keys.rs - the context keys a hap carries besides its locations
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! The context keys of a hap besides its locations: `scale`, `edoSize`,
//! `scaleDefinition`, `tags` and `logLine`.
//!
//! Most haps carry none of them, so the keys sit behind one shared pointer
//! that a clone copies. A change copies them first.

use crate::{CallbackId, PickLookup, Value};
use std::cell::RefCell;
use std::fmt;
use std::num::NonZeroUsize;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;
use std::sync::Arc;

/// When a pattern's JavaScript schedule callback runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScheduleHookKind {
    /// `.onSchedule(fn, dominant?)`: called when an onset is scheduled with
    /// `(hap, time, cps)`.
    Schedule,
    /// `.onTrigger(fn, dominant?)`: legacy alias calling
    /// `(hap, currentTime, cps, targetTime)`.
    Trigger,
    /// `.onTriggerTime(fn)`: called when playback reaches the onset's trigger
    /// time with `(hap)`.
    TriggerTime,
}

/// A JavaScript callback attached to a hap by `.onSchedule()`, `.onTrigger()`,
/// or `.onTriggerTime()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ScheduleHook {
    pub callback: CallbackId,
    pub kind: ScheduleHookKind,
    pub dominant: bool,
}

type MergeSlot = (ContextKeys, ContextKeys, ContextKeys);

struct MergeCache {
    next: usize,
    slots: [Option<MergeSlot>; 4],
}

impl MergeCache {
    const fn new() -> Self {
        Self {
            next: 0,
            slots: [None, None, None, None],
        }
    }
}

thread_local! {
    /// Per-query 4-slot cache for `ContextKeys::merge`, cleared when the
    /// outermost query exits so zero bytes stay held between queries.
    static MERGE_CACHE: RefCell<MergeCache> = const { RefCell::new(MergeCache::new()) };
}

#[cold]
#[inline(never)]
pub(crate) fn clear_query_merge_cache() {
    let _ = MERGE_CACHE.try_with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.next = 0;
        cache.slots = [None, None, None, None];
    });
}

const fn make_empty_keys() -> Keys {
    Keys {
        scale: None,
        edo_size: None,
        scale_definition: None,
        tags: None,
        log_line: None,
        ui_theme: None,
        schedule_hooks: None,
        live_controls: [0; 4],
        slider_binding: 0,
        ui_visuals: 0,
        lane: None,
        score_part: None,
        pick_lookup: None,
    }
}

static LANE_ONLY_KEYS: [Keys; 64] = {
    let mut arr = [const { make_empty_keys() }; 64];
    let mut i = 0usize;
    while i < 64 {
        arr[i].lane = Some(i as u32);
        i += 1;
    }
    arr
};

static UI_VISUAL_MASK_KEYS: [Keys; 64] = {
    let mut arr = [const { make_empty_keys() }; 64];
    let mut i = 0usize;
    while i < 64 {
        arr[i].ui_visuals = i as u64;
        i += 1;
    }
    arr
};

static UI_VISUAL_SINGLE_KEYS: [Keys; 64] = {
    let mut arr = [const { make_empty_keys() }; 64];
    let mut i = 0usize;
    while i < 64 {
        arr[i].ui_visuals = 1u64 << i;
        i += 1;
    }
    arr
};

#[inline(always)]
fn cached_lane_only(lane: u32) -> Option<&'static Keys> {
    let slot = usize::try_from(lane).ok().filter(|&slot| slot < 64)?;
    Some(&LANE_ONLY_KEYS[slot])
}

#[inline(always)]
fn cached_ui_visual_mask(mask: u64) -> Option<&'static Keys> {
    if mask == 0 {
        return None;
    }
    if mask < 64 {
        return Some(&UI_VISUAL_MASK_KEYS[mask as usize]);
    }
    if mask.is_power_of_two() {
        return Some(&UI_VISUAL_SINGLE_KEYS[mask.trailing_zeros() as usize]);
    }
    None
}

/// Copyable raw representation of a copy-trivial [`ContextKeys`] handle
/// (`None` for empty, or an odd-tagged immortal `&'static Keys`).
pub(crate) type RawTrivialKeys = Option<NonNull<Keys>>;

/// Compact pointer-sized handle for a hap's [`Keys`]:
/// - `None`: empty (no keys set)
/// - `Some(ptr | 1)` (odd): immortal `&'static Keys` (zero-atomic clone & drop)
/// - `Some(even ptr)`: owned `Arc::into_raw(Arc<Keys>)`
pub(crate) struct ContextKeys(Option<NonNull<Keys>>);

const _: () = {
    assert!(std::mem::size_of::<ContextKeys>() == std::mem::size_of::<usize>());
    assert!(std::mem::align_of::<Keys>() >= 2);
};

// SAFETY: `Keys` is `Send + Sync`; `ContextKeys` holds either `None`, an immortal
// `&'static Keys`, or an owned `Arc<Keys>` pointer.
unsafe impl Send for ContextKeys {}
unsafe impl Sync for ContextKeys {}

impl Default for ContextKeys {
    #[inline(always)]
    fn default() -> Self {
        Self::NONE
    }
}

impl Clone for ContextKeys {
    #[inline(always)]
    fn clone(&self) -> Self {
        if let Some(ptr) = self.0
            && (ptr.addr().get() & 1) == 0
        {
            // SAFETY: non-null even pointer owns a live `Arc<Keys>` for `&self`.
            unsafe { Arc::increment_strong_count(ptr.as_ptr().cast_const()) };
        }
        Self(self.0)
    }
}

impl Drop for ContextKeys {
    #[inline(always)]
    fn drop(&mut self) {
        if let Some(ptr) = self.0
            && (ptr.addr().get() & 1) == 0
        {
            // SAFETY: non-null even pointer owns one strong count from `Arc::into_raw`.
            unsafe { drop(Arc::from_raw(ptr.as_ptr().cast_const())) };
        }
    }
}

impl fmt::Debug for ContextKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ContextKeys").field(&self.as_ref()).finish()
    }
}

/// Panic-safe mutable guard over a uniquely owned `Arc<Keys>` inside [`ContextKeys`].
pub(crate) struct KeysEditGuard<'a> {
    slot: &'a mut ContextKeys,
    arc: Option<Arc<Keys>>,
}

impl Deref for KeysEditGuard<'_> {
    type Target = Keys;

    #[inline(always)]
    fn deref(&self) -> &Keys {
        self.arc.as_ref().expect("live edit guard")
    }
}

impl DerefMut for KeysEditGuard<'_> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Keys {
        Arc::make_mut(self.arc.as_mut().expect("live edit guard"))
    }
}

impl Drop for KeysEditGuard<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        if let Some(arc) = self.arc.take() {
            self.slot.0 = Some(ContextKeys::arc_to_nonnull(arc));
        }
    }
}

impl ContextKeys {
    /// No key: what a hap holds that nothing gave keys to.
    pub(crate) const NONE: Self = Self(None);

    #[inline(always)]
    pub(crate) fn is_none(&self) -> bool {
        self.0.is_none()
    }

    /// Whether cloning and dropping this handle requires zero atomic traffic
    /// (empty or immortal static entry).
    #[inline(always)]
    pub(crate) fn is_copy_trivial(&self) -> bool {
        self.0.is_none_or(|p| (p.addr().get() & 1) != 0)
    }

    /// Raw representation for a trivial (`is_copy_trivial`) handle.
    #[inline(always)]
    pub(crate) fn raw_trivial(&self) -> RawTrivialKeys {
        debug_assert!(self.is_copy_trivial());
        self.0
    }

    /// Reconstruct a trivial handle from [`Self::raw_trivial`].
    ///
    /// # Safety
    /// `raw` must have been returned by [`Self::raw_trivial`] (either `None` or a
    /// tagged `&'static Keys`).
    #[inline(always)]
    pub(crate) unsafe fn from_raw_trivial(raw: RawTrivialKeys) -> Self {
        debug_assert!(raw.is_none_or(|p| (p.addr().get() & 1) != 0));
        Self(raw)
    }

    /// Zero-branch, zero-atomic clone when [`Self::is_copy_trivial`] is known true.
    ///
    /// # Safety
    /// Caller must have verified `self.is_copy_trivial()`.
    #[inline(always)]
    pub(crate) unsafe fn clone_trivial_unchecked(&self) -> Self {
        debug_assert!(self.is_copy_trivial());
        Self(self.0)
    }

    #[inline(always)]
    fn from_static(keys: &'static Keys) -> Self {
        const TAG: NonZeroUsize = NonZeroUsize::new(1).unwrap();
        Self(Some(NonNull::from(keys).map_addr(|a| a | TAG)))
    }

    #[inline(always)]
    fn as_ref(&self) -> Option<&Keys> {
        let ptr = self.0?;
        if (ptr.addr().get() & 1) != 0 {
            // SAFETY: odd tagged pointer preserves provenance of an immortal `&'static Keys`.
            Some(unsafe { &*ptr.as_ptr().map_addr(|a| a & !1) })
        } else {
            // SAFETY: non-null even pointer came from `Arc::into_raw` and is live for `&self`.
            Some(unsafe { ptr.as_ref() })
        }
    }

    #[inline(always)]
    fn raw_ptr_eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

#[derive(Clone, Default)]
pub(crate) struct Keys {
    /// `hap.context.scale`: set by `.scale()`, read by `.scaleTranspose()`.
    pub(crate) scale: Option<Arc<str>>,
    /// `hap.context.edoSize`: set by xen's `.xen()`/`.edo()`, read by
    /// `.ftrans()`.
    pub(crate) edo_size: Option<f64>,
    /// `hap.context.scaleDefinition`, as `edoScale` tagged it. The JSON a
    /// callback sees matches the raw argument object.
    pub(crate) scale_definition: Option<Arc<Value>>,
    /// `hap.context.tags`: appended by `.tag()`, read by `hap.hasTag()`
    /// inside a `filter`. A tag list is shared, never changed in place.
    pub(crate) tags: Option<Arc<[Arc<str>]>>,
    /// `hap.context.logLine`: the text `.log()` prints when the hap
    /// triggers.
    ///
    /// It rides the context rather than the value because a value is what a
    /// score means: `"0 1".log()` carries a bare number, and adding a key to
    /// it would make the pattern mean something else. The formatter runs
    /// when the hap is made. Only the printing waits for the onset.
    pub(crate) log_line: Option<Arc<str>>,
    /// Studio theme name requested by `.theme(...)` for this hap.
    pub(crate) ui_theme: Option<Arc<str>>,
    /// JavaScript callbacks attached by `.onSchedule()`, `.onTrigger()`, or
    /// `.onTriggerTime()`. Stored in context so `hap.value` is never altered.
    pub(crate) schedule_hooks: Option<Arc<[ScheduleHook]>>,
    /// Direct live slider bindings: gain, low-pass cutoff, low-pass
    /// resonance, then the direct FM route's index. Zero is unbound.
    /// These are host tokens, never score values or source-location guesses.
    pub(crate) live_controls: [u64; 4],
    pub(crate) slider_binding: u64,
    pub(crate) ui_visuals: u64,
    /// Stable score lane id attached when opt-in lane tracking is active.
    pub(crate) lane: Option<u32>,
    /// The score part whose text made the hap, when parts play together.
    pub(crate) score_part: Option<u64>,
    /// Exact JavaScript lookup shape (holes, length, enumerable keys) when the
    /// visible value alone cannot represent it. Nested Patterns also live in
    /// `value`; this side channel is shape metadata, not their only owner.
    pub(crate) pick_lookup: Option<Arc<PickLookup>>,
}

impl fmt::Debug for Keys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Keys")
            .field("scale", &self.scale)
            .field("edo_size", &self.edo_size)
            .field("scale_definition", &self.scale_definition)
            .field("tags", &self.tags)
            .field("log_line", &self.log_line)
            .field("ui_theme", &self.ui_theme)
            .field("schedule_hooks", &self.schedule_hooks)
            .field("live_controls", &self.live_controls)
            .field("slider_binding", &self.slider_binding)
            .field("ui_visuals", &self.ui_visuals)
            .field("lane", &self.lane)
            .field("score_part", &self.score_part)
            .field("pick_lookup", &self.pick_lookup.is_some())
            .finish()
    }
}

static NO_KEYS: Keys = Keys {
    scale: None,
    edo_size: None,
    scale_definition: None,
    tags: None,
    log_line: None,
    ui_theme: None,
    schedule_hooks: None,
    live_controls: [0; 4],
    slider_binding: 0,
    ui_visuals: 0,
    lane: None,
    score_part: None,
    pick_lookup: None,
};

fn merge_schedule_hooks(
    first: &Option<Arc<[ScheduleHook]>>,
    second: &Option<Arc<[ScheduleHook]>>,
) -> Option<Arc<[ScheduleHook]>> {
    match (first, second) {
        (None, None) => None,
        (Some(a), None) => Some(Arc::clone(a)),
        (None, Some(b)) => Some(Arc::clone(b)),
        (Some(a), Some(b)) => {
            if Arc::ptr_eq(a, b) || a.as_ref() == b.as_ref() {
                return Some(Arc::clone(a));
            }
            const MAX_SCHEDULE_HOOKS_PER_HAP: usize = 32;
            let mut merged =
                Vec::with_capacity((a.len() + b.len()).min(MAX_SCHEDULE_HOOKS_PER_HAP));
            merged.extend_from_slice(a);
            for &hook in b.iter() {
                if merged.len() >= MAX_SCHEDULE_HOOKS_PER_HAP {
                    break;
                }
                merged.push(hook);
            }
            Some(Arc::from(merged))
        }
    }
}

fn same_pick_lookup(a: &Option<Arc<PickLookup>>, b: &Option<Arc<PickLookup>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        _ => false,
    }
}

/// Persistent 16-slot node-level cache mapping shared input keys to visual-tagged keys.
pub(crate) type UiVisualCache = [std::sync::OnceLock<(ContextKeys, ContextKeys)>; 16];

impl ContextKeys {
    /// `keys`, sharing nothing when no key is set and reusing immortal static
    /// entries for single lane or visual-only keys.
    pub(crate) fn of(keys: Keys) -> Self {
        if keys.is_empty() {
            return Self::NONE;
        }
        if keys.is_lane_only()
            && let Some(lane) = keys.lane
            && let Some(cached) = cached_lane_only(lane)
        {
            return Self::from_static(cached);
        }
        if keys.is_ui_visuals_only()
            && let Some(cached) = cached_ui_visual_mask(keys.ui_visuals)
        {
            return Self::from_static(cached);
        }
        Self::from_arc(Arc::new(keys))
    }

    /// Borrow the underlying `Arc<Keys>` when this handle owns a heap-allocated
    /// `Arc` (returning `None` for empty or already-canonical static entries).
    #[inline]
    pub(crate) fn with_arc<R>(&self, f: impl FnOnce(&Arc<Keys>) -> R) -> Option<R> {
        let ptr = self.0?;
        if (ptr.addr().get() & 1) != 0 {
            return None;
        }
        // SAFETY: non-null even pointer owns a live `Arc<Keys>` for `&self`;
        // `ManuallyDrop` borrows it without altering its strong count.
        let arc = std::mem::ManuallyDrop::new(unsafe { Arc::from_raw(ptr.as_ptr().cast_const()) });
        Some(f(&arc))
    }

    #[inline(always)]
    fn arc_to_nonnull(keys: Arc<Keys>) -> NonNull<Keys> {
        let raw = Arc::into_raw(keys).cast_mut();
        debug_assert!((raw.addr() & 1) == 0);
        // SAFETY: `Arc::into_raw` always returns a non-null pointer.
        unsafe { NonNull::new_unchecked(raw) }
    }

    #[inline]
    pub(crate) fn from_arc(keys: Arc<Keys>) -> Self {
        Self(Some(Self::arc_to_nonnull(keys)))
    }

    #[inline]
    pub(crate) fn arc_ptr(&self) -> usize {
        self.0.map_or(0, |p| p.addr().get() & !1)
    }

    #[inline]
    pub(crate) fn can_intern(&self) -> bool {
        self.as_ref().is_none_or(|k| {
            k.scale_definition.is_none() && k.pick_lookup.is_none() && k.schedule_hooks.is_none()
        })
    }

    /// Whether no key is set, so these share and own nothing.
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    /// Whether no live binding, visual bit, or lookup shape is carried here.
    #[inline]
    pub(crate) fn has_only_context_keys(&self) -> bool {
        self.as_ref().is_none_or(Keys::has_only_context_keys)
    }

    #[inline]
    pub(crate) fn get(&self) -> &Keys {
        self.as_ref().unwrap_or(&NO_KEYS)
    }

    /// The keys to change, copied first when shared or static.
    pub(crate) fn edit(&mut self) -> KeysEditGuard<'_> {
        let old = self.0.take();
        let mut arc = match old {
            None => Arc::new(Keys::default()),
            Some(ptr) if (ptr.addr().get() & 1) != 0 => {
                // SAFETY: odd tagged pointer preserves provenance of an immortal `&'static Keys`.
                Arc::new(unsafe { &*ptr.as_ptr().map_addr(|a| a & !1) }.clone())
            }
            Some(ptr) => {
                // SAFETY: non-null even pointer transferred ownership of one `Arc<Keys>` count.
                unsafe { Arc::from_raw(ptr.as_ptr().cast_const()) }
            }
        };
        let _ = Arc::make_mut(&mut arc);
        KeysEditGuard {
            slot: self,
            arc: Some(arc),
        }
    }

    /// Set the lane id on these keys, reusing the immortal static lane-only
    /// table when no other context keys are present.
    #[inline]
    pub(crate) fn set_lane(&mut self, lane: u32) {
        match self.as_ref() {
            None => {
                if let Some(cached) = cached_lane_only(lane) {
                    *self = Self::from_static(cached);
                    return;
                }
            }
            Some(cur) if cur.lane == Some(lane) => return,
            Some(_) => {}
        }
        self.edit().lane = Some(lane);
    }

    /// Keys that hold the score part `part` and nothing else.
    pub(crate) fn score_part_only(part: u64) -> Self {
        Self::of(Keys {
            score_part: Some(part),
            ..make_empty_keys()
        })
    }

    /// Set the score part on these keys. Keys with no other key take
    /// `only`, the keys of [`Self::score_part_only`], with no allocation.
    #[inline]
    pub(crate) fn set_score_part(&mut self, part: u64, only: &Self) {
        match self.as_ref() {
            None => *self = only.clone(),
            Some(cur) if cur.score_part == Some(part) => {}
            Some(_) => self.edit().score_part = Some(part),
        }
    }

    /// Set visual slot bit `slot` on these keys, reusing immortal static entries
    /// when no other context keys are present.
    #[inline]
    pub(crate) fn add_ui_visual_slot(&mut self, slot: u8) {
        if slot >= 64 {
            return;
        }
        let bit = 1_u64 << slot;
        match self.as_ref() {
            None => {
                if let Some(cached) = cached_ui_visual_mask(bit) {
                    *self = Self::from_static(cached);
                    return;
                }
            }
            Some(cur) => {
                if cur.ui_visuals & bit != 0 {
                    return;
                }
                if cur.is_ui_visuals_only()
                    && let Some(cached) = cached_ui_visual_mask(cur.ui_visuals | bit)
                {
                    *self = Self::from_static(cached);
                    return;
                }
            }
        }
        self.edit().ui_visuals |= bit;
    }

    /// Apply `slot` to every hap in `haps`, hoisting mask/slot checks and
    /// reusing immortal static entries with zero refcount traffic when empty or
    /// visual-only, and caching distinct input keys across the slice.
    #[inline]
    pub(crate) fn add_ui_visual_slot_to_haps<'a>(
        haps: &mut [crate::Hap],
        slot: u8,
        once: &'a UiVisualCache,
    ) {
        if haps.is_empty() || slot >= 64 {
            return;
        }
        let bit = 1_u64 << slot;
        let single_static = Self::from_static(&UI_VISUAL_SINGLE_KEYS[usize::from(slot)]);
        let mut local: [Option<(NonNull<Keys>, &'a ContextKeys)>; 4] = [None; 4];
        let mut local_next = 0u8;
        for hap in haps {
            let Some(raw_in) = hap.keys.0 else {
                hap.keys = Self(single_static.0);
                continue;
            };
            let cur = hap.keys.as_ref().expect("non-null context keys");
            if cur.ui_visuals & bit != 0 {
                continue;
            }
            let mut hit: Option<&'a ContextKeys> = None;
            for entry in local.iter().flatten() {
                if raw_in == entry.0 {
                    hit = Some(entry.1);
                    break;
                }
            }
            if let Some(out) = hit {
                hap.keys = out.clone();
                continue;
            }
            if cur.is_ui_visuals_only()
                && let Some(cached) = cached_ui_visual_mask(cur.ui_visuals | bit)
            {
                hap.keys = Self::from_static(cached);
                continue;
            }
            if (raw_in.addr().get() & 1) == 0 {
                // SAFETY: non-null even pointer transfers ownership temporarily for unique mutation.
                let mut arc = unsafe { Arc::from_raw(raw_in.as_ptr().cast_const()) };
                if let Some(own) = Arc::get_mut(&mut arc) {
                    own.ui_visuals |= bit;
                    hap.keys.0 = Some(Self::arc_to_nonnull(arc));
                    continue;
                }
                hap.keys.0 = Some(Self::arc_to_nonnull(arc));
            }
            let mut once_hit: Option<&'a ContextKeys> = None;
            for cell in once.iter() {
                let Some(pair) = cell.get() else {
                    break;
                };
                if pair.0.0 == Some(raw_in) {
                    let idx = usize::from(local_next & 3);
                    local[idx] = Some((raw_in, &pair.1));
                    local_next = local_next.wrapping_add(1);
                    once_hit = Some(&pair.1);
                    break;
                }
            }
            if let Some(out) = once_hit {
                hap.keys = out.clone();
                continue;
            }
            Self::add_ui_visual_slot_slow(&mut hap.keys, bit, once, &mut local, &mut local_next);
        }
    }

    #[inline(never)]
    fn add_ui_visual_slot_slow<'a>(
        slot_keys: &mut ContextKeys,
        bit: u64,
        once: &'a UiVisualCache,
        local: &mut [Option<(NonNull<Keys>, &'a ContextKeys)>; 4],
        local_next: &mut u8,
    ) {
        let cur = slot_keys.as_ref().expect("non-null context keys");
        let mut free_slot = None;
        let mut matched: Option<&'a ContextKeys> = None;
        for (i, cell) in once.iter().enumerate() {
            if let Some(pair) = cell.get() {
                if matched.is_none() && pair.0.as_ref().is_some_and(|p0| Keys::same_values(cur, p0))
                {
                    matched = Some(&pair.1);
                }
            } else if free_slot.is_none() {
                free_slot = Some(i);
                if matched.is_some() {
                    break;
                }
            }
        }
        if let Some(found) = matched {
            let output = found.clone();
            if let Some(idx) = free_slot {
                let _ = once[idx].set((slot_keys.clone(), output.clone()));
                if let Some(pair) = once[idx].get()
                    && let Some(p0) = pair.0.0
                {
                    let slot_idx = usize::from(*local_next & 3);
                    local[slot_idx] = Some((p0, &pair.1));
                    *local_next = local_next.wrapping_add(1);
                }
            }
            *slot_keys = output;
            return;
        }
        let input = slot_keys.clone();
        let mut next = cur.clone();
        next.ui_visuals |= bit;
        let output = Self::from_arc(Arc::new(next));
        if let Some(idx) = free_slot {
            let _ = once[idx].set((input, output.clone()));
            if let Some(pair) = once[idx].get()
                && let Some(p0) = pair.0.0
            {
                let slot_idx = usize::from(*local_next & 3);
                local[slot_idx] = Some((p0, &pair.1));
                *local_next = local_next.wrapping_add(1);
            }
        }
        *slot_keys = output;
    }

    /// Drop the backing allocation when every field is cleared.
    #[inline]
    pub(crate) fn trim(&mut self) {
        if self.as_ref().is_some_and(Keys::is_empty) {
            *self = Self::NONE;
        }
    }

    /// Whether these and `other` hold the same keys, down to the bits of a
    /// number.
    pub(crate) fn same(&self, other: &Self) -> bool {
        if self.raw_ptr_eq(other) {
            return true;
        }
        match (self.as_ref(), other.as_ref()) {
            (Some(a), Some(b)) => Keys::same_values(a, b),
            _ => false,
        }
    }

    /// Each key from `first` where it has one, else from `second`. Visual bits
    /// combine with bitwise OR, while live bindings and lookup shape follow
    /// `first`.
    #[inline]
    pub(crate) fn merge(first: &Self, second: &Self) -> Self {
        match (first.as_ref(), second.as_ref()) {
            (None, None) => Self::NONE,
            (Some(_), None) => first.clone(),
            (None, Some(b)) => {
                if b.has_only_context_keys()
                    || (b.live_controls == [0; 4]
                        && b.slider_binding == 0
                        && b.pick_lookup.is_none())
                {
                    return second.clone();
                }
                Self::of(Keys {
                    scale: b.scale.clone(),
                    edo_size: b.edo_size,
                    scale_definition: b.scale_definition.clone(),
                    tags: b.tags.clone(),
                    log_line: b.log_line.clone(),
                    live_controls: [0; 4],
                    slider_binding: 0,
                    ui_visuals: b.ui_visuals,
                    ui_theme: b.ui_theme.clone(),
                    schedule_hooks: b.schedule_hooks.clone(),
                    lane: b.lane,
                    score_part: b.score_part,
                    pick_lookup: None,
                })
            }
            (Some(a), Some(b)) => {
                if a.covers_context_and_visuals(b) {
                    return first.clone();
                }
                if a.is_ui_visuals_only()
                    && b.is_ui_visuals_only()
                    && let Some(cached) = cached_ui_visual_mask(a.ui_visuals | b.ui_visuals)
                {
                    return Self::from_static(cached);
                }
                if a.is_ui_visuals_only()
                    && b.live_controls == [0; 4]
                    && b.slider_binding == 0
                    && b.pick_lookup.is_none()
                    && (b.ui_visuals & a.ui_visuals == a.ui_visuals)
                {
                    return second.clone();
                }
                let cache_active = crate::host::merge_cache_active();
                if cache_active {
                    let cached = MERGE_CACHE
                        .try_with(|cache| {
                            let cache = cache.borrow();
                            cache.slots.iter().flatten().find_map(|(ca, cb, cout)| {
                                (ca.raw_ptr_eq(first) && cb.raw_ptr_eq(second))
                                    .then(|| cout.clone())
                            })
                        })
                        .ok()
                        .flatten();
                    if let Some(hit) = cached {
                        return hit;
                    }
                }
                let out = Self::of(Keys {
                    scale: a.scale.clone().or_else(|| b.scale.clone()),
                    edo_size: a.edo_size.or(b.edo_size),
                    scale_definition: a
                        .scale_definition
                        .clone()
                        .or_else(|| b.scale_definition.clone()),
                    tags: a.tags.clone().or_else(|| b.tags.clone()),
                    log_line: a.log_line.clone().or_else(|| b.log_line.clone()),
                    ui_theme: a.ui_theme.clone().or_else(|| b.ui_theme.clone()),
                    schedule_hooks: merge_schedule_hooks(&a.schedule_hooks, &b.schedule_hooks),
                    live_controls: a.live_controls,
                    slider_binding: a.slider_binding,
                    ui_visuals: a.ui_visuals | b.ui_visuals,
                    lane: a.lane.or(b.lane),
                    score_part: a.score_part.or(b.score_part),
                    pick_lookup: a.pick_lookup.clone(),
                });
                if cache_active {
                    let _ = MERGE_CACHE.try_with(|cache| {
                        let mut cache = cache.borrow_mut();
                        let slot = cache.next;
                        cache.slots[slot] = Some((first.clone(), second.clone(), out.clone()));
                        cache.next = (slot + 1) & 3;
                    });
                    crate::host::mark_merge_cache_dirty();
                }
                out
            }
        }
    }

    /// Merge context keys (`first` wins) and visual bits (OR), while setting
    /// live bindings and lookup shape explicitly.
    #[inline]
    pub(crate) fn merge_with(
        first: &Self,
        second: &Self,
        live_controls: [u64; 4],
        slider_binding: u64,
        pick_lookup: Option<Arc<PickLookup>>,
    ) -> Self {
        if first.0.is_none()
            && second.0.is_none()
            && live_controls == [0; 4]
            && slider_binding == 0
            && pick_lookup.is_none()
        {
            return Self::NONE;
        }
        let a = first.get();
        if a.live_controls == live_controls
            && a.slider_binding == slider_binding
            && same_pick_lookup(&a.pick_lookup, &pick_lookup)
        {
            return Self::merge(first, second);
        }
        let b = second.get();
        if first.0.is_none()
            && second.0.is_some()
            && b.live_controls == live_controls
            && b.slider_binding == slider_binding
            && same_pick_lookup(&b.pick_lookup, &pick_lookup)
        {
            return second.clone();
        }
        Self::of(Keys {
            scale: a.scale.clone().or_else(|| b.scale.clone()),
            edo_size: a.edo_size.or(b.edo_size),
            scale_definition: a
                .scale_definition
                .clone()
                .or_else(|| b.scale_definition.clone()),
            tags: a.tags.clone().or_else(|| b.tags.clone()),
            log_line: a.log_line.clone().or_else(|| b.log_line.clone()),
            ui_theme: a.ui_theme.clone().or_else(|| b.ui_theme.clone()),
            schedule_hooks: merge_schedule_hooks(&a.schedule_hooks, &b.schedule_hooks),
            live_controls,
            slider_binding,
            ui_visuals: a.ui_visuals | b.ui_visuals,
            lane: a.lane.or(b.lane),
            score_part: a.score_part.or(b.score_part),
            pick_lookup,
        })
    }

    pub(crate) fn append_schedule_hook(&mut self, hook: ScheduleHook) {
        const MAX_SCHEDULE_HOOKS_PER_HAP: usize = 32;
        let mut keys = self.edit();
        match &keys.schedule_hooks {
            None => {
                keys.schedule_hooks = Some(Arc::from([hook]));
            }
            Some(existing) => {
                if existing.len() >= MAX_SCHEDULE_HOOKS_PER_HAP {
                    return;
                }
                let mut next = Vec::with_capacity(existing.len() + 1);
                next.extend_from_slice(existing);
                next.push(hook);
                keys.schedule_hooks = Some(Arc::from(next));
            }
        }
    }
}

impl Keys {
    fn same_values(a: &Self, b: &Self) -> bool {
        let same_definition = |a: &Option<Arc<Value>>, b: &Option<Arc<Value>>| match (a, b) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || crate::same_key(a, b),
            (None, None) => true,
            _ => false,
        };
        a.ui_visuals == b.ui_visuals
            && a.lane == b.lane
            && a.score_part == b.score_part
            && a.slider_binding == b.slider_binding
            && a.live_controls == b.live_controls
            && a.scale == b.scale
            && a.edo_size.map(f64::to_bits) == b.edo_size.map(f64::to_bits)
            && same_definition(&a.scale_definition, &b.scale_definition)
            && a.tags == b.tags
            && a.log_line == b.log_line
            && a.ui_theme == b.ui_theme
            && a.schedule_hooks.as_deref() == b.schedule_hooks.as_deref()
            && same_pick_lookup(&a.pick_lookup, &b.pick_lookup)
    }

    fn is_empty(&self) -> bool {
        self.scale.is_none()
            && self.edo_size.is_none()
            && self.scale_definition.is_none()
            && self.tags.is_none()
            && self.log_line.is_none()
            && self.ui_theme.is_none()
            && self.schedule_hooks.is_none()
            && self.live_controls == [0; 4]
            && self.slider_binding == 0
            && self.ui_visuals == 0
            && self.lane.is_none()
            && self.score_part.is_none()
            && self.pick_lookup.is_none()
    }

    fn has_only_context_keys(&self) -> bool {
        self.live_controls == [0; 4]
            && self.slider_binding == 0
            && self.ui_visuals == 0
            && self.lane.is_none()
            && self.score_part.is_none()
            && self.ui_theme.is_none()
            && self.schedule_hooks.is_none()
            && self.pick_lookup.is_none()
    }

    #[inline]
    fn is_lane_only(&self) -> bool {
        self.lane.is_some()
            && self.scale.is_none()
            && self.edo_size.is_none()
            && self.scale_definition.is_none()
            && self.tags.is_none()
            && self.log_line.is_none()
            && self.ui_theme.is_none()
            && self.schedule_hooks.is_none()
            && self.live_controls == [0; 4]
            && self.slider_binding == 0
            && self.ui_visuals == 0
            && self.score_part.is_none()
            && self.pick_lookup.is_none()
    }

    #[inline]
    fn is_ui_visuals_only(&self) -> bool {
        self.scale.is_none()
            && self.edo_size.is_none()
            && self.scale_definition.is_none()
            && self.tags.is_none()
            && self.log_line.is_none()
            && self.ui_theme.is_none()
            && self.schedule_hooks.is_none()
            && self.live_controls == [0; 4]
            && self.slider_binding == 0
            && self.lane.is_none()
            && self.score_part.is_none()
            && self.pick_lookup.is_none()
    }

    /// Whether every context key and visual bit `other` has is already set here.
    fn covers_context_and_visuals(&self, other: &Self) -> bool {
        (self.scale.is_some() || other.scale.is_none())
            && (self.edo_size.is_some() || other.edo_size.is_none())
            && (self.scale_definition.is_some() || other.scale_definition.is_none())
            && (self.tags.is_some() || other.tags.is_none())
            && (self.log_line.is_some() || other.log_line.is_none())
            && (self.ui_theme.is_some() || other.ui_theme.is_none())
            && other.schedule_hooks.is_none()
            && (self.lane.is_some() || other.lane.is_none())
            && (self.score_part.is_some() || other.score_part.is_none())
            && (self.ui_visuals & other.ui_visuals == other.ui_visuals)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lane_tags_share_static_cache_and_survive_merges() {
        let mut a = ContextKeys::default();
        let mut b = ContextKeys::default();
        a.set_lane(3);
        b.set_lane(3);
        assert_eq!(a.get().lane, Some(3));
        assert_eq!(
            a.arc_ptr(),
            b.arc_ptr(),
            "lane-only tags share static cache"
        );

        let mut with_visual = ContextKeys::default();
        with_visual.add_ui_visual_slot(2);
        let merged = ContextKeys::merge(&a, &with_visual);
        assert_eq!(merged.get().lane, Some(3));
        assert_eq!(merged.get().ui_visuals, 1u64 << 2);
    }
}
