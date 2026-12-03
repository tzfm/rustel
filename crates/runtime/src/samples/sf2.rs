//! Minimal, bounded, pure-Rust SoundFont 2 (`.sf2`) parser for `loadSoundfont()`.
//!
//! Reads RIFF `sfbk` containers (`sdta/smpl` 16-bit PCM + `pdta` `phdr`/`pbag`/
//! `pgen`/`inst`/`ibag`/`igen`/`shdr`) into `DecodedFontZone`s that plug
//! directly into the sample library's existing soundfont voice path.

use rustel_audio::DecodedSample;

use super::soundfonts::DecodedFontZone;

/// Maximum `.sf2` file size accepted from a host-permitted URL or local path.
pub(crate) const MAX_SF2_FILE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum presets extracted from one `.sf2` file.
const MAX_SF2_PRESETS: usize = 256;
/// Maximum playable zones extracted for a single preset.
const MAX_SF2_ZONES_PER_PRESET: usize = 256;
/// Maximum total decoded float PCM bytes allocated across one `.sf2` load.
const MAX_SF2_DECODED_PCM_BYTES: usize = 64 * 1024 * 1024;
/// Maximum samples in one decoded zone (16M samples ≈ 5.5 min at 48 kHz).
const MAX_SF2_ZONE_SAMPLES: usize = 16 * 1024 * 1024;
/// Maximum total preset/instrument bag visits across one `.sf2` parse.
const MAX_SF2_BAG_VISITS: usize = 65_536;
/// Maximum total generator reads across one `.sf2` parse.
const MAX_SF2_GEN_VISITS: usize = 524_288;

// SoundFont 2.01 generator opcodes we interpret.
const GEN_START_ADDRS_OFFSET: u16 = 0;
const GEN_END_ADDRS_OFFSET: u16 = 1;
const GEN_STARTLOOP_ADDRS_OFFSET: u16 = 2;
const GEN_ENDLOOP_ADDRS_OFFSET: u16 = 3;
const GEN_START_ADDRS_COARSE_OFFSET: u16 = 4;
const GEN_END_ADDRS_COARSE_OFFSET: u16 = 12;
const GEN_INSTRUMENT: u16 = 41;
const GEN_KEY_RANGE: u16 = 43;
const GEN_STARTLOOP_ADDRS_COARSE_OFFSET: u16 = 45;
const GEN_ENDLOOP_ADDRS_COARSE_OFFSET: u16 = 50;
const GEN_COARSE_TUNE: u16 = 51;
const GEN_FINE_TUNE: u16 = 52;
const GEN_SAMPLE_ID: u16 = 53;
const GEN_SAMPLE_MODES: u16 = 54;
const GEN_OVERRIDING_ROOT_KEY: u16 = 58;

/// One decoded preset from a `.sf2` file.
pub(super) struct DecodedSf2Preset {
    pub(super) name: String,
    pub(super) preset: u16,
    pub(super) bank: u16,
    pub(super) zones: Vec<DecodedFontZone>,
}

struct Phdr {
    name: String,
    preset: u16,
    bank: u16,
    bag_ndx: usize,
}

struct Bag {
    gen_ndx: usize,
}

#[derive(Clone, Copy)]
struct Gen {
    oper: u16,
    amount: u16,
}

struct Inst {
    bag_ndx: usize,
}

struct Shdr {
    start: u32,
    end: u32,
    start_loop: u32,
    end_loop: u32,
    sample_rate: u32,
    original_pitch: u8,
    pitch_correction: i8,
    sample_type: u16,
}

#[derive(Clone, Copy, Default)]
struct ZoneMods {
    key_lo: Option<u8>,
    key_hi: Option<u8>,
    coarse_tune: i32,
    fine_tune: i32,
    overriding_root_key: Option<u8>,
    sample_modes: Option<u16>,
    start_offset: i64,
    end_offset: i64,
    start_loop_offset: i64,
    end_loop_offset: i64,
    instrument: Option<usize>,
    sample_id: Option<usize>,
}

