//! LFO, envelope, and bus-modulator control resolvers.

use super::effects::{canonical_plugin_key, diode_algorithm, distort_controls};
use super::sources::{
    FM_HARMONICITY_KEYS, banked_source_name, filter_lfo_keys, fm_controls, fm_route, pulse_width,
    supersaw_detune,
};
use super::*;

/// Which param of a filter's own LFO a control names. `depth` is reachable
/// under two names (`lpdepth` and `lpdepthfrequency`). They differ only in
/// how the base is computed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FilterLfoParam {
    Depth,
    Dc,
    Skew,
}

/// Split `lpdepth`, `hpskew`, … into the filter and the param. Returns `None`
/// for anything else, INCLUDING `lprate`/`lpsync`, which are not modulatable
/// at all (see `resolve_target_in`).
pub(super) fn filter_lfo_control(
    control: &str,
) -> Option<(rustel_audio::FilterLfoKind, FilterLfoParam)> {
    let kind = match control.get(..2)? {
        "lp" => rustel_audio::FilterLfoKind::Lowpass,
        "hp" => rustel_audio::FilterLfoKind::Highpass,
        "bp" => rustel_audio::FilterLfoKind::Bandpass,
        _ => return None,
    };
    let param = match &control[2..] {
        "depth" | "depthfrequency" => FilterLfoParam::Depth,
        "dc" => FilterLfoParam::Dc,
        "skew" => FilterLfoParam::Skew,
        _ => return None,
    };
    Some((kind, param))
}

/// What the pattern set of a filter's own LFO.
struct FilterLfoSettings {
    rate: Option<f64>,
    sync: Option<f64>,
    depth: Option<f64>,
    depth_frequency: Option<f64>,
    skew: Option<f64>,
    shape: Option<u8>,
    dc: f64,
}

impl FilterLfoSettings {
    /// The settings of `object`, or `None` when it sets none of them. The
    /// filter then has no LFO, and its `dc` alone makes none.
    fn read(
        object: &serde_json::Map<String, serde_json::Value>,
        kind: rustel_audio::FilterLfoKind,
    ) -> Result<Option<Self>, String> {
        let keys = filter_lfo_keys(kind);
        let field = |key: &str| optional_f64(object.get(key), key);
        let mut settings = Self {
            rate: field(keys.rate)?,
            sync: field(keys.sync)?,
            depth: field(keys.depth)?,
            depth_frequency: field(keys.depth_frequency)?,
            skew: field(keys.skew)?,
            shape: lfo_shape_index(object.get(keys.shape), keys.shape)?,
            dc: -0.5,
        };
        let set = settings.shape.is_some()
            || [
                settings.rate,
                settings.sync,
                settings.depth,
                settings.depth_frequency,
                settings.skew,
            ]
            .iter()
            .any(Option::is_some);
        if !set {
            return Ok(None);
        }
        settings.dc = field(keys.dc)?.unwrap_or(settings.dc);
        Ok(Some(settings))
    }

    /// The depth in Hz around a filter at `frequency`.
    fn depth_hz(&self, frequency: f64) -> f64 {
        self.depth_frequency
            .unwrap_or(self.depth.unwrap_or(1.0) * frequency)
    }
}

/// Resolve the names and numeric ids shared by every native LFO.
///
/// Keeping this conversion beside the voice graph prevents one LFO family
/// from accepting a documented name while another silently falls back to its
/// default shape.
pub(super) fn lfo_shape_index(
    value: Option<&serde_json::Value>,
    control: &str,
) -> Result<Option<u8>, String> {
    match value.filter(|value| !value.is_null()) {
        None => Ok(None),
        Some(serde_json::Value::Number(shape)) => shape
            .as_f64()
            .filter(|shape| shape.is_finite())
            .map(|shape| (shape as i64).rem_euclid(5) as u8)
            .map(Some)
            .ok_or_else(|| format!("{control} must be a finite number or an LFO shape name")),
        Some(serde_json::Value::String(shape)) => match shape.as_str() {
            "tri" | "triangle" => Ok(Some(0)),
            "sine" => Ok(Some(1)),
            "ramp" => Ok(Some(2)),
            "saw" => Ok(Some(3)),
            "square" => Ok(Some(4)),
            other => Err(format!("unsupported {control} LFO shape \"{other}\"")),
        },
        Some(_) => Err(format!(
            "{control} must be a finite number or an LFO shape name"
        )),
    }
}

/// Outcome of reading a modulator control that might name ANOTHER modulator.
enum ModulatorTarget {
    /// Not `lfo_…`/`env_…` at all - an ordinary control.
    NotAModulator,
    Resolved(rustel_audio::ModTarget, f64),
    /// It named a modulator, but there is none by that id - logged, and the
    /// modulator is dropped.
    Missing,
}

/// `control: "lfo_cut"` with `subControl: "rate"` aims at the `lfo()` the
/// pattern named `cut`. With no subControl the bare `lfo` entry applies.
/// That entry is the rate, so the rate is the default here too.
///
/// The param base is the target modulator's current value for that param.
fn resolve_modulator_target(
    from_kind: &str,
    control: &str,
    sub_control: Option<&str>,
    lfo_ids: &[&str],
    env_ids: &[&str],
    lfos: &[Option<rustel_audio::LfoMod>],
    envs: &[Option<rustel_audio::EnvMod>],
) -> ModulatorTarget {
    let (kind, name) = match control.split_once('_') {
        Some(("lfo", name)) => ("lfo", name),
        Some(("env", name)) => ("env", name),
        _ => return ModulatorTarget::NotAModulator,
    };
    // Every LFO is wired before a single envelope, so an lfo aiming at
    // `env_…` finds no node and is dropped. An env aiming at an lfo works
    // because its target has already been registered.
    if from_kind == "lfo" && kind == "env" {
        return ModulatorTarget::Missing;
    }
    let ids = if kind == "lfo" { lfo_ids } else { env_ids };
    let Some(id) = ids
        .iter()
        .position(|candidate| *candidate == name)
        .filter(|index| *index < rustel_audio::MAX_VOICE_MODS)
    else {
        return ModulatorTarget::Missing;
    };
    let id = id as u8;

    if kind == "lfo" {
        use rustel_audio::ModulatorParam;
        let param = match sub_control {
            None | Some("rate" | "r" | "sync" | "s") => ModulatorParam::Rate,
            Some("depth" | "dep" | "dr" | "depthabs" | "da") => ModulatorParam::Depth,
            Some("skew" | "sk") => ModulatorParam::Skew,
            Some("curve" | "cu") => ModulatorParam::Curve,
            Some("dcoffset" | "dc") => ModulatorParam::Dcoffset,
            Some(_) => return ModulatorTarget::Missing,
        };
        // The target has to exist for its params to have values at all.
        let Some(target) = lfos.iter().flatten().find(|lfo| lfo.id == Some(id)) else {
            return ModulatorTarget::Missing;
        };
        let base = match param {
            ModulatorParam::Rate => target.frequency_hz,
            ModulatorParam::Depth => target.depth,
            ModulatorParam::Skew => target.skew,
            ModulatorParam::Curve => target.curve,
            ModulatorParam::Dcoffset => target.dcoffset,
        };
        ModulatorTarget::Resolved(
            rustel_audio::ModTarget::LfoParam(id, param),
            f64::from(base),
        )
    } else {
        use rustel_audio::EnvelopeParam;
        let param = match sub_control {
            None | Some("depth" | "dep" | "dr" | "depthabs" | "da") => EnvelopeParam::Depth,
            Some("attack" | "att" | "a") => EnvelopeParam::Attack,
            Some("decay" | "dec" | "d") => EnvelopeParam::Decay,
            Some("sustain" | "sus" | "s") => EnvelopeParam::Sustain,
            Some("release" | "rel" | "r") => EnvelopeParam::Release,
            Some(_) => return ModulatorTarget::Missing,
        };
        let Some(target) = envs.iter().flatten().find(|env| env.id == Some(id)) else {
            return ModulatorTarget::Missing;
        };
        let base = match param {
            EnvelopeParam::Depth => target.depth,
            EnvelopeParam::Attack => target.attack_secs,
            EnvelopeParam::Decay => target.decay_secs,
            EnvelopeParam::Sustain => target.sustain,
            EnvelopeParam::Release => target.release_secs,
        };
        ModulatorTarget::Resolved(
            rustel_audio::ModTarget::EnvParam(id, param),
            f64::from(base),
        )
    }
}

