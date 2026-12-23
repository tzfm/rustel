//! Offline render chain planning and isolated plugin-copy reservation.

use super::*;

/// The chain of each note of a render to a file, in the order of `onsets`:
/// the notes of the render, in the order of their frames. A render has
/// chains of its own, so its notes take no chain of the score on the live
/// output. Each run of notes of one generation takes its chains in one
/// assignment: see [`ChainRegistry::assign`]. A new generation is a score
/// change, so an owner with a new text takes the chain of its lane that the
/// generation before used. Each Csound orbit of a run takes a place of the
/// room: see [`Batch::room`]. With no room, the chain with the oldest use
/// that the generation does not use ends. A note with no room plays with no
/// plugin. [`RenderPlan::of_chains`] gives its lane a plugin line.
pub(crate) fn render_chains(onsets: &[&crate::OnsetEventJson]) -> Vec<NoteChain> {
    render_chains_and_lines(onsets).0
}

/// [`render_chains`], with the plugin line of each lane that found no room.
pub(super) fn render_chains_and_lines(
    onsets: &[&crate::OnsetEventJson],
) -> (Vec<NoteChain>, Vec<String>) {
    let (mut registry, start) = (ChainRegistry::new(), Duration::ZERO);
    let mut chains = Vec::with_capacity(onsets.len());
    let mut lines = Vec::new();
    let lanes = ScoreLanes::default();
    for run in onsets.chunk_by(|one, other| one.generation == other.generation) {
        registry.epoch += 1;
        let batch = Batch::of(run.iter().map(|onset| (&onset.value, true)), None);
        let room = batch.room(Vec::new());
        let assignment = registry.assign(&batch.owners, room, start, ChainRegistry::oldest_unused);
        let owners = batch.owners.iter().zip(&assignment.seats);
        // A chain a render ends belongs to a lane the generation does not
        // use, so only a note with no room loses its plugin.
        let refused = owners.filter_map(|((owner, _), seat)| seat.is_none().then_some(&owner.lane));
        for lane in refused {
            let line = no_room(lane, &lanes);
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
        chains.extend(batch.chains(&assignment.seats));
    }
    (chains, lines)
}

/// A plugin call of a render, as the score writes it.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct RenderCall {
    pub(super) name: String,
    pub(super) preset: Option<String>,
    /// True for an instrument.
    pub(super) instrument: bool,
}

/// A plugin call of a note of a render on its slot, with the values of the
/// call: see [`render_calls`].
pub(super) type RenderWant<'a> = (InsertSlot, RenderCall, Vec<(&'a str, f64)>);

/// The plugin copies of a render to a file, built before its first note:
/// see [`plan_render`]. The plan lives to the end of its render: its drop
/// ends the chains of the render, and their copies end.
pub(crate) struct RenderPlan {
    /// The chain of each onset, by place in the order of the music: see
    /// [`render_chains`].
    pub(super) chains: Vec<NoteChain>,
    /// The key of each plugin call of the render, or the reason the host
    /// gives no key. The conversion of each note takes these keys.
    pub(super) keys: Vec<(RenderCall, Result<InsertKey, String>)>,
    /// The plugin of each key, by its number.
    pub(super) plugins: HashMap<u32, Arc<rustel_vst3::Plugin>>,
    /// The latency of each copy the plan built, by slot and key, in frames.
    pub(super) reads: HashMap<(InsertSlot, InsertKey), u32>,
    /// The lead of each onset in frames, by place: see [`Self::lead`].
    pub(super) leads: Vec<u32>,
    /// The frames the render runs before the first frame of its file.
    pub(super) preroll: u64,
    /// The largest latency of the effects of a note, in frames.
    pub(super) send_latency: u32,
    pub(super) rate: u32,
    /// The plugin calls the render refuses: see [`Self::refusals`].
    pub(super) refusals: Vec<String>,
    /// The plugin lines of the plan: see [`Self::lines`].
    pub(super) lines: Vec<String>,
    pub(super) guard: Option<RenderGuard>,
}

/// Ends the chains of a render at its drop: see [`Host::keep`]. The copies
/// of the chains end in jobs of the plugin thread, and the counts of their
/// copies that no take read go.
pub(super) struct RenderGuard {
    pub(super) host: &'static Host,
    pub(super) caller: u64,
    pub(super) chains: Vec<u64>,
}

