//! Pure-Rust, zero-unsafe, bounded parser for macOS Finder Sidebar Favorites
//! (`com.apple.LSSharedFileList.FavoriteItems.{sfl4,sfl3,sfl2}` binary plist
//! NSKeyedArchiver + macOS `book` bookmark blobs).
//!
//! Compiles and is tested on all platforms (Linux, macOS, Windows, Miri).

#![forbid(unsafe_code)]

use std::path::PathBuf;

pub const MAX_SFL_BYTES: usize = 2 * 1024 * 1024;
const MAX_BPLIST_OBJECTS: usize = 16_384;
const MAX_DEPTH: usize = 32;
const MAX_FAVORITES: usize = 64;
const MAX_TOC_ENTRIES: usize = 256;

/// One user-pinned Finder sidebar favorite extracted from `.sfl2`/`.sfl3`/`.sfl4`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FinderFavorite {
    pub label: String,
    pub path: PathBuf,
}

/// Extract Finder Sidebar Favorites from a raw `.sfl2`/`.sfl3`/`.sfl4` binary plist.
/// Never panics; returns empty on malformed, truncated, or unsupported input.
pub fn parse_finder_favorites(data: &[u8]) -> Vec<FinderFavorite> {
    if data.len() > MAX_SFL_BYTES {
        return Vec::new();
    }
    let Some(plist) = Bplist::parse(data) else {
        return Vec::new();
    };
    let Some(objects_idx) = plist.keyed_objects_array() else {
        return Vec::new();
    };
    let Some(BplistVal::Array(objects)) = plist.get(objects_idx) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for &obj_idx in objects {
        if out.len() >= MAX_FAVORITES {
            break;
        }
        let Some(BplistVal::Dict(entries)) = plist.get(obj_idx) else {
            continue;
        };
        let mut bookmark_blob: Option<&[u8]> = None;
        let mut explicit_name: Option<String> = None;

        // Handle both direct bplist Dict entries and NSKeyedArchiver `NSDictionary`
        // (`NS.keys` / `NS.objects` parallel arrays), plus `NSMutableData` (`NS.data`).
        let mut ns_keys_idx: Option<usize> = None;
        let mut ns_vals_idx: Option<usize> = None;

        for &(k_idx, v_idx) in entries {
            let Some(BplistVal::Str(key)) = plist.get(k_idx) else {
                continue;
            };
            if key == "Bookmark" {
                if let Some(blob) = extract_bookmark_blob(&plist, objects, v_idx) {
                    bookmark_blob = Some(blob);
                }
            } else if key == "Name" {
                if let Some(BplistVal::Str(name)) = plist.resolve_uid(v_idx, objects, 0)
                    && !name.is_empty()
                {
                    explicit_name = Some(name.clone());
                }
            } else if key == "NS.keys" {
                ns_keys_idx = Some(v_idx);
            } else if key == "NS.objects" {
                ns_vals_idx = Some(v_idx);
            }
        }

        if bookmark_blob.is_none()
            && let (Some(k_arr_idx), Some(v_arr_idx)) = (ns_keys_idx, ns_vals_idx)
            && let (Some(BplistVal::Array(ks)), Some(BplistVal::Array(vs))) = (
                plist.resolve_uid(k_arr_idx, objects, 0),
                plist.resolve_uid(v_arr_idx, objects, 0),
            )
        {
            for (&k_uid, &v_uid) in ks.iter().zip(vs.iter()) {
                let Some(BplistVal::Str(key)) = plist.resolve_uid(k_uid, objects, 0) else {
                    continue;
                };
                if key == "Bookmark" {
                    if let Some(blob) = extract_bookmark_blob(&plist, objects, v_uid) {
                        bookmark_blob = Some(blob);
                    }
                } else if key == "Name"
                    && let Some(BplistVal::Str(name)) = plist.resolve_uid(v_uid, objects, 0)
                    && !name.is_empty()
                {
                    explicit_name = Some(name.clone());
                }
            }
        }

        let Some(blob) = bookmark_blob else {
            continue;
        };
        let Some(path) = parse_macos_bookmark_path(blob) else {
            continue;
        };
        let label = explicit_name.unwrap_or_else(|| {
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("/")
                .to_owned()
        });
        out.push(FinderFavorite { label, path });
    }
    out
}