/// The param one modulator entry adds to.
struct Aim {
    target: rustel_audio::ModTarget,
    /// The value the param holds.
    base: f64,
    is_frequency: bool,
    /// What the depth is multiplied by, for a param with another range.
    depth_scale: f64,
    /// The `.FX()` stage of the param, or `None` for the main chain.
    fxi: Option<u8>,
}

type VoiceModulators = (
    [Option<rustel_audio::LfoMod>; rustel_audio::MAX_VOICE_MODS],
    [Option<rustel_audio::EnvMod>; rustel_audio::MAX_VOICE_MODS],
    [Option<rustel_audio::BusMod>; rustel_audio::MAX_VOICE_MODS],
);

/// The note a modulator belongs to.
#[derive(Clone, Copy)]
pub(super) struct ModulatedNote {
    pub(super) duration_secs: f64,
    pub(super) release_secs: f32,
    /// The musical time of the onset, in seconds. An LFO built here with no
    /// `retrig` starts at the phase of this time.
    pub(super) musical_time: f64,
    pub(super) cps: f64,
    /// The carrier's frequency - what an FM operator's own frequency is a
    /// multiple of, and so the base an `fmh` modulator rides.
    pub(super) carrier_hz: f64,
    /// Set when an instrument makes the sound of the note: the controls that
    /// the instrument reads itself.
    pub(super) instrument: Option<ScConsumedControls>,
}

/// True when `target` moves the output of an instrument, or something that
/// makes no sound of its own. `consumed` holds the controls the instrument
/// reads itself, which then act on no output.
fn moves_instrument(target: rustel_audio::ModTarget, consumed: ScConsumedControls) -> bool {
    use rustel_audio::{FilterLfoKind, ModTarget};
    match target {
        ModTarget::LowpassFreq
        | ModTarget::LowpassQ
        | ModTarget::FilterLfoDepth(FilterLfoKind::Lowpass)
        | ModTarget::FilterLfoDc(FilterLfoKind::Lowpass)
        | ModTarget::FilterLfoSkew(FilterLfoKind::Lowpass) => !consumed.lpf,
        ModTarget::HighpassFreq
        | ModTarget::HighpassQ
        | ModTarget::FilterLfoDepth(FilterLfoKind::Highpass)
        | ModTarget::FilterLfoDc(FilterLfoKind::Highpass)
        | ModTarget::FilterLfoSkew(FilterLfoKind::Highpass) => !consumed.hpf,
        ModTarget::BandFreq
        | ModTarget::BandQ
        | ModTarget::FilterLfoDepth(FilterLfoKind::Bandpass)
        | ModTarget::FilterLfoDc(FilterLfoKind::Bandpass)
        | ModTarget::FilterLfoSkew(FilterLfoKind::Bandpass) => !consumed.bpf,
        ModTarget::Pan => !consumed.pan,
        ModTarget::Gain
        | ModTarget::Postgain
        | ModTarget::Dry
        | ModTarget::RoomSend
        | ModTarget::DelaySend
        | ModTarget::DelayTime
        | ModTarget::DelayFeedback
        | ModTarget::Djf
        | ModTarget::LfoParam(..)
        | ModTarget::EnvParam(..)
        | ModTarget::InsertParam { .. } => true,
        _ => false,
    }
}

/// Resolve `value.lfo` and `value.env`, the modulator maps that `modulate()`
/// attaches, and the `bmod` bus modulators. Each entry adds to one target
/// param. A target that the native graph cannot reach is skipped with a
/// notice; the voice still plays.
#[cfg(test)]
pub(super) fn modulator_controls(
    object: &serde_json::Map<String, serde_json::Value>,
    duration_secs: f64,
    release_secs: f32,
    musical_time: f64,
    cps: f64,
    carrier_hz: f64,
) -> Result<VoiceModulators, String> {
    let note = ModulatedNote {
        duration_secs,
        release_secs,
        musical_time,
        cps,
        carrier_hz,
        instrument: None,
    };
    modulator_controls_with_samples(object, note, &BundledOnly)
}

