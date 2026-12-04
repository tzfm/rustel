/*
sequence/layers.rs - thin reference-counted `[Layer]` slice with batched cloning
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! Thin-pointer reference-counted `[Layer]` slice with single-atomic batch
//! cloning.
//!
//! Keeping [`SharedLayers`] to an 8-byte thin pointer (instead of a 16-byte
//! `Arc<[Layer]>`) keeps sequence `Node` values compact at 24 bytes. Header and
//! elements share one heap allocation:
//!
//! ```text
//!   ptr ──► [ LayersHeader { strong: AtomicUsize, len: usize } | pad | Layer[0] .. Layer[len - 1] ]
//!            ◄─────────────── LAYERS_DATA_OFFSET ───────────────────►
//! ```
//!
//! When a query emits `N` haps sharing the same layers, [`SharedLayers::clone_batch`]
//! pays one `Relaxed` `fetch_add(N)` up front and hands out plain pointer copies
//! via [`SharedLayersBatch::take`]; if fewer than `N` are taken, `Drop` returns
//! the unused count in a single `Release` `fetch_sub(remaining)` (fencing
//! `Acquire` only when releasing the final reference before deallocation).

use super::Layer;
use std::alloc::{Layout, alloc, dealloc, handle_alloc_error};
use std::ops::Deref;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicUsize, Ordering, fence};

#[repr(C)]
pub(crate) struct LayersHeader {
    strong: AtomicUsize,
    len: usize,
}

const LAYERS_ALIGN: usize = {
    let ha = std::mem::align_of::<LayersHeader>();
    let la = std::mem::align_of::<Layer>();
    if ha > la { ha } else { la }
};

const LAYERS_DATA_OFFSET: usize = {
    let hs = std::mem::size_of::<LayersHeader>();
    let la = std::mem::align_of::<Layer>();
    (hs + la - 1) & !(la - 1)
};

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Layer>();
    assert!(LAYERS_DATA_OFFSET >= std::mem::size_of::<LayersHeader>());
};

#[inline]
fn layers_layout(len: usize) -> Layout {
    let bytes = LAYERS_DATA_OFFSET
        .checked_add(
            len.checked_mul(std::mem::size_of::<Layer>())
                .expect("layers allocation overflow"),
        )
        .expect("layers allocation overflow");
    Layout::from_size_align(bytes, LAYERS_ALIGN).expect("valid layers layout")
}

/// Reference-counted `[Layer]` slice stored as an 8-byte thin pointer.
///
/// Unlike `Arc<[Layer]>`, supports [`Self::clone_batch`] to pay a single atomic
/// reference-count increment across an entire batch of emitted haps.
pub(crate) struct SharedLayers {
    ptr: NonNull<LayersHeader>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<SharedLayers>() == 8);

// SAFETY: `SharedLayers` owns a shared immutable `[Layer]` (unless uniquely
// owned via `get_mut`), and `Layer: Send + Sync`.
unsafe impl Send for SharedLayers {}
unsafe impl Sync for SharedLayers {}

impl SharedLayers {
    #[inline(always)]
    unsafe fn data_ptr(ptr: NonNull<LayersHeader>) -> *mut Layer {
        // SAFETY: Allocation begins with `LayersHeader` followed at
        // `LAYERS_DATA_OFFSET` by `len` initialized `Layer` values.
        unsafe {
            ptr.as_ptr()
                .cast::<u8>()
                .add(LAYERS_DATA_OFFSET)
                .cast::<Layer>()
        }
    }

    #[inline]
    pub(crate) fn from_single(layer: Layer) -> Self {
        let layout = layers_layout(1);
        // SAFETY: `layout.size() >= size_of::<LayersHeader>() > 0`.
        let raw = unsafe { alloc(layout) };
        let Some(raw_nn) = NonNull::new(raw) else {
            handle_alloc_error(layout);
        };
        let ptr = raw_nn.cast::<LayersHeader>();
        // SAFETY: Fresh uniquely-owned allocation matching `layout`.
        unsafe {
            ptr.as_ptr().write(LayersHeader {
                strong: AtomicUsize::new(1),
                len: 1,
            });
            Self::data_ptr(ptr).write(layer);
        }
        Self { ptr }
    }

    #[inline]
    pub(crate) fn from_vec(mut vec: Vec<Layer>) -> Self {
        let len = vec.len();
        let layout = layers_layout(len);
        // SAFETY: `layout.size() >= size_of::<LayersHeader>() > 0`.
        let raw = unsafe { alloc(layout) };
        let Some(raw_nn) = NonNull::new(raw) else {
            handle_alloc_error(layout);
        };
        let ptr = raw_nn.cast::<LayersHeader>();
        // SAFETY: Moves `len` initialized `Layer` values into the new buffer
        // and sets `vec`'s length to 0 so `vec` only frees its backing memory.
        unsafe {
            ptr.as_ptr().write(LayersHeader {
                strong: AtomicUsize::new(1),
                len,
            });
            if len > 0 {
                ptr::copy_nonoverlapping(vec.as_ptr(), Self::data_ptr(ptr), len);
                vec.set_len(0);
            }
        }
        Self { ptr }
    }

    #[inline(always)]
    pub(crate) fn ptr_eq(a: &Self, b: &Self) -> bool {
        a.ptr == b.ptr
    }

    #[inline(always)]
    pub(crate) fn as_ptr(this: &Self) -> *const Layer {
        // SAFETY: `this.ptr` points to a live allocation.
        unsafe { Self::data_ptr(this.ptr).cast_const() }
    }

    #[inline(always)]
    pub(crate) fn strong_count(this: &Self) -> usize {
        // SAFETY: `this.ptr` is live for `&Self`.
        unsafe { this.ptr.as_ref() }.strong.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn get_mut(this: &mut Self) -> Option<&mut [Layer]> {
        // SAFETY: `this.ptr` is live; there are no weak pointers, so observing
        // `strong == 1` with `Acquire` while holding `&mut Self` proves unique
        // ownership and synchronizes with all prior `Release` decrements.
        let hdr = unsafe { this.ptr.as_ref() };
        if hdr.strong.load(Ordering::Acquire) == 1 {
            let len = hdr.len;
            let data = unsafe { Self::data_ptr(this.ptr) };
            Some(unsafe { std::slice::from_raw_parts_mut(data, len) })
        } else {
            None
        }
    }

    /// Reserve `count` owned [`SharedLayers`] clones with a single atomic
    /// `fetch_add`, returning a panic-safe [`SharedLayersBatch`] token.
    #[inline(always)]
    pub(crate) fn clone_batch(&self, count: usize) -> SharedLayersBatch {
        if count > 0 {
            // SAFETY: `self.ptr` is live for `&self`.
            let prev = unsafe { self.ptr.as_ref() }
                .strong
                .fetch_add(count, Ordering::Relaxed);
            if prev > (isize::MAX as usize) - count {
                std::process::abort();
            }
        }
        SharedLayersBatch {
            ptr: self.ptr,
            remaining: count,
        }
    }

    #[inline(always)]
    pub(crate) fn raw_ptr(&self) -> NonNull<LayersHeader> {
        self.ptr
    }

    /// Increment the strong count of a live [`LayersHeader`] by `count` in a
    /// single atomic operation.
    ///
    /// # Safety
    /// `ptr` must point to a live [`LayersHeader`] for the duration of this
    /// call, and the caller must wrap every added count into owned
    /// [`SharedLayers`] instances via [`Self::from_prebumped_raw`] without
    /// unwinding in between.
    #[inline(always)]
    pub(crate) unsafe fn add_strong_raw(ptr: NonNull<LayersHeader>, count: usize) {
        if count > 0 {
            // SAFETY: Caller guarantees `ptr` is live.
            let prev = unsafe { ptr.as_ref() }
                .strong
                .fetch_add(count, Ordering::Relaxed);
            if prev > (isize::MAX as usize) - count {
                std::process::abort();
            }
        }
    }

    /// Construct a [`SharedLayers`] from a pointer whose strong reference count
    /// was already incremented by [`Self::add_strong_raw`].
    ///
    /// # Safety
    /// Caller transfers ownership of one pre-incremented strong reference to
    /// `ptr`.
    #[inline(always)]
    pub(crate) unsafe fn from_prebumped_raw(ptr: NonNull<LayersHeader>) -> Self {
        Self { ptr }
    }

    #[cold]
    #[inline(never)]
    unsafe fn release_many(ptr: NonNull<LayersHeader>, count: usize) {
        // SAFETY: Caller owns `count` strong references to `ptr`.
        let prev = unsafe { ptr.as_ref() }
            .strong
            .fetch_sub(count, Ordering::Release);
        if prev == count {
            unsafe { Self::drop_slow(ptr) };
        }
    }

    #[cold]
    #[inline(never)]
    unsafe fn drop_slow(ptr: NonNull<LayersHeader>) {
        fence(Ordering::Acquire);
        // SAFETY: Refcount reached 0 and `Acquire` fence synchronized all prior drops.
        unsafe {
            let len = ptr.as_ref().len;
            let data = Self::data_ptr(ptr);
            ptr::drop_in_place(ptr::slice_from_raw_parts_mut(data, len));
            dealloc(ptr.as_ptr().cast::<u8>(), layers_layout(len));
        }
    }
}

/// Panic- and cancellation-safe token holding `remaining` pre-incremented
/// [`SharedLayers`] references. Taking every reference compiles down to plain
/// pointer copies with zero atomic operations and zero drop overhead.
pub(crate) struct SharedLayersBatch {
    ptr: NonNull<LayersHeader>,
    remaining: usize,
}

impl SharedLayersBatch {
    #[inline(always)]
    pub(crate) fn take(&mut self) -> SharedLayers {
        debug_assert!(self.remaining > 0);
        self.remaining -= 1;
        SharedLayers { ptr: self.ptr }
    }
}

impl Drop for SharedLayersBatch {
    #[inline(always)]
    fn drop(&mut self) {
        if self.remaining > 0 {
            // SAFETY: `self` still owns `self.remaining` unconsumed strong refs.
            unsafe { SharedLayers::release_many(self.ptr, self.remaining) };
        }
    }
}

impl Clone for SharedLayers {
    #[inline(always)]
    fn clone(&self) -> Self {
        // SAFETY: `self.ptr` is live for `&self`.
        let prev = unsafe { self.ptr.as_ref() }
            .strong
            .fetch_add(1, Ordering::Relaxed);
        if prev > isize::MAX as usize {
            std::process::abort();
        }
        Self { ptr: self.ptr }
    }
}

impl Drop for SharedLayers {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: `self` owns one strong reference to `self.ptr`.
        let prev = unsafe { self.ptr.as_ref() }
            .strong
            .fetch_sub(1, Ordering::Release);
        if prev == 1 {
            unsafe { Self::drop_slow(self.ptr) };
        }
    }
}

impl Deref for SharedLayers {
    type Target = [Layer];

    #[inline(always)]
    fn deref(&self) -> &[Layer] {
        // SAFETY: `self.ptr` is live and points to `len` initialized `Layer`s.
        unsafe {
            let len = self.ptr.as_ref().len;
            std::slice::from_raw_parts(Self::data_ptr(self.ptr), len)
        }
    }
}

impl AsRef<[Layer]> for SharedLayers {
    #[inline(always)]
    fn as_ref(&self) -> &[Layer] {
        self
    }
}

impl From<Vec<Layer>> for SharedLayers {
    #[inline]
    fn from(vec: Vec<Layer>) -> Self {
        Self::from_vec(vec)
    }
}

impl FromIterator<Layer> for SharedLayers {
    fn from_iter<T: IntoIterator<Item = Layer>>(iter: T) -> Self {
        let mut iter = iter.into_iter();
        let (lo, hi) = iter.size_hint();
        if hi == Some(lo) {
            let layout = layers_layout(lo);
            // SAFETY: `layout.size() >= size_of::<LayersHeader>() > 0`.
            let raw = unsafe { alloc(layout) };
            let Some(raw_nn) = NonNull::new(raw) else {
                handle_alloc_error(layout);
            };
            let ptr = raw_nn.cast::<LayersHeader>();
            struct WriteGuard {
                ptr: NonNull<LayersHeader>,
                cap: usize,
                written: usize,
            }
            impl Drop for WriteGuard {
                fn drop(&mut self) {
                    unsafe {
                        let data = SharedLayers::data_ptr(self.ptr);
                        ptr::drop_in_place(ptr::slice_from_raw_parts_mut(data, self.written));
                        dealloc(self.ptr.as_ptr().cast::<u8>(), layers_layout(self.cap));
                    }
                }
            }
            let mut guard = WriteGuard {
                ptr,
                cap: lo,
                written: 0,
            };
            let data = unsafe { Self::data_ptr(ptr) };
            while let Some(item) = iter.next() {
                if guard.written == lo {
                    // Faulty `size_hint`: fall back to `Vec` preserving already-written items.
                    let mut vec = Vec::with_capacity(lo.saturating_add(1));
                    unsafe {
                        ptr::copy_nonoverlapping(data, vec.as_mut_ptr(), lo);
                        vec.set_len(lo);
                    }
                    guard.written = 0;
                    drop(guard);
                    vec.push(item);
                    vec.extend(iter);
                    return Self::from_vec(vec);
                }
                unsafe {
                    data.add(guard.written).write(item);
                }
                guard.written += 1;
            }
            let written = guard.written;
            if written == lo {
                unsafe {
                    ptr.as_ptr().write(LayersHeader {
                        strong: AtomicUsize::new(1),
                        len: lo,
                    });
                }
                std::mem::forget(guard);
                return Self { ptr };
            }
            // Iterator yielded fewer items than `size_hint`.
            let mut vec = Vec::with_capacity(written);
            unsafe {
                ptr::copy_nonoverlapping(data, vec.as_mut_ptr(), written);
                vec.set_len(written);
            }
            guard.written = 0;
            drop(guard);
            return Self::from_vec(vec);
        }
        Self::from_vec(iter.collect())
    }
}
