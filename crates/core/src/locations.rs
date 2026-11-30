/*
locations.rs - the source locations a hap carries
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! The source locations of a hap: `[begin, end)` byte ranges of the score,
//! oldest first. They drive the editor's highlighting.
//!
//! Every query copies them into each hap it returns, so on 64-bit targets
//! [`Locations`] is an 8-byte tagged pointer (`NonNull<SharedLocs>`):
//!
//! ```text
//! bit 0 == 1  ->  (packed_63 << 1) | 1    provenance-free inline payload
//! bit 0 == 0  ->  Arc::into_raw(SharedLocs)  heap-shared (2-byte aligned)
//!
//! packed_63 layout (bit 63 of the u64 is always 0):
//!   bit 62 == 0     : 0..=2 wide 31-bit spans  (begin < 2^20, len <= 2046)
//!   bits 62..=61=10 : 3 medium 20-bit spans    (begin < 16384, len <= 63)
//!   bits 62..=61=11 : 4 compact 15-bit spans   (begin < 4096, 1 <= len <= 8)
//! ```
//!
//! Lists that do not fit inline spill into `Arc<SharedLocs::Packed>` for up to
//! 7 compact ranges (single 48-byte allocation) or `SharedLocs::Wide` beyond
//! that.

use std::fmt;
use std::sync::Arc;

/// Maximum ranges kept inline before the list moves to the heap.
const INLINE: usize = 4;
/// Compact ranges kept in a single-allocation `SharedLocs::Packed`.
const SHARED_PACKED: usize = 7;

const PACKED_LEN_BITS: u32 = 11;
const PACKED_LEN_MASK: u32 = (1 << PACKED_LEN_BITS) - 1;
const PACKED_MAX_LEN: u32 = PACKED_LEN_MASK - 1;
const PACKED_BEGIN_LIMIT: u32 = 1 << (31 - PACKED_LEN_BITS);

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Locations>() == 8);

/// The source locations of a hap. See the module documentation.
#[derive(Clone)]
pub struct Locations(Repr);

enum SharedLocs {
    /// Up to 7 compact ranges in a single `Arc` payload (1 allocation).
    Packed {
        len: u8,
        spans: [u32; SHARED_PACKED],
    },
    /// 8+ ranges or any range exceeding 20-bit begin / 2046-byte length.
    Wide(Box<[(usize, usize)]>),
}

impl SharedLocs {
    fn from_ranges(ranges: &[(usize, usize)]) -> Arc<Self> {
        if ranges.len() <= SHARED_PACKED {
            let mut spans = [0u32; SHARED_PACKED];
            let mut fits = true;
            for (slot, &r) in spans[..ranges.len()].iter_mut().zip(ranges) {
                if let Some(p) = pack_range(r) {
                    *slot = p;
                } else {
                    fits = false;
                    break;
                }
            }
            if fits {
                return Arc::new(Self::Packed {
                    len: ranges.len() as u8,
                    spans,
                });
            }
        }
        Arc::new(Self::Wide(Box::from(ranges)))
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Packed { len, .. } => usize::from(*len),
            Self::Wide(ranges) => ranges.len(),
        }
    }

    #[inline]
    fn get(&self, index: usize) -> Option<(usize, usize)> {
        match self {
            Self::Packed { len, spans } => {
                (index < usize::from(*len)).then(|| unpack_range(spans[index]))
            }
            Self::Wide(ranges) => ranges.get(index).copied(),
        }
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::align_of::<SharedLocs>() >= 2);
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SharedLocs>();
};

/// Tagged 8-byte storage on 64-bit targets: odd pointer values carry a
/// provenance-free 63-bit [`PackedLocations`] payload (`(bits << 1) | 1`),
/// while even pointers own one strong count of `Arc<SharedLocs>`.
#[cfg(target_pointer_width = "64")]
struct Repr(std::ptr::NonNull<SharedLocs>);

// SAFETY: `Repr` owns either a plain 63-bit integer tag or one strong count of
// `Arc<SharedLocs>`, and `SharedLocs` is `Send + Sync`.
#[cfg(target_pointer_width = "64")]
unsafe impl Send for Repr {}
// SAFETY: shared reads only inspect immutable `SharedLocs` behind `Arc`.
#[cfg(target_pointer_width = "64")]
unsafe impl Sync for Repr {}

#[cfg(target_pointer_width = "64")]
impl Clone for Repr {
    #[inline(always)]
    fn clone(&self) -> Self {
        if (self.0.addr().get() & 1) != 0 {
            Self(self.0)
        } else {
            // SAFETY: even pointer comes from `Arc::into_raw` and remains live for `&self`.
            unsafe { Arc::increment_strong_count(self.0.as_ptr()) };
            Self(self.0)
        }
    }
}

#[cfg(target_pointer_width = "64")]
impl Drop for Repr {
    #[inline(always)]
    fn drop(&mut self) {
        if (self.0.addr().get() & 1) == 0 {
            // SAFETY: even pointer owns one strong count from `Arc::into_raw`.
            unsafe { drop(Arc::from_raw(self.0.as_ptr())) };
        }
    }
}

#[cfg(target_pointer_width = "64")]
impl Repr {
    #[inline(always)]
    const fn packed(p: PackedLocations) -> Self {
        let tagged = ((p.0 << 1) | 1) as usize;
        // SAFETY: `tagged` has bit 0 set, so it is always non-zero.
        Self(unsafe { std::ptr::NonNull::new_unchecked(std::ptr::without_provenance_mut(tagged)) })
    }

    #[inline(always)]
    fn shared(arc: Arc<SharedLocs>) -> Self {
        let raw = Arc::into_raw(arc).cast_mut();
        debug_assert!((raw.addr() & 1) == 0);
        // SAFETY: `Arc::into_raw` never returns null.
        Self(unsafe { std::ptr::NonNull::new_unchecked(raw) })
    }

    #[inline(always)]
    fn as_packed(&self) -> Option<PackedLocations> {
        let addr = self.0.addr().get();
        if (addr & 1) != 0 {
            Some(PackedLocations((addr as u64) >> 1))
        } else {
            None
        }
    }

    #[inline(always)]
    fn as_shared(&self) -> Option<&SharedLocs> {
        if (self.0.addr().get() & 1) == 0 {
            // SAFETY: even pointer owns an active `Arc<SharedLocs>` for `&self`.
            Some(unsafe { self.0.as_ref() })
        } else {
            None
        }
    }

    #[inline(always)]
    fn is_packed(&self) -> bool {
        (self.0.addr().get() & 1) != 0
    }

    #[inline(always)]
    fn shared_ptr_eq(&self, other: &Self) -> bool {
        !self.is_packed() && !other.is_packed() && std::ptr::eq(self.0.as_ptr(), other.0.as_ptr())
    }
}

#[cfg(not(target_pointer_width = "64"))]
#[derive(Clone)]
enum Repr {
    Packed(PackedLocations),
    Shared(Arc<SharedLocs>),
}

#[cfg(not(target_pointer_width = "64"))]
impl Repr {
    #[inline(always)]
    const fn packed(p: PackedLocations) -> Self {
        Self::Packed(p)
    }

    #[inline(always)]
    fn shared(arc: Arc<SharedLocs>) -> Self {
        Self::Shared(arc)
    }

    #[inline(always)]
    fn as_packed(&self) -> Option<PackedLocations> {
        match self {
            Self::Packed(p) => Some(*p),
            Self::Shared(_) => None,
        }
    }

    #[inline(always)]
    fn as_shared(&self) -> Option<&SharedLocs> {
        match self {
            Self::Packed(_) => None,
            Self::Shared(arc) => Some(arc),
        }
    }

    #[inline(always)]
    fn is_packed(&self) -> bool {
        matches!(self, Self::Packed(_))
    }

    #[inline(always)]
    fn shared_ptr_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Shared(a), Self::Shared(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// Copyable 63-bit inline snapshot of [`Locations`].
///
/// Bit 63 is always zero; the remaining 63 bits hold variable-width spans:
/// - bit 62 == 0: 0, 1, or 2 wide 31-bit spans (`begin < 2^20`, `len <= 2046`)
/// - bits 62..=61 == `0b10`: 3 medium 20-bit spans (`begin < 16384`, `len <= 63`)
/// - bits 62..=61 == `0b11`: 4 compact 15-bit spans (`begin < 4096`, `1 <= len <= 8`)
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub(crate) struct PackedLocations(u64);

const MODE_WIDE_BIT: u64 = 1u64 << 62;
const MODE_TAG_MASK: u64 = 0b11u64 << 61;
const MODE_THREE_TAG: u64 = 0b10u64 << 61;
const MODE_FOUR_TAG: u64 = 0b11u64 << 61;
const WIDE_SLOT_MASK: u64 = (1u64 << 31) - 1;
const MED_BEGIN_LIMIT: u32 = 1 << 14;
const MED_MAX_LEN: u32 = 63;
const COMPACT_BEGIN_LIMIT: u32 = 1 << 12;
const COMPACT_MAX_LEN: u32 = 8;

impl PackedLocations {
    pub(crate) const EMPTY: Self = Self(0);

    #[inline(always)]
    const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    #[inline(always)]
    const fn to_bits(self) -> u64 {
        self.0
    }

    #[inline(always)]
    pub(crate) const fn from_pair(s0: u32, s1: u32) -> Self {
        debug_assert!((s0 & (1 << 31)) == 0 && (s1 & (1 << 31)) == 0);
        debug_assert!(s0 != 0 || s1 == 0);
        Self::from_bits((s0 as u64) | ((s1 as u64) << 31))
    }

    #[inline(always)]
    const fn len(self) -> usize {
        let bits = self.to_bits();
        if (bits & MODE_WIDE_BIT) == 0 {
            if bits == 0 {
                0
            } else if (bits >> 31) == 0 {
                1
            } else {
                2
            }
        } else if (bits & MODE_TAG_MASK) == MODE_THREE_TAG {
            3
        } else {
            4
        }
    }

    #[inline(always)]
    const fn is_empty(self) -> bool {
        self.to_bits() == 0
    }

    #[inline(always)]
    const fn get_word(self, index: usize) -> u32 {
        let bits = self.to_bits();
        if (bits & MODE_WIDE_BIT) == 0 {
            match index {
                0 => (bits & WIDE_SLOT_MASK) as u32,
                1 => ((bits >> 31) & WIDE_SLOT_MASK) as u32,
                _ => 0,
            }
        } else if (bits & MODE_TAG_MASK) == MODE_THREE_TAG {
            if index >= 3 {
                return 0;
            }
            let raw = ((bits >> (index * 20)) & 0xf_ffff) as u32;
            let begin = raw >> 6;
            let len = raw & 0x3f;
            (begin << PACKED_LEN_BITS) | (len + 1)
        } else {
            if index >= 4 {
                return 0;
            }
            let raw = ((bits >> (index * 15)) & 0x7fff) as u32;
            let begin = raw >> 3;
            let len = (raw & 0x7) + 1;
            (begin << PACKED_LEN_BITS) | (len + 1)
        }
    }

    #[inline(always)]
    const fn to_words(self) -> [u32; INLINE] {
        let bits = self.to_bits();
        if (bits & MODE_WIDE_BIT) == 0 {
            [
                (bits & WIDE_SLOT_MASK) as u32,
                ((bits >> 31) & WIDE_SLOT_MASK) as u32,
                0,
                0,
            ]
        } else if (bits & MODE_TAG_MASK) == MODE_THREE_TAG {
            let r0 = (bits & 0xf_ffff) as u32;
            let r1 = ((bits >> 20) & 0xf_ffff) as u32;
            let r2 = ((bits >> 40) & 0xf_ffff) as u32;
            [
                ((r0 >> 6) << PACKED_LEN_BITS) | ((r0 & 0x3f) + 1),
                ((r1 >> 6) << PACKED_LEN_BITS) | ((r1 & 0x3f) + 1),
                ((r2 >> 6) << PACKED_LEN_BITS) | ((r2 & 0x3f) + 1),
                0,
            ]
        } else {
            let r0 = (bits & 0x7fff) as u32;
            let r1 = ((bits >> 15) & 0x7fff) as u32;
            let r2 = ((bits >> 30) & 0x7fff) as u32;
            let r3 = ((bits >> 45) & 0x7fff) as u32;
            [
                ((r0 >> 3) << PACKED_LEN_BITS) | ((r0 & 0x7) + 2),
                ((r1 >> 3) << PACKED_LEN_BITS) | ((r1 & 0x7) + 2),
                ((r2 >> 3) << PACKED_LEN_BITS) | ((r2 & 0x7) + 2),
                ((r3 >> 3) << PACKED_LEN_BITS) | ((r3 & 0x7) + 2),
            ]
        }
    }

    #[inline(always)]
    pub(crate) const fn try_from_words(spans: [u32; INLINE]) -> Option<Self> {
        if spans[2] == 0 {
            return Some(Self::from_pair(spans[0], spans[1]));
        }
        if spans[3] == 0 {
            debug_assert!(
                (spans[0] & PACKED_LEN_MASK) > 0
                    && (spans[1] & PACKED_LEN_MASK) > 0
                    && (spans[2] & PACKED_LEN_MASK) > 0
            );
            let b0 = spans[0] >> PACKED_LEN_BITS;
            let l0 = (spans[0] & PACKED_LEN_MASK) - 1;
            let b1 = spans[1] >> PACKED_LEN_BITS;
            let l1 = (spans[1] & PACKED_LEN_MASK) - 1;
            let b2 = spans[2] >> PACKED_LEN_BITS;
            let l2 = (spans[2] & PACKED_LEN_MASK) - 1;
            if b0 < MED_BEGIN_LIMIT
                && l0 <= MED_MAX_LEN
                && b1 < MED_BEGIN_LIMIT
                && l1 <= MED_MAX_LEN
                && b2 < MED_BEGIN_LIMIT
                && l2 <= MED_MAX_LEN
            {
                let v0 = ((b0 << 6) | l0) as u64;
                let v1 = ((b1 << 6) | l1) as u64;
                let v2 = ((b2 << 6) | l2) as u64;
                return Some(Self::from_bits(
                    MODE_THREE_TAG | v0 | (v1 << 20) | (v2 << 40),
                ));
            }
            return None;
        }
        debug_assert!(
            (spans[0] & PACKED_LEN_MASK) > 0
                && (spans[1] & PACKED_LEN_MASK) > 0
                && (spans[2] & PACKED_LEN_MASK) > 0
                && (spans[3] & PACKED_LEN_MASK) > 0
        );
        let b0 = spans[0] >> PACKED_LEN_BITS;
        let l0 = (spans[0] & PACKED_LEN_MASK) - 1;
        let b1 = spans[1] >> PACKED_LEN_BITS;
        let l1 = (spans[1] & PACKED_LEN_MASK) - 1;
        let b2 = spans[2] >> PACKED_LEN_BITS;
        let l2 = (spans[2] & PACKED_LEN_MASK) - 1;
        let b3 = spans[3] >> PACKED_LEN_BITS;
        let l3 = (spans[3] & PACKED_LEN_MASK) - 1;
        if b0 < COMPACT_BEGIN_LIMIT
            && l0 >= 1
            && l0 <= COMPACT_MAX_LEN
            && b1 < COMPACT_BEGIN_LIMIT
            && l1 >= 1
            && l1 <= COMPACT_MAX_LEN
            && b2 < COMPACT_BEGIN_LIMIT
            && l2 >= 1
            && l2 <= COMPACT_MAX_LEN
            && b3 < COMPACT_BEGIN_LIMIT
            && l3 >= 1
            && l3 <= COMPACT_MAX_LEN
        {
            let v0 = ((b0 << 3) | (l0 - 1)) as u64;
            let v1 = ((b1 << 3) | (l1 - 1)) as u64;
            let v2 = ((b2 << 3) | (l2 - 1)) as u64;
            let v3 = ((b3 << 3) | (l3 - 1)) as u64;
            return Some(Self::from_bits(
                MODE_FOUR_TAG | v0 | (v1 << 15) | (v2 << 30) | (v3 << 45),
            ));
        }
        None
    }
}

#[inline(always)]
fn shared_from_packed_words(words: &[u32]) -> Repr {
    let mut spans = [0u32; SHARED_PACKED];
    spans[..words.len()].copy_from_slice(words);
    Repr::shared(Arc::new(SharedLocs::Packed {
        len: words.len() as u8,
        spans,
    }))
}

/// Pack `(begin, end)` into a non-zero 31-bit `u32` when `begin < 2^20` and `length <= 2046`.
#[inline(always)]
fn pack_range((begin, end): (usize, usize)) -> Option<u32> {
    let length = end.checked_sub(begin)?;
    let begin = u32::try_from(begin).ok()?;
    let length = u32::try_from(length).ok()?;
    (begin < PACKED_BEGIN_LIMIT && length <= PACKED_MAX_LEN)
        .then_some((begin << PACKED_LEN_BITS) | (length + 1))
}

#[inline(always)]
fn unpack_range(packed: u32) -> (usize, usize) {
    let begin = (packed >> PACKED_LEN_BITS) as usize;
    let length = ((packed & PACKED_LEN_MASK) - 1) as usize;
    (begin, begin + length)
}

impl Locations {
    /// No ranges.
    pub const fn new() -> Self {
        Self(Repr::packed(PackedLocations::EMPTY))
    }

    #[inline(always)]
    pub(crate) fn as_packed_copy(&self) -> Option<PackedLocations> {
        self.0.as_packed()
    }

    #[inline(always)]
    pub(crate) const fn from_packed_copy(packed: PackedLocations) -> Self {
        Self(Repr::packed(packed))
    }

    /// Pack `(begin, length)` into the canonical non-zero 31-bit format.
    #[inline(always)]
    pub(crate) const fn pack_small(begin: u32, length: u32) -> Option<u32> {
        if begin < PACKED_BEGIN_LIMIT && length <= PACKED_MAX_LEN {
            Some((begin << PACKED_LEN_BITS) | (length + 1))
        } else {
            None
        }
    }

    /// Pack `(begin, end)` into the canonical non-zero 31-bit format.
    #[inline(always)]
    pub(crate) fn pack_range_raw(range: (usize, usize)) -> Option<u32> {
        pack_range(range)
    }

    /// Unpack a non-zero word created by [`Self::pack_range_raw`] or [`Self::pack_small`].
    #[inline(always)]
    pub(crate) fn unpack_range_raw(packed: u32) -> (usize, usize) {
        unpack_range(packed)
    }

    #[inline(always)]
    pub(crate) fn from_packed(spans: [u32; INLINE]) -> Self {
        if let Some(packed) = PackedLocations::try_from_words(spans) {
            return Self(Repr::packed(packed));
        }
        let len = if spans[3] != 0 { 4 } else { 3 };
        Self(shared_from_packed_words(&spans[..len]))
    }

    /// The one range that begins at `begin` and is `length` long.
    pub(crate) fn one(begin: u32, length: u16) -> Self {
        if let Some(first) = Self::pack_small(begin, u32::from(length)) {
            return Self(Repr::packed(PackedLocations::from_pair(first, 0)));
        }
        let start = begin as usize;
        Self(Repr::shared(SharedLocs::from_ranges(&[(
            start,
            start + usize::from(length),
        )])))
    }

    /// How many ranges there are.
    #[inline]
    pub fn len(&self) -> usize {
        if let Some(p) = self.0.as_packed() {
            p.len()
        } else {
            self.0.as_shared().map_or(0, SharedLocs::len)
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        if let Some(p) = self.0.as_packed() {
            p.is_empty()
        } else {
            self.0.as_shared().is_none_or(|s| s.len() == 0)
        }
    }

    /// Prepend one or two canonical packed ranges (`0` = absent) directly into
    /// a `Packed` list in place. Returns `false` if not `Packed` or does not fit.
    #[inline]
    pub(crate) fn prepend_packed(&mut self, p0: u32, p1: u32) -> bool {
        if p0 == 0 {
            return true;
        }
        let Some(p) = self.0.as_packed() else {
            return false;
        };
        let bits = p.to_bits();
        if (bits & MODE_WIDE_BIT) == 0 {
            let cur0 = (bits & WIDE_SLOT_MASK) as u32;
            let cur1 = ((bits >> 31) & WIDE_SLOT_MASK) as u32;
            if p1 == 0 {
                if cur1 == 0 {
                    self.0 = Repr::packed(PackedLocations::from_pair(p0, cur0));
                    return true;
                }
                if let Some(next) = PackedLocations::try_from_words([p0, cur0, cur1, 0]) {
                    self.0 = Repr::packed(next);
                    return true;
                }
                return false;
            }
            if cur0 == 0 {
                self.0 = Repr::packed(PackedLocations::from_pair(p0, p1));
                return true;
            }
            if let Some(next) = PackedLocations::try_from_words([p0, p1, cur0, cur1]) {
                self.0 = Repr::packed(next);
                return true;
            }
            return false;
        }
        if p1 == 0 && (bits & MODE_TAG_MASK) == MODE_THREE_TAG {
            let w = p.to_words();
            if let Some(next) = PackedLocations::try_from_words([p0, w[0], w[1], w[2]]) {
                self.0 = Repr::packed(next);
                return true;
            }
        }
        false
    }

    /// Prepend `prefix` before `self` in place when both fit in `Packed`.
    #[inline]
    pub(crate) fn prepend(&mut self, prefix: &Self) {
        if prefix.is_empty() {
            return;
        }
        if let (Some(cur), Some(pre)) = (self.as_packed_copy(), prefix.as_packed_copy()) {
            let cur_len = cur.len();
            let pre_len = pre.len();
            if cur_len + pre_len <= INLINE {
                let cw = cur.to_words();
                let pw = pre.to_words();
                let mut merged = [0u32; INLINE];
                merged[..pre_len].copy_from_slice(&pw[..pre_len]);
                merged[pre_len..pre_len + cur_len].copy_from_slice(&cw[..cur_len]);
                if let Some(packed) = PackedLocations::try_from_words(merged) {
                    self.0 = Repr::packed(packed);
                    return;
                }
                self.0 = shared_from_packed_words(&merged[..pre_len + cur_len]);
                return;
            }
        }
        let mut out = prefix.clone();
        out.append(self);
        *self = out;
    }

    /// Whether the ranges are kept in place, owning no heap memory.
    #[cfg(test)]
    pub(crate) fn is_inline(&self) -> bool {
        self.0.is_packed()
    }

    /// Fast `(begin, length)` extraction when stored as a single compact packed range.
    #[inline]
    pub(crate) fn single_packed_raw(&self) -> Option<(u32, u32)> {
        let p = self.0.as_packed()?;
        let bits = p.to_bits();
        if bits != 0 && (bits >> 31) == 0 {
            let s0 = bits as u32;
            Some((s0 >> PACKED_LEN_BITS, (s0 & PACKED_LEN_MASK) - 1))
        } else {
            None
        }
    }

    /// The range at `index`, oldest first.
    #[inline]
    pub fn get(&self, index: usize) -> Option<(usize, usize)> {
        if let Some(p) = self.0.as_packed() {
            let word = p.get_word(index);
            (word != 0).then(|| unpack_range(word))
        } else {
            self.0.as_shared().and_then(|shared| shared.get(index))
        }
    }

    /// The oldest range.
    pub fn first(&self) -> Option<(usize, usize)> {
        self.get(0)
    }

    pub fn iter(&self) -> Iter<'_> {
        Iter {
            locations: self,
            front: 0,
            back: self.len(),
        }
    }

    pub fn to_vec(&self) -> Vec<(usize, usize)> {
        self.iter().collect()
    }

    /// Share or materialize these locations into a single `Arc<[(usize, usize)]>`.
    pub(crate) fn to_arc_slice(&self) -> Arc<[(usize, usize)]> {
        self.iter().collect()
    }

    /// Pass these locations as a contiguous slice without heap allocation when
    /// stored inline or in `SharedLocs::Packed`/`Wide`.
    pub(crate) fn with_slice<R>(&self, f: impl FnOnce(&[(usize, usize)]) -> R) -> R {
        if let Some(p) = self.0.as_packed() {
            let words = p.to_words();
            let mut buf = [(0usize, 0usize); INLINE];
            let mut count = 0usize;
            for &w in &words {
                if w == 0 {
                    break;
                }
                buf[count] = unpack_range(w);
                count += 1;
            }
            return f(&buf[..count]);
        }
        match self.0.as_shared() {
            Some(SharedLocs::Packed { len, spans }) => {
                let count = usize::from(*len);
                let mut buf = [(0usize, 0usize); SHARED_PACKED];
                for (slot, &w) in buf[..count].iter_mut().zip(&spans[..count]) {
                    *slot = unpack_range(w);
                }
                f(&buf[..count])
            }
            Some(SharedLocs::Wide(ranges)) => f(ranges),
            None => f(&[]),
        }
    }

    pub fn clear(&mut self) {
        *self = Self::new();
    }

    /// Add a `(begin, begin + length)` range directly into the packed buffer
    /// when it fits, avoiding `usize` round-trips for grid run decoding.
    #[inline]
    pub(crate) fn push_narrow(&mut self, begin: u32, length: u32) {
        if let Some(p) = self.0.as_packed()
            && let Some(packed) = Self::pack_small(begin, length)
        {
            let bits = p.to_bits();
            if bits == 0 {
                self.0 = Repr::packed(PackedLocations::from_pair(packed, 0));
                return;
            }
            if (bits >> 31) == 0 {
                self.0 = Repr::packed(PackedLocations::from_pair(bits as u32, packed));
                return;
            }
            let cur_len = p.len();
            if cur_len < INLINE {
                let mut words = p.to_words();
                words[cur_len] = packed;
                if let Some(next) = PackedLocations::try_from_words(words) {
                    self.0 = Repr::packed(next);
                    return;
                }
            }
        }
        let start = begin as usize;
        self.extend_from_slice(&[(start, start + length as usize)]);
    }

    /// Add `range` after the others. Past [`INLINE`] ranges this copies the
    /// whole list, so a caller with several ranges extends once instead.
    #[inline]
    pub fn push(&mut self, range: (usize, usize)) {
        if let Some(p) = self.0.as_packed()
            && let Some(packed) = pack_range(range)
        {
            let bits = p.to_bits();
            if bits == 0 {
                self.0 = Repr::packed(PackedLocations::from_pair(packed, 0));
                return;
            }
            if (bits >> 31) == 0 {
                self.0 = Repr::packed(PackedLocations::from_pair(bits as u32, packed));
                return;
            }
            let cur_len = p.len();
            if cur_len < INLINE {
                let mut words = p.to_words();
                words[cur_len] = packed;
                if let Some(next) = PackedLocations::try_from_words(words) {
                    self.0 = Repr::packed(next);
                    return;
                }
            }
        }
        self.extend_from_slice(&[range]);
    }

    /// Add `more` after the others. Past [`INLINE`] ranges this builds a single
    /// compact `SharedLocs` without an intermediate `Vec` for `<= 7` spans.
    pub fn extend_from_slice(&mut self, more: &[(usize, usize)]) {
        if more.is_empty() {
            return;
        }
        let cur_len = self.len();
        let total = cur_len + more.len();
        if let Some(cur) = self.as_packed_copy() {
            let cw = cur.to_words();
            if total <= INLINE {
                let mut merged = cw;
                let mut fits = true;
                for (slot, &range) in merged[cur_len..total].iter_mut().zip(more) {
                    if let Some(v) = pack_range(range) {
                        *slot = v;
                    } else {
                        fits = false;
                        break;
                    }
                }
                if fits {
                    if let Some(packed) = PackedLocations::try_from_words(merged) {
                        self.0 = Repr::packed(packed);
                    } else {
                        self.0 = shared_from_packed_words(&merged[..total]);
                    }
                    return;
                }
            } else if total <= SHARED_PACKED {
                let mut spans = [0u32; SHARED_PACKED];
                spans[..cur_len].copy_from_slice(&cw[..cur_len]);
                let mut fits = true;
                for (slot, &range) in spans[cur_len..total].iter_mut().zip(more) {
                    if let Some(v) = pack_range(range) {
                        *slot = v;
                    } else {
                        fits = false;
                        break;
                    }
                }
                if fits {
                    self.0 = Repr::shared(Arc::new(SharedLocs::Packed {
                        len: total as u8,
                        spans,
                    }));
                    return;
                }
            }
        } else if total <= SHARED_PACKED
            && let Some(SharedLocs::Packed { len, spans }) = self.0.as_shared()
        {
            let start = usize::from(*len);
            let mut merged = *spans;
            let mut fits = true;
            for (slot, &range) in merged[start..total].iter_mut().zip(more) {
                if let Some(v) = pack_range(range) {
                    *slot = v;
                } else {
                    fits = false;
                    break;
                }
            }
            if fits {
                self.0 = Repr::shared(Arc::new(SharedLocs::Packed {
                    len: total as u8,
                    spans: merged,
                }));
                return;
            }
        }
        let all: Vec<(usize, usize)> = self.iter().chain(more.iter().copied()).collect();
        self.0 = Repr::shared(SharedLocs::from_ranges(&all));
    }

    /// Append every range of `other`, after this list's own.
    #[inline]
    pub fn append(&mut self, other: &Locations) {
        if other.is_empty() {
            return;
        }
        if self.is_empty() {
            *self = other.clone();
            return;
        }
        if let (Some(own), Some(add)) = (self.as_packed_copy(), other.as_packed_copy()) {
            let start = own.len();
            let count = add.len();
            let total = start + count;
            let ow = own.to_words();
            let aw = add.to_words();
            if total <= INLINE {
                let mut merged = ow;
                merged[start..total].copy_from_slice(&aw[..count]);
                if let Some(packed) = PackedLocations::try_from_words(merged) {
                    self.0 = Repr::packed(packed);
                } else {
                    self.0 = shared_from_packed_words(&merged[..total]);
                }
                return;
            }
            if total <= SHARED_PACKED {
                let mut spans = [0u32; SHARED_PACKED];
                spans[..start].copy_from_slice(&ow[..start]);
                spans[start..total].copy_from_slice(&aw[..count]);
                self.0 = Repr::shared(Arc::new(SharedLocs::Packed {
                    len: total as u8,
                    spans,
                }));
                return;
            }
        }
        self.append_slow(other);
    }

    fn append_slow(&mut self, other: &Locations) {
        other.with_slice(|slice| self.extend_from_slice(slice));
    }

    /// Fast equality relying on canonical storage: every constructor stores a
    /// list inline iff it fits in [`PackedLocations`], so a packed and a shared
    /// list never hold identical ranges.
    #[inline]
    fn fast_eq(&self, other: &Self) -> bool {
        if let (Some(a), Some(b)) = (self.0.as_packed(), other.0.as_packed()) {
            return a == b;
        }
        if self.0.shared_ptr_eq(&other.0) {
            return true;
        }
        !self.0.is_packed() && !other.0.is_packed() && self == other
    }
}

/// Stack-resident deduplication cache for batch `Locations` merges (e.g.
/// `pickRestart`, `join`, `AddContext`) when a fixed prefix or suffix pushes
/// repeated haps past the inline limit. Keeps identical spilled location
/// lists sharing one `Arc<SharedLocs>` with zero TLS or retained heap memory.
pub(crate) struct LocMergeCache {
    slots: [(Locations, Locations); 8],
    len: usize,
    next: usize,
}

impl LocMergeCache {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            slots: [const { (Locations::new(), Locations::new()) }; 8],
            len: 0,
            next: 0,
        }
    }

    #[inline]
    pub(crate) fn prepend_into(&mut self, prefix: &Locations, target: &mut Locations) {
        if prefix.is_empty() {
            return;
        }
        if target.is_empty() {
            *target = prefix.clone();
            return;
        }
        if let (Some(cur), Some(pre)) = (target.as_packed_copy(), prefix.as_packed_copy()) {
            let cur_len = cur.len();
            let pre_len = pre.len();
            if cur_len + pre_len <= INLINE {
                let cw = cur.to_words();
                let pw = pre.to_words();
                let mut merged = [0u32; INLINE];
                merged[..pre_len].copy_from_slice(&pw[..pre_len]);
                merged[pre_len..pre_len + cur_len].copy_from_slice(&cw[..cur_len]);
                if let Some(packed) = PackedLocations::try_from_words(merged) {
                    target.0 = Repr::packed(packed);
                    return;
                }
            }
        }
        self.prepend_spilled(prefix, target);
    }

    #[inline(never)]
    fn prepend_spilled(&mut self, prefix: &Locations, target: &mut Locations) {
        for (src, out) in &self.slots[..self.len] {
            if src.fast_eq(target) {
                *target = out.clone();
                return;
            }
        }
        let mut merged = prefix.clone();
        merged.append(target);
        let idx = if self.len < self.slots.len() {
            let i = self.len;
            self.len += 1;
            i
        } else {
            let i = self.next;
            self.next = (self.next + 1) & 7;
            i
        };
        let old = std::mem::replace(target, merged.clone());
        self.slots[idx] = (old, merged);
    }

    #[inline]
    pub(crate) fn append_into(&mut self, target: &mut Locations, suffix: &Locations) {
        if suffix.is_empty() {
            return;
        }
        if target.is_empty() {
            *target = suffix.clone();
            return;
        }
        if let (Some(own), Some(add)) = (target.as_packed_copy(), suffix.as_packed_copy()) {
            let start = own.len();
            let count = add.len();
            if start + count <= INLINE {
                let ow = own.to_words();
                let aw = add.to_words();
                let mut merged = ow;
                merged[start..start + count].copy_from_slice(&aw[..count]);
                if let Some(packed) = PackedLocations::try_from_words(merged) {
                    target.0 = Repr::packed(packed);
                    return;
                }
            }
        }
        self.append_spilled(target, suffix);
    }

    #[inline(never)]
    fn append_spilled(&mut self, target: &mut Locations, suffix: &Locations) {
        for (src, out) in &self.slots[..self.len] {
            if src.fast_eq(target) {
                *target = out.clone();
                return;
            }
        }
        let mut merged = target.clone();
        merged.append(suffix);
        let idx = if self.len < self.slots.len() {
            let i = self.len;
            self.len += 1;
            i
        } else {
            let i = self.next;
            self.next = (self.next + 1) & 7;
            i
        };
        let old = std::mem::replace(target, merged.clone());
        self.slots[idx] = (old, merged);
    }

    #[inline]
    pub(crate) fn extend_into(&mut self, target: &mut Locations, more: &[(usize, usize)]) {
        if more.is_empty() {
            return;
        }
        if let Some(cur) = target.as_packed_copy() {
            let cur_len = cur.len();
            let total = cur_len + more.len();
            if total <= INLINE {
                let mut merged = cur.to_words();
                let mut fits = true;
                for (slot, &range) in merged[cur_len..total].iter_mut().zip(more) {
                    if let Some(v) = pack_range(range) {
                        *slot = v;
                    } else {
                        fits = false;
                        break;
                    }
                }
                if fits && let Some(packed) = PackedLocations::try_from_words(merged) {
                    target.0 = Repr::packed(packed);
                    return;
                }
            }
        }
        self.extend_spilled(target, more);
    }

    #[inline(never)]
    fn extend_spilled(&mut self, target: &mut Locations, more: &[(usize, usize)]) {
        for (src, out) in &self.slots[..self.len] {
            if src.fast_eq(target) {
                *target = out.clone();
                return;
            }
        }
        let mut merged = target.clone();
        merged.extend_from_slice(more);
        let idx = if self.len < self.slots.len() {
            let i = self.len;
            self.len += 1;
            i
        } else {
            let i = self.next;
            self.next = (self.next + 1) & 7;
            i
        };
        let old = std::mem::replace(target, merged.clone());
        self.slots[idx] = (old, merged);
    }
}

impl Default for Locations {
    fn default() -> Self {
        Self::new()
    }
}

impl From<Vec<(usize, usize)>> for Locations {
    fn from(ranges: Vec<(usize, usize)>) -> Self {
        let mut locations = Self::new();
        locations.extend_from_slice(&ranges);
        locations
    }
}

impl From<&[(usize, usize)]> for Locations {
    fn from(ranges: &[(usize, usize)]) -> Self {
        let mut locations = Self::new();
        locations.extend_from_slice(ranges);
        locations
    }
}

impl FromIterator<(usize, usize)> for Locations {
    fn from_iter<I: IntoIterator<Item = (usize, usize)>>(iter: I) -> Self {
        let mut iter = iter.into_iter();
        let mut spans = [0_u32; INLINE];
        let mut len = 0_usize;
        while let Some(range) = iter.next() {
            if len < INLINE
                && let Some(packed) = pack_range(range)
            {
                spans[len] = packed;
                len += 1;
                continue;
            }
            let mut out = Self::from_packed(spans);
            out.push(range);
            for rest in iter {
                out.push(rest);
            }
            return out;
        }
        Self::from_packed(spans)
    }
}

impl PartialEq for Locations {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl Eq for Locations {}

impl PartialEq<Vec<(usize, usize)>> for Locations {
    fn eq(&self, other: &Vec<(usize, usize)>) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter().copied())
    }
}

impl std::hash::Hash for Locations {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.len().hash(state);
        for range in self.iter() {
            range.hash(state);
        }
    }
}

impl fmt::Debug for Locations {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<'a> IntoIterator for &'a Locations {
    type Item = (usize, usize);
    type IntoIter = Iter<'a>;

    fn into_iter(self) -> Iter<'a> {
        self.iter()
    }
}

/// The ranges of a [`Locations`], oldest first.
#[derive(Clone, Debug)]
pub struct Iter<'a> {
    locations: &'a Locations,
    front: usize,
    back: usize,
}

impl Iterator for Iter<'_> {
    type Item = (usize, usize);

    fn next(&mut self) -> Option<(usize, usize)> {
        if self.front == self.back {
            return None;
        }
        let range = self.locations.get(self.front);
        self.front += 1;
        range
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.back - self.front;
        (left, Some(left))
    }
}

impl DoubleEndedIterator for Iter<'_> {
    fn next_back(&mut self) -> Option<(usize, usize)> {
        if self.front == self.back {
            return None;
        }
        self.back -= 1;
        self.locations.get(self.back)
    }
}

impl ExactSizeIterator for Iter<'_> {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_range_is_the_list_that_a_push_makes() {
        for (begin, length) in [(0u32, 0u16), (7, 3), (u32::MAX, u16::MAX)] {
            let one = Locations::one(begin, length);
            let range = (begin as usize, begin as usize + usize::from(length));
            assert_eq!(one, Locations::from(&[range][..]));
            assert_eq!(
                one.is_inline(),
                begin < PACKED_BEGIN_LIMIT && u32::from(length) <= PACKED_MAX_LEN
            );
            assert_eq!(one.get(0), Some(range));
            assert_eq!(one.len(), 1);
        }
    }

    #[test]
    fn a_range_longer_than_a_word_keeps_its_exact_value() {
        let long = usize::from(u16::MAX) + 1;
        for range in [(5, 5 + long), (5, 5 + long - 1), (7, 3)] {
            let mut locations = Locations::from(vec![(1, 2)]);
            locations.push(range);
            assert_eq!(locations.to_vec(), vec![(1, 2), range]);
            assert!(!locations.is_inline());
        }
    }

    #[test]
    fn a_range_past_u32_keeps_its_exact_value() {
        let far = usize::try_from(u64::from(u32::MAX) + 7).expect("a 64-bit target");
        let locations = Locations::from(vec![(far, far + 1)]);
        assert_eq!(locations.to_vec(), vec![(far, far + 1)]);
    }

    #[test]
    fn append_keeps_the_order_and_equality_ignores_the_storage() {
        let mut left = Locations::from(vec![(1, 2)]);
        left.append(&Locations::from(vec![(3, 4), (5, 6), (7, 8)]));
        assert!(left.is_inline());
        assert_eq!(left, vec![(1, 2), (3, 4), (5, 6), (7, 8)]);
        let many: Vec<(usize, usize)> = (0..=INLINE).map(|index| (index, index + 1)).collect();
        let mut spilled = Locations::from(many.clone());
        spilled.append(&Locations::new());
        assert!(!spilled.is_inline());
        assert_eq!(spilled, Locations::from(many.clone()));
        // Lists in place that are too long together move to the heap.
        let mut joined = Locations::from(many[..INLINE].to_vec());
        joined.append(&Locations::from(many[INLINE..].to_vec()));
        assert_eq!(joined, many);
        assert_eq!(
            left.iter().rev().collect::<Vec<_>>(),
            vec![(7, 8), (5, 6), (3, 4), (1, 2)]
        );
        assert_eq!(format!("{left:?}"), "[(1, 2), (3, 4), (5, 6), (7, 8)]");
    }

    #[test]
    fn shared_repr_clone_drop_and_send() {
        let wide = Locations::one(u32::MAX, 3);
        let shared_packed = Locations::from(vec![(20_000, 20_001); 3]);
        for loc in [wide, shared_packed] {
            assert!(!loc.is_inline());
            let cloned = loc.clone();
            assert_eq!(loc, cloned);
            drop(loc);
            let moved = std::thread::spawn(move || cloned.to_vec())
                .join()
                .expect("thread");
            assert!(!moved.is_empty());
        }
        let mut cache = LocMergeCache::new();
        let pre = Locations::from(vec![(1, 2); 5]);
        for _ in 0..10 {
            let mut target = Locations::from(vec![(3, 4)]);
            cache.prepend_into(&pre, &mut target);
            assert_eq!(target.len(), 6);
        }
    }

    #[test]
    fn packed_encoding_boundaries_round_trip() {
        let cases: &[(&[(usize, usize)], bool)] = &[
            // 3-span medium boundary: begin 16383 vs 16384, len 0/63 vs 64.
            (&[(0, 0), (16_383, 16_383 + 63), (10, 10)], true),
            (&[(16_384, 16_385), (1, 2), (3, 4)], false),
            (&[(0, 64), (1, 2), (3, 4)], false),
            // 4-span compact boundary: begin 4095 vs 4096, len 1/8 vs 0/9.
            (&[(0, 1), (4_095, 4_095 + 8), (10, 12), (20, 28)], true),
            (&[(4_096, 4_097), (1, 2), (3, 4), (5, 6)], false),
            (&[(0, 0), (1, 2), (3, 4), (5, 6)], false),
            (&[(0, 9), (1, 2), (3, 4), (5, 6)], false),
        ];
        for &(ranges, expect_inline) in cases {
            let loc = Locations::from(ranges);
            assert_eq!(loc.is_inline(), expect_inline, "{ranges:?}");
            assert_eq!(loc.to_vec(), ranges);
            for (idx, &expected) in ranges.iter().enumerate() {
                assert_eq!(loc.get(idx), Some(expected));
            }
        }
    }
}
