//! Audio-thread insert bus routing, plugin worker-pool dispatch, and
//! latency-compensated mixdown for VST3 effects and instruments.
//!
//! ```text
//!  Voices ──▶ insert_buses[0..INSERT_SLOTS] ──▶ worker pool (block process)
//!                                                      │
//!  Dry/orbit buses ──▶ delay-line compensation ────────┴──▶ master mixdown
//! ```
//!
//! Each active insert chain claims a stereo bus slot, submits lock-free audio
//! blocks to the plugin pool without allocating on the callback thread, sanitizes
//! non-finite outputs via [`settle_insert_block`], and releases idle slots once
//! their serviced marks clear.

use super::*;
use crate::pool::{JobKind, JoinGuard, PoolHandle};

pub(super) fn claim_insert_bus(chains: &mut [Option<u64>], chain: u64) -> Option<usize> {
    if let Some(bus) = chains.iter().position(|held| *held == Some(chain)) {
        return Some(bus);
    }
    let preferred = usize::try_from(chain)
        .ok()
        .filter(|bus| chains.get(*bus) == Some(&None));
    let bus = preferred.or_else(|| chains.iter().position(Option::is_none))?;
    chains[bus] = Some(chain);
    Some(bus)
}

/// A sample of an insert that is not finite becomes silence, so one bad
/// insert cannot poison what comes after. True means the output was silent.
pub(crate) fn settle_insert_block(left: &mut [f32], right: &mut [f32]) -> bool {
    let mut silent = true;
    for sample in left.iter_mut().chain(right.iter_mut()) {
        if !sample.is_finite() {
            *sample = 0.0;
        }
        silent &= sample.abs() < INSERT_SILENCE;
    }
    silent
}

/// The serviced marks of the slots: see [`ScalarBackend::release_insert`].
/// A mark holds the key of the copy its slot gave up and the frame of the
/// mark.
#[derive(Default)]
pub(crate) struct ServicedMarks {
    marks: Vec<Option<(crate::insert::InsertKey, u64)>>,
    /// The marks set. A block with no mark skips their checks.
    count: usize,
}

impl ServicedMarks {
    fn new() -> Self {
        Self {
            marks: vec![None; crate::insert::INSERT_SLOTS],
            count: 0,
        }
    }

    /// The key and the frame of the mark of `slot`.
    pub(crate) fn get(&self, slot: usize) -> Option<(crate::insert::InsertKey, u64)> {
        self.marks.get(slot).copied().flatten()
    }

    pub(crate) fn is_marked(&self, slot: usize) -> bool {
        self.get(slot).is_some()
    }

    /// The bits of the effect stages of `bus` with a mark.
    pub(crate) fn stages(&self, bus: usize) -> u8 {
        (0..crate::insert::EFFECT_CHAIN).fold(0, |stages, stage| {
            let slot = stage * crate::insert::MAX_INSERT_BUSES + bus;
            stages | u8::from(self.is_marked(slot)) << stage
        })
    }

    fn set(&mut self, slot: usize, key: crate::insert::InsertKey, frame: u64) {
        if self.marks[slot].replace((key, frame)).is_none() {
            self.count += 1;
        }
    }

    pub(crate) fn clear(&mut self, slot: usize) {
        if self.marks.get_mut(slot).and_then(Option::take).is_some() {
            self.count -= 1;
        }
    }
}

/// The clock a note gave the copy of a slot: its position in quarter notes
/// on `frame`, and the quarter notes in one minute. A copy a forced release
/// takes away misses the frames of its restart, so it takes the clock again
/// when it comes back: see [`ScalarBackend::prepare_insert`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct InsertClock {
    beats: f64,
    tempo: f32,
    frame: u64,
}

impl InsertClock {
    pub(super) fn of(wanted: &crate::insert::InsertControls, frame: u64) -> Option<Self> {
        let (beats, tempo) = wanted.clock()?;
        Some(Self {
            beats,
            tempo,
            frame,
        })
    }

    /// Gives `insert` the clock on `now`, or on the frame of the note when
    /// that frame is still to come.
    fn sync(self, insert: &mut dyn crate::insert::OrbitInsert, now: u64, sample_rate: u32) {
        let past = now.saturating_sub(self.frame) as f64 / f64::from(sample_rate);
        let beats = self.beats + past * f64::from(self.tempo) / 60.0;
        let ahead = u32::try_from(self.frame.saturating_sub(now)).unwrap_or(u32::MAX);
        insert.sync(beats, self.tempo, ahead);
    }
}

/// The wake test of an effect stage. The stage runs when a sample of its
/// input is not zero, while its idle frames are under `limit`, while it is
/// busy, and while a level of its slot moves. A stage at the level 0 does
/// not run, and its input passes. A `serviced` stage with no copy or at the
/// level 0 wakes with no input fed, and writes silence. A stage with no copy
/// and no mark sleeps. Gives whether the input is fed, or `None` when the
/// stage sleeps.
pub(crate) fn effect_stage_wakes(
    effect: Option<&dyn crate::insert::OrbitInsert>,
    serviced: bool,
    left: &[f32],
    right: &[f32],
    idle: u32,
    limit: u32,
    mix: &InsertMix,
) -> Option<bool> {
    let Some(effect) = effect.filter(|_| !mix.out()) else {
        return serviced.then_some(false);
    };
    let fed = left.iter().chain(right).any(|sample| *sample != 0.0);
    (fed || mix.moving() || idle < limit || effect.busy()).then_some(fed)
}

/// Renders one block of the copy in the leaving place of a slot into
/// `block`: on `input`, the input of its effect stage, or on silence for an
/// instrument. An `offline` render waits for the block first, as it waits
/// for the active instrument.
pub(crate) fn render_leaving_insert(
    leaving: &mut dyn crate::insert::OrbitInsert,
    input: Option<&[[f32; crate::reverb::REVERB_BLOCK]; 2]>,
    block: &mut [[f32; crate::reverb::REVERB_BLOCK]; 2],
    frames: usize,
    offline: bool,
) {
    for (channel, samples) in block.iter_mut().enumerate() {
        match input {
            Some(input) => samples[..frames].copy_from_slice(&input[channel][..frames]),
            None => samples[..frames].fill(0.0),
        }
    }
    let [left, right] = block;
    let (left, right) = (&mut left[..frames], &mut right[..frames]);
    leaving.submit(left, right);
    if offline {
        leaving.flush(frames);
    }
    leaving.collect(left, right);
    settle_insert_block(left, right);
}

/// Drains one block of silence through a copy of a stopped output, in
/// `block`: see [`crate::insert::OrbitInsert::drain`]. The output goes
/// nowhere. A quiet block adds its frames to `idle`, the idle frames of the
/// copy, and a block with sound sets 0.
pub(crate) fn drain_insert_block(
    insert: &mut dyn crate::insert::OrbitInsert,
    block: &mut [[f32; crate::reverb::REVERB_BLOCK]; 2],
    frames: usize,
    idle: &mut u32,
) {
    let [left, right] = block;
    let (left, right) = (&mut left[..frames], &mut right[..frames]);
    left.fill(0.0);
    right.fill(0.0);
    insert.drain(left, right);
    *idle = if settle_insert_block(left, right) {
        idle.saturating_add(frames as u32)
    } else {
        0
    };
}

/// The stages of the bits of `stages`: an effect stage at its number, and
/// the instrument at [`crate::insert::EFFECT_CHAIN`].
fn stages_of(stages: u8) -> impl Iterator<Item = usize> {
    (0..=crate::insert::EFFECT_CHAIN).filter(move |stage| stages & (1 << stage) != 0)
}

/// The bits of `stages` by the kind of their job: the instrument, then the
/// effect stages.
fn by_job(stages: u8) -> [(JobKind, u8); 2] {
    let instrument = 1 << crate::insert::EFFECT_CHAIN;
    [
        (JobKind::Instrument, stages & instrument),
        (JobKind::Effect, stages & (instrument - 1)),
    ]
}

/// Ends the block of an effect stage while a level of its slot moves: see
/// [`InsertMix`]. The copy in the leaving place renders the input of the
/// stage, `dry`, while its own level moves. An effect renders no block
/// ahead, so an offline render waits for neither copy. Each frame then takes
/// the output of the active copy at its level, the output of the leaving
/// copy at its level, and the input of the stage for the rest. A `serviced`
/// stage takes silence for the rest: its fades go to and from silence.
pub(crate) fn fade_effect_stage(
    left: &mut [f32],
    right: &mut [f32],
    dry: &[[f32; crate::reverb::REVERB_BLOCK]; 2],
    leaving: Option<&mut (dyn crate::insert::OrbitInsert + '_)>,
    block: &mut [[f32; crate::reverb::REVERB_BLOCK]; 2],
    mix: &mut InsertMix,
    serviced: bool,
) {
    let frames = left.len();
    let leaving = leaving.filter(|_| mix.leaving.is_moving()).map(|leaving| {
        render_leaving_insert(leaving, Some(dry), block, frames, false);
        &*block
    });
    for (i, (left, right)) in left.iter_mut().zip(right.iter_mut()).enumerate() {
        let (active, level) = (mix.active.next(), mix.leaving.next());
        let rest = if serviced { 0.0 } else { 1.0 - active - level };
        let (old_left, old_right) = leaving.map_or((0.0, 0.0), |old| (old[0][i], old[1][i]));
        *left = *left * active + old_left * level + dry[0][i] * rest;
        *right = *right * active + old_right * level + dry[1][i] * rest;
    }
}

/// The stages of an effect order from the place `first` on, each with its
/// place, up to [`crate::insert::NO_STAGE`].
pub(crate) fn ordered_stages(
    order: &[u8; crate::insert::EFFECT_CHAIN],
    first: usize,
) -> impl Iterator<Item = (usize, usize)> {
    let places = order.iter().enumerate().skip(first);
    places.map_while(|(place, stage)| {
        (*stage != crate::insert::NO_STAGE).then_some((place, usize::from(*stage)))
    })
}

/// The value of `param` that a note of `generation` gives the copy of `key`
/// in `slot`: the value a slider moved, when the move has that generation
/// or a newer one, else the value of the note.
pub(super) fn moved(
    values: &[crate::insert::InsertValue],
    slot: crate::insert::InsertSlot,
    key: crate::insert::InsertKey,
    param: crate::insert::InsertParam,
    generation: u64,
) -> crate::insert::InsertParam {
    let moved = values.iter().find(|value| {
        (value.slot, value.key, value.param.id) == (slot, key, param.id)
            && value.generation >= generation
    });
    moved.map_or(param, |value| value.param)
}

/// Gives the insert in `slot` what a note of `generation` asks of it,
/// `frames` from now. Each value an earlier note set goes back first, so the
/// note sounds as its own values say. A value a slider moved, in `values`,
/// takes the place of the value of the note: see [`moved`].
pub(super) fn deliver(
    insert: &mut dyn crate::insert::OrbitInsert,
    slot: crate::insert::InsertSlot,
    wanted: &crate::insert::InsertControls,
    generation: u64,
    values: &[crate::insert::InsertValue],
    frames: u32,
) {
    insert.restore_params(frames);
    for param in wanted.params() {
        let param = moved(values, slot, wanted.key, *param, generation);
        insert.set_param(param, frames);
    }
    if let Some((beats, tempo)) = wanted.clock() {
        insert.sync(beats, tempo, frames);
    }
    if let Some(score) = wanted.score() {
        insert.score(score, frames);
    }
    if let Some(note) = wanted.note() {
        insert.note(note, frames);
    }
}

/// The start delay of a note in frames: the latency of each stage of its
/// chain that does not serve it. Its source starts that much after the frame
/// it is aimed at, so its output still comes on its frame. `served` gives
/// the stages that serve the note.
///
/// ```text
///  aimed      start          output
///    |--- d ---|-- served stages --|
///    |---------- chain latency ----|
/// ```
pub(super) fn start_delay<'a, K>(
    controls: &crate::backend::OscillatorControls<K>,
    served: impl IntoIterator<Item = &'a crate::insert::InsertControls>,
) -> u32 {
    let served = served
        .into_iter()
        .map(crate::insert::InsertControls::latency)
        .fold(0, u32::saturating_add);
    controls.chain_latency().saturating_sub(served)
}

/// Takes the copy out of a slot for a copy of a new key. A heard copy fades
/// out in the leaving place from the level it has, and the copy there before
/// goes back. Any other copy goes back at once. False, with nothing taken,
/// when a copy that goes back finds no place in `retired`.
pub(super) fn displace_insert(
    held: &mut Option<Box<dyn crate::insert::OrbitInsert>>,
    leaving: &mut Option<Box<dyn crate::insert::OrbitInsert>>,
    mix: &mut InsertMix,
    retired: &mut Vec<Box<dyn crate::insert::OrbitInsert>>,
    heard: bool,
    sample_rate: u32,
) -> bool {
    let goes_back = if heard {
        leaving.is_some()
    } else {
        held.is_some()
    };
    if goes_back && retired.len() == retired.capacity() {
        return false;
    }
    let Some(old) = held.take() else {
        return true;
    };
    if !heard {
        retired.push(old);
        return true;
    }
    if let Some(before) = leaving.replace(old) {
        retired.push(before);
    }
    mix.leaving = crate::live_control::Ramp::new(0, 0.0);
    mix.leaving.declick_from(mix.active, sample_rate);
    true
}

/// The order of a chain after a note that goes through the stages of
/// `wanted`, in its order. While the chain is heard, each stage of `order`
/// that leaves stays for its fade, right after the stage before it in
/// `order`, or first. So it keeps its place among the stages that stay. A
/// chain that is not heard takes `wanted`.
fn merged_order(
    order: &[u8; crate::insert::EFFECT_CHAIN],
    wanted: &[u8; crate::insert::EFFECT_CHAIN],
    heard: bool,
) -> [u8; crate::insert::EFFECT_CHAIN] {
    let mut merged = *wanted;
    if !heard {
        return merged;
    }
    // The place after the last stage of `order` the walk met.
    let mut next = 0;
    for (_, stage) in ordered_stages(order, 0) {
        let stage = stage as u8;
        match merged.iter().position(|at| *at == stage) {
            Some(place) => next = place + 1,
            None => {
                // A stage that leaves is not in `wanted`, so the last place
                // is free.
                merged[next..].rotate_right(1);
                merged[next] = stage;
                next += 1;
            }
        }
    }
    merged
}

/// Sets the order of the chain on `bus` after a newer note that goes
/// through the stages of `wanted`: see [`merged_order`]. While the chain is
/// heard, a new stage fades in, a stage that stays moves back to its level,
/// and a stage that leaves fades out. Else each stage of `wanted` has its
/// level at once, and a stage that leaves and each copy in a leaving place
/// go now. [`ScalarBackend::finish_insert_fades`] ends each stage at the
/// level 0.
pub(super) fn order_insert_stages(
    order: &mut [u8; crate::insert::EFFECT_CHAIN],
    mixes: &mut [InsertMix],
    fading: &mut u64,
    bus: usize,
    wanted: &[u8; crate::insert::EFFECT_CHAIN],
    heard: bool,
    sample_rate: u32,
) {
    let merged = merged_order(order, wanted, heard);
    for stage in 0..crate::insert::EFFECT_CHAIN as u8 {
        let mix = &mut mixes[usize::from(stage) * crate::insert::MAX_INSERT_BUSES + bus];
        let (was, stays) = (order.contains(&stage), wanted.contains(&stage));
        let target = match (was, stays) {
            (_, true) => 1.0,
            (true, false) => 0.0,
            (false, false) => continue,
        };
        let mut active = crate::live_control::Ramp::new(0, target);
        if heard {
            // A new stage fades in from 0.
            let from = match was {
                true => mix.active,
                false => crate::live_control::Ramp::new(0, 0.0),
            };
            active.declick_from(from, sample_rate);
        } else {
            // The copy in the leaving place goes now. Its fade beside a
            // stage at its level would take the input away.
            mix.leaving = crate::live_control::Ramp::new(0, 0.0);
        }
        mix.active = active;
        if mix.moving() || target == 0.0 {
            *fading |= 1u64 << bus;
        }
    }
    *order = merged;
}

/// Takes `stage` out of an effect order. Each stage after it moves up one
/// place.
fn leave_order(order: &mut [u8; crate::insert::EFFECT_CHAIN], stage: u8) {
    if let Some(place) = order.iter().position(|at| *at == stage) {
        order.copy_within(place + 1.., place);
        order[crate::insert::EFFECT_CHAIN - 1] = crate::insert::NO_STAGE;
    }
}

impl Default for InsertPostgain {
    fn default() -> Self {
        Self {
            owner: (0, 0),
            value: 1.0,
            offset: crate::live_control::Ramp::default(),
            applied: 1.0,
            owned: false,
            // A new chain is silent.
            quiet: u16::MAX,
            unfed: u16::MAX,
        }
    }
}

impl InsertPostgain {
    /// The chain is heard: it gave sound or took it, a short time ago.
    pub(super) fn sounds(&self) -> bool {
        self.quiet.min(self.unfed) < INSERT_QUIET_FRAMES
    }

    /// The level after a reset: 0 until a note owns the chain. The chain
    /// keeps its count of silent frames, and the drain of a stopped output
    /// adds to it: see [`ScalarBackend::drain_stopped_inserts`]. A chain that
    /// drained its tail takes its level at once at its next note. When a
    /// tail is still there after the resume, the next note moves the level
    /// up from 0, also in the first block after the resume.
    pub(super) fn silent(quiet: u16) -> Self {
        Self {
            value: 0.0,
            applied: 0.0,
            owned: true,
            quiet,
            ..Self::default()
        }
    }

    /// A note that `owner` names sets the level to `value`. An owner older
    /// than the owner now changes nothing. A note with an output lead,
    /// `latent`, sets the level on the frame of its output, and the input of
    /// the chain then says nothing of its output.
    pub(super) fn own(&mut self, owner: (u64, u64), value: f32, latent: bool, sample_rate: u32) {
        if owner < self.owner {
            return;
        }
        // A new owner while the chain still sounds: a step is a click on the
        // notes before. A note after silence takes its level at once.
        if owner > self.owner && self.owned {
            self.offset = crate::live_control::Ramp::new(0, 0.0);
            let silent = if latent {
                self.quiet
            } else {
                self.quiet.min(self.unfed)
            };
            if silent < INSERT_QUIET_FRAMES {
                let before = crate::live_control::Ramp::new(0, self.applied - value);
                self.offset.declick_from(before, sample_rate);
            }
        }
        self.owner = owner;
        self.value = value;
        self.owned = true;
    }
}

impl InstrumentGain {
    /// Takes the values of a newer note of the instrument, `next`. While the
    /// notes before still sound, each value moves and does not step, also
    /// from the values of an instrument that leaves in a `swapping` slot.
    /// With `tail`, the effects after the instrument still sound, and the
    /// level after them moves too.
    pub(super) fn take(
        &mut self,
        filters: &mut [FilterChain; 2],
        mut next: Self,
        swapping: bool,
        tail: bool,
        sample_rate: u32,
    ) {
        if self.key == next.key || swapping {
            next.gain.continue_from(self.gain);
            next.cutoff.continue_from(self.cutoff);
            next.resonance.continue_from(self.resonance);
            // The notes before still sound: each value moves, and does not
            // step.
            let sounds = self.quiet < INSERT_QUIET_FRAMES;
            let note = std::mem::replace(&mut next.moved, self.moved).note;
            next.moved.follow(note, sounds, sample_rate);
            if sounds {
                next.gain.declick_from(self.gain, sample_rate);
                next.reverb_wet.declick_from(self.reverb_wet, sample_rate);
                next.delay_wet.declick_from(self.delay_wet, sample_rate);
                next.dry.declick_from(self.dry, sample_rate);
                next.pan_at.declick_from(self.pan_at, sample_rate);
                next.bus_send.declick_from(self.bus_send, sample_rate);
            }
            // The level after the effects acts on their tail too.
            if sounds || tail {
                next.postgain.declick_from(self.postgain, sample_rate);
            }
            next.quiet = self.quiet;
        }
        for filter in filters {
            filter.reconfigure(next.filters, sample_rate, next.onset);
        }
        *self = next;
    }
}

impl BusSend {
    pub(super) fn new(bus: Option<u8>, level: f32) -> Self {
        Self {
            bus,
            level: crate::live_control::Ramp::new(0, level),
            ..Self::default()
        }
    }

    pub(super) fn feeds(&self) -> bool {
        self.bus.is_some() || self.fade.is_moving()
    }

    /// Goes on from the send of the note before in a short ramp.
    fn declick_from(&mut self, previous: Self, sample_rate: u32) {
        if self.bus == previous.bus {
            self.level.declick_from(previous.level, sample_rate);
            (self.before, self.fade) = (previous.before, previous.fade);
        } else {
            let silence = crate::live_control::Ramp::new(0, 0.0);
            self.level.declick_from(silence, sample_rate);
            if previous.bus.is_some() {
                self.before = previous.bus;
                self.fade.declick_from(previous.level, sample_rate);
            }
        }
    }

    /// The buses of the next frame, each with its level.
    fn next(&mut self) -> [(Option<u8>, f32); 2] {
        [
            (self.bus, self.level.next()),
            (self.before, self.fade.next()),
        ]
    }
}

impl BusFeeds {
    fn new() -> Self {
        Self {
            blocks: vec![[[0.0; crate::reverb::REVERB_BLOCK]; 2]; crate::backend::MAX_BUSES],
            fed: 0,
        }
    }

    fn add(&mut self, bus: u8, frame: usize, left: f32, right: f32) {
        let block = &mut self.blocks[usize::from(bus)];
        if self.fed & (1 << bus) == 0 {
            self.fed |= 1 << bus;
            *block = [[0.0; crate::reverb::REVERB_BLOCK]; 2];
        }
        block[0][frame] += left;
        block[1][frame] += right;
    }

    /// Adds the feeds of one frame to the sums of the buses.
    pub(super) fn sum(&self, frame: usize, buses: &mut [[f32; 2]]) {
        for (bus, (sum, block)) in buses.iter_mut().zip(&self.blocks).enumerate() {
            if self.fed & (1 << bus) != 0 {
                sum[0] += block[0][frame];
                sum[1] += block[1][frame];
            }
        }
    }
}

impl InstrumentOutputs {
    /// Holds `changes` changes of the levels with no new memory.
    pub(super) fn new(changes: usize) -> Self {
        let blocks =
            || vec![[[0.0; crate::reverb::REVERB_BLOCK]; 2]; crate::insert::MAX_INSERT_BUSES];
        Self {
            submitted: 0,
            pooled: 0,
            silent: 0,
            gains: vec![InstrumentGain::default(); crate::insert::MAX_INSERT_BUSES],
            filters: vec![[FilterChain::default(); 2]; crate::insert::MAX_INSERT_BUSES],
            mods: InstrumentMods::new(),
            changes: Vec::with_capacity(changes),
            blocks: blocks(),
            reverb_sends: blocks(),
            delay_sends: blocks(),
            levels: vec![[0.0; crate::reverb::REVERB_BLOCK]; crate::insert::MAX_INSERT_BUSES],
            feeds: BusFeeds::new(),
        }
    }

    /// The instruments that feed a bus before the frame `end`, one bit for
    /// the place of each in `instruments`.
    pub(super) fn feeding(
        &self,
        instruments: &[Option<Box<dyn crate::insert::OrbitInsert>>],
        end: u64,
    ) -> u64 {
        let feeding = instruments
            .iter()
            .zip(&self.gains)
            .enumerate()
            .filter(|(_, (held, gain))| held.is_some() && gain.bus_send.feeds())
            .map(|(bus, _)| bus);
        let next = self
            .changes
            .iter()
            .filter(|change| change.frame < end && change.value.bus_send.feeds())
            .map(|change| change.bus);
        feeding.chain(next).fold(0, |buses, bus| buses | 1 << bus)
    }

    /// Starts a sub-block, where no instrument has a block yet. The adds of a
    /// note that hears a bus reach an instrument on the buses `feeding` in the
    /// next sub-block: it renders before the voices.
    pub(super) fn begin(&mut self, feeding: u64) {
        (self.submitted, self.pooled, self.silent) = (0, 0, 0);
        self.mods.clear(feeding);
        self.feeds.fed = 0;
    }

    /// Starts the block of the instrument on `bus`, on a plugin worker while
    /// `jobs` run and the instrument runs on any thread. In a `swapping` slot
    /// the instrument that leaves goes with it. An `idle` instrument with
    /// nothing to play sleeps.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn submit(
        &mut self,
        bus: usize,
        slot: &mut Option<Box<dyn crate::insert::OrbitInsert>>,
        leaving: &mut Option<Box<dyn crate::insert::OrbitInsert>>,
        swapping: bool,
        idle: bool,
        frames: usize,
        jobs: Option<&mut JoinGuard<'_>>,
    ) {
        let Some(instrument) = slot else { return };
        if idle && !instrument.busy() {
            return;
        }
        self.submitted |= 1 << bus;
        let any_thread = instrument.any_thread()
            && leaving
                .as_ref()
                .filter(|_| swapping)
                .is_none_or(|leaving| leaving.any_thread());
        if let Some(jobs) = jobs.filter(|_| any_thread) {
            let job = jobs.job(JobKind::Instrument, bus);
            job.frames = frames;
            job.drain = false;
            job.boxes[0] = slot.take();
            job.leaving[0] = leaving.take_if(|_| swapping);
            jobs.post(JobKind::Instrument, bus);
            self.pooled |= 1 << bus;
            return;
        }
        let [left, right] = &mut self.blocks[bus];
        let (left, right) = (&mut left[..frames], &mut right[..frames]);
        left.fill(0.0);
        right.fill(0.0);
        instrument.submit(left, right);
    }

    /// Completes the block of the instrument on `bus`, `frames` frames from
    /// the frame `first` on, and plays it with the levels of its last note:
    /// see [`Self::run`].
    #[allow(clippy::too_many_arguments)]
    pub(super) fn finish(
        &mut self,
        bus: usize,
        slot: &mut Option<Box<dyn crate::insert::OrbitInsert>>,
        leaving: &mut Option<Box<dyn crate::insert::OrbitInsert>>,
        leaving_block: &mut [[f32; crate::reverb::REVERB_BLOCK]; 2],
        mix: &mut InsertMix,
        fade_from: u64,
        first: u64,
        frames: usize,
        sample_rate: u32,
        offline: bool,
        chain: Option<InstrumentChain<'_>>,
        jobs: Option<&mut JoinGuard<'_>>,
    ) {
        if self.submitted & (1 << bus) == 0 {
            return;
        }
        let swapping = mix.leaving.is_moving();
        self.collect(
            bus,
            slot,
            leaving,
            leaving_block,
            swapping,
            frames,
            offline,
            jobs,
        );
        let Some(instrument) = slot else { return };
        let key = instrument.key();
        let silent = self.run(
            bus,
            key,
            first,
            frames,
            sample_rate,
            mix,
            leaving_block,
            fade_from,
            chain,
        );
        self.silent |= u64::from(silent) << bus;
        self.mods.clear(!(1 << bus));
    }

    /// Completes the block of the instrument on `bus`. In a `swapping` slot
    /// the instrument that leaves renders on silence too, in `leaving_block`.
    #[allow(clippy::too_many_arguments)]
    fn collect(
        &mut self,
        bus: usize,
        slot: &mut Option<Box<dyn crate::insert::OrbitInsert>>,
        leaving: &mut Option<Box<dyn crate::insert::OrbitInsert>>,
        leaving_block: &mut [[f32; crate::reverb::REVERB_BLOCK]; 2],
        swapping: bool,
        frames: usize,
        offline: bool,
        jobs: Option<&mut JoinGuard<'_>>,
    ) {
        let [left, right] = &mut self.blocks[bus];
        let (left, right) = (&mut left[..frames], &mut right[..frames]);
        if self.pooled & (1 << bus) != 0 {
            // The job rendered the blocks, and the boxes come back.
            let Some(jobs) = jobs else { return };
            let job = jobs.job(JobKind::Instrument, bus);
            left.copy_from_slice(&job.block[0][..frames]);
            right.copy_from_slice(&job.block[1][..frames]);
            *slot = job.boxes[0].take();
            if let Some(old) = job.leaving[0].take() {
                for (output, block) in job.leaving_block.iter().zip(leaving_block) {
                    block[..frames].copy_from_slice(&output[..frames]);
                }
                *leaving = Some(old);
            }
            return;
        }
        let Some(instrument) = slot else { return };
        // An offline render reads faster than real time, so it waits for the
        // block before it collects it.
        if offline {
            instrument.flush(frames);
        }
        instrument.collect(left, right);
        if let Some(leaving) = leaving.as_deref_mut().filter(|_| swapping) {
            render_leaving_insert(leaving, None, leaving_block, frames, offline);
        }
    }

    /// Takes the block of the instrument on `bus`, `frames` frames from the
    /// frame `first` on, through the fades of a swap, then the level, the
    /// filters and the place of its last note, and writes its sends. The
    /// instrument goes on to the effects of `chain`, or with no `chain` to
    /// its orbit. Gives true for a silent block.
    #[allow(clippy::too_many_arguments)]
    fn run(
        &mut self,
        bus: usize,
        key: crate::insert::InsertKey,
        first: u64,
        frames: usize,
        sample_rate: u32,
        mix: &mut InsertMix,
        leaving: &[[f32; crate::reverb::REVERB_BLOCK]; 2],
        fade_from: u64,
        chain: Option<InstrumentChain<'_>>,
    ) -> bool {
        let through_effect = chain.is_some();
        let tail = chain.as_ref().is_some_and(|chain| chain.sounds);
        let mut room = chain.and_then(|chain| chain.room);
        let (gain, filters) = (&mut self.gains[bus], &mut self.filters[bus]);
        let (mods, changes) = (&self.mods, &mut self.changes);
        let reverb_sends = &mut self.reverb_sends[bus];
        let delay_sends = &mut self.delay_sends[bus];
        let levels = &mut self.levels[bus];
        let feeds = &mut self.feeds;
        let [left, right] = &mut self.blocks[bus];
        let (left, right) = (&mut left[..frames], &mut right[..frames]);
        let mut silent = settle_insert_block(left, right);
        // A forced release fades the instrument out.
        if mix.active.is_moving() || mix.active.target() == 0.0 {
            for (left, right) in left.iter_mut().zip(right.iter_mut()) {
                let level = mix.active.next();
                *left *= level;
                *right *= level;
            }
        }
        let swapping = mix.leaving.is_moving();
        if swapping {
            // The instrument that leaves fades out under the new one.
            let [old_left, old_right] = leaving;
            for (i, (left, right)) in left.iter_mut().zip(right.iter_mut()).enumerate() {
                let level = mix.leaving.next();
                *left += old_left[i] * level;
                *right += old_right[i] * level;
            }
        }
        // In a swap the level, the place and the sends move from those of the
        // instrument that leaves.
        if gain.key != key && !swapping {
            *gain = InstrumentGain::default();
            *filters = [FilterChain::default(); 2];
        }
        let applied = changes.partition_point(|change| (change.bus, change.frame) < (bus, first));
        let mut taken = applied;
        for (i, (left, right)) in left.iter_mut().zip(right.iter_mut()).enumerate() {
            let frame = first + i as u64;
            while let Some(change) = changes.get(taken)
                && change.bus == bus
                && change.frame <= frame
            {
                if change.value.key == key {
                    gain.take(filters, change.value, swapping, tail, sample_rate);
                }
                taken += 1;
            }
            let mut sounds = left.abs() >= INSERT_SILENCE || right.abs() >= INSERT_SILENCE;
            if frame >= fade_from {
                let fade = ScalarBackend::insert_fade(fade_from, frame, sample_rate);
                *left *= fade;
                *right *= fade;
            }
            let adds = gain.moved.next(
                mods.at(bus, i),
                gain.quiet < INSERT_QUIET_FRAMES,
                sample_rate,
            );
            let mut level = gain.gain.next() * (1.0 + adds.gain);
            let postgain = gain.postgain.next() * (1.0 + adds.postgain);
            let reverb_wet = (gain.reverb_wet.next() + adds.reverb).max(0.0);
            let delay_wet = (gain.delay_wet.next() + adds.delay).max(0.0);
            let dry = gain.dry.next() + adds.dry;
            // A pan in a move to the middle is still a pan.
            let panned = gain.pan.is_some() || gain.pan_at.is_moving();
            let mut pan = gain.pan_at.next() * 2.0 - 1.0;
            if adds.pan != 0.0 {
                pan = (pan + adds.pan).clamp(-1.0, 1.0);
            }
            let cutoff = gain.cutoff.next();
            if gain.cutoff.binding != 0 {
                for filter in &mut *filters {
                    filter.set_lowpass_frequency(cutoff);
                }
            }
            let resonance = gain.resonance.next();
            if gain.resonance.binding != 0 {
                for filter in &mut *filters {
                    filter.set_lowpass_q(resonance);
                }
            }
            if filters[0].is_active() || panned {
                let elapsed = frame.saturating_sub(gain.onset) as f32 / sample_rate as f32;
                *left = filters[0].process_modulated(
                    *left * level,
                    elapsed,
                    gain.duration_secs,
                    adds.filter_hz,
                    adds.filter_q,
                );
                *right = filters[1].process_modulated(
                    *right * level,
                    elapsed,
                    gain.duration_secs,
                    adds.filter_hz,
                    adds.filter_q,
                );
                if panned {
                    (*left, *right) = stereo_pan(*left, *right, pan);
                }
                silent &= left.abs() < INSERT_SILENCE && right.abs() < INSERT_SILENCE;
                // A filter rings after the end of its input.
                sounds |= left.abs() >= INSERT_SILENCE || right.abs() >= INSERT_SILENCE;
                level = 1.0;
            }
            gain.quiet = if sounds {
                0
            } else {
                gain.quiet.saturating_add(1)
            };
            let send_left = entering(*left * (level * postgain));
            let send_right = entering(*right * (level * postgain));
            if gain.bus_send.feeds() {
                for (bus, level) in gain.bus_send.next() {
                    if let Some(bus) = bus {
                        let (left, right) = (send_left * level, send_right * level);
                        feeds.add(bus, i, entering(left), entering(right));
                    }
                }
            }
            // The room takes the sends in front of the effects, with no post gain:
            // the chain applies it after them. The sends of the instrument move
            // from note to note, so the part the room holds takes them, also the
            // ramp of a note with no send.
            let input = [entering(*left * level), entering(*right * level)];
            match room
                .as_deref_mut()
                .filter(|room| room.reverb.is_some() || room.custom.active())
            {
                Some(room) => {
                    room.reverb_send[0][i] += input[0] * reverb_wet;
                    room.reverb_send[1][i] += input[1] * reverb_wet;
                    reverb_sends[0][i] = 0.0;
                    reverb_sends[1][i] = 0.0;
                }
                None => {
                    reverb_sends[0][i] = send_left * reverb_wet;
                    reverb_sends[1][i] = send_right * reverb_wet;
                }
            }
            match room.as_deref_mut().and_then(|room| room.delay.as_mut()) {
                Some(line) => {
                    line.block.input[0][i] += input[0] * delay_wet;
                    line.block.input[1][i] += input[1] * delay_wet;
                    delay_sends[0][i] = 0.0;
                    delay_sends[1][i] = 0.0;
                }
                None => {
                    delay_sends[0][i] = send_left * delay_wet;
                    delay_sends[1][i] = send_right * delay_wet;
                }
            }
            if through_effect {
                levels[i] = postgain;
            } else {
                level *= postgain;
            }
            *left *= level;
            *right *= level;
            *left *= dry;
            *right *= dry;
        }
        // An applied change leaves the list.
        changes.drain(applied..taken);
        silent
    }

    /// Gives the level of the instrument on `bus` to its chain, where it
    /// counts in `blocks`, the levels of `frames` frames.
    pub(super) fn level_chain(
        &self,
        bus: usize,
        frames: usize,
        chain: &mut InsertPostgain,
        blocks: &mut [f32; crate::reverb::REVERB_BLOCK],
    ) {
        blocks[..frames].copy_from_slice(&self.levels[bus][..frames]);
        chain.value = blocks[frames - 1];
        chain.applied = chain.value;
    }
}