impl Drop for RenderGuard {
    fn drop(&mut self) {
        let chains = std::mem::take(&mut self.chains);
        self.host
            .keep(self.caller, Vec::new(), Vec::new(), Vec::new(), chains);
    }
}

impl RenderPlan {
    /// The plan of a render with no plugin copy: the chain of each onset of
    /// `ordered`, the onsets in the order of the music, and no lead.
    pub(crate) fn of_chains(ordered: &[&crate::OnsetEventJson], rate: u32) -> Self {
        let (chains, lines) = render_chains_and_lines(ordered);
        Self {
            chains,
            keys: Vec::new(),
            plugins: HashMap::new(),
            reads: HashMap::new(),
            leads: vec![0; ordered.len()],
            preroll: 0,
            send_latency: 0,
            rate,
            refusals: Vec::new(),
            lines,
            guard: None,
        }
    }

    /// The sample rate of the render.
    pub(crate) fn rate(&self) -> u32 {
        self.rate
    }

    /// The chain of the onset at `place`.
    pub(crate) fn chain(&self, place: usize) -> NoteChain {
        self.chains.get(place).copied().unwrap_or(NoteChain::None)
    }

    /// The lead of the onset at `place` in frames: the latency of its chain,
    /// 1 s at most. The note starts this many frames before its onset.
    pub(crate) fn lead(&self, place: usize) -> u32 {
        self.leads.get(place).copied().unwrap_or(0)
    }

    /// The frames the render runs before the first frame of its file: the
    /// largest lead, in whole 128-frame quanta.
    pub(crate) fn preroll(&self) -> u64 {
        self.preroll
    }

    /// The frame the onset at `place` starts on in the clock of the render:
    /// its onset frame and the pre-roll, less its lead.
    pub(crate) fn aimed(&self, place: usize, onset: &crate::OnsetEventJson) -> u64 {
        let frame = crate::render::onset_frame_at(onset.target_time, self.rate);
        let frame = frame.saturating_add(self.preroll);
        frame.saturating_sub(u64::from(self.lead(place)))
    }

    /// The send lines of the notes of the render, for the largest latency of
    /// the effects of a note. A render with no such latency needs none.
    pub(crate) fn send_lines(&self) -> Option<Box<rustel_audio::scalar::SendLines>> {
        (self.send_latency > 0).then(|| {
            let lines = rustel_audio::scalar::SendLines::new(self.send_latency, self.rate);
            Box::new(lines)
        })
    }

    /// The plugin calls the render refuses, each one time: '{call} skipped:
    /// {reason}' for a call with no key, and for a plugin that is not
    /// loaded at its build.
    pub(crate) fn refusals(&self) -> &[String] {
        &self.refusals
    }

    /// The plugin lines of the plan: a chain with more latency than the
    /// render compensates. A line refuses no note.
    pub(crate) fn lines(&self) -> &[String] {
        &self.lines
    }

    /// The lines of the builds of the chains of the render that failed: see
    /// [`Host::take_render_errors`]. A plan with no plugin call asks the
    /// host nothing.
    pub(crate) fn take_render_errors(&self) -> Vec<String> {
        self.guard.as_ref().map_or_else(Vec::new, |guard| {
            guard.host.take_render_errors(&guard.chains)
        })
    }

    /// The lines of the copies of the chains of the render: see
    /// [`Host::take_render_faults`]. A plan with no plugin call asks the
    /// host nothing.
    pub(crate) fn take_render_faults(&self) -> RenderFaults {
        self.guard
            .as_ref()
            .map_or_else(RenderFaults::default, |guard| {
                guard.host.take_render_faults(&guard.chains)
            })
    }

    /// The controls of a plugin call of a note with the key of the plan, and
    /// the reason of each value the plugin does not take: see
    /// [`rustel_vst3::Plugin::controls`]. `Err` has the reason the plan has
    /// no key. `None` for a call the plan does not hold.
    pub(crate) fn controls(
        &self,
        request: &rustel_voice::PluginRequest<'_>,
    ) -> Option<Result<(InsertControls, Vec<String>), String>> {
        let call = |(known, _): &&(RenderCall, _)| {
            (
                known.name.as_str(),
                known.preset.as_deref(),
                known.instrument,
            ) == (request.name, request.preset, request.instrument)
        };
        let (_, key) = self.keys.iter().find(call)?;
        Some(match key {
            Ok(key) => Ok(self
                .plugins
                .get(&key.plugin)?
                .controls(*key, request.params)),
            Err(reason) => Err(reason.clone()),
        })
    }

