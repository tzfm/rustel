//! Filter, send, dynamics, distortion, plugin, and .FX() stage resolvers.

use super::sources::adsr_values;
use super::*;

/// The largest level a send or the dry path takes. The engine bounds a voice
/// sample where it enters an orbit. A larger level makes a product that
/// leaves the float range, and that silences each voice of the orbit.
const SEND_LEVEL_LIMIT: f32 = 1.0e4;

fn send_level(level: f64, name: &str) -> Result<f32, String> {
    Ok(checked_f32(level, name)?.clamp(-SEND_LEVEL_LIMIT, SEND_LEVEL_LIMIT))
}

/// Per-orbit delay send: active
/// iff `delay > 0 && delaytime > 0 && delayfeedback > 0`, with delaytime
/// defaulting to `delaysync / cps` (delaysync 3/16, feedback 0.5).
pub(super) fn delay_controls(
    object: &serde_json::Map<String, serde_json::Value>,
    cps: f64,
) -> Result<Option<rustel_audio::DelayControls>, String> {
    // The send is gated on `delay > 0`, which is simply false for a
    // non-numeric value (bare `.delay()` nests the previous value as an
    // object) - the voice plays with no send rather than being refused.
    let wet = match object.get("delay") {
        None | Some(serde_json::Value::Null) => return Ok(None),
        Some(serde_json::Value::Number(n)) => match n.as_f64() {
            Some(wet) if wet.is_finite() => wet,
            _ => return Err("delay must be a finite number".to_owned()),
        },
        Some(serde_json::Value::Bool(b)) => {
            if *b {
                1.0
            } else {
                return Ok(None);
            }
        }
        Some(_) => return Ok(None),
    };
    let feedback = optional_f64(object.get("delayfeedback"), "delayfeedback")?.unwrap_or(0.5);
    let sync = optional_f64(object.get("delaysync"), "delaysync")?.unwrap_or(3.0 / 16.0);
    let time = match optional_f64(object.get("delaytime"), "delaytime")? {
        Some(time) => time,
        None => {
            if !(cps.is_finite() && cps > 0.0) {
                return Err(format!("delaysync needs a positive finite cps, got {cps}"));
            }
            sync / cps
        }
    };
    if !(wet > 0.0 && time > 0.0 && feedback > 0.0) {
        return Ok(None);
    }
    Ok(Some(rustel_audio::DelayControls {
        wet: send_level(wet, "delay")?,
        time_secs: checked_f32(time.min(1.0), "delaytime")?,
        feedback: checked_f32(feedback.clamp(0.0, 0.98), "delayfeedback")?,
    }))
}

/// The custom response a score requests before its sample has loaded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImpulseRequest {
    pub orbit: u8,
    pub size_secs: f32,
    pub speed: f32,
    pub begin: f32,
}

impl ImpulseRequest {
    /// Validate the same controls as a scheduled send without looking up
    /// a sample or reporting a fallback during discovery.
    pub fn from_controls(object: &serde_json::Map<String, serde_json::Value>) -> Option<Self> {
        let (_, speed, begin) = impulse_read(object).ok()?;
        let wet = object.get("room").and_then(numeric)?;
        let send = room_send(object, wet, None).ok()?;
        if send.wet <= 0.0 {
            return None;
        }
        Some(Self {
            orbit: orbit_number(object).ok()?,
            size_secs: send.size_secs,
            speed,
            begin: rustel_audio::reverb::IrParams::clamp_begin(begin),
        })
    }
}

