//! Plugin copy demand (`Want`), host loading/ensuring, and latency queries.

use super::*;

/// One plugin copy the notes of a score need: the slot of the copy, and the
/// plugin and the preset by name.
pub(crate) struct Want {
    pub(super) instrument: bool,
    pub(super) slot: InsertSlot,
    pub(super) name: String,
    pub(super) preset: Option<String>,
    /// False for a copy of a lane that does not play now: a muted lane, or
    /// a lane a solo drops. The copy loads for the end of the mute or of
    /// the solo, and nothing waits for it.
    pub(super) sounds: bool,
}

impl Want {
    /// The name of the plugin, as the score writes it.
    #[cfg(feature = "device-audio")]
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// True for a copy of a lane that plays now.
    pub(crate) fn sounds(&self) -> bool {
        self.sounds
    }
}

/// The plugin copies the notes of the score in play of a session need: see
/// [`wants_of`]. `haps` are notes that play, and `shadow` are notes of the
/// lanes that do not play. The notes take their chains in one assignment,
/// as in [`assign`]. A note with no room gives no copy, and no line. The
/// host hears the copies the chains want, before the caller asks for them:
/// see [`keep_now`]. Only a session with plugins on a live output asks.
pub(crate) fn wants(
    chains: &Mutex<Chains>,
    lanes: &LaneTable,
    csound: &crate::csound::State,
    haps: &[crate::HapJson],
    shadow: &[crate::HapJson],
) -> Vec<Want> {
    let batch = Batch::of(notes(haps, shadow), Some(lanes.playing()));
    if batch.owners.is_empty() {
        return Vec::new();
    }
    let room = batch.room(csound.orbit_chains());
    let mut chains = locked(chains);
    let now = chains.clock;
    chains.room = room;
    let assignment = chains
        .playing
        .assign(&batch.owners, room, now, ChainRegistry::in_grace);
    keep_now(&mut chains, assignment.ended);
    drop(chains);
    wants_of(haps, shadow, &batch.chains(&assignment.seats))
}

/// The notes of `haps`, then the notes of `shadow`, each with true for a
/// note of `haps`.
pub(super) fn notes<'a>(
    haps: &'a [crate::HapJson],
    shadow: &'a [crate::HapJson],
) -> impl Iterator<Item = (&'a crate::ValueJson, bool)> {
    let haps = haps.iter().map(|hap| (&hap.value, true));
    haps.chain(shadow.iter().map(|hap| (&hap.value, false)))
}

/// The plugin copies the notes of the haps need, each one time, in the
/// order of the notes. The copies of `shadow`, the notes of the lanes that
/// do not play, come after the others. `chains` has the chain of each note
/// of `haps`, then of `shadow`. A note with no chain needs no copy. An
/// effect call needs the copy of its stage, and a call with no stage needs
/// none: see [`seat`].
pub(super) fn wants_of(
    haps: &[crate::HapJson],
    shadow: &[crate::HapJson],
    chains: &[NoteChain],
) -> Vec<Want> {
    let mut wants: Vec<Want> = Vec::new();
    for ((value, sounds), chain) in notes(haps, shadow).zip(chains) {
        let (crate::ValueJson::Raw(value), NoteChain::Seat(seat)) = (value, chain) else {
            continue;
        };
        let Some(object) = value.as_object() else {
            continue;
        };
        let instrument = instrument_call(value).map(|plugin| {
            let slot = rustel_audio::instrument_slot(seat.chain);
            (true, slot, plugin)
        });
        // The effects are a list, in chain order.
        let effects = object.get("vst").and_then(serde_json::Value::as_array);
        let effects = effects.into_iter().flatten().zip(seat.stages);
        let effects = effects
            .filter(|(_, stage)| *stage != rustel_audio::NO_STAGE)
            .map(|(plugin, stage)| {
                let slot = rustel_audio::effect_slot(seat.chain, usize::from(stage));
                (false, slot, plugin)
            });
        for (instrument, slot, plugin) in effects.chain(instrument) {
            let Some(name) = plugin.get("name").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let preset = preset_name(plugin);
            let known = wants
                .iter()
                .any(|want| (want.slot, want.name.as_str(), &want.preset) == (slot, name, &preset));
            if !known {
                wants.push(Want {
                    instrument,
                    slot,
                    name: name.to_owned(),
                    preset,
                    sounds,
                });
            }
        }
    }
    wants
}