/// True when a top-level modulator `control` name is a MIDI CC or expression
/// shorthand that should resolve against the hap's `vsti` instrument without
/// hijacking built-in Strudel controls (`gain`, `pan`, `cutoff`, ...).
fn is_vsti_midi_shorthand(control: &str) -> bool {
    let key = canonical_plugin_key(control);
    matches!(
        key.as_str(),
        "modwheel"
            | "modulation"
            | "aftertouch"
            | "miditouch"
            | "channelpressure"
            | "pitchbend"
            | "midibend"
            | "breath"
            | "expression"
            | "expr"
            | "sustain"
            | "damper"
            | "brightness"
    ) || key
        .strip_prefix("cc")
        .and_then(|digits| {
            (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
                .then(|| digits.parse::<u16>().ok())
                .flatten()
        })
        .is_some_and(|cc| cc <= 127)
}

/// Looks up the explicit normalized `0..=1` value set for `param_id` inside one
/// plugin's `params` map (and top-level MIDI controls for `vsti`), falling back
/// to `default_value`.
fn insert_param_base(
    hap: &serde_json::Map<String, serde_json::Value>,
    plugin: &serde_json::Map<String, serde_json::Value>,
    plugin_name: &str,
    instrument: bool,
    param_id: u32,
    default_value: f64,
    samples: &dyn SampleLookup,
) -> f64 {
    if let Some(serde_json::Value::Object(params)) = plugin.get("params") {
        for (key, value) in params {
            if let Some(val) = value.as_f64().filter(|v| v.is_finite())
                && samples
                    .insert_param(plugin_name, instrument, key)
                    .is_some_and(|(id, _)| id == param_id)
            {
                return val.clamp(0.0, 1.0);
            }
        }
    }
    if instrument {
        if let Some(bend) = hap
            .get("midibend")
            .and_then(serde_json::Value::as_f64)
            .filter(|v| v.is_finite())
            && samples
                .insert_param(plugin_name, true, "pitchbend")
                .is_some_and(|(id, _)| id == param_id)
        {
            return (bend.clamp(-1.0, 1.0) + 1.0) * 0.5;
        }
        if let Some(touch) = hap
            .get("miditouch")
            .and_then(serde_json::Value::as_f64)
            .filter(|v| v.is_finite())
            && samples
                .insert_param(plugin_name, true, "aftertouch")
                .is_some_and(|(id, _)| id == param_id)
        {
            return touch.clamp(0.0, 1.0);
        }
        if let (Some(ccn), Some(ccv)) = (
            hap.get("ccn").and_then(serde_json::Value::as_f64),
            hap.get("ccv").and_then(serde_json::Value::as_f64),
        ) && ccn.is_finite()
            && ccn.fract() == 0.0
            && (0.0..=127.0).contains(&ccn)
            && ccv.is_finite()
        {
            let cc_name = format!("cc{}", ccn as u8);
            if samples
                .insert_param(plugin_name, true, &cc_name)
                .is_some_and(|(id, _)| id == param_id)
            {
                return ccv.clamp(0.0, 1.0);
            }
        }
    }
    default_value.clamp(0.0, 1.0)
}

/// Resolves a modulator targeting a VST3 instrument (`vsti`, MIDI CC shorthand,
/// `midibend`, `miditouch`, `ccv`) or effect stage (`vst`, `vst0`..`vst3`).
/// Returns `(ModTarget::InsertParam { stage, param_id }, base_0_to_1, depth_scale)`.
fn resolve_insert_mod_target(
    object: &serde_json::Map<String, serde_json::Value>,
    control: &str,
    sub_control: Option<&str>,
    samples: &dyn SampleLookup,
) -> Option<(rustel_audio::ModTarget, f64, f64)> {
    let resolve_param = |plugin: &serde_json::Map<String, serde_json::Value>,
                         is_instrument: bool,
                         stage: u8,
                         param_name: &str,
                         depth_scale: f64| {
        let plugin_name = plugin.get("name")?.as_str()?;
        let (param_id, default_val) =
            samples.insert_param(plugin_name, is_instrument, param_name)?;
        let base = insert_param_base(
            object,
            plugin,
            plugin_name,
            is_instrument,
            param_id,
            default_val,
            samples,
        );
        Some((
            rustel_audio::ModTarget::InsertParam { stage, param_id },
            base,
            depth_scale,
        ))
    };
    let instrument_stage = rustel_audio::EFFECT_CHAIN as u8;

    // Explicit instrument target: `.vsti("...").lfo({ sc: "cutoff" })` or
    // `lfo({ c: "vsti", sc: "modwheel" })`.
    if control == "vsti" {
        let plugin = object.get("vsti")?.as_object()?;
        return resolve_param(plugin, true, instrument_stage, sub_control?, 1.0);
    }
    // Effect stage target: `.vst("...").lfo({ sc: "mix" })` or
    // `lfo({ c: "vst0", sc: "mix" })`.
    if control == "vst" || matches!(control, "vst0" | "vst1" | "vst2" | "vst3") {
        let param_name = sub_control?;
        let chain = object.get("vst")?.as_array()?;
        if control == "vst" {
            // Search from the last effect backward so `.vst(a).vst(b).lfo({ sc })`
            // targets the effect immediately preceding the modulator.
            let limit = chain.len().min(rustel_audio::EFFECT_CHAIN);
            return (0..limit).rev().find_map(|place| {
                let plugin = chain[place].as_object()?;
                resolve_param(plugin, false, place as u8, param_name, 1.0)
            });
        }
        let place = (control.as_bytes()[3] - b'0') as usize;
        let plugin = chain.get(place)?.as_object()?;
        return resolve_param(plugin, false, place as u8, param_name, 1.0);
    }
    // Shorthand MIDI controls on a `vsti` note: `.midibend(0).lfo()`,
    // `.miditouch(0).lfo()`, `.ccn(1).ccv(0.5).lfo()`, or
    // `.vsti("...").lfo({ c: "modwheel" })`.
    if sub_control.is_some() {
        return None;
    }
    let plugin = object.get("vsti")?.as_object()?;
    if control == "midibend" {
        // `midibend` spans [-1, 1] (width 2) while VST3 pitch bend spans
        // [0, 1] (width 1), so depth scales by 0.5.
        return resolve_param(plugin, true, instrument_stage, "pitchbend", 0.5);
    }
    if control == "ccv" {
        let ccn = object
            .get("ccn")
            .and_then(serde_json::Value::as_f64)
            .filter(|v| v.is_finite() && v.fract() == 0.0 && (0.0..=127.0).contains(v))?;
        let cc_name = format!("cc{}", ccn as u8);
        return resolve_param(plugin, true, instrument_stage, &cc_name, 1.0);
    }
    if is_vsti_midi_shorthand(control) {
        return resolve_param(plugin, true, instrument_stage, control, 1.0);
    }
    None
}

pub(super) fn modulator_controls_with_samples(
    object: &serde_json::Map<String, serde_json::Value>,
    note: ModulatedNote,
    samples: &dyn SampleLookup,
) -> Result<VoiceModulators, String> {
    let ModulatedNote {
        duration_secs,
        release_secs,
        musical_time,
        cps,
        carrier_hz,
        instrument,
    } = note;
    let mut lfos = [None; rustel_audio::MAX_VOICE_MODS];
    let mut envs = [None; rustel_audio::MAX_VOICE_MODS];
    let mut bus_mods = [None; rustel_audio::MAX_VOICE_MODS];
    let skip = |kind: &str, reason: &str| {
        report_notice(
            format!("{kind} modulator skipped: {reason}"),
            serde_json::json!({ "modulator_skipped": { "kind": kind, "message": reason } }),
        );
    };
    /// A number among the settings of a modulator, as in `lfo({ rate: 4 })`.
    fn setting(
        kind: &str,
        entry: &serde_json::Map<String, serde_json::Value>,
        key: &str,
    ) -> Result<Option<f64>, String> {
        optional_f64(entry.get(key), key).map_err(|error| format!("{kind} {error}"))
    }
    /// `phaserdepth`, defaulting when absent, as in the reference.
    fn phaser_depth(object: &serde_json::Map<String, serde_json::Value>) -> Option<f64> {
        Some(
            object
                .get("phaserdepth")
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(0.75),
        )
    }

    /// The tremolo's LFO frequency, however the pattern spelled it, and `None`
    /// when there is no tremolo in the chain to modulate.
    fn tremolo_rate(object: &serde_json::Map<String, serde_json::Value>, cps: f64) -> Option<f64> {
        if let Some(sync) = object
            .get("tremolosync")
            .and_then(serde_json::Value::as_f64)
        {
            return Some(sync * cps);
        }
        object
            .get("tremolo")
            .or_else(|| object.get("tremolorate"))
            .and_then(serde_json::Value::as_f64)
    }

    // (target, param_base, is_frequency_param) for a modulator control name.
    // Resolved against `object` for the main chain, or against one `.FX()`
    // stage's own map when a modulator names an `fxi`: a target's base value
    // is the parameter it will ADD to, and a stage's filter is not the main
    // chain's filter of the same name.
    let resolve_target_in = |object: &serde_json::Map<String, serde_json::Value>,
                             control: &str|
     -> Option<(rustel_audio::ModTarget, f64, bool)> {
        match control {
            "cutoff" | "lpf" => Some((
                rustel_audio::ModTarget::LowpassFreq,
                object.get("cutoff").and_then(serde_json::Value::as_f64)?,
                true,
            )),
            "hcutoff" | "hpf" => Some((
                rustel_audio::ModTarget::HighpassFreq,
                object.get("hcutoff").and_then(serde_json::Value::as_f64)?,
                true,
            )),
            "bandf" | "bpf" => Some((
                rustel_audio::ModTarget::BandFreq,
                object.get("bandf").and_then(serde_json::Value::as_f64)?,
                true,
            )),
            // The vowel node exposes an ARRAY of five filter frequency
            // params; one depth/range derives from the first, and the same
            // signal drives all five.
            "vowel" => {
                let vowel = vowel_controls(object).ok().flatten()?;
                Some((
                    rustel_audio::ModTarget::VowelFreq,
                    f64::from(vowel.freqs[0]),
                    true,
                ))
            }
            // The gain node of each chain holds `gain × velocity`.
            "gain" => {
                let read = |key, default| {
                    optional_f64(object.get(key), key)
                        .ok()
                        .flatten()
                        .unwrap_or(default)
                };
                Some((
                    rustel_audio::ModTarget::Gain,
                    gain_control(object.get("gain")).unwrap_or(DEFAULT_GAIN)
                        * read("velocity", 1.0),
                    false,
                ))
            }
            // The orbit's DJ filter, which exists only once a `djf` trigger
            // has made it - `orbitBus.getDjf` is create-on-first-use.
            "djf" => Some((
                rustel_audio::ModTarget::Djf,
                object.get("djf").and_then(serde_json::Value::as_f64)?,
                false,
            )),
            // Both spellings reach the shared orbit DelayNode's `delayTime`.
            // The node exists only when this trigger built its delay send;
            // its param already holds the resolved seconds value, including
            // the `delaysync / cps` conversion and one-second clamp.
            "delaytime" | "delaysync" => {
                let delay = delay_controls(object, cps).ok().flatten()?;
                Some((
                    rustel_audio::ModTarget::DelayTime,
                    f64::from(delay.time_secs),
                    false,
                ))
            }
            // The feedback GainNode belongs to the same conditional orbit
            // graph. Its base is the value actually assigned to `gain`, after
            // The reference's 0..0.98 clamp.
            "delayfeedback" => {
                let delay = delay_controls(object, cps).ok().flatten()?;
                Some((
                    rustel_audio::ModTarget::DelayFeedback,
                    f64::from(delay.feedback),
                    false,
                ))
            }
            // `note` and `s` both name the source node's frequency, so
            // either sweeps the pitch. The base is the frequency the note
            // resolved to. A source with no frequency param is different:
            // the modulator rides `detune` from a base of 0. See
            // `source_pitch_rides_detune`.
            "note" | "s" | "frequency" | "freq" => Some((
                rustel_audio::ModTarget::Frequency,
                if source_pitch_rides_detune(object, samples) {
                    0.0
                } else {
                    carrier_hz
                },
                true,
            )),
            // Only the wavetable and supersaw oscillators have `detune` and
            // `spread` params. No other source has such a param to ride.
            "detune" | "spread" => {
                let source = banked_source_name(object)?;
                if source.as_str() != "supersaw" {
                    samples.wavetable_name(&source)?;
                }
                if control == "detune" {
                    let detune = if source.as_str() == "supersaw" {
                        supersaw_detune(object).ok()?
                    } else {
                        object
                            .get("detune")
                            .and_then(serde_json::Value::as_f64)
                            .unwrap_or(0.18)
                    };
                    Some((rustel_audio::ModTarget::SourceFreqspread, detune, false))
                } else {
                    Some((
                        rustel_audio::ModTarget::SourcePanspread,
                        object
                            .get("spread")
                            .and_then(serde_json::Value::as_f64)
                            .unwrap_or(if source.as_str() == "supersaw" {
                                0.6
                            } else {
                                0.7
                            }),
                        false,
                    ))
                }
            }
            // Wavetable position and warp axes share the same LFO presence and
            // target resolution rules (`wtdc`/`warpdc` are intentionally absent).
            "warp" | "warprate" | "warpsync" | "warpdepth" | "warpskew" | "wt" | "wtrate"
            | "wtsync" | "wtdepth" | "wtskew" => {
                samples.wavetable_name(&banked_source_name(object)?)?;
                let (keys, targets) = if control.starts_with("warp") {
                    (
                        [
                            "warp",
                            "warprate",
                            "warpsync",
                            "warpshape",
                            "warpskew",
                            "warpdepth",
                        ],
                        (
                            rustel_audio::ModTarget::WavetableWarp,
                            rustel_audio::ModTarget::WarpLfoDepth,
                            rustel_audio::ModTarget::WarpLfoSkew,
                            rustel_audio::ModTarget::WarpLfoRate,
                        ),
                    )
                } else {
                    (
                        ["wt", "wtrate", "wtsync", "wtshape", "wtskew", "wtdepth"],
                        (
                            rustel_audio::ModTarget::WavetablePosition,
                            rustel_audio::ModTarget::WtLfoDepth,
                            rustel_audio::ModTarget::WtLfoSkew,
                            rustel_audio::ModTarget::WtLfoRate,
                        ),
                    )
                };
                let [base_k, rate_k, sync_k, shape_k, skew_k, depth_k] = keys;
                let (base_t, depth_t, skew_t, rate_t) = targets;
                let field = |name: &str| object.get(name).and_then(serde_json::Value::as_f64);
                if control == base_k {
                    return Some((base_t, field(base_k).unwrap_or(0.0), false));
                }
                let has_lfo_input = [rate_k, sync_k, shape_k, skew_k]
                    .iter()
                    .any(|name| object.get(*name).is_some_and(|value| !value.is_null()));
                let depth = match field(depth_k) {
                    Some(depth) => depth,
                    None if has_lfo_input => 0.5,
                    None => return None,
                };
                if depth == 0.0 {
                    return None;
                }
                if control == depth_k {
                    Some((depth_t, depth, false))
                } else if control == skew_k {
                    Some((skew_t, field(skew_k).unwrap_or(0.5), false))
                } else {
                    Some((
                        rate_t,
                        match field(sync_k) {
                            Some(sync) => sync * cps,
                            None => field(rate_k).unwrap_or(1.0),
                        },
                        true,
                    ))
                }
            }
            // A filter's own LFO (`lpdepth`, `lpdepthfrequency`, `lpdc`,
            // `lpskew` and their hp/bp forms). The LFO exists only where the
            // filter built one, which needs both a cutoff and at least one
            // LFO control.
            //
            // `lprate`, `lpsync` and `lpshape` are not here. The reference
            // throws when a modulator aims at them and loses the modulator
            // (verified against the browser). The first two name params its
            // LFO worklet never declares; `lpshape` indexes an array with a
            // fractional value. There is no working behaviour to match, and
            // reproducing the crash would break the never-die rule.
            name if filter_lfo_control(name).is_some() => {
                let (kind, param) = filter_lfo_control(name)?;
                let cutoff_key = match kind {
                    rustel_audio::FilterLfoKind::Lowpass => "cutoff",
                    rustel_audio::FilterLfoKind::Highpass => "hcutoff",
                    rustel_audio::FilterLfoKind::Bandpass => "bandf",
                };
                let frequency = object.get(cutoff_key).and_then(serde_json::Value::as_f64)?;
                let lfo = FilterLfoSettings::read(object, kind).ok().flatten()?;
                let base = match param {
                    FilterLfoParam::Depth => lfo.depth_hz(frequency),
                    FilterLfoParam::Dc => lfo.dc,
                    // The skew default comes from the LFO itself, not the
                    // filter - the filter passes `skew` straight through.
                    FilterLfoParam::Skew => lfo.skew.unwrap_or(0.5),
                };
                let target = match param {
                    FilterLfoParam::Depth => rustel_audio::ModTarget::FilterLfoDepth(kind),
                    FilterLfoParam::Dc => rustel_audio::ModTarget::FilterLfoDc(kind),
                    FilterLfoParam::Skew => rustel_audio::ModTarget::FilterLfoSkew(kind),
                };
                Some((target, base, false))
            }
            // `fmi{k}` rides the gain of the connection from operator k to the
            // one below (`fm_{k}_gain`); `fmh{k}` rides the operator
            // oscillator's frequency (`fm_{k}`), whose value is carrier ×
            // harmonicity.
            //
            // The gain exists only where the pattern sets that index. The
            // oscillator exists where any connection names the operator, as
            // `fmi80` names operator 8. A modulator on a part that was not
            // built is reported and skipped.
            name if name.starts_with("fmi") || name.starts_with("fmh") => {
                let is_index = name.starts_with("fmi");
                let slot = rustel_audio::fm_operator_slot(&name[3..])?;
                let slot_index = usize::from(slot);
                if is_index {
                    let (_, amount) = fm_route(object, slot + 1, slot)?;
                    let index = numeric(amount).filter(|index| *index != 0.0)?;
                    Some((rustel_audio::ModTarget::FmIndex(slot), index, false))
                } else {
                    fm_controls(object, None).ok().flatten()?.operators[slot_index]?;
                    let harmonicity = object
                        .get(FM_HARMONICITY_KEYS[slot_index])
                        .and_then(serde_json::Value::as_f64)
                        .unwrap_or(1.0);
                    Some((
                        rustel_audio::ModTarget::FmFreq(slot),
                        carrier_hz * harmonicity,
                        true,
                    ))
                }
            }
            // Q targets exist only when their filter node exists; the base
            // is the node's Q param, default 1.
            "resonance" | "lpq" => {
                object.get("cutoff").and_then(serde_json::Value::as_f64)?;
                Some((
                    rustel_audio::ModTarget::LowpassQ,
                    object
                        .get("resonance")
                        .and_then(serde_json::Value::as_f64)
                        .unwrap_or(1.0),
                    false,
                ))
            }
            "hresonance" | "hpq" => {
                object.get("hcutoff").and_then(serde_json::Value::as_f64)?;
                Some((
                    rustel_audio::ModTarget::HighpassQ,
                    object
                        .get("hresonance")
                        .and_then(serde_json::Value::as_f64)
                        .unwrap_or(1.0),
                    false,
                ))
            }
            "bandq" | "bpq" => {
                object.get("bandf").and_then(serde_json::Value::as_f64)?;
                Some((
                    rustel_audio::ModTarget::BandQ,
                    object
                        .get("bandq")
                        .and_then(serde_json::Value::as_f64)
                        .unwrap_or(1.0),
                    false,
                ))
            }
            // The pan node exists only when the pan control is present; its
            // param base is the StereoPanner value 2·pan − 1.
            "pan" => {
                let pan = object.get("pan").and_then(serde_json::Value::as_f64)?;
                Some((rustel_audio::ModTarget::Pan, 2.0 * pan - 1.0, false))
            }
            // The coarse/crush/shape worklets, like the filters above, are
            // only in the chain when their own control is set, so the
            // modulator resolves only then and adds to that control's value.
            "coarse" => Some((
                rustel_audio::ModTarget::Coarse,
                object.get("coarse").and_then(serde_json::Value::as_f64)?,
                false,
            )),
            "crush" => Some((
                rustel_audio::ModTarget::Crush,
                object.get("crush").and_then(serde_json::Value::as_f64)?,
                false,
            )),
            "shape" => Some((
                rustel_audio::ModTarget::Shape,
                object.get("shape").and_then(serde_json::Value::as_f64)?,
                false,
            )),
            // shapevol is the same node's postgain param, so it needs `shape`
            // present too; its base is the shapevol default of 1.
            "shapevol" => {
                object.get("shape").and_then(serde_json::Value::as_f64)?;
                Some((
                    rustel_audio::ModTarget::ShapeVol,
                    object
                        .get("shapevol")
                        .and_then(serde_json::Value::as_f64)
                        .unwrap_or(1.0),
                    false,
                ))
            }
            // The distortion worklet, like the others, is only in the chain
            // when `distort` or `diode` is set. Its param is the raw amount;
            // the worklet takes expm1 of it per sample. `distorttype` names
            // that param too. `diode` names the same worklet on the diode
            // algorithm, so it finds no param on another one.
            "distort" | "distorttype" | "diode" => {
                let distort = distort_controls(object).ok().flatten()?;
                if control == "diode" && distort.algorithm != diode_algorithm() {
                    return None;
                }
                Some((
                    rustel_audio::ModTarget::Distort,
                    f64::from(distort.amount),
                    false,
                ))
            }
            "distortvol" => {
                let distort = distort_controls(object).ok().flatten()?;
                Some((
                    rustel_audio::ModTarget::DistortVol,
                    f64::from(distort.postgain),
                    false,
                ))
            }
            // Send gains into the orbit's shared delay and reverb. The buses
            // belong to the orbit; these gains belong to the voice, so a
            // modulator moves this voice's contribution alone.
            "delay" => Some((
                rustel_audio::ModTarget::DelaySend,
                object.get("delay").and_then(serde_json::Value::as_f64)?,
                false,
            )),
            "room" => Some((
                rustel_audio::ModTarget::RoomSend,
                object.get("room").and_then(serde_json::Value::as_f64)?,
                false,
            )),
            // The phaser exists when `phaserrate` is set and `phaserdepth`
            // is above zero. `phaser` is an alias for
            // phaserrate, so `.phaser(2)` is what puts it in the chain.
            "phaserrate" | "phaser" => {
                let rate = object
                    .get("phaserrate")
                    .and_then(serde_json::Value::as_f64)?;
                phaser_depth(object).filter(|depth| *depth > 0.0)?;
                Some((rustel_audio::ModTarget::PhaserRate, rate, true))
            }
            "phasersweep" => {
                object
                    .get("phaserrate")
                    .and_then(serde_json::Value::as_f64)?;
                phaser_depth(object).filter(|depth| *depth > 0.0)?;
                Some((
                    rustel_audio::ModTarget::PhaserSweep,
                    // The param is the LFO's depth - sweep*2; a relative
                    // depth is a fraction of that.
                    2.0 * object
                        .get("phasersweep")
                        .and_then(serde_json::Value::as_f64)
                        .unwrap_or(2000.0),
                    false,
                ))
            }
            "phasercenter" => {
                object
                    .get("phaserrate")
                    .and_then(serde_json::Value::as_f64)?;
                phaser_depth(object).filter(|depth| *depth > 0.0)?;
                Some((
                    rustel_audio::ModTarget::PhaserCenter,
                    // The param this adds to is the notch's own frequency,
                    // which `getPhaser` sets to the centre plus a 282 Hz
                    // offset. A relative depth and the frequency range use
                    // that sum as the base, not the centre.
                    object
                        .get("phasercenter")
                        .and_then(serde_json::Value::as_f64)
                        .unwrap_or(1000.0)
                        + 282.0,
                    true,
                ))
            }
            "phaserdepth" => {
                object
                    .get("phaserrate")
                    .and_then(serde_json::Value::as_f64)?;
                let depth = phaser_depth(object).filter(|depth| *depth > 0.0)?;
                // The param is the notch's Q, which the depth control sets;
                // a relative depth is a fraction of THAT, not of the depth.
                let q = 2.0 - (depth * 2.0).clamp(0.0, 1.9);
                Some((rustel_audio::ModTarget::PhaserDepth, q, false))
            }
            // The compressor's five params, present once `compressor` has
            // put the node in the chain. Each base is the setting
            // `compressor_controls` puts on that node, defaults and range
            // clamps included.
            "compressor" => Some((
                rustel_audio::ModTarget::CompressorThreshold,
                f64::from(compressor_controls(object).ok().flatten()?.threshold_db),
                false,
            )),
            "compressorRatio" | "compressorratio" => Some((
                rustel_audio::ModTarget::CompressorRatio,
                f64::from(compressor_controls(object).ok().flatten()?.ratio),
                false,
            )),
            "compressorKnee" | "compressorknee" => Some((
                rustel_audio::ModTarget::CompressorKnee,
                f64::from(compressor_controls(object).ok().flatten()?.knee_db),
                false,
            )),
            "compressorAttack" | "compressorattack" => Some((
                rustel_audio::ModTarget::CompressorAttack,
                f64::from(compressor_controls(object).ok().flatten()?.attack_secs),
                false,
            )),
            "compressorRelease" | "compressorrelease" => Some((
                rustel_audio::ModTarget::CompressorRelease,
                f64::from(compressor_controls(object).ok().flatten()?.release_secs),
                false,
            )),
            // Tremolo. `tremolosync` is an alias for the rate that counts
            // cycles instead of seconds; both name the worklet's frequency.
            "tremolo" | "tremolosync" | "tremolorate" => {
                let base = tremolo_rate(object, cps)?;
                Some((rustel_audio::ModTarget::TremoloRate, base, true))
            }
            // Depth, skew and shape name params on the tremolo's nodes, so
            // each base is the value `tremolo_controls` puts there, defaults
            // included; `tremolodepth` names the carrier gain's floor.
            "tremolodepth" => {
                let tremolo = tremolo_controls(object, musical_time, cps).ok().flatten()?;
                Some((
                    rustel_audio::ModTarget::TremoloDepth,
                    f64::from(tremolo.gain_floor()),
                    false,
                ))
            }
            "tremoloskew" => {
                let tremolo = tremolo_controls(object, musical_time, cps).ok().flatten()?;
                Some((
                    rustel_audio::ModTarget::TremoloSkew,
                    f64::from(tremolo.skew),
                    false,
                ))
            }
            "tremoloshape" => {
                let tremolo = tremolo_controls(object, musical_time, cps).ok().flatten()?;
                Some((
                    rustel_audio::ModTarget::TremoloShape,
                    f64::from(tremolo.shape),
                    false,
                ))
            }
            // Vibrato: `vib` is the oscillator rate, `vibmod` the gain that
            // turns it into cents.
            "vib" | "vibrato" | "v" => Some((
                rustel_audio::ModTarget::VibratoRate,
                object.get("vib").and_then(serde_json::Value::as_f64)?,
                true,
            )),
            "vibmod" => {
                object.get("vib").and_then(serde_json::Value::as_f64)?;
                Some((
                    rustel_audio::ModTarget::VibratoDepth,
                    // The param is a gain in cents; vibmod is in semitones.
                    100.0
                        * object
                            .get("vibmod")
                            .and_then(serde_json::Value::as_f64)
                            .unwrap_or(0.5),
                    false,
                ))
            }
            // `pw` is a param of the pulse source, so it exists only when
            // that source does. `pwrate` and `pwsweep` name params on that
            // source's own LFO worklet. That node exists only for a pulse
            // whose resolved sweep is nonzero; its paired defaults are
            // applied before the param base is read.
            "pw" | "pwrate" | "pwsweep" => {
                if object.get("s").and_then(serde_json::Value::as_str) != Some("pulse") {
                    return None;
                }
                if control == "pw" {
                    let width = pulse_width(object).ok()?;
                    return Some((rustel_audio::ModTarget::PulseWidth, width, false));
                }
                // This arm reads only the rate and the depth. The time has no effect.
                let lfo = pulse_width_lfo_controls(object, musical_time)
                    .ok()
                    .flatten()?;
                if control == "pwrate" {
                    Some((
                        rustel_audio::ModTarget::PulseWidthLfoRate,
                        f64::from(lfo.frequency_hz),
                        true,
                    ))
                } else {
                    Some((
                        rustel_audio::ModTarget::PulseWidthLfoDepth,
                        f64::from(lfo.depth),
                        false,
                    ))
                }
            }
            // `dry` is the direct path's gain; it exists only when the
            // pattern set it, since otherwise there is no node to reach.
            "dry" => Some((
                rustel_audio::ModTarget::Dry,
                object.get("dry").and_then(serde_json::Value::as_f64)?,
                false,
            )),
            // The post GainNode always exists.
            "postgain" => Some((
                rustel_audio::ModTarget::Postgain,
                object
                    .get("postgain")
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or(1.0),
                false,
            )),
            _ => None,
        }
    };
    // Each filter carries its own LFO on its frequency, built from the
    // lp/hp/bp-prefixed controls. It is the same
    // shape as a `lfo()` modulator on that filter, so it becomes one: rate,
    // depth and shape resolve here and the audio side runs the machinery it
    // already has.
    //
    // Present when the pattern set one of its controls: see
    // `FilterLfoSettings`.
    let filter_lfo = |kind: rustel_audio::FilterLfoKind,
                      gate: &str,
                      target: rustel_audio::ModTarget,
                      slot: &mut usize,
                      lfos: &mut [Option<rustel_audio::LfoMod>]|
     -> Result<(), String> {
        let Some(frequency) = object.get(gate).and_then(serde_json::Value::as_f64) else {
            return Ok(());
        };
        let Some(lfo) = FilterLfoSettings::read(object, kind)? else {
            return Ok(());
        };
        if *slot >= rustel_audio::MAX_VOICE_MODS {
            return Ok(());
        }
        // `sync` counts cycles rather than seconds; absent both, the LFO runs
        // at one cycle per period.
        let frequency_hz = match lfo.sync {
            Some(sync) => sync * cps,
            None => lfo.rate.unwrap_or(cps),
        };
        let mod_depth = lfo.depth_hz(frequency);
        // The LFO adds to the filter frequency, so its range is expressed
        // relative to that: the absolute cutoff stays within 30..20000.
        let min = -frequency + 30.0;
        let max = 20_000.0 - frequency;
        let phase0 = (musical_time * frequency_hz).rem_euclid(1.0);
        lfos[*slot] = Some(rustel_audio::LfoMod {
            fxi: None,
            target,
            frequency_hz: checked_f32(frequency_hz, "filter lfo rate")?,
            phase0: checked_f32(phase0, "filter lfo phase")?,
            time_secs: checked_f32(musical_time, "filter lfo time")?,
            depth: checked_f32(mod_depth, "filter lfo depth")?,
            dcoffset: checked_f32(lfo.dc, "filter lfo dcoffset")?,
            skew: checked_f32(lfo.skew.unwrap_or(0.5), "filter lfo skew")?,
            curve: 1.0,
            shape: lfo.shape.unwrap_or(0),
            min: checked_f32(min, "filter lfo min")?,
            max: checked_f32(max, "filter lfo max")?,
            param_base: checked_f32(frequency, "filter lfo base")?,
            filter: Some(kind),
            // A filter builds this one itself; the pattern never named it, so
            // nothing can aim at it by id.
            id: None,
        });
        *slot += 1;
        Ok(())
    };

    // A modulator can have a name, so another modulator can aim at it:
    // `lfo({...}, 'cut')` then `lfo({ c: 'lfo_cut', sc: 'rate' })`. The
    // node map is keyed `lfo_{id}` and `subControl` picks the param. Ids
    // here are positions in the pattern's own map. They are assigned before
    // anything is resolved, so a modulator can name one declared after it.
    let modulator_ids = |kind: &str| {
        let mut ids: Vec<&str> = Vec::new();
        if let Some(serde_json::Value::Object(map)) = object.get(kind) {
            for id in map.keys() {
                if id != "__ids" {
                    ids.push(id.as_str());
                }
            }
        }
        ids
    };
    let lfo_ids = modulator_ids("lfo");
    let env_ids = modulator_ids("env");

    // Finds the param an entry adds to. An entry with no param to reach is
    // reported and dropped, and the voice still plays.
    let aim = |kind: &str,
               entry: &serde_json::Map<String, serde_json::Value>,
               default_control: &str,
               lfos: &[Option<rustel_audio::LfoMod>],
               envs: &[Option<rustel_audio::EnvMod>]|
     -> Option<Aim> {
        // `fxi` selects which chain a modulator aims at: the main
        // one ('main', which is also the key of the LAST stage), or
        // an `.FX()` stage by index. A stage that was never built has
        // nothing to modulate and the modulator is dropped rather
        // than silently landing on the main chain's parameter of the
        // same name.
        let fxi = match entry.get("fxi").filter(|value| !value.is_null()) {
            None => None,
            Some(serde_json::Value::String(name)) if name == "main" => None,
            Some(value) => {
                let Some(index) = value
                    .as_f64()
                    .or_else(|| value.as_str().and_then(|name| name.parse::<f64>().ok()))
                    .filter(|index| index.fract() == 0.0 && *index >= 0.0)
                else {
                    skip(kind, &format!("fxi {value} is not an .FX() stage index"));
                    return None;
                };
                // The chains are numbered from ZERO and the last one
                // is keyed 'main', so `fxi: 0` is the first `.FX()`
                // stage rather than an alias for main.
                let slot = index as usize;
                if slot >= rustel_audio::MAX_FX_STAGES {
                    skip(kind, &format!("fxi {index} is past the stage capacity"));
                    return None;
                }
                // A stage that was never built simply never reads
                // its bucket, dropping a modulator whose chain has no
                // matching parameter.
                Some(slot as u8)
            }
        };
        let control = entry
            .get("control")
            .and_then(serde_json::Value::as_str)
            .unwrap_or(default_control);
        let sub_control = entry
            .get("subControl")
            .and_then(serde_json::Value::as_str)
            .filter(|name| !name.is_empty());
        let aim = |target, base, is_frequency, depth_scale| Aim {
            target,
            base,
            is_frequency,
            depth_scale,
            fxi,
        };
        let found = match resolve_modulator_target(
            kind,
            control,
            sub_control,
            &lfo_ids,
            &env_ids,
            lfos,
            envs,
        ) {
            ModulatorTarget::NotAModulator => {
                if fxi.is_none()
                    && let Some((target, base, depth_scale)) =
                        resolve_insert_mod_target(object, control, sub_control, samples)
                {
                    Some(aim(target, base, false, depth_scale))
                } else {
                    let stage = fxi.and_then(|slot| {
                        object
                            .get("FX")
                            .and_then(serde_json::Value::as_array)
                            .and_then(|stages| stages.get(usize::from(slot)))
                            .and_then(serde_json::Value::as_object)
                    });
                    resolve_target_in(stage.unwrap_or(object), control)
                        .map(|(target, base, is_frequency)| aim(target, base, is_frequency, 1.0))
                }
            }
            // Another modulator's rate is a param called `frequency`
            // too; its depth, skew and the envelope's stages are not.
            ModulatorTarget::Resolved(target, base) => {
                let is_frequency = matches!(
                    target,
                    rustel_audio::ModTarget::LfoParam(_, rustel_audio::ModulatorParam::Rate)
                );
                Some(aim(target, base, is_frequency, 1.0))
            }
            ModulatorTarget::Missing => None,
        };
        let Some(found) = found else {
            skip(
                kind,
                &format!("modulator target '{control}' is not modulatable natively yet"),
            );
            return None;
        };
        if let Some(consumed) = instrument
            && (fxi.is_some() || !moves_instrument(found.target, consumed))
        {
            skip(
                kind,
                &format!(
                    "modulator target '{control}' does not act on the output of an instrument"
                ),
            );
            return None;
        }
        if fxi.is_some() && !found.target.moves_fx_stage() {
            skip(
                kind,
                &format!(
                    "modulator target '{control}' is not modulatable on an .FX() stage natively yet"
                ),
            );
            return None;
        }
        Some(found)
    };

    // A modulator may name one declared after it, so the entries are walked
    // twice: everything that stands alone is built first, then everything
    // that aims at one of those.
    let mut slots = [0usize; 2];
    for link_pass in [false, true] {
        for (kind_index, (kind, out_len)) in [("lfo", true), ("env", false)].into_iter().enumerate()
        {
            let Some(serde_json::Value::Object(map)) = object.get(kind) else {
                continue;
            };
            let ids = if out_len { &lfo_ids } else { &env_ids };
            let slot = &mut slots[kind_index];
            for (id, entry) in map {
                if id == "__ids" {
                    continue;
                }
                // Names another modulator, so it has to wait for the second
                // walk - by then every stand-alone modulator exists.
                let aims_at_a_modulator = entry
                    .get("control")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|control| {
                        control.starts_with("lfo_") || control.starts_with("env_")
                    });
                if aims_at_a_modulator != link_pass {
                    continue;
                }
                // Past the per-voice capacity an id has nowhere to live, and the
                // modulator itself would be skipped below anyway.
                let own_id = ids
                    .iter()
                    .position(|name| *name == id.as_str())
                    .filter(|index| *index < rustel_audio::MAX_VOICE_MODS)
                    .map(|index| index as u8);
                let Some(entry) = entry.as_object() else {
                    continue;
                };
                let Some(Aim {
                    target,
                    base,
                    is_frequency,
                    depth_scale,
                    fxi,
                }) = aim(kind, entry, "lfo", &lfos, &envs)
                else {
                    continue;
                };
                // A param base of exactly 0 counts as 1.
                let current = if base == 0.0 { 1.0 } else { base };
                let number = |key: &str| setting(kind, entry, key);
                let depth_rel = number("depth")?.unwrap_or(1.0);
                let depth = number("depthabs")?.unwrap_or(depth_rel * current) * depth_scale;
                let is_insert = matches!(target, rustel_audio::ModTarget::InsertParam { .. });
                // Only frequency params >= 30 Hz get clamped to the audible
                // range (relative to the base the mod ADDS to).
                let (range_min, range_max) = if is_frequency && current >= 30.0 {
                    (Some(20.0 - current), Some(24_000.0 - current))
                } else {
                    (None, None)
                };
                let slot_index = {
                    if *slot >= rustel_audio::MAX_VOICE_MODS {
                        skip(kind, "more modulators than the native per-voice capacity");
                        continue;
                    }
                    let index = *slot;
                    *slot += 1;
                    index
                };
                if out_len {
                    // LFO defaults and resolution.
                    let dcoffset = number("dcoffset")?.unwrap_or(-0.5);
                    let min = range_min.unwrap_or(dcoffset * depth);
                    let max = range_max.unwrap_or(dcoffset * depth + depth);
                    // frequency = sync !== undefined ? sync·cps : rate.
                    let frequency = match number("sync")? {
                        Some(sync) => sync * cps,
                        None => number("rate")?.unwrap_or(1.0),
                    };
                    let retrig = number("retrig")?.unwrap_or(0.0);
                    let time = if retrig > 0.5 { 0.0 } else { musical_time };
                    let phaseoffset = number("phaseoffset")?.unwrap_or(0.0);
                    let phase0 = (time * frequency + phaseoffset).rem_euclid(1.0);
                    let shape = match entry.get("shape") {
                        None | Some(serde_json::Value::Null) => 0u8,
                        Some(serde_json::Value::Number(n)) => {
                            (n.as_f64().unwrap_or(0.0) as i64).rem_euclid(5) as u8
                        }
                        Some(serde_json::Value::String(name)) => match name.as_str() {
                            "tri" | "triangle" => 0,
                            "sine" => 1,
                            "ramp" => 2,
                            "saw" => 3,
                            "square" => 4,
                            _ => 0,
                        },
                        _ => 0,
                    };
                    lfos[slot_index] = Some(rustel_audio::LfoMod {
                        fxi,
                        target,
                        frequency_hz: checked_f32(frequency, "lfo rate")?,
                        phase0: checked_f32(phase0, "lfo phase")?,
                        time_secs: checked_f32(time, "lfo time")?,
                        depth: checked_f32(depth, "lfo depth")?,
                        dcoffset: checked_f32(dcoffset, "lfo dcoffset")?,
                        skew: checked_f32(number("skew")?.unwrap_or(0.5), "lfo skew")?,
                        curve: checked_f32(number("curve")?.unwrap_or(1.0), "lfo curve")?,
                        shape,
                        min: checked_f32(min, "lfo min")?,
                        max: checked_f32(max, "lfo max")?,
                        // The value the param holds, zero included. A NaN
                        // sample restores the param default from this value.
                        param_base: checked_f32(base, "lfo base")?,
                        // A pattern's own `lfo()`, not a filter's: `lpdepth` and
                        // its relatives must not reach this one even when it
                        // happens to modulate the same filter frequency.
                        filter: None,
                        id: own_id,
                    });
                } else {
                    let min = range_min.unwrap_or(-1e9);
                    let max = range_max.unwrap_or(1e9);
                    envs[slot_index] = Some(rustel_audio::EnvMod {
                        fxi,
                        target,
                        attack_secs: checked_f32(number("attack")?.unwrap_or(0.005), "env attack")?,
                        decay_secs: checked_f32(number("decay")?.unwrap_or(0.14), "env decay")?,
                        sustain: checked_f32(number("sustain")?.unwrap_or(0.0), "env sustain")?,
                        release_secs: checked_f32(
                            number("release")?.unwrap_or(0.1),
                            "env release",
                        )?,
                        a_curve: checked_f32(number("acurve")?.unwrap_or(0.0), "env acurve")?,
                        d_curve: checked_f32(number("dcurve")?.unwrap_or(0.0), "env dcurve")?,
                        r_curve: checked_f32(number("rcurve")?.unwrap_or(0.0), "env rcurve")?,
                        depth: checked_f32(depth, "env depth")?,
                        min: checked_f32(min, "env min")?,
                        max: checked_f32(max, "env max")?,
                        // Worklet susTime = endWithRelease − begin: the hap
                        // duration plus the VOICE's amplitude release,
                        // not the mod env's own release.
                        sustain_secs: checked_f32(duration_secs, "env span")? + release_secs,
                        param_base: checked_f32(
                            if is_insert { base } else { current },
                            "env base",
                        )?,
                        id: own_id,
                    });
                }
            }
        }
    }
    // Filter LFOs take whatever slots the pattern's own modulators left, so a
    // score using both keeps its `lfo()` calls and still gets its filter
    // sweep, up to the per-voice capacity.
    let mut filter_slot = lfos.iter().position(Option::is_none).unwrap_or(lfos.len());
    for (kind, gate, target) in [
        (
            rustel_audio::FilterLfoKind::Lowpass,
            "cutoff",
            rustel_audio::ModTarget::LowpassFreq,
        ),
        (
            rustel_audio::FilterLfoKind::Highpass,
            "hcutoff",
            rustel_audio::ModTarget::HighpassFreq,
        ),
        (
            rustel_audio::FilterLfoKind::Bandpass,
            "bandf",
            rustel_audio::ModTarget::BandFreq,
        ),
    ] {
        filter_lfo(kind, gate, target, &mut filter_slot, &mut lfos)?;
    }

    // Bus modulators, walked last: one can aim at an LFO or an envelope, and
    // none of those can aim at a bus modulator.
    if let Some(serde_json::Value::Object(map)) = object.get("bmod") {
        let mut slot = 0usize;
        for (id, entry) in map {
            if id == "__ids" {
                continue;
            }
            let Some(entry) = entry.as_object() else {
                continue;
            };
            let number = |key: &str| setting("bmod", entry, key);
            let Some(bus) = number("bus")?.or(number("b")?) else {
                skip("bmod", "a bus modulator names no bus");
                continue;
            };
            if !(0.0..rustel_audio::MAX_BUSES as f64).contains(&bus) {
                skip(
                    "bmod",
                    &format!(
                        "bus {bus} is outside the buses 0 to {}",
                        rustel_audio::MAX_BUSES - 1
                    ),
                );
                continue;
            }
            let Some(Aim {
                target,
                base,
                depth_scale,
                fxi,
                ..
            }) = aim("bmod", entry, "gain", &lfos, &envs)
            else {
                continue;
            };
            if slot >= rustel_audio::MAX_VOICE_MODS {
                skip("bmod", "more modulators than the native per-voice capacity");
                continue;
            }
            // A param base of exactly 0 counts as 1, and depthabs wins over
            // the relative depth.
            let current = if base == 0.0 { 1.0 } else { base };
            let depth_rel = number("depth")?.unwrap_or(1.0);
            let depth = number("depthabs")?.unwrap_or(depth_rel * current) * depth_scale;
            let is_insert = matches!(target, rustel_audio::ModTarget::InsertParam { .. });
            // A bus modulator takes no range. `connectBusModulator` builds the
            // clamp (a waveshaper carrying `clamp(x·max, min, max)`) and then
            // connects the target to the node it handed the shaper, not to the
            // shaper. The shaped signal goes nowhere and the param gets the
            // unclamped signal. An LFO or an envelope on the same target is
            // clamped, because each passes its range into the worklet.
            let (min, max) = (f64::NEG_INFINITY, f64::INFINITY);
            bus_mods[slot] = Some(rustel_audio::BusMod {
                fxi,
                bus: bus as u8,
                target,
                // `/0.3` is the bus signal's fixed normalisation, not a
                // tuning choice: `gainNode(sign(depth)·|depth| / 0.3)`.
                depth: checked_f32(depth / 0.3, "bmod depth")?,
                dc: checked_f32(number("dc")?.unwrap_or(0.0), "bmod dc")?,
                min: min as f32,
                max: max as f32,
                param_base: checked_f32(if is_insert { base } else { current }, "bmod param base")?,
            });
            slot += 1;
        }
    }
    Ok((lfos, envs, bus_mods))
}

