//! Canonical JSON shapes for query / play / bench / render reports.

use rustel_core::{Hap, Value};
use rustel_fraction::Fraction;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SpanJson {
    pub begin: String,
    pub end: String,
}

impl SpanJson {
    pub fn from_span(span: rustel_core::TimeSpan) -> Self {
        Self {
            begin: span.begin.show(),
            end: span.end.show(),
        }
    }
}

/// JSON-friendly value: primitives stay typed; nested structures reuse the
/// Value's own `JSON.stringify` text when available.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum ValueJson {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Raw(serde_json::Value),
}

impl ValueJson {
    pub fn from_value(value: &Value) -> Self {
        match value {
            Value::Undefined | Value::Null => Self::Null,
            Value::Bool(b) => Self::Bool(*b),
            Value::F64(n) => Self::Number(*n),
            Value::Str(s) => Self::String(s.to_string()),
            // A hap carrying a transformer is an intermediate of the join that
            // produced it; render its identity rather than dropping it.
            Value::Function(f) => Self::String(format!("{f:?}")),
            Value::JsValue(_) => Self::from_value(&rustel_core::materialize_js_value(value)),
            Value::Pattern(_) | Value::Haps(_) | Value::List(_) | Value::Object(_) => {
                match value_to_serde_json(value, false) {
                    Some(v) => Self::Raw(v),
                    None => Self::Null,
                }
            }
        }
    }
}

/// Convert a nested `Value` directly to `serde_json::Value` matching
/// `Value::json_stringify()` + `serde_json::from_str()` without allocating an
/// intermediate JSON string or re-parsing it.
fn value_to_serde_json(value: &Value, in_array: bool) -> Option<serde_json::Value> {
    match value {
        Value::Undefined | Value::Function(_) => in_array.then_some(serde_json::Value::Null),
        Value::Null => Some(serde_json::Value::Null),
        Value::Bool(b) => Some(serde_json::Value::Bool(*b)),
        Value::F64(n) if !n.is_finite() => Some(serde_json::Value::Null),
        Value::F64(n) => Some(f64_to_serde_json(*n)),
        Value::Str(s) => Some(serde_json::Value::String(s.to_string())),
        Value::Pattern(_) => Some(serde_json::Value::Object(serde_json::Map::new())),
        Value::Haps(haps) => Some(serde_json::Value::Array(vec![serde_json::Value::Number(
            (haps.as_slice().len() as u64).into(),
        )])),
        Value::JsValue(_) => {
            value_to_serde_json(&rustel_core::materialize_js_value(value), in_array)
        }
        Value::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items.iter() {
                out.push(value_to_serde_json(item, true).unwrap_or(serde_json::Value::Null));
            }
            Some(serde_json::Value::Array(out))
        }
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            map.for_each_js_entry(|key, entry| {
                if let Some(converted) = value_to_serde_json(entry, false) {
                    out.insert(key.to_owned(), converted);
                }
            });
            Some(serde_json::Value::Object(out))
        }
    }
}