fn impulse_read(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<(f64, f32, f32), String> {
    let index = optional_f64(object.get("i"), "i")?.unwrap_or(1.0);
    // Read before the lookup, so a wrong value is the same error
    // while the sound still loads.
    let speed = checked_f32(
        optional_f64(object.get("irspeed"), "irspeed")?.unwrap_or(1.0),
        "irspeed",
    )?;
    let begin = checked_f32(
        optional_f64(object.get("irbegin"), "irbegin")?.unwrap_or(0.0),
        "irbegin",
    )?;
    Ok((index, speed, begin))
}

/// Reverb controls: `room` enables the effect; roomsize, roomfade, roomlp and
/// roomdim default to 2, 0.1, 15000 and 1000. `ir` selects a sample-backed
/// impulse response, with optional `irspeed` and `irbegin` controls.
pub fn reverb_controls(
    object: &serde_json::Map<String, serde_json::Value>,
    samples: &dyn SampleLookup,
) -> Result<Option<rustel_audio::ReverbControls>, String> {
    let Some(room) = optional_f64(object.get("room"), "room")? else {
        return Ok(None);
    };
    if room <= 0.0 {
        return Ok(None);
    }
    // `ir` names a sound whose buffer becomes the convolver's impulse
    // response. A name still loading or unknown falls back to the generated
    // IR with a log - this path never blocks a voice on a fetch.
    let ir = match object.get("ir").and_then(serde_json::Value::as_str) {
        None => None,
        Some(name) => {
            let (index, speed, begin) = impulse_read(object)?;
            match samples.resolve(name, index, 36.0) {
                SampleResolution::Found { id, .. } => Some(rustel_audio::reverb::IrParams {
                    sample: id,
                    speed,
                    begin,
                }),
                other => {
                    let (state, reason) = match other {
                        SampleResolution::Loading => ("loading", "is still loading"),
                        SampleResolution::Failed => ("failed", "failed to load"),
                        SampleResolution::Unknown => ("unknown", "is not a known sound"),
                        SampleResolution::Found { .. } => unreachable!(),
                    };
                    report_repeated_notice(
                        format!("impulse response '{name}' {reason}; the generated reverb plays"),
                        serde_json::json!({ "ir_fallback": { "name": name, "state": state } }),
                    );
                    None
                }
            }
        }
    };
    room_send(object, room, ir).map(Some)
}

fn room_send(
    object: &serde_json::Map<String, serde_json::Value>,
    room: f64,
    ir: Option<rustel_audio::reverb::IrParams>,
) -> Result<rustel_audio::ReverbControls, String> {
    let size = optional_f64(object.get("roomsize"), "roomsize")?.unwrap_or(2.0);
    if !(0.0..=f64::from(rustel_audio::reverb::MAX_REVERB_SECONDS)).contains(&size) {
        return Err(format!(
            "roomsize {size} is outside the native reverb's 0..{} second ceiling",
            rustel_audio::reverb::MAX_REVERB_SECONDS
        ));
    }
    Ok(rustel_audio::ReverbControls {
        ir,
        wet: send_level(room, "room")?,
        size_secs: checked_f32(size, "roomsize")?,
        fade_secs: checked_f32(
            optional_f64(object.get("roomfade"), "roomfade")?.unwrap_or(0.1),
            "roomfade",
        )?,
        lp_start_hz: checked_f32(
            optional_f64(object.get("roomlp"), "roomlp")?.unwrap_or(15_000.0),
            "roomlp",
        )?,
        lp_end_hz: checked_f32(
            optional_f64(object.get("roomdim"), "roomdim")?.unwrap_or(1_000.0),
            "roomdim",
        )?,
    })
}

pub(super) fn duck_controls(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<Option<rustel_audio::DuckControls>, String> {
    let Some(target) = object.get("duckorbit").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    // JS numeric coercion for one list slot: numbers pass through, numeric
    // strings parse (JS object keys are strings), booleans coerce.
    fn coerce(value: &serde_json::Value) -> Option<f64> {
        match value {
            serde_json::Value::Number(n) => n.as_f64(),
            serde_json::Value::String(s) => s.trim().parse::<f64>().ok(),
            serde_json::Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            _ => None,
        }
    }
    // `[x].flat()` - every duck field may be a scalar or the mini `:` list;
    // index i falls back to index 0.
    let orbits = match target {
        serde_json::Value::Array(items) => items.iter().map(coerce).collect(),
        orbit => vec![coerce(orbit)],
    };
    let numbers = |name: &str| -> Result<Vec<Option<f64>>, String> {
        let number = |value: &serde_json::Value| match value {
            serde_json::Value::Null => Ok(None),
            value => coerce(value)
                .map(Some)
                .ok_or_else(|| format!("{name} must be a finite number")),
        };
        match object.get(name) {
            None => Ok(vec![None]),
            Some(serde_json::Value::Array(items)) => items.iter().map(number).collect(),
            Some(value) => Ok(vec![number(value)?]),
        }
    };
    let onsets = numbers("duckonset")?;
    let attacks = numbers("duckattack")?;
    let depths = numbers("duckdepth")?;
    let at = |values: &[Option<f64>], idx: usize, fallback: f64| -> f64 {
        values
            .get(idx)
            .copied()
            .flatten()
            .or_else(|| values.first().copied().flatten())
            .unwrap_or(fallback)
    };
    let mut targets = [None; rustel_audio::MAX_DUCK_TARGETS];
    let mut filled = 0usize;
    for (idx, orbit) in orbits.iter().enumerate() {
        // A target that is not a whole orbit number in 0..16 is reported
        // and skipped. The voice always plays: a refusal here would silence
        // a live line over `.duck(0.1)`.
        let valid = orbit.filter(|o| (0.0..16.0).contains(o) && o.fract() == 0.0);
        let Some(orbit_value) = valid else {
            let shown = orbit
                .map(|o| o.to_string())
                .unwrap_or_else(|| "non-numeric".to_owned());
            let message = format!("duck target orbit {shown} does not exist");
            report_notice(
                message.clone(),
                serde_json::json!({ "duck_skipped": { "message": message } }),
            );
            continue;
        };
        if filled >= targets.len() {
            let message = "more duck targets than the native capacity";
            report_notice(
                message,
                serde_json::json!({ "duck_skipped": { "message": message } }),
            );
            break;
        }
        targets[filled] = Some(rustel_audio::DuckTarget {
            orbit: orbit_value as u8,
            onset_secs: checked_f32(at(&onsets, idx, 0.0), "duckonset")?,
            attack_secs: checked_f32(at(&attacks, idx, 0.1), "duckattack")?,
            depth: checked_f32(at(&depths, idx, 1.0), "duckdepth")?,
        });
        filled += 1;
    }
    if filled == 0 {
        return Ok(None);
    }
    Ok(Some(rustel_audio::DuckControls { targets }))
}

/// The transient shaper's controls, shared by the main chain and by each
/// `.FX()` stage. `transsustain` defaults to 0 when only `transient` is
/// present.
pub(super) fn transient_controls(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<Option<rustel_audio::TransientControls>, String> {
    let Some(attack) = optional_f64(object.get("transient"), "transient")? else {
        return Ok(None);
    };
    Ok(Some(rustel_audio::TransientControls {
        attack: checked_f32(attack, "transient")?,
        sustain: checked_f32(
            optional_f64(object.get("transsustain"), "transsustain")?.unwrap_or(0.0),
            "transsustain",
        )?,
    }))
}

/// Compressor defaults. Shared by the main chain and by each `.FX()` stage,
/// which carries its own compressor node.
pub(super) fn compressor_controls(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<Option<rustel_audio::CompressorControls>, String> {
    let Some(threshold) = optional_f64(object.get("compressor"), "compressor")? else {
        return Ok(None);
    };
    // A DynamicsCompressorNode's settings are AudioParams, and each declares
    // a range that the browser clamps into. The same clamp is required here:
    // a `ratio` of 0 divides by zero in the gain computer and fills the
    // render with NaN. `compressor("-20:0:10:.002:.02")` reads as a ratio of
    // 0, because the second field is the ratio and not the knee. Chromium
    // plays it, because its AudioParam never lets the ratio below 1.
    //
    // Ranges from the DynamicsCompressorNode definition: threshold [-100, 0],
    // knee [0, 40], ratio [1, 20], attack [0, 1], release [0, 1].
    let clamped = |value: f64, low: f64, high: f64| value.clamp(low, high);
    Ok(Some(rustel_audio::CompressorControls {
        threshold_db: checked_f32(clamped(threshold, -100.0, 0.0), "compressor")?,
        ratio: checked_f32(
            clamped(
                optional_f64(object.get("compressorRatio"), "compressorRatio")?.unwrap_or(10.0),
                1.0,
                20.0,
            ),
            "compressorRatio",
        )?,
        knee_db: checked_f32(
            clamped(
                optional_f64(object.get("compressorKnee"), "compressorKnee")?.unwrap_or(10.0),
                0.0,
                40.0,
            ),
            "compressorKnee",
        )?,
        attack_secs: checked_f32(
            clamped(
                optional_f64(object.get("compressorAttack"), "compressorAttack")?.unwrap_or(0.005),
                0.0,
                1.0,
            ),
            "compressorAttack",
        )?,
        release_secs: checked_f32(
            clamped(
                optional_f64(object.get("compressorRelease"), "compressorRelease")?.unwrap_or(0.05),
                0.0,
                1.0,
            ),
            "compressorRelease",
        )?,
    }))
}

pub(super) fn phaser_controls(
    object: &serde_json::Map<String, serde_json::Value>,
    target_time: f64,
) -> Result<Option<rustel_audio::PhaserControls>, String> {
    let Some(rate) = optional_f64(object.get("phaserrate"), "phaserrate")? else {
        return Ok(None);
    };
    let depth = optional_f64(object.get("phaserdepth"), "phaserdepth")?.unwrap_or(0.75);
    if depth <= 0.0 {
        return Ok(None);
    }
    let center = optional_f64(object.get("phasercenter"), "phasercenter")?.unwrap_or(1000.0);
    let sweep = optional_f64(object.get("phasersweep"), "phasersweep")?.unwrap_or(2000.0);
    Ok(Some(rustel_audio::PhaserControls {
        rate_hz: checked_f32(rate, "phaserrate")?,
        depth: checked_f32(depth, "phaserdepth")?,
        center_hz: checked_f32(center, "phasercenter")?,
        sweep_cents: checked_f32(sweep, "phasersweep")?,
        time_secs: checked_f32(target_time, "phaser time")?,
    }))
}

/// Tremolo frequency comes from `tremolosync·cps` when
/// sync is set, else `tremolo`. Skew defaults to 1 (a ramp) unless a shape
/// was given. The start phase comes from the musical time (`cycle / cps`).
pub(super) fn tremolo_controls(
    object: &serde_json::Map<String, serde_json::Value>,
    musical_time: f64,
    cps: f64,
) -> Result<Option<rustel_audio::TremoloControls>, String> {
    let sync = optional_f64(object.get("tremolosync"), "tremolosync")?;
    let frequency = match sync {
        Some(sync) => sync * cps,
        None => match optional_f64(object.get("tremolo"), "tremolo")? {
            Some(rate) => rate,
            None => return Ok(None),
        },
    };
    let depth = optional_f64(object.get("tremolodepth"), "tremolodepth")?.unwrap_or(1.0);
    let shape_value = object.get("tremoloshape");
    let has_shape = !matches!(shape_value, None | Some(serde_json::Value::Null));
    let shape = match shape_value {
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
    let skew = optional_f64(object.get("tremoloskew"), "tremoloskew")?.unwrap_or(if has_shape {
        0.5
    } else {
        1.0
    });
    let phase_offset = optional_f64(object.get("tremolophase"), "tremolophase")?.unwrap_or(0.0);
    Ok(Some(rustel_audio::TremoloControls {
        frequency_hz: checked_f32(frequency, "tremolo")?,
        depth: checked_f32(depth, "tremolodepth")?,
        skew: checked_f32(skew, "tremoloskew")?,
        shape,
        phase_offset: checked_f32(phase_offset, "tremolophase")?,
        time_secs: checked_f32(musical_time, "tremolo time")?,
    }))
}

/// Tells the user why a note plays with no plugin.
fn plugin_skipped(call: &str, reason: &str) {
    let message = format!("{call} skipped: {reason}");
    let record = serde_json::json!({ "vst_skipped": { "message": reason } });
    report_repeated_notice(message, record);
}

/// Tells the user why a note plays with one plugin value less. A host calls
/// this in [`SampleLookup::insert`] for each value of the request it drops.
/// The note keeps its plugin.
pub fn plugin_value_skipped(request: &PluginRequest<'_>, reason: &str) {
    let call = if request.instrument { "vsti" } else { "vst" };
    let message = format!("{call} value skipped: {reason}");
    let record = serde_json::json!({ "vst_skipped": { "message": &message } });
    report_repeated_notice(message, record);
}

/// The effects a note asks for, in chain order. The hap carries a list
/// under `vst`, one plugin object for each `.vst()` call. An effect the
/// host cannot serve leaves its stage empty, and the note goes through the
/// other effects.
pub(super) fn effect_controls(
    object: &serde_json::Map<String, serde_json::Value>,
    samples: &dyn SampleLookup,
) -> [Option<rustel_audio::InsertControls>; rustel_audio::EFFECT_CHAIN] {
    let mut effects = [None; rustel_audio::EFFECT_CHAIN];
    let Some(serde_json::Value::Array(chain)) = object.get("vst") else {
        return effects;
    };
    if chain.len() > effects.len() {
        let most = effects.len();
        plugin_skipped(
            "vst",
            &format!("a note goes through {most} effect plugins at most"),
        );
    }
    for (stage, plugin) in effects.iter_mut().zip(chain) {
        *stage = plugin_controls(plugin, "vst", None, samples);
    }
    effects
}

pub(super) fn canonical_plugin_key(name: &str) -> String {
    name.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// True when `params` sets the value of the instrument that `controller`
/// moves, such as `cc1` or `pitchbend`. The plugin says what each name stands
/// for: its own `modulation` can be another value than the mod wheel.
fn sets_controller(
    plugin: &str,
    params: &[(&str, f64)],
    controller: &str,
    samples: &dyn SampleLookup,
) -> bool {
    let id = |name: &str| samples.insert_param(plugin, true, name).map(|(id, _)| id);
    id(controller).is_some_and(|moved| params.iter().any(|(key, _)| id(key) == Some(moved)))
}

/// The plugin one plugin object of a hap asks for, under `call`: `vst` for
/// an effect, `vsti` for an instrument.
///
/// The object is `{ name, preset, params: { key: value } }`. A request the
/// host cannot serve is not an error: the note plays with no plugin, and
/// the user gets one notice with the reason.
pub(super) fn plugin_controls(
    plugin: &serde_json::Value,
    call: &str,
    hap: Option<&serde_json::Map<String, serde_json::Value>>,
    samples: &dyn SampleLookup,
) -> Option<rustel_audio::InsertControls> {
    let plugin = plugin.as_object()?;
    let skip = |reason: &str| plugin_skipped(call, reason);
    let Some(name) = plugin.get("name").and_then(serde_json::Value::as_str) else {
        skip("the plugin name is not text");
        return None;
    };
    let preset = match plugin.get("preset") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(preset)) => Some(preset.clone()),
        Some(serde_json::Value::Number(preset)) => Some(preset.to_string()),
        Some(_) => {
            skip("the preset name is not text");
            return None;
        }
    };
    let mut params = match plugin_params(plugin) {
        Ok(params) => params,
        Err(reason) => {
            skip(&reason);
            return None;
        }
    };
    let cc_key: String;
    if call == "vsti"
        && let Some(hap) = hap
    {
        if let Some(bend) = hap
            .get("midibend")
            .and_then(serde_json::Value::as_f64)
            .filter(|v| v.is_finite())
            && !sets_controller(name, &params, "pitchbend", samples)
        {
            params.push(("pitchbend", (bend.clamp(-1.0, 1.0) + 1.0) * 0.5));
        }
        if let Some(touch) = hap
            .get("miditouch")
            .and_then(serde_json::Value::as_f64)
            .filter(|v| v.is_finite())
            && !sets_controller(name, &params, "aftertouch", samples)
        {
            params.push(("aftertouch", touch.clamp(0.0, 1.0)));
        }
        if let (Some(ccn), Some(ccv)) = (
            hap.get("ccn").and_then(serde_json::Value::as_f64),
            hap.get("ccv").and_then(serde_json::Value::as_f64),
        ) && ccn.is_finite()
            && ccn.fract() == 0.0
            && (0.0..=127.0).contains(&ccn)
            && ccv.is_finite()
        {
            cc_key = format!("cc{}", ccn as u8);
            if !sets_controller(name, &params, &cc_key, samples) {
                params.push((&cc_key, ccv.clamp(0.0, 1.0)));
            }
        }
    }
    let request = PluginRequest {
        instrument: call == "vsti",
        name,
        preset: preset.as_deref(),
        params: &params,
    };
    match samples.insert(&request) {
        Ok(controls) => controls,
        Err(reason) => {
            skip(&reason);
            None
        }
    }
}

/// The parameter values of one plugin object of a hap, as its `params`
/// map writes them: each key with its number. A null value is left out.
/// `Err` gives the reason of a value that is not a finite number: the note
/// then plays with no plugin.
pub fn plugin_params(
    plugin: &serde_json::Map<String, serde_json::Value>,
) -> Result<Vec<(&str, f64)>, String> {
    let mut params = Vec::new();
    if let Some(serde_json::Value::Object(values)) = plugin.get("params") {
        for (key, value) in values {
            if let Some(value) = optional_f64(Some(value), key)? {
                params.push((key.as_str(), value));
            }
        }
    }
    Ok(params)
}

/// The vowel formant table, including the unicode aliases.
pub(super) fn vowel_controls(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<Option<rustel_audio::VowelControls>, String> {
    let letter = match object.get("vowel") {
        None | Some(serde_json::Value::Null) => return Ok(None),
        Some(serde_json::Value::String(letter)) => letter,
        Some(other) => return Err(format!("vowel: unknown vowel {other}")),
    };
    let (freqs, gains, qs): ([f32; 5], [f32; 5], [f32; 5]) = match letter.as_str() {
        "a" => (
            [660., 1120., 2750., 3000., 3350.],
            [1., 0.5012, 0.0708, 0.0631, 0.0126],
            [80., 90., 120., 130., 140.],
        ),
        "e" => (
            [440., 1800., 2700., 3000., 3300.],
            [1., 0.1995, 0.1259, 0.1, 0.1],
            [70., 80., 100., 120., 120.],
        ),
        "i" => (
            [270., 1850., 2900., 3350., 3590.],
            [1., 0.0631, 0.0631, 0.0158, 0.0158],
            [40., 90., 100., 120., 120.],
        ),
        "o" => (
            [430., 820., 2700., 3000., 3300.],
            [1., 0.3162, 0.0501, 0.0794, 0.01995],
            [40., 80., 100., 120., 120.],
        ),
        "u" => (
            [370., 630., 2750., 3000., 3400.],
            [1., 0.1, 0.0708, 0.0316, 0.01995],
            [40., 60., 100., 120., 120.],
        ),
        "ae" | "æ" => (
            [650., 1515., 2400., 3000., 3350.],
            [1., 0.5, 0.1008, 0.0631, 0.0126],
            [80., 90., 120., 130., 140.],
        ),
        "aa" | "ɑ" | "å" => (
            [560., 900., 2570., 3000., 3300.],
            [1., 0.5, 0.0708, 0.0631, 0.0126],
            [80., 90., 120., 130., 140.],
        ),
        "oe" | "ø" | "ö" => (
            [500., 1430., 2300., 3000., 3300.],
            [1., 0.2, 0.0708, 0.0316, 0.01995],
            [40., 60., 100., 120., 120.],
        ),
        "ue" | "ü" => (
            [250., 1750., 2150., 3200., 3300.],
            [1., 0.1, 0.0708, 0.0316, 0.01995],
            [40., 60., 100., 120., 120.],
        ),
        "y" | "ı" => (
            [400., 1460., 2400., 3000., 3300.],
            [1., 0.2, 0.0708, 0.0316, 0.02995],
            [40., 60., 100., 120., 120.],
        ),
        "uh" => (
            [600., 1250., 2100., 3100., 3500.],
            [1., 0.3, 0.0608, 0.0316, 0.01995],
            [40., 70., 100., 120., 130.],
        ),
        "un" => (
            [500., 1240., 2280., 3000., 3500.],
            [1., 0.1, 0.1708, 0.0216, 0.02995],
            [40., 60., 100., 120., 120.],
        ),
        "en" => (
            [600., 1480., 2450., 3200., 3300.],
            [1., 0.15, 0.0708, 0.0316, 0.02995],
            [40., 60., 100., 120., 120.],
        ),
        "an" => (
            [700., 1050., 2500., 3000., 3300.],
            [1., 0.1, 0.0708, 0.0316, 0.02995],
            [40., 60., 100., 120., 120.],
        ),
        "on" => (
            [500., 1080., 2350., 3000., 3300.],
            [1., 0.1, 0.0708, 0.0316, 0.02995],
            [40., 60., 100., 120., 120.],
        ),
        // VowelNode throws for unknown letters and the voice never plays.
        other => return Err(format!("vowel: unknown vowel {other}")),
    };
    Ok(Some(rustel_audio::VowelControls { freqs, gains, qs }))
}

/// Pitch envelope: active when any of the penv family is set;
/// cents = penv·100, min = −cents·panchor, max = cents − cents·panchor,
/// ADSR defaults [0.2, 0.001, 1, 0.001], pcurve 0 linear / 1 exponential.
pub(super) fn pitch_env_controls(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<Option<rustel_audio::PitchEnvControls>, String> {
    let keys = ["pattack", "pdecay", "psustain", "prelease", "penv"];
    if !keys
        .iter()
        .any(|key| object.get(*key).is_some_and(|value| !value.is_null()))
    {
        return Ok(None);
    }
    let penv = optional_f64(object.get("penv"), "penv")?.unwrap_or(1.0);
    // ADSR defaults [0.2, 0.001, 1, 0.001]. The conditional sustain rule
    // matters: a decay with no sustain puts sustain at the 0.001 floor.
    // Through `panchor ?? psustain`, that anchors the sweep at the base
    // pitch and sends the attack up by the full penv.
    let (attack, decay, sustain, release) = adsr_values(
        [
            optional_f64(object.get("pattack"), "pattack")?,
            optional_f64(object.get("pdecay"), "pdecay")?,
            optional_f64(object.get("psustain"), "psustain")?,
            optional_f64(object.get("prelease"), "prelease")?,
        ],
        (0.2, 0.001, 1.0, 0.001),
    );
    let panchor = optional_f64(object.get("panchor"), "panchor")?.unwrap_or(sustain);
    let cents = penv * 100.0;
    let exponential = optional_f64(object.get("pcurve"), "pcurve")?.unwrap_or(0.0) == 1.0;
    Ok(Some(rustel_audio::PitchEnvControls {
        adsr: rustel_audio::FilterEnvelope {
            attack_secs: checked_f32(attack, "pattack")?,
            decay_secs: checked_f32(decay, "pdecay")?,
            sustain: checked_f64(sustain, "psustain")?,
            release_secs: checked_f32(release, "prelease")?,
            min_hz: checked_f64(0.0 - cents * panchor, "penv min")?,
            max_hz: checked_f64(cents - cents * panchor, "penv max")?,
        },
        exponential,
    }))
}

/// `.limit("-1:punchy")`: a brickwall limiter in line on this voice.
///
/// The threshold comes first, in dBFS. The character is optional and has a
/// name, as `distorttype` does. This is a creative effect, not output
/// protection: it limits one voice, and ten voices that are each under the
/// ceiling can still sum over it.
pub(super) fn limit_controls(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<Option<rustel_audio::LimiterSettings>, String> {
    let Some(threshold_db) = optional_f64(object.get("limit"), "limit")? else {
        return Ok(None);
    };
    // A ceiling above full scale would hold nothing back.
    if threshold_db > 0.0 {
        return Err(format!(
            "limit {threshold_db} is above the 0 dBFS ceiling: a limit is at or below 0"
        ));
    }
    let character = match object.get("limitchar") {
        None | Some(serde_json::Value::Null) => rustel_audio::LimiterCharacter::default(),
        Some(serde_json::Value::String(name)) => rustel_audio::LimiterCharacter::parse(name)
            .ok_or_else(|| {
                let names = rustel_audio::LimiterCharacter::ALL
                    .iter()
                    .map(|character| character.key())
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("limitchar must be one of: {names}")
            })?,
        Some(serde_json::Value::Number(index)) => {
            let index = index
                .as_f64()
                .filter(|index| index.is_finite())
                .ok_or("limitchar must be a finite number or a name")?;
            let ladder = rustel_audio::LimiterCharacter::ALL;
            ladder[(index as i64).rem_euclid(ladder.len() as i64) as usize]
        }
        _ => return Err("limitchar must be a number or a character name".into()),
    };
    Ok(Some(rustel_audio::LimiterSettings {
        threshold_db: checked_f32(threshold_db, "limit")?,
        character,
    }))
}

pub(super) fn distort_controls(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<Option<rustel_audio::DistortControls>, String> {
    // The `diode` control is the diode waveshaper under its own name: a
    // scalar is the amount, a `[:volume]` pair adds the postgain. The native
    // graph carries ONE distortion slot, so a hap that sets both folds: an
    // explicit `distort` keeps the amount and `diode`'s fills in only when
    // it is absent, `diode`'s volume fills in where `distortvol` is silent,
    // and `diode` picks the algorithm when `distorttype` does not name one.
    // The presets set only `diode`, which is the case that has to be exact.
    let diode = optional_value(object.get("diode"))
        .map(diode_controls)
        .transpose()?;
    let Some(amount) = optional_f64(object.get("distort"), "distort")?
        .or(diode.as_ref().map(|diode| f64::from(diode.amount)))
    else {
        return Ok(None);
    };
    let postgain = optional_f64(object.get("distortvol"), "distortvol")?
        .or_else(|| diode.as_ref().map(|diode| f64::from(diode.postgain)))
        .unwrap_or(1.0)
        .clamp(0.001, 1.0);
    let algorithm = match object.get("distorttype") {
        None | Some(serde_json::Value::Null) if diode.is_some() => diode_algorithm(),
        None | Some(serde_json::Value::Null) => 0,
        Some(serde_json::Value::Number(index)) => {
            let index = index
                .as_f64()
                .filter(|index| index.is_finite())
                .ok_or("distorttype must be a finite number or a name")?;
            (index as i64).rem_euclid(rustel_audio::DISTORTION_ALGORITHMS.len() as i64) as u8
        }
        Some(serde_json::Value::String(name)) => rustel_audio::DISTORTION_ALGORITHMS
            .iter()
            .position(|candidate| candidate == name)
            .unwrap_or(0) as u8,
        _ => return Err("distorttype must be a number or an algorithm name".into()),
    };
    Ok(Some(rustel_audio::DistortControls {
        amount: checked_f32(amount, "distort")?,
        postgain: checked_f32(postgain, "distortvol")?,
        algorithm,
    }))
}

/// The place of the diode waveshaper in the algorithm table.
pub(super) fn diode_algorithm() -> u8 {
    rustel_audio::DISTORTION_ALGORITHMS
        .iter()
        .position(|name| *name == "diode")
        .expect("the diode algorithm is in the table") as u8
}

/// A control value that may legitimately be a non-number: `diode`'s volume
/// rides beside the amount, so a List must survive `optional_f64`'s refusal.
/// `null` reads as absent, the same call `optional_f64` makes.
pub(super) fn optional_value(value: Option<&serde_json::Value>) -> Option<serde_json::Value> {
    match value {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(value.clone()),
    }
}

/// The `diode` control's two numbers: a scalar amount, or an
/// `amount:volume` pair - `diode("2.5:.6")` and `diode([2.5,.6])` are the
/// same shaping at the same output level. A scalar alone leaves the
/// distortion's own output level untouched.
pub(super) fn diode_controls(
    value: serde_json::Value,
) -> Result<rustel_audio::DistortControls, String> {
    let refuse = || "diode must be a finite number or an `amount:volume` pair of them".to_owned();
    let numbers = match &value {
        serde_json::Value::Array(values) => values
            .iter()
            .map(|value| {
                value
                    .as_f64()
                    .filter(|value| value.is_finite())
                    .ok_or_else(refuse)
            })
            .collect::<Result<Vec<f64>, String>>()?,
        serde_json::Value::String(text) => text
            .split(':')
            .map(|piece| {
                piece
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|value| value.is_finite())
                    .ok_or_else(refuse)
            })
            .collect::<Result<Vec<f64>, String>>()?,
        value => vec![
            value
                .as_f64()
                .filter(|value| value.is_finite())
                .ok_or_else(refuse)?,
        ],
    };
    let (amount, volume) = match numbers.as_slice() {
        [amount] => (*amount, 1.0),
        [amount, volume] => (*amount, *volume),
        _ => return Err("diode takes an amount and an optional `:volume`".into()),
    };
    Ok(rustel_audio::DistortControls {
        amount: checked_f32(amount, "diode")?,
        postgain: checked_f32(volume.clamp(0.001, 1.0), "diode volume")?,
        algorithm: rustel_audio::DISTORTION_ALGORITHMS
            .iter()
            .position(|name| *name == "diode")
            .expect("the diode algorithm is in the table") as u8,
    })
}

/// Keep the lane across equal events. A change in pattern controls such as
/// gain starts a fresh voice. The renderer compares the program itself.
pub(super) fn kabel_continuation(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Option<std::num::NonZeroU64> {
    use std::hash::{Hash, Hasher};
    let lane = object.get("_kabelContinuous")?.as_f64()?;
    if !(1.0..=f64::from(u32::MAX)).contains(&lane)
        || lane.fract() != 0.0
        || !object.contains_key("workletGraph")
    {
        return None;
    }
    let mut key = rustel_core::WordHasher::default();
    for (name, value) in object {
        if name != "workletGraph" {
            (name, value).hash(&mut key);
        }
    }
    std::num::NonZeroU64::new(key.finish())
}

pub(super) fn kabel_controls(
    object: &serde_json::Map<String, serde_json::Value>,
    start_secs: f64,
    gate_end_secs: f64,
    end_secs: f64,
) -> Result<Option<rustel_audio::KabelControls>, String> {
    let Some(graph) = object.get("workletGraph") else {
        if object.contains_key("workletSrc") {
            return Err("KabelSalat worklet source was not compiled by the score runtime".into());
        }
        return Ok(None);
    };
    let graph = graph
        .as_str()
        .ok_or("workletGraph must be a serialized KabelSalat graph")?;
    let program = rustel_audio::rustel_kabel::Program::from_json(graph)?;
    if !start_secs.is_finite() || !gate_end_secs.is_finite() || !end_secs.is_finite() {
        return Err("KabelSalat worklet timing must be finite".into());
    }
    Ok(Some(rustel_audio::KabelControls {
        program: std::sync::Arc::new(program),
        start_secs,
        gate_end_secs,
        end_secs,
    }))
}

/// One `.FX(...)` stage - a complete per-voice effects chain per entry of
/// `FX`. A stage that names no `ftype` takes `voice_ftype`.
fn fx_stage_controls(
    object: &serde_json::Map<String, serde_json::Value>,
    voice_ftype: Option<&serde_json::Value>,
    target_time: f64,
    musical_time: f64,
    cps: f64,
    samples: &dyn SampleLookup,
) -> Result<rustel_audio::FxStage, String> {
    // A stage builds every effect in the chain. Two controls are ignored by
    // design: `orbit` and `duckorbit` do nothing inside a stage. Measured:
    // `.FX(orbit(2))` against no FX has correlation 1.000000 at an RMS
    // ratio of 0.8, which is this stage's default gain. The stage exists
    // and the control does nothing.
    //
    // `gain *= velocity`. The default gain is 0.8, not 1, so a stage that
    // names no gain still attenuates. Three such stages attenuate by 0.8^3,
    // which is audible.
    let gain = gain_control(object.get("gain")).unwrap_or(DEFAULT_GAIN)
        * optional_f64(object.get("velocity"), "velocity")?.unwrap_or(1.0);
    Ok(rustel_audio::FxStage {
        kabel: kabel_controls(object, target_time, target_time, target_time)?,
        gain: checked_f32(gain, "gain")?,
        filters: filter_controls(object, voice_ftype)?,
        stretch: optional_f64(object.get("stretch"), "stretch")?
            .map(|v| checked_f32(v, "stretch"))
            .transpose()?,
        transient: transient_controls(object)?,
        vowel: vowel_controls(object)?,
        tremolo: tremolo_controls(object, musical_time, cps)?,
        compressor: compressor_controls(object)?,
        // StereoPanner axis, the same conversion the main chain makes.
        pan_x: optional_f64(object.get("pan"), "pan")?
            .map(|pan| checked_f32(2.0 * pan - 1.0, "pan"))
            .transpose()?,
        phaser: phaser_controls(object, target_time)?,
        delay: delay_controls(object, cps)?,
        room: reverb_controls(object, samples)?,
        dry: optional_f64(object.get("dry"), "dry")?
            .map(|d| send_level(d, "dry"))
            .transpose()?
            .unwrap_or(1.0),
        coarse: optional_f64(object.get("coarse"), "coarse")?
            .map(|c| checked_f32(c, "coarse"))
            .transpose()?,
        crush: optional_f64(object.get("crush"), "crush")?
            .map(|c| checked_f32(c, "crush"))
            .transpose()?,
        shape: match optional_f64(object.get("shape"), "shape")? {
            None => None,
            Some(shape) => Some(rustel_audio::ShapeControls {
                shape: checked_f32(shape, "shape")?,
                postgain: checked_f32(
                    optional_f64(object.get("shapevol"), "shapevol")?.unwrap_or(1.0),
                    "shapevol",
                )?,
            }),
        },
        distort: distort_controls(object)?,
    })
}

/// The `FX` array a pattern built with `.FX(...)`, resolved in order. The
/// hap's own params are NOT here: they are the main chain, applied last.
pub(super) fn fx_stages(
    object: &serde_json::Map<String, serde_json::Value>,
    target_time: f64,
    musical_time: f64,
    cps: f64,
    samples: &dyn SampleLookup,
) -> Result<[Option<rustel_audio::FxStage>; rustel_audio::MAX_FX_STAGES], String> {
    let mut stages = [const { None }; rustel_audio::MAX_FX_STAGES];
    let Some(serde_json::Value::Array(entries)) = object.get("FX") else {
        return Ok(stages);
    };
    let report = |message: String| {
        let record = serde_json::json!({ "fx_stage_skipped": { "message": message } });
        report_notice(message, record);
    };
    for (index, entry) in entries.iter().enumerate() {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        if index >= rustel_audio::MAX_FX_STAGES {
            report(format!(
                "FX stage {index} is past the native per-voice capacity of {}",
                rustel_audio::MAX_FX_STAGES
            ));
            continue;
        }
        for name in ["limit", "vst", "vsti"] {
            if entry.get(name).is_some_and(|value| !value.is_null()) {
                report(format!(
                    "{name} does nothing in an .FX() stage; set it on the note"
                ));
            }
        }
        stages[index] = Some(fx_stage_controls(
            entry,
            object.get("ftype"),
            target_time,
            musical_time,
            cps,
            samples,
        )?);
    }
    Ok(stages)
}

/// The new values a `groupmod` event gives the sounding voices of its
/// group. A control that cannot change on a sounding voice is reported, and
/// the next note takes it.
pub(super) fn group_update(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<rustel_audio::GroupUpdate, String> {
    let number = |name: &str| {
        optional_f64(object.get(name), name)?
            .map(|value| checked_f32(value, name))
            .transpose()
    };
    // `groupmod` puts the controls of its modulator before `dough`. The ones
    // after it are for the whole chain, and the note has them already.
    for name in object.keys().take_while(|name| *name != "dough") {
        if !name.starts_with("__")
            && !matches!(
                name.as_str(),
                "group" | "gain" | "cutoff" | "resonance" | "fmi"
            )
        {
            let message = format!(
                "groupmod changes gain, lpf, lpq and fm on a playing note; {name} waits for the next note"
            );
            let record = serde_json::json!({ "groupmod_control": { "message": message } });
            report_notice(message, record);
        }
    }
    Ok(rustel_audio::GroupUpdate {
        gain: gain_control(object.get("gain"))
            .map(|gain| checked_f32(gain, "gain"))
            .transpose()?,
        cutoff_hz: number("cutoff")?,
        resonance: number("resonance")?,
        fm_index: number("fmi")?,
    })
}

/// The filter sections `object` names. An `object` that names no `ftype`
/// takes `inherited_ftype`, which is the voice's own for an `.FX()` stage.
pub(super) fn filter_controls(
    object: &serde_json::Map<String, serde_json::Value>,
    inherited_ftype: Option<&serde_json::Value>,
) -> Result<rustel_audio::FilterControls, String> {
    let lowpass = static_filter(object, "cutoff", "resonance")?;
    let highpass = static_filter(object, "hcutoff", "hresonance")?;
    let bandpass = static_filter(object, "bandf", "bandq")?;
    let model = match object.get("ftype").or(inherited_ftype) {
        None => Some(rustel_audio::FilterStages::One),
        Some(serde_json::Value::String(model)) if model == "12db" => {
            Some(rustel_audio::FilterStages::One)
        }
        Some(serde_json::Value::String(model)) if model == "24db" => {
            Some(rustel_audio::FilterStages::Two)
        }
        Some(serde_json::Value::String(model)) if model == "ladder" => {
            Some(rustel_audio::FilterStages::Ladder)
        }
        // A numeric ftype wraps through 0 (12db), 1 (ladder) and 2 (24db).
        Some(serde_json::Value::Number(model)) => {
            model
                .as_f64()
                .and_then(|model| match model.floor().rem_euclid(3.0) {
                    0.0 => Some(rustel_audio::FilterStages::One),
                    1.0 => Some(rustel_audio::FilterStages::Ladder),
                    2.0 => Some(rustel_audio::FilterStages::Two),
                    _ => None,
                })
        }
        _ => None,
    };
    if (lowpass.is_some() || highpass.is_some() || bandpass.is_some()) && model.is_none() {
        return Err("unrecognized ftype filter model".to_owned());
    }
    Ok(rustel_audio::FilterControls {
        lowpass_envelope: filter_envelope(
            object,
            lowpass,
            ["lpattack", "lpdecay", "lpsustain", "lprelease"],
            "lpenv",
        )?,
        highpass_envelope: filter_envelope(
            object,
            highpass,
            ["hpattack", "hpdecay", "hpsustain", "hprelease"],
            "hpenv",
        )?,
        bandpass_envelope: filter_envelope(
            object,
            bandpass,
            ["bpattack", "bpdecay", "bpsustain", "bprelease"],
            "bpenv",
        )?,
        lowpass,
        highpass,
        bandpass,
        stages: model.unwrap_or_default(),
        drive: checked_f32(
            optional_f64(object.get("drive"), "drive")?.unwrap_or(0.69),
            "drive",
        )?,
    })
}

fn filter_envelope(
    object: &serde_json::Map<String, serde_json::Value>,
    filter: Option<rustel_audio::StaticBiquad>,
    adsr_names: [&str; 4],
    env_name: &str,
) -> Result<Option<rustel_audio::FilterEnvelope>, String> {
    let Some(filter) = filter else {
        return Ok(None);
    };
    let attack = optional_f64(object.get(adsr_names[0]), adsr_names[0])?;
    let decay = optional_f64(object.get(adsr_names[1]), adsr_names[1])?;
    let sustain = optional_f64(object.get(adsr_names[2]), adsr_names[2])?;
    let release = optional_f64(object.get(adsr_names[3]), adsr_names[3])?;
    let env = optional_f64(object.get(env_name), env_name)?;
    if attack.is_none()
        && decay.is_none()
        && sustain.is_none()
        && release.is_none()
        && env.is_none()
    {
        return Ok(None);
    }

    let (attack, decay, sustain, release) =
        if attack.is_none() && decay.is_none() && sustain.is_none() && release.is_none() {
            (0.005, 0.14, 0.0, 0.1)
        } else {
            let resolved_sustain = sustain.unwrap_or(
                if (attack.is_some() && decay.is_none()) || (attack.is_none() && decay.is_none()) {
                    1.0
                } else {
                    0.001
                },
            );
            (
                attack.unwrap_or(0.0).max(0.001),
                decay.unwrap_or(0.0).max(0.001),
                // A level under 0 would sweep the cutoff past 0 Hz.
                resolved_sustain.clamp(0.0, 1.0),
                release.unwrap_or(0.0).max(0.01),
            )
        };
    let env = env.unwrap_or(1.0);
    let anchor = optional_f64(object.get("fanchor"), "fanchor")?.unwrap_or(0.0);
    let env_abs = env.abs();
    let offset = env_abs * anchor;
    let frequency = f64::from(filter.frequency_hz);
    let mut min = (2.0f64.powf(-offset) * frequency).clamp(0.0, 20_000.0);
    let mut max = (2.0f64.powf(env_abs - offset) * frequency).clamp(0.0, 20_000.0);
    if env < 0.0 {
        std::mem::swap(&mut min, &mut max);
    }
    Ok(Some(rustel_audio::FilterEnvelope {
        attack_secs: checked_f32(attack, adsr_names[0])?,
        decay_secs: checked_f32(decay, adsr_names[1])?,
        sustain: checked_f64(sustain, adsr_names[2])?,
        release_secs: checked_f32(release, adsr_names[3])?,
        min_hz: checked_f64(min, env_name)?,
        max_hz: checked_f64(max, env_name)?,
    }))
}

fn static_filter(
    object: &serde_json::Map<String, serde_json::Value>,
    frequency_name: &str,
    q_name: &str,
) -> Result<Option<rustel_audio::StaticBiquad>, String> {
    let Some(frequency) = optional_f64(object.get(frequency_name), frequency_name)? else {
        return Ok(None);
    };
    let q = optional_f64(object.get(q_name), q_name)?.unwrap_or(1.0);
    Ok(Some(rustel_audio::StaticBiquad {
        frequency_hz: checked_f32(frequency, frequency_name)?,
        q: checked_f32(q, q_name)?,
    }))
}

#[cfg(test)]
mod compressor_range_tests {
    /// Each compressor setting clamps into its AudioParam range. A ratio of
    /// 0 would divide by zero in the gain computer and render NaN.
    #[test]
    fn compressor_settings_clamp_into_their_audioparam_ranges() {
        let of = |json: serde_json::Value| {
            super::compressor_controls(json.as_object().expect("object"))
                .expect("resolves")
                .expect("present")
        };

        // ratio [1, 20] - the one that produced the NaN.
        let zero = of(serde_json::json!({ "compressor": -20.0, "compressorRatio": 0.0 }));
        assert_eq!(zero.ratio, 1.0, "a ratio of 0 divides by itself downstream");
        assert_eq!(
            of(serde_json::json!({ "compressor": -20.0, "compressorRatio": 100.0 })).ratio,
            20.0
        );
        assert_eq!(
            of(serde_json::json!({ "compressor": -20.0, "compressorRatio": -5.0 })).ratio,
            1.0
        );

        // threshold [-100, 0], knee [0, 40], attack and release [0, 1].
        assert_eq!(
            of(serde_json::json!({ "compressor": 20.0 })).threshold_db,
            0.0
        );
        assert_eq!(
            of(serde_json::json!({ "compressor": -200.0 })).threshold_db,
            -100.0
        );
        assert_eq!(
            of(serde_json::json!({ "compressor": -20.0, "compressorKnee": 100.0 })).knee_db,
            40.0
        );
        assert_eq!(
            of(serde_json::json!({ "compressor": -20.0, "compressorKnee": -10.0 })).knee_db,
            0.0
        );
        assert_eq!(
            of(serde_json::json!({ "compressor": -20.0, "compressorAttack": 5.0 })).attack_secs,
            1.0
        );
        assert_eq!(
            of(serde_json::json!({ "compressor": -20.0, "compressorRelease": -1.0 })).release_secs,
            0.0
        );

        // In-range settings pass through untouched.
        let plain = of(serde_json::json!({
            "compressor": -20.0, "compressorRatio": 10.0, "compressorKnee": 10.0,
            "compressorAttack": 0.002, "compressorRelease": 0.02
        }));
        assert_eq!(plain.threshold_db, -20.0);
        assert_eq!(plain.ratio, 10.0);
        assert_eq!(plain.knee_db, 10.0);
    }
}

#[cfg(test)]
mod filter_envelope_tests {
    /// A negative sustain would sweep the cutoff below 0 Hz, which leaves
    /// the highpass on a full-scale DC rail.
    #[test]
    fn filter_envelope_sustain_stays_between_0_and_1() {
        let sustain = |value: f64| {
            let controls = serde_json::json!({ "hpf": 500.0, "hpsustain": value });
            let filter = super::static_filter(controls.as_object().expect("object"), "hpf", "hpq")
                .expect("filter");
            super::filter_envelope(
                controls.as_object().expect("object"),
                filter,
                ["hpattack", "hpdecay", "hpsustain", "hprelease"],
                "hpenv",
            )
            .expect("resolves")
            .expect("present")
            .sustain
        };
        assert_eq!(sustain(-1.0), 0.0);
        assert_eq!(sustain(0.5), 0.5);
        assert_eq!(sustain(2.0), 1.0);
    }
}
