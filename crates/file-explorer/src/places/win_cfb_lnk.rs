//! Pure-Rust, zero-unsafe, bounded parser for Windows Explorer Quick Access
//! (`f01b4d95cf55d32a.automaticDestinations-ms` OLE Compound File + `DestList` + `.lnk`).
//!
//! Compiles and is tested on all platforms (Linux, macOS, Windows, Miri).

#![forbid(unsafe_code)]

use std::path::PathBuf;

/// Hard safety caps preventing OOM or infinite FAT cycles on malformed input.
pub const MAX_CFB_BYTES: usize = 2 * 1024 * 1024;
const MAX_STREAMS: usize = 1024;
const MAX_CHAIN_HOPS: usize = 4_096;
const MAX_STREAM_READ: usize = 256 * 1024;
const MAX_DEST_ENTRIES: usize = 256;

const CFB_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
const ENDOFCHAIN: u32 = 0xFFFF_FFFE;
const FREESECT: u32 = 0xFFFF_FFFF;
const NOSTREAM: u32 = 0xFFFF_FFFF;

const LNK_HEADER_SIZE: usize = 76;
const LNK_CLSID: [u8; 16] = [
    0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
];

/// One user-pinned Quick Access folder extracted from `automaticDestinations-ms`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuickAccessPin {
    pub label: String,
    pub path: PathBuf,
    pub pin_order: i32,
    pub is_network: bool,
}

/// Parse pinned Quick Access folder items from a raw `automaticDestinations-ms` blob.
/// Never panics; returns an empty list on corrupt, truncated, or unsupported blobs.
pub fn parse_quick_access_pins(data: &[u8]) -> Vec<QuickAccessPin> {
    if data.len() > MAX_CFB_BYTES {
        return Vec::new();
    }
    let Some(cfb) = CfbFile::parse(data) else {
        return Vec::new();
    };
    let Some(dest_bytes) = cfb.read_stream_ci("DestList") else {
        return Vec::new();
    };
    let mut entries = parse_dest_list(&dest_bytes);
    entries.sort_by_key(|e| e.pin_status);

    let mut out = Vec::new();
    for entry in entries {
        // Resolve the target path from the hex-named `.lnk` stream first,
        // falling back to the path stored directly in `DestList`.
        let stream_name = format!("{:x}", entry.entry_id);
        let lnk_path = cfb
            .read_stream_ci(&stream_name)
            .and_then(|bytes| parse_lnk_target_path(&bytes));

        let raw_path = lnk_path
            .or_else(|| looks_like_filesystem_path(&entry.path).then_some(entry.path.clone()));
        let Some(raw_path) = raw_path else {
            continue;
        };
        let cleaned = clean_windows_path(&raw_path);
        if cleaned.is_empty() {
            continue;
        }
        let is_network = cleaned.starts_with(r"\\");
        let label = folder_label(&cleaned);
        out.push(QuickAccessPin {
            label,
            path: PathBuf::from(cleaned),
            pin_order: entry.pin_status,
            is_network,
        });
    }
    out
}

fn looks_like_filesystem_path(s: &str) -> bool {
    let b = s.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
        || s.starts_with(r"\\")
}

fn clean_windows_path(s: &str) -> String {
    let trimmed = s.trim_matches('\0').trim();
    if let Some(rest) = trimmed.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = trimmed.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn folder_label(path: &str) -> String {
    let trimmed = path.trim_end_matches(['\\', '/']);
    if let Some((_, tail)) = trimmed.rsplit_once(['\\', '/'])
        && !tail.is_empty()
    {
        return tail.to_owned();
    }
    path.to_owned()
}

// ---------------------------------------------------------------------------
// Bounded OLE Compound File (CFB v3 / v4) reader
// ---------------------------------------------------------------------------

struct DirSlot {
    name: String,
    obj_type: u8,
    start_sector: u32,
    stream_size: u64,
}

struct CfbFile<'a> {
    data: &'a [u8],
    sector_size: usize,
    mini_sector_size: usize,
    mini_cutoff: u64,
    fat: Vec<u32>,
    mini_fat: Vec<u32>,
    mini_stream: Vec<u8>,
    dirs: Vec<DirSlot>,
}