/// Starts the load of each plugin in `names` that is not loaded, with no
/// wait, and takes the name out of `names`. The names are the plugin names
/// of the plugin calls an evaluation ran: see
/// [`rustel_jsruntime::ScoreEffects::plugins`]. A name the host cannot
/// serve does nothing here: the note reports the reason. While the host
/// reads the plugin folders, the plugin list is not complete: see
/// [`scanning`]. A name the host does not know then stays in `names`, and
/// a later call starts its load.
pub(crate) fn load(names: &mut Vec<String>) {
    let host = host();
    names.retain(|name| {
        // The read comes first: a read that ends before the answer keeps
        // the name for one more call and loses no load.
        let scanning = host.scanning();
        matches!(host.resolve(name, false), Resolved::Pending) && scanning
    });
}

/// Makes the host build each copy in `wants` that is not ready, with no
/// wait, at the sample rate of the output. The builds run in the order of
/// the list, so a caller gives the copies of the lanes that sound first.
/// Gives the copies of lanes that play and that are not ready: a plugin in
/// its load, a copy in its build, or a copy an engine gave back on its way
/// home, which needs no build. Gives also the line of each copy the
/// host cannot make, with its reason, as the note of the copy or the host
/// says it. A copy in a new try gives neither: see [`Host::retry`]. A copy
/// with a build in the line gets no second build, so a caller looks as
/// often as it needs.
pub(crate) fn ensure(wants: &[Want], sample_rate: u32) -> (Vec<&Want>, Vec<String>) {
    let (mut pending, mut lines) = (Vec::new(), Vec::new());
    for want in wants {
        let Want {
            instrument,
            slot,
            name,
            preset,
            sounds,
        } = want;
        let (host, preset) = (host(), preset.as_deref());
        match host.prepared(name, preset, *instrument, sample_rate, *slot) {
            rustel_vst3::Prepared::Ready(_) => {}
            // The copy comes home from an engine, and needs no build.
            rustel_vst3::Prepared::Returning => {
                if *sounds {
                    pending.push(want);
                }
            }
            // A new try runs in the background: a try that fails gives its
            // line, and no lane waits for it.
            rustel_vst3::Prepared::Retrying => {}
            rustel_vst3::Prepared::Unavailable(reason) => {
                let call = if *instrument { "vsti" } else { "vst" };
                lines.push(format!("{call} skipped: {reason}"));
            }
            // The build starts now, or behind the load of the plugin.
            rustel_vst3::Prepared::Unbuilt(_) | rustel_vst3::Prepared::Pending => {
                host.prepare(name, preset, *instrument, sample_rate, *slot);
                if *sounds {
                    pending.push(want);
                }
            }
        }
    }
    (pending, lines)
}

/// The copies on their way home that the chains of a session want, for a
/// live output at the rate `sample_rate`: see [`Host::returning`]. The call
/// starts the retune of each such copy that waits at another rate. Chains
/// that want no copy ask the host nothing.
pub(crate) fn returning(chains: &Mutex<Chains>, sample_rate: u32) -> usize {
    let chains = locked(chains);
    if chains.kept.0.is_empty() {
        return 0;
    }
    started().map_or(0, |host| host.returning(chains.caller, sample_rate))
}

/// The most latency of a plugin chain that the engine compensates, in
/// seconds: a note starts this much before its onset at most. A plugin copy
/// that gives more counts as this much: see [`latencies`].
pub(super) const MAX_LEAD_SECS: u32 = 1;

