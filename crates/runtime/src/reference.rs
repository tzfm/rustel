//! Unified reference catalog exposed to Studio and other hosts without
//! requiring consumers to depend on `rustel-jsruntime`.

use rustel_core::reference::ReferenceEntry;

/// Core pattern and score reference entries.
pub fn reference_entries() -> impl Iterator<Item = &'static ReferenceEntry> {
    rustel_jsruntime::reference_entries()
}

/// Graph-scoped KabelSalat reference entries.
pub fn kabelsalat_reference_entries() -> impl Iterator<Item = &'static ReferenceEntry> {
    rustel_jsruntime::kabelsalat_reference_entries()
}

/// Hydra-scoped reference entries for visuals sketches.
#[cfg(feature = "hydra")]
pub fn hydra_reference_entries() -> impl Iterator<Item = &'static ReferenceEntry> {
    rustel_jsruntime::hydra_reference_entries()
}

/// SuperCollider-scoped reference entries for `.scd` scenes.
#[cfg(feature = "supercollider")]
pub fn supercollider_reference_entries() -> impl Iterator<Item = &'static ReferenceEntry> {
    rustel_supercollider::REFERENCE_ENTRIES.iter()
}
