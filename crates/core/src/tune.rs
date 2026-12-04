/*
Scale lookup adapted from Strudel packages/xen/tunejs.js.
Copyright (C) 2022 Strudel contributors

Tune.js and its tuning archive have separate credits and MIT terms in
crates/core/LICENSE-tunejs.

Rust implementation and additions:
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! Tune.js-compatible scale presets and ratio lookup.
//!
//! Scale frequency tables are strudel.cc's TuningList from
//! `packages/xen/tunejs.js`, embedded as gzipped JSON. The `tuning-list`
//! feature holds the table. Without the feature the table is empty and a
//! named scale is unknown.

use std::collections::HashMap;
use std::sync::OnceLock;

type Table = HashMap<String, Vec<f64>>;

#[cfg(feature = "tuning-list")]
static TUNING_LIST: OnceLock<Table> = OnceLock::new();

#[cfg(not(feature = "tuning-list"))]
static RUNTIME_TUNING_LIST: OnceLock<Table> = OnceLock::new();

#[cfg(feature = "tuning-list")]
fn tuning_table() -> Option<&'static Table> {
    Some(TUNING_LIST.get_or_init(load_table))
}

#[cfg(not(feature = "tuning-list"))]
fn tuning_table() -> Option<&'static Table> {
    RUNTIME_TUNING_LIST.get()
}

#[cfg(feature = "tuning-list")]
fn gzip_deflate_payload(bytes: &[u8]) -> &[u8] {
    // RFC 1952: 10-byte header + optional extra/name/comment/header-crc,
    // followed by raw deflate stream and an 8-byte CRC32+ISIZE trailer.
    assert!(bytes.len() >= 18 && bytes[0] == 0x1f && bytes[1] == 0x8b && bytes[2] == 8);
    let flags = bytes[3];
    let mut pos = 10usize;
    if flags & 0x04 != 0 {
        let len = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        pos += 2 + len;
    }
    if flags & 0x08 != 0 {
        pos += bytes[pos..]
            .iter()
            .position(|&b| b == 0)
            .expect("gzip name")
            + 1;
    }
    if flags & 0x10 != 0 {
        pos += bytes[pos..]
            .iter()
            .position(|&b| b == 0)
            .expect("gzip comment")
            + 1;
    }
    if flags & 0x02 != 0 {
        pos += 2;
    }
    &bytes[pos..bytes.len() - 8]
}

#[cfg(feature = "tuning-list")]
fn load_table() -> Table {
    let compressed = include_bytes!("../data/tuning_list.json.gz");
    let raw = miniz_oxide::inflate::decompress_to_vec(gzip_deflate_payload(compressed))
        .expect("decompress embedded TuningList");
    serde_json::from_slice(&raw).expect("parse embedded TuningList")
}

/// Install the named-scale table from JSON when the crate is built without the
/// embedded `tuning-list` feature. Safe to call repeatedly; returns scale count.
pub fn install_tuning_list(json: &str) -> Result<usize, String> {
    #[cfg(feature = "tuning-list")]
    {
        let _ = json;
        Ok(tuning_table().map_or(0, Table::len))
    }
    #[cfg(not(feature = "tuning-list"))]
    {
        if let Some(table) = RUNTIME_TUNING_LIST.get() {
            return Ok(table.len());
        }
        let table: Table =
            serde_json::from_str(json).map_err(|error| format!("invalid tuning list: {error}"))?;
        let count = table.len();
        let _ = RUNTIME_TUNING_LIST.set(table);
        Ok(RUNTIME_TUNING_LIST.get().map_or(count, Table::len))
    }
}

/// Tune.js engine: load a named scale or raw frequency list, then map steps.
#[derive(Clone, Debug)]
pub struct Tune {
    pub scale: Vec<f64>,
    pub tonic: f64,
}

impl Default for Tune {
    fn default() -> Self {
        Self {
            scale: Vec::new(),
            tonic: 440.0,
        }
    }
}

impl Tune {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tonicize(&mut self, tonic: f64) {
        self.tonic = tonic;
    }

    pub fn is_valid_scale(scale: &ScaleSpec) -> bool {
        match scale {
            ScaleSpec::Name(name) => tuning_table().is_some_and(|table| table.contains_key(name)),
            ScaleSpec::Frequencies(freqs) => is_array_of_numbers(freqs),
        }
    }

    pub fn load_scale(&mut self, scale: &ScaleSpec) -> Result<(), String> {
        let freqs = match scale {
            ScaleSpec::Name(name) => tuning_table()
                .and_then(|table| table.get(name))
                .ok_or_else(|| format!("not a valid tune.js scale name: \"{name}\""))?
                .as_slice(),
            ScaleSpec::Frequencies(freqs) => {
                if !is_array_of_numbers(freqs) {
                    return Err("tune scale frequency list must contain only numbers".into());
                }
                freqs.as_slice()
            }
        };
        if freqs.is_empty() {
            return Err("tune scale frequency list must be non-empty".into());
        }
        let root = freqs[0];
        self.scale = freqs[..freqs.len().saturating_sub(1)]
            .iter()
            .map(|freq| freq / root)
            .collect();
        Ok(())
    }

    /// Upstream `Tune.note` / `frequency` with output mode frequency.
    pub fn note(&self, step_in: f64, octave_in: Option<f64>) -> f64 {
        if self.scale.is_empty() {
            return 0.0;
        }
        let len = self.scale.len() as f64;
        let mut octave = (step_in / len).floor();
        if let Some(extra) = octave_in {
            octave += extra;
        }
        let mut scale_degree = step_in % len;
        while scale_degree < 0.0 {
            scale_degree += len;
        }
        // A tiny negative remainder plus `len` can round up to `len`; that
        // degree is past the table and yields NaN, as in Tune.js.
        let Some(ratio) = self.scale.get(scale_degree as usize) else {
            return f64::NAN;
        };
        let mut freq = self.tonic * ratio;
        freq *= 2f64.powf(octave);
        (freq * 100_000_000_000.0).floor() / 100_000_000_000.0
    }

    pub fn scale_names() -> Vec<&'static str> {
        let Some(table) = tuning_table() else {
            return Vec::new();
        };
        static NAMES: OnceLock<Vec<&'static str>> = OnceLock::new();
        NAMES
            .get_or_init(|| {
                let mut names: Vec<String> = table.keys().cloned().collect();
                names.sort();
                names
                    .into_iter()
                    .map(|name| Box::leak(name.into_boxed_str()) as &'static str)
                    .collect()
            })
            .clone()
    }

    pub fn scale_count() -> usize {
        tuning_table().map_or(0, Table::len)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ScaleSpec {
    Name(String),
    Frequencies(Vec<f64>),
}

impl ScaleSpec {
    pub fn name(name: impl Into<String>) -> Self {
        Self::Name(name.into())
    }
}

fn is_array_of_numbers(freqs: &[f64]) -> bool {
    !freqs.is_empty() && freqs.iter().all(|value| value.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "tuning-list")]
    #[test]
    fn embeds_the_complete_strudel_tuning_list() {
        assert_eq!(Tune::scale_count(), 3304);
        assert!(Tune::is_valid_scale(&ScaleSpec::name("hexany15")));
        assert!(Tune::is_valid_scale(&ScaleSpec::name("tranh3")));
    }

    #[cfg(feature = "tuning-list")]
    #[test]
    fn hexany15_ratios_match_tunejs_ratio_mode() {
        let mut tune = Tune::new();
        tune.load_scale(&ScaleSpec::name("hexany15")).unwrap();
        tune.tonicize(1.0);
        // freqs/root for degrees 0..n-1
        assert!((tune.note(0.0, None) - 1.0).abs() < 1e-12);
        assert!(tune.note(1.0, None) > 1.0);
        assert!((tune.note(5.0, None) - 2.0).abs() < 1e-9);
    }

    #[test]
    fn accepts_inline_frequency_lists() {
        let mut tune = Tune::new();
        tune.load_scale(&ScaleSpec::Frequencies(vec![
            261.6255653006,
            302.72962012827,
            350.29154279212,
            405.32593044476,
            469.00678383895,
            523.2511306012,
        ]))
        .unwrap();
        tune.tonicize(1.0);
        assert!((tune.note(0.0, None) - 1.0).abs() < 1e-12);
        assert!((tune.note(5.0, None) - 2.0).abs() < 1e-9);
    }

    #[cfg(not(feature = "tuning-list"))]
    #[test]
    fn has_no_named_scales_without_the_tuning_list() {
        let name = ScaleSpec::name("hexany15");
        assert_eq!(Tune::scale_count(), 0);
        assert!(Tune::scale_names().is_empty());
        assert!(!Tune::is_valid_scale(&name));
        assert!(Tune::new().load_scale(&name).is_err());
    }
}