fn extract_bookmark_blob<'a>(
    plist: &Bplist<'a>,
    objects: &[usize],
    idx: usize,
) -> Option<&'a [u8]> {
    match plist.resolve_uid(idx, objects, 0)? {
        BplistVal::Data(blob) => Some(blob),
        BplistVal::Dict(sub) => sub.iter().find_map(|&(sk, sv)| {
            matches!(plist.get(sk), Some(BplistVal::Str(s)) if s == "NS.data")
                .then(|| match plist.resolve_uid(sv, objects, 0) {
                    Some(BplistVal::Data(b)) => Some(*b),
                    _ => None,
                })
                .flatten()
        }),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Bounded Apple binary plist (`bplist00`) decoder
// ---------------------------------------------------------------------------

enum BplistVal<'a> {
    Other,
    Data(&'a [u8]),
    Str(String),
    Uid(usize),
    Array(Vec<usize>),
    Dict(Vec<(usize, usize)>),
}

struct Bplist<'a> {
    top_object: usize,
    objects: Vec<BplistVal<'a>>,
}

impl<'a> Bplist<'a> {
    fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 40 || &data[..8] != b"bplist00" {
            return None;
        }
        let trailer = &data[data.len() - 32..];
        let offset_int_size = usize::from(trailer[6]);
        let object_ref_size = usize::from(trailer[7]);
        let num_objects = usize::try_from(u64_be(trailer, 8)?).ok()?;
        let top_object = usize::try_from(u64_be(trailer, 16)?).ok()?;
        let offset_table_offset = usize::try_from(u64_be(trailer, 24)?).ok()?;

        if !matches!(offset_int_size, 1 | 2 | 4 | 8)
            || !matches!(object_ref_size, 1 | 2 | 4 | 8)
            || num_objects == 0
            || num_objects > MAX_BPLIST_OBJECTS
            || top_object >= num_objects
        {
            return None;
        }
        let table_bytes = num_objects.checked_mul(offset_int_size)?;
        let table_end = offset_table_offset.checked_add(table_bytes)?;
        if table_end > data.len() - 32 {
            return None;
        }

        let mut offsets = Vec::with_capacity(num_objects);
        for i in 0..num_objects {
            let off = read_uint_be(
                data,
                offset_table_offset + i * offset_int_size,
                offset_int_size,
            )?;
            if off < 8 || off >= offset_table_offset {
                return None;
            }
            offsets.push(off);
        }

        let mut objects = Vec::with_capacity(num_objects);
        for &off in &offsets {
            let val = decode_object(data, off, offset_table_offset, object_ref_size, num_objects)?;
            objects.push(val);
        }

        Some(Self {
            top_object,
            objects,
        })
    }

    fn get(&self, idx: usize) -> Option<&BplistVal<'a>> {
        self.objects.get(idx)
    }

    fn keyed_objects_array(&self) -> Option<usize> {
        let BplistVal::Dict(entries) = self.get(self.top_object)? else {
            return None;
        };
        for &(k_idx, v_idx) in entries {
            if let Some(BplistVal::Str(k)) = self.get(k_idx)
                && k == "$objects"
            {
                return Some(v_idx);
            }
        }
        None
    }

    fn resolve_uid(
        &self,
        idx: usize,
        keyed_objects: &[usize],
        depth: usize,
    ) -> Option<&BplistVal<'a>> {
        if depth >= MAX_DEPTH {
            return None;
        }
        match self.get(idx)? {
            BplistVal::Uid(uid) => {
                let target = *keyed_objects.get(*uid)?;
                if target == idx {
                    return None;
                }
                self.resolve_uid(target, keyed_objects, depth + 1)
            }
            other => Some(other),
        }
    }
}