impl<'a> CfbFile<'a> {
    fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 512 || data[..8] != CFB_MAGIC {
            return None;
        }
        let major_ver = u16_le(data, 0x1A)?;
        let sector_shift = u16_le(data, 0x1E)?;
        let mini_shift = u16_le(data, 0x20)?;
        let sector_size = match (major_ver, sector_shift) {
            (3, 9) => 512usize,
            (4, 12) => 4096usize,
            _ => return None,
        };
        if mini_shift != 6 || data.len() < sector_size {
            return None;
        }
        let mini_sector_size = 64usize;
        let first_dir_sector = u32_le(data, 0x30)?;
        let mini_cutoff = u64::from(u32_le(data, 0x38)?);
        let first_mini_fat_sector = u32_le(data, 0x3C)?;
        let first_difat_sector = u32_le(data, 0x44)?;
        let num_difat_sectors = u32_le(data, 0x48)? as usize;

        // Gather FAT sector indices from header DIFAT (109 entries at 0x4C) + DIFAT chain.
        let mut fat_sectors = Vec::new();
        for i in 0..109usize {
            let sect = u32_le(data, 0x4C + i * 4)?;
            if sect == FREESECT || sect == ENDOFCHAIN {
                break;
            }
            fat_sectors.push(sect);
        }

        let mut difat_cur = first_difat_sector;
        let mut difat_hops = 0usize;
        let entries_per_sector = sector_size / 4;
        while difat_cur != ENDOFCHAIN
            && difat_cur != FREESECT
            && difat_hops < num_difat_sectors.min(64)
        {
            difat_hops += 1;
            let off = sector_offset(difat_cur, sector_size, data.len())?;
            for i in 0..(entries_per_sector - 1) {
                let sect = u32_le(data, off + i * 4)?;
                if sect == FREESECT || sect == ENDOFCHAIN {
                    break;
                }
                if fat_sectors.len() < MAX_CHAIN_HOPS {
                    fat_sectors.push(sect);
                }
            }
            difat_cur = u32_le(data, off + (entries_per_sector - 1) * 4)?;
        }

        // Build FAT table.
        let mut fat = Vec::with_capacity(fat_sectors.len().saturating_mul(entries_per_sector));
        for &sect in &fat_sectors {
            let off = sector_offset(sect, sector_size, data.len())?;
            for i in 0..entries_per_sector {
                fat.push(u32_le(data, off + i * 4)?);
            }
        }

        // Read Directory stream.
        let dir_bytes = read_fat_chain(data, &fat, first_dir_sector, sector_size, MAX_STREAM_READ)?;
        let mut dirs = Vec::new();
        let count = (dir_bytes.len() / 128).min(MAX_STREAMS);
        for i in 0..count {
            let base = i * 128;
            let obj_type = dir_bytes[base + 0x42];
            if obj_type == 0 {
                continue;
            }
            let name_len = usize::from(u16_le(&dir_bytes, base + 0x40)?).min(64);
            let name = decode_utf16le(&dir_bytes[base..base + name_len]);
            let start_sector = u32_le(&dir_bytes, base + 0x74)?;
            let stream_size = if major_ver == 3 {
                u64::from(u32_le(&dir_bytes, base + 0x78)?)
            } else {
                u64_le(&dir_bytes, base + 0x78)?
            };
            dirs.push(DirSlot {
                name,
                obj_type,
                start_sector,
                stream_size,
            });
        }

        // Build MiniFAT + Root Entry's MiniStream if present.
        let mini_fat = if first_mini_fat_sector != ENDOFCHAIN && first_mini_fat_sector != FREESECT {
            let raw = read_fat_chain(
                data,
                &fat,
                first_mini_fat_sector,
                sector_size,
                MAX_STREAM_READ,
            )
            .unwrap_or_default();
            raw.as_chunks::<4>()
                .0
                .iter()
                .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect()
        } else {
            Vec::new()
        };

        let mini_stream = dirs
            .iter()
            .find(|d| d.obj_type == 5)
            .and_then(|root| {
                // MiniStream holds nearly every `<4 KiB` `.lnk` entry; bound by `MAX_CFB_BYTES`.
                let want = usize::try_from(root.stream_size).ok()?.min(MAX_CFB_BYTES);
                read_fat_chain(data, &fat, root.start_sector, sector_size, want)
            })
            .unwrap_or_default();