    /// Resolves a parameter or mapped MIDI controller name on a plugin already
    /// loaded by this render plan.
    pub(crate) fn insert_param(
        &self,
        name: &str,
        instrument: bool,
        param: &str,
    ) -> Option<(u32, f64)> {
        let wanted = canonical(name);
        let (_, key) = self.keys.iter().find(|(known, _)| {
            known.instrument == instrument && canonical(&known.name) == wanted
        })?;
        let Ok(key) = key else {
            return None;
        };
        self.plugins.get(&key.plugin)?.param_with_default(param)
    }

    /// Gives each stage of the chain of a converted note the latency the
    /// plan read for its copy, 1 s at most: see [`latencies`]. A stage with
    /// no read has no latency.
    pub(crate) fn read_latencies(&self, controls: &mut rustel_audio::OscillatorControls) {
        let Some(chain) = controls.insert_chain else {
            return;
        };
        let most = self.rate.saturating_mul(MAX_LEAD_SECS);
        let effects = controls.effects.iter_mut().enumerate();
        let effects = effects.filter_map(|(place, effect)| {
            let effect = effect.as_mut()?;
            Some((
                rustel_audio::effect_slot(chain, effect.stage(place)),
                effect,
            ))
        });
        let instrument = controls.instrument.as_mut();
        let instrument = instrument.map(|stage| (rustel_audio::instrument_slot(chain), stage));
        for (slot, stage) in effects.chain(instrument) {
            let latency = self.reads.get(&(slot, stage.key)).copied().unwrap_or(0);
            *stage = stage.with_latency(latency.min(most));
        }
    }

    /// The latency the plan read for the copy of `call` in `slot`, in
    /// frames. A call with no key, and a copy with no read, have none.
    pub(super) fn read(&self, slot: InsertSlot, call: &RenderCall) -> u32 {
        let key = self.keys.iter().find(|(known, _)| known == call);
        match key {
            Some((_, Ok(key))) => self.reads.get(&(slot, *key)).copied().unwrap_or(0),
            _ => 0,
        }
    }

    /// Gives each onset of `ordered` its lead from the reads, as the voice
    /// converts its plugin calls, and the plan its pre-roll, its send
    /// latency and its lines. Each stage counts 1 s at most, and so does
    /// each lead. A chain above 1 s gives one plugin line.
    pub(super) fn measure(&mut self, ordered: &[&crate::OnsetEventJson]) {
        let most = self.rate.saturating_mul(MAX_LEAD_SECS);
        let mut leads = Vec::with_capacity(ordered.len());
        for (onset, chain) in ordered.iter().zip(&self.chains) {
            // The sum of the reads, before the cap of each stage.
            let (mut given, mut lead, mut effects) = (0_u64, 0_u32, 0_u32);
            for (slot, call, _) in render_calls(onset, chain) {
                let latency = self.read(slot, &call);
                given += u64::from(latency);
                lead = lead.saturating_add(latency.min(most));
                if !call.instrument {
                    effects = effects.saturating_add(latency.min(most));
                }
            }
            if given > u64::from(most) && self.rate > 0 {
                let line = late_line(given, self.rate);
                if !self.lines.contains(&line) {
                    self.lines.push(line);
                }
            }
            self.send_latency = self.send_latency.max(effects.min(most));
            leads.push(lead.min(most));
        }
        let largest = leads.iter().copied().max().unwrap_or(0);
        self.preroll = u64::from(largest).next_multiple_of(128);
        self.leads = leads;
    }
}