fn decode_object<'a>(
    data: &'a [u8],
    off: usize,
    limit: usize,
    ref_size: usize,
    num_objects: usize,
) -> Option<BplistVal<'a>> {
    let marker = *data.get(off)?;
    let kind = marker >> 4;
    let info = usize::from(marker & 0x0F);

    match kind {
        0x0..=0x3 => Some(BplistVal::Other),
        0x4 => {
            let (len, body_off) = read_length(data, off, info, limit)?;
            let end = body_off.checked_add(len)?;
            if end > limit {
                return None;
            }
            Some(BplistVal::Data(&data[body_off..end]))
        }
        0x5 => {
            let (len, body_off) = read_length(data, off, info, limit)?;
            let end = body_off.checked_add(len)?;
            if end > limit {
                return None;
            }
            Some(BplistVal::Str(
                String::from_utf8_lossy(&data[body_off..end]).into_owned(),
            ))
        }
        0x6 => {
            let (chars, body_off) = read_length(data, off, info, limit)?;
            let bytes = chars.checked_mul(2)?;
            let end = body_off.checked_add(bytes)?;
            if end > limit {
                return None;
            }
            let units: Vec<u16> = data[body_off..end]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect();
            Some(BplistVal::Str(String::from_utf16_lossy(&units)))
        }
        0x8 => {
            let byte_len = info.checked_add(1)?;
            if byte_len > 8 || off.checked_add(1 + byte_len)? > limit {
                return None;
            }
            let uid = read_uint_be(data, off + 1, byte_len)?;
            Some(BplistVal::Uid(uid))
        }
        0xA => {
            let (count, body_off) = read_length(data, off, info, limit)?;
            if count > MAX_BPLIST_OBJECTS {
                return None;
            }
            let bytes = count.checked_mul(ref_size)?;
            if body_off.checked_add(bytes)? > limit {
                return None;
            }
            let mut items = Vec::with_capacity(count);
            for i in 0..count {
                let r = read_uint_be(data, body_off + i * ref_size, ref_size)?;
                if r >= num_objects {
                    return None;
                }
                items.push(r);
            }
            Some(BplistVal::Array(items))
        }
        0xD => {
            let (count, body_off) = read_length(data, off, info, limit)?;
            if count > MAX_BPLIST_OBJECTS {
                return None;
            }
            let half = count.checked_mul(ref_size)?;
            let total = half.checked_mul(2)?;
            if body_off.checked_add(total)? > limit {
                return None;
            }
            let mut pairs = Vec::with_capacity(count);
            for i in 0..count {
                let k = read_uint_be(data, body_off + i * ref_size, ref_size)?;
                let v = read_uint_be(data, body_off + half + i * ref_size, ref_size)?;
                if k >= num_objects || v >= num_objects {
                    return None;
                }
                pairs.push((k, v));
            }
            Some(BplistVal::Dict(pairs))
        }
        _ => Some(BplistVal::Other),
    }
}

fn read_length(data: &[u8], off: usize, info: usize, limit: usize) -> Option<(usize, usize)> {
    if info < 0x0F {
        return Some((info, off.checked_add(1)?));
    }
    let int_marker = *data.get(off.checked_add(1)?)?;
    if (int_marker >> 4) != 0x1 {
        return None;
    }
    let shift = usize::from(int_marker & 0x0F);
    if shift > 3 {
        return None;
    }
    let byte_len = 1usize << shift;
    let body_off = off.checked_add(2)?.checked_add(byte_len)?;
    if body_off > limit {
        return None;
    }
    let len = read_uint_be(data, off + 2, byte_len)?;
    Some((len, body_off))
}

// ---------------------------------------------------------------------------
// macOS `book` bookmark data path extractor
// ---------------------------------------------------------------------------