impl<'a> InstrumentChain<'a> {
    pub(super) fn new(room: Option<&'a mut ChainRoom>, level: &InsertPostgain) -> Self {
        Self {
            room,
            sounds: level.sounds(),
        }
    }
}

impl Default for InsertMix {
    fn default() -> Self {
        Self {
            active: crate::live_control::Ramp::new(0, 1.0),
            leaving: crate::live_control::Ramp::new(0, 0.0),
        }
    }
}

impl InsertMix {
    /// True while a level of the slot moves.
    pub(crate) fn moving(&self) -> bool {
        self.active.is_moving() || self.leaving.is_moving()
    }

    /// True when the active copy rests at the level 0, until its stage
    /// leaves the order.
    pub(crate) fn out(&self) -> bool {
        !self.active.is_moving() && self.active.target() == 0.0
    }
}

impl ChainRoom {
    /// The room of `chain`, made off the callback: with `reverb` when its
    /// notes send to a reverb, and with a delay line of one second at
    /// `delay`, a sample rate, when they send to a delay. `serial` is the
    /// number the producer gives the box.
    pub(crate) fn new(
        chain: u64,
        serial: u64,
        reverb: Option<Box<crate::reverb::OrbitReverb>>,
        delay: Option<u32>,
    ) -> Self {
        Self {
            chain,
            serial,
            returned: ChainRoomReturn::Merged,
            custom: Default::default(),
            reverb,
            reverb_send: [[0.0; crate::reverb::REVERB_BLOCK]; 2],
            delay: delay.map(OrbitDelay::line),
            refused: None,
        }
    }

    #[cfg_attr(not(feature = "device-audio"), allow(dead_code))]
    pub(crate) fn chain(&self) -> u64 {
        self.chain
    }

    /// The number of the last box the room took parts from. The producer
    /// knows from it which of its boxes came back.
    #[cfg_attr(not(feature = "device-audio"), allow(dead_code))]
    pub(crate) fn serial(&self) -> u64 {
        self.serial
    }

    #[cfg_attr(not(feature = "device-audio"), allow(dead_code))]
    pub(crate) fn returned(&self) -> ChainRoomReturn {
        self.returned
    }

    /// The box of a room the callback does not take, on its way back.
    pub(crate) fn refuse(mut room: Box<Self>) -> Box<Self> {
        room.returned = ChainRoomReturn::Refused;
        room
    }

    /// The memory of a delay line of a room at `sample_rate`, in bytes.
    #[cfg_attr(not(feature = "device-audio"), allow(dead_code))]
    pub(crate) fn delay_bytes(sample_rate: u32) -> usize {
        OrbitDelay::line_bytes(sample_rate)
    }

    /// Whether rooms that hold `resident` bytes stay within `budget` when a
    /// part of `freed` bytes leaves them and a part of `added` bytes comes in:
    /// see [`super::MAX_CHAIN_ROOM_BYTES`].
    pub(crate) fn fits(resident: usize, freed: usize, added: usize, budget: usize) -> bool {
        resident.saturating_sub(freed).saturating_add(added) <= budget
    }

    /// The memory of the reverb and the delay line of the room, in bytes.
    pub(crate) fn bytes(&self) -> usize {
        let reverb = self
            .reverb
            .as_ref()
            .map_or(0, |reverb| reverb.approx_bytes());
        let delay = self.delay.as_ref().map_or(0, |delay| {
            std::mem::size_of_val(&*delay.left) + std::mem::size_of_val(&*delay.right)
        });
        reverb + delay
    }

    /// Whether the room can still give a sample other than zero with no
    /// more sends: its reverb rings, or its delay line holds energy.
    pub(super) fn rings(&self) -> bool {
        self.custom.rings()
            || self.reverb.as_ref().is_some_and(|reverb| reverb.rings())
            || self.delay.as_ref().is_some_and(OrbitDelay::rings)
    }

    /// Empties the sends of the first `frames` of the sub-block.
    pub(super) fn clear_sends(&mut self, frames: usize) {
        for channel in &mut self.reverb_send {
            channel[..frames].fill(0.0);
        }
        if let Some(delay) = self.delay.as_mut() {
            delay.block.clear(frames);
        }
    }

    /// Runs the delay and the reverb of the room on the sends of the
    /// sub-block of `frames`, and adds their output to `block`, the input of
    /// the effects of the chain. The silence of the room must not wake the
    /// effects: a delay line with no energy and no send does not run, and
    /// echoes below the silence floor add nothing. The line keeps such
    /// cells until it writes them again, a second later, and their echoes
    /// go round in the meantime. The reverb gives exact zeros once idle.
    pub(super) fn run(
        &mut self,
        block: &mut [[f32; crate::reverb::REVERB_BLOCK]; 2],
        frames: usize,
        sample_rate: u32,
        pool: &mut crate::live_ir::IrPool,
    ) {
        let [left, right] = block;
        let (left, right) = (&mut left[..frames], &mut right[..frames]);
        if let Some(delay) = self.delay.as_mut().filter(|delay| delay.active) {
            let sent = (delay.block.input.iter())
                .flat_map(|channel| &channel[..frames])
                .any(|send| *send != 0.0);
            if delay.energized != 0 || sent {
                let mut echoes = [[0.0f32; crate::reverb::REVERB_BLOCK]; 2];
                let [echo_left, echo_right] = &mut echoes;
                delay.run_block(
                    &mut echo_left[..frames],
                    &mut echo_right[..frames],
                    sample_rate,
                );
                let audible = (echoes.iter())
                    .flat_map(|channel| &channel[..frames])
                    .any(|echo| echo.abs() > OrbitDelay::SILENCE_FLOOR);
                if audible {
                    for (out, echoes) in [&mut *left, &mut *right].into_iter().zip(&echoes) {
                        for (out, echo) in out.iter_mut().zip(echoes) {
                            *out += *echo;
                        }
                    }
                }
            }
        }
        self.custom.process(
            pool,
            self.reverb.as_deref_mut(),
            &self.reverb_send,
            left,
            right,
        );
    }

    /// Drops the tails of the room, as a reset of the clock drops those of
    /// the orbits.
    pub(super) fn reset(&mut self) {
        if let Some(reverb) = self.reverb.as_mut() {
            reverb.reset();
        }
        // An inactive line is silent already: see `reset_at`.
        if let Some(delay) = self.delay.as_mut().filter(|delay| delay.active) {
            delay.left.fill(0.0);
            delay.right.fill(0.0);
            delay.active = false;
            delay.energized = 0;
        }
    }
}

/// What an offline render needs to make the room of a chain at a note: the
/// sounds of a custom impulse response, the rate, the kernels and the
/// budget of the rooms.
pub(super) struct InlineRoom<'a> {
    pub(super) bank: &'a SampleBank,
    pub(super) sample_rate: u32,
    pub(super) dispatch: DspDispatch,
    pub(super) budget: usize,
}

/// Whether the room of the chain on `bus` takes the reverb send of a note
/// of `chain` that asks for the reverb `wanted`. A live room takes it when
/// it holds a reverb. An offline render, with `inline`, gives the chain a
/// room with a reverb for `wanted`, when the room holds no reverb or
/// another one and the rooms stay within the budget.
pub(super) fn chain_room_takes_reverb(
    rooms: &mut [Option<Box<ChainRoom>>],
    bus: usize,
    chain: u64,
    wanted: crate::reverb::ReverbParams,
    inline: Option<&InlineRoom<'_>>,
) -> bool {
    let Some(inline) = inline else {
        return rooms[bus]
            .as_ref()
            .is_some_and(|room| room.reverb.is_some());
    };
    let held = |room: &ChainRoom| room.reverb.as_ref().map(|reverb| reverb.params());
    if rooms[bus].as_deref().and_then(held) == Some(wanted) {
        return true;
    }
    let resident: usize = rooms.iter().flatten().map(|room| room.bytes()).sum();
    let room = rooms[bus].get_or_insert_with(|| Box::new(ChainRoom::new(chain, 0, None, None)));
    let freed = room
        .reverb
        .as_ref()
        .map_or(0, |reverb| reverb.approx_bytes());
    let fits = |bytes: usize| ChainRoom::fits(resident, freed, bytes, inline.budget);
    if let Some((refused, bytes)) = room.refused
        && refused == wanted
        && !fits(bytes)
    {
        return false;
    }
    let reverb = inline_reverb(inline.sample_rate, wanted, inline.bank, inline.dispatch);
    let bytes = reverb.approx_bytes();
    if !fits(bytes) {
        room.refused = Some((wanted, bytes));
        return false;
    }
    room.refused = None;
    room.reverb = Some(Box::new(reverb));
    true
}

/// The delay line of the room of the chain on `bus`, for a note of `chain`
/// that sends to a delay. A live room gives the line it holds. An offline
/// render, with `inline`, gives the chain a room with a line when the rooms
/// stay within the budget.
pub(super) fn chain_room_delay<'a>(
    rooms: &'a mut [Option<Box<ChainRoom>>],
    bus: usize,
    chain: u64,
    inline: Option<&InlineRoom<'_>>,
) -> Option<&'a mut OrbitDelay> {
    if let Some(inline) = inline
        && rooms[bus].as_ref().is_none_or(|room| room.delay.is_none())
    {
        let resident: usize = rooms.iter().flatten().map(|room| room.bytes()).sum();
        let bytes = OrbitDelay::line_bytes(inline.sample_rate);
        if ChainRoom::fits(resident, 0, bytes, inline.budget) {
            let room =
                rooms[bus].get_or_insert_with(|| Box::new(ChainRoom::new(chain, 0, None, None)));
            room.delay = Some(OrbitDelay::line(inline.sample_rate));
        }
    }
    rooms[bus].as_deref_mut()?.delay.as_mut()
}

impl ScalarBackend {
    pub(super) fn init_insert_pool(&mut self) {
        if self.orbit_inserts.is_empty() {
            self.orbit_inserts = (0..crate::insert::INSERT_SLOTS).map(|_| None).collect();
            self.prepared_inserts = (0..crate::insert::INSERT_SLOTS).map(|_| None).collect();
            self.leaving_inserts = (0..crate::insert::INSERT_SLOTS).map(|_| None).collect();
            self.retired_inserts = Vec::with_capacity(crate::insert::INSERT_SLOTS * 3);
            self.insert_chains = vec![None; crate::insert::MAX_INSERT_BUSES];
            self.insert_last_used = vec![0; crate::insert::MAX_INSERT_BUSES];
            self.insert_named = vec![u64::MAX; crate::insert::MAX_INSERT_BUSES];
            self.insert_fade_from = vec![u64::MAX; crate::insert::MAX_INSERT_BUSES];
            self.insert_leads = vec![0; crate::insert::MAX_INSERT_BUSES];
            self.insert_serviced = ServicedMarks::new();
            self.insert_clocks = vec![None; crate::insert::INSERT_SLOTS];
            self.chain_rooms = (0..crate::insert::MAX_INSERT_BUSES).map(|_| None).collect();
            self.retired_chain_rooms = Vec::with_capacity(crate::insert::MAX_INSERT_BUSES);
        }
    }

    /// Names the chains the playing score has. A named chain keeps its
    /// inserts through each silence: an insert with no input sleeps, and
    /// the next note wakes the same insert. A chain with no name leaves
    /// after its tail, [`INSERT_IDLE_SECONDS`] at most.
    ///
    /// `list` is the number of the list, above 0. With no list, each chain
    /// leaves after [`INSERT_IDLE_SECONDS`] with no use.
    pub fn set_named_insert_chains(&mut self, list: u64, named: &[u64]) {
        self.init_insert_pool();
        self.insert_named_list = list;
        for (at, slot) in self.insert_named.iter_mut().enumerate() {
            *slot = named.get(at).copied().unwrap_or(u64::MAX);
        }
    }

    /// The number of the list of [`Self::set_named_insert_chains`].
    pub fn named_insert_list(&self) -> u64 {
        self.insert_named_list
    }

    /// The level of a chain in its fade, at one frame.
    #[inline]
    pub(super) fn insert_fade(from: u64, frame: u64, sample_rate: u32) -> f32 {
        let past = frame.saturating_sub(from) as f32;
        (1.0 - past / (CUT_FADE_SECS * sample_rate as f32)).max(0.0)
    }

    /// Install a logical slot. The caller frees displaced or refused copies.
    pub fn install_insert(
        &mut self,
        slot: crate::insert::InsertSlot,
        insert: Box<dyn crate::insert::OrbitInsert>,
    ) -> Option<Box<dyn crate::insert::OrbitInsert>> {
        self.init_insert_pool();
        let Some(bus) = self.claim_bus(slot) else {
            return Some(insert);
        };
        self.orbit_inserts[slot.physical(bus)].replace(insert)
    }

    /// A live copy waits for a matching accepted onset before replacing one.
    /// A copy of the key of a serviced mark takes the active place at once
    /// and fades in from silence, and the mark ends with the fade: see
    /// [`Self::release_insert`]. It plays on from the clock of the last
    /// note of the slot. The caller frees a displaced or refused copy.
    pub fn prepare_insert(
        &mut self,
        slot: crate::insert::InsertSlot,
        mut insert: Box<dyn crate::insert::OrbitInsert>,
    ) -> Option<Box<dyn crate::insert::OrbitInsert>> {
        let Some(bus) = self.claim_bus(slot) else {
            return Some(insert);
        };
        let at = slot.physical(bus);
        let serviced = self.insert_serviced.get(at);
        if self.orbit_inserts[at].is_none() && serviced.is_some_and(|(key, _)| key == insert.key())
        {
            let active = &mut self.insert_mixes[at].active;
            *active = crate::live_control::Ramp::new(0, 1.0);
            active.declick_from(crate::live_control::Ramp::new(0, 0.0), self.sample_rate);
            self.insert_fading |= 1u64 << bus;
            self.insert_idle_frames[at] = 0;
            if let Some(clock) = self.insert_clocks[at] {
                clock.sync(insert.as_mut(), self.frame, self.sample_rate);
            }
            return self.orbit_inserts[at].replace(insert);
        }
        self.prepared_inserts[at].replace(insert)
    }

    /// The bus of the chain of `slot`, in use now. With no free bus the
    /// copy is a refusal, and a chain the host names waits for the bus of a
    /// chain it does not name: see [`Self::reclaim_insert_chains`].
    fn claim_bus(&mut self, slot: crate::insert::InsertSlot) -> Option<usize> {
        self.has_any_inserts = true;
        let bus = slot
            .is_valid()
            .then(|| claim_insert_bus(&mut self.insert_chains, slot.chain))
            .flatten();
        match bus {
            Some(bus) => self.insert_last_used[bus] = self.frame,
            None => {
                self.insert_refusals += 1;
                self.insert_bus_wanted |=
                    slot.is_valid() && self.insert_named.contains(&slot.chain);
            }
        }
        bus
    }

    pub(crate) fn take_retired_insert(&mut self) -> Option<Box<dyn crate::insert::OrbitInsert>> {
        self.retired_inserts.pop()
    }

    /// Takes the room of a chain, made off the callback: see [`ChainRoom`].
    /// The room claims the bus of its chain. A chain that holds a room
    /// already keeps that room with its delay line and takes the new reverb,
    /// so a new reverb ends the tail of the reverb only. The box then goes
    /// back with the parts the room gave up or did not need. With no free
    /// bus the box goes back whole. Allocates and frees nothing: the caller
    /// frees a box that comes back.
    pub(crate) fn install_chain_room(
        &mut self,
        mut room: Box<ChainRoom>,
    ) -> Option<Box<ChainRoom>> {
        self.init_insert_pool();
        let Some(bus) = self.claim_bus(crate::insert::instrument_slot(room.chain)) else {
            return Some(ChainRoom::refuse(room));
        };
        if let Some(reverb) = room.reverb.as_mut() {
            reverb.set_dispatch(self.dispatch);
        }
        let Some(held) = self.chain_rooms[bus].as_mut() else {
            self.chain_rooms[bus] = Some(room);
            return None;
        };
        if room.reverb.is_some() {
            std::mem::swap(&mut held.reverb, &mut room.reverb);
        }
        if held.delay.is_none() {
            std::mem::swap(&mut held.delay, &mut room.delay);
        }
        held.serial = room.serial;
        room.returned = ChainRoomReturn::Merged;
        Some(room)
    }

    /// A room of a chain that left its bus, for the producer to free.
    pub(crate) fn take_retired_chain_room(&mut self) -> Option<Box<ChainRoom>> {
        self.retired_chain_rooms.pop()
    }

    /// Takes each copy the backend holds: the active, the waiting, the
    /// leaving and the retired copies. A closed output gives them to the
    /// producer, which frees them.
    #[cfg(feature = "device-audio")]
    pub(crate) fn take_inserts(
        &mut self,
    ) -> impl Iterator<Item = Box<dyn crate::insert::OrbitInsert>> {
        self.orbit_inserts
            .iter_mut()
            .chain(&mut self.prepared_inserts)
            .chain(&mut self.leaving_inserts)
            .filter_map(Option::take)
            .chain(self.retired_inserts.drain(..))
    }

    /// The insert a logical slot currently holds.
    pub fn orbit_insert_key(
        &self,
        slot: crate::insert::InsertSlot,
    ) -> Option<crate::insert::InsertKey> {
        if !slot.is_valid() {
            return None;
        }
        let bus = self
            .insert_chains
            .iter()
            .position(|chain| *chain == Some(slot.chain))?;
        self.orbit_inserts
            .get(slot.physical(bus))?
            .as_ref()
            .map(|insert| insert.key())
    }

    /// The copies and the notes of a chain that found no free bus.
    pub fn insert_refusals(&self) -> u64 {
        self.insert_refusals
    }

    /// The largest output lead of the newest note of a chain: the frames a
    /// note of the chains starts before its output.
    pub(crate) fn largest_insert_lead(&self) -> u32 {
        self.insert_leads.iter().copied().max().unwrap_or(0)
    }

    /// The level changes and the instrument gain changes that a full list
    /// applied at once, before the output of their notes: see `LevelChange`
    /// and `InstrumentGainChange`. A note whose post gain moves on a chain
    /// with latency, and that finds no level line, counts too: see
    /// [`SendLines`].
    pub fn early_level_changes(&self) -> u64 {
        self.early_level_changes
    }

    /// Takes the send lines of the notes of chains with latency: see
    /// [`SendLines`]. The lines take each send the lines before still hold,
    /// and the lines before go back for the caller to free. Lines that reach
    /// no further than the lines held now go back unused, so a send never
    /// waits past the reach of the lines. Allocates and frees nothing.
    pub fn install_send_lines(&mut self, mut lines: Box<SendLines>) -> Option<Box<SendLines>> {
        match self.send_lines.take() {
            Some(held) if held.reach() >= lines.reach() => {
                self.send_lines = Some(held);
                Some(lines)
            }
            Some(held) => {
                lines.take_in_flight(&held, self.frame);
                self.send_lines = Some(lines);
                Some(held)
            }
            None => {
                self.send_lines = Some(lines);
                None
            }
        }
    }

    /// The notes whose reverb and delay sends went in at once, before the
    /// output of the note: see [`SendLines`].
    pub fn early_sends(&self) -> u64 {
        self.early_sends
    }

    /// Gives the bus of a chain back, and its inserts to the host.
    ///
    /// ```text
    ///   the host names the chain     it stays, and sleeps when silent
    ///   no name                      it leaves after 1 s of silence,
    ///                                or after 30 s and a fade
    ///   no list, or no bus is free   it leaves after 30 s with no use
    /// ```
    ///
    /// An offline render names each chain. The chain of an orbit that a
    /// full list leaves out has the rule of no list. A chain the host names
    /// that finds no free bus takes the bus of the chain with no name and
    /// the oldest use: see [`Self::fade_for_named_chain`].
    pub(super) fn reclaim_insert_chains(&mut self) {
        let limit = self.sample_rate.saturating_mul(INSERT_IDLE_SECONDS);
        let quiet = self.sample_rate.saturating_mul(INSERT_QUIET_SECONDS);
        let fade = (CUT_FADE_SECS * self.sample_rate as f32) as u64;
        let listed = self.mode == RenderMode::Offline || self.insert_named_list != 0;
        let full = !self.insert_named.contains(&u64::MAX);
        // With no list, or with no free bus, a chain with no use for a long
        // time gives its bus back, named or not.
        let by_use = !listed || self.insert_chains.iter().all(Option::is_some);
        for bus in 0..self.insert_chains.len() {
            let Some(chain) = self.insert_chains[bus] else {
                continue;
            };
            let in_list = self.insert_named.contains(&chain);
            // A full list leaves out the chain of an orbit until the next
            // Csound note of the orbit. Such a chain keeps the rule of no
            // list, so a plugin chain does not take its bus.
            let unlisted = full && !in_list && chain < MAX_ORBITS as u64;
            let named = !listed || self.mode == RenderMode::Offline || in_list || unlisted;
            let by_use = by_use || unlisted;
            let unused = self.frame.saturating_sub(self.insert_last_used[bus]) >= u64::from(limit);
            // Only the rule by use takes a named chain, and only after the
            // limit: most turns end here.
            if named && !(by_use && unused) {
                self.insert_fade_from[bus] = u64::MAX;
                continue;
            }
            let held = self
                .voices
                .iter()
                .any(|voice| voice.route.bus() == Some(bus))
                || self
                    .pending
                    .slots
                    .iter()
                    .filter_map(|slot| slot.event.as_ref())
                    .any(|event| {
                        (event.controls.instrument.is_some()
                            || event.controls.effects.iter().any(Option::is_some))
                            && event.controls.insert_chain() == chain
                    });
            if held {
                // A chain in its fade goes on with the fade, and leaves once
                // no note holds it.
                if self.insert_fade_from[bus] > self.frame {
                    self.insert_fade_from[bus] = u64::MAX;
                }
                continue;
            }
            // True when each insert the chain uses was silent for `frames`.
            let silent_for = |frames: u32, awake: bool| {
                (0..=crate::insert::EFFECT_CHAIN).all(|stage| {
                    let slot = stage * crate::insert::MAX_INSERT_BUSES + bus;
                    let used = stage == crate::insert::EFFECT_CHAIN
                        || self.effect_order[bus].contains(&(stage as u8));
                    self.orbit_inserts[slot].as_ref().is_none_or(|insert| {
                        !(awake && insert.busy())
                            && (!used || self.insert_idle_frames[slot] >= frames)
                    })
                })
            };
            let mut leaves = by_use && unused && silent_for(limit, true);
            if !leaves && !named {
                // The chain has no note now. Its tail has the time of the
                // limit, then a fade.
                if self.insert_fade_from[bus] == u64::MAX {
                    self.insert_fade_from[bus] = self.frame.saturating_add(u64::from(limit));
                }
                let faded = self.frame >= self.insert_fade_from[bus].saturating_add(fade);
                // A chain with a new insert has a moment for its name and
                // its first note.
                let settled =
                    self.frame.saturating_sub(self.insert_last_used[bus]) >= u64::from(quiet);
                leaves = faded || (settled && silent_for(quiet, false));
            }
            // Each copy of the chain needs a place in the list of the copies
            // that go back.
            let copies = || -> usize {
                let stages = 0..=crate::insert::EFFECT_CHAIN;
                let slots = stages.map(|stage| stage * crate::insert::MAX_INSERT_BUSES + bus);
                let copies = slots.map(|slot| {
                    usize::from(self.orbit_inserts[slot].is_some())
                        + usize::from(self.prepared_inserts[slot].is_some())
                        + usize::from(self.leaving_inserts[slot].is_some())
                });
                copies.sum()
            };
            // The room of the chain needs a place in its list too.
            let rooms_full = self.chain_rooms[bus].is_some()
                && self.retired_chain_rooms.len() == self.retired_chain_rooms.capacity();
            if !leaves
                || self.retired_inserts.len() + copies() > self.retired_inserts.capacity()
                || rooms_full
            {
                continue;
            }
            if let Some(mut room) = self.chain_rooms[bus].take() {
                room.custom.reset(&mut self.ir_pool);
                room.returned = ChainRoomReturn::Released;
                self.retired_chain_rooms.push(room);
            }
            for stage in 0..=crate::insert::EFFECT_CHAIN {
                let slot = stage * crate::insert::MAX_INSERT_BUSES + bus;
                if let Some(insert) = self.orbit_inserts[slot].take() {
                    self.retired_inserts.push(insert);
                }
                if let Some(insert) = self.prepared_inserts[slot].take() {
                    self.retired_inserts.push(insert);
                }
                if let Some(insert) = self.leaving_inserts[slot].take() {
                    self.retired_inserts.push(insert);
                }
                self.insert_mixes[slot] = InsertMix::default();
                self.insert_idle_frames[slot] = 0;
                self.insert_serviced.clear(slot);
            }
            self.insert_chains[bus] = None;
            self.insert_fade_from[bus] = u64::MAX;
            self.effect_order[bus] = [crate::insert::NO_STAGE; crate::insert::EFFECT_CHAIN];
            self.insert_generations[bus] = 0;
            self.insert_fading &= !(1u64 << bus);
            self.instrument_to_effect[bus] = false;
            self.instrument_outputs.gains[bus] = InstrumentGain::default();
            self.instrument_outputs.filters[bus] = [FilterChain::default(); 2];
            self.insert_postgains[bus] = InsertPostgain::default();
            self.insert_leads[bus] = 0;
            // A level change or an instrument gain change the chain owed goes
            // with it, and does not reach the next chain of the bus.
            self.level_changes.retain(|change| change.bus != bus);
            self.instrument_outputs
                .changes
                .retain(|change| change.bus != bus);
        }
        if std::mem::take(&mut self.insert_bus_wanted) {
            self.fade_for_named_chain();
        }
    }

    /// Starts the fade of the chain with no name and the oldest use, for a
    /// chain the host names that found no free bus. A note with no chain of
    /// its own plays on the chain of its orbit, and such a chain keeps its
    /// bus. Each voice of the chain and each note of its instrument end with
    /// the fade. The bus is free after the fade: see
    /// [`Self::reclaim_insert_chains`].
    fn fade_for_named_chain(&mut self) {
        let from = self.frame;
        // A free bus, or a chain in its fade now, gives a bus soon.
        let fading = self.insert_fade_from.iter().any(|at| *at <= from);
        if fading || self.insert_chains.contains(&None) {
            return;
        }
        let chains = self.insert_chains.iter().enumerate();
        // The chain of an orbit has a number below MAX_ORBITS.
        let unnamed = chains.filter(|(_, chain)| {
            chain.is_some_and(|chain| {
                chain >= MAX_ORBITS as u64 && !self.insert_named.contains(&chain)
            })
        });
        let Some((bus, _)) = unnamed.min_by_key(|(bus, _)| self.insert_last_used[*bus]) else {
            return;
        };
        self.insert_fade_from[bus] = from;
        for voice in self.voices.iter_mut() {
            if voice.route.bus() == Some(bus) {
                voice
                    .end
                    .cut(from, CUT_FADE_SECS, voice.start_frame, self.sample_rate);
            }
        }
        let instrument = crate::insert::EFFECT_CHAIN * crate::insert::MAX_INSERT_BUSES + bus;
        if let Some(instrument) = &mut self.orbit_inserts[instrument] {
            instrument.cut_notes(0);
        }
    }

    /// Ends each fade that is over. The copy in a leaving place goes back. A
    /// stage at the level 0 leaves the order, and on a chain of its own its
    /// copy goes back too. On the chain of an orbit the copy sleeps in its
    /// slot. A copy with no place in the list of the copies that go back
    /// waits for the next segment, and its chain stays in the fading set.
    /// At the end of the fade of a forced release the copy goes back on
    /// each chain: a serviced stage keeps its place in the order, and an
    /// instrument loses its level and its filters. A copy that faded in on
    /// a serviced stage ends the mark.
    pub(super) fn finish_insert_fades(&mut self) {
        let mut buses = self.insert_fading;
        while buses != 0 {
            let bus = buses.trailing_zeros() as usize;
            buses &= buses - 1;
            // The chain of an orbit has a number below MAX_ORBITS.
            let own = self.insert_chains[bus].is_some_and(|chain| chain >= MAX_ORBITS as u64);
            let mut ended = true;
            for stage in 0..=crate::insert::EFFECT_CHAIN {
                let slot = stage * crate::insert::MAX_INSERT_BUSES + bus;
                let full = self.retired_inserts.len() == self.retired_inserts.capacity();
                if self.insert_mixes[slot].moving()
                    || (full && self.leaving_inserts[slot].is_some())
                {
                    ended = false;
                    continue;
                }
                if let Some(leaving) = self.leaving_inserts[slot].take() {
                    self.retired_inserts.push(leaving);
                }
                let held = self.orbit_inserts[slot].is_some();
                if self.insert_mixes[slot].active.target() != 0.0 {
                    if held {
                        self.insert_serviced.clear(slot);
                    }
                    continue;
                }
                let instrument = stage == crate::insert::EFFECT_CHAIN;
                let serviced = self.insert_serviced.is_marked(slot);
                if instrument || (serviced && held) {
                    if self.retired_inserts.len() == self.retired_inserts.capacity() {
                        ended = false;
                        continue;
                    }
                    if let Some(insert) = self.orbit_inserts[slot].take() {
                        self.retired_inserts.push(insert);
                    }
                    self.insert_idle_frames[slot] = 0;
                    self.insert_mixes[slot] = InsertMix::default();
                    if instrument {
                        self.instrument_outputs.gains[bus] = InstrumentGain::default();
                        self.instrument_outputs.filters[bus] = [FilterChain::default(); 2];
                    }
                    continue;
                }
                self.insert_serviced.clear(slot);
                if own && self.orbit_inserts[slot].is_some() {
                    if self.retired_inserts.len() == self.retired_inserts.capacity() {
                        ended = false;
                        continue;
                    }
                    if let Some(insert) = self.orbit_inserts[slot].take() {
                        self.retired_inserts.push(insert);
                    }
                    self.insert_idle_frames[slot] = 0;
                }
                leave_order(&mut self.effect_order[bus], stage as u8);
                self.insert_mixes[slot] = InsertMix::default();
            }
            if ended {
                self.insert_fading &= !(1u64 << bus);
            }
        }
    }

    /// Gives back the copy with `key` in `slot`, a copy the score no longer
    /// has. A copy that waits for its first note goes back. The active copy
    /// goes back when it is not busy and its stage is not heard: an effect
    /// stage leaves the order, and an instrument loses its level and its
    /// filters. An effect stage is heard while its chain sounds, and while a
    /// voice goes through the chain, also in a silence of its note. Else the
    /// copy stays, and the output asks again later. A copy with no place in
    /// the list of the copies that go back stays too. A `stopped` output past
    /// its stop ramp makes no sound, so its active copy goes back also when
    /// it is busy or heard, with no mark.
    ///
    /// A `forced` release takes a busy or heard copy too. The copy fades out
    /// in 5 ms, then goes back. An effect stage fades to silence, not to its
    /// input, and keeps its place in the order: the slot takes a serviced
    /// mark with the key and the frame. Until a copy of that key comes back
    /// the stage writes silence, and a note of the stage counts as served
    /// with no copy. A mark with no copy ends 500 ms after its frame, and the
    /// stage then leaves the order. An instrument fades out and loses its
    /// level and its filters.
    pub fn release_insert(
        &mut self,
        slot: crate::insert::InsertSlot,
        key: crate::insert::InsertKey,
        stopped: bool,
        forced: bool,
    ) {
        let held = |chain: &Option<u64>| *chain == Some(slot.chain);
        let bus = slot
            .is_valid()
            .then(|| self.insert_chains.iter().position(held))
            .flatten();
        let Some(bus) = bus else { return };
        if self.retired_inserts.len() == self.retired_inserts.capacity() {
            return;
        }
        let at = slot.physical(bus);
        if let Some(waiting) = self.prepared_inserts[at].take_if(|waiting| waiting.key() == key) {
            self.retired_inserts.push(waiting);
            return;
        }
        let Some(active) = self.orbit_inserts[at]
            .as_ref()
            .filter(|active| active.key() == key)
        else {
            return;
        };
        let instrument = usize::from(slot.stage) == crate::insert::EFFECT_CHAIN;
        let heard = if instrument {
            self.instrument_outputs.gains[bus].quiet < INSERT_QUIET_FRAMES
        } else {
            let level = &self.insert_postgains[bus];
            // A voice that goes through the chain feeds it until the voice
            // ends, also in a silence of its note.
            let fed = |voice: &Voice| voice.route.through_bus() == Some(bus);
            self.effect_order[bus].contains(&slot.stage)
                && (level.sounds() || self.voices.iter().any(fed))
        };
        if !stopped && (heard || active.busy()) {
            if !forced {
                return;
            }
            // A stage out of the order makes no sound, so its copy goes now.
            if instrument || self.effect_order[bus].contains(&slot.stage) {
                let mix = &mut self.insert_mixes[at];
                let mut active = crate::live_control::Ramp::new(0, 0.0);
                active.declick_from(mix.active, self.sample_rate);
                mix.active = active;
                self.insert_fading |= 1u64 << bus;
                if !instrument {
                    self.insert_serviced.set(at, key, self.frame);
                }
                return;
            }
        }
        if let Some(active) = self.orbit_inserts[at].take() {
            self.retired_inserts.push(active);
        }
        self.insert_mixes[at] = InsertMix::default();
        self.insert_idle_frames[at] = 0;
        self.insert_serviced.clear(at);
        if instrument {
            self.instrument_outputs.gains[bus] = InstrumentGain::default();
            self.instrument_outputs.filters[bus] = [FilterChain::default(); 2];
        } else {
            leave_order(&mut self.effect_order[bus], slot.stage);
        }
    }

    /// Ends each serviced mark with no copy 500 ms after its frame, or at
    /// once with `all`. The stage leaves the order, so a later note of the
    /// stage plays with no copy on its frame.
    pub(super) fn end_serviced_marks(&mut self, all: bool) {
        if self.insert_serviced.count == 0 {
            return;
        }
        let limit = u64::from(self.sample_rate / 2);
        for slot in 0..crate::insert::EFFECT_CHAIN * crate::insert::MAX_INSERT_BUSES {
            let Some((_, frame)) = self.insert_serviced.get(slot) else {
                continue;
            };
            let due = all || self.frame >= frame.saturating_add(limit);
            if !due || self.orbit_inserts[slot].is_some() {
                continue;
            }
            let (stage, bus) = (
                slot / crate::insert::MAX_INSERT_BUSES,
                slot % crate::insert::MAX_INSERT_BUSES,
            );
            leave_order(&mut self.effect_order[bus], stage as u8);
            self.insert_mixes[slot] = InsertMix::default();
            self.insert_serviced.clear(slot);
        }
    }