        Some(Self {
            data,
            sector_size,
            mini_sector_size,
            mini_cutoff,
            fat,
            mini_fat,
            mini_stream,
            dirs,
        })
    }

    fn read_stream_ci(&self, name: &str) -> Option<Vec<u8>> {
        let slot = self
            .dirs
            .iter()
            .find(|d| d.obj_type == 2 && d.name.eq_ignore_ascii_case(name))?;
        let size = usize::try_from(slot.stream_size).ok()?;
        if size > MAX_STREAM_READ {
            return None;
        }
        if slot.stream_size < self.mini_cutoff && !self.mini_stream.is_empty() {
            read_mini_chain(
                &self.mini_stream,
                &self.mini_fat,
                slot.start_sector,
                self.mini_sector_size,
                size,
            )
        } else {
            let mut buf = read_fat_chain(
                self.data,
                &self.fat,
                slot.start_sector,
                self.sector_size,
                size,
            )?;
            buf.truncate(size);
            Some(buf)
        }
    }
}

fn sector_offset(sector: u32, sector_size: usize, data_len: usize) -> Option<usize> {
    let off = (usize::try_from(sector).ok()?.checked_add(1)?).checked_mul(sector_size)?;
    if off.checked_add(sector_size)? <= data_len {
        Some(off)
    } else {
        None
    }
}