/// Extract an absolute filesystem path from a macOS `book` bookmark data blob.
pub fn parse_macos_bookmark_path(blob: &[u8]) -> Option<PathBuf> {
    if blob.len() < 48 || &blob[..4] != b"book" {
        return None;
    }
    let header_size = u32_le(blob, 12)? as usize;
    if header_size < 16 || header_size >= blob.len() {
        return None;
    }
    let data_base = header_size;
    let first_toc_rel = u32_le(blob, data_base)? as usize;
    let mut toc_off = data_base.checked_add(first_toc_rel)?;

    let mut path_components: Option<Vec<String>> = None;
    let mut volume_path: Option<String> = None;

    let mut toc_hops = 0usize;
    while toc_off != 0 && toc_hops < 8 {
        toc_hops += 1;
        if toc_off.checked_add(20)? > blob.len() {
            break;
        }
        let next_rel = u32_le(blob, toc_off + 12)? as usize;
        let count = (u32_le(blob, toc_off + 16)? as usize).min(MAX_TOC_ENTRIES);
        let entries_start = toc_off + 20;

        for i in 0..count {
            let e_off = entries_start.checked_add(i.checked_mul(12)?)?;
            if e_off.checked_add(12)? > blob.len() {
                break;
            }
            let tag = u32_le(blob, e_off)?;
            let val_rel = u32_le(blob, e_off + 4)? as usize;
            let val_off = data_base.checked_add(val_rel)?;

            if tag == 0x1004 {
                // kBookmarkPath: array of UTF-8 path components.
                path_components = read_bookmark_string_array(blob, data_base, val_off);
            } else if tag == 0x2002 {
                // kBookmarkVolumePath: UTF-8 string (e.g. "/" or "/Volumes/External").
                volume_path = read_bookmark_string(blob, val_off);
            }
        }

        toc_off = if next_rel == 0 {
            0
        } else {
            data_base.checked_add(next_rel)?
        };
    }

    let components = path_components?;
    if components.is_empty() {
        return None;
    }
    let (mut path, vol_parts): (PathBuf, Vec<&str>) = match volume_path.as_deref() {
        Some(vol) if vol.starts_with('/') && vol != "/" => (
            PathBuf::from(vol),
            vol.split('/').filter(|s| !s.is_empty()).collect(),
        ),
        _ => (PathBuf::from("/"), Vec::new()),
    };
    let clean: Vec<&str> = components
        .iter()
        .map(String::as_str)
        .filter(|c| !c.is_empty() && *c != "." && *c != "..")
        .collect();
    // Avoid `/Volumes/Ext/Volumes/Ext/...` when kBookmarkPath already includes volume prefix.
    let skip = if !vol_parts.is_empty()
        && clean.len() >= vol_parts.len()
        && clean[..vol_parts.len()] == vol_parts[..]
    {
        vol_parts.len()
    } else {
        0
    };
    for comp in &clean[skip..] {
        path.push(comp);
    }
    Some(path)
}

fn read_bookmark_string(blob: &[u8], off: usize) -> Option<String> {
    if off.checked_add(8)? > blob.len() {
        return None;
    }
    let len = u32_le(blob, off)? as usize;
    let ty = u32_le(blob, off + 4)?;
    if ty != 0x0101 || len > 4096 {
        return None;
    }
    let end = off.checked_add(8)?.checked_add(len)?;
    if end > blob.len() {
        return None;
    }
    Some(String::from_utf8_lossy(&blob[off + 8..end]).into_owned())
}

fn read_bookmark_string_array(blob: &[u8], data_base: usize, off: usize) -> Option<Vec<String>> {
    if off.checked_add(8)? > blob.len() {
        return None;
    }
    let byte_len = u32_le(blob, off)? as usize;
    let ty = u32_le(blob, off + 4)?;
    if ty != 0x0601 || byte_len > 4096 {
        return None;
    }
    let count = (byte_len / 4).min(128);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let item_rel = u32_le(blob, off + 8 + i * 4)? as usize;
        let item_off = data_base.checked_add(item_rel)?;
        if let Some(s) = read_bookmark_string(blob, item_off) {
            out.push(s);
        }
    }
    Some(out)
}

fn u32_le(data: &[u8], off: usize) -> Option<u32> {
    let s = data.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn u64_be(data: &[u8], off: usize) -> Option<u64> {
    let s = data.get(off..off.checked_add(8)?)?;
    Some(u64::from_be_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

fn read_uint_be(data: &[u8], off: usize, size: usize) -> Option<usize> {
    let s = data.get(off..off.checked_add(size)?)?;
    let mut val = 0u64;
    for &b in s {
        val = (val << 8) | u64::from(b);
    }
    usize::try_from(val).ok()
}