    /// Drains the copies of a stopped output past its stop ramp, for the
    /// `frames` of one block: see [`crate::insert::OrbitInsert::drain`]. The
    /// active copy of each effect stage in the order and of each instrument
    /// slot plays blocks of silence, with no sound out. A copy drains while
    /// it is quiet for less than its quiet time: its tail, and
    /// [`crate::insert::INSERT_DRAIN_QUIET_SECONDS`] at least. The drain of a
    /// stop ends at the first block in which no copy drains, and after
    /// [`INSERT_DRAIN_SECONDS`] at most. A copy that renders ahead gets no
    /// drain. A quiet block adds its frames to the idle frames of the copy
    /// and to the silent frames of its chain, and a block with sound sets
    /// them to 0. So a chain that drained its tail takes its level at once at
    /// its next note. The copies of a chain that run on any thread drain in a
    /// job of the plugin workers while their gate is open, and the callback
    /// joins the job in the same block. A host calls this after
    /// [`Self::reset_at`] in each block of a stop that renders nothing, and
    /// [`Self::end_insert_drain`] when the output plays again.
    pub fn drain_stopped_inserts(&mut self, frames: usize) {
        let rate = self.sample_rate;
        let longest = rate.saturating_mul(INSERT_DRAIN_SECONDS);
        let least = (crate::insert::INSERT_DRAIN_QUIET_SECONDS * rate as f32) as u32;
        let mut start = 0;
        while start < frames && self.insert_drained < longest {
            let sub_len = (frames - start).min(crate::reverb::REVERB_BLOCK);
            start += sub_len;
            self.insert_drained = self.insert_drained.saturating_add(sub_len as u32);
            // The copies of each bus that drain, and the copies that drain in
            // a job: the bit of each effect stage, and the bit of
            // EFFECT_CHAIN for the instrument.
            let mut draining = [0u8; crate::insert::MAX_INSERT_BUSES];
            let mut pooled = [0u8; crate::insert::MAX_INSERT_BUSES];
            for (bus, chain) in self.insert_chains.iter().enumerate() {
                if chain.is_none() {
                    continue;
                }
                let order = ordered_stages(&self.effect_order[bus], 0).map(|(_, stage)| stage);
                for stage in order.chain([crate::insert::EFFECT_CHAIN]) {
                    let slot = stage * crate::insert::MAX_INSERT_BUSES + bus;
                    let idle = self.insert_idle_frames[slot];
                    let drains = self.orbit_inserts[slot].as_ref().is_some_and(|insert| {
                        !insert.renders_ahead() && idle < insert.tail_frames().max(least)
                    });
                    draining[bus] |= u8::from(drains) << stage;
                }
            }
            // With no copy to drain, the drain of the stop ends. A stopped
            // output runs no copy outside the drain, and it puts each new
            // copy in the waiting place. So no copy needs a drain later.
            if draining.iter().all(|stages| *stages == 0) {
                self.insert_drained = longest;
                break;
            }
            let mut jobs = self
                .plugin_pool
                .as_mut()
                .filter(|pool| pool.runs(sub_len))
                .map(PoolHandle::begin);
            // The buses with a job out, for each kind of `by_job`.
            let mut posted = [0u64; 2];
            if let Some(jobs) = jobs.as_mut() {
                for (bus, stages) in draining.iter().enumerate() {
                    for ((kind, copies), posted) in by_job(*stages).into_iter().zip(&mut posted) {
                        let any_thread = stages_of(copies).all(|stage| {
                            let slot = stage * crate::insert::MAX_INSERT_BUSES + bus;
                            self.orbit_inserts[slot]
                                .as_ref()
                                .is_some_and(|insert| insert.any_thread())
                        });
                        if copies == 0 || !any_thread {
                            continue;
                        }
                        let job = jobs.job(kind, bus);
                        job.frames = sub_len;
                        job.drain = true;
                        for stage in stages_of(copies) {
                            let slot = stage * crate::insert::MAX_INSERT_BUSES + bus;
                            // An instrument job holds its instrument at 0.
                            let place = stage % crate::insert::EFFECT_CHAIN;
                            job.boxes[place] = self.orbit_inserts[slot].take();
                            job.idle[place] = self.insert_idle_frames[slot];
                        }
                        jobs.post(kind, bus);
                        *posted |= 1u64 << bus;
                        pooled[bus] |= copies;
                    }
                }
            }
            // Each other copy drains on the callback while the jobs run.
            let mut block = [[0.0f32; crate::reverb::REVERB_BLOCK]; 2];
            for (bus, stages) in draining.iter().enumerate() {
                for stage in stages_of(stages & !pooled[bus]) {
                    let slot = stage * crate::insert::MAX_INSERT_BUSES + bus;
                    if let Some(insert) = self.orbit_inserts[slot].as_deref_mut() {
                        let idle = &mut self.insert_idle_frames[slot];
                        drain_insert_block(insert, &mut block, sub_len, idle);
                    }
                }
            }
            // Each job joins in the order it ends, and its copies and their
            // idle frames come back.
            if let Some(jobs) = jobs.as_mut() {
                for ((kind, copies), mut buses) in by_job(u8::MAX).into_iter().zip(posted) {
                    while buses != 0 {
                        let bus = jobs.join(kind, buses);
                        buses &= !(1u64 << bus);
                        let job = jobs.job(kind, bus);
                        for stage in stages_of(pooled[bus] & copies) {
                            let slot = stage * crate::insert::MAX_INSERT_BUSES + bus;
                            let place = stage % crate::insert::EFFECT_CHAIN;
                            self.orbit_inserts[slot] = job.boxes[place].take();
                            self.insert_idle_frames[slot] = job.idle[place];
                        }
                    }
                }
            }
            // The silent frames of each chain that drained move. A copy that
            // drained a block with sound has no idle frame.
            for (bus, stages) in draining.into_iter().enumerate() {
                for (kind, copies) in by_job(stages) {
                    if copies == 0 {
                        continue;
                    }
                    let sounds = stages_of(copies).any(|stage| {
                        self.insert_idle_frames[stage * crate::insert::MAX_INSERT_BUSES + bus] == 0
                    });
                    let quiet = match kind {
                        JobKind::Instrument => &mut self.instrument_outputs.gains[bus].quiet,
                        JobKind::Effect => &mut self.insert_postgains[bus].quiet,
                    };
                    *quiet = if sounds {
                        0
                    } else {
                        quiet.saturating_add(sub_len as u16)
                    };
                }
            }
        }
    }

    /// Ends the drain of a stop when the output plays again, so the next
    /// stop drains for its whole time: see [`Self::drain_stopped_inserts`].
    pub fn end_insert_drain(&mut self) {
        self.insert_drained = 0;
    }

    /// Offline renders build a missing insert at activation with this
    /// provider. The live path ignores the provider and waits for an install.
    pub fn set_insert_provider(&mut self, provider: Arc<crate::insert::InsertProvider>) {
        self.insert_provider = Some(provider);
    }

    /// Notes that asked for an insert their chain did not hold.
    pub fn missing_insert_events(&self) -> u64 {
        self.missing_insert_events
    }

    /// Takes the plugin workers of the output. From the next sub-block on,
    /// each chain of inserts that run on any thread posts its blocks to
    /// them.
    pub(crate) fn set_plugin_pool(&mut self, shared: Arc<crate::pool::PoolShared>) {
        self.plugin_pool = crate::pool::PoolHandle::new(shared);
    }

    /// Ends a sub-block of a buffer of the callback, `frames` into the
    /// buffer. `busy` gives the time the callback took so far. It runs only
    /// while the gate of the workers is closed, and not in the first buffer.
    #[cfg(feature = "device-audio")]
    pub(crate) fn end_pool_sub_block(&self, frames: usize, busy: impl FnOnce() -> u64) {
        if let Some(pool) = &self.plugin_pool {
            pool.end_sub_block(Self::frames_nanos(frames, self.sample_rate), busy);
        }
    }

    /// Ends a buffer of the callback of `frames` that took `busy_nanos`, and
    /// gives the figures of its plugin jobs. A `stopped` buffer leaves the
    /// gate of the workers as it was. `None` with no plugin workers.
    #[cfg(feature = "device-audio")]
    pub(crate) fn end_pool_buffer(
        &mut self,
        frames: usize,
        busy_nanos: u64,
        stopped: bool,
    ) -> Option<crate::pool::PoolFigures> {
        let pool = self.plugin_pool.as_mut()?;
        let period_nanos = Self::frames_nanos(frames, self.sample_rate);
        Some(pool.end_buffer(busy_nanos, period_nanos, stopped))
    }

    /// The time of `frames` at `rate`, in nanoseconds.
    #[cfg(feature = "device-audio")]
    fn frames_nanos(frames: usize, rate: u32) -> u64 {
        u64::try_from(frames as u128 * 1_000_000_000 / u128::from(rate.max(1))).unwrap_or(u64::MAX)
    }

