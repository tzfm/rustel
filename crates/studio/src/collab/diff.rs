//! Minimal UTF-8 / UTF-16 incremental text diffs for Yjs synchronization.

/// A single minimal contiguous replacement transforming `old` into `new`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TextDiff<'a> {
    /// Byte offset in `old` (and `new`) where the change starts.
    pub start_byte: usize,
    /// Number of bytes removed from `old` starting at `start_byte`.
    pub delete_bytes: usize,
    /// UTF-16 code-unit offset matching Yjs / `yrs::OffsetKind::Utf16`.
    pub start_utf16: u32,
    /// UTF-16 code units removed from `old`.
    pub delete_utf16: u32,
    /// Slice of `new` inserted at `start_byte` / `start_utf16`.
    pub insert: &'a str,
}

/// Compute the minimal single-span replacement transforming `old` into `new`.
///
/// Returns `None` when `old == new`. Always splits on valid UTF-8 character
/// boundaries so surrogate pairs and multi-byte glyphs are never bisected.
pub fn minimal_diff<'a>(old: &str, new: &'a str) -> Option<TextDiff<'a>> {
    if old == new {
        return None;
    }

    let mut prefix_bytes = 0usize;
    let mut prefix_utf16 = 0u32;
    for (oc, nc) in old.chars().zip(new.chars()) {
        if oc != nc {
            break;
        }
        prefix_bytes += oc.len_utf8();
        prefix_utf16 = prefix_utf16.saturating_add(oc.len_utf16() as u32);
    }

    let old_rem = &old[prefix_bytes..];
    let new_rem = &new[prefix_bytes..];

    let mut suffix_bytes = 0usize;
    for (oc, nc) in old_rem.chars().rev().zip(new_rem.chars().rev()) {
        if oc != nc {
            break;
        }
        suffix_bytes += oc.len_utf8();
    }

    let delete_bytes = old_rem.len().saturating_sub(suffix_bytes);
    let insert_bytes = new_rem.len().saturating_sub(suffix_bytes);
    let deleted = &old_rem[..delete_bytes];
    let delete_utf16 = deleted.encode_utf16().count() as u32;
    let insert = &new_rem[..insert_bytes];

    Some(TextDiff {
        start_byte: prefix_bytes,
        delete_bytes,
        start_utf16: prefix_utf16,
        delete_utf16,
        insert,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply_byte_diff(old: &str, diff: &TextDiff<'_>) -> String {
        let mut out = String::with_capacity(old.len() - diff.delete_bytes + diff.insert.len());
        out.push_str(&old[..diff.start_byte]);
        out.push_str(diff.insert);
        out.push_str(&old[diff.start_byte + diff.delete_bytes..]);
        out
    }

    #[test]
    fn identical_strings_return_none() {
        assert_eq!(minimal_diff("s(\"bd\")", "s(\"bd\")"), None);
    }

    #[test]
    fn single_insertion_deletion_and_replacement_roundtrip() {
        for (old, new) in [
            ("s(\"bd\")", "s(\"bd sd\")"),
            ("s(\"bd sd\")", "s(\"bd\")"),
            ("note(\"c3 e3\")", "note(\"d3 f3\")"),
            ("", "hello"),
            ("hello", ""),
            ("note(\"c3 🎵\")", "note(\"c3 🎶!\")"),
        ] {
            let diff = minimal_diff(old, new).expect("different strings produce a diff");
            assert_eq!(apply_byte_diff(old, &diff), new);
        }
    }

    #[test]
    fn utf16_offsets_handle_surrogate_pairs() {
        // 🎵 is 4 UTF-8 bytes and 2 UTF-16 code units.
        let old = "a🎵b";
        let new = "a🎵c";
        let diff = minimal_diff(old, new).expect("diff");
        assert_eq!(diff.start_byte, 5);
        assert_eq!(diff.start_utf16, 3);
        assert_eq!(diff.delete_utf16, 1);
        assert_eq!(diff.insert, "c");
    }
}