#[cfg(test)]
mod lfo_time_base_tests {
    use super::*;

    /// The clock reads 10.4 s on cycle 3/4. At 0.5 cps the musical time is
    /// 1.5 s.
    #[test]
    fn tremolo_filter_lfo_and_lfo_modulator_start_on_the_musical_time_and_the_rest_on_the_clock() {
        let value = serde_json::json!({
            "s": "pulse", "note": 36, "pwrate": 2,
            "cutoff": 800, "lprate": 3, "tremolo": 5, "phaserrate": 2,
            "lfo": {
                "free": { "control": "cutoff", "rate": 7 },
                "held": { "control": "cutoff", "rate": 7, "retrig": true }
            },
            "FX": [{ "tremolo": 5, "phaserrate": 2 }]
        });
        let event = resolve_voice_with_samples_detailed(
            &value,
            1,
            0.25,
            10.4,
            0.75,
            48_000,
            0.5,
            &BundledOnly,
        )
        .expect("resolve");
        let controls = &event.controls;
        let stage = controls.fx_stages[0].as_ref().expect("stage");
        let seed = |pick: &dyn Fn(&rustel_audio::LfoMod) -> bool| {
            let lfo = controls
                .lfos
                .iter()
                .flatten()
                .find(|lfo| pick(lfo))
                .expect("lfo");
            (lfo.phase0, lfo.time_secs)
        };

        // frac(1.5 * 7) and frac(1.5 * 3) are 0.5. A `retrig` starts at 0.
        assert_eq!(seed(&|lfo| lfo.id == Some(0)), (0.5, 1.5));
        assert_eq!(seed(&|lfo| lfo.id == Some(1)), (0.0, 0.0));
        assert_eq!(seed(&|lfo| lfo.filter.is_some()), (0.5, 1.5));
        assert_eq!(controls.tremolo.expect("tremolo").time_secs, 1.5);
        assert_eq!(stage.tremolo.expect("stage tremolo").time_secs, 1.5);

        assert_eq!(controls.phaser.expect("phaser").time_secs, 10.4);
        assert_eq!(stage.phaser.expect("stage phaser").time_secs, 10.4);
        let Some(rustel_audio::SynthSource::Pulse {
            width_lfo: Some(width_lfo),
            ..
        }) = event.synth
        else {
            panic!("no pulse-width LFO")
        };
        assert_eq!(width_lfo.time_secs, 10.4);
        assert_eq!(controls.worklet_begin_secs, 10.4);

        // An entry point with no cycle takes the musical time from the clock.
        let clocked = resolve_voice(&value, 1, 0.25, 10.4, 48_000, 0.5).expect("resolve");
        assert_eq!(clocked.controls.tremolo.expect("tremolo").time_secs, 10.4);
    }