    /// Test support: each chain of inserts that run on any thread posts its
    /// blocks to `workers` threads with no real-time class, and the gate
    /// stays open. The threads stop when the returned pool drops.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn start_test_pool(&mut self, workers: usize) -> Option<impl Sized + use<>> {
        let pool = crate::pool::PluginPool::start_test_pool(workers, true)?;
        self.set_plugin_pool(Arc::clone(pool.shared()));
        Some(pool)
    }

    /// Test support: the callback leaves each block it posts to the
    /// threads of [`Self::start_test_pool`], and waits for them at the
    /// join. So a worker runs each block of 32 frames or more of a chain
    /// that runs on any thread.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn leave_plugin_blocks_to_workers(&self) {
        if let Some(pool) = &self.plugin_pool {
            pool.leave_jobs_to_workers();
        }
    }

    #[cfg(feature = "device-audio")]
    fn finite_insert_lead(&self) -> u64 {
        if self
            .orbit_inserts
            .iter()
            .flatten()
            .any(|insert| insert.renders_ahead())
        {
            // Leave time beyond the worker's 512-frame rendering runway.
            1024
        } else {
            0
        }
    }

    #[cfg(feature = "device-audio")]
    pub(crate) fn prime_finite_inserts(&mut self) {
        let lead = self.finite_insert_lead();
        if lead == 0 {
            return;
        }
        self.notify_pending_insert_window(0, lead);
        for insert in self.orbit_inserts.iter_mut().flatten() {
            if insert.renders_ahead() {
                insert.prime(lead as usize);
            }
        }
    }

    #[cfg(feature = "device-audio")]
    pub(crate) fn notify_pending_inserts_early(&mut self, frames: usize) {
        let lead = self.finite_insert_lead();
        if lead == 0 {
            return;
        }
        let start = self.frame.saturating_add(lead);
        self.notify_pending_insert_window(start, start.saturating_add(frames as u64));
    }

    #[cfg(feature = "device-audio")]
    fn notify_pending_insert_window(&mut self, start: u64, end: u64) {
        // Adjacent windows admit each pending note once, without sending
        // the whole finite score into a worker's bounded command queue.
        for position in 0..self.pending.order.len() {
            let index = self.pending.order[position];
            let event = self.pending.slots[index]
                .event
                .as_ref()
                .filter(|event| (start..end).contains(&event.onset_frame))
                .copied();
            if let Some(event) = event {
                self.notify_inserts_early(&event, self.frame);
            }
        }
    }

    /// Gives the inserts that render ahead of the callback their note now,
    /// when the event is admitted, a schedule lead before the frame it
    /// sounds. Such an insert has the frame of an onset ready before the
    /// callback asks for it, so it needs the note that early to place the
    /// onset on its own frame. The activation of the onset delivers the
    /// note again to the insert that plays it, and a prepared score plays
    /// once, so nothing sounds twice. Nothing here claims a bus, swaps an
    /// insert or builds one: activation does that, and an insert that held
    /// no matching box receives the note there.
    ///
    /// Each stage gets the note when the input of the note reaches it, as
    /// at the activation: the instrument at the start delay of the note,
    /// and each effect after the latency of each stage before it. See
    /// [`start_delay`]. A stage serves the note here when its slot holds a
    /// copy of the key of the note, active or waiting, or when its slot has
    /// no copy and a serviced mark of the key, as at the activation. So both
    /// give the note the same start delay.
    pub(crate) fn notify_inserts_early<K>(&mut self, event: &OnsetEvent<K>, start_frame: u64) {
        self.init_insert_pool();
        let chain = event.controls.insert_chain();
        let Some(bus) = self
            .insert_chains
            .iter()
            .position(|held| *held == Some(chain))
        else {
            return;
        };
        let frames = event
            .onset_frame
            .saturating_sub(start_frame)
            .min(u64::from(u32::MAX)) as u32;
        let holds = |slot: crate::insert::InsertSlot, key: crate::insert::InsertKey| {
            let at = slot.physical(bus);
            let serviced = self.orbit_inserts[at].is_none()
                && self
                    .insert_serviced
                    .get(at)
                    .is_some_and(|(marked, _)| marked == key);
            serviced
                || [&self.orbit_inserts, &self.prepared_inserts]
                    .into_iter()
                    .any(|inserts| {
                        inserts[at]
                            .as_ref()
                            .is_some_and(|insert| insert.key() == key)
                    })
        };
        let instrument = event
            .controls
            .instrument
            .filter(|wanted| holds(crate::insert::instrument_slot(chain), wanted.key));
        let mut effects = [None; crate::insert::EFFECT_CHAIN];
        let mut served = 0;
        for (place, wanted) in event.controls.effects.iter().enumerate() {
            let Some(wanted) = wanted else { continue };
            let slot = crate::insert::effect_slot(chain, wanted.stage(place));
            let seen = effects[..served]
                .iter()
                .flatten()
                .any(|(at, _)| *at == slot);
            if !seen && holds(slot, wanted.key) {
                effects[served] = Some((slot, *wanted));
                served += 1;
            }
        }
        let stages = instrument
            .iter()
            .chain(effects.iter().flatten().map(|(_, wanted)| wanted));
        let mut ahead = frames.saturating_add(start_delay(&event.controls, stages));
        if let Some(wanted) = &instrument {
            let slot = crate::insert::instrument_slot(chain);
            self.notify_one_insert(slot, wanted, event.generation, bus, ahead);
            ahead = ahead.saturating_add(wanted.latency());
        }
        for (slot, wanted) in effects.into_iter().flatten() {
            self.notify_one_insert(slot, &wanted, event.generation, bus, ahead);
            ahead = ahead.saturating_add(wanted.latency());
        }
    }

    /// Retracts the early delivery when the host retires a pending onset.
    pub(super) fn cancel_inserts_early<K>(&mut self, event: &OnsetEvent<K>) {
        if !event
            .controls
            .instrument
            .iter()
            .chain(event.controls.effects.iter().flatten())
            .any(|wanted| wanted.score().is_some())
        {
            return;
        }
        let chain = event.controls.insert_chain();
        let Some(bus) = self
            .insert_chains
            .iter()
            .position(|held| *held == Some(chain))
        else {
            return;
        };
        let effects = event
            .controls
            .effects
            .iter()
            .enumerate()
            .filter_map(|(place, wanted)| {
                wanted.as_ref().map(|wanted| {
                    (
                        crate::insert::effect_slot(chain, wanted.stage(place)),
                        wanted,
                    )
                })
            });
        let instrument = event
            .controls
            .instrument
            .as_ref()
            .map(|wanted| (crate::insert::instrument_slot(chain), wanted));
        for (logical, wanted) in effects.chain(instrument) {
            let Some(score) = wanted.score() else {
                continue;
            };
            let slot = logical.physical(bus);
            // A copy may have moved since admission, so retract the score
            // from every matching copy. Cancellation of an unknown ID is inert.
            for inserts in [
                &mut self.orbit_inserts,
                &mut self.prepared_inserts,
                &mut self.leaving_inserts,
            ] {
                if let Some(insert) = inserts.get_mut(slot).and_then(Option::as_mut)
                    && insert.key() == wanted.key
                    && insert.renders_ahead()
                {
                    insert.cancel_score(score);
                }
            }
        }
    }

    /// Delivers one note of `generation` to the box that will play it: the
    /// held box when it is the wanted one, else the prepared box activation
    /// swaps in.
    fn notify_one_insert(
        &mut self,
        logical: crate::insert::InsertSlot,
        wanted: &crate::insert::InsertControls,
        generation: u64,
        bus: usize,
        frames: u32,
    ) {
        let slot = logical.physical(bus);
        let holds = |inserts: &Vec<Option<Box<dyn crate::insert::OrbitInsert>>>| {
            inserts
                .get(slot)
                .and_then(|insert| insert.as_ref())
                .is_some_and(|insert| insert.key() == wanted.key && insert.renders_ahead())
        };
        let (inserts, matched) = match (holds(&self.orbit_inserts), holds(&self.prepared_inserts)) {
            (true, _) => (&mut self.orbit_inserts, true),
            (_, true) => (&mut self.prepared_inserts, true),
            _ => (&mut self.orbit_inserts, false),
        };
        if !matched {
            return;
        }
        let Some(insert) = inserts.get_mut(slot).and_then(|insert| insert.as_mut()) else {
            return;
        };
        let values = &self.insert_values;
        deliver(insert.as_mut(), logical, wanted, generation, values, frames);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AudioBackend, InsertControls, InsertKey, OrbitInsert};
    use std::sync::{Arc, Mutex};

    /// A copy that renders ahead and holds each early score until it is cancelled.
    struct Scheduled {
        key: InsertKey,
        notes: Arc<Mutex<Vec<(u64, u32)>>>,
    }

    impl OrbitInsert for Scheduled {
        fn key(&self) -> InsertKey {
            self.key
        }
        fn set_param(&mut self, _: crate::InsertParam, _: u32) {}
        fn process(&mut self, _: &mut [f32], _: &mut [f32]) {}
        fn renders_ahead(&self) -> bool {
            true
        }
        fn score(&mut self, id: u64, frames: u32) {
            self.notes.lock().unwrap().push((id, frames));
        }
        fn cancel_score(&mut self, id: u64) {
            self.notes.lock().unwrap().retain(|(held, _)| *held != id);
        }
    }

    #[test]
    fn retiring_prefetched_scores_cancels_only_replaced_onsets() {
        for location in 0..3 {
            let key = InsertKey {
                plugin: u32::MAX,
                preset: 1,
            };
            let notes = Arc::new(Mutex::new(Vec::with_capacity(16)));
            let mut backend = ScalarBackend::prepared(48_000, 16).unwrap();
            assert!(
                backend
                    .install_insert(
                        crate::instrument_slot(1),
                        Box::new(Scheduled {
                            key,
                            notes: Arc::clone(&notes),
                        })
                    )
                    .is_none()
            );
            let event = |id, frame| {
                let mut event: OnsetEvent =
                    OnsetEvent::new(frame, 65.4, 0.9, 0.025).with_generation(1);
                event.controls.insert_chain = Some(1);
                event.controls.instrument = Some(InsertControls::new(key).with_score(id));
                event
            };
            for (id, frame) in [(1, 128), (2, 640), (3, 1280), (4, 1920), (5, 2560)] {
                let event = event(id, frame);
                backend.notify_inserts_early(&event, 0);
                backend.note(event);
            }
            let bus = backend
                .insert_chains
                .iter()
                .position(|held| *held == Some(1))
                .unwrap();
            let slot = crate::instrument_slot(1).physical(bus);
            // Replacement can move a copy after its early score delivery.
            match location {
                1 => backend.prepared_inserts[slot] = backend.orbit_inserts[slot].take(),
                2 => backend.leaving_inserts[slot] = backend.orbit_inserts[slot].take(),
                _ => {}
            }
            let before = crate::tripwire::Violations::capture();
            crate::tripwire::audio_scope(|| backend.hand_over_from(2, 640, 0));
            assert!(crate::tripwire::Violations::capture().since(before).clean());
            assert_eq!(
                *notes.lock().unwrap(),
                [(1, 128)],
                "old-generation onsets survive the handoff"
            );
            if location == 2 {
                backend.orbit_inserts[slot] = backend.leaving_inserts[slot].take();
            }
            for (id, frame) in [(6, 640), (7, 1280), (8, 1920), (9, 2560)] {
                let mut event = event(id, frame);
                event.generation = 2;
                backend.notify_inserts_early(&event, 0);
                backend.note(event);
            }
            assert_eq!(
                *notes.lock().unwrap(),
                [(1, 128), (6, 640), (7, 1280), (8, 1920), (9, 2560)]
            );
        }
    }

    #[test]
    fn retiring_an_onset_of_a_chain_with_latency_cancels_its_early_score() {
        // A note of a chain with latency is aimed its lead before its musical
        // onset. The handoff retires it by its musical onset, so its early
        // score goes too.
        const LEAD: u64 = 480;
        let key = InsertKey {
            plugin: u32::MAX,
            preset: 1,
        };
        let notes = Arc::new(Mutex::new(Vec::with_capacity(4)));
        let mut backend = ScalarBackend::prepared(48_000, 16).unwrap();
        assert!(
            backend
                .install_insert(
                    crate::instrument_slot(1),
                    Box::new(Scheduled {
                        key,
                        notes: Arc::clone(&notes),
                    })
                )
                .is_none()
        );
        // Note 1 sounds before the takeover at 640, note 2 on it and note 3
        // after it.
        for (id, musical) in [(1, 608), (2, 640), (3, 1280)] {
            let mut event: OnsetEvent =
                OnsetEvent::new(musical - LEAD, 65.4, 0.9, 0.025).with_generation(1);
            event.controls.insert_chain = Some(1);
            event.controls.lead = LEAD as u32;
            event.controls.instrument = Some(InsertControls::new(key).with_score(id));
            backend.notify_inserts_early(&event, 0);
            backend.note(event);
        }
        backend.hand_over_from(2, 640, 0);
        let held: Vec<u64> = notes.lock().unwrap().iter().map(|(id, _)| *id).collect();
        assert_eq!(held, [1], "a retired onset kept its early score");
    }

    mod insert_routing_tests {
        use super::*;
        use crate::ModTarget;
        use crate::insert::{InsertControls, InsertKey, InsertNote, InsertParam, OrbitInsert};
        use crate::live_control::Ramp;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        struct StatefulInsert {
            key: InsertKey,
            memory: [f32; 2],
            held: u32,
            resets: Arc<AtomicUsize>,
        }

        impl OrbitInsert for StatefulInsert {
            fn key(&self) -> InsertKey {
                self.key
            }

            fn set_param(&mut self, _param: InsertParam, _frames: u32) {}

            fn note(&mut self, note: InsertNote, frames: u32) {
                assert_eq!(frames, 0);
                self.held = note.frames;
            }

            fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                for (left, right) in left.iter_mut().zip(right) {
                    let instrument = if self.held > 0 { 0.125 } else { 0.0 };
                    self.held = self.held.saturating_sub(1);
                    for (channel, sample) in [left, right].into_iter().enumerate() {
                        self.memory[channel] = *sample + instrument + self.memory[channel] * 0.5;
                        *sample = self.memory[channel];
                    }
                }
            }

            fn reset(&mut self) {
                self.resets.fetch_add(1, Ordering::Relaxed);
                self.memory = [0.0; 2];
                self.held = 0;
            }
        }

        #[test]
        fn instrument_events_keep_their_offsets_across_replacements() {
            struct Scores {
                key: InsertKey,
                events: [(u64, u32); 2],
                count: usize,
                frame: u32,
                level: f32,
            }

            impl OrbitInsert for Scores {
                fn key(&self) -> InsertKey {
                    self.key
                }

                fn set_param(&mut self, _: InsertParam, _: u32) {}

                fn score(&mut self, score: u64, frames: u32) {
                    assert_eq!(self.key.plugin, u32::MAX);
                    self.events[self.count] = (score, self.frame + frames);
                    self.count += 1;
                }

                fn note(&mut self, note: InsertNote, frames: u32) {
                    assert_ne!(self.key.plugin, u32::MAX);
                    self.events[self.count] = (note.pitch as u64, self.frame + frames);
                    self.count += 1;
                }

                fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                    for (left, right) in left.iter_mut().zip(right) {
                        for (score, frame) in &self.events[..self.count] {
                            if *frame == self.frame {
                                self.level = *score as f32 / 8.0;
                            }
                        }
                        (*left, *right) = (self.level, self.level);
                        self.frame += 1;
                    }
                }

                fn any_thread(&self) -> bool {
                    true
                }
            }

            let score_key = InsertKey {
                plugin: u32::MAX,
                preset: 1,
            };
            let next_score_key = InsertKey {
                plugin: u32::MAX,
                preset: 2,
            };
            let midi_key = InsertKey {
                plugin: 1,
                preset: 0,
            };
            let build = |key| {
                Box::new(Scores {
                    key,
                    events: [(0, 0); 2],
                    count: 0,
                    frame: 0,
                    level: 0.0,
                }) as Box<dyn OrbitInsert>
            };
            for (first_key, next_key, first_frame, held_key) in [
                (score_key, next_score_key, 37, None),
                (score_key, midi_key, 37, None),
                (midi_key, score_key, 37, None),
                (midi_key, score_key, 0, Some(score_key)),
            ] {
                // Each case also runs with its instrument on plugin workers.
                let cases = [(false, false), (false, true), (true, false), (true, true)];
                for (live, routed, pooled) in cases
                    .into_iter()
                    .flat_map(|(live, routed)| [(live, routed, false), (live, routed, true)])
                {
                    if live && held_key.is_some() {
                        continue;
                    }
                    let mut backend = ScalarBackend::prepared(48_000, 4).unwrap();
                    let _pool = pooled.then(|| test_pool(&mut backend, 2));
                    backend.orbit_pairs[0] = u8::from(routed);
                    let slot = crate::insert::instrument_slot(0);
                    if live {
                        assert!(backend.install_insert(slot, build(first_key)).is_none());
                        assert!(backend.prepare_insert(slot, build(next_key)).is_none());
                        backend.forbid_inline_reverb();
                    } else {
                        backend.set_insert_provider(Arc::new(move |key, _, _| Some(build(key))));
                        if let Some(held_key) = held_key {
                            assert!(backend.install_insert(slot, build(held_key)).is_none());
                        }
                    }
                    for (score, frame, key) in [
                        (1, first_frame, first_key),
                        (2, 91, next_key),
                        (3, 191, next_key),
                    ] {
                        let mut event = OnsetEvent::new(frame, 440.0, 1.0, 0.02);
                        event.controls.orbit = 0;
                        let controls = InsertControls::new(key);
                        event.controls.instrument = Some(if key.plugin == u32::MAX {
                            controls.with_score(score)
                        } else {
                            controls.with_note(InsertNote {
                                pitch: score as f32,
                                velocity: 1.0,
                                frames: 960,
                            })
                        });
                        backend.note(event);
                    }
                    let mut output = [0.0; 512];
                    backend.process_block(&mut output, 256);
                    let samples = if routed {
                        backend.orbit_mix(0, 256)
                    } else {
                        &output
                    };
                    // From frame 91 the first instrument fades out in 5 ms
                    // under the next one.
                    let mut fade = Ramp::new(0, 0.0);
                    fade.declick_from(Ramp::new(0, 1.0), 48_000);
                    for (frame, samples) in samples.as_chunks::<2>().0.iter().enumerate() {
                        let level = if frame < first_frame as usize {
                            0.0
                        } else if frame < 91 {
                            0.125
                        } else if frame < 191 {
                            0.25 + 0.125 * fade.next()
                        } else {
                            0.375 + 0.125 * fade.next()
                        };
                        assert_eq!(
                            *samples, [level; 2],
                            "frame {frame}, live={live}, routed={routed}, pooled={pooled}, first={first_key:?}, next={next_key:?}, held={held_key:?}"
                        );
                    }
                }
            }

            /// Renders ahead at its plugin number / 8. A frame plays once
            /// `flush` made it ready, and a frame that is not ready is silent.
            struct Ahead(InsertKey, usize);
            impl OrbitInsert for Ahead {
                fn key(&self) -> InsertKey {
                    self.0
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                    self.collect(left, right);
                }
                fn submit(&mut self, _: &mut [f32], _: &mut [f32]) {}
                fn collect(&mut self, left: &mut [f32], right: &mut [f32]) {
                    for (left, right) in left.iter_mut().zip(right) {
                        let ready = self.1 > 0;
                        self.1 = self.1.saturating_sub(1);
                        let level = if ready {
                            self.0.plugin as f32 / 8.0
                        } else {
                            0.0
                        };
                        (*left, *right) = (level, level);
                    }
                }
                fn flush(&mut self, frames: usize) {
                    self.1 += frames;
                }
                fn renders_ahead(&self) -> bool {
                    true
                }
            }
            // An offline render waits for each block of an instrument that
            // renders ahead, also of the instrument that leaves in a fade.
            let mut backend = ScalarBackend::prepared(48_000, 4).unwrap();
            backend.render_offline();
            backend.set_insert_provider(Arc::new(|key, _, _| {
                Some(Box::new(Ahead(key, 0)) as Box<dyn OrbitInsert>)
            }));
            for (frame, plugin) in [(0, 1), (64, 2)] {
                let mut event = OnsetEvent::new(frame, 440.0, 1.0, 0.02);
                event.controls.orbit = 0;
                event.controls.instrument =
                    Some(InsertControls::new(InsertKey { plugin, preset: 0 }));
                backend.note(event);
            }
            let mut output = [0.0; 512];
            backend.process_block(&mut output, 256);
            let mut fade = Ramp::new(0, 0.0);
            fade.declick_from(Ramp::new(0, 1.0), 48_000);
            for (frame, samples) in output.as_chunks::<2>().0.iter().enumerate() {
                let level = if frame < 64 {
                    0.125
                } else {
                    0.25 + 0.125 * fade.next()
                };
                assert_eq!(*samples, [level; 2], "frame {frame}");
            }

            /// Renders ahead as `Ahead` does, and plays each score for its
            /// length in frames, as a Csound note plays for its p3. It keeps
            /// its last 2 notes.
            struct Notes {
                ahead: Ahead,
                frame: u64,
                notes: [(u64, u64); 2],
            }
            impl OrbitInsert for Notes {
                fn key(&self) -> InsertKey {
                    self.ahead.key()
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn score(&mut self, length: u64, frames: u32) {
                    let start = self.frame + u64::from(frames);
                    self.notes = [self.notes[1], (start, start + length)];
                }
                fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                    self.collect(left, right);
                }
                fn submit(&mut self, _: &mut [f32], _: &mut [f32]) {}
                fn collect(&mut self, left: &mut [f32], right: &mut [f32]) {
                    self.ahead.collect(left, right);
                    for (left, right) in left.iter_mut().zip(right) {
                        let frame = self.frame;
                        let sounds = self
                            .notes
                            .iter()
                            .any(|&(start, end)| (start..end).contains(&frame));
                        if !sounds {
                            (*left, *right) = (0.0, 0.0);
                        }
                        self.frame += 1;
                    }
                }
                fn flush(&mut self, frames: usize) {
                    self.ahead.flush(frames);
                }
                fn renders_ahead(&self) -> bool {
                    true
                }
            }
            // The swaps of a recorded set with Csound, at 8 kHz. The second
            // note of plugin 1 ends on the frame of the swap to plugin 2, or
            // sounds 64 frames past it. Both swaps are heard, and the
            // instrument that leaves fades out in 5 ms (40 frames).
            for length in [2000, 2064] {
                let mut backend = ScalarBackend::prepared(8_000, 8).unwrap();
                backend.render_offline();
                backend.set_insert_provider(Arc::new(|key, _, _| {
                    let notes = Notes {
                        ahead: Ahead(key, 0),
                        frame: 0,
                        notes: [(0, 0); 2],
                    };
                    Some(Box::new(notes) as Box<dyn OrbitInsert>)
                }));
                for (frame, plugin, frames) in [
                    (0, 1, 2000),
                    (2000, 1, length),
                    (4000, 2, 2000),
                    (4064, 3, 2000),
                ] {
                    let mut event = OnsetEvent::new(frame, 440.0, 1.0, 0.02);
                    event.controls.orbit = 0;
                    let controls = InsertControls::new(InsertKey { plugin, preset: 0 });
                    event.controls.instrument = Some(controls.with_score(frames));
                    backend.note(event);
                }
                let fade = || {
                    let mut fade = Ramp::new(0, 0.0);
                    fade.declick_from(Ramp::new(0, 1.0), 8_000);
                    fade
                };
                let (mut first, mut second) = (fade(), fade());
                // Plugin 1 plays in its fade only while its note lasts.
                let before = if length > 2000 { 0.125 } else { 0.0 };
                // Checks the output of a render that starts on frame `start`.
                let mut check = |output: &[f32], start: usize| {
                    for (frame, samples) in output.as_chunks::<2>().0.iter().enumerate() {
                        let frame = start + frame;
                        let level = if frame < 4000 {
                            0.125
                        } else if frame < 4064 {
                            0.25 + before * first.next()
                        } else {
                            0.375 + 0.25 * second.next()
                        };
                        assert_eq!(*samples, [level; 2], "frame {frame}, length {length}");
                    }
                };
                let mut output = vec![0.0; 2 * 4032];
                backend.process_block(&mut output, 4032);
                check(&output, 0);
                // The swap at 4000 is heard, so plugin 1 fades out in the
                // leaving place, also when its note ended.
                let slot = crate::insert::instrument_slot(0).physical(0);
                let leaving = backend.leaving_inserts[slot].as_ref();
                let plugin = leaving.map(|insert| insert.key().plugin);
                let mix = backend.insert_mixes[slot];
                assert_eq!(plugin, Some(1), "length {length}");
                assert!(mix.leaving.is_moving(), "length {length}");
                let mut output = vec![0.0; 2 * 192];
                backend.process_block(&mut output, 192);
                check(&output, 4032);
            }

            let ring = Arc::new(crate::input::InputRing::new());
            ring.set_sample_rate(24_000);
            ring.set_channels(1);
            ring.write(
                &(0..8192)
                    .map(|frame| frame as f32 / 8192.0)
                    .collect::<Vec<_>>(),
                1,
            );
            let render_input = |replace| {
                let mut backend = ScalarBackend::prepared(48_000, 4).unwrap();
                backend.set_input(Some(Arc::clone(&ring)));
                backend.orbit_pairs[0] = 1;
                backend.set_insert_provider(Arc::new(move |key, _, _| Some(build(key))));
                let mut input = OnsetEvent::new(0, 440.0, 1.0, 1.0);
                input.synth = Some(crate::SynthSource::Input { channel: 0 });
                backend.note(input);
                if replace {
                    for (frame, key) in [(37, score_key), (91, next_score_key)] {
                        let mut event = OnsetEvent::new(frame, 440.0, 1.0, 0.02);
                        event.controls.orbit = 0;
                        event.controls.instrument = Some(InsertControls::new(key).with_score(1));
                        backend.note(event);
                    }
                }
                let mut output = vec![0.0; 8192];
                backend.process_block(&mut output, 4096);
                output
            };
            let input = render_input(false);
            assert!(input.iter().any(|sample| *sample != 0.0));
            assert_eq!(render_input(true), input);
        }

        #[test]
        fn independent_insert_chains_sum_into_one_orbit_without_processing_dry_siblings() {
            // Plugin 16, the chain of track 3, gives no number, as a broken
            // plugin does: its chain adds silence to the orbit, and not its
            // dry input.
            struct Gain(InsertKey);
            impl OrbitInsert for Gain {
                fn key(&self) -> InsertKey {
                    self.0
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                    for sample in left.iter_mut().chain(right) {
                        *sample = match self.0.plugin {
                            16 => f32::NAN,
                            plugin => *sample * plugin as f32 * 0.25,
                        };
                    }
                }
                fn any_thread(&self) -> bool {
                    true
                }
            }
            let builds = Arc::new(AtomicUsize::new(0));
            let make_backend = |tracks: &[usize]| {
                let mut backend = ScalarBackend::prepared(48_000, 16).unwrap();
                let builds = Arc::clone(&builds);
                backend.set_insert_provider(Arc::new(move |key, _, _| {
                    builds.fetch_add(1, Ordering::Relaxed);
                    Some(Box::new(Gain(key)))
                }));
                for &track in tracks {
                    for frame in [0, 128, 512] {
                        let mut event =
                            OnsetEvent::new(frame, 220.0 + track as f32 * 110.0, 0.03, 0.02);
                        event.controls.orbit = 1;
                        if track != 2 {
                            event.controls.insert_chain = Some(100 + track as u64);
                            event.controls.effects[0] = Some(InsertControls::new(InsertKey {
                                plugin: 1 + track as u32 * 5,
                                preset: 0,
                            }));
                            if track == 1 {
                                event.controls.effects[1] = Some(InsertControls::new(InsertKey {
                                    plugin: 2,
                                    preset: 0,
                                }));
                            }
                        }
                        backend.note(event);
                    }
                }
                backend
            };
            let mut combined = make_backend(&[0, 1, 2, 3]);
            let mut stems = [
                make_backend(&[0]),
                make_backend(&[1]),
                make_backend(&[2]),
                make_backend(&[3]),
            ];
            // The same chains on 3 plugin workers give the same samples.
            let mut pooled = make_backend(&[0, 1, 2, 3]);
            let _pool = test_pool(&mut pooled, 3);
            let mut peak = 0.0f32;
            for _ in 0..16 {
                let mut expected = [0.0; 256];
                for (track, stem) in stems.iter_mut().enumerate() {
                    let mut samples = [0.0; 256];
                    stem.process_block(&mut samples, 128);
                    if track == 3 {
                        assert!(samples.iter().all(|sample| *sample == 0.0), "{samples:?}");
                    }
                    for (sum, sample) in expected.iter_mut().zip(samples) {
                        *sum += sample;
                    }
                }
                let mut actual = [0.0; 256];
                combined.process_block(&mut actual, 128);
                for (actual, expected) in actual.into_iter().zip(expected) {
                    peak = peak.max(actual.abs());
                    assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
                }
                let mut on_workers = [0.0; 256];
                pooled.process_block(&mut on_workers, 128);
                assert_eq!(on_workers, actual);
            }
            assert!(peak > 0.001);
            assert_eq!(builds.load(Ordering::Relaxed), 12);
            assert_eq!(combined.missing_insert_events(), 0);
            assert_eq!(pooled.missing_insert_events(), 0);
            assert_eq!(combined.insert_chains.iter().flatten().count(), 3);
        }

        /// The output of a plugin of the split chains: a level, a square or
        /// a half, by the plugin number.
        fn split_render(plugin: u32, left: &mut [f32], right: &mut [f32]) {
            for (channel, samples) in [left, right].into_iter().enumerate() {
                for sample in samples {
                    *sample = match plugin % 3 {
                        1 => plugin as f32 * 0.02 * (channel + 1) as f32,
                        2 => *sample * *sample,
                        _ => *sample * 0.5,
                    };
                }
            }
        }

        /// The split chains on orbit 1, with three notes each: an instrument
        /// through the effects at stages 1 and 0, in this order, one through
        /// stages 0 and 3, a native chain through each stage, and with
        /// `include_dry` two instruments with no effect. Each note sends to a
        /// reverb and a delay.
        fn split_chains(
            include_dry: bool,
            provider: Arc<crate::insert::InsertProvider>,
        ) -> ScalarBackend {
            let mut backend = ScalarBackend::prepared(48_000, 16).unwrap();
            backend.set_insert_provider(provider);
            for (chain, plugin_base) in [9_u32, 0, 3, 6, 12].into_iter().enumerate() {
                if !include_dry && (chain == 0 || chain == 4) {
                    continue;
                }
                let controls = |offset| {
                    InsertControls::new(InsertKey {
                        plugin: plugin_base + offset,
                        preset: 0,
                    })
                };
                for frame in [0, 63, 128] {
                    let mut event = OnsetEvent::new(frame, 440.0, 0.5, 0.02);
                    event.controls.orbit = 1;
                    event.controls.insert_chain = Some(100 + chain as u64);
                    event.controls.postgain = if frame == 63 { 0.25 } else { 2.0 };
                    event.controls.reverb = Some(crate::backend::ReverbControls {
                        wet: 0.25,
                        size_secs: 0.04,
                        fade_secs: 0.01,
                        lp_start_hz: 8_000.0,
                        lp_end_hz: 1_000.0,
                        ir: None,
                    });
                    event.controls.delay = Some(crate::backend::DelayControls {
                        wet: 0.3,
                        time_secs: 128.0 / 48_000.0,
                        feedback: 0.25,
                    });
                    if chain != 3 {
                        event.controls.instrument = Some(controls(1).with_note(InsertNote {
                            pitch: 69.0,
                            velocity: 1.0,
                            frames: 512,
                        }));
                    } else {
                        event.controls.pan = Some(0.3);
                        event.controls.effects[2] = Some(controls(5));
                        event.controls.effects[3] = Some(controls(6));
                    }
                    if (1..=3).contains(&chain) {
                        let (mut first, mut second) = (controls(2), controls(3));
                        if chain == 1 {
                            first.set_stage(1);
                            second.set_stage(0);
                        }
                        event.controls.effects[0] = Some(first);
                        event.controls.effects[if chain == 2 { 3 } else { 1 }] = Some(second);
                    }
                    backend.note(event);
                }
            }
            backend
        }

        #[test]
        fn independent_inserts_pipeline_snapshots_before_collecting() {
            type Calls = Arc<std::sync::Mutex<Vec<(u32, bool, usize)>>>;
            struct SplitInsert {
                key: InsertKey,
                deferred: bool,
                pending: usize,
                output: [[f32; crate::reverb::REVERB_BLOCK]; 2],
                calls: Calls,
            }
            impl OrbitInsert for SplitInsert {
                fn key(&self) -> InsertKey {
                    self.key
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                    split_render(self.key.plugin, left, right);
                }
                fn submit(&mut self, left: &mut [f32], right: &mut [f32]) {
                    if !self.deferred {
                        self.process(left, right);
                        return;
                    }
                    assert_eq!(self.pending, 0, "only one block may wait");
                    self.pending = left.len();
                    self.output[0][..left.len()].copy_from_slice(left);
                    self.output[1][..right.len()].copy_from_slice(right);
                    let (captured_left, captured_right) = self.output.split_at_mut(1);
                    split_render(
                        self.key.plugin,
                        &mut captured_left[0][..left.len()],
                        &mut captured_right[0][..right.len()],
                    );
                    self.calls
                        .lock()
                        .unwrap()
                        .push((self.key.plugin, false, left.len()));
                }
                fn collect(&mut self, left: &mut [f32], right: &mut [f32]) {
                    if !self.deferred {
                        return;
                    }
                    assert_eq!(std::mem::take(&mut self.pending), left.len());
                    self.calls
                        .lock()
                        .unwrap()
                        .push((self.key.plugin, true, left.len()));
                    left.copy_from_slice(&self.output[0][..left.len()]);
                    right.copy_from_slice(&self.output[1][..right.len()]);
                }
            }
            let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
            let make = |deferred, include_dry: bool| {
                let calls = Arc::clone(&calls);
                split_chains(
                    include_dry,
                    Arc::new(move |key, _, _| {
                        Some(Box::new(SplitInsert {
                            key,
                            deferred,
                            pending: 0,
                            output: [[0.0; crate::reverb::REVERB_BLOCK]; 2],
                            calls: Arc::clone(&calls),
                        }))
                    }),
                )
            };
            for include_dry in [false, true] {
                let mut synchronous = make(false, include_dry);
                let mut deferred = make(true, include_dry);
                for frames in [1, 127, 129, 256] {
                    let mut expected = vec![0.0; frames * 2];
                    let mut actual = vec![0.0; frames * 2];
                    synchronous.process_block(&mut expected, frames);
                    deferred.process_block(&mut actual, frames);
                    assert_eq!(actual, expected);
                    assert!(actual.iter().any(|sample| *sample > 0.0));
                    let calls = std::mem::take(&mut *calls.lock().unwrap());
                    let chunks = calls.chunks_exact(if include_dry { 24 } else { 20 });
                    assert!(chunks.remainder().is_empty());
                    assert_eq!(chunks.len(), frames.div_ceil(crate::reverb::REVERB_BLOCK));
                    for (index, calls) in chunks.enumerate() {
                        let count = (frames - index * crate::reverb::REVERB_BLOCK)
                            .min(crate::reverb::REVERB_BLOCK);
                        assert!(calls.iter().all(|call| call.2 == count));
                        let at = |plugin, collected| {
                            let mut matching = calls
                                .iter()
                                .enumerate()
                                .filter(|(_, call)| call.0 == plugin && call.1 == collected);
                            let index = matching.next().unwrap().0;
                            assert!(matching.next().is_none(), "each block is exchanged once");
                            index
                        };
                        // Each chain in signal order. Plugin 2 at stage 1
                        // comes before plugin 3 at stage 0.
                        for chain in [&[1, 2, 3][..], &[4, 5, 6][..], &[8, 9, 11, 12][..]] {
                            for plugin in chain {
                                assert!(at(*plugin, false) < at(*plugin, true));
                            }
                            for stages in chain.windows(2) {
                                assert!(at(stages[0], true) < at(stages[1], false));
                            }
                        }
                        if include_dry {
                            for dry in [10, 13] {
                                assert!(
                                    at(dry, false) < at(1, true),
                                    "all instruments start first"
                                );
                                for effect in [3, 6, 12] {
                                    assert!(
                                        at(effect, true) < at(dry, true),
                                        "dry instruments wait last"
                                    );
                                }
                            }
                            assert!(
                                at(10, true) < at(13, true),
                                "dry instruments keep bus order"
                            );
                        }
                        assert!(at(8, false) < at(1, true), "native FX overlap instruments");
                        assert!(at(9, false) < at(2, true), "longer chains advance first");
                        assert!(at(11, false) < at(3, true), "terminal effects wait last");
                        assert!(at(2, true) < at(5, true), "equal depths keep bus order");
                        assert!(at(3, true) < at(6, true), "stage gaps do not add depth");
                        assert!(at(5, true) < at(9, true), "a bus advances once per round");
                        assert!(at(6, true) < at(11, true), "a bus advances once per round");
                    }
                }
                assert_eq!(deferred.missing_insert_events(), 0);
                // The notes through effects send to the rooms of their
                // chains. Only the instruments with no effect send to the
                // orbit.
                for chain in [101, 102, 103] {
                    let bus = deferred
                        .insert_chains
                        .iter()
                        .position(|held| *held == Some(chain));
                    let room = deferred.chain_rooms[bus.expect("the bus of the chain")].as_deref();
                    let room = room.expect("the room of the chain");
                    assert!(room.reverb.is_some() && room.delay.is_some(), "{chain}");
                }
                assert_eq!(deferred.orbit_reverbs[1].is_some(), include_dry);
                assert_eq!(deferred.chain_room_fallbacks(), 0);
            }
        }

        #[test]
        fn drained_insert_chains_release_capacity_without_dropping_on_the_callback() {
            struct Probe {
                key: InsertKey,
                busy: bool,
                drops: Arc<AtomicUsize>,
                cuts: Arc<AtomicUsize>,
            }
            impl OrbitInsert for Probe {
                fn key(&self) -> InsertKey {
                    self.key
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn process(&mut self, _: &mut [f32], _: &mut [f32]) {}
                fn cut_notes(&mut self, _: u32) {
                    self.cuts.fetch_add(1, Ordering::Relaxed);
                }
                fn busy(&self) -> bool {
                    self.busy
                }
            }
            impl Drop for Probe {
                fn drop(&mut self) {
                    self.drops.fetch_add(1, Ordering::Relaxed);
                }
            }
            /// An instrument that sounds 0.25 in each block.
            struct Hum(InsertKey);
            impl OrbitInsert for Hum {
                fn key(&self) -> InsertKey {
                    self.0
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                    left.fill(0.25);
                    right.fill(0.25);
                }
                fn busy(&self) -> bool {
                    true
                }
            }
            let drops = Arc::new(AtomicUsize::new(0));
            let cuts = Arc::new(AtomicUsize::new(0));
            let key = InsertKey {
                plugin: 1,
                preset: 0,
            };
            let make = |busy| {
                Box::new(Probe {
                    key,
                    busy,
                    drops: Arc::clone(&drops),
                    cuts: Arc::clone(&cuts),
                }) as Box<dyn OrbitInsert>
            };
            let mut backend = ScalarBackend::prepared(48_000, 4).unwrap();
            backend.forbid_inline_reverb();
            for bus in 0..crate::insert::MAX_INSERT_BUSES {
                let slot = crate::insert::effect_slot(1000 + bus as u64, 0);
                let refused = if bus == 1 {
                    backend.install_insert(slot, make(true))
                } else {
                    backend.prepare_insert(slot, make(false))
                };
                assert!(refused.is_none());
            }
            let extra = crate::insert::effect_slot(9000, 0);
            let refused = backend
                .prepare_insert(extra, make(false))
                .expect("pool is full");
            assert_eq!(backend.insert_refusals(), 1);
            assert_eq!(drops.load(Ordering::Relaxed), 0);
            let mut pending = OnsetEvent::new(2_000_000, 440.0, 0.1, 0.01);
            pending.controls.insert_chain = Some(1000);
            pending.controls.effects[0] = Some(InsertControls::new(key));
            backend.note(pending);
            backend.frame = u64::from(48_000 * INSERT_IDLE_SECONDS) + 1;
            backend
                .insert_idle_frames
                .fill(48_000 * INSERT_IDLE_SECONDS);
            backend.effect_order[1][0] = 0;
            backend.reclaim_insert_chains();
            assert_eq!(backend.insert_chains.iter().flatten().count(), 2);
            assert_eq!(backend.insert_chains[0], Some(1000));
            assert_eq!(backend.insert_chains[1], Some(1001));
            assert_eq!(
                backend.retired_inserts.len(),
                crate::insert::MAX_INSERT_BUSES - 2
            );
            assert_eq!(drops.load(Ordering::Relaxed), 0);
            // A release gives back the copy of a chain that waits for its
            // first note, and no copy of another key. The busy copy of bus 1
            // stays.
            let other = InsertKey {
                plugin: 2,
                preset: 0,
            };
            let waiting = crate::insert::effect_slot(1000, 0);
            let before = crate::tripwire::Violations::capture();
            crate::tripwire::audio_scope(|| backend.release_insert(waiting, other, false, false));
            assert_eq!(
                backend.retired_inserts.len(),
                crate::insert::MAX_INSERT_BUSES - 2
            );
            crate::tripwire::audio_scope(|| {
                for chain in [1000, 1001] {
                    let slot = crate::insert::effect_slot(chain, 0);
                    backend.release_insert(slot, key, false, false);
                }
            });
            assert!(crate::tripwire::Violations::capture().since(before).clean());
            assert_eq!(
                backend.retired_inserts.len(),
                crate::insert::MAX_INSERT_BUSES - 1
            );
            assert_eq!(drops.load(Ordering::Relaxed), 0);
            assert!(backend.prepared_inserts[0].is_none());
            assert!(backend.orbit_inserts[1].is_some());
            assert!(backend.prepare_insert(extra, refused).is_none());
            assert_eq!(backend.insert_chains[2], Some(9000));
            while let Some(retired) = backend.take_retired_insert() {
                drop(retired);
            }
            let drained = crate::insert::MAX_INSERT_BUSES - 1;
            assert_eq!(drops.load(Ordering::Relaxed), drained);

            // A chain the list names takes the bus of the chain with no name
            // and the oldest use. That chain fades, its voice and the notes of
            // its instrument end with the fade, and its bus is free 10 ms
            // later. Nothing allocates or frees on the callback.
            let mut backend = ScalarBackend::prepared(48_000, 4).unwrap();
            backend.forbid_inline_reverb();
            backend.set_named_insert_chains(2, &[9000, 9002, 9004]);
            for bus in 0..crate::insert::MAX_INSERT_BUSES {
                let slot = crate::insert::effect_slot(1000 + bus as u64, 0);
                assert!(backend.prepare_insert(slot, make(false)).is_none());
            }
            let instrument = crate::insert::instrument_slot(1003);
            assert!(backend.prepare_insert(instrument, make(false)).is_none());
            let note = |chain: u64, frame: u64| {
                let mut note = OnsetEvent::new(frame, 440.0, 0.1, 1.0);
                note.controls.insert_chain = Some(chain);
                note.controls.effects[0] = Some(InsertControls::new(key));
                note
            };
            let mut sounding = note(1003, 0);
            sounding.controls.instrument = Some(InsertControls::new(key).with_note(InsertNote {
                pitch: 69.0,
                velocity: 1.0,
                frames: 48_000,
            }));
            backend.note(sounding);
            let mut output = [0.0; 256];
            backend.process_block(&mut output, 128);
            // The chain on bus 3 has the oldest use.
            backend.insert_last_used.fill(128);
            backend.insert_last_used[3] = 0;
            let fading = |backend: &ScalarBackend| -> Vec<usize> {
                let buses = 0..crate::insert::MAX_INSERT_BUSES;
                buses
                    .filter(|bus| backend.insert_fade_from[*bus] <= backend.frame)
                    .collect()
            };
            let unnamed = crate::insert::effect_slot(9001, 0);
            let _unnamed = backend
                .prepare_insert(unnamed, make(false))
                .expect("no bus is free");
            backend.reclaim_insert_chains();
            assert!(fading(&backend).is_empty(), "a chain with no name");
            let named = crate::insert::effect_slot(9000, 0);
            let refused = backend
                .prepare_insert(named, make(false))
                .expect("no bus is free");
            let before = crate::tripwire::Violations::capture();
            crate::tripwire::audio_scope(|| backend.reclaim_insert_chains());
            let fade_from = backend.frame;
            assert_eq!(fading(&backend), [3]);
            assert_eq!(backend.voices[0].end.cut_from(), Some(fade_from));
            assert_eq!(cuts.load(Ordering::Relaxed), 1);
            // One chain fades at a time, from its first frame.
            crate::tripwire::audio_scope(|| backend.process_block(&mut output, 128));
            let refused = backend
                .prepare_insert(named, refused)
                .expect("no bus is free");
            crate::tripwire::audio_scope(|| backend.reclaim_insert_chains());
            assert_eq!(fading(&backend), [3]);
            assert_eq!(backend.insert_fade_from[3], fade_from);
            // The fade lasts 480 frames. The bus then waits for room for its 2
            // copies in the list of the copies that go back.
            crate::tripwire::audio_scope(|| {
                for _ in 0..2 {
                    backend.process_block(&mut output, 128);
                }
            });
            assert_eq!(backend.insert_chains[3], Some(1003));
            while backend.retired_inserts.len() + 1 < backend.retired_inserts.capacity() {
                backend.retired_inserts.push(make(false));
            }
            crate::tripwire::audio_scope(|| backend.process_block(&mut output, 128));
            assert_eq!(backend.insert_chains[3], Some(1003));
            let fillers = backend.retired_inserts.len();
            backend.retired_inserts.clear();
            crate::tripwire::audio_scope(|| backend.process_block(&mut output, 128));
            assert!(crate::tripwire::Violations::capture().since(before).clean());
            assert_eq!(backend.insert_chains[3], None);
            assert!(backend.voices.is_empty());
            assert_eq!(backend.retired_inserts.len(), 2);
            assert_eq!(drops.load(Ordering::Relaxed), drained + fillers);
            assert!(backend.prepare_insert(named, refused).is_none());
            assert_eq!(backend.insert_chains[3], Some(9000));

            // A bus the reclaim frees serves the chain the list names, and no
            // chain fades for it.
            backend.insert_fade_from[7] = 0;
            let refused = backend
                .prepare_insert(crate::insert::effect_slot(9004, 0), make(false))
                .expect("no bus is free");
            backend.reclaim_insert_chains();
            assert_eq!(backend.insert_chains[7], None);
            assert!(fading(&backend).is_empty(), "a free bus");
            let slot = crate::insert::effect_slot(9004, 0);
            assert!(backend.prepare_insert(slot, refused).is_none());

            // A note of a chain the list names with no bus fades a chain
            // too. A chain the list names keeps its bus, also with the
            // oldest use.
            backend.insert_last_used[3] = 0;
            backend.note(note(9003, backend.frame));
            backend.process_block(&mut output, 128);
            assert!(fading(&backend).is_empty(), "a note with no name");
            backend.note(note(9002, backend.frame));
            backend.process_block(&mut output, 128);
            assert_eq!(fading(&backend), [0]);

            // A note with no chain of its own plays on the chain of its
            // orbit. That chain keeps its bus, also with no name and the
            // oldest use, and its note plays on. A chain with no name and a
            // number of its own fades in its place.
            let mut backend = ScalarBackend::prepared(48_000, 4).unwrap();
            backend.forbid_inline_reverb();
            let names: Vec<u64> = (1001..1064).collect();
            backend.set_named_insert_chains(2, &names);
            let orbit = crate::insert::instrument_slot(2);
            assert!(backend.prepare_insert(orbit, make(false)).is_none());
            for chain in 1000..1063 {
                let slot = crate::insert::effect_slot(chain, 0);
                assert!(backend.prepare_insert(slot, make(false)).is_none());
            }
            let mut drone = OnsetEvent::new(0, 440.0, 0.1, 1.0);
            drone.controls.orbit = 2;
            drone.controls.instrument = Some(InsertControls::new(key).with_score(1));
            backend.note(drone);
            backend.process_block(&mut output, 128);
            backend.insert_last_used.fill(128);
            backend.insert_last_used[2] = 0;
            let cut = cuts.load(Ordering::Relaxed);
            let _refused = backend
                .prepare_insert(crate::insert::effect_slot(1063, 0), make(false))
                .expect("no bus is free");
            backend.reclaim_insert_chains();
            // Bus 0 has the chain 1000.
            assert_eq!(fading(&backend), [0]);
            assert_eq!(backend.voices[0].end.cut_from(), None);
            assert_eq!(cuts.load(Ordering::Relaxed), cut);

            // The active copy goes back when it is not busy and its stage is
            // not heard: an effect stage leaves the order, and an instrument
            // loses its level and its filters. A copy of another key stays.
            let mut backend = ScalarBackend::prepared(48_000, 4).unwrap();
            backend.forbid_inline_reverb();
            // Chain 1000 takes bus 0, with 3 stages and an instrument. Its
            // order is [1, 0].
            let effect = |stage| crate::insert::effect_slot(1000, stage);
            let instrument = crate::insert::instrument_slot(1000);
            for slot in [effect(0), effect(1), effect(2), instrument] {
                assert!(backend.install_insert(slot, make(false)).is_none());
            }
            backend.effect_order[0][..2].copy_from_slice(&[1, 0]);
            let at = |slot: crate::insert::InsertSlot| slot.physical(0);
            let held = |backend: &ScalarBackend, slot| backend.orbit_inserts[at(slot)].is_some();
            let sounds = |backend: &mut ScalarBackend, quiet, unfed| {
                let level = &mut backend.insert_postgains[0];
                (level.quiet, level.unfed) = (quiet, unfed);
            };
            // Each release runs as on the callback: it allocates and frees
            // nothing.
            let release = |backend: &mut ScalarBackend, slot, key, stopped| {
                crate::tripwire::audio_scope(|| backend.release_insert(slot, key, stopped, false));
            };
            let before = crate::tripwire::Violations::capture();
            // A stage in the order is heard while the chain sounds, and while
            // a voice feeds it. A stage the chain does not run is not.
            for (quiet, unfed) in [(0, u16::MAX), (u16::MAX, 0)] {
                sounds(&mut backend, quiet, unfed);
                release(&mut backend, effect(1), key, false);
                assert!(held(&backend, effect(1)), "{quiet} {unfed}");
            }
            // A voice that goes through the chain keeps the stage heard in a
            // silence of its note, until the voice ends.
            let mut through = OnsetEvent::new(backend.frame, 440.0, 0.1, 0.01);
            through.controls.insert_chain = Some(1000);
            for (place, stage) in [1, 0].into_iter().enumerate() {
                let mut controls = InsertControls::new(key);
                controls.set_stage(stage);
                through.controls.effects[place] = Some(controls);
            }
            backend.note(through);
            backend.process_block(&mut output, 128);
            sounds(&mut backend, u16::MAX, u16::MAX);
            release(&mut backend, effect(1), key, false);
            assert!(held(&backend, effect(1)), "a voice goes through the chain");
            while !backend.voices.is_empty() {
                backend.process_block(&mut output, 128);
            }
            sounds(&mut backend, 0, 0);
            release(&mut backend, effect(2), key, false);
            assert!(!held(&backend, effect(2)));
            sounds(&mut backend, u16::MAX, u16::MAX);
            release(&mut backend, effect(1), other, false);
            assert!(held(&backend, effect(1)), "a copy of another key");
            backend.insert_mixes[at(effect(1))].active = Ramp::new(0, 0.0);
            backend.insert_idle_frames[at(effect(1))] = 64;
            release(&mut backend, effect(1), key, false);
            assert!(!held(&backend, effect(1)));
            assert!(!backend.insert_serviced.is_marked(at(effect(1))));
            assert_eq!(backend.effect_order[0][..2], [0, crate::insert::NO_STAGE]);
            assert_eq!(backend.insert_mixes[at(effect(1))].active.target(), 1.0);
            assert_eq!(backend.insert_idle_frames[at(effect(1))], 0);
            let lowpass = crate::FilterControls {
                lowpass: Some(crate::StaticBiquad {
                    frequency_hz: 800.0,
                    q: 1.0,
                }),
                ..Default::default()
            };
            backend.instrument_outputs.filters[0] = [FilterChain::new(lowpass, 48_000); 2];
            backend.instrument_outputs.gains[0].key = key;
            backend.instrument_outputs.gains[0].quiet = INSERT_QUIET_FRAMES - 1;
            release(&mut backend, instrument, key, false);
            assert!(held(&backend, instrument), "an instrument that sounds");
            backend.instrument_outputs.gains[0].quiet = INSERT_QUIET_FRAMES;
            release(&mut backend, instrument, key, false);
            assert!(!held(&backend, instrument));
            assert_eq!(
                backend.instrument_outputs.gains[0].key,
                InsertKey::default()
            );
            assert!(!backend.instrument_outputs.filters[0][0].is_active());
            assert_eq!(backend.retired_inserts.len(), 3);

            // A stopped output past its ramp makes no sound: a busy copy of a
            // heard stage goes back at once, when the list of the copies that
            // go back has a place. A slot with no stage gives nothing back.
            sounds(&mut backend, 0, 0);
            backend.orbit_inserts[at(effect(0))] = Some(make(true));
            while backend.retired_inserts.len() < backend.retired_inserts.capacity() {
                backend.retired_inserts.push(make(false));
            }
            release(&mut backend, effect(0), key, true);
            assert!(held(&backend, effect(0)), "no place");
            backend.retired_inserts.clear();
            let unknown = crate::insert::InsertSlot {
                chain: 1000,
                stage: crate::insert::NO_STAGE,
            };
            release(&mut backend, unknown, key, true);
            release(&mut backend, effect(0), key, true);
            assert!(crate::tripwire::Violations::capture().since(before).clean());
            assert!(!held(&backend, effect(0)));
            assert_eq!(backend.effect_order[0][0], crate::insert::NO_STAGE);
            assert_eq!(backend.retired_inserts.len(), 1);

            // A forced release takes a busy copy of a heard stage too. The
            // stage fades to silence in 240 frames, the copy goes back, and
            // the stage keeps its place in the order. A voice through the
            // stage then sounds nothing, and so does a later note.
            let mut backend = ScalarBackend::prepared(48_000, 4).unwrap();
            backend.forbid_inline_reverb();
            let force = |backend: &mut ScalarBackend, slot, key, stopped| {
                crate::tripwire::audio_scope(|| backend.release_insert(slot, key, stopped, true));
            };
            let play = |backend: &mut ScalarBackend| {
                let mut output = [0.0; 256];
                crate::tripwire::audio_scope(|| backend.process_block(&mut output, 128));
                output
            };
            let prepare = |backend: &mut ScalarBackend, slot, copy| {
                let refused = crate::tripwire::audio_scope(|| backend.prepare_insert(slot, copy));
                assert!(refused.is_none());
            };
            let sounds = |output: [f32; 256]| output.iter().any(|sample| *sample != 0.0);
            let marked = |backend: &ScalarBackend| backend.insert_serviced.get(at(effect(0)));
            let before = crate::tripwire::Violations::capture();
            prepare(&mut backend, effect(0), make(true));
            backend.note(note(1000, 0));
            play(&mut backend);
            assert!(sounds(play(&mut backend)));
            release(&mut backend, effect(0), key, false);
            assert!(held(&backend, effect(0)), "a busy copy");
            assert_eq!(marked(&backend), None);
            let frame = backend.frame;
            force(&mut backend, effect(0), key, false);
            assert_eq!(marked(&backend), Some((key, frame)));
            assert!(sounds(play(&mut backend)));
            let faded = play(&mut backend);
            assert!(faded[2 * 112..].iter().all(|sample| *sample == 0.0));
            assert!(!held(&backend, effect(0)));
            assert_eq!(backend.retired_inserts.len(), 1);
            assert_eq!(backend.effect_order[0][..2], [0, crate::insert::NO_STAGE]);
            assert!(!sounds(play(&mut backend)), "a voice through the stage");
            let missing = backend.missing_insert_events();
            backend.note(note(1000, backend.frame));
            assert!(!sounds(play(&mut backend)), "a later note");
            assert_eq!(backend.missing_insert_events(), missing);
            assert_eq!(backend.effect_order[0][..2], [0, crate::insert::NO_STAGE]);
            // A fade that ends inside a long block writes silence to the end
            // of the block, not the input of the stage.
            for frames in [480, 1024] {
                let mut backend = ScalarBackend::prepared(48_000, 4).unwrap();
                backend.forbid_inline_reverb();
                prepare(&mut backend, effect(0), make(true));
                backend.note(note(1000, 0));
                play(&mut backend);
                assert!(sounds(play(&mut backend)));
                force(&mut backend, effect(0), key, false);
                let mut output = vec![0.0; 2 * frames];
                backend.process_block(&mut output, frames);
                assert!(
                    output[2 * 240..].iter().all(|sample| *sample == 0.0),
                    "{frames}"
                );
                assert!(!held(&backend, effect(0)));
                assert!(backend.insert_serviced.is_marked(at(effect(0))));
            }

            // A copy of the key takes the active place at once, with no
            // note, and fades in from silence in 240 frames. The mark ends
            // with the fade.
            prepare(&mut backend, effect(0), make(true));
            assert!(held(&backend, effect(0)));
            let rising = play(&mut backend);
            assert!(rising[0].abs() < 0.001 && sounds(rising));
            assert!(marked(&backend).is_some());
            play(&mut backend);
            assert_eq!(marked(&backend), None);
            assert!(!backend.insert_mixes[at(effect(0))].moving());

            // A mark whose copy does not come back ends 24 000 frames after
            // its frame. The stage leaves the order, and a later note plays
            // with no copy on its frame.
            let frame = backend.frame;
            force(&mut backend, effect(0), key, false);
            while marked(&backend).is_some() {
                assert!(backend.frame < frame + 24_128, "the mark did not end");
                assert_eq!(backend.effect_order[0][0], 0);
                play(&mut backend);
            }
            let ended = backend.frame - 128;
            assert!(ended >= frame + 24_000 && ended < frame + 24_128);
            assert_eq!(backend.effect_order[0][0], crate::insert::NO_STAGE);
            while !backend.voices.is_empty() {
                play(&mut backend);
            }
            // Short notes from here on, so the chain is soon quiet again.
            let short = |key, frame| {
                let mut short = note(1000, frame);
                short.duration_secs = 0.01;
                short.controls.effects[0] = Some(InsertControls::new(key));
                short
            };
            backend.note(short(key, backend.frame + 64));
            let dry = play(&mut backend);
            assert!(dry[..2 * 64].iter().all(|sample| *sample == 0.0));
            assert!(dry[2 * 64..].iter().any(|sample| *sample != 0.0));
            assert_eq!(backend.missing_insert_events(), missing + 1);

            // A copy of another key that swaps in at a note ends the mark too.
            // On a quiet chain it takes its level at once.
            prepare(&mut backend, effect(0), make(true));
            backend.note(short(key, backend.frame));
            play(&mut backend);
            force(&mut backend, effect(0), key, false);
            play(&mut backend);
            play(&mut backend);
            assert!(marked(&backend).is_some() && !held(&backend, effect(0)));
            while !backend.voices.is_empty() {
                play(&mut backend);
            }
            play(&mut backend);
            let copy = Box::new(Probe {
                key: other,
                busy: true,
                drops: Arc::clone(&drops),
                cuts: Arc::clone(&cuts),
            }) as Box<dyn OrbitInsert>;
            prepare(&mut backend, effect(0), copy);
            assert!(!held(&backend, effect(0)), "a copy of another key waits");
            backend.note(short(other, backend.frame));
            play(&mut backend);
            assert_eq!(marked(&backend), None);
            assert_eq!(backend.orbit_insert_key(effect(0)), Some(other));
            assert!(!backend.insert_mixes[at(effect(0))].moving());

            // A forced release of an instrument fades its sound out in 240
            // frames, and its copy goes back with no mark. A copy of the key
            // then waits for the next note and plays it.
            while !backend.voices.is_empty() {
                play(&mut backend);
            }
            let instrument = crate::insert::instrument_slot(1000);
            let hum = |backend: &ScalarBackend, key| {
                let mut event = OnsetEvent::new(backend.frame, 440.0, 0.1, 1.0);
                event.controls.insert_chain = Some(1000);
                event.controls.instrument = Some(InsertControls::new(key).with_note(InsertNote {
                    pitch: 69.0,
                    velocity: 1.0,
                    frames: 48_000,
                }));
                event
            };
            prepare(&mut backend, instrument, Box::new(Hum(key)) as Box<_>);
            backend.note(hum(&backend, key));
            play(&mut backend);
            assert!(sounds(play(&mut backend)));
            force(&mut backend, instrument, key, false);
            assert!(sounds(play(&mut backend)));
            let faded = play(&mut backend);
            assert!(faded[2 * 112..].iter().all(|sample| *sample == 0.0));
            assert!(!held(&backend, instrument));
            assert!(!backend.insert_serviced.is_marked(at(instrument)));
            assert_eq!(
                backend.instrument_outputs.gains[0].key,
                InsertKey::default()
            );
            prepare(&mut backend, instrument, Box::new(Hum(key)) as Box<_>);
            assert!(!held(&backend, instrument), "the copy waits for a note");
            backend.note(hum(&backend, key));
            play(&mut backend);
            assert!(held(&backend, instrument));
            assert!(sounds(play(&mut backend)));
            // A copy of another key that swaps in during the fade of a forced
            // release takes its level at once, and stays.
            force(&mut backend, instrument, key, false);
            prepare(&mut backend, instrument, Box::new(Hum(other)) as Box<_>);
            backend.note(hum(&backend, other));
            assert!(sounds(play(&mut backend)));
            play(&mut backend);
            play(&mut backend);
            assert_eq!(backend.orbit_insert_key(instrument), Some(other));
            assert!(sounds(play(&mut backend)));

            // A stopped backend gives the copy back at once, forced or not,
            // with no mark.
            prepare(&mut backend, effect(0), make(true));
            backend.note(note(1000, backend.frame));
            play(&mut backend);
            assert!(held(&backend, effect(0)));
            force(&mut backend, effect(0), key, true);
            force(&mut backend, instrument, other, true);
            assert!(!held(&backend, effect(0)) && !held(&backend, instrument));
            assert_eq!(marked(&backend), None);
            assert_eq!(backend.effect_order[0][0], crate::insert::NO_STAGE);
            // A stop ends a mark set before it.
            prepare(&mut backend, effect(0), make(true));
            backend.note(note(1000, backend.frame));
            play(&mut backend);
            force(&mut backend, effect(0), key, false);
            play(&mut backend);
            play(&mut backend);
            assert!(marked(&backend).is_some() && !held(&backend, effect(0)));
            crate::tripwire::audio_scope(|| backend.reset_at(backend.frame));
            assert_eq!(marked(&backend), None);
            assert_eq!(backend.effect_order[0][0], crate::insert::NO_STAGE);
            assert!(crate::tripwire::Violations::capture().since(before).clean());
        }

        /// A copy that a forced release takes away misses the frames of its
        /// restart. It comes back on the clock of the last note of its slot,
        /// moved on by the frames since that note.
        #[test]
        fn a_copy_back_from_a_forced_release_takes_the_clock_of_the_score() {
            type Syncs = Arc<std::sync::Mutex<Vec<(f64, f32, u32)>>>;
            struct Clocked {
                key: InsertKey,
                syncs: Syncs,
            }
            impl OrbitInsert for Clocked {
                fn key(&self) -> InsertKey {
                    self.key
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn process(&mut self, _: &mut [f32], _: &mut [f32]) {}
                fn sync(&mut self, beats: f64, tempo: f32, frames: u32) {
                    self.syncs.lock().unwrap().push((beats, tempo, frames));
                }
                fn busy(&self) -> bool {
                    true
                }
            }
            let key = InsertKey {
                plugin: 1,
                preset: 0,
            };
            let syncs = Syncs::default();
            let taken = || std::mem::take(&mut *syncs.lock().unwrap());
            let mut backend = ScalarBackend::prepared(48_000, 4).unwrap();
            backend.forbid_inline_reverb();
            let slot = crate::insert::effect_slot(1000, 0);
            let copy = Box::new(Clocked {
                key,
                syncs: Arc::clone(&syncs),
            });
            assert!(backend.prepare_insert(slot, copy).is_none());
            // A note on its 8th quarter note, at 120 quarter notes a minute.
            let mut event = OnsetEvent::new(0, 440.0, 0.1, 1.0);
            event.controls.insert_chain = Some(1000);
            event.controls.effects[0] = Some(InsertControls::new(key).with_clock(8.0, 120.0));
            backend.note(event);
            let mut output = [0.0; 256];
            backend.process_block(&mut output, 128);
            assert_eq!(taken(), [(8.0, 120.0, 0)]);
            backend.release_insert(slot, key, false, true);
            while backend.orbit_inserts[slot.physical(0)].is_some() {
                backend.process_block(&mut output, 128);
            }
            let copy = backend.take_retired_insert().expect("the copy went back");
            while backend.frame < 12_000 {
                backend.process_block(&mut output, 128);
            }
            assert!(backend.prepare_insert(slot, copy).is_none());
            let [(beats, tempo, frames)] = taken()[..] else {
                panic!("the copy that came back took no clock");
            };
            let expected = 8.0 + backend.frame as f64 / 48_000.0 * 2.0;
            assert!((beats - expected).abs() < 1e-9, "{beats} is not {expected}");
            assert_eq!((tempo, frames), (120.0, 0));
        }

        /// With a list of names from the host, a chain the score has keeps its
        /// insert through a long silence, also when its plugin is never silent.
        /// A chain with no name leaves after a short silence, or after the
        /// limit and its fade.
        #[test]
        fn named_chains_stay_and_the_others_leave_after_their_tail() {
            struct Still(InsertKey);
            impl OrbitInsert for Still {
                fn key(&self) -> InsertKey {
                    self.0
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn process(&mut self, _: &mut [f32], _: &mut [f32]) {}
            }
            let key = InsertKey {
                plugin: 1,
                preset: 0,
            };
            let limit = 48_000 * INSERT_IDLE_SECONDS;
            let fade = (CUT_FADE_SECS * 48_000.0) as u64;
            let mut backend = ScalarBackend::prepared(48_000, 4).unwrap();
            backend.forbid_inline_reverb();
            // Buses 0 to 3: named and silent, named and never silent, no name
            // and silent, no name and never silent.
            for chain in 1000..1004u64 {
                let slot = crate::insert::effect_slot(chain, 0);
                assert!(backend.install_insert(slot, Box::new(Still(key))).is_none());
            }
            for order in &mut backend.effect_order[..4] {
                order[0] = 0;
            }
            backend.set_named_insert_chains(2, &[1000, 1001]);
            let held = |backend: &ScalarBackend| -> Vec<u64> {
                backend.insert_chains.iter().flatten().copied().collect()
            };
            // A long time with no note. The silent inserts sleep.
            backend.frame = u64::from(limit) * 2;
            backend.insert_idle_frames.fill(limit);
            backend.insert_idle_frames[1] = 0;
            backend.insert_idle_frames[3] = 0;
            // A chain with no name leaves after 1 s of silence, not before.
            backend.insert_idle_frames[2] = 48_000 * INSERT_QUIET_SECONDS - 1;
            backend.reclaim_insert_chains();
            assert_eq!(held(&backend), [1000, 1001, 1002, 1003]);
            backend.insert_idle_frames[2] += 1;
            backend.reclaim_insert_chains();
            assert_eq!(held(&backend), [1000, 1001, 1003]);
            let fade_from = backend.frame + u64::from(limit);
            assert_eq!(
                backend.insert_fade_from[..4],
                [u64::MAX, u64::MAX, u64::MAX, fade_from]
            );
            // The chain that still sounds has the time of the limit.
            backend.frame = fade_from + fade - 1;
            backend.reclaim_insert_chains();
            assert_eq!(held(&backend), [1000, 1001, 1003]);
            backend.frame = fade_from + fade;
            backend.reclaim_insert_chains();
            assert_eq!(held(&backend), [1000, 1001]);
            assert_eq!(backend.retired_inserts.len(), 2);
            // A chain with a new insert has a moment for its name.
            for chain in [1005, 1006] {
                let late = crate::insert::effect_slot(chain, 0);
                assert!(backend.prepare_insert(late, Box::new(Still(key))).is_none());
            }
            backend.reclaim_insert_chains();
            assert_eq!(held(&backend), [1000, 1001, 1005, 1006]);
            backend.set_named_insert_chains(4, &[1000, 1001, 1006]);
            backend.frame += 48_000;
            backend.reclaim_insert_chains();
            assert_eq!(held(&backend), [1000, 1001, 1006]);
            // With each bus held, a named chain with no use for the limit gives
            // its bus to the next chain.
            backend.frame += u64::from(limit);
            for chain in 2000..2061u64 {
                let slot = crate::insert::effect_slot(chain, 0);
                assert!(backend.prepare_insert(slot, Box::new(Still(key))).is_none());
            }
            let names: Vec<u64> = held(&backend);
            assert_eq!(names.len(), crate::insert::MAX_INSERT_BUSES);
            backend.set_named_insert_chains(6, &names);
            backend.reclaim_insert_chains();
            // The chain that is never silent stays: its sound is in use.
            let mut stay = vec![1001];
            stay.extend(2000..2061u64);
            assert_eq!(held(&backend), stay);
        }

        /// A full list has each chain of the score. A chain the list does not
        /// name leaves after a short silence, as with a shorter list. The
        /// chain of an orbit that a full list leaves out stays, as with no
        /// list.
        #[test]
        fn a_full_list_of_names_takes_the_other_chains_after_a_short_silence() {
            struct Still(InsertKey);
            impl OrbitInsert for Still {
                fn key(&self) -> InsertKey {
                    self.0
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn process(&mut self, _: &mut [f32], _: &mut [f32]) {}
            }
            let key = InsertKey {
                plugin: 1,
                preset: 0,
            };
            let held = |slot: crate::insert::InsertSlot, names: &[u64]| -> bool {
                let mut backend = ScalarBackend::prepared(48_000, 4).unwrap();
                backend.forbid_inline_reverb();
                assert!(backend.install_insert(slot, Box::new(Still(key))).is_none());
                backend.effect_order[0][0] = 0;
                backend.set_named_insert_chains(2, names);
                backend.frame = 48_000 * 2;
                backend.insert_idle_frames.fill(48_000 * 2);
                backend.reclaim_insert_chains();
                backend.insert_chains.contains(&Some(slot.chain))
            };
            let plugin = crate::insert::effect_slot(5000, 0);
            let others: Vec<u64> = (6000..6064).collect();
            assert_eq!(others.len(), crate::insert::MAX_INSERT_BUSES);
            assert!(!held(plugin, &others), "a full list");
            assert!(!held(plugin, &others[..63]), "a shorter list");
            let named: Vec<u64> = std::iter::once(5000).chain(6000..6063).collect();
            assert!(held(plugin, &named), "a full list with the chain");
            // A full list leaves out the chain of an orbit until its next
            // Csound note. That chain stays, as with no list.
            let orbit = crate::insert::instrument_slot(2);
            assert!(held(orbit, &others), "the chain of an orbit");
            assert!(
                !held(orbit, &others[..63]),
                "the chain of an orbit and a shorter list"
            );
        }

        /// An instrument that is never silent, in a chain the score no longer
        /// has: the sound has the time of the limit, then a short fade, and the
        /// chain leaves. A note in that time takes the chain out of its fade.
        #[test]
        fn a_chain_with_no_name_and_no_silence_fades_and_leaves() {
            struct Drone(InsertKey);
            impl OrbitInsert for Drone {
                fn key(&self) -> InsertKey {
                    self.0
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                    left.fill(0.5);
                    right.fill(0.5);
                }
            }
            let key = InsertKey {
                plugin: 3,
                preset: 0,
            };
            let mut backend = ScalarBackend::prepared(48_000, 4).unwrap();
            backend.forbid_inline_reverb();
            let slot = crate::insert::instrument_slot(3000);
            assert!(backend.install_insert(slot, Box::new(Drone(key))).is_none());
            let note = |frame: u64| {
                let mut event = OnsetEvent::new(frame, 440.0, 1.0, 0.001);
                event.controls.postgain = 1.0;
                event.controls.insert_chain = Some(3000);
                event.controls.instrument = Some(InsertControls::new(key));
                event
            };
            backend.note(note(0));
            // The score has no chain now.
            backend.set_named_insert_chains(2, &[]);
            let mut output = vec![0.0; 1024];
            let bus = backend
                .insert_chains
                .iter()
                .position(|chain| *chain == Some(3000));
            let bus = bus.expect("the chain has a bus");
            // The note ends, and the chain has no use.
            while backend.insert_fade_from[bus] == u64::MAX {
                backend.process_block(&mut output, 512);
                assert!(backend.frame < 48_000, "the chain never was free");
            }
            assert_eq!(output[1022..], [0.5; 2]);
            let limit = u64::from(48_000 * INSERT_IDLE_SECONDS);
            assert!(backend.insert_fade_from[bus] >= limit);
            // The test does not wait 30 seconds: the fade starts 256 frames
            // from now.
            backend.insert_fade_from[bus] = backend.frame + 256;
            backend.process_block(&mut output, 512);
            let left: Vec<f32> = output
                .as_chunks::<2>()
                .0
                .iter()
                .map(|frame| frame[0])
                .collect();
            assert_eq!(left[..257], [0.5; 257]);
            assert!(left[257..].windows(2).all(|pair| pair[1] < pair[0]));
            assert!((left[256 + 240] - 0.25).abs() < 1e-4, "{}", left[256 + 240]);
            // A note takes the chain out of its fade, at the full level. Its
            // instrument has 64 frames of latency.
            let mut latent = note(backend.frame);
            latent.controls.instrument = Some(InsertControls::new(key).with_latency(64));
            backend.note(latent);
            backend.process_block(&mut output, 512);
            assert_eq!(output[..2], [0.5; 2]);
            assert!(backend.insert_fade_from[bus] > backend.frame);
            assert_eq!(backend.largest_insert_lead(), 64);
            // With no more note, the fade runs to its end and the chain leaves.
            // The lead of the chain, a level change and an instrument gain
            // change it still owes leave with it.
            while backend.insert_fade_from[bus] == u64::MAX {
                backend.process_block(&mut output, 512);
            }
            backend.insert_fade_from[bus] = backend.frame;
            backend.level_changes.push(LevelChange {
                bus,
                frame: u64::MAX,
                owner: (u64::MAX, 0),
                postgain: 1.0,
            });
            backend
                .instrument_outputs
                .changes
                .push(InstrumentGainChange {
                    bus,
                    frame: u64::MAX,
                    value: InstrumentGain::default(),
                });
            backend.process_block(&mut output, 512);
            assert_eq!(output[1022..], [0.0; 2]);
            assert_eq!(backend.insert_chains[bus], None);
            assert_eq!(backend.retired_inserts.len(), 1);
            assert_eq!(backend.largest_insert_lead(), 0);
            assert!(backend.level_changes.is_empty());
            assert!(backend.instrument_outputs.changes.is_empty());
        }

        /// The output of a chain follows the orbit of its newest note. The
        /// copy keeps its state, and the delay of a native note through the
        /// chain is the delay of the chain: its echoes move with the chain.
        #[test]
        fn an_orbit_move_keeps_the_insert_state_and_the_chain_delay() {
            for instrument in [false, true] {
                let key = InsertKey {
                    plugin: 7,
                    preset: 0,
                };
                let builds = Arc::new(AtomicUsize::new(0));
                let resets = Arc::new(AtomicUsize::new(0));
                let make_backend = |moved: bool| {
                    let mut backend = ScalarBackend::prepared(48_000, 16).unwrap();
                    backend.orbit_pairs[2] = u8::from(moved);
                    let builds = Arc::clone(&builds);
                    let resets = Arc::clone(&resets);
                    backend.set_insert_provider(Arc::new(move |wanted, _, _| {
                        assert_eq!(wanted, key);
                        builds.fetch_add(1, Ordering::Relaxed);
                        Some(Box::new(StatefulInsert {
                            key,
                            memory: [0.0; 2],
                            held: 0,
                            resets: Arc::clone(&resets),
                        }))
                    }));
                    for (frame, orbit) in [(0, 1), (639, 2), (1024, 1), (1536, 2)] {
                        let mut event = OnsetEvent::new(frame, 440.0, 0.25, 0.04);
                        event.controls.orbit = if moved { orbit } else { 1 };
                        event.controls.insert_chain = Some(1);
                        let mut insert = InsertControls::new(key);
                        if instrument {
                            if frame == 0 {
                                insert = insert.with_note(InsertNote {
                                    pitch: 69.0,
                                    velocity: 0.5,
                                    frames: 768,
                                });
                            }
                            event.controls.instrument = Some(insert);
                        } else {
                            event.controls.effects[0] = Some(insert);
                        }
                        if frame == 0 && !instrument {
                            event.controls.delay = Some(crate::backend::DelayControls {
                                wet: 0.3,
                                time_secs: 256.0 / 48_000.0,
                                feedback: 0.5,
                            });
                        } else if frame != 0 && !instrument {
                            event.gain = 0.0;
                        }
                        backend.note(event);
                    }
                    backend
                };
                let mut baseline = make_backend(false);
                let mut moved = make_backend(true);
                let slot = if instrument {
                    crate::insert::instrument_slot(1)
                } else {
                    crate::insert::effect_slot(1, 0)
                };
                let mut identity = None;
                let mut expected = [0.0; 256];
                let mut actual = [0.0; 256];
                for block in 0..16 {
                    baseline.process_block(&mut expected, 128);
                    moved.process_block(&mut actual, 128);
                    for (actual, routed) in actual.iter_mut().zip(moved.orbit_mix(2, 128)) {
                        *actual += routed;
                    }
                    let pointer = moved.orbit_inserts[slot.physical(1)].as_deref().unwrap()
                        as *const dyn OrbitInsert;
                    let pointer = pointer as *const ();
                    assert_eq!(*identity.get_or_insert(pointer), pointer);
                    for (expected, actual) in expected.iter().zip(actual) {
                        assert!((expected - actual).abs() < 1e-6, "block {block}");
                    }
                    // The line of the chain holds the same echoes after a move,
                    // and no orbit delay runs.
                    let line = |backend: &ScalarBackend| {
                        let room = backend.chain_rooms[1].as_deref();
                        let delay = room.and_then(|room| room.delay.as_ref());
                        delay.map(|delay| [delay.left.clone(), delay.right.clone()])
                    };
                    assert_eq!(line(&moved).is_some(), !instrument);
                    assert!(line(&moved) == line(&baseline), "block {block}");
                    assert!(!moved.orbit_delays[1].active && !moved.orbit_delays[2].active);
                    if block == 3 {
                        assert_eq!(moved.insert_outputs[1], 1);
                        assert!(
                            moved.orbit_blocks[2]
                                .iter()
                                .flatten()
                                .all(|value| *value == 0.0)
                        );
                    }
                    if block == 4 {
                        assert_eq!(moved.insert_outputs[1], 2);
                        // Route selection follows block activation: this onset
                        // at 639 moves the old sound from frame 512, 127 early.
                        assert!(moved.orbit_mix(2, 128)[0].abs() > 0.01);
                        assert!(
                            moved.orbit_blocks[2]
                                .iter()
                                .flatten()
                                .any(|value| value.abs() > 0.01)
                        );
                        if !instrument {
                            // The echoes of the old note go with its chain.
                            assert!(
                                moved.orbit_blocks[1]
                                    .iter()
                                    .flatten()
                                    .all(|value| *value == 0.0)
                            );
                            let old = moved
                                .voices
                                .iter()
                                .find(|voice| voice.start_frame == 0)
                                .unwrap();
                            assert_eq!((old.orbit, old.route.bus()), (1, Some(1)));
                        }
                    }
                    if block == 8 {
                        assert_eq!(moved.insert_outputs[1], 1);
                    }
                }
                assert_eq!(builds.load(Ordering::Relaxed), 2);
                assert_eq!(resets.load(Ordering::Relaxed), 0);
                assert_eq!(moved.missing_insert_events(), 0);
            }

            // SBD connects its graph 100 ms before its source onset. The insert
            // follows the same graph while the oscillator phase remains parked.
            let mut backend = ScalarBackend::prepared(48_000, 1).unwrap();
            let key = InsertKey {
                plugin: 7,
                preset: 0,
            };
            backend.set_insert_provider(Arc::new(move |_, _, _| {
                Some(Box::new(StatefulInsert {
                    key,
                    memory: [0.0; 2],
                    held: 0,
                    resets: Arc::new(AtomicUsize::new(0)),
                }))
            }));
            let mut event = OnsetEvent::new(6336, 43.653_53, 0.25, 1.0);
            event.synth = Some(crate::backend::SynthSource::Sbd {
                decay_secs: 0.5,
                pdecay_secs: 0.5,
                penv_semitones: 36.0,
                stop_secs: 0.51,
            });
            event.controls.orbit = 2;
            event.controls.insert_chain = Some(1);
            event.controls.effects[0] = Some(InsertControls::new(key));
            backend.note(event);
            let mut output = [0.0; 256];
            for _ in 0..12 {
                backend.process_block(&mut output, 128);
            }
            assert_eq!(backend.insert_outputs[1], 1);
            backend.process_block(&mut output, 128);
            assert_eq!(backend.insert_outputs[1], 2);
            let voice = &backend.voices[0];
            assert_eq!(voice.graph_start_frame, 1536);
            assert_eq!(voice.start_frame - voice.graph_start_frame, 4800);
            assert!(matches!(&voice.source, VoiceSource::Sbd { phase, .. } if *phase == 0.0));
        }

        #[test]
        fn native_postgain_follows_nonlinear_inserts_at_each_onset() {
            struct SquareTail {
                key: InsertKey,
                memory: [f32; 2],
            }
            impl OrbitInsert for SquareTail {
                fn key(&self) -> InsertKey {
                    self.key
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                    for (left, right) in left.iter_mut().zip(right) {
                        for (channel, sample) in [left, right].into_iter().enumerate() {
                            self.memory[channel] = *sample * *sample + self.memory[channel] * 0.5;
                            *sample = self.memory[channel];
                        }
                    }
                }
            }
            let changes = [
                (0, 0.5),
                (63, 0.0),
                (127, 2.0),
                (128, 0.25),
                (191, 3.0),
                (191, 0.4),
                (255, 1.5),
            ];
            for stereo in [false, true] {
                for chunks in [&[512][..], &[64, 64, 128, 256][..]] {
                    let render = |postgain: bool, gain: f32| {
                        let mut backend = ScalarBackend::prepared(48_000, changes.len()).unwrap();
                        backend.set_insert_provider(Arc::new(|key, _, _| {
                            Some(Box::new(SquareTail {
                                key,
                                memory: [0.0; 2],
                            }))
                        }));
                        for (frame, post) in changes {
                            let duration = if frame == 0 { 0.04 } else { 0.001 };
                            let mut event = OnsetEvent::new(frame, 440.0, 0.03 * gain, duration);
                            event.controls.envelope.release_secs = 0.0;
                            event.controls.postgain = if postgain { post } else { 1.0 };
                            event.controls.effects[0] = Some(InsertControls::new(InsertKey {
                                plugin: 1,
                                preset: 0,
                            }));
                            if stereo {
                                event.synth = Some(crate::backend::SynthSource::Supersaw {
                                    voices: 3.0,
                                    freqspread: 0.18,
                                    panspread: 0.6,
                                });
                            }
                            backend.note(event);
                        }
                        let mut output = vec![0.0; 1024];
                        let mut cursor = 0;
                        for &frames in chunks {
                            backend.process_block(
                                &mut output[cursor * 2..(cursor + frames) * 2],
                                frames,
                            );
                            cursor += frames;
                        }
                        assert_eq!(backend.missing_insert_events(), 0);
                        output
                    };
                    let baseline = render(false, 1.0);
                    let actual = render(true, 1.0);
                    let half_gain = render(false, 0.5);
                    assert!(baseline.iter().any(|sample| sample.abs() > 0.0001));
                    // The first note sets the level of the chain. A later note
                    // that comes while the chain sounds keeps what the level
                    // had of the level before, and loses that part in 5 ms. A
                    // note that comes in silence sets the level at once.
                    let mut value = changes[0].1;
                    let (mut applied, mut offset) = (value, Ramp::new(0, 0.0));
                    let mut silent = INSERT_QUIET_FRAMES;
                    for (frame, ((samples, baseline), half)) in actual
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .zip(baseline.as_chunks::<2>().0)
                        .zip(half_gain.as_chunks::<2>().0)
                        .enumerate()
                    {
                        let mut now = changes
                            .iter()
                            .skip(1)
                            .filter(|change| change.0 == frame as u64);
                        if let Some((_, postgain)) = now.next_back() {
                            offset = Ramp::new(0, 0.0);
                            if silent < INSERT_QUIET_FRAMES {
                                offset.declick_from(Ramp::new(0, applied - postgain), 48_000);
                            }
                            value = *postgain;
                        }
                        applied = value + offset.next();
                        silent = match baseline[0] == 0.0 && baseline[1] == 0.0 {
                            true => silent.saturating_add(1),
                            false => 0,
                        };
                        for channel in 0..2 {
                            let expected = baseline[channel] * applied;
                            assert!(
                                (samples[channel] - expected).abs() < 1e-6,
                                "stereo {stereo}, frame {frame}: {} expected {expected}",
                                samples[channel]
                            );
                            assert!((half[channel] - baseline[channel] * 0.25).abs() < 1e-6);
                        }
                    }
                }
            }

            // A chain with latency: an effect that passes its input 480
            // frames late. A note aimed 480 frames before its onset gives the
            // chain its level on the frame of its output, also when its
            // voice ends before that frame.
            struct Late {
                key: InsertKey,
                line: std::collections::VecDeque<[f32; 2]>,
            }
            impl OrbitInsert for Late {
                fn key(&self) -> InsertKey {
                    self.key
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                    for (left, right) in left.iter_mut().zip(right) {
                        self.line.push_back([*left, *right]);
                        [*left, *right] = self.line.pop_front().expect("a frame");
                    }
                }
            }
            let instrument = InsertKey {
                plugin: 7,
                preset: 0,
            };
            let effect = InsertKey {
                plugin: 8,
                preset: 0,
            };
            // A long note on frame 992 and a note on frame 2016 shorter than
            // the latency, each aimed 480 frames early. With `held` the
            // notes play the instrument through the effect.
            let render = |postgain: f32, held: bool| {
                let mut backend = ScalarBackend::prepared(48_000, 2).unwrap();
                backend.set_insert_provider(Arc::new(move |key, _, _| {
                    let insert: Box<dyn OrbitInsert> = match key == instrument {
                        true => Box::new(StatefulInsert {
                            key,
                            memory: [0.0; 2],
                            held: 0,
                            resets: Arc::new(AtomicUsize::new(0)),
                        }),
                        false => Box::new(Late {
                            key,
                            line: std::iter::repeat_n([0.0; 2], 480).collect(),
                        }),
                    };
                    Some(insert)
                }));
                for (frame, seconds, post) in [(512, 0.05, 1.0), (1_536, 0.001, postgain)] {
                    let mut event = OnsetEvent::new(frame, 440.0, 0.1, seconds);
                    event.controls.envelope.release_secs = 0.0;
                    event.controls.postgain = post;
                    event.controls.lead = 480;
                    event.controls.effects[0] = Some(InsertControls::new(effect).with_latency(480));
                    if held {
                        let note = InsertNote {
                            pitch: 69.0,
                            velocity: 1.0,
                            frames: if frame == 512 { 4_096 } else { 4 },
                        };
                        let controls = InsertControls::new(instrument).with_note(note);
                        event.controls.instrument = Some(controls);
                    }
                    backend.note(event);
                }
                let mut output = vec![0.0; 2 * 4_096];
                for chunk in output.chunks_mut(256) {
                    backend.process_block(chunk, 128);
                }
                assert_eq!(backend.missing_insert_events(), 0);
                output
            };
            const OUTPUT: usize = 2_016;
            for held in [false, true] {
                let (moved, kept) = (render(0.25, held), render(1.0, held));
                let sounds = &moved[(OUTPUT - 8) * 2..OUTPUT * 2];
                assert!(sounds.iter().any(|sample| *sample != 0.0), "held {held}");
                assert!(
                    moved[..OUTPUT * 2] == kept[..OUTPUT * 2],
                    "held {held}: early"
                );
                assert_ne!(moved[OUTPUT * 2], kept[OUTPUT * 2], "held {held}: no level");
            }
        }

        /// The level after a chain of effects is a ramp only while the chain
        /// still sounds: a note after silence has its level on its first frame.
        /// The level also moves when only the tail of an effect still sounds.
        /// So does a new stage. A new copy of a stage fades in, and the copy
        /// before fades out.
        #[test]
        fn a_chain_level_moves_on_a_tail_and_is_exact_after_silence() {
            /// Passes its input, with a tail of `decay` for each frame.
            struct Tail(InsertKey, f32, [f32; 2]);
            impl OrbitInsert for Tail {
                fn key(&self) -> InsertKey {
                    self.0
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                    for (left, right) in left.iter_mut().zip(right) {
                        for (channel, sample) in [left, right].into_iter().enumerate() {
                            self.2[channel] = *sample + self.2[channel] * self.1;
                            *sample = self.2[channel];
                        }
                    }
                }
            }
            /// Halves its input.
            struct Half(InsertKey);
            impl OrbitInsert for Half {
                fn key(&self) -> InsertKey {
                    self.0
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                    for sample in left.iter_mut().chain(right) {
                        *sample *= 0.5;
                    }
                }
            }
            let effect = InsertKey {
                plugin: 1,
                preset: 0,
            };
            let half = InsertKey {
                plugin: 2,
                preset: 0,
            };
            // Two native notes through the effect: the second note has
            // `postgain`, and starts at frame 1024. With `halves` the second
            // note has an effect that halves at that place. At place 1 it is a
            // new stage. At place 0 it is a new copy of stage 0.
            let native = |decay: f32, first_secs: f32, postgain: f32, halves: Option<usize>| {
                let mut backend = ScalarBackend::prepared(48_000, 2).unwrap();
                backend.set_insert_provider(Arc::new(move |key, _, _| {
                    let insert: Box<dyn OrbitInsert> = match key == half {
                        true => Box::new(Half(key)),
                        false => Box::new(Tail(key, decay, [0.0; 2])),
                    };
                    Some(insert)
                }));
                for (frame, seconds, post) in [(0, first_secs, 1.0), (1024, 0.01, postgain)] {
                    let mut event = OnsetEvent::new(frame, 440.0, 0.1, seconds);
                    event.controls.envelope.release_secs = 0.0;
                    event.controls.postgain = post;
                    event.controls.effects[0] = Some(InsertControls::new(effect));
                    if let Some(place) = halves.filter(|_| frame == 1024) {
                        event.controls.effects[place] = Some(InsertControls::new(half));
                    }
                    backend.note(event);
                }
                let mut output = vec![0.0; 4096];
                for chunk in output.chunks_mut(1024) {
                    backend.process_block(chunk, 512);
                }
                output
            };
            // The first note and its tail end a long time before the second
            // note: the second note has its level at once, and so does the
            // new stage.
            let (plain, quiet) = (
                native(0.5, 0.001, 1.0, None),
                native(0.5, 0.001, 0.25, None),
            );
            let halved = native(0.5, 0.001, 1.0, Some(1));
            assert!(plain[2048..3000].iter().any(|sample| sample.abs() > 0.01));
            assert_eq!(plain[1900..2048], [0.0; 148], "silence before the note");
            for (frame, (plain, quiet)) in plain.iter().zip(&quiet).enumerate().skip(2048) {
                assert!((quiet - plain * 0.25).abs() < 1e-6, "frame {}", frame / 2);
                let expected = plain * 0.5;
                assert!(
                    halved[frame] == expected
                        || (halved[frame] == 0.0 && expected.abs() < f32::MIN_POSITIVE),
                    "frame {}: left {} != right {}",
                    frame / 2,
                    halved[frame],
                    expected,
                );
            }
            // The tail of the first note still sounds: the level moves, and
            // the new stage fades in.
            let plain = native(0.9995, 0.001, 1.0, None);
            let (moved, halved) = (
                native(0.9995, 0.001, 0.25, None),
                native(0.9995, 0.001, 1.0, Some(1)),
            );
            assert!(plain[2040].abs() > 0.01, "the tail sounds");
            assert!((moved[2048] - plain[2048]).abs() < plain[2048].abs() * 0.01);
            assert!((halved[2048] - plain[2048]).abs() < plain[2048].abs() * 0.01);
            let after = 2048 + 2 * 240;
            assert!((moved[after] - plain[after] * 0.25).abs() < 1e-6);
            assert_eq!(halved[after], plain[after] * 0.5);
            // A new copy at stage 0 while the tail sounds: the copy before
            // fades out in 5 ms, and the new copy fades in. The input of the
            // stage has the rest of each frame. Then only the new copy sounds.
            // An effect with no tail passes the input of the stage.
            let (dry, swapped) = (
                native(0.0, 0.001, 1.0, None),
                native(0.9995, 0.001, 1.0, Some(0)),
            );
            let (mut fade_in, mut fade_out) = (Ramp::new(0, 1.0), Ramp::new(0, 0.0));
            fade_in.declick_from(Ramp::new(0, 0.0), 48_000);
            fade_out.declick_from(Ramp::new(0, 1.0), 48_000);
            for frame in 1024..2048 {
                let (active, level) = (fade_in.next(), fade_out.next());
                for at in [2 * frame, 2 * frame + 1] {
                    let rest = dry[at] * (1.0 - active - level);
                    let expected = dry[at] * 0.5 * active + plain[at] * level + rest;
                    assert!((swapped[at] - expected).abs() < 1e-6, "frame {frame}");
                }
            }
            assert_eq!(swapped[after], dry[after] * 0.5);

            // A synthetic bass drum has frames before its onset. They give a
            // plugin chain no value, so the chain is silent at the onset, and
            // the first frame of the note has its level.
            let drum = |postgain: f32| {
                let mut backend = ScalarBackend::prepared(48_000, 2).unwrap();
                backend.set_insert_provider(Arc::new(move |key, _, _| {
                    Some(Box::new(Tail(key, 0.0, [0.0; 2])))
                }));
                for (frame, post) in [(0, 1.0), (9600, postgain)] {
                    let mut event = OnsetEvent::new(frame, 43.653_53, 0.8, 0.02);
                    event.synth = Some(crate::backend::SynthSource::Sbd {
                        decay_secs: 0.01,
                        pdecay_secs: 0.01,
                        penv_semitones: 36.0,
                        stop_secs: 0.02,
                    });
                    event.controls.postgain = post;
                    event.controls.effects[0] = Some(InsertControls::new(effect));
                    backend.note(event);
                }
                let mut output = vec![0.0; 2 * 12_288];
                for chunk in output.chunks_mut(1024) {
                    backend.process_block(chunk, 512);
                }
                output
            };
            let (plain, quiet) = (drum(1.0), drum(0.25));
            let onset = 2 * 9600;
            assert_eq!(plain[onset - 512..onset], [0.0; 512], "before the onset");
            assert!(
                plain[onset..onset + 512]
                    .iter()
                    .any(|sample| sample.abs() > 0.01)
            );
            for (frame, (plain, quiet)) in plain.iter().zip(&quiet).enumerate().skip(onset) {
                assert!((quiet - plain * 0.25).abs() < 1e-6, "frame {}", frame / 2);
            }

            // The same with an instrument: its own sound ended, and the tail of
            // the effect after it still sounds.
            let key = InsertKey {
                plugin: 7,
                preset: 0,
            };
            let instrument = |postgain: f32| {
                let mut backend = ScalarBackend::prepared(48_000, 2).unwrap();
                backend.set_insert_provider(Arc::new(move |wanted: InsertKey, _, _| {
                    let insert: Box<dyn OrbitInsert> = match wanted == key {
                        true => Box::new(StatefulInsert {
                            key,
                            memory: [0.0; 2],
                            held: 0,
                            resets: Arc::new(AtomicUsize::new(0)),
                        }),
                        false => Box::new(Tail(wanted, 0.9995, [0.0; 2])),
                    };
                    Some(insert)
                }));
                let mut output = vec![0.0; 2048];
                for (block, post) in [(0, 1.0), (1, postgain)] {
                    let mut event = OnsetEvent::new(block * 512, 440.0, 1.0, 0.001);
                    event.controls.instrument =
                        Some(InsertControls::new(key).with_note(InsertNote {
                            pitch: 69.0,
                            velocity: 1.0,
                            frames: 4,
                        }));
                    event.controls.effects[0] = Some(InsertControls::new(effect));
                    event.controls.postgain = post;
                    backend.note(event);
                    let at = block as usize * 1024;
                    backend.process_block(&mut output[at..at + 1024], 512);
                }
                output
            };
            let (plain, moved) = (instrument(1.0), instrument(0.25));
            assert!(plain[1022].abs() > 0.01, "the tail sounds");
            assert!((moved[1024] - plain[1024]).abs() < plain[1024].abs() * 0.01);
            let after = 1024 + 2 * 240;
            assert!((moved[after] - plain[after] * 0.25).abs() < 1e-6);
        }

        /// A level change is a ramp only while the notes before still sound. A
        /// note after silence has its full level and its place on its first
        /// frame. A new instrument while the notes before sound fades the
        /// instrument before out. An instrument with latency takes the level
        /// of a note at the output of the note.
        #[test]
        fn an_instrument_note_after_silence_takes_its_level_at_once() {
            let key = InsertKey {
                plugin: 7,
                preset: 0,
            };
            let make = || {
                let mut backend = ScalarBackend::prepared(48_000, 2).unwrap();
                // Plugin 9 has no copy.
                backend.set_insert_provider(Arc::new(|key: InsertKey, _, _| {
                    (key.plugin != 9).then(|| {
                        Box::new(StatefulInsert {
                            key,
                            memory: [0.0; 2],
                            held: 0,
                            resets: Arc::new(AtomicUsize::new(0)),
                        }) as Box<dyn OrbitInsert>
                    })
                }));
                backend
            };
            let mut backend = make();
            let note = |frame: u64, gain: f32, postgain: f32, pan: Option<f32>| {
                let mut event = OnsetEvent::new(frame, 440.0, gain, 0.001);
                event.controls.instrument = Some(InsertControls::new(key).with_note(InsertNote {
                    pitch: 69.0,
                    velocity: 1.0,
                    frames: 8,
                }));
                event.controls.postgain = postgain;
                event.controls.pan = pan;
                event
            };
            let mut output = vec![0.0; 1024];
            backend.note(note(0, 1.0, 1.0, None));
            backend.process_block(&mut output, 512);
            assert_eq!(output[..2], [0.125; 2]);
            assert_eq!(output[1022..], [0.0; 2], "the first note ended");
            // A different level and a hard pan to the left, after the silence.
            backend.note(note(512, 0.5, 0.5, Some(0.0)));
            backend.process_block(&mut output, 512);
            assert_eq!(output[..2], [0.125 * 0.5 * 0.5 * 2.0, 0.0]);
            // A note that comes late takes its level and its place at the
            // start of the block.
            backend.note(note(1_000, 1.0, 1.0, Some(1.0)));
            backend.process_block(&mut output, 512);
            assert!(output[0].abs() < 1e-6, "{}", output[0]);
            assert_eq!(output[1], 0.125 * 2.0);
            // The same change while the note sounds is no step.
            let held = || {
                let mut held = note(0, 1.0, 1.0, None);
                held.controls.instrument = Some(InsertControls::new(key).with_note(InsertNote {
                    pitch: 69.0,
                    velocity: 1.0,
                    frames: 1024,
                }));
                held
            };
            let mut backend = make();
            backend.note(held());
            backend.process_block(&mut output, 512);
            let before = output[1022];
            assert!(before > 0.24);
            let mut quiet = note(512, 0.5, 0.5, Some(0.0));
            quiet.controls.instrument = Some(InsertControls::new(key));
            backend.note(quiet);
            backend.process_block(&mut output, 512);
            assert!(
                (output[0] - before).abs() < 0.01 && output[1] > 0.2,
                "a step: {before} to {:?}",
                &output[..2]
            );
            // After 5 ms the note has its level and its place.
            assert!((output[480] - 0.25 * 0.5 * 0.5 * 2.0).abs() < 1e-6);
            assert_eq!(output[481], 0.0);
            // The same change with a new instrument with no note is no step:
            // the instrument before fades out in 5 ms, and is then silent.
            let mut backend = make();
            backend.note(held());
            backend.process_block(&mut output, 512);
            let before = output[1022];
            let mut next = note(512, 0.5, 0.5, Some(0.0));
            next.controls.instrument = Some(InsertControls::new(InsertKey { plugin: 8, ..key }));
            backend.note(next);
            backend.process_block(&mut output, 512);
            assert!(
                (output[0] - before).abs() < 0.01 && output[1] > 0.2,
                "a step: {before} to {:?}",
                &output[..2]
            );
            assert!(output[480..].iter().all(|sample| *sample == 0.0));
            // An instrument with 128 frames of latency takes the level and the
            // place of a note at the output of the note, 128 frames after its
            // frame. An effect with no copy and 64 frames of latency starts
            // the note 64 frames later, and the output comes 64 frames later.
            // A note aimed at 400 that comes in the block of 512 reaches the
            // instrument on 512, and its output comes as late.
            let cases = [
                (None, 128, 512),
                (Some(64), 192, 512),
                (None, 128, 400),
                (Some(64), 192, 400),
            ];
            for (missing, output_at, aimed) in cases {
                let mut backend = make();
                backend.note(held());
                backend.process_block(&mut output, 512);
                let before = output[1022];
                let mut late = note(aimed, 0.5, 0.5, Some(0.0));
                late.controls.instrument = Some(InsertControls::new(key).with_latency(128));
                let effect = InsertControls::new(InsertKey { plugin: 9, ..key });
                late.controls.effects[0] = missing.map(|frames| effect.with_latency(frames));
                backend.note(late);
                backend.process_block(&mut output, 512);
                let before_output = &output[..output_at * 2];
                assert!(before_output.iter().all(|sample| *sample == before));
                assert!(
                    output[output_at * 2 + 1] < before,
                    "the place moves at the output"
                );
                let after = (output_at + 240) * 2;
                assert!((output[after] - 0.25 * 0.5 * 0.5 * 2.0).abs() < 1e-6);
                assert_eq!(output[after + 1], 0.0);
            }
        }

        #[test]
        fn instrument_filters_keep_history_and_pan_precedes_insert_effects() {
            let render = |filters, changes: &[(u64, Option<f32>)], effect, chunks: &[usize]| {
                let mut backend = ScalarBackend::prepared(48_000, changes.len()).unwrap();
                backend.set_insert_provider(Arc::new(|key, _, _| {
                    Some(Box::new(StatefulInsert {
                        key,
                        memory: [0.0; 2],
                        held: 0,
                        resets: Arc::new(AtomicUsize::new(0)),
                    }))
                }));
                for &(frame, pan) in changes {
                    let mut event = OnsetEvent::new(frame, 440.0, 0.5, 0.02);
                    let mut insert = InsertControls::new(InsertKey {
                        plugin: 7,
                        preset: 0,
                    });
                    if frame == 0 {
                        insert = insert.with_note(InsertNote {
                            pitch: 69.0,
                            velocity: 1.0,
                            frames: 256,
                        });
                    }
                    event.controls.instrument = Some(insert);
                    event.controls.filters = filters;
                    event.controls.pan = pan;
                    event.controls.postgain = 0.25;
                    if effect {
                        event.controls.effects[0] = Some(InsertControls::new(InsertKey {
                            plugin: 8,
                            preset: 0,
                        }));
                    }
                    backend.note(event);
                }
                let mut output = vec![0.0; 1024];
                let mut cursor = 0;
                for &frames in chunks {
                    backend.process_block(&mut output[cursor * 2..(cursor + frames) * 2], frames);
                    cursor += frames;
                }
                assert_eq!(cursor, 512);
                assert_eq!(backend.missing_insert_events(), 0);
                output
            };
            let repeated = [(0, None), (63, None), (127, None), (128, None), (191, None)];
            let panned = [
                (0, None),
                (63, Some(0.0)),
                (127, Some(1.0)),
                (128, Some(0.0)),
                (191, Some(1.0)),
            ];
            let unfiltered = render(
                crate::FilterControls::default(),
                &[(0, None)],
                false,
                &[512],
            );
            for kind in 0..3 {
                let mut filters = crate::FilterControls::default();
                let stage = Some(crate::StaticBiquad {
                    frequency_hz: 600.0,
                    q: 0.707,
                });
                match kind {
                    0 => filters.lowpass = stage,
                    1 => filters.highpass = stage,
                    _ => filters.bandpass = stage,
                }
                let baseline = render(filters, &[(0, None)], false, &[512]);
                assert!(baseline.iter().all(|sample| sample.is_finite()));
                assert!(baseline.iter().any(|sample| sample.abs() > 0.0001));
                assert!(
                    baseline
                        .iter()
                        .zip(&unfiltered)
                        .any(|(a, b)| (a - b).abs() > 0.001)
                );
                for chunks in [&[512][..], &[64, 64, 128, 256][..]] {
                    let retained = render(filters, &repeated, false, chunks);
                    assert!(
                        retained
                            .iter()
                            .zip(&baseline)
                            .all(|(a, b)| (a - b).abs() < 1e-6)
                    );
                    for effect in [false, true] {
                        let actual = render(filters, &panned, effect, chunks);
                        let mut memory = [0.0; 2];
                        // A note with no pan has the middle. Each later note
                        // comes while the instrument sounds, and moves the pan
                        // in 5 ms.
                        let (mut place, mut pan) = (Ramp::new(0, 0.5), None);
                        for (frame, (actual, input)) in actual
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .zip(baseline.as_chunks::<2>().0)
                            .enumerate()
                        {
                            let now = panned
                                .iter()
                                .skip(1)
                                .filter(|change| change.0 == frame as u64);
                            for (_, to) in now {
                                let mut next = Ramp::new(0, to.unwrap_or(0.5));
                                next.declick_from(place, 48_000);
                                (place, pan) = (next, *to);
                            }
                            let moves = place.is_moving();
                            let at = place.next();
                            let expected = if pan.is_some() || moves {
                                let (left, right) = stereo_pan(input[0], input[1], at * 2.0 - 1.0);
                                [left, right]
                            } else {
                                *input
                            };
                            for channel in 0..2 {
                                memory[channel] = expected[channel] + memory[channel] * 0.5;
                                let expected = if effect {
                                    memory[channel]
                                } else {
                                    expected[channel]
                                };
                                assert!(
                                    (actual[channel] - expected).abs() < 1e-6,
                                    "filter {kind}, effect {effect}, frame {frame}, channel {channel}"
                                );
                            }
                        }
                    }
                }
            }
        }

        #[test]
        fn instrument_live_filters_change_sustained_notes_and_keep_ramps_at_onsets() {
            let render = |control: usize, update: bool, repeated: bool| {
                let mut backend = ScalarBackend::prepared(48_000, 2).unwrap();
                backend.set_insert_provider(Arc::new(|key, _, _| {
                    Some(Box::new(StatefulInsert {
                        key,
                        memory: [0.0; 2],
                        held: 0,
                        resets: Arc::new(AtomicUsize::new(0)),
                    }))
                }));
                let mut event = OnsetEvent::new(0, 440.0, 0.5, 0.1);
                let insert = InsertControls::new(InsertKey {
                    plugin: 7,
                    preset: 0,
                });
                event.controls.instrument = Some(insert.with_note(InsertNote {
                    pitch: 69.0,
                    velocity: 1.0,
                    frames: 256,
                }));
                event.controls.filters.lowpass = Some(crate::StaticBiquad {
                    frequency_hz: 200.0,
                    q: 0.707,
                });
                event.controls.live_controls[control] = 77;
                backend.note(event.clone());
                let mut output = vec![0.0; 2048];
                backend.process_block(&mut output[..256], 128);
                if update {
                    backend.set_live_control(crate::live_control::LiveControlUpdate {
                        binding: 77,
                        value: if control == 1 { 800.0 } else { 4.0 },
                        smooth: false,
                    });
                }
                if repeated {
                    event.onset_frame = 192;
                    event.controls.instrument = Some(insert);
                    backend.note(event);
                }
                backend.process_block(&mut output[256..512], 128);
                backend.process_block(&mut output[512..], 768);
                assert_eq!(backend.missing_insert_events(), 0);
                assert!(output.iter().all(|sample| sample.is_finite()));
                output
            };
            for control in [1, 2] {
                let unchanged = render(control, false, false);
                let changed = render(control, true, false);
                assert_eq!(unchanged[..256], changed[..256]);
                assert!(
                    unchanged[256..]
                        .iter()
                        .zip(&changed[256..])
                        .any(|(a, b)| (a - b).abs() > 0.001),
                    "live filter control {control} must change the sounding instrument"
                );
                let repeated = render(control, true, true);
                assert!(
                    repeated
                        .iter()
                        .zip(&changed)
                        .all(|(a, b)| (a - b).abs() < 1e-6),
                    "live filter control {control} must keep its ramp through an onset"
                );
            }
        }

        #[test]
        fn instrument_native_sends_survive_dry_zero_before_insert_effects() {
            /// Passes its input as many frames late as its line holds, as a
            /// plugin with that latency does.
            struct Late(InsertKey, std::collections::VecDeque<[f32; 2]>);
            impl OrbitInsert for Late {
                fn key(&self) -> InsertKey {
                    self.0
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                    for (left, right) in left.iter_mut().zip(right) {
                        self.1.push_back([*left, *right]);
                        [*left, *right] = self.1.pop_front().expect("a frame");
                    }
                }
            }
            /// The latency of the effect of the notes aimed early, in frames.
            const LATE: u32 = 96;
            for (room, rooms) in [(false, false), (true, false), (false, true), (true, true)] {
                // `effect` gives the latency of the effect of the notes, and
                // a note through an effect with latency is aimed that much
                // before its onset. Before each chunk, send lines made for
                // the next latency of `lines` take the place of the lines.
                // With `rooms` the chain has a room of its own for the sends,
                // in front of its effect. With no room, as with a full
                // budget, the sends go to the orbit. Gives the output, the
                // notes whose sends went in at once, and the notes that had
                // no room.
                let render = |gain,
                              postgain,
                              effect: Option<u32>,
                              lines: &[u32],
                              chunks: &[usize]| {
                    let key = InsertKey {
                        plugin: 7,
                        preset: 0,
                    };
                    let mut backend = ScalarBackend::prepared(48_000, 5).unwrap();
                    if !rooms {
                        backend.set_chain_room_budget(0);
                    }
                    backend.set_insert_provider(Arc::new(move |key, _, _| {
                        let insert: Box<dyn OrbitInsert> = if key.plugin == 8 {
                            let frames = effect.unwrap_or(0) as usize;
                            Box::new(Late(key, std::iter::repeat_n([0.0; 2], frames).collect()))
                        } else {
                            Box::new(StatefulInsert {
                                key,
                                memory: [0.0; 2],
                                held: 0,
                                resets: Arc::new(AtomicUsize::new(0)),
                            })
                        };
                        Some(insert)
                    }));
                    for (frame, wet) in [(0, 0.0), (63, 1.0), (127, 0.25), (128, 0.5), (191, 0.0)] {
                        let mut event = OnsetEvent::new(frame, 440.0, gain, 0.02);
                        let mut insert = InsertControls::new(key);
                        if frame == 0 {
                            insert = insert.with_note(InsertNote {
                                pitch: 69.0,
                                velocity: 1.0,
                                frames: 256,
                            });
                        }
                        event.controls.instrument = Some(insert);
                        event.controls.postgain = postgain;
                        event.controls.dry = Some(0.0);
                        if room {
                            event.controls.reverb = Some(crate::backend::ReverbControls {
                                wet,
                                size_secs: 0.04,
                                fade_secs: 0.01,
                                lp_start_hz: 8_000.0,
                                lp_end_hz: 1_000.0,
                                ir: None,
                            });
                        } else {
                            event.controls.delay = Some(crate::backend::DelayControls {
                                wet,
                                time_secs: 128.0 / 48_000.0,
                                feedback: 0.25,
                            });
                        }
                        if let Some(latency) = effect {
                            let effect = InsertControls::new(InsertKey {
                                plugin: 8,
                                preset: 0,
                            });
                            event.controls.effects[0] = Some(effect.with_latency(latency));
                            event.controls.lead = latency;
                        }
                        backend.note(event);
                    }
                    let mut output = vec![0.0; 2048];
                    let mut cursor = 0;
                    for (at, &frames) in chunks.iter().enumerate() {
                        if let Some(&latency) = lines.get(at) {
                            let lines = Box::new(SendLines::new(latency, 48_000));
                            assert_eq!(backend.install_send_lines(lines).is_some(), at > 0);
                        }
                        backend
                            .process_block(&mut output[cursor * 2..(cursor + frames) * 2], frames);
                        cursor += frames;
                    }
                    assert_eq!(cursor, 1024);
                    assert_eq!(backend.missing_insert_events(), 0);
                    (
                        output,
                        backend.early_sends(),
                        backend.chain_room_fallbacks(),
                    )
                };
                let (expected, ..) = render(1.0, 1.0, None, &[], &[1024]);
                assert!(expected.iter().any(|sample| sample.abs() > 0.0001));
                let prefix_peak = expected[..63 * 2]
                    .iter()
                    .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
                assert!(
                    prefix_peak <= if room { 1e-8 } else { 0.0 },
                    "room {room}, initial peak {prefix_peak}"
                );
                // A partial first block adds one FFT bridge hop to the room return.
                let chunks = if room {
                    &[128, 128, 768][..]
                } else {
                    &[64, 64, 128, 768][..]
                };
                // The frames of `actual` from `from` on are the frames of the
                // expected output from 0 on, at `gain`.
                let matches = |actual: &[f32], from: usize, gain: f32, effect: Option<u32>| {
                    for (index, (actual, expected)) in
                        actual[from * 2..].iter().zip(&expected).enumerate()
                    {
                        assert!(
                            (actual - expected * gain).abs() < 1e-6,
                            "room {room}, rooms {rooms}, effect {effect:?}, frame {}: {actual} \
                             expected {}",
                            index / 2 + from,
                            expected * gain
                        );
                    }
                };
                for (gain, postgain, effect) in
                    [(1.0, 1.0, Some(0)), (0.5, 0.25, None), (0.5, 0.25, Some(0))]
                {
                    let (actual, early, _) = render(gain, postgain, effect, &[], chunks);
                    matches(&actual, 0, gain * postgain, effect);
                    assert_eq!(early, 0);
                }
                // Notes through an effect that passes its input `LATE` frames
                // late, aimed that much before their onsets. The room of the
                // chain takes their sends in front of the effect. With no
                // room, the sends wait in the send lines for the output of
                // the effect. So the room and the delay sound as for the
                // notes with no effect, that much later. Longer lines after
                // the first chunk take the sends that wait.
                let late = Some(LATE);
                for lines in [&[LATE][..], &[LATE, 2 * LATE]] {
                    let (actual, early, _) = render(0.5, 0.25, late, lines, chunks);
                    matches(&actual, LATE as usize, 0.125, late);
                    let prefix_peak = actual[..(63 + LATE as usize) * 2]
                        .iter()
                        .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
                    assert!(prefix_peak <= if room { 1e-8 } else { 0.0 }, "room {room}");
                    assert_eq!(early, 0);
                }
                // With no room, and with no lines or with lines that do not
                // reach that far, the sends go at once, that much early. Each
                // of the 3 notes with a send counts, and each one had no room.
                // The room of the chain needs no lines.
                for lines in [&[][..], &[0]] {
                    let (actual, early, missed) = render(0.5, 0.25, late, lines, chunks);
                    if rooms {
                        matches(&actual, LATE as usize, 0.125, late);
                        assert_eq!((early, missed), (0, 0), "room {room}, lines {lines:?}");
                    } else {
                        matches(&actual, 0, 0.125, late);
                        assert_eq!((early, missed), (3, 3), "room {room}, lines {lines:?}");
                    }
                }
            }
        }

        #[test]
        fn instrument_gain_precedes_effects_and_postgain_scales_their_tail() {
            let key = InsertKey {
                plugin: 7,
                preset: 0,
            };
            let effect_key = InsertKey {
                plugin: 8,
                preset: 0,
            };
            let changes = [
                (0, 0.5, 0.5),
                (63, 0.0, 1.0),
                (127, 2.0, 0.5),
                (128, 0.25, 2.0),
                (191, 3.0, 0.5),
                (191, 0.4, 1.0),
                (255, 1.0, 1.0),
                (257, 1.0, 0.0),
                (260, 1.0, 2.0),
            ];
            for effect in [false, true] {
                for chunks in [&[512][..], &[64, 64, 128, 256][..]] {
                    let mut backend = ScalarBackend::prepared(48_000, changes.len()).unwrap();
                    backend.set_insert_provider(Arc::new(move |key, _, _| {
                        Some(Box::new(StatefulInsert {
                            key,
                            memory: [0.0; 2],
                            held: 0,
                            resets: Arc::new(AtomicUsize::new(0)),
                        }))
                    }));
                    for (frame, gain, postgain) in changes {
                        let mut event = OnsetEvent::new(frame, 440.0, gain, 0.02);
                        let mut insert = InsertControls::new(key);
                        if frame == 0 {
                            insert = insert.with_note(InsertNote {
                                pitch: 69.0,
                                velocity: 0.01,
                                frames: 256,
                            });
                        }
                        event.controls.instrument = Some(insert);
                        event.controls.postgain = postgain;
                        if effect {
                            event.controls.effects[0] = Some(InsertControls::new(effect_key));
                        }
                        backend.note(event);
                    }
                    let mut actual = vec![0.0; 1024];
                    let mut cursor = 0;
                    for &frames in chunks {
                        backend
                            .process_block(&mut actual[cursor * 2..(cursor + frames) * 2], frames);
                        cursor += frames;
                    }
                    // The first note sets the two levels. Each later note comes
                    // while the instrument sounds, and moves them in 5 ms.
                    let mut level = Ramp::new(0, changes[0].1);
                    let mut post = Ramp::new(0, changes[0].2);
                    let mut source = 0.0;
                    let mut tail = 0.0;
                    let mut before = 0.0f32;
                    for (frame, samples) in actual.as_chunks::<2>().0.iter().enumerate() {
                        source = if frame < 256 { 0.125 } else { 0.0 } + source * 0.5;
                        let now = changes
                            .iter()
                            .skip(1)
                            .filter(|change| change.0 == frame as u64);
                        for (_, gain, postgain) in now {
                            let (mut next_level, mut next_post) =
                                (Ramp::new(0, *gain), Ramp::new(0, *postgain));
                            next_level.declick_from(level, 48_000);
                            next_post.declick_from(post, 48_000);
                            (level, post) = (next_level, next_post);
                        }
                        let (gain, postgain) = (level.next(), post.next());
                        tail = source * gain + tail * 0.5;
                        let expected = if effect { tail } else { source * gain } * postgain;
                        // No note makes a step: the source is steady after its
                        // start, and a level moves 1 part in 240 a frame.
                        assert!(
                            !(16..256).contains(&frame) || (samples[0] - before).abs() < 0.02,
                            "effect {effect}, frame {frame}: a step from {before} to {}",
                            samples[0]
                        );
                        before = samples[0];
                        for sample in samples {
                            assert!(
                                (sample - expected).abs() < 1e-6,
                                "effect {effect}, frame {frame}: {sample} expected {expected}"
                            );
                        }
                    }
                    assert_eq!(backend.missing_insert_events(), 0);
                }
            }

            let mut backend = ScalarBackend::prepared(48_000, 1).unwrap();
            backend.set_insert_provider(Arc::new(move |key, _, _| {
                Some(Box::new(StatefulInsert {
                    key,
                    memory: [0.0; 2],
                    held: 0,
                    resets: Arc::new(AtomicUsize::new(0)),
                }))
            }));
            let mut event = OnsetEvent::new(0, 440.0, 1.0, 1.0);
            event.controls.live_controls[0] = 77;
            event.controls.instrument = Some(InsertControls::new(key).with_note(InsertNote {
                pitch: 69.0,
                velocity: 1.0,
                frames: 48_000,
            }));
            backend.note(event.clone());
            let mut output = [0.0; 512];
            backend.process_block(&mut output, 256);
            assert_eq!(output[510], 0.25);
            assert_eq!(backend.instrument_outputs.gains[1].key, key);
            backend.set_live_control(crate::live_control::LiveControlUpdate {
                binding: 77,
                value: 0.0,
                smooth: false,
            });
            // A retrigger keeps the shared instrument's 240-frame live fade.
            backend.process_block(&mut output[..256], 128);
            event.onset_frame = 384;
            backend.note(event);
            backend.process_block(&mut output[256..], 128);
            assert!(output[0] > 0.24 && output[0] < 0.25);
            assert!(
                output[..480]
                    .windows(3)
                    .step_by(2)
                    .all(|pair| pair[0] > pair[2])
            );
            assert!(output[478..].iter().all(|sample| *sample == 0.0));
            // A note of the instrument with latency, through an effect with
            // latency, gives its levels at the output of each.
            let mut late = OnsetEvent::new(640, 440.0, 1.0, 1.0);
            late.controls.instrument = Some(InsertControls::new(key).with_latency(4_800));
            let effect = InsertControls::new(effect_key);
            late.controls.effects[0] = Some(effect.with_latency(480));
            late.controls.lead = 5_280;
            backend.note(late);
            backend.process_block(&mut output, 256);
            assert_eq!(backend.instrument_outputs.changes.len(), 1);
            assert_eq!(backend.level_changes.len(), 1);
            assert_eq!(backend.insert_leads[1], 5_280);
            // The sends of the instrument wait for the effect after it.
            assert_eq!(backend.instrument_outputs.changes[0].value.send_lead, 480);
            // A send waits in the send lines. Longer lines take it, and know
            // how far it waits.
            // The lines of 1,024 frames wrap at frame 1,024, and the longer
            // lines at 2,048: the sends on each side of the wrap move.
            let mut lines = Box::new(SendLines::new(480, 48_000));
            lines.add(0, REVERB_SEND, 1_000, [0.5, 0.4]);
            lines.add(0, REVERB_SEND, 1_100, [0.25, 0.2]);
            lines.add(0, DELAY_SEND, 1_600, [0.125, 0.1]);
            assert!(backend.install_send_lines(lines).is_none());
            let longer = Box::new(SendLines::new(960, 48_000));
            assert!(backend.install_send_lines(longer).is_some());
            let lines = backend.send_lines.as_deref().expect("the send lines");
            assert_eq!((lines.reach(), lines.until[0]), (1_920, 1_601));
            let at = |send: usize, channel: usize, frame: usize| {
                lines.samples[lines.line(0, send + channel) + frame]
            };
            assert_eq!(
                [at(REVERB_SEND, 0, 1_000), at(REVERB_SEND, 1, 1_000)],
                [0.5, 0.4]
            );
            assert_eq!(
                [at(REVERB_SEND, 0, 1_100), at(REVERB_SEND, 1, 1_100)],
                [0.25, 0.2]
            );
            assert_eq!(
                [at(DELAY_SEND, 0, 1_600), at(DELAY_SEND, 1, 1_600)],
                [0.125, 0.1]
            );
            assert_eq!(at(REVERB_SEND, 0, 76), 0.0, "no send at the old place");
            backend.reset_at(0);
            // The instrument stays, and its levels are 0 until its next note.
            // The levels and the sends the notes owe go with them.
            assert_eq!(backend.instrument_outputs.gains[1].key, key);
            assert_eq!(backend.instrument_outputs.gains[1].gain.next(), 0.0);
            assert_eq!(backend.instrument_outputs.gains[1].postgain.next(), 0.0);
            assert!(backend.instrument_outputs.changes.is_empty());
            assert!(backend.level_changes.is_empty());
            assert!(backend.insert_leads.iter().all(|lead| *lead == 0));
            let lines = backend.send_lines.as_deref().expect("the send lines");
            assert!(lines.samples.iter().all(|sample| *sample == 0.0));
            assert_eq!(lines.until, [0; MAX_ORBITS]);
        }

        /// A modulator on a control of an instrument note moves the output of
        /// the instrument to where the value itself puts it. The output stays
        /// there after the note, and the next note moves it with no step.
        #[test]
        fn modulators_of_an_instrument_note_move_its_output() {
            let key = InsertKey {
                plugin: 7,
                preset: 0,
            };
            // The note lasts 512 frames, and the instrument sounds on.
            let note = |frame: u64| {
                let mut event = OnsetEvent::new(frame, 440.0, 0.5, 512.0 / 48_000.0);
                event.controls.worklet_begin_secs = -1.0;
                event.controls.instrument = Some(InsertControls::new(key).with_note(InsertNote {
                    pitch: 69.0,
                    velocity: 1.0,
                    frames: 48_000,
                }));
                event.controls.postgain = 0.5;
                event.controls.pan = Some(0.5);
                event.controls.delay = Some(crate::DelayControls {
                    wet: 0.25,
                    time_secs: 0.002,
                    feedback: 0.0,
                });
                event.controls.filters.lowpass = Some(crate::StaticBiquad {
                    frequency_hz: 800.0,
                    q: 1.0,
                });
                event
            };
            // An LFO that adds `add` all the time.
            let adds = |target: ModTarget, param_base: f32, add: f32| crate::LfoMod {
                fxi: None,
                target,
                frequency_hz: 1.0,
                phase0: 0.0,
                time_secs: 0.0,
                depth: 0.0,
                dcoffset: 0.0,
                skew: 0.5,
                curve: 1.0,
                shape: 0,
                min: add,
                max: add,
                param_base,
                filter: None,
                id: None,
            };
            let render = |events: Vec<OnsetEvent>| {
                let mut backend = ScalarBackend::prepared(48_000, events.len()).unwrap();
                backend.set_insert_provider(Arc::new(move |key, _, _| {
                    Some(Box::new(StatefulInsert {
                        key,
                        memory: [0.0; 2],
                        held: 0,
                        resets: Arc::new(AtomicUsize::new(0)),
                    }))
                }));
                for event in events {
                    backend.note(event);
                }
                let mut output = vec![0.0; 2048 * 2];
                for block in output.chunks_mut(512 * 2) {
                    backend.process_block(block, 512);
                }
                output
            };
            /// A target, its value, what the LFO adds, and the note with the sum.
            type Move = (ModTarget, f32, f32, fn(&mut OnsetEvent));
            let moves: [Move; 6] = [
                (ModTarget::Gain, 0.5, 0.25, |event| event.gain = 0.75),
                (ModTarget::Postgain, 0.5, 0.25, |event| {
                    event.controls.postgain = 0.75;
                }),
                (ModTarget::Pan, 0.0, 0.5, |event| {
                    event.controls.pan = Some(0.75);
                }),
                (ModTarget::Dry, 1.0, -0.5, |event| {
                    event.controls.dry = Some(0.5);
                }),
                (ModTarget::DelaySend, 0.25, 0.25, |event| {
                    event.controls.delay.as_mut().unwrap().wet = 0.5;
                }),
                (ModTarget::LowpassFreq, 800.0, 1_200.0, |event| {
                    let filter = event.controls.filters.lowpass.as_mut().unwrap();
                    filter.frequency_hz = 2_000.0;
                }),
            ];
            let still = render(vec![note(0)]);
            for (target, base, add, set) in moves {
                let mut value = note(0);
                set(&mut value);
                let expected = render(vec![value]);
                let mut moved = note(0);
                moved.controls.lfos[0] = Some(adds(target, base, add));
                // A chord moves the shared output one time.
                let actual = render(vec![moved.clone(), moved]);
                let far = |from: &[f32], to: &[f32]| {
                    let pairs = from.iter().zip(to);
                    pairs.fold(0.0f32, |far, (from, to)| far.max((from - to).abs()))
                };
                assert!(far(&still, &expected) > 0.01, "{target:?} does nothing");
                assert!(far(&actual, &expected) < 1e-5, "{target:?}");
            }

            let mut moved = note(0);
            moved.controls.lfos[0] = Some(adds(ModTarget::Gain, 0.5, 0.5));
            let output = render(vec![moved, note(1_024)]);
            let left = |frame: usize| output[frame * 2];
            assert!(
                (left(1_023) - 2.0 * still[1_023 * 2]).abs() < 1e-5,
                "the tail"
            );
            assert!(
                (left(2_047) - still[2_047 * 2]).abs() < 1e-5,
                "the next note"
            );
            let step = (1_000..1_400).map(|at| (left(at + 1) - left(at)).abs());
            assert!(step.fold(0.0, f32::max) < 0.001, "a step");
        }

        /// The bus of an instrument note takes the output of the instrument. A
        /// voice on the bus hears it in the same frames and with the modulators
        /// of the note.
        #[test]
        fn an_instrument_feeds_the_bus_of_its_note() {
            /// Sounds at the value of its parameter from its first note on.
            struct Tone {
                key: InsertKey,
                level: f32,
                moves: Vec<(u32, f32)>,
                sounds: bool,
            }
            impl OrbitInsert for Tone {
                fn key(&self) -> InsertKey {
                    self.key
                }
                fn set_param(&mut self, param: InsertParam, frames: u32) {
                    self.moves.push((frames, param.value));
                }
                fn note(&mut self, _: InsertNote, _: u32) {
                    self.sounds = true;
                }
                fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                    let length = left.len() as u32;
                    for (at, (left, right)) in (0..).zip(left.iter_mut().zip(right)) {
                        for (_, level) in self.moves.iter().filter(|(frame, _)| *frame == at) {
                            self.level = *level;
                        }
                        let sound = if self.sounds { self.level } else { 0.0 };
                        (*left, *right) = (*left + sound, *right + sound);
                    }
                    self.moves.retain(|(frame, _)| *frame >= length);
                    for (frame, _) in &mut self.moves {
                        *frame -= length;
                    }
                }
            }
            let key = |plugin| InsertKey { plugin, preset: 0 };
            let render = |events: Vec<OnsetEvent>| {
                let mut backend = ScalarBackend::prepared(48_000, events.len()).unwrap();
                backend.set_insert_provider(Arc::new(move |key, _, _| {
                    Some(Box::new(Tone {
                        key,
                        level: 0.25,
                        moves: Vec::new(),
                        sounds: false,
                    }))
                }));
                for event in events {
                    backend.note(event);
                }
                let mut output = vec![0.0; 2048 * 2];
                for block in output.chunks_mut(500 * 2) {
                    let frames = block.len() / 2;
                    backend.process_block(block, frames);
                }
                output
            };
            // A note that sounds dry, or on a bus only.
            let note = |frame: u64, bus: Option<u8>| {
                let mut event = OnsetEvent::new(frame, 440.0, 0.5, 512.0 / 48_000.0);
                event.controls.worklet_begin_secs = -1.0;
                event.controls.instrument =
                    Some(InsertControls::new(key(7)).with_note(InsertNote {
                        pitch: 69.0,
                        velocity: 1.0,
                        frames: 48_000,
                    }));
                event.controls.bus = bus;
                event.controls.dry = bus.map(|_| 0.0);
                event
            };
            // Plays a bus as it is.
            let listener = |bus: u8| {
                let mut event = OnsetEvent::new(0, 440.0, 1.0, 1.0)
                    .with_optional_synth(Some(crate::SynthSource::Bus { bus }));
                event.controls.envelope = crate::Envelope {
                    attack_secs: 0.0,
                    decay_secs: 0.0,
                    sustain: 1.0,
                    release_secs: 0.0,
                };
                event
            };
            let far = |from: &[f32], to: &[f32]| {
                let pairs = from.iter().zip(to);
                pairs.fold(0.0f32, |far, (from, to)| far.max((from - to).abs()))
            };
            // An LFO on a control of the note.
            let moved = |mut event: OnsetEvent, target: ModTarget, param_base: f32| {
                event.controls.lfos[0] = Some(crate::LfoMod {
                    fxi: None,
                    target,
                    frequency_hz: 100.0,
                    phase0: 0.0,
                    time_secs: 0.0,
                    depth: 0.4,
                    dcoffset: -0.5,
                    skew: 0.5,
                    curve: 1.0,
                    shape: 0,
                    min: -0.2,
                    max: 0.2,
                    param_base,
                    filter: None,
                    id: None,
                });
                event
            };
            let param = ModTarget::InsertParam {
                stage: crate::insert::EFFECT_CHAIN as u8,
                param_id: 1,
            };
            let still = render(vec![note(100, None)]);
            assert!(still[100 * 2] == 0.125 && still[99 * 2] == 0.0);
            for target in [None, Some(ModTarget::Gain), Some(param)] {
                let set = |event| match target {
                    Some(target) => moved(event, target, 0.5),
                    None => event,
                };
                let dry = render(vec![set(note(100, None))]);
                assert!(target.is_none() || far(&dry, &still) > 0.01, "{target:?}");
                let heard = render(vec![listener(0), set(note(100, Some(0)))]);
                assert!(far(&heard, &dry) < 1e-6, "{target:?}");
                // The bus takes the sound before the effects of the chain.
                let mut chained = set(note(100, Some(0)));
                chained.controls.effects[0] = Some(InsertControls::new(key(8)));
                let heard = render(vec![listener(0), chained]);
                assert!(far(&heard, &dry) < 1e-6, "{target:?} through an effect");
            }
            // The next note takes the sound to its own bus in a short fade.
            let notes = |buses: [Option<u8>; 2]| [note(0, buses[0]), note(1_000, buses[1])];
            let dry = render(notes([None, None]).to_vec());
            let mut events = vec![listener(0), listener(1)];
            events.extend(notes([Some(0), Some(1)]));
            assert!(far(&render(events.clone()), &dry) < 1e-6);
            events.remove(1);
            let first = render(events);
            let left = |frame: usize| first[frame * 2];
            assert!(far(&first[..1_000 * 2], &dry[..1_000 * 2]) < 1e-6);
            assert_eq!(left(2_047), 0.0);
            let step = (0..2_047).map(|at| (left(at + 1) - left(at)).abs());
            assert!(step.skip(1).fold(0.0, f32::max) < 0.001, "a step");
            // The gain of the bus, and a bus with no voice on it.
            let mut half = note(0, Some(0));
            half.controls.busgain = 0.5;
            let heard = render(vec![half.clone(), listener(0)]);
            assert!((heard[2_000] - 0.0625).abs() < 1e-6);
            assert!(render(vec![half]).iter().all(|sample| *sample == 0.0));
        }

        /// A stop resets each insert, and the output stays open for the next
        /// start. Each chain is silent until its next note. When an insert keeps
        /// a tail through its reset, the next note moves the level up from 0.
        #[test]
        fn a_reset_silences_a_kept_tail_until_the_next_note() {
            /// Rings at 0.5 after a note or any input, also after a reset.
            struct Ringing {
                key: InsertKey,
                tail: f32,
            }
            impl OrbitInsert for Ringing {
                fn key(&self) -> InsertKey {
                    self.key
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn note(&mut self, _: InsertNote, _: u32) {
                    self.tail = 0.5;
                }
                fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                    for (left, right) in left.iter_mut().zip(right) {
                        if *left != 0.0 || *right != 0.0 {
                            self.tail = 0.5;
                        }
                        (*left, *right) = (self.tail, self.tail);
                    }
                }
            }
            let key = InsertKey {
                plugin: 3,
                preset: 0,
            };
            let effect_key = InsertKey {
                plugin: 4,
                preset: 0,
            };
            for (instrument, effect) in [(false, true), (true, false), (true, true)] {
                let mut backend = ScalarBackend::prepared(48_000, 4).unwrap();
                backend.set_insert_provider(Arc::new(|key, _, _| {
                    Some(Box::new(Ringing { key, tail: 0.0 }))
                }));
                let note = |frame| {
                    let mut event = OnsetEvent::new(frame, 110.0, 1.0, 0.001);
                    if instrument {
                        event.controls.instrument =
                            Some(InsertControls::new(key).with_note(InsertNote {
                                pitch: 69.0,
                                velocity: 1.0,
                                frames: 48,
                            }));
                    }
                    if effect {
                        event.controls.effects[0] = Some(InsertControls::new(effect_key));
                    }
                    event
                };
                backend.note(note(0));
                let mut output = vec![0.0; 1024];
                backend.process_block(&mut output, 512);
                assert!(
                    output[1000] > 0.4,
                    "instrument {instrument}, effect {effect}: the insert rings"
                );
                // The stop ramp ends here: the voices go, and each insert gets
                // its reset.
                backend.reset_at(512);
                backend.process_block(&mut output, 512);
                assert!(
                    output.iter().all(|sample| *sample == 0.0),
                    "instrument {instrument}, effect {effect}: the kept tail sounds after the stop"
                );
                // The note is 128 frames into the block.
                backend.note(note(1024 + 128));
                backend.process_block(&mut output, 512);
                let left: Vec<f32> = output.iter().step_by(2).copied().collect();
                assert!(
                    left[..128].iter().all(|sample| *sample == 0.0),
                    "instrument {instrument}, effect {effect}: the kept tail sounds before the note"
                );
                assert!(
                    left[128].abs() < 0.01,
                    "instrument {instrument}, effect {effect}: {}",
                    left[128]
                );
                assert!(
                    left[128 + 300] > 0.4,
                    "instrument {instrument}, effect {effect}: {}",
                    left[428]
                );
                assert!(
                    left.windows(2).all(|pair| (pair[1] - pair[0]).abs() < 0.1),
                    "instrument {instrument}, effect {effect}: a step at the next note"
                );
                // A note at the first frame after the stop also moves the level up
                // from 0.
                backend.reset_at(1536);
                backend.note(note(1536));
                backend.process_block(&mut output, 512);
                let left: Vec<f32> = output.iter().step_by(2).copied().collect();
                assert!(
                    left[0].abs() < 0.01,
                    "instrument {instrument}, effect {effect}: {}",
                    left[0]
                );
                assert!(
                    left[300] > 0.4,
                    "instrument {instrument}, effect {effect}: {}",
                    left[300]
                );
                assert!(
                    left.windows(2).all(|pair| (pair[1] - pair[0]).abs() < 0.1),
                    "instrument {instrument}, effect {effect}: a step at the first frame"
                );
                assert_eq!(backend.missing_insert_events(), 0);
            }
        }

        /// An insert that renders ahead hears each note at admission, a
        /// schedule lead before the frame it sounds, and the note names the
        /// frame of its onset. The box activation will serve gets it: the
        /// held box when it is the wanted one, else the prepared box. An
        /// effect hears its note at its stage. An insert that renders in the
        /// callback hears nothing here.
        #[test]
        fn an_insert_that_renders_ahead_gets_its_note_at_admission() {
            type Heard = Arc<std::sync::Mutex<Vec<(u64, u64)>>>;
            struct Recorder {
                key: InsertKey,
                ahead: bool,
                frame: u64,
                heard: Heard,
            }
            impl OrbitInsert for Recorder {
                fn key(&self) -> InsertKey {
                    self.key
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn score(&mut self, id: u64, frames: u32) {
                    self.heard
                        .lock()
                        .unwrap()
                        .push((id, self.frame + u64::from(frames)));
                }
                fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                    for (left, right) in left.iter_mut().zip(right) {
                        (*left, *right) = (1.0, 1.0);
                        self.frame += 1;
                    }
                }
                fn renders_ahead(&self) -> bool {
                    self.ahead
                }
            }
            let make = |key, ahead| {
                // Capacity ahead, so a score heard inside the audio scope
                // below allocates nothing the scope would report.
                let heard = Heard::default();
                heard.lock().unwrap().reserve(4);
                (
                    Box::new(Recorder {
                        key,
                        ahead,
                        frame: 0,
                        heard: Arc::clone(&heard),
                    }) as Box<dyn OrbitInsert>,
                    heard,
                )
            };
            let held_key = InsertKey {
                plugin: u32::MAX,
                preset: 1,
            };
            let next_key = InsertKey {
                plugin: u32::MAX,
                preset: 2,
            };
            let plain_key = InsertKey {
                plugin: 5,
                preset: 0,
            };
            let effect_key = InsertKey {
                plugin: 6,
                preset: 0,
            };
            let last_key = InsertKey {
                plugin: 7,
                preset: 0,
            };
            let mut backend = ScalarBackend::prepared(48_000, 4).unwrap();
            let (held, held_heard) = make(held_key, true);
            let (next, next_heard) = make(next_key, true);
            let (plain, plain_heard) = make(plain_key, false);
            let (effect, effect_heard) = make(effect_key, true);
            let (last, last_heard) = make(last_key, true);
            assert!(
                backend
                    .install_insert(crate::insert::instrument_slot(1), held)
                    .is_none()
            );
            assert!(
                backend
                    .prepare_insert(crate::insert::instrument_slot(1), next)
                    .is_none()
            );
            assert!(
                backend
                    .install_insert(crate::insert::instrument_slot(2), plain)
                    .is_none()
            );
            assert!(
                backend
                    .install_insert(crate::insert::effect_slot(1, 2), effect)
                    .is_none()
            );
            assert!(
                backend
                    .install_insert(crate::insert::effect_slot(1, 3), last)
                    .is_none()
            );
            let note = |chain: u64, key: InsertKey, onset: u64| {
                let mut event: OnsetEvent = OnsetEvent::new(onset, 440.0, 1.0, 0.02);
                event.controls.insert_chain = Some(chain);
                event.controls.instrument = Some(InsertControls::new(key).with_score(9));
                event
            };
            // The held box of the chain plays the note of its own key, at
            // the lead the admission gave the onset, and so does the effect
            // at stage 2. The prepared box plays the note of the next key.
            // An insert that renders in the callback hears nothing here. The
            // whole walk stays inside the audio scope's rules, as it runs on
            // the callback thread.
            let mut held_note = note(1, held_key, 640);
            let mut effect = InsertControls::new(effect_key).with_score(9);
            effect.set_stage(2);
            held_note.controls.effects[0] = Some(effect);
            let next_note = note(1, next_key, 896);
            let plain_note = note(2, plain_key, 384);
            // A note through a chain with latency. Each stage gets its note
            // when the input of the note reaches it: the instrument after the
            // 16 frames of the stage 1 with no copy, the effect at stage 2 64
            // frames after the instrument, and the effect at stage 3 32
            // frames after that.
            let mut latent_note = note(1, held_key, 1_024);
            let instrument = latent_note
                .controls
                .instrument
                .map(|wanted| wanted.with_latency(64));
            latent_note.controls.instrument = instrument;
            let mut missing = InsertControls::new(plain_key).with_latency(16);
            missing.set_stage(1);
            latent_note.controls.effects[0] = Some(missing);
            latent_note.controls.effects[1] = Some(effect.with_latency(32));
            let mut after = InsertControls::new(last_key).with_score(9);
            after.set_stage(3);
            latent_note.controls.effects[2] = Some(after.with_latency(8));
            let before = crate::tripwire::Violations::capture();
            crate::tripwire::audio_scope(|| {
                backend.notify_inserts_early(&held_note, 128);
                backend.notify_inserts_early(&next_note, 128);
                backend.notify_inserts_early(&plain_note, 128);
                backend.notify_inserts_early(&latent_note, 128);
            });
            assert!(crate::tripwire::Violations::capture().since(before).clean());
            assert_eq!(*held_heard.lock().unwrap(), [(9, 512), (9, 912)]);
            assert_eq!(*effect_heard.lock().unwrap(), [(9, 512), (9, 976)]);
            assert_eq!(*last_heard.lock().unwrap(), [(9, 1_008)]);
            assert_eq!(*next_heard.lock().unwrap(), [(9, 768)]);
            assert!(plain_heard.lock().unwrap().is_empty());
            // The stage 1 gave its copy up for a service: its slot has no copy
            // and a serviced mark of the key. It serves the note with silence
            // and adds no start delay, as at the activation, so the instrument
            // gets its note 16 frames sooner. The effects after it keep their
            // frames.
            let bus = backend
                .insert_chains
                .iter()
                .position(|held| *held == Some(1))
                .expect("the bus of chain 1");
            let stage_1 = crate::insert::effect_slot(1, 1).physical(bus);
            backend.insert_serviced.set(stage_1, plain_key, 0);
            backend.notify_inserts_early(&latent_note, 128);
            assert_eq!(held_heard.lock().unwrap()[2..], [(9, 896)]);
            assert_eq!(effect_heard.lock().unwrap()[2..], [(9, 976)]);
            assert_eq!(last_heard.lock().unwrap()[1..], [(9, 1_008)]);
        }

        /// Gives `backend` a pool of `workers` with its gate open.
        fn test_pool(backend: &mut ScalarBackend, workers: usize) -> crate::pool::PluginPool {
            let pool = crate::pool::PluginPool::start_test_pool(workers, true).expect("a pool");
            backend.set_plugin_pool(Arc::clone(pool.shared()));
            pool
        }

        /// The calls on a plugin worker, by the plugin number.
        type Away = Arc<[AtomicUsize; 16]>;

        /// A plugin of the split chains with its answer to `any_thread`. It
        /// renders a block at the submit and gives it at the collect. Two
        /// calls at once fail, and so do a second submit and a collect with
        /// no block. A submit on a worker counts in `away`.
        struct Plugin {
            key: InsertKey,
            any_thread: bool,
            block: [[f32; crate::reverb::REVERB_BLOCK]; 2],
            pending: usize,
            in_call: AtomicBool,
            away: Away,
        }

        impl OrbitInsert for Plugin {
            fn key(&self) -> InsertKey {
                self.key
            }
            fn set_param(&mut self, _: InsertParam, _: u32) {}
            fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                split_render(self.key.plugin, left, right);
            }
            fn submit(&mut self, left: &mut [f32], right: &mut [f32]) {
                assert!(
                    !self.in_call.swap(true, Ordering::SeqCst),
                    "two calls overlap"
                );
                if crate::pool::on_plugin_worker() {
                    self.away[self.key.plugin as usize].fetch_add(1, Ordering::SeqCst);
                }
                assert_eq!(self.pending, 0, "a block waits");
                self.pending = left.len();
                let [block_left, block_right] = &mut self.block;
                let (block_left, block_right) = (
                    &mut block_left[..left.len()],
                    &mut block_right[..right.len()],
                );
                block_left.copy_from_slice(left);
                block_right.copy_from_slice(right);
                split_render(self.key.plugin, block_left, block_right);
                self.in_call.store(false, Ordering::SeqCst);
            }
            fn collect(&mut self, left: &mut [f32], right: &mut [f32]) {
                assert!(
                    !self.in_call.swap(true, Ordering::SeqCst),
                    "two calls overlap"
                );
                assert_eq!(
                    std::mem::take(&mut self.pending),
                    left.len(),
                    "no block waits"
                );
                left.copy_from_slice(&self.block[0][..left.len()]);
                right.copy_from_slice(&self.block[1][..right.len()]);
                self.in_call.store(false, Ordering::SeqCst);
            }
            fn busy(&self) -> bool {
                assert!(!self.in_call.load(Ordering::SeqCst), "a call in a call");
                false
            }
            fn any_thread(&self) -> bool {
                self.any_thread
            }
        }

        /// Builds a [`Plugin`] for each key, with the answer `any_thread`
        /// gives for its plugin number.
        fn plugins(away: &Away, any_thread: fn(u32) -> bool) -> Arc<crate::insert::InsertProvider> {
            let away = Arc::clone(away);
            Arc::new(move |key, _, _| {
                Some(Box::new(Plugin {
                    key,
                    any_thread: any_thread(key.plugin),
                    block: [[0.0; crate::reverb::REVERB_BLOCK]; 2],
                    pending: 0,
                    in_call: AtomicBool::new(false),
                    away: Arc::clone(&away),
                }))
            })
        }

        fn away_calls(away: &Away) -> usize {
            away.iter().map(|calls| calls.load(Ordering::SeqCst)).sum()
        }

        /// Renders `frames` on both backends, and compares their samples and
        /// the idle frames of their inserts. Gives the samples.
        fn render_both(
            serial: &mut ScalarBackend,
            pooled: &mut ScalarBackend,
            frames: usize,
        ) -> Vec<f32> {
            let mut expected = vec![0.0; frames * 2];
            let mut actual = vec![0.0; frames * 2];
            serial.process_block(&mut expected, frames);
            pooled.process_block(&mut actual, frames);
            assert_eq!(actual, expected, "{frames} frames");
            assert_eq!(
                pooled.insert_idle_frames, serial.insert_idle_frames,
                "{frames} frames"
            );
            actual
        }

        fn figures(backend: &ScalarBackend) -> crate::pool::PoolFigures {
            backend.plugin_pool.as_ref().expect("a pool").figures()
        }

        /// The pool keeps the samples of the serial engine: each job ends in
        /// its own sub-block, a job runs its stages in the order of the chain,
        /// also stage 1 before stage 0, and the chains join the orbit in bus
        /// order.
        #[test]
        fn pooled_chains_render_the_samples_of_the_serial_engine() {
            let away = Away::default();
            for include_dry in [false, true] {
                let mut serial = split_chains(include_dry, plugins(&away, |_| true));
                let mut pooled = split_chains(include_dry, plugins(&away, |_| true));
                let pool = test_pool(&mut pooled, 3);
                // Each effect job runs on a worker.
                for bus in 0..crate::insert::MAX_INSERT_BUSES {
                    pool.shared()
                        .claim_before_join(crate::pool::JobKind::Effect, bus);
                }
                for frames in [1, 31, 32, 127, 129, 256, 480] {
                    let samples = render_both(&mut serial, &mut pooled, frames);
                    assert!(samples.iter().any(|sample| *sample > 0.0));
                }
                // The native chain plays its first stage only. Then it goes
                // silent and counts its idle frames.
                for backend in [&mut serial, &mut pooled] {
                    let mut event = OnsetEvent::new(1056, 440.0, 0.5, 0.02);
                    event.controls.orbit = 1;
                    event.controls.insert_chain = Some(103);
                    let key = InsertKey {
                        plugin: 8,
                        preset: 0,
                    };
                    event.controls.effects[0] = Some(InsertControls::new(key));
                    backend.note(event);
                }
                for _ in 0..8 {
                    render_both(&mut serial, &mut pooled, 480);
                }
                assert_eq!(pooled.missing_insert_events(), 0);
                // A forced release fades stage 0 of chain 101 to silence in
                // 240 frames. The job writes silence to the end of its block,
                // as the serial engine does.
                let half = InsertKey {
                    plugin: 3,
                    preset: 0,
                };
                for backend in [&mut serial, &mut pooled] {
                    backend.release_insert(crate::insert::effect_slot(101, 0), half, false, true);
                }
                render_both(&mut serial, &mut pooled, 480);
            }
            assert!(away_calls(&away) > 0, "no job ran on a worker");
        }

        /// A swap in a pooled chain fades as in the serial engine, bit for
        /// bit. The job of the instrument renders the instrument that leaves,
        /// and the job of the effects mixes the stages in their fades: stage 1
        /// of the stages [1, 0] swaps, and stage 0 leaves. A copy that leaves
        /// keeps the chain on the callback while it fades, when it answers
        /// false to `any_thread`. A later stage that sleeps runs in the job
        /// while its level moves, so its fade ends and its copy goes back.
        #[test]
        fn a_pooled_swap_fades_as_the_serial_engine() {
            for audio_thread in [false, true] {
                let away = Away::default();
                let any_thread: fn(u32) -> bool = match audio_thread {
                    true => |plugin| plugin > 2,
                    false => |_| true,
                };
                let mut serial = split_chains(false, plugins(&away, any_thread));
                let mut pooled = split_chains(false, plugins(&away, any_thread));
                let pool = test_pool(&mut pooled, 3);
                // Each job runs on a worker.
                for kind in [
                    crate::pool::JobKind::Instrument,
                    crate::pool::JobKind::Effect,
                ] {
                    for bus in 0..crate::insert::MAX_INSERT_BUSES {
                        pool.shared().claim_before_join(kind, bus);
                    }
                }
                render_both(&mut serial, &mut pooled, 256);
                // A new instrument, plugin 13, and a new effect at stage 1,
                // plugin 15, on the chain of the instrument 1. Stage 0 leaves.
                let controls = |plugin| InsertControls::new(InsertKey { plugin, preset: 0 });
                for backend in [&mut serial, &mut pooled] {
                    let mut event = OnsetEvent::new(320, 440.0, 0.5, 0.02);
                    event.controls.orbit = 1;
                    event.controls.insert_chain = Some(101);
                    event.controls.instrument = Some(controls(13).with_note(InsertNote {
                        pitch: 69.0,
                        velocity: 1.0,
                        frames: 512,
                    }));
                    let mut effect = controls(15);
                    effect.set_stage(1);
                    event.controls.effects[0] = Some(effect);
                    backend.note(event);
                }
                render_both(&mut serial, &mut pooled, 64);
                let bus = pooled
                    .insert_chains
                    .iter()
                    .position(|chain| *chain == Some(101));
                let bus = bus.expect("the bus of the chain");
                let slots = [
                    crate::insert::effect_slot(101, 1).physical(bus),
                    crate::insert::instrument_slot(101).physical(bus),
                ];
                let leaving = |backend: &ScalarBackend| -> Vec<Option<u32>> {
                    let inserts = slots
                        .iter()
                        .map(|slot| backend.leaving_inserts[*slot].as_ref());
                    inserts
                        .map(|insert| insert.map(|insert| insert.key().plugin))
                        .collect()
                };
                // The copies of plugins 2 and 1 leave their slots and fade for
                // 240 frames, on a worker when they run on any thread.
                let before = [1, 2].map(|plugin| away[plugin].load(Ordering::SeqCst));
                render_both(&mut serial, &mut pooled, 128);
                for backend in [&serial, &pooled] {
                    assert_eq!(leaving(backend), [Some(2), Some(1)]);
                }
                // With no place in the list of the copies that go back, each
                // copy waits after its fade, and stage 0 waits at the level 0
                // for one more segment.
                for backend in [&mut serial, &mut pooled] {
                    let provider = plugins(&away, any_thread);
                    let slot = crate::insert::effect_slot(101, 0);
                    while backend.retired_inserts.len() < backend.retired_inserts.capacity() {
                        let insert = provider(controls(0).key, 48_000, slot).expect("a copy");
                        backend.retired_inserts.push(insert);
                    }
                }
                render_both(&mut serial, &mut pooled, 128);
                let after = [1, 2].map(|plugin| away[plugin].load(Ordering::SeqCst));
                for (before, after) in before.iter().zip(&after) {
                    assert_eq!(after > before, !audio_thread, "audio thread {audio_thread}");
                }
                for backend in [&serial, &pooled] {
                    assert_eq!(leaving(backend), [Some(2), Some(1)]);
                    assert_eq!(backend.effect_order[bus][..2], [1, 0]);
                }
                // A copy that waits after its fade keeps no chain on the
                // callback.
                let before = [13, 15].map(|plugin| away[plugin].load(Ordering::SeqCst));
                render_both(&mut serial, &mut pooled, 128);
                for backend in [&serial, &pooled] {
                    assert_eq!(leaving(backend), [None, None]);
                    assert_eq!(backend.effect_order[bus][..2], [1, crate::insert::NO_STAGE]);
                }
                let after = [13, 15].map(|plugin| away[plugin].load(Ordering::SeqCst));
                assert!(
                    before
                        .iter()
                        .zip(&after)
                        .all(|(before, after)| after > before)
                );
                render_both(&mut serial, &mut pooled, 480);
                assert_eq!(pooled.missing_insert_events(), 0);
                // A later stage that sleeps runs in the job while its level
                // moves. Chain 104 goes from the stages [0, 1] to [0] with no
                // input, and only stage 1 sounds: plugin 14 squares its silent
                // input, and plugin 7 gives its level.
                let note = |backend: &mut ScalarBackend, plugins: &[u32]| {
                    let mut event = OnsetEvent::new(backend.frame, 440.0, 0.0, 0.02);
                    event.controls.orbit = 1;
                    event.controls.insert_chain = Some(104);
                    for (place, plugin) in plugins.iter().enumerate() {
                        event.controls.effects[place] = Some(controls(*plugin));
                    }
                    backend.note(event);
                };
                for backend in [&mut serial, &mut pooled] {
                    note(backend, &[14, 7]);
                }
                render_both(&mut serial, &mut pooled, 128);
                let bus = pooled
                    .insert_chains
                    .iter()
                    .position(|chain| *chain == Some(104));
                let bus = bus.expect("the bus of the chain");
                // Stage 1 sleeps: it has no input, and its idle frames are at
                // the limit.
                let slot = crate::insert::effect_slot(104, 1).physical(bus);
                for backend in [&mut serial, &mut pooled] {
                    backend.insert_idle_frames[slot] = 48_000 * INSERT_IDLE_SECONDS;
                    note(backend, &[14]);
                }
                let before = away[7].load(Ordering::SeqCst);
                for _ in 0..2 {
                    render_both(&mut serial, &mut pooled, 128);
                }
                assert!(
                    away[7].load(Ordering::SeqCst) > before,
                    "audio thread {audio_thread}"
                );
                for backend in [&serial, &pooled] {
                    assert_eq!(backend.effect_order[bus][..2], [0, crate::insert::NO_STAGE]);
                    assert_eq!(
                        backend.orbit_insert_key(crate::insert::effect_slot(104, 1)),
                        None
                    );
                    assert_eq!(backend.insert_fading, 0);
                }
            }
        }

        /// A job no worker claims runs on the callback at its join, and the
        /// callback waits for no worker. With no ready worker, and in a
        /// sub-block under 32 frames, the callback posts no job.
        #[test]
        fn a_job_no_worker_claims_runs_on_the_callback() {
            let away = Away::default();
            let mut serial = split_chains(true, plugins(&away, |_| true));
            let mut pooled = split_chains(true, plugins(&away, |_| true));
            let pool = test_pool(&mut pooled, 2);
            pool.shared().hold_claims(true);
            for frames in [31, 128, 256, 480] {
                render_both(&mut serial, &mut pooled, frames);
            }
            // 7 sub-blocks of 32 frames or more, each with 4 instrument jobs
            // and 3 effect jobs.
            assert_eq!(figures(&pooled).inline_jobs, 49);
            assert_eq!(figures(&pooled).join_wait_nanos, 0);
            assert_eq!(away_calls(&away), 0);
            drop(pool);
            render_both(&mut serial, &mut pooled, 256);
            assert_eq!(figures(&pooled).inline_jobs, 49);
        }

        /// While a worker runs a slow job, the callback does the rest of the
        /// sub-block: the other jobs, its own instrument, and the effect
        /// chains it finishes before the instruments with no effect.
        #[test]
        fn the_callback_runs_open_jobs_while_a_slow_worker_runs() {
            /// An insert at a level. Plugin 1 spins 2 ms on each block, and on
            /// a worker it waits until the callback gave `waits_for` other
            /// blocks of the sub-block. Plugin 10 stays on the callback and
            /// gives its block at the collect.
            struct Level {
                key: InsertKey,
                blocks: usize,
                waits_for: usize,
                others: Arc<AtomicUsize>,
            }
            impl OrbitInsert for Level {
                fn key(&self) -> InsertKey {
                    self.key
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                    self.blocks += 1;
                    match self.key.plugin {
                        1 => {
                            let start = std::time::Instant::now();
                            let target = self.waits_for * self.blocks;
                            while start.elapsed() < std::time::Duration::from_millis(2)
                                || (crate::pool::on_plugin_worker()
                                    && self.others.load(Ordering::SeqCst) < target)
                            {
                                assert!(
                                    start.elapsed().as_secs() < 10,
                                    "the callback gave no other block"
                                );
                                std::hint::spin_loop();
                            }
                        }
                        10 => {}
                        _ => {
                            self.others.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                    split_render(self.key.plugin, left, right);
                }
                fn collect(&mut self, _: &mut [f32], _: &mut [f32]) {
                    if self.key.plugin == 10 {
                        self.others.fetch_add(1, Ordering::SeqCst);
                    }
                }
                fn any_thread(&self) -> bool {
                    self.key.plugin != 10
                }
            }
            // With no effect: 4 instruments, one on each of the buses 0 to
            // 3, and plugin 1 waits for the other 3. With an effect: plugin 1,
            // and a native chain through plugin 10, which the callback
            // finishes first.
            for effect in [false, true] {
                let make = || {
                    let mut backend = ScalarBackend::prepared(48_000, 4).unwrap();
                    let others = Arc::new(AtomicUsize::new(0));
                    let waits_for = if effect { 1 } else { 3 };
                    backend.set_insert_provider(Arc::new(move |key, _, _| {
                        Some(Box::new(Level {
                            key,
                            blocks: 0,
                            waits_for,
                            others: Arc::clone(&others),
                        }))
                    }));
                    for chain in 0..if effect { 2 } else { 4 } {
                        let mut event = OnsetEvent::new(0, 440.0, 0.5, 0.02);
                        event.controls.insert_chain = Some(chain);
                        let plugin = 1 + 3 * chain as u32;
                        let controls = InsertControls::new(InsertKey {
                            plugin: if effect && chain == 1 { 10 } else { plugin },
                            preset: 0,
                        });
                        if effect && chain == 1 {
                            event.controls.effects[0] = Some(controls);
                        } else {
                            event.controls.instrument = Some(controls);
                        }
                        backend.note(event);
                    }
                    backend
                };
                let mut serial = make();
                let mut pooled = make();
                let pool = test_pool(&mut pooled, 1);
                // Only the worker takes the slow job.
                pool.shared()
                    .claim_before_join(crate::pool::JobKind::Instrument, 0);
                for _ in 0..8 {
                    render_both(&mut serial, &mut pooled, 128);
                }
                let figures = figures(&pooled);
                assert_eq!(figures.inline_jobs, if effect { 0 } else { 2 * 8 });
                assert!(figures.worker_nanos >= 8 * 2_000_000);
            }
        }

        /// A chain with an effect that answers false, and an instrument that
        /// renders ahead, post no job. A chain beside them still does.
        #[test]
        fn a_bus_with_a_box_that_answers_false_stays_on_the_callback() {
            /// An instrument that renders ahead, as a native instrument
            /// does. It keeps the answer of `any_thread` an insert has.
            struct Ahead(InsertKey);
            impl OrbitInsert for Ahead {
                fn key(&self) -> InsertKey {
                    self.0
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                    assert!(
                        !crate::pool::on_plugin_worker(),
                        "an insert that renders ahead ran on a worker"
                    );
                    split_render(self.0.plugin, left, right);
                }
                fn renders_ahead(&self) -> bool {
                    true
                }
            }
            let away = Away::default();
            let make = |away: &Away| {
                let mut backend = ScalarBackend::prepared(48_000, 4).unwrap();
                // Plugin 3 answers false, and plugin 4 renders ahead.
                let provider = plugins(away, |plugin| plugin != 3);
                backend.set_insert_provider(Arc::new(move |key, rate, slot| {
                    if key.plugin == 4 {
                        Some(Box::new(Ahead(key)))
                    } else {
                        provider(key, rate, slot)
                    }
                }));
                for chain in 0..3 {
                    let mut event = OnsetEvent::new(0, 440.0, 0.5, 0.02);
                    event.controls.insert_chain = Some(chain);
                    let controls = |plugin| InsertControls::new(InsertKey { plugin, preset: 0 });
                    match chain {
                        // A native chain: plugin 2, then plugin 3.
                        0 => {
                            event.controls.effects[0] = Some(controls(2));
                            event.controls.effects[1] = Some(controls(3));
                        }
                        1 => event.controls.instrument = Some(controls(4)),
                        _ => event.controls.instrument = Some(controls(7)),
                    }
                    backend.note(event);
                }
                backend
            };
            let mut serial = make(&away);
            let mut pooled = make(&away);
            let pool = test_pool(&mut pooled, 2);
            // The job of plugin 7 runs on a worker.
            pool.shared()
                .claim_before_join(crate::pool::JobKind::Instrument, 2);
            for frames in [128, 256, 480] {
                render_both(&mut serial, &mut pooled, frames);
            }
            for plugin in [2, 3] {
                assert_eq!(away[plugin].load(Ordering::SeqCst), 0, "plugin {plugin}");
            }
            assert_eq!(away[7].load(Ordering::SeqCst), 7);
            assert_eq!(figures(&pooled).inline_jobs, 0);
        }

        /// A newer note sets the copies and the order of its chain, and an
        /// older note changes neither. While the chain is heard, a stage that
        /// leaves fades out in its place, a new stage fades in, and a copy
        /// that leaves its slot fades out in the leaving place. Else each
        /// change acts at once. A stop ends each fade.
        #[test]
        fn a_newer_note_sets_the_stages_and_a_heard_change_fades() {
            /// Passes its input, and adds 0.25 after a note.
            struct Pass(InsertKey, f32);
            impl OrbitInsert for Pass {
                fn key(&self) -> InsertKey {
                    self.0
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn note(&mut self, _: InsertNote, _: u32) {
                    self.1 = 0.25;
                }
                fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                    for sample in left.iter_mut().chain(right) {
                        *sample += self.1;
                    }
                }
            }
            let key = |plugin| InsertKey { plugin, preset: 0 };
            let copy = |plugin| Box::new(Pass(key(plugin), 0.0)) as Box<dyn OrbitInsert>;
            let effect = |stage| crate::insert::effect_slot(1000, stage);
            // Chain 1000 takes bus 0.
            let slot = |stage: usize| stage * crate::insert::MAX_INSERT_BUSES;
            let chain = |copies: &[(u32, usize)]| {
                let mut backend = ScalarBackend::prepared(48_000, 8).unwrap();
                backend.forbid_inline_reverb();
                for (plugin, stage) in copies {
                    assert!(
                        backend
                            .install_insert(effect(*stage), copy(*plugin))
                            .is_none()
                    );
                }
                backend
            };
            // A note of chain 1000 through each plugin at its stage.
            let note = |frame: u64, generation: u64, gain: f32, effects: &[(u32, u8)]| {
                let mut event =
                    OnsetEvent::new(frame, 440.0, gain, 0.01).with_generation(generation);
                event.controls.insert_chain = Some(1000);
                for (place, (plugin, stage)) in effects.iter().enumerate() {
                    let mut controls = InsertControls::new(key(*plugin));
                    controls.set_stage(*stage);
                    event.controls.effects[place] = Some(controls);
                }
                event
            };
            // The note on chain 1000, or on the chain of orbit 0, which has
            // the number 0 and takes bus 0 too.
            let number = |own: bool| if own { 1000 } else { 0 };
            let on = |own: bool, mut event: OnsetEvent| {
                event.controls.orbit = 0;
                event.controls.insert_chain = own.then_some(1000);
                event
            };
            let block = |backend: &mut ScalarBackend| {
                let mut output = [0.0; 256];
                backend.process_block(&mut output, 128);
                output
            };
            let order = |stages: &[u8]| {
                let mut order = [crate::insert::NO_STAGE; crate::insert::EFFECT_CHAIN];
                order[..stages.len()].copy_from_slice(stages);
                order
            };
            let leaving = |backend: &ScalarBackend, slot: usize| {
                let insert = backend.leaving_inserts[slot].as_ref();
                insert.map(|insert| insert.key().plugin)
            };
            let retired = |backend: &ScalarBackend| -> Vec<u32> {
                let inserts = backend.retired_inserts.iter();
                inserts.map(|insert| insert.key().plugin).collect()
            };
            let fill = |backend: &mut ScalarBackend| {
                while backend.retired_inserts.len() < backend.retired_inserts.capacity() {
                    backend.retired_inserts.push(copy(0));
                }
            };

            // An older note swaps no copy back, does not set the order back,
            // and goes only through the stages the chain runs.
            let mut backend = chain(&[(1, 1), (2, 0), (3, 2)]);
            backend.note(note(0, 2, 0.5, &[(1, 1), (2, 0)]));
            block(&mut backend);
            assert!(backend.prepare_insert(effect(0), copy(4)).is_none());
            for effects in [[(4, 0)], [(2, 0)], [(3, 2)]] {
                backend.note(note(128, 1, 0.5, &effects));
            }
            block(&mut backend);
            assert_eq!(backend.orbit_insert_key(effect(0)), Some(key(2)));
            assert!(backend.prepared_inserts[slot(0)].is_some());
            assert_eq!(backend.effect_order[0], order(&[1, 0]));
            assert_eq!(
                (backend.insert_generations[0], backend.insert_fading),
                (2, 0)
            );
            // The notes of plugins 4 and 3 play dry.
            assert_eq!(backend.missing_insert_events(), 2);

            // [X, A, B] to [A, B] while the chain sounds: X fades out in its
            // place, then leaves the order. On a chain of its own its copy
            // goes back, when the list of the copies that go back has a place.
            // On the chain of an orbit the copy sleeps in its slot.
            for own in [true, false] {
                let mut backend = chain(&[]);
                for (plugin, stage) in [(5, 2), (6, 0), (7, 1)] {
                    let slot = crate::insert::effect_slot(number(own), stage);
                    assert!(backend.install_insert(slot, copy(plugin)).is_none());
                }
                backend.note(on(own, note(0, 1, 0.5, &[(5, 2), (6, 0), (7, 1)])));
                block(&mut backend);
                backend.note(on(own, note(128, 1, 0.5, &[(6, 0), (7, 1)])));
                block(&mut backend);
                assert_eq!(backend.effect_order[0], order(&[2, 0, 1]));
                let fade = backend.insert_mixes[slot(2)].active;
                assert!(fade.is_moving() && fade.target() == 0.0);
                fill(&mut backend);
                block(&mut backend);
                let waits: &[u8] = if own { &[2, 0, 1] } else { &[0, 1] };
                assert_eq!(backend.effect_order[0], order(waits), "own {own}");
                backend.retired_inserts.clear();
                block(&mut backend);
                assert_eq!(backend.effect_order[0], order(&[0, 1]));
                let kept = crate::insert::effect_slot(number(own), 2);
                let kept = backend.orbit_insert_key(kept);
                assert_eq!(kept, (!own).then_some(key(5)), "own {own}");
                let back = if own { vec![5] } else { vec![] };
                assert_eq!(retired(&backend), back, "own {own}");
                assert_eq!(backend.insert_fading, 0);
            }

            // [A, B] to [C, A] while the chain sounds: C fades in first, and B
            // fades out after A, where it was.
            let mut backend = chain(&[(45, 0), (46, 1)]);
            backend.note(note(0, 1, 0.5, &[(45, 0), (46, 1)]));
            block(&mut backend);
            assert!(backend.prepare_insert(effect(2), copy(47)).is_none());
            backend.note(note(128, 1, 0.5, &[(47, 2), (45, 0)]));
            block(&mut backend);
            assert_eq!(backend.effect_order[0], order(&[2, 0, 1]));
            let fade = backend.insert_mixes[slot(1)].active;
            assert!(fade.is_moving() && fade.target() == 0.0);

            // [A, B] to [B, A] has no fade. A new stage fades in, and the old
            // copy of its slot goes back at once: the chain did not run it.
            let mut backend = chain(&[(8, 0), (9, 1), (10, 2)]);
            backend.note(note(0, 1, 0.5, &[(8, 0), (9, 1)]));
            block(&mut backend);
            backend.note(note(128, 1, 0.5, &[(9, 1), (8, 0)]));
            block(&mut backend);
            assert_eq!(backend.effect_order[0], order(&[1, 0]));
            assert_eq!(backend.insert_fading, 0);
            assert!(backend.prepare_insert(effect(2), copy(11)).is_none());
            backend.note(note(256, 1, 0.5, &[(9, 1), (8, 0), (11, 2)]));
            block(&mut backend);
            assert_eq!(backend.effect_order[0], order(&[1, 0, 2]));
            let fade = backend.insert_mixes[slot(2)].active;
            assert!(fade.is_moving() && fade.target() == 1.0);
            assert_eq!(retired(&backend), [10]);
            assert_eq!(leaving(&backend, slot(2)), None);

            // A silent chain: a stage that leaves goes now, and so does a
            // copy that leaves its slot. Both copies go back.
            let mut backend = chain(&[(12, 1), (13, 0)]);
            backend.note(note(0, 1, 0.0, &[(12, 1), (13, 0)]));
            block(&mut backend);
            assert!(backend.prepare_insert(effect(0), copy(14)).is_none());
            backend.note(note(128, 1, 0.0, &[(14, 0)]));
            block(&mut backend);
            assert_eq!(backend.effect_order[0], order(&[0]));
            assert_eq!(backend.orbit_insert_key(effect(0)), Some(key(14)));
            assert_eq!(retired(&backend), [13, 12]);
            assert!(backend.leaving_inserts.iter().all(Option::is_none));
            assert_eq!(backend.insert_fading, 0);

            // A new copy fades in while the chain sounds, and the copy it
            // displaces fades out in the leaving place. A stop ends each
            // fade: that copy goes back, and the stage that fades out leaves
            // the order. The callback allocates and frees nothing.
            let mut backend = chain(&[(15, 0), (16, 1)]);
            backend.note(note(0, 1, 0.5, &[(15, 0), (16, 1)]));
            block(&mut backend);
            assert!(backend.prepare_insert(effect(0), copy(17)).is_none());
            backend.note(note(128, 2, 0.5, &[(17, 0)]));
            let before = crate::tripwire::Violations::capture();
            crate::tripwire::audio_scope(|| block(&mut backend));
            assert_eq!(leaving(&backend, slot(0)), Some(15));
            assert_eq!(backend.effect_order[0], order(&[0, 1]));
            crate::tripwire::audio_scope(|| backend.reset_at(256));
            assert_eq!(leaving(&backend, slot(0)), None);
            assert_eq!(backend.effect_order[0], order(&[0]));
            assert_eq!(retired(&backend), [15, 16]);
            assert_eq!(
                (backend.insert_generations[0], backend.insert_fading),
                (0, 0)
            );
            // After the start an older generation sets the copies, and the
            // leaving place is free.
            backend.note(note(256, 1, 0.5, &[(17, 0)]));
            crate::tripwire::audio_scope(|| block(&mut backend));
            assert!(backend.prepare_insert(effect(0), copy(18)).is_none());
            backend.note(note(384, 1, 0.5, &[(18, 0)]));
            crate::tripwire::audio_scope(|| block(&mut backend));
            assert_eq!(leaving(&backend, slot(0)), Some(17));
            assert_eq!(retired(&backend), [15, 16]);
            // At the end of its fade the copy waits for a place in the list
            // of the copies that go back.
            fill(&mut backend);
            crate::tripwire::audio_scope(|| block(&mut backend));
            assert_eq!(leaving(&backend, slot(0)), Some(17));
            assert_ne!(backend.insert_fading, 0);
            backend.retired_inserts.clear();
            crate::tripwire::audio_scope(|| block(&mut backend));
            assert!(crate::tripwire::Violations::capture().since(before).clean());
            assert_eq!(retired(&backend), [17]);
            assert_eq!(backend.insert_fading, 0);

            // Each slot keeps an active, a prepared and a leaving copy. A swap
            // in the fade of a swap gives back the copy in the leaving place,
            // and the copy it displaces fades out in that place. With no place
            // in the list of the copies that go back, a copy that goes back
            // stays, and the note plays dry. A heard copy takes a free leaving
            // place all the same. The callback allocates and frees nothing.
            for full in [false, true] {
                let mut backend = chain(&[(19, 0)]);
                assert_eq!(
                    backend.retired_inserts.capacity(),
                    3 * crate::insert::INSERT_SLOTS
                );
                backend.note(note(0, 1, 0.5, &[(19, 0)]));
                block(&mut backend);
                if full {
                    fill(&mut backend);
                }
                let before = crate::tripwire::Violations::capture();
                for (frame, plugin) in [(128, 20), (256, 21)] {
                    assert!(backend.prepare_insert(effect(0), copy(plugin)).is_none());
                    backend.note(note(frame, 1, 0.5, &[(plugin, 0)]));
                    crate::tripwire::audio_scope(|| block(&mut backend));
                }
                assert!(crate::tripwire::Violations::capture().since(before).clean());
                let (active, left) = if full { (20, 19) } else { (21, 20) };
                assert_eq!(backend.orbit_insert_key(effect(0)), Some(key(active)));
                assert_eq!(leaving(&backend, slot(0)), Some(left), "full {full}");
                assert_eq!(backend.missing_insert_events(), u64::from(full));
                if !full {
                    assert_eq!(retired(&backend), [19]);
                    assert!(backend.insert_mixes[slot(0)].leaving.is_moving());
                }
            }
            let mut backend = chain(&[(22, 0)]);
            backend.note(note(0, 1, 0.0, &[(22, 0)]));
            block(&mut backend);
            fill(&mut backend);
            assert!(backend.prepare_insert(effect(0), copy(23)).is_none());
            backend.note(note(128, 1, 0.0, &[(23, 0)]));
            block(&mut backend);
            assert_eq!(backend.orbit_insert_key(effect(0)), Some(key(22)));
            assert_eq!(backend.missing_insert_events(), 1);

            // The chain is heard while its output sounds, and while a voice
            // feeds it.
            for (quiet, unfed) in [(u16::MAX, 0), (0, u16::MAX)] {
                let mut backend = chain(&[(36, 0)]);
                backend.note(note(0, 1, 0.5, &[(36, 0)]));
                block(&mut backend);
                assert!(backend.prepare_insert(effect(0), copy(37)).is_none());
                let level = &mut backend.insert_postgains[0];
                (level.quiet, level.unfed) = (quiet, unfed);
                backend.note(note(128, 1, 0.5, &[(37, 0)]));
                block(&mut backend);
                assert_eq!(leaving(&backend, slot(0)), Some(36), "{quiet} {unfed}");
            }

            // Once the chain is silent, a newer note ends the fade of the
            // copy in a leaving place. A stage that leaves takes that copy
            // with it, and a stage that stays has its level at once.
            for stays in [false, true] {
                let mut backend = chain(&[(24, 0), (25, 1)]);
                let mut ends = note(0, 1, 0.5, &[(24, 0), (25, 1)]);
                ends.duration_secs = 128.0 / 48_000.0;
                ends.controls.envelope.release_secs = 0.0;
                backend.note(ends);
                block(&mut backend);
                assert!(backend.prepare_insert(effect(1), copy(26)).is_none());
                backend.note(note(128, 1, 0.0, &[(24, 0), (26, 1)]));
                backend.process_block(&mut [0.0; 128], 64);
                assert_eq!(leaving(&backend, slot(1)), Some(25));
                let last: &[(u32, u8)] = if stays {
                    &[(24, 0), (26, 1)]
                } else {
                    &[(24, 0)]
                };
                backend.note(note(192, 1, 0.0, last));
                backend.process_block(&mut [0.0; 128], 64);
                assert_eq!(leaving(&backend, slot(1)), None, "stays {stays}");
                assert!(!backend.insert_mixes[slot(1)].moving(), "stays {stays}");
                let back: &[u32] = if stays { &[25] } else { &[25, 26] };
                assert_eq!(retired(&backend), back, "stays {stays}");
            }

            // A chain that leaves in a fade gives back its leaving copy too,
            // and its levels and its generation reset. Its 2 copies need 2
            // places.
            let mut backend = chain(&[]);
            for (frame, generation, plugin) in [(0, 1, 27), (128, 2, 28)] {
                assert!(backend.prepare_insert(effect(0), copy(plugin)).is_none());
                let mut event = note(frame, generation, 0.5, &[(plugin, 0)]);
                event.duration_secs = 0.002;
                event.controls.envelope.release_secs = 0.0;
                backend.note(event);
                block(&mut backend);
            }
            assert!(backend.voices.is_empty());
            assert_eq!(leaving(&backend, slot(0)), Some(27));
            backend.frame += u64::from(48_000 * INSERT_IDLE_SECONDS);
            backend
                .insert_idle_frames
                .fill(48_000 * INSERT_IDLE_SECONDS);
            fill(&mut backend);
            backend
                .retired_inserts
                .truncate(backend.retired_inserts.capacity() - 1);
            backend.reclaim_insert_chains();
            assert_eq!(backend.insert_chains[0], Some(1000));
            backend.retired_inserts.pop();
            backend.reclaim_insert_chains();
            assert_eq!(backend.insert_chains[0], None);
            assert_eq!(leaving(&backend, slot(0)), None);
            assert!(!backend.insert_mixes[slot(0)].moving());
            assert_eq!(
                (backend.insert_generations[0], backend.insert_fading),
                (0, 0)
            );

            // A new instrument starts at its level, and the instrument it
            // displaces fades out in the leaving place.
            let mut backend = chain(&[]);
            let instrument = crate::insert::instrument_slot(1000);
            assert!(backend.install_insert(instrument, copy(29)).is_none());
            assert!(backend.prepare_insert(instrument, copy(30)).is_none());
            for (frame, plugin) in [(0, 29), (128, 30)] {
                let mut event = note(frame, 1, 0.5, &[]);
                let controls = InsertControls::new(key(plugin)).with_note(InsertNote {
                    pitch: 69.0,
                    velocity: 1.0,
                    frames: 4800,
                });
                event.controls.instrument = Some(controls);
                backend.note(event);
                block(&mut backend);
            }
            let mix = backend.insert_mixes[instrument.physical(0)];
            assert_eq!(leaving(&backend, instrument.physical(0)), Some(29));
            assert!(!mix.active.is_moving() && mix.leaving.is_moving());
            block(&mut backend);
            assert_eq!(retired(&backend), [29]);

            // A chain with no stage is not heard, also when the stage that
            // left still sounded at its end.
            let mut backend = chain(&[(38, 0)]);
            assert!(backend.install_insert(instrument, copy(39)).is_none());
            let mut ringing = note(0, 1, 0.0, &[]);
            // The effect gets a note, so it sounds with no input.
            let controls = InsertControls::new(key(38)).with_note(InsertNote {
                pitch: 69.0,
                velocity: 1.0,
                frames: 1,
            });
            ringing.controls.effects[0] = Some(controls);
            let mut empty = note(128, 1, 0.0, &[]);
            empty.controls.instrument = Some(InsertControls::new(key(39)));
            for event in [ringing, empty] {
                backend.note(event);
                block(&mut backend);
            }
            block(&mut backend);
            assert_eq!(backend.effect_order[0], order(&[]));
            assert!(backend.install_insert(effect(1), copy(40)).is_none());
            backend.note(note(384, 1, 0.0, &[(40, 1)]));
            block(&mut backend);
            assert_eq!(backend.effect_order[0], order(&[1]));
            assert!(!backend.insert_mixes[slot(1)].moving());

            // An offline render builds the copy of a newer note, and the copy
            // it displaces fades out in the leaving place. An older note builds
            // nothing.
            let mut backend = ScalarBackend::prepared(48_000, 8).unwrap();
            backend.set_insert_provider(Arc::new(|key, _, _| {
                Some(Box::new(Pass(key, 0.0)) as Box<dyn OrbitInsert>)
            }));
            for (frame, plugin) in [(0, 31), (128, 32)] {
                backend.note(note(frame, 2, 0.5, &[(plugin, 0)]));
                block(&mut backend);
            }
            assert_eq!(leaving(&backend, slot(0)), Some(31));
            backend.note(note(256, 1, 0.5, &[(33, 0)]));
            block(&mut backend);
            assert_eq!(backend.orbit_insert_key(effect(0)), Some(key(32)));
            assert_eq!(backend.missing_insert_events(), 1);

            // An instrument note with no effect empties the order of a chain
            // of its own: the stage fades out, and the instrument goes
            // through it while it fades. The voices that still feed the chain
            // then pass dry. The chain of an orbit keeps its order.
            let voice = || {
                let mut voice = note(0, 1, 0.5, &[(34, 0)]);
                voice.duration_secs = 0.05;
                voice
            };
            let mut alone = chain(&[]);
            let mut dry = voice();
            dry.controls.effects = [None; crate::insert::EFFECT_CHAIN];
            alone.note(on(true, dry));
            let dry = (0..4).map(|_| block(&mut alone)).last();
            for own in [true, false] {
                let mut backend = chain(&[]);
                let slots = [
                    crate::insert::effect_slot(number(own), 0),
                    crate::insert::instrument_slot(number(own)),
                ];
                for (slot, plugin) in slots.into_iter().zip([34, 35]) {
                    assert!(backend.install_insert(slot, copy(plugin)).is_none());
                }
                let mut quiet = note(128, 1, 0.5, &[]);
                quiet.controls.instrument = Some(InsertControls::new(key(35)));
                for event in [voice(), quiet] {
                    backend.note(on(own, event));
                    block(&mut backend);
                }
                assert_eq!(backend.effect_order[0], order(&[0]));
                assert_eq!(backend.instrument_to_effect[0], own);
                block(&mut backend);
                let output = block(&mut backend);
                let stages: &[u8] = if own { &[] } else { &[0] };
                assert_eq!(backend.effect_order[0], order(stages), "own {own}");
                assert_eq!(Some(output), dry, "own {own}");
            }

            // A stage whose level moves runs, also a stage that sleeps: [A, B]
            // to [B] while only B sounds, with no input.
            let sounding = |plugin| {
                InsertControls::new(key(plugin)).with_note(InsertNote {
                    pitch: 69.0,
                    velocity: 1.0,
                    frames: 1,
                })
            };
            let mut backend = chain(&[(41, 0), (42, 1)]);
            let mut first = note(0, 1, 0.0, &[(41, 0)]);
            first.controls.effects[1] = Some(sounding(42));
            backend.note(first);
            block(&mut backend);
            backend.insert_idle_frames[slot(0)] = 48_000 * INSERT_IDLE_SECONDS;
            backend.note(note(128, 1, 0.0, &[(42, 1)]));
            for _ in 0..2 {
                block(&mut backend);
            }
            assert_eq!(backend.effect_order[0], order(&[1]));
            assert_eq!(backend.insert_fading, 0);

            // A stage at the level 0 does not run while its copy waits for a
            // place in the list of the copies that go back. Its input passes,
            // as after the copy went back.
            let outputs = [false, true].map(|full| {
                let mut backend = chain(&[(43, 0), (44, 1)]);
                let mut first = note(0, 1, 0.5, &[(43, 0), (44, 1)]);
                first.controls.effects[0] = Some(sounding(43));
                backend.note(first);
                block(&mut backend);
                backend.note(note(128, 1, 0.5, &[(44, 1)]));
                block(&mut backend);
                if full {
                    fill(&mut backend);
                }
                block(&mut backend);
                let stages: &[u8] = if full { &[0, 1] } else { &[1] };
                assert_eq!(backend.effect_order[0], order(stages), "full {full}");
                block(&mut backend)
            });
            assert_eq!(outputs[0], outputs[1]);
        }

        /// A moved value goes at once to the copy of its slot that has its
        /// key, and a note of its generation or older takes it: at
        /// activation, and at admission for an insert that renders ahead. A
        /// newer note keeps its own value. A reset forgets each move. A full
        /// table drops the value of the oldest move. A slot with no stage
        /// moves no copy. A backend that is not prepared keeps no move.
        #[test]
        fn a_moved_value_reaches_its_copy_now_and_each_older_note() {
            type Heard = Arc<std::sync::Mutex<Vec<(u32, f32, u32)>>>;
            /// Notes each value it gets: the parameter, the value and the
            /// frames from now.
            struct Values(InsertKey, bool, Heard);
            impl OrbitInsert for Values {
                fn key(&self) -> InsertKey {
                    self.0
                }
                fn set_param(&mut self, param: InsertParam, frames: u32) {
                    self.2.lock().unwrap().push((param.id, param.value, frames));
                }
                fn process(&mut self, _: &mut [f32], _: &mut [f32]) {}
                fn renders_ahead(&self) -> bool {
                    self.1
                }
            }
            let key = |plugin| InsertKey { plugin, preset: 0 };
            let slot = |stage| crate::insert::effect_slot(1000, stage);
            // Plugin 1 at stage 0 renders in the callback, and plugin 2 at
            // stage 1 renders ahead.
            let (played, ahead) = (Heard::default(), Heard::default());
            let mut backend = ScalarBackend::prepared(48_000, 4).unwrap();
            for (stage, heard) in [(0, &played), (1, &ahead)] {
                let copy = Values(key(stage as u32 + 1), stage == 1, Arc::clone(heard));
                assert!(
                    backend
                        .install_insert(slot(stage), Box::new(copy))
                        .is_none()
                );
            }
            let moved = |stage, plugin, value, generation| crate::insert::InsertValue {
                slot: slot(stage),
                key: key(plugin),
                param: InsertParam { id: 3, value },
                generation,
            };
            // A note through both copies, with 0.75 for parameter 3 and 0.5
            // for parameter 4.
            let note = |frame, generation| {
                let mut event: OnsetEvent =
                    OnsetEvent::new(frame, 440.0, 0.5, 0.01).with_generation(generation);
                event.controls.insert_chain = Some(1000);
                for (place, effect_controls) in event.controls.effects[..2].iter_mut().enumerate() {
                    let mut controls = InsertControls::new(key(place as u32 + 1));
                    for (id, value) in [(3, 0.75), (4, 0.5)] {
                        assert!(controls.push(InsertParam { id, value }));
                    }
                    *effect_controls = Some(controls);
                }
                event
            };
            let take = |heard: &Heard| std::mem::take(&mut *heard.lock().unwrap());
            let block = |backend: &mut ScalarBackend| backend.process_block(&mut [0.0; 256], 128);

            // A copy with another key takes no value. A new move of a
            // parameter takes the place of the move before, and a value that
            // is not finite goes nowhere.
            backend.set_insert_value(moved(0, 9, 0.1, 1));
            backend.set_insert_value(moved(0, 1, 0.1, 1));
            backend.set_insert_value(moved(0, 1, 0.25, 1));
            backend.set_insert_value(moved(0, 1, f32::NAN, 1));
            backend.set_insert_value(moved(1, 2, 0.4, 1));
            assert_eq!(take(&played), [(3, 0.1, 0), (3, 0.25, 0)]);
            assert_eq!(take(&ahead), [(3, 0.4, 0)]);
            assert_eq!(backend.insert_values.len(), 3);
            // A slot with no stage moves no copy.
            let mut unknown = moved(0, 1, 0.5, 1);
            unknown.slot.stage = crate::insert::NO_STAGE;
            backend.set_insert_value(unknown);
            assert!(take(&played).is_empty() && take(&ahead).is_empty());
            // A backend that is not prepared keeps no move.
            let mut unprepared = ScalarBackend::new();
            unprepared.set_insert_value(moved(0, 1, 0.5, 1));
            assert!(unprepared.insert_values.is_empty());

            // A note of the generation of the moves takes them at admission
            // and at activation.
            let older = note(64, 1);
            backend.notify_inserts_early(&older, 0);
            assert_eq!(take(&ahead), [(3, 0.4, 64), (4, 0.5, 64)]);
            backend.note(older);
            block(&mut backend);
            assert_eq!(take(&played), [(3, 0.25, 64), (4, 0.5, 64)]);
            assert_eq!(take(&ahead), [(3, 0.4, 64), (4, 0.5, 64)]);

            // A newer note keeps its own values at admission and at
            // activation.
            let newer = note(192, 2);
            backend.notify_inserts_early(&newer, 128);
            assert_eq!(take(&ahead), [(3, 0.75, 64), (4, 0.5, 64)]);
            backend.note(newer);
            block(&mut backend);
            assert_eq!(take(&played), [(3, 0.75, 64), (4, 0.5, 64)]);

            backend.reset_at(256);
            assert!(backend.insert_values.is_empty());
            backend.note(note(320, 1));
            block(&mut backend);
            assert_eq!(take(&played), [(3, 0.75, 64), (4, 0.5, 64)]);

            // A full table drops the value of the oldest move. Parameter 3
            // moves first and again after 63 others, so the 65th value
            // drops parameter 4.
            let moved_id = |id, value| crate::insert::InsertValue {
                slot: slot(0),
                key: key(1),
                param: InsertParam { id, value },
                generation: 1,
            };
            for id in [3, 4].into_iter().chain(100..162) {
                backend.set_insert_value(moved_id(id, 0.1));
            }
            backend.set_insert_value(moved_id(3, 0.25));
            backend.set_insert_value(moved_id(162, 0.1));
            take(&played);
            backend.note(note(448, 1));
            block(&mut backend);
            assert_eq!(take(&played), [(3, 0.25, 64), (4, 0.5, 64)]);
        }

        /// A live backend with a pass effect at stage 0 of chain 1000, and a
        /// held note of the chain through the effect. Its square tremolo
        /// silences it exactly for 1200 frames in each cycle. Gives the slot
        /// and the key of the effect too.
        fn a_held_note_through_a_pass() -> (ScalarBackend, crate::insert::InsertSlot, InsertKey) {
            /// Passes its input.
            struct Pass(InsertKey);
            impl OrbitInsert for Pass {
                fn key(&self) -> InsertKey {
                    self.0
                }
                fn set_param(&mut self, _: InsertParam, _: u32) {}
                fn process(&mut self, _: &mut [f32], _: &mut [f32]) {}
            }
            let effect = InsertKey {
                plugin: 1,
                preset: 0,
            };
            let mut backend = ScalarBackend::prepared(48_000, 8).unwrap();
            backend.forbid_inline_reverb();
            let slot = crate::insert::effect_slot(1000, 0);
            assert!(
                backend
                    .install_insert(slot, Box::new(Pass(effect)))
                    .is_none()
            );
            let mut held = OnsetEvent::new(0, 440.0, 0.5, 1.0).with_generation(1);
            held.controls.insert_chain = Some(1000);
            held.controls.effects[0] = Some(InsertControls::new(effect));
            held.controls.tremolo = Some(crate::backend::TremoloControls {
                frequency_hz: 20.0,
                depth: 1.0,
                skew: 0.5,
                shape: 4,
                phase_offset: 0.0,
                time_secs: 0.0,
            });
            backend.note(held);
            (backend, slot, effect)
        }

        #[test]
        fn a_voice_through_a_chain_with_no_stage_sounds_after_a_silence() {
            let (mut backend, _, _) = a_held_note_through_a_pass();
            // A newer silent note of the chain asks for an instrument and no
            // effect, so the effect leaves the order of the chain.
            let mut newer = OnsetEvent::new(512, 440.0, 0.0, 0.1).with_generation(1);
            newer.controls.insert_chain = Some(1000);
            newer.controls.instrument = Some(InsertControls::new(InsertKey {
                plugin: 2,
                preset: 0,
            }));
            backend.note(newer);
            let mut output = [0.0f32; 256];
            let mut peak = 0.0f32;
            for block in 0..40 {
                output.fill(0.0);
                backend.process_block(&mut output, 128);
                // The held note sounds again after its first silence.
                if block >= 20 {
                    peak = output
                        .iter()
                        .fold(peak, |peak, sample| peak.max(sample.abs()));
                }
            }
            assert_eq!(backend.effect_order[0][0], crate::insert::NO_STAGE);
            assert!(peak > 0.01, "the held note was silent: {peak}");
        }

        #[test]
        fn a_voice_through_a_chain_sounds_after_a_forced_release_ends_its_mark() {
            let (mut backend, slot, effect) = a_held_note_through_a_pass();
            let mut output = [0.0f32; 256];
            for _ in 0..10 {
                backend.process_block(&mut output, 128);
            }
            // A forced release fades the effect out. Its mark ends 500 ms
            // later, and the stage leaves the order.
            backend.release_insert(slot, effect, false, true);
            let mut peak = 0.0f32;
            for block in 0..330 {
                output.fill(0.0);
                backend.process_block(&mut output, 128);
                // The held note sounds again after the end of the mark and a
                // silence of its tremolo.
                if block >= 230 {
                    peak = output
                        .iter()
                        .fold(peak, |peak, sample| peak.max(sample.abs()));
                }
            }
            assert_eq!(backend.effect_order[0][0], crate::insert::NO_STAGE);
            assert!(peak > 0.01, "the held note was silent: {peak}");
        }
    }

    mod chain_room_tests {
        use super::*;
        use crate::insert::{InsertControls, InsertKey, InsertNote, InsertParam, OrbitInsert};

        const EFFECT: InsertKey = InsertKey {
            plugin: 1,
            preset: 0,
        };
        const INSTRUMENT: InsertKey = InsertKey {
            plugin: 2,
            preset: 0,
        };

        /// The effect gives its input times `gain`. The instrument plays a
        /// square of 0.25 for the frames of its note.
        struct Scale {
            key: InsertKey,
            gain: f32,
            held: u32,
            frame: u32,
        }

        impl OrbitInsert for Scale {
            fn key(&self) -> InsertKey {
                self.key
            }
            fn set_param(&mut self, _: InsertParam, _: u32) {}
            fn note(&mut self, note: InsertNote, _: u32) {
                self.held = note.frames;
            }
            fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                for (left, right) in left.iter_mut().zip(right) {
                    if self.key == INSTRUMENT {
                        let sign = if (self.frame / 64).is_multiple_of(2) {
                            1.0
                        } else {
                            -1.0
                        };
                        let tone = if self.held > 0 { 0.25 * sign } else { 0.0 };
                        self.held = self.held.saturating_sub(1);
                        self.frame += 1;
                        (*left, *right) = (tone, tone * 0.5);
                    } else {
                        *left *= self.gain;
                        *right *= self.gain;
                    }
                }
            }
        }

        /// The note of the tests, at frame 0 on orbit 1, with a room and a
        /// delay and a dry level of `dry`: a sine, or the note of the
        /// instrument with `instrument`. It goes through the effect on chain
        /// 100 with `effect`.
        fn note(instrument: bool, effect: bool, dry: f32) -> OnsetEvent {
            let mut event = OnsetEvent::new(0, 440.0, 0.5, 0.02);
            event.controls.orbit = 1;
            event.controls.dry = Some(dry);
            event.controls.reverb = Some(crate::backend::ReverbControls {
                wet: 0.5,
                size_secs: 0.05,
                fade_secs: 0.01,
                lp_start_hz: 8_000.0,
                lp_end_hz: 1_000.0,
                ir: None,
            });
            event.controls.delay = Some(crate::backend::DelayControls {
                wet: 0.5,
                time_secs: 0.01,
                feedback: 0.25,
            });
            if instrument || effect {
                event.controls.insert_chain = Some(100);
            }
            if instrument {
                let note = InsertNote {
                    pitch: 69.0,
                    velocity: 1.0,
                    frames: 960,
                };
                event.controls.instrument = Some(InsertControls::new(INSTRUMENT).with_note(note));
            }
            if effect {
                event.controls.effects[0] = Some(InsertControls::new(EFFECT));
            }
            event
        }

        /// A backend whose effect gives its input times `gain`, and whose
        /// rooms keep within `budget`.
        fn backend(gain: f32, budget: usize) -> ScalarBackend {
            let mut backend = ScalarBackend::prepared(48_000, 4).unwrap();
            backend.set_chain_room_budget(budget);
            backend.set_insert_provider(Arc::new(move |key, _, _| {
                Some(Box::new(Scale {
                    key,
                    gain,
                    held: 0,
                    frame: 0,
                }))
            }));
            backend
        }

        /// Renders 188 blocks, 0.5 s, of `event`. Gives the output and the
        /// notes that sent to their orbit for want of a room.
        fn render(mut backend: ScalarBackend, event: OnsetEvent) -> (Vec<f32>, u64) {
            backend.note(event);
            let mut output = vec![0.0; 188 * 256];
            for block in output.chunks_mut(256) {
                backend.process_block(block, 128);
            }
            assert_eq!(backend.missing_insert_events(), 0);
            assert_eq!(backend.missing_reverb_events(), 0);
            (output, backend.chain_room_fallbacks())
        }

        /// The effects of a chain take the room and the delay of its notes,
        /// also of its instrument: an effect that inverts its input inverts
        /// the reverb and the echoes too, and an effect that mutes its input
        /// leaves no tail. With no room for the chain, as with a full budget,
        /// the note sends to its orbit and counts: the effect that mutes then
        /// leaves the tail of the orbit.
        #[test]
        fn the_effects_of_a_chain_take_the_room_and_the_delay_of_its_notes() {
            for instrument in [false, true] {
                // The room drops the echoes below the silence floor of 1e-6.
                let near = |actual: &[f32], expected: &[f32], gain: f32, what: &str| {
                    for (frame, (actual, expected)) in actual.iter().zip(expected).enumerate() {
                        assert!(
                            (actual - expected * gain).abs() < 4e-6,
                            "instrument {instrument}, {what}, sample {frame}: {actual} \
                             against {expected}"
                        );
                    }
                };
                let full = MAX_CHAIN_ROOM_BYTES;
                let (plain, missed) = render(backend(1.0, full), note(instrument, false, 1.0));
                assert_eq!(missed, 0);
                // The note ends within 0.05 s, and its tail sounds after it.
                let tail = &plain[2 * 2_400..];
                assert!(
                    tail.iter().any(|sample| sample.abs() > 1e-4),
                    "{instrument}"
                );
                let (inverted, missed) = render(backend(-1.0, full), note(instrument, true, 1.0));
                assert_eq!(missed, 0);
                near(&inverted, &plain, -1.0, "inverted");
                let (muted, missed) = render(backend(0.0, full), note(instrument, true, 1.0));
                assert_eq!(missed, 0);
                assert!(muted.iter().all(|sample| *sample == 0.0), "{instrument}");
                // The wet signal alone, from the orbit.
                let (wet, _) = render(backend(1.0, full), note(instrument, false, 0.0));
                let (fallback, missed) = render(backend(0.0, 0), note(instrument, true, 1.0));
                assert_eq!(missed, 1);
                near(&fallback, &wet, 1.0, "fallback");
                assert!(
                    fallback[2 * 2_400..]
                        .iter()
                        .any(|sample| sample.abs() > 1e-4)
                );
            }
        }

        /// The room of a chain wakes its effect while its tail sounds, after
        /// the note too, and lets the effect sleep once the tail is silent:
        /// the effect then counts its idle frames.
        #[test]
        fn a_chain_room_wakes_its_effects_until_its_tail_is_silent() {
            // The idle frames of the effect after each block.
            let idle = |event: OnsetEvent| {
                let mut backend = backend(1.0, MAX_CHAIN_ROOM_BYTES);
                backend.note(event);
                let mut output = [0.0; 256];
                let mut idle = Vec::new();
                // 2 s: the line of the delay holds its last echoes for 1 s.
                for _ in 0..750 {
                    backend.process_block(&mut output, 128);
                    let bus = backend
                        .insert_chains
                        .iter()
                        .position(|chain| *chain == Some(100));
                    let slot = crate::insert::effect_slot(100, 0).physical(bus.unwrap());
                    idle.push(backend.insert_idle_frames[slot]);
                }
                let bus = backend
                    .insert_chains
                    .iter()
                    .position(|chain| *chain == Some(100));
                let room = backend.chain_rooms[bus.unwrap()].as_deref();
                assert!(
                    room.is_none_or(|room| !room.rings()),
                    "the tail never ended"
                );
                idle
            };
            let mut dry = note(false, true, 1.0);
            dry.controls.reverb = None;
            dry.controls.delay = None;
            let dry = idle(dry);
            let wet = idle(note(false, true, 1.0));
            // The last block that fed the effect.
            let awake = |idle: &[u32]| idle.iter().rposition(|idle| *idle == 0).unwrap();
            let (dry_awake, wet_awake) = (awake(&dry), awake(&wet));
            assert!(dry_awake < 16, "the note lasts 0.03 s: {dry_awake}");
            // The reverb alone rings 0.075 s, 28 blocks, after the note. The
            // echoes fall below the silence floor within 0.15 s. What is left
            // of them in the line wakes nothing.
            assert!(
                wet_awake > dry_awake + 20,
                "{wet_awake} against {dry_awake}"
            );
            assert!(
                wet_awake < 100,
                "the silence of the room woke the effect: {wet_awake}"
            );
            for (blocks, idle) in wet[wet_awake..].iter().enumerate() {
                assert_eq!(
                    *idle,
                    blocks as u32 * 128,
                    "the silent room woke the effect"
                );
            }
        }
    }
}