fn f64_to_serde_json(n: f64) -> serde_json::Value {
    const MAX_SAFE_INT: f64 = 9_007_199_254_740_992.0; // 2^53
    if n == 0.0 {
        // JSON.stringify(-0) produces "0", which serde_json parses as 0u64.
        return serde_json::Value::Number(0u64.into());
    }
    if n.fract() == 0.0 {
        if (0.0..=MAX_SAFE_INT).contains(&n) {
            return serde_json::Value::Number((n as u64).into());
        }
        if (-MAX_SAFE_INT..0.0).contains(&n) {
            return serde_json::Value::Number((n as i64).into());
        }
        // Large integral floats (|n| > 2^53) may format with or without
        // exponent in ECMAScript; fall back to exact stringify+parse.
        if let Some(text) = Value::F64(n).json_stringify()
            && let Ok(parsed) = serde_json::from_str(&text)
        {
            return parsed;
        }
    }
    serde_json::Number::from_f64(n)
        .map(serde_json::Value::Number)
        .unwrap_or(serde_json::Value::Null)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct HapJson {
    pub whole: Option<SpanJson>,
    pub part: SpanJson,
    pub value: ValueJson,
    pub context: Vec<(usize, usize)>,
    pub has_onset: bool,
    /// Upstream-compatible compact show text for diffing against Node snapshots.
    pub show: String,
}

impl HapJson {
    pub fn from_hap(hap: &Hap) -> Self {
        Self {
            whole: hap.whole().map(SpanJson::from_span),
            part: SpanJson::from_span(hap.part()),
            value: ValueJson::from_value(&hap.value),
            context: hap.context.to_vec(),
            has_onset: hap.has_onset(),
            show: hap.show(),
        }
    }
}

pub fn haps_to_json(haps: &[Hap]) -> Vec<HapJson> {
    haps.iter().map(HapJson::from_hap).collect()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct QueryReport {
    pub begin: String,
    pub end: String,
    pub source: String,
    pub haps: Vec<HapJson>,
    /// A thrown query's message, or the failure that dropped every hap. The
    /// CLI prints the report, then exits non-zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_threw: Option<String>,
    /// A contained failure in a query that still returned haps: a callback
    /// that threw, or an unknown scale name in one step of a sequence. The
    /// rest plays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_in_part: Option<String>,
}

/// A control no voice can sound: see [`non_finite_control`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NonFiniteControl {
    /// The control, as `gain`. A number in a list has its place, as
    /// `partials[1]`.
    pub(crate) name: Box<str>,
    /// Only a sample cannot play it. A synth takes its default.
    pub(crate) sample_only: bool,
}

impl NonFiniteControl {
    /// The refusal of the voice, the same in a render and in live playback.
    pub(crate) fn refusal(&self) -> String {
        match &*self.name {
            "zzfx" => rustel_voice::ZZFX_NEEDS_A_LIST.to_owned(),
            name => format!("{name} must be a finite number"),
        }
    }
}

/// The control of `value` that stops its voice. A number that is not finite
/// stops it in each control, also inside a list, an `.FX()` stage or the
/// options of a modulator.
///
/// The pitch has rules of its own. An infinite `freq` stops every voice, and a
/// finite one other than 0 leaves `note` unread. An infinite `note` stops
/// every voice. NaN is falsy to a synth, which takes its default, and reaches
/// the playback rate of a sample, which refuses it. NaN in `n` is the first
/// sample, and an infinite `n` is none.
pub(crate) fn non_finite_control(value: &Value) -> Option<NonFiniteControl> {
    let materialized;
    let value = if matches!(value, Value::JsValue(_)) {
        materialized = rustel_core::materialize_js_value(value);
        &materialized
    } else {
        value
    };
    let object = value.as_object()?;
    let stops = |name: &str, sample_only| {
        Some(NonFiniteControl {
            name: name.into(),
            sample_only,
        })
    };
    let other = object
        .iter()
        .filter(|(name, _)| !matches!(*name, "note" | "freq" | "n"))
        .find_map(|(name, value)| non_finite_name(name, None, value));
    if let Some(name) = other {
        return stops(&name, false);
    }
    let number = |name| object.get(name).and_then(Value::as_f64);
    let (freq, note) = (number("freq"), number("note"));
    let reads_note = !freq.is_some_and(|freq| freq != 0.0 && !freq.is_nan());
    if freq.is_some_and(f64::is_infinite) {
        return stops("freq", false);
    }
    if reads_note && note.is_some_and(f64::is_infinite) {
        return stops("note", false);
    }
    // A talkit voice reads NaN as no pitch.
    if object.get("talkit").is_some() {
        return None;
    }
    if freq.is_some_and(f64::is_nan) {
        return stops("freq", true);
    }
    if reads_note && note.is_some_and(f64::is_nan) {
        return stops("note", true);
    }
    number("n")
        .filter(|n| n.is_infinite())
        .and_then(|_| stops("n", true))
}

/// Names the first number in `value` that is not finite. `name` and `place`
/// are the control and the place in its list. An object names its own values.
fn non_finite_name(name: &str, place: Option<usize>, value: &Value) -> Option<String> {
    match value {
        Value::JsValue(_) => {
            non_finite_name(name, place, &rustel_core::materialize_js_value(value))
        }
        Value::List(items) => items
            .iter()
            .enumerate()
            .find_map(|(place, item)| non_finite_name(name, Some(place), item)),
        Value::Object(entries) => entries
            .iter()
            .find_map(|(name, entry)| non_finite_name(name, None, entry)),
        _ => value
            .as_f64()
            .filter(|number| !number.is_finite())
            .map(|_| match place {
                Some(place) => format!("{name}[{place}]"),
                None => name.to_owned(),
            }),
    }
}

/// Cached `f64` evaluation of [`OnsetEventJson::whole_begin`] so audio
/// rendering does not re-parse the rational string on every onset. Ignored in
/// equality checks so freshly constructed and JSON-deserialized onsets compare
/// identically.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CachedCycle(pub(crate) Option<f64>);

impl PartialEq for CachedCycle {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct OnsetEventJson {
    /// Private direct-control provenance; never part of query/report JSON.
    #[serde(skip)]
    pub live_controls: [u64; 4],
    pub onset_id: u64,
    pub generation: u64,
    /// The begin of the onset's whole as `n/d`. The audio path reads the
    /// cycle of the onset from this text (or the cached rational value below).
    pub whole_begin: String,
    #[serde(skip)]
    pub(crate) whole_begin_cycle: CachedCycle,
    /// Gate length derived from the exact whole span and the active CPS.
    pub duration_secs: f64,
    pub target_time: f64,
    /// The tempo, in cycles per second, that a pattern set for this onset.
    /// Absent when the onset plays at the session tempo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cps: Option<f64>,
    pub value: ValueJson,
    pub value_show: String,
    /// The control that stops the voice of this onset. JSON writes NaN and
    /// infinities as null, which a voice reads as an absent control. Outputs
    /// that are no voice read the value as JSON writes it.
    #[serde(skip)]
    pub(crate) non_finite_control: Option<NonFiniteControl>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub ui_visuals: u64,
    /// `.log()`'s text, printed when this onset fires. Absent for the events
    /// of a score that never asked to log anything, which is nearly all of
    /// them, so it stays out of the serialised form when empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_line: Option<String>,
    /// True when `.onSchedule(fn, true)` or `.onTrigger(fn, true)` asked to
    /// suppress local synth/sample audio for this onset.
    #[serde(skip)]
    pub(crate) suppress_local_audio: bool,
    /// True for mid-note SuperDirt `.sdbus()` sub-part updates carrying only
    /// `/c_set` control bus values without starting a new note.
    #[serde(skip)]
    pub(crate) is_part_update: bool,
}

impl OnsetEventJson {
    /// The tempo of this onset: the one a pattern set for it, or else
    /// `session_cps`.
    pub fn cps_or(&self, session_cps: f64) -> f64 {
        self.cps.unwrap_or(session_cps)
    }

    /// Whether this is a `groupmod` update. It goes only to the native
    /// engine, and it is no note.
    pub fn is_group_update(&self) -> bool {
        self.value.is_group_update()
    }

    /// Whether this onset was routed through `.superdirt()`.
    pub fn is_superdirt(&self) -> bool {
        matches!(
            &self.value,
            ValueJson::Raw(serde_json::Value::Object(map))
                if map.get("superdirt").and_then(serde_json::Value::as_bool) == Some(true)
        )
    }
}

impl ValueJson {
    /// See [`OnsetEventJson::is_group_update`].
    pub(crate) fn is_group_update(&self) -> bool {
        matches!(self, Self::Raw(value)
            if value.get("dough").and_then(serde_json::Value::as_str) == Some("update_group"))
    }
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PlayReport {
    pub duration_secs: f64,
    pub cps: f64,
    pub generation: u64,
    pub audio_backend: String,
    /// Device status for this operation (`not-requested` or `played`).
    pub device_audio: String,
    pub note: String,
    /// The message from a query that threw, from a lane whose throw a stack
    /// contained, or from a failure that dropped every note, if one did.
    ///
    /// A throw yields no haps, so the render succeeds and writes a file that
    /// is silent where the score is not. Carrying it lets the caller exit
    /// non-zero: a bounce nobody listened to must not pass for correct.
    /// Legitimate silence leaves this `None` and still exits zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_threw: Option<String>,
    pub onsets: Vec<OnsetEventJson>,
}

/// What a MIDI render wrote.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MidiExportReport {
    pub ppq: u16,
    pub tempo_bpm: f64,
    pub meter: String,
    pub tracks: usize,
    pub notes: usize,
    pub messages: usize,
    pub skipped_unsupported: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_names: Vec<String>,
    /// Controls the file leaves out, each said once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RenderReport {
    pub duration_secs: f64,
    pub cps: f64,
    pub sample_rate: u32,
    pub channels: u16,
    pub format: String,
    pub path: String,
    /// Present only for a MIDI file render.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi: Option<MidiExportReport>,
    pub audio_backend: String,
    pub device_audio: String,
    pub note: String,
    /// The message from a query that threw, if one did. See
    /// `PlayReport::query_threw`: a bounce whose pattern threw is silent, not
    /// correct, and the caller exits non-zero on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_threw: Option<String>,
    /// A session bounce's first save that the tape marks as installed but
    /// that failed to evaluate on replay, with its error. The previous save
    /// played through that window in its place, so the file is not the set
    /// the tape recorded, and the caller exits non-zero on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_save: Option<String>,
    pub onset_count: usize,
    /// Each distinct refusal of a note the render dropped: a sound it could
    /// not find or load, a control the engine refuses, a plugin that did
    /// not load or start, a plugin copy with no number in its output for
    /// 1 s of play, or a note a plugin copy lost. The file is silent where
    /// those notes are. A note of a plugin that did not start plays with no
    /// plugin, and a copy with no number plays silence to the end of the
    /// render. The diagnostic policy still reports each one as a
    /// `voice-refused` diagnostic.
    /// [`Self::failure`] leaves them out: a Studio export fails on them, and
    /// `rustel export` lists them and succeeds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub voices_refused: Vec<String>,
    /// The plugin lines of the render that refuse no note: a plugin chain
    /// with more latency than the render compensates, whose lane plays the
    /// rest late, and the counts of a plugin copy: a sample of its output
    /// that was no number and played as silence, a block the plugin refused
    /// with such a sample, and a value lost to too many values at one time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugin_lines: Vec<String>,
    /// What the bounce says of each chord it could not voice. It is silent,
    /// as on strudel.cc, which logs it and plays on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknown_chords: Vec<String>,
}

impl RenderReport {
    /// Why this bounce must not report success, if it must not.
    ///
    /// The file is written either way - a partial bounce is more use than
    /// none - but it is not the score: a script that only checks the exit
    /// status would call it a success. Every caller that writes a bounce must
    /// fail on this, in these words.
    pub fn failure(&self) -> Option<String> {
        if let Some(save) = &self.failed_save {
            return Some(format!(
                "a save that installed live failed to evaluate on replay, so the \
                 previous save plays in its place - {save}"
            ));
        }
        self.query_threw.as_ref().map(|message| {
            // Later windows still schedule notes after a thrown window.
            format!("the pattern threw while querying, so part of the bounce is silent: {message}")
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BenchMetrics {
    pub source: String,
    pub begin: String,
    pub end: String,
    pub iterations: u64,
    pub total_haps: u64,
    pub haps_per_iteration: f64,
    pub elapsed_secs: f64,
    pub queries_per_sec: f64,
    pub haps_per_sec: f64,
}

pub fn fraction_label(f: Fraction) -> String {
    f.show()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn controls(entries: &[(&str, Value)]) -> Value {
        let mut map = rustel_core::OrderedMap::default();
        for (name, value) in entries {
            map.insert((*name).into(), value.clone());
        }
        Value::Object(map)
    }

    /// Which control stops a voice, for a synth and for a sample.
    #[test]
    fn the_control_that_stops_a_voice() {
        let nan = Value::F64(f64::NAN);
        let inf = Value::F64(f64::INFINITY);
        let low = Value::F64(f64::NEG_INFINITY);
        let stops = |name: &str, sample_only| {
            Some(NonFiniteControl {
                name: name.into(),
                sample_only,
            })
        };
        for (entries, judged) in [
            (vec![("note", nan.clone())], stops("note", true)),
            (vec![("note", low)], stops("note", false)),
            (vec![("freq", inf.clone())], stops("freq", false)),
            (
                vec![("note", inf.clone()), ("freq", Value::F64(440.0))],
                None,
            ),
            (
                vec![("note", Value::F64(60.0)), ("freq", nan.clone())],
                stops("freq", true),
            ),
            (
                vec![("note", inf.clone()), ("freq", nan.clone())],
                stops("note", false),
            ),
            (
                vec![("note", nan.clone()), ("talkit", Value::Str("la".into()))],
                None,
            ),
            (
                vec![("note", Value::F64(60.0)), ("gain", inf.clone())],
                stops("gain", false),
            ),
            (
                vec![("n", nan.clone()), ("s", Value::Str("bd".into()))],
                None,
            ),
            (
                vec![("n", nan.clone()), ("gain", nan.clone())],
                stops("gain", false),
            ),
            (vec![("n", inf.clone())], stops("n", true)),
            (
                vec![("freq", inf.clone()), ("talkit", Value::Str("la".into()))],
                stops("freq", false),
            ),
            (
                vec![(
                    "partials",
                    Value::List([Value::F64(1.0), nan.clone()].into()),
                )],
                stops("partials[1]", false),
            ),
            (
                vec![(
                    "FX",
                    Value::List([controls(&[("cutoff", nan.clone())])].into()),
                )],
                stops("cutoff", false),
            ),
            (
                vec![("lfo", controls(&[("0", controls(&[("rate", nan)]))]))],
                stops("rate", false),
            ),
        ] {
            assert_eq!(
                non_finite_control(&controls(&entries)),
                judged,
                "{entries:?}"
            );
        }
    }

    #[test]
    fn value_json_direct_conversion_matches_json_stringify_round_trip() {
        let nested = controls(&[
            ("s", Value::Str("bd".into())),
            ("n", Value::F64(0.0)),
            ("neg_zero", Value::F64(-0.0)),
            ("neg_int", Value::F64(-12.0)),
            ("gain", Value::F64(0.75)),
            ("nan", Value::F64(f64::NAN)),
            ("inf", Value::F64(f64::INFINITY)),
            ("big_int", Value::F64(1e20)),
            ("huge_exp", Value::F64(1e25)),
            ("omit", Value::Undefined),
            ("flag", Value::Bool(true)),
            ("nil", Value::Null),
            (
                "arr",
                Value::List(std::sync::Arc::from([
                    Value::Undefined,
                    Value::F64(42.0),
                    Value::F64(-0.0),
                    Value::F64(1.25),
                    Value::Str("x".into()),
                ])),
            ),
            (
                "pat",
                Value::Pattern(Box::new(rustel_core::value::PatternValue::new(
                    0,
                    rustel_core::silence(),
                ))),
            ),
        ]);
        let via_stringify: serde_json::Value =
            serde_json::from_str(&nested.json_stringify().unwrap()).unwrap();
        assert_eq!(
            ValueJson::from_value(&nested),
            ValueJson::Raw(via_stringify)
        );
    }
}