    #[test]
    fn onset_host_lookup_need_classifies_native_bus_and_probe_onsets() {
        assert_eq!(
            onset_host_lookup_need(&serde_json::json!({ "note": "c4" })),
            HostLookupNeed::None
        );
        assert_eq!(
            onset_host_lookup_need(&serde_json::json!({ "s": "supersaw", "note": "c3" })),
            HostLookupNeed::None
        );
        assert_eq!(
            onset_host_lookup_need(&serde_json::json!({ "s": "sawtooth", "bank": null })),
            HostLookupNeed::None
        );
        // `s("bus")` must require the host even alongside `FX`, `ir`, or `bank`.
        assert_eq!(
            onset_host_lookup_need(&serde_json::json!({ "s": "bus", "FX": [{ "lpf": 800 }] })),
            HostLookupNeed::Required
        );
        assert_eq!(
            onset_host_lookup_need(&serde_json::json!({ "s": "bus", "ir": "hall" })),
            HostLookupNeed::Required
        );
        assert_eq!(
            onset_host_lookup_need(&serde_json::json!({ "vst": "synth" })),
            HostLookupNeed::Required
        );
        assert_eq!(
            onset_host_lookup_need(&serde_json::json!({ "vsti": "keys" })),
            HostLookupNeed::Required
        );
        assert_eq!(
            onset_host_lookup_need(&serde_json::json!({ "talkit": "hello" })),
            HostLookupNeed::Required
        );
        assert_eq!(
            onset_host_lookup_need(&serde_json::json!({ "s": "one" })),
            HostLookupNeed::Probe
        );
        assert_eq!(
            onset_host_lookup_need(&serde_json::json!({ "s": "wt_digital" })),
            HostLookupNeed::Probe
        );
        assert_eq!(
            onset_host_lookup_need(&serde_json::json!({ "s": "sine", "bank": "RolandTR909" })),
            HostLookupNeed::Probe
        );
        assert_eq!(
            onset_host_lookup_need(&serde_json::json!({ "s": 1 })),
            HostLookupNeed::Probe
        );
    }
}