/// The plugin calls of a note of a render that the voice converts, each on
/// its slot of the chain of the note, with the values of the call: the
/// effects in call order, then the instrument. A Csound note plays the
/// instrument of its score. A call the voice skips has no entry: a name
/// that is not text, a preset that is not text or a number, or a value
/// that is not a number.
pub(super) fn render_calls<'a>(
    onset: &'a crate::OnsetEventJson,
    chain: &NoteChain,
) -> Vec<RenderWant<'a>> {
    let (crate::ValueJson::Raw(value), NoteChain::Seat(seat)) = (&onset.value, chain) else {
        return Vec::new();
    };
    let Some(object) = value.as_object() else {
        return Vec::new();
    };
    let effects = object.get("vst").and_then(serde_json::Value::as_array);
    let effects = effects.into_iter().flatten().zip(seat.stages);
    let effects = effects
        .filter(|(_, stage)| *stage != rustel_audio::NO_STAGE)
        .map(|(plugin, stage)| {
            let slot = rustel_audio::effect_slot(seat.chain, usize::from(stage));
            (false, slot, plugin)
        });
    let instrument = instrument_call(value);
    let instrument =
        instrument.map(|plugin| (true, rustel_audio::instrument_slot(seat.chain), plugin));
    let calls = effects
        .chain(instrument)
        .filter_map(|(instrument, slot, plugin)| {
            let plugin = plugin.as_object()?;
            let name = plugin.get("name")?.as_str()?;
            let preset = match plugin.get("preset") {
                None | Some(serde_json::Value::Null) => None,
                Some(serde_json::Value::String(preset)) => Some(preset.clone()),
                Some(serde_json::Value::Number(preset)) => Some(preset.to_string()),
                Some(_) => return None,
            };
            let params = rustel_voice::plugin_params(plugin).ok()?;
            let call = RenderCall {
                name: name.to_owned(),
                preset,
                instrument,
            };
            Some((slot, call, params))
        });
    calls.collect()
}

/// The words of a call the render refuses: see [`RenderPlan::refusals`].
pub(super) fn refusal(call: &RenderCall, reason: &str) -> String {
    let kind = if call.instrument { "vsti" } else { "vst" };
    format!("{kind} skipped: {reason}")
}

/// The key of a call and its plugin, or the reason the host does not serve
/// the call.
type Served = Result<(InsertKey, Arc<rustel_vst3::Plugin>), String>;

/// What the host serves for `call`. The host loads the plugin, and the ask
/// comes again after a wait while the host loads it or reads its preset
/// folders. `stop` is read before each ask, and its error ends the wait.
fn call_key(
    host: &Host,
    call: &RenderCall,
    stop: &dyn Fn() -> std::io::Result<()>,
) -> std::io::Result<Served> {
    loop {
        stop()?;
        // The read comes first: a read that ends before the answer asks
        // one more time.
        let reading = host.presets_reading();
        match host.key(&call.name, call.preset.as_deref(), call.instrument) {
            Ok(Some(found)) => return Ok(Ok(found)),
            Err(reason) if !reading => return Ok(Err(reason)),
            _ => {
                host.wait_idle_within(Duration::MAX, || stop().is_err());
            }
        }
    }
}

/// Loads the plugin of each call of `calls`, a name and whether the call is
/// `.vsti()`, as a render does, with the presets of the plugin read. Gives
/// the reason the host refuses a call for its name or its kind, by the
/// place of the call in `calls`. The lint judges the keys and the preset of
/// a loaded plugin. `stopped` ends the wait, and the reasons found before
/// it stay.
pub(crate) fn refused_calls(
    calls: &[(&str, bool)],
    stopped: impl Fn() -> bool,
) -> Vec<(usize, String)> {
    if calls.is_empty() {
        return Vec::new();
    }
    let host = host();
    for (name, _) in calls {
        host.resolve(name, false);
    }
    host.wait_idle_within(Duration::MAX, &stopped);
    let stop = || {
        if stopped() {
            Err(std::io::ErrorKind::Interrupted.into())
        } else {
            Ok(())
        }
    };
    let mut answers: Vec<(&(&str, bool), Option<String>)> = Vec::new();
    let mut refused = Vec::new();
    for (at, named) in calls.iter().enumerate() {
        let index = match answers.iter().position(|(known, _)| *known == named) {
            Some(index) => index,
            None => {
                let (name, instrument) = *named;
                let call = RenderCall {
                    name: name.to_owned(),
                    preset: None,
                    instrument,
                };
                let Ok(served) = call_key(host, &call, &stop) else {
                    break;
                };
                answers.push((named, served.err()));
                answers.len() - 1
            }
        };
        if let Some(reason) = &answers[index].1 {
            refused.push((at, reason.clone()));
        }
    }
    refused
}