fn read_fat_chain(
    data: &[u8],
    fat: &[u32],
    start: u32,
    sector_size: usize,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    if start == ENDOFCHAIN || start == FREESECT || start == NOSTREAM {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    let mut cur = start;
    let mut hops = 0usize;
    while cur != ENDOFCHAIN && cur != FREESECT && out.len() < max_bytes {
        hops += 1;
        if hops > MAX_CHAIN_HOPS {
            return None;
        }
        let off = sector_offset(cur, sector_size, data.len())?;
        let take = (max_bytes - out.len()).min(sector_size);
        out.extend_from_slice(&data[off..off + take]);
        let next = *fat.get(cur as usize)?;
        if next == cur {
            return None;
        }
        cur = next;
    }
    Some(out)
}

fn read_mini_chain(
    mini_stream: &[u8],
    mini_fat: &[u32],
    start: u32,
    mini_sector_size: usize,
    want_bytes: usize,
) -> Option<Vec<u8>> {
    if want_bytes == 0 || start == ENDOFCHAIN || start == FREESECT {
        return Some(Vec::new());
    }
    let mut out = Vec::with_capacity(want_bytes);
    let mut cur = start;
    let mut hops = 0usize;
    while cur != ENDOFCHAIN && cur != FREESECT && out.len() < want_bytes {
        hops += 1;
        if hops > MAX_CHAIN_HOPS {
            return None;
        }
        let off = usize::try_from(cur).ok()?.checked_mul(mini_sector_size)?;
        let end = off.checked_add(mini_sector_size)?;
        if end > mini_stream.len() {
            return None;
        }
        let take = (want_bytes - out.len()).min(mini_sector_size);
        out.extend_from_slice(&mini_stream[off..off + take]);
        let next = *mini_fat.get(cur as usize)?;
        if next == cur {
            return None;
        }
        cur = next;
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Windows Explorer DestList stream parser (v1, v3, v4)
// ---------------------------------------------------------------------------

struct DestEntry {
    entry_id: u32,
    pin_status: i32,
    path: String,
}

fn parse_dest_list(data: &[u8]) -> Vec<DestEntry> {
    if data.len() < 32 {
        return Vec::new();
    }
    let Some(version) = u32_le(data, 0) else {
        return Vec::new();
    };
    let Some(total_entries) = u32_le(data, 4) else {
        return Vec::new();
    };
    // Windows 10/11 DestList v3/v4 stores `pin_status` at +108, `char_count: u16`
    // at +128..130, and UTF-16LE path starting at +130, followed by a 4-byte trailer.
    let (fixed_len, trailer_len) = match version {
        1 => (114usize, 0usize),
        3 | 4 => (130usize, 4usize),
        _ => return Vec::new(),
    };

    let mut pos = 32usize;
    let mut out = Vec::new();
    let limit = (total_entries as usize).min(MAX_DEST_ENTRIES);

    for _ in 0..limit {
        if pos
            .checked_add(fixed_len)
            .is_none_or(|end| end > data.len())
        {
            break;
        }
        let Some(entry_id) = u32_le(data, pos + 88) else {
            break;
        };
        let Some(pin_raw) = u32_le(data, pos + 108) else {
            break;
        };
        let pin_status = pin_raw as i32;
        let path_chars_off = pos + fixed_len - 2;
        let Some(char_count) = u16_le(data, path_chars_off) else {
            break;
        };
        let str_start = pos + fixed_len;
        let Some(byte_len) = usize::from(char_count).checked_mul(2) else {
            break;
        };
        let Some(str_end) = str_start.checked_add(byte_len) else {
            break;
        };
        if str_end > data.len() {
            break;
        }
        let path = decode_utf16le(&data[str_start..str_end]);
        let Some(next_pos) = str_end.checked_add(trailer_len) else {
            break;
        };
        pos = next_pos;

        // Only user-pinned items (`pin_status >= 0`; `-1` means unpinned recent).
        if pin_status >= 0 {
            out.push(DestEntry {
                entry_id,
                pin_status,
                path,
            });
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Bounded Windows ShellLink (.lnk) target path extractor
// ---------------------------------------------------------------------------

/// Extract the filesystem target path from a Windows `.lnk` binary stream.
pub fn parse_lnk_target_path(data: &[u8]) -> Option<String> {
    if data.len() < LNK_HEADER_SIZE {
        return None;
    }
    if u32_le(data, 0)? != LNK_HEADER_SIZE as u32 || data[4..20] != LNK_CLSID {
        return None;
    }
    let flags = u32_le(data, 0x14)?;
    let has_id_list = (flags & 0x0001) != 0;
    let has_link_info = (flags & 0x0002) != 0;

    let mut pos = LNK_HEADER_SIZE;
    if has_id_list {
        let id_len = usize::from(u16_le(data, pos)?);
        pos = pos.checked_add(2)?.checked_add(id_len)?;
        if pos > data.len() {
            return None;
        }
    }

    if has_link_info {
        let info_size = u32_le(data, pos)? as usize;
        if info_size >= 28
            && pos
                .checked_add(info_size)
                .is_some_and(|end| end <= data.len())
        {
            let info = &data[pos..pos + info_size];
            if let Some(path) = parse_link_info(info) {
                return Some(path);
            }
        }
    }
    None
}

fn parse_link_info(info: &[u8]) -> Option<String> {
    let hdr_size = u32_le(info, 4)? as usize;
    let info_flags = u32_le(info, 8)?;
    let has_local = (info_flags & 0x0001) != 0;
    let has_network = (info_flags & 0x0002) != 0;

    if has_local {
        if hdr_size >= 0x24 && info.len() >= 0x24 {
            let local_u_off = u32_le(info, 0x1C)? as usize;
            let suffix_u_off = u32_le(info, 0x20)? as usize;
            if let Some(base) = read_utf16le_nul(info, local_u_off)
                && !base.is_empty()
            {
                let suffix = read_utf16le_nul(info, suffix_u_off).unwrap_or_default();
                return Some(join_link_parts(&base, &suffix));
            }
        }
        let local_off = u32_le(info, 0x10)? as usize;
        let suffix_off = u32_le(info, 0x18)? as usize;
        if let Some(base) = read_ascii_nul(info, local_off)
            && !base.is_empty()
        {
            let suffix = read_ascii_nul(info, suffix_off).unwrap_or_default();
            return Some(join_link_parts(&base, &suffix));
        }
    }

    if has_network {
        let net_off = u32_le(info, 0x14)? as usize;
        let suffix_off = u32_le(info, 0x18)? as usize;
        if net_off < info.len() && info.len() - net_off >= 20 {
            let net = &info[net_off..];
            let net_name_off = u32_le(net, 8)? as usize;
            if let Some(share) = read_ascii_nul(net, net_name_off)
                && !share.is_empty()
            {
                let suffix = read_ascii_nul(info, suffix_off).unwrap_or_default();
                return Some(join_link_parts(&share, &suffix));
            }
        }
    }

    None
}

fn join_link_parts(base: &str, suffix: &str) -> String {
    if suffix.is_empty() {
        base.to_owned()
    } else if base.ends_with('\\') || suffix.starts_with('\\') {
        format!("{base}{suffix}")
    } else {
        format!("{base}\\{suffix}")
    }
}

fn u16_le(data: &[u8], off: usize) -> Option<u16> {
    let slice = data.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn u32_le(data: &[u8], off: usize) -> Option<u32> {
    let slice = data.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn u64_le(data: &[u8], off: usize) -> Option<u64> {
    let slice = data.get(off..off.checked_add(8)?)?;
    Some(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

fn read_utf16le_nul(data: &[u8], off: usize) -> Option<String> {
    let tail = data.get(off..)?;
    Some(decode_utf16le(tail))
}

fn read_ascii_nul(data: &[u8], off: usize) -> Option<String> {
    let tail = data.get(off..)?;
    let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
    Some(String::from_utf8_lossy(&tail[..end]).into_owned())
}