impl ZoneMods {
    fn apply_gen(&mut self, g: Gen) {
        let signed = i32::from(g.amount as i16);
        match g.oper {
            GEN_START_ADDRS_OFFSET => {
                self.start_offset = self.start_offset.saturating_add(i64::from(signed))
            }
            GEN_END_ADDRS_OFFSET => {
                self.end_offset = self.end_offset.saturating_add(i64::from(signed))
            }
            GEN_STARTLOOP_ADDRS_OFFSET => {
                self.start_loop_offset = self.start_loop_offset.saturating_add(i64::from(signed))
            }
            GEN_ENDLOOP_ADDRS_OFFSET => {
                self.end_loop_offset = self.end_loop_offset.saturating_add(i64::from(signed))
            }
            GEN_START_ADDRS_COARSE_OFFSET => {
                self.start_offset = self
                    .start_offset
                    .saturating_add(i64::from(signed).saturating_mul(32768))
            }
            GEN_END_ADDRS_COARSE_OFFSET => {
                self.end_offset = self
                    .end_offset
                    .saturating_add(i64::from(signed).saturating_mul(32768))
            }
            GEN_STARTLOOP_ADDRS_COARSE_OFFSET => {
                self.start_loop_offset = self
                    .start_loop_offset
                    .saturating_add(i64::from(signed).saturating_mul(32768))
            }
            GEN_ENDLOOP_ADDRS_COARSE_OFFSET => {
                self.end_loop_offset = self
                    .end_loop_offset
                    .saturating_add(i64::from(signed).saturating_mul(32768))
            }
            GEN_INSTRUMENT => self.instrument = Some(usize::from(g.amount)),
            GEN_KEY_RANGE => {
                let lo = (g.amount & 0xFF) as u8;
                let hi = (g.amount >> 8) as u8;
                self.key_lo = Some(lo.min(127));
                self.key_hi = Some(hi.min(127));
            }
            GEN_COARSE_TUNE => self.coarse_tune = self.coarse_tune.saturating_add(signed),
            GEN_FINE_TUNE => self.fine_tune = self.fine_tune.saturating_add(signed),
            GEN_SAMPLE_ID => self.sample_id = Some(usize::from(g.amount)),
            GEN_SAMPLE_MODES => self.sample_modes = Some(g.amount),
            GEN_OVERRIDING_ROOT_KEY if g.amount <= 127 => {
                self.overriding_root_key = Some(g.amount as u8);
            }
            _ => {}
        }
    }

    fn merge_over_global(global: Self, local: Self) -> Self {
        Self {
            key_lo: local.key_lo.or(global.key_lo),
            key_hi: local.key_hi.or(global.key_hi),
            coarse_tune: global.coarse_tune.saturating_add(local.coarse_tune),
            fine_tune: global.fine_tune.saturating_add(local.fine_tune),
            overriding_root_key: local.overriding_root_key.or(global.overriding_root_key),
            sample_modes: local.sample_modes.or(global.sample_modes),
            start_offset: global.start_offset.saturating_add(local.start_offset),
            end_offset: global.end_offset.saturating_add(local.end_offset),
            start_loop_offset: global
                .start_loop_offset
                .saturating_add(local.start_loop_offset),
            end_loop_offset: global.end_loop_offset.saturating_add(local.end_loop_offset),
            instrument: local.instrument,
            sample_id: local.sample_id,
        }
    }
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_cstr(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_owned()
}

fn iter_riff_chunks(data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut cursor = 0usize;
    std::iter::from_fn(move || {
        if cursor + 8 > data.len() {
            return None;
        }
        let id = [
            data[cursor],
            data[cursor + 1],
            data[cursor + 2],
            data[cursor + 3],
        ];
        let size = read_u32_le(data, cursor + 4)? as usize;
        let payload_start = cursor + 8;
        let payload_end = payload_start.checked_add(size)?.min(data.len());
        let payload = &data[payload_start..payload_end];
        // RIFF chunks are word-aligned (padded to an even byte count).
        let padded = size.saturating_add(size & 1);
        cursor = payload_start.saturating_add(padded);
        Some((id, payload))
    })
}

fn parse_phdrs(chunk: &[u8]) -> Result<Vec<Phdr>, String> {
    if chunk.len() < 38 || !chunk.len().is_multiple_of(38) {
        return Err("invalid sf2 phdr chunk length".into());
    }
    let count = chunk.len() / 38;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = i * 38;
        let name = read_cstr(&chunk[base..base + 20]);
        let preset = read_u16_le(chunk, base + 20).ok_or("truncated phdr")?;
        let bank = read_u16_le(chunk, base + 22).ok_or("truncated phdr")?;
        let bag_ndx = usize::from(read_u16_le(chunk, base + 24).ok_or("truncated phdr")?);
        out.push(Phdr {
            name,
            preset,
            bank,
            bag_ndx,
        });
    }
    Ok(out)
}