/// Gives each stage of the chain of a note the latency of its plugin copy,
/// in frames at the rate `rate`, 1 s at most: see [`Host::latency`]. A
/// Csound stage has no latency, and neither has a stage whose plugin has no
/// copy at the rate yet. `known` keeps the latency of each slot and key a
/// window asked for, so the window asks the host one time for each. A chain
/// whose copies give more than 1 s in all gives one plugin line: see
/// [`take_problems`]. Gives the lead of the note in frames: the latency of
/// its chain, 1 s at most. A note with no chain has no lead. Only a session
/// with plugins on a live output asks.
pub(crate) fn latencies(
    chains: &Mutex<Chains>,
    controls: &mut rustel_audio::OscillatorControls,
    rate: u32,
    known: &mut Vec<(InsertSlot, InsertKey, u32)>,
) -> u32 {
    let Some(chain) = controls.insert_chain else {
        return 0;
    };
    let most = rate.saturating_mul(MAX_LEAD_SECS);
    let effects = controls.effects.iter_mut().enumerate();
    let effects = effects.filter_map(|(place, effect)| {
        let effect = effect.as_mut()?;
        let slot = rustel_audio::effect_slot(chain, effect.stage(place));
        Some((slot, effect))
    });
    let instrument = controls.instrument.as_mut();
    let instrument = instrument.map(|stage| (rustel_audio::instrument_slot(chain), stage));
    // The sum of the latencies the host gives, before the cap of each stage.
    let mut given = 0_u64;
    for (slot, stage) in effects.chain(instrument) {
        let latency = latency_of(slot, stage.key, rate, known);
        given += u64::from(latency);
        *stage = stage.with_latency(latency.min(most));
    }
    if given > u64::from(most) && rate > 0 {
        let line = late_line(given, rate);
        let mut chains = locked(chains);
        if !chains.problems.contains(&line) {
            chains.problems.push(line);
        }
    }
    controls.chain_latency().min(most)
}

/// The plugin line of a chain whose copies give `given` frames of latency
/// in all at the rate `rate`, more than the engine compensates.
pub(super) fn late_line(given: u64, rate: u32) -> String {
    format!(
        "a plugin chain has {} ms of latency: rustel compensates {} ms, \
         and the lane plays the rest late",
        given * 1000 / u64::from(rate),
        MAX_LEAD_SECS * 1000
    )
}

/// The lead of the plugin chains of `wants` at the rate `rate`, in seconds:
/// the latency of the largest chain, 1 s at most. A chain has the sum of the
/// latencies of its slots, and a slot the largest latency of the copies the
/// wants ask of it. A plugin with no copy at the rate has no latency: see
/// [`Host::latency`]. A plugin that loads has no key yet, and no latency.
/// The caller asks after [`ensure`] started the loads and the builds. With
/// no host, no copy exists, and the lead is 0.
pub(crate) fn lead(wants: &[Want], rate: u32) -> f64 {
    let Some(host) = started().filter(|_| rate > 0) else {
        return 0.0;
    };
    let mut known = Vec::new();
    // The largest latency of each slot.
    let mut slots: Vec<(InsertSlot, u32)> = Vec::new();
    for want in wants {
        let preset = want.preset.as_deref();
        let Ok(Some((key, _))) = host.key(&want.name, preset, want.instrument) else {
            continue;
        };
        let latency = latency_of(want.slot, key, rate, &mut known);
        match slots.iter_mut().find(|(slot, _)| *slot == want.slot) {
            Some((_, most)) => *most = (*most).max(latency),
            None => slots.push((want.slot, latency)),
        }
    }
    // The sum of the slots of each chain.
    let mut chains: Vec<(u64, u64)> = Vec::new();
    for (slot, latency) in slots {
        match chains.iter_mut().find(|(chain, _)| *chain == slot.chain) {
            Some((_, sum)) => *sum += u64::from(latency),
            None => chains.push((slot.chain, u64::from(latency))),
        }
    }
    let most = u64::from(rate.saturating_mul(MAX_LEAD_SECS));
    let largest = chains.iter().map(|(_, sum)| *sum).max().unwrap_or(0);
    largest.min(most) as f64 / f64::from(rate)
}

/// The latency of the plugin copy of `key` in `slot` at the rate `rate`, in
/// frames: the latency `known` has, else the latency the host gives, which
/// `known` then keeps. A Csound copy has none, and so has a plugin with no
/// copy at the rate.
pub(super) fn latency_of(
    slot: InsertSlot,
    key: InsertKey,
    rate: u32,
    known: &mut Vec<(InsertSlot, InsertKey, u32)>,
) -> u32 {
    if key.plugin == rustel_csound::PLUGIN_ID {
        return 0;
    }
    #[cfg(feature = "supercollider")]
    if key.plugin == rustel_supercollider::PLUGIN_ID {
        return 0;
    }
    let same = |(at, of, _): &&(InsertSlot, InsertKey, u32)| (*at, *of) == (slot, key);
    if let Some((.., latency)) = known.iter().find(same) {
        return *latency;
    }
    let latency = started().and_then(|host| host.latency(key, rate, slot));
    let latency = latency.unwrap_or(0);
    known.push((slot, key, latency));
    latency
}