/// The plan of the plugin copies of a render to a file, before its first
/// note. `ordered` are the onsets of the render in the order of the music,
/// at the rate `sample_rate`. Each onset takes its chain: see
/// [`render_chains`]. The plan reads the plugin calls of the values, and
/// onsets with no `.vst()` or `.vsti()` value ask the host nothing.
///
/// The host loads each plugin, and the plan waits for the loads. It then
/// takes the key of each call, and asks again after a wait while the host
/// loads or reads its preset folders. A call with no key is a refusal of
/// the render. The plan then builds the copy of each slot and key, one at a
/// time in the order of the first notes, with the values of the first note,
/// and waits for each build. The first key of each slot parks its copy
/// while the host has room for it, and each other copy ends after its read:
/// see [`Host::prepare_render`]. `progress` gets the copies built and the
/// copies in all after each build. A build that fails gives its line to
/// [`RenderPlan::take_render_errors`].
///
/// The latency each build reads gives the leads: see [`RenderPlan::lead`].
/// Each wait reads `stop`: a stop gives the error of
/// [`crate::render::RenderStop::check`].
pub(crate) fn plan_render(
    ordered: &[&crate::OnsetEventJson],
    sample_rate: u32,
    stop: &crate::render::RenderStop,
    mut progress: impl FnMut(usize, usize),
) -> std::io::Result<RenderPlan> {
    plan_render_inner(ordered, sample_rate, stop, &mut progress)
}

pub(super) fn plan_render_inner(
    ordered: &[&crate::OnsetEventJson],
    sample_rate: u32,
    stop: &crate::render::RenderStop,
    progress: &mut dyn FnMut(usize, usize),
) -> std::io::Result<RenderPlan> {
    let mut plan = RenderPlan::of_chains(ordered, sample_rate);
    // Each copy one time, by slot and call, in the order of the first notes.
    let mut wants: Vec<RenderWant> = Vec::new();
    for (onset, chain) in ordered.iter().zip(&plan.chains) {
        for want in render_calls(onset, chain) {
            let (slot, call, _) = &want;
            if !wants
                .iter()
                .any(|(known, known_call, _)| (known, known_call) == (slot, call))
            {
                wants.push(want);
            }
        }
    }
    if wants.is_empty() {
        return Ok(plan);
    }
    let host = host();
    let seat = |chain: &NoteChain| match chain {
        NoteChain::Seat(seat) => Some(seat.chain),
        _ => None,
    };
    let mut chains: Vec<u64> = plan.chains.iter().filter_map(seat).collect();
    chains.sort_unstable();
    chains.dedup();
    plan.guard = Some(RenderGuard {
        host,
        caller: new_caller(),
        chains,
    });
    for (_, call, _) in &wants {
        host.resolve(&call.name, false);
    }
    host.wait_idle_within(Duration::MAX, || stop.stopped());
    rustel_vst3::restart_random();
    for (_, call, _) in &wants {
        if plan.keys.iter().any(|(known, _)| known == call) {
            continue;
        }
        let key = call_key(host, call, &|| stop.check())?.map(|(key, plugin)| {
            plan.plugins.insert(key.plugin, plugin);
            key
        });
        if let Err(reason) = &key {
            plan.refusals.push(refusal(call, reason));
        }
        plan.keys.push((call.clone(), key));
    }
    let builds: Vec<_> = wants
        .iter()
        .filter_map(|(slot, call, params)| {
            let (_, key) = plan.keys.iter().find(|(known, _)| known == call)?;
            Some((*slot, call, params, *key.as_ref().ok()?))
        })
        .collect();
    let mut first = HashSet::new();
    for (built, (slot, call, params, key)) in builds.iter().enumerate() {
        let (controls, _) = plan.plugins[&key.plugin].controls(*key, params);
        let park = first.insert(*slot) && host.render_room() > 0;
        match host.prepare_render(*key, sample_rate, *slot, controls.params(), park) {
            Ok(answer) => {
                if let Some(Ok(latency)) = answer_of(&answer, stop)? {
                    plan.reads.insert((*slot, *key), latency);
                }
            }
            Err(rustel_vst3::NotQueued::NotLoaded) => {
                let reason = format!("{} did not load", call.name);
                plan.refusals.push(refusal(call, &reason));
            }
            // A want before with the same build gave the read.
            // An ended chain gets no build and no read.
            Err(rustel_vst3::NotQueued::Exists | rustel_vst3::NotQueued::Ended) => {}
        }
        progress(built + 1, builds.len());
    }
    plan.measure(ordered);
    Ok(plan)
}

/// Waits for the answer of a render build while the render goes on. `None`
/// for a job that ended with no answer.
pub(super) fn answer_of(
    answer: &std::sync::mpsc::Receiver<Result<u32, String>>,
    stop: &crate::render::RenderStop,
) -> std::io::Result<Option<Result<u32, String>>> {
    loop {
        match answer.recv_timeout(Duration::from_millis(20)) {
            Ok(built) => return Ok(Some(built)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => stop.check()?,
        }
    }
}