fn parse_bags(chunk: &[u8], label: &str) -> Result<Vec<Bag>, String> {
    if !chunk.len().is_multiple_of(4) {
        return Err(format!("invalid sf2 {label} chunk length"));
    }
    let count = chunk.len() / 4;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = i * 4;
        let gen_ndx = usize::from(read_u16_le(chunk, base).ok_or("truncated bag")?);
        out.push(Bag { gen_ndx });
    }
    Ok(out)
}

fn parse_gens(chunk: &[u8], label: &str) -> Result<Vec<Gen>, String> {
    if !chunk.len().is_multiple_of(4) {
        return Err(format!("invalid sf2 {label} chunk length"));
    }
    let count = chunk.len() / 4;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = i * 4;
        let oper = read_u16_le(chunk, base).ok_or("truncated gen")?;
        let amount = read_u16_le(chunk, base + 2).ok_or("truncated gen")?;
        out.push(Gen { oper, amount });
    }
    Ok(out)
}

fn parse_insts(chunk: &[u8]) -> Result<Vec<Inst>, String> {
    if chunk.len() < 22 || !chunk.len().is_multiple_of(22) {
        return Err("invalid sf2 inst chunk length".into());
    }
    let count = chunk.len() / 22;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = i * 22;
        let bag_ndx = usize::from(read_u16_le(chunk, base + 20).ok_or("truncated inst")?);
        out.push(Inst { bag_ndx });
    }
    Ok(out)
}

fn parse_shdrs(chunk: &[u8]) -> Result<Vec<Shdr>, String> {
    if chunk.len() < 46 || !chunk.len().is_multiple_of(46) {
        return Err("invalid sf2 shdr chunk length".into());
    }
    let count = chunk.len() / 46;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = i * 46;
        let start = read_u32_le(chunk, base + 20).ok_or("truncated shdr")?;
        let end = read_u32_le(chunk, base + 24).ok_or("truncated shdr")?;
        let start_loop = read_u32_le(chunk, base + 28).ok_or("truncated shdr")?;
        let end_loop = read_u32_le(chunk, base + 32).ok_or("truncated shdr")?;
        let sample_rate = read_u32_le(chunk, base + 36).ok_or("truncated shdr")?;
        let original_pitch = chunk[base + 40];
        let pitch_correction = chunk[base + 41] as i8;
        let sample_type = read_u16_le(chunk, base + 44).ok_or("truncated shdr")?;
        out.push(Shdr {
            start,
            end,
            start_loop,
            end_loop,
            sample_rate,
            original_pitch,
            pitch_correction,
            sample_type,
        });
    }
    Ok(out)
}

fn bag_zone_mods(
    bags: &[Bag],
    gens: &[Gen],
    bag_idx: usize,
    gen_visits: &mut usize,
) -> Result<Option<ZoneMods>, String> {
    let Some(bag) = bags.get(bag_idx) else {
        return Ok(None);
    };
    let start = bag.gen_ndx;
    let end = bags
        .get(bag_idx + 1)
        .map_or(gens.len(), |next| next.gen_ndx)
        .min(gens.len());
    if start > end {
        return Ok(None);
    }
    let count = end - start;
    *gen_visits = gen_visits.saturating_add(count);
    if *gen_visits > MAX_SF2_GEN_VISITS {
        return Err("sf2 generator count exceeds parser budget".into());
    }
    let mut mods = ZoneMods::default();
    for &g in &gens[start..end] {
        mods.apply_gen(g);
    }
    Ok(Some(mods))
}

/// Parse a SoundFont 2 (`.sf2`) binary into decoded presets ready for bank
/// installation.
pub(super) fn parse_sf2(bytes: &[u8]) -> Result<Vec<DecodedSf2Preset>, String> {
    if bytes.len() > MAX_SF2_FILE_BYTES {
        return Err(format!(
            "soundfont exceeds the {} MiB limit",
            MAX_SF2_FILE_BYTES >> 20
        ));
    }
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"sfbk" {
        return Err("not a valid SoundFont 2 (.sf2) RIFF sfbk file".into());
    }
    let riff_size = read_u32_le(bytes, 4).unwrap_or(0) as usize;
    let riff_end = (8usize.saturating_add(riff_size)).min(bytes.len());
    let body = bytes
        .get(12..riff_end)
        .ok_or("truncated sf2 RIFF payload")?;

    let mut smpl: Option<&[u8]> = None;
    let mut phdr: Option<&[u8]> = None;
    let mut pbag: Option<&[u8]> = None;
    let mut pgen: Option<&[u8]> = None;
    let mut inst: Option<&[u8]> = None;
    let mut ibag: Option<&[u8]> = None;
    let mut igen: Option<&[u8]> = None;
    let mut shdr: Option<&[u8]> = None;

    for (id, payload) in iter_riff_chunks(body) {
        if &id != b"LIST" || payload.len() < 4 {
            continue;
        }
        let list_type = &payload[0..4];
        let sub = &payload[4..];
        match list_type {
            b"sdta" => {
                for (sub_id, sub_payload) in iter_riff_chunks(sub) {
                    if &sub_id == b"smpl" {
                        smpl = Some(sub_payload);
                    }
                }
            }
            b"pdta" => {
                for (sub_id, sub_payload) in iter_riff_chunks(sub) {
                    match &sub_id {
                        b"phdr" => phdr = Some(sub_payload),
                        b"pbag" => pbag = Some(sub_payload),
                        b"pgen" => pgen = Some(sub_payload),
                        b"inst" => inst = Some(sub_payload),
                        b"ibag" => ibag = Some(sub_payload),
                        b"igen" => igen = Some(sub_payload),
                        b"shdr" => shdr = Some(sub_payload),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    let smpl = smpl.ok_or("sf2 missing sdta/smpl PCM data")?;
    let total_pcm_samples = smpl.len() / 2;
    let phdrs = parse_phdrs(phdr.ok_or("sf2 missing pdta/phdr")?)?;
    let pbags = parse_bags(pbag.ok_or("sf2 missing pdta/pbag")?, "pbag")?;
    let pgens = parse_gens(pgen.ok_or("sf2 missing pdta/pgen")?, "pgen")?;
    let insts = parse_insts(inst.ok_or("sf2 missing pdta/inst")?)?;
    let ibags = parse_bags(ibag.ok_or("sf2 missing pdta/ibag")?, "ibag")?;
    let igens = parse_gens(igen.ok_or("sf2 missing pdta/igen")?, "igen")?;
    let shdrs = parse_shdrs(shdr.ok_or("sf2 missing pdta/shdr")?)?;

    if phdrs.len() < 2 || insts.len() < 2 || shdrs.len() < 2 {
        return Err("sf2 contains no presets or samples".into());
    }
    let preset_count = (phdrs.len() - 1).min(MAX_SF2_PRESETS);
    let inst_count = insts.len() - 1;
    let sample_count = shdrs.len() - 1;

    let mut presets = Vec::with_capacity(preset_count);
    let mut pcm_bytes_used = 0usize;
    let mut bag_visits = 0usize;
    let mut gen_visits = 0usize;

    for p_idx in 0..preset_count {
        let p = &phdrs[p_idx];
        let p_bag_start = p.bag_ndx;
        let p_bag_end = phdrs[p_idx + 1].bag_ndx.min(pbags.len());
        if p_bag_start >= p_bag_end {
            continue;
        }
        let mut p_global = ZoneMods::default();
        let mut first_local_pbag = p_bag_start;
        if let Some(first) = bag_zone_mods(&pbags, &pgens, p_bag_start, &mut gen_visits)?
            && first.instrument.is_none()
        {
            p_global = first;
            first_local_pbag += 1;
        }

        let mut zones = Vec::new();
        'preset_bags: for pbag_idx in first_local_pbag..p_bag_end {
            bag_visits += 1;
            if bag_visits > MAX_SF2_BAG_VISITS {
                return Err("sf2 bag count exceeds parser budget".into());
            }
            let Some(local_p) = bag_zone_mods(&pbags, &pgens, pbag_idx, &mut gen_visits)? else {
                continue;
            };
            let p_mods = ZoneMods::merge_over_global(p_global, local_p);
            let Some(inst_idx) = p_mods.instrument else {
                continue;
            };
            if inst_idx >= inst_count {
                continue;
            }
            let i_bag_start = insts[inst_idx].bag_ndx;
            let i_bag_end = insts[inst_idx + 1].bag_ndx.min(ibags.len());
            if i_bag_start >= i_bag_end {
                continue;
            }
            let mut i_global = ZoneMods::default();
            let mut first_local_ibag = i_bag_start;
            if let Some(first) = bag_zone_mods(&ibags, &igens, i_bag_start, &mut gen_visits)?
                && first.sample_id.is_none()
            {
                i_global = first;
                first_local_ibag += 1;
            }

            for ibag_idx in first_local_ibag..i_bag_end {
                if zones.len() >= MAX_SF2_ZONES_PER_PRESET {
                    break 'preset_bags;
                }
                bag_visits += 1;
                if bag_visits > MAX_SF2_BAG_VISITS {
                    return Err("sf2 bag count exceeds parser budget".into());
                }
                let Some(local_i) = bag_zone_mods(&ibags, &igens, ibag_idx, &mut gen_visits)?
                else {
                    continue;
                };
                let i_mods = ZoneMods::merge_over_global(i_global, local_i);
                let Some(sample_idx) = i_mods.sample_id else {
                    continue;
                };
                if sample_idx >= sample_count {
                    continue;
                }
                let sh = &shdrs[sample_idx];
                // Skip ROM samples (bit 15) and right-channel duplicates when
                // a mono/left sample already covers the zone cleanly.
                if (sh.sample_type & 0x8000) != 0 || sh.sample_type == 2 {
                    continue;
                }
                let rate = sh.sample_rate;
                if !(4_000..=192_000).contains(&rate) {
                    continue;
                }
                let key_lo = p_mods.key_lo.unwrap_or(0).max(i_mods.key_lo.unwrap_or(0));
                let key_hi = p_mods
                    .key_hi
                    .unwrap_or(127)
                    .min(i_mods.key_hi.unwrap_or(127));
                if key_lo > key_hi {
                    continue;
                }

                let start_i64 = i64::from(sh.start).saturating_add(i_mods.start_offset);
                let end_i64 = i64::from(sh.end).saturating_add(i_mods.end_offset);
                if start_i64 < 0 || end_i64 <= start_i64 {
                    continue;
                }
                let start = start_i64 as usize;
                let end = (end_i64 as usize).min(total_pcm_samples);
                if end <= start {
                    continue;
                }
                let frame_count = end - start;
                if frame_count > MAX_SF2_ZONE_SAMPLES {
                    continue;
                }
                let zone_bytes = frame_count.saturating_mul(std::mem::size_of::<f32>());
                if pcm_bytes_used.saturating_add(zone_bytes) > MAX_SF2_DECODED_PCM_BYTES {
                    return Err("decoded soundfont PCM exceeds the 64 MiB limit".into());
                }
                pcm_bytes_used += zone_bytes;

                let mut samples = Vec::with_capacity(frame_count);
                let byte_start = start * 2;
                let byte_end = end * 2;
                for pair in smpl[byte_start..byte_end].as_chunks::<2>().0 {
                    let s16 = i16::from_le_bytes(*pair);
                    samples.push(f32::from(s16) / 32768.0);
                }

                let root_key = i_mods
                    .overriding_root_key
                    .or(p_mods.overriding_root_key)
                    .unwrap_or(if sh.original_pitch <= 127 {
                        sh.original_pitch
                    } else {
                        60
                    });
                let coarse_tune = p_mods.coarse_tune.saturating_add(i_mods.coarse_tune);
                let fine_tune = p_mods
                    .fine_tune
                    .saturating_add(i_mods.fine_tune)
                    .saturating_add(i32::from(sh.pitch_correction));
                // Match `soundfonts.rs`: base_detune = 100 * root - 100 * coarse - fine.
                let base_detune = 100.0 * f64::from(root_key)
                    - 100.0 * f64::from(coarse_tune)
                    - f64::from(fine_tune);

                let loop_mode = i_mods.sample_modes.or(p_mods.sample_modes).unwrap_or(0);
                let loop_secs = if (loop_mode & 1) != 0 {
                    let ls = i64::from(sh.start_loop)
                        .saturating_add(i_mods.start_loop_offset)
                        .saturating_sub(start_i64);
                    let le = i64::from(sh.end_loop)
                        .saturating_add(i_mods.end_loop_offset)
                        .saturating_sub(start_i64);
                    if ls >= 0 && le > ls && (le as usize) <= frame_count {
                        Some((ls as f64 / f64::from(rate), le as f64 / f64::from(rate)))
                    } else {
                        None
                    }
                } else {
                    None
                };

                let decoded = DecodedSample::from_parts(rate, 1, samples)?;
                let duration_secs = decoded.frames() as f64 / f64::from(decoded.sample_rate());
                zones.push(DecodedFontZone {
                    key_lo: f64::from(key_lo),
                    key_hi: f64::from(key_hi),
                    base_detune,
                    decoded,
                    duration_secs,
                    loop_secs,
                });
            }
        }

        if !zones.is_empty() {
            presets.push(DecodedSf2Preset {
                name: if p.name.is_empty() {
                    format!("Preset {}", p.preset)
                } else {
                    p.name.clone()
                },
                preset: p.preset,
                bank: p.bank,
                zones,
            });
        }
    }

    if presets.is_empty() {
        return Err("sf2 contained no playable presets".into());
    }
    Ok(presets)
}

/// Build a tiny valid SoundFont 2 (`.sf2`) binary containing one sine-wave
/// sample per named preset. Used in unit and integration tests.
#[cfg(any(test, feature = "test-support"))]
pub fn build_test_sf2(presets: &[(&str, f32, u8)]) -> Vec<u8> {
    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + body.len() + (body.len() & 1));
        out.extend_from_slice(id);
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        if body.len() % 2 == 1 {
            out.push(0);
        }
        out
    }
    fn list(kind: &[u8; 4], inner: &[u8]) -> Vec<u8> {
        let mut payload = Vec::with_capacity(4 + inner.len());
        payload.extend_from_slice(kind);
        payload.extend_from_slice(inner);
        chunk(b"LIST", &payload)
    }
    fn name20(s: &str) -> [u8; 20] {
        let mut buf = [0u8; 20];
        let bytes = s.as_bytes();
        let n = bytes.len().min(19);
        buf[..n].copy_from_slice(&bytes[..n]);
        buf
    }

    let rate = 44_100u32;
    let frames_per_preset = 4_410usize; // 0.1s sine burst
    let mut smpl = Vec::new();
    let mut phdr = Vec::new();
    let mut pbag = Vec::new();
    let mut pgen = Vec::new();
    let mut inst = Vec::new();
    let mut ibag = Vec::new();
    let mut igen = Vec::new();
    let mut shdr = Vec::new();

    for (idx, &(name, freq_hz, root_midi)) in presets.iter().enumerate() {
        let sample_start = (idx * frames_per_preset) as u32;
        let sample_end = sample_start + frames_per_preset as u32;
        for f in 0..frames_per_preset {
            let phase = 2.0 * std::f32::consts::PI * freq_hz * (f as f32) / (rate as f32);
            let s16 = (phase.sin() * 24_000.0) as i16;
            smpl.extend_from_slice(&s16.to_le_bytes());
        }

        // Preset header (38 bytes)
        phdr.extend_from_slice(&name20(name));
        phdr.extend_from_slice(&(idx as u16).to_le_bytes()); // wPreset
        phdr.extend_from_slice(&0u16.to_le_bytes()); // wBank
        phdr.extend_from_slice(&(idx as u16).to_le_bytes()); // wPresetBagNdx
        phdr.extend_from_slice(&[0u8; 12]); // library/genre/morphology

        // Preset bag (4 bytes) + generator (4 bytes): instrument = idx
        pbag.extend_from_slice(&(idx as u16).to_le_bytes());
        pbag.extend_from_slice(&0u16.to_le_bytes());
        pgen.extend_from_slice(&GEN_INSTRUMENT.to_le_bytes());
        pgen.extend_from_slice(&(idx as u16).to_le_bytes());

        // Instrument header (22 bytes)
        inst.extend_from_slice(&name20(name));
        inst.extend_from_slice(&(idx as u16).to_le_bytes());

        // Instrument bag (4 bytes) + generators (keyRange 0..127 + sampleModes loop=1 + sampleID)
        let gen_start = (idx * 3) as u16;
        ibag.extend_from_slice(&gen_start.to_le_bytes());
        ibag.extend_from_slice(&0u16.to_le_bytes());
        igen.extend_from_slice(&GEN_KEY_RANGE.to_le_bytes());
        igen.extend_from_slice(&(127u16 << 8).to_le_bytes());
        igen.extend_from_slice(&GEN_SAMPLE_MODES.to_le_bytes());
        igen.extend_from_slice(&1u16.to_le_bytes());
        igen.extend_from_slice(&GEN_SAMPLE_ID.to_le_bytes());
        igen.extend_from_slice(&(idx as u16).to_le_bytes());

        // Sample header (46 bytes)
        shdr.extend_from_slice(&name20(name));
        shdr.extend_from_slice(&sample_start.to_le_bytes());
        shdr.extend_from_slice(&sample_end.to_le_bytes());
        shdr.extend_from_slice(&(sample_start + 100).to_le_bytes());
        shdr.extend_from_slice(&(sample_end - 100).to_le_bytes());
        shdr.extend_from_slice(&rate.to_le_bytes());
        shdr.push(root_midi);
        shdr.push(0u8); // pitch correction
        shdr.extend_from_slice(&0u16.to_le_bytes()); // sample link
        shdr.extend_from_slice(&1u16.to_le_bytes()); // monoSample
    }

    // Sentinels: EOP, terminal pbag/pgen, EOI, terminal ibag/igen, EOS
    let n = presets.len() as u16;
    phdr.extend_from_slice(&name20("EOP"));
    phdr.extend_from_slice(&255u16.to_le_bytes());
    phdr.extend_from_slice(&255u16.to_le_bytes());
    phdr.extend_from_slice(&n.to_le_bytes());
    phdr.extend_from_slice(&[0u8; 12]);

    pbag.extend_from_slice(&n.to_le_bytes());
    pbag.extend_from_slice(&0u16.to_le_bytes());
    pgen.extend_from_slice(&[0u8; 4]);

    inst.extend_from_slice(&name20("EOI"));
    inst.extend_from_slice(&n.to_le_bytes());

    ibag.extend_from_slice(&(n * 3).to_le_bytes());
    ibag.extend_from_slice(&0u16.to_le_bytes());
    igen.extend_from_slice(&[0u8; 4]);

    shdr.extend_from_slice(&name20("EOS"));
    shdr.extend_from_slice(&[0u8; 26]);

    let sdta = list(b"sdta", &chunk(b"smpl", &smpl));
    let mut pdta_inner = Vec::new();
    pdta_inner.extend_from_slice(&chunk(b"phdr", &phdr));
    pdta_inner.extend_from_slice(&chunk(b"pbag", &pbag));
    pdta_inner.extend_from_slice(&chunk(b"pgen", &pgen));
    pdta_inner.extend_from_slice(&chunk(b"inst", &inst));
    pdta_inner.extend_from_slice(&chunk(b"ibag", &ibag));
    pdta_inner.extend_from_slice(&chunk(b"igen", &igen));
    pdta_inner.extend_from_slice(&chunk(b"shdr", &shdr));
    let pdta = list(b"pdta", &pdta_inner);

    let mut riff_body = Vec::new();
    riff_body.extend_from_slice(b"sfbk");
    riff_body.extend_from_slice(&sdta);
    riff_body.extend_from_slice(&pdta);
    chunk(b"RIFF", &riff_body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_multi_preset_sf2() {
        let bytes = build_test_sf2(&[("Test Piano", 261.63, 60), ("Test Bell", 523.25, 72)]);
        let presets = parse_sf2(&bytes).expect("parse sf2");
        assert_eq!(presets.len(), 2);
        assert_eq!(presets[0].name, "Test Piano");
        assert_eq!(presets[0].preset, 0);
        assert_eq!(presets[0].zones.len(), 1);
        assert_eq!(presets[0].zones[0].base_detune, 6000.0);
        assert!(presets[0].zones[0].loop_secs.is_some());
        assert_eq!(presets[1].name, "Test Bell");
        assert_eq!(presets[1].preset, 1);
        assert_eq!(presets[1].zones[0].base_detune, 7200.0);
    }

    #[test]
    fn rejects_non_sf2_bytes() {
        assert!(parse_sf2(b"not a riff file").is_err());
        assert!(parse_sf2(b"RIFF\x04\x00\x00\x00WAVE").is_err());
        // RIFF payload size smaller than the 4-byte `sfbk` form tag must error, not panic.
        assert!(parse_sf2(b"RIFF\x00\x00\x00\x00sfbk").is_err());
        assert!(parse_sf2(b"RIFF\x03\x00\x00\x00sfbk").is_err());
    }

    #[test]
    fn saturates_repeated_tune_generators_and_caps_bag_work() {
        let mut mods = ZoneMods::default();
        let max_tune = Gen {
            oper: GEN_COARSE_TUNE,
            amount: i16::MAX as u16,
        };
        for _ in 0..70_000 {
            mods.apply_gen(max_tune);
        }
        assert_eq!(mods.coarse_tune, i32::MAX);

        // Overlapping non-monotonic bags referencing an instrument with many
        // skipped ibags must hit the work budget cleanly instead of spinning.
        fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(8 + body.len() + (body.len() & 1));
            out.extend_from_slice(id);
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(body);
            if body.len() % 2 == 1 {
                out.push(0);
            }
            out
        }
        fn list(kind: &[u8; 4], inner: &[u8]) -> Vec<u8> {
            let mut payload = Vec::with_capacity(4 + inner.len());
            payload.extend_from_slice(kind);
            payload.extend_from_slice(inner);
            chunk(b"LIST", &payload)
        }

        // 1 preset -> 300 pbags, each referencing inst 0 -> 300 empty ibags = 90,000 bag visits.
        let mut phdr = vec![0u8; 38 * 2];
        phdr[38 + 24..38 + 26].copy_from_slice(&300u16.to_le_bytes());
        let mut pbag = Vec::new();
        let mut pgen = Vec::new();
        for i in 0..300u16 {
            pbag.extend_from_slice(&i.to_le_bytes());
            pbag.extend_from_slice(&0u16.to_le_bytes());
            pgen.extend_from_slice(&GEN_INSTRUMENT.to_le_bytes());
            pgen.extend_from_slice(&0u16.to_le_bytes());
        }
        pbag.extend_from_slice(&300u16.to_le_bytes());
        pbag.extend_from_slice(&0u16.to_le_bytes());
        pgen.extend_from_slice(&[0u8; 4]);

        let mut inst = vec![0u8; 22 * 2];
        inst[22 + 20..22 + 22].copy_from_slice(&300u16.to_le_bytes());
        let mut ibag = Vec::new();
        for _ in 0..301u16 {
            ibag.extend_from_slice(&0u16.to_le_bytes());
            ibag.extend_from_slice(&0u16.to_le_bytes());
        }
        let igen = vec![0u8; 4];
        let shdr = vec![0u8; 46 * 2];

        let sdta = list(b"sdta", &chunk(b"smpl", &[0u8; 4]));
        let mut pdta_inner = Vec::new();
        pdta_inner.extend_from_slice(&chunk(b"phdr", &phdr));
        pdta_inner.extend_from_slice(&chunk(b"pbag", &pbag));
        pdta_inner.extend_from_slice(&chunk(b"pgen", &pgen));
        pdta_inner.extend_from_slice(&chunk(b"inst", &inst));
        pdta_inner.extend_from_slice(&chunk(b"ibag", &ibag));
        pdta_inner.extend_from_slice(&chunk(b"igen", &igen));
        pdta_inner.extend_from_slice(&chunk(b"shdr", &shdr));
        let mut body = Vec::from(&b"sfbk"[..]);
        body.extend_from_slice(&sdta);
        body.extend_from_slice(&list(b"pdta", &pdta_inner));
        let sf2 = chunk(b"RIFF", &body);
        let err = parse_sf2(&sf2).err().expect("bag budget refusal");
        assert!(err.contains("budget"), "{err}");
    }
}
